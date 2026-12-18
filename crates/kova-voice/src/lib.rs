#[cfg(windows)]
mod wasapi;
pub mod capture;
pub mod cue;
pub mod ending;
pub mod engine;
pub mod error;
pub mod http_tts;
pub mod playback;
pub mod preprocess;
pub mod tts;

// Read the voice crate's actual features, including features enabled by downstream builds.
pub const HAS_KOKORO: bool = cfg!(feature = "onnx");
pub const HAS_ORPHEUS: bool = cfg!(feature = "orpheus");
pub const HAS_ORPHEUS_CUDA: bool = cfg!(feature = "orpheus-cuda");

/// Prefer CUDA on dual-backend builds. Never pool memory across devices or APIs.
#[cfg(feature = "orpheus")]
pub fn voice_gpu() -> Option<(String, u64)> {
    use llama_cpp_2::{LlamaBackendDeviceType, list_llama_ggml_backend_devices};
    let device = list_llama_ggml_backend_devices()
        .into_iter()
        .filter(|d| matches!(d.device_type, LlamaBackendDeviceType::Gpu) && d.memory_total > 0)
        .filter(|d| matches!(d.name.as_str(), "CUDA0" | "Vulkan0"))
        .min_by_key(|d| d.name != "CUDA0")?;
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

#[cfg(feature = "orpheus")]
pub mod orpheus;

pub use capture::{CAPTURE_SAMPLE_RATE, list_audio_devices};
pub use cue::{CueKind, PLAYBACK_SAMPLE_RATE, synthesize_cue};
pub use engine::{
    SpeakerEnrollmentReport, VoiceEvent, VoiceHandle, inspect_models, voiceprint_sample_count,
};
pub use error::VoiceError;
pub use http_tts::{find_native_engine, inspect_native_engines};
pub use playback::{AudioSink, PlaybackBuffer};
pub use preprocess::{prepare_for_fish_s2, prepare_for_maya1, prepare_for_speech};
pub use tts::{
    SpeakRequest, StreamingAudioDecoder, StreamingOutputNormalizer, TtsEngine,
    ensure_normalized_wav, normalize_voice_reference, parse_wav_bytes, read_wav_mono_f32,
    resample_linear, write_wav_mono_f32,
};
