#[cfg(all(unix, feature = "pipewire"))]
use crate::{capture::PipeWireCapture as Capture, playback::PipeWirePlayback as Playback};
#[cfg(windows)]
use crate::wasapi::{Capture, Playback};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use kova_core::{
    BuiltinVoicePreset, ClonedVoiceProfile, KovaConfig, KovaPaths, ListeningMode,
    ModelAssetStatus, SubsystemHealth, TtsBackendKind, VoicePhase, WakeWordEngine,
    apply_vocabulary, find_voice_preset, inspect_model_catalog, load_token,
};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::cue::{CueKind, synthesize_cue};
use crate::error::VoiceError;
use crate::http_tts::{FishS2SidecarTts, Qwen3SidecarTts, RemoteOpenAiTts};
use crate::playback::{AudioSink, PlaybackBuffer};
use crate::tts::{
    SpeakRequest, TtsEngine, normalize_voice_reference, parse_wav_bytes, read_wav_mono_f32,
    resample_linear, write_wav_mono_f32,
};

#[derive(Debug, Clone)]
pub struct SpeakerEnrollmentReport {
    pub samples: usize,
    pub duration_ms: u64,
    pub self_similarity: Option<f32>,
    pub transcript: Option<String>,
}

#[derive(Debug, Clone)]
pub enum VoiceEvent {
    TranscriptionTime(u64),
    PhaseChanged(VoicePhase),
    Transcript(String),
    AmbientUtterance {
        transcript: String,
        speaker_score: Option<f32>,
        duration_ms: u64,
    },
    SpeakerUtterance {
        transcript: String,
        duration_ms: u64,
    },
    PlaybackFinished,
    PlaybackInterrupted,
    SpeechStopRequested {
        phrase: String,
    },
    SpeakerEnrollmentDone(Result<SpeakerEnrollmentReport, String>),
    VoiceSampleRecorded(Result<ClonedVoiceProfile, String>),
    HealthChanged {
        voice: SubsystemHealth,
        tts: SubsystemHealth,
        models_loaded: bool,
    },
}

/// Returns how many enrolled voiceprint samples are saved on disk.
pub fn voiceprint_sample_count(path: &std::path::Path) -> usize {
    #[cfg(feature = "onnx")]
    {
        crate::wake_vad_stt::VoiceprintProfile::load(path)
            .map(|p| p.samples.len())
            .unwrap_or(0)
    }
    #[cfg(not(feature = "onnx"))]
    {
        let _ = path;
        0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpeechPurpose {
    Reply,
    Notice,
    Preview,
}

impl SpeechPurpose {
    fn temporary_engine(self, cfg: &KovaConfig) -> Option<Box<KovaConfig>> {
        (self == Self::Preview && !cfg.output_mode.speaks_aloud())
            .then(|| Box::new(cfg.clone()))
    }
}

#[test]
fn only_chat_only_previews_request_a_private_engine() {
    use kova_core::OutputMode;
    let mut cfg = KovaConfig::default();
    cfg.output_mode = OutputMode::ChatOnly;
    cfg.tts.voice = "test-voice".into();
    let preview = SpeechPurpose::Preview.temporary_engine(&cfg).unwrap();
    assert_eq!(preview.tts.voice, "test-voice");
    assert_eq!(cfg.output_mode, OutputMode::ChatOnly);
    assert!(SpeechPurpose::Reply.temporary_engine(&cfg).is_none());
    assert!(SpeechPurpose::Notice.temporary_engine(&cfg).is_none());
    for mode in [OutputMode::Both, OutputMode::VoiceOnly] {
        cfg.output_mode = mode;
        assert!(SpeechPurpose::Preview.temporary_engine(&cfg).is_none());
    }
}

enum VoiceCmd {
    SetListening(bool),
    SetMuted(bool),
    ListenNow,
    Speak {
        text: String,
        polite: bool,
        purpose: SpeechPurpose,
        done: Option<oneshot::Sender<Result<(), String>>>,
    },
    UpdateConfig(KovaConfig),
    EnrollSpeaker {
        voiceprint_path: PathBuf,
    },
    CancelEnrollSpeaker,
    ClearSpeaker {
        voiceprint_path: PathBuf,
    },
    RecordVoiceSample {
        id: String,
        name: String,
        wav_path: PathBuf,
    },
    CancelRecordVoiceSample,
    TranscribeWav {
        wav_path: PathBuf,
        reply: oneshot::Sender<Result<String, String>>,
    },
    ReloadTts,
    UnloadModels,
    ReloadModels,
    Shutdown,
}

#[derive(Clone)]
pub struct VoiceHandle {
    tx: mpsc::Sender<VoiceCmd>,
    playback: PlaybackBuffer,
    tts_cancel: Arc<AtomicBool>,
}

impl VoiceHandle {
    pub fn spawn(config: KovaConfig, events: mpsc::Sender<VoiceEvent>) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let playback = PlaybackBuffer::new();
        let tts_cancel = Arc::new(AtomicBool::new(false));
        let handle = Self {
            tx,
            playback: playback.clone(),
            tts_cancel: tts_cancel.clone(),
        };
        tokio::spawn(run_voice_actor(config, rx, events, playback, tts_cancel));
        handle
    }

    pub async fn set_listening(&self, enabled: bool) {
        let _ = self.tx.send(VoiceCmd::SetListening(enabled)).await;
    }

    pub async fn set_muted(&self, muted: bool) {
        if muted {
            self.cancel_speech();
        }
        let _ = self.tx.send(VoiceCmd::SetMuted(muted)).await;
    }

    pub async fn listen_now(&self) {
        let _ = self.tx.send(VoiceCmd::ListenNow).await;
    }

    pub async fn update_config(&self, config: KovaConfig) {
        let _ = self.tx.send(VoiceCmd::UpdateConfig(config)).await;
    }

    pub async fn enroll_speaker(&self, voiceprint_path: PathBuf) {
        let _ = self
            .tx
            .send(VoiceCmd::EnrollSpeaker { voiceprint_path })
            .await;
    }

    pub async fn cancel_enroll_speaker(&self) {
        let _ = self.tx.send(VoiceCmd::CancelEnrollSpeaker).await;
    }

    pub async fn clear_speaker(&self, voiceprint_path: PathBuf) {
        let _ = self
            .tx
            .send(VoiceCmd::ClearSpeaker { voiceprint_path })
            .await;
    }

    pub async fn record_voice_sample(&self, id: String, name: String, wav_path: PathBuf) {
        let _ = self
            .tx
            .send(VoiceCmd::RecordVoiceSample { id, name, wav_path })
            .await;
    }

    pub async fn cancel_record_voice_sample(&self) {
        let _ = self.tx.send(VoiceCmd::CancelRecordVoiceSample).await;
    }

    pub async fn transcribe_wav(&self, wav_path: PathBuf) -> Result<String, String> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(VoiceCmd::TranscribeWav { wav_path, reply: tx })
            .await
            .map_err(|_| "voice actor stopped".to_string())?;
        rx.await
            .unwrap_or_else(|_| Err("transcription cancelled".into()))
    }

    pub async fn reload_tts(&self) {
        let _ = self.tx.send(VoiceCmd::ReloadTts).await;
    }

    pub async fn unload_models(&self) {
        self.cancel_speech();
        let _ = self.tx.send(VoiceCmd::UnloadModels).await;
    }

    pub async fn reload_models(&self) {
        let _ = self.tx.send(VoiceCmd::ReloadModels).await;
    }

    pub fn cancel_speech(&self) {
        self.tts_cancel.store(true, Ordering::SeqCst);
        self.playback.clear_immediately();
    }

    pub async fn speak(&self, text: String, polite: bool) -> Result<(), String> {
        self.play_speech(text, polite, SpeechPurpose::Reply).await
    }

    /// Local status notices aren't conversation turns and never invite a reply.
    pub async fn speak_notice(&self, text: String) -> Result<(), String> {
        self.play_speech(text, true, SpeechPurpose::Notice).await
    }

    pub async fn preview(&self, text: String) -> Result<(), String> {
        self.play_speech(text, false, SpeechPurpose::Preview).await
    }

    async fn play_speech(
        &self,
        text: String,
        polite: bool,
        purpose: SpeechPurpose,
    ) -> Result<(), String> {
        let (done_tx, done_rx) = oneshot::channel();
        self.tx
            .send(VoiceCmd::Speak {
                text,
                polite,
                purpose,
                done: Some(done_tx),
            })
            .await
            .map_err(|_| "voice actor stopped".to_string())?;
        done_rx
            .await
            .unwrap_or_else(|_| Err("speech cancelled".into()))
    }

    pub async fn shutdown(&self) {
        self.cancel_speech();
        let _ = self.tx.send(VoiceCmd::Shutdown).await;
    }
}

/// Inspects the full Kova downloadable model catalog against `cfg.tts.models_dir`.
pub fn inspect_models(cfg: &KovaConfig) -> Vec<ModelAssetStatus> {
    inspect_model_catalog(&cfg.tts.models_dir)
}

struct SpeechJob {
    #[cfg(windows)]
    output: Option<crate::wasapi::OutputTicket>,
    req: SpeakRequest,
    polite: bool,
    purpose: SpeechPurpose,
    temporary_engine: Option<Box<KovaConfig>>,
    done: Option<oneshot::Sender<Result<(), String>>>,
}

fn load_cloned_voice_profile(paths: &KovaPaths, id: &str) -> Option<ClonedVoiceProfile> {
    if let Some(preset) = find_voice_preset(id) {
        let meta = paths
            .voices_dir()
            .join("presets")
            .join(format!("{}.json", preset.slug));
        let raw = std::fs::read_to_string(meta).ok()?;
        let prof = serde_json::from_str::<ClonedVoiceProfile>(&raw).ok()?;
        return prof.wav_path.is_file().then_some(prof);
    }
    let meta = paths.voices_dir().join(format!("{id}.json"));
    let raw = std::fs::read_to_string(meta).ok()?;
    let prof = serde_json::from_str::<ClonedVoiceProfile>(&raw).ok()?;
    prof.wav_path.is_file().then_some(prof)
}

/// Ensures a built-in Female/Male preset WAV is downloaded, normalized to studio loudness,
/// and transcribed once via Parakeet STT into `~/.local/share/kova/voices/presets/`.
fn ensure_preset_voice_ready(
    paths: &KovaPaths,
    preset: &BuiltinVoicePreset,
    #[cfg(feature = "onnx")] stt: Option<&Arc<crate::wake_vad_stt::ParakeetStt>>,
) -> Result<ClonedVoiceProfile, String> {
    let presets_dir = paths.voices_dir().join("presets");
    let meta_path = presets_dir.join(format!("{}.json", preset.slug));
    let wav_path = presets_dir.join(format!("{}.wav", preset.slug));
    if meta_path.is_file() && wav_path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&meta_path) {
            if let Ok(prof) = serde_json::from_str::<ClonedVoiceProfile>(&raw) {
                if !prof.transcript.trim().is_empty() {
                    return Ok(prof);
                }
            }
        }
    }

    std::fs::create_dir_all(&presets_dir).map_err(|e| e.to_string())?;
    info!(preset = preset.id, url = preset.url, "Downloading built-in voice preset");
    let client = reqwest::blocking::Client::builder()
        .user_agent("Kova/0.1")
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(preset.url)
        .send()
        .map_err(|e| format!("failed to download preset {}: {e}", preset.id))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} downloading preset {}", resp.status(), preset.id));
    }
    let raw_bytes = resp
        .bytes()
        .map_err(|e| format!("failed to read preset {} bytes: {e}", preset.id))?;
    let (sr, mono) = parse_wav_bytes(&raw_bytes)?;
    let normalized = normalize_voice_reference(&mono, sr);
    let pcm_24k = resample_linear(&normalized, sr, crate::cue::PLAYBACK_SAMPLE_RATE);
    let duration_secs = pcm_24k.len() as f32 / crate::cue::PLAYBACK_SAMPLE_RATE as f32;
    write_wav_mono_f32(&wav_path, crate::cue::PLAYBACK_SAMPLE_RATE, &pcm_24k)?;

    let mut transcript = preset.fallback_transcript.trim().to_string();
    #[cfg(feature = "onnx")]
    if transcript.is_empty() {
        if let Some(recognizer) = stt {
            let pcm_16k = resample_linear(&pcm_24k, crate::cue::PLAYBACK_SAMPLE_RATE, 16_000);
            if let Ok(text) = recognizer.transcribe(&pcm_16k) {
                let t = text.trim().to_string();
                if !t.is_empty() {
                    transcript = t;
                }
            }
        }
    }
    if transcript.is_empty() {
        transcript = "Hello, this is a reference voice sample.".to_string();
    }

    let prof = ClonedVoiceProfile {
        id: preset.id.to_string(),
        name: preset.label.to_string(),
        wav_path,
        transcript,
        duration_secs,
    };
    let body = serde_json::to_string_pretty(&prof).map_err(|e| e.to_string())?;
    std::fs::write(&meta_path, body).map_err(|e| e.to_string())?;
    info!(preset = preset.id, duration_secs, transcript = %prof.transcript, "Cached built-in voice preset");
    Ok(prof)
}

fn build_speak_request(
    cfg: &KovaConfig,
    text: String,
    #[cfg(feature = "onnx")] stt: Option<&Arc<crate::wake_vad_stt::ParakeetStt>>,
) -> SpeakRequest {
    let mut req = SpeakRequest::simple(text, cfg.tts.voice.clone(), cfg.tts.expressive);
    let paths = KovaPaths::resolve();

    let resolve_ref = |desired_id: Option<&str>, fallback_preset: Option<&str>| -> Option<ClonedVoiceProfile> {
        let id = match desired_id {
            Some("random") => return None,
            Some(v) if !v.trim().is_empty() => v.trim(),
            _ => fallback_preset?,
        };
        if let Some(prof) = load_cloned_voice_profile(&paths, id) {
            return Some(prof);
        }
        if let Some(preset) = find_voice_preset(id) {
            #[cfg(feature = "onnx")]
            let res = ensure_preset_voice_ready(&paths, preset, stt);
            #[cfg(not(feature = "onnx"))]
            let res = ensure_preset_voice_ready(&paths, preset);
            match res {
                Ok(prof) => return Some(prof),
                Err(err) => {
                    warn!(preset = preset.id, error = %err, "Failed to prepare built-in voice preset");
                }
            }
        }
        None
    };

    match cfg.tts.backend {
        TtsBackendKind::Kokoro => {
            req.voice = cfg.tts.kokoro_voice.clone();
            req.speed = cfg.tts.kokoro_speed;
            req.expressive = false;
        }
        TtsBackendKind::Orpheus => {
            req.voice = cfg.tts.voice.clone();
            req.expressive = cfg.tts.expressive;
        }
        TtsBackendKind::Maya1 => {
            req.voice_description = Some(cfg.tts.maya1_voice_description.clone());
            req.expressive = cfg.tts.expressive;
        }
        TtsBackendKind::Qwen3Tts => {
            req.voice = cfg.tts.qwen3_speaker.clone();
            req.voice_description = Some(cfg.tts.qwen3_instruct.clone());
            req.language = Some(cfg.tts.qwen3_language.clone());
            if let Some(prof) = resolve_ref(cfg.tts.cloned_voice_id.as_deref(), None) {
                req.reference_id = Some(prof.id);
                req.reference_wav = Some(prof.wav_path);
                req.reference_text = Some(prof.transcript);
            }
        }
        TtsBackendKind::FishS2 => {
            req.expressive = cfg.tts.expressive;
            req.playback_mode = cfg.tts.fish_playback_mode;
            req.temperature = Some(cfg.tts.fish_temperature);
            req.top_p = Some(cfg.tts.fish_top_p);
            req.top_k = Some(cfg.tts.fish_top_k);
            // Default to Elena (Warm US Female) instead of randomizing voice on every turn!
            if let Some(prof) = resolve_ref(cfg.tts.cloned_voice_id.as_deref(), Some("preset:elena"))
            {
                req.reference_id = Some(prof.id);
                req.reference_wav = Some(prof.wav_path);
                req.reference_text = Some(prof.transcript);
            }
        }
        TtsBackendKind::RemoteOpenAi => {
            req.voice = cfg.tts.remote_voice.clone();
            req.speed = cfg.tts.remote_speed;
            req.expressive = cfg.tts.expressive;
        }
    }
    req
}

/// Drops any currently active TTS engine (freeing GPU VRAM / stopping sidecars) and loads
/// whichever TTS tier/backend is configured. Skips loading completely in Chat Only mode.
fn load_tts_backend(
    cfg: &KovaConfig,
    tts_engine: &Arc<Mutex<Option<Arc<dyn TtsEngine>>>>,
) -> (SubsystemHealth, bool) {
    // Always drop the previous engine BEFORE allocating the next one so VRAM peaks stay low.
    {
        let mut guard = tts_engine.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    if !cfg.output_mode.speaks_aloud() {
        info!("Skipping TTS load in Chat Only mode (VRAM freed)");
        return (
            SubsystemHealth::ready("Unloaded (Chat Only — VRAM freed)"),
            false,
        );
    }

    initialize_backend(cfg, tts_engine, false)
}

/// File renders may borrow a matching resident Linux Fish helper.
pub fn load_render_engine(cfg: &KovaConfig) -> Result<Arc<dyn TtsEngine>, String> {
    let slot = Arc::new(Mutex::new(None));
    let (health, _) = initialize_backend(cfg, &slot, true);
    slot.lock().unwrap_or_else(|e| e.into_inner()).take().ok_or(health.detail)
}

fn initialize_backend(
    cfg: &KovaConfig,
    tts_engine: &Arc<Mutex<Option<Arc<dyn TtsEngine>>>>,
    render: bool,
) -> (SubsystemHealth, bool) {
    let paths = KovaPaths::resolve();
    let models_dir = &cfg.tts.models_dir;

    match cfg.tts.backend {
        TtsBackendKind::Kokoro => {
            #[cfg(feature = "onnx")]
            {
                let kokoro_dir = models_dir.join("kokoro");
                match crate::kokoro::KokoroTts::load(&kokoro_dir) {
                    Ok(engine) => {
                        *tts_engine.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Arc::new(engine));
                        (SubsystemHealth::ready("Kokoro-82M CPU ready (0 VRAM)"), true)
                    }
                    Err(e) => (SubsystemHealth::issue(format!("Kokoro CPU: {e}")), false),
                }
            }
            #[cfg(not(feature = "onnx"))]
            {
                (
                    SubsystemHealth::issue("Built without ONNX/Kokoro support"),
                    false,
                )
            }
        }
        TtsBackendKind::Orpheus => {
            #[cfg(feature = "orpheus")]
            {
                let gguf = if cfg.tts.orpheus_gguf.is_file() {
                    cfg.tts.orpheus_gguf.clone()
                } else {
                    models_dir.join("orpheus-3b-q4_k_m.gguf")
                };
                let snac = if cfg.tts.snac_model.is_file() {
                    cfg.tts.snac_model.clone()
                } else {
                    models_dir.join("snac.onnx")
                };
                match crate::orpheus::OrpheusTts::load(&gguf, &snac) {
                    Ok(orpheus) => {
                        *tts_engine.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Arc::new(orpheus));
                        (SubsystemHealth::ready("Orpheus 3B ready"), true)
                    }
                    Err(e) => (SubsystemHealth::issue(format!("Orpheus TTS: {e}")), false),
                }
            }
            #[cfg(not(feature = "orpheus"))]
            {
                (
                    SubsystemHealth::issue("Built without Orpheus TTS feature"),
                    false,
                )
            }
        }
        TtsBackendKind::Maya1 => {
            #[cfg(feature = "orpheus")]
            {
                let gguf = models_dir.join("maya1-q8_0.gguf");
                let snac = if cfg.tts.snac_model.is_file() {
                    cfg.tts.snac_model.clone()
                } else {
                    models_dir.join("snac.onnx")
                };
                match crate::orpheus::OrpheusTts::load_maya1(&gguf, &snac) {
                    Ok(maya) => {
                        *tts_engine.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(Arc::new(maya));
                        (SubsystemHealth::ready("Maya1 3B Q8 ready"), true)
                    }
                    Err(e) => (SubsystemHealth::issue(format!("Maya1 Q8: {e}")), false),
                }
            }
            #[cfg(not(feature = "orpheus"))]
            {
                (
                    SubsystemHealth::issue("Built without Llama/SNAC TTS feature"),
                    false,
                )
            }
        }
        TtsBackendKind::Qwen3Tts => {
            let talker = models_dir
                .join("qwen3-tts")
                .join(cfg.tts.qwen3_mode.talker_filename());
            let codec = models_dir
                .join("qwen3-tts")
                .join("qwen-tokenizer-12hz-Q8_0.gguf");
            match Qwen3SidecarTts::load(&paths, &talker, &codec, cfg.tts.qwen3_mode) {
                Ok(qwen) => {
                    *tts_engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(qwen));
                    (
                        SubsystemHealth::ready(format!(
                            "Qwen3-TTS 1.7B Q8 ({}) ready",
                            cfg.tts.qwen3_mode.as_str()
                        )),
                        true,
                    )
                }
                Err(e) => (SubsystemHealth::issue(format!("Qwen3-TTS: {e}")), false),
            }
        }
        TtsBackendKind::FishS2 => {
            let gguf = models_dir
                .join("fish-s2")
                .join(cfg.tts.fish_quant.filename());
            let tok = models_dir.join("fish-s2").join("tokenizer.json");
            match FishS2SidecarTts::load_for(&paths, &gguf, &tok, render) {
                Ok(fish) => {
                    *tts_engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(fish));
                    (
                        SubsystemHealth::ready(format!(
                            "Fish S2 Pro ({}) ready",
                            cfg.tts.fish_quant.as_str().to_uppercase()
                        )),
                        true,
                    )
                }
                Err(e) => (SubsystemHealth::issue(format!("Fish S2 Pro: {e}")), false),
            }
        }
        TtsBackendKind::RemoteOpenAi => {
            let api_key = load_token(&paths, "tts_remote").ok().flatten();
            match RemoteOpenAiTts::new(
                &cfg.tts.remote_base_url,
                api_key,
                cfg.tts.remote_model.clone(),
                cfg.tts.remote_voice.clone(),
                cfg.tts.remote_format.clone(),
            ) {
                Ok(remote) => {
                    *tts_engine.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(remote));
                    (SubsystemHealth::ready("Remote TTS server ready"), true)
                }
                Err(e) => (SubsystemHealth::issue(format!("Remote TTS: {e}")), false),
            }
        }
    }
}

struct NativeVoiceRuntime {
    #[cfg(windows)]
    output_cancel: Arc<AtomicBool>,
    #[cfg(any(windows, feature = "pipewire"))]
    audio_playback: Option<Playback>,
    #[cfg(all(unix, feature = "pipewire"))]
    pw_aec: Option<crate::capture::PipeWireAec>,
    #[cfg(any(windows, feature = "pipewire"))]
    audio_capture: Option<Capture>,
    #[cfg(any(windows, feature = "pipewire"))]
    speaker_monitor: Option<Capture>,
    #[cfg(feature = "onnx")]
    kws_detector: Option<crate::wake_vad_stt::SherpaKwsDetector>,
    #[cfg(feature = "onnx")]
    stop_kws_detector: Option<crate::wake_vad_stt::SherpaKwsDetector>,
    #[cfg(feature = "onnx")]
    wake_detector: Option<crate::wake_vad_stt::WakeWordDetector>,
    #[cfg(feature = "onnx")]
    vad: Option<crate::wake_vad_stt::SileroVad>,
    #[cfg(feature = "onnx")]
    speaker_vad: Option<crate::wake_vad_stt::SileroVad>,
    #[cfg(feature = "onnx")]
    stt: Option<Arc<crate::wake_vad_stt::ParakeetStt>>,
    #[cfg(feature = "onnx")]
    speaker_verifier: Option<Arc<crate::wake_vad_stt::SpeakerVerifier>>,
    #[cfg(feature = "onnx")]
    voiceprint: Arc<Mutex<Option<crate::wake_vad_stt::VoiceprintProfile>>>,
}

impl NativeVoiceRuntime {
    #[cfg(any(windows, feature = "pipewire"))]
    fn start_capture(&mut self, cfg: &KovaConfig, cap_tx: mpsc::Sender<Vec<f32>>) {
        self.stop_capture();
        #[cfg(windows)]
        let target_source = cfg.voice.input_device.clone();
        #[cfg(unix)]
        let target_source = if cfg.voice.echo_cancel {
            let conf_path = KovaPaths::resolve().aec_config_file();
            match crate::capture::PipeWireAec::spawn(
                &conf_path,
                cfg.voice.input_device.as_deref(),
                cfg.voice.output_device.as_deref(),
            ) {
                Ok(aec) => {
                    info!(
                        source = crate::capture::PipeWireAec::SOURCE_NODE_NAME,
                        "PipeWire WebRTC AEC active (filtering speaker audio)"
                    );
                    self.pw_aec = Some(aec);
                    Some(crate::capture::PipeWireAec::SOURCE_NODE_NAME.to_string())
                }
                Err(e) => {
                    warn!(error = %e, "PipeWire WebRTC AEC failed to start; falling back to raw mic");
                    cfg.voice.input_device.clone()
                }
            }
        } else {
            cfg.voice.input_device.clone()
        };

        match Capture::spawn(target_source, cap_tx) {
            Ok(cap) => self.audio_capture = Some(cap),
            Err(e) => warn!(error = %e, "Audio capture failed to start"),
        }
    }

    #[cfg(any(windows, feature = "pipewire"))]
    fn stop_capture(&mut self) {
        if let Some(mut c) = self.audio_capture.take() {
            c.shutdown();
        }
        #[cfg(unix)]
        if let Some(mut aec) = self.pw_aec.take() {
            aec.shutdown();
        }
    }

    #[cfg(any(windows, feature = "pipewire"))]
    fn sync_speaker_monitor(
        &mut self,
        cfg: &KovaConfig,
        listening: bool,
        muted: bool,
        spk_tx: mpsc::Sender<Vec<f32>>,
    ) {
        let want = listening
            && !muted
            && cfg.ambient.mode.is_ambient()
            && cfg.ambient.capture_speaker_context;
        if want {
            if self.speaker_monitor.is_none() {
                match Capture::spawn_sink_monitor(
                    cfg.voice.output_device.clone(),
                    spk_tx,
                ) {
                    Ok(mon) => {
                        info!("Speaker monitor active (passive context)");
                        self.speaker_monitor = Some(mon);
                    }
                    Err(e) => warn!(error = %e, "Failed to start speaker monitor"),
                }
            }
        } else if let Some(mut mon) = self.speaker_monitor.take() {
            mon.shutdown();
            info!("Speaker monitor stopped");
        }
    }

    #[cfg(any(windows, feature = "pipewire"))]
    fn restart_speaker_monitor(
        &mut self,
        cfg: &KovaConfig,
        listening: bool,
        muted: bool,
        spk_tx: mpsc::Sender<Vec<f32>>,
    ) {
        if let Some(mut mon) = self.speaker_monitor.take() {
            mon.shutdown();
        }
        self.sync_speaker_monitor(cfg, listening, muted, spk_tx);
    }

    #[cfg(feature = "onnx")]
    fn load_wake_engine(&mut self, cfg: &KovaConfig) -> Result<(), VoiceError> {
        match cfg.voice.wake_engine {
            WakeWordEngine::SherpaKws => {
                self.wake_detector = None;
                match crate::wake_vad_stt::SherpaKwsDetector::load(
                    &cfg.voice.kws_model_dir,
                    &crate::ending::wake_keywords(&cfg.voice.wake_phrases),
                    cfg.voice.kws_score,
                    cfg.voice.kws_threshold,
                ) {
                    Ok(det) => {
                        info!(
                            phrases = %cfg.voice.wake_phrases,
                            compiled = %det.compiled_keywords().replace('\n', " | "),
                            threshold = cfg.voice.kws_threshold,
                            "Sherpa KWS wake engine loaded"
                        );
                        self.kws_detector = Some(det);
                        Ok(())
                    }
                    Err(e) => {
                        self.kws_detector = None;
                        Err(e)
                    }
                }
            }
            WakeWordEngine::OpenWakeWord => {
                self.kws_detector = None;
                match crate::wake_vad_stt::WakeWordDetector::load(
                    &cfg.voice.wake_mel_model,
                    &cfg.voice.wake_embedding_model,
                    &cfg.voice.wake_word_model,
                    cfg.voice.wake_threshold,
                ) {
                    Ok(w) => {
                        info!(
                            model = %cfg.voice.wake_word_model.display(),
                            threshold = cfg.voice.wake_threshold,
                            "openWakeWord engine loaded"
                        );
                        self.wake_detector = Some(w);
                        Ok(())
                    }
                    Err(e) => {
                        self.wake_detector = None;
                        Err(e)
                    }
                }
            }
        }
    }

    #[cfg(feature = "onnx")]
    fn load_stop_engine(&mut self, cfg: &KovaConfig) {
        if cfg.voice.stop_phrases.trim().is_empty() || !cfg.voice.kws_model_dir.is_dir() {
            self.stop_kws_detector = None;
            return;
        }
        // Slightly firmer score/threshold than wake phrases to prevent TTS self-echo triggers
        // while staying crisp for spoken "Stop Kova" / "Stop talking" / "Cancel" commands.
        let score = (cfg.voice.kws_score * 0.95).clamp(0.5, 4.0);
        let threshold = cfg.voice.kws_threshold.max(0.28);
        match crate::wake_vad_stt::SherpaKwsDetector::load(
            &cfg.voice.kws_model_dir,
            &cfg.voice.stop_phrases,
            score,
            threshold,
        ) {
            Ok(det) => {
                info!(
                    phrases = %cfg.voice.stop_phrases,
                    compiled = %det.compiled_keywords().replace('\n', " | "),
                    "Spoken stop-command KWS loaded"
                );
                self.stop_kws_detector = Some(det);
            }
            Err(e) => {
                warn!(error = %e, "Optional spoken stop-command KWS failed to load");
                self.stop_kws_detector = None;
            }
        }
    }

    fn load_all(
        &mut self,
        cfg: &KovaConfig,
        tts_engine: &Arc<Mutex<Option<Arc<dyn TtsEngine>>>>,
        playback: &PlaybackBuffer,
    ) -> (SubsystemHealth, SubsystemHealth, bool) {
        let mut voice_health = SubsystemHealth::ready("Voice models ready");
        let mut loaded_any = false;

        #[cfg(feature = "onnx")]
        {
            match self.load_wake_engine(cfg) {
                Ok(()) => {
                    loaded_any = true;
                }
                Err(e) => {
                    voice_health = SubsystemHealth::issue(format!("Wake word: {e}"));
                }
            }
            self.load_stop_engine(cfg);
            match crate::wake_vad_stt::SileroVad::load(&cfg.voice.vad_model) {
                Ok(v) => {
                    self.vad = Some(v);
                    self.speaker_vad = crate::wake_vad_stt::SileroVad::load(&cfg.voice.vad_model).ok();
                    loaded_any = true;
                }
                Err(e) => {
                    self.vad = None;
                    self.speaker_vad = None;
                    voice_health = SubsystemHealth::issue(format!("VAD: {e}"));
                }
            }
            match crate::wake_vad_stt::ParakeetStt::load(&cfg.voice.stt_model_dir) {
                Ok(s) => {
                    self.stt = Some(Arc::new(s));
                    loaded_any = true;
                }
                Err(e) => {
                    self.stt = None;
                    voice_health = SubsystemHealth::issue(format!("Parakeet STT: {e}"));
                }
            }
            // Optional voiceprint verifier model for Ambient Mode speaker filtering.
            if cfg.ambient.speaker_model.is_file() {
                match crate::wake_vad_stt::SpeakerVerifier::load(&cfg.ambient.speaker_model) {
                    Ok(sv) => {
                        info!(path = %cfg.ambient.speaker_model.display(), "Speaker verifier loaded");
                        self.speaker_verifier = Some(Arc::new(sv));
                    }
                    Err(e) => {
                        warn!(error = %e, "Optional speaker verifier failed to load");
                        self.speaker_verifier = None;
                    }
                }
            } else {
                self.speaker_verifier = None;
            }
            let vp_path = KovaPaths::resolve().voiceprint_file();
            *self.voiceprint.lock().unwrap_or_else(|e| e.into_inner()) =
                crate::wake_vad_stt::VoiceprintProfile::load(&vp_path);
        }
        #[cfg(not(feature = "onnx"))]
        {
            let _ = cfg;
            voice_health = SubsystemHealth::issue("Built without native ONNX voice feature");
        }

        let (mut tts_health, tts_loaded) = load_tts_backend(cfg, tts_engine);
        if tts_loaded {
            loaded_any = true;
        }

        #[cfg(any(windows, feature = "pipewire"))]
        {
            if self.audio_playback.is_none() {
                match Playback::spawn(
                    playback.clone(),
                    cfg.voice.output_device.clone(),
                    #[cfg(windows)]
                    self.output_cancel.clone(),
                ) {
                    Ok(p) => self.audio_playback = Some(p),
                    Err(e) => {
                        tts_health = SubsystemHealth::issue(format!("Audio output: {e}"));
                    }
                }
            }
        }
        #[cfg(not(any(windows, feature = "pipewire")))]
        {
            let _ = playback;
        }

        (voice_health, tts_health, loaded_any)
    }
}

async fn run_voice_actor(
    mut config: KovaConfig,
    mut rx: mpsc::Receiver<VoiceCmd>,
    events: mpsc::Sender<VoiceEvent>,
    playback: PlaybackBuffer,
    tts_cancel: Arc<AtomicBool>,
) {
    let mut listening = true;
    let mut muted = false;
    let mic_busy = Arc::new(AtomicBool::new(false));
    let tts_engine: Arc<Mutex<Option<Arc<dyn TtsEngine>>>> = Arc::new(Mutex::new(None));
    let last_playback_ended_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let stop_cmd_cancel = Arc::new(AtomicBool::new(false));
    let (playback_done_tx, mut playback_done_rx) = mpsc::channel::<bool>(8);

    // Dedicated speech worker channel so TTS plays sequentially and supports instant barge-in.
    let (speech_tx, mut speech_rx) = mpsc::channel::<SpeechJob>(16);
    {
        let tts_engine = tts_engine.clone();
        let playback = playback.clone();
        let tts_cancel = tts_cancel.clone();
        let stop_cmd_cancel = stop_cmd_cancel.clone();
        let mic_busy = mic_busy.clone();
        let events = events.clone();
        let last_playback_ended_at = last_playback_ended_at.clone();
        let playback_done_tx = playback_done_tx.clone();

        tokio::spawn(async move {
            while let Some(job) = speech_rx.recv().await {
                // Polite speech waits briefly until mic is quiet (up to 6s).
                if job.polite {
                    let deadline = Instant::now() + Duration::from_secs(6);
                    while mic_busy.load(Ordering::Relaxed) && Instant::now() < deadline {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                }

                let live = tts_engine.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if live.is_none() && job.temporary_engine.is_none() {
                    if let Some(done) = job.done {
                        let _ = done.send(Err("TTS engine is not loaded".into()));
                    }
                    continue;
                }

                tts_cancel.store(false, Ordering::SeqCst);
                // Validate after resetting cancellation so a later disconnect
                // always reaches the active synthesizer.
                #[cfg(windows)]
                if !job.output.is_some_and(|ticket| ticket.valid()) {
                    if let Some(done) = job.done {
                        let _ = done.send(Err("Audio output changed or is unavailable".into()));
                    }
                    continue;
                }
                stop_cmd_cancel.store(false, Ordering::SeqCst);
                playback.begin_utterance();
                let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Speaking)).await;

                let req = job.req;
                let pb = playback.clone();
                let cancel = tts_cancel.clone();
                let res = tokio::task::spawn_blocking(move || {
                    // Only this serial worker owns a Chat Only preview. Never publish it
                    // to the live engine slot, even if settings change during playback.
                    let engine = match job.temporary_engine {
                        Some(cfg) => load_render_engine(&cfg),
                        None => live.ok_or_else(|| "TTS engine is not loaded".into()),
                    };
                    let out = match &engine {
                        Ok(_) if cancel.load(Ordering::SeqCst) => Err(VoiceError::Cancelled),
                        Ok(engine) => engine.synthesize_stream(&req, &pb, &cancel),
                        Err(e) => Err(VoiceError::Tts(e.clone())),
                    };
                    pb.finish_utterance();
                    if out.is_ok() {
                        pb.wait_until_drained(&cancel);
                    }
                    out
                })
                .await
                .unwrap_or_else(|e| Err(VoiceError::Tts(e.to_string())));

                let completed_cleanly = res.is_ok() && !tts_cancel.load(Ordering::SeqCst);
                *last_playback_ended_at.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(Instant::now());

                let _ = events
                    .send(VoiceEvent::PhaseChanged(VoicePhase::Listening))
                    .await;
                let was_stop_cmd = stop_cmd_cancel.swap(false, Ordering::SeqCst);
                if job.purpose == SpeechPurpose::Reply {
                    if completed_cleanly {
                        let _ = events.send(VoiceEvent::PlaybackFinished).await;
                        let _ = playback_done_tx.send(true).await;
                    } else if tts_cancel.load(Ordering::SeqCst) && !was_stop_cmd {
                        let _ = events.send(VoiceEvent::PlaybackInterrupted).await;
                    }
                }

                if let Some(done) = job.done {
                    let mapped = match res {
                        Ok(()) | Err(VoiceError::Cancelled) => Ok(()),
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = done.send(mapped);
                }
            }
        });
    }

    let mut rt = NativeVoiceRuntime {
        #[cfg(windows)]
        output_cancel: tts_cancel.clone(),
        #[cfg(any(windows, feature = "pipewire"))]
        audio_playback: None,
        #[cfg(all(unix, feature = "pipewire"))]
        pw_aec: None,
        #[cfg(any(windows, feature = "pipewire"))]
        audio_capture: None,
        #[cfg(any(windows, feature = "pipewire"))]
        speaker_monitor: None,
        #[cfg(feature = "onnx")]
        kws_detector: None,
        #[cfg(feature = "onnx")]
        stop_kws_detector: None,
        #[cfg(feature = "onnx")]
        wake_detector: None,
        #[cfg(feature = "onnx")]
        vad: None,
        #[cfg(feature = "onnx")]
        speaker_vad: None,
        #[cfg(feature = "onnx")]
        stt: None,
        #[cfg(feature = "onnx")]
        speaker_verifier: None,
        #[cfg(feature = "onnx")]
        voiceprint: Arc::new(Mutex::new(None)),
    };

    #[cfg(any(windows, feature = "pipewire"))]
    let (cap_tx, mut cap_rx) = mpsc::channel::<Vec<f32>>(128);
    #[cfg(not(any(windows, feature = "pipewire")))]
    let (_cap_tx, mut cap_rx) = mpsc::channel::<Vec<f32>>(4);

    #[cfg(any(windows, feature = "pipewire"))]
    let (spk_cap_tx, mut spk_cap_rx) = mpsc::channel::<Vec<f32>>(128);
    #[cfg(not(any(windows, feature = "pipewire")))]
    let (_spk_cap_tx, mut spk_cap_rx) = mpsc::channel::<Vec<f32>>(4);

    // Initial load at startup (ready immediately when Kova launches).
    let (mut last_voice_health, mut last_tts_health, mut last_models_loaded) =
        rt.load_all(&config, &tts_engine, &playback);
    let _ = events
        .send(VoiceEvent::HealthChanged {
            voice: last_voice_health.clone(),
            tts: last_tts_health.clone(),
            models_loaded: last_models_loaded,
        })
        .await;

    #[cfg(any(windows, feature = "pipewire"))]
    if listening && !muted {
        rt.start_capture(&config, cap_tx.clone());
        rt.sync_speaker_monitor(&config, listening, muted, spk_cap_tx.clone());
    }

    let _ = events
        .send(VoiceEvent::PhaseChanged(if muted {
            VoicePhase::Muted
        } else if listening {
            VoicePhase::Listening
        } else {
            VoicePhase::Paused
        }))
        .await;

    // Capture turn state.
    let mut wake_pcm: Vec<f32> = Vec::with_capacity(2560);
    let mut stop_pcm: Vec<f32> = Vec::with_capacity(2560);
    let mut vad_pcm: Vec<f32> = Vec::with_capacity(1024);
    let mut capturing = false;
    let mut capture_grace_ms: u64 = config.voice.wake_grace_ms;
    let mut capture_started_at = Instant::now();
    let mut speech_seen = false;
    let mut quiet_samples = 0usize;
    // Drop the receiver when speech resumes so stale results cannot end a later turn.
    let mut ending_probe: Option<oneshot::Receiver<bool>> = None;
    let mut last_ambient_speech_at = Instant::now();
    let mut command_audio: Vec<f32> = Vec::new();
    let mut pre_roll: Vec<f32> = Vec::with_capacity(8000);

    // Follow-up window & Ambient continuous capture state (never active in WakeWord mode).
    let mut follow_up_arm_at: Option<Instant> = None;
    let mut ambient_recording = false;
    let mut ambient_speech_samples: usize = 0;
    let mut ambient_last_speech_at = Instant::now();
    let mut ambient_audio: Vec<f32> = Vec::new();

    // Speaker monitor passive capture state (Discord / media context).
    let mut spk_vad_pcm: Vec<f32> = Vec::with_capacity(1024);
    let mut spk_pre_roll: Vec<f32> = Vec::with_capacity(8000);
    let mut spk_recording = false;
    let mut spk_speech_samples: usize = 0;
    let mut spk_last_speech_at = Instant::now();
    let mut spk_audio: Vec<f32> = Vec::new();

    // Speaker voiceprint enrollment state.
    let mut enrolling_speaker: Option<PathBuf> = None;
    let mut enroll_started_at = Instant::now();
    let mut enroll_speech_samples: usize = 0;
    let mut enroll_last_speech_at = Instant::now();
    let mut enroll_audio: Vec<f32> = Vec::new();

    // Voice-cloning sample recording state (id, name, target wav_path).
    let mut recording_voice_sample: Option<(String, String, PathBuf)> = None;
    let mut voice_sample_started_at = Instant::now();
    let mut voice_sample_speech_samples: usize = 0;
    let mut voice_sample_last_speech_at = Instant::now();
    let mut voice_sample_audio: Vec<f32> = Vec::new();

    loop {
        tokio::select! {
            Some(clean) = playback_done_rx.recv() => {
                if clean
                    && !muted
                    && listening
                    && !capturing
                    && enrolling_speaker.is_none()
                    && config.ambient.mode == ListeningMode::WakeWordFollowUp
                {
                    // Arm follow-up capture after a 400 ms echo-settle delay.
                    follow_up_arm_at = Some(Instant::now() + Duration::from_millis(400));
                }
            }
            Some(cmd) = rx.recv() => {
                match cmd {
                    VoiceCmd::SetListening(en) => {
                        listening = en;
                        capturing = false;
                        command_audio.clear();
                        #[cfg(any(windows, feature = "pipewire"))]
                        {
                            if listening && !muted && rt.audio_capture.is_none() {
                                rt.start_capture(&config, cap_tx.clone());
                            } else if !listening {
                                rt.stop_capture();
                            }
                            rt.sync_speaker_monitor(&config, listening, muted, spk_cap_tx.clone());
                        }
                        let phase = if muted {
                            VoicePhase::Muted
                        } else if listening {
                            VoicePhase::Listening
                        } else {
                            VoicePhase::Paused
                        };
                        let _ = events.send(VoiceEvent::PhaseChanged(phase)).await;
                    }
                    VoiceCmd::SetMuted(m) => {
                        muted = m;
                        capturing = false;
                        command_audio.clear();
                        if muted {
                            tts_cancel.store(true, Ordering::SeqCst);
                            playback.clear_immediately();
                            #[cfg(any(windows, feature = "pipewire"))]
                            {
                                rt.stop_capture();
                                rt.sync_speaker_monitor(
                                    &config,
                                    listening,
                                    muted,
                                    spk_cap_tx.clone(),
                                );
                            }
                            let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Muted)).await;
                        } else {
                            #[cfg(any(windows, feature = "pipewire"))]
                            {
                                if listening && rt.audio_capture.is_none() {
                                    rt.start_capture(&config, cap_tx.clone());
                                }
                                rt.sync_speaker_monitor(
                                    &config,
                                    listening,
                                    muted,
                                    spk_cap_tx.clone(),
                                );
                            }
                            let phase = if listening {
                                VoicePhase::Listening
                            } else {
                                VoicePhase::Paused
                            };
                            let _ = events.send(VoiceEvent::PhaseChanged(phase)).await;
                        }
                    }
                    VoiceCmd::ListenNow => {
                        if !muted && listening {
                            tts_cancel.store(true, Ordering::SeqCst);
                            playback.clear_immediately();
                            if config.voice.cue_enabled {
                                playback.push_immediate(&synthesize_cue(
                                    CueKind::CaptureStart,
                                    config.voice.cue_volume,
                                ));
                            }
                            capturing = true;
                            capture_grace_ms = config.voice.wake_grace_ms;
                            follow_up_arm_at = None;
                            ambient_recording = false;
                            ambient_audio.clear();
                            speech_seen = false;
                            capture_started_at = Instant::now();
                            quiet_samples = 0;
                            command_audio.clear();
                            #[cfg(feature = "onnx")]
                            if let Some(v) = rt.vad.as_mut() {
                                v.reset();
                            }
                            let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Capturing)).await;
                        }
                    }
                    VoiceCmd::Speak { text, polite, purpose, done } => {
                        if muted {
                            if let Some(d) = done {
                                let _ = d.send(Ok(()));
                            }
                        } else {
                            #[cfg(windows)]
                            if rt.audio_playback.is_none() {
                                rt.audio_playback = Playback::spawn(
                                    playback.clone(),
                                    config.voice.output_device.clone(),
                                    tts_cancel.clone(),
                                ).ok();
                            }
                            #[cfg(windows)]
                            let output = rt.audio_playback.as_ref().map(Playback::ticket);
                            #[cfg(any(windows, feature = "pipewire"))]
                            if purpose == SpeechPurpose::Preview && rt.audio_playback.is_none() {
                                if let Some(d) = done {
                                    let _ = d.send(Err("Audio output is unavailable".into()));
                                }
                                continue;
                            }
                            let cfg_clone = config.clone();
                            #[cfg(feature = "onnx")]
                            let stt_clone = rt.stt.clone();
                            let req = tokio::task::spawn_blocking(move || {
                                #[cfg(feature = "onnx")]
                                {
                                    build_speak_request(&cfg_clone, text, stt_clone.as_ref())
                                }
                                #[cfg(not(feature = "onnx"))]
                                {
                                    build_speak_request(&cfg_clone, text)
                                }
                            })
                            .await
                            .unwrap_or_else(|_| SpeakRequest::simple(String::new(), String::new(), false));
                            let _ = speech_tx
                                .send(SpeechJob {
                                    #[cfg(windows)]
                                    output,
                                    req, polite, purpose, done,
                                    temporary_engine: purpose.temporary_engine(&config),
                                })
                                .await;
                        }
                    }
                    VoiceCmd::UpdateConfig(new_cfg) => {
                        let wake_changed = new_cfg.voice.wake_engine != config.voice.wake_engine
                            || new_cfg.voice.wake_phrases != config.voice.wake_phrases
                            || new_cfg.voice.kws_model_dir != config.voice.kws_model_dir
                            || (new_cfg.voice.kws_score - config.voice.kws_score).abs() > f32::EPSILON
                            || (new_cfg.voice.kws_threshold - config.voice.kws_threshold).abs() > f32::EPSILON
                            || new_cfg.voice.wake_word_model != config.voice.wake_word_model
                            || new_cfg.voice.wake_mel_model != config.voice.wake_mel_model
                            || new_cfg.voice.wake_embedding_model != config.voice.wake_embedding_model
                            || (new_cfg.voice.wake_threshold - config.voice.wake_threshold).abs() > f32::EPSILON;
                        let stop_changed = new_cfg.voice.stop_phrases != config.voice.stop_phrases
                            || new_cfg.voice.kws_model_dir != config.voice.kws_model_dir
                            || (new_cfg.voice.kws_score - config.voice.kws_score).abs() > f32::EPSILON
                            || (new_cfg.voice.kws_threshold - config.voice.kws_threshold).abs() > f32::EPSILON;
                        let speaker_model_changed =
                            new_cfg.ambient.speaker_model != config.ambient.speaker_model;
                        let device_changed = new_cfg.voice.input_device != config.voice.input_device
                            || new_cfg.voice.output_device != config.voice.output_device;
                        let output_changed = new_cfg.voice.output_device != config.voice.output_device;
                        let aec_changed = new_cfg.voice.echo_cancel != config.voice.echo_cancel;
                        let output_mode_changed = new_cfg.output_mode != config.output_mode;
                        let tts_engine_changed = new_cfg.tts.backend != config.tts.backend
                            || new_cfg.tts.models_dir != config.tts.models_dir
                            || new_cfg.tts.orpheus_gguf != config.tts.orpheus_gguf
                            || new_cfg.tts.snac_model != config.tts.snac_model
                            || new_cfg.tts.qwen3_mode != config.tts.qwen3_mode
                            || new_cfg.tts.fish_quant != config.tts.fish_quant
                            || new_cfg.tts.remote_base_url != config.tts.remote_base_url
                            || new_cfg.tts.remote_model != config.tts.remote_model
                            || new_cfg.tts.remote_voice != config.tts.remote_voice
                            || new_cfg.tts.remote_format != config.tts.remote_format;
                        let spk_mon_changed = new_cfg.ambient.capture_speaker_context
                            != config.ambient.capture_speaker_context
                            || new_cfg.ambient.mode.is_ambient() != config.ambient.mode.is_ambient();
                        if !new_cfg.ambient.mode.is_ambient() {
                            ambient_recording = false;
                            ambient_audio.clear();
                        }
                        if new_cfg.ambient.mode != ListeningMode::WakeWordFollowUp {
                            follow_up_arm_at = None;
                        }
                        config = new_cfg;
                        if output_mode_changed || tts_engine_changed {
                            if !config.output_mode.speaks_aloud() {
                                tts_cancel.store(true, Ordering::SeqCst);
                                playback.clear_immediately();
                                let (th, _) = load_tts_backend(&config, &tts_engine);
                                last_tts_health = th;
                                let _ = events
                                    .send(VoiceEvent::HealthChanged {
                                        voice: last_voice_health.clone(),
                                        tts: last_tts_health.clone(),
                                        models_loaded: last_models_loaded,
                                    })
                                    .await;
                            } else if last_models_loaded || tts_engine_changed {
                                tts_cancel.store(true, Ordering::SeqCst);
                                playback.clear_immediately();
                                let cfg_for_load = config.clone();
                                let engine_ref = tts_engine.clone();
                                let (th, loaded) = tokio::task::spawn_blocking(move || {
                                    load_tts_backend(&cfg_for_load, &engine_ref)
                                })
                                .await
                                .unwrap_or_else(|e| {
                                    (SubsystemHealth::issue(format!("TTS load error: {e}")), false)
                                });
                                last_tts_health = th;
                                if loaded {
                                    last_models_loaded = true;
                                }
                                let _ = events
                                    .send(VoiceEvent::HealthChanged {
                                        voice: last_voice_health.clone(),
                                        tts: last_tts_health.clone(),
                                        models_loaded: last_models_loaded,
                                    })
                                    .await;
                            }
                        }
                        #[cfg(feature = "onnx")]
                        if speaker_model_changed || (config.ambient.speaker_verify_enabled && rt.speaker_verifier.is_none()) {
                            if config.ambient.speaker_model.is_file() {
                                rt.speaker_verifier =
                                    crate::wake_vad_stt::SpeakerVerifier::load(&config.ambient.speaker_model)
                                        .ok()
                                        .map(Arc::new);
                            }
                        }
                        #[cfg(feature = "onnx")]
                        if stop_changed {
                            stop_pcm.clear();
                            rt.load_stop_engine(&config);
                        }
                        #[cfg(feature = "onnx")]
                        if wake_changed {
                            wake_pcm.clear();
                            match rt.load_wake_engine(&config) {
                                Ok(()) => {
                                    if rt.vad.is_some() && rt.stt.is_some() {
                                        last_voice_health =
                                            SubsystemHealth::ready("Voice models ready");
                                    }
                                    last_models_loaded = true;
                                }
                                Err(e) => {
                                    warn!(error = %e, "Failed to reload wake engine");
                                    last_voice_health =
                                        SubsystemHealth::issue(format!("Wake word: {e}"));
                                }
                            }
                            let _ = events
                                .send(VoiceEvent::HealthChanged {
                                    voice: last_voice_health.clone(),
                                    tts: last_tts_health.clone(),
                                    models_loaded: last_models_loaded,
                                })
                                .await;
                        }
                        #[cfg(any(windows, feature = "pipewire"))]
                        if device_changed || aec_changed {
                            if device_changed && (!cfg!(windows) || output_changed) {
                                if let Some(mut p) = rt.audio_playback.take() {
                                    p.shutdown();
                                    #[cfg(windows)]
                                    {
                                        tts_cancel.store(true, Ordering::SeqCst);
                                        playback.clear_immediately();
                                    }
                                }
                                if let Ok(p) = Playback::spawn(
                                    playback.clone(),
                                    config.voice.output_device.clone(),
                                    #[cfg(windows)]
                                    tts_cancel.clone(),
                                ) {
                                    rt.audio_playback = Some(p);
                                }
                            }
                            rt.stop_capture();
                            if listening && !muted {
                                rt.start_capture(&config, cap_tx.clone());
                            }
                        }
                        #[cfg(any(windows, feature = "pipewire"))]
                        if output_changed {
                            rt.restart_speaker_monitor(
                                &config,
                                listening,
                                muted,
                                spk_cap_tx.clone(),
                            );
                        } else if spk_mon_changed {
                            rt.sync_speaker_monitor(&config, listening, muted, spk_cap_tx.clone());
                        }
                    }
                    VoiceCmd::EnrollSpeaker { voiceprint_path } => {
                        #[cfg(feature = "onnx")]
                        {
                            if rt.speaker_verifier.is_none() && config.ambient.speaker_model.is_file() {
                                rt.speaker_verifier =
                                    crate::wake_vad_stt::SpeakerVerifier::load(&config.ambient.speaker_model)
                                        .ok()
                                        .map(Arc::new);
                            }
                            if rt.speaker_verifier.is_none() {
                                let _ = events
                                    .send(VoiceEvent::SpeakerEnrollmentDone(Err(
                                        "Speaker verifier model not installed. Run ./scripts/fetch-models.sh."
                                            .into(),
                                    )))
                                    .await;
                            } else {
                                tts_cancel.store(true, Ordering::SeqCst);
                                playback.clear_immediately();
                                capturing = false;
                                follow_up_arm_at = None;
                                ambient_recording = false;
                                ambient_audio.clear();
                                command_audio.clear();
                                enrolling_speaker = Some(voiceprint_path);
                                enroll_started_at = Instant::now();
                                enroll_last_speech_at = Instant::now();
                                enroll_speech_samples = 0;
                                enroll_audio.clear();
                                if let Some(v) = rt.vad.as_mut() {
                                    v.reset();
                                }
                                let _ = events
                                    .send(VoiceEvent::PhaseChanged(VoicePhase::Capturing))
                                    .await;
                            }
                        }
                        #[cfg(not(feature = "onnx"))]
                        {
                            let _ = voiceprint_path;
                            let _ = events
                                .send(VoiceEvent::SpeakerEnrollmentDone(Err(
                                    "Built without native ONNX support".into(),
                                )))
                                .await;
                        }
                    }
                    VoiceCmd::CancelEnrollSpeaker => {
                        enrolling_speaker = None;
                        enroll_speech_samples = 0;
                        enroll_audio.clear();
                        let phase = if muted {
                            VoicePhase::Muted
                        } else if listening {
                            VoicePhase::Listening
                        } else {
                            VoicePhase::Paused
                        };
                        let _ = events.send(VoiceEvent::PhaseChanged(phase)).await;
                    }
                    VoiceCmd::ClearSpeaker { voiceprint_path } => {
                        let _ = std::fs::remove_file(&voiceprint_path);
                        #[cfg(feature = "onnx")]
                        {
                            *rt.voiceprint.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        }
                    }
                    VoiceCmd::RecordVoiceSample { id, name, wav_path } => {
                        tts_cancel.store(true, Ordering::SeqCst);
                        playback.clear_immediately();
                        capturing = false;
                        follow_up_arm_at = None;
                        ambient_recording = false;
                        ambient_audio.clear();
                        command_audio.clear();
                        enrolling_speaker = None;
                        recording_voice_sample = Some((id, name, wav_path));
                        voice_sample_started_at = Instant::now();
                        voice_sample_last_speech_at = Instant::now();
                        voice_sample_speech_samples = 0;
                        voice_sample_audio.clear();
                        #[cfg(feature = "onnx")]
                        if let Some(v) = rt.vad.as_mut() {
                            v.reset();
                        }
                        let _ = events
                            .send(VoiceEvent::PhaseChanged(VoicePhase::Capturing))
                            .await;
                    }
                    VoiceCmd::CancelRecordVoiceSample => {
                        recording_voice_sample = None;
                        voice_sample_speech_samples = 0;
                        voice_sample_audio.clear();
                        let phase = if muted {
                            VoicePhase::Muted
                        } else if listening {
                            VoicePhase::Listening
                        } else {
                            VoicePhase::Paused
                        };
                        let _ = events.send(VoiceEvent::PhaseChanged(phase)).await;
                    }
                    VoiceCmd::TranscribeWav { wav_path, reply } => {
                        #[cfg(feature = "onnx")]
                        {
                            let stt_ref = rt.stt.clone();
                            let vocab = config.vocabulary.clone();
                            tokio::task::spawn_blocking(move || {
                                let res = (|| -> Result<String, String> {
                                    let Some(stt) = stt_ref else {
                                        return Err("Parakeet STT model is not loaded".into());
                                    };
                                    let (sr, mono) = read_wav_mono_f32(&wav_path)?;
                                    let pcm_16k = if sr == 16_000 {
                                        mono
                                    } else {
                                        resample_linear(&mono, sr, 16_000)
                                    };
                                    let raw = stt
                                        .transcribe(&pcm_16k)
                                        .map_err(|e| format!("STT failed: {e}"))?;
                                    Ok(apply_vocabulary(&raw, &vocab).trim().to_string())
                                })();
                                let _ = reply.send(res);
                            });
                        }
                        #[cfg(not(feature = "onnx"))]
                        {
                            let _ = wav_path;
                            let _ = reply.send(Err("Built without STT support".into()));
                        }
                    }
                    VoiceCmd::ReloadTts => {
                        tts_cancel.store(true, Ordering::SeqCst);
                        playback.clear_immediately();
                        let cfg_for_load = config.clone();
                        let engine_ref = tts_engine.clone();
                        let (th, loaded) = tokio::task::spawn_blocking(move || {
                            load_tts_backend(&cfg_for_load, &engine_ref)
                        })
                        .await
                        .unwrap_or_else(|e| {
                            (SubsystemHealth::issue(format!("TTS load error: {e}")), false)
                        });
                        last_tts_health = th;
                        if loaded {
                            last_models_loaded = true;
                        }
                        let _ = events
                            .send(VoiceEvent::HealthChanged {
                                voice: last_voice_health.clone(),
                                tts: last_tts_health.clone(),
                                models_loaded: last_models_loaded,
                            })
                            .await;
                    }
                    VoiceCmd::UnloadModels => {
                        capturing = false;
                        follow_up_arm_at = None;
                        ambient_recording = false;
                        ambient_audio.clear();
                        enrolling_speaker = None;
                        #[cfg(feature = "onnx")]
                        {
                            rt.kws_detector = None;
                            rt.stop_kws_detector = None;
                            rt.wake_detector = None;
                            rt.vad = None;
                            rt.speaker_vad = None;
                            rt.stt = None;
                            rt.speaker_verifier = None;
                        }
                        *tts_engine.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        last_voice_health = SubsystemHealth::issue("Models unloaded");
                        last_tts_health = SubsystemHealth::issue("Models unloaded (VRAM freed)");
                        last_models_loaded = false;
                        let _ = events
                            .send(VoiceEvent::HealthChanged {
                                voice: last_voice_health.clone(),
                                tts: last_tts_health.clone(),
                                models_loaded: last_models_loaded,
                            })
                            .await;
                    }
                    VoiceCmd::ReloadModels => {
                        let (vh, th, loaded) = rt.load_all(&config, &tts_engine, &playback);
                        last_voice_health = vh;
                        last_tts_health = th;
                        last_models_loaded = loaded;
                        let _ = events
                            .send(VoiceEvent::HealthChanged {
                                voice: last_voice_health.clone(),
                                tts: last_tts_health.clone(),
                                models_loaded: last_models_loaded,
                            })
                            .await;
                    }
                    VoiceCmd::Shutdown => {
                        #[cfg(any(windows, feature = "pipewire"))]
                        {
                            rt.stop_capture();
                            if let Some(mut mon) = rt.speaker_monitor.take() {
                                mon.shutdown();
                            }
                            if let Some(mut p) = rt.audio_playback.take() {
                                p.shutdown();
                            }
                        }
                        *tts_engine.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        return;
                    }
                }
            }
            Some(samples) = cap_rx.recv() => {
                if muted || !listening {
                    continue;
                }

                // Arm delayed follow-up capture once post-playback echo settle expires.
                if let Some(arm_at) = follow_up_arm_at {
                    if Instant::now() >= arm_at {
                        follow_up_arm_at = None;
                        if !capturing && !playback.is_playing() && enrolling_speaker.is_none() {
                            capturing = true;
                            capture_grace_ms = config.effective_respond_window_secs() * 1_000;
                            speech_seen = false;
                            capture_started_at = Instant::now();
                            quiet_samples = 0;
                            command_audio.clear();
                            #[cfg(feature = "onnx")]
                            if let Some(v) = rt.vad.as_mut() {
                                v.reset();
                            }
                            let _ = events
                                .send(VoiceEvent::PhaseChanged(VoicePhase::Capturing))
                                .await;
                        }
                    }
                }

                // Maintain a ~500 ms pre-roll so early syllables aren't clipped.
                pre_roll.extend_from_slice(&samples);
                if pre_roll.len() > 8000 {
                    let excess = pre_roll.len() - 8000;
                    pre_roll.drain(..excess);
                }

                // Spoken stop-command detector: runs ONLY while Kova is actively speaking
                // (both Wake Word and Assistant modes) so "Stop Kova" / "Stop talking" / "Cancel"
                // cuts TTS + interrupts the Brain turn immediately without triggering wake capture.
                let recording_any_sample =
                    enrolling_speaker.is_some() || recording_voice_sample.is_some();
                let is_playing_now = playback.is_playing();
                let mut stopped_by_command = false;
                if !recording_any_sample && is_playing_now {
                    stop_pcm.extend_from_slice(&samples);
                    #[cfg(feature = "onnx")]
                    while stop_pcm.len() >= crate::wake_vad_stt::WakeWordDetector::CHUNK_SAMPLES {
                        let chunk: Vec<f32> = stop_pcm
                            .drain(..crate::wake_vad_stt::WakeWordDetector::CHUNK_SAMPLES)
                            .collect();
                        if let Some(stop_hit) = rt
                            .stop_kws_detector
                            .as_mut()
                            .and_then(|det| det.process_samples(&chunk))
                        {
                            info!(phrase = %stop_hit, "Spoken stop command detected (stopping speech)");
                            stop_cmd_cancel.store(true, Ordering::SeqCst);
                            tts_cancel.store(true, Ordering::SeqCst);
                            playback.clear_immediately();
                            wake_pcm.clear();
                            stop_pcm.clear();
                            capturing = false;
                            ambient_recording = false;
                            ambient_audio.clear();
                            command_audio.clear();
                            if let Some(det) = rt.stop_kws_detector.as_mut() {
                                det.reset();
                            }
                            if let Some(kws) = rt.kws_detector.as_mut() {
                                kws.reset();
                            }
                            let _ = events
                                .send(VoiceEvent::SpeechStopRequested { phrase: stop_hit })
                                .await;
                            stopped_by_command = true;
                            break;
                        }
                    }
                } else if !stop_pcm.is_empty() {
                    stop_pcm.clear();
                    #[cfg(feature = "onnx")]
                    if let Some(det) = rt.stop_kws_detector.as_mut() {
                        if det.samples_since_reset() > 0 {
                            det.reset();
                        }
                    }
                }

                if stopped_by_command {
                    continue;
                }

                // Separate audio paths cleanly so Wake Word mode and Ambient mode never fight:
                // - Never run wake-word detection while enrolling a voiceprint.
                // - In WakeWord / Follow-Up modes: run wake-word detection continuously.
                // - In Ambient modes: only run wake-word detection while Kova is speaking (silent
                //   barge-in), and NEVER hijack capture or play wake-word chimes while listening!
                let ambient_mode = config.ambient.mode.is_ambient();
                let run_wake_detector =
                    !recording_any_sample && (!ambient_mode || playback.is_playing());
                if run_wake_detector {
                    wake_pcm.extend_from_slice(&samples);
                } else if !wake_pcm.is_empty() {
                    wake_pcm.clear();
                }
                #[cfg(feature = "onnx")]
                while run_wake_detector
                    && wake_pcm.len() >= crate::wake_vad_stt::WakeWordDetector::CHUNK_SAMPLES
                {
                    let chunk: Vec<f32> = wake_pcm
                        .drain(..crate::wake_vad_stt::WakeWordDetector::CHUNK_SAMPLES)
                        .collect();
                    let triggered: Option<String> = if let Some(kws) = rt.kws_detector.as_mut() {
                        kws.process_samples(&chunk)
                    } else if let Some(det) = rt.wake_detector.as_mut() {
                        det.process_chunk(&chunk)
                            .ok()
                            .flatten()
                            .map(|score| format!("openWakeWord ({score:.2})"))
                    } else {
                        None
                    };

                    if let Some(hit) = triggered {
                        if capturing {
                            info!(wake = %hit, "Preserving active capture across repeated wake");
                            continue;
                        }
                        if ambient_mode {
                            // Ambient barge-in only: silently stop TTS so the user's speech
                            // flows directly into the rolling ambient stream without clipping.
                            info!(wake = %hit, "Ambient barge-in (stopping speech)");
                            tts_cancel.store(true, Ordering::SeqCst);
                            playback.clear_immediately();
                            continue;
                        }

                        if crate::ending::named_control(&hit) {
                            info!(phrase = %hit, "Named voice dismissal");
                            follow_up_arm_at = None;
                            tts_cancel.store(true, Ordering::SeqCst);
                            playback.clear_immediately();
                            wake_pcm.clear();
                            let _ = events.send(VoiceEvent::SpeechStopRequested { phrase: hit }).await;
                            break;
                        }
                        info!(wake = %hit, "Wake word detected");
                        let was_speaking = playback.is_playing();
                        // Instant wake-word barge-in!
                        tts_cancel.store(true, Ordering::SeqCst);
                        playback.clear_immediately();
                        if !was_speaking && config.voice.cue_enabled {
                            playback.push_immediate(&synthesize_cue(
                                CueKind::CaptureStart,
                                config.voice.cue_volume,
                            ));
                        }
                        capturing = true;
                        capture_grace_ms = config.voice.wake_grace_ms;
                        follow_up_arm_at = None;
                        ambient_recording = false;
                        ambient_audio.clear();
                        enrolling_speaker = None;
                        speech_seen = false;
                        capture_started_at = Instant::now();
                        quiet_samples = 0;
                        command_audio.clear();
                        if let Some(v) = rt.vad.as_mut() {
                            v.reset();
                        }
                        let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Capturing)).await;
                    }
                }

                // Run Silero VAD on 512-sample hops.
                vad_pcm.extend_from_slice(&samples);
                #[cfg(feature = "onnx")]
                while vad_pcm.len() >= crate::wake_vad_stt::SileroVad::HOP_SAMPLES {
                    let hop: Vec<f32> = vad_pcm
                        .drain(..crate::wake_vad_stt::SileroVad::HOP_SAMPLES)
                        .collect();
                    let prob = rt
                        .vad
                        .as_mut()
                        .and_then(|v| v.probability(&hop).ok())
                        .unwrap_or(0.0);
                    let is_speech = prob >= 0.45;
                    mic_busy.store(is_speech, Ordering::Relaxed);
                    if is_speech {
                        last_ambient_speech_at = Instant::now();
                    } else if !capturing
                        && last_ambient_speech_at.elapsed() >= Duration::from_secs(1)
                    {
                        // Periodically reset KWS stream during silence so 24/7 RAM stays flat.
                        if let Some(kws) = rt.kws_detector.as_mut() {
                            if kws.samples_since_reset() >= 16_000 * 30 {
                                kws.reset();
                            }
                        }
                    }

                    if let Some((sample_id, sample_name, wav_path)) = recording_voice_sample.clone() {
                        if is_speech {
                            if voice_sample_speech_samples == 0 {
                                voice_sample_audio.extend_from_slice(&pre_roll);
                            }
                            voice_sample_speech_samples += hop.len();
                            voice_sample_last_speech_at = Instant::now();
                        }
                        if voice_sample_speech_samples > 0 {
                            voice_sample_audio.extend_from_slice(&hop);
                        }
                        let now = Instant::now();
                        let enough_speech = voice_sample_speech_samples >= 16_000 * 10;
                        let finished_phrase = voice_sample_speech_samples >= 16_000 * 3
                            && now.duration_since(voice_sample_last_speech_at)
                                >= Duration::from_millis(1_500);
                        let timed_out =
                            now.duration_since(voice_sample_started_at) >= Duration::from_secs(16);

                        if enough_speech || finished_phrase || timed_out {
                            recording_voice_sample = None;
                            let audio_16k = std::mem::take(&mut voice_sample_audio);
                            let speech_len = voice_sample_speech_samples;
                            voice_sample_speech_samples = 0;
                            let duration_secs = audio_16k.len() as f32 / 16_000.0;
                            let _ = events
                                .send(VoiceEvent::PhaseChanged(VoicePhase::Listening))
                                .await;
                            if speech_len < 16_000 * 2 {
                                let _ = events
                                    .send(VoiceEvent::VoiceSampleRecorded(Err(
                                        "Voice clone clip too short — speak clearly for 3–8 seconds."
                                            .into(),
                                    )))
                                    .await;
                            } else {
                                let stt_ref = rt.stt.clone();
                                let vocab = config.vocabulary.clone();
                                let ev_tx = events.clone();
                                tokio::task::spawn_blocking(move || {
                                    let res = (|| -> Result<ClonedVoiceProfile, String> {
                                        let normalized_16k =
                                            normalize_voice_reference(&audio_16k, 16_000);
                                        let pcm_24k =
                                            resample_linear(&normalized_16k, 16_000, 24_000);
                                        let norm_duration = pcm_24k.len() as f32 / 24_000.0;
                                        write_wav_mono_f32(&wav_path, 24_000, &pcm_24k)?;
                                        let transcript = stt_ref
                                            .as_ref()
                                            .and_then(|s| s.transcribe(&normalized_16k).ok())
                                            .map(|raw| apply_vocabulary(&raw, &vocab).trim().to_string())
                                            .filter(|t| !t.is_empty())
                                            .unwrap_or_default();
                                        Ok(ClonedVoiceProfile {
                                            id: sample_id,
                                            name: sample_name,
                                            wav_path,
                                            transcript,
                                            duration_secs: norm_duration.max(duration_secs.min(12.0)),
                                        })
                                    })();
                                    let _ = ev_tx.blocking_send(VoiceEvent::VoiceSampleRecorded(res));
                                });
                            }
                        }
                        continue;
                    }

                    if let Some(vp_path) = enrolling_speaker.clone() {
                        if is_speech {
                            if enroll_speech_samples == 0 {
                                enroll_audio.extend_from_slice(&pre_roll);
                            }
                            enroll_speech_samples += hop.len();
                            enroll_last_speech_at = Instant::now();
                        }
                        if enroll_speech_samples > 0 {
                            enroll_audio.extend_from_slice(&hop);
                        }
                        let now = Instant::now();
                        let enough_speech = enroll_speech_samples >= 16_000 * 6;
                        let finished_phrase = enroll_speech_samples >= 16_000 * 2
                            && now.duration_since(enroll_last_speech_at)
                                >= Duration::from_millis(1_200);
                        let timed_out =
                            now.duration_since(enroll_started_at) >= Duration::from_secs(14);

                        if enough_speech || finished_phrase || timed_out {
                            enrolling_speaker = None;
                            let audio = std::mem::take(&mut enroll_audio);
                            let speech_len = enroll_speech_samples;
                            enroll_speech_samples = 0;
                            let duration_ms = (speech_len as u64 * 1_000) / 16_000;
                            let _ = events
                                .send(VoiceEvent::PhaseChanged(VoicePhase::Listening))
                                .await;
                            if speech_len < 16_000 {
                                let _ = events
                                    .send(VoiceEvent::SpeakerEnrollmentDone(Err(
                                        "Did not hear enough speech — read the prompt aloud naturally."
                                            .into(),
                                    )))
                                    .await;
                            } else if let Some(sv) = rt.speaker_verifier.clone() {
                                let vp_arc = rt.voiceprint.clone();
                                let stt_ref = rt.stt.clone();
                                let vocab = config.vocabulary.clone();
                                let ev_tx = events.clone();
                                tokio::task::spawn_blocking(move || {
                                    let transcript = stt_ref
                                        .as_ref()
                                        .and_then(|s| s.transcribe(&audio).ok())
                                        .map(|raw| apply_vocabulary(&raw, &vocab).trim().to_string())
                                        .filter(|t| !t.is_empty());
                                    let res = sv.extract(&audio).and_then(|emb| {
                                        let mut guard =
                                            vp_arc.lock().unwrap_or_else(|e| e.into_inner());
                                        let self_similarity =
                                            guard.as_ref().map(|existing| existing.score(&emb));
                                        let profile = guard.get_or_insert_with(
                                            crate::wake_vad_stt::VoiceprintProfile::default,
                                        );
                                        profile.add_sample(emb);
                                        profile.save(&vp_path)?;
                                        Ok(SpeakerEnrollmentReport {
                                            samples: profile.samples.len(),
                                            duration_ms,
                                            self_similarity,
                                            transcript,
                                        })
                                    });
                                    let _ = ev_tx.blocking_send(VoiceEvent::SpeakerEnrollmentDone(
                                        res.map_err(|e| e.to_string()),
                                    ));
                                });
                            }
                        }
                        continue;
                    }

                    if capturing {
                        // Require a clear onset, but keep quieter syllables once underway.
                        if is_speech || (speech_seen && prob >= 0.30) {
                            ending_probe = None;
                            if !speech_seen {
                                // Pre-roll already contains this hop and any queued samples.
                                let end = pre_roll.len().saturating_sub(hop.len() + vad_pcm.len());
                                command_audio.extend_from_slice(&pre_roll[..end]);
                            }
                            speech_seen = true;
                            quiet_samples = 0;
                        } else if speech_seen {
                            quiet_samples += hop.len();
                        }
                        if speech_seen {
                            command_audio.extend_from_slice(&hop);
                        }

                        let now = Instant::now();
                        // Check only the last four seconds once per short pause.
                        // The final transcript always comes from the complete buffer.
                        // Scheduling stalls aren't silence in the microphone stream.
                        let quiet = Duration::from_millis((quiet_samples / 16) as u64);
                        if speech_seen && quiet >= Duration::from_millis(224)
                            && ending_probe.is_none() && config.voice.end_silence_ms > 400
                            && let Some(stt) = rt.stt.clone()
                        {
                            let start = command_audio.len().saturating_sub(4 * 16_000);
                            let tail = command_audio[start..].to_vec();
                            let vocab = config.vocabulary.clone();
                            let (tx, rx) = oneshot::channel();
                            ending_probe = Some(rx);
                            tokio::task::spawn_blocking(move || {
                                if !tx.is_closed() {
                                    let done = stt.transcribe(&tail).is_ok_and(|s| {
                                        let fixed = apply_vocabulary(&s, &vocab);
                                        crate::ending::spoken_ending(&fixed, start == 0).is_some()
                                    });
                                    let _ = tx.send(done);
                                }
                            });
                        }
                        let explicit_end = speech_seen && ending_probe.as_mut()
                            .is_some_and(|rx| matches!(rx.try_recv(), Ok(true)));
                        let grace_expired = !speech_seen
                            && now.duration_since(capture_started_at)
                                >= Duration::from_millis(capture_grace_ms);
                        let end_silence = speech_seen
                            && quiet >= Duration::from_millis(config.voice.end_silence_ms);
                        let max_reached = speech_seen
                            && now.duration_since(capture_started_at)
                                >= Duration::from_millis(config.voice.max_command_ms);

                        if grace_expired {
                            info!("Wake capture expired without detected speech");
                            capturing = false;
                            command_audio.clear();
                            let _ = events
                                .send(VoiceEvent::PhaseChanged(VoicePhase::Listening))
                                .await;
                        } else if explicit_end || end_silence || max_reached {
                            let reason = if explicit_end { "spoken" } else if max_reached { "limit" } else { "silence" };
                            info!(reason, quiet_ms = quiet.as_millis() as u64,
                                audio_ms = command_audio.len() / 16, "Voice capture ended");
                            ending_probe = None;
                            capturing = false;
                            if config.voice.cue_enabled && !playback.is_playing() {
                                playback.push_immediate(&synthesize_cue(
                                    CueKind::CaptureEnd,
                                    config.voice.cue_volume,
                                ));
                            }
                            let audio = std::mem::take(&mut command_audio);
                            let vocab = config.vocabulary.clone();
                            let stt_ref = rt.stt.clone();
                            let ev_tx = events.clone();
                            let _ = events
                                .send(VoiceEvent::PhaseChanged(VoicePhase::Thinking))
                                .await;

                            if let Some(recognizer) = stt_ref {
                                tokio::task::spawn_blocking(move || {
                                    let start = std::time::Instant::now();
                                    match recognizer.transcribe(&audio) {
                                        Ok(raw) => {
                                            let _ = ev_tx.blocking_send(VoiceEvent::TranscriptionTime(
                                                start.elapsed().as_millis() as u64,
                                            ));
                                            let fixed = apply_vocabulary(&raw, &vocab);
                                            let trimmed = fixed.trim().to_string();
                                            if !trimmed.is_empty() {
                                                let _ = ev_tx
                                                    .blocking_send(VoiceEvent::Transcript(trimmed));
                                            } else {
                                                let _ = ev_tx.blocking_send(
                                                    VoiceEvent::PhaseChanged(VoicePhase::Listening),
                                                );
                                            }
                                        }
                                        Err(e) => {
                                            warn!(error = %e, "Parakeet STT error");
                                            let _ = ev_tx.blocking_send(
                                                VoiceEvent::PhaseChanged(VoicePhase::Listening),
                                            );
                                        }
                                    }
                                });
                            } else {
                                let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Listening)).await;
                            }
                        }
                    } else if config.ambient.mode.is_ambient() {
                        // Ambient continuous segmentation (runs alongside wake word without stealing it).
                        let echo_quiet = !playback.is_playing()
                            && last_playback_ended_at
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .map_or(true, |t| t.elapsed() >= Duration::from_millis(450));

                        if !echo_quiet {
                            if ambient_recording {
                                ambient_recording = false;
                                ambient_speech_samples = 0;
                                ambient_audio.clear();
                            }
                            continue;
                        }

                        let ambient_speech = prob >= 0.50;
                        if ambient_speech {
                            if !ambient_recording {
                                ambient_recording = true;
                                ambient_speech_samples = 0;
                                ambient_audio.clear();
                                ambient_audio.extend_from_slice(&pre_roll);
                            }
                            ambient_speech_samples += hop.len();
                            ambient_last_speech_at = Instant::now();
                            ambient_audio.extend_from_slice(&hop);
                        } else if ambient_recording {
                            ambient_audio.extend_from_slice(&hop);
                            let silence_done = ambient_last_speech_at.elapsed()
                                >= Duration::from_millis(config.ambient.ambient_end_silence_ms);
                            let max_samples =
                                (config.ambient.ambient_max_turn_secs as usize) * 16_000;
                            let max_done = ambient_audio.len() >= max_samples;
                            if silence_done || max_done {
                                ambient_recording = false;
                                let audio = std::mem::take(&mut ambient_audio);
                                let speech_samples = ambient_speech_samples;
                                ambient_speech_samples = 0;

                                // Ignore tiny coughs / clicks (< 350 ms of actual speech).
                                if speech_samples >= 5_600 {
                                    let duration_ms = (speech_samples as u64 * 1_000) / 16_000;
                                    let vocab = config.vocabulary.clone();
                                    let stt_ref = rt.stt.clone();
                                    let sv_ref = rt.speaker_verifier.clone();
                                    let vp_arc = rt.voiceprint.clone();
                                    let ev_tx = events.clone();

                                    if let Some(recognizer) = stt_ref {
                                        tokio::task::spawn_blocking(move || {
                                            let speaker_score = sv_ref.as_ref().and_then(|sv| {
                                                let vp = vp_arc
                                                    .lock()
                                                    .unwrap_or_else(|e| e.into_inner())
                                                    .clone()?;
                                                let emb = sv.extract(&audio).ok()?;
                                                Some(vp.score(&emb))
                                            });
                                            let start = std::time::Instant::now();
                                            if let Ok(raw) = recognizer.transcribe(&audio) {
                                                let _ = ev_tx.blocking_send(VoiceEvent::TranscriptionTime(
                                                    start.elapsed().as_millis() as u64,
                                                ));
                                                let fixed = apply_vocabulary(&raw, &vocab);
                                                let trimmed = fixed.trim().to_string();
                                                if !trimmed.is_empty() {
                                                    let _ = ev_tx.blocking_send(
                                                        VoiceEvent::AmbientUtterance {
                                                            transcript: trimmed,
                                                            speaker_score,
                                                            duration_ms,
                                                        },
                                                    );
                                                }
                                            }
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Some(spk_samples) = spk_cap_rx.recv() => {
                if muted
                    || !listening
                    || !config.ambient.mode.is_ambient()
                    || !config.ambient.capture_speaker_context
                    || enrolling_speaker.is_some()
                {
                    if spk_recording {
                        spk_recording = false;
                        spk_speech_samples = 0;
                        spk_audio.clear();
                    }
                    continue;
                }

                // Never transcribe Kova's own Orpheus TTS playback into [Speaker] context!
                let self_quiet = !playback.is_playing()
                    && last_playback_ended_at
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .map_or(true, |t| t.elapsed() >= Duration::from_millis(500));
                if !self_quiet {
                    if spk_recording {
                        spk_recording = false;
                        spk_speech_samples = 0;
                        spk_audio.clear();
                    }
                    spk_pre_roll.clear();
                    spk_vad_pcm.clear();
                    continue;
                }

                spk_pre_roll.extend_from_slice(&spk_samples);
                if spk_pre_roll.len() > 6400 {
                    let excess = spk_pre_roll.len() - 6400;
                    spk_pre_roll.drain(..excess);
                }

                spk_vad_pcm.extend_from_slice(&spk_samples);
                #[cfg(feature = "onnx")]
                while spk_vad_pcm.len() >= crate::wake_vad_stt::SileroVad::HOP_SAMPLES {
                    let hop: Vec<f32> = spk_vad_pcm
                        .drain(..crate::wake_vad_stt::SileroVad::HOP_SAMPLES)
                        .collect();
                    let prob = rt
                        .speaker_vad
                        .as_mut()
                        .and_then(|v| v.probability(&hop).ok())
                        .unwrap_or(0.0);
                    if prob >= 0.55 {
                        if !spk_recording {
                            spk_recording = true;
                            spk_speech_samples = 0;
                            spk_audio.clear();
                            spk_audio.extend_from_slice(&spk_pre_roll);
                        }
                        spk_speech_samples += hop.len();
                        spk_last_speech_at = Instant::now();
                        spk_audio.extend_from_slice(&hop);
                    } else if spk_recording {
                        spk_audio.extend_from_slice(&hop);
                        let silence_done =
                            spk_last_speech_at.elapsed() >= Duration::from_millis(1_100);
                        let max_done = spk_audio.len() >= 16_000 * 20;
                        if silence_done || max_done {
                            spk_recording = false;
                            let audio = std::mem::take(&mut spk_audio);
                            let speech_samples = spk_speech_samples;
                            spk_speech_samples = 0;
                            // Ignore brief game SFX / UI clicks (< 450 ms of speech).
                            if speech_samples >= 7_200 {
                                let duration_ms = (speech_samples as u64 * 1_000) / 16_000;
                                let vocab = config.vocabulary.clone();
                                let stt_ref = rt.stt.clone();
                                let ev_tx = events.clone();
                                if let Some(recognizer) = stt_ref {
                                    tokio::task::spawn_blocking(move || {
                                        if let Ok(raw) = recognizer.transcribe(&audio) {
                                            let fixed = apply_vocabulary(&raw, &vocab);
                                            let trimmed = fixed.trim().to_string();
                                            if !trimmed.is_empty() {
                                                let _ = ev_tx.blocking_send(
                                                    VoiceEvent::SpeakerUtterance {
                                                        transcript: trimmed,
                                                        duration_ms,
                                                    },
                                                );
                                            }
                                        }
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
