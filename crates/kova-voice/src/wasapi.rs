//! WASAPI shared-mode streams use the endpoint's native format. Keep the
//! non-Send CPAL stream on its owner thread and join it when muting.
use cpal::{
    Device, SampleFormat, Stream,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::Sender;

use crate::{CAPTURE_SAMPLE_RATE, PLAYBACK_SAMPLE_RATE, PlaybackBuffer, VoiceError};

pub fn list_audio_devices() -> (Vec<String>, Vec<String>) {
    let host = cpal::default_host();
    let names = |devices: Vec<Device>| devices.into_iter().filter_map(|d| d.name().ok()).collect();
    (
        names(host.input_devices().into_iter().flatten().collect()),
        names(host.output_devices().into_iter().flatten().collect()),
    )
}

fn endpoint(name: Option<String>, input: bool) -> Result<(Device, cpal::StreamConfig), String> {
    let host = cpal::default_host();
    let device = match name {
        Some(name) => {
            if input {
                host.input_devices()
                    .map_err(|e| e.to_string())?
                    .find(|d| d.name().ok().as_ref() == Some(&name))
            } else {
                host.output_devices()
                    .map_err(|e| e.to_string())?
                    .find(|d| d.name().ok().as_ref() == Some(&name))
            }
        }
        None if input => host.default_input_device(),
        None => host.default_output_device(),
    }
    .ok_or("no matching Windows audio device")?;
    let format = if input {
        device.default_input_config()
    } else {
        device.default_output_config()
    }
    .map_err(|e| e.to_string())?;
    if format.sample_format() != SampleFormat::F32 {
        return Err(format!(
            "unsupported WASAPI mix format: {:?}",
            format.sample_format()
        ));
    }
    Ok((device, format.config()))
}

pub struct Session {
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Session {
    fn start<T>(
        open: impl FnOnce() -> Result<T, String> + Send + 'static,
        run: impl FnOnce(T, mpsc::Receiver<()>) + Send + 'static,
    ) -> Result<Self, VoiceError> {
        let (stop, stopped) = mpsc::channel();
        let (ready, result) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("kova-wasapi".into())
            .spawn(move || match open() {
                Ok(stream) => {
                    if ready.send(Ok(())).is_ok() {
                        run(stream, stopped);
                    }
                }
                Err(e) => {
                    let _ = ready.send(Err(VoiceError::Audio(e)));
                }
            })
            .map_err(|e| VoiceError::Audio(e.to_string()))?;
        result
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| VoiceError::Audio(e.to_string()))??;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    pub fn shutdown(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub type Capture = Session;

impl Capture {
    pub fn spawn(name: Option<String>, tx: Sender<Vec<f32>>) -> Result<Self, VoiceError> {
        Self::record(name, tx, true)
    }

    pub fn spawn_sink_monitor(
        name: Option<String>,
        tx: Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        // CPAL enables AUDCLNT_STREAMFLAGS_LOOPBACK for input on a render device.
        Self::record(name, tx, false)
    }

    fn record(name: Option<String>, tx: Sender<Vec<f32>>, mic: bool) -> Result<Self, VoiceError> {
        Self::start(
            move || {
                let (device, config) = endpoint(name, mic)?;
                let channels = config.channels as usize;
                let rate = config.sample_rate.0;
                let stream = device
                    .build_input_stream(
                        &config,
                        move |data: &[f32], _| {
                            let mono: Vec<_> = data
                                .chunks_exact(channels)
                                .map(|frame| frame.iter().sum::<f32>() / channels as f32)
                                .collect();
                            let _ = tx.try_send(crate::resample_linear(
                                &mono,
                                rate,
                                CAPTURE_SAMPLE_RATE,
                            ));
                        },
                        |err| tracing::warn!("WASAPI capture: {err}"),
                        None,
                    )
                    .map_err(|e| e.to_string())?;
                stream.play().map_err(|e| e.to_string())?;
                Ok(stream)
            },
            |_stream, stopped| {
                // Capture has no reopen path, including after mute.
                let _ = stopped.recv();
            },
        )
    }
}

// WASAPI may stop signalling buffers without reporting an error on RDP disconnect.
// Each stream gets fresh flags so late callbacks cannot invalidate its replacement.
#[derive(Default)]
struct OutputStatus {
    rendered: AtomicBool,
    failed: AtomicBool,
}

const CHECK_INTERVAL: Duration = Duration::from_millis(250);
const STALL_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_INTERVAL: Duration = Duration::from_secs(1);

fn supervise_output<T>(
    mut current: (T, Arc<OutputStatus>),
    mut stopping: impl FnMut(Duration) -> bool,
    mut reopen: impl FnMut() -> Result<(T, Arc<OutputStatus>), String>,
    generation: &AtomicU64,
    interrupt: impl Fn(),
) {
    loop {
        let (stream, status) = current;
        let mut last_render = Instant::now();
        loop {
            if stopping(CHECK_INTERVAL) {
                return;
            }
            if status.failed.load(Ordering::Relaxed) {
                break;
            }
            if status.rendered.swap(false, Ordering::Relaxed) {
                last_render = Instant::now();
            } else if last_render.elapsed() >= STALL_TIMEOUT {
                tracing::warn!("WASAPI output stopped requesting audio");
                break;
            }
        }

        // Don't replay a private reply on a different default endpoint.
        generation.fetch_add(1, Ordering::SeqCst);
        interrupt();
        drop(stream);
        loop {
            if stopping(RETRY_INTERVAL) {
                return;
            }
            match reopen() {
                Ok(next) => {
                    current = next;
                    generation.fetch_add(1, Ordering::SeqCst);
                    break;
                }
                Err(e) => tracing::debug!("WASAPI output still unavailable: {e}"),
            }
        }
    }
}

pub struct Playback {
    session: Session,
    generation: Arc<AtomicU64>,
}

// Even generations are live. A job queued before a disconnect must stay
// invalid even if the default endpoint has already been replaced.
pub struct OutputTicket(Arc<AtomicU64>, u64);

impl OutputTicket {
    pub fn valid(&self) -> bool {
        self.1.is_multiple_of(2) && self.0.load(Ordering::SeqCst) == self.1
    }
}

fn interrupt_output(buffer: &PlaybackBuffer, cancel: &AtomicBool) {
    cancel.store(true, Ordering::SeqCst);
    buffer.clear_immediately();
}

impl Playback {
    pub fn spawn(
        buffer: PlaybackBuffer,
        name: Option<String>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, VoiceError> {
        let generation = Arc::new(AtomicU64::new(0));
        let flag = generation.clone();
        let first_buffer = buffer.clone();
        let first_name = name.clone();
        let session = Session::start(
            move || Self::open(first_buffer, first_name),
            move |first, stopped| {
                supervise_output(
                    first,
                    |delay| {
                        !matches!(
                            stopped.recv_timeout(delay),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        )
                    },
                    || {
                        // Drop cues and any final samples queued during cancellation.
                        buffer.clear_immediately();
                        Self::open(buffer.clone(), name.clone())
                    },
                    &flag,
                    || interrupt_output(&buffer, &cancel),
                )
            },
        )?;
        Ok(Self {
            session,
            generation,
        })
    }

    pub fn ticket(&self) -> OutputTicket {
        OutputTicket(
            self.generation.clone(),
            self.generation.load(Ordering::SeqCst),
        )
    }

    fn open(
        buffer: PlaybackBuffer,
        name: Option<String>,
    ) -> Result<(Stream, Arc<OutputStatus>), String> {
        let status = Arc::new(OutputStatus::default());
        let render = status.clone();
        let error = status.clone();
        let (device, config) = endpoint(name, false)?;
        let channels = config.channels as usize;
        let rate = config.sample_rate.0 as usize;
        let mut samples = Vec::new();
        let mut phase = 0;
        let mut last = 0.0;
        let stream = device
            .build_output_stream(
                &config,
                move |out: &mut [f32], _| {
                    render.rendered.store(true, Ordering::Relaxed);
                    let step = PLAYBACK_SAMPLE_RATE as usize;
                    samples.resize((phase + out.len() / channels * step) / rate, 0.0);
                    buffer.read_into(&mut samples);
                    let mut source = samples.iter();
                    for frame in out.chunks_exact_mut(channels) {
                        phase += step;
                        while phase >= rate {
                            last = *source.next().unwrap();
                            phase -= rate;
                        }
                        let next = source.clone().next().copied().unwrap_or(last);
                        frame.fill(last + (next - last) * phase as f32 / rate as f32);
                    }
                },
                move |err| {
                    error.failed.store(true, Ordering::Relaxed);
                    tracing::warn!("WASAPI output: {err}");
                },
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok((stream, status))
    }

    pub fn shutdown(&mut self) {
        self.session.shutdown();
        self.generation.fetch_or(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_releases_drain_and_rejects_late_audio() {
        use crate::AudioSink;
        let buffer = PlaybackBuffer::new();
        let cancel = Arc::new(AtomicBool::new(false));
        buffer.begin_utterance();
        buffer.push_samples(&[0.5; 100], &cancel).unwrap();
        buffer.finish_utterance();
        interrupt_output(&buffer, &cancel);
        assert!(cancel.load(Ordering::SeqCst));
        assert!(!buffer.is_playing());
        assert!(buffer.push_samples(&[0.5], &cancel).is_err());
        buffer.wait_until_drained(&cancel);
        let mut samples = [1.0; 100];
        buffer.read_into(&mut samples);
        assert_eq!(samples, [0.0; 100]);
    }

    #[test]
    fn invalidation_interrupts_once_and_retries_until_replaced() {
        let generation = Arc::new(AtomicU64::new(0));
        let queued = OutputTicket(generation.clone(), 0);
        let offline = OutputTicket(generation.clone(), 1);
        let failed = Arc::new(OutputStatus::default());
        failed.failed.store(true, Ordering::Relaxed);
        let interrupted = AtomicBool::new(false);
        let mut attempts = 0;
        assert!(queued.valid());
        supervise_output(
            ((), failed),
            |_| generation.load(Ordering::SeqCst) == 2,
            || {
                assert!(interrupted.load(Ordering::SeqCst));
                assert!(!queued.valid() && !offline.valid());
                attempts += 1;
                match attempts {
                    1 => Err("device missing".into()),
                    2 => Ok(((), Arc::new(OutputStatus::default()))),
                    _ => panic!("unexpected open"),
                }
            },
            &generation,
            || assert!(!interrupted.swap(true, Ordering::SeqCst)),
        );
        assert_eq!(attempts, 2);
        assert!(!queued.valid() && !offline.valid());
        assert!(OutputTicket(generation, 2).valid());
    }

    #[test]
    fn silent_stall_is_detected_and_shutdown_interrupts_backoff() {
        let generation = AtomicU64::new(0);
        let status = Arc::new(OutputStatus::default());
        status.rendered.store(true, Ordering::Relaxed);
        supervise_output(
            ((), status),
            |delay| {
                if delay == RETRY_INTERVAL {
                    return true;
                }
                thread::sleep(delay);
                false
            },
            || panic!("shutdown must prevent reopen"),
            &generation,
            || {},
        );
        assert_eq!(generation.load(Ordering::SeqCst), 1);
    }
}
