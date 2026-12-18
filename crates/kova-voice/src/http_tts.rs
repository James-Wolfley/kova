use std::collections::HashSet;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use base64::Engine;
use kova_core::{FishPlaybackMode, KovaPaths, NativeEngineStatus, Qwen3TtsMode};
use reqwest::{Client, multipart};
use serde_json::json;
use tracing::{debug, info, warn};

use crate::cue::PLAYBACK_SAMPLE_RATE;
use crate::error::VoiceError;
use crate::playback::AudioSink;
use crate::preprocess::{prepare_for_fish_s2, prepare_for_maya1, prepare_for_speech};
use crate::tts::{
    SpeakRequest, StreamingAudioDecoder, StreamingOutputNormalizer, TtsEngine,
    ensure_normalized_wav, normalize_speech_output, parse_wav_bytes, resample_linear,
};

// The CLI and daemon can run different checkpoints at the same time.
// Neither upstream accepts a pre-bound socket, so release it before spawn.
fn sidecar_port() -> Result<u16, VoiceError> {
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .map_err(|e| VoiceError::Tts(format!("Cannot allocate local speech port: {e}")))
}

#[cfg(target_os = "linux")]
mod fish_linux;

fn local_client(timeout: u64) -> Result<Client, VoiceError> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        // Limit stalls while allowing long utterances that keep producing.
        .read_timeout(Duration::from_secs(timeout))
        .build()
        .map_err(|e| VoiceError::Tts(e.to_string()))
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file() && metadata.len() > 0
}

/// Search Kova's per-user bin directory, then absolute PATH entries.
pub fn find_native_engine(paths: &KovaPaths, name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let name = &format!("{name}.exe");
    let managed = paths.engines_bin_dir().join(name);
    if executable(&managed) {
        return Some(managed);
    }
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            if !dir.is_absolute() {
                continue;
            }
            let cand = dir.join(name);
            if executable(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

pub fn inspect_native_engines(paths: &KovaPaths) -> NativeEngineStatus {
    let s2_path = find_native_engine(paths, "s2");
    let qwen_tts_path = find_native_engine(paths, "qwen-tts-server");
    NativeEngineStatus {
        s2_installed: s2_path.is_some(),
        s2_path,
        qwen_tts_installed: qwen_tts_path.is_some(),
        qwen_tts_path,
    }
}

struct ManagedSidecar {
    name: &'static str,
    child: Mutex<Option<Child>>,
    port: u16,
}

impl ManagedSidecar {
    fn spawn(
        name: &'static str,
        bin: &Path,
        args: &[String],
        cwd: Option<&Path>,
        extra_env: &[(&str, &str)],
        port: u16,
        health_path: Option<&str>,
    ) -> Result<Self, VoiceError> {
        let mut cmd = Command::new(bin);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        // Ensure sibling libggml*.so libraries in the binary's directory are always discoverable.
        #[cfg(unix)]
        if let Some(bin_dir) = bin.parent() {
            let mut ld = bin_dir.to_string_lossy().into_owned();
            if let Ok(existing) = std::env::var("LD_LIBRARY_PATH") {
                if !existing.is_empty() {
                    ld.push(':');
                    ld.push_str(&existing);
                }
            }
            cmd.env("LD_LIBRARY_PATH", ld);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }

        let child = cmd
            .spawn()
            .map_err(|e| VoiceError::Tts(format!("failed to start {name} ({}): {e}", bin.display())))?;
        let sidecar = Self {
            name,
            child: Mutex::new(Some(child)),
            port,
        };

        // Wait up to 90s for GPU weight load & loopback listener readiness.
        let deadline = Instant::now() + Duration::from_secs(90);
        let probe_client = health_path
            .map(|_| {
                reqwest::blocking::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(2))
                    .build()
                    .map_err(|e| VoiceError::Tts(e.to_string()))
            })
            .transpose()?;

        while Instant::now() < deadline {
            if let Some(ch) = sidecar.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                if let Ok(Some(status)) = ch.try_wait() {
                    return Err(VoiceError::Tts(format!(
                        "{name} exited during startup with status {status}"
                    )));
                }
            }
            let ready = if let (Some(hp), Some(probe_client)) = (health_path, &probe_client) {
                let url = format!("http://127.0.0.1:{port}{hp}");
                probe_client
                    .get(&url)
                    .send()
                    .map(|r| r.status().is_success())
                    .unwrap_or(false)
            } else {
                TcpStream::connect(("127.0.0.1", port)).is_ok()
            };
            if ready {
                info!(engine = name, port, "Managed native Vulkan TTS engine ready");
                return Ok(sidecar);
            }
            // TCP-only readiness needs no HTTP worker and can be checked cheaply.
            std::thread::sleep(Duration::from_millis(if health_path.is_some() { 200 } else { 25 }));
        }

        Err(VoiceError::Tts(format!(
            "{name} timed out waiting for loopback port {port}"
        )))
    }
}

impl Drop for ManagedSidecar {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            info!(engine = self.name, port = self.port, "Stopping managed TTS sidecar (freeing VRAM)");
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// Both the daemon's blocking worker and the standalone CLI use this API.
// Dropping the future interrupts even a stalled request or body read.
fn run_cancellable(
    cancel: &AtomicBool,
    request: impl std::future::Future<Output = Result<(), VoiceError>>,
) -> Result<(), VoiceError> {
    let run = async {
        let cancelled = async {
            while !cancel.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => Err(VoiceError::Cancelled),
            result = request => result,
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return handle.block_on(run);
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| VoiceError::Tts(format!("TTS runtime failed: {e}")))?
        .block_on(run)
}

async fn stream_http_audio(
    mut resp: reqwest::Response,
    default_rate: u32,
    normalize_output: bool,
    sink: &dyn AudioSink,
    cancel: &Arc<AtomicBool>,
) -> Result<(), VoiceError> {
    let mut decoder = StreamingAudioDecoder::new(header_sample_rate(&resp).unwrap_or(default_rate));
    if normalize_output {
        decoder.align_blocks();
    }
    let mut agc = StreamingOutputNormalizer::default();
    sink.measure_http_cadence();
    loop {
        let chunk = resp
            .chunk()
            .await
            .map_err(|e| VoiceError::Tts(format!("TTS audio stream read failed: {e}")))?;
        if cancel.load(Ordering::SeqCst) {
            return Err(VoiceError::Cancelled);
        }
        let mut samples = match &chunk {
            Some(bytes) => decoder.push(bytes),
            None => decoder.finish(),
        }
        .map_err(|e| VoiceError::Tts(format!("TTS audio decode failed: {e}")))?;
        if !samples.is_empty() {
            if normalize_output {
                for block in samples.chunks_mut(PLAYBACK_SAMPLE_RATE as usize / 25) {
                    agc.process(block);
                }
            }
            sink.push_samples(&samples, cancel)?;
        }
        if chunk.is_none() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod helper_tests {
    use super::*;
    use std::io::{Read, Write};

    #[derive(Default)]
    struct Output {
        pcm: Mutex<Vec<f32>>,
    }

    impl AudioSink for Output {
        fn push_samples(&self, samples: &[f32], cancel: &Arc<AtomicBool>) -> Result<(), VoiceError> {
            self.pcm.lock().unwrap().extend_from_slice(samples);
            cancel.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn finish_utterance(&self) {}
    }

    #[test]
    fn local_pcm_reaches_offline_sink_before_eof_and_cancel_interrupts_stalled_read() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\n\x00\x40\x00\xc0")
                .unwrap();
            // No EOF until the client drops the request.
            match stream.read(&mut [0]) {
                Ok(0) => {}
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                result => panic!("expected client disconnect, got {result:?}"),
            }
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let sink = Output::default();
        let result = run_cancellable(&cancel, async {
            let response = local_client(3)?.get(url).send().await.unwrap();
            stream_http_audio(response, PLAYBACK_SAMPLE_RATE, false, &sink, &cancel).await
        });
        assert!(matches!(result, Err(VoiceError::Cancelled)));
        assert_eq!(*sink.pcm.lock().unwrap(), [0.5, -0.5]);
        server.join().unwrap();
    }
}

// ---------------------------------------------------------------------------
// Tier 3B: Qwen3-TTS 1.7B Q8_0 (ServeurpersoCom/qwentts.cpp Vulkan sidecar)
// ---------------------------------------------------------------------------

pub struct Qwen3SidecarTts {
    _sidecar: ManagedSidecar,
    base_url: String,
    mode: Qwen3TtsMode,
    client: Client,
    registered_voices: Mutex<HashSet<String>>,
}

impl Qwen3SidecarTts {
    pub fn load(
        paths: &KovaPaths,
        talker_gguf: &Path,
        codec_gguf: &Path,
        mode: Qwen3TtsMode,
    ) -> Result<Self, VoiceError> {
        if !talker_gguf.is_file() {
            return Err(VoiceError::MissingModel(talker_gguf.display().to_string()));
        }
        if !codec_gguf.is_file() {
            return Err(VoiceError::MissingModel(codec_gguf.display().to_string()));
        }
        let bin = find_native_engine(paths, "qwen-tts-server").ok_or_else(|| {
            VoiceError::Tts(
                if cfg!(windows) {
                    "Missing qwen-tts-server.exe. See windows.md and run python install-tts-engines.py qwen."
                } else {
                    "Qwen3-TTS native engine (`qwen-tts-server`) not installed. Run ./scripts/build-tts-engines.sh qwen."
                }.into(),
            )
        })?;

        let port = sidecar_port()?;
        let args = vec![
            "--model".into(),
            talker_gguf.to_string_lossy().into_owned(),
            "--codec".into(),
            codec_gguf.to_string_lossy().into_owned(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
        ];
        let sidecar = ManagedSidecar::spawn(
            "qwen-tts-server",
            &bin,
            &args,
            None,
            &[],
            port,
            Some("/health"),
        )?;
        let client = local_client(120)?;

        Ok(Self {
            _sidecar: sidecar,
            base_url: format!("http://127.0.0.1:{port}"),
            mode,
            client,
            registered_voices: Mutex::new(HashSet::new()),
        })
    }

    async fn ensure_cloned_voice_registered(
        &self,
        voice_id: &str,
        wav_path: &Path,
        ref_text: &str,
    ) -> Result<(), VoiceError> {
        {
            let guard = self.registered_voices.lock().unwrap_or_else(|e| e.into_inner());
            if guard.contains(voice_id) {
                return Ok(());
            }
        }
        let wav_bytes = std::fs::read(wav_path).map_err(|e| {
            VoiceError::Tts(format!(
                "failed to read cloned voice WAV {}: {e}",
                wav_path.display()
            ))
        })?;
        let wav_b64 = base64::engine::general_purpose::STANDARD.encode(&wav_bytes);
        let body = json!({
            "name": voice_id,
            "ref_text": ref_text,
            "wav_b64": wav_b64,
        });
        let resp = self
            .client
            .post(format!("{}/v1/audio/voices", self.base_url))
            .json(&body)
            .send()
            .await
            .map_err(|e| VoiceError::Tts(format!("Qwen3-TTS voice register failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().await.unwrap_or_default();
            return Err(VoiceError::Tts(format!(
                "Qwen3-TTS voice register HTTP {status}: {detail}"
            )));
        }
        self.registered_voices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(voice_id.to_string());
        info!(voice = %voice_id, "Registered zero-shot cloned voice on Qwen3-TTS");
        Ok(())
    }
}

impl TtsEngine for Qwen3SidecarTts {
    fn name(&self) -> &'static str {
        "qwen3-tts-1.7b-vulkan"
    }

    fn synthesize_stream(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError> {
        run_cancellable(cancel, self.stream_speech(req, sink, cancel))
    }
}

impl Qwen3SidecarTts {
    async fn stream_speech(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError> {
        let cleaned = prepare_for_speech(&req.text, false);
        if cleaned.is_empty() {
            return Ok(());
        }
        // Only CustomVoice accepts a built-in speaker. VoiceDesign rejects
        // speaker IDs, and Base requires registration before using a name.
        let mut voice_name = String::new();
        if self.mode == Qwen3TtsMode::CustomVoice {
            voice_name = req.voice.trim().to_string();
        }
        if self.mode == Qwen3TtsMode::Base {
            if let (Some(ref_id), Some(wav_path)) =
                (req.reference_id.as_deref(), req.reference_wav.as_deref())
            {
                let ref_text = req.reference_text.as_deref().unwrap_or("");
                self.ensure_cloned_voice_registered(ref_id, wav_path, ref_text)
                    .await?;
                voice_name = ref_id.to_string();
            }
        }

        let mut body = json!({
            "input": cleaned,
            "language": req.language.as_deref().unwrap_or("English"),
            "response_format": "pcm",
        });
        if !voice_name.is_empty() {
            body["voice"] = json!(voice_name);
        }
        if self.mode == Qwen3TtsMode::VoiceDesign {
            if let Some(ref desc) = req.voice_description {
                if !desc.trim().is_empty() {
                    body["instructions"] = json!(desc.trim());
                }
            }
        }

        let started = Instant::now();
        let resp = self
            .client
            .post(format!("{}/v1/audio/speech", self.base_url))
            .json(&body)
            .send()
            .await
            .map_err(|e| VoiceError::Tts(format!("Qwen3-TTS request failed: {e}")))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().await.unwrap_or_default();
            return Err(VoiceError::Tts(format!(
                "Qwen3-TTS HTTP {status}: {detail}"
            )));
        }

        stream_http_audio(resp, PLAYBACK_SAMPLE_RATE, false, sink, cancel).await?;
        debug!(
            elapsed_ms = started.elapsed().as_millis(),
            mode = ?self.mode,
            "Qwen3-TTS utterance finished"
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tier 3C: Fish Audio S2 Pro 4.6B Dual-AR (rodrigomatta/s2.cpp Vulkan sidecar)
// ---------------------------------------------------------------------------

pub struct FishS2SidecarTts {
    _sidecar: Option<ManagedSidecar>,
    #[cfg(target_os = "linux")]
    listener: fish_linux::Listener,
    base_url: String,
    client: Client,
}

impl FishS2SidecarTts {
    pub fn load(
        paths: &KovaPaths,
        gguf_path: &Path,
        tokenizer_path: &Path,
    ) -> Result<Self, VoiceError> {
        Self::load_for(paths, gguf_path, tokenizer_path, false)
    }

    pub(crate) fn load_for(
        paths: &KovaPaths,
        gguf_path: &Path,
        tokenizer_path: &Path,
        _render: bool,
    ) -> Result<Self, VoiceError> {
        if !gguf_path.is_file() {
            return Err(VoiceError::MissingModel(gguf_path.display().to_string()));
        }
        if !tokenizer_path.is_file() {
            return Err(VoiceError::MissingModel(
                tokenizer_path.display().to_string(),
            ));
        }
        let bin = find_native_engine(paths, "s2").ok_or_else(|| {
            VoiceError::Tts(
                if cfg!(windows) {
                    "Missing s2.exe. See windows.md for licensing and installation."
                } else {
                    "Fish S2 Pro native engine (`s2`) not installed. Run ./scripts/build-tts-engines.sh s2."
                }.into(),
            )
        })?;

        // Linux checks listener ownership before reusing the resident helper.
        #[cfg(target_os = "linux")]
        let port: u16 = 4198;
        #[cfg(not(target_os = "linux"))]
        let port = sidecar_port()?;
        let args = vec![
            "-m".into(),
            gguf_path.to_string_lossy().into_owned(),
            "-t".into(),
            tokenizer_path.to_string_lossy().into_owned(),
            "--vulkan".into(),
            "0".into(),
            "--dynamic-normalize".into(),
            "--normalize".into(),
            "--server".into(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
        ];
        #[cfg(target_os = "linux")]
        let (sidecar, listener) = fish_linux::start(
            &bin, &args, gguf_path, tokenizer_path, port, _render,
        )?;
        #[cfg(not(target_os = "linux"))]
        let sidecar = Some(ManagedSidecar::spawn(
            "s2",
            &bin,
            &args,
            tokenizer_path.parent(),
            &[],
            port,
            None,
        )?);
        let client = local_client(180)?;

        Ok(Self {
            _sidecar: sidecar,
            #[cfg(target_os = "linux")]
            listener,
            base_url: format!("http://127.0.0.1:{port}"),
            client,
        })
    }
}

impl FishS2SidecarTts {
    fn build_form(
        cleaned: &str,
        params_json: &str,
        ref_payload: Option<&(Vec<u8>, String, String)>,
    ) -> Result<multipart::Form, VoiceError> {
        let mut form = multipart::Form::new()
            .text("text", cleaned.to_string())
            .text("params", params_json.to_string());
        if let Some((bytes, fname, ref_text)) = ref_payload {
            let part = multipart::Part::bytes(bytes.clone())
                .file_name(fname.clone())
                .mime_str("audio/wav")
                .map_err(|e| VoiceError::Tts(e.to_string()))?;
            form = form
                .part("reference", part)
                .text("reference_text", ref_text.clone());
        }
        Ok(form)
    }

    async fn send_generate(
        &self,
        cleaned: &str,
        params_json: &str,
        ref_payload: Option<&(Vec<u8>, String, String)>,
    ) -> Result<reqwest::Response, VoiceError> {
        let busy_deadline = Instant::now() + Duration::from_secs(20);
        loop {
            #[cfg(target_os = "linux")]
            self.listener.check()?;
            let form = Self::build_form(cleaned, params_json, ref_payload)?;
            let url = format!("{}/generate", self.base_url);
            let resp = self.client
                .post(url)
                .multipart(form)
                .send()
                .await
                .map_err(|e| VoiceError::Tts(format!("Fish S2 Pro request failed: {e}")))?;

            if resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                && Instant::now() < busy_deadline
            {
                debug!("Fish S2 Pro busy finishing prior utterance; waiting briefly before retry");
                drop(resp);
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            if !resp.status().is_success() {
                let status = resp.status();
                let detail = resp.text().await.unwrap_or_default();
                return Err(VoiceError::Tts(format!(
                    "Fish S2 Pro HTTP {status}: {detail}"
                )));
            }
            return Ok(resp);
        }
    }
}

impl TtsEngine for FishS2SidecarTts {
    fn name(&self) -> &'static str {
        "fish-s2-pro-vulkan"
    }

    fn synthesize_stream(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError> {
        run_cancellable(cancel, self.stream_speech(req, sink, cancel))
    }
}

impl FishS2SidecarTts {
    async fn stream_speech(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError> {
        let cleaned = prepare_for_fish_s2(&req.text, req.expressive);
        if cleaned.is_empty() {
            return Ok(());
        }

        let temp = req.temperature.unwrap_or(0.60).clamp(0.2, 1.2);
        let top_p = req.top_p.unwrap_or(0.70).clamp(0.3, 1.0);
        let top_k = req.top_k.unwrap_or(20).clamp(5, 100);
        // Let the playback queue see actual generation gaps. A second
        // startup buffer in s2 would hide the first few seconds of cadence.
        let params_json = match req.playback_mode {
            FishPlaybackMode::FullUtterance => json!({
                "stream": false,
                "chunked": false,
                "temperature": temp,
                "top_p": top_p,
                "top_k": top_k
            }),
            FishPlaybackMode::SentenceBySentence => json!({
                "stream": true,
                "chunked": true,
                "segment_sentences": true,
                "sentence_pause_ms": 140,
                "stream_start_buffer_ms": 0,
                "temperature": temp,
                "top_p": top_p,
                "top_k": top_k
            }),
            FishPlaybackMode::LiveStream => json!({
                "stream": true,
                "chunked": true,
                "stream_start_buffer_ms": 0,
                "temperature": temp,
                "top_p": top_p,
                "top_k": top_k
            }),
        }
        .to_string();

        let mut ref_payload: Option<(Vec<u8>, String, String)> = None;
        if let Some(wav_path) = req.reference_wav.as_deref() {
            if wav_path.is_file() {
                if let Ok(true) = ensure_normalized_wav(wav_path) {
                    info!(path = %wav_path.display(), "Auto-normalized quiet voice reference clip to studio loudness");
                }
                match std::fs::read(wav_path) {
                    Ok(bytes) => {
                        let fname = wav_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("reference.wav")
                            .to_string();
                        let ref_text = req
                            .reference_text
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("Hello, this is my reference voice sample.")
                            .to_string();
                        ref_payload = Some((bytes, fname, ref_text));
                    }
                    Err(err) => {
                        warn!(error = %err, path = %wav_path.display(), "Could not read Fish S2 reference WAV");
                    }
                }
            }
        }

        let started = Instant::now();
        let resp = self
            .send_generate(&cleaned, &params_json, ref_payload.as_ref())
            .await?;

        if req.playback_mode == FishPlaybackMode::FullUtterance {
            let wav_bytes = resp
                .bytes()
                .await
                .map_err(|e| VoiceError::Tts(format!("Fish S2 Pro WAV read failed: {e}")))?;
            if cancel.load(Ordering::SeqCst) {
                return Err(VoiceError::Cancelled);
            }
            let (sr, mono) = parse_wav_bytes(&wav_bytes)
                .map_err(|e| VoiceError::Tts(format!("Fish S2 Pro WAV decode failed: {e}")))?;
            let mut samples = if sr != PLAYBACK_SAMPLE_RATE {
                resample_linear(&mono, sr, PLAYBACK_SAMPLE_RATE)
            } else {
                mono
            };
            normalize_speech_output(&mut samples);
            let audio_secs = samples.len() as f32 / PLAYBACK_SAMPLE_RATE as f32;
            debug!(
                elapsed_ms = started.elapsed().as_millis(),
                audio_secs,
                mode = "full_utterance",
                "Fish S2 Pro full utterance rendered; starting smooth playback"
            );
            sink.push_samples(&samples, cancel)?;
        } else {
            stream_http_audio(resp, 44_100, true, sink, cancel).await?;
            debug!(
                elapsed_ms = started.elapsed().as_millis(),
                mode = req.playback_mode.as_str(),
                "Fish S2 Pro utterance finished"
            );
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Remote OpenAI-Compatible TTS Server (`/v1/audio/speech`)
// ---------------------------------------------------------------------------

pub struct RemoteOpenAiTts {
    endpoint: String,
    api_key: Option<String>,
    model: String,
    default_voice: String,
    response_format: String,
    supports_stream_format: AtomicBool,
    client: reqwest::Client,
}

impl RemoteOpenAiTts {
    pub fn new(
        base_url: &str,
        api_key: Option<String>,
        model: String,
        default_voice: String,
        response_format: String,
    ) -> Result<Self, VoiceError> {
        let trimmed = base_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(VoiceError::Tts(
                "Remote TTS server URL is empty (configure in Voice & Audio -> Remote TTS).".into(),
            ));
        }
        let endpoint = if trimmed.ends_with("/audio/speech") {
            trimmed.to_string()
        } else if trimmed.ends_with("/v1") || trimmed.contains("/v1/") {
            format!("{trimmed}/audio/speech")
        } else {
            format!("{trimmed}/v1/audio/speech")
        };
        // Never forward local synthesis requests through a system proxy.
        let mut builder = reqwest::Client::builder();
        if reqwest::Url::parse(&endpoint).is_ok_and(|url| {
            let host = url.host_str().unwrap_or_default();
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }) {
            builder = builder.no_proxy();
        }
        let client = builder
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| VoiceError::Tts(e.to_string()))?;

        info!(endpoint = %endpoint, model = %model, "Remote OpenAI-compatible TTS configured");
        Ok(Self {
            endpoint,
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            model: if model.trim().is_empty() {
                "tts-1".into()
            } else {
                model.trim().to_string()
            },
            default_voice: if default_voice.trim().is_empty() {
                "alloy".into()
            } else {
                default_voice.trim().to_string()
            },
            response_format: if response_format.trim().eq_ignore_ascii_case("wav") {
                "wav".into()
            } else {
                "pcm".into()
            },
            supports_stream_format: AtomicBool::new(true),
            client,
        })
    }

    fn default_pcm_rate(&self) -> u32 {
        let m = self.model.to_ascii_lowercase();
        if m.contains("s2") || m.contains("fish") {
            44_100
        } else {
            PLAYBACK_SAMPLE_RATE
        }
    }

    fn clean_text_for_model(&self, text: &str, expressive: bool) -> String {
        let m = self.model.to_ascii_lowercase();
        if m.contains("s2") || m.contains("fish") {
            prepare_for_fish_s2(text, expressive)
        } else if m.contains("maya") {
            prepare_for_maya1(text, expressive)
        } else if m.contains("orpheus") {
            prepare_for_speech(text, expressive)
        } else {
            prepare_for_speech(text, false)
        }
    }

    async fn send_speech(&self, body: serde_json::Value) -> Result<reqwest::Response, VoiceError> {
        let mut req = self.client.post(&self.endpoint).json(&body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        req.send()
            .await
            .map_err(|e| VoiceError::Tts(format!("Remote TTS request failed: {e}")))
    }
}

fn header_sample_rate(resp: &reqwest::Response) -> Option<u32> {
    if let Some(sr) = resp
        .headers()
        .get("x-audio-sample-rate")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&r| (8_000..=192_000).contains(&r))
    {
        return Some(sr);
    }
    if let Some(ct) = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        for part in ct.split(';').skip(1) {
            let kv = part.trim();
            if let Some(val) = kv.strip_prefix("rate=") {
                if let Ok(r) = val.trim().parse::<u32>() {
                    if (8_000..=192_000).contains(&r) {
                        return Some(r);
                    }
                }
            }
        }
    }
    None
}

impl TtsEngine for RemoteOpenAiTts {
    fn name(&self) -> &'static str {
        "remote-openai-tts"
    }

    fn synthesize_stream(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError> {
        run_cancellable(cancel, self.stream_speech(req, sink, cancel))
    }
}

impl RemoteOpenAiTts {
    async fn stream_speech(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError> {
        let cleaned = self.clean_text_for_model(&req.text, req.expressive);
        if cleaned.is_empty() {
            return Ok(());
        }
        let voice = if req.voice.trim().is_empty() {
            self.default_voice.as_str()
        } else {
            req.voice.trim()
        };

        let make_body = |with_stream_format: bool| {
            let mut b = json!({
                "model": self.model,
                "input": cleaned,
                "voice": voice,
                "response_format": self.response_format,
                "speed": req.speed.clamp(0.5, 2.0),
            });
            if with_stream_format {
                b["stream_format"] = json!("audio");
            }
            b
        };

        let started = Instant::now();
        let tried_stream = self.supports_stream_format.load(Ordering::Relaxed);
        let mut resp = self.send_speech(make_body(tried_stream)).await?;

        // Graceful fallback for older OpenAI-compatible servers that reject `stream_format: "audio"`.
        let retry = tried_stream
            && matches!(
                resp.status(),
                reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNPROCESSABLE_ENTITY
            );
        if retry {
            warn!(
                endpoint = %self.endpoint,
                status = %resp.status(),
                "Remote TTS rejected request; retrying without stream_format"
            );
            drop(resp);
            resp = self.send_speech(make_body(false)).await?;
        }

        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().await.unwrap_or_default();
            return Err(VoiceError::Tts(format!(
                "Remote TTS HTTP {status}: {}",
                detail.chars().take(180).collect::<String>()
            )));
        }

        let ttfb_ms = started.elapsed().as_millis();
        let default_rate = header_sample_rate(&resp).unwrap_or_else(|| self.default_pcm_rate());
        let mut decoder = StreamingAudioDecoder::new(default_rate);
        let mut received_audio = false;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| VoiceError::Tts(format!("Remote TTS audio stream read failed: {e}")))?
        {
            if cancel.load(Ordering::SeqCst) {
                return Err(VoiceError::Cancelled);
            }
            let samples = decoder
                .push(&chunk)
                .map_err(|e| VoiceError::Tts(format!("Remote TTS audio decode failed: {e}")))?;
            if !samples.is_empty() {
                sink.push_samples(&samples, cancel)?;
                received_audio = true;
            }
        }
        if !received_audio {
            return Err(VoiceError::Tts("Remote TTS returned no audio".into()));
        }
        // A bad voice can also cause a 400/422. Cache only a successful fallback.
        if retry {
            self.supports_stream_format.store(false, Ordering::Relaxed);
        }
        info!(
            ttfb_ms,
            elapsed_ms = started.elapsed().as_millis(),
            model = %self.model,
            format = %self.response_format,
            "Remote TTS streamed utterance"
        );
        Ok(())
    }
}
