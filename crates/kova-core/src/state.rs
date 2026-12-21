use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{
    ActiveTarget, KovaConfig, ListeningMode, ModelRef, OutputMode, TtsBackendKind,
};
use crate::models::ModelCategory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VoicePhase {
    #[default]
    Idle,
    Listening,
    Capturing,
    Thinking,
    Speaking,
    Muted,
    Paused,
    Error,
}

impl VoicePhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Listening => "Listening",
            Self::Capturing => "Hearing you",
            Self::Thinking => "Thinking",
            Self::Speaking => "Speaking",
            Self::Muted => "Muted",
            Self::Paused => "Paused",
            Self::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SubsystemHealth {
    pub ok: bool,
    pub detail: String,
}

impl SubsystemHealth {
    pub fn ready(detail: impl Into<String>) -> Self {
        Self {
            ok: true,
            detail: detail.into(),
        }
    }

    pub fn issue(detail: impl Into<String>) -> Self {
        Self {
            ok: false,
            detail: detail.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HealthMap {
    pub voice: SubsystemHealth,
    pub tts: SubsystemHealth,
    pub brain: SubsystemHealth,
    pub mcp: SubsystemHealth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus {
    Running,
    WaitingOnChildren,
    Succeeded,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveWorker {
    pub connection_id: String,
    pub session_id: String,
    pub project_dir: String,
    pub title: String,
    pub status: WorkerStatus,
    pub active_children: usize,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub elapsed_secs: u64,
    #[serde(default)]
    pub progress: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    Permission,
    Form,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: String,
    pub connection_id: String,
    pub session_id: String,
    pub kind: ApprovalKind,
    pub title: String,
    pub detail: String,
    pub destructive_reason: Option<String>,
    pub field_keys: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAction {
    Approve,
    ApproveAlways,
    Deny,
    Answer,
    Abort,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentTurn {
    pub timestamp_ms: u64,
    pub role: TurnRole,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAttachment {
    /// Local cached image path, remote URL, or `data:` URI.
    pub source: String,
    #[serde(default)]
    pub alt: String,
    #[serde(default)]
    pub mime: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatEntry {
    pub id: String,
    pub timestamp_ms: u64,
    pub role: TurnRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub markdown: String,
    #[serde(default)]
    pub attachments: Vec<ChatAttachment>,
    #[serde(default)]
    pub tools_used: Vec<String>,
    #[serde(default)]
    pub spoken: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelAssetStatus {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_model_cat")]
    pub category: ModelCategory,
    pub path: PathBuf,
    pub installed: bool,
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub expected_bytes: u64,
}

fn default_model_cat() -> ModelCategory {
    ModelCategory::CoreVoice
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    Downloading,
    Extracting,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelDownloadProgress {
    pub model_id: String,
    pub label: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub state: DownloadState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InventoryProject {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InventorySession {
    pub id: String,
    pub title: String,
    pub parent_id: Option<String>,
    pub outcome: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InventoryAgent {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InventoryModel {
    pub provider_id: String,
    pub model_id: String,
    pub name: String,
    #[serde(default)]
    pub variants: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_limit: Option<u64>,
    /// OpenCode V2 `Model.Info.capabilities.input`. Empty when the server did not report it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_capabilities: Vec<String>,
}

impl InventoryModel {
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider_id, self.model_id)
    }

    pub fn as_ref(&self, variant: Option<String>) -> ModelRef {
        ModelRef {
            provider_id: self.provider_id.clone(),
            model_id: self.model_id.clone(),
            variant,
        }
    }

    /// Only an explicit `image` input capability permits screenshot and image attachments.
    pub fn supports_image_input(&self) -> bool {
        self.input_capabilities
            .iter()
            .any(|input| input.trim().eq_ignore_ascii_case("image"))
    }

    /// Matches OpenCode V2's effective input window (`min(input, context)` when both are set).
    pub fn effective_input_limit(&self) -> Option<u64> {
        match (
            self.input_limit.filter(|&v| v > 0),
            self.context_limit.filter(|&v| v > 0),
        ) {
            (Some(i), Some(c)) => Some(i.min(c)),
            (Some(i), None) => Some(i),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ConnectionInventory {
    pub connection_id: String,
    pub connected: bool,
    pub last_error: Option<String>,
    pub projects: Vec<InventoryProject>,
    pub sessions: Vec<InventorySession>,
    pub agents: Vec<InventoryAgent>,
    pub models: Vec<InventoryModel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmbientDecisionKind {
    Respond,
    Dismiss,
    Wait,
    Ignore,
    Filtered,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AmbientEvent {
    pub timestamp_ms: u64,
    pub transcript: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted_request: Option<String>,
    #[serde(default)]
    pub transcript_mode: crate::TranscriptMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleaned_request: Option<String>,
    pub decision: AmbientDecisionKind,
    pub confidence: f32,
    pub latency_ms: u64,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_score: Option<f32>,
    #[serde(default)]
    pub forwarded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DatasetStats {
    pub files: usize,
    pub total_rows: u64,
    pub buffered_rows: usize,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Timings {
    pub transcription: Option<u64>,
    pub brain: Option<u64>,
    pub speech: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatTurn {
    pub can_retry: bool,
    pub error: Option<String>,
    pub reverted: bool,
}

/// Complete immutable snapshot shared between the daemon, UI, tray, and `kova ctl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RuntimeSnapshot {
    #[serde(default)]
    pub support_session: u64,
    #[serde(default)]
    pub support_active: bool,
    #[serde(default)]
    pub support_saving: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub assistant_preview: String,
    #[serde(default)]
    pub dictation: crate::dictation::Status,
    #[serde(default)]
    pub memory_version: u64,
    #[serde(default)]
    pub timings: Timings,
    pub config: KovaConfig,
    #[serde(default)]
    pub lifetime_restart_pending: bool,
    pub phase: VoicePhase,
    pub listening: bool,
    pub muted: bool,
    pub models_loaded: bool,
    pub health: HealthMap,
    pub workers: Vec<ActiveWorker>,
    pub approvals: Vec<PendingApproval>,
    pub recent_turns: Vec<RecentTurn>,
    #[serde(default)]
    pub chat: Vec<ChatEntry>,
    #[serde(default)]
    pub chat_turns: std::collections::BTreeMap<String, ChatTurn>,
    #[serde(default)]
    pub revert_pending: bool,
    #[serde(default)]
    pub active_turn_tools: Vec<String>,
    /// Submitted work can outlive the microphone phase that started it.
    #[serde(default)]
    pub brain_pending: bool,
    #[serde(default)]
    pub ambient_events: Vec<AmbientEvent>,
    #[serde(default)]
    pub gatekeeper_unavailable_at_ms: Option<u64>,
    #[serde(default)]
    pub ambient_buffer_count: usize,
    #[serde(default)]
    pub gatekeeper_models: Vec<String>,
    #[serde(default)]
    pub gatekeeper_has_api_key: bool,
    #[serde(default)]
    pub speaker_enrolled: bool,
    #[serde(default)]
    pub speaker_samples: usize,
    #[serde(default)]
    pub speaker_enrolling: bool,
    pub models: Vec<ModelAssetStatus>,
    #[serde(default)]
    pub model_downloads: Vec<ModelDownloadProgress>,
    #[serde(default)]
    pub remote_tts_has_api_key: bool,
    pub inventories: Vec<ConnectionInventory>,
    pub audio_inputs: Vec<String>,
    pub audio_outputs: Vec<String>,
    #[serde(default)]
    pub monitors: Vec<String>,
    #[serde(default)]
    pub overlay_pinned: bool,
    #[serde(default)]
    pub overlay_dismissed: bool,
    #[serde(default)]
    pub preview_overlay: bool,
    #[serde(default)]
    pub overlay_hotkey_error: Option<String>,
    /// Epoch milliseconds until which Kova is actively accepting follow-up replies without
    /// repeating its wake word / name (`None` when the respond window is closed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_until_ms: Option<u64>,
    #[serde(default)]
    pub turn_allow_screen: bool,
    #[serde(default)]
    pub turn_allow_clipboard: bool,
    #[serde(default)]
    pub dataset_stats: DatasetStats,
    /// Latest measured context window occupancy (input + cache read + cache write) of Kova's Brain session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_context_tokens: Option<u64>,
    pub brain_project_ready: bool,
}

#[test]
fn monkey_persona_reaches_chat_and_spoken_turns() {
    use crate::{TtsBackendKind, VoicePersona};
    let mut s = RuntimeSnapshot::default();
    s.config.tts.persona = VoicePersona::MonkeySpeak;
    s.config.output_mode = OutputMode::ChatOnly;
    assert!(s.context_header().contains("[Persona: Monkey Speak"));
    assert!(!s.context_header().contains("[Expressive:"));
    s.config.output_mode = OutputMode::Both;
    s.config.tts.backend = TtsBackendKind::Orpheus;
    s.config.tts.expressive = true;
    assert!(s.context_header().contains("[Persona: Monkey Speak"));
    assert!(s.context_header().contains("[Expressive: on]"));
    s.config.tts.backend = TtsBackendKind::Kokoro;
    assert!(s.context_header().contains("[Expressive: off]"));
    s.config.tts.persona = VoicePersona::Playful;
    for mode in [OutputMode::Both, OutputMode::ChatOnly] {
        s.config.output_mode = mode;
        assert!(s.context_header().contains("[Persona: playful"));
    }
}

#[test]
fn session_settings_do_not_grant_another_turn_access() {
    let mut s = RuntimeSnapshot::default();
    for mode in [OutputMode::ChatOnly, OutputMode::VoiceOnly, OutputMode::Both] {
        s.config.output_mode = mode;
        let header = s.context_header();
        s.turn_allow_screen = !s.turn_allow_screen;
        s.turn_allow_clipboard = !s.turn_allow_clipboard;
        assert_eq!(header, s.context_header());
        assert!(header.contains("start_project"));
        assert!(header.contains("dispatch_task"));
        assert!(!header.contains("Delegate"));
        assert!(header.contains("short standalone tasks"));
        assert!(header.contains("[Delivery:"));
        assert_eq!(header.contains("audio-only summary"), mode == OutputMode::Both);
    }
}

#[test]
fn wake_standby_is_distinct_from_an_active_response() {
    let mut s = RuntimeSnapshot::default();
    s.phase = VoicePhase::Listening;
    for mode in [ListeningMode::WakeWord, ListeningMode::WakeWordFollowUp] {
        s.config.ambient.mode = mode;
        assert_eq!(s.status_label(), "Waiting for wake word");
    }
    s.config.ambient.mode = ListeningMode::AmbientLive;
    assert_eq!(s.status_label(), "Listening");
    s.brain_pending = true;
    assert_eq!(s.status_label(), "Thinking");
    for phase in [VoicePhase::Speaking, VoicePhase::Capturing, VoicePhase::Muted, VoicePhase::Paused] {
        s.phase = phase;
        assert_eq!(s.status_label(), phase.label());
    }
}

impl RuntimeSnapshot {
    // Playback may drain before the Brain finishes. Keep the raw microphone
    // phase for control logic, but don't present that gap as ready for input.
    pub fn status_phase(&self) -> VoicePhase {
        if self.phase == VoicePhase::Listening && self.brain_pending {
            VoicePhase::Thinking
        } else {
            self.phase
        }
    }

    pub fn status_label(&self) -> &'static str {
        match self.status_phase() {
            VoicePhase::Listening if !self.config.ambient.mode.is_ambient() => "Waiting for wake word",
            phase => phase.label(),
        }
    }

    pub fn live_message(&self) -> Option<&str> {
        (self.config.dictation.live_text
            && self.config.dictation.mode != crate::dictation::Mode::Dictation
            && self.phase == VoicePhase::Capturing
            && self.listening && !self.muted && !self.dictation.active
            && !self.assistant_preview.is_empty())
            .then_some(&self.assistant_preview)
    }

    /// Persistent Brain guidance. Do not include permissions granted for one turn.
    pub fn context_header(&self) -> String {
        let t = &self.config.target;
        let conn = t
            .connection_id
            .as_deref()
            .and_then(|id| self.config.connection(id))
            .map(|c| c.name.as_str())
            .or(t.connection_id.as_deref())
            .unwrap_or("none");
        let project = t.project_dir.as_deref().unwrap_or("none");
        let policy = t.session_policy.label();
        let agent = t.agent.as_deref().unwrap_or("default");
        let model = t
            .model
            .as_ref()
            .map(ModelRef::display)
            .unwrap_or_else(|| "default".to_string());
        let expressive =
            if self.config.tts.expressive && self.config.tts.active_skill_name() == "tts-orpheus" {
                "on"
            } else {
                "off"
            };
        let tts_engine = self.config.tts.backend.as_str();
        let tts_skill = self.config.tts.active_skill_name();
        let persona = self
            .config
            .tts
            .persona
            .header_summary(&self.config.tts.custom_persona);
        let output_mode = self.config.output_mode.as_str();
        let screen_ok = self.config.ambient.allow_screen_capture.header();
        let clip_ok = self.config.ambient.allow_clipboard_context.header();
        let session = t.session_id.as_deref().unwrap_or("none");
        let mut header = format!(
            "[OutputMode: {output_mode}] [Target: {conn} | {project} | {agent} | {model}] [SessionPolicy: {policy}] [DefaultSession: {session}] [ScreenCapture: {screen_ok}] [Clipboard: {clip_ok}]"
        );
        // Existing conversations and adopted agents may still have older instructions.
        header.push_str(" For only_when_asked, use a source only when listed in this message's [Kova turn: ...] marker. Never reuse earlier grants.");
        header.push_str(" [Brain role: Do simple short standalone tasks yourself. For projects use ONLY Kova tools. Load kova-projects when available. New project: start_project with the requested lead model. Omit prompt unless the user gave a task. Existing project: dispatch_task or send_to_session. Relay only the user's request. Leave Git, setup and implementation to the project. Never run shell, edit files or launch subagents for projects. Report the tool result or blocker promptly and stop.]");
        header.push_str(match self.config.output_mode {
            OutputMode::Both => " [Delivery: reply once to Chat, then speak a short audio-only summary once. No progress speech. Text-only request: reply only. Retry only missing channels. To clarify, use ask_question alone.]",
            OutputMode::VoiceOnly => " [Delivery: speak once, audio only. No progress speech. For text-only requests use reply instead. To clarify, use ask_question alone.]",
            OutputMode::ChatOnly => " [Delivery: reply once to Chat. Never speak. To clarify, use ask_question alone.]",
        });
        header.push_str(&format!(" [Persona: {persona}]"));
        if self.config.output_mode != OutputMode::ChatOnly {
            header.push_str(&format!(
                " [TtsEngine: {tts_engine} | skill: {tts_skill}] [Expressive: {expressive}]"
            ));
        }
        header
    }
}

/// Commands sent from UI / `kova ctl` / tray to the running Kova daemon over `control.sock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlRequest {
    DiagnosticReport,
    PanelLogs,
    SupportRecording { start: bool },
    DeleteRecording { session: u64 },
    SupportReport { session: u64 },
    AudioLevels,
    ArmSetupCompletion,
    FinishSetup,
    ManagedBrain { action: String, source: Option<String> },
    Provider {
        request_id: u64,
        target: crate::providers::Target,
        action: crate::providers::Action,
    },
    WorkerSession { action: String, args: serde_json::Value },
    Memory { action: crate::memory::MemoryAction },
    GetSnapshot,
    Subscribe,
    SetListening {
        enabled: bool,
    },
    SetMuted {
        muted: bool,
    },
    ToggleMute,
    ListenNow,
    Dictation { action: crate::dictation::Action },
    GetDictations,
    ReadLocal { text: String },
    SetExpressive { enabled: bool },
    SetTarget { target: ActiveTarget },
    UpdateConfig { config: KovaConfig },
    PairServer { name: String, pair_input: String },
    RemoveConnection { connection_id: String },
    InitBrainProject { dir: PathBuf, adopt: bool },
    SetBrainModel { model: Option<ModelRef> },
    NewBrainSession,
    Handoff {
        summary: String,
    },
    PreviewOverlay,
    DeleteDataset,
    CompactBrain,
    RefreshInventory { connection_id: String },
    ReplyApproval {
        approval_id: String,
        action: ApprovalAction,
        answer: Option<String>,
        confirmed_by_ui: bool,
    },
    AbortWorker {
        connection_id: String,
        session_id: String,
    },
    UnloadModels,
    ReloadModels,
    SetAutostart { enabled: bool },
    SpeakTest { text: String },
    StopSpeaking,
    RetryTurn { chat_id: String },
    RevertTurn { chat_id: String },
    UndoRevert,
    SendTextTurn {
        text: String,
        #[serde(default)]
        attach_screen: bool,
        #[serde(default)]
        attach_clipboard: bool,
        #[serde(default)]
        attach_files: Vec<String>,
    },
    SetOutputMode { mode: OutputMode },
    ToggleOverlay,
    DismissOverlay,
    CancelCapture,
    SetOverlayPinned {
        pinned: bool,
    },
    SetOverlayHotkeyStatus {
        #[serde(default)]
        action: String,
        error: Option<String>,
    },
    RefreshMonitors,
    ClearChat,
    RestoreChat {
        entries: Vec<ChatEntry>,
    },
    SetListeningMode {
        mode: ListeningMode,
    },
    SetGatekeeperApiKey {
        api_key: String,
    },
    FetchGatekeeperModels,
    TestGatekeeper,
    EnrollSpeaker,
    CancelSpeakerEnroll,
    ClearSpeaker,
    ClearAmbientLog,
    FlushDataset,
    DownloadModel {
        model_id: String,
    },
    CancelModelDownload {
        model_id: String,
    },
    DeleteModel {
        model_id: String,
    },
    DownloadTtsTierModels {
        backend: TtsBackendKind,
    },
    SetRemoteTtsApiKey {
        api_key: String,
    },
    /// Stop the daemon for maintenance without closing connected windows.
    Quit,
    /// Deliberate Quit from the tray, panel or CLI.
    UserQuit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlResponse {
    /// Final subscription event, never inferred from a lost connection.
    UserQuit,
    AudioLevels { input: f32, output: f32 },
    Dictations { entries: Vec<crate::dictation::Entry> },
    Provider {
        reply: crate::providers::Reply,
        models: Option<Vec<InventoryModel>>,
    },
    Memory { view: crate::memory::MemoryView },
    Ok {
        message: Option<String>,
        snapshot: Option<Box<RuntimeSnapshot>>,
    },
    Snapshot {
        snapshot: Box<RuntimeSnapshot>,
    },
    Error {
        message: String,
    },
}
