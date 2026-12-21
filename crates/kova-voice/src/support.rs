//! Explicit local support diagnostics capture (no recording until `start`).
use crate::tts::write_wav_mono_f32;
use kova_core::KovaPaths;
use std::sync::{Arc, Weak};
use std::{fs, io, path::{Path, PathBuf}, sync::{atomic::{AtomicU64, Ordering}, mpsc::{self, SyncSender, TrySendError}, Mutex, MutexGuard, OnceLock}, thread, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

const RATE: u32 = 16_000;
const CHUNK: usize = 15 * RATE as usize;
const CHUNK_MS: u64 = 15_000;
const LIMIT: Duration = Duration::from_secs(15 * 60);
const KEEP: usize = 5;
const AGE_MS: u64 = 72 * 3600 * 1000;
const MARKER: &str = ".kova-support-session";
const MARKER_BODY: &str = "kova-support-v1";
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
const GAP: Duration = Duration::from_millis(300);

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis().min(u64::MAX as u128) as u64
}
fn lock_state(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    { use std::os::windows::fs::MetadataExt; meta.file_attributes() & 0x400 != 0 || meta.file_type().is_symlink() }
    #[cfg(not(windows))]
    { meta.file_type().is_symlink() }
}
fn create_dir(path: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    { use std::os::unix::fs::DirBuilderExt; b.mode(0o700); }
    b.create(path)
}
pub(crate) fn plain_dir(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if !is_link(&m) && m.is_dir() => Ok(true),
        Ok(_) => Err(format!("unsafe support path {}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("inspect {}: {e}", path.display())),
    }
}
fn prepare_root(root: &Path) -> Result<(), String> {
    if plain_dir(root)? { return Ok(()); }
    match create_dir(root) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && plain_dir(root)? => Ok(()),
        Err(e) => Err(format!("create {}: {e}", root.display())),
    }
}
fn create_session(root: &Path, mut id: u64) -> Result<(u64, PathBuf), String> {
    prepare_root(root)?;
    let (id, dir) = loop {
        let dir = root.join(id.to_string());
        match create_dir(&dir) {
            Ok(()) => break (id, dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => id = id.saturating_add(1),
            Err(e) => return Err(format!("create {}: {e}", dir.display())),
        }
    };
    let wake = dir.join("wake-replay");
    let setup = create_dir(&wake).map_err(|e| format!("create {}: {e}", wake.display()))
        .and_then(|()| fs::write(dir.join(MARKER), format!("{MARKER_BODY}\n{id}\n")).map_err(|e| format!("marker: {e}")));
    if let Err(error) = setup {
        let _ = fs::remove_file(dir.join(MARKER));
        let _ = fs::remove_dir(&wake);
        let _ = fs::remove_dir(&dir);
        return Err(error);
    }
    Ok((id, wake))
}
fn owned_session(dir: &Path, id: u64) -> bool {
    let Ok(m) = fs::symlink_metadata(dir) else { return false };
    let Ok(marker) = fs::symlink_metadata(dir.join(MARKER)) else { return false };
    !is_link(&m) && m.is_dir() && !is_link(&marker) && marker.is_file()
        && fs::read_to_string(dir.join(MARKER)).is_ok_and(|s| s == format!("{MARKER_BODY}\n{id}\n"))
}
fn remove_owned_session(dir: &Path, id: u64) -> bool {
    if !owned_session(dir, id) { return false; }
    let wake = dir.join("wake-replay");
    match fs::symlink_metadata(&wake) {
        Ok(m) if !is_link(&m) && m.is_dir() => {
            let Ok(entries) = fs::read_dir(&wake) else { return false };
            let mut files = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else { return false };
                let name = entry.file_name();
                let Some(name) = name.to_str() else { return false };
                let p = Path::new(name);
                let owned = p.extension().and_then(|s| s.to_str()).is_some_and(|e| matches!(e, "wav" | "json"))
                    && p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.parse::<u64>().is_ok());
                if is_link(&meta) || !meta.is_file() || !owned { return false; }
                files.push(path);
            }
            if !files.iter().all(|p| fs::remove_file(p).is_ok()) || fs::remove_dir(&wake).is_err() { return false; }
        }
        Ok(_) => return false,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }
    let marker = dir.join(MARKER);
    let Ok(m) = fs::symlink_metadata(&marker) else { return false };
    !is_link(&m) && m.is_file() && fs::remove_file(&marker).is_ok() && fs::remove_dir(dir).is_ok()
}
fn prune(root: &Path, now: u64, active: Option<u64>) {
    if !plain_dir(root).unwrap_or(false) { return; }
    let Ok(entries) = fs::read_dir(root) else { return };
    let mut ids: Vec<u64> = entries.flatten().filter_map(|entry| {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).ok()?;
        if is_link(&meta) || !meta.is_dir() { return None; }
        path.file_name()?.to_str()?.parse().ok()
    }).collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids.dedup();
    let active_present = active.is_some_and(|id| ids.contains(&id));
    let mut slots = KEEP.saturating_sub(if active_present { 1 } else { 0 });
    for id in ids {
        if active == Some(id) { continue; }
        if slots == 0 || now.saturating_sub(id) > AGE_MS {
            let dir = root.join(id.to_string());
            if owned_session(&dir, id) { let _ = remove_owned_session(&dir, id); }
        } else { slots -= 1; }
    }
}

struct Active {
    id: u64,
    deadline: Instant,
    tx: SyncSender<(Instant, Vec<f32>)>,
    done: mpsc::Receiver<()>,
    wake: PathBuf,
    dropped: AtomicU64,
    writers: Arc<()>,
    #[cfg(feature = "onnx")]
    replay: crate::wake_replay::Replay,
}
// The writer and every queued wake clip hold a lease until the last file is
// closed. Expiry must never wait on the audio thread or lose this barrier.
struct State {
    active: Option<Active>,
    last_id: u64,
    writers: Weak<()>,
    blocked: bool,
    epoch: u64,
}

/// Captured before processing audio. A pause, enrollment or consent change
/// invalidates outstanding work even when the same recording resumes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    session: Option<u64>,
    epoch: u64,
}

impl State {
    fn invalidate(&mut self) {
        self.epoch += 1;
        #[cfg(feature = "onnx")]
        if let Some(active) = &mut self.active {
            active.replay.revoke();
        }
    }

    #[cfg(feature = "onnx")]
    fn replay(&mut self, origin: Origin) -> Option<&mut crate::wake_replay::Replay> {
        if origin.session.is_none() || self.origin() != origin {
            return None;
        }
        self.active.as_mut().map(|a| &mut a.replay)
    }

    fn origin(&self) -> Origin {
        if self.blocked {
            return Origin::default();
        }
        Origin {
            epoch: self.epoch,
            session: self.active.as_ref().filter(|a| Instant::now() < a.deadline).map(|a| a.id),
        }
    }

    fn active_metadata(&self) -> Option<(u64, u64)> {
        self.active.as_ref().map(|active| (active.id, self.epoch))
    }
}

impl Origin {
    pub fn current(self) -> bool {
        self.epoch != 0 && self == origin()
    }

    pub fn recording(self) -> Option<u64> {
        self.session.filter(|_| self.current())
    }
}

pub fn origin() -> Origin {
    let mut state = lock_state(&global().state);
    drop(take_expired(&mut state, Instant::now()));
    state.origin()
}

/// Active session and consent epoch regardless of capture blocking. This is
/// only for safe state metadata; audio, text and events must use `origin()`.
pub fn active_metadata() -> Option<(u64, u64)> {
    let mut state = lock_state(&global().state);
    drop(take_expired(&mut state, Instant::now()));
    state.active_metadata()
}

pub fn set_blocked(blocked: bool) {
    let mut state = lock_state(&global().state);
    if state.blocked != blocked {
        state.blocked = blocked;
        state.invalidate();
    }
}

pub fn invalidate() {
    lock_state(&global().state).invalidate();
}
struct Recorder { root: PathBuf, limit: Duration, ops: Mutex<()>, state: Mutex<State> }

fn take_expired(state: &mut State, now: Instant) -> Option<Active> {
    if state.active.as_ref().is_some_and(|a| now >= a.deadline) { state.active.take() } else { None }
}
fn retire(active: Active, wait: bool) {
    let done = active.done;
    drop(active.tx);
    #[cfg(feature = "onnx")]
    drop(active.replay);
    if wait && done.recv_timeout(STOP_TIMEOUT).is_err() {
        tracing::warn!("Support audio still finalizing or writer disconnected");
    }
}

impl Recorder {
    fn new(root: PathBuf, limit: Duration) -> Self {
        Self { root, limit, ops: Mutex::new(()), state: Mutex::new(State {
            active: None, last_id: 0, writers: Weak::new(), blocked: false, epoch: 1,
        }) }
    }
    fn start(&self) -> Result<u64, String> {
        let ops = self.ops.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let expired = {
            let mut state = lock_state(&self.state);
            if let Some(active) = state.active.as_ref() && now < active.deadline { return Ok(active.id); }
            take_expired(&mut state, now)
        };
        if let Some(active) = expired { retire(active, false); }
        let base_id = {
            let state = lock_state(&self.state);
            if state.writers.upgrade().is_some() { return Err("Previous recording is still saving. Try again shortly.".into()); }
            unix_ms().max(state.last_id.saturating_add(1)).max(1)
        };
        let (id, wake) = create_session(&self.root, base_id)?;
        prune(&self.root, unix_ms(), Some(id));
        let (tx, rx) = mpsc::sync_channel::<(Instant, Vec<f32>)>(64);
        let (done_tx, done_rx) = mpsc::channel();
        let deadline = now + self.limit;
        let thread_wake = wake.clone();
        let writers = Arc::new(());
        let lease = writers.clone();
        if let Err(error) = thread::Builder::new().name("kova-support-capture".into())
            .spawn(move || {
                writer_loop(thread_wake, id, deadline, rx);
                drop(lease);
                let _ = done_tx.send(());
            })
        {
            let _ = remove_owned_session(&self.root.join(id.to_string()), id);
            return Err(format!("start support writer: {error}"));
        }
        {
            let mut state = lock_state(&self.state);
            state.writers = Arc::downgrade(&writers);
            state.active = Some(Active {
                id, deadline, tx, done: done_rx, wake: wake.clone(), dropped: AtomicU64::new(0),
                #[cfg(feature = "onnx")]
                replay: crate::wake_replay::Replay::new(wake.clone(), writers.clone()),
                writers,
            });
            state.last_id = id;
            state.epoch += 1;
        }
        drop(ops);
        tracing::info!(session = id, directory = %wake.display(), "Support capture started");
        Ok(id)
    }
    fn stop(&self) {
        let ops = self.ops.lock().unwrap_or_else(|e| e.into_inner());
        let active = { lock_state(&self.state).active.take() };
        let stopped = active.map(|active| { let id = active.id; retire(active, true); id });
        drop(ops);
        if let Some(id) = stopped { tracing::info!(session = id, "Support capture stopped"); }
    }
    fn delete(&self, id: u64) -> Result<(), String> {
        let _ops = self.ops.lock().unwrap_or_else(|e| e.into_inner());
        if !self.finalized(id) {
            return Err("The recording changed or is still saving.".into());
        }
        if !plain_dir(&self.root)? || !remove_owned_session(&self.root.join(id.to_string()), id) {
            return Err("Could not safely remove this recording.".into());
        }
        lock_state(&self.state).last_id = 0;
        Ok(())
    }
    fn finalized(&self, id: u64) -> bool {
        let mut state = lock_state(&self.state);
        drop(take_expired(&mut state, Instant::now()));
        id != 0 && state.last_id == id && state.active.is_none() && state.writers.upgrade().is_none()
    }
    fn active_info(&self) -> Option<(u64, PathBuf, Arc<()>)> {
        let now = Instant::now();
        let (found, expired) = {
            let mut state = lock_state(&self.state);
            let expired = take_expired(&mut state, now);
            (state.active.as_ref().map(|a| (a.id, a.wake.clone(), a.writers.clone())), expired)
        };
        if let Some(active) = expired { retire(active, false); }
        found
    }
    fn session(&self) -> u64 {
        let now = Instant::now();
        let (id, expired) = {
            let mut state = lock_state(&self.state);
            let expired = take_expired(&mut state, now);
            (state.active.as_ref().map(|a| a.id).unwrap_or(state.last_id), expired)
        };
        if let Some(active) = expired { retire(active, false); }
        id
    }
    fn feed(&self, origin: Origin, samples: &[f32]) {
        if origin.session.is_none() || samples.is_empty() { return; }
        let now = Instant::now();
        let expired;
        let (mut dead, mut dropped, mut disconnected) = (None, 0u64, false);
        let mut session_id = 0u64;
        {
            let mut state = lock_state(&self.state);
            expired = take_expired(&mut state, now);
            if expired.is_none() && state.origin() == origin
                && let Some(active) = state.active.as_ref() {
                session_id = active.id;
                match active.tx.try_send((now, samples.to_vec())) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => dropped = active.dropped.fetch_add(1, Ordering::Relaxed) + 1,
                    Err(TrySendError::Disconnected(_)) => disconnected = true,
                }
            }
            if disconnected { dead = state.active.take(); }
        }
        if dropped > 0 && (dropped == 1 || dropped.is_power_of_two()) {
            tracing::warn!(session = session_id, dropped_frames = dropped, "Support capture buffer full; audio gap");
        }
        if let Some(active) = expired { retire(active, false); }
        if let Some(active) = dead { retire(active, false); tracing::warn!(session = session_id, "Support capture writer stopped unexpectedly"); }
    }
}

fn global() -> &'static Recorder {
    static RECORDER: OnceLock<Recorder> = OnceLock::new();
    RECORDER.get_or_init(|| Recorder::new(KovaPaths::resolve().state_dir.join("support"), LIMIT))
}
pub fn start() -> Result<u64, String> { global().start() }
pub fn stop() { global().stop() }
pub fn delete(id: u64) -> Result<(), String> { global().delete(id) }
pub fn cleanup() {
    let recorder = global();
    let _ops = recorder.ops.lock().unwrap_or_else(|e| e.into_inner());
    let protected = {
        let state = lock_state(&recorder.state);
        state.writers.upgrade().map(|_| state.last_id)
    };
    prune(&recorder.root, unix_ms(), protected);
}

// Both writers can get the same timestamp. Reserve a stem before writing
// either payload, without locking or doing filesystem work on the audio thread.
pub(crate) fn reserve_pair(dir: &Path, start: u64) -> Result<PathBuf, String> {
    for n in start..=start.saturating_add(4096) {
        let base = dir.join(n.to_string());
        if base.with_extension("wav").try_exists().map_err(|e| e.to_string())? { continue; }
        match fs::File::create_new(base.with_extension("json")) {
            Ok(_) => return Ok(base),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("No free recording filename".into())
}
pub fn active() -> bool { global().active_info().is_some() }
pub fn session() -> u64 { global().session() }
pub(crate) fn feed(origin: Origin, samples: &[f32]) { global().feed(origin, samples) }
pub fn finalized(id: u64) -> bool { global().finalized(id) }
/// Only touch replay data under the same lock as consent changes. The
/// callback must never log, perform I/O or re-enter the recorder.
#[cfg(feature = "onnx")]
pub(crate) fn with_replay<T>(
    origin: Origin,
    f: impl FnOnce(&mut crate::wake_replay::Replay) -> T,
) -> Option<T> {
    origin.session?;
    lock_state(&global().state).replay(origin).map(f)
}

struct ChunkWriter { dir: PathBuf, session: u64, pending: Vec<f32>, start_ms: Option<u64>, index: u64 }
impl ChunkWriter {
    fn new(dir: PathBuf, session: u64) -> Self {
        Self { dir, session, pending: Vec::with_capacity(CHUNK), start_ms: None, index: 0 }
    }
    fn push(&mut self, samples: &[f32]) -> Result<(), String> {
        if samples.is_empty() { return Ok(()); }
        if self.start_ms.is_none() { self.start_ms = Some(unix_ms()); }
        self.pending.extend_from_slice(samples);
        while self.pending.len() >= CHUNK {
            let mut chunk = std::mem::replace(&mut self.pending, Vec::with_capacity(CHUNK));
            let tail = chunk.split_off(CHUNK);
            let start = self.start_ms.take().unwrap_or_else(unix_ms);
            let result = self.write_chunk(start, &chunk);
            self.pending = tail;
            self.start_ms = if self.pending.is_empty() { None } else { Some(start.saturating_add(CHUNK_MS).max(unix_ms())) };
            result?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        if self.pending.is_empty() { self.start_ms = None; return Ok(()); }
        let samples = std::mem::take(&mut self.pending);
        let start = self.start_ms.take().unwrap_or_else(unix_ms);
        self.write_chunk(start, &samples)
    }
    fn write_chunk(&mut self, start_ms: u64, samples: &[f32]) -> Result<(), String> {
        if !plain_dir(&self.dir)? { return Err(format!("support directory missing {}", self.dir.display())); }
        let base_ms = start_ms.max(1);
        let base = reserve_pair(&self.dir, base_ms)?;
        write_wav_mono_f32(&base.with_extension("wav"), RATE, samples)?;
        let meta = serde_json::json!({"unix_ms":base_ms,"session":self.session,"kind":"continuous","source":"assistant_mic",
            "sample_rate":RATE,"samples":samples.len(),"duration_ms":samples.len() as u64*1_000/RATE as u64,"chunk":self.index});
        fs::write(base.with_extension("json"), meta.to_string()).map_err(|e| format!("write metadata: {e}"))?;
        self.index += 1;
        Ok(())
    }
}
fn accept_frame(writer: &mut ChunkWriter, frame: &[f32], at: Instant, last: &mut Option<Instant>, session: u64) {
    if let Some(previous) = *last {
        let gap = at.saturating_duration_since(previous);
        if gap > GAP {
            if let Err(error) = writer.flush() { tracing::warn!(session, %error, "Could not flush support chunk at gap"); }
            tracing::info!(session, gap_ms = gap.as_millis() as u64, "Support capture gap");
        }
    }
    *last = Some(at);
    if let Err(error) = writer.push(frame) { tracing::warn!(session, %error, "Could not write support chunk"); }
}
fn writer_loop(dir: PathBuf, session: u64, deadline: Instant, rx: mpsc::Receiver<(Instant, Vec<f32>)>) {
    let mut writer = ChunkWriter::new(dir, session);
    let mut last = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            while let Ok((at, frame)) = rx.try_recv() {
                if at < deadline { accept_frame(&mut writer, &frame, at, &mut last, session); }
            }
            if let Err(error) = writer.flush() { tracing::warn!(session, %error, "Could not flush support chunk at time limit"); }
            break;
        }
        match rx.recv_timeout(deadline.saturating_duration_since(now).min(Duration::from_millis(100))) {
            Ok((at, frame)) => accept_frame(&mut writer, &frame, at, &mut last, session),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                while let Ok((at, frame)) = rx.try_recv() { accept_frame(&mut writer, &frame, at, &mut last, session); }
                if let Err(error) = writer.flush() { tracing::warn!(session, %error, "Could not flush support chunk"); }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tts::read_wav_mono_f32;

    impl Recorder {
        fn capture(&self, samples: &[f32]) {
            let origin = lock_state(&self.state).origin();
            self.feed(origin, samples);
        }
    }

    #[test]
    fn deletion_requires_the_current_finalized_recording() {
        let root = base("delete");
        let recorder = Recorder::new(root.clone(), LIMIT);
        let id = recorder.start().unwrap();
        assert!(recorder.delete(id).is_err());
        recorder.stop();
        assert!(recorder.delete(id + 1).is_err());
        recorder.delete(id).unwrap();
        assert_eq!(recorder.session(), 0);
        assert!(!root.join(id.to_string()).exists());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn stale_frames_cannot_cross_sessions_or_a_privacy_pause() {
        let base = base("epochs");
        let rec = Recorder::new(base.clone(), LIMIT);
        let before = lock_state(&rec.state).origin();
        rec.start().unwrap();
        let first = lock_state(&rec.state).origin();
        rec.stop();
        let id = rec.start().unwrap();
        let second = lock_state(&rec.state).origin();
        rec.feed(before, &[0.1; 80]);
        rec.feed(first, &[0.2; 80]);
        {
            let mut state = lock_state(&rec.state);
            state.blocked = true;
            assert_eq!(state.origin(), Origin::default());
        }
        rec.feed(second, &[0.3; 80]);
        {
            let mut state = lock_state(&rec.state);
            state.blocked = false;
            state.invalidate();
        }
        rec.feed(second, &[0.4; 80]);
        rec.capture(&[0.5; 160]);
        rec.stop();
        let files = saved(&base.join(id.to_string()).join("wake-replay"));
        assert_eq!(files.iter().map(|f| f.0).collect::<Vec<_>>(), [160]);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn active_metadata_tracks_epoch_and_clears_on_stop() {
        let base = base("active-metadata");
        let rec = Recorder::new(base.clone(), LIMIT);
        assert!(lock_state(&rec.state).active_metadata().is_none());
        let id = rec.start().unwrap();
        let active = lock_state(&rec.state).active_metadata().unwrap();
        assert_eq!(active.0, id);
        {
            let mut state = lock_state(&rec.state);
            state.blocked = true;
            assert_eq!(state.origin(), Origin::default());
            assert_eq!(state.active_metadata(), Some(active));
            state.invalidate();
        }
        let blocked = lock_state(&rec.state).active_metadata().unwrap();
        assert_eq!(blocked.0, id);
        assert_ne!(blocked, active);
        rec.stop();
        assert!(lock_state(&rec.state).active_metadata().is_none());
        rec.delete(id).unwrap();
        assert!(lock_state(&rec.state).active_metadata().is_none());
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(feature = "onnx")]
    #[test]
    fn replay_requires_current_unblocked_recording() {
        let root = base("replay-origin");
        let rec = Recorder::new(root.clone(), LIMIT);
        let before = lock_state(&rec.state).origin();
        rec.start().unwrap();
        let mut cfg = kova_core::KovaConfig::default();
        cfg.ambient.diagnostics_enabled = true;
        cfg.ambient.wake_replay = true;
        let resumed = {
            let mut state = lock_state(&rec.state);
            let first = state.origin();
            assert!(state.replay(before).is_none());
            state.replay(first).unwrap().push(&[0.25; 160]);
            state.blocked = true;
            state.invalidate();
            assert!(state.replay(first).is_none());
            state.blocked = false;
            state.invalidate();
            let resumed = state.origin();
            assert!(state.replay(first).is_none());
            let replay = state.replay(resumed).unwrap();
            assert!(replay.take(resumed, &cfg).is_none());
            replay.push(&[0.5; 160]);
            assert!(replay.take(resumed, &cfg).is_some());
            resumed
        };
        rec.stop();
        assert!(lock_state(&rec.state).replay(resumed).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    fn base(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("kova-support-{name}-{}-{}", std::process::id(), unix_ms()));
        fs::create_dir_all(&root).unwrap(); root
    }
    fn saved(dir: &Path) -> Vec<(usize, serde_json::Value)> {
        let mut names: Vec<u64> = fs::read_dir(dir).unwrap().flatten().filter_map(|e| {
            let p = e.path(); (p.extension()? == "wav").then(|| p.file_stem()?.to_str()?.parse().ok())?
        }).collect();
        names.sort_unstable();
        names.into_iter().map(|id| {
            let stem = dir.join(id.to_string());
            let (rate, pcm) = read_wav_mono_f32(&stem.with_extension("wav")).unwrap();
            assert_eq!(rate, RATE);
            (pcm.len(), serde_json::from_slice(&fs::read(stem.with_extension("json")).unwrap()).unwrap())
        }).collect()
    }
    #[test]
    fn explicit_lifecycle_no_prestart_or_default_output() {
        let base = base("life"); let root = base.join("support"); let rec = Recorder::new(root.clone(), LIMIT);
        rec.capture(&[0.1; 80]);
        assert_eq!(rec.session(), 0); assert!(rec.active_info().is_none() && !root.exists());
        let id = rec.start().unwrap(); assert_eq!(rec.start().unwrap(), id);
        let queued_clip = rec.active_info().unwrap().2;
        assert!(!rec.finalized(id));
        assert_eq!(rec.active_info().unwrap().1, root.join(id.to_string()).join("wake-replay"));
        rec.stop(); assert!(rec.active_info().is_none() && rec.session() == id && !base.join("wake-replay").exists());
        assert!(!rec.finalized(id));
        assert!(rec.start().is_err());
        drop(queued_clip);
        assert!(rec.finalized(id));
        assert!(!rec.finalized(id + 1));
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn simultaneous_wake_and_continuous_writes_reserve_distinct_stems() {
        let dir = base("collision");
        fs::create_dir_all(&dir).unwrap();
        let wake = reserve_pair(&dir, 42).unwrap();
        let mut writer = ChunkWriter::new(dir.clone(), 1);
        writer.write_chunk(42, &[0.1; 80]).unwrap();
        assert_eq!(fs::metadata(wake.with_extension("json")).unwrap().len(), 0);
        assert!(!wake.with_extension("wav").exists());
        assert!(dir.join("43.wav").exists());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn chunks_no_transcript_and_gap_timestamps() {
        let base = base("chunks"); let rec = Recorder::new(base.clone(), LIMIT);
        let id = rec.start().unwrap();
        rec.capture(&vec![0.25; CHUNK]); rec.capture(&vec![-0.5; 1_234]); rec.stop();
        let files = saved(&base.join(id.to_string()).join("wake-replay"));
        assert_eq!(files.iter().map(|f| f.0).collect::<Vec<_>>(), [CHUNK, 1_234]);
        for (_, meta) in &files { assert_eq!(meta["kind"], "continuous"); assert!(meta.get("transcript").is_none() && meta.get("error").is_none()); }
        let id = rec.start().unwrap(); rec.capture(&[0.1; 800]);
        std::thread::sleep(GAP + Duration::from_millis(80));
        rec.capture(&[0.2; 200]); rec.stop();
        let files = saved(&base.join(id.to_string()).join("wake-replay"));
        assert_eq!(files.iter().map(|f| f.0).collect::<Vec<_>>(), [800, 200]);
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn expiry_monotonic_and_retains_id() {
        let base = base("expiry"); let rec = Recorder::new(base.clone(), Duration::from_millis(40));
        let id = rec.start().unwrap(); rec.capture(&[0.4; 160]);
        std::thread::sleep(Duration::from_millis(100));
        assert!(rec.active_info().is_none() && rec.session() == id); rec.stop();
        let files = saved(&base.join(id.to_string()).join("wake-replay"));
        assert_eq!(files.iter().map(|f| f.0).collect::<Vec<_>>(), [160]);
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn prune_rejects_links_and_unowned_numeric_dirs() {
        use std::os::unix::fs::symlink;
        let base = base("prune"); let root = base.join("support"); let now = unix_ms();
        for id in [now - 60, now - 50, now - 40, now - 30, now - 20, now - 10, now] {
            create_session(&root, id).unwrap();
            fs::write(root.join(id.to_string()).join("wake-replay").join("1.wav"), []).unwrap();
        }
        let unowned = root.join((now - AGE_MS - 1).to_string()); fs::create_dir(&unowned).unwrap();
        fs::write(unowned.join("keep.txt"), b"x").unwrap();
        let outside = base.join("outside"); fs::create_dir(&outside).unwrap(); fs::write(outside.join("keep.txt"), b"x").unwrap();
        symlink(&outside, root.join((now + 1).to_string())).unwrap();
        prune(&root, now, Some(now - 20));
        assert!(!root.join((now - 60).to_string()).exists() && !root.join((now - 50).to_string()).exists());
        assert!(root.join((now - 40).to_string()).exists() && root.join((now - 20).to_string()).exists() && root.join(now.to_string()).exists());
        assert!(unowned.join("keep.txt").exists() && outside.join("keep.txt").exists());
        assert!(root.join((now + 1).to_string()).is_symlink());
        let link_root = base.join("link-root"); symlink(&outside, &link_root).unwrap();
        assert!(create_session(&link_root, now).is_err());
        fs::remove_dir_all(base).unwrap();
    }
}
