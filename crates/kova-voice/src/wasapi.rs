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
    time::Duration,
};
use tokio::sync::mpsc::Sender;

pub(crate) use crate::playback::recovery::OutputTicket;
use crate::playback::recovery::{StreamStatus, supervise};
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
        let open = move || -> Result<_, String> {
            let (device, config) = endpoint(name.clone(), mic)?;
            let tx = tx.clone();
            let status = Arc::new(StreamStatus::default());
            let input = status.clone();
            let error = status.clone();
            let channels = config.channels as usize;
            let rate = config.sample_rate.0;
            let stream = device
                .build_input_stream(
                    &config,
                    move |data: &[f32], _| {
                        input.active.store(true, Ordering::Relaxed);
                        let mono: Vec<_> = data
                            .chunks_exact(channels)
                            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
                            .collect();
                        let _ =
                            tx.try_send(crate::resample_linear(&mono, rate, CAPTURE_SAMPLE_RATE));
                    },
                    move |err| {
                        error.failed.store(true, Ordering::Relaxed);
                        tracing::warn!("WASAPI capture: {err}");
                    },
                    None,
                )
                .map_err(|e| e.to_string())?;
            stream.play().map_err(|e| e.to_string())?;
            Ok((Some(stream), status))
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
    pub fn spawn(
        buffer: PlaybackBuffer,
        name: Option<String>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, VoiceError> {
        let generation = Arc::new(AtomicU64::new(0));
        let flag = generation.clone();
        let first_buffer = buffer.clone();
        let first_name = name.clone();
        buffer.reset_endpoint();
        let session = Session::start(
            move || Self::open(first_buffer, first_name),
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
                    },
                    Some(&flag),
                    true,
                    || buffer.interrupt(&cancel),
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
    ) -> Result<(Stream, Arc<StreamStatus>), String> {
        let status = Arc::new(StreamStatus::default());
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
                    render.active.store(true, Ordering::Relaxed);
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
