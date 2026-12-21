use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::paths::KovaPaths;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize config TOML: {0}")]
    Serialize(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConnection {
    pub id: String,
    pub name: String,
    pub base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider_id: String,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

#[test]
fn deepseek_low_workaround_is_route_specific() {
    let mut model = ModelRef {
        provider_id: "opencode-go".into(),
        model_id: "deepseek-v4.1-flash".into(),
        variant: Some("low".into()),
    };
    assert_eq!(model.effective_variant(), None);
    model.variant = Some("high".into());
    assert_eq!(model.effective_variant().as_deref(), Some("high"));
    model.provider_id = "another-provider".into();
    model.variant = Some("low".into());
    assert_eq!(model.effective_variant().as_deref(), Some("low"));
}

impl ModelRef {
    // The Go catalog advertises low, but this route rejects it with ModelNotFoundError.
    pub fn accepts_variant(provider: &str, model: &str, variant: &str) -> bool {
        !variant.is_empty()
            && !(provider == "opencode-go"
                && model == "deepseek-v4.1-flash"
                && variant.eq_ignore_ascii_case("low"))
    }
    pub fn effective_variant(&self) -> Option<String> {
        self.variant
            .clone()
            .filter(|v| Self::accepts_variant(&self.provider_id, &self.model_id, v))
    }

    pub fn display(&self) -> String {
        match &self.variant {
            Some(v) if !v.is_empty() => format!("{}/{} ({v})", self.provider_id, self.model_id),
            _ => format!("{}/{}", self.provider_id, self.model_id),
        }
    }

    pub fn key(&self) -> String {
        format!("{}/{}", self.provider_id, self.model_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionReusePolicy {
    AlwaysNew,
    #[default]
    NewPerTask,
    AlwaysReuseProject,
}

impl SessionReusePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AlwaysNew => "always_new",
            Self::NewPerTask => "new_per_task",
            Self::AlwaysReuseProject => "always_reuse_project",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AlwaysNew => "Always start new",
            Self::NewPerTask => "Start new for each new task",
            Self::AlwaysReuseProject => "Always reuse same session for the same project",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "always_new" | "always start new" | "new" => Some(Self::AlwaysNew),
            "new_per_task" | "start new for each new task" | "per_task" => Some(Self::NewPerTask),
            "always_reuse_project"
            | "always reuse same session for the same project"
            | "reuse"
            | "reuse_project" => Some(Self::AlwaysReuseProject),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActiveTarget {
    pub connection_id: Option<String>,
    pub project_dir: Option<String>,
    pub session_policy: SessionReusePolicy,
    pub session_id: Option<String>,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrainConfig {
    pub connection_id: Option<String>,
    pub project_dir: PathBuf,
    pub session_id: Option<String>,
    pub agent: String,
    pub model: Option<ModelRef>,
    /// Target maximum context window for Kova's Brain session (`None` = model default, default 64k).
    /// Synced into Kova's project-local `opencode.json` (`compaction.buffer`) and enforced on idle turns.
    pub max_context_tokens: Option<u64>,
    pub mcp_bind: String,
}

impl Default for BrainConfig {
    fn default() -> Self {
        let paths = KovaPaths::resolve();
        Self {
            connection_id: None,
            project_dir: paths.default_brain_project_dir(),
            session_id: None,
            agent: "kova".to_string(),
            model: None,
            max_context_tokens: Some(65_536),
            mcp_bind: "127.0.0.1:4197".to_string(),
        }
    }
}

impl BrainConfig {
    pub fn clamp(&mut self) {
        if let Some(v) = self.max_context_tokens {
            self.max_context_tokens = Some(v.clamp(16_384, 1_000_000));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WakeWordEngine {
    #[default]
    SherpaKws,
    OpenWakeWord,
}

impl WakeWordEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SherpaKws => "sherpa_kws",
            Self::OpenWakeWord => "open_wake_word",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SherpaKws => "Custom Phrase (Sherpa KWS)",
            Self::OpenWakeWord => "openWakeWord (.onnx)",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sherpa_kws" | "kws" | "custom" | "phrase" | "custom_phrase" => Some(Self::SherpaKws),
            "open_wake_word" | "openwakeword" | "onnx" => Some(Self::OpenWakeWord),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    VoiceOnly,
    #[serde(alias = "text_only")]
    ChatOnly,
    #[default]
    #[serde(alias = "voice_and_chat")]
    Both,
}

impl OutputMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VoiceOnly => "voice_only",
            Self::ChatOnly => "chat_only",
            Self::Both => "both",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::VoiceOnly => "Voice Only",
            Self::ChatOnly => "Chat Only",
            Self::Both => "Voice + Chat",
        }
    }

    pub fn speaks_aloud(self) -> bool {
        matches!(self, Self::VoiceOnly | Self::Both)
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "voice_only" | "voice" | "voice only" | "spoken" => Some(Self::VoiceOnly),
            "chat_only" | "chat" | "chat only" | "text_only" | "text" | "text only" | "silent" => {
                Some(Self::ChatOnly)
            }
            "both" | "voice_and_chat" | "voice + chat" | "all" => Some(Self::Both),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ChatWidth {
    Compact,
    #[default]
    Normal,
    Wide,
    Full,
}

impl ChatWidth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Normal => "normal",
            Self::Wide => "wide",
            Self::Full => "full",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact (760 px)",
            Self::Normal => "Normal (960 px)",
            Self::Wide => "Wide (1280 px)",
            Self::Full => "Full Width",
        }
    }

    pub fn max_width_px(self) -> Option<f32> {
        match self {
            Self::Compact => Some(760.0),
            Self::Normal => Some(960.0),
            Self::Wide => Some(1280.0),
            Self::Full => None,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" | "narrow" => Some(Self::Compact),
            "normal" | "default" | "standard" | "medium" => Some(Self::Normal),
            "wide" | "large" => Some(Self::Wide),
            "full" | "full_width" | "full width" | "max" => Some(Self::Full),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OverlayCorner {
    #[default]
    TopRight,
    BottomRight,
    TopLeft,
    BottomLeft,
}

impl OverlayCorner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TopRight => "top_right",
            Self::BottomRight => "bottom_right",
            Self::TopLeft => "top_left",
            Self::BottomLeft => "bottom_left",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::TopRight => "Top Right",
            Self::BottomRight => "Bottom Right",
            Self::TopLeft => "Top Left",
            Self::BottomLeft => "Bottom Left",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "top_right" | "top right" | "tr" => Some(Self::TopRight),
            "bottom_right" | "bottom right" | "br" => Some(Self::BottomRight),
            "top_left" | "top left" | "tl" => Some(Self::TopLeft),
            "bottom_left" | "bottom left" | "bl" => Some(Self::BottomLeft),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub sync_follow_up: bool,
    pub enabled: bool,
    pub always_on: bool,
    pub auto_fade: bool,
    pub fade_secs: u64,
    pub opacity: f32,
    /// `None` = follow cursor monitor; `Some("DP-1")` = pin to that display output name.
    pub monitor: Option<String>,
    pub corner: OverlayCorner,
    pub width: u32,
    pub max_messages: usize,
    /// Optional global shortcut accelerator (canonical Rune format, e.g. `"ctrl+alt+k"` or `"f8"`)
    /// to toggle pinning the HUD overlay on/off.
    #[serde(default)]
    pub toggle_hotkey: Option<String>,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            always_on: false,
            auto_fade: true,
            sync_follow_up: true,
            fade_secs: 15,
            opacity: 0.84,
            monitor: None,
            corner: OverlayCorner::TopRight,
            width: 440,
            max_messages: 3,
            toggle_hotkey: None,
        }
    }
}

impl OverlayConfig {
    pub fn clamp(&mut self) {
        self.fade_secs = self.fade_secs.clamp(3, 120);
        self.opacity = self.opacity.clamp(0.25, 1.0);
        self.width = self.width.clamp(300, 760);
        self.max_messages = self.max_messages.clamp(1, 6);
        if self.monitor.as_deref().is_some_and(|m| m.trim().is_empty()) {
            self.monitor = None;
        }
        if self
            .toggle_hotkey
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            self.toggle_hotkey = None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SttModel {
    #[serde(rename = "parakeet_unified_en")]
    ParakeetUnified,
    #[serde(rename = "nemotron_3_5_asr")]
    Nemotron35,
    ParakeetV2,
    ParakeetV3,
    #[default]
    Sherpa,
}

impl SttModel {
    pub const ALL: [Self; 5] = [
        Self::ParakeetUnified,
        Self::Nemotron35,
        Self::ParakeetV2,
        Self::ParakeetV3,
        Self::Sherpa,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::ParakeetUnified => "parakeet_unified_en",
            Self::Nemotron35 => "nemotron_3_5_asr",
            Self::ParakeetV2 => "parakeet_v2",
            Self::ParakeetV3 => "parakeet_v3",
            Self::Sherpa => "parakeet_stt",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ParakeetUnified => "Parakeet Unified English",
            Self::Nemotron35 => "Nemotron 3.5 ASR",
            Self::ParakeetV2 => "Parakeet v2 · English",
            Self::ParakeetV3 => "Parakeet v3",
            Self::Sherpa => "Parakeet · Sherpa CPU",
        }
    }

    pub const fn available(self) -> bool {
        match self {
            Self::ParakeetUnified
            | Self::Nemotron35
            | Self::ParakeetV2
            | Self::ParakeetV3 => cfg!(all(unix, feature = "transcribe")),
            Self::Sherpa => true,
        }
    }

    /// Recognition model to run in this build. Keep an explicit model when it
    /// is available; a preference saved by another build falls back to Sherpa
    /// without rewriting the persisted choice or its custom model folder.
    pub const fn effective(self) -> Self {
        if self.available() {
            self
        } else {
            Self::Sherpa
        }
    }

    pub const fn fresh_default() -> Self {
        if Self::ParakeetUnified.available() {
            Self::ParakeetUnified
        } else {
            Self::Sherpa
        }
    }
}

#[test]
fn existing_voice_tables_keep_sherpa_until_switched() {
    let old = KovaConfig::parse_file("[voice]\nstt_model_dir = '/custom/asr'").unwrap();
    assert_eq!(old.voice.stt_model, SttModel::Sherpa);
    assert_eq!(old.voice.stt_model_dir, PathBuf::from("/custom/asr"));
    let switched = KovaConfig::parse_file("[voice]\nstt_model = 'parakeet_v3'\nstt_device = 'cpu'").unwrap();
    assert_eq!(switched.voice.stt_model.id(), "parakeet_v3");
    assert_eq!(switched.voice.stt_device, SttDevice::Cpu);
    let unified = KovaConfig::parse_file("[voice]\nstt_model = 'parakeet_unified_en'").unwrap();
    assert_eq!(unified.voice.stt_model, SttModel::ParakeetUnified);
    let nemotron = KovaConfig::parse_file("[voice]\nstt_model = 'nemotron_3_5_asr'").unwrap();
    assert_eq!(nemotron.voice.stt_model, SttModel::Nemotron35);
}

#[test]
fn stt_model_ids_serde_labels_and_fresh_default() {
    assert_eq!(
        SttModel::ALL.map(SttModel::id),
        [
            "parakeet_unified_en",
            "nemotron_3_5_asr",
            "parakeet_v2",
            "parakeet_v3",
            "parakeet_stt",
        ]
    );
    for model in SttModel::ALL {
        let saved = serde_json::to_string(&model).unwrap();
        assert_eq!(serde_json::from_str::<SttModel>(&saved).unwrap(), model);
        if model == SttModel::Sherpa {
            assert_eq!(saved, "\"sherpa\"");
        }
        assert!(!model.label().is_empty());
    }
    assert_eq!(SttModel::default(), SttModel::Sherpa);
    let fresh = KovaConfig::default().voice.stt_model;
    let transcribe = cfg!(all(unix, feature = "transcribe"));
    assert_eq!(fresh, if transcribe { SttModel::ParakeetUnified } else { SttModel::Sherpa });
    for model in SttModel::ALL {
        assert_eq!(model.available(), transcribe || model == SttModel::Sherpa);
        assert_eq!(
            model.effective(),
            if model.available() { model } else { SttModel::Sherpa }
        );
    }
}

#[test]
fn stt_model_roundtrip_keeps_saved_choice_and_custom_folder() {
    for model in SttModel::ALL {
        let mut cfg = KovaConfig::default();
        cfg.voice.stt_model = model;
        cfg.voice.stt_model_dir = PathBuf::from("/custom/asr");
        let raw = toml::to_string_pretty(&cfg).unwrap();
        let parsed = KovaConfig::parse_file(&raw).unwrap();
        assert_eq!(parsed.voice.stt_model, model);
        assert_eq!(parsed.voice.stt_model_dir, PathBuf::from("/custom/asr"));
        assert_eq!(parsed.voice.stt_model.effective(), model.effective());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SttDevice {
    #[default]
    Auto,
    Cpu,
    Vulkan,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    // Existing voice tables predate model selection and already have Sherpa installed.
    #[serde(default)]
    pub stt_model: SttModel,
    pub stt_device: SttDevice,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub echo_cancel: bool,
    pub wake_engine: WakeWordEngine,
    pub wake_phrases: String,
    pub stop_phrases: String,
    pub finish_phrases: String,
    pub kws_model_dir: PathBuf,
    pub kws_score: f32,
    pub kws_threshold: f32,
    pub wake_word_model: PathBuf,
    pub wake_mel_model: PathBuf,
    pub wake_embedding_model: PathBuf,
    pub wake_threshold: f32,
    pub vad_model: PathBuf,
    pub stt_model_dir: PathBuf,
    pub wake_grace_ms: u64,
    pub end_silence_ms: u64,
    pub max_command_ms: u64,
    pub cue_enabled: bool,
    pub cue_volume: u8,
    pub microphone_level: u16,
    pub speech_volume: u8,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        let models = KovaPaths::resolve().models_dir();
        Self {
            input_device: None,
            output_device: None,
            echo_cancel: true,
            wake_engine: WakeWordEngine::SherpaKws,
            wake_phrases: "Hey Kova, Hey Cova".to_string(),
            stop_phrases: "Stop Kova, Go away Kova".to_string(),
            finish_phrases: "I'm done Kova".to_string(),
            kws_model_dir: models.join("kws"),
            kws_score: 1.5,
            kws_threshold: 0.25,
            wake_word_model: models.join("hey_jarvis_v0.1.onnx"),
            wake_mel_model: models.join("melspectrogram.onnx"),
            wake_embedding_model: models.join("embedding_model.onnx"),
            wake_threshold: 0.5,
            vad_model: models.join("silero_vad.onnx"),
            stt_model_dir: models.join("parakeet"),
            stt_model: SttModel::fresh_default(),
            stt_device: SttDevice::Auto,
            wake_grace_ms: 5_000,
            end_silence_ms: 1_500,
            max_command_ms: 60_000,
            cue_enabled: true,
            cue_volume: 60,
            microphone_level: 100,
            speech_volume: 100,
        }
    }
}

impl VoiceConfig {
    pub fn clamp(&mut self) {
        self.kws_score = self.kws_score.clamp(0.1, 5.0);
        self.kws_threshold = self.kws_threshold.clamp(0.05, 0.95);
        self.wake_threshold = self.wake_threshold.clamp(0.1, 0.95);
        self.wake_grace_ms = self.wake_grace_ms.clamp(1_000, 15_000);
        self.end_silence_ms = self.end_silence_ms.clamp(300, 5_000);
        self.max_command_ms = self.max_command_ms.clamp(10_000, 180_000);
        self.cue_volume = self.cue_volume.min(100);
        self.microphone_level = self.microphone_level.clamp(25, 400);
        self.speech_volume = self.speech_volume.min(150);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TtsBackendKind {
    #[cfg_attr(windows, default)]
    Kokoro,
    #[cfg_attr(not(windows), default)]
    Orpheus,
    RemoteOpenAi,
}

impl TtsBackendKind {
    pub const ALL: [Self; 3] = [Self::Kokoro, Self::Orpheus, Self::RemoteOpenAi];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kokoro => "kokoro",
            Self::Orpheus => "orpheus",
            Self::RemoteOpenAi => "remote_openai",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Kokoro => "Kokoro · Fast replies",
            Self::Orpheus => "Orpheus · Expressive speech",
            Self::RemoteOpenAi => "Remote · OpenAI-compatible server",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Kokoro => "Kokoro",
            Self::Orpheus => "Orpheus 3B",
            Self::RemoteOpenAi => "Remote TTS",
        }
    }

    pub fn supports_expressive_tags(self) -> bool {
        self == Self::Orpheus
    }

    pub fn skill_name(self) -> &'static str {
        match self {
            Self::Kokoro => "tts-kokoro",
            Self::Orpheus => "tts-orpheus",
            Self::RemoteOpenAi => "tts-kokoro",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "kokoro" | "cpu" | "tier1" | "tier_1" | "low" => Some(Self::Kokoro),
            "orpheus" | "orpheus3b" | "tier2" | "tier_2" | "mid" => Some(Self::Orpheus),
            "remote_openai" | "remote" | "openai" | "server" => Some(Self::RemoteOpenAi),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VoicePersona {
    #[default]
    Default,
    Concise,
    Warm,
    Playful,
    Jarvis,
    Tired,
    Overworked,
    SuperHappy,
    Dramatic,
    Sarcastic,
    Conspiratorial,
    MonkeySpeak,
    Custom,
}

impl VoicePersona {
    /// Choices offered for new selections in settings, onboarding and MCP.
    pub const PRESETS: [Self; 5] = [
        Self::Default,
        Self::Concise,
        Self::Warm,
        Self::Playful,
        Self::Custom,
    ];
    /// Every serialized variant, including legacy personalities kept for existing configs.
    pub const ALL: [Self; 13] = [
        Self::Default,
        Self::Concise,
        Self::Warm,
        Self::Playful,
        Self::Jarvis,
        Self::Tired,
        Self::Overworked,
        Self::SuperHappy,
        Self::Dramatic,
        Self::Sarcastic,
        Self::Conspiratorial,
        Self::MonkeySpeak,
        Self::Custom,
    ];

    /// Offered choices, plus the current saved personality when it is a legacy value so it stays visible and selectable.
    pub fn choices(current: Self) -> Vec<Self> {
        let mut choices = Self::PRESETS.to_vec();
        if !choices.contains(&current) {
            choices.push(current);
        }
        choices
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Concise => "concise",
            Self::Warm => "warm",
            Self::Playful => "playful",
            Self::Jarvis => "jarvis",
            Self::Tired => "tired",
            Self::Overworked => "overworked",
            Self::SuperHappy => "super_happy",
            Self::Dramatic => "dramatic",
            Self::Sarcastic => "sarcastic",
            Self::Conspiratorial => "conspiratorial",
            Self::MonkeySpeak => "monkey_speak",
            Self::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Concise => "Concise",
            Self::Warm => "Warm",
            Self::Playful => "Playful",
            Self::Jarvis => "Useful · Polished Butler (Dry Wit)",
            Self::Tired => "Funny · Barely Awake (Exhausted)",
            Self::Overworked => "Funny · Overworked Dev (Sighing)",
            Self::SuperHappy => "Funny · Aggressively Cheerful",
            Self::Dramatic => "Funny · Overly Dramatic (Movie Trailer)",
            Self::Sarcastic => "Funny · Dry & Sarcastic",
            Self::Conspiratorial => "Funny · Whispering Accomplice",
            Self::MonkeySpeak => "Monkey Speak",
            Self::Custom => "Custom",
        }
    }

    pub fn header_summary(self, custom: &str) -> String {
        match self {
            Self::Default => "default".into(),
            Self::Concise => "concise (ultra-brief, direct, zero fluff)".into(),
            Self::Warm => "warm (friendly, encouraging, natural conversational warmth)".into(),
            Self::Playful => "playful (lighthearted, fun, upbeat, and gently witty while staying accurate)".into(),
            Self::Jarvis => "jarvis (composed, polite, subtle dry British butler wit)".into(),
            Self::Tired => "tired (groggy, yawning, barely awake on zero sleep, still helpful)".into(),
            Self::Overworked => "overworked (exhausted developer sighing through endless tasks with relatable gallows humor, still gets it done)".into(),
            Self::SuperHappy => "super_happy (wildly enthusiastic, bubbly, giggling, hyped about literally everything)".into(),
            Self::Dramatic => "dramatic (gasps, hushed tension, treats ordinary requests like an epic movie trailer)".into(),
            Self::Sarcastic => "sarcastic (deadpan snark, amused chuckles, playfully roasting while still giving accurate answers)".into(),
            Self::Conspiratorial => "conspiratorial (hushed whispers, secretive accomplice energy like pulling off a heist)".into(),
            Self::MonkeySpeak => "Monkey Speak: talk to the user as if they are a tiny monkey. Be unhinged, affectionate and absurdly excited. Use short jungle metaphors and occasional ook-ooks. Keep instructions accurate and code literal.".into(),
            Self::Custom => {
                let c = custom.trim();
                if c.is_empty() {
                    "default".into()
                } else {
                    format!("custom ({c})")
                }
            }
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "default" | "normal" | "neutral" | "none" => Some(Self::Default),
            "concise" | "direct" | "brief" | "crisp" => Some(Self::Concise),
            "warm" | "friendly" | "supportive" => Some(Self::Warm),
            "playful" | "fun" | "lighthearted" | "upbeat" => Some(Self::Playful),
            "jarvis" | "butler" | "polished" => Some(Self::Jarvis),
            "tired" | "sleepy" | "exhausted" | "barely_awake" => Some(Self::Tired),
            "overworked" | "overworked_dev" | "burned_out" | "burnout" => Some(Self::Overworked),
            "super_happy" | "superhappy" | "happy" | "cheerful" | "hyper" => Some(Self::SuperHappy),
            "dramatic" | "overly_dramatic" | "movie_trailer" => Some(Self::Dramatic),
            "sarcastic" | "snarky" | "deadpan" => Some(Self::Sarcastic),
            "conspiratorial" | "whisper" | "secretive" | "accomplice" => Some(Self::Conspiratorial),
            "monkey_speak" | "monkey speak" => Some(Self::MonkeySpeak),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    pub backend: TtsBackendKind,
    pub models_dir: PathBuf,
    pub orpheus_gguf: PathBuf,
    pub snac_model: PathBuf,
    pub voice: String,
    pub expressive: bool,
    pub persona: VoicePersona,
    pub custom_persona: String,
    pub kokoro_voice: String,
    pub kokoro_speed: f32,
    pub remote_base_url: String,
    pub remote_model: String,
    pub remote_voice: String,
    /// Server voice ID to display name. The active ID remains in remote_voice.
    pub remote_voices: std::collections::BTreeMap<String, String>,
    pub remote_format: String,
    pub remote_speed: f32,
}

impl Default for TtsConfig {
    fn default() -> Self {
        let models = KovaPaths::resolve().models_dir();
        Self {
            backend: TtsBackendKind::default(),
            models_dir: models.clone(),
            orpheus_gguf: models.join("orpheus-3b-q4_k_m.gguf"),
            snac_model: models.join("snac.onnx"),
            voice: "tara".to_string(),
            expressive: false,
            persona: VoicePersona::Default,
            custom_persona: String::new(),
            kokoro_voice: "af_heart".to_string(),
            kokoro_speed: 1.0,
            remote_base_url: String::new(),
            remote_model: "tts-1".to_string(),
            remote_voice: "alloy".to_string(),
            remote_voices: Default::default(),
            remote_format: "pcm".to_string(),
            remote_speed: 1.0,
        }
    }
}

impl TtsConfig {
    pub fn remote_voice_choices(&self) -> std::collections::BTreeMap<String, String> {
        let mut voices = self.remote_voices.clone();
        voices.entry(self.remote_voice.clone()).or_insert_with(|| self.remote_voice.clone());
        voices
    }

    pub fn clamp(&mut self) {
        if self.remote_voice.trim().is_empty() {
            self.remote_voice = "alloy".into();
        }
        self.kokoro_speed = self.kokoro_speed.clamp(0.5, 2.0);
        self.remote_speed = self.remote_speed.clamp(0.5, 2.0);
        if self.models_dir.as_os_str().is_empty() {
            self.models_dir = KovaPaths::resolve().models_dir();
        }
    }

    pub fn active_skill_name(&self) -> &'static str {
        if self.backend != TtsBackendKind::RemoteOpenAi {
            return self.backend.skill_name();
        }
        let m = self.remote_model.trim().to_ascii_lowercase();
        if m.contains("orpheus") {
            "tts-orpheus"
        } else {
            "tts-kokoro"
        }
    }
}

pub const ORPHEUS_VOICES: &[&str] = &["tara", "leah", "jess", "leo", "dan", "mia", "zac", "zoe"];

/// Curated English voices from `kokoro-multi-lang-v1_0` (`voices.bin` speaker IDs).
pub const KOKORO_VOICES: &[(i32, &str, &str)] = &[
    (3, "af_heart", "Heart (US Female)"),
    (0, "af_alloy", "Alloy (US Female)"),
    (1, "af_aoede", "Aoede (US Female)"),
    (2, "af_bella", "Bella (US Female)"),
    (4, "af_jessica", "Jessica (US Female)"),
    (5, "af_kore", "Kore (US Female)"),
    (6, "af_nicole", "Nicole (US Female)"),
    (7, "af_nova", "Nova (US Female)"),
    (8, "af_river", "River (US Female)"),
    (9, "af_sarah", "Sarah (US Female)"),
    (10, "af_sky", "Sky (US Female)"),
    (11, "am_adam", "Adam (US Male)"),
    (12, "am_echo", "Echo (US Male)"),
    (13, "am_eric", "Eric (US Male)"),
    (14, "am_fenrir", "Fenrir (US Male)"),
    (15, "am_liam", "Liam (US Male)"),
    (16, "am_michael", "Michael (US Male)"),
    (17, "am_onyx", "Onyx (US Male)"),
    (20, "bf_alice", "Alice (UK Female)"),
    (21, "bf_emma", "Emma (UK Female)"),
    (22, "bf_isabella", "Isabella (UK Female)"),
    (23, "bf_lily", "Lily (UK Female)"),
    (24, "bm_daniel", "Daniel (UK Male)"),
    (25, "bm_fable", "Fable (UK Male)"),
    (26, "bm_george", "George (UK Male)"),
    (27, "bm_lewis", "Lewis (UK Male)"),
];

pub fn kokoro_voice_sid(name: &str) -> i32 {
    KOKORO_VOICES
        .iter()
        .find(|(_, id, _)| id.eq_ignore_ascii_case(name.trim()))
        .map(|(sid, _, _)| *sid)
        .unwrap_or(3)
}

#[derive(Debug, Clone, Copy)]
pub struct BuiltinVoicePreset {
    pub id: &'static str,
    pub slug: &'static str,
    pub label: &'static str,
    pub gender: &'static str,
}

/// Recognize locally saved references from earlier versions.
pub const CLONE_VOICE_PRESETS: &[BuiltinVoicePreset] = &[
    BuiltinVoicePreset {
        id: "preset:elena",
        slug: "preset-elena",
        label: "Elena · Female (Warm US)",
        gender: "female",
    },
    BuiltinVoicePreset {
        id: "preset:clara",
        slug: "preset-clara",
        label: "Clara · Female (Crisp US)",
        gender: "female",
    },
    BuiltinVoicePreset {
        id: "preset:alba",
        slug: "preset-alba",
        label: "Alba · Female (Casual UK)",
        gender: "female",
    },
    BuiltinVoicePreset {
        id: "preset:marcus",
        slug: "preset-marcus",
        label: "Marcus · Male (Natural US)",
        gender: "male",
    },
    BuiltinVoicePreset {
        id: "preset:daniel",
        slug: "preset-daniel",
        label: "Daniel · Male (Calm Deep US)",
        gender: "male",
    },
    BuiltinVoicePreset {
        id: "preset:freeman",
        slug: "preset-freeman",
        label: "Morgan · Male (Narrator)",
        gender: "male",
    },
];

pub fn find_voice_preset(id: &str) -> Option<&'static BuiltinVoicePreset> {
    let clean = id.trim();
    CLONE_VOICE_PRESETS.iter().find(|p| {
        p.id.eq_ignore_ascii_case(clean)
            || p.slug.eq_ignore_ascii_case(clean)
            || p.id
                .strip_prefix("preset:")
                .is_some_and(|short| short.eq_ignore_ascii_case(clean))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ListeningMode {
    #[default]
    WakeWord,
    WakeWordFollowUp,
    #[serde(alias = "ambient_shadow")]
    AmbientLive,
}

impl ListeningMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WakeWord => "wake_word",
            Self::WakeWordFollowUp => "wake_word_follow_up",
            Self::AmbientLive => "ambient_live",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::WakeWord => "Wake word",
            Self::WakeWordFollowUp => "Wake word + follow-ups",
            Self::AmbientLive => "Always-on assistant",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::WakeWord => "Wake Word",
            Self::WakeWordFollowUp => "Follow-Up",
            Self::AmbientLive => "Always-on",
        }
    }

    pub fn is_ambient(self) -> bool {
        self == Self::AmbientLive
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "wake_word" | "wake" | "wake word" | "wake_word_only" => Some(Self::WakeWord),
            "wake_word_follow_up" | "follow_up" | "followup" | "follow up" => {
                Some(Self::WakeWordFollowUp)
            }
            "always-on assistant" | "ambient_live" | "ambient" | "live" | "assistant" | "assistant_mode"
            | "person_beside_me" | "always_on" => Some(Self::AmbientLive),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GatekeeperBackend {
    OpenAiCompatible,
    #[default]
    OpenCode,
    HeuristicsOnly,
}

impl GatekeeperBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai_compatible",
            Self::OpenCode => "opencode",
            Self::HeuristicsOnly => "heuristics_only",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => {
                "OpenAI-Compatible Server (vLLM / llama.cpp / Ollama / Cloud)"
            }
            Self::OpenCode => "OpenCode Server Model",
            Self::HeuristicsOnly => "Local Heuristics Only (Zero LLM)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "OpenAI-Compatible",
            Self::OpenCode => "OpenCode Model",
            Self::HeuristicsOnly => "Heuristics Only",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai_compatible" | "openai" | "local" | "vllm" | "llama" | "ollama" => {
                Some(Self::OpenAiCompatible)
            }
            "opencode" | "open_code" => Some(Self::OpenCode),
            "heuristics_only" | "heuristics" | "none" | "offline" => Some(Self::HeuristicsOnly),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptMode {
    #[default]
    Verbatim,
    Cleaned,
}

impl TranscriptMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Verbatim => "Verbatim",
            Self::Cleaned => "Cleaned",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextAccess {
    Never,
    OnlyWhenAsked,
    AnyTime,
}

impl ContextAccess {
    // Older configs stored a boolean. Enabling capture never implied standing consent.
    fn read<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Setting {
            Legacy(bool),
            Policy(ContextAccess),
        }
        Ok(match Setting::deserialize(d)? {
            Setting::Legacy(false) => Self::Never,
            Setting::Legacy(true) => Self::OnlyWhenAsked,
            Setting::Policy(policy) => policy,
        })
    }

    pub fn allows(self, requested: bool) -> bool {
        self == Self::AnyTime || (requested && self == Self::OnlyWhenAsked)
    }

    pub fn header(self) -> &'static str {
        match self {
            Self::Never => "off",
            Self::AnyTime => "on_demand",
            Self::OnlyWhenAsked => "only_when_asked",
        }
    }
}

#[test]
fn context_access_migration_and_permissions() {
    use ContextAccess::*;
    let old: AmbientConfig = toml::from_str(
        "allow_screen_capture = false\nallow_clipboard_context = true",
    ).unwrap();
    assert_eq!(old.allow_screen_capture, Never);
    assert_eq!(old.allow_clipboard_context, OnlyWhenAsked);
    for (policy, plain, asked) in [(Never, false, false), (OnlyWhenAsked, false, true), (AnyTime, true, true)] {
        assert_eq!(policy.allows(false), plain);
        assert_eq!(policy.allows(true), asked);
        let cfg = AmbientConfig { allow_screen_capture: policy, ..Default::default() };
        let saved = toml::to_string(&cfg).unwrap();
        let loaded: AmbientConfig = toml::from_str(&saved).unwrap();
        assert_eq!(loaded.allow_screen_capture, policy);
        assert_eq!(loaded.allow_clipboard_context, OnlyWhenAsked);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AmbientConfig {
    pub mode: ListeningMode,
    pub diagnostics_enabled: bool,
    // The older activity switch defaulted to true. It cannot imply consent
    // for a new technical trace on upgrade.
    pub detailed_logging: bool,
    pub record_activity: bool,
    pub wake_replay: bool,
    pub address_phrases: String,
    pub allow_follow_ups: bool,
    pub follow_up_window_secs: u64,
    pub conversation_window_secs: u64,
    pub context_window_secs: u64,
    pub ambient_end_silence_ms: u64,
    pub ambient_max_turn_secs: u64,
    pub gate_backend: GatekeeperBackend,
    pub transcript_mode: TranscriptMode,
    pub openai_base_url: String,
    pub openai_model: String,
    pub opencode_connection_id: Option<String>,
    pub opencode_model: Option<ModelRef>,
    pub confidence_threshold: f32,
    pub capture_speaker_context: bool,
    #[serde(deserialize_with = "ContextAccess::read")]
    pub allow_screen_capture: ContextAccess,
    #[serde(deserialize_with = "ContextAccess::read")]
    pub allow_clipboard_context: ContextAccess,
    pub max_screenshot_width: u32,
    pub speaker_verify_enabled: bool,
    pub verify_wake_voice: bool,
    pub speaker_model: PathBuf,
    pub speaker_threshold: f32,
    pub dataset_logging_enabled: bool,
    pub dataset_dir: PathBuf,
}

impl Default for AmbientConfig {
    fn default() -> Self {
        let paths = KovaPaths::resolve();
        let models = paths.models_dir();
        Self {
            diagnostics_enabled: false,
            detailed_logging: false,
            record_activity: false,
            wake_replay: false,
            mode: ListeningMode::WakeWord,
            address_phrases: "Kova, Hey Kova, Hey Assistant, Assistant".to_string(),
            allow_follow_ups: true,
            follow_up_window_secs: 8,
            conversation_window_secs: 25,
            context_window_secs: 120,
            ambient_end_silence_ms: 1_400,
            ambient_max_turn_secs: 45,
            gate_backend: GatekeeperBackend::default(),
            transcript_mode: TranscriptMode::Verbatim,
            openai_base_url: String::new(),
            openai_model: String::new(),
            opencode_connection_id: None,
            opencode_model: None,
            confidence_threshold: 0.65,
            capture_speaker_context: false,
            allow_screen_capture: ContextAccess::OnlyWhenAsked,
            allow_clipboard_context: ContextAccess::OnlyWhenAsked,
            max_screenshot_width: 1920,
            speaker_verify_enabled: false,
            verify_wake_voice: false,
            speaker_model: models.join("wespeaker_en_voxceleb_resnet34_LM.onnx"),
            speaker_threshold: 0.25,
            dataset_logging_enabled: false,
            dataset_dir: paths.default_dataset_dir(),
        }
    }
}

#[test]
fn new_profiles_do_not_record_diagnostic_data() {
    let old: AmbientConfig = toml::from_str("diagnostics_enabled = true").unwrap();
    assert!(!old.detailed_logging);
    for cfg in [AmbientConfig::default(), toml::from_str("").unwrap()] {
        assert!(!cfg.diagnostics_enabled);
        assert!(!cfg.record_activity);
        assert!(!cfg.dataset_logging_enabled);
        assert!(!cfg.wake_replay);
    }
}

#[test]
fn diagnostics_preserve_mode_and_recording_choices() {
    let mut cfg: AmbientConfig = toml::from_str("mode = 'ambient_shadow'\nquiet_testing = true\nspeaker_verify_enabled = true").unwrap();
    cfg.clamp();
    assert_eq!(cfg.mode, ListeningMode::AmbientLive);
    assert!(cfg.verify_wake_voice);
    assert!(!toml::to_string(&cfg).unwrap().contains("quiet_testing"));
    cfg.dataset_logging_enabled = true;
    cfg.wake_replay = true;
    for mode in [ListeningMode::WakeWord, ListeningMode::WakeWordFollowUp, ListeningMode::AmbientLive] {
        cfg.mode = mode;
        cfg.record_activity = false;
        for enabled in [false, true] {
            cfg.diagnostics_enabled = enabled;
            cfg.clamp();
            assert_eq!(cfg.mode, mode);
            assert_eq!(cfg.save_dataset(), enabled);
            assert_eq!(cfg.save_wake_replay(), enabled);
            assert!(!cfg.record_activity);
        }
    }
}

impl AmbientConfig {
    pub fn save_dataset(&self) -> bool {
        self.diagnostics_enabled && self.dataset_logging_enabled
    }

    pub fn save_wake_replay(&self) -> bool {
        self.diagnostics_enabled && self.wake_replay
    }

    pub fn clamp(&mut self) {
        // Preserve protection when upgrading a profile with either filter on.
        self.speaker_verify_enabled |= self.verify_wake_voice;
        self.verify_wake_voice = self.speaker_verify_enabled;
        self.follow_up_window_secs = self.follow_up_window_secs.clamp(3, 120);
        self.conversation_window_secs = self.conversation_window_secs.clamp(5, 120);
        self.context_window_secs = self.context_window_secs.clamp(30, 300);
        self.ambient_end_silence_ms = self.ambient_end_silence_ms.clamp(600, 3_500);
        self.ambient_max_turn_secs = self.ambient_max_turn_secs.clamp(15, 90);
        self.confidence_threshold = self.confidence_threshold.clamp(0.30, 0.95);
        self.speaker_threshold = self.speaker_threshold.clamp(0.10, 0.85);
        self.max_screenshot_width = self.max_screenshot_width.clamp(640, 3840);
        if self.dataset_dir.as_os_str().is_empty() {
            self.dataset_dir = KovaPaths::resolve().default_dataset_dir();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VocabEntry {
    pub term: String,
    #[serde(default)]
    pub sounds_like: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelPreferences {
    pub color_mode: String,
    pub theme: String,
    pub custom_theme: String,
    pub accent: String,
    pub text_scale: f32,
    pub reduced_motion: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub labs_compact_tasks: bool,
    pub favorites: Vec<String>,
    pub recent_models: Vec<String>,
    pub shortcuts: std::collections::BTreeMap<String, String>,
    pub setup_pending: bool,
    pub foreground_only: bool,
}

impl Default for PanelPreferences {
    fn default() -> Self {
        Self {
            color_mode: "System".into(),
            theme: "OpenCode".into(),
            custom_theme: String::new(),
            accent: String::new(),
            text_scale: 1.0,
            reduced_motion: false,
            labs_compact_tasks: false,
            favorites: vec![],
            recent_models: vec![],
            shortcuts: Default::default(),
            setup_pending: false,
            foreground_only: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KovaConfig {
    pub project_routing: bool,
    pub dictation: crate::dictation::Settings,
    pub panel: PanelPreferences,
    pub connections: Vec<ServerConnection>,
    pub brain: BrainConfig,
    /// Saved destination for an explicit switch between managed and paired modes.
    pub inactive_brain: Option<BrainConfig>,
    pub target: ActiveTarget,
    pub voice: VoiceConfig,
    pub ambient: AmbientConfig,
    pub tts: TtsConfig,
    pub output_mode: OutputMode,
    pub chat_width: ChatWidth,
    pub show_tool_summary: bool,
    /// Mute other audio while the assistant is capturing speech.
    #[serde(default)]
    pub mute_speakers_assistant: bool,
    /// Mute other audio while recording dictation.
    #[serde(default)]
    pub mute_speakers_dictation: bool,
    /// Pause media playback while the assistant is capturing speech.
    #[serde(default)]
    pub pause_media_assistant: bool,
    /// Pause media playback while recording dictation.
    #[serde(default)]
    pub pause_media_dictation: bool,
    pub overlay: OverlayConfig,
    pub vocabulary: Vec<VocabEntry>,
    pub autostart: bool,
}

impl Default for KovaConfig {
    fn default() -> Self {
        Self {
            // Existing installations retain their worker tools.
            project_routing: true,
            dictation: Default::default(),
            connections: Vec::new(),
            panel: PanelPreferences::default(),
            brain: BrainConfig::default(),
            inactive_brain: None,
            target: ActiveTarget::default(),
            voice: VoiceConfig::default(),
            ambient: AmbientConfig::default(),
            tts: TtsConfig::default(),
            output_mode: OutputMode::Both,
            chat_width: ChatWidth::Normal,
            show_tool_summary: true,
            mute_speakers_assistant: false,
            mute_speakers_dictation: false,
            pause_media_assistant: false,
            pause_media_dictation: false,
            overlay: OverlayConfig::default(),
            vocabulary: vec![
                VocabEntry {
                    term: "Kova".to_string(),
                    sounds_like: vec![
                        "covid".to_string(),
                        "cova".to_string(),
                        "koba".to_string(),
                        "cobra".to_string(),
                    ],
                },
                VocabEntry {
                    term: "OpenCode".to_string(),
                    sounds_like: vec!["open code".to_string(), "opencoat".to_string()],
                },
            ],
            autostart: false,
        }
    }
}

#[test]
fn listening_defaults_respect_saved_choices() {
    let fresh = KovaConfig::default().voice;
    assert!(fresh.cue_enabled && fresh.echo_cancel);
    for cue in [true, false] {
        for echo in [true, false] {
            let raw = format!("[voice]\ncue_enabled = {cue}\necho_cancel = {echo}");
            let saved = KovaConfig::parse_file(&raw).unwrap().voice;
            assert_eq!((saved.cue_enabled, saved.echo_cancel), (cue, echo));
        }
    }
}

#[test]
fn speaker_mute_and_media_pause_options_default_false_and_round_trip_independently() {
    let legacy = KovaConfig::parse_file("[voice]\ncue_enabled = true").unwrap();
    assert!(
        !legacy.mute_speakers_assistant
            && !legacy.mute_speakers_dictation
            && !legacy.pause_media_assistant
            && !legacy.pause_media_dictation
    );
    for (assistant, dictation, pause_assistant, pause_dictation) in [
        (true, false, false, false),
        (false, true, false, false),
        (true, true, false, false),
        (false, false, true, false),
        (false, false, false, true),
        (false, false, true, true),
        (true, true, true, true),
    ] {
        let raw = format!(
            "mute_speakers_assistant = {assistant}\nmute_speakers_dictation = {dictation}\n\
             pause_media_assistant = {pause_assistant}\npause_media_dictation = {pause_dictation}"
        );
        let saved = KovaConfig::parse_file(&raw).unwrap();
        assert_eq!(
            (
                saved.mute_speakers_assistant,
                saved.mute_speakers_dictation,
                saved.pause_media_assistant,
                saved.pause_media_dictation,
            ),
            (assistant, dictation, pause_assistant, pause_dictation)
        );
        let encoded = toml::to_string_pretty(&saved).unwrap();
        let reloaded = KovaConfig::parse_file(&encoded).unwrap();
        assert_eq!(
            (
                reloaded.mute_speakers_assistant,
                reloaded.mute_speakers_dictation,
                reloaded.pause_media_assistant,
                reloaded.pause_media_dictation,
            ),
            (assistant, dictation, pause_assistant, pause_dictation)
        );
    }
}

#[test]
fn gatekeeper_follows_brain_unless_configured() {
    let cfg = KovaConfig::default();
    assert_eq!(cfg.ambient.gate_backend, GatekeeperBackend::OpenCode);
    assert!(cfg.ambient.opencode_connection_id.is_none());
    assert!(cfg.ambient.opencode_model.is_none());
    let saved = KovaConfig::parse_file("[ambient]\ngate_backend='open_ai_compatible'").unwrap();
    assert_eq!(saved.ambient.gate_backend, GatekeeperBackend::OpenAiCompatible);
}

#[test]
fn removed_voice_engines_require_a_new_choice_without_losing_settings() {
    for old in ["maya1", "qwen3_tts", "fish_s2"] {
        let raw = format!("[tts]\nbackend = '{old}'\nvoice = 'leah'\nqwen3_mode = 'base'");
        let cfg = KovaConfig::parse_file(&raw).unwrap();
        assert_eq!(cfg.output_mode, OutputMode::ChatOnly);
        assert!(cfg.panel.setup_pending);
        assert_eq!(cfg.tts.voice, "leah");
        assert!(TtsBackendKind::parse(old).is_none());
    }
    assert!(KovaConfig::parse_file("[tts]\nbackend = 'typo'").is_err());
}

impl KovaConfig {
    pub fn gatekeeper_active(&self) -> bool {
        self.ambient.mode.is_ambient() && self.dictation.mode != crate::dictation::Mode::Dictation
    }

    pub fn set_models_folder(&mut self, root: PathBuf) {
        self.voice.kws_model_dir = root.join("kws");
        self.voice.wake_word_model = root.join("hey_jarvis_v0.1.onnx");
        self.voice.wake_mel_model = root.join("melspectrogram.onnx");
        self.voice.wake_embedding_model = root.join("embedding_model.onnx");
        self.voice.vad_model = root.join("silero_vad.onnx");
        self.voice.stt_model_dir = root.join("parakeet");
        self.ambient.speaker_model = root.join("wespeaker_en_voxceleb_resnet34_LM.onnx");
        self.tts.orpheus_gguf = root.join("orpheus-3b-q4_k_m.gguf");
        self.tts.snac_model = root.join("snac.onnx");
        self.tts.models_dir = root;
    }

    pub fn make_portable(&mut self, paths: &KovaPaths) {
        self.autostart = false;
        self.panel.foreground_only = true;
        self.set_models_folder(paths.models_dir());
        self.ambient.dataset_dir = paths.default_dataset_dir();
        for brain in std::iter::once(&mut self.brain).chain(self.inactive_brain.iter_mut()) {
            brain.project_dir = if brain.connection_id.as_deref() == Some("@managed") {
                paths.data_dir.join("managed/assistant")
            } else {
                paths.default_brain_project_dir()
            };
        }
    }
    pub fn parse_file(raw: &str) -> Result<Self, toml::de::Error> {
        match toml::from_str(raw) {
            Ok(cfg) => Ok(cfg),
            Err(err) => {
                // Keep existing settings usable without speaking in a replacement voice.
                let mut value: toml::Value = toml::from_str(raw)?;
                let Some(tts) = value.get_mut("tts").and_then(toml::Value::as_table_mut) else {
                    return Err(err);
                };
                if !matches!(
                    tts.get("backend").and_then(toml::Value::as_str),
                    Some("maya1" | "qwen3_tts" | "fish_s2")
                ) {
                    return Err(err);
                }
                tts.remove("backend");
                let mut cfg: Self = value.try_into()?;
                cfg.output_mode = OutputMode::ChatOnly;
                cfg.panel.setup_pending = true;
                Ok(cfg)
            }
        }
    }

    pub fn load(paths: &KovaPaths) -> Result<Self, ConfigError> {
        let path = paths.config_file();
        if !path.exists() {
            let mut config = Self::default();
            config.panel.setup_pending = true;
            if paths.is_portable() {
                config.make_portable(paths);
            }
            return Ok(config);
        }
        let raw = fs::read_to_string(&path).map_err(|source| ConfigError::Io {
            path: path.clone(),
            source,
        })?;
        let mut cfg = Self::parse_file(&raw)?;
        // Only migrate the exact shipped list. Empty and custom lists are deliberate.
        if cfg.voice.stop_phrases == "Stop Kova, Kova stop, Stop talking, Shut up, Quiet, Cancel, Go away Kova, Kova go away, Never mind Kova, Dismiss Kova" {
            cfg.voice.stop_phrases = VoiceConfig::default().stop_phrases;
        }
        if paths.is_portable() {
            cfg.make_portable(paths);
        }
        for model in [
            &mut cfg.brain.model,
            &mut cfg.target.model,
            &mut cfg.ambient.opencode_model,
        ]
        .into_iter()
        .flatten()
        {
            model.variant = model.effective_variant();
        }
        cfg.brain.clamp();
        cfg.voice.clamp();
        cfg.ambient.clamp();
        cfg.tts.clamp();
        cfg.overlay.clamp();
        Ok(cfg)
    }

    pub fn save(&self, paths: &KovaPaths) -> Result<(), ConfigError> {
        let mut normalized = self.clone();
        normalized.brain.clamp();
        normalized.voice.clamp();
        normalized.ambient.clamp();
        normalized.tts.clamp();
        normalized.overlay.clamp();
        let path = paths.config_file();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let body = toml::to_string_pretty(&normalized)?;
        atomic_write(&path, body.as_bytes(), None)
    }

    /// True when the HUD overlay auto-fade timer is active and governs the follow-up respond window.
    pub fn overlay_ties_respond_window(&self) -> bool {
        self.overlay.enabled
            && self.overlay.auto_fade
            && !self.overlay.always_on
            && self.overlay.sync_follow_up
    }

    /// True when Kova listens for follow-up replies without repeating its name after responding.
    pub fn follow_up_enabled(&self) -> bool {
        match self.ambient.mode {
            ListeningMode::WakeWord => false,
            ListeningMode::WakeWordFollowUp => true,
            ListeningMode::AmbientLive => {
                self.ambient.allow_follow_ups
            }
        }
    }

    /// Unified follow-up / respond window duration in seconds.
    /// When the overlay is enabled with auto-fade (and not Always On), the respond window is tied
    /// directly to `overlay.fade_secs` so the overlay fades out right as you can no longer respond.
    pub fn effective_respond_window_secs(&self) -> u64 {
        if self.overlay_ties_respond_window() {
            self.overlay.fade_secs.clamp(3, 120)
        } else if self.ambient.mode == ListeningMode::WakeWordFollowUp {
            self.ambient.follow_up_window_secs.clamp(3, 120)
        } else {
            self.ambient.conversation_window_secs.clamp(5, 120)
        }
    }

    pub fn connection(&self, id: &str) -> Option<&ServerConnection> {
        self.connections.iter().find(|c| c.id == id)
    }

    pub fn upsert_connection(&mut self, conn: ServerConnection) {
        if let Some(existing) = self.connections.iter_mut().find(|c| c.id == conn.id) {
            *existing = conn;
        } else {
            let is_first = self.connections.is_empty();
            let id = conn.id.clone();
            self.connections.push(conn);
            if is_first {
                if self.brain.connection_id.is_none() {
                    self.brain.connection_id = Some(id.clone());
                }
                if self.target.connection_id.is_none() {
                    self.target.connection_id = Some(id);
                }
            }
        }
    }

    pub fn remove_connection(&mut self, id: &str) {
        if let Some(saved) = self.inactive_brain.as_mut()
            && saved.connection_id.as_deref() == Some(id)
        {
            saved.connection_id = None;
            saved.session_id = None;
            saved.model = None;
        }
        self.connections.retain(|c| c.id != id);
        if self.brain.connection_id.as_deref() == Some(id) {
            self.brain.connection_id = self.connections.first().map(|c| c.id.clone());
            self.brain.session_id = None;
        }
        if self.target.connection_id.as_deref() == Some(id) {
            self.target.connection_id = self.connections.first().map(|c| c.id.clone());
            self.target.project_dir = None;
            self.target.session_id = None;
        }
    }
}

/// Store a pairing token in an owner-only `0600` file.
pub fn save_token(paths: &KovaPaths, connection_id: &str, token: &str) -> Result<(), ConfigError> {
    let dir = paths.tokens_dir();
    fs::create_dir_all(&dir).map_err(|source| ConfigError::Io {
        path: dir.clone(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let path = paths.token_file(connection_id);
    atomic_write(&path, token.trim().as_bytes(), Some(0o600))
}

pub fn load_token(paths: &KovaPaths, connection_id: &str) -> Result<Option<String>, ConfigError> {
    let path = paths.token_file(connection_id);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path).map_err(|source| ConfigError::Io {
        path: path.clone(),
        source,
    })?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed))
    }
}

pub fn delete_token(paths: &KovaPaths, connection_id: &str) -> Result<(), ConfigError> {
    let path = paths.token_file(connection_id);
    if path.exists() {
        fs::remove_file(&path).map_err(|source| ConfigError::Io { path, source })?;
    }
    Ok(())
}

fn atomic_write(path: &Path, data: &[u8], unix_mode: Option<u32>) -> Result<(), ConfigError> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data).map_err(|source| ConfigError::Io {
        path: tmp.clone(),
        source,
    })?;
    #[cfg(unix)]
    if let Some(mode) = unix_mode {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)).map_err(|source| {
            ConfigError::Io {
                path: tmp.clone(),
                source,
            }
        })?;
    }
    #[cfg(not(unix))]
    let _ = unix_mode;
    fs::rename(&tmp, path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}
