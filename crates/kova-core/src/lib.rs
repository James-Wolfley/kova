pub mod attachments;
pub mod config;
pub mod guardrail;
pub mod memory;
pub mod models;
pub mod paths;
pub mod providers;
pub mod state;
pub mod vocab;

pub use config::{
    ActiveTarget, AmbientConfig, BrainConfig, BuiltinVoicePreset, CLONE_VOICE_PRESETS, ChatWidth,
    ConfigError, FishPlaybackMode, FishS2Quant, GatekeeperBackend, KOKORO_VOICES, KovaConfig,
    ListeningMode, MAYA1_PRESETS, ModelRef, ORPHEUS_VOICES, OutputMode, OverlayConfig,
    OverlayCorner, QWEN3_SPEAKERS, Qwen3TtsMode, ServerConnection, SessionReusePolicy,
    TranscriptMode, TtsBackendKind, TtsConfig, VocabEntry, VoiceConfig, VoicePersona, WakeWordEngine, delete_token,
    find_voice_preset, kokoro_voice_sid, load_token, save_token,
};
pub use guardrail::{DESTRUCTIVE_CONFIRM_PHRASE, destructive_reason, matches_confirm_phrase};
pub use models::{
    MODEL_CATALOG, ModelArchive, ModelCategory, ModelSourceFile, ModelSpec, find_model_spec,
    inspect_model_catalog, missing_model_ids_for_tts, required_model_ids_for_tts,
};
pub use paths::KovaPaths;
pub use state::{
    ActiveWorker, AmbientDecisionKind, AmbientEvent, ApprovalAction, ApprovalKind, ChatAttachment,
    ChatEntry, ClonedVoiceProfile, ConnectionInventory, ControlRequest, ControlResponse,
    DatasetStats, DownloadState, HealthMap, InventoryAgent, InventoryModel, InventoryProject,
    InventorySession, ModelAssetStatus, ModelDownloadProgress, NativeEngineStatus, PendingApproval,
    RecentTurn, RuntimeSnapshot, SubsystemHealth, TurnRole, VoicePhase, WorkerStatus,
};
pub use vocab::apply_vocabulary;
