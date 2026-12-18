use thiserror::Error;

#[derive(Debug, Error)]
pub enum VoiceError {
    #[error("model file missing: {0}")]
    MissingModel(String),
    #[error("audio I/O error: {0}")]
    Audio(String),
    #[error("ONNX runtime error: {0}")]
    Onnx(String),
    #[error("STT error: {0}")]
    Stt(String),
    #[error("TTS error: {0}")]
    Tts(String),
    #[error("cancelled")]
    Cancelled,
}
