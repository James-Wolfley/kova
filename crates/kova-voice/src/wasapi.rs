//! WASAPI shared-mode streams use the endpoint's native format. Keep the
//! non-Send CPAL stream on its owner thread and join it when muting.
mod aec;
use cpal::{
    Device, FromSample, Sample, SampleFormat, SizedSample, Stream,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tokio::sync::mpsc::Sender;

use crate::playback::recovery::{OutputTicket, StreamStatus, supervise};
use crate::{CAPTURE_SAMPLE_RATE, PLAYBACK_SAMPLE_RATE, PlaybackBuffer, VoiceError};

pub fn list_audio_devices() -> (Vec<String>, Vec<String>) {
    let host = cpal::default_host();
    let names = |devices: Vec<Device>| devices.into_iter().filter_map(|d| d.name().ok()).collect();
    (
        names(host.input_devices().into_iter().flatten().collect()),
        names(host.output_devices().into_iter().flatten().collect()),
    )
}

fn endpoint(
    name: Option<String>,
    input: bool,
) -> Result<(Device, cpal::SupportedStreamConfig), String> {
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
    if format.channels() == 0 || format.sample_rate().0 == 0 {
        return Err("invalid WASAPI channel count or sample rate".into());
    }
    Ok((device, format))
}

// CPAL 0.15 WASAPI exposes these five mix formats. Dispatch once per open,
// including when a replacement endpoint has a different format.
macro_rules! native_stream {
    ($format:expr, $build:ident, $($arg:expr),+) => {
        match $format {
            SampleFormat::F32 => $build::<f32>($($arg),+),
            SampleFormat::U8 => $build::<u8>($($arg),+),
            SampleFormat::I16 => $build::<i16>($($arg),+),
            SampleFormat::I32 => $build::<i32>($($arg),+),
            SampleFormat::I64 => $build::<i64>($($arg),+),
            other => Err(format!("unsupported WASAPI mix format: {other:?}")),
        }
    };
}

fn downmix<T: Sample>(data: &[T], channels: usize, mono: &mut Vec<f32>)
where
    f32: FromSample<T>,
{
    mono.clear();
    mono.extend(data.chunks_exact(channels).map(|frame| {
        frame.iter().copied().map(f32::from_sample).sum::<f32>() / channels as f32
    }));
}

fn capture_stream<T: SizedSample>(
    device: &Device,
    config: cpal::StreamConfig,
    tx: Sender<Vec<f32>>,
    input: Arc<StreamStatus>,
) -> Result<Stream, String>
where
    f32: FromSample<T>,
{
    let error = input.clone();
    let channels = config.channels as usize;
    let rate = config.sample_rate.0;
    let mut resampler = crate::tts::LinearStream::default();
    let mut mono = Vec::new();
    device
        .build_input_stream(
            &config,
            move |data: &[T], _| {
                downmix(data, channels, &mut mono);
                if mono.is_empty() {
                    return;
                }
                input.captured();
                let pcm = resampler.convert(&mono, rate, CAPTURE_SAMPLE_RATE, false);
                if !pcm.is_empty() {
                    let _ = tx.try_send(pcm);
                }
            },
            move |err| {
                error.failed.store(true, Ordering::Relaxed);
                tracing::warn!("WASAPI capture: {err}");
            },
            None,
        )
        .map_err(|e| e.to_string())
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

#[derive(Clone)]
enum Input {
    Mic,
    EchoCancelled(Option<String>),
    Monitor,
}

enum CaptureStream {
    Cpal { _stream: Stream },
    Native { _stream: aec::NativeCapture },
}

impl Capture {
    pub fn spawn(name: Option<String>, tx: Sender<Vec<f32>>) -> Result<Self, VoiceError> {
        Self::record(name, tx, Input::Mic)
    }

    pub fn spawn_with_aec(
        name: Option<String>,
        tx: Sender<Vec<f32>>,
        output: Option<String>,
    ) -> Result<Self, VoiceError> {
        Self::record(name, tx, Input::EchoCancelled(output))
    }

    pub fn spawn_sink_monitor(
        name: Option<String>,
        tx: Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        // CPAL enables AUDCLNT_STREAMFLAGS_LOOPBACK for input on a render device.
        Self::record(name, tx, Input::Monitor)
    }

    fn record(
        name: Option<String>,
        tx: Sender<Vec<f32>>,
        input: Input,
    ) -> Result<Self, VoiceError> {
        let mic = !matches!(input, Input::Monitor);
        let open = move || -> Result<_, String> {
            if let Input::EchoCancelled(output) = &input {
                let status = Arc::new(StreamStatus::default());
                match aec::start(name.clone(), output.clone(), tx.clone(), status.clone()) {
                    Ok(stream) => {
                        return Ok((Some(CaptureStream::Native { _stream: stream }), status));
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "Windows echo cancellation unavailable, using regular microphone capture")
                    }
                }
            }
            let (device, format) = endpoint(name.clone(), mic)?;
            let status = Arc::new(StreamStatus::default());
            let stream = native_stream!(
                format.sample_format(),
                capture_stream,
                &device,
                format.config(),
                tx.clone(),
                status.clone()
            )?;
            stream.play().map_err(|e| e.to_string())?;
            Ok((Some(CaptureStream::Cpal { _stream: stream }), status))
        };
        let first_open = open.clone();
        Self::start(
            move || {
                // The mic may already be absent at login or on an RDP reconnect.
                // Keep retries on the same owner thread so mute joins them too.
                Ok(first_open().unwrap_or_else(|err| {
                    tracing::warn!("WASAPI capture unavailable, retrying: {err}");
                    let status = Arc::new(StreamStatus::default());
                    status.failed.store(true, Ordering::Relaxed);
                    (None, status)
                }))
            },
            move |first, stopped| {
                // Silent render endpoints legitimately produce no loopback packets.
                supervise(
                    first,
                    |delay| {
                        !matches!(
                            stopped.recv_timeout(delay),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        )
                    },
                    open,
                    None,
                    mic,
                    || {},
                );
            },
        )
    }
}

pub struct Playback {
    session: Session,
    generation: Arc<AtomicU64>,
}

impl Playback {
    pub(crate) fn spawn_managed(
        buffer: PlaybackBuffer,
        name: Option<String>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, VoiceError> {
        Self::start(buffer, name, cancel, true)
    }

    pub fn spawn(
        buffer: PlaybackBuffer,
        name: Option<String>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, VoiceError> {
        Self::start(buffer, name, cancel, false)
    }

    fn start(
        buffer: PlaybackBuffer,
        name: Option<String>,
        cancel: Arc<AtomicBool>,
        retry_startup: bool,
    ) -> Result<Self, VoiceError> {
        let generation = Arc::new(AtomicU64::new(1));
        let flag = generation.clone();
        let initial = generation.clone();
        let shared = buffer.clone();
        let first_buffer = buffer.clone();
        let first_name = name.clone();
        buffer.reset_endpoint();
        let session = Session::start(
            move || {
                let (stream, status) = match Self::open(first_buffer, first_name) {
                    Ok(first) => first,
                    Err(err) if retry_startup => {
                        tracing::warn!(error = %err, "WASAPI output unavailable, retrying");
                        let status = Arc::new(StreamStatus::default());
                        status.failed.store(true, Ordering::Release);
                        return Ok((None, status));
                    }
                    Err(err) => return Err(err),
                };
                // The owner waits for a real callback, bounded by the same stall
                // deadline as recovery and Session::start's outer timeout.
                loop {
                    if !status.healthy(Some(&initial), true) {
                        if retry_startup {
                            // Leave generation offline and let the owner reopen.
                            return Ok((None, status));
                        }
                        return Err("WASAPI output failed or stalled".into());
                    }
                    if initial.load(Ordering::SeqCst).is_multiple_of(2) {
                        return Ok((Some(stream), status));
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            },
            move |first, stopped| {
                supervise(
                    first,
                    |delay| {
                        !matches!(
                            stopped.recv_timeout(delay),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        )
                    },
                    || {
                        // Drop cues and any final samples queued during cancellation.
                        buffer.reset_endpoint();
                        Self::open(buffer.clone(), name.clone())
                            .map(|(stream, status)| (Some(stream), status))
                    },
                    Some(&flag),
                    true,
                    || buffer.interrupt(&cancel),
                )
            },
        )?;
        shared.bind_output(generation.clone());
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
    ) -> Result<(Stream, Arc<StreamStatus>), String> {
        let (device, format) = endpoint(name, false)?;
        let status = Arc::new(StreamStatus::default());
        let stream = native_stream!(
            format.sample_format(),
            output_stream,
            &device,
            format.config(),
            buffer,
            status.clone()
        )?;
        stream.play().map_err(|e| e.to_string())?;
        Ok((stream, status))
    }

    pub fn shutdown(&mut self) {
        self.session.shutdown();
        self.generation.fetch_or(1, Ordering::SeqCst);
    }
}

fn output_stream<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: cpal::StreamConfig,
    buffer: PlaybackBuffer,
    render: Arc<StreamStatus>,
) -> Result<Stream, String> {
    let error = render.clone();
    let channels = config.channels as usize;
    let rate = config.sample_rate.0 as usize;
    let mut converter = OutputConverter::default();
    device
        .build_output_stream(
            &config,
            move |out: &mut [T], _| {
                render.render(out, channels, T::EQUILIBRIUM, |out| {
                    converter.fill(&buffer, out, channels, rate);
                });
            },
            move |err| {
                error.failed.store(true, Ordering::Relaxed);
                tracing::warn!("WASAPI output: {err}");
            },
            None,
        )
        .map_err(|e| e.to_string())
}

#[derive(Default)]
struct OutputConverter {
    samples: Vec<f32>,
    phase: usize,
    last: f32,
}

impl OutputConverter {
    fn fill<T: Sample + FromSample<f32>>(
        &mut self,
        buffer: &PlaybackBuffer,
        out: &mut [T],
        channels: usize,
        rate: usize,
    ) -> bool {
        let mut frames = out.chunks_exact_mut(channels);
        if frames.len() == 0 {
            out.fill(T::EQUILIBRIUM);
            return false;
        }
        let step = PLAYBACK_SAMPLE_RATE as usize;
        self.samples
            .resize((self.phase + frames.len() * step) / rate, 0.0);
        buffer.read_into(&mut self.samples);
        let mut source = self.samples.iter().copied().peekable();
        for frame in &mut frames {
            self.phase += step;
            while self.phase >= rate {
                self.last = source.next().unwrap();
                self.phase -= rate;
            }
            let next = source.peek().copied().unwrap_or(self.last);
            let sample = self.last + (next - self.last) * self.phase as f32 / rate as f32;
            frame.fill(T::from_sample(sample));
        }
        frames.into_remainder().fill(T::EQUILIBRIUM);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioSink;

    #[test]
    fn integer_mic_and_loopback_normalize_before_downmix() {
        let mut mono = Vec::new();
        downmix(&[0u8, 128, 192, 192], 2, &mut mono);
        assert_eq!(mono, [-0.5, 0.5]);
        downmix(&[i16::MIN, 16384], 1, &mut mono);
        assert_eq!(mono, [-1.0, 0.5]);
        downmix(&[i32::MIN, 0], 2, &mut mono);
        assert_eq!(mono, [-0.5]);
        downmix(&[i64::MIN, 0], 2, &mut mono);
        assert_eq!(mono, [-0.5]);
    }

    #[test]
    fn integer_output_duplicates_frames_after_gain_and_uses_unsigned_silence() {
        let buffer = PlaybackBuffer::new();
        buffer.set_speech_volume(150);
        buffer.begin_utterance();
        buffer
            .push_samples(&[0.5, -1.0], &Arc::new(AtomicBool::new(false)))
            .unwrap();
        buffer.finish_utterance();
        let mut converter = OutputConverter::default();
        let mut pcm = [0i16; 4];
        let rate = PLAYBACK_SAMPLE_RATE as usize;
        assert!(converter.fill(&buffer, &mut pcm, 2, rate));
        assert_eq!(pcm, [24576, 24576, i16::MIN, i16::MIN]);
        assert_eq!(buffer.take_output_peak(), 1.0);
        let mut silent = [0u8; 4];
        assert!(converter.fill(&buffer, &mut silent, 2, rate));
        assert_eq!(silent, [128; 4]);
        assert!(!converter.fill(&buffer, &mut silent[..1], 2, rate));
    }
}
