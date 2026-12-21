#[cfg(all(unix, feature = "pipewire"))]
use std::path::Path;
#[cfg(all(unix, feature = "pipewire"))]
use std::process::{Child, Command, Stdio};
#[cfg(all(unix, feature = "pipewire"))]
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[cfg(all(unix, feature = "pipewire"))]
use tokio::sync::mpsc;

#[cfg(all(unix, feature = "pipewire"))]
use crate::error::VoiceError;
#[cfg(all(unix, feature = "pipewire"))]
use crate::playback::recovery::{StreamStatus, supervise_pumping};

pub const CAPTURE_SAMPLE_RATE: u32 = 16_000;

#[cfg(windows)]
pub use crate::wasapi::list_audio_devices;

#[cfg(unix)]
/// Lists PipeWire audio input and output device names using `pw-dump` (best-effort).
pub fn list_audio_devices() -> (Vec<String>, Vec<String>) {
    let Ok(output) = std::process::Command::new("pw-dump").output() else {
        return (Vec::new(), Vec::new());
    };
    if !output.status.success() {
        return (Vec::new(), Vec::new());
    }
    let Ok(text) = String::from_utf8(output.stdout) else {
        return (Vec::new(), Vec::new());
    };
    // Lightweight scan for PipeWire Audio/Source and Audio/Sink node.name entries without
    // pulling extra serde_json deps into kova-voice.
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    let mut current_class: Option<&str> = None;
    for line in text.lines() {
        let t = line.trim();
        if t.contains("\"media.class\"") {
            if t.contains("\"Audio/Source\"") {
                current_class = Some("in");
            } else if t.contains("\"Audio/Sink\"") {
                current_class = Some("out");
            } else {
                current_class = None;
            }
        } else if let Some(cls) = current_class {
            if let Some(rest) = t.strip_prefix("\"node.name\":") {
                let name = rest.trim().trim_end_matches(',').trim_matches('"');
                if !name.is_empty() && !name.starts_with("kova-") {
                    match cls {
                        "in" => inputs.push(name.to_string()),
                        "out" => outputs.push(name.to_string()),
                        _ => {}
                    }
                    current_class = None;
                }
            }
        }
    }
    inputs.sort();
    inputs.dedup();
    outputs.sort();
    outputs.dedup();
    (inputs, outputs)
}

#[cfg(all(unix, feature = "pipewire"))]
const AEC_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

#[cfg(all(unix, feature = "pipewire"))]
struct AecProcess {
    child: Option<Child>,
    running: bool,
}

/// Health handle shared with a capture owner so a dead AEC sidecar can fall
/// back to the raw microphone without polling from the async actor.
#[cfg(all(unix, feature = "pipewire"))]
#[derive(Clone)]
pub(crate) struct AecWatch {
    process: Arc<Mutex<AecProcess>>,
}

#[cfg(all(unix, feature = "pipewire"))]
impl AecWatch {
    fn alive(&self) -> bool {
        let mut process = self.process.lock().unwrap_or_else(|e| e.into_inner());
        if !process.running {
            return false;
        }
        let outcome = match process.child.as_mut() {
            Some(child) => child.try_wait(),
            None => return true,
        };
        match outcome {
            Ok(None) => true,
            Ok(Some(status)) => {
                process.running = false;
                process.child.take();
                tracing::warn!(%status, "PipeWire AEC process exited");
                false
            }
            Err(error) => {
                process.running = false;
                process.child.take();
                tracing::warn!(%error, "PipeWire AEC process status check failed");
                false
            }
        }
    }
}

/// Managed PipeWire WebRTC Acoustic Echo Cancellation (`libpipewire-module-echo-cancel`
/// in `monitor.mode = true`). Passively taps your speaker monitor and creates a private
/// `kova-aec-source` virtual mic without altering your system default sink or source.
#[cfg(all(unix, feature = "pipewire"))]
pub struct PipeWireAec {
    process: Arc<Mutex<AecProcess>>,
}

#[cfg(all(unix, feature = "pipewire"))]
impl PipeWireAec {
    pub const SOURCE_NODE_NAME: &'static str = "kova-aec-source";

    pub fn spawn(
        conf_path: &Path,
        input_device: Option<&str>,
        output_device: Option<&str>,
    ) -> Result<Self, VoiceError> {
        if let Some(parent) = conf_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| VoiceError::Audio(format!("failed to create AEC dir: {e}")))?;
        }

        let cap_target = input_device
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|d| format!("                target.object = \"{}\"\n", escape_pw_str(d)))
            .unwrap_or_default();
        let sink_target = output_device
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|d| format!("                target.object = \"{}\"\n", escape_pw_str(d)))
            .unwrap_or_default();

        let conf = format!(
            r#"# Managed by Kova — ephemeral PipeWire WebRTC AEC sidecar (monitor.mode = true)
context.properties = {{
    log.level = 0
}}

context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}}

context.modules = [
    {{ name = libpipewire-module-rt
        args = {{ }}
        flags = [ ifexists nofail ]
    }}
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-adapter }}
    {{ name = libpipewire-module-echo-cancel
        args = {{
            library.name = aec/libspa-aec-webrtc
            monitor.mode = true
            audio.rate = 48000
            node.latency = 480/48000
            aec.args = {{
                webrtc.gain_control = false
                webrtc.high_pass_filter = true
                webrtc.noise_suppression = true
                webrtc.voice_detection = false
                webrtc.mobile_mode = false
            }}
            capture.props = {{
                node.name = "kova-aec-capture"
                node.description = "Kova AEC Raw Mic"
{cap_target}            }}
            sink.props = {{
                node.name = "kova-aec-monitor"
                node.description = "Kova AEC Speaker Monitor"
{sink_target}            }}
            source.props = {{
                node.name = "kova-aec-source"
                node.description = "Kova Echo-Cancelled Mic"
                media.class = "Audio/Source"
                node.virtual = true
                priority.session = 0
                priority.driver = 0
            }}
        }}
    }}
]
"#
        );

        std::fs::write(conf_path, conf)
            .map_err(|e| VoiceError::Audio(format!("failed to write AEC config: {e}")))?;

        let mut child = Command::new("pipewire")
            .arg("-c")
            .arg(conf_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| VoiceError::Audio(format!("failed to spawn pipewire AEC: {e}")))?;

        // Wait briefly for `kova-aec-source` to register in PipeWire (up to 1.8 s).
        for _ in 0..18 {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(VoiceError::Audio(format!(
                    "pipewire AEC exited immediately ({status})"
                )));
            }
            if pw_node_exists(Self::SOURCE_NODE_NAME) {
                return Ok(Self::from_child(child));
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        if pw_node_exists(Self::SOURCE_NODE_NAME) {
            return Ok(Self::from_child(child));
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(VoiceError::Audio(
            "PipeWire echo cancellation source did not appear".into(),
        ))
    }

    fn from_child(child: Child) -> Self {
        Self {
            process: Arc::new(Mutex::new(AecProcess {
                child: Some(child),
                running: true,
            })),
        }
    }

    pub(crate) fn watch(&self) -> AecWatch {
        AecWatch {
            process: self.process.clone(),
        }
    }

    pub fn shutdown(&mut self) {
        let child = {
            let mut process = self.process.lock().unwrap_or_else(|e| e.into_inner());
            process.running = false;
            process.child.take()
        };
        if let Some(mut child) = child {
            let _ = child.kill();
            let deadline = Instant::now() + AEC_SHUTDOWN_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => return,
                }
            }
        }
    }
}

#[cfg(all(unix, feature = "pipewire"))]
impl Drop for PipeWireAec {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(all(unix, feature = "pipewire"))]
fn escape_pw_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(all(unix, feature = "pipewire"))]
fn pw_node_exists(node_name: &str) -> bool {
    let Ok(out) = Command::new("pw-dump").output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let needle = format!("\"node.name\": \"{node_name}\"");
    String::from_utf8_lossy(&out.stdout).contains(&needle)
}

/// PipeWire 16 kHz mono microphone capture stream.
/// Dropping or shutting it down closes the PipeWire node so the OS mic indicator turns off.
#[cfg(all(unix, feature = "pipewire"))]
pub struct PipeWireCapture {
    stop: Arc<AtomicBool>,
    wake: Option<std::sync::mpsc::Sender<()>>,
    done: std::sync::mpsc::Receiver<()>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(all(unix, feature = "pipewire"))]
const CAPTURE_START_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(all(unix, feature = "pipewire"))]
const CAPTURE_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(all(unix, feature = "pipewire"))]
const PUMP_STEP: Duration = Duration::from_millis(20);

#[cfg(all(unix, feature = "pipewire"))]
struct CaptureTargets {
    raw_device: Option<String>,
    aec: Option<AecWatch>,
    using_aec: bool,
}

#[cfg(all(unix, feature = "pipewire"))]
impl CaptureTargets {
    fn new(raw_device: Option<String>, aec: Option<AecWatch>) -> Self {
        let using_aec = aec.is_some();
        Self {
            raw_device,
            aec,
            using_aec,
        }
    }

    fn target(&mut self) -> (Option<String>, bool) {
        if self.using_aec {
            let alive = self.aec.as_ref().is_some_and(AecWatch::alive);
            if alive {
                return (Some(PipeWireAec::SOURCE_NODE_NAME.to_string()), true);
            }
            tracing::warn!(
                "PipeWire AEC process is no longer running; falling back to raw microphone"
            );
            self.using_aec = false;
        }
        (self.raw_device.clone(), false)
    }

    fn fallback_after_failure(&mut self, used_aec: bool) -> bool {
        if used_aec && self.using_aec {
            tracing::warn!("PipeWire AEC source unavailable; falling back to raw microphone");
            self.using_aec = false;
            true
        } else {
            false
        }
    }
}

#[cfg(all(unix, feature = "pipewire"))]
struct PwCaptureStream {
    // Unregister callbacks before closing the stream, then release the loop.
    _listener: pipewire::stream::StreamListener<u64>,
    _stream: pipewire::stream::StreamRc,
    mainloop: pipewire::main_loop::MainLoopRc,
}

#[cfg(all(unix, feature = "pipewire"))]
impl PwCaptureStream {
    fn pump(&mut self, delay: Duration) {
        self.mainloop.loop_().iterate(delay);
    }
}

#[cfg(all(unix, feature = "pipewire"))]
impl PipeWireCapture {
    pub fn spawn(
        input_device: Option<String>,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        Self::spawn_inner(input_device, None, false, tx)
    }

    /// Captures the AEC virtual source and falls back to the raw microphone if
    /// the echo-cancellation child exits or the AEC source fails to start.
    pub fn spawn_with_aec(
        input_device: Option<String>,
        aec: &PipeWireAec,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        Self::spawn_inner(input_device, Some(aec.watch()), false, tx)
    }

    /// Passively captures the PipeWire speaker sink monitor (`stream.capture.sink = true`)
    /// at 16 kHz mono so Assistant Mode can transcribe Discord/media audio separately from
    /// the user's microphone.
    pub fn spawn_sink_monitor(
        output_device: Option<String>,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        Self::spawn_inner(output_device, None, true, tx)
    }

    fn spawn_inner(
        target_device: Option<String>,
        aec: Option<AecWatch>,
        capture_sink: bool,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let (wake_tx, wake_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let thread_name = if capture_sink {
            "kova-pw-spk-mon"
        } else {
            "kova-pw-cap"
        };

        let handle = std::thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                if let Err(err) = run_pw_capture(
                    target_device,
                    aec,
                    capture_sink,
                    tx,
                    stop_thread,
                    wake_rx,
                    &ready_tx,
                ) {
                    tracing::error!(error = %err, capture_sink, "PipeWire capture thread failed");
                    let _ = ready_tx.send(Err(err));
                }
                let _ = done_tx.send(());
            })
            .map_err(|e| VoiceError::Audio(e.to_string()))?;

        match ready_rx.recv_timeout(CAPTURE_START_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                stop,
                wake: Some(wake_tx),
                done: done_rx,
                handle: Some(handle),
            }),
            Ok(Err(e)) => {
                stop.store(true, Ordering::SeqCst);
                let _ = wake_tx.send(());
                if done_rx.recv_timeout(CAPTURE_SHUTDOWN_TIMEOUT).is_ok() {
                    let _ = handle.join();
                }
                Err(VoiceError::Audio(e))
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                let _ = wake_tx.send(());
                if done_rx.recv_timeout(CAPTURE_SHUTDOWN_TIMEOUT).is_ok() {
                    let _ = handle.join();
                }
                Err(VoiceError::Audio(
                    "timed out starting PipeWire capture".into(),
                ))
            }
        }
    }

    /// Cancels without waiting indefinitely for a stalled PipeWire owner.
    pub fn shutdown(&mut self) {
        if self.handle.is_none() {
            return;
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(wake) = self.wake.take() {
            let _ = wake.send(());
        }
        if self.done.recv_timeout(CAPTURE_SHUTDOWN_TIMEOUT).is_ok() {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        } else {
            // Detach a wedged owner; it already observed the stop signal and
            // will close its PipeWire node as soon as the loop can run.
            self.handle.take();
        }
    }
}

#[cfg(all(unix, feature = "pipewire"))]
impl Drop for PipeWireCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(all(unix, feature = "pipewire"))]
fn open_pw_capture_stream(
    target_device: Option<String>,
    capture_sink: bool,
    tx: mpsc::Sender<Vec<f32>>,
    stop: Arc<AtomicBool>,
) -> Result<(PwCaptureStream, Arc<StreamStatus>), String> {
    use pipewire as pw;
    use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
    use pw::spa::pod::Pod;

    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| e.to_string())?;

    let node_name = if capture_sink {
        "kova-speaker-monitor"
    } else {
        "kova-capture"
    };
    let stream_label = if capture_sink {
        "Kova Speaker Monitor"
    } else {
        "Kova Microphone"
    };
    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Assistant",
        *pw::keys::NODE_NAME => node_name,
        *pw::keys::NODE_LATENCY => "512/16000",
    };
    if capture_sink {
        props.insert("stream.capture.sink", "true");
    }
    if let Some(dev) = target_device.filter(|d| !d.trim().is_empty()) {
        props.insert("target.object", dev);
    }

    let stream = pw::stream::StreamRc::new(core, stream_label, props).map_err(|e| e.to_string())?;
    let status = Arc::new(StreamStatus::default());
    let state_status = status.clone();
    let capture_status = status.clone();
    let watch_stalls = !capture_sink;

    let listener = stream
        .add_local_listener_with_user_data(0_u64)
        .state_changed(move |_, _, _, new| {
            if matches!(
                new,
                pw::stream::StreamState::Error(_) | pw::stream::StreamState::Unconnected
            ) {
                state_status.failed.store(true, Ordering::Relaxed);
            }
        })
        .process(move |stream, dropped| {
            let Some(mut pw_buf) = stream.dequeue_buffer() else {
                return;
            };
            let datas = pw_buf.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];
            let chunk = data.chunk();
            let offset = chunk.offset() as usize;
            let size = chunk.size() as usize;
            let Some(raw) = data.data() else {
                return;
            };
            if size == 0 || offset + size > raw.len() {
                return;
            }
            let slice = &raw[offset..offset + size];
            let mut samples = Vec::with_capacity(slice.len() / 4);
            for frame in slice.chunks_exact(4) {
                samples.push(f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]));
            }
            if samples.is_empty() {
                return;
            }
            if stop.load(Ordering::Acquire) {
                return;
            }
            let _ = capture_status.capture(watch_stalls, || {
                if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send(samples) {
                    *dropped += 1;
                    if dropped.is_power_of_two() {
                        tracing::warn!(
                            node_name,
                            dropped_buffers = *dropped,
                            "Audio capture queue full"
                        );
                    }
                }
            });
        })
        .register()
        .map_err(|e| e.to_string())?;

    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(CAPTURE_SAMPLE_RATE);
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
    .map_err(|e| format!("failed to serialize PipeWire capture format: {e:?}"))?
    .0
    .into_inner();
    let pod = Pod::from_bytes(&pod_bytes).ok_or("invalid PipeWire capture format pod")?;

    stream
        .connect(
            pw::spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::DONT_RECONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut [pod],
        )
        .map_err(|e| e.to_string())?;

    Ok((
        PwCaptureStream {
            _listener: listener,
            _stream: stream,
            mainloop,
        },
        status,
    ))
}

#[cfg(all(unix, feature = "pipewire"))]
fn pump_until(stream: &mut PwCaptureStream, delay: Duration, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + delay;
    loop {
        if stop.load(Ordering::SeqCst) {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        stream.pump((deadline - now).min(PUMP_STEP));
    }
}

#[cfg(all(unix, feature = "pipewire"))]
enum StartupPacket {
    Ready,
    Stopped,
    Failed,
}

#[cfg(all(unix, feature = "pipewire"))]
fn wait_for_first_packet(
    stream: &mut PwCaptureStream,
    status: &StreamStatus,
    stop: &AtomicBool,
) -> StartupPacket {
    loop {
        if pump_until(stream, Duration::from_millis(10), stop) {
            return StartupPacket::Stopped;
        }
        if status.ready() {
            return StartupPacket::Ready;
        }
        if !status.healthy(None, true) {
            return StartupPacket::Failed;
        }
    }
}

#[cfg(all(unix, feature = "pipewire"))]
fn wait_for_retry(
    wake: &std::sync::mpsc::Receiver<()>,
    stop: &AtomicBool,
    delay: Duration,
) -> bool {
    if stop.load(Ordering::SeqCst) {
        return true;
    }
    matches!(
        wake.recv_timeout(delay),
        Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    )
}

#[cfg(all(unix, feature = "pipewire"))]
fn run_pw_capture(
    raw_device: Option<String>,
    aec: Option<AecWatch>,
    capture_sink: bool,
    tx: mpsc::Sender<Vec<f32>>,
    stop: Arc<AtomicBool>,
    wake: std::sync::mpsc::Receiver<()>,
    ready_tx: &std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    use pipewire as pw;

    pw::init();
    let mut targets = CaptureTargets::new(raw_device.clone(), aec);

    let unavailable = || {
        let status = Arc::new(StreamStatus::default());
        status.failed.store(true, Ordering::Release);
        (None, status)
    };
    let (stream, status) = loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let (target, used_aec) = targets.target();
        let (mut stream, status) = match open_pw_capture_stream(
            target,
            capture_sink,
            tx.clone(),
            stop.clone(),
        ) {
            Ok(opened) => opened,
            Err(err) => {
                if targets.fallback_after_failure(used_aec) {
                    tracing::warn!(error = %err, "PipeWire AEC capture failed to start; falling back to raw microphone");
                    continue;
                }
                tracing::warn!(error = %err, "PipeWire device unavailable, retrying");
                break unavailable();
            }
        };
        // Microphone capture is ready only after real audio arrives so a
        // connected-but-silent AEC or endpoint cannot look healthy. A speaker
        // monitor is legitimately silent and is ready once connected.
        if !capture_sink {
            match wait_for_first_packet(&mut stream, &status, &stop) {
                StartupPacket::Ready => {}
                StartupPacket::Stopped => return Ok(()),
                StartupPacket::Failed => {
                    let message = "PipeWire capture did not produce an audio packet".to_string();
                    if targets.fallback_after_failure(used_aec) {
                        tracing::warn!("{message}; falling back to raw microphone");
                        continue;
                    }
                    tracing::warn!("{message}; retrying");
                    break unavailable();
                }
            }
        }
        break (Some(stream), status);
    };
    // Like WASAPI, keep the owner alive if the device is absent at login.
    // Setup checks the audio channel separately before reporting readiness.
    if ready_tx.send(Ok(())).is_err() {
        return Ok(());
    }

    let watch_stalls = !capture_sink;
    // A live child can still have a stalled virtual source. Never loop on it.
    let reopen = || {
        open_pw_capture_stream(raw_device.clone(), capture_sink, tx.clone(), stop.clone())
            .map(|(stream, status)| (Some(stream), status))
    };
    let first_status = status.clone();
    let mut watch = targets.aec.filter(|_| targets.using_aec);
    let wait = |stream: Option<&mut Option<PwCaptureStream>>, delay: Duration| -> bool {
        match stream {
            Some(Some(stream)) => {
                if watch.as_ref().is_some_and(|child| !child.alive()) {
                    first_status.failed.store(true, Ordering::Release);
                    return false;
                }
                pump_until(stream, delay, &stop)
            }
            Some(None) => stop.load(Ordering::Acquire),
            None => {
                if watch.take().is_some() {
                    tracing::warn!("Echo cancellation lost, reopening the raw microphone");
                }
                wait_for_retry(&wake, &stop, delay)
            }
        }
    };

    supervise_pumping((stream, status), wait, reopen, None, watch_stalls, || {});
    Ok(())
}

#[cfg(all(test, unix, feature = "pipewire"))]
mod tests {
    use super::*;

    fn fake_watch(running: bool) -> AecWatch {
        AecWatch {
            process: Arc::new(Mutex::new(AecProcess {
                child: None,
                running,
            })),
        }
    }

    #[test]
    fn aec_child_exit_switches_to_raw_device_once() {
        let watch = fake_watch(true);
        let mut targets = CaptureTargets::new(Some("raw-mic".into()), Some(watch.clone()));
        assert_eq!(
            targets.target(),
            (Some(PipeWireAec::SOURCE_NODE_NAME.into()), true)
        );
        watch.process.lock().unwrap().running = false;
        assert_eq!(targets.target(), (Some("raw-mic".into()), false));
        assert_eq!(targets.target(), (Some("raw-mic".into()), false));
        assert!(!targets.fallback_after_failure(false));
    }

    #[test]
    fn aec_startup_failure_falls_back_and_raw_failure_stops() {
        let mut targets = CaptureTargets::new(Some("raw-mic".into()), Some(fake_watch(true)));
        let (_, used_aec) = targets.target();
        assert!(used_aec);
        assert!(targets.fallback_after_failure(used_aec));
        assert!(!targets.fallback_after_failure(false));
        assert_eq!(targets.target(), (Some("raw-mic".into()), false));

        let mut raw = CaptureTargets::new(Some("raw-mic".into()), None);
        assert_eq!(raw.target(), (Some("raw-mic".into()), false));
        assert!(!raw.fallback_after_failure(false));
    }

    #[test]
    fn retry_wait_wakes_promptly_for_shutdown_and_respects_deadline() {
        let (wake_tx, wake_rx) = std::sync::mpsc::channel();
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        assert!(!wait_for_retry(&wake_rx, &stop, Duration::from_millis(1)));
        assert!(started.elapsed() < Duration::from_secs(1));

        wake_tx.send(()).unwrap();
        let started = Instant::now();
        assert!(wait_for_retry(&wake_rx, &stop, Duration::from_secs(30)));
        assert!(started.elapsed() < Duration::from_secs(1));

        stop.store(true, Ordering::SeqCst);
        assert!(wait_for_retry(&wake_rx, &stop, Duration::from_secs(30)));

        drop(wake_tx);
        assert!(wait_for_retry(
            &wake_rx,
            &AtomicBool::new(false),
            Duration::from_secs(30)
        ));
    }
}
