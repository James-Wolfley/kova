//! Optional replay for one explicitly started diagnostic recording.
use crate::{stt::Recognizer, support::Origin, tts::write_wav_mono_f32};
use kova_core::{KovaConfig, config::{SttDevice, SttModel}};
use std::{
    collections::VecDeque,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

const SAMPLES: usize = 30 * 16_000;

#[derive(Default)]
struct Window {
    audio: VecDeque<f32>,
    voice_rejections: VecDeque<usize>,
}

impl Drop for Window {
    fn drop(&mut self) {
        let (front, back) = self.audio.as_mut_slices();
        front.fill(0.0);
        back.fill(0.0);
    }
}

// The recording owns queued clips. A running decode holds only its own
// clip, so invalidation can immediately release all outstanding work.
#[derive(Default)]
struct Queue {
    running: bool,
    clips: VecDeque<Clip>,
}

impl Queue {
    fn submit(queue: &Arc<Mutex<Self>>, clip: Clip) -> Result<(), String> {
        let mut pending = queue.lock().unwrap_or_else(|e| e.into_inner());
        if pending.clips.len() >= 2 {
            return Err("Wake replay worker busy".into());
        }
        if !pending.running {
            let worker = Arc::downgrade(queue);
            std::thread::Builder::new().name("kova-wake-replay".into())
                .spawn(move || Self::run(worker)).map_err(|e| e.to_string())?;
            pending.running = true;
        }
        pending.clips.push_back(clip);
        Ok(())
    }

    fn run(worker: Weak<Mutex<Self>>) {
        loop {
            let clip = {
                let Some(queue) = worker.upgrade() else { return };
                let mut pending = queue.lock().unwrap_or_else(|e| e.into_inner());
                let Some(clip) = pending.clips.pop_front() else {
                    pending.running = false;
                    return;
                };
                clip
            };
            if let Err(error) = clip.write() {
                tracing::warn!(%error, "Could not save wake replay");
            }
        }
    }
}

pub(crate) struct Replay {
    window: Window,
    root: PathBuf,
    lease: Arc<()>,
    queue: Arc<Mutex<Queue>>,
}

impl Replay {
    pub fn new(root: PathBuf, lease: Arc<()>) -> Self {
        Self { window: Window::default(), root, lease, queue: Default::default() }
    }

    pub fn clear(&mut self) {
        self.window = Window::default();
    }

    pub fn revoke(&mut self) {
        self.clear();
        self.queue = Default::default();
    }

    pub fn voice_rejected(&mut self) {
        if !self.window.audio.is_empty() {
            self.window.voice_rejections.push_back(self.window.audio.len());
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        let samples = &samples[samples.len().saturating_sub(SAMPLES)..];
        let window = &mut self.window;
        let dropped = (window.audio.len() + samples.len()).saturating_sub(SAMPLES);
        if dropped > 0 {
            window.audio.drain(..dropped);
            window.voice_rejections.retain_mut(|end| {
                *end = end.saturating_sub(dropped);
                *end > 0
            });
        }
        window.audio.extend(samples);
    }

    /// Called with the recorder lock held, after matching the active epoch.
    pub fn take(&mut self, origin: Origin, cfg: &KovaConfig) -> Option<Pending> {
        let window = std::mem::take(&mut self.window);
        if window.audio.is_empty() || !cfg.ambient.save_wake_replay() {
            return None;
        }
        Some(Pending {
            queue: Arc::downgrade(&self.queue),
            window,
            origin,
            root: self.root.clone(),
            lease: self.lease.clone(),
        })
    }
}

pub(crate) struct Pending {
    queue: Weak<Mutex<Queue>>,
    window: Window,
    origin: Origin,
    root: PathBuf,
    lease: Arc<()>,
}

impl Pending {
    pub fn queue(self, hit: &str, cfg: &KovaConfig, phrases: &str) -> Result<(), String> {
        let Some(session) = self.origin.recording() else { return Ok(()) };
        if !cfg.ambient.save_wake_replay() {
            return Ok(());
        }
        let Some(queue) = self.queue.upgrade() else { return Ok(()) };
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let voice = &cfg.voice;
        let metadata = serde_json::json!({
            "session": session, "unix_ms": time, "hit": hit, "phrases": phrases, "engine": voice.wake_engine,
            "threshold": voice.kws_threshold, "score": voice.kws_score,
            "voice_rejection_offsets_ms": self.window.voice_rejections.iter().map(|n| n / 16).collect::<Vec<_>>(),
            "echo_cancel_requested": voice.echo_cancel, "device": voice.input_device,
            "sample_rate": 16000, "stage": "before wake gain", "stt_model": voice.stt_model,
        });
        Queue::submit(&queue, Clip {
            window: self.window,
            origin: self.origin,
            root: self.root,
            _lease: self.lease,
            time,
            model: voice.stt_model_dir.clone(),
            models_dir: cfg.tts.models_dir.clone(),
            selected: voice.stt_model,
            metadata,
        })
    }
}

struct Clip {
    window: Window,
    origin: Origin,
    root: PathBuf,
    _lease: Arc<()>,
    time: u64,
    model: PathBuf,
    models_dir: PathBuf,
    selected: SttModel,
    metadata: serde_json::Value,
}

impl Clip {
    fn write(mut self) -> Result<(), String> {
        if self.origin.recording().is_none() {
            return Ok(());
        }
        let pcm = self.window.audio.make_contiguous();
        self.metadata["samples"] = pcm.len().into();
        self.metadata["peak"] = pcm.iter().map(|x| x.abs()).fold(0f32, f32::max).into();
        // Do not compete with the live recognizer, or start a new decode
        // if the session ended during the model load.
        let mut cfg = KovaConfig::default();
        cfg.voice.stt_model_dir = self.model;
        cfg.tts.models_dir = self.models_dir;
        cfg.voice.stt_model = self.selected;
        cfg.voice.stt_device = SttDevice::Cpu;
        cfg.vocabulary.clear();
        let recognizer = Recognizer::load(&cfg);
        if self.origin.recording().is_none() {
            return Ok(());
        }
        match recognizer.and_then(|stt| stt.transcribe(pcm)) {
            Ok(text) => self.metadata["transcript"] = text.into(),
            Err(_) => self.metadata["error"] = "transcription_unavailable".into(),
        }
        if self.origin.recording().is_none() {
            return Ok(());
        }
        if !crate::support::plain_dir(&self.root)? {
            return Err("Recording directory is missing".into());
        }
        let base = crate::support::reserve_pair(&self.root, self.time)?;
        write_wav_mono_f32(&base.with_extension("wav"), 16_000, pcm)?;
        fs::write(base.with_extension("json"), self.metadata.to_string()).map_err(|e| e.to_string())
    }
}

#[test]
fn disabled_replay_drops_window_without_starting_worker() {
    let mut replay = Replay::new(PathBuf::new(), Arc::new(()));
    assert_eq!(replay.window.audio.capacity(), 0);
    replay.push(&vec![0.1; SAMPLES]);
    replay.voice_rejected();
    replay.push(&[0.2; 80]);
    assert_eq!(replay.window.voice_rejections, [SAMPLES - 80]);
    assert_eq!(replay.window.audio.len(), SAMPLES);
    let mut cfg = KovaConfig::default();
    cfg.ambient.diagnostics_enabled = true;
    cfg.ambient.wake_replay = false;
    assert!(replay.take(Origin::default(), &cfg).is_none());
    assert_eq!(replay.window.audio.capacity(), 0);
    assert!(replay.window.voice_rejections.is_empty());
    assert!(!replay.queue.lock().unwrap().running);
}

#[test]
fn stale_replay_never_starts_worker_or_falls_back_to_local_files() {
    let mut replay = Replay::new(PathBuf::new(), Arc::new(()));
    let mut cfg = KovaConfig::default();
    cfg.ambient.diagnostics_enabled = true;
    cfg.ambient.wake_replay = true;
    replay.push(&[0.1; 160]);
    replay.take(Origin::default(), &cfg).unwrap().queue("test", &cfg, "test").unwrap();
    assert!(!replay.queue.lock().unwrap().running);
    assert_eq!(replay.window.audio.capacity(), 0);
}

#[test]
fn revoke_releases_buffer_and_detaches_pending_submissions() {
    let mut replay = Replay::new(PathBuf::new(), Arc::new(()));
    let previous = Arc::downgrade(&replay.queue);
    replay.push(&[0.2; 160]);
    replay.voice_rejected();
    replay.revoke();
    assert!(previous.upgrade().is_none());
    assert_eq!(replay.window.audio.capacity(), 0);
    assert!(replay.window.voice_rejections.is_empty());
}
