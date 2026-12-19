#[cfg(test)]
use std::net::TcpListener;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

#[cfg(test)]
use reqwest::Client;
use serde_json::json;
use tracing::{info, warn};

use crate::cue::PLAYBACK_SAMPLE_RATE;
use crate::error::VoiceError;
use crate::playback::AudioSink;
use crate::preprocess::prepare_for_speech;
#[cfg(test)]
use crate::tts::StreamingOutputNormalizer;
use crate::tts::{SpeakRequest, StreamingAudioDecoder, TtsEngine};

#[cfg(test)]
fn local_client(timeout: u64) -> Result<Client, VoiceError> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        // Limit stalls while allowing long utterances that keep producing.
        .read_timeout(Duration::from_secs(timeout))
        .build()
        .map_err(|e| VoiceError::Tts(e.to_string()))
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

#[cfg(test)]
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
    use std::sync::Mutex;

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
        PLAYBACK_SAMPLE_RATE
    }

    fn clean_text_for_model(&self, text: &str, expressive: bool) -> String {
        let m = self.model.to_ascii_lowercase();
        if m.contains("orpheus") {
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
