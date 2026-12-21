#[cfg(windows)]
mod wasapi;
#[cfg(windows)]
pub use wasapi::{Capture as WasapiCapture, Playback as WasapiPlayback};
mod audio_control;
mod media_control;
pub mod capture;
#[cfg(all(test, unix, feature = "pipewire"))]
mod capture_probe;
pub mod cue;
pub mod ending;
pub mod engine;
pub mod error;
pub mod http_tts;
pub mod playback;
pub mod preprocess;
pub mod support;
pub mod tts;
#[cfg(feature = "onnx")]
mod wake_replay;

// Read the voice crate's actual features, including features enabled by downstream builds.
pub const HAS_KOKORO: bool = cfg!(feature = "onnx");
pub const HAS_ORPHEUS: bool = cfg!(feature = "orpheus");

/// Report only the device used for voice synthesis.
#[cfg(feature = "orpheus")]
pub fn voice_gpu() -> Option<(String, u64)> {
    use llama_cpp_2::{LlamaBackendDeviceType, list_llama_ggml_backend_devices};
    let device = list_llama_ggml_backend_devices()
        .into_iter()
        .filter(|d| matches!(d.device_type, LlamaBackendDeviceType::Gpu) && d.memory_total > 0)
        .find(|d| d.name == "Vulkan0")?;
    Some((device.description, device.memory_total as u64))
}

#[cfg(not(feature = "orpheus"))]
pub fn voice_gpu() -> Option<(String, u64)> {
    None
}

#[cfg(feature = "onnx")]
pub mod kokoro;

#[cfg(feature = "onnx")]
pub mod wake_vad_stt;
#[cfg(feature = "onnx")]
pub mod stt;

#[cfg(feature = "orpheus")]
pub mod orpheus;

pub use capture::{CAPTURE_SAMPLE_RATE, list_audio_devices};
pub use cue::{CueKind, PLAYBACK_SAMPLE_RATE, synthesize_cue};
pub use engine::{
    SpeakerEnrollmentReport, VoiceEvent, VoiceHandle, inspect_models, voiceprint_sample_count,
};
pub use error::VoiceError;
pub use playback::{AudioSink, PlaybackBuffer};
pub use preprocess::prepare_for_speech;
pub use tts::{
    SpeakRequest, StreamingAudioDecoder, StreamingOutputNormalizer, TtsEngine, parse_wav_bytes,
    read_wav_mono_f32, resample_linear, write_wav_mono_f32,
};
#[cfg(feature = "onnx")]
mod commands;
mod dictation;
