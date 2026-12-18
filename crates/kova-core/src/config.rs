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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub echo_cancel: bool,
    pub wake_engine: WakeWordEngine,
    pub wake_phrases: String,
    pub stop_phrases: String,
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
}

impl Default for VoiceConfig {
    fn default() -> Self {
        let models = KovaPaths::resolve().models_dir();
        Self {
            input_device: None,
            output_device: None,
            echo_cancel: false,
            wake_engine: WakeWordEngine::SherpaKws,
            wake_phrases: "Hey Kova, Hey Cova".to_string(),
            stop_phrases: "Stop Kova, Kova stop, Stop talking, Shut up, Quiet, Cancel, Go away Kova, Kova go away, Never mind Kova, Dismiss Kova".to_string(),
            kws_model_dir: models.join("kws"),
            kws_score: 1.5,
            kws_threshold: 0.25,
            wake_word_model: models.join("hey_jarvis_v0.1.onnx"),
            wake_mel_model: models.join("melspectrogram.onnx"),
            wake_embedding_model: models.join("embedding_model.onnx"),
            wake_threshold: 0.5,
            vad_model: models.join("silero_vad.onnx"),
            stt_model_dir: models.join("parakeet"),
            wake_grace_ms: 5_000,
            end_silence_ms: 1_500,
            max_command_ms: 60_000,
            cue_enabled: false,
            cue_volume: 60,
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
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TtsBackendKind {
    #[cfg_attr(windows, default)]
    Kokoro,
    #[cfg_attr(not(windows), default)]
    Orpheus,
    Maya1,
    Qwen3Tts,
    FishS2,
    RemoteOpenAi,
}

impl TtsBackendKind {
    pub const ALL: [Self; 6] = [
        Self::Kokoro,
        Self::Orpheus,
        Self::Maya1,
        Self::Qwen3Tts,
        Self::FishS2,
        Self::RemoteOpenAi,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kokoro => "kokoro",
            Self::Orpheus => "orpheus",
            Self::Maya1 => "maya1",
            Self::Qwen3Tts => "qwen3_tts",
            Self::FishS2 => "fish_s2",
            Self::RemoteOpenAi => "remote_openai",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Kokoro => "Kokoro · CPU only",
            Self::Orpheus => "Orpheus · GPU, ~2.5 GB",
            Self::Maya1 => "Maya1 · High-memory GPU",
            Self::Qwen3Tts => "Qwen3-TTS · High-memory GPU",
            Self::FishS2 => "Fish Audio S2 Pro · High-memory GPU",
            Self::RemoteOpenAi => "Remote · OpenAI-compatible server",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Kokoro => "Kokoro CPU",
            Self::Orpheus => "Orpheus 3B",
            Self::Maya1 => "Maya1 Q8",
            Self::Qwen3Tts => "Qwen3-TTS Q8",
            Self::FishS2 => "Fish S2 Pro",
            Self::RemoteOpenAi => "Remote TTS",
        }
    }

    pub fn supports_cloning(self) -> bool {
        matches!(self, Self::Qwen3Tts | Self::FishS2)
    }

    pub fn supports_expressive_tags(self) -> bool {
        matches!(self, Self::Orpheus | Self::Maya1 | Self::FishS2)
    }

    pub fn skill_name(self) -> &'static str {
        match self {
            Self::Kokoro => "tts-kokoro",
            Self::Orpheus => "tts-orpheus",
            Self::Maya1 => "tts-maya1",
            Self::Qwen3Tts => "tts-qwen3",
            Self::FishS2 => "tts-fish-s2",
            Self::RemoteOpenAi => "tts-kokoro",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "kokoro" | "cpu" | "tier1" | "tier_1" | "low" => Some(Self::Kokoro),
            "orpheus" | "orpheus3b" | "tier2" | "tier_2" | "mid" => Some(Self::Orpheus),
            "maya1" | "maya" => Some(Self::Maya1),
            "qwen3_tts" | "qwen3" | "qwen" | "qwentts" => Some(Self::Qwen3Tts),
            "fish_s2" | "fish" | "s2" | "fish_s2_pro" | "s2pro" => Some(Self::FishS2),
            "remote_openai" | "remote" | "openai" | "server" => Some(Self::RemoteOpenAi),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FishS2Quant {
    Q4KM,
    Q5KM,
    Q6K,
    #[default]
    Q8_0,
}

impl FishS2Quant {
    pub const ALL: [Self; 4] = [Self::Q8_0, Self::Q6K, Self::Q5KM, Self::Q4KM];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Q4KM => "q4_k_m",
            Self::Q5KM => "q5_k_m",
            Self::Q6K => "q6_k",
            Self::Q8_0 => "q8_0",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Q8_0 => "Q8_0 (5.6 GB · Near-Lossless)",
            Self::Q6K => "Q6_K (4.5 GB · Balanced)",
            Self::Q5KM => "Q5_K_M (4.0 GB · Compact)",
            Self::Q4KM => "Q4_K_M (3.6 GB · Smallest)",
        }
    }

    pub fn filename(self) -> &'static str {
        match self {
            Self::Q4KM => "s2-pro-q4_k_m.gguf",
            Self::Q5KM => "s2-pro-q5_k_m.gguf",
            Self::Q6K => "s2-pro-q6_k.gguf",
            Self::Q8_0 => "s2-pro-q8_0.gguf",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "q4" | "q4km" | "q4_k_m" => Some(Self::Q4KM),
            "q5" | "q5km" | "q5_k_m" => Some(Self::Q5KM),
            "q6" | "q6k" | "q6_k" => Some(Self::Q6K),
            "q8" | "q8_0" | "q80" => Some(Self::Q8_0),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FishPlaybackMode {
    /// Synthesize the entire utterance before playing (one-shot WAV, guaranteed zero mid-speech pauses).
    #[default]
    FullUtterance,
    /// Synthesize and play one complete sentence at a time (faster start on long replies, never pauses mid-sentence).
    SentenceBySentence,
    /// Live chunked streaming with a 3-second startup buffer (for GPUs faster than real-time).
    LiveStream,
}

impl FishPlaybackMode {
    pub const ALL: [Self; 3] = [
        Self::FullUtterance,
        Self::SentenceBySentence,
        Self::LiveStream,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::FullUtterance => "full_utterance",
            Self::SentenceBySentence => "sentence_by_sentence",
            Self::LiveStream => "live_stream",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FullUtterance => "Full (No Pauses)",
            Self::SentenceBySentence => "Per Sentence",
            Self::LiveStream => "Live Stream (3s)",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "full" | "full_utterance" | "whole" | "buffer" => Some(Self::FullUtterance),
            "sentence" | "sentences" | "sentence_by_sentence" | "per_sentence" => {
                Some(Self::SentenceBySentence)
            }
            "live" | "stream" | "live_stream" | "streaming" => Some(Self::LiveStream),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Qwen3TtsMode {
    #[default]
    Base,
    CustomVoice,
    VoiceDesign,
}

impl Qwen3TtsMode {
    pub const ALL: [Self; 3] = [Self::Base, Self::CustomVoice, Self::VoiceDesign];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::CustomVoice => "customvoice",
            Self::VoiceDesign => "voicedesign",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Base => "Base · Zero-Shot Voice Cloning",
            Self::CustomVoice => "CustomVoice · Built-In Speakers",
            Self::VoiceDesign => "VoiceDesign · Text Description",
        }
    }

    pub fn talker_filename(self) -> &'static str {
        match self {
            Self::Base => "qwen-talker-1.7b-base-Q8_0.gguf",
            Self::CustomVoice => "qwen-talker-1.7b-customvoice-Q8_0.gguf",
            Self::VoiceDesign => "qwen-talker-1.7b-voicedesign-Q8_0.gguf",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "base" | "clone" | "cloning" => Some(Self::Base),
            "customvoice" | "custom_voice" | "speakers" => Some(Self::CustomVoice),
            "voicedesign" | "voice_design" | "design" => Some(Self::VoiceDesign),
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
    Jarvis,
    Tired,
    Overworked,
    SuperHappy,
    Dramatic,
    Sarcastic,
    Conspiratorial,
    Custom,
}

impl VoicePersona {
    pub const ALL: [Self; 11] = [
        Self::Default,
        Self::Concise,
        Self::Warm,
        Self::Jarvis,
        Self::Tired,
        Self::Overworked,
        Self::SuperHappy,
        Self::Dramatic,
        Self::Sarcastic,
        Self::Conspiratorial,
        Self::Custom,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Concise => "concise",
            Self::Warm => "warm",
            Self::Jarvis => "jarvis",
            Self::Tired => "tired",
            Self::Overworked => "overworked",
            Self::SuperHappy => "super_happy",
            Self::Dramatic => "dramatic",
            Self::Sarcastic => "sarcastic",
            Self::Conspiratorial => "conspiratorial",
            Self::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default · Balanced & Natural",
            Self::Concise => "Useful · Crisp & Direct",
            Self::Warm => "Useful · Warm & Supportive",
            Self::Jarvis => "Useful · Polished Butler (Dry Wit)",
            Self::Tired => "Funny · Barely Awake (Exhausted)",
            Self::Overworked => "Funny · Overworked Dev (Sighing)",
            Self::SuperHappy => "Funny · Aggressively Cheerful",
            Self::Dramatic => "Funny · Overly Dramatic (Movie Trailer)",
            Self::Sarcastic => "Funny · Dry & Sarcastic",
            Self::Conspiratorial => "Funny · Whispering Accomplice",
            Self::Custom => "Custom Persona…",
        }
    }

    pub fn header_summary(self, custom: &str) -> String {
        match self {
            Self::Default => "default".into(),
            Self::Concise => "concise (ultra-brief, direct, zero fluff)".into(),
            Self::Warm => "warm (friendly, encouraging, natural conversational warmth)".into(),
            Self::Jarvis => "jarvis (composed, polite, subtle dry British butler wit)".into(),
            Self::Tired => "tired (groggy, yawning, barely awake on zero sleep, still helpful)".into(),
            Self::Overworked => "overworked (exhausted developer sighing through endless tasks with relatable gallows humor, still gets it done)".into(),
            Self::SuperHappy => "super_happy (wildly enthusiastic, bubbly, giggling, hyped about literally everything)".into(),
            Self::Dramatic => "dramatic (gasps, hushed tension, treats ordinary requests like an epic movie trailer)".into(),
            Self::Sarcastic => "sarcastic (deadpan snark, amused chuckles, playfully roasting while still giving accurate answers)".into(),
            Self::Conspiratorial => "conspiratorial (hushed whispers, secretive accomplice energy like pulling off a heist)".into(),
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
            "jarvis" | "butler" | "polished" => Some(Self::Jarvis),
            "tired" | "sleepy" | "exhausted" | "barely_awake" => Some(Self::Tired),
            "overworked" | "overworked_dev" | "burned_out" | "burnout" => Some(Self::Overworked),
            "super_happy" | "superhappy" | "happy" | "cheerful" | "hyper" => Some(Self::SuperHappy),
            "dramatic" | "overly_dramatic" | "movie_trailer" => Some(Self::Dramatic),
            "sarcastic" | "snarky" | "deadpan" => Some(Self::Sarcastic),
            "conspiratorial" | "whisper" | "secretive" | "accomplice" => Some(Self::Conspiratorial),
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
    pub maya1_voice_description: String,
    pub qwen3_mode: Qwen3TtsMode,
    pub qwen3_speaker: String,
    pub qwen3_instruct: String,
    pub qwen3_language: String,
    pub fish_quant: FishS2Quant,
    pub fish_playback_mode: FishPlaybackMode,
    pub fish_temperature: f32,
    pub fish_top_p: f32,
    pub fish_top_k: u32,
    pub cloned_voice_id: Option<String>,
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
            maya1_voice_description: "Warm, natural, clear American female voice in her late 20s with relaxed conversational pacing".to_string(),
            qwen3_mode: Qwen3TtsMode::Base,
            qwen3_speaker: "vivian".to_string(),
            qwen3_instruct: "Warm, clear, relaxed conversational female voice".to_string(),
            qwen3_language: "English".to_string(),
            fish_quant: FishS2Quant::Q8_0,
            fish_playback_mode: FishPlaybackMode::FullUtterance,
            fish_temperature: 0.60,
            fish_top_p: 0.70,
            fish_top_k: 20,
            cloned_voice_id: Some("preset:elena".to_string()),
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
        self.fish_temperature = self.fish_temperature.clamp(0.2, 1.2);
        self.fish_top_p = self.fish_top_p.clamp(0.3, 1.0);
        self.fish_top_k = self.fish_top_k.clamp(5, 100);
        if self.models_dir.as_os_str().is_empty() {
            self.models_dir = KovaPaths::resolve().models_dir();
        }
        if self
            .cloned_voice_id
            .as_deref()
            .is_some_and(|v| v.trim().is_empty())
        {
            self.cloned_voice_id = None;
        }
    }

    /// Returns the expressive TTS skill name for the active backend (also detecting remote
    /// Fish S2 / Orpheus / Maya1 / Qwen3 models served via `RemoteOpenAi`).
    pub fn active_skill_name(&self) -> &'static str {
        if self.backend != TtsBackendKind::RemoteOpenAi {
            return self.backend.skill_name();
        }
        let m = self.remote_model.trim().to_ascii_lowercase();
        if m.contains("s2") || m.contains("fish") {
            "tts-fish-s2"
        } else if m.contains("maya") {
            "tts-maya1"
        } else if m.contains("orpheus") {
            "tts-orpheus"
        } else if m.contains("qwen") {
            "tts-qwen3"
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

pub const QWEN3_SPEAKERS: &[&str] = &[
    "vivian", "serena", "ryan", "aiden", "uncle_fu", "ono_anna", "sohee", "eric", "dylan",
];

#[derive(Debug, Clone, Copy)]
pub struct BuiltinVoicePreset {
    pub id: &'static str,
    pub slug: &'static str,
    pub label: &'static str,
    pub gender: &'static str,
    pub url: &'static str,
    pub fallback_transcript: &'static str,
}

/// Curated studio-clean Female & Male reference voice presets downloaded on demand
/// into `~/.local/share/kova/voices/presets/` for Fish S2 Pro & Qwen3-TTS Base.
pub const CLONE_VOICE_PRESETS: &[BuiltinVoicePreset] = &[
    BuiltinVoicePreset {
        id: "preset:elena",
        slug: "preset-elena",
        label: "Elena · Female (Warm US)",
        gender: "female",
        url: "https://huggingface.co/kyutai/tts-voices/resolve/main/expresso/ex01-ex02_default_001_channel2_198s.wav",
        fallback_transcript: "",
    },
    BuiltinVoicePreset {
        id: "preset:clara",
        slug: "preset-clara",
        label: "Clara · Female (Crisp US)",
        gender: "female",
        url: "https://huggingface.co/kyutai/tts-voices/resolve/main/expresso/ex01-ex02_enunciated_001_channel2_354s.wav",
        fallback_transcript: "",
    },
    BuiltinVoicePreset {
        id: "preset:alba",
        slug: "preset-alba",
        label: "Alba · Female (Casual UK)",
        gender: "female",
        url: "https://huggingface.co/kyutai/tts-voices/resolve/main/alba-mackenna/casual.wav",
        fallback_transcript: "",
    },
    BuiltinVoicePreset {
        id: "preset:marcus",
        slug: "preset-marcus",
        label: "Marcus · Male (Natural US)",
        gender: "male",
        url: "https://huggingface.co/kyutai/tts-voices/resolve/main/expresso/ex01-ex02_default_001_channel1_168s.wav",
        fallback_transcript: "",
    },
    BuiltinVoicePreset {
        id: "preset:daniel",
        slug: "preset-daniel",
        label: "Daniel · Male (Calm Deep US)",
        gender: "male",
        url: "https://huggingface.co/kyutai/tts-voices/resolve/main/expresso/ex03-ex01_calm_001_channel1_1143s.wav",
        fallback_transcript: "",
    },
    BuiltinVoicePreset {
        id: "preset:freeman",
        slug: "preset-freeman",
        label: "Morgan · Male (Narrator)",
        gender: "male",
        url: "https://raw.githubusercontent.com/ServeurpersoCom/qwentts.cpp/master/examples/freeman.wav",
        fallback_transcript: "I have been told that I have a voice that people like to listen to.",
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

pub const MAYA1_PRESETS: &[(&str, &str)] = &[
    (
        "Warm US Female",
        "Warm, natural, clear American female voice in her late 20s with relaxed conversational pacing",
    ),
    (
        "Calm US Male",
        "Deep, calm, clear American male voice in his early 30s, friendly and conversational",
    ),
    (
        "Crisp UK Female",
        "Crisp, articulate British female voice in her 30s, dry wit and warm natural tone",
    ),
    (
        "Energetic Young Male",
        "Upbeat, clear young American male voice in his 20s with expressive casual delivery",
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ListeningMode {
    #[default]
    WakeWord,
    WakeWordFollowUp,
    AmbientShadow,
    AmbientLive,
}

impl ListeningMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WakeWord => "wake_word",
            Self::WakeWordFollowUp => "wake_word_follow_up",
            Self::AmbientShadow => "ambient_shadow",
            Self::AmbientLive => "ambient_live",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::WakeWord => "Wake word",
            Self::WakeWordFollowUp => "Wake word + follow-ups",
            Self::AmbientShadow => "Ambient testing",
            Self::AmbientLive => "Ambient listening",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::WakeWord => "Wake Word",
            Self::WakeWordFollowUp => "Follow-Up",
            Self::AmbientShadow => "Shadow Dev",
            Self::AmbientLive => "Assistant",
        }
    }

    pub fn is_ambient(self) -> bool {
        matches!(self, Self::AmbientShadow | Self::AmbientLive)
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "wake_word" | "wake" | "wake word" | "wake_word_only" => Some(Self::WakeWord),
            "wake_word_follow_up" | "follow_up" | "followup" | "follow up" => {
                Some(Self::WakeWordFollowUp)
            }
            "ambient_shadow" | "shadow" | "monitor" => Some(Self::AmbientShadow),
            "ambient_live" | "ambient" | "live" | "assistant" | "assistant_mode"
            | "person_beside_me" | "always_on" => Some(Self::AmbientLive),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GatekeeperBackend {
    #[default]
    OpenAiCompatible,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AmbientConfig {
    pub mode: ListeningMode,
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
    pub allow_screen_capture: bool,
    pub allow_clipboard_context: bool,
    pub max_screenshot_width: u32,
    pub speaker_verify_enabled: bool,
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
            mode: ListeningMode::WakeWord,
            address_phrases: "Kova, Hey Kova, Hey Assistant, Assistant".to_string(),
            allow_follow_ups: true,
            follow_up_window_secs: 8,
            conversation_window_secs: 25,
            context_window_secs: 120,
            ambient_end_silence_ms: 1_400,
            ambient_max_turn_secs: 45,
            gate_backend: GatekeeperBackend::OpenAiCompatible,
            transcript_mode: TranscriptMode::Verbatim,
            openai_base_url: String::new(),
            openai_model: String::new(),
            opencode_connection_id: None,
            opencode_model: None,
            confidence_threshold: 0.65,
            capture_speaker_context: false,
            allow_screen_capture: true,
            allow_clipboard_context: true,
            max_screenshot_width: 1920,
            speaker_verify_enabled: false,
            speaker_model: models.join("wespeaker_en_voxceleb_resnet34_LM.onnx"),
            speaker_threshold: 0.25,
            dataset_logging_enabled: true,
            dataset_dir: paths.default_dataset_dir(),
        }
    }
}

impl AmbientConfig {
    pub fn clamp(&mut self) {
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KovaConfig {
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
    pub overlay: OverlayConfig,
    pub vocabulary: Vec<VocabEntry>,
    pub autostart: bool,
}

impl Default for KovaConfig {
    fn default() -> Self {
        Self {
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

impl KovaConfig {
    pub fn load(paths: &KovaPaths) -> Result<Self, ConfigError> {
        let path = paths.config_file();
        if !path.exists() {
            let mut config = Self::default();
            config.panel.setup_pending = true;
            return Ok(config);
        }
        let raw = fs::read_to_string(&path).map_err(|source| ConfigError::Io {
            path: path.clone(),
            source,
        })?;
        let mut cfg: Self = toml::from_str(&raw)?;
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
            ListeningMode::AmbientShadow | ListeningMode::AmbientLive => {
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
