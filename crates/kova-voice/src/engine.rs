#[cfg(all(unix, feature = "pipewire"))]
use crate::{capture::PipeWireCapture as Capture, playback::PipeWirePlayback as Playback};
#[cfg(windows)]
use crate::wasapi::{Capture, Playback};
use std::path::PathBuf;
use kova_core::dictation::{Mode, Action};
use crate::dictation::{Capture as Dictation, PartialFormatter};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::{Duration, Instant};

use kova_core::{
    KovaConfig, KovaPaths, ListeningMode, ModelAssetStatus, SubsystemHealth, TtsBackendKind,
    VoicePhase, WakeWordEngine, apply_vocabulary, inspect_model_catalog, load_token,
};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::cue::{CueKind, synthesize_cue};
use crate::error::VoiceError;
use crate::http_tts::RemoteOpenAiTts;
use crate::playback::{AudioSink, PlaybackBuffer};
use crate::tts::{SpeakRequest, TtsEngine, read_wav_mono_f32, resample_linear};

// Start recording immediately. Only speaker muting waits for the cue to
// reach the output callback and for the last device buffer to play.
struct StartCue {
    next: Instant,
    limit: Instant,
    drained: bool,
}

impl StartCue {
    fn play(playback: &PlaybackBuffer, volume: u8) -> Option<Self> {
        let samples = synthesize_cue(CueKind::CaptureStart, volume);
        if samples.is_empty() {
            return None;
        }
        playback.push_immediate(&samples);
        let now = Instant::now();
        Some(Self {
            next: now + Duration::from_secs_f64(
                samples.len() as f64 / crate::cue::PLAYBACK_SAMPLE_RATE as f64,
            ),
            limit: now + Duration::from_secs(1),
            drained: false,
        })
    }

    fn waiting(&mut self, playback: &PlaybackBuffer, now: Instant) -> bool {
        if now < self.next {
            return true;
        }
        if self.drained || now >= self.limit {
            return false;
        }
        self.drained = !playback.cue_pending();
        self.next = self.limit.min(now + Duration::from_millis(if self.drained { 90 } else { 10 }));
        true
    }
}

#[test]
fn mute_waits_for_both_tones_and_output_latency_but_not_a_stalled_device() {
    let playback = PlaybackBuffer::new();
    assert!(StartCue::play(&playback, 0).is_none());
    let mut cue = StartCue::play(&playback, 50).unwrap();
    let duration = cue.next;
    let mut audio = vec![0.; synthesize_cue(CueKind::CaptureStart, 50).len()];
    let last = audio.len() - 1;
    playback.read_into(&mut audio[..last]);
    assert!(cue.waiting(&playback, duration));
    playback.read_into(&mut audio[last..]);
    assert_eq!(audio, synthesize_cue(CueKind::CaptureStart, 50));
    let drained = cue.next;
    assert!(cue.waiting(&playback, drained));
    assert!(cue.waiting(&playback, drained + Duration::from_millis(89)));
    assert!(!cue.waiting(&playback, drained + Duration::from_millis(90)));
    let mut stalled = StartCue::play(&playback, 50).unwrap();
    assert!(!stalled.waiting(&playback, stalled.limit));
}

#[derive(Debug, Clone)]
pub struct SpeakerEnrollmentReport {
    pub samples: usize,
    pub duration_ms: u64,
    pub self_similarity: Option<f32>,
    pub transcript: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FinishedDictation {
    pub text: String,
    pub send: bool,
    /// Byte offset of the single line break inserted by Kova, if any.
    pub signature_break: Option<usize>,
}

/// Audio backends send untagged frames. Quarantine the frame in hand, the
/// queue and one producer frame, then wait for the entire 500 ms pre-roll
/// (including partial VAD and wake frames) to turn over before tagging text.
#[derive(Default)]
struct CaptureConsent {
    origin: crate::support::Origin,
    queued: usize,
    fresh: usize,
    ready: bool,
}

impl CaptureConsent {
    fn frame(&mut self, origin: crate::support::Origin, queued: usize, len: usize) -> crate::support::Origin {
        if self.origin != origin {
            *self = Self { origin, queued: queued + 1, ..Default::default() };
            return Default::default();
        }
        if self.queued > 0 {
            self.queued -= 1;
            return Default::default();
        }
        self.ready = self.fresh >= 8_000;
        self.fresh = self.fresh.saturating_add(len);
        self.ready()
    }

    fn ready(&self) -> crate::support::Origin {
        if self.ready { self.origin } else { Default::default() }
    }
}

#[cfg(test)]
#[test]
fn queued_frames_and_mixed_preroll_have_no_consent() {
    let mut consent = CaptureConsent::default();
    let origin = crate::support::origin();
    assert_ne!(origin, Default::default());
    for _ in 0..4 {
        assert_eq!(consent.frame(origin, 2, 4096), Default::default());
    }
    assert_eq!(consent.frame(origin, 0, 8000), Default::default());
    assert_eq!(consent.ready(), Default::default());
    consent.frame(origin, 0, 512);
    assert_eq!(consent.ready(), origin);
    consent.frame(Default::default(), 0, 512);
    assert_eq!(consent.ready(), Default::default());
}

#[derive(Debug, Clone)]
pub enum VoiceEvent {
    Dictating {
        test: bool,
        origin: crate::support::Origin,
    },
    DictationPreview(String),
    AssistantPreview(String),
    DictationDone(Result<FinishedDictation, &'static str>),
    TranscriptionTime(u64),
    PhaseChanged(VoicePhase),
    Transcript(String, tokio::sync::watch::Receiver<()>, crate::support::Origin),
    SetupTranscript(String),
    AmbientUtterance {
        origin: crate::support::Origin,
        transcript: String,
        speaker_score: Option<f32>,
        duration_ms: u64,
        dictation_started: tokio::sync::watch::Receiver<()>,
    },
    SpeakerUtterance {
        transcript: String,
        duration_ms: u64,
    },
    PlaybackFinished,
    PlaybackInterrupted,
    SpeechStopRequested {
        phrase: String,
        draft: Option<String>,
    },
    SpeakerEnrollmentDone(Result<SpeakerEnrollmentReport, String>),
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
    LocalRead,
    Reply,
    Notice,
    Preview,
}

impl SpeechPurpose {
    fn temporary_engine(self, cfg: &KovaConfig) -> Option<Box<KovaConfig>> {
        (matches!(self, Self::Preview | Self::LocalRead) && !cfg.output_mode.speaks_aloud())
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DictationCapture {
    None,
    Test,
    Real,
}

enum PartialText {
    Dictation(String),
    Assistant(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SpeakerCaptureState {
    capturing: bool,
    speech_seen: bool,
    dictation: DictationCapture,
    enrolling: bool,
    listening: bool,
    muted: bool,
}

/// Mute desktop speakers only for actual, opt-in speech capture.
/// Assistant capture waits for speech onset; intentional dictation stays muted
/// from accepted start across pauses/chunks until finish or cancel.
fn speakers_should_mute(cfg: &KovaConfig, state: SpeakerCaptureState) -> bool {
    state.active(cfg.mute_speakers_assistant, cfg.mute_speakers_dictation)
}

impl SpeakerCaptureState {
    fn pause_media(self, cfg: &KovaConfig) -> bool {
        self.active(cfg.pause_media_assistant, cfg.pause_media_dictation)
    }

    fn active(self, assistant: bool, dictation: bool) -> bool {
        if self.muted || !self.listening || self.enrolling || !self.capturing {
            return false;
        }
        match self.dictation {
            DictationCapture::Real => dictation,
            DictationCapture::Test => false,
            DictationCapture::None => self.speech_seen && assistant,
        }
    }
}

#[test]
fn media_pause_and_mute_are_independent_for_each_capture() {
    let mut cfg = KovaConfig::default();
    let assistant = SpeakerCaptureState {
        capturing: true, listening: true, speech_seen: true,
        dictation: DictationCapture::None, enrolling: false, muted: false,
    };
    let dictation = SpeakerCaptureState {
        dictation: DictationCapture::Real, speech_seen: false, ..assistant
    };
    for bits in 0..16 {
        cfg.pause_media_assistant = bits & 1 != 0;
        cfg.pause_media_dictation = bits & 2 != 0;
        cfg.mute_speakers_assistant = bits & 4 != 0;
        cfg.mute_speakers_dictation = bits & 8 != 0;
        assert_eq!(assistant.pause_media(&cfg), bits & 1 != 0);
        assert_eq!(dictation.pause_media(&cfg), bits & 2 != 0);
        assert_eq!(speakers_should_mute(&cfg, assistant), bits & 4 != 0);
        assert_eq!(speakers_should_mute(&cfg, dictation), bits & 8 != 0);
        for inactive in [
            SpeakerCaptureState { speech_seen: false, ..assistant },
            SpeakerCaptureState { capturing: false, ..dictation },
            SpeakerCaptureState { dictation: DictationCapture::Test, ..dictation },
        ] {
            assert!(!inactive.pause_media(&cfg));
        }
    }
}

#[test]
fn speaker_muting_stays_off_unless_speech_capture_is_opted_in() {
    let mut cfg = KovaConfig::default();
    let assistant = SpeakerCaptureState {
        capturing: true,
        speech_seen: true,
        dictation: DictationCapture::None,
        enrolling: false,
        listening: true,
        muted: false,
    };
    let dictation = SpeakerCaptureState {
        dictation: DictationCapture::Real,
        speech_seen: false,
        ..assistant
    };

    // Independent switches; both default off.
    assert!(!speakers_should_mute(&cfg, assistant));
    assert!(!speakers_should_mute(&cfg, dictation));

    cfg.mute_speakers_assistant = true;
    assert!(speakers_should_mute(&cfg, assistant));
    assert!(!speakers_should_mute(&cfg, dictation));

    cfg.mute_speakers_assistant = false;
    cfg.mute_speakers_dictation = true;
    assert!(!speakers_should_mute(&cfg, assistant));
    assert!(speakers_should_mute(&cfg, dictation));

    cfg.mute_speakers_assistant = true;
    assert!(speakers_should_mute(&cfg, assistant));
    assert!(speakers_should_mute(&cfg, dictation));
}

#[test]
fn real_dictation_mutes_from_accepted_start_across_pauses_and_chunks() {
    let mut cfg = KovaConfig::default();
    cfg.mute_speakers_assistant = true;
    cfg.mute_speakers_dictation = true;
    let dictation = SpeakerCaptureState {
        capturing: true,
        speech_seen: true,
        dictation: DictationCapture::Real,
        enrolling: false,
        listening: true,
        muted: false,
    };
    assert!(speakers_should_mute(&cfg, dictation));
    // Before speech and during continuous pauses/chunks.
    assert!(speakers_should_mute(
        &cfg,
        SpeakerCaptureState {
            speech_seen: false,
            ..dictation
        }
    ));
    // Assistant still waits for speech onset.
    let assistant = SpeakerCaptureState {
        dictation: DictationCapture::None,
        ..dictation
    };
    assert!(speakers_should_mute(&cfg, assistant));
    assert!(!speakers_should_mute(
        &cfg,
        SpeakerCaptureState {
            speech_seen: false,
            ..assistant
        }
    ));
    // Finishing/canceling releases (lifecycle ends), not falls back to assistant.
    cfg.mute_speakers_assistant = true;
    cfg.mute_speakers_dictation = true;
    assert!(!speakers_should_mute(
        &cfg,
        SpeakerCaptureState {
            capturing: false,
            speech_seen: true,
            dictation: DictationCapture::None,
            enrolling: false,
            listening: true,
            muted: false,
        }
    ));
}

#[test]
fn speaker_muting_excludes_idle_waiting_testing_enrollment_and_playback() {
    let mut cfg = KovaConfig::default();
    cfg.mute_speakers_assistant = true;
    cfg.mute_speakers_dictation = true;
    let active_assistant = SpeakerCaptureState {
        capturing: true,
        speech_seen: true,
        dictation: DictationCapture::None,
        enrolling: false,
        listening: true,
        muted: false,
    };
    let active_dictation = SpeakerCaptureState {
        dictation: DictationCapture::Real,
        speech_seen: false,
        ..active_assistant
    };
    assert!(speakers_should_mute(&cfg, active_assistant));
    assert!(speakers_should_mute(&cfg, active_dictation));

    // No capture: idle/listening, transcription, playback, follow-up wait.
    for active in [active_assistant, active_dictation] {
        assert!(!speakers_should_mute(
            &cfg,
            SpeakerCaptureState {
                capturing: false,
                ..active
            }
        ));
        assert!(!speakers_should_mute(
            &cfg,
            SpeakerCaptureState {
                enrolling: true,
                ..active
            }
        ));
        assert!(!speakers_should_mute(
            &cfg,
            SpeakerCaptureState {
                listening: false,
                ..active
            }
        ));
        assert!(!speakers_should_mute(
            &cfg,
            SpeakerCaptureState {
                muted: true,
                ..active
            }
        ));
    }
    // Assistant waiting for speech onset stays unmuted.
    assert!(!speakers_should_mute(
        &cfg,
        SpeakerCaptureState {
            speech_seen: false,
            ..active_assistant
        }
    ));
    // Test dictation is never real dictation.
    assert!(!speakers_should_mute(
        &cfg,
        SpeakerCaptureState {
            dictation: DictationCapture::Test,
            speech_seen: true,
            ..active_dictation
        }
    ));
}

#[test]
fn disabling_speaker_muting_releases_an_active_capture() {
    let mut cfg = KovaConfig::default();
    cfg.mute_speakers_assistant = true;
    cfg.mute_speakers_dictation = true;
    let assistant = SpeakerCaptureState {
        capturing: true,
        speech_seen: true,
        dictation: DictationCapture::None,
        enrolling: false,
        listening: true,
        muted: false,
    };
    let dictation = SpeakerCaptureState {
        dictation: DictationCapture::Real,
        speech_seen: false,
        ..assistant
    };
    assert!(speakers_should_mute(&cfg, assistant));
    assert!(speakers_should_mute(&cfg, dictation));
    cfg.mute_speakers_assistant = false;
    assert!(!speakers_should_mute(&cfg, assistant));
    assert!(speakers_should_mute(&cfg, dictation));
    cfg.mute_speakers_dictation = false;
    assert!(!speakers_should_mute(&cfg, dictation));
}

enum VoiceCmd {
    #[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
    Fixture(Vec<f32>),
    SetListening(bool),
    SetMuted(bool),
    ListenNow,
    CancelCapture,
    Dictation(Action),
    Speak {
        epoch: u64,
        #[cfg(any(windows, feature = "pipewire", test))]
        output: Option<crate::playback::recovery::OutputTicket>,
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
    TranscribeWav {
        wav_path: PathBuf,
        reply: oneshot::Sender<Result<String, String>>,
    },
    ReloadTts,
    UnloadModels,
    ReloadModels,
    Shutdown(oneshot::Sender<()>),
}

#[derive(Clone)]
pub struct VoiceHandle {
    input_peak: Arc<AtomicU32>,
    tx: mpsc::Sender<VoiceCmd>,
    playback: PlaybackBuffer,
    tts_cancel: Arc<AtomicBool>,
}

#[tokio::test]
async fn recovery_cannot_retarget_reserved_or_offline_speech() {
    let (tx, mut rx) = mpsc::channel(1);
    let voice = VoiceHandle {
        input_peak: Arc::default(),
        tx,
        playback: PlaybackBuffer::new(),
        tts_cancel: Arc::new(AtomicBool::new(false)),
    };
    let generation = Arc::new(std::sync::atomic::AtomicU64::new(2));
    voice.playback.bind_output(generation.clone());
    let stale = voice.speak("old".into(), false);
    generation.store(3, Ordering::SeqCst);
    let offline = voice.preview("offline".into());
    generation.store(4, Ordering::SeqCst);
    let fresh = voice.speak("new".into(), false);
    let inspect = async {
        for _ in 0..3 {
            let Some(VoiceCmd::Speak { output, text, done, .. }) = rx.recv().await else { panic!() };
            if text == "offline" {
                assert!(output.is_none());
            } else {
                assert!(output.is_some());
            }
            let valid = output.is_some_and(|ticket| ticket.valid());
            assert_eq!(valid, text == "new");
            done.unwrap().send(if valid { Ok(()) } else { Err("offline".into()) }).unwrap();
        }
    };
    let (stale, offline, fresh, ()) = tokio::join!(stale, offline, fresh, inspect);
    assert!(stale.is_err() && offline.is_err() && fresh.is_ok());
}

#[tokio::test]
async fn dismissal_invalidates_a_reply_before_first_poll() {
    let (tx, mut rx) = mpsc::channel(1);
    let voice = VoiceHandle {
        input_peak: Arc::default(),
        tx,
        playback: PlaybackBuffer::new(),
        tts_cancel: Arc::new(AtomicBool::new(false)),
    };
    let reply = voice.speak("late".into(), false);
    voice.cancel_speech();
    let inspect = async {
        let Some(VoiceCmd::Speak { epoch, done, .. }) = rx.recv().await else { panic!() };
        assert_ne!(epoch, voice.playback.epoch());
        done.unwrap().send(Err("cancelled".into())).unwrap();
    };
    let (result, ()) = tokio::join!(reply, inspect);
    assert!(result.is_err());
}

impl VoiceHandle {
    pub fn take_levels(&self) -> (f32, f32) {
        (f32::from_bits(self.input_peak.swap(0, Ordering::Relaxed)), self.playback.take_output_peak())
    }

    pub fn spawn(config: KovaConfig, events: mpsc::Sender<VoiceEvent>) -> Self {
        Self::spawn_with_mute(config, events, false)
    }

    pub fn spawn_with_mute(
        config: KovaConfig,
        events: mpsc::Sender<VoiceEvent>,
        muted: bool,
    ) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let playback = PlaybackBuffer::new();
        let tts_cancel = Arc::new(AtomicBool::new(false));
        let handle = Self {
            input_peak: Arc::default(),
            tx,
            playback: playback.clone(),
            tts_cancel: tts_cancel.clone(),
        };
        tokio::spawn(run_voice_actor(config, rx, events, playback, tts_cancel, muted, handle.input_peak.clone()));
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

    pub async fn cancel_capture(&self) {
        let _ = self.tx.send(VoiceCmd::CancelCapture).await;
    }

    pub async fn dictate(&self, action: Action) {
        let _ = self.tx.send(VoiceCmd::Dictation(action)).await;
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
        self.playback.interrupt(&self.tts_cancel);
    }

    pub fn speak(&self, text: String, polite: bool) -> impl std::future::Future<Output = Result<(), String>> + '_ {
        self.play_speech(text, polite, SpeechPurpose::Reply)
    }

    /// Local status notices aren't conversation turns and never invite a reply.
    pub fn speak_notice(&self, text: String) -> impl std::future::Future<Output = Result<(), String>> + '_ {
        self.play_speech(text, true, SpeechPurpose::Notice)
    }

    pub fn preview(&self, text: String) -> impl std::future::Future<Output = Result<(), String>> + '_ {
        self.play_speech(text, false, SpeechPurpose::Preview)
    }

    pub fn read_local(&self, text: String) -> impl std::future::Future<Output = Result<(), String>> + '_ {
        self.play_speech(text, false, SpeechPurpose::LocalRead)
    }

    fn play_speech(
        &self,
        text: String,
        polite: bool,
        purpose: SpeechPurpose,
    ) -> impl std::future::Future<Output = Result<(), String>> + '_ {
        // Reserve both before the first poll or a wait for actor queue space.
        let epoch = self.playback.epoch();
        #[cfg(any(windows, feature = "pipewire", test))]
        let output = self.playback.reserve_output();
        async move {
            let (done_tx, done_rx) = oneshot::channel();
            self.tx.send(VoiceCmd::Speak {
                epoch,
                #[cfg(any(windows, feature = "pipewire", test))]
                output,
                text,
                polite,
                purpose,
                done: Some(done_tx),
            })
            .await
            .map_err(|_| "voice actor stopped".to_string())?;
            done_rx.await.unwrap_or_else(|_| Err("speech cancelled".into()))
        }
    }

    pub async fn shutdown(&self) {
        self.cancel_speech();
        let (done_tx, done_rx) = oneshot::channel();
        if self.tx.send(VoiceCmd::Shutdown(done_tx)).await.is_err() {
            return;
        }
        // The actor drops AudioControl before acknowledging; its restore wait is
        // bounded, and this outer bound keeps shutdown from hanging.
        let _ = tokio::time::timeout(Duration::from_secs(6), done_rx).await;
    }
}

/// Inspects the full Kova downloadable model catalog against `cfg.tts.models_dir`.
pub fn inspect_models(cfg: &KovaConfig) -> Vec<ModelAssetStatus> {
    inspect_model_catalog(&cfg.tts.models_dir)
}

struct SpeechJob {
    epoch: u64,
    #[cfg(any(windows, feature = "pipewire"))]
    output: crate::playback::recovery::OutputTicket,
    req: SpeakRequest,
    polite: bool,
    purpose: SpeechPurpose,
    temporary_engine: Option<Box<KovaConfig>>,
    done: Option<oneshot::Sender<Result<(), String>>>,
}

pub fn build_speak_request(cfg: &KovaConfig, text: String) -> Result<SpeakRequest, String> {
    let mut req = SpeakRequest::simple(text, cfg.tts.voice.clone(), cfg.tts.expressive);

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
        TtsBackendKind::RemoteOpenAi => {
            req.voice = cfg.tts.remote_voice.clone();
            req.speed = cfg.tts.remote_speed;
            req.expressive = cfg.tts.expressive;
        }
    }
    Ok(req)
}

/// Drops any currently active TTS engine (freeing GPU VRAM) and loads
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

    initialize_backend(cfg, tts_engine)
}

pub fn load_render_engine(cfg: &KovaConfig) -> Result<Arc<dyn TtsEngine>, String> {
    let slot = Arc::new(Mutex::new(None));
    let (health, _) = initialize_backend(cfg, &slot);
    slot.lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or(health.detail)
}

fn initialize_backend(
    cfg: &KovaConfig,
    tts_engine: &Arc<Mutex<Option<Arc<dyn TtsEngine>>>>,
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
    #[cfg(any(windows, feature = "pipewire"))]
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
    stt: Option<Arc<crate::stt::Recognizer>>,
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
        let stream = if cfg.voice.echo_cancel {
            Capture::spawn_with_aec(cfg.voice.input_device.clone(), cap_tx, cfg.voice.output_device.clone())
        } else {
            Capture::spawn(cfg.voice.input_device.clone(), cap_tx)
        };
        #[cfg(unix)]
        let stream = if cfg.voice.echo_cancel {
            let conf_path = KovaPaths::resolve().aec_config_file();
            match crate::capture::PipeWireAec::spawn(
                &conf_path,
                cfg.voice.input_device.as_deref(),
                cfg.voice.output_device.as_deref(),
            ) {
                Ok(mut aec) => match Capture::spawn_with_aec(
                    cfg.voice.input_device.clone(),
                    &aec,
                    cap_tx,
                ) {
                    Ok(cap) => {
                        info!(
                            source = crate::capture::PipeWireAec::SOURCE_NODE_NAME,
                            "Microphone ready after requesting PipeWire echo cancellation"
                        );
                        self.pw_aec = Some(aec);
                        Ok(cap)
                    }
                    Err(e) => {
                        aec.shutdown();
                        Err(e)
                    }
                },
                Err(e) => {
                    warn!(error = %e, "PipeWire WebRTC AEC failed to start; falling back to raw mic");
                    Capture::spawn(cfg.voice.input_device.clone(), cap_tx)
                }
            }
        } else {
            Capture::spawn(cfg.voice.input_device.clone(), cap_tx)
        };

        match stream {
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
                match crate::wake_vad_stt::SherpaKwsDetector::load_wake(
                    &cfg.voice.kws_model_dir,
                    &wake_keywords(cfg),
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
        match crate::wake_vad_stt::SherpaKwsDetector::load_dismissals(&cfg.voice) {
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

    #[cfg(feature = "onnx")]
    fn load_stt(&mut self, cfg: &KovaConfig) -> Result<(), VoiceError> {
        let requested = cfg.voice.stt_model;
        let effective = requested.effective();
        if effective != requested {
            warn!(
                selected = requested.id(),
                fallback = effective.id(),
                "Selected speech recognition model is unavailable in this build; using fallback"
            );
        }
        let stt = crate::stt::Recognizer::load(cfg)?;
        self.stt = Some(Arc::new(stt));
        Ok(())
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
            match self.load_stt(cfg) {
                Ok(()) => {
                    loaded_any = true;
                }
                Err(e) => {
                    voice_health = recognition_health(cfg, &e, self.stt.is_some());
                }
            }
            // Shared by the independent wake and ambient filters.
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
                match Playback::spawn_managed(
                    playback.clone(),
                    cfg.voice.output_device.clone(),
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

// The response window starts when playback ends. A stalled microphone must
// never start a fresh window when the device comes back.
#[derive(Clone, Copy)]
struct FollowUp {
    ended: Instant,
    window: Duration,
}

impl FollowUp {
    fn begin(pre_roll: &mut Vec<f32>, vad_pcm: &mut Vec<f32>) {
        // The 500 ms pre-roll outlives the 400 ms echo delay. Never seed
        // the next transcription with the end of our own spoken reply.
        pre_roll.clear();
        vad_pcm.clear();
    }

    fn ready(self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.ended);
        elapsed >= Duration::from_millis(400) && elapsed < self.window
    }
}

#[test]
fn follow_up_includes_echo_delay_and_expires_during_device_loss() {
    let mut pre_roll = vec![0.5; 8000];
    let mut vad = vec![0.5; 300];
    FollowUp::begin(&mut pre_roll, &mut vad);
    pre_roll.extend_from_slice(&[0.1; 512]);
    assert_eq!(pre_roll, [0.1; 512]);
    assert!(vad.is_empty());
    let ended = Instant::now();
    let arm = FollowUp {
        ended,
        window: Duration::from_secs(4),
    };
    for ms in [0, 399, 400, 3999, 4000, 60000] {
        assert_eq!(
            arm.ready(ended + Duration::from_millis(ms)),
            (400..4000).contains(&ms)
        );
    }
}

#[cfg(not(any(windows, feature = "pipewire", feature = "onnx")))]
#[tokio::test]
async fn capture_expires_even_when_no_microphone_frames_arrive() {
    let mut cfg = KovaConfig::default();
    cfg.output_mode = kova_core::OutputMode::ChatOnly;
    cfg.voice.cue_enabled = false;
    cfg.voice.wake_grace_ms = 100;
    let (tx, mut rx) = mpsc::channel(16);
    let handle = VoiceHandle::spawn(cfg, tx);
    handle.listen_now().await;
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut started = None;
        while let Some(event) = rx.recv().await {
            match event {
                VoiceEvent::PhaseChanged(VoicePhase::Capturing) => started = Some(Instant::now()),
                VoiceEvent::PhaseChanged(VoicePhase::Listening) if started.is_some() => {
                    assert!(started.unwrap().elapsed() >= Duration::from_millis(100));
                    return;
                }
                _ => {}
            }
        }
        panic!("actor shut down during capture");
    })
    .await
    .unwrap();
    handle.shutdown().await;
}

#[cfg(feature = "onnx")]
fn wake_keywords(cfg: &KovaConfig) -> String {
    let mut phrases = crate::ending::wake_keywords(&cfg.voice.wake_phrases);
    if cfg.dictation.start_by_voice {
        for phrase in cfg.dictation.starts() {
            phrases.push_str(", ");
            phrases.push_str(&phrase);
        }
    }
    phrases
}

fn local_config(cfg: &mut KovaConfig) {
    if cfg.dictation.mode == Mode::Dictation {
        cfg.ambient.mode = ListeningMode::WakeWord;
        cfg.output_mode = kova_core::OutputMode::ChatOnly;
    }
    // During setup only the completion phrase can receive wake-word audio.
    if cfg.panel.setup_pending {
        cfg.dictation.mode = Mode::Assistant;
        cfg.dictation.start_by_voice = false;
        cfg.ambient.mode = ListeningMode::WakeWord;
    }
}

#[cfg(feature = "onnx")]
fn recognition_health(
    cfg: &KovaConfig,
    error: impl std::fmt::Display,
    retained: bool,
) -> SubsystemHealth {
    let requested = cfg.voice.stt_model;
    let effective = requested.effective();
    let error = error.to_string();
    let detail = if requested != effective {
        format!(
            "{} is unavailable in this build; {} could not start: {error}",
            requested.label(),
            effective.label()
        )
    } else {
        error
    };
    if retained {
        SubsystemHealth::issue(format!(
            "Speech recognition: {detail}. Previous model retained."
        ))
    } else {
        SubsystemHealth::issue(format!("Speech recognition: {detail}"))
    }
}

#[test]
fn setup_limits_voice_until_the_saved_mode_is_restored() {
    let mut saved = KovaConfig::default();
    saved.dictation.mode = Mode::Both;
    saved.dictation.start_by_voice = true;
    saved.ambient.mode = ListeningMode::AmbientLive;
    let mut pending = saved.clone();
    pending.panel.setup_pending = true;
    local_config(&mut pending);
    assert_eq!(pending.dictation.mode, Mode::Assistant);
    assert!(!pending.dictation.start_by_voice);
    assert_eq!(pending.ambient.mode, ListeningMode::WakeWord);
    local_config(&mut saved);
    assert_eq!(saved.dictation.mode, Mode::Both);
    assert!(saved.dictation.start_by_voice);
    assert_eq!(saved.ambient.mode, ListeningMode::AmbientLive);
}

#[cfg(feature = "onnx")]
#[test]
fn recognition_health_reports_fallback_and_retention_truthfully() {
    use kova_core::config::SttModel;
    let mut cfg = KovaConfig::default();
    for model in SttModel::ALL {
        cfg.voice.stt_model = model;
        assert_eq!(cfg.voice.stt_model.effective(), model.effective());
        let missing = recognition_health(&cfg, "missing model", false);
        assert!(!missing.detail.contains("retained"));
        let kept = recognition_health(&cfg, "missing model", true);
        assert!(kept.detail.contains("Previous model retained."));
    }
    if let Some(unavailable) = SttModel::ALL.into_iter().find(|&model| !model.available()) {
        cfg.voice.stt_model = unavailable;
        let failed = recognition_health(&cfg, "missing model", false);
        assert!(failed.detail.contains(unavailable.label()));
        assert!(failed.detail.contains(SttModel::Sherpa.label()));
        assert!(!failed.detail.contains("retained"));
    }
}

#[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
#[tokio::test]
#[ignore = "requires KOVA_START_FIXTURE and KOVA_DICTATION_FIXTURE"]
async fn audio_direct_dictation_bypasses_assistant() {
    let mut samples = vec![0.; 8000];
    for name in ["KOVA_START_FIXTURE", "KOVA_DICTATION_FIXTURE"] {
        let path = PathBuf::from(std::env::var_os(name).unwrap());
        let (rate, pcm) = read_wav_mono_f32(&path).unwrap();
        samples.extend(resample_linear(&pcm, rate, 16000));
        samples.resize(samples.len() + 24000, 0.);
    }
    for (mode, listening) in [
        (Mode::Assistant, ListeningMode::WakeWord),
        (Mode::Both, ListeningMode::WakeWord),
        (Mode::Both, ListeningMode::WakeWordFollowUp),
        (Mode::Both, ListeningMode::AmbientLive),
    ] {
        let mut cfg = KovaConfig::default();
        cfg.dictation.mode = mode;
        cfg.dictation.start_by_voice = true;
        cfg.voice.wake_engine = WakeWordEngine::SherpaKws;
        cfg.ambient.mode = listening;
        cfg.output_mode = kova_core::OutputMode::ChatOnly;
        let (tx, mut rx) = mpsc::channel(64);
        let voice = VoiceHandle::spawn(cfg, tx);
        voice.tx.send(VoiceCmd::Fixture(samples.clone())).await.unwrap();
        tokio::time::timeout(Duration::from_secs(15 + samples.len() as u64 / 16000), async {
            let mut started = false;
            let mut previous = String::new();
            let mut stats = kova_core::dictation::PreviewStats::default();
            while let Some(event) = rx.recv().await {
                match event {
                    VoiceEvent::Dictating { test: false, .. } => started = true,
                    VoiceEvent::DictationPreview(text) => {
                        if text != previous {
                            stats.record(&previous, &text);
                            previous = text;
                        }
                    }
                    VoiceEvent::DictationDone(result) => {
                        let FinishedDictation { text, send, .. } = result.unwrap();
                        eprintln!("{mode:?} {listening:?}: {stats:?}");
                        assert!(stats.updates > 0);
                        assert!(started && !send && text.to_lowercase().contains("meeting"));
                        assert!(!text.to_lowercase().contains("dictation"));
                        return;
                    }
                    VoiceEvent::AssistantPreview(_) | VoiceEvent::Transcript(..) | VoiceEvent::AmbientUtterance{..} => panic!("escaped dictation"),
                    _ => {}
                }
            }
            panic!("closed");
        }).await.unwrap();
        voice.shutdown().await;
    }
}

#[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
#[tokio::test]
#[ignore = "requires installed speech models and KOVA_TEST_STOP_WAV"]
async fn named_dismissal_preempts_capture_without_output() {
    let path = PathBuf::from(std::env::var_os("KOVA_TEST_STOP_WAV").unwrap());
    let (rate, pcm) = read_wav_mono_f32(&path).unwrap();
    for mode in ["idle", "assistant", "dictation"] {
        let mut samples = vec![0.; 16000];
        samples.extend(resample_linear(&pcm, rate, 16000));
        samples.resize(samples.len() + 24000, 0.);
        let mut cfg = KovaConfig::default();
        cfg.dictation.mode = Mode::Both;
        cfg.dictation.yolo = true;
        cfg.output_mode = kova_core::OutputMode::ChatOnly;
        let (tx, mut rx) = mpsc::channel(64);
        let voice = VoiceHandle::spawn(cfg, tx);
        match mode {
            "assistant" => voice.listen_now().await,
            "dictation" => voice.dictate(Action::Toggle).await,
            _ => {}
        }
        voice.tx.send(VoiceCmd::Fixture(samples)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(12), async {
            while let Some(event) = rx.recv().await {
                match event {
                    VoiceEvent::SpeechStopRequested { draft, .. } => {
                        assert_eq!(draft.is_some(), mode == "dictation");
                        return;
                    }
                    VoiceEvent::DictationDone(_) | VoiceEvent::Transcript(..)
                    | VoiceEvent::AmbientUtterance { .. } => panic!("escaped {mode}"),
                    _ => {}
                }
            }
            panic!("voice actor closed");
        }).await.unwrap();
        voice.shutdown().await;
    }
}

#[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
#[tokio::test]
#[ignore = "KOVA_COMMAND_AUDIO with 01_what_time_im_done_kova.wav"]
async fn finish_shortcut_beats_silence() {
    let root = PathBuf::from(std::env::var_os("KOVA_COMMAND_AUDIO").unwrap());
    let (rate, pcm) = read_wav_mono_f32(&root.join("01_what_time_im_done_kova.wav")).unwrap();
    for ambient in [false, true] {
        eprintln!("ambient={ambient}");
        let mut cfg = KovaConfig::default();
        cfg.voice.end_silence_ms = 3500;
        cfg.ambient.ambient_end_silence_ms = 3500;
        cfg.output_mode = kova_core::OutputMode::ChatOnly;
        if ambient { cfg.ambient.mode = ListeningMode::AmbientLive; }
        let (tx, mut rx) = mpsc::channel(64);
        let voice = VoiceHandle::spawn(cfg, tx);
        if !ambient { voice.listen_now().await; }
        let mut samples = vec![0.; 8000];
        samples.extend(resample_linear(&pcm, rate, 16000));
        samples.resize(samples.len() + 16000, 0.);
        let mut seed = 42u32;
        for s in &mut samples {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *s += 0.008 * (seed as i32 as f32 / i32::MAX as f32);
        }
        voice.tx.send(VoiceCmd::Fixture(samples)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(9), async {
            loop {
                match rx.recv().await.unwrap() {
                    VoiceEvent::Transcript(text, _, ..) if !ambient => {
                        let Some(crate::ending::Ending::Send(request)) = crate::ending::spoken_ending(&text, true)
                            else { panic!("{text}") };
                        assert_eq!(request.to_lowercase(), "what time is it?");
                        break;
                    }
                    VoiceEvent::AmbientUtterance { transcript, .. } if ambient => {
                        assert_eq!(transcript.to_lowercase(), "what time is it?");
                        break;
                    }
                    VoiceEvent::Dictating { .. } | VoiceEvent::SpeechStopRequested { .. } => panic!("wrong route"),
                    _ => {}
                }
            }
        }).await.unwrap();
        voice.shutdown().await;
    }
}

#[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
mod inline_edit_test;

#[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
#[tokio::test]
#[ignore = "KOVA_SEND_AUDIO directory containing request, correction, body, send and cancel WAVs"]
async fn signed_send_can_be_retracted_before_silence() {
    let root = PathBuf::from(std::env::var_os("KOVA_SEND_AUDIO").unwrap());
    let mut cfg = KovaConfig::default();
    cfg.dictation.mode = Mode::Both;
    cfg.dictation.destination = kova_core::dictation::Destination::Paste;
    cfg.dictation.start_by_voice = true;
    cfg.dictation.continuous = true;
    cfg.dictation.spoken_send = true;
    cfg.dictation.signature = true;
    cfg.dictation.signature_same_line = false;
    cfg.voice.end_silence_ms = 3500;
    cfg.ambient.mode = ListeningMode::AmbientLive;
    cfg.output_mode = kova_core::OutputMode::ChatOnly;
    for (first, second, submit) in [
        ("request", None, Some(true)),
        ("request", Some("correction"), Some(false)),
        ("body", Some("send"), Some(true)),
        ("body", Some("cancel"), None),
    ] {
        let (tx, mut rx) = mpsc::channel(64);
        let voice = VoiceHandle::spawn(cfg.clone(), tx);
        let mut samples = vec![0.; 8000];
        for name in [Some(first), second].into_iter().flatten() {
            let (rate, pcm) = read_wav_mono_f32(&root.join(format!("{name}.wav"))).unwrap();
            let mut audio = resample_linear(&pcm, rate, 16000);
            let correcting = name == "request" && second.is_some();
            if correcting {
                let end = audio.iter().rposition(|x| x.abs() > 0.01).unwrap();
                audio.truncate(end + 1);
            }
            samples.extend(audio);
            samples.resize(samples.len() + if correcting { 4800 } else { 16000 }, 0.);
        }
        samples.resize(samples.len() + 48000, 0.);
        voice.dictate(Action::Toggle).await;
        voice.tx.send(VoiceCmd::Fixture(samples)).await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match rx.recv().await.unwrap() {
                    VoiceEvent::DictationDone(result) => break result,
                    VoiceEvent::Transcript(..) | VoiceEvent::AssistantPreview(_)
                    | VoiceEvent::AmbientUtterance { .. } | VoiceEvent::SpeechStopRequested { .. } =>
                        panic!("dictation escaped: {first}/{second:?}"),
                    _ => {}
                }
            }
        }).await.unwrap();
        if let Some(expected) = submit {
            let FinishedDictation { text, send, signature_break } = result.unwrap();
            assert_eq!(send, expected, "{first}/{second:?}: {text}");
            assert_eq!(&text[signature_break.unwrap()..], "\nDictated with Kova");
            assert_eq!(text.to_lowercase().contains("paste and send"), !expected, "{text}");
        } else {
            assert_eq!(result.unwrap_err(), "Dictation canceled.");
        }
        voice.shutdown().await;
    }
}

#[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
#[tokio::test]
#[ignore = "requires installed speech models and KOVA_DICTATION_FIXTURE ending in stop dictation"]
async fn dictation_audio_stays_local() {
    let path = PathBuf::from(std::env::var_os("KOVA_DICTATION_FIXTURE").unwrap());
    let (rate, pcm) = read_wav_mono_f32(&path).unwrap();
    let mut samples = resample_linear(&pcm, rate, 16000);
    samples.resize(samples.len()+48000,0.);
    let mut cfg = KovaConfig::default();
    cfg.dictation.mode = Mode::Both;
    cfg.ambient.mode = ListeningMode::AmbientLive;
    cfg.output_mode = kova_core::OutputMode::ChatOnly;
    cfg.dictation.start_by_voice = true;
    cfg.voice.end_silence_ms = 3500;
    cfg.dictation.signature = true;
    let (tx, mut rx) = mpsc::channel(64);
    let voice = VoiceHandle::spawn(cfg, tx);
    voice.dictate(Action::Toggle).await;
    voice.tx.send(VoiceCmd::Fixture(samples)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(35), async {
        let mut preview = false;
        while let Some(event) = rx.recv().await {
            match event {
                VoiceEvent::DictationPreview(t) => preview |= !t.is_empty(),
                VoiceEvent::DictationDone(result) => {
                    let FinishedDictation { text, send, .. } = result.unwrap();
                    assert!(preview && !send);
                    if let Ok(expected) = std::env::var("KOVA_EXPECT_DICTATION") {
                        assert_eq!(text, expected);
                    }
                    assert!(text.ends_with("Dictated with Kova"));
                    assert!(!text.to_lowercase().contains("stop dictation"));
                    return;
                }
                VoiceEvent::AssistantPreview(_) | VoiceEvent::Transcript(..) | VoiceEvent::AmbientUtterance{..} => panic!("escaped dictation"),
                _ => {}
            }
        }
        panic!("voice actor closed");
    }).await.unwrap();
    // Replay the same question outside dictation. Always-on must hear it
    // again, and starting a new dictation must invalidate its pending decision.
    let mut follow_up = resample_linear(&pcm, rate, 16000);
    follow_up.resize(follow_up.len() + 64000, 0.);
    tokio::time::timeout(Duration::from_secs(35), async {
        for _ in 0..2 {
            voice.tx.send(VoiceCmd::Fixture(follow_up.clone())).await.unwrap();
            let mut pending = loop {
                match rx.recv().await.unwrap() {
                    VoiceEvent::AmbientUtterance { dictation_started, transcript, .. } => {
                        assert!(!transcript.is_empty() && !dictation_started.has_changed().unwrap());
                        break dictation_started;
                    }
                    VoiceEvent::Dictating { .. } => panic!("unexpected dictation"),
                    _ => {}
                }
            };
            voice.dictate(Action::Toggle).await;
            pending.changed().await.unwrap();
            voice.dictate(Action::Cancel).await;
            while !matches!(rx.recv().await.unwrap(), VoiceEvent::DictationDone(Err(_))) {}
        }
    }).await.unwrap();
    voice.shutdown().await;
}

#[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
#[tokio::test]
#[ignore = "requires installed speech models and KOVA_DICTATION_FIXTURE"]
async fn assistant_audio_previews_before_transcript() {
    let path = PathBuf::from(std::env::var_os("KOVA_DICTATION_FIXTURE").unwrap());
    let (rate, pcm) = read_wav_mono_f32(&path).unwrap();
    let mut samples = resample_linear(&pcm, rate, 16000);
    samples.resize(samples.len() + 48000, 0.);
    let (tx, mut rx) = mpsc::channel(64);
    let voice = VoiceHandle::spawn(KovaConfig::default(), tx);
    voice.listen_now().await;
    voice.tx.send(VoiceCmd::Fixture(samples)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(35), async {
        let mut preview = false;
        while let Some(event) = rx.recv().await {
            match event {
                VoiceEvent::AssistantPreview(t) => preview |= !t.trim().is_empty(),
                VoiceEvent::Transcript(t, _, ..) => {
                    assert!(preview && t.to_lowercase().contains("meeting"));
                    return;
                }
                VoiceEvent::DictationPreview(_) | VoiceEvent::DictationDone(_) => panic!("unexpected dictation"),
                _ => {}
            }
        }
        panic!("voice actor closed");
    }).await.unwrap();
    voice.shutdown().await;
}

fn dictation_ready(_rt: &NativeVoiceRuntime) -> bool {
    #[cfg(feature = "onnx")]
    return _rt.vad.is_some() && _rt.stt.is_some();
    #[cfg(not(feature = "onnx"))]
    false
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Boundary {
    EditPause,
    CommandPause,
    Pause,
    Chunk,
    Finish,
    Limit,
}

impl Boundary {
    fn defers_ending(self, samples: usize) -> bool {
        // Only a real pause confirms a terminal command.
        self == Self::Chunk && samples < 16_000 * 26
    }

    fn apply(self, d: &mut Dictation, text: &str, cfg: &KovaConfig) -> Option<kova_core::dictation_text::Command> {
        // A buffer boundary is not evidence that the user finished speaking.
        if matches!(self, Self::Chunk | Self::Limit) {
            d.append_text(text, cfg);
            None
        } else {
            d.append(text, cfg)
        }
    }
}

fn buffer_chunk_ready(samples: usize, quiet_samples: usize) -> bool {
    // Never cut a buffer during trailing silence: a command at the end of a
    // long utterance needs the normal pause boundary to be recognized.
    samples >= 16_000 * 25 && quiet_samples == 0
}

#[test]
fn terminal_commands_only_defer_at_early_boundaries() {
    assert!(Boundary::Chunk.defers_ending(16_000 * 25));
    for boundary in [Boundary::EditPause, Boundary::CommandPause, Boundary::Pause, Boundary::Finish, Boundary::Limit] {
        assert!(!boundary.defers_ending(16_000 * 25));
    }
    assert!(!Boundary::Chunk.defers_ending(16_000 * 26));
}

#[test]
fn buffer_chunks_only_during_active_speech() {
    assert!(!buffer_chunk_ready(16_000 * 25 - 1, 0));
    assert!(!buffer_chunk_ready(16_000 * 25, 512));
    assert!(buffer_chunk_ready(16_000 * 25, 0));
}

async fn finish_segment(
    capture: &mut Option<Dictation>,
    audio: &mut Vec<f32>,
    rt: &mut NativeVoiceRuntime,
    cfg: &KovaConfig,
    events: &mpsc::Sender<VoiceEvent>,
    boundary: Boundary,
) -> bool {
    let samples = std::mem::take(audio);
    let result = if samples.is_empty() {
        Some(String::new())
    } else {
        #[cfg(feature = "onnx")]
        {
            let stt = rt.stt.clone();
            let raw = capture.as_ref().is_some_and(|d| d.raw);
            let previous = capture.as_mut().unwrap().previous.take();
            let edits = !raw && cfg.dictation.continuous && boundary == Boundary::EditPause
                && !cfg.dictation.delete_phrases.is_empty();
            let settings = edits.then(|| cfg.clone());
            let decoded = tokio::task::spawn_blocking(move || {
                let text = stt.and_then(|stt| {
                    let text = stt.decode(&samples, raw).ok()?;
                    if let (Some(prev), Some(cfg)) = (previous.as_ref(), settings.as_ref())
                        && crate::dictation::confirm_edit(prev, &samples, &text, cfg, &stt)
                    {
                        info!("Dictation edit confirmed by context and keyword");
                        return Some("scratch that".into());
                    }
                    Some(text)
                });
                (samples, text, previous)
            }).await;
            match decoded {
                Ok((samples, text, previous)) if boundary == Boundary::CommandPause
                    && !text.as_ref().is_some_and(|s| capture.as_ref().unwrap().needs_confirmation(s, cfg)
                        || crate::ending::dismissal_suffix(s, &cfg.voice.stop_phrases).is_some()) => {
                    *audio = samples;
                    capture.as_mut().unwrap().previous = previous;
                    return false;
                }
                Ok((samples, Some(text), previous)) if boundary.defers_ending(samples.len())
                    && capture.as_ref().unwrap().needs_confirmation(&text, cfg) => {
                    // Keep the whole phrase if the speaker resumes before the normal pause.
                    *audio = samples;
                    let d = capture.as_mut().unwrap();
                    d.previous = previous;
                    // Measure a correction in audio samples even when queued
                    // frames arrive faster than real time.
                    d.chunk_hold_until = audio.len() + 16_000;
                    tracing::info!("Dictation ending awaiting silence");
                    return false;
                }
                Ok((samples, text, _)) => {
                    if edits && samples.len() <= 6 * 16000
                        && let Some(ref words) = text
                        && !words.trim().is_empty()
                        && kova_core::dictation_text::configured_command(words, &cfg.dictation).1.is_none()
                    {
                        capture.as_mut().unwrap().previous = Some((samples, words.clone()));
                    }
                    text
                }
                Err(_) => None,
            }
        }
        #[cfg(not(feature = "onnx"))]
        None
    };
    apply_segment(capture, result, cfg, events, boundary).await
}

async fn apply_segment(
    capture: &mut Option<Dictation>,
    result: Option<String>,
    cfg: &KovaConfig,
    events: &mpsc::Sender<VoiceEvent>,
    boundary: Boundary,
) -> bool {
    use kova_core::dictation_text::Command;
    let d = capture.as_mut().unwrap();
    d.chunk_hold_until = 0;
    if !matches!(boundary, Boundary::Chunk | Boundary::Limit)
        && let Some((body, phrase)) = result.as_deref()
            .and_then(|text| crate::ending::dismissal_suffix(text, &cfg.voice.stop_phrases))
    {
        d.append_text(body, cfg);
        let draft = capture.take().map(|d| d.text);
        let _ = events.send(VoiceEvent::SpeechStopRequested { phrase, draft }).await;
        return true;
    }
    let outcome = match result {
        None => Err("Transcription failed. Check the speech model."),
        Some(text) => match boundary.apply(d, &text, cfg) {
            Some(Command::Cancel) => Err("Dictation canceled."),
            Some(Command::Stop) => Ok(std::mem::take(&mut d.text)),
            _ if matches!(boundary, Boundary::Finish | Boundary::Limit) => Ok(std::mem::take(&mut d.text)),
            _ => {
                if cfg.dictation.live_text {
                    let _ = events.send(VoiceEvent::DictationPreview(d.text.clone())).await;
                }
                return false;
            }
        }
    };
    let outcome = outcome.map(|text| {
        let (text, signature_break) = d.sign(text, cfg);
        FinishedDictation {
            text,
            signature_break,
            send: boundary != Boundary::Limit && (d.send || (cfg.dictation.yolo && !d.raw)),
        }
    });
    *capture = None;
    let _ = events.send(VoiceEvent::DictationDone(outcome)).await;
    true
}

// Only the microphone feed, never the desktop loopback or system mixer.
fn adjust_microphone(samples: &mut [f32], percent: u16) -> f32 {
    let scale = percent.clamp(25, 400) as f32 / 100.;
    let mut peak = 0.0_f32;
    for sample in samples {
        *sample = if sample.is_finite() { (*sample * scale).clamp(-1., 1.) } else { 0. };
        peak = peak.max(sample.abs());
    }
    peak
}

#[test]
fn microphone_level_is_unity_by_default_and_bounds_loud_inputs() {
    let mut samples = [-0.4, 0.1, 0.0];
    assert_eq!(adjust_microphone(&mut samples, KovaConfig::default().voice.microphone_level), 0.4);
    assert_eq!(samples, [-0.4, 0.1, 0.0]);
    assert_eq!(adjust_microphone(&mut samples, 400), 1.);
    assert_eq!(samples, [-1., 0.4, 0.]);
    assert_eq!(adjust_microphone(&mut samples, 50), 0.5);
}

async fn run_voice_actor(
    mut config: KovaConfig,
    mut rx: mpsc::Receiver<VoiceCmd>,
    events: mpsc::Sender<VoiceEvent>,
    playback: PlaybackBuffer,
    tts_cancel: Arc<AtomicBool>,
    mut muted: bool,
    input_peak: Arc<AtomicU32>,
) {
    local_config(&mut config);
    playback.set_speech_volume(config.voice.speech_volume);
    let mut listening = true;
    let mic_busy = Arc::new(AtomicBool::new(false));
    let tts_engine: Arc<Mutex<Option<Arc<dyn TtsEngine>>>> = Arc::new(Mutex::new(None));
    let last_playback_ended_at: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let stop_cmd_cancel = Arc::new(AtomicBool::new(false));
    let (playback_done_tx, mut playback_done_rx) = mpsc::channel::<Instant>(8);
    let (dictation_started_tx, _) = tokio::sync::watch::channel(());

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
                    while playback.epoch() == job.epoch
                        && mic_busy.load(Ordering::Relaxed)
                        && Instant::now() < deadline
                    {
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

                #[cfg(any(windows, feature = "pipewire"))]
                if !job.output.valid() {
                    if let Some(done) = job.done {
                        let _ = done.send(Err("Audio output changed or is unavailable".into()));
                    }
                    continue;
                }
                if !playback.begin_if_current(job.epoch, &tts_cancel) {
                    if let Some(done) = job.done {
                        let _ = done.send(Ok(()));
                    }
                    continue;
                }
                stop_cmd_cancel.store(false, Ordering::SeqCst);
                let _ = events
                    .send(VoiceEvent::PhaseChanged(VoicePhase::Speaking))
                    .await;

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
                    if out.is_ok() {
                        pb.finish_utterance();
                        pb.wait_until_drained(&cancel);
                    }
                    out
                })
                .await
                .unwrap_or_else(|e| Err(VoiceError::Tts(e.to_string())));

                if res.is_err() {
                    playback.synthesis_failed();
                }
                let completed_cleanly = res.is_ok() && !tts_cancel.load(Ordering::SeqCst);
                let ended = Instant::now();
                *last_playback_ended_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(ended);

                let _ = events
                    .send(VoiceEvent::PhaseChanged(VoicePhase::Listening))
                    .await;
                let was_stop_cmd = stop_cmd_cancel.swap(false, Ordering::SeqCst);
                if job.purpose == SpeechPurpose::Reply {
                    if completed_cleanly {
                        let _ = events.send(VoiceEvent::PlaybackFinished).await;
                        let _ = playback_done_tx.send(ended).await;
                    } else if tts_cancel.load(Ordering::SeqCst) && !was_stop_cmd {
                        let _ = events.send(VoiceEvent::PlaybackInterrupted).await;
                    }
                }

                if let Some(done) = job.done {
                    #[cfg(any(windows, feature = "pipewire"))]
                    if !job.output.valid() {
                        let _ = done.send(Err("Audio output changed or is unavailable".into()));
                        continue;
                    }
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
        #[cfg(any(windows, feature = "pipewire"))]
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
    #[cfg(any(windows, feature = "pipewire"))]
    let mut awaiting_input = if config.panel.setup_pending && listening && !muted {
        rt.start_capture(&config, cap_tx.clone());
        rt.audio_capture.is_none() || !matches!(tokio::time::timeout(
            Duration::from_secs(5),cap_rx.recv()).await,Ok(Some(samples)) if !samples.is_empty())
    } else { false };
    #[cfg(not(any(windows, feature = "pipewire")))]
    let mut awaiting_input = false;
    // Keep model health separate so the startup warning clears without
    // reloading the TTS model once the retrying speaker starts rendering.
    #[cfg(any(windows, feature = "pipewire"))]
    let mut awaiting_output = rt.audio_playback.is_some() && playback.reserve_output().is_none();
    #[cfg(not(any(windows, feature = "pipewire")))]
    let mut awaiting_output = false;
    let _ = events
        .send(VoiceEvent::HealthChanged {
            voice: if awaiting_input {
                SubsystemHealth::issue("No microphone input")
            } else { last_voice_health.clone() },
            tts: if awaiting_output {
                SubsystemHealth::issue("Audio output unavailable, retrying")
            } else {
                last_tts_health.clone()
            },
            models_loaded: last_models_loaded,
        })
        .await;

    #[cfg(any(windows, feature = "pipewire"))]
    if listening && !muted {
        if rt.audio_capture.is_none() {
            rt.start_capture(&config, cap_tx.clone());
        }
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

    let mut consent = CaptureConsent::default();
    let mut capture_origin = crate::support::Origin::default();
    let mut ambient_origin = crate::support::Origin::default();
    // Capture turn state.
    let mut wake_pcm: Vec<f32> = Vec::with_capacity(2560);
    #[cfg(feature = "onnx")]
    let mut replay_origin = None;
    #[cfg(feature = "onnx")]
    let mut wake_voice = std::collections::VecDeque::<f32>::new();
    let mut stop_pcm: Vec<f32> = Vec::with_capacity(2560);
    #[cfg(feature = "onnx")]
    let mut commands = crate::commands::Commands::load(&config);
    let mut last_dismissal: Option<Instant> = None;
    let mut vad_pcm: Vec<f32> = Vec::with_capacity(1024);
    let mut capturing = false;
    let mut dictation: Option<Dictation> = None;
    let mut dictation_capture = DictationCapture::None;
    let mut partial: Option<oneshot::Receiver<Option<PartialText>>> = None;
    let mut next_preview: usize = 12000;
    let mut preview_start = 0;
    let mut preview_prefix = String::new();
    let mut capture_grace_ms: u64 = config.voice.wake_grace_ms;
    let mut capture_started_at = Instant::now();
    let mut speech_seen = false;
    let mut quiet_samples = 0usize;
    // Drop the receiver when speech resumes so stale results cannot end a later turn.
    let mut ending_probe: Option<oneshot::Receiver<(bool, Option<String>)>> = None;
    let mut last_ambient_speech_at = Instant::now();
    let mut command_audio: Vec<f32> = Vec::new();
    let mut pre_roll: Vec<f32> = Vec::with_capacity(8000);

    // Follow-up window & Ambient continuous capture state (never active in WakeWord mode).
    let mut follow_up_arm_at: Option<FollowUp> = None;
    let mut awaiting_follow_up_speech = false;
    let mut ambient_recording = false;
    #[cfg(feature = "onnx")]
    let mut ambient_quiet = 0usize;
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

    // Speaker mute is owned by this actor and only engaged for active speech.
    let mut audio_control = Some(crate::audio_control::AudioControl::default());
    let mut media_control = Some(crate::audio_control::AudioControl::media());
    let mut start_cue: Option<StartCue> = None;
    macro_rules! sync_speakers {
        () => {{
            let state = SpeakerCaptureState {
                capturing,
                speech_seen,
                dictation: dictation_capture,
                enrolling: enrolling_speaker.is_some(),
                listening,
                muted,
            };
            if !capturing || start_cue.as_mut().is_some_and(|cue| !cue.waiting(&playback, Instant::now())) {
                start_cue = None;
            }
            if let Some(control) = audio_control.as_mut() {
                control.set(start_cue.is_none() && speakers_should_mute(&config, state));
            }
            if let Some(control) = media_control.as_mut() {
                control.set(state.pause_media(&config));
            }
        }};
    }

    loop {
        if muted || !listening || enrolling_speaker.is_some() {
            consent = CaptureConsent::default();
            capture_origin = Default::default();
            ambient_origin = Default::default();
            stop_pcm.clear();
            #[cfg(feature = "onnx")]
            if let Some(det) = rt.stop_kws_detector.as_mut()
                && det.samples_since_reset() > 0 {
                det.reset();
            }
        }
        #[cfg(feature = "onnx")]
        if (muted || !listening || capturing || dictation.is_some() || enrolling_speaker.is_some())
            && let Some(origin) = replay_origin.take() {
            crate::support::with_replay(origin, |replay| replay.clear());
        }
        #[cfg(feature = "onnx")]
        if muted || !listening || !config.ambient.verify_wake_voice || capturing {
            wake_voice.clear();
        }
        if !capturing && dictation.take().is_some() {
            dictation_capture = DictationCapture::None;
            sync_speakers!();
            let _ = events.send(VoiceEvent::DictationDone(Err("Dictation canceled."))).await;
            pre_roll.clear();
            vad_pcm.clear();
        }
        if !capturing {
            #[cfg(feature = "onnx")]
            if !ambient_recording { commands.reset(); }
            partial = None;
            next_preview = 12000;
            preview_start = 0;
            preview_prefix.clear();
        }
        sync_speakers!();
        let cue_check = start_cue.as_ref().map(|cue| cue.next);
        tokio::select! {
            _ = async {
                #[cfg(any(windows, feature = "pipewire"))]
                while playback.reserve_output().is_none() {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }, if awaiting_output => {
                awaiting_output = false;
                let _ = events.send(VoiceEvent::HealthChanged {
                    voice: if awaiting_input {
                        SubsystemHealth::issue("No microphone input")
                    } else { last_voice_health.clone() },
                    tts: last_tts_health.clone(),
                    models_loaded: last_models_loaded,
                }).await;
            }
            _ = async { tokio::time::sleep_until(cue_check.unwrap().into()).await }, if cue_check.is_some() => {
                continue;
            }
            _ = async {
                tokio::time::sleep_until((capture_started_at + Duration::from_millis(capture_grace_ms)).into()).await
            }, if capturing && !speech_seen => {
                if dictation.as_ref().is_some_and(|d| !d.text.is_empty()) {
                    capturing = false;
                    sync_speakers!();
                    finish_segment(&mut dictation, &mut command_audio, &mut rt, &config, &events, Boundary::Limit).await;
                    pre_roll.clear();
                    vad_pcm.clear();
                }
                capturing = false;
                dictation_capture = DictationCapture::None;
                command_audio.clear();
                sync_speakers!();
                let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Listening)).await;
            }
            Some(ended) = playback_done_rx.recv() => {
                if last_dismissal.is_none_or(|at| ended > at)
                    && !muted
                    && listening
                    && !capturing
                    && enrolling_speaker.is_none()
                    && config.dictation.mode != Mode::Dictation
                    && config.ambient.mode == ListeningMode::WakeWordFollowUp
                {
                    // Arm follow-up capture after a 400 ms echo-settle delay.
                    follow_up_arm_at = Some(FollowUp {
                        ended,
                        window: Duration::from_secs(config.effective_respond_window_secs()),
                    });
                }
            }
            Some(cmd) = rx.recv() => {
                match cmd {
                    #[cfg(all(test, feature="onnx", not(any(windows,feature="pipewire"))))]
                    VoiceCmd::Fixture(samples) => {
                        let tx = _cap_tx.clone();
                        tokio::spawn(async move {
                            for frame in samples.chunks(512) {
                                if tx.send(frame.to_vec()).await.is_err() { break; }
                                tokio::time::sleep(Duration::from_millis(20)).await;
                            }
                        });
                    }
                    VoiceCmd::CancelCapture => {
                        if capturing && dictation.is_none() && enrolling_speaker.is_none() {
                            capturing = false;
                            follow_up_arm_at = None;
                            command_audio.clear();
                            pre_roll.clear();
                            vad_pcm.clear();
                            ending_probe = None;
                            sync_speakers!();
                            let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Listening)).await;
                        }
                    }
                    VoiceCmd::SetListening(en) => {
                        if listening && !en {
                            crate::support::invalidate();
                        }
                        input_peak.store(0, Ordering::Relaxed);
                        listening = en;
                        follow_up_arm_at = None;
                        capturing = false;
                        dictation_capture = DictationCapture::None;
                        command_audio.clear();
                        sync_speakers!();
                        #[cfg(any(windows, feature = "pipewire"))]
                        {
                            if listening && !muted && rt.audio_capture.is_none() {
                                rt.start_capture(&config, cap_tx.clone());
                            } else if !listening {
                                rt.stop_capture();
                                while cap_rx.try_recv().is_ok() {}
                                pre_roll.clear();
                                vad_pcm.clear();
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
                        if !muted && m {
                            crate::support::invalidate();
                        }
                        input_peak.store(0, Ordering::Relaxed);
                        muted = m;
                        follow_up_arm_at = None;
                        capturing = false;
                        dictation_capture = DictationCapture::None;
                        command_audio.clear();
                        sync_speakers!();
                        if muted {
                            playback.interrupt(&tts_cancel);
                            #[cfg(any(windows, feature = "pipewire"))]
                            {
                                rt.stop_capture();
                                while cap_rx.try_recv().is_ok() {}
                                pre_roll.clear();
                                vad_pcm.clear();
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
                    VoiceCmd::Dictation(_) | VoiceCmd::ListenNow => {
                        let local = config.dictation.mode == Mode::Dictation;
                        let action = match cmd {
                            VoiceCmd::Dictation(a) => Some(a),
                            _ if local => Some(Action::Toggle),
                            _ => None,
                        };
                        if dictation.is_some() {
                            if action == Some(Action::Test) { continue; }
                            if let Some(a) = action {
                                capturing = false;
                                sync_speakers!();
                                if a != Action::Cancel {
                                    finish_segment(&mut dictation, &mut command_audio, &mut rt, &config, &events, Boundary::Finish).await;
                                }
                                dictation_capture = DictationCapture::None;
                                command_audio.clear();
                                pre_roll.clear();
                                vad_pcm.clear();
                                sync_speakers!();
                                let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Listening)).await;
                            }
                            continue;
                        }
                        if let Some(a) = action {
                            if !matches!(a, Action::Raw | Action::Toggle | Action::Test) { continue; }
                            if muted || !listening || config.dictation.mode == Mode::Assistant
                                || enrolling_speaker.is_some() || !dictation_ready(&rt) {
                                let _ = events.send(VoiceEvent::DictationDone(Err("Check microphone, dictation mode and speech models."))).await;
                                continue;
                            }
                            dictation = Some(Dictation { raw: a == Action::Raw, ..Default::default() });
                            dictation_capture = if a == Action::Test {
                                DictationCapture::Test
                            } else {
                                DictationCapture::Real
                            };
                            pre_roll.clear();
                            vad_pcm.clear();
                            spk_audio.clear();
                            spk_pre_roll.clear();
                            spk_recording = false;
                            ending_probe = None;
                            dictation_started_tx.send_replace(());
                            let _ = events.send(VoiceEvent::Dictating {
                                test: a == Action::Test,
                                origin: consent.ready(),
                            }).await;
                        }
                        if !muted && listening {
                            playback.interrupt(&tts_cancel);
                            wake_pcm.clear();
                            #[cfg(feature = "onnx")]
                            {
                                commands.reset();
                                wake_voice.clear();
                                if let Some(det) = rt.kws_detector.as_mut() {
                                    det.reset();
                                }
                                if let Some(det) = rt.wake_detector.as_mut() {
                                    det.reset();
                                }
                            }
                            start_cue = if config.voice.cue_enabled {
                                StartCue::play(&playback, config.voice.cue_volume)
                            } else { None };
                            partial = None;
                            next_preview = 12000;
                            preview_start = 0;
                            preview_prefix.clear();
                            capture_origin = consent.ready();
                            capturing = true;
                            awaiting_follow_up_speech = false;
                            capture_grace_ms = if dictation.is_some() { 15000 } else { config.voice.wake_grace_ms };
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
                            sync_speakers!();
                            let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Capturing)).await;
                        }
                    }
                    VoiceCmd::Speak {
                        epoch, text, polite, purpose, done,
                        #[cfg(any(windows, feature = "pipewire", test))]
                        output,
                    } => {
                        #[cfg(all(test, not(any(windows, feature = "pipewire"))))]
                        let _ = output;
                        if purpose == SpeechPurpose::LocalRead && (config.tts.backend == TtsBackendKind::RemoteOpenAi || muted || dictation.is_some()) {
                            if let Some(d) = done { let _ = d.send(Err("Choose a local voice, unmute and finish dictation first.".into())); }
                            continue;
                        }
                        if muted || dictation.is_some() {
                            if let Some(d) = done {
                                let _ = d.send(Ok(()));
                            }
                        } else {
                            #[cfg(any(windows, feature = "pipewire"))]
                            if rt.audio_playback.is_none() {
                                rt.audio_playback = Playback::spawn_managed(
                                    playback.clone(),
                                    config.voice.output_device.clone(),
                                    tts_cancel.clone(),
                                ).ok();
                            }
                            #[cfg(any(windows, feature = "pipewire"))]
                            let Some(output) = output.filter(|ticket| ticket.valid()) else {
                                if let Some(d) = done {
                                    let _ = d.send(Err("Audio output is unavailable".into()));
                                }
                                continue;
                            };
                            if epoch != playback.epoch() {
                                if let Some(d) = done {
                                    let _ = d.send(Ok(()));
                                }
                                continue;
                            }
                            let cfg_clone = config.clone();
                            let req = match tokio::task::spawn_blocking(move || build_speak_request(&cfg_clone, text))
                                .await.unwrap_or_else(|e| Err(e.to_string())) {
                                Ok(req) => req,
                                Err(error) => {
                                    warn!(%error, "Speech request failed");
                                    if let Some(d) = done {
                                        let _ = d.send(Err(error));
                                    }
                                    continue;
                                }
                            };
                            let _ = speech_tx
                                .send(SpeechJob {
                                    epoch,
                                    #[cfg(any(windows, feature = "pipewire"))]
                                    output,
                                    req, polite, purpose, done,
                                    temporary_engine: purpose.temporary_engine(&config),
                                })
                                .await;
                        }
                    }
                    VoiceCmd::UpdateConfig(mut new_cfg) => {
                        local_config(&mut new_cfg);
                        if new_cfg.panel.setup_pending != config.panel.setup_pending || new_cfg.dictation.mode != config.dictation.mode || (dictation.is_some() && (new_cfg.dictation != config.dictation || new_cfg.voice.input_device != config.voice.input_device)) {
                            capturing = false;
                            dictation_capture = DictationCapture::None;
                            command_audio.clear();
                            pre_roll.clear();
                            vad_pcm.clear();
                            ambient_audio.clear();
                            ambient_recording = false;
                            follow_up_arm_at = None;
                            sync_speakers!();
                            if listening && !muted {
                                let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Listening)).await;
                            }
                        }
                        let stt_changed = new_cfg.voice.stt_model.effective() != config.voice.stt_model.effective()
                            || new_cfg.voice.stt_device != config.voice.stt_device
                            || new_cfg.voice.stt_model_dir != config.voice.stt_model_dir
                            || new_cfg.tts.models_dir != config.tts.models_dir
                            || new_cfg.vocabulary != config.vocabulary;
                        let wake_changed = new_cfg.voice.wake_engine != config.voice.wake_engine
                            || new_cfg.dictation.start_by_voice != config.dictation.start_by_voice
                            || new_cfg.dictation.start_phrases != config.dictation.start_phrases
                            || new_cfg.ambient.mode.is_ambient() != config.ambient.mode.is_ambient()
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
                        if device_changed || aec_changed || new_cfg.voice.microphone_level != config.voice.microphone_level {
                            input_peak.store(0, Ordering::Relaxed);
                        }
                        let output_mode_changed = new_cfg.output_mode != config.output_mode;
                        let tts_engine_changed = new_cfg.tts.backend != config.tts.backend
                            || new_cfg.tts.models_dir != config.tts.models_dir
                            || new_cfg.tts.orpheus_gguf != config.tts.orpheus_gguf
                            || new_cfg.tts.snac_model != config.tts.snac_model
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
                        #[cfg(feature = "onnx")]
                        if let Some(origin) = replay_origin.take() {
                            crate::support::with_replay(origin, |replay| replay.clear());
                        }
                        if config.ambient.save_wake_replay() != new_cfg.ambient.save_wake_replay() {
                            crate::support::invalidate();
                        }
                        #[cfg(feature = "onnx")]
                        if stop_changed || new_cfg.voice.finish_phrases != config.voice.finish_phrases
                            || new_cfg.dictation != config.dictation {
                            commands = crate::commands::Commands::load(&new_cfg);
                            ending_probe = None;
                        }
                        playback.set_speech_volume(new_cfg.voice.speech_volume);
                        config = new_cfg;
                        sync_speakers!();
                        #[cfg(feature = "onnx")]
                        if stt_changed && last_models_loaded {
                            match rt.load_stt(&config) {
                                Ok(()) => {
                                    if rt.vad.is_some() && (rt.kws_detector.is_some() || rt.wake_detector.is_some()) {
                                        last_voice_health = SubsystemHealth::ready("Voice models ready");
                                    }
                                }
                                Err(e) => {
                                    last_voice_health = recognition_health(&config, &e, rt.stt.is_some());
                                }
                            }
                            let _ = events.send(VoiceEvent::HealthChanged {
                                voice: last_voice_health.clone(),
                                tts: last_tts_health.clone(),
                                models_loaded: last_models_loaded,
                            }).await;
                        }
                        if output_mode_changed || tts_engine_changed {
                            if !config.output_mode.speaks_aloud() {
                                playback.interrupt(&tts_cancel);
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
                                playback.interrupt(&tts_cancel);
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
                        if speaker_model_changed || ((config.ambient.speaker_verify_enabled || config.ambient.verify_wake_voice) && rt.speaker_verifier.is_none()) {
                            rt.speaker_verifier = None;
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
                            if output_changed {
                                if let Some(mut p) = rt.audio_playback.take() {
                                    p.shutdown();
                                    playback.interrupt(&tts_cancel);
                                }
                                if let Ok(p) = Playback::spawn_managed(
                                    playback.clone(),
                                    config.voice.output_device.clone(),
                                    tts_cancel.clone(),
                                ) {
                                    rt.audio_playback = Some(p);
                                }
                            }
                            rt.stop_capture();
                            while cap_rx.try_recv().is_ok() {}
                            pre_roll.clear();
                            vad_pcm.clear();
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
                                        "Download the speaker verification model in System → Models."
                                            .into(),
                                    )))
                                    .await;
                            } else {
                                playback.interrupt(&tts_cancel);
                                capturing = false;
                                dictation_capture = DictationCapture::None;
                                follow_up_arm_at = None;
                                ambient_recording = false;
                                ambient_audio.clear();
                                command_audio.clear();
                                crate::support::invalidate();
                                enrolling_speaker = Some(voiceprint_path);
                                enroll_started_at = Instant::now();
                                enroll_last_speech_at = Instant::now();
                                enroll_speech_samples = 0;
                                enroll_audio.clear();
                                if let Some(v) = rt.vad.as_mut() {
                                    v.reset();
                                }
                                sync_speakers!();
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
                        sync_speakers!();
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
                    VoiceCmd::TranscribeWav { wav_path, reply } => {
                        #[cfg(feature = "onnx")]
                        {
                            let stt_ref = rt.stt.clone();
                            let vocab = config.vocabulary.clone();
                            tokio::task::spawn_blocking(move || {
                                let res = (|| -> Result<String, String> {
                                    let Some(stt) = stt_ref else {
                                        return Err("Input model is not loaded".into());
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
                        playback.interrupt(&tts_cancel);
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
                        dictation_capture = DictationCapture::None;
                        follow_up_arm_at = None;
                        ambient_recording = false;
                        ambient_audio.clear();
                        enrolling_speaker = None;
                        sync_speakers!();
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
                        #[cfg(feature = "onnx")]
                        { commands = crate::commands::Commands::load(&config); }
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
                    VoiceCmd::Shutdown(done) => {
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
                        // Dropping the sole owner restores speakers synchronously (bounded)
                        // before acknowledging shutdown.
                        if let Some(media) = media_control.as_mut() { media.set(false); }
                        drop(audio_control.take());
                        drop(media_control.take());
                        let _ = done.send(());
                        return;
                    }
                }
            }
            Some(mut samples) = cap_rx.recv() => {
                if muted || !listening {
                    continue;
                }
                if awaiting_input && !samples.is_empty() {
                    awaiting_input = false;
                    let _ = events.send(VoiceEvent::HealthChanged {
                        voice: last_voice_health.clone(),
                        tts: if awaiting_output {
                            SubsystemHealth::issue("Audio output unavailable, retrying")
                        } else { last_tts_health.clone() },
                        models_loaded: last_models_loaded,
                    }).await;
                }
                let peak = adjust_microphone(&mut samples, config.voice.microphone_level);
                input_peak.fetch_max(peak.to_bits(), Ordering::Relaxed);
                let frame_origin = {
                    let origin = if enrolling_speaker.is_none() {
                        crate::support::origin()
                    } else {
                        Default::default()
                    };
                    #[cfg(feature = "onnx")]
                    let was_ready = consent.ready();
                    let eligible = (!capturing || capture_origin == origin)
                        && (!ambient_recording || ambient_origin == origin);
                    let frame = consent.frame(
                        if eligible { origin } else { Default::default() },
                        cap_rx.len(), samples.len(),
                    );
                    #[cfg(feature = "onnx")]
                    if config.ambient.save_wake_replay() && frame != was_ready && frame.recording().is_some() {
                        wake_pcm.clear();
                        wake_voice.clear();
                        if let Some(det) = rt.wake_detector.as_mut() { det.reset(); }
                        if let Some(det) = rt.kws_detector.as_mut() { det.reset_for_consent(); }
                    }
                    crate::support::feed(frame, &samples);
                    frame
                };

                // Arm delayed follow-up capture once post-playback echo settle expires.
                if let Some(arm) = follow_up_arm_at {
                    let now = Instant::now();
                    if now.saturating_duration_since(arm.ended) >= arm.window {
                        follow_up_arm_at = None;
                    } else if arm.ready(now) {
                        follow_up_arm_at = None;
                        if !capturing && !playback.is_playing() && enrolling_speaker.is_none()
                        {
                            capture_origin = frame_origin;
                            capturing = true;
                            awaiting_follow_up_speech = true;
                            FollowUp::begin(&mut pre_roll, &mut vad_pcm);
                            capture_grace_ms = (arm.window - now.duration_since(arm.ended)).as_millis() as u64;
                            speech_seen = false;
                            capture_started_at = now;
                            quiet_samples = 0;
                            command_audio.clear();
                            #[cfg(feature = "onnx")]
                            if let Some(v) = rt.vad.as_mut() {
                                v.reset();
                            }
                            sync_speakers!();
                            // Keep the reply visible until the user actually speaks.
                        }
                    }
                }

                // Maintain a ~500 ms pre-roll so early syllables aren't clipped.
                pre_roll.extend_from_slice(&samples);
                if pre_roll.len() > 8000 {
                    let excess = pre_roll.len() - 8000;
                    pre_roll.drain(..excess);
                }

                // A named dismissal can span capture, thinking and playback.
                // Keep one continuous decoder, independent of the wake stream.
                let recording_any_sample = enrolling_speaker.is_some();
                let mut stopped_by_command = false;
                #[cfg(feature = "onnx")]
                if !recording_any_sample && rt.stop_kws_detector.is_some() {
                    stop_pcm.extend_from_slice(&samples);
                    while stop_pcm.len() >= crate::wake_vad_stt::WakeWordDetector::CHUNK_SAMPLES {
                        let mut chunk: Vec<f32> = stop_pcm
                            .drain(..crate::wake_vad_stt::WakeWordDetector::CHUNK_SAMPLES)
                            .collect();
                        let window = playback.stop_window();
                        if let Some(stop_hit) = rt
                            .stop_kws_detector
                            .as_mut()
                            .and_then(|det| det.process_keyword_chunk(&mut chunk))
                        {
                            if crate::ending::named_control(&stop_hit) {
                                playback.interrupt(&tts_cancel);
                            } else if dictation.is_some() || !window.is_some_and(|w| playback.spoken_stop(w, &tts_cancel, &stop_cmd_cancel)) {
                                continue;
                            }
                            info!(phrase = %stop_hit, "Voice dismissal");
                            last_dismissal = Some(Instant::now());
                            dictation_started_tx.send_replace(());
                            let draft = dictation.take().map(|d| d.text);
                            follow_up_arm_at = None;
                            ending_probe = None;
                            pre_roll.clear();
                            vad_pcm.clear();
                            wake_voice.clear();
                            if let Some(v) = rt.vad.as_mut() { v.reset(); }
                            if let Some(det) = rt.wake_detector.as_mut() { det.reset(); }
                            wake_pcm.clear();
                            stop_pcm.clear();
                            capturing = false;
                            dictation_capture = DictationCapture::None;
                            ambient_recording = false;
                            ambient_audio.clear();
                            command_audio.clear();
                            if let Some(det) = rt.stop_kws_detector.as_mut() {
                                det.reset();
                            }
                            if let Some(kws) = rt.kws_detector.as_mut() {
                                kws.reset();
                            }
                            sync_speakers!();
                            let _ = events
                                .send(VoiceEvent::SpeechStopRequested { phrase: stop_hit, draft })
                                .await;
                            stopped_by_command = true;
                            break;
                        }
                    }
                }

                if stopped_by_command {
                    continue;
                }

                // Separate audio paths cleanly so Wake Word mode and Ambient mode never fight:
                // - Never run wake-word detection while enrolling a voiceprint.
                // - In WakeWord / Follow-Up modes: run wake-word detection continuously.
                // Always-on uses KWS for dictation starts and silent barge-in only.
                let ambient_mode = config.ambient.mode.is_ambient();
                let voice_start = config.dictation.start_by_voice
                    && config.voice.wake_engine == WakeWordEngine::SherpaKws;
                let run_wake_detector =
                    dictation.is_none() && (config.dictation.mode != Mode::Dictation || config.dictation.wake || config.dictation.start_by_voice)
                    && !recording_any_sample && (!ambient_mode || voice_start || playback.is_playing());
                if run_wake_detector {
                    wake_pcm.extend_from_slice(&samples);
                } else {
                    wake_pcm.clear();
                    #[cfg(feature = "onnx")]
                    wake_voice.clear();
                }
                #[cfg(feature = "onnx")]
                while run_wake_detector
                    && wake_pcm.len() >= crate::wake_vad_stt::WakeWordDetector::CHUNK_SAMPLES
                {
                    let mut chunk: Vec<f32> = wake_pcm
                        .drain(..crate::wake_vad_stt::WakeWordDetector::CHUNK_SAMPLES)
                        .collect();
                    if config.ambient.save_wake_replay() && (!ambient_mode || voice_start) && !capturing
                        && crate::support::with_replay(frame_origin, |replay| replay.push(&chunk)).is_some()
                    {
                        replay_origin = Some(frame_origin);
                    } else if let Some(origin) = replay_origin.take() {
                        crate::support::with_replay(origin, |replay| replay.clear());
                    }
                    if config.ambient.verify_wake_voice && !capturing {
                        // Keep only the last 1.5 seconds ending at this detector frame.
                        wake_voice.extend(chunk.iter().copied());
                        wake_voice.drain(..wake_voice.len().saturating_sub(24_000));
                    }
                    let triggered: Option<String> = if let Some(kws) = rt.kws_detector.as_mut() {
                        kws.process_keyword_chunk(&mut chunk)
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
                        let direct = voice_start
                            && config.dictation.starts().any(|phrase| hit.eq_ignore_ascii_case(&phrase));
                        if ambient_mode && !direct && !playback.is_playing() {
                            continue;
                        }
                        if config.dictation.mode == Mode::Dictation && !config.dictation.wake && !direct {
                            continue;
                        }
                        if config.ambient.verify_wake_voice && !crate::ending::named_control(&hit) {
                            let profile = rt.voiceprint.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            let matched = profile.as_ref().is_some_and(|profile| {
                                profile.matches_wake(config.ambient.speaker_threshold, || {
                                    rt.speaker_verifier.as_ref()?.extract(wake_voice.make_contiguous()).ok()
                                })
                            });
                            wake_voice.clear();
                            if !matched {
                                if let Some(origin) = replay_origin {
                                    crate::support::with_replay(origin, |replay| replay.voice_rejected());
                                }
                                continue;
                            }
                        }
                        if ambient_mode && !direct {
                            // Ambient barge-in only: silently stop TTS so the user's speech
                            // flows directly into the rolling ambient stream without clipping.
                            info!(wake = %hit, "Ambient barge-in (stopping speech)");
                            playback.interrupt(&tts_cancel);
                            continue;
                        }

                        if crate::ending::named_control(&hit) {
                            info!(phrase = %hit, "Named voice dismissal");
                            follow_up_arm_at = None;
                            playback.interrupt(&tts_cancel);
                            wake_pcm.clear();
                            dictation_started_tx.send_replace(());
                            let _ = events.send(VoiceEvent::SpeechStopRequested { phrase: hit, draft: None }).await;
                            break;
                        }
                        info!(wake = %hit, "Wake word detected");
                        if let Some(origin) = replay_origin.take()
                            && let Some(Some(clip)) = crate::support::with_replay(origin, |replay| {
                                replay.take(origin, &config)
                            })
                            && let Err(error) = clip.queue(&hit, &config, &wake_keywords(&config))
                        {
                            warn!(%error, "Could not queue wake replay");
                        }
                        if direct || config.dictation.mode == Mode::Dictation {
                            if !dictation_ready(&rt) { break; }
                            commands.reset();
                            dictation = Some(Dictation::default());
                            dictation_capture = DictationCapture::Real;
                            pre_roll.clear();
                            vad_pcm.clear();
                            spk_audio.clear();
                            spk_pre_roll.clear();
                            spk_recording = false;
                            wake_pcm.clear();
                            ending_probe = None;
                            dictation_started_tx.send_replace(());
                            let _ = events.send(VoiceEvent::Dictating {
                                test: false,
                                origin: consent.ready(),
                            }).await;
                        }
                        let was_speaking = playback.is_playing();
                        // Instant wake-word barge-in!
                        playback.interrupt(&tts_cancel);
                        start_cue = if !was_speaking && config.voice.cue_enabled {
                            StartCue::play(&playback, config.voice.cue_volume)
                        } else { None };
                        capture_origin = consent.ready();
                        capturing = true;
                        awaiting_follow_up_speech = false;
                        capture_grace_ms = if dictation.is_some() { 15000 } else { config.voice.wake_grace_ms };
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
                        sync_speakers!();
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
                            if dictation.is_some() && quiet_samples >= 160 * 16 {
                                commands.reset();
                            }
                            let onset = !speech_seen;
                            if onset {
                                // Pre-roll already contains this hop and any queued samples.
                                let end = pre_roll.len().saturating_sub(hop.len() + vad_pcm.len());
                                command_audio.extend_from_slice(&pre_roll[..end]);
                            }
                            speech_seen = true;
                            quiet_samples = 0;
                            if onset {
                                sync_speakers!();
                                if std::mem::take(&mut awaiting_follow_up_speech) {
                                    let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Capturing)).await;
                                }
                            }
                        } else if speech_seen {
                            quiet_samples += hop.len();
                        }
                        if speech_seen {
                            command_audio.extend_from_slice(&hop);
                        }
                        let spotted = commands.feed(&hop, dictation.is_some()) && speech_seen;

                        let now = Instant::now();
                        if config.dictation.live_text {
                            if let Some(rx) = partial.as_mut() {
                                match rx.try_recv() {
                                    Ok(Some(PartialText::Dictation(body))) => {
                                        partial = None;
                                        if let Some(d) = &dictation {
                                            let preview = d.preview_text(&body);
                                            if !preview.is_empty() {
                                                let _ = events.try_send(VoiceEvent::DictationPreview(preview));
                                            }
                                        }
                                    }
                                    Ok(Some(PartialText::Assistant(text))) => {
                                        partial = None;
                                        if dictation.is_none() && !text.trim().is_empty() {
                                            let draft = format!("{} {}", preview_prefix, text).trim().to_owned();
                                            if next_preview.saturating_sub(12000 + preview_start) >= 16_000 * 15 {
                                                preview_prefix = draft.clone();
                                                preview_start = next_preview - 12000;
                                            }
                                            let _ = events.try_send(VoiceEvent::AssistantPreview(draft));
                                        }
                                    }
                                    Err(oneshot::error::TryRecvError::Empty) => {}
                                    _ => partial = None,
                                }
                            }
                            if partial.is_none() && command_audio.len() >= next_preview
                                && quiet_samples < 3200 && let Some(stt) = rt.stt.clone() {
                                // Dictation segments end on a pause or at 25s. Keep their
                                // left edge fixed so earlier words don't disappear mid-sentence.
                                let start = if dictation.is_some() { 0 } else { preview_start.min(command_audio.len()) };
                                let audio = command_audio[start..].to_vec();
                                let formatter = dictation.as_ref().map(|d| PartialFormatter::new(d.raw, &config));
                                let (tx, rx) = oneshot::channel();
                                partial = Some(rx);
                                next_preview = command_audio.len() + 12000;
                                tokio::task::spawn_blocking(move || {
                                    let text = match formatter {
                                        Some(formatter) => stt
                                            .decode(&audio, formatter.raw())
                                            .ok()
                                            .and_then(|text| formatter.text(&text))
                                            .map(PartialText::Dictation),
                                        None => stt.transcribe(&audio).ok().map(PartialText::Assistant),
                                    };
                                    let _ = tx.send(text);
                                });
                            }
                        }
                        if let Some(d) = &mut dictation {
                            d.samples += hop.len();
                            let limit = d.samples >= 16_000 * 60 * 30;
                            let pause = quiet_samples >= config.voice.end_silence_ms.clamp(700, 3000) as usize * 16;
                            if quiet_samples >= 224 * 16 {
                                commands.probe(&rt.stt, &command_audio, d.raw);
                            }
                            let confirmed = if quiet_samples >= 700 * 16 && !limit {
                                commands.dictation_result(d, &config)
                            } else { None };
                            // Continuous dictation needs a short boundary on both sides of
                            // an edit. Check once per pause, independently of live previews.
                            // Once the chunk has been extended, repeated short
                            // pauses must not keep moving the buffer limit.
                            let check_commands = quiet_samples >= 700 * 16 && quiet_samples - hop.len() < 700 * 16;
                            let edit_pause = command_audio.len() < 16_000 * 25
                                && config.dictation.continuous && !d.raw
                                && !config.dictation.delete_phrases.trim().is_empty()
                                && check_commands;
                            let chunk = buffer_chunk_ready(command_audio.len(), quiet_samples)
                                && command_audio.len() >= d.chunk_hold_until;
                            if limit || (speech_seen && (confirmed.is_some() || pause || check_commands || chunk)) {
                                let boundary = if limit { Boundary::Limit }
                                    else if pause && !config.dictation.continuous { Boundary::Finish }
                                    else if pause { Boundary::Pause }
                                    else if edit_pause { Boundary::EditPause }
                                    else if check_commands { Boundary::CommandPause }
                                    else { Boundary::Chunk };
                                partial = None;
                                let done = if let Some(words) = confirmed {
                                    info!(quiet_ms = quiet_samples / 16, "Confirmed dictation keyword");
                                    command_audio.clear();
                                    dictation.as_mut().unwrap().previous = None;
                                    apply_segment(&mut dictation, Some(words), &config, &events, Boundary::Pause).await
                                } else {
                                    if matches!(boundary, Boundary::Finish | Boundary::Limit) {
                                        capturing = false;
                                        sync_speakers!();
                                    }
                                    finish_segment(&mut dictation, &mut command_audio, &mut rt, &config, &events,
                                        boundary).await
                                };
                                if !command_audio.is_empty() {
                                    continue;
                                }
                                next_preview = 12000;
                                commands.reset();
                                speech_seen = false;
                                quiet_samples = 0;
                                capture_started_at = now;
                                capture_grace_ms = 120_000;
                                pre_roll.clear();
                                if done {
                                    capturing = false;
                                    dictation_capture = DictationCapture::None;
                                    vad_pcm.clear();
                                    sync_speakers!();
                                    let _ = events.send(VoiceEvent::PhaseChanged(VoicePhase::Listening)).await;
                                    break;
                                }
                                sync_speakers!();
                            }
                            continue;
                        }
                        // Check only the last four seconds once per short pause.
                        // The final transcript always comes from the complete buffer.
                        // Scheduling stalls aren't silence in the microphone stream.
                        let quiet = Duration::from_millis((quiet_samples / 16) as u64);
                        if spotted {
                            commands.probe(&rt.stt, &command_audio, false);
                        }
                        let confirmed = commands.assistant_result(&config);
                        if speech_seen && quiet >= Duration::from_millis(224)
                            && ending_probe.is_none() && config.voice.end_silence_ms > 400
                            && let Some(stt) = rt.stt.clone()
                        {
                            let start = command_audio.len().saturating_sub(4 * 16_000);
                            let tail = command_audio[start..].to_vec();
                            let vocab = config.vocabulary.clone();
                            let controls = config.voice.stop_phrases.clone();
                            let finishes = config.voice.finish_phrases.clone();
                            let (tx, rx) = oneshot::channel();
                            ending_probe = Some(rx);
                            tokio::task::spawn_blocking(move || {
                                if !tx.is_closed() {
                                    let mut dismissal = None;
                                    let done = stt.transcribe(&tail).is_ok_and(|s| {
                                        dismissal = crate::ending::dismissal_suffix(&s, &controls).map(|(_, phrase)| phrase);
                                        let fixed = apply_vocabulary(&s, &vocab);
                                        crate::ending::configured_ending(&fixed, start == 0, &finishes).is_some()
                                    });
                                    let _ = tx.send((done, dismissal));
                                }
                            });
                        }
                        let probe = ending_probe.as_mut().and_then(|rx| rx.try_recv().ok());
                        if let Some((_, Some(phrase))) = probe {
                            playback.interrupt(&tts_cancel);
                            last_dismissal = Some(Instant::now());
                            dictation_started_tx.send_replace(());
                            capturing = false;
                            follow_up_arm_at = None;
                            ending_probe = None;
                            pre_roll.clear();
                            command_audio.clear();
                            vad_pcm.clear();
                            sync_speakers!();
                            let _ = events.send(VoiceEvent::SpeechStopRequested { phrase, draft: None }).await;
                            break;
                        }
                        let explicit_end = speech_seen && (confirmed.is_some() || matches!(probe, Some((true, _))));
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
                            sync_speakers!();
                            let _ = events
                                .send(VoiceEvent::PhaseChanged(VoicePhase::Listening))
                                .await;
                        } else if explicit_end || end_silence || max_reached {
                            let reason = if confirmed.is_some() { "keyword" } else if explicit_end { "spoken" } else if max_reached { "limit" } else { "silence" };
                            info!(reason, quiet_ms = quiet.as_millis() as u64,
                                audio_ms = command_audio.len() / 16, "Voice capture ended");
                            ending_probe = None;
                            capturing = false;
                            sync_speakers!();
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
                                let setup = config.panel.setup_pending;
                                let dictation_started = dictation_started_tx.subscribe();
                                tokio::task::spawn_blocking(move || {
                                    let start = std::time::Instant::now();
                                    let result = confirmed.map_or_else(|| recognizer.transcribe(&audio), Ok);
                                    if dictation_started.has_changed().unwrap_or(true) {
                                        return;
                                    }
                                    match result {
                                        Ok(raw) => {
                                            let _ = ev_tx.blocking_send(VoiceEvent::TranscriptionTime(
                                                start.elapsed().as_millis() as u64,
                                            ));
                                            let fixed = apply_vocabulary(&raw, &vocab);
                                            let trimmed = fixed.trim().to_string();
                                            if setup {
                                                let _ = ev_tx.blocking_send(VoiceEvent::PhaseChanged(VoicePhase::Listening));
                                                let _ = ev_tx.blocking_send(VoiceEvent::SetupTranscript(trimmed));
                                            } else if !trimmed.is_empty() {
                                                let _ = ev_tx
                                                    .blocking_send(VoiceEvent::Transcript(
                                                        trimmed, dictation_started,
                                                        capture_origin,
                                                    ));
                                            } else {
                                                let _ = ev_tx.blocking_send(
                                                    VoiceEvent::PhaseChanged(VoicePhase::Listening),
                                                );
                                            }
                                        }
                                        Err(e) => {
                                            warn!(error = %e, "Speech recognition error");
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
                            if ambient_quiet >= 224 * 16 { commands.reset(); }
                            ambient_quiet = 0;
                            if !ambient_recording {
                                commands.reset();
                                ambient_origin = consent.ready();
                                ambient_recording = true;
                                ambient_speech_samples = 0;
                                ambient_audio.clear();
                                let end = pre_roll.len().saturating_sub(hop.len() + vad_pcm.len());
                                ambient_audio.extend_from_slice(&pre_roll[..end]);
                                commands.feed(&ambient_audio, false);
                            }
                            ambient_speech_samples += hop.len();
                            ambient_last_speech_at = Instant::now();
                        }
                        if ambient_recording {
                            ambient_audio.extend_from_slice(&hop);
                            if !ambient_speech { ambient_quiet += hop.len(); }
                            if commands.feed(&hop, false) {
                                commands.probe(&rt.stt, &ambient_audio, false);
                            } else if ambient_quiet == 224 * 16 && !config.voice.finish_phrases.trim().is_empty() {
                                commands.transcribe(&rt.stt, &ambient_audio, false);
                            }
                            let confirmed = commands.assistant_result(&config);
                            let silence_done = ambient_last_speech_at.elapsed()
                                >= Duration::from_millis(config.ambient.ambient_end_silence_ms);
                            let max_samples =
                                (config.ambient.ambient_max_turn_secs as usize) * 16_000;
                            let max_done = ambient_audio.len() >= max_samples;
                            if confirmed.is_some() || silence_done || max_done {
                                ambient_recording = false;
                                let audio = std::mem::take(&mut ambient_audio);
                                let speech_samples = ambient_speech_samples;
                                ambient_speech_samples = 0;

                                // Ignore tiny coughs / clicks (< 350 ms of actual speech).
                                if speech_samples >= 5_600 {
                                    let duration_ms = (speech_samples as u64 * 1_000) / 16_000;
                                    let vocab = config.vocabulary.clone();
                                    let finishes = config.voice.finish_phrases.clone();
                                    let stt_ref = rt.stt.clone();
                                    let sv_ref = rt.speaker_verifier.clone();
                                    let vp_arc = rt.voiceprint.clone();
                                    let ev_tx = events.clone();

                                    if let Some(recognizer) = stt_ref {
                                        let dictation_started = dictation_started_tx.subscribe();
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
                                            let result = confirmed.map_or_else(|| recognizer.transcribe(&audio), Ok);
                                            if dictation_started.has_changed().unwrap_or(true) {
                                                return;
                                            }
                                            if let Ok(raw) = result {
                                                let _ = ev_tx.blocking_send(VoiceEvent::TranscriptionTime(
                                                    start.elapsed().as_millis() as u64,
                                                ));
                                                let fixed = apply_vocabulary(&raw, &vocab);
                                                let trimmed = match crate::ending::explicit_finish(&fixed, &finishes) {
                                                    Some(crate::ending::Ending::Send(body)) => body.to_owned(),
                                                    Some(crate::ending::Ending::Dismiss) => return,
                                                    _ => fixed.trim().to_string(),
                                                };
                                                if !trimmed.is_empty() {
                                                    let _ = ev_tx.blocking_send(
                                                        VoiceEvent::AmbientUtterance {
                                                            origin: ambient_origin,
                                                            transcript: trimmed,
                                                            speaker_score,
                                                            duration_ms,
                                                            dictation_started,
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
                    || dictation.is_some()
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
