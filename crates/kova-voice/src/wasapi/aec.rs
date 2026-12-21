//! Bounded Windows native Acoustic Echo Cancellation capture.
//!
//! The capture stream is opened directly through WASAPI in the Speech
//! category, with a known mono F32 format so endpoint mix-format bytes are
//! never reinterpreted. AEC is obtained from the initialized audio client via
//! GetService(IAcousticEchoCancellationControl), then routed explicitly to the
//! selected render endpoint (or CPAL's console-default render endpoint).
//! Any setup failure returns an error
//! so wasapi.rs can fall back to its CPAL microphone path.

use crate::playback::recovery::StreamStatus;
use std::{
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::sync::mpsc::{Sender, error::TrySendError};
use tracing::{info, warn};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, PROPERTYKEY, RPC_E_CHANGED_MODE, WAIT_OBJECT_0},
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDCLNT_STREAMOPTIONS_NONE,
            AUDIO_EFFECT_STATE_ON, AudioCategory_Speech, AudioClientProperties,
            DEVICE_STATE_ACTIVE, EDataFlow, IAcousticEchoCancellationControl, IAudioCaptureClient,
            IAudioClient, IAudioClient2, IAudioEffectsManager, IMMDevice, IMMDeviceEnumerator,
            MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
            eCapture, eConsole, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize, STGM_READ,
                StructuredStorage::PropVariantToStringAlloc,
            },
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
        },
    },
    core::{BOOL, GUID, Interface, PCWSTR},
};

const NATIVE_START_TIMEOUT: Duration = Duration::from_secs(2);
const BYTES_PER_FRAME: usize = 4;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const SPEAKER_FRONT_CENTER: u32 = 0x4;
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};

fn ctx(stage: &str, err: windows::core::Error) -> String {
    format!("{stage} (HRESULT {:#010X}): {err}", err.code().0 as u32)
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(format!(
                "CoInitializeEx failed (HRESULT {:#010X})",
                hr.0 as u32
            ))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct Event(HANDLE);

impl Event {
    fn new() -> Result<Self, String> {
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| ctx("CreateEventW", e))?;
        Ok(Self(handle))
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(crate) struct NativeCapture {
    stop_event: Event,
    _audio_event: Event,
    thread: Option<JoinHandle<()>>,
}

impl Drop for NativeCapture {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(self.stop_event.0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(crate) fn start(
    input_name: Option<String>,
    output_name: Option<String>,
    tx: Sender<Vec<f32>>,
    status: Arc<StreamStatus>,
) -> Result<NativeCapture, String> {
    let audio_event = Event::new()?;
    let stop_event = Event::new()?;
    let audio_addr = audio_event.0.0 as usize;
    let stop_addr = stop_event.0.0 as usize;
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let worker_status = status;

    let thread = thread::Builder::new()
        .name("kova-wasapi-aec".into())
        .spawn(move || {
            let audio_event = HANDLE(audio_addr as *mut c_void);
            let stop_event = HANDLE(stop_addr as *mut c_void);
            let opened = match open_native(
                input_name.as_deref(),
                output_name.as_deref(),
                tx,
                worker_status.clone(),
                audio_event,
                stop_event,
            ) {
                Ok(opened) => opened,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            // Only report native AEC ready after the first real packet arrives.
            // Otherwise a non-delivering endpoint looks healthy until the
            // watchdog expires, delaying the CPAL fallback.
            let mut ready = Some(ready_tx);
            if let Err(err) = capture_loop(&opened, &mut ready) {
                if let Some(ready) = ready.take() {
                    let _ = ready.send(Err(err.clone()));
                }
                worker_status
                    .failed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                warn!(error = %err, "Windows native AEC capture failed");
            }
        })
        .map_err(|e| format!("failed to spawn native AEC capture thread: {e}"))?;

    match ready_rx.recv_timeout(NATIVE_START_TIMEOUT) {
        Ok(Ok(())) => Ok(NativeCapture {
            stop_event,
            _audio_event: audio_event,
            thread: Some(thread),
        }),
        Ok(Err(err)) => {
            let _ = thread.join();
            Err(err)
        }
        Err(err) => {
            let _ = unsafe { SetEvent(stop_event.0) };
            let _ = thread.join();
            Err(format!(
                "failed waiting for first Windows native AEC capture packet: {err}"
            ))
        }
    }
}

struct Opened {
    audio_client: IAudioClient,
    capture_client: IAudioCaptureClient,
    _aec: IAcousticEchoCancellationControl,
    tx: Sender<Vec<f32>>,
    status: Arc<StreamStatus>,
    audio_event: HANDLE,
    stop_event: HANDLE,
    // COM interfaces must be released before CoUninitialize, so keep this last.
    _com: ComGuard,
}

fn open_native(
    input_name: Option<&str>,
    output_name: Option<&str>,
    tx: Sender<Vec<f32>>,
    status: Arc<StreamStatus>,
    audio_event: HANDLE,
    stop_event: HANDLE,
) -> Result<Opened, String> {
    let com = ComGuard::init()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| ctx("CoCreateInstance(MMDeviceEnumerator)", e))?;
    let capture = endpoint(&enumerator, eCapture, input_name)?;
    let render = endpoint(&enumerator, eRender, output_name)?;
    let render_id = endpoint_id(&render)?;

    let audio_client: IAudioClient = unsafe { capture.Activate::<IAudioClient>(CLSCTX_ALL, None) }
        .map_err(|e| ctx("IMMDevice::Activate(IAudioClient)", e))?;
    let audio_client2: IAudioClient2 = audio_client
        .cast()
        .map_err(|e| ctx("IAudioClient -> IAudioClient2", e))?;
    let properties = AudioClientProperties {
        cbSize: size_of::<AudioClientProperties>() as u32,
        bIsOffload: BOOL(0),
        // A communications session can duck unrelated apps. SetDuckingPreference
        // only protects our own session, so never open a call to get AEC.
        eCategory: AudioCategory_Speech,
        Options: AUDCLNT_STREAMOPTIONS_NONE,
    };
    unsafe { audio_client2.SetClientProperties(&properties) }
        .map_err(|e| ctx("IAudioClient2::SetClientProperties", e))?;

    let format = capture_format();
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // WAVEFORMATEXTENSIBLE is packed; cast a raw pointer instead of taking a
    // potentially unaligned reference to its WAVEFORMATEX prefix.
    let format_ptr = ptr::addr_of!(format).cast::<WAVEFORMATEX>();
    unsafe { audio_client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, format_ptr, None) }
        .map_err(|e| ctx("IAudioClient::Initialize", e))?;

    // Microsoft Learn: IAcousticEchoCancellationControl is a service of the
    // initialized audio client, not something to activate on IMMDevice.
    let aec: IAcousticEchoCancellationControl = unsafe { audio_client.GetService() }
        .map_err(|e| ctx("GetService(IAcousticEchoCancellationControl)", e))?;
    let render_wide: Vec<u16> = render_id.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { aec.SetEchoCancellationRenderEndpoint(PCWSTR(render_wide.as_ptr())) }
        .map_err(|e| ctx("SetEchoCancellationRenderEndpoint", e))?;

    // Routing a reference alone does not prove the effect is active.
    let manager: IAudioEffectsManager = unsafe { audio_client.GetService() }
        .map_err(|e| ctx("GetService(IAudioEffectsManager)", e))?;
    let mut effects = ptr::null_mut();
    let mut count = 0;
    unsafe { manager.GetAudioEffects(&mut effects, &mut count) }
        .map_err(|e| ctx("GetAudioEffects", e))?;
    let active = !effects.is_null() && unsafe {
        std::slice::from_raw_parts(effects, count as usize)
    }
    .iter()
    .any(|effect| {
        effect.id
            == windows::Win32::Media::KernelStreaming::AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION
            && effect.state == AUDIO_EFFECT_STATE_ON
    });
    unsafe { CoTaskMemFree(Some(effects.cast())) };
    if !active {
        return Err("No active echo cancellation effect on the speech stream".into());
    }

    let capture_client: IAudioCaptureClient = unsafe { audio_client.GetService() }
        .map_err(|e| ctx("GetService(IAudioCaptureClient)", e))?;
    unsafe { audio_client.SetEventHandle(audio_event) }
        .map_err(|e| ctx("IAudioClient::SetEventHandle", e))?;
    unsafe { audio_client.Start() }.map_err(|e| ctx("IAudioClient::Start", e))?;

    Ok(Opened {
        audio_client,
        capture_client,
        _aec: aec,
        tx,
        status,
        audio_event,
        stop_event,
        _com: com,
    })
}

fn endpoint(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
    name: Option<&str>,
) -> Result<IMMDevice, String> {
    match name {
        None => unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
            .map_err(|e| ctx("IMMDeviceEnumerator::GetDefaultAudioEndpoint", e)),
        Some(wanted) => {
            let devices = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }
                .map_err(|e| ctx("IMMDeviceEnumerator::EnumAudioEndpoints", e))?;
            let count = unsafe { devices.GetCount() }
                .map_err(|e| ctx("IMMDeviceCollection::GetCount", e))?;
            let mut found = None;
            let mut matches = 0usize;
            for index in 0..count {
                let device = unsafe { devices.Item(index) }
                    .map_err(|e| ctx("IMMDeviceCollection::Item", e))?;
                if device_name(&device).ok().as_deref() == Some(wanted) {
                    matches += 1;
                    found = Some(device);
                }
            }
            match matches {
                1 => found.ok_or_else(|| "matched Windows audio endpoint disappeared".to_string()),
                0 => Err(format!("no active Windows audio endpoint named {wanted:?}")),
                n => Err(format!(
                    "{n} active Windows audio endpoints named {wanted:?}; refusing ambiguous route"
                )),
            }
        }
    }
}

fn device_name(device: &IMMDevice) -> Result<String, String> {
    unsafe {
        let store = device
            .OpenPropertyStore(STGM_READ)
            .map_err(|e| ctx("IMMDevice::OpenPropertyStore", e))?;
        let value = store
            .GetValue(&PKEY_DEVICE_FRIENDLY_NAME)
            .map_err(|e| ctx("IPropertyStore::GetValue", e))?;
        let text = PropVariantToStringAlloc(&value)
            .map_err(|e| ctx("PropVariantToStringAlloc", e))?;
        if text.is_null() {
            return Err("IPropertyStore returned a null device name".into());
        }
        // Match CPAL's lossy OsString conversion for friendly names.
        let parsed = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.0 as *const c_void));
        Ok(parsed)
    }
}

fn endpoint_id(device: &IMMDevice) -> Result<String, String> {
    let id = unsafe { device.GetId() }.map_err(|e| ctx("IMMDevice::GetId", e))?;
    if id.is_null() {
        return Err("Windows audio endpoint returned a null id".into());
    }
    let parsed = unsafe { id.to_string() };
    unsafe { CoTaskMemFree(Some(id.0 as *const c_void)) };
    let parsed = parsed.map_err(|e| format!("endpoint id is not valid UTF-16: {e}"))?;
    if parsed.is_empty() {
        return Err("Windows audio endpoint returned an empty id".into());
    }
    Ok(parsed)
}

/// Request a known mono F32 stream and let WASAPI autoconvert from the
/// endpoint mix format. This avoids assuming or decoding endpoint-native bytes.
fn capture_format() -> WAVEFORMATEXTENSIBLE {
    const CHANNELS: u16 = 1;
    let rate = crate::CAPTURE_SAMPLE_RATE;
    let block_align = CHANNELS * BYTES_PER_FRAME as u16;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_EXTENSIBLE_TAG,
        nChannels: CHANNELS,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * u32::from(block_align),
        nBlockAlign: block_align,
        wBitsPerSample: 32,
        cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
    };
    WAVEFORMATEXTENSIBLE {
        Format: format,
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: SPEAKER_FRONT_CENTER,
        SubFormat: SUBTYPE_IEEE_FLOAT,
    }
}

fn capture_loop(
    stream: &Opened,
    ready: &mut Option<mpsc::Sender<Result<(), String>>>,
) -> Result<(), String> {
    let events = [stream.stop_event, stream.audio_event];
    loop {
        let wait = unsafe { WaitForMultipleObjects(&events, false, INFINITE) };
        if wait.0 == WAIT_OBJECT_0.0 + 1 {
            loop {
                let next = unsafe { stream.capture_client.GetNextPacketSize() }
                    .map_err(|e| ctx("IAudioCaptureClient::GetNextPacketSize", e))?;
                if next == 0 {
                    break;
                }
                let mut data = ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                unsafe {
                    stream
                        .capture_client
                        .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                }
                .map_err(|e| ctx("IAudioCaptureClient::GetBuffer", e))?;

                let samples = unsafe { decode_packet(data, frames, flags) };
                let mut closed = false;
                if frames > 0 {
                    stream.status.captured();
                    match stream.tx.try_send(samples) {
                        Ok(()) | Err(TrySendError::Full(_)) => {}
                        Err(TrySendError::Closed(_)) => closed = true,
                    }
                }
                unsafe { stream.capture_client.ReleaseBuffer(frames) }
                    .map_err(|e| ctx("IAudioCaptureClient::ReleaseBuffer", e))?;
                if closed {
                    return Err("capture receiver closed".into());
                }
                if frames > 0 {
                    if let Some(ready) = ready.take() {
                        info!("Windows native AEC capture started");
                        if ready.send(Ok(())).is_err() {
                            return Err("native AEC startup waiter closed".into());
                        }
                    }
                }
            }
        } else if wait == WAIT_OBJECT_0 {
            break;
        } else {
            return Err(format!(
                "WaitForMultipleObjects failed (WAIT {:#010X})",
                wait.0
            ));
        }
    }
    unsafe {
        let _ = stream.audio_client.Stop();
    }
    Ok(())
}

/// Non-null audio data must remain readable for `frames` mono F32 samples.
unsafe fn decode_packet(data: *const u8, frames: u32, flags: u32) -> Vec<f32> {
    let frames = frames as usize;
    if frames == 0 || data.is_null() || flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
        return vec![0.0; frames];
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, frames * BYTES_PER_FRAME) };
    bytes
        .chunks_exact(BYTES_PER_FRAME)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_format_is_explicit_mono_f32_extensible() {
        let format = capture_format();
        let fmt = ptr::addr_of!(format.Format);
        let (tag, channels, rate, avg_bytes, block_align, bits, cb_size) = unsafe {
            (
                ptr::addr_of!((*fmt).wFormatTag).read_unaligned(),
                ptr::addr_of!((*fmt).nChannels).read_unaligned(),
                ptr::addr_of!((*fmt).nSamplesPerSec).read_unaligned(),
                ptr::addr_of!((*fmt).nAvgBytesPerSec).read_unaligned(),
                ptr::addr_of!((*fmt).nBlockAlign).read_unaligned(),
                ptr::addr_of!((*fmt).wBitsPerSample).read_unaligned(),
                ptr::addr_of!((*fmt).cbSize).read_unaligned(),
            )
        };
        let mask = unsafe { ptr::addr_of!(format.dwChannelMask).read_unaligned() };
        let subtype = unsafe { ptr::addr_of!(format.SubFormat).read_unaligned() };
        assert_eq!(tag, WAVE_FORMAT_EXTENSIBLE_TAG);
        assert_eq!(channels, 1);
        assert_eq!(rate, crate::CAPTURE_SAMPLE_RATE);
        assert_eq!(avg_bytes, crate::CAPTURE_SAMPLE_RATE * 4);
        assert_eq!(block_align, BYTES_PER_FRAME as u16);
        assert_eq!(bits, 32);
        assert_eq!(
            cb_size as usize,
            size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()
        );
        assert_eq!(mask, SPEAKER_FRONT_CENTER);
        assert_eq!(subtype, SUBTYPE_IEEE_FLOAT);
    }

    #[test]
    fn decodes_float_packets_without_mix_format_aliasing() {
        let mut bytes = Vec::new();
        for sample in [0.25f32, -0.5, 1.0] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(
            unsafe { decode_packet(bytes.as_ptr(), 3, 0) },
            vec![0.25, -0.5, 1.0]
        );
    }

    #[test]
    fn silent_or_missing_packet_does_not_read_pointer() {
        assert_eq!(
            unsafe { decode_packet(ptr::null(), 4, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) },
            vec![0.0; 4]
        );
        assert_eq!(unsafe { decode_packet(ptr::null(), 2, 0) }, vec![0.0; 2]);
        assert_eq!(
            unsafe { decode_packet(ptr::null(), 0, 0) },
            Vec::<f32>::new()
        );
    }
}
