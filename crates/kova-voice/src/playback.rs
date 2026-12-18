use std::collections::VecDeque;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

use crate::cue::PLAYBACK_SAMPLE_RATE;
use crate::error::VoiceError;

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

/// Audio sink receiving 24 kHz mono f32 PCM chunks from a TTS engine.
pub trait AudioSink: Send + Sync {
    /// For producers that emit fixed-size chunks, measure their cadence before playback.
    /// Offline renderers can consume samples immediately.
    fn measure_cadence(&self, _max_samples: usize) {}
    /// Push PCM samples; blocks with backpressure if the buffer is full, or returns
    /// `VoiceError::Cancelled` if cancelled.
    fn push_samples(&self, samples: &[f32], cancel: &Arc<AtomicBool>) -> Result<(), VoiceError>;
    /// Marks the end of the current utterance so any remaining samples (< prebuffer) drain cleanly.
    fn finish_utterance(&self);
}

#[derive(Debug)]
struct SharedQueue {
    samples: VecDeque<f32>,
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
    times: Option<(std::time::Instant, std::time::Instant)>,
    first_count: usize,
    produced: usize,
    max_samples: usize,
    recent_cost: f64,
}

impl Cadence {
    fn ready(&mut self, now: std::time::Instant, count: usize) -> bool {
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
        self.produced as f64 >= needed
    }
}

/// Shared playback buffer + control handle used by TTS, cues, and barge-in cancellation.
#[derive(Clone)]
pub struct PlaybackBuffer {
    inner: Arc<(Mutex<SharedQueue>, Condvar)>,
    playing: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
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
            playing: Arc::new(AtomicBool::new(false)),
            epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    /// Marks the start of a new streaming utterance (enables prebuffering).
    pub fn begin_utterance(&self) {
        let (lock, _) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.producing = true;
        q.underruns = 0;
        q.cadence = None;
        q.queue_limit = MAX_BUFFER_SAMPLES;
        q.prebuffer_target = PREBUFFER_SAMPLES;
        if q.samples.len() < q.prebuffer_target {
            q.draining = false;
        }
        self.playing.store(true, Ordering::Relaxed);
    }

    /// Immediately cancels and clears queued audio with a 64-sample smooth fade-out.
    pub fn clear_immediately(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let (lock, cvar) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.samples.clear();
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
        cvar.notify_all();
    }

    /// Enqueues a short non-streaming sound (such as the soft capture cue) immediately.
    pub fn push_immediate(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let (lock, _) = &*self.inner;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.samples.extend(samples.iter().copied());
        q.draining = true;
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

        // Prebuffer gate: wait until prebuffer_target is queued unless utterance finished.
        if !q.draining {
            let threshold = if q.producing { q.prebuffer_target } else { 1 };
            if q.samples.len() >= threshold {
                q.draining = true;
            }
        }

        let mut i = 0;
        if q.draining {
            while i < out.len() {
                if let Some(s) = q.samples.pop_front() {
                    out[i] = s.clamp(-1.0, 1.0);
                    q.last_sample = out[i];
                    i += 1;
                } else {
                    // Buffer ran dry!
                    if q.producing {
                        // Mid-utterance underrun: smooth fade-out and rebuffer a generous cushion.
                        q.draining = false;
                        q.underruns = q.underruns.saturating_add(1);
                        // If the first retry also ran dry, wait for the tail or
                        // queue capacity instead of repeating the same pause.
                        q.prebuffer_target = if q.underruns == 1 {
                            REBUFFER_SAMPLES
                        } else {
                            q.queue_limit
                        };
                        if q.last_sample.abs() > 1e-4 {
                            q.fade_start_sample = q.last_sample;
                            q.fade_remaining = FADE_SAMPLES;
                        }
                    } else {
                        q.draining = false;
                        self.playing.store(false, Ordering::Relaxed);
                    }
                    break;
                }
            }
        }

        // Apply any smooth fade-out tail and fill the remainder with silence.
        while i < out.len() {
            if q.fade_remaining > 0 {
                let ratio = q.fade_remaining as f32 / FADE_SAMPLES as f32;
                out[i] = q.fade_start_sample * ratio;
                q.fade_remaining -= 1;
                q.last_sample = out[i];
            } else {
                out[i] = 0.0;
                q.last_sample = 0.0;
            }
            i += 1;
        }

        cvar.notify_all();
    }
}

impl AudioSink for PlaybackBuffer {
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
            if cancel.load(Ordering::Relaxed) || self.epoch.load(Ordering::SeqCst) != my_epoch {
                return Err(VoiceError::Cancelled);
            }
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            let room = q.queue_limit.saturating_sub(q.samples.len());
            if room == 0 {
                let (guard, _) = cvar
                    .wait_timeout(q, Duration::from_millis(15))
                    .unwrap_or_else(|e| e.into_inner());
                drop(guard);
                continue;
            }
            let take = room.min(samples.len() - offset);
            if q.cadence
                .as_mut()
                .is_some_and(|c| c.ready(std::time::Instant::now(), take))
            {
                q.prebuffer_target = PREBUFFER_SAMPLES;
                q.cadence = None;
            }
            q.samples
                .extend(samples[offset..offset + take].iter().copied());
            if !q.draining && q.samples.len() >= q.prebuffer_target {
                q.cadence = None;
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
        if !q.samples.is_empty() {
            q.draining = true;
        }
        cvar.notify_all();
    }
}

#[cfg(test)]
mod cadence_tests {
    use super::*;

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
        assert!(!cadence.ready(t, 8192));
        assert!(!cadence.ready(t + Duration::from_millis(400), 8192));
        assert!(cadence.ready(t + Duration::from_millis(575), 8192));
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
                    .find(|&i| cadence.ready(t + Duration::from_millis(ms * i as u64), 8192))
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
}

/// PipeWire 24 kHz mono playback thread.
#[cfg(all(unix, feature = "pipewire"))]
pub struct PipeWirePlayback {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(all(unix, feature = "pipewire"))]
impl PipeWirePlayback {
    pub fn spawn(
        buffer: PlaybackBuffer,
        output_device: Option<String>,
    ) -> Result<Self, VoiceError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        let handle = std::thread::Builder::new()
            .name("kova-pw-play".into())
            .spawn(move || {
                if let Err(err) = run_pw_playback(buffer, output_device, stop_thread, &ready_tx) {
                    tracing::error!(error = %err, "PipeWire playback thread failed");
                    let _ = ready_tx.send(Err(err));
                }
            })
            .map_err(|e| VoiceError::Audio(e.to_string()))?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                stop,
                handle: Some(handle),
            }),
            Ok(Err(e)) => Err(VoiceError::Audio(e)),
            Err(_) => Err(VoiceError::Audio(
                "timed out starting PipeWire playback".into(),
            )),
        }
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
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
    buffer: PlaybackBuffer,
    output_device: Option<String>,
    stop: Arc<AtomicBool>,
    ready_tx: &std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    use pipewire as pw;
    use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
    use pw::spa::pod::Pod;

    pw::init();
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
    let _listener = stream
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut pw_buf) = stream.dequeue_buffer() else {
                return;
            };
            let datas = pw_buf.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let Some(raw) = data.data() else {
                return;
            };
            let n_samples = (raw.len() / 4).min(1024);
            let floats = bytemuck_cast_f32_mut(&mut raw[..n_samples * 4]);
            buf_cb.read_into(floats);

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
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut [pod],
        )
        .map_err(|e| e.to_string())?;

    let _ = ready_tx.send(Ok(()));

    let loop_ref = mainloop.loop_();
    while !stop.load(Ordering::Relaxed) {
        loop_ref.iterate(Duration::from_millis(50));
    }

    drop(_listener);
    drop(stream);
    Ok(())
}

#[cfg(all(unix, feature = "pipewire"))]
fn bytemuck_cast_f32_mut(bytes: &mut [u8]) -> &mut [f32] {
    let ptr = bytes.as_mut_ptr() as *mut f32;
    let len = bytes.len() / 4;
    // PipeWire buffer memory is page-aligned; length is multiple of 4.
    unsafe { std::slice::from_raw_parts_mut(ptr, len) }
}
