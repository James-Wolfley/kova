use std::collections::VecDeque;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
};
use std::time::Duration;

use crate::cue::PLAYBACK_SAMPLE_RATE;
use crate::error::VoiceError;

#[cfg(any(windows, feature = "pipewire", test))]
pub(crate) mod recovery;

/// Default queue limit for engines without a known generation bound.
const MAX_BUFFER_SAMPLES: usize = PLAYBACK_SAMPLE_RATE as usize * 30;
/// Allow even very slow SNAC generation to finish before draining (under 10 MiB of PCM).
const MAX_STREAM_SAMPLES: usize = 1200 * 2048;
/// Prebuffer before starting playback (~300 ms at 24 kHz) to prevent early stuttering.
const PREBUFFER_SAMPLES: usize = (PLAYBACK_SAMPLE_RATE as usize * 300) / 1000;
/// Rebuffer target if playback ever runs dry mid-utterance (~1,200 ms) to stop repeated pauses.
const REBUFFER_SAMPLES: usize = (PLAYBACK_SAMPLE_RATE as usize * 1_200) / 1000;
/// Smooth fade-out length on underrun or instant cancel (~2.7 ms).
const FADE_SAMPLES: usize = 64;
/// Default speech volume (100% = unchanged PCM).
const DEFAULT_SPEECH_VOLUME_PERCENT: u8 = 100;
/// Maximum selectable speech boost.
const MAX_SPEECH_VOLUME_PERCENT: u8 = 150;

/// Audio sink receiving 24 kHz mono f32 PCM chunks from a TTS engine.
pub trait AudioSink: Send + Sync {
    /// For producers that emit fixed-size chunks, measure their cadence before playback.
    /// Offline renderers can consume samples immediately.
    fn measure_cadence(&self, _max_samples: usize) {}
    /// HTTP reads can split one generated burst into many immediate deliveries.
    fn measure_http_cadence(&self) {}
    /// Push PCM samples; blocks with backpressure if the buffer is full, or returns
    /// `VoiceError::Cancelled` if cancelled.
    fn push_samples(&self, samples: &[f32], cancel: &Arc<AtomicBool>) -> Result<(), VoiceError>;
    /// Marks the end of the current utterance so any remaining samples (< prebuffer) drain cleanly.
    fn finish_utterance(&self);
}

#[derive(Debug)]
struct SharedQueue {
    samples: VecDeque<f32>,
    cues: VecDeque<f32>,
    utterance: u64,
    started: bool,
    /// True while an utterance is actively being produced (prebuffer gate applies).
    producing: bool,
    /// True once prebuffer threshold is reached (or utterance finished) and audio is flowing.
    draining: bool,
    /// Active sample threshold required before resuming playback (starts at 300 ms, widens to 1.2 s after an underrun).
    prebuffer_target: usize,
    queue_limit: usize,
    cadence: Option<Cadence>,
    underruns: u32,
    /// Last output sample for click-free fade-out on underrun/cancel.
    last_sample: f32,
    fade_remaining: usize,
    fade_start_sample: f32,
}

impl Default for SharedQueue {
    fn default() -> Self {
        Self {
            samples: VecDeque::with_capacity(PLAYBACK_SAMPLE_RATE as usize * 4),
            cues: VecDeque::new(),
            utterance: 0,
            started: false,
            producing: false,
            draining: false,
            prebuffer_target: PREBUFFER_SAMPLES,
            queue_limit: MAX_BUFFER_SAMPLES,
            cadence: None,
            underruns: 0,
            last_sample: 0.0,
            fade_remaining: 0,
            fade_start_sample: 0.0,
        }
    }
}

#[derive(Debug, Default)]
struct Cadence {
    http: Option<HttpCadence>,
    times: Option<(std::time::Instant, std::time::Instant)>,
    first_count: usize,
    produced: usize,
    max_samples: usize,
    recent_cost: f64,
}

/// No generation cap is known for local HTTP helpers. Wait for sustained
/// real-time delivery, EOF or queue capacity. Ignore startup and the entire
/// first burst, which can include seconds of server-side prebuffer.
#[derive(Debug, Default)]
struct HttpCadence {
    burst: Option<std::time::Instant>,
    intervals: VecDeque<(Duration, usize)>,
}

impl HttpCadence {
    fn ready(&mut self, now: std::time::Instant, count: usize, buffered: usize) -> bool {
        let start = self.burst.get_or_insert(now);
        // Group loopback fragments. Four intervals must span at least
        // 200 ms even when the server sends very small packets.
        if now - *start >= Duration::from_millis(60) {
            if self.intervals.len() == 4 {
                self.intervals.pop_front();
            }
            self.intervals.push_back((now - *start, 0));
            *start = now;
        }
        if let Some((_, samples)) = self.intervals.back_mut() {
            *samples += count;
        }
        if self.intervals.len() < 2 {
            return false;
        }
        let elapsed: Duration = self.intervals.iter().map(|i| i.0).sum();
        let audio: usize = self.intervals.iter().map(|i| i.1).sum();
        let gap = self.intervals.iter().map(|i| i.0).max().unwrap();
        let rate = PLAYBACK_SAMPLE_RATE as f64;
        // Allow minor scheduling jitter, and retain a whole delivery gap
        // plus a margin for uneven bursts before letting playback start.
        audio >= PLAYBACK_SAMPLE_RATE as usize / 5
            && elapsed.as_secs_f64() * rate <= audio as f64 * 1.02
            && buffered as f64 >= gap.as_secs_f64() * rate * 1.25
    }
}

impl Cadence {
    fn ready(&mut self, now: std::time::Instant, count: usize, buffered: usize) -> bool {
        if let Some(http) = &mut self.http {
            return http.ready(now, count, buffered);
        }
        // Exclude loading and prefill. Cost is seconds of work per second of PCM.
        self.produced += count;
        let Some((first, previous)) = self.times else {
            self.times = Some((now, now));
            self.first_count = count;
            return false;
        };
        self.times = Some((first, now));
        let rate = PLAYBACK_SAMPLE_RATE as f64;
        let mean = now.duration_since(first).as_secs_f64() * rate
            / (self.produced - self.first_count) as f64;
        let last = now.duration_since(previous).as_secs_f64() * rate / count as f64;
        self.recent_cost = if self.produced == self.first_count + count {
            last
        } else {
            0.6 * self.recent_cost + 0.4 * last
        };
        let cost = mean.max(self.recent_cost) * 1.1;
        if cost <= 1.0 {
            return true;
        }
        // Cover the projected shortfall through the generation cap, plus one
        // whole delivery interval for discrete chunks. Early EOS opens the gate.
        let remaining = self.max_samples.saturating_sub(self.produced);
        let needed = remaining as f64 * (cost - 1.0) + cost * self.first_count as f64;
        buffered as f64 >= needed
    }
}

impl SharedQueue {
    fn stop_window(&self) -> Option<u64> {
        (self.started && (self.producing || !self.samples.is_empty())).then_some(self.utterance)
    }

    fn observe_delivery(&mut self, now: std::time::Instant, count: usize) {
        let Some(cadence) = &mut self.cadence else {
            return;
        };
        // Keep measuring during playback. After a slowdown, only unplayed
        // samples can cover the remaining deficit.
        let ready = cadence.ready(now, count, self.samples.len() + count);
        if !self.draining {
            self.prebuffer_target = match (ready, self.underruns) {
                (true, 0) => PREBUFFER_SAMPLES,
                (true, 1) => REBUFFER_SAMPLES,
                _ => self.queue_limit,
            };
        }
    }
}

/// Shared playback buffer + control handle used by TTS, cues, and barge-in cancellation.
#[derive(Clone)]
pub struct PlaybackBuffer {
    inner: Arc<(Mutex<SharedQueue>, Condvar)>,
    #[cfg(any(windows, feature = "pipewire", test))]
    output: Arc<Mutex<Option<Arc<AtomicU64>>>>,
    playing: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    /// Speech-only gain in whole percent (0..=150). Read once per callback.
    speech_volume_percent: Arc<AtomicU8>,
    /// Maximum absolute rendered sample since the last `take_output_peak`, stored as f32 bits.
    output_peak_bits: Arc<AtomicU32>,
}

impl Default for PlaybackBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackBuffer {
    pub fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(SharedQueue::default()), Condvar::new())),
            #[cfg(any(windows, feature = "pipewire", test))]
            output: Arc::default(),
            playing: Arc::new(AtomicBool::new(false)),
            epoch: Arc::new(AtomicU64::new(0)),
            speech_volume_percent: Arc::new(AtomicU8::new(DEFAULT_SPEECH_VOLUME_PERCENT)),
            output_peak_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    /// Sets the playback gain for queued speech only, as a percentage of unity.
    /// Values above 150% saturate; cues, OS volume and interruption behavior are unaffected.
    pub fn set_speech_volume(&self, percent: u8) {
        self.speech_volume_percent.store(
            percent.min(MAX_SPEECH_VOLUME_PERCENT),
            Ordering::Relaxed,
        );
    }

    /// Returns the maximum absolute rendered output sample (post-volume, including cues
    /// and fades) since the previous call, and resets the measurement.
    pub fn take_output_peak(&self) -> f32 {
        f32::from_bits(self.output_peak_bits.swap(0, Ordering::AcqRel))
    }

    /// A wake word can interrupt loading, but stop phrases only apply once
    /// the output callback has taken speech from this utterance.
    pub(crate) fn stop_window(&self) -> Option<u64> {
        let q = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        q.stop_window()
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    #[cfg(any(windows, feature = "pipewire", test))]
    pub(crate) fn bind_output(&self, generation: Arc<AtomicU64>) {
        let mut output = self.output.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = output.as_ref() {
            if Arc::ptr_eq(previous, &generation) {
                return;
            }
            previous.fetch_or(1, Ordering::SeqCst);
        }
        *output = Some(generation);
    }

    // Only the actor and request submitters use this lock, never the audio thread.
    #[cfg(any(windows, feature = "pipewire", test))]
    pub(crate) fn reserve_output(&self) -> Option<recovery::OutputTicket> {
        let output = self.output.lock().unwrap_or_else(|e| e.into_inner());
        let generation = output.as_ref()?;
        let current = generation.load(Ordering::SeqCst);
        current
            .is_multiple_of(2)
            .then(|| recovery::OutputTicket(generation.clone(), current))
    }

    /// Marks the start of a new streaming utterance (enables prebuffering).
    pub fn begin_utterance(&self) {
        self.begin_if_current(self.epoch(), &AtomicBool::new(false));
    }

    pub(crate) fn begin_if_current(&self, epoch: u64, cancel: &AtomicBool) -> bool {
        let (lock, _) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.epoch() != epoch {
            return false;
        }
        cancel.store(false, Ordering::SeqCst);
        q.utterance = q.utterance.wrapping_add(1);
        q.started = false;
        q.producing = true;
        q.underruns = 0;
        q.cadence = None;
        q.queue_limit = MAX_BUFFER_SAMPLES;
        q.prebuffer_target = PREBUFFER_SAMPLES;
        if q.samples.len() < q.prebuffer_target {
            q.draining = false;
        }
        self.playing.store(true, Ordering::Relaxed);
        true
    }

    /// Immediately cancels and clears queued audio with a 64-sample smooth fade-out.
    pub fn clear_immediately(&self) {
        self.clear(None, None);
    }

    pub(crate) fn interrupt(&self, cancel: &AtomicBool) {
        self.clear(Some(cancel), None);
    }

    #[cfg(any(feature = "onnx", test))]
    pub(crate) fn spoken_stop(
        &self,
        window: u64,
        cancel: &AtomicBool,
        spoken: &AtomicBool,
    ) -> bool {
        self.clear(Some(cancel), Some((window, spoken)))
    }

    #[cfg(any(windows, feature = "pipewire", test))]
    pub(crate) fn reset_endpoint(&self) {
        let mut q = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        q.cues.clear();
        q.last_sample = 0.0;
        q.fade_remaining = 0;
        self.discard_speech(&mut q);
        self.inner.1.notify_all();
    }

    fn clear(&self, cancel: Option<&AtomicBool>, stop: Option<(u64, &AtomicBool)>) -> bool {
        let (lock, cvar) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        // Recognition runs outside this lock and can outlive its utterance.
        if let Some((window, spoken)) = stop {
            if q.stop_window() != Some(window) {
                return false;
            }
            spoken.store(true, Ordering::SeqCst);
        }
        if let Some(cancel) = cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        self.epoch.fetch_add(1, Ordering::SeqCst);
        q.cues.clear();
        self.discard_speech(&mut q);
        cvar.notify_all();
        true
    }

    pub(crate) fn synthesis_failed(&self) {
        let (lock, cvar) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.discard_speech(&mut q);
        cvar.notify_all();
    }

    fn discard_speech(&self, q: &mut SharedQueue) {
        q.samples.clear();
        q.started = false;
        q.queue_limit = MAX_BUFFER_SAMPLES;
        q.cadence = None;
        q.producing = false;
        q.draining = false;
        q.prebuffer_target = PREBUFFER_SAMPLES;
        if q.last_sample.abs() > 1e-4 {
            q.fade_start_sample = q.last_sample;
            q.fade_remaining = FADE_SAMPLES;
        }
        self.playing.store(false, Ordering::Relaxed);
    }

    /// Enqueues a short non-streaming sound (such as the soft capture cue) immediately.
    pub fn push_immediate(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let (lock, _) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.cues.extend(samples.iter().copied());
    }

    pub(crate) fn cue_pending(&self) -> bool {
        self.inner.0.try_lock().map_or(true, |q| !q.cues.is_empty())
    }

    /// Waits until all queued audio finishes draining (or `cancel` trips).
    pub fn wait_until_drained(&self, cancel: &Arc<AtomicBool>) {
        let (lock, cvar) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !q.samples.is_empty() && !cancel.load(Ordering::Relaxed) {
            let (guard, _) = cvar
                .wait_timeout(q, Duration::from_millis(25))
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
        }
        if q.samples.is_empty() && !q.producing {
            self.playing.store(false, Ordering::Relaxed);
        }
        let underruns = q.underruns;
        drop(q);
        if !cancel.load(Ordering::Relaxed) {
            tracing::info!(underruns, "Speech playback drained");
        }
    }

    /// Called by the PipeWire real-time playback callback to fill `out` with 24 kHz mono f32.
    pub fn read_into(&self, out: &mut [f32]) {
        let (lock, cvar) = &*self.inner;
        let Ok(mut q) = lock.try_lock() else {
            // Never block the real-time audio callback; output brief silence if contended.
            out.fill(0.0);
            return;
        };
        let speech_gain =
            self.speech_volume_percent.load(Ordering::Relaxed) as f32 / 100.0;
        let mut peak = 0.0f32;

        // Prebuffer gate: wait until prebuffer_target is queued unless utterance finished.
        if !q.draining {
            let threshold = if q.producing { q.prebuffer_target } else { 1 };
            if q.samples.len() >= threshold {
                q.draining = true;
            }
        }

        // Never replay a partial fade after new audio has superseded it.
        if !out.is_empty() && (!q.cues.is_empty() || (q.draining && !q.samples.is_empty())) {
            q.fade_remaining = 0;
        }
        let mut i = 0;
        while i < out.len() {
            let Some(sample) = q.cues.pop_front() else {
                break;
            };
            // Cues bypass speech volume so alerts remain at their authored level.
            out[i] = sample.clamp(-1.0, 1.0);
            q.last_sample = out[i];
            peak = peak.max(out[i].abs());
            i += 1;
        }
        if q.draining {
            while i < out.len() {
                if let Some(s) = q.samples.pop_front() {
                    q.started = true;
                    out[i] = (s * speech_gain).clamp(-1.0, 1.0);
                    q.last_sample = out[i];
                    peak = peak.max(out[i].abs());
                    i += 1;
                } else {
                    // Buffer ran dry!
                    if q.producing {
                        // Mid-utterance underrun: smooth fade-out and rebuffer a generous cushion.
                        q.draining = false;
                        q.underruns = q.underruns.saturating_add(1);
                        // If the first retry also ran dry, wait for the tail or
                        // queue capacity instead of repeating the same pause.
                        q.prebuffer_target = if q.underruns == 1 && q.cadence.is_none() {
                            REBUFFER_SAMPLES
                        } else {
                            q.queue_limit
                        };
                        if q.last_sample.abs() > 1e-4 {
                            q.fade_start_sample = q.last_sample;
                            q.fade_remaining = FADE_SAMPLES;
                        }
                    }
                    break;
                }
            }
        }

        // An exact callback-sized tail never enters the empty pop branch.
        if q.draining && !q.producing && q.samples.is_empty() {
            q.draining = false;
            self.playing.store(false, Ordering::Relaxed);
        }
        // Apply any smooth fade-out tail and fill the remainder with silence.
        while i < out.len() {
            if q.fade_remaining > 0 {
                let ratio = q.fade_remaining as f32 / FADE_SAMPLES as f32;
                out[i] = q.fade_start_sample * ratio;
                q.fade_remaining -= 1;
                q.last_sample = out[i];
                peak = peak.max(out[i].abs());
            } else {
                out[i] = 0.0;
                q.last_sample = 0.0;
            }
            i += 1;
        }

        // One atomic update per callback keeps hot-loop peak tracking allocation- and sync-free.
        if peak > 0.0 {
            self.output_peak_bits
                .fetch_max(peak.to_bits(), Ordering::Relaxed);
        }

        cvar.notify_all();
    }
}

impl AudioSink for PlaybackBuffer {
    fn measure_http_cadence(&self) {
        let mut q = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        q.cadence = Some(Cadence {
            http: Some(HttpCadence::default()),
            ..Default::default()
        });
        q.queue_limit = MAX_STREAM_SAMPLES;
        q.prebuffer_target = q.queue_limit;
    }

    fn measure_cadence(&self, max_samples: usize) {
        let mut q = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        q.cadence = Some(Cadence {
            max_samples,
            ..Default::default()
        });
        q.queue_limit = max_samples.clamp(MAX_BUFFER_SAMPLES, MAX_STREAM_SAMPLES);
        q.prebuffer_target = q.queue_limit;
    }

    fn push_samples(&self, samples: &[f32], cancel: &Arc<AtomicBool>) -> Result<(), VoiceError> {
        if samples.is_empty() {
            return Ok(());
        }
        let my_epoch = self.epoch.load(Ordering::SeqCst);
        let (lock, cvar) = &*self.inner;
        let mut offset = 0;

        while offset < samples.len() {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !q.producing || cancel.load(Ordering::SeqCst) || self.epoch() != my_epoch {
                return Err(VoiceError::Cancelled);
            }
            let room = q.queue_limit.saturating_sub(q.samples.len());
            if room == 0 {
                let (guard, _) = cvar
                    .wait_timeout(q, Duration::from_millis(15))
                    .unwrap_or_else(|e| e.into_inner());
                drop(guard);
                continue;
            }
            let take = room.min(samples.len() - offset);
            q.observe_delivery(std::time::Instant::now(), take);
            q.samples
                .extend(samples[offset..offset + take].iter().copied());
            if !q.draining && q.samples.len() >= q.prebuffer_target {
                q.draining = true;
            }
            offset += take;
        }
        Ok(())
    }

    fn finish_utterance(&self) {
        let (lock, cvar) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.producing = false;
        q.draining = !q.samples.is_empty();
        if !q.draining {
            self.playing.store(false, Ordering::Relaxed);
        }
        cvar.notify_all();
    }
}

#[cfg(test)]
mod cadence_tests {
    use super::*;

    #[cfg(all(target_os = "linux", feature = "pipewire"))]
    #[test]
    #[ignore = "requires scripts/test-playback-linux.sh and a private audio server"]
    fn isolated_speaker_recovery() {
        use std::process::{Command, Stdio};
        assert_eq!(std::env::var("KOVA_PRIVATE_AUDIO").as_deref(), Ok("1"));
        fn until(mut check: impl FnMut() -> bool) {
            let start = std::time::Instant::now();
            while !check() {
                assert!(start.elapsed() < Duration::from_secs(10), "audio transition timed out");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let speaker = || {
            let mut child = Command::new("pw-cli")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn().unwrap();
            use std::io::Write;
            writeln!(child.stdin.as_mut().unwrap(),
                "create-node adapter {{ factory.name=support.null-audio-sink node.name=kova-test-output media.class=Audio/Sink audio.position=[ FL FR ] }}").unwrap();
            child
        };
        let mut first = speaker();
        let buffer = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let _stream = PipeWirePlayback::spawn_managed(
            buffer.clone(), Some("kova-test-output".into()), cancel.clone(),
        ).unwrap();
        until(|| buffer.reserve_output().is_some());
        let old = buffer.reserve_output().unwrap();
        buffer.push_immediate(&[0.25; 2400]);
        until(|| buffer.take_output_peak() == 0.25);
        first.kill().unwrap();
        first.wait().unwrap();
        until(|| !old.valid() && cancel.load(Ordering::SeqCst));
        assert!(buffer.reserve_output().is_none());
        buffer.take_output_peak();
        buffer.push_immediate(&[0.75; 2400]);
        let mut second = speaker();
        until(|| buffer.reserve_output().is_some());
        assert!(!old.valid());
        buffer.push_immediate(&[0.5; 2400]);
        until(|| {
            let peak = buffer.take_output_peak();
            assert!(peak <= 0.5, "replayed an offline cue");
            peak == 0.5
        });
        second.kill().unwrap();
        second.wait().unwrap();
    }

    #[test]
    fn pipewire_respects_quantum_and_capacity() {
        assert_eq!(output_frames(Some(128), 8192), 128);
        assert_eq!(output_frames(Some(4096), 8192), 4096);
        assert_eq!(output_frames(Some(u64::MAX), 2048), 2048);
        assert_eq!(output_frames(Some(0), 8192), 512);
        assert_eq!(output_frames(Some(0), 32), 32);
        assert_eq!(output_frames(Some(1024), 0), 0);
        assert_eq!(output_frames(None, 8192), 1024);
        assert_eq!(output_frames(None, 256), 256);
        assert_eq!(output_frames(None, 0), 0);
    }

    #[test]
    fn pipewire_requested_requires_a_known_compatible_runtime() {
        assert!(!supports_requested("0.3.48"));
        assert!(!supports_requested("0.3.48-1ubuntu3"));
        assert!(!supports_requested("unknown"));
        assert!(!supports_requested("0.3"));
        assert!(supports_requested("0.3.49"));
        assert!(supports_requested("0.3.80"));
        assert!(supports_requested("1.0.0"));
    }

    #[test]
    fn short_final_chunk_after_underrun_replaces_partial_fade() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        pb.begin_utterance();
        pb.push_samples(&[0.5; PREBUFFER_SAMPLES], &cancel).unwrap();
        pb.read_into(&mut [0.0; PREBUFFER_SAMPLES + 1]);
        assert_eq!(pb.inner.0.lock().unwrap().underruns, 1);
        pb.push_samples(&[0.25; 2], &cancel).unwrap();
        pb.finish_utterance();
        let mut out = [0.0; 2];
        pb.read_into(&mut out);
        assert_eq!(out, [0.25; 2]);
        assert!(!pb.is_playing());
        pb.read_into(&mut out);
        assert_eq!(out, [0.0; 2]);
    }

    #[test]
    fn http_fragments_and_slow_bursts_wait_for_eof_without_altering_pcm() {
        let pb = PlaybackBuffer::new();
        pb.begin_utterance();
        pb.measure_http_cadence();
        let t = std::time::Instant::now();
        // 2.72 s of PCM arriving in eight bursts, each split across many reads.
        let pcm: Vec<_> = (0..65_280).map(|i| i as f32 / 65_280.0).collect();
        for (i, burst) in pcm.chunks(8160).enumerate() {
            let mut q = pb.inner.0.lock().unwrap();
            for part in burst.chunks(503) {
                q.observe_delivery(t + Duration::from_millis(i as u64 * 5500), part.len());
                q.samples.extend(part);
                assert!(q.samples.len() < q.prebuffer_target);
            }
        }
        let mut out = vec![0.0; pcm.len()];
        pb.read_into(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        pb.finish_utterance();
        pb.read_into(&mut out);
        assert_eq!(out, pcm);
    }

    #[test]
    fn http_realtime_starts_early_and_rechecks_after_a_stall() {
        let t = std::time::Instant::now();
        let mut cadence = HttpCadence::default();
        let mut ready = false;
        for i in 0..10 {
            ready = cadence.ready(t + Duration::from_millis(i * 40), 960, (i as usize + 1) * 960);
        }
        assert!(ready);
        for i in 0..6 {
            assert!(!cadence.ready(t + Duration::from_millis(1400 + i * 500), 2400, 30000));
        }
        for i in 1..=4 {
            ready = cadence.ready(t + Duration::from_millis(3900 + i * 80), 2400, 30000);
        }
        assert!(ready);
    }

    #[test]
    fn stop_phrases_require_rendered_speech_but_wake_can_interrupt_loading() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let queued = pb.epoch();
        pb.begin_utterance();
        assert!(pb.is_playing());
        assert_eq!(pb.stop_window(), None);
        pb.interrupt(&cancel);
        assert!(!pb.begin_if_current(queued, &cancel));
        assert!(cancel.load(Ordering::SeqCst));
        assert!(pb.begin_if_current(pb.epoch(), &cancel));
        pb.push_immediate(&[0.25; 8]);
        pb.push_samples(&[0.5; 16], &cancel).unwrap();
        let mut out = [0.0; 8];
        pb.read_into(&mut out);
        assert_eq!(out, [0.25; 8]);
        pb.read_into(&mut out);
        assert_eq!(out, [0.0; 8]);
        assert_eq!(pb.stop_window(), None);
        pb.finish_utterance();
        assert_eq!(pb.stop_window(), None);
        pb.read_into(&mut out);
        assert_eq!(out, [0.5; 8]);
        let first = pb.stop_window().unwrap();
        pb.read_into(&mut out);
        assert_eq!(pb.stop_window(), None);
        pb.begin_utterance();
        pb.push_samples(&[0.5; 16], &cancel).unwrap();
        pb.finish_utterance();
        pb.read_into(&mut out);
        let second = pb.stop_window().unwrap();
        assert_ne!(second, first);
        let spoken = AtomicBool::new(false);
        assert!(!pb.spoken_stop(first, &cancel, &spoken));
        assert!(!cancel.load(Ordering::SeqCst));
        assert!(pb.spoken_stop(second, &cancel, &spoken));
        assert!(cancel.load(Ordering::SeqCst) && spoken.load(Ordering::SeqCst));
        assert_eq!(pb.stop_window(), None);
    }

    #[test]
    fn failed_synthesis_discards_partial_audio_and_preserves_next_job() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let epoch = pb.epoch();
        pb.begin_utterance();
        pb.push_samples(&[0.5; 128], &cancel).unwrap();
        pb.synthesis_failed();
        assert!(!pb.is_playing());
        assert!(pb.begin_if_current(epoch, &cancel));
        pb.push_samples(&[0.25; 8], &cancel).unwrap();
        pb.finish_utterance();
        let mut out = [0.0; 8];
        pb.read_into(&mut out);
        assert_eq!(out, [0.25; 8]);
    }

    #[test]
    fn slowdown_after_start_rebuilds_lead_then_releases_when_rate_recovers() {
        let mut q = SharedQueue {
            cadence: Some(Cadence {
                max_samples: MAX_BUFFER_SAMPLES,
                ..Default::default()
            }),
            ..Default::default()
        };
        let t = std::time::Instant::now();
        let chunk = 8192;
        for ms in [0, 100] {
            q.observe_delivery(t + Duration::from_millis(ms), chunk);
            q.samples.extend([0.5; 8192]);
        }
        assert_eq!(q.prebuffer_target, PREBUFFER_SAMPLES);
        q.draining = true;
        q.observe_delivery(t + Duration::from_millis(700), chunk);
        q.samples.clear();
        q.draining = false;
        q.underruns = 1;
        for ms in [1300, 1900, 2500, 3100] {
            q.observe_delivery(t + Duration::from_millis(ms), chunk);
            q.samples.extend([0.5; 8192]);
            assert!(q.samples.len() < q.prebuffer_target);
        }
        assert!(q.samples.len() > REBUFFER_SAMPLES);
        for ms in (3200..=4500).step_by(100) {
            q.observe_delivery(t + Duration::from_millis(ms), chunk);
            q.samples.extend([0.5; 8192]);
        }
        assert_eq!(q.prebuffer_target, REBUFFER_SAMPLES);
    }

    #[test]
    fn repeated_underruns_hold_the_tail_until_finished() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        pb.begin_utterance();
        for _ in 0..2 {
            pb.push_samples(&vec![0.5; REBUFFER_SAMPLES], &cancel)
                .unwrap();
            pb.read_into(&mut vec![0.0; REBUFFER_SAMPLES + FADE_SAMPLES]);
        }
        assert_eq!(pb.inner.0.lock().unwrap().underruns, 2);
        pb.push_samples(&vec![0.5; REBUFFER_SAMPLES], &cancel)
            .unwrap();
        let mut out = [1.0; 8];
        pb.read_into(&mut out);
        assert_eq!(out, [0.0; 8]);
        pb.finish_utterance();
        pb.read_into(&mut out);
        assert_eq!(out, [0.5; 8]);
        pb.clear_immediately();
        pb.begin_utterance();
        assert_eq!(pb.inner.0.lock().unwrap().underruns, 0);
    }

    #[test]
    fn streaming_requires_headroom_and_can_recover_from_a_slow_start() {
        let t = std::time::Instant::now();
        let mut cadence = Cadence {
            max_samples: MAX_BUFFER_SAMPLES,
            ..Default::default()
        };
        assert!(!cadence.ready(t, 8192, 8192));
        assert!(!cadence.ready(t + Duration::from_millis(400), 8192, 16384));
        assert!(cadence.ready(t + Duration::from_millis(575), 8192, 24576));
    }

    #[test]
    fn slower_streams_build_enough_lead_to_finish_without_gaps() {
        let t = std::time::Instant::now();
        for hops in [20, 60, 300] {
            let mut starts = vec![];
            for ms in [310, 350, 520, 1000, 1800] {
                let mut cadence = Cadence {
                    max_samples: hops * 8192,
                    ..Default::default()
                };
                let start = (1..=hops)
                    .find(|&i| {
                        cadence.ready(t + Duration::from_millis(ms * i as u64), 8192, i * 8192)
                    })
                    .unwrap_or(hops);
                for i in start..hops {
                    assert!(i * 8192 >= (i + 1 - start) * ms as usize * 24);
                }
                starts.push(start);
            }
            assert!(starts.is_sorted());
            assert!(starts[2] < hops);
        }
    }

    #[test]
    fn long_slow_speech_can_wait_past_thirty_seconds() {
        let pb = PlaybackBuffer::new();
        pb.begin_utterance();
        pb.measure_cadence(MAX_STREAM_SAMPLES);
        pb.push_samples(
            &vec![0.5; MAX_BUFFER_SAMPLES],
            &Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let mut out = [1.0; 8];
        pb.read_into(&mut out);
        assert_eq!(out, [0.0; 8]);
        pb.finish_utterance();
        pb.read_into(&mut out);
        assert_eq!(out, [0.5; 8]);
    }

    #[test]
    fn long_buffered_speech_releases_backpressure_at_capacity() {
        let pb = PlaybackBuffer::new();
        pb.begin_utterance();
        pb.measure_cadence(MAX_BUFFER_SAMPLES);
        pb.push_samples(
            &vec![0.5; MAX_BUFFER_SAMPLES],
            &Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let mut out = [0.0; 256];
        pb.read_into(&mut out);
        assert_eq!(out, [0.5; 256]);
    }

    #[test]
    fn short_preview_waits_for_tail_and_cancel_resets_gate() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut out = [0.0; 8];
        pb.begin_utterance();
        pb.measure_cadence(MAX_BUFFER_SAMPLES);
        pb.push_samples(&[0.5; 8192], &cancel).unwrap();
        pb.read_into(&mut out);
        assert_eq!(out, [0.0; 8]);
        pb.finish_utterance();
        pb.read_into(&mut out);
        assert_eq!(out, [0.5; 8]);
        pb.clear_immediately();
        pb.begin_utterance();
        pb.push_samples(&[0.25; 8192], &cancel).unwrap();
        pb.read_into(&mut out);
        assert_eq!(out, [0.25; 8]);
    }

    #[test]
    fn speech_volume_defaults_to_unity_and_scales_only_speech() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        pb.begin_utterance();
        pb.push_samples(&[0.5; 8], &cancel).unwrap();
        pb.finish_utterance();
        pb.push_immediate(&[0.25; 4]);
        let mut out = [0.0; 12];
        pb.read_into(&mut out);
        assert_eq!(out[..4], [0.25; 4]);
        assert_eq!(out[4..], [0.5; 8]);
        assert_eq!(pb.take_output_peak(), 0.5);
        assert_eq!(pb.take_output_peak(), 0.0);

        pb.set_speech_volume(150);
        pb.begin_utterance();
        pb.push_samples(&[0.5; 4], &cancel).unwrap();
        pb.finish_utterance();
        pb.push_immediate(&[0.25; 4]);
        let mut out = [0.0; 8];
        pb.read_into(&mut out);
        assert_eq!(out[..4], [0.25; 4]);
        assert_eq!(out[4..], [0.75; 4]);
        assert_eq!(pb.take_output_peak(), 0.75);
    }

    #[test]
    fn speech_volume_clamps_percent_and_rendered_samples() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        pb.set_speech_volume(u8::MAX);
        pb.begin_utterance();
        pb.push_samples(&[0.5, -0.5, 0.9, -0.9], &cancel).unwrap();
        pb.finish_utterance();
        let mut out = [0.0; 4];
        pb.read_into(&mut out);
        assert_eq!(out, [0.75, -0.75, 1.0, -1.0]);
        assert_eq!(pb.take_output_peak(), 1.0);

        pb.set_speech_volume(0);
        pb.begin_utterance();
        pb.push_samples(&[0.5; 4], &cancel).unwrap();
        pb.finish_utterance();
        pb.push_immediate(&[0.75, -0.25, 0.0, 0.0]);
        let mut out = [1.0; 8];
        pb.read_into(&mut out);
        assert_eq!(out[..4], [0.75, -0.25, 0.0, 0.0]);
        assert_eq!(out[4..], [0.0; 4]);
        assert_eq!(pb.take_output_peak(), 0.75);

        let mut silence = [1.0; 8];
        pb.read_into(&mut silence);
        assert_eq!(silence, [0.0; 8]);
        assert_eq!(pb.take_output_peak(), 0.0);
    }

    #[test]
    fn volume_scaled_fade_is_measured_without_double_application() {
        let pb = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        pb.set_speech_volume(150);
        pb.begin_utterance();
        pb.push_samples(&[0.5; 16], &cancel).unwrap();
        pb.finish_utterance();
        let mut first = [0.0; 1];
        pb.read_into(&mut first);
        assert_eq!(first, [0.75]);
        assert_eq!(pb.take_output_peak(), 0.75);

        pb.clear_immediately();
        let mut fade = [0.0; FADE_SAMPLES];
        pb.read_into(&mut fade);
        assert_eq!(fade[0], 0.75);
        assert_eq!(fade[FADE_SAMPLES - 1], 0.75 / FADE_SAMPLES as f32);
        assert_eq!(pb.take_output_peak(), 0.75);
        assert!(!pb.is_playing());
    }
}

/// PipeWire 24 kHz mono playback thread.
#[cfg(all(unix, feature = "pipewire"))]
pub struct PipeWirePlayback {
    stop: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(all(unix, feature = "pipewire"))]
impl PipeWirePlayback {
    pub fn spawn(
        buffer: PlaybackBuffer,
        output_device: Option<String>,
    ) -> Result<Self, VoiceError> {
        Self::start(buffer, output_device, Arc::new(AtomicBool::new(false)), false)
    }

    pub(crate) fn spawn_managed(
        buffer: PlaybackBuffer,
        output_device: Option<String>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, VoiceError> {
        Self::start(buffer, output_device, cancel, true)
    }

    fn start(
        buffer: PlaybackBuffer,
        output_device: Option<String>,
        cancel: Arc<AtomicBool>,
        retry_startup: bool,
    ) -> Result<Self, VoiceError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let generation = Arc::new(AtomicU64::new(1));
        let flag = generation.clone();
        let shared = buffer.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        let handle = std::thread::Builder::new()
            .name("kova-pw-play".into())
            .spawn(move || {
                let mut ready = Some(ready_tx);
                while !stop_thread.load(Ordering::SeqCst) {
                    buffer.reset_endpoint();
                    let Err(err) = run_pw_playback(
                        &buffer,
                        output_device.clone(),
                        &stop_thread,
                        &mut ready,
                        &flag,
                    ) else {
                        break;
                    };
                    if let Some(tx) = ready.take() {
                        if !retry_startup {
                            let _ = tx.send(Err(err));
                            break;
                        }
                        // The actor can own a retrying worker without granting
                        // any speech tickets. Standalone previews fail above.
                        tracing::warn!(error = %err, "PipeWire output unavailable, retrying");
                        if tx.send(Ok(())).is_err() {
                            break;
                        }
                    }
                    recovery::disconnect(&flag, || {
                        tracing::warn!(error = %err, "PipeWire playback lost, retrying");
                        buffer.interrupt(&cancel);
                    });
                    std::thread::park_timeout(recovery::RETRY_INTERVAL);
                }
            })
            .map_err(|e| VoiceError::Audio(e.to_string()))?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                shared.bind_output(generation.clone());
                Ok(Self {
                    stop,
                    generation,
                    handle: Some(handle),
                })
            }
            Ok(Err(e)) => Err(VoiceError::Audio(e)),
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                Err(VoiceError::Audio(
                    "timed out starting PipeWire playback".into(),
                ))
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            h.thread().unpark();
            let _ = h.join();
        }
        self.generation.fetch_or(1, Ordering::SeqCst);
    }
}

#[cfg(all(unix, feature = "pipewire"))]
impl Drop for PipeWirePlayback {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(all(unix, feature = "pipewire"))]
fn run_pw_playback(
    buffer: &PlaybackBuffer,
    output_device: Option<String>,
    stop: &AtomicBool,
    ready: &mut Option<std::sync::mpsc::SyncSender<Result<(), String>>>,
    generation: &AtomicU64,
) -> Result<(), String> {
    use pipewire as pw;
    use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
    use pw::spa::pod::Pod;

    pw::init();
    #[cfg(feature = "pipewire-requested")]
    let can_request = runtime_supports_requested();
    let mainloop = pw::main_loop::MainLoopBox::new(None).map_err(|e| e.to_string())?;
    let context =
        pw::context::ContextBox::new(mainloop.loop_(), None).map_err(|e| e.to_string())?;
    let core = context.connect(None).map_err(|e| e.to_string())?;

    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Assistant",
        *pw::keys::NODE_NAME => "kova-playback",
        *pw::keys::NODE_LATENCY => "512/24000",
    };
    if let Some(dev) = output_device.filter(|d| !d.trim().is_empty()) {
        props.insert("target.object", dev);
    }

    let stream =
        pw::stream::StreamBox::new(&core, "Kova Voice Output", props).map_err(|e| e.to_string())?;

    let buf_cb = buffer.clone();
    let status = Arc::new(recovery::StreamStatus::default());
    let state = status.clone();
    let render = status.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(move |_, _, _, new| {
            if matches!(
                new,
                pw::stream::StreamState::Error(_) | pw::stream::StreamState::Unconnected
            ) {
                state.failed.store(true, Ordering::Relaxed);
            }
        })
        .process(move |stream, _| {
            let Some(mut pw_buf) = stream.dequeue_buffer() else {
                return;
            };
            #[cfg(feature = "pipewire-requested")]
            let requested = can_request.then(|| pw_buf.requested());
            #[cfg(not(feature = "pipewire-requested"))]
            let requested = None;
            let datas = pw_buf.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let Some(raw) = data.data() else {
                return;
            };
            let n_samples = output_frames(requested, raw.len() / 4);
            if n_samples != 0 {
                let floats = bytemuck_cast_f32_mut(&mut raw[..n_samples * 4]);
                render.render(floats, 1, 0.0, |out| buf_cb.read_into(out));
            }

            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = 4;
            *chunk.size_mut() = (n_samples * 4) as u32;
        })
        .register()
        .map_err(|e| e.to_string())?;

    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(PLAYBACK_SAMPLE_RATE);
    info.set_channels(1);

    let obj = pw::spa::pod::Object {
        type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: pw::spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let pod_bytes: Vec<u8> = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(obj),
    )
    .map_err(|e| format!("failed to serialize PipeWire audio format: {e:?}"))?
    .0
    .into_inner();
    let pod = Pod::from_bytes(&pod_bytes).ok_or("invalid PipeWire format pod")?;

    stream
        .connect(
            pw::spa::utils::Direction::Output,
            None,
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::DONT_RECONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut [pod],
        )
        .map_err(|e| e.to_string())?;

    let loop_ref = mainloop.loop_();
    let mut check = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) {
        loop_ref.iterate(Duration::from_millis(50));
        if ready.is_some() || check.elapsed() >= recovery::CHECK_INTERVAL {
            if !status.healthy(Some(generation), true) {
                return Err("PipeWire output failed or stalled".into());
            }
            if generation.load(Ordering::SeqCst).is_multiple_of(2) {
                if let Some(tx) = ready.take() {
                    if tx.send(Ok(())).is_err() {
                        return Ok(());
                    }
                }
            }
            check = std::time::Instant::now();
        }
    }

    drop(_listener);
    drop(stream);
    Ok(())
}

#[cfg(all(unix, feature = "pipewire-requested"))]
fn runtime_supports_requested() -> bool {
    // SAFETY: PipeWire returns a static NUL-terminated library version string.
    // Query the linked client library, which owns pw_buffer, not the server.
    let version = unsafe { pipewire::sys::pw_get_library_version() };
    if version.is_null() {
        return false;
    }
    // SAFETY: the non-null pointer above remains valid for the process lifetime.
    unsafe { std::ffi::CStr::from_ptr(version) }
        .to_str()
        .is_ok_and(supports_requested)
}

#[cfg(any(all(unix, feature = "pipewire-requested"), test))]
fn supports_requested(version: &str) -> bool {
    let mut parts = version.split('.').map(str::parse::<u32>);
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)))
            if (major, minor, patch) >= (0, 3, 49)
    )
}

#[cfg(any(all(unix, feature = "pipewire"), test))]
fn output_frames(requested: Option<u64>, capacity: usize) -> usize {
    match requested {
        // Pre-0.3.49 buffers expose capacity only. Retain the original limit
        // so a large allocation does not drain seconds of queued speech.
        None => capacity.min(1024),
        Some(0) => capacity.min(512),
        Some(frames) => frames.min(capacity as u64) as usize,
    }
}

#[cfg(all(unix, feature = "pipewire"))]
fn bytemuck_cast_f32_mut(bytes: &mut [u8]) -> &mut [f32] {
    let ptr = bytes.as_mut_ptr() as *mut f32;
    let len = bytes.len() / 4;
    // PipeWire buffer memory is page-aligned; length is multiple of 4.
    unsafe { std::slice::from_raw_parts_mut(ptr, len) }
}
