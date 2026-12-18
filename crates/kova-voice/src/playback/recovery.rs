use super::*;

// WASAPI may stop signalling buffers without reporting an error on RDP disconnect.
// Each stream gets fresh flags so late callbacks cannot invalidate its replacement.
#[derive(Default)]
pub(crate) struct StreamStatus {
    pub(crate) active: AtomicBool,
    pub(crate) failed: AtomicBool,
}

const CHECK_INTERVAL: Duration = Duration::from_millis(250);
const STALL_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) fn supervise<T>(
    mut current: (T, Arc<StreamStatus>),
    mut stopping: impl FnMut(Duration) -> bool,
    mut reopen: impl FnMut() -> Result<(T, Arc<StreamStatus>), String>,
    generation: Option<&AtomicU64>,
    watch_stalls: bool,
    interrupt: impl Fn(),
) {
    loop {
        let (stream, status) = current;
        let mut idle = Duration::ZERO;
        loop {
            if stopping(CHECK_INTERVAL) {
                return;
            }
            if status.failed.load(Ordering::Relaxed) {
                break;
            }
            if status.active.swap(false, Ordering::Relaxed) {
                idle = Duration::ZERO;
                // A successful play() alone does not prove the replacement
                // works. Keep output offline until its first callback.
                if let Some(generation) = generation {
                    if generation.load(Ordering::SeqCst) % 2 == 1 {
                        generation.fetch_add(1, Ordering::SeqCst);
                    }
                }
            } else if watch_stalls {
                idle += CHECK_INTERVAL;
            }
            if idle >= STALL_TIMEOUT {
                tracing::warn!("WASAPI stream stalled");
                break;
            }
        }

        // Don't replay a private reply on a different default endpoint.
        if let Some(generation) = generation {
            if generation.fetch_or(1, Ordering::SeqCst).is_multiple_of(2) {
                interrupt();
            }
        }
        drop(stream);
        loop {
            if stopping(RETRY_INTERVAL) {
                return;
            }
            match reopen() {
                Ok(next) => {
                    current = next;
                    break;
                }
                Err(e) => tracing::debug!("WASAPI endpoint still unavailable: {e}"),
            }
        }
    }
}

// Even generations are live. A job queued before a disconnect must stay
// invalid even if the default endpoint has already been replaced.
pub struct OutputTicket(pub(crate) Arc<AtomicU64>, pub(crate) u64);

impl OutputTicket {
    pub fn valid(&self) -> bool {
        self.1.is_multiple_of(2) && self.0.load(Ordering::SeqCst) == self.1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_loopback_waits_for_an_error_and_mute_stops_retries() {
        let status = Arc::new(StreamStatus::default());
        let mut checks = 0;
        let mut retries = 0;
        supervise(
            ((), status.clone()),
            |delay| {
                if delay == RETRY_INTERVAL {
                    retries += 1;
                    return retries == 2;
                }
                checks += 1;
                if checks == 32 {
                    status.failed.store(true, Ordering::Relaxed);
                }
                assert!(checks <= 32);
                false
            },
            || Err("loopback missing".into()),
            None,
            false,
            || panic!("capture must not interrupt output"),
        );
        assert_eq!((checks, retries), (32, 2));
    }

    #[test]
    fn mic_stall_recovers_and_late_error_does_not_kill_replacement() {
        let old = Arc::new(StreamStatus::default());
        let new = Arc::new(StreamStatus::default());
        let mut checks = 0;
        let mut opens = 0;
        supervise(
            ((), old.clone()),
            |delay| {
                if delay == CHECK_INTERVAL {
                    checks += 1;
                    new.active.store(true, Ordering::Relaxed);
                    if checks == 10 {
                        old.failed.store(true, Ordering::Relaxed);
                    }
                }
                checks == 20
            },
            || {
                opens += 1;
                assert_eq!(opens, 1);
                Ok(((), new.clone()))
            },
            None,
            true,
            || panic!("capture must not interrupt output"),
        );
        assert_eq!(opens, 1);
    }

    #[test]
    fn replacement_endpoint_does_not_play_old_fade_or_offline_cues() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        pb.begin_utterance();
        pb.push_samples(&[0.5; 8192], &cancel).unwrap();
        let mut out = [0.0; 8];
        pb.read_into(&mut out);
        assert_eq!(out, [0.5; 8]);
        pb.interrupt(&cancel);
        pb.push_immediate(&[0.25; 8]);
        pb.reset_endpoint();
        pb.read_into(&mut out);
        assert_eq!(out, [0.0; 8]);
        assert!(pb.begin_if_current(pb.epoch(), &cancel));
        pb.push_samples(&[0.75; 8192], &cancel).unwrap();
        pb.read_into(&mut out);
        assert_eq!(out, [0.75; 8]);
    }

    #[test]
    fn interruption_releases_drain_and_rejects_late_audio() {
        use crate::AudioSink;
        let buffer = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        buffer.begin_utterance();
        buffer.push_samples(&[0.5; 100], &cancel).unwrap();
        buffer.finish_utterance();
        buffer.interrupt(&cancel);
        assert!(cancel.load(Ordering::SeqCst));
        assert!(!buffer.is_playing());
        assert!(buffer.push_samples(&[0.5], &cancel).is_err());
        buffer.wait_until_drained(&cancel);
        let mut samples = [1.0; 100];
        buffer.read_into(&mut samples);
        assert_eq!(samples, [0.0; 100]);
    }

    #[test]
    fn disconnect_releases_backpressured_synthesizer() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        pb.begin_utterance();
        let producer = pb.clone();
        let flag = cancel.clone();
        let (done, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let pushed = producer.push_samples(&vec![0.5; MAX_BUFFER_SAMPLES + 1], &flag);
            done.send(pushed).unwrap();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while pb.inner.0.lock().unwrap().samples.len() != MAX_BUFFER_SAMPLES {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(result.try_recv().is_err());
        pb.interrupt(&cancel);
        assert!(matches!(
            result.recv_timeout(Duration::from_secs(1)),
            Ok(Err(VoiceError::Cancelled))
        ));
        worker.join().unwrap();
        assert!(pb.inner.0.lock().unwrap().samples.is_empty());
    }

    #[test]
    fn invalidation_interrupts_once_and_retries_until_replaced() {
        let generation = Arc::new(AtomicU64::new(0));
        let queued = OutputTicket(generation.clone(), 0);
        let offline = OutputTicket(generation.clone(), 1);
        let failed = Arc::new(StreamStatus::default());
        failed.failed.store(true, Ordering::Relaxed);
        let interrupted = AtomicBool::new(false);
        let mut attempts = 0;
        assert!(queued.valid());
        supervise(
            ((), failed),
            |_| generation.load(Ordering::SeqCst) == 2,
            || {
                assert!(interrupted.load(Ordering::SeqCst));
                assert!(!queued.valid() && !offline.valid());
                attempts += 1;
                match attempts {
                    1 => Err("device missing".into()),
                    2 => Ok(((), Arc::new(StreamStatus::default()))),
                    3 => {
                        let live = Arc::new(StreamStatus::default());
                        live.active.store(true, Ordering::Relaxed);
                        Ok(((), live))
                    }
                    _ => panic!("unexpected open"),
                }
            },
            Some(&generation),
            true,
            || assert!(!interrupted.swap(true, Ordering::SeqCst)),
        );
        assert_eq!(attempts, 3);
        assert!(!queued.valid() && !offline.valid());
        assert!(OutputTicket(generation, 2).valid());
    }

    #[test]
    fn silent_stall_is_detected_and_shutdown_interrupts_backoff() {
        let generation = AtomicU64::new(0);
        let status = Arc::new(StreamStatus::default());
        status.active.store(true, Ordering::Relaxed);
        let mut checks = 0;
        supervise(
            ((), status),
            |delay| {
                if delay == RETRY_INTERVAL {
                    return true;
                }
                checks += 1;
                assert!(checks <= 9);
                false
            },
            || panic!("shutdown must prevent reopen"),
            Some(&generation),
            true,
            || {},
        );
        assert_eq!(generation.load(Ordering::SeqCst), 1);
        assert_eq!(checks, 9);
    }
}
