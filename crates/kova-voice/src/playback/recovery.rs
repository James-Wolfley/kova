use super::*;

// An endpoint can stop signalling buffers without reporting an error.
// Each stream gets fresh flags so late callbacks cannot invalidate its replacement.
pub(crate) struct StreamStatus {
    started: std::time::Instant,
    // Nanoseconds since stream creation plus one. Zero means no usable callback.
    last: AtomicU64,
    pub(crate) failed: AtomicBool,
}

impl Default for StreamStatus {
    fn default() -> Self {
        Self {
            started: std::time::Instant::now(),
            last: AtomicU64::new(0),
            failed: AtomicBool::new(false),
        }
    }
}

pub(crate) const CHECK_INTERVAL: Duration = Duration::from_millis(250);
const STALL_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const RETRY_INTERVAL: Duration = Duration::from_secs(1);

impl StreamStatus {
    fn now(&self) -> u64 {
        self.started.elapsed().as_nanos() as u64 + 1
    }

    #[cfg(any(windows, test))]
    pub(crate) fn captured(&self) {
        self.last.store(self.now(), Ordering::Release);
    }

    #[cfg(any(feature = "pipewire", test))]
    pub(crate) fn capture(&self, watch_stalls: bool, publish: impl FnOnce()) -> bool {
        let now = self.now();
        if !self.usable(now, watch_stalls) {
            return false;
        }
        publish();
        self.last.store(now, Ordering::Release);
        true
    }

    fn usable(&self, now: u64, watch_stalls: bool) -> bool {
        let last = self.last.load(Ordering::Acquire).max(1);
        if watch_stalls && now.saturating_sub(last) >= STALL_TIMEOUT.as_nanos() as u64 {
            self.failed.store(true, Ordering::Release);
        }
        !self.failed.load(Ordering::Acquire)
    }

    // The stream owner may itself be delayed. Reject a late callback before
    // consuming speech or touching any samples cached by the resampler.
    pub(crate) fn render<T: Copy>(
        &self,
        out: &mut [T],
        channels: usize,
        silence: T,
        fill: impl FnOnce(&mut [T]),
    ) {
        let now = self.now();
        if out.len() < channels || !self.usable(now, true) {
            out.fill(silence);
            return;
        }
        fill(out);
        self.last.store(now, Ordering::Release);
    }

    pub(crate) fn ready(&self) -> bool {
        self.last.load(Ordering::Acquire) != 0 && !self.failed.load(Ordering::Acquire)
    }

    pub(crate) fn healthy(&self, generation: Option<&AtomicU64>, watch_stalls: bool) -> bool {
        if !self.usable(self.now(), watch_stalls) {
            return false;
        }
        if self.ready() {
            if let Some(generation) = generation {
                if generation.load(Ordering::SeqCst) % 2 == 1 {
                    generation.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        true
    }
}

pub(super) fn disconnect(generation: &AtomicU64, interrupt: impl FnOnce()) {
    if generation.fetch_or(1, Ordering::SeqCst).is_multiple_of(2) {
        interrupt();
    }
}

#[cfg(any(windows, feature = "pipewire", test))]
pub(crate) fn supervise<T>(
    current: (T, Arc<StreamStatus>),
    mut stopping: impl FnMut(Duration) -> bool,
    reopen: impl FnMut() -> Result<(T, Arc<StreamStatus>), String>,
    generation: Option<&AtomicU64>,
    watch_stalls: bool,
    interrupt: impl Fn(),
) {
    supervise_pumping(
        current,
        |_, delay| stopping(delay),
        reopen,
        generation,
        watch_stalls,
        interrupt,
    );
}

#[cfg(any(windows, feature = "pipewire", test))]
pub(crate) fn supervise_pumping<T>(
    mut current: (T, Arc<StreamStatus>),
    mut wait: impl FnMut(Option<&mut T>, Duration) -> bool,
    mut reopen: impl FnMut() -> Result<(T, Arc<StreamStatus>), String>,
    generation: Option<&AtomicU64>,
    watch_stalls: bool,
    interrupt: impl Fn(),
) {
    loop {
        let (mut stream, status) = current;
        loop {
            if wait(Some(&mut stream), CHECK_INTERVAL) {
                return;
            }
            if !status.healthy(generation, watch_stalls) {
                tracing::warn!("Audio stream failed or stalled");
                break;
            }
        }

        // Don't replay a private reply on a different default endpoint.
        if let Some(generation) = generation {
            disconnect(generation, &interrupt);
        }
        drop(stream);
        loop {
            if wait(None, RETRY_INTERVAL) {
                return;
            }
            match reopen() {
                Ok(next) => {
                    current = next;
                    break;
                }
                Err(e) => tracing::debug!("Audio endpoint still unavailable: {e}"),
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

    fn overdue() -> StreamStatus {
        StreamStatus {
            started: std::time::Instant::now() - STALL_TIMEOUT - Duration::from_millis(10),
            ..Default::default()
        }
    }

    #[test]
    fn identical_generation_numbers_on_distinct_endpoints_are_not_interchangeable() {
        let pb = PlaybackBuffer::new();
        assert!(pb.reserve_output().is_none());
        pb.bind_output(Arc::new(AtomicU64::new(2)));
        let old = pb.reserve_output().unwrap();
        pb.bind_output(Arc::new(AtomicU64::new(2)));
        assert!(!old.valid());
        assert!(pb.reserve_output().unwrap().valid());
    }

    #[test]
    fn startup_needs_a_complete_frame_and_an_unfailed_callback() {
        let generation = AtomicU64::new(1);
        let status = StreamStatus::default();
        let mut pcm = [0u8; 2];
        status.render(&mut pcm[..1], 2, 128, |_| panic!("incomplete frame"));
        assert_eq!(pcm[0], 128);
        assert!(status.healthy(Some(&generation), true));
        assert_eq!(generation.load(Ordering::SeqCst), 1);
        status.render(&mut pcm, 2, 128, |out| out.fill(128));
        assert!(status.healthy(Some(&generation), true));
        assert_eq!(generation.load(Ordering::SeqCst), 2);
        let silent = overdue();
        assert!(!silent.healthy(None, true));
        assert!(!silent.ready());
    }

    #[test]
    fn delayed_callback_silences_without_consuming_speech_before_watchdog() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        pb.begin_utterance();
        pb.push_samples(&[0.75; 8], &cancel).unwrap();
        pb.finish_utterance();
        let status = overdue();
        status.last.store(1_000_000, Ordering::Release);
        let mut out = [1.0; 8];
        status.render(&mut out, 1, 0.0, |out| pb.read_into(out));
        assert_eq!(out, [0.0; 8]);
        assert_eq!(pb.inner.0.lock().unwrap().samples.len(), 8);
        assert_eq!(pb.take_output_peak(), 0.0);
        assert!(status.failed.load(Ordering::Acquire));
        let mut pcm = [255u8; 4];
        status.render(&mut pcm, 2, 128, |_| panic!("failed stream resumed"));
        assert_eq!(pcm, [128; 4]);
        assert!(!status.healthy(None, true));
    }

    #[test]
    fn failed_output_invalidates_speech_until_a_fresh_callback() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(0));
        let old = OutputTicket(generation.clone(), 0);
        let status = StreamStatus::default();
        pb.set_speech_volume(50);
        pb.begin_utterance();
        pb.push_samples(&[0.5; 128], &cancel).unwrap();
        status.render(&mut [0.0], 1, 0.0, |_| {});
        status.failed.store(true, Ordering::Relaxed);
        assert!(!status.healthy(Some(&generation), true));
        disconnect(&generation, || pb.interrupt(&cancel));
        disconnect(&generation, || panic!("interrupted twice"));
        assert!(cancel.load(Ordering::SeqCst));
        assert!(!pb.is_playing());
        pb.reset_endpoint();
        let replacement = StreamStatus::default();
        assert!(replacement.healthy(Some(&generation), true));
        assert_eq!(generation.load(Ordering::SeqCst), 1);
        replacement.render(&mut [0.0], 1, 0.0, |_| {});
        assert!(replacement.healthy(Some(&generation), true));
        assert!(!old.valid());
        assert!(OutputTicket(generation, 2).valid());
        assert!(pb.begin_if_current(pb.epoch(), &cancel));
        pb.push_samples(&[0.5; 8], &cancel).unwrap();
        pb.finish_utterance();
        let mut out = [0.0; 8];
        pb.read_into(&mut out);
        assert_eq!(out, [0.25; 8]);
        assert_eq!(pb.take_output_peak(), 0.25);
    }

    #[test]
    fn silent_loopback_waits_for_an_error_and_mute_stops_retries() {
        let status = Arc::new(overdue());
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
        let old = Arc::new(overdue());
        let new = Arc::new(StreamStatus::default());
        let mut checks = 0;
        let mut opens = 0;
        supervise(
            ((), old.clone()),
            |delay| {
                if delay == CHECK_INTERVAL {
                    checks += 1;
                    new.captured();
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
                    2 => Ok(((), Arc::new(overdue()))),
                    3 => {
                        let live = Arc::new(StreamStatus::default());
                        live.render(&mut [0.0], 1, 0.0, |_| {});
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
        let status = Arc::new(overdue());
        status.last.store(1, Ordering::Release);
        let mut checks = 0;
        supervise(
            ((), status),
            |delay| {
                if delay == RETRY_INTERVAL {
                    return true;
                }
                checks += 1;
                assert!(checks <= 1);
                false
            },
            || panic!("shutdown must prevent reopen"),
            Some(&generation),
            true,
            || {},
        );
        assert_eq!(generation.load(Ordering::SeqCst), 1);
        assert_eq!(checks, 1);
    }

    #[test]
    fn capture_waits_for_first_packet_and_rejects_late_callbacks() {
        let status = StreamStatus::default();
        let mut published = 0;
        assert!(!status.ready());
        assert!(status.healthy(None, true));
        assert!(status.capture(true, || published += 1));
        assert_eq!(published, 1);
        assert!(status.ready());
        assert!(status.healthy(None, true));
        let late = overdue();
        assert!(!late.capture(true, || panic!("failed stream published audio")));
        assert!(!late.ready());
        assert!(!late.healthy(None, true));
    }

    #[test]
    fn silent_monitor_stays_healthy_without_packets() {
        let old = || StreamStatus {
            started: std::time::Instant::now() - STALL_TIMEOUT - Duration::from_millis(10),
            last: AtomicU64::new(0),
            failed: AtomicBool::new(false),
        };
        let no_packets = old();
        assert!(no_packets.healthy(None, false));
        assert!(!no_packets.ready());
        let timed_out = old();
        assert!(!timed_out.healthy(None, true));
        let silent = old();
        assert!(silent.capture(false, || {}));
        assert!(silent.healthy(None, false));
        assert!(silent.ready());
    }

    #[test]
    fn pumping_supervision_pumps_live_streams_and_retries_reopens() {
        let old = Arc::new(overdue());
        let replacement = Arc::new(StreamStatus::default());
        let captured = replacement.clone();
        let mut pumps = 0;
        let mut reopens = 0;
        supervise_pumping(
            (0u8, old),
            |stream, delay| {
                if let Some(stream) = stream {
                    assert_eq!(delay, CHECK_INTERVAL);
                    *stream += 1;
                    pumps += 1;
                    captured.captured();
                    if *stream == 14 {
                        return true;
                    }
                } else {
                    assert_eq!(delay, RETRY_INTERVAL);
                }
                false
            },
            || {
                reopens += 1;
                if reopens == 1 {
                    Err("device still missing".into())
                } else {
                    Ok((7u8, replacement.clone()))
                }
            },
            None,
            true,
            || {},
        );
        assert_eq!(reopens, 2);
        assert_eq!(pumps, 8);
        assert!(replacement.ready());
    }
}
