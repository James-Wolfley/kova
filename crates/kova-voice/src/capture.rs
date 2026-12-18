#[cfg(all(unix, feature = "pipewire"))]
use std::path::Path;
#[cfg(all(unix, feature = "pipewire"))]
use std::process::{Child, Command, Stdio};
#[cfg(all(unix, feature = "pipewire"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
#[cfg(all(unix, feature = "pipewire"))]
use std::time::Duration;

#[cfg(all(unix, feature = "pipewire"))]
use tokio::sync::mpsc;

#[cfg(all(unix, feature = "pipewire"))]
use crate::error::VoiceError;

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

/// Managed PipeWire WebRTC Acoustic Echo Cancellation (`libpipewire-module-echo-cancel`
/// in `monitor.mode = true`). Passively taps your speaker monitor and creates a private
/// `kova-aec-source` virtual mic without altering your system default sink or source.
#[cfg(all(unix, feature = "pipewire"))]
pub struct PipeWireAec {
    child: Option<Child>,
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
                return Ok(Self { child: Some(child) });
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        // Still running — allow capture to target it anyway, or report timeout cleanly.
        if let Ok(Some(status)) = child.try_wait() {
            return Err(VoiceError::Audio(format!("pipewire AEC exited ({status})")));
        }
        Ok(Self { child: Some(child) })
    }

    pub fn shutdown(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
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
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(all(unix, feature = "pipewire"))]
impl PipeWireCapture {
    pub fn spawn(
        input_device: Option<String>,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        Self::spawn_inner(input_device, false, tx)
    }

    /// Passively captures the PipeWire speaker sink monitor (`stream.capture.sink = true`)
    /// at 16 kHz mono so Assistant Mode can transcribe Discord/media audio separately from
    /// the user's microphone.
    pub fn spawn_sink_monitor(
        output_device: Option<String>,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        Self::spawn_inner(output_device, true, tx)
    }

    fn spawn_inner(
        target_device: Option<String>,
        capture_sink: bool,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, VoiceError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let thread_name = if capture_sink {
            "kova-pw-spk-mon"
        } else {
            "kova-pw-cap"
        };

        let handle = std::thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                if let Err(err) =
                    run_pw_capture(target_device, capture_sink, tx, stop_thread, &ready_tx)
                {
                    tracing::error!(error = %err, capture_sink, "PipeWire capture thread failed");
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
            Err(_) => Err(VoiceError::Audio("timed out starting PipeWire capture".into())),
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
impl Drop for PipeWireCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(all(unix, feature = "pipewire"))]
fn run_pw_capture(
    target_device: Option<String>,
    capture_sink: bool,
    tx: mpsc::Sender<Vec<f32>>,
    stop: Arc<AtomicBool>,
    ready_tx: &std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    use pipewire as pw;
    use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
    use pw::spa::pod::Pod;

    pw::init();
    let mainloop = pw::main_loop::MainLoopBox::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None).map_err(|e| e.to_string())?;
    let core = context.connect(None).map_err(|e| e.to_string())?;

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

    let stream =
        pw::stream::StreamBox::new(&core, stream_label, props).map_err(|e| e.to_string())?;

    let _listener = stream
        .add_local_listener_with_user_data(0_u64)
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
            if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send(samples) {
                *dropped += 1;
                if dropped.is_power_of_two() {
                    tracing::warn!(node_name, dropped_buffers = *dropped, "Audio capture queue full");
                }
            }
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
