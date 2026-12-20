//! Local developer builds only. No transcript or audio goes to the event bus.
use crate::{stt::Recognizer, tts::write_wav_mono_f32};
use kova_core::{
    KovaConfig, KovaPaths,
    config::{SttDevice, SttModel},
};
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, SyncSender},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SAMPLES: usize = 30 * 16_000;
const KEEP: usize = 200;
const AGE: Duration = Duration::from_secs(72 * 3600);

struct Clip {
    audio: VecDeque<f32>,
    time: u128,
    model: PathBuf,
    models_dir: PathBuf,
    selected: SttModel,
    metadata: serde_json::Value,
}

pub(crate) struct Replay {
    audio: VecDeque<f32>,
    voice_rejections: VecDeque<usize>,
    tx: SyncSender<Clip>,
}

impl Replay {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel::<Clip>(2);
        let root = KovaPaths::platform().state_dir.join("wake-replay");
        tracing::info!(directory = %root.display(), "Local developer wake replay enabled");
        std::thread::spawn(move || {
            loop {
                prune(&root, KEEP);
                match rx.recv_timeout(Duration::from_secs(3600)) {
                    Ok(clip) => {
                        if let Err(error) = clip.write(&root) {
                            tracing::warn!(%error, "Could not save wake replay");
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                }
            }
        });
        Self {
            audio: VecDeque::with_capacity(SAMPLES),
            voice_rejections: VecDeque::new(),
            tx,
        }
    }

    pub fn clear(&mut self) {
        self.audio.clear();
        self.voice_rejections.clear();
    }

    pub fn voice_rejected(&mut self) {
        if !self.audio.is_empty() {
            self.voice_rejections.push_back(self.audio.len());
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        let samples = &samples[samples.len().saturating_sub(SAMPLES)..];
        let dropped = (self.audio.len() + samples.len()).saturating_sub(SAMPLES);
        self.audio.drain(..dropped);
        if dropped > 0 {
            self.voice_rejections.retain_mut(|end| {
                *end = end.saturating_sub(dropped);
                *end > 0
            });
        }
        self.audio.extend(samples);
    }

    pub fn save(&mut self, hit: &str, cfg: &KovaConfig, phrases: &str) {
        if self.audio.is_empty() {
            return;
        }
        let voice = &cfg.voice;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let clip = Clip {
            time,
            audio: std::mem::replace(&mut self.audio, VecDeque::with_capacity(SAMPLES)),
            model: voice.stt_model_dir.clone(),
            models_dir: cfg.tts.models_dir.clone(),
            selected: voice.stt_model,
            metadata: serde_json::json!({
                "unix_ms": time, "hit": hit, "phrases": phrases, "engine": voice.wake_engine,
                "threshold": voice.kws_threshold, "score": voice.kws_score,
                "voice_rejection_offsets_ms": self.voice_rejections.drain(..).map(|n| n / 16).collect::<Vec<_>>(),
                "echo_cancel_requested": voice.echo_cancel, "device": voice.input_device,
                "sample_rate": 16000, "stage": "before wake gain", "stt_model": voice.stt_model,
            }),
        };
        if self.tx.try_send(clip).is_err() {
            tracing::warn!("Wake replay worker unavailable or busy, dropped clip");
        }
    }
}

impl Clip {
    fn write(mut self, root: &Path) -> Result<(), String> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .recursive(true)
            .create(root)
            .map_err(|e| e.to_string())?;
        prune(root, KEEP - 1);
        let base = root.join(self.time.to_string());
        let pcm = self.audio.make_contiguous();
        write_wav_mono_f32(&base.with_extension("wav"), 16_000, pcm)?;
        self.metadata["samples"] = pcm.len().into();
        self.metadata["peak"] = pcm.iter().map(|x| x.abs()).fold(0f32, f32::max).into();
        // A separate CPU recognizer avoids holding the active recognizer during a command.
        let mut cfg = KovaConfig::default();
        cfg.voice.stt_model_dir = self.model;
        cfg.tts.models_dir = self.models_dir;
        cfg.voice.stt_model = self.selected;
        cfg.voice.stt_device = SttDevice::Cpu;
        cfg.vocabulary.clear();
        match Recognizer::load(&cfg).and_then(|stt| stt.transcribe(pcm)) {
            Ok(text) => self.metadata["transcript"] = text.into(),
            Err(err) => self.metadata["error"] = err.to_string().into(),
        }
        fs::write(base.with_extension("json"), self.metadata.to_string())
            .map_err(|e| e.to_string())?;
        tracing::info!(unix_ms = %self.time, "Saved local wake replay");
        Ok(())
    }
}

fn prune(root: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut ids: Vec<u64> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !matches!(path.extension()?.to_str()?, "wav" | "json") {
                return None;
            }
            path.file_stem()?.to_str()?.parse().ok()
        })
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    for (i, id) in ids.into_iter().rev().enumerate() {
        if i >= keep || now.saturating_sub(Duration::from_millis(id)) > AGE {
            for ext in ["wav", "json"] {
                let _ = fs::remove_file(root.join(format!("{id}.{ext}")));
            }
        }
    }
}

#[test]
#[cfg(all(unix, feature = "transcribe"))]
#[ignore = "requires installed Parakeet v2 and KOVA_TEST_WAKE_WAV"]
fn clip_writes_audio_and_cpu_transcript() {
    let path = std::env::var_os("KOVA_TEST_WAKE_WAV").unwrap();
    let (rate, samples) = crate::tts::read_wav_mono_f32(Path::new(&path)).unwrap();
    let samples = crate::tts::resample_linear(&samples, rate, 16000);
    let (tx, rx) = mpsc::sync_channel(1);
    let mut replay = Replay { audio: VecDeque::new(), voice_rejections: VecDeque::new(), tx };
    replay.push(&samples);
    replay.save("Hey Kova", &KovaConfig::default(), "Hey Kova");
    let clip = rx.recv().unwrap();
    let root = std::env::temp_dir().join(format!("kova-clip-{}-{}", std::process::id(), clip.time));
    let base = root.join(clip.time.to_string());
    clip.write(&root).unwrap();
    let data: serde_json::Value = serde_json::from_slice(&fs::read(base.with_extension("json")).unwrap()).unwrap();
    assert_eq!(data["samples"], samples.len().min(SAMPLES));
    assert!(!data["transcript"].as_str().unwrap().is_empty());
    assert!(base.with_extension("wav").is_file());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn retention_removes_expired_and_excess_pairs_only() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let root = std::env::temp_dir().join(format!("kova-replay-{}-{now}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for id in [1, now - 1, now] {
        for ext in ["json", "wav"] {
            fs::write(root.join(format!("{id}.{ext}")), []).unwrap();
        }
    }
    fs::write(root.join("other.wav"), []).unwrap();
    prune(&root, KEEP);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 5);
    prune(&root, 1);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
    assert!(root.join(format!("{now}.wav")).exists());
    assert!(root.join("other.wav").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_the_recent_uninterrupted_window_is_saved() {
    let (tx, rx) = mpsc::sync_channel(1);
    let mut replay = Replay {
        audio: VecDeque::new(),
        voice_rejections: VecDeque::new(),
        tx,
    };
    replay.push(&vec![0.1; SAMPLES]);
    replay.voice_rejected();
    replay.push(&[0.2; 80]);
    assert_eq!(replay.voice_rejections, [SAMPLES - 80]);
    assert_eq!(replay.audio.len(), SAMPLES);
    assert_eq!(replay.audio.back(), Some(&0.2));
    assert!(rx.try_recv().is_err());
    replay.clear();
    replay.push(&[0.3; 160]);
    replay.voice_rejected();
    replay.save("Hey Kova", &KovaConfig::default(), "Hey Kova");
    let clip = rx.recv().unwrap();
    assert_eq!(clip.audio, [0.3; 160]);
    assert_eq!(clip.metadata["voice_rejection_offsets_ms"], serde_json::json!([10]));
    assert!(replay.voice_rejections.is_empty());
    assert!(replay.audio.is_empty());
}
