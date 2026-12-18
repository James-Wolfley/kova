use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use kova_core::TtsConfig;
use kova_voice::{AudioSink, SpeakRequest, TtsEngine, VoiceError, http_tts::RemoteOpenAiTts};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::Notify;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(5);
const PCM: &[u8] = &[0, 64, 0, 192, 0, 32, 0, 224];

#[derive(Default)]
struct Output {
    samples: Mutex<Vec<f32>>,
    started: Notify,
    cancel: Arc<AtomicBool>,
}

impl AudioSink for Output {
    fn push_samples(&self, samples: &[f32], _: &Arc<AtomicBool>) -> Result<(), VoiceError> {
        self.samples.lock().unwrap().extend_from_slice(samples);
        self.started.notify_one();
        Ok(())
    }

    fn finish_utterance(&self) {}
}

fn engine(url: String, cfg: &TtsConfig) -> Arc<RemoteOpenAiTts> {
    Arc::new(
        RemoteOpenAiTts::new(
            &url,
            None,
            cfg.remote_model.clone(),
            cfg.remote_voice.clone(),
            cfg.remote_format.clone(),
        )
        .unwrap(),
    )
}

fn speak(
    engine: &Arc<RemoteOpenAiTts>,
    voice: &str,
    output: &Arc<Output>,
) -> tokio::task::JoinHandle<Result<(), VoiceError>> {
    let engine = engine.clone();
    let output = output.clone();
    let req = SpeakRequest::simple("Hello.".into(), voice.into(), false);
    tokio::task::spawn_blocking(move || engine.synthesize_stream(&req, &*output, &output.cancel))
}

async fn request(listener: &TcpListener) -> (TcpStream, Value) {
    timeout(LIMIT, async {
        let (stream, peer) = listener.accept().await.unwrap();
        assert!(peer.ip().is_loopback());
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line, "POST /v1/audio/speech HTTP/1.1\r\n");
        let mut length = None;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            assert!(!name.eq_ignore_ascii_case("authorization"));
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut body = vec![0; length.unwrap()];
        reader.read_exact(&mut body).await.unwrap();
        (reader.into_inner(), serde_json::from_slice(&body).unwrap())
    })
    .await
    .expect("missing mock speech request")
}

async fn respond(stream: &mut TcpStream, status: u16, length: usize, body: &[u8]) {
    let headers =
        format!("HTTP/1.1 {status} Mock\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
    stream.write_all(headers.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
}

async fn successful_clip(engine: &Arc<RemoteOpenAiTts>, server: &TcpListener, id: &str) -> Value {
    let output = Arc::new(Output::default());
    let job = speak(engine, id, &output);
    let (mut stream, body) = request(server).await;
    respond(&mut stream, 200, PCM.len(), PCM).await;
    timeout(LIMIT, job).await.unwrap().unwrap().unwrap();
    assert_eq!(*output.samples.lock().unwrap(), [0.5, -0.5, 0.25, -0.25]);
    body
}

#[tokio::test]
async fn saved_ids_survive_round_trip_and_legacy_retry_without_changing_default() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = TtsConfig {
        remote_voice: "speaker-b".into(),
        remote_voices: [
            ("speaker-a".into(), "Reader".into()),
            ("speaker-b".into(), "Host".into()),
        ]
        .into(),
        ..Default::default()
    };
    let saved: TtsConfig = serde_json::from_value(serde_json::to_value(cfg).unwrap()).unwrap();
    let voices = saved.remote_voice_choices();
    assert_eq!(voices.len(), 2);
    assert_eq!(voices["speaker-b"], "Host");
    let engine = engine(
        format!("http://{}/v1/", server.local_addr().unwrap()),
        &saved,
    );
    let output = Arc::new(Output::default());
    let job = speak(&engine, voices.first_key_value().unwrap().0, &output);
    let (mut stream, mut original) = request(&server).await;
    assert_eq!(
        original,
        json!({"voice":"speaker-a","input":"Hello.","model":"tts-1",
               "speed":1.0,"response_format":"pcm","stream_format":"audio"})
    );
    respond(&mut stream, 422, 0, &[]).await;
    let (mut retry, body) = request(&server).await;
    original.as_object_mut().unwrap().remove("stream_format");
    assert_eq!(body, original);
    respond(&mut retry, 200, PCM.len(), PCM).await;
    timeout(LIMIT, job).await.unwrap().unwrap().unwrap();
    for (id, expected) in [
        ("", "speaker-b"),
        ("speaker-a", "speaker-a"),
        (" ", "speaker-b"),
    ] {
        let body = successful_clip(&engine, &server, id).await;
        assert_eq!(body["voice"], expected);
        assert!(body.get("stream_format").is_none());
    }
}

#[tokio::test]
async fn rejected_voice_and_outage_do_not_disable_stream_format() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = engine(
        format!("http://{}", server.local_addr().unwrap()),
        &TtsConfig::default(),
    );
    for status in [400, 503] {
        let output = Arc::new(Output::default());
        let job = speak(&engine, "missing", &output);
        for attempt in 0..if status == 400 { 2 } else { 1 } {
            let (mut stream, body) = request(&server).await;
            assert_eq!(body["voice"], "missing");
            assert_eq!(body.get("stream_format").is_some(), attempt == 0);
            respond(&mut stream, status, 5, b"error").await;
        }
        let err = timeout(LIMIT, job).await.unwrap().unwrap().unwrap_err();
        assert!(err.to_string().contains(&format!("HTTP {status}")));
        assert!(output.samples.lock().unwrap().is_empty());
    }
    let body = successful_clip(&engine, &server, "valid").await;
    assert_eq!(body["stream_format"], "audio");
    assert_eq!(body["voice"], "valid");
}

#[tokio::test]
async fn offline_then_listening_on_same_reserved_port() {
    // Keep the port reserved through the refused connection, avoiding a rebind race.
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let url = format!("http://{}/v1/audio/speech", socket.local_addr().unwrap());
    let engine = engine(url, &TtsConfig::default());
    let output = Arc::new(Output::default());
    let err = timeout(LIMIT, speak(&engine, "one", &output))
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(err.to_string().contains("Remote TTS request failed"));
    assert!(output.samples.lock().unwrap().is_empty());
    let server = socket.listen(8).unwrap();
    assert_eq!(
        successful_clip(&engine, &server, "two").await["voice"],
        "two"
    );
}

#[test]
fn standalone_batch_skips_cancelled_clip_and_reuses_engine_across_voices() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let engine = engine(
        format!("http://{}", listener.local_addr().unwrap()),
        &TtsConfig::default(),
    );
    let server = std::thread::spawn(move || {
        runtime.block_on(async {
            for id in ["reader", "host"] {
                let (mut stream, body) = request(&listener).await;
                assert_eq!(body["voice"], id);
                respond(&mut stream, 200, PCM.len(), PCM).await;
            }
        });
    });
    let output = Output::default();
    for voice in ["skip", "reader", "host"] {
        let req = SpeakRequest::simple("Hello.".into(), voice.into(), false);
        output.cancel.store(voice == "skip", Ordering::SeqCst);
        let result = engine.synthesize_stream(&req, &output, &output.cancel);
        if voice == "skip" {
            assert!(matches!(result, Err(VoiceError::Cancelled)));
        } else {
            result.unwrap();
        }
    }
    server.join().unwrap();
    assert_eq!(
        *output.samples.lock().unwrap(),
        [0.5, -0.5, 0.25, -0.25].repeat(2)
    );
}

#[tokio::test]
async fn empty_and_interrupted_responses_fail_then_recover_without_replaying_audio() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = engine(
        format!("http://{}", server.local_addr().unwrap()),
        &TtsConfig::default(),
    );
    for length in [0, PCM.len() * 2] {
        let output = Arc::new(Output::default());
        let job = speak(&engine, "one", &output);
        let (mut stream, _) = request(&server).await;
        if length == 0 {
            respond(&mut stream, 200, 0, &[]).await;
        } else {
            respond(&mut stream, 200, length, PCM).await;
            timeout(LIMIT, output.started.notified()).await.unwrap();
        }
        drop(stream);
        let err = timeout(LIMIT, job).await.unwrap().unwrap().unwrap_err();
        let expected = if length == 0 {
            "no audio"
        } else {
            "stream read failed"
        };
        assert!(err.to_string().contains(expected), "{err}");
        assert_eq!(
            successful_clip(&engine, &server, "two").await["voice"],
            "two"
        );
    }
}

#[tokio::test]
async fn cancellation_during_headers_or_body_closes_connection_and_allows_next_voice() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = engine(
        format!("http://{}", server.local_addr().unwrap()),
        &TtsConfig::default(),
    );
    for started in [false, true] {
        let output = Arc::new(Output::default());
        let job = speak(&engine, "one", &output);
        let (mut stream, _) = request(&server).await;
        if started {
            respond(&mut stream, 200, PCM.len() * 2, PCM).await;
            timeout(LIMIT, output.started.notified()).await.unwrap();
        }
        output.cancel.store(true, Ordering::SeqCst);
        let result = timeout(Duration::from_secs(1), job).await.unwrap().unwrap();
        assert!(matches!(result, Err(VoiceError::Cancelled)));
        let mut buf = [0];
        let closed = timeout(LIMIT, stream.read(&mut buf)).await.unwrap();
        assert!(matches!(closed, Ok(0) | Err(_)));
        assert_eq!(
            successful_clip(&engine, &server, "two").await["voice"],
            "two"
        );
    }
}
