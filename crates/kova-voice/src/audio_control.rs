//! Mutes other audio for the lifetime of a dictation without blocking the
//! voice actor or audio callbacks.
//!
//! [`AudioControl`] is a single-owner, idempotent switch. Changing its state
//! only sends an intent to a dedicated worker thread; all platform audio work
//! happens there. Dropping the control restores any mute it owns before
//! returning (bounded by the worker's restore wait).

use std::io;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

/// How long `Drop` waits for the worker to restore audio before detaching.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

/// A platform mute implementation. Every method runs on the control worker
/// thread, never on the caller's thread.
pub(crate) trait Backend {
    /// Attempts to mute other audio, returning `true` only when this call
    /// changed audio state and [`Backend::restore`] must later undo it.
    /// Already-muted outputs, missing audio servers and failed commands return
    /// `false`.
    fn mute(&mut self) -> bool;

    /// Undoes a mute previously reported by [`Backend::mute`].
    fn restore(&mut self);
}

enum Command {
    Set(bool),
    Shutdown(SyncSender<()>),
    #[cfg(test)]
    Barrier(SyncSender<()>),
}

struct Worker {
    commands: Sender<Command>,
    handle: JoinHandle<()>,
}

/// Owns the mute state for one dictation lifecycle.
pub(crate) struct AudioControl {
    start: fn() -> io::Result<Worker>,
    desired: bool,
    worker: Option<Worker>,
}

impl Default for AudioControl {
    fn default() -> Self {
        Self {
            start: || spawn_worker(default_backend),
            desired: false,
            worker: None,
        }
    }
}

impl AudioControl {
    pub(crate) fn media() -> Self {
        Self {
            start: || spawn_worker(crate::media_control::Backend::default),
            desired: false,
            worker: None,
        }
    }

    /// Requests that other audio be muted (`true`) or restored (`false`).
    ///
    /// Calls are idempotent and return immediately. The first `true` lazily
    /// starts the worker thread; repeated values do not queue work.
    pub(crate) fn set(&mut self, muted: bool) {
        if self.desired == muted {
            return;
        }
        self.desired = muted;

        if muted && self.worker.is_none() {
            match (self.start)() {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    tracing::warn!(%error, "could not start audio control worker");
                    return;
                }
            }
        }

        let Some(worker) = &self.worker else {
            return;
        };
        if worker.commands.send(Command::Set(muted)).is_err() {
            tracing::warn!("audio control worker is unavailable");
        }
    }

    #[cfg(test)]
    fn from_worker(worker: Worker) -> Self {
        Self {
            start: || spawn_worker(default_backend),
            desired: false,
            worker: Some(worker),
        }
    }

    /// Blocks until every command sent before this call has been handled.
    #[cfg(test)]
    fn barrier(&self) {
        let Some(worker) = &self.worker else {
            return;
        };
        let (ack, done) = mpsc::sync_channel(1);
        if worker.commands.send(Command::Barrier(ack)).is_ok() {
            let _ = done.recv_timeout(Duration::from_secs(2));
        }
    }
}

impl Drop for AudioControl {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let (ack, done) = mpsc::sync_channel(1);
        match worker.commands.send(Command::Shutdown(ack)) {
            Ok(()) => match done.recv_timeout(SHUTDOWN_WAIT) {
                Ok(()) => {
                    let _ = worker.handle.join();
                }
                Err(_) => {
                    tracing::warn!("timed out waiting for audio control to restore audio");
                }
            },
            Err(_) => {
                let _ = worker.handle.join();
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn default_backend() -> linux::Backend {
    linux::Backend::default()
}

#[cfg(target_os = "windows")]
fn default_backend() -> windows::Backend {
    windows::Backend::default()
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn default_backend() -> NoopBackend {
    NoopBackend
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
struct NoopBackend;

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
impl Backend for NoopBackend {
    fn mute(&mut self) -> bool {
        false
    }

    fn restore(&mut self) {}
}

fn spawn_worker<B, F>(create: F) -> io::Result<Worker>
where
    B: Backend + 'static,
    F: FnOnce() -> B + Send + 'static,
{
    let (commands, receiver) = mpsc::channel();
    let handle = thread::Builder::new()
        .name("kova-audio-control".into())
        .spawn(move || {
            // Declared before the backend so COM interfaces are released before
            // `CoUninitialize` runs when the worker exits.
            #[cfg(target_os = "windows")]
            let _com = windows::init_thread();
            let mut backend = create();
            serve(receiver, &mut backend);
        })?;
    Ok(Worker { commands, handle })
}

fn serve<B: Backend>(receiver: Receiver<Command>, backend: &mut B) {
    let mut owned = false;
    while let Ok(command) = receiver.recv() {
        match command {
            Command::Set(true) => {
                if !owned {
                    owned = backend.mute();
                }
            }
            Command::Set(false) => {
                if owned {
                    backend.restore();
                    owned = false;
                }
            }
            Command::Shutdown(ack) => {
                if owned {
                    backend.restore();
                }
                let _ = ack.send(());
                return;
            }
            #[cfg(test)]
            Command::Barrier(ack) => {
                let _ = ack.send(());
            }
        }
    }
    if owned {
        backend.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Instant;

    #[derive(Default)]
    struct Events {
        log: Mutex<Vec<&'static str>>,
        wake: Condvar,
    }

    impl Events {
        fn push(&self, event: &'static str) {
            self.log.lock().unwrap().push(event);
            self.wake.notify_all();
        }

        fn snapshot(&self) -> Vec<&'static str> {
            self.log.lock().unwrap().clone()
        }

        fn wait_len(&self, len: usize) -> Vec<&'static str> {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut log = self.log.lock().unwrap();
            while log.len() < len {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "timed out with events: {:?}", *log);
                let (next, _) = self.wake.wait_timeout(log, remaining).unwrap();
                log = next;
            }
            log.clone()
        }
    }

    struct FakeBackend {
        events: Arc<Events>,
        mute_result: bool,
    }

    impl Backend for FakeBackend {
        fn mute(&mut self) -> bool {
            self.events.push("mute");
            self.mute_result
        }

        fn restore(&mut self) {
            self.events.push("restore");
        }
    }

    fn fake_control(events: &Arc<Events>, mute_result: bool) -> AudioControl {
        let events = events.clone();
        let worker = spawn_worker(move || FakeBackend {
            events,
            mute_result,
        })
        .unwrap();
        AudioControl::from_worker(worker)
    }

    #[test]
    fn default_does_nothing_until_muted() {
        let mut control = AudioControl::default();
        assert!(!control.desired);
        assert!(control.worker.is_none());
        control.set(false);
        assert!(control.worker.is_none());
        drop(control);
    }

    #[test]
    fn set_is_idempotent_and_drop_restores() {
        let events = Arc::new(Events::default());
        let mut control = fake_control(&events, true);

        control.set(true);
        control.set(true);
        control.barrier();
        assert_eq!(events.snapshot(), vec!["mute"]);

        control.set(false);
        control.set(false);
        control.barrier();
        assert_eq!(events.snapshot(), vec!["mute", "restore"]);

        control.set(true);
        events.wait_len(3);
        assert_eq!(events.snapshot(), vec!["mute", "restore", "mute"]);

        drop(control);
        assert_eq!(
            events.snapshot(),
            vec!["mute", "restore", "mute", "restore"]
        );
    }

    #[test]
    fn failed_or_skipped_mute_is_not_restored() {
        let events = Arc::new(Events::default());
        let mut control = fake_control(&events, false);

        control.set(true);
        control.barrier();
        control.set(false);
        control.barrier();
        assert_eq!(events.snapshot(), vec!["mute"]);

        control.set(true);
        control.barrier();
        assert_eq!(events.snapshot(), vec!["mute", "mute"]);

        drop(control);
        assert_eq!(events.snapshot(), vec!["mute", "mute"]);
    }

    struct BlockingBackend {
        events: Arc<Events>,
        started: Sender<()>,
        release: Receiver<()>,
    }

    impl Backend for BlockingBackend {
        fn mute(&mut self) -> bool {
            let _ = self.started.send(());
            let _ = self.release.recv();
            self.events.push("mute");
            true
        }

        fn restore(&mut self) {
            self.events.push("restore");
        }
    }

    #[test]
    fn worker_is_nonblocking_and_drop_waits_for_restore() {
        let events = Arc::new(Events::default());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker_events = events.clone();
        let worker = spawn_worker(move || BlockingBackend {
            events: worker_events,
            started: started_tx,
            release: release_rx,
        })
        .unwrap();
        let mut control = AudioControl::from_worker(worker);

        control.set(true);
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // The worker is blocked inside `mute`; transitions still only queue.
        control.set(false);

        let (dropping_tx, dropping_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let dropper = thread::spawn(move || {
            dropping_tx.send(()).unwrap();
            drop(control);
            done_tx.send(()).unwrap();
        });
        dropping_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "drop returned before the worker finished restoring"
        );

        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        dropper.join().unwrap();
        assert_eq!(events.snapshot(), vec!["mute", "restore"]);
    }
}
