//! Independent operational diagnostics and explicitly consented recordings.
use kova_core::{RuntimeSnapshot, VoicePhase};
use kova_voice::support::{Origin, origin};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

// Fixed-size entries only. Never serialize a snapshot, config, raw log line
// or recording trace into this channel, even while recording is active.
const MAX_EVENTS: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    phase: VoicePhase,
    listening: bool,
    muted: bool,
    dictating: bool,
    pending: bool,
    follow_up: bool,
    models_loaded: bool,
    voice_ok: bool,
    tts_ok: bool,
    brain_ok: bool,
    mcp_ok: bool,
    transcription_ms: Option<u64>,
    brain_ms: Option<u64>,
    speech_ms: Option<u64>,
    preview_updates: usize,
    preview_revisions: usize,
    largest_backtrack: usize,
}

impl From<&RuntimeSnapshot> for State {
    fn from(s: &RuntimeSnapshot) -> Self {
        Self {
            phase: s.phase,
            listening: s.listening,
            muted: s.muted,
            dictating: s.dictation.active,
            pending: s.brain_pending,
            follow_up: s.follow_up_until_ms.is_some(),
            models_loaded: s.models_loaded,
            voice_ok: s.health.voice.ok,
            tts_ok: s.health.tts.ok,
            brain_ok: s.health.brain.ok,
            mcp_ok: s.health.mcp.ok,
            transcription_ms: s.timings.transcription,
            brain_ms: s.timings.brain,
            speech_ms: s.timings.speech,
            preview_updates: s.dictation.stats.updates,
            preview_revisions: s.dictation.stats.revisions,
            largest_backtrack: s.dictation.stats.largest_backtrack,
        }
    }
}

// Never attach prompt, reply, provider error, inbox or session strings.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeliveryStep {
    Attempt,
    SlotUnavailable,
    Submitted,
    Confirmed,
    Unconfirmed,
    Rejected,
    Cancelled,
    ChatAttempt,
    QuestionAttempt,
    SpeechAttempt,
    ChatAccepted,
    SpeechAccepted,
    SpeechSuppressed,
    SpeechFailed,
    DuplicateChat,
    DuplicateSpeech,
    DuplicateQuestion,
    LoopInterruptRequested,
    InterruptConfirmed,
    InterruptUnconfirmed,
    Stopped,
    Interrupted,
    IdleRecovered,
    ExecutionSucceeded,
    ExecutionFailed,
    Nudge,
    NudgeFailed,
    DeliveryFailed,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeliveryEvent {
    pub step: DeliveryStep,
    pub nudged: bool,
    pub chat_pending: bool,
    pub speech_pending: bool,
    pub duplicates: u8,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    Delivery(DeliveryEvent),
    State(State),
    Wake,
    WakeExpired,
    CaptureEnded { quiet_ms: Option<u32>, audio_ms: Option<u32> },
    RecognitionFailed,
    GateDecision,
    GateFailed,
    VoiceRejected,
    BargeIn,
    BrainDispatch,
    BrainDelivered,
    BrainCancelled,
    BrainFailed,
    BrainReply,
    SpeechFailed,
    CaptureFailed,
    OutputFailed,
    EchoCancelFailed,
    WakeReloadFailed,
    McpBindFailed,
    OverlayFailed,
    WorkerRetry,
}

impl Event {
    fn from_log(line: &str) -> Option<Self> {
        let body = line.splitn(4, ' ').nth(3)?;
        let metric = |name: &str| {
            body.split_ascii_whitespace()
                .find_map(|word| word.strip_prefix(name)?.parse::<u32>().ok())
        };
        Some(match body {
            "Wake word detected" => Self::Wake,
            "Wake capture expired without detected speech" => Self::WakeExpired,
            s if s == "Voice capture ended" || s.starts_with("Voice capture ended ") => {
                Self::CaptureEnded { quiet_ms: metric("quiet_ms="), audio_ms: metric("audio_ms=") }
            }
            "Parakeet STT error" | "Speech recognition error" => Self::RecognitionFailed,
            "Ambient gate decision" | "Wake Gatekeeper decision" => Self::GateDecision,
            "Gatekeeper model unavailable" | "Ambient gatekeeper error"
            | "Wake Gatekeeper failed, using local controls" => Self::GateFailed,
            "Ambient utterance filtered by voiceprint" => Self::VoiceRejected,
            "Ambient barge-in" => Self::BargeIn,
            "Turn forwarded to Brain" => Self::BrainDispatch,
            "Brain prompt delivered" => Self::BrainDelivered,
            "Brain prompt cancelled" => Self::BrainCancelled,
            "Brain request failed" | "Failed to forward turn to Brain" => Self::BrainFailed,
            s if s == "Brain reply received" || s.starts_with("Brain reply received ") => Self::BrainReply,
            "Speech request failed" => Self::SpeechFailed,
            "Audio capture failed to start" | "WASAPI capture" => Self::CaptureFailed,
            "WASAPI output" => Self::OutputFailed,
            "PipeWire WebRTC AEC failed to start" => Self::EchoCancelFailed,
            "Failed to reload wake engine" => Self::WakeReloadFailed,
            "Failed to bind Kova MCP server" => Self::McpBindFailed,
            "Failed to spawn Kova overlay HUD" => Self::OverlayFailed,
            s if s.starts_with("Worker completion not confirmed, retrying") => Self::WorkerRetry,
            _ => return None,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    elapsed_ms: u64,
    event: Event,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Timeline {
    #[serde(default)]
    skipped: usize,
    events: VecDeque<Entry>,
}

#[derive(Default)]
struct Detailed {
    started: Option<Instant>,
    last: Option<State>,
    timeline: Timeline,
}

impl Detailed {
    fn enable(&mut self, enabled: bool) {
        if !enabled {
            self.started = None;
        } else if self.started.is_none() {
            *self = Self { started: Some(Instant::now()), ..Default::default() };
        }
    }

    fn push(&mut self, event: Event) {
        let Some(started) = self.started else { return };
        if self.timeline.events.len() == MAX_EVENTS {
            self.timeline.events.pop_front();
            self.timeline.skipped = self.timeline.skipped.saturating_add(1);
        }
        self.timeline.events.push_back(Entry {
            elapsed_ms: started.elapsed().as_millis() as u64,
            event,
        });
    }

    fn observe(&mut self, s: &RuntimeSnapshot) {
        self.enable(s.config.ambient.detailed_logging);
        if self.started.is_some() {
            let state = State::from(s);
            if self.last != Some(state) {
                self.push(Event::State(state));
                self.last = Some(state);
            }
        }
    }
}

static DETAILED: LazyLock<Mutex<Detailed>> = LazyLock::new(Mutex::default);

fn detailed_trace() -> std::sync::MutexGuard<'static, Detailed> {
    DETAILED.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn diagnostics() -> Result<String, String> {
    let timeline = detailed_trace().timeline.clone();
    serde_json::to_string(&timeline).map_err(|e| e.to_string())
}

// Rebuild from the closed schema at the IPC boundary. An audio report or
// unrelated response must never be accepted as a diagnostics-only timeline.
pub(crate) fn checked_diagnostics(raw: &str) -> Option<String> {
    let timeline: Timeline = serde_json::from_str(raw).ok()?;
    if timeline.events.len() > MAX_EVENTS {
        return None;
    }
    serde_json::to_string(&timeline).ok()
}

#[derive(Default)]
struct Trace {
    session: u64,
    events: VecDeque<Value>,
    skipped: usize,
    bytes: usize,
    last_state: Value,
    settings: Value,
}

static TRACE: Mutex<Option<Trace>> = Mutex::new(None);

impl Trace {
    fn push(&mut self, kind: &str, data: Value) {
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let event = json!({"unix_ms":unix_ms,"event":kind,"data":data});
        self.bytes += event.to_string().len();
        self.events.push_back(event);
        while self.events.len() > 4096 || self.bytes > 16 * 1024 * 1024 {
            let Some(old) = self.events.pop_front() else {
                break;
            };
            self.bytes -= old.to_string().len();
            self.skipped += 1;
        }
    }
}

fn record(source: Origin, f: impl FnOnce(&mut Trace)) {
    let Some(id) = source.recording() else { return };
    let mut guard = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    // Recheck the original epoch after waiting for the trace lock.
    record_if_current(&mut guard, id, source.recording(), f);
}

fn record_if_current(guard: &mut Option<Trace>, id: u64, current: Option<u64>, f: impl FnOnce(&mut Trace)) {
    if id == 0 || current != Some(id) {
        return;
    }
    if guard.as_ref().is_none_or(|t| t.session != id) {
        *guard = Some(Trace {
            session: id,
            ..Default::default()
        });
    }
    if let Some(t) = guard.as_mut() {
        f(t);
    }
}

pub fn log(line: &str) {
    if let Some(event) = Event::from_log(line) {
        detailed_trace().push(event);
    }
    // Even sanitized per-turn logs (for example, reply lengths) have no
    // originating session. Only include device and model lifecycle messages.
    if infrastructure_log(line) {
        record(origin(), |t| t.push("log", json!(line)));
    }
}

pub(crate) fn delivery(source: Origin, event: DeliveryEvent) {
    detailed_trace().push(Event::Delivery(event));
    // The recording has its own lifetime and consent. Never splice in the
    // global diagnostic buffer, even if logging began during this recording.
    record(source, |t| t.push("delivery", json!(event)));
}

fn infrastructure_log(line: &str) -> bool {
    let Some(message) = line.splitn(4, ' ').nth(3) else { return false };
    matches!(message,
        "Audio capture failed to start" | "PipeWire WebRTC AEC failed to start"
        | "WASAPI capture" | "WASAPI output" | "Failed to reload wake engine"
        | "Sherpa KWS wake engine loaded" | "Speaker verifier loaded"
        | "Failed to start speaker monitor" | "Speaker monitor active"
        | "Kokoro optimized graph unavailable")
}

#[test]
fn uncorrelated_turn_logs_are_excluded() {
    let prefix = "stamp INFO kova:";
    assert!(infrastructure_log(&format!("{prefix} WASAPI capture")));
    for message in ["Brain reply received chars=55", "User voice turn",
        "Ambient gate decision", "Voice capture ended audio_ms=1200"] {
        assert!(!infrastructure_log(&format!("{prefix} {message}")));
    }
}

pub fn text(source: Origin, kind: &str, text: &str) {
    record(source, |t| t.push(kind, json!(text.chars().take(4096).collect::<String>())));
}

fn settings(s: &RuntimeSnapshot) -> Value {
    let c = &s.config;
    let v = &c.voice;
    let a = &c.ambient;
    json!({
        "version":env!("CARGO_PKG_VERSION"), "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
        "brain_model":c.brain.model, "tts":c.tts.backend, "output_mode":c.output_mode,
        "input":v.input_device, "output":v.output_device, "inputs":s.audio_inputs, "outputs":s.audio_outputs,
        "stt":v.stt_model, "processor":v.stt_device, "echo_cancel_requested":v.echo_cancel,
        "wake_engine":v.wake_engine, "phrases":v.wake_phrases, "wake_threshold":v.wake_threshold,
        "kws_threshold":v.kws_threshold, "kws_score":v.kws_score, "wake_grace_ms":v.wake_grace_ms,
        "end_silence_ms":v.end_silence_ms, "max_command_ms":v.max_command_ms,
        "mode":a.mode, "follow_up_secs":c.effective_respond_window_secs(),
        "verify_voice":a.verify_wake_voice, "speaker_threshold":a.speaker_threshold,
        "speaker_enrolled":s.speaker_enrolled, "dictation_mode":c.dictation.mode,
        "mute_assistant":c.mute_speakers_assistant, "pause_assistant":c.pause_media_assistant,
        "mute_dictation":c.mute_speakers_dictation, "pause_dictation":c.pause_media_dictation,
        "models":s.models.iter().map(|m|(&m.id,m.installed)).collect::<Vec<_>>()
    })
}

pub fn observe(s: &RuntimeSnapshot) {
    detailed_trace().observe(s);
    if !s.support_active {
        return;
    }
    // Only allowlisted state and settings survive mute/pause. Text, audio
    // and delivery events still require their original unblocked Origin.
    let Some(stamp) = kova_voice::support::active_metadata() else { return };
    let mut guard = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    if kova_voice::support::active_metadata() != Some(stamp) {
        return;
    }
    record_if_current(&mut guard, s.support_session, Some(stamp.0), |t| {
        let state = json!({
            "phase":s.phase,"status":s.status_label(),"pending":s.brain_pending,
            "listen":s.listening,"muted":s.muted,"dictating":s.dictation.active,
            "follow_up_until":s.follow_up_until_ms,
            "voice":s.health.voice.ok,"tts":s.health.tts.ok,"brain":s.health.brain.ok,"mcp":s.health.mcp.ok
        });
        if t.last_state != state {
            t.push("state", state.clone());
            t.last_state = state;
        }
        let cfg = settings(s);
        if cfg != t.settings {
            t.push("settings", cfg.clone());
            t.settings = cfg;
        }
    });
}

pub fn forget(id: u64) {
    let mut trace = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    if trace.as_ref().is_some_and(|t| t.session == id) {
        *trace = None;
    }
}

pub fn report(id: u64) -> Result<String, String> {
    let guard = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    if !kova_voice::support::finalized(id) {
        return Err("Stop the current test and wait for the recording to finish saving before exporting.".into());
    }
    // Stop can race the first snapshot. Never substitute a prior session or
    // read fresh settings after consent has ended.
    let empty = Trace { session: id, settings: json!({}), ..Default::default() };
    let t = guard.as_ref().filter(|t| t.session == id).unwrap_or(&empty);
    serde_json::to_string(
        &json!({"session":id,"skipped":t.skipped,"settings":t.settings,
        "events":t.events}),
    )
    .map_err(|e| e.to_string())
}

#[test]
fn delivery_events_are_closed_and_scoped_to_one_consent_epoch() {
    let event = DeliveryEvent {
        step: DeliveryStep::DuplicateChat,
        nudged: false,
        chat_pending: false,
        speech_pending: true,
        duplicates: 3,
    };
    let mut detail = Detailed::default();
    detail.push(Event::Delivery(event));
    assert!(detail.timeline.events.is_empty());
    detail.enable(true);
    detail.push(Event::Delivery(event));
    let raw = serde_json::to_string(&detail.timeline).unwrap();
    assert_eq!(checked_diagnostics(&raw).unwrap(), raw);
    assert!(checked_diagnostics(&raw.replace("duplicate_chat", "SECRET")).is_none());
    assert!(checked_diagnostics(&raw.replace("\"step\":", "\"text\":\"SECRET\",\"step\":")).is_none());

    let mut trace = None;
    record_if_current(&mut trace, 1, Some(1), |t| t.push("user", json!("OLD")));
    record_if_current(&mut trace, 2, Some(2), |t| t.push("delivery", json!(event)));
    // A callback crossing a pause loses its epoch even if the session resumes.
    record_if_current(&mut trace, 2, None, |_| panic!("revoked origin"));
    record_if_current(&mut trace, 1, Some(2), |_| panic!("previous session"));
    let trace = trace.unwrap();
    assert_eq!(trace.session, 2);
    assert_eq!(trace.events.len(), 1);
    assert_eq!(trace.events[0]["data"]["step"], "duplicate_chat");
    assert_eq!(trace.events[0]["data"]["duplicates"], 3);
    assert!(!serde_json::to_string(&trace.events).unwrap().contains("OLD"));
}

#[test]
fn detail_is_opt_in_deduplicated_frozen_and_reset() {
    let mut trace = Detailed::default();
    let mut s = RuntimeSnapshot::default();
    s.config.ambient.detailed_logging = false;
    trace.observe(&s);
    trace.push(Event::Wake);
    assert!(trace.timeline.events.is_empty());
    s.config.ambient.detailed_logging = true;
    trace.observe(&s);
    trace.enable(true);
    trace.observe(&s);
    assert_eq!(trace.timeline.events.len(), 1);
    s.timings.transcription = Some(42);
    trace.observe(&s);
    s.phase = VoicePhase::Thinking;
    trace.observe(&s);
    assert_eq!(trace.timeline.events.len(), 3);
    let frozen = serde_json::to_string(&trace.timeline).unwrap();
    assert!(frozen.contains("\"transcription_ms\":42"));
    assert!(frozen.contains("\"phase\":\"thinking\""));
    s.config.ambient.detailed_logging = false;
    trace.observe(&s);
    trace.push(Event::BrainReply);
    assert_eq!(serde_json::to_string(&trace.timeline).unwrap(), frozen);
    trace.enable(true);
    assert!(trace.timeline.events.is_empty());
    for _ in 0..MAX_EVENTS + 2 {
        trace.push(Event::Wake);
    }
    assert_eq!(trace.timeline.events.len(), MAX_EVENTS);
    assert_eq!(trace.timeline.skipped, 2);
    trace.enable(false);
    trace.enable(true);
    assert_eq!(trace.timeline.skipped, 0);
}

#[test]
fn detailed_trace_cannot_include_recording_or_user_strings() {
    let mut trace = Detailed::default();
    let mut s = RuntimeSnapshot::default();
    s.config.ambient.detailed_logging = true;
    s.support_active = true;
    s.support_session = 987654321;
    s.config.brain.session_id = Some("SECRET".into());
    s.config.voice.input_device = Some("SECRET".into());
    s.config.voice.wake_phrases = "SECRET".into();
    s.audio_outputs.push("SECRET".into());
    s.assistant_preview = "SECRET".into();
    s.dictation.preview = "SECRET".into();
    s.dictation.status = "SECRET".into();
    s.overlay_hotkey_error = Some("/home/SECRET".into());
    trace.observe(&s);
    for line in [
        "SECRET INFO SECRET: Wake word detected",
        "SECRET INFO SECRET: Voice capture ended quiet_ms=30 audio_ms=210 SECRET",
        "SECRET INFO SECRET: Brain reply received chars=987654321",
        "SECRET WARN SECRET: unknown SECRET",
    ] {
        if let Some(event) = Event::from_log(line) {
            trace.push(event);
        }
    }
    assert_eq!(trace.timeline.events.len(), 4);
    let raw = serde_json::to_string(&trace.timeline).unwrap();
    assert_eq!(checked_diagnostics(&raw).unwrap(), raw);
    assert!(raw.contains("\"audio_ms\":210"));
    for forbidden in ["SECRET", "987654321", "session", "settings", "unix_ms"] {
        assert!(!raw.contains(forbidden));
    }
    assert!(checked_diagnostics(&raw.replace("\"muted\"", "\"SECRET\"")).is_none());
    assert!(checked_diagnostics(r#"{"events":[{"elapsed_ms":2,"event":"SECRET"}]}"#).is_none());
}

#[test]
fn report_excludes_history_and_connection_details() {
    let mut s = RuntimeSnapshot::default();
    s.config.brain.session_id = Some("private-marker".into());
    s.assistant_preview = "private-marker".into();
    s.config.voice.kws_threshold = 0.375;
    let cfg = settings(&s);
    assert!(!cfg.to_string().contains("private-marker"));
    assert_eq!(cfg["kws_threshold"], 0.375);
    assert!(report(0).is_err());
}
