mod entry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kova_core::{
    ChatEntry, ControlRequest, ControlResponse, KovaPaths, OutputMode, OverlayConfig,
    OverlayCorner, RuntimeSnapshot, TurnRole, VoicePhase,
};
use rune::{
    Align, App, AppHandle, AppSpec, ColorScheme, Cx, Display, DisplayId, DisplayTarget, El, Image,
    ImageCache, KeyPolicy, OverlayHandle, OverlayInput, OverlayLevel, OverlayOptions,
    OverlayPlacement, OverlaySpec, RunOptions, ScreenEdge, ScrollSpec, Shortcut, ShortcutError,
    ShortcutId, WindowSpec, col, el, row, text,
};
use rune_kit::Kit;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{debug, info, warn};

use crate::context_capture;
use crate::ui::{build_entry_markdown, format_tool_summary, phase_color};

const OVERLAY_MARGIN: f32 = 16.0;
const FALLBACK_CANVAS_HEIGHT: f32 = 1000.0;
const CARD_CHROME_HEIGHT: f32 = 58.0;
const ENTRY_GAP: f32 = 12.0;
const PILL_MIN_WIDTH: f32 = 168.0;
const ENTER_DURATION_SECS: f32 = 0.18;
const EXPAND_WIDTH_SECS: f32 = 0.24;
const EXPAND_HEIGHT_DELAY_SECS: f32 = 0.18;
const EXPAND_HEIGHT_SECS: f32 = 0.36;
const PILL_EXIT_FADE_MS: u64 = 600;
const QUICK_EXIT_FADE_MS: u64 = 280;
const FADE_OUT_SECS: f32 = 3.0;
const FADE_OUT_DURATION: Duration = Duration::from_secs(3);

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn smoothstep_down(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    (1.0 - x * x * (3.0 - 2.0 * x)).clamp(0.0, 1.0)
}

fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayVisualMode {
    Hidden,
    Pill,
    ModelWarning,
    Chat,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayPresentation {
    pub mode: OverlayVisualMode,
    /// Composite layer alpha multiplier (`1.0` = full configured opacity, `0.0` = transparent).
    pub alpha: f32,
    /// Stage 1 width expansion progress (`0.0` = compact pill width, `1.0` = full configured width).
    pub expand_width: f32,
    /// Stage 2 height pull-down progress (`0.0` = header bar only, `1.0` = full chat height).
    pub expand_height: f32,
    /// True while Kova's follow-up respond window is open and waiting for a nameless reply.
    pub waiting_for_response: bool,
    /// True while any animation (pop-in, width grow, height pull-down, or 3s fade-out) is active.
    pub animating: bool,
}

impl OverlayPresentation {
    pub const HIDDEN: Self = Self {
        mode: OverlayVisualMode::Hidden,
        alpha: 0.0,
        expand_width: 0.0,
        expand_height: 0.0,
        waiting_for_response: false,
        animating: false,
    };
}

/// Pure, clock-injected visibility, staged expand, and auto-fade state machine for the HUD overlay.
///
/// Choreography:
/// 1. Hidden -> Pill: immediate 180ms smooth pop-in as a compact top-corner status pill the moment
///    a message is sent to Kova's Brain (`Thinking` / `Capturing`).
/// 2. Pill (or Hidden) -> Chat:
///    - Stage 1 (0..240ms): grows horizontally from pill width out to full configured width.
///    - Stage 2 (180..540ms): pulls content downward from 0 to full measured height so the bottom
///      text travels down cleanly with the expanding card edge.
/// 3. Hold at full configured opacity for `fade_secs` once idle.
/// 4. Fade-out smoothly from 100% -> 0% over 3 seconds, then hide completely (no lingering pill).
#[derive(Debug, Default)]
pub struct OverlayController {
    read_until: Option<Instant>,
    initialized: bool,
    last_chat_id: Option<String>,
    last_assistant_id: Option<String>,
    last_pinned: bool,
    showing_chat_for_reply: bool,
    fade_deadline: Option<Instant>,
    last_follow_up_until_ms: Option<u64>,
    follow_up_deadline: Option<Instant>,
    was_tied_to_follow_up: bool,
    last_mode: Option<OverlayVisualMode>,
    last_alpha: f32,
    last_expand_w: f32,
    last_expand_h: f32,
    enter_started_at: Option<Instant>,
    expand_started_at: Option<Instant>,
    /// Active smooth fade-out for Pill completion or manual hotkey dismiss:
    /// `(mode, started_at, duration, start_alpha, ew, eh)`.
    exit_fade: Option<(OverlayVisualMode, Instant, Duration, f32, f32, f32)>,
}

impl OverlayController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sync(&mut self, snap: &RuntimeSnapshot, now: Instant) -> OverlayPresentation {
        self.sync_at(snap, now, current_epoch_ms())
    }

    pub fn sync_at(
        &mut self,
        snap: &RuntimeSnapshot,
        now: Instant,
        now_epoch_ms: u64,
    ) -> OverlayPresentation {
        let cfg = &snap.config.overlay;
        if !cfg.enabled && !snap.overlay_pinned {
            self.showing_chat_for_reply = false;
            self.fade_deadline = None;
            self.last_follow_up_until_ms = None;
            self.follow_up_deadline = None;
            self.was_tied_to_follow_up = false;
            self.last_pinned = snap.overlay_pinned;
            self.last_mode = Some(OverlayVisualMode::Hidden);
            self.last_alpha = 0.0;
            self.enter_started_at = None;
            self.expand_started_at = None;
            self.exit_fade = None;
            return OverlayPresentation::HIDDEN;
        }

        // A transient warning is independent of the last chat's dismissal and fade.
        if !snap.dictation.active
            && snap
                .gatekeeper_unavailable_at_ms
                .is_some_and(|at| now_epoch_ms >= at && now_epoch_ms - at < 8_000)
        {
            return OverlayPresentation {
                mode: OverlayVisualMode::ModelWarning,
                alpha: 1.0,
                expand_width: 1.0,
                expand_height: 1.0,
                waiting_for_response: false,
                animating: false,
            };
        }
        let notice = snap.chat.last().is_some_and(is_overlay_notice);
        // Show only the notice in Voice Only, never the preceding conversation.
        let voice_only = snap.config.output_mode == OutputMode::VoiceOnly && !notice;
        let latest_chat_id = snap.chat.last().map(|e| e.id.as_str());
        let latest_assistant_id = snap
            .chat
            .iter()
            .rev()
            .find(|e| e.role == TurnRole::Assistant)
            .map(|e| e.id.as_str());
        let fade_dur = Duration::from_secs(cfg.fade_secs.clamp(3, 120));

        if snap.overlay_dismissed {
            // Consume the old reply even if it arrived between overlay refreshes.
            *self = Self {
                initialized: true,
                last_chat_id: latest_chat_id.map(str::to_owned),
                last_assistant_id: latest_assistant_id.map(str::to_owned),
                ..Self::default()
            };
            return OverlayPresentation::HIDDEN;
        }

        let mut unpinned_now = false;
        if !self.initialized {
            self.initialized = true;
            self.last_chat_id = latest_chat_id.map(str::to_string);
            self.last_assistant_id = latest_assistant_id.map(str::to_string);
            self.last_pinned = snap.overlay_pinned;
        } else {
            // Explicit hotkey turn-off clears any transient chat display (and triggers smooth exit fade).
            if self.last_pinned && !snap.overlay_pinned {
                self.showing_chat_for_reply = false;
                self.fade_deadline = None;
                unpinned_now = true;
            }
            self.last_pinned = snap.overlay_pinned;

            // Chat cleared -> drop transient display.
            if snap.chat.is_empty() && self.last_chat_id.is_some() {
                self.last_chat_id = None;
                self.last_assistant_id = None;
                self.showing_chat_for_reply = false;
                self.fade_deadline = None;
                self.follow_up_deadline = None;
                self.was_tied_to_follow_up = false;
            } else {
                let new_notice = notice && latest_chat_id != self.last_chat_id.as_deref();
                if new_notice
                    || (latest_assistant_id.is_some()
                        && latest_assistant_id != self.last_assistant_id.as_deref()
                        && !voice_only)
                {
                    self.showing_chat_for_reply = true;
                    self.fade_deadline = cfg.auto_fade.then(|| now + fade_dur);
                }
                self.last_chat_id = latest_chat_id.map(str::to_string);
                self.last_assistant_id = latest_assistant_id.map(str::to_string);
            }
        }

        // Switching to Voice Only while an unpinned reply card is showing drops back to pill-only.
        if voice_only && !snap.overlay_pinned && !cfg.always_on {
            self.showing_chat_for_reply = false;
            self.fade_deadline = None;
        }

        // Synchronize live follow-up respond window deadline from the daemon into monotonic `Instant`.
        let mut follow_up_closed_early = false;
        let follow_up = if cfg.sync_follow_up || voice_only {
            snap.follow_up_until_ms
        } else {
            None
        };
        if follow_up != self.last_follow_up_until_ms {
            let had_open = self.follow_up_deadline.is_some();
            self.last_follow_up_until_ms = follow_up;
            match follow_up {
                Some(until_ms) if until_ms > now_epoch_ms => {
                    let deadline = now + Duration::from_millis(until_ms - now_epoch_ms);
                    self.follow_up_deadline = Some(deadline);
                    self.was_tied_to_follow_up = true;
                    if !voice_only && self.showing_chat_for_reply && cfg.auto_fade {
                        self.fade_deadline = Some(deadline);
                    }
                }
                _ => {
                    self.follow_up_deadline = None;
                    if had_open {
                        follow_up_closed_early = true;
                    }
                }
            }
        }

        let is_active = snap.brain_pending
            || matches!(
                snap.phase,
                VoicePhase::Capturing | VoicePhase::Thinking | VoicePhase::Speaking
            );
        let waiting_for_response = !is_active
            && self
                .follow_up_deadline
                .is_some_and(|deadline| now < deadline);

        let mut completed_auto_fade = false;
        let combined = snap.overlay_pinned
            || cfg.always_on
            || (!voice_only
                && (self.showing_chat_for_reply
                    || snap.brain_pending
                    || snap.phase == VoicePhase::Thinking));
        let (mode, fade_alpha, fading_out) = if snap.dictation.active && combined {
            self.fade_deadline = cfg.auto_fade.then(|| now + fade_dur);
            (OverlayVisualMode::Chat, 1.0, false)
        } else if snap.dictation.active {
            (OverlayVisualMode::Pill, 1.0, false)
        } else if snap.live_message().is_some()
            || (!voice_only
                && (snap.phase == VoicePhase::Thinking || snap.brain_pending)
                && snap.chat.last().is_some_and(|e| e.role == TurnRole::User))
        {
            (OverlayVisualMode::Chat, 1.0, false)
        } else if snap.overlay_pinned || cfg.always_on {
            // 1. Pinned via hotkey or Always On: stays in Chat indefinitely at full opacity.
            self.fade_deadline = None;
            (OverlayVisualMode::Chat, 1.0_f32, false)
        } else if is_active {
            // 2. Active voice/thinking/speaking turn.
            self.was_tied_to_follow_up = false;
            if !voice_only && self.showing_chat_for_reply {
                if cfg.auto_fade {
                    self.fade_deadline = Some(now + fade_dur);
                }
                (OverlayVisualMode::Chat, 1.0_f32, false)
            } else {
                (OverlayVisualMode::Pill, 1.0_f32, false)
            }
        } else if voice_only {
            // 3a. Voice Only idle: hold Pill in "Waiting for response…" while the respond window
            // is open, then fade smoothly to 0 over 3s the moment you can no longer respond.
            if let Some(deadline) = self.follow_up_deadline {
                if now < deadline {
                    (OverlayVisualMode::Pill, 1.0_f32, false)
                } else {
                    let fade_end = deadline + FADE_OUT_DURATION;
                    if now >= fade_end {
                        self.follow_up_deadline = None;
                        self.was_tied_to_follow_up = false;
                        completed_auto_fade = true;
                        (OverlayVisualMode::Hidden, 0.0_f32, false)
                    } else {
                        let t = now.duration_since(deadline).as_secs_f32() / FADE_OUT_SECS;
                        (OverlayVisualMode::Pill, smoothstep_down(t), true)
                    }
                }
            } else {
                (OverlayVisualMode::Hidden, 0.0_f32, false)
            }
        } else if self.showing_chat_for_reply {
            // 3b. Idle after reply (Chat / Both): tied to the follow-up respond window when open
            // (or `fade_secs` when follow-ups are off), then fades smoothly to 0 over 3s.
            if cfg.auto_fade {
                if follow_up_closed_early && self.was_tied_to_follow_up {
                    self.fade_deadline = Some(now);
                    self.was_tied_to_follow_up = false;
                }
                let deadline = if let Some(fu_deadline) = self.follow_up_deadline {
                    self.fade_deadline = Some(fu_deadline);
                    fu_deadline
                } else {
                    let d = match self.fade_deadline {
                        Some(existing) => existing.min(now + fade_dur),
                        None => now + fade_dur,
                    };
                    self.fade_deadline = Some(d);
                    d
                };
                let deadline = self
                    .read_until
                    .map_or(deadline, |until| deadline.max(until));
                if now < deadline {
                    (OverlayVisualMode::Chat, 1.0_f32, false)
                } else {
                    let fade_end = deadline + FADE_OUT_DURATION;
                    if now >= fade_end {
                        self.showing_chat_for_reply = false;
                        self.fade_deadline = None;
                        self.follow_up_deadline = None;
                        self.was_tied_to_follow_up = false;
                        completed_auto_fade = true;
                        (OverlayVisualMode::Hidden, 0.0_f32, false)
                    } else {
                        let t = now.duration_since(deadline).as_secs_f32() / FADE_OUT_SECS;
                        (OverlayVisualMode::Chat, smoothstep_down(t), true)
                    }
                }
            } else {
                self.fade_deadline = None;
                (OverlayVisualMode::Chat, 1.0_f32, false)
            }
        } else {
            (OverlayVisualMode::Hidden, 0.0_f32, false)
        };

        let prev_mode = self.last_mode.unwrap_or(OverlayVisualMode::Hidden);

        // Smooth exit fade whenever transitioning from visible -> Hidden without having already
        // completed the 3s auto-fade (e.g., Voice Only pill finishing, hotkey toggled OFF, or mode switched).
        if mode == OverlayVisualMode::Hidden {
            if !completed_auto_fade
                && self.exit_fade.is_none()
                && prev_mode != OverlayVisualMode::Hidden
                && self.last_alpha > 0.02
            {
                let dur = if prev_mode == OverlayVisualMode::Pill {
                    Duration::from_millis(PILL_EXIT_FADE_MS)
                } else if unpinned_now {
                    Duration::from_millis(QUICK_EXIT_FADE_MS)
                } else {
                    Duration::from_millis(QUICK_EXIT_FADE_MS)
                };
                self.exit_fade = Some((
                    prev_mode,
                    now,
                    dur,
                    self.last_alpha,
                    self.last_expand_w,
                    self.last_expand_h,
                ));
            }

            if let Some((exit_mode, started, dur, start_alpha, ew, eh)) = self.exit_fade {
                let elapsed = now.saturating_duration_since(started);
                if elapsed < dur {
                    let t = elapsed.as_secs_f32() / dur.as_secs_f32();
                    let alpha = (start_alpha * smoothstep_down(t)).clamp(0.0, 1.0);
                    self.last_mode = Some(exit_mode);
                    self.last_alpha = alpha;
                    return OverlayPresentation {
                        mode: exit_mode,
                        alpha,
                        expand_width: ew,
                        expand_height: eh,
                        waiting_for_response: false,
                        animating: true,
                    };
                }
            }

            self.exit_fade = None;
            self.last_mode = Some(OverlayVisualMode::Hidden);
            self.last_alpha = 0.0;
            self.last_expand_w = 0.0;
            self.last_expand_h = 0.0;
            self.enter_started_at = None;
            self.expand_started_at = None;
            return OverlayPresentation::HIDDEN;
        }

        // Visible target cancels any in-flight exit fade.
        let resuming_from_exit = self.exit_fade.take().is_some();
        self.last_mode = Some(mode);

        // Start smooth pop-in whenever appearing from Hidden or reversing an exit fade.
        if prev_mode == OverlayVisualMode::Hidden || resuming_from_exit {
            self.enter_started_at = Some(now);
        }

        // Start 2-stage width -> height expand animation whenever entering Chat from Hidden or Pill.
        if mode == OverlayVisualMode::Chat && prev_mode != OverlayVisualMode::Chat {
            self.expand_started_at = Some(now);
        } else if mode == OverlayVisualMode::Pill {
            self.expand_started_at = None;
        }

        let (enter_alpha, entering) = match self.enter_started_at {
            Some(start) => {
                let elapsed = now.saturating_duration_since(start).as_secs_f32();
                if elapsed >= ENTER_DURATION_SECS {
                    self.enter_started_at = None;
                    (1.0, false)
                } else {
                    (ease_out_cubic(elapsed / ENTER_DURATION_SECS), true)
                }
            }
            None => (1.0, false),
        };

        let (expand_width, expand_height, expanding) = if mode == OverlayVisualMode::Chat {
            match self.expand_started_at {
                Some(start) => {
                    let elapsed = now.saturating_duration_since(start).as_secs_f32();
                    let wt = ease_out_cubic(elapsed / EXPAND_WIDTH_SECS);
                    let ht = if elapsed <= EXPAND_HEIGHT_DELAY_SECS {
                        0.0
                    } else {
                        ease_out_cubic((elapsed - EXPAND_HEIGHT_DELAY_SECS) / EXPAND_HEIGHT_SECS)
                    };
                    let total = EXPAND_HEIGHT_DELAY_SECS + EXPAND_HEIGHT_SECS;
                    if elapsed >= total {
                        self.expand_started_at = None;
                        (1.0, 1.0, false)
                    } else {
                        (wt, ht, true)
                    }
                }
                None => (1.0, 1.0, false),
            }
        } else {
            (0.0, 0.0, false)
        };

        let alpha = (enter_alpha * fade_alpha).clamp(0.0, 1.0);
        self.last_alpha = alpha;
        self.last_expand_w = expand_width;
        self.last_expand_h = expand_height;
        OverlayPresentation {
            mode,
            alpha,
            expand_width,
            expand_height,
            waiting_for_response,
            animating: entering || expanding || fading_out,
        }
    }
}

#[derive(Default)]
struct Reading {
    hovered: bool,
    touched: Option<Instant>,
    history: bool,
}

impl Reading {
    fn interact(&mut self) {
        self.touched = Some(Instant::now());
    }

    fn deadline(&self, now: Instant) -> Option<Instant> {
        self.touched
            .map(|at| if self.hovered { now } else { at } + Duration::from_secs(120))
    }
}

// Chat already owns the complete queue. Keep just a cursor so stale or
// deleted entries cannot be replayed from a second copy of the conversation.
#[derive(Default)]
struct Arrivals {
    shown: Option<String>,
    ready: Option<Instant>,
}

impl Arrivals {
    fn advance(&mut self, chat: &[ChatEntry], now: Instant, pace: bool) -> usize {
        let start = self
            .shown
            .as_ref()
            .and_then(|id| chat.iter().rposition(|e| e.id == *id))
            .map(|i| i + 1)
            .unwrap_or(0);
        let mut end = chat.len();
        if !pace
            || (start == 0 && self.shown.is_some())
            || chat[start..]
                .iter()
                .any(|e| e.role == TurnRole::User || is_overlay_notice(e))
        {
            self.ready = None;
        } else if start < end {
            if self.ready.is_some_and(|t| now < t) {
                return start;
            }
            end = start + 1;
            let words = chat[start].markdown.split_whitespace().count() as f32;
            self.ready = Some(now + Duration::from_secs_f32((3.6 + words / 3.2).min(18.)));
        }
        self.shown = chat[..end].last().map(|e| e.id.clone());
        end
    }
}

pub struct OverlayState {
    // A fitted window's current size cannot be used as its next expansion limit.
    available: (f32, f32),
    history_size: Option<(f32, f32)>,
    expanded_questions: HashSet<String>,
    reading: Arc<Mutex<Reading>>,
    first_unread: Option<String>,
    actions: Option<tokio::sync::mpsc::Sender<ControlRequest>>,
    reveal_end: Option<usize>,
    pub snapshot: RuntimeSnapshot,
    pub mode: OverlayVisualMode,
    pub fade_alpha: f32,
    pub expand_width: f32,
    pub expand_height: f32,
    /// True while Kova's follow-up respond window is open and waiting for a nameless reply.
    pub waiting_for_response: bool,
    /// Actual measured natural height of the chat feed (via `El::on_layout`) for exact curtain pull-down.
    pub measured_feed_height: f32,
    reading_history: bool,
    /// Last active pill label retained while the pill smoothly fades out after finishing.
    pub last_pill_label: String,
    pub image_cache: Arc<ImageCache>,
    pub loaded_images: Arc<Mutex<HashMap<String, Image>>>,
}

impl OverlayState {
    fn replace_chat(&mut self, next: RuntimeSnapshot, reset: bool) {
        let previous = self.snapshot.chat.last();
        let tail = previous.and_then(|last| next.chat.iter().rposition(|e| e.id == last.id));
        let new_question = tail.is_some_and(|i| next.chat[i + 1..].iter().any(|e| e.role == TurnRole::User));
        if new_question || (next.phase == VoicePhase::Capturing && !next.dictation.active) {
            self.measured_feed_height = 1.;
        }
        if reset || new_question || tail.is_none() || next.config.output_mode == OutputMode::VoiceOnly {
            self.first_unread = None;
            self.expanded_questions.clear();
            self.reading_history = false;
            self.history_size = None;
            self.reading.lock().unwrap().history = false;
        } else if self.reading_history && self.first_unread.is_none() {
            self.first_unread = next.chat.get(tail.unwrap() + 1).map(|e| e.id.clone());
        }
        self.snapshot = next;
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            available: (760., FALLBACK_CANVAS_HEIGHT),
            expanded_questions: HashSet::new(),
            history_size: None,
            reading: Default::default(),
            first_unread: None,
            snapshot: RuntimeSnapshot::default(),
            actions: None,
            reveal_end: None,
            mode: OverlayVisualMode::Hidden,
            fade_alpha: 1.0,
            expand_width: 1.0,
            expand_height: 1.0,
            waiting_for_response: false,
            measured_feed_height: 140.0,
            reading_history: false,
            last_pill_label: "Thinking…".into(),
            image_cache: Arc::new(ImageCache::new(Arc::new(|| {}))),
            loaded_images: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

#[derive(Clone, Debug)]
struct DisplayInfo {
    logical_width: f32,
    name: String,
    id: DisplayId,
    logical_height: f32,
    primary: bool,
}

impl DisplayInfo {
    fn canvas_height(&self) -> f32 {
        (self.logical_height - 2.0 * OVERLAY_MARGIN).max(1.0)
    }
}

pub fn corner_placement(corner: OverlayCorner) -> OverlayPlacement {
    // Align positions the fitted Windows window or the canvas on other desktops.
    OverlayPlacement::Edge {
        edge: match corner {
            OverlayCorner::TopRight | OverlayCorner::BottomRight => ScreenEdge::Right,
            OverlayCorner::TopLeft | OverlayCorner::BottomLeft => ScreenEdge::Left,
        },
        align: match corner {
            OverlayCorner::TopLeft | OverlayCorner::TopRight => Align::Start,
            OverlayCorner::BottomLeft | OverlayCorner::BottomRight => Align::End,
        },
        margin: OVERLAY_MARGIN,
        inset: OVERLAY_MARGIN,
    }
}

fn resolve_display<'a>(name: &str, displays: &'a [DisplayInfo]) -> Option<&'a DisplayInfo> {
    let target = name.trim();
    if target.is_empty() {
        return None;
    }
    if let Some(d) = displays.iter().find(|d| d.name == target) {
        return Some(d);
    }
    let lower = target.to_ascii_lowercase();
    if let Some(d) = displays
        .iter()
        .find(|d| d.name.to_ascii_lowercase() == lower)
    {
        return Some(d);
    }
    let prefix = format!("{lower} ");
    displays.iter().find(|d| {
        let nl = d.name.to_ascii_lowercase();
        nl.starts_with(&prefix) || nl.contains(&lower)
    })
}

fn default_canvas_height(displays: &[DisplayInfo]) -> f32 {
    displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| displays.first())
        .map(DisplayInfo::canvas_height)
        .unwrap_or(FALLBACK_CANVAS_HEIGHT)
}

fn store_displays(list: &[Display], store: &Arc<Mutex<Vec<DisplayInfo>>>) {
    let found: Vec<DisplayInfo> = list
        .iter()
        .filter_map(|d| {
            let scale = if d.scale.is_finite() && d.scale > 0.25 {
                d.scale
            } else {
                1.0
            };
            let logical_height = if d.size.1 > 0 {
                (d.size.1 as f64 / scale) as f32
            } else {
                FALLBACK_CANVAS_HEIGHT + 2.0 * OVERLAY_MARGIN
            };
            Some(DisplayInfo {
                logical_width: if d.size.0 > 0 {
                    (d.size.0 as f64 / scale) as f32
                } else {
                    800.
                },
                name: d.name.clone()?,
                id: d.id.clone()?,
                logical_height,
                primary: d.primary,
            })
        })
        .collect();
    if !found.is_empty() {
        *store.lock().unwrap_or_else(|e| e.into_inner()) = found;
    }
}

fn capture_rune_displays(store: &Arc<Mutex<Vec<DisplayInfo>>>) {
    let list = rune::displays();
    store_displays(&list, store);
}

#[derive(Clone, Copy)]
enum HudSurface {
    Canvas,
    Fitted,
}

impl HudSurface {
    const CURRENT: Self = if cfg!(windows) {
        Self::Fitted
    } else {
        Self::Canvas
    };

    fn spec(self, size: (f32, f32), corner: OverlayCorner) -> OverlaySpec<OverlayState> {
        let spec = match self {
            Self::Canvas => OverlaySpec::new("kova-hud", size, overlay_view).span_edge(true),
            // Win32 Regions lifts WS_EX_TRANSPARENT asynchronously after pointer motion.
            // Give Windows just the painted widget, sized by Rune before show and on
            // every layout. ULW_ALPHA also passes zero-alpha corner pixels through.
            Self::Fitted => OverlaySpec::new("kova-hud", (size.0, size.1.min(674.)), fitted_view)
                .sizing(rune::ContentSizing::Fit)
                .max_size((760., 674.))
                // Rune's Windows CPU path releases the layered HWND on park.
                // Recreate it at the next show's measured size and monitor DPI.
                .release_gpu_when_hidden()
                .renderer(rune::RendererKind::Cpu),
        };
        spec.options(OverlayOptions {
            placement: Some(corner_placement(corner)),
            display: DisplayTarget::Primary,
            level: OverlayLevel::Status,
            keys: KeyPolicy::None,
            input: OverlayInput::None,
            ..Default::default()
        })
    }

    fn input(self, mode: OverlayVisualMode, alpha: f32) -> OverlayInput {
        match mode {
            OverlayVisualMode::Chat | OverlayVisualMode::Pill if alpha > 0. => match self {
                Self::Canvas => OverlayInput::Regions,
                Self::Fitted => OverlayInput::All,
            },
            _ => OverlayInput::None,
        }
    }
}

pub fn run_overlay(paths: KovaPaths) {
    watch_overlay_parent();
    rune::set_app_id("kova");

    let initial_cfg = kova_core::KovaConfig::load(&paths)
        .unwrap_or_default()
        .overlay;
    let initial_width = initial_cfg.width.clamp(638, 760) as f32;
    let initial_corner = initial_cfg.corner;

    rune::run_windows_with_args(
        RunOptions::default(),
        std::iter::empty::<String>(),
        move |initial_displays| {
            let displays_store: Arc<Mutex<Vec<DisplayInfo>>> = Arc::new(Mutex::new(Vec::new()));
            store_displays(initial_displays, &displays_store);
            let initial_height = {
                let guard = displays_store.lock().unwrap_or_else(|e| e.into_inner());
                let summary: Vec<String> = guard
                    .iter()
                    .map(|d| format!("{}({:.0}h)", d.name, d.logical_height))
                    .collect();
                info!(monitors = ?summary, "Overlay host enumerated displays");
                default_canvas_height(&guard)
            };

            let mut host_spec =
                AppSpec::new("Kova Overlay Host", (320.0, 120.0), || (), |_, _| el());
            host_spec.fonts = rune_theme_opencode::FONTS;
            host_spec.families = rune_theme_opencode::FAMILIES;

            let displays_watch = Arc::clone(&displays_store);
            let mut app = App::new(host_spec)
                .windowless()
                .keep_running()
                .color_scheme(ColorScheme::System)
                .on_displays(move |_, list| {
                    store_displays(list, &displays_watch);
                });

            let overlay_spec =
                HudSurface::CURRENT.spec((initial_width, initial_height), initial_corner);

            let overlay_handle = app.overlay(overlay_spec, OverlayState::default());
            let app_handle = app.handle();

            // Wire the ImageCache waker to wake the overlay when async images finish decoding.
            let img_handle = overlay_handle.clone();
            overlay_handle.update(move |s, _| {
                s.image_cache = Arc::new(ImageCache::new(Arc::new(move || {
                    img_handle.update(|_, _| {});
                })));
            });

            // Spawn the daemon bridge directly; `.windowless()` hosts never fire `App::on_ready`.
            let bridge_paths = paths.clone();
            let bridge_overlay = overlay_handle.clone();
            let bridge_displays = Arc::clone(&displays_store);
            let bridge_app = app_handle.clone();
            std::thread::Builder::new()
                .name("kova-overlay-bridge".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                        .expect("tokio runtime for overlay bridge");
                    rt.block_on(run_overlay_bridge(
                        bridge_paths,
                        bridge_overlay,
                        bridge_displays,
                        bridge_app,
                    ));
                })
                .ok();

            [WindowSpec::from_app("kova-overlay-host", app)]
        },
    );
}

// Only reveal complete top-level blocks. In particular, never split a table,
// fenced program, image link or nested list while parsing the visible prefix.
struct ReplyReveal {
    start: Instant,
    ends: Vec<usize>,
}

impl ReplyReveal {
    fn new(markdown: &str, start: Instant) -> Self {
        use pulldown_cmark::{Event, Options, Parser};
        let mut depth = 0;
        let mut ends = Vec::new();
        for (event, range) in Parser::new_ext(
            markdown,
            Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH,
        )
        .into_offset_iter()
        {
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                ends.push(range.end);
            }
        }
        Self { start, ends }
    }

    fn end(&self, now: Instant) -> Option<usize> {
        let steps = self.ends.len().min(9);
        let step = (now.duration_since(self.start).as_millis() / 155) as usize + 1;
        (step < steps).then(|| self.ends[(step * self.ends.len()).div_ceil(steps) - 1])
    }
}

struct BridgeState {
    reading: Arc<Mutex<Reading>>,
    arrivals: Arrivals,
    reveal: Option<ReplyReveal>,
    reveal_end: Option<usize>,
    controller: OverlayController,
    latest_snapshot: RuntimeSnapshot,
    visible: bool,
    current_mode: OverlayVisualMode,
    current_alpha: f32,
    current_expand_w: f32,
    current_expand_h: f32,
    current_waiting_for_response: bool,
    applied_corner: Option<OverlayCorner>,
    applied_size: Option<(u32, u32)>,
    current_canvas_height: f32,
    applied_display: Option<DisplayTarget>,
    applied_monitor_cfg: Option<Option<String>>,
    applied_input: Option<OverlayInput>,
}

impl BridgeState {
    fn new() -> Self {
        Self {
            reading: Default::default(),
            arrivals: Default::default(),
            controller: OverlayController::new(),
            reveal: None,
            reveal_end: None,
            latest_snapshot: RuntimeSnapshot::default(),
            visible: false,
            current_mode: OverlayVisualMode::Hidden,
            current_alpha: 0.0,
            current_expand_w: 0.0,
            current_expand_h: 0.0,
            current_waiting_for_response: false,
            applied_corner: None,
            applied_size: None,
            current_canvas_height: FALLBACK_CANVAS_HEIGHT,
            applied_display: None,
            applied_monitor_cfg: None,
            applied_input: None,
        }
    }

    fn resolve_target_display(
        &self,
        cfg: &OverlayConfig,
        displays: &[DisplayInfo],
    ) -> (DisplayTarget, f32) {
        if let Some(ref pinned_mon) = cfg.monitor {
            return match resolve_display(pinned_mon, displays) {
                Some(d) => (DisplayTarget::Id(d.id.clone()), d.canvas_height()),
                None => (DisplayTarget::Primary, default_canvas_height(displays)),
            };
        }

        // Cursor Screen mode: spawn on the monitor where the cursor currently is, then stay
        // anchored on that monitor until hidden (does not chase the cursor across screens).
        if let Some(cursor_mon) = context_capture::cursor_monitor_name() {
            if let Some(d) = resolve_display(&cursor_mon, displays) {
                return (DisplayTarget::Id(d.id.clone()), d.canvas_height());
            }
        }

        (DisplayTarget::UnderPointer, default_canvas_height(displays))
    }

    /// Returns `true` while any animation (pop-in, width grow, height pull-down, or 3s fade-out)
    /// is active so the bridge ticks smoothly at ~60 fps.
    fn apply(
        &mut self,
        overlay: &OverlayHandle<OverlayState>,
        displays_store: &Arc<Mutex<Vec<DisplayInfo>>>,
        snapshot_changed: bool,
    ) -> bool {
        let now = Instant::now();
        let snap = &self.latest_snapshot;
        let mut reading = self.reading.lock().unwrap();
        if snap.overlay_dismissed || !self.visible || self.current_mode != OverlayVisualMode::Chat {
            *reading = Reading::default();
        }
        let initialized = self.controller.initialized;
        let previous = self.arrivals.shown.clone();
        let count = self.arrivals.advance(
            &snap.chat,
            now,
            initialized
                && !reading.history
                && !snap.overlay_dismissed
                && !snap.preview_overlay
                && snap.config.output_mode != OutputMode::VoiceOnly
                && (snap.config.overlay.enabled || snap.overlay_pinned),
        );
        let last = snap.chat[..count].last();
        let changed = previous != self.arrivals.shown;
        self.controller.read_until = reading.deadline(now).max(self.arrivals.ready);
        drop(reading);
        let mut pres = self.controller.sync(&self.latest_snapshot, now);
        if pres.mode != OverlayVisualMode::Chat
            || self.latest_snapshot.config.panel.reduced_motion
            || self.latest_snapshot.preview_overlay
        {
            self.reveal = None;
        } else if changed {
            self.reveal = last
                .filter(|e| initialized && e.role == TurnRole::Assistant)
                .map(|e| ReplyReveal::new(&build_entry_markdown(e), now));
        }
        let end = self.reveal.as_ref().and_then(|r| r.end(now));
        let advanced = end != self.reveal_end;
        self.reveal_end = end;
        if end.is_none() {
            self.reveal = None;
        }
        // Preview only changes the rendered copy. The controller keeps tracking real turns.
        if self.latest_snapshot.preview_overlay {
            pres = OverlayPresentation {
                mode: OverlayVisualMode::Chat,
                alpha: 1.,
                expand_width: 1.,
                expand_height: 1.,
                waiting_for_response: false,
                animating: false,
            };
        }
        // The recording stop control stays visible even if Chat is dismissed
        // or disabled. Do not pin the conversation or change user settings.
        if self.latest_snapshot.support_active {
            if pres.mode == OverlayVisualMode::Hidden || pres.alpha < 1. {
                pres.mode = OverlayVisualMode::Pill;
                pres.alpha = 1.;
            }
            pres.expand_width = 1.;
            pres.expand_height = 1.;
        }
        if self.latest_snapshot.config.panel.reduced_motion {
            pres.expand_width = 1.;
            pres.expand_height = 1.;
            pres.alpha = if pres.mode == OverlayVisualMode::Hidden {
                0.
            } else {
                1.
            };
        }
        let cfg = self.latest_snapshot.config.overlay.clone();
        let should_show = pres.mode != OverlayVisualMode::Hidden;

        // Sync placement whenever corner changes.
        if self.applied_corner != Some(cfg.corner) {
            overlay.set_placement(Some(corner_placement(cfg.corner)));
            self.applied_corner = Some(cfg.corner);
        }

        // Choose monitor & available monitor height ONLY when spawning from hidden -> visible,
        // OR when the user explicitly changes the monitor dropdown in Settings.
        let monitor_cfg_changed = self.applied_monitor_cfg.as_ref() != Some(&cfg.monitor);
        if should_show && (!self.visible || monitor_cfg_changed) {
            let displays = displays_store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let (target, canvas_h) = self.resolve_target_display(&cfg, &displays);
            if self.applied_display.as_ref() != Some(&target) {
                overlay.set_display(target.clone());
                self.applied_display = Some(target);
            }
            if (self.current_canvas_height - canvas_h).abs() >= 1.0 {
                self.current_canvas_height = canvas_h;
            }
            self.applied_monitor_cfg = Some(cfg.monitor.clone());
        } else if monitor_cfg_changed {
            self.applied_monitor_cfg = Some(cfg.monitor.clone());
        }

        let displays = displays_store.lock().unwrap_or_else(|e| e.into_inner());
        let screen = match &self.applied_display {
            Some(DisplayTarget::Id(id)) => displays.iter().find(|d| d.id == *id),
            _ => displays.iter().find(|d| d.primary),
        };
        let width_px = cfg.width.clamp(638, 760).min(screen.map_or(760, |d| {
            (d.logical_width - 2. * OVERLAY_MARGIN).max(1.) as u32
        }));
        drop(displays);
        let height_px = self.current_canvas_height.round().max(1.0) as u32;
        let available = (width_px as f32, height_px as f32);
        let size_changed = self.applied_size != Some((width_px, height_px));
        if size_changed {
            if matches!(HudSurface::CURRENT, HudSurface::Canvas) {
                overlay.resize(available);
            }
            self.applied_size = Some((width_px, height_px));
        }

        let visual_changed = snapshot_changed
            || size_changed
            || changed
            || advanced
            || pres.mode != self.current_mode
            || pres.waiting_for_response != self.current_waiting_for_response
            || (pres.alpha - self.current_alpha).abs() >= 0.004
            || (pres.expand_width - self.current_expand_w).abs() >= 0.004
            || (pres.expand_height - self.current_expand_h).abs() >= 0.004;

        let just_entered_chat =
            pres.mode == OverlayVisualMode::Chat && self.current_mode != OverlayVisualMode::Chat;
        let just_settled_expand = pres.mode == OverlayVisualMode::Chat
            && self.current_expand_h < 0.999
            && pres.expand_height >= 0.999;

        let desired_input = HudSurface::CURRENT.input(pres.mode, pres.alpha);
        if self.applied_input != Some(desired_input) {
            overlay.set_input(desired_input);
            self.applied_input = Some(desired_input);
        }

        if visual_changed {
            let mut snap_clone = self.latest_snapshot.clone();
            snap_clone.chat.truncate(count);
            if snap_clone.preview_overlay {
                snap_clone.chat = vec![ChatEntry {
                    id: "preview".into(),
                    timestamp_ms: 0,
                    role: TurnRole::Assistant,
                    title: Some("Preview".into()),
                    markdown: "This is where your replies will appear.".into(),
                    attachments: vec![],
                    tools_used: vec![],
                    spoken: false,
                }];
            }
            let displays_for_ui = Arc::clone(displays_store);
            let next_mode = pres.mode;
            let next_alpha = pres.alpha;
            let next_ew = pres.expand_width;
            let next_eh = pres.expand_height;
            let next_waiting = pres.waiting_for_response;
            overlay.update(move |s, tx| {
                capture_rune_displays(&displays_for_ui);
                s.available = available;
                let prev_last = s.snapshot.chat.last().map(|e| e.id.clone());
                let next_last = snap_clone.chat.last().map(|e| e.id.clone());
                let draft_changed = snap_clone.live_message().is_some()
                    && snap_clone.live_message() != s.snapshot.live_message();
                s.replace_chat(
                    snap_clone,
                    just_entered_chat || next_mode != OverlayVisualMode::Chat,
                );
                s.reveal_end = end;
                s.mode = next_mode;
                s.fade_alpha = next_alpha;
                s.expand_width = next_ew;
                s.expand_height = next_eh;
                s.waiting_for_response = next_waiting;
                if let Some(active_label) = active_phase_text(&s.snapshot) {
                    s.last_pill_label = active_label;
                } else if next_waiting {
                    s.last_pill_label = "Waiting for response…".into();
                }
                if just_entered_chat {
                    s.reading_history = false;
                }
                if next_mode == OverlayVisualMode::Chat
                    && !s.reading_history
                    && (advanced
                        || just_entered_chat
                        || just_settled_expand
                        || draft_changed
                        || next_last != prev_last)
                {
                    tx.scroll_to_bottom_instant("overlay-chat-scroll");
                }
            });
            self.current_mode = pres.mode;
            self.current_alpha = pres.alpha;
            self.current_expand_w = pres.expand_width;
            self.current_expand_h = pres.expand_height;
            self.current_waiting_for_response = pres.waiting_for_response;
        }

        // Show / hide surface cleanly.
        if should_show && !self.visible {
            info!(
                mode = ?pres.mode,
                display = ?self.applied_display,
                canvas_h = self.current_canvas_height,
                "Showing Kova overlay HUD"
            );
            overlay.show();
            self.visible = true;
        } else if !should_show && self.visible {
            info!("Hiding Kova overlay HUD");
            overlay.hide();
            self.visible = false;
        }

        pres.animating || self.reveal.is_some()
    }
}

struct HotkeySlot {
    last_attempted: Option<String>,
    registered_id: Option<ShortcutId>,
    hypr_bound: Option<(String, String)>,
}

impl HotkeySlot {
    fn new() -> Self {
        Self {
            last_attempted: None,
            registered_id: None,
            hypr_bound: None,
        }
    }
}

/// Converts a canonical Rune shortcut string (e.g. `"ctrl+alt+shift+slash"`, `"f8"`) into
/// Hyprland `(mods, keysym)` arguments for `hyprctl keyword bind / unbind`.
fn to_hyprland_bind(accel: &str) -> Option<(String, String)> {
    let mut mods: Vec<&'static str> = Vec::new();
    let mut key: Option<String> = None;

    for raw in accel.split('+') {
        let part = raw.trim().to_ascii_lowercase();
        if part.is_empty() {
            continue;
        }
        match part.as_str() {
            "ctrl" | "control" => mods.push("CTRL"),
            "alt" | "option" => mods.push("ALT"),
            "shift" => mods.push("SHIFT"),
            "super" | "cmd" | "command" | "meta" | "logo" => mods.push("SUPER"),
            other => {
                let mapped = match other {
                    "escape" => "Escape".to_string(),
                    "enter" | "return" => "Return".to_string(),
                    "space" => "space".to_string(),
                    "tab" => "Tab".to_string(),
                    "backspace" => "BackSpace".to_string(),
                    "delete" => "Delete".to_string(),
                    "insert" => "Insert".to_string(),
                    "home" => "Home".to_string(),
                    "end" => "End".to_string(),
                    "pageup" => "Page_Up".to_string(),
                    "pagedown" => "Page_Down".to_string(),
                    "left" => "Left".to_string(),
                    "right" => "Right".to_string(),
                    "up" => "Up".to_string(),
                    "down" => "Down".to_string(),
                    "printscreen" => "Print".to_string(),
                    "quote" => "apostrophe".to_string(),
                    "backquote" => "grave".to_string(),
                    "minus" | "equal" | "comma" | "period" | "slash" | "semicolon"
                    | "bracketleft" | "bracketright" | "backslash" => other.to_string(),
                    f if f.starts_with('f')
                        && f.len() >= 2
                        && f[1..].chars().all(|c| c.is_ascii_digit()) =>
                    {
                        f.to_ascii_uppercase()
                    }
                    single if single.len() == 1 => single.to_string(),
                    _ => return None,
                };
                key = Some(mapped);
            }
        }
    }

    Some((mods.join(" "), key?))
}

fn is_hyprland_session() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
}

fn lua_chord(mods: &str, key: &str) -> String {
    let mut parts: Vec<&str> = mods.split_whitespace().collect();
    parts.push(key);
    parts.join(" + ")
}

fn lua_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn hyprctl_unbind(mods: &str, key: &str) {
    let chord = lua_chord(mods, key);
    // A late exit from an old overlay must not remove its successor's binding.
    let lua = format!(
        r#"local k = "{}"
local b = __kova_shortcuts and __kova_shortcuts[k]
if b and b.owner == {} then b.handle:unbind(); __kova_shortcuts[k] = nil end"#,
        lua_escape(&chord),
        std::process::id(),
    );
    if let Ok(out) = std::process::Command::new("hyprctl")
        .args(["eval", &lua])
        .output()
    {
        if out.status.success()
            && String::from_utf8_lossy(&out.stdout)
                .trim()
                .eq_ignore_ascii_case("ok")
        {
            return;
        }
    }
    let spec = format!("{mods}, {key}");
    let _ = std::process::Command::new("hyprctl")
        .args(["keyword", "unbind", &spec])
        .output();
}

fn hyprctl_bind(mods: &str, key: &str, action: &str) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "kova".into());
    let cmd = format!("{exe} ctl {action}");

    // Hyprland 0.55+ Lua API (`hyprctl eval 'hl.bind(...)'`).
    let chord = lua_chord(mods, key);
    // Hyprland retains Lua bindings after a service restart, even if SIGTERM
    // prevented the parent watcher from running. Replace only Kova's handles.
    let lua = format!(
        r#"__kova_shortcuts = __kova_shortcuts or {{}}
local k = "{}"
local owner = {}
for key, b in pairs(__kova_shortcuts) do
    if b.owner ~= owner or key == k then
        b.handle:unbind()
        __kova_shortcuts[key] = nil
    end
end
local handle = hl.bind(k, hl.dsp.exec_cmd("{}"), {{description = "Kova: {}"}})
__kova_shortcuts[k] = {{owner = owner, handle = handle}}"#,
        lua_escape(&chord),
        std::process::id(),
        lua_escape(&cmd),
        lua_escape(action),
    );
    if let Ok(out) = std::process::Command::new("hyprctl")
        .args(["eval", &lua])
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && (stdout.is_empty() || stdout.eq_ignore_ascii_case("ok")) {
            return Ok(());
        }
    }

    // Fallback for Hyprland <= 0.54 (`hyprctl keyword bind`).
    let spec = format!("{mods}, {key}, exec, {cmd}");
    let out = std::process::Command::new("hyprctl")
        .args(["keyword", "bind", &spec])
        .output()
        .map_err(|e| format!("failed to run hyprctl: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("hyprctl exited with {}", out.status)
        } else {
            stderr
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !stdout.is_empty() && !stdout.eq_ignore_ascii_case("ok") {
        return Err(stdout);
    }
    Ok(())
}

// Hyprland dynamic bindings survive process exit, unlike portal registrations.
static HYPR_BINDINGS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn watch_overlay_parent() {
    if std::env::var_os("KOVA_OVERLAY_WATCH_PARENT").is_none() {
        return;
    }
    std::thread::spawn(|| {
        use std::io::Read;
        let _ = std::io::stdin().read(&mut [0u8]);
        let bindings = HYPR_BINDINGS.lock().unwrap_or_else(|e| e.into_inner());
        for (mods, key) in bindings.iter() {
            hyprctl_unbind(mods, key);
        }
        std::process::exit(0);
    });
}

fn spawn_hotkey_worker(
    action: &'static str,
    request: ControlRequest,
    paths: KovaPaths,
    app_handle: AppHandle<()>,
) -> tokio::sync::mpsc::UnboundedSender<Option<String>> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
    tokio::spawn(async move {
        let mut slot = HotkeySlot::new();
        while let Some(mut next_accel) = rx.recv().await {
            // Coalesce bursty snapshot updates to the latest requested hotkey.
            while let Ok(newer) = rx.try_recv() {
                next_accel = newer;
            }
            let normalized = next_accel
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if normalized == slot.last_attempted {
                continue;
            }
            slot.last_attempted = normalized.clone();

            // Unregister any previous binding first (both Hyprland and Rune portal/OS backends).
            if let Some((prev_mods, prev_key)) = slot.hypr_bound.take() {
                let _ = tokio::task::spawn_blocking(move || {
                    let mut bindings = HYPR_BINDINGS.lock().unwrap_or_else(|e| e.into_inner());
                    hyprctl_unbind(&prev_mods, &prev_key);
                    bindings.retain(|(m, k)| m != &prev_mods || k != &prev_key);
                })
                .await;
                info!("Unbound previous Hyprland overlay shortcut");
            }
            if let Some(prev_id) = slot.registered_id.take() {
                let h = app_handle.clone();
                let _ = tokio::task::spawn_blocking(move || h.unregister_shortcut(prev_id)).await;
                info!("Unregistered previous overlay global shortcut");
            }

            let Some(accel) = normalized else {
                let _ = crate::ipc::send_request(
                    &paths,
                    &ControlRequest::SetOverlayHotkeyStatus {
                        action: action.into(),
                        error: None,
                    },
                )
                .await;
                continue;
            };

            // Validate canonical shortcut syntax on all platforms first.
            let parsed: Shortcut = match accel.parse() {
                Ok(s) => s,
                Err(err) => {
                    let msg = format!("Invalid shortcut '{accel}': {err}");
                    warn!("{msg}");
                    let _ = crate::ipc::send_request(
                        &paths,
                        &ControlRequest::SetOverlayHotkeyStatus {
                            action: action.into(),
                            error: Some(msg),
                        },
                    )
                    .await;
                    continue;
                }
            };

            // On Hyprland, bind directly via `hyprctl keyword bind` (instant, zero portal consent
            // rejections, works across every window/game without manual hyprland.conf edits).
            if is_hyprland_session() {
                if let Some((mods, key)) = to_hyprland_bind(&accel) {
                    let m = mods.clone();
                    let k = key.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        let mut bindings = HYPR_BINDINGS.lock().unwrap_or_else(|e| e.into_inner());
                        hyprctl_bind(&m, &k, action)?;
                        bindings.push((m, k));
                        Ok::<(), String>(())
                    })
                    .await;
                    match res {
                        Ok(Ok(())) => {
                            info!(shortcut = %accel, mods = %mods, key = %key, "Bound Hyprland global overlay shortcut");
                            slot.hypr_bound = Some((mods, key));
                            let _ = crate::ipc::send_request(
                                &paths,
                                &ControlRequest::SetOverlayHotkeyStatus {
                                    action: action.into(),
                                    error: None,
                                },
                            )
                            .await;
                        }
                        Ok(Err(err)) => {
                            let msg = format!("Could not bind '{accel}' in Hyprland: {err}");
                            warn!("{msg}");
                            let _ = crate::ipc::send_request(
                                &paths,
                                &ControlRequest::SetOverlayHotkeyStatus {
                                    action: action.into(),
                                    error: Some(msg),
                                },
                            )
                            .await;
                        }
                        Err(join_err) => {
                            warn!(error = %join_err, "Hyprland shortcut worker panicked");
                        }
                    }
                    continue;
                }
            }

            // Non-Hyprland desktops (KDE/GNOME Wayland portal, X11, Windows, macOS): use Rune's
            // native cross-platform global shortcut service.
            let h = app_handle.clone();
            let paths_cb = paths.clone();
            let accel_log = accel.clone();
            let command = request.clone();
            let reg_res = tokio::task::spawn_blocking(move || {
                for attempt in 0..20 {
                    let p_fire = paths_cb.clone();
                    let request = command.clone();
                    let res = h.register_shortcut_named(
                        parsed.clone(),
                        format!("kova-{}", action.replace(' ', "-")),
                        format!("Kova: {action}"),
                        move |_, _| {
                            let p = p_fire.clone();
                            let request = request.clone();
                            std::thread::spawn(move || {
                                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                                    .enable_all()
                                    .build()
                                {
                                    let _ = rt.block_on(crate::ipc::send_request(&p, &request));
                                }
                            });
                        },
                    );
                    match res {
                        Err(ShortcutError::NotRunning) if attempt < 19 => {
                            std::thread::sleep(Duration::from_millis(150));
                        }
                        other => return other,
                    }
                }
                Err(ShortcutError::NotRunning)
            })
            .await;

            match reg_res {
                Ok(Ok(id)) => {
                    info!(shortcut = %accel_log, "Registered global overlay toggle shortcut");
                    slot.registered_id = Some(id);
                    let _ = crate::ipc::send_request(
                        &paths,
                        &ControlRequest::SetOverlayHotkeyStatus {
                            action: action.into(),
                            error: None,
                        },
                    )
                    .await;
                }
                Ok(Err(err)) => {
                    let msg = format!("Could not bind '{accel_log}': {err}");
                    warn!("{msg}");
                    let _ = crate::ipc::send_request(
                        &paths,
                        &ControlRequest::SetOverlayHotkeyStatus {
                            action: action.into(),
                            error: Some(msg),
                        },
                    )
                    .await;
                }
                Err(join_err) => {
                    warn!(error = %join_err, "Global shortcut worker panicked");
                }
            }
        }
    });
    tx
}

async fn run_overlay_bridge(
    paths: KovaPaths,
    overlay: OverlayHandle<OverlayState>,
    displays_store: Arc<Mutex<Vec<DisplayInfo>>>,
    app_handle: AppHandle<()>,
) {
    // Allow Rune's windowless event loop to initialize displays and shortcut backend.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let init_displays = Arc::clone(&displays_store);
    overlay.update(move |_, _| {
        capture_rune_displays(&init_displays);
    });

    info!("Kova overlay HUD connected to Rune host");
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    overlay.update(move |s, _| s.actions = Some(tx));
    let action_paths = paths.clone();
    tokio::spawn(async move {
        while let Some(request) = rx.recv().await {
            match crate::ipc::send_request(&action_paths, &request).await {
                Ok(ControlResponse::Error { message }) => {
                    warn!(%message, "Overlay action rejected")
                }
                Err(error) => warn!(%error, "Overlay action failed"),
                _ => {}
            }
        }
    });
    use kova_core::dictation::Action;
    let hotkeys = [
        (
            "dictate",
            "dictate",
            ControlRequest::Dictation {
                action: Action::Toggle,
            },
        ),
        (
            "dictate-raw",
            "dictate-raw",
            ControlRequest::Dictation {
                action: Action::Raw,
            },
        ),
        (
            "dictate-cancel",
            "dictate-cancel",
            ControlRequest::Dictation {
                action: Action::Cancel,
            },
        ),
        (
            "copy-last",
            "copy-last",
            ControlRequest::Dictation {
                action: Action::CopyLast,
            },
        ),
        ("overlay", "overlay toggle", ControlRequest::ToggleOverlay),
        ("mute", "toggle-mute", ControlRequest::ToggleMute),
        ("stop", "stop", ControlRequest::StopSpeaking),
        ("listen", "listen-now", ControlRequest::ListenNow),
        ("new", "new-conversation", ControlRequest::NewBrainSession),
    ]
    .map(|(id, action, request)| {
        (
            id,
            spawn_hotkey_worker(action, request, paths.clone(), app_handle.clone()),
        )
    });
    let mut bridge = BridgeState::new();
    let reading = bridge.reading.clone();
    overlay.update(move |s, _| s.reading = reading);
    let mut fading = false;

    loop {
        let sock = paths.control_socket();
        match crate::ipc::connect(&sock).await {
            Ok(mut stream) => {
                if let Ok(mut payload) = serde_json::to_vec(&ControlRequest::Subscribe) {
                    payload.push(b'\n');
                    if stream.write_all(&payload).await.is_ok() {
                        let mut reader = BufReader::new(stream);
                        let mut line = String::new();
                        loop {
                            let step = if fading {
                                Duration::from_millis(16)
                            } else {
                                Duration::from_millis(250)
                            };
                            tokio::select! {
                                res = reader.read_line(&mut line) => {
                                    match res {
                                        Ok(0) | Err(_) => break,
                                        Ok(_) => {
                                            if let Ok(ControlResponse::Snapshot { snapshot }) =
                                                serde_json::from_str::<ControlResponse>(line.trim())
                                            {
                                                let enabled = snapshot.config.overlay.enabled;
                                                for (id,tx) in &hotkeys {
                                                    if *id == "dictate-cancel" && !snapshot.dictation.active {
                                                        let _ = tx.send(None);
                                                        continue;
                                                    }
                                                    let shortcut=if *id=="overlay"{snapshot.config.overlay.toggle_hotkey.clone()}else{snapshot.config.panel.shortcuts.get(*id).cloned()};
                                                    let _=tx.send(shortcut);
                                                }
                                                bridge.latest_snapshot = *snapshot;
                                                fading = bridge.apply(&overlay, &displays_store, true);
                                                if !enabled {
                                                    debug!("Overlay disabled in config; hiding HUD");
                                                }
                                            }
                                            line.clear();
                                        }
                                    }
                                }
                                _ = tokio::time::sleep(step) => {
                                    fading = bridge.apply(&overlay, &displays_store, false);
                                }
                            }
                        }
                    }
                }
            }
            Err(_) => {
                // Daemon temporarily unreachable — hide overlay and retry shortly.
                if bridge.visible {
                    overlay.hide();
                    bridge.visible = false;
                    bridge.current_mode = OverlayVisualMode::Hidden;
                    bridge.current_alpha = 0.0;
                    fading = false;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(750)).await;
    }
}

pub fn overlay_view(state: &OverlayState, cx: &mut Cx<OverlayState>) -> El {
    let available = cx.window_size();
    hud_view(state, cx, available, HudSurface::Canvas)
}

fn fitted_view(state: &OverlayState, cx: &mut Cx<OverlayState>) -> El {
    hud_view(state, cx, state.available, HudSurface::Fitted)
}

fn hud_view(
    state: &OverlayState,
    cx: &mut Cx<OverlayState>,
    available: (f32, f32),
    surface: HudSurface,
) -> El {
    let dark = cx.system_dark();
    let k = &crate::ui::panel_kit(
        &state.snapshot,
        dark,
        cx.system_text_scale(),
        cx.system_increased_contrast(),
    );
    let corner = state.snapshot.config.overlay.corner;

    let reduced = state.snapshot.config.panel.reduced_motion || cx.system_reduced_motion();
    cx.reduced_motion(reduced);
    let phase = crate::tray::indicator(&state.snapshot);
    let frame = if !reduced
        && state.mode != OverlayVisualMode::Hidden
        && matches!(
            phase,
            VoicePhase::Speaking
                | VoicePhase::Capturing
                | VoicePhase::Thinking
                | VoicePhase::Listening
        ) {
        let now = cx.unix_ms();
        cx.wake_at_unix(now + 125);
        ((now / 125) % 16) as u8
    } else {
        0
    };
    let content = match state.mode {
        OverlayVisualMode::Hidden => {
            // Rune can remeasure on a placement change while hidden. Keep the last
            // fitted viewport transparent so a 1x1 layout never becomes the next fit.
            let (w, h) = match surface {
                HudSurface::Canvas => (1., 1.),
                HudSurface::Fitted => cx.window_size(),
            };
            return el().key("overlay-hidden").w(w).h(h);
        }
        OverlayVisualMode::Pill => render_pill_view(
            state,
            k,
            frame,
            available.0.min(state.snapshot.config.overlay.width as f32),
        ),
        OverlayVisualMode::ModelWarning => col()
            .key("overlay-model-warning")
            .px(16.)
            .py(10.)
            .gap(3.)
            .radius(20.)
            .fill(k.c.bg_base)
            .border(1., k.c.border_muted)
            .child(
                text("Gatekeeper model unavailable")
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base),
            )
            .child(
                text("Choose another model in Listening.")
                    .font(k.ty.caption())
                    .color(k.c.text_muted),
            ),
        OverlayVisualMode::Chat => render_chat_view(state, k, frame, available, reduced),
    };

    let faded = if state.fade_alpha < 0.999 {
        content.layer_opacity(state.fade_alpha.clamp(0.0, 1.0))
    } else {
        content
    };

    if matches!(surface, HudSurface::Fitted) {
        return faded.max_w(available.0).max_h(available.1);
    }

    // Anchor horizontally & vertically inside the transparent canvas according to the user's corner.
    let h_row = match corner {
        OverlayCorner::TopRight | OverlayCorner::BottomRight => {
            row().w_full().justify_end().child(faded)
        }
        OverlayCorner::TopLeft | OverlayCorner::BottomLeft => {
            row().w_full().justify_start().child(faded)
        }
    };

    match corner {
        OverlayCorner::TopRight | OverlayCorner::TopLeft => col()
            .key("overlay-canvas")
            .w_full()
            .h_full()
            .justify_start()
            .child(h_row),
        OverlayCorner::BottomRight | OverlayCorner::BottomLeft => col()
            .key("overlay-canvas")
            .w_full()
            .h_full()
            .justify_end()
            .child(h_row),
    }
}

fn thinking_text(snap: &RuntimeSnapshot) -> String {
    if snap.config.show_tool_summary
        && let Some(summary) = format_tool_summary(&snap.active_turn_tools)
    {
        return format!("Thinking · {summary}");
    }
    "Thinking…".into()
}

fn active_phase_text(snap: &RuntimeSnapshot) -> Option<String> {
    if snap.dictation.active {
        let text = snap.dictation.preview.trim();
        if !snap.config.dictation.live_text || text.is_empty() {
            return Some("Dictating…".into());
        }
        let start = text.char_indices().rev().nth(511).map_or(0, |(i, _)| i);
        return Some(format!(
            "{}{}",
            if start > 0 { "…" } else { "" },
            text[start..].replace(['\n', '\r'], " ")
        ));
    }
    match snap.phase {
        VoicePhase::Capturing => Some("Hearing you…".into()),
        VoicePhase::Thinking => Some(thinking_text(snap)),
        VoicePhase::Speaking => Some("Speaking…".into()),
        _ => None,
    }
}

fn waveform(snap: &RuntimeSnapshot, k: &Kit, frame: u8) -> El {
    let phase = crate::tray::indicator(snap);
    let (brightness, sweep) = crate::tray::illumination(phase, frame);
    let mut bars = row().center_y().gap(2.);
    for (i, height) in [5., 10., 14., 9., 5.].into_iter().enumerate() {
        let alpha = if phase == VoicePhase::Thinking {
            (1. - (sweep - i as f32 / 4.).abs() * 2.).max(0.35)
        } else {
            brightness
        };
        bars = bars.child(
            el().size(2., height)
                .radius(1.)
                .fill(phase_color(phase, k).alpha(alpha)),
        );
    }
    bars
}
fn overlay_actions(state: &OverlayState, k: &Kit) -> El {
    let button = |name: &'static str, request: ControlRequest| {
        row()
            .key(format!("overlay-{name}"))
            .label(name)
            .hit()
            .px(5.)
            .h(22.)
            .center_y()
            .radius(5.)
            .hover_fill(k.c.hover)
            .child(text(name).font(k.ty.caption()).color(k.c.text_base))
            .on_press(move |s: &mut OverlayState, _: &mut rune::Tx| {
                if let Some(tx) = &s.actions {
                    let _ = tx.try_send(request.clone());
                }
            })
    };
    let mut actions = row().gap(3.).shrink_by(0.);
    if state.snapshot.support_active {
        actions = actions.child(button("Stop recording", ControlRequest::SupportRecording { start: false })
            .fill(k.c.warning.icon.alpha(0.22)));
    }
    if let Some(index) = state
        .first_unread
        .as_ref()
        .and_then(|id| state.snapshot.chat.iter().position(|e| e.id == *id))
    {
        let count = state.snapshot.chat.len() - index;
        actions = actions.child(
            row()
                .key("overlay-unread")
                .hit()
                .px(5.)
                .h(22.)
                .center_y()
                .radius(5.)
                .hover_fill(k.c.hover)
                .child(
                    text(format!("↓ {count} new"))
                        .font(k.ty.caption())
                        .color(k.c.text_base),
                )
                .on_press(|s: &mut OverlayState, tx: &mut rune::Tx| {
                    s.reading.lock().unwrap().interact();
                    if let Some(id) = &s.first_unread {
                        tx.scroll_into_view(format!("overlay-entry-{id}"));
                    }
                }),
        );
    }
    if state.snapshot.dictation.active {
        if state.mode == OverlayVisualMode::Chat {
            return actions.child(button("Dismiss", ControlRequest::DismissOverlay));
        }
        return actions.child(button(
            "Cancel",
            ControlRequest::Dictation {
                action: kova_core::dictation::Action::Cancel,
            },
        ));
    }
    if state.snapshot.phase == VoicePhase::Capturing {
        actions = actions.child(button("Cancel", ControlRequest::CancelCapture));
    } else if matches!(
        state.snapshot.phase,
        VoicePhase::Thinking | VoicePhase::Speaking
    ) {
        actions = actions.child(button("Cancel", ControlRequest::StopSpeaking));
    }
    if state.snapshot.support_active && state.mode == OverlayVisualMode::Pill {
        return actions;
    }
    actions.child(button("Dismiss", ControlRequest::DismissOverlay))
}

fn render_pill_view(state: &OverlayState, k: &Kit, frame: u8, width: f32) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config.overlay;
    let opacity = cfg.opacity.clamp(0.25, 1.0);
    let (label, _dot_color) = if let Some(active) = active_phase_text(snap) {
        (active, phase_color(snap.phase, k))
    } else if state.waiting_for_response {
        ("Waiting for response…".into(), k.c.success.icon)
    } else {
        (state.last_pill_label.clone(), k.c.text_muted)
    };

    let bg = k.c.bg_base.alpha(opacity);
    let border = k.c.border_muted.alpha((opacity + 0.14).min(1.0));

    let live = snap.dictation.active
        && snap.config.dictation.live_text
        && !snap.dictation.preview.is_empty();
    let label = text(label).font(k.ty.ui_medium).color(k.c.text_base);
    let content = if live {
        col()
            .key("dictation-lines")
            .max_w((width - 150.).clamp(80., 460.))
            .max_h(k.ty.ui_medium.line_height * 3.)
            .scroll(ScrollSpec::stick_bottom())
            .child(label.wrap().w_full())
    } else {
        label.truncate()
    };
    row()
        .key("overlay-pill")
        .min_w(PILL_MIN_WIDTH)
        .px(14.0)
        .py(9.0)
        .center_y()
        .gap(8.0)
        .radius(20.)
        .fill(bg)
        .border(1.0, border)
        .child(waveform(snap, k, frame))
        .child(content)
        .child(overlay_actions(state, k))
}

fn is_overlay_notice(entry: &ChatEntry) -> bool {
    entry.role == TurnRole::System
        && entry.title.as_deref().is_some_and(|title| {
            title == crate::daemon::BRAIN_FAILURE_TITLE
                || title == crate::daemon::SCREEN_CAPTURE_BLOCKED_TITLE
        })
}

/// Count exchanges, not individual replies. Keep proactive notices before the first user turn bounded.
fn overlay_messages(snap: &RuntimeSnapshot) -> &[ChatEntry] {
    let chat = &snap.chat;
    if snap.preview_overlay {
        return chat;
    }
    // STT enters Thinking before the new user entry exists. The current tail
    // still belongs to the previous exchange until the Brain accepts a turn.
    if !snap.dictation.active && (snap.phase == VoicePhase::Capturing
        || (snap.phase == VoicePhase::Thinking && !snap.brain_pending
            && chat.last().is_some_and(|e| e.role == TurnRole::Assistant))) {
        return &[];
    }
    if snap.config.output_mode == OutputMode::VoiceOnly
        && chat.last().is_some_and(is_overlay_notice)
    {
        return &chat[chat.len() - 1..];
    }
    let cap = snap.config.overlay.max_messages.clamp(1, 6);
    let mut start = chat.len().saturating_sub(cap);
    if let Some(i) = chat.iter().rposition(|e| e.role == TurnRole::User) {
        start = start.max(i);
    }
    // Worker notifications start a Brain turn without a visible user bubble.
    if let Some(notice) = snap.recent_turns.iter().rev().find(|t| {
        t.role == TurnRole::System
            && (t.text.starts_with("[Worker finished:") || t.text.starts_with("[Worker update:"))
    }) {
        while start < chat.len() && chat[start].timestamp_ms < notice.timestamp_ms {
            start += 1;
        }
    }
    &chat[start..]
}

fn render_chat_view(
    state: &OverlayState,
    k: &Kit,
    frame: u8,
    canvas: (f32, f32),
    reduced: bool,
) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config.overlay;
    let opacity = cfg.opacity.clamp(0.25, 1.0);
    let bg = k.c.bg_base.alpha(opacity);
    let border = k.c.border_muted.alpha((opacity + 0.14).min(1.0));
    let rich = snap.chat.last().is_some_and(|e| {
        e.role != TurnRole::User
            && (e.markdown.len() > 240
                || e.markdown.contains('|')
                || e.markdown.contains("```")
                || !e.attachments.is_empty())
    });
    let base = cfg.width.clamp(300, 760) as f32;
    let full_w = state
        .history_size
        .map(|size| size.0)
        .unwrap_or_else(|| {
            if rich || snap.dictation.active {
                (base + 198.).min(638.).max(base)
            } else {
                base
            }
        })
        .min(canvas.0);
    let ew = state.expand_width.clamp(0.0, 1.0);
    let eh = state.expand_height.clamp(0.0, 1.0);
    let card_w = PILL_MIN_WIDTH + (full_w - PILL_MIN_WIDTH) * ew;
    let card_radius = 20.0 - 6.0 * ew; // Morphs smoothly from pill (20) -> card (14).

    let status_text = if snap.phase == VoicePhase::Speaking && !snap.dictation.active {
        "Speaking…".into()
    } else if snap.brain_pending || snap.phase == VoicePhase::Thinking {
        thinking_text(snap)
    } else if snap.dictation.active {
        "Chat".into()
    } else if state.waiting_for_response {
        "Waiting for response…".into()
    } else if let Some(label) = active_phase_text(snap) {
        label
    } else if snap.overlay_pinned {
        "Pinned".into()
    } else {
        snap.status_label().into()
    };
    let header = row()
        .key("overlay-header")
        .w_full()
        .center_y()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .center_y()
                .gap(7.0)
                .child(waveform(snap, k, frame))
                .child(text("Kova").font(k.ty.ui_medium).color(k.c.text_base)),
        )
        .child(
            text(status_text)
                .font(k.ty.caption())
                .truncate()
                .color(k.c.text_muted),
        )
        .child(overlay_actions(state, k));

    let draft_h = if snap.dictation.active {
        if snap.config.dictation.live_text {
            (42. + 3. * k.ty.ui_medium.line_height).min((canvas.1 * 0.42).max(36.))
        } else {
            36.
        }
    } else {
        0.
    };
    let max_feed_h = (canvas.1.min(674.)
        - CARD_CHROME_HEIGHT
        - (k.ty.ui_medium.line_height - 22.).max(0.)
        - draft_h
        - if snap.dictation.active { 10. } else { 0. })
    .max(1.);
    let current = overlay_messages(snap);
    let earlier = if snap.config.output_mode == OutputMode::VoiceOnly
        || current.is_empty()
        || current.last().is_some_and(is_overlay_notice)
    {
        &[][..]
    } else {
        &snap.chat[..snap.chat.len() - current.len()]
    };
    let inner_content_w = (full_w - 28.0).max(200.0);
    let mut feed = col()
        .key("overlay-feed-measured")
        .w(inner_content_w)
        .shrink_by(0.0)
        .gap(ENTRY_GAP)
        .on_layout(|s: &mut OverlayState, rect| {
            let h = rect[3];
            if h.is_finite() && h > 1.0 {
                s.measured_feed_height = h;
            }
        });

    let entry_view = |entry: &ChatEntry, reveal| {
        let body = entry::entry_view(state, entry, reveal, inner_content_w, k);
        if state.first_unread.as_ref() == Some(&entry.id) {
            col()
                .w_full()
                .gap(6.)
                .child(
                    text("New messages")
                        .key("overlay-divider")
                        .font(k.ty.caption())
                        .color(k.c.success.icon),
                )
                .child(body)
        } else {
            body
        }
    };
    if snap.chat.is_empty() && snap.phase != VoicePhase::Capturing {
        feed = feed.child(
            text("No messages yet — talk to Kova or send a message in Chat.")
                .font(k.ty.caption())
                .color(k.c.text_muted)
                .wrap(),
        );
    } else {
        for entry in current {
            feed = feed.child(entry_view(
                entry,
                if !reduced && snap.chat.last().is_some_and(|e| e.id == entry.id) {
                    state.reveal_end
                } else {
                    None
                },
            ));
        }
    }

    if !snap.dictation.active
        && let Some(draft) = snap.live_message()
    {
        feed = feed.child(crate::ui::live_message_row(draft, inner_content_w, k));
    }
    let target_viewport_h = state
        .history_size
        .map(|size| size.1)
        .unwrap_or_else(|| state.measured_feed_height.max(1.))
        .min(max_feed_h);
    let is_bottom_corner = matches!(
        cfg.corner,
        OverlayCorner::BottomRight | OverlayCorner::BottomLeft
    );
    let feed_viewport = if eh < 0.999 {
        let cur_h = (target_viewport_h * eh).max(0.0);
        let clip_box = col()
            .key("overlay-curtain")
            .w_full()
            .h(cur_h)
            .clip_rounded(0.0);
        if is_bottom_corner {
            clip_box.justify_start().child(feed)
        } else {
            clip_box.justify_end().child(feed)
        }
    } else {
        let mut content = col().w(inner_content_w).shrink_by(0.).gap(ENTRY_GAP);
        for entry in earlier {
            content = content.child(entry_view(entry, None));
        }
        col()
            .key("overlay-chat-scroll")
            .w_full()
            .h(target_viewport_h)
            .min_h(0.0)
            .scroll(ScrollSpec::stick_bottom())
            .on_scroll_offset({
                let reading = state.reading.clone();
                move |pos| {
                    if pos.source == rune::ScrollSource::Direct {
                        reading.lock().unwrap().interact();
                    }
                }
            })
            .on_scroll_tail_gap_if(12., move |s: &mut OverlayState, far| {
                s.reading.lock().unwrap().history = far;
                s.history_size = far.then_some((full_w, target_viewport_h));
                if !far {
                    s.first_unread = None;
                }
                std::mem::replace(&mut s.reading_history, far) != far
            })
            .child(content.child(feed))
    };

    let card_gap = 10.0 * eh;
    let card = col()
        .key("overlay-chat-card")
        .w(card_w)
        .px(14.0)
        .py(11.0)
        .gap(card_gap)
        .radius(card_radius)
        .clip_rounded(card_radius)
        .fill(bg)
        .border(1.0, border)
        .child(header)
        .child(feed_viewport);

    let card = if snap.dictation.active {
        card.child(dictation_footer(state, k, frame, draft_h, full_w))
    } else {
        card
    };
    if state.fade_alpha > 0. && eh >= 0.999 {
        card.hit()
            .on_hover_change(|s: &mut OverlayState, over, _| {
                let mut r = s.reading.lock().unwrap();
                if !over && r.hovered && r.touched.is_some() {
                    r.interact();
                }
                r.hovered = over;
            })
            .on_pressing_change(|s: &mut OverlayState, down, _| {
                if down {
                    s.reading.lock().unwrap().interact();
                }
            })
    } else {
        card
    }
}

fn dictation_footer(state: &OverlayState, k: &Kit, frame: u8, height: f32, width: f32) -> El {
    use kova_core::dictation::Action;
    let snap = &state.snapshot;
    let button = |label: &'static str, action: Action| {
        row()
            .key(format!("dictation-{label}"))
            .label(label)
            .hit()
            .px(6.)
            .h(24.)
            .center_y()
            .hover_fill(k.c.hover)
            .radius(5.)
            .child(text(label).font(k.ty.caption()).color(k.c.text_base))
            .on_press(move |s: &mut OverlayState| {
                if s.snapshot.dictation.active
                    && let Some(tx) = &s.actions
                {
                    let _ = tx.try_send(ControlRequest::Dictation {
                        action: action.clone(),
                    });
                }
            })
    };
    let label = if width >= 400. {
        format!("Dictating · {:?}", snap.config.dictation.destination)
    } else {
        "Dictating".into()
    };
    let controls = row()
        .w_full()
        .center_y()
        .justify_between()
        .child(
            row()
                .gap(6.)
                .center_y()
                .child(waveform(snap, k, frame))
                .child(text(label).font(k.ty.ui_medium).color(k.c.success.icon)),
        )
        .child(
            row()
                .child(button("Cancel", Action::Cancel))
                .child(button("Finish", Action::Stop)),
        );
    let mut footer = col()
        .key("overlay-dictation")
        .shrink_by(0.)
        .w_full()
        .h(height)
        .gap(5.)
        .child(el().w_full().h(1.).fill(k.c.border_muted))
        .child(controls);
    if snap.config.dictation.live_text && height > 42. {
        let draft = if snap.dictation.preview.is_empty() {
            "Listening…".into()
        } else {
            active_phase_text(snap).unwrap_or_default()
        };
        footer = footer.child(
            col()
                .key("dictation-preview")
                .w_full()
                .h(height - 36.)
                .scroll(ScrollSpec::stick_bottom())
                .child(
                    text(draft)
                        .font(k.ty.ui_medium)
                        .wrap()
                        .w_full()
                        .color(k.c.text_base),
                ),
        );
    }
    footer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_advances_one_at_a_time_and_history_gets_the_whole_queue() {
        let now = Instant::now();
        let chat: Vec<_> = (0..24)
            .map(|i| assistant_msg(&i.to_string(), "Update"))
            .collect();
        let mut queue = Arrivals::default();
        assert_eq!(queue.advance(&[], now, false), 0);
        assert_eq!(queue.advance(&chat, now, true), 1);
        assert_eq!(queue.advance(&chat, now + Duration::from_secs(2), true), 1);
        assert_eq!(queue.advance(&chat, now + Duration::from_secs(4), true), 2);
        assert_eq!(
            queue.advance(&chat, now + Duration::from_secs(5), false),
            24
        );
        assert_eq!(queue.advance(&chat, now + Duration::from_secs(6), true), 24);
        assert!(queue.ready.is_none());
    }

    #[test]
    fn reading_outlives_follow_up_without_extending_capture_or_blocking_dismiss() {
        let now = Instant::now();
        let mut ctrl = OverlayController::new();
        let mut snap = snap_with_overlay(true);
        ctrl.sync_at(&snap, now, 1000);
        snap.chat.push(assistant_msg("answer", "Done"));
        snap.follow_up_until_ms = Some(6000);
        ctrl.sync_at(&snap, now, 1000);
        let reading = Reading {
            touched: Some(now),
            ..Default::default()
        };
        ctrl.read_until = reading.deadline(now);
        let later = ctrl.sync_at(&snap, now + Duration::from_secs(119), 120000);
        assert!(!later.waiting_for_response);
        assert_eq!(later.alpha, 1.);
        assert_eq!(later.mode, OverlayVisualMode::Chat);
        snap.overlay_dismissed = true;
        assert_eq!(
            ctrl.sync_at(&snap, now + Duration::from_secs(119), 120000)
                .mode,
            OverlayVisualMode::Hidden
        );
    }

    #[test]
    fn question_click_preserves_original_and_extends_reading() {
        let mut state = OverlayState::default();
        state.mode = OverlayVisualMode::Chat;
        state.snapshot = snap_with_overlay(true);
        let original = "Can you check this detail? ".repeat(8);
        let mut question = assistant_msg("question", &original);
        question.role = TurnRole::User;
        state.snapshot.chat.push(question);
        let mut rt =
            rune::Runtime::new(state, overlay_view, (638., 720.), rune::Env::new(true, 1.));
        for i in 0..3 {
            for j in 0..24 {
                rt.frame(i as f64 + j as f64 / 60.);
            }
            assert_eq!(rt.state.snapshot.chat[0].markdown, original);
            assert_eq!(rt.find("overlay-md-question").is_some(), i == 1);
            if i == 2 {
                break;
            }
            let (x, y) = rt.find("overlay-question-toggle-question").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }
        assert!(rt.state.reading.lock().unwrap().touched.is_some());
    }

    fn element_rect(rt: &rune::Runtime<OverlayState>, key: &str) -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
            .rect
    }

    fn entry_has_visible_label(
        rt: &rune::Runtime<OverlayState>,
        entry_key: &str,
        label: &str,
    ) -> bool {
        let entry = element_rect(rt, entry_key);
        rt.elements().iter().any(|e| {
            e.text.as_deref() == Some(label)
                && e.opacity > 0.0
                && e.rect[2] > 0.0
                && e.rect[3] > 0.0
                && e.rect[0] >= entry[0] - 1.0
                && e.rect[1] >= entry[1] - 1.0
                && e.rect[0] + e.rect[2] <= entry[0] + entry[2] + 1.0
                && e.rect[1] + e.rect[3] <= entry[1] + entry[3] + 1.0
        })
    }

    fn render_chat_fixture(
        width: u32,
        canvas_width: f32,
        height: f32,
        chat: Vec<ChatEntry>,
    ) -> rune::Runtime<OverlayState> {
        let mut state = OverlayState::default();
        state.snapshot = snap_with_overlay(true);
        state.snapshot.config.overlay.width = width;
        state.snapshot.config.overlay.max_messages = 6;
        state.snapshot.chat = chat;
        state.mode = OverlayVisualMode::Chat;
        let mut rt = rune::Runtime::new(
            state,
            overlay_view,
            (canvas_width, height),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.016);
        rt
    }

    fn user_msg(id: &str, body: &str) -> ChatEntry {
        ChatEntry {
            role: TurnRole::User,
            title: None,
            tools_used: vec![],
            ..assistant_msg(id, body)
        }
    }

    #[test]
    fn chat_keeps_user_right_and_kova_left_on_small_and_normal_overlays() {
        for (width, canvas_width) in [(300, 320.0), (440, 638.0)] {
            let rt = render_chat_fixture(
                width,
                canvas_width,
                720.0,
                vec![
                    user_msg("user-short", "Short question"),
                    assistant_msg("kova-short", "Short answer"),
                ],
            );
            let card = element_rect(&rt, "overlay-chat-card");
            let user_entry = element_rect(&rt, "overlay-entry-user-short");
            let kova_entry = element_rect(&rt, "overlay-entry-kova-short");
            let user_md = element_rect(&rt, "overlay-md-user-short");
            let kova_md = element_rect(&rt, "overlay-md-kova-short");

            assert!(
                user_md[0] > kova_md[0] + 24.0,
                "user markdown should sit to the right of Kova at width {width}: user={user_md:?} kova={kova_md:?}"
            );
            assert!(
                kova_md[0] <= kova_entry[0] + 24.0,
                "Kova markdown should start at the left of its entry at width {width}: entry={kova_entry:?} md={kova_md:?}"
            );
            assert!(
                user_entry[0] + user_entry[2] - (user_md[0] + user_md[2]) <= 48.0,
                "user markdown should end near the right edge of its entry at width {width}: entry={user_entry:?} md={user_md:?}"
            );
            assert!(
                user_md[0] + user_md[2] > kova_md[0] + kova_md[2],
                "user markdown should end to the right of Kova at width {width}: user={user_md:?} kova={kova_md:?}"
            );
            assert!(
                card[0] <= kova_md[0]
                    && kova_md[0] + kova_md[2] <= card[0] + card[2]
                    && card[0] <= user_md[0]
                    && user_md[0] + user_md[2] <= card[0] + card[2],
                "both messages should remain inside the card at width {width}: card={card:?} user={user_md:?} kova={kova_md:?}"
            );
            assert!(
                entry_has_visible_label(&rt, "overlay-entry-user-short", "You"),
                "user header label should be visible at width {width}"
            );
            assert!(
                entry_has_visible_label(&rt, "overlay-entry-kova-short", "Kova"),
                "assistant header label should be visible at width {width}"
            );
        }
    }

    #[test]
    fn folded_question_keeps_name_right_and_expands_multiline_text_from_left() {
        let question = "First line of a folded question\nSecond line of the same question";
        for (width, canvas_width) in [(300, 320.0), (440, 638.0)] {
            let mut rt = render_chat_fixture(
                width,
                canvas_width,
                720.0,
                vec![
                    user_msg("folded-question", question),
                    assistant_msg("answer", "Short answer"),
                ],
            );
            let kova_entry = element_rect(&rt, "overlay-entry-answer");
            let kova_md = element_rect(&rt, "overlay-md-answer");
            let folded_entry = element_rect(&rt, "overlay-entry-folded-question");
            assert!(
                rt.elements()
                    .iter()
                    .all(|e| e.key.as_deref() != Some("overlay-md-folded-question")),
                "folded question should not expose its markdown body at width {width}"
            );
            assert!(
                kova_md[0] <= kova_entry[0] + 24.0,
                "Kova markdown should stay left-aligned at width {width}: entry={kova_entry:?} md={kova_md:?}"
            );
            let folded_toggle = element_rect(&rt, "overlay-question-toggle-folded-question");
            assert!(
                rt.elements().iter().any(|e| e.text.as_deref() == Some("You")
                    && (e.rect[0] + e.rect[2] - folded_entry[0] - folded_entry[2]).abs() < 5.),
                "folded question should keep the name at the right edge"
            );
            assert!(
                folded_entry[0] + folded_entry[2] - (folded_toggle[0] + folded_toggle[2]) <= 48.0,
                "folded question toggle should end near the right edge at width {width}: entry={folded_entry:?} toggle={folded_toggle:?}"
            );
            assert!(
                entry_has_visible_label(&rt, "overlay-entry-folded-question", "You"),
                "folded question should keep the You label visible at width {width}"
            );
            assert!(
                entry_has_visible_label(&rt, "overlay-entry-answer", "Kova"),
                "Kova label should stay visible at width {width}"
            );

            let (x, y) = rt
                .find("overlay-question-toggle-folded-question")
                .unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            for tick in 0..8 {
                rt.frame(1.0 + tick as f64 / 60.0);
            }
            assert!(rt.state.expanded_questions.contains("folded-question"));
            let expanded_entry = element_rect(&rt, "overlay-entry-folded-question");
            let expanded_toggle = element_rect(&rt, "overlay-question-toggle-folded-question");
            let expanded_md = element_rect(&rt, "overlay-md-folded-question");

            assert!(
                (expanded_md[0] - kova_md[0]).abs() < 2.,
                "multiline text should start at the left edge: md={expanded_md:?} kova={kova_md:?}"
            );
            assert!(
                rt.elements().iter().any(|e| e.text.as_deref() == Some("You")
                    && (e.rect[0] + e.rect[2] - expanded_entry[0] - expanded_entry[2]).abs() < 5.),
                "expanded question should keep the name at the right edge"
            );
            assert!(
                expanded_entry[0] + expanded_entry[2] - (expanded_toggle[0] + expanded_toggle[2]) <= 48.0
                    && expanded_entry[0] + expanded_entry[2]
                        - (expanded_md[0] + expanded_md[2])
                        <= 48.0,
                "expanded question toggle and markdown should end near the right edge at width {width}: entry={expanded_entry:?} toggle={expanded_toggle:?} md={expanded_md:?}"
            );
            assert!(
                ((folded_toggle[0] + folded_toggle[2])
                    - (expanded_toggle[0] + expanded_toggle[2]))
                    .abs()
                    <= 4.0
                    && ((expanded_md[0] + expanded_md[2])
                        - (expanded_toggle[0] + expanded_toggle[2]))
                        .abs()
                        <= 4.0,
                "folded/expanded toggles and expanded markdown should share the right edge at width {width}: folded={folded_toggle:?} expanded={expanded_toggle:?} md={expanded_md:?}"
            );
            assert!(
                entry_has_visible_label(&rt, "overlay-entry-folded-question", "You"),
                "expanded question should keep the You label visible at width {width}"
            );
            assert!(
                entry_has_visible_label(&rt, "overlay-entry-answer", "Kova"),
                "Kova label should stay visible after expansion at width {width}"
            );
        }
    }

    #[test]
    fn combined_panel_keeps_header_and_draft_fixed_during_unread_arrivals() {
        for (w, h) in [(638., 800.), (320., 410.)] {
            let mut state = OverlayState::default();
            let (send, mut recv) = tokio::sync::mpsc::channel(4);
            state.actions = Some(send);
            let mut snap = snap_with_overlay(true);
            snap.phase = VoicePhase::Capturing;
            snap.brain_pending = true;
            snap.dictation.active = true;
            snap.dictation.preview = "My independent draft. ".repeat(100);
            snap.config.dictation.live_text = true;
            snap.chat
                .push(assistant_msg("old", &"Earlier reply.\n\n".repeat(100)));
            assert_eq!(
                OverlayController::new().sync(&snap, Instant::now()).mode,
                OverlayVisualMode::Chat
            );
            state.mode = OverlayVisualMode::Chat;
            state.snapshot = snap;
            let mut rt = rune::Runtime::new(state, overlay_view, (w, h), rune::Env::new(true, 1.));
            for i in 0..12 {
                rt.frame(i as f64 / 60.);
            }
            let header = rt.find("overlay-header").unwrap();
            let draft = rt.find("overlay-dictation").unwrap();
            assert!(draft.1 < h && draft.1 > header.1);
            let (x, y) = rt.find("overlay-chat-scroll").unwrap();
            rt.wheel(x, y, 80.);
            for i in 12..40 {
                rt.frame(i as f64 / 60.);
            }
            assert!(rt.state.reading.lock().unwrap().touched.is_some());
            rt.update(|_, tx| tx.scroll_to_instant("overlay-chat-scroll", 0., 100.));
            for i in 40..50 {
                rt.frame(i as f64 / 60.);
            }
            assert!(rt.state.reading_history);
            let offset = rt.scroll_offset_f64("overlay-chat-scroll");
            rt.update(|s, _| {
                let mut snap = s.snapshot.clone();
                snap.brain_pending = false;
                snap.chat.push(assistant_msg("one", "First"));
                snap.chat.push(assistant_msg("two", "Second"));
                s.replace_chat(snap, false);
            });
            for i in 50..66 {
                rt.frame(i as f64 / 60.);
            }
            assert_eq!(rt.scroll_offset_f64("overlay-chat-scroll"), offset);
            assert_eq!(rt.state.first_unread.as_deref(), Some("one"));
            assert_eq!(rt.find("overlay-header"), Some(header));
            assert_eq!(rt.find("overlay-dictation"), Some(draft));
            for (i, key) in [
                "overlay-unread",
                "dictation-Finish",
                "dictation-Cancel",
                "overlay-Dismiss",
            ]
            .iter()
            .enumerate()
            {
                let (x, y) = rt.find(key).unwrap();
                assert!(x > 0. && x < w && y > 0. && y < h, "{key}: {x},{y}");
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                for j in 0..32 {
                    rt.frame(2. + i as f64 + j as f64 / 60.);
                }
                if i == 0 {
                    assert!(rt.scroll_offset_f64("overlay-chat-scroll").unwrap().1 > 100.);
                }
            }
            assert!(matches!(
                recv.try_recv(),
                Ok(ControlRequest::Dictation {
                    action: kova_core::dictation::Action::Stop
                })
            ));
            assert!(matches!(
                recv.try_recv(),
                Ok(ControlRequest::Dictation {
                    action: kova_core::dictation::Action::Cancel
                })
            ));
            assert!(matches!(
                recv.try_recv(),
                Ok(ControlRequest::DismissOverlay)
            ));
        }
    }

    #[test]
    fn brain_failure_reveals_once_and_respects_dismissal_and_dictation() {
        for mode in [
            OutputMode::ChatOnly,
            OutputMode::VoiceOnly,
            OutputMode::Both,
        ] {
            let mut snap = snap_with_overlay(true);
            snap.config.output_mode = mode;
            let mut ctrl = OverlayController::new();
            let now = Instant::now();
            snap.chat
                .push(assistant_msg("old", "Previous private reply"));
            ctrl.sync(&snap, now);
            let reason = kova_opencode::watcher::execution_error(&serde_json::json!({
                "error":{"type":"provider.invalid-request","status":400}
            }));
            let mut entry = assistant_msg("failure", &reason);
            entry.role = TurnRole::System;
            entry.title = Some(crate::daemon::BRAIN_FAILURE_TITLE.into());
            snap.chat.push(entry);
            assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Chat);
            assert!(
                overlay_messages(&snap)
                    .last()
                    .unwrap()
                    .markdown
                    .contains("New conversation")
            );
            if mode == OutputMode::VoiceOnly {
                assert_eq!(overlay_messages(&snap).len(), 1);
            }
            snap.dictation.active = true;
            assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Chat);
            snap.dictation.active = false;
            snap.overlay_dismissed = true;
            assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Hidden);
            snap.overlay_dismissed = false;
            assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Hidden);
        }
    }

    #[test]
    fn blocked_screenshot_notice_reveals_once_even_in_voice_only() {
        let mut snap = snap_with_overlay(true);
        snap.config.output_mode = OutputMode::VoiceOnly;
        let mut ctrl = OverlayController::new();
        let now = Instant::now();
        ctrl.sync(&snap, now);
        let mut entry = assistant_msg("blocked", "No screenshot was taken.");
        entry.role = TurnRole::System;
        entry.title = Some(crate::daemon::SCREEN_CAPTURE_BLOCKED_TITLE.into());
        snap.chat.push(entry);
        assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Chat);
        assert_eq!(overlay_messages(&snap).len(), 1);
        assert!(
            overlay_messages(&snap)[0]
                .markdown
                .contains("No screenshot was taken.")
        );
        snap.overlay_dismissed = true;
        assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Hidden);
        snap.overlay_dismissed = false;
        assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Hidden);
    }

    #[test]
    fn only_the_fitted_surface_accepts_input_across_its_bounds() {
        use OverlayVisualMode::{Chat, Hidden, ModelWarning, Pill};
        for (surface, active) in [
            (HudSurface::Canvas, OverlayInput::Regions),
            (HudSurface::Fitted, OverlayInput::All),
        ] {
            let spec = surface.spec((638., 900.), OverlayCorner::BottomRight);
            assert_eq!(spec.options.keys, KeyPolicy::None);
            assert_eq!(spec.options.input, OverlayInput::None);
            for mode in [Hidden, ModelWarning, Chat, Pill] {
                assert_eq!(surface.input(mode, 0.), OverlayInput::None);
                let expected = if matches!(mode, Chat | Pill) {
                    active
                } else {
                    OverlayInput::None
                };
                assert_eq!(surface.input(mode, 1.), expected);
            }
        }
    }

    #[test]
    fn fitted_hud_has_no_canvas_and_routes_the_first_press_to_dismiss() {
        // Runtime fixes the root to its viewport. Measure the widget as an
        // unstretched child first, then exercise the actual spec at that size.
        fn measure(s: &OverlayState, cx: &mut Cx<OverlayState>) -> El {
            row().items_start().child(fitted_view(s, cx))
        }
        for (mode, key) in [
            (OverlayVisualMode::Pill, "overlay-pill"),
            (OverlayVisualMode::Chat, "overlay-chat-card"),
        ] {
            let make_state = || {
                let mut state = OverlayState::default();
                state.mode = mode;
                state.snapshot = snap_with_overlay(true);
                state.snapshot.config.overlay.width = 440;
                state.available = (638., 900.);
                state
            };
            let mut probe = rune::Runtime::new(
                make_state(),
                measure,
                (638., 900.),
                rune::Env::new(true, 1.5),
            );
            probe.frame(0.);
            let [_, _, w, h] = element_rect(&probe, key);
            assert!(w > 0. && w < 638. && h > 0. && h < 900., "{key}: {w}x{h}");
            let mut state = make_state();
            let (send, mut recv) = tokio::sync::mpsc::channel(2);
            state.actions = Some(send);
            let spec =
                HudSurface::Fitted.spec(state.available, state.snapshot.config.overlay.corner);
            assert_eq!(spec.size, (638., 674.));
            let mut rt = rune::Runtime::new(state, spec.view, (w, h), rune::Env::new(true, 1.5));
            rt.frame(0.);
            assert!(rt.find("overlay-canvas").is_none());
            let (x, y) = rt.find("overlay-Dismiss").unwrap();
            assert!(x > 0. && x < w && y > 0. && y < h);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.016);
            assert!(matches!(
                recv.try_recv(),
                Ok(ControlRequest::DismissOverlay)
            ));
            assert!(recv.try_recv().is_err());
        }
    }

    #[test]
    fn fitted_chat_keeps_its_size_across_hidden_and_live_corner_changes() {
        // As above, measure the root as a child so Runtime doesn't force it
        // to fill the viewport and mask a collapsed hidden placeholder.
        fn measure(s: &OverlayState, cx: &mut Cx<OverlayState>) -> El {
            row().items_start().child(fitted_view(s, cx))
        }
        let mut state = OverlayState::default();
        state.snapshot = snap_with_overlay(true);
        state.snapshot.overlay_pinned = true;
        state.snapshot.config.overlay.width = 440;
        state.snapshot.config.overlay.corner = OverlayCorner::TopRight;
        state.available = (638., 928.);
        state.measured_feed_height = 1.;
        state.mode = OverlayVisualMode::Chat;
        let mut rt = rune::Runtime::new(state, measure, (638., 674.), rune::Env::new(true, 1.5));
        rt.frame(0.);
        // Let the feed height animation settle before saving the viewport.
        for frame in 1..=20 {
            rt.frame(frame as f64 * 0.016);
        }
        let [_, _, w, h] = element_rect(&rt, "overlay-chat-card");
        assert_eq!(w, 440.);
        assert!(h > 33.);
        rt.set_viewport((w, h), 1.5);
        rt.update(|s, _| s.mode = OverlayVisualMode::Hidden);
        rt.frame(0.4);
        rt.update(|s, _| s.snapshot.config.overlay.corner = OverlayCorner::TopLeft);
        rt.frame(0.5);
        assert_eq!(element_rect(&rt, "overlay-hidden"), [0., 0., w, h]);
        assert!(rt.find("overlay-Dismiss").is_none());

        for (t, corner) in [(0.6, OverlayCorner::TopLeft), (0.7, OverlayCorner::BottomLeft)] {
            rt.update(move |s, _| {
                s.mode = OverlayVisualMode::Chat;
                s.snapshot.config.overlay.corner = corner;
            });
            rt.frame(t);
            assert_eq!(element_rect(&rt, "overlay-chat-card"), [0., 0., w, h]);
            let (x, y) = rt.find("overlay-Dismiss").unwrap();
            assert!(x > 0. && x < w && y > 0. && y < h);
        }
    }

    #[test]
    fn recording_can_be_stopped_from_pill_or_chat() {
        for mode in [OverlayVisualMode::Pill, OverlayVisualMode::Chat] {
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            let mut state = OverlayState::default();
            state.actions = Some(tx);
            state.snapshot = snap_with_overlay(true);
            state.snapshot.support_active = true;
            state.snapshot.config.overlay.width = 300;
            state.mode = mode;
            let mut rt = rune::Runtime::new(state, overlay_view, (340., 400.), rune::Env::new(true, 1.));
            rt.frame(0.);
            let (x, y) = rt.find("overlay-Stop recording").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.016);
            assert!(matches!(rx.try_recv(), Ok(ControlRequest::SupportRecording { start: false })));
        }
    }

    #[test]
    fn overlay_buttons_route_without_cancelling_on_dismiss() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let mut state = OverlayState::default();
        state.actions = Some(tx);
        state.snapshot = snap_with_overlay(true);
        state.snapshot.phase = VoicePhase::Thinking;
        state.snapshot.config.overlay.width = 300;
        state.mode = OverlayVisualMode::Chat;
        let mut rt =
            rune::Runtime::new(state, overlay_view, (340., 400.), rune::Env::new(true, 1.));
        for (i, key) in ["overlay-Dismiss", "overlay-Cancel", "overlay-Cancel"]
            .iter()
            .enumerate()
        {
            if i > 0 {
                rt.update(move |s, _| {
                    s.mode = OverlayVisualMode::Pill;
                    s.snapshot.dictation.active = i == 2;
                });
            }
            rt.frame(i as f64);
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(i as f64 + 0.01);
        }
        assert!(matches!(rx.try_recv(), Ok(ControlRequest::DismissOverlay)));
        assert!(matches!(rx.try_recv(), Ok(ControlRequest::StopSpeaking)));
        assert!(matches!(
            rx.try_recv(),
            Ok(ControlRequest::Dictation {
                action: kova_core::dictation::Action::Cancel
            })
        ));
    }

    #[test]
    fn dictation_pill_grows_left_then_down_and_caps_height() {
        let mut st = OverlayState::default();
        st.snapshot = snap_with_overlay(true);
        st.snapshot.config.overlay.corner = OverlayCorner::TopRight;
        st.snapshot.dictation.active = true;
        st.mode = OverlayVisualMode::Pill;
        let mut rt = rune::Runtime::new(st, overlay_view, (440., 300.), rune::Env::new(true, 1.));
        let mut rects = Vec::new();
        for (i, n) in [1, 6, 40, 200].into_iter().enumerate() {
            rt.update(move |s, _| s.snapshot.dictation.preview = "message ".repeat(n));
            rt.frame(i as f64);
            rt.frame(i as f64 + 0.1);
            rects.push(
                rt.elements()
                    .iter()
                    .find(|e| e.key.as_deref() == Some("overlay-pill"))
                    .unwrap()
                    .rect,
            );
        }
        let r = &rects;
        assert!(
            r[1][0] < r[0][0] && r[2][3] > r[1][3] && r[2] == r[3] && r[2][3] < 100.,
            "{r:?}"
        );
    }

    #[test]
    fn dictation_preserves_pinned_chat_and_hides_disabled_preview() {
        let mut snap = snap_with_overlay(true);
        snap.overlay_pinned = true;
        snap.phase = VoicePhase::Capturing;
        snap.dictation.active = true;
        snap.dictation.preview = "One line of dictated words followed by another line\ncafé".into();
        let mut controller = OverlayController::new();
        assert_eq!(
            controller.sync(&snap, Instant::now()).mode,
            OverlayVisualMode::Chat
        );
        let preview = active_phase_text(&snap).unwrap();
        assert!(
            preview.starts_with("One line") && preview.ends_with("café") && !preview.contains('\n')
        );
        snap.config.dictation.live_text = false;
        assert_eq!(active_phase_text(&snap).unwrap(), "Dictating…");
    }

    fn snap_with_overlay(enabled: bool) -> RuntimeSnapshot {
        let mut s = RuntimeSnapshot::default();
        s.phase = VoicePhase::Listening;
        s.config.output_mode = OutputMode::Both;
        s.config.overlay.enabled = enabled;
        s.config.overlay.auto_fade = true;
        s.config.overlay.fade_secs = 10;
        s
    }

    #[test]
    fn assistant_draft_opens_chat_only_during_live_capture() {
        let mut snap = snap_with_overlay(true);
        snap.listening = true;
        snap.phase = VoicePhase::Capturing;
        snap.assistant_preview = "Move my meeting".into();
        let mut controller = OverlayController::new();
        assert_eq!(
            controller.sync(&snap, Instant::now()).mode,
            OverlayVisualMode::Chat
        );
        assert!(snap.chat.is_empty());
        snap.config.dictation.live_text = false;
        assert_eq!(
            controller.sync(&snap, Instant::now()).mode,
            OverlayVisualMode::Pill
        );
        snap.config.dictation.live_text = true;
        snap.muted = true;
        assert!(snap.live_message().is_none());
        snap.muted = false;
        snap.phase = VoicePhase::Thinking;
        assert!(snap.live_message().is_none());
        snap.chat.push(ChatEntry {
            role: TurnRole::User,
            ..assistant_msg("u", "Move my meeting")
        });
        assert_eq!(
            controller.sync(&snap, Instant::now()).mode,
            OverlayVisualMode::Chat
        );
        snap.config.output_mode = OutputMode::VoiceOnly;
        assert_eq!(
            controller.sync(&snap, Instant::now()).mode,
            OverlayVisualMode::Pill
        );
    }

    #[test]
    fn reveal_preserves_rich_blocks_and_finishes_long_replies() {
        let md =
            "Hi 🐵\n\n```rust\nfoo();\n\nbar();\n```\n\n![map](image.png)\n\n| x |\n|---|\n| y |";
        let now = Instant::now();
        let reveal = ReplyReveal::new(md, now);
        assert_eq!(reveal.ends.len(), 4);
        let at = |ms| {
            &md[..reveal
                .end(now + Duration::from_millis(ms))
                .unwrap_or(md.len())]
        };
        assert_eq!(at(0).trim(), "Hi 🐵");
        assert!(at(160).trim_end().ends_with("```"));
        assert!(at(320).trim_end().ends_with("(image.png)"));
        assert_eq!(at(480), md);
        assert!(
            ReplyReveal::new(&md.repeat(500), now)
                .end(now + Duration::from_millis(1300))
                .is_none()
        );
    }

    #[test]
    fn model_warning_expires_without_reopening_dismissed_chat() {
        let mut snap = snap_with_overlay(true);
        snap.overlay_dismissed = true;
        snap.gatekeeper_unavailable_at_ms = Some(1000);
        let mut controller = OverlayController::default();
        let now = Instant::now();
        assert_eq!(
            controller.sync_at(&snap, now, 1001).mode,
            OverlayVisualMode::ModelWarning
        );
        assert_eq!(
            controller.sync_at(&snap, now, 9000).mode,
            OverlayVisualMode::Hidden
        );
        snap.config.overlay.enabled = false;
        assert_eq!(
            controller.sync_at(&snap, now, 2000).mode,
            OverlayVisualMode::Hidden
        );
    }

    fn assistant_msg(id: &str, body: &str) -> ChatEntry {
        ChatEntry {
            id: id.into(),
            timestamp_ms: 1,
            role: TurnRole::Assistant,
            title: Some("Answer".into()),
            markdown: body.into(),
            attachments: vec![],
            tools_used: vec!["read".into(), "grep".into()],
            spoken: false,
        }
    }

    #[test]
    fn dismissal_hides_until_next_turn_even_without_auto_fade() {
        let mut ctrl = OverlayController::new();
        let now = Instant::now();
        let mut snap = snap_with_overlay(true);
        snap.config.overlay.auto_fade = false;
        snap.config.overlay.sync_follow_up = false;
        ctrl.sync(&snap, now);
        snap.chat.push(assistant_msg("1", "First"));
        assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Chat);
        snap.overlay_dismissed = true;
        snap.phase = VoicePhase::Speaking;
        assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Hidden);
        snap.phase = VoicePhase::Listening;
        snap.overlay_dismissed = false;
        assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Hidden);
        snap.chat.push(assistant_msg("2", "Second"));
        assert_eq!(ctrl.sync(&snap, now).mode, OverlayVisualMode::Chat);
    }

    #[test]
    fn overlay_lifecycle_pill_to_chat_with_staged_expand_and_3s_fade() {
        let mut ctrl = OverlayController::new();
        let t0 = Instant::now();

        // 1. Starts completely hidden when idle (even if history already existed).
        let mut snap = snap_with_overlay(true);
        snap.chat.push(assistant_msg("old-1", "Earlier message"));
        assert_eq!(ctrl.sync(&snap, t0).mode, OverlayVisualMode::Hidden);

        // 2. Active voice/thinking -> compact Pill pops in smoothly (0 -> 1 alpha over 180ms).
        snap.phase = VoicePhase::Thinking;
        let p0 = ctrl.sync(&snap, t0 + Duration::from_secs(1));
        assert_eq!(p0.mode, OverlayVisualMode::Pill);
        assert!(p0.animating);
        let p_settled = ctrl.sync(&snap, t0 + Duration::from_millis(1250));
        assert_eq!(p_settled.mode, OverlayVisualMode::Pill);
        assert_eq!(p_settled.alpha, 1.0);
        assert!(!p_settled.animating);

        // 3. New assistant reply arrives -> Stage 1 grows width first, THEN Stage 2 pulls height down!
        snap.chat
            .push(assistant_msg("new-2", "Here is your answer."));
        snap.phase = VoicePhase::Speaking;
        let c0 = ctrl.sync(&snap, t0 + Duration::from_secs(2));
        assert_eq!(c0.mode, OverlayVisualMode::Chat);
        assert!(c0.animating);
        assert_eq!(c0.expand_height, 0.0);

        // At +120ms: width is expanding, height hasn't started pulling down yet!
        let c_w = ctrl.sync(&snap, t0 + Duration::from_millis(2120));
        assert!(c_w.expand_width > 0.5 && c_w.expand_width < 1.0);
        assert_eq!(c_w.expand_height, 0.0);

        // At +360ms: width is full (1.0), height is halfway pulling content down!
        let c_h = ctrl.sync(&snap, t0 + Duration::from_millis(2360));
        assert_eq!(c_h.expand_width, 1.0);
        assert!(c_h.expand_height > 0.4 && c_h.expand_height < 1.0);

        // At +600ms: both width and height settled at 1.0.
        let c_full = ctrl.sync(&snap, t0 + Duration::from_millis(2600));
        assert_eq!(c_full.expand_width, 1.0);
        assert_eq!(c_full.expand_height, 1.0);
        assert!(!c_full.animating);

        // Still speaking at t=10 -> hold deadline keeps getting pushed forward.
        let c_speak = ctrl.sync(&snap, t0 + Duration::from_secs(10));
        assert_eq!(c_speak.mode, OverlayVisualMode::Chat);
        assert_eq!(c_speak.alpha, 1.0);

        // 4. Goes idle at t=10 -> stays at full opacity (1.0) for the entire fade_secs (10s).
        snap.phase = VoicePhase::Listening;
        assert_eq!(ctrl.sync(&snap, t0 + Duration::from_secs(11)).alpha, 1.0);
        assert_eq!(ctrl.sync(&snap, t0 + Duration::from_secs(19)).alpha, 1.0);

        // 5. After fade_secs expires (t=20), smoothly fades from 1.0 -> 0.0 over 3 seconds!
        let mid = ctrl.sync(&snap, t0 + Duration::from_millis(21_500));
        assert_eq!(mid.mode, OverlayVisualMode::Chat);
        assert!(mid.animating);
        assert!(
            (mid.alpha - 0.5).abs() < 0.05,
            "midpoint of 3s fade should be ~0.5, got {}",
            mid.alpha
        );

        let late = ctrl.sync(&snap, t0 + Duration::from_millis(22_500));
        assert_eq!(late.mode, OverlayVisualMode::Chat);
        assert!(late.alpha > 0.0 && late.alpha < mid.alpha);

        // 6. After 3s fade finishes (t=23+) -> disappears COMPLETELY (Hidden, NOT Pill!).
        let gone = ctrl.sync(&snap, t0 + Duration::from_millis(23_100));
        assert_eq!(gone.mode, OverlayVisualMode::Hidden);
        assert_eq!(gone.alpha, 0.0);

        // 7. Next turn starts capturing -> compact Pill pops in again.
        snap.phase = VoicePhase::Capturing;
        let next = ctrl.sync(&snap, t0 + Duration::from_secs(25));
        assert_eq!(next.mode, OverlayVisualMode::Pill);
        assert!(next.animating);
    }

    #[test]
    fn hotkey_pin_never_auto_fades_and_hides_immediately_when_toggled_off() {
        let mut ctrl = OverlayController::new();
        let t0 = Instant::now();
        let mut snap = snap_with_overlay(true);
        assert_eq!(ctrl.sync(&snap, t0).mode, OverlayVisualMode::Hidden);

        // Hotkey toggled ON -> animates into Chat and stays indefinitely (even 1 hour later).
        snap.overlay_pinned = true;
        let p1 = ctrl.sync(&snap, t0 + Duration::from_secs(1));
        assert_eq!(p1.mode, OverlayVisualMode::Chat);
        let p_later = ctrl.sync(&snap, t0 + Duration::from_secs(3600));
        assert_eq!(p_later.mode, OverlayVisualMode::Chat);
        assert_eq!(p_later.alpha, 1.0);
        assert_eq!(p_later.expand_width, 1.0);
        assert_eq!(p_later.expand_height, 1.0);

        // Hotkey toggled OFF -> smoothly fades out over 280ms, then hides completely!
        snap.overlay_pinned = false;
        let fading = ctrl.sync(&snap, t0 + Duration::from_millis(3_601_000));
        assert_eq!(fading.mode, OverlayVisualMode::Chat);
        assert!(fading.animating);
        let mid_exit = ctrl.sync(&snap, t0 + Duration::from_millis(3_601_140));
        assert_eq!(mid_exit.mode, OverlayVisualMode::Chat);
        assert!(mid_exit.alpha > 0.2 && mid_exit.alpha < 0.8);
        assert_eq!(
            ctrl.sync(&snap, t0 + Duration::from_millis(3_601_350)).mode,
            OverlayVisualMode::Hidden
        );
    }

    #[test]
    fn voice_only_mode_shows_pill_only_and_fades_out_smoothly() {
        let mut ctrl = OverlayController::new();
        let t0 = Instant::now();
        let mut snap = snap_with_overlay(true);
        snap.config.output_mode = OutputMode::VoiceOnly;
        assert_eq!(ctrl.sync(&snap, t0).mode, OverlayVisualMode::Hidden);

        // Thinking -> Pill pops in.
        snap.phase = VoicePhase::Thinking;
        let p = ctrl.sync(&snap, t0 + Duration::from_millis(500));
        assert_eq!(p.mode, OverlayVisualMode::Pill);

        // Spoken reply logged to chat while Speaking -> STAYS Pill (never expands to Chat!).
        snap.chat
            .push(assistant_msg("spoken-1", "It's 68 degrees outside."));
        snap.phase = VoicePhase::Speaking;
        let p2 = ctrl.sync(&snap, t0 + Duration::from_millis(900));
        assert_eq!(p2.mode, OverlayVisualMode::Pill);
        assert_eq!(p2.alpha, 1.0);

        // Finishes speaking -> Pill fades out smoothly over 600ms, then hides completely!
        snap.phase = VoicePhase::Listening;
        let exit_start = ctrl.sync(&snap, t0 + Duration::from_millis(1200));
        assert_eq!(exit_start.mode, OverlayVisualMode::Pill);
        assert!(exit_start.animating);

        let exit_mid = ctrl.sync(&snap, t0 + Duration::from_millis(1500));
        assert_eq!(exit_mid.mode, OverlayVisualMode::Pill);
        assert!((exit_mid.alpha - 0.5).abs() < 0.08);

        let gone = ctrl.sync(&snap, t0 + Duration::from_millis(1900));
        assert_eq!(gone.mode, OverlayVisualMode::Hidden);
        assert_eq!(gone.alpha, 0.0);
    }

    #[test]
    fn always_on_and_auto_fade_disabled_modes_behave_as_configured() {
        let mut ctrl = OverlayController::new();
        let t0 = Instant::now();
        let mut snap = snap_with_overlay(true);
        snap.config.overlay.always_on = true;
        assert_eq!(ctrl.sync(&snap, t0).mode, OverlayVisualMode::Chat);
        let settled = ctrl.sync(&snap, t0 + Duration::from_secs(600));
        assert_eq!(settled.mode, OverlayVisualMode::Chat);
        assert_eq!(settled.alpha, 1.0);

        // Off overrides always-on, but an explicit temporary pin still works.
        snap.config.overlay.enabled = false;
        assert_eq!(
            ctrl.sync(&snap, t0 + Duration::from_secs(601)).mode,
            OverlayVisualMode::Hidden
        );
        snap.overlay_pinned = true;
        assert_eq!(
            ctrl.sync(&snap, t0 + Duration::from_secs(602)).mode,
            OverlayVisualMode::Chat
        );
        snap.overlay_pinned = false;
        assert_eq!(
            ctrl.sync(&snap, t0 + Duration::from_secs(603)).mode,
            OverlayVisualMode::Hidden
        );

        // auto_fade = false holds a new reply until cleared or disabled.
        let mut ctrl2 = OverlayController::new();
        let mut snap2 = snap_with_overlay(true);
        snap2.config.overlay.auto_fade = false;
        assert_eq!(ctrl2.sync(&snap2, t0).mode, OverlayVisualMode::Hidden);
        snap2
            .chat
            .push(assistant_msg("m1", "Persistent until cleared"));
        assert_eq!(
            ctrl2.sync(&snap2, t0 + Duration::from_secs(1)).mode,
            OverlayVisualMode::Chat
        );
        let held = ctrl2.sync(&snap2, t0 + Duration::from_secs(900));
        assert_eq!(held.mode, OverlayVisualMode::Chat);
        assert_eq!(held.alpha, 1.0);
    }

    #[test]
    fn maps_canonical_shortcuts_to_hyprland_binds() {
        assert_eq!(
            to_hyprland_bind("ctrl+alt+shift+slash"),
            Some(("CTRL ALT SHIFT".into(), "slash".into()))
        );
        assert_eq!(
            to_hyprland_bind("super+shift+k"),
            Some(("SUPER SHIFT".into(), "k".into()))
        );
        assert_eq!(to_hyprland_bind("f8"), Some(("".into(), "F8".into())));
        assert_eq!(
            to_hyprland_bind("ctrl+backquote"),
            Some(("CTRL".into(), "grave".into()))
        );
    }

    #[test]
    fn overlay_resets_each_turn_and_caps_individual_messages() {
        let user_msg = |id: &str, text: &str| ChatEntry {
            id: id.into(),
            timestamp_ms: 1,
            role: TurnRole::User,
            title: None,
            markdown: text.into(),
            attachments: vec![],
            tools_used: vec![],
            spoken: false,
        };
        let chat = vec![
            user_msg("u1", "Turn 1"),
            assistant_msg("a1", "Reply 1"),
            user_msg("u2", "Turn 2"),
            assistant_msg("a2", "Reply 2"),
            user_msg("u3", "Turn 3 (latest)"),
            assistant_msg("a3a", "Let me check that for you..."),
            assistant_msg("a3b", "Here is the full result!"),
        ];

        let mut snap = snap_with_overlay(true);
        snap.chat = chat;
        let ids = |snap: &RuntimeSnapshot| {
            overlay_messages(snap)
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        };
        snap.config.overlay.max_messages = 6;
        assert_eq!(ids(&snap), ["u3", "a3a", "a3b"]);
        snap.config.overlay.max_messages = 2;
        assert_eq!(ids(&snap), ["a3a", "a3b"]);
        snap.config.overlay.max_messages = 1;
        assert_eq!(ids(&snap), ["a3b"]);
        snap.phase = VoicePhase::Capturing;
        assert!(ids(&snap).is_empty());
        snap.phase = VoicePhase::Thinking;
        assert!(ids(&snap).is_empty(), "prior answer reappeared during STT");
        snap.brain_pending = true;
        assert_eq!(ids(&snap), ["a3b"]);
        snap.brain_pending = false;
        snap.chat.push(user_msg("u4", "Next"));
        snap.config.overlay.max_messages = 6;
        assert_eq!(ids(&snap), ["u4"]);
        snap.chat.pop();
        snap.phase = VoicePhase::Listening;
        let mut state = OverlayState::default();
        state.snapshot = snap;
        state.mode = OverlayVisualMode::Chat;
        state.snapshot.config.overlay.max_messages = 1;
        let mut rt = rune::Runtime::new(
            state,
            overlay_view,
            (440.0, 900.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.016);
        let one = rt.state.measured_feed_height;
        rt.update(|s, _| s.snapshot.config.overlay.max_messages = 2);
        rt.frame(0.032);
        rt.frame(0.048);
        assert!(rt.state.measured_feed_height > one);
        for tick in 4..9 {
            rt.frame(tick as f64 * 0.016);
        }
        let viewport = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("overlay-chat-scroll"))
            .unwrap()
            .rect;
        assert!((viewport[3] - rt.state.measured_feed_height).abs() < 2.);
        assert!(!rt.state.reading_history);
        rt.update(|_, tx| tx.scroll_to_instant("overlay-chat-scroll", 0., 0.));
        rt.frame(0.16);
        rt.frame(0.18);
        assert!(rt.state.reading_history);
        assert!(rt.find("overlay-entry-u1").is_some());
        rt.update(|_, tx| tx.scroll_to_bottom_instant("overlay-chat-scroll"));
        rt.frame(0.20);
        rt.frame(0.22);
        assert!(!rt.state.reading_history);
        rt.update(|s, tx| {
            let mut next = s.snapshot.clone();
            next.phase = VoicePhase::Thinking;
            next.brain_pending = true;
            next.chat.push(user_msg("next", "What about tomorrow?"));
            s.replace_chat(next, false);
            tx.scroll_to_bottom_instant("overlay-chat-scroll");
        });
        for i in 12..24 {
            rt.frame(i as f64 * 0.02);
        }
        let rect = |id: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(id)).unwrap().rect;
        let viewport = rect("overlay-chat-scroll");
        let question = rect("overlay-entry-next");
        assert!(viewport[3] < 160., "{viewport:?}");
        assert!((question[1] - viewport[1]).abs() < 2., "{question:?} {viewport:?}");
        rt.update(|s, tx| {
            let mut next = s.snapshot.clone();
            next.config.overlay.max_messages = 6;
            next.chat.push(assistant_msg("new-answer", "Tomorrow should be sunny."));
            s.replace_chat(next, false);
            tx.scroll_to_bottom_instant("overlay-chat-scroll");
        });
        for i in 24..32 {
            rt.frame(i as f64 * 0.02);
        }
        let rect = |id: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(id)).unwrap().rect;
        assert!((rect("overlay-entry-next")[1] - rect("overlay-chat-scroll")[1]).abs() < 2.);
    }

    #[test]
    fn long_chat_fits_the_canvas_after_reserved_panels_and_margins() {
        let height = 1440. - 28. - 2. * OVERLAY_MARGIN;
        for corner in [OverlayCorner::TopRight, OverlayCorner::BottomLeft] {
            let mut st = OverlayState::default();
            st.snapshot = snap_with_overlay(true);
            st.snapshot.config.overlay.corner = corner;
            st.snapshot.config.overlay.width = 440;
            st.mode = OverlayVisualMode::Chat;
            st.snapshot
                .chat
                .push(assistant_msg("long", &"Long reply.\n\n".repeat(100)));
            let mut rt =
                rune::Runtime::new(st, overlay_view, (440., height), rune::Env::new(true, 1.));
            for tick in 0..40 {
                rt.frame(tick as f64 / 60.);
            }
            assert!(rt.state.measured_feed_height > height);
            let card = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("overlay-chat-card"))
                .unwrap()
                .rect;
            assert!(card[1] >= 0. && card[1] + card[3] <= height, "{card:?}");
            assert!((664. ..=674.).contains(&card[3]), "{card:?}");
        }
    }

    #[test]
    fn wide_mermaid_diagram_scales_to_fit_fixed_overlay_width() {
        let mut st = OverlayState::default();
        st.snapshot = snap_with_overlay(true);
        st.snapshot.config.overlay.width = 440;
        st.mode = OverlayVisualMode::Chat;
        st.expand_width = 1.0;
        st.expand_height = 1.0;
        st.snapshot.chat.push(assistant_msg(
            "wide-graph",
            "```mermaid\nflowchart LR\n  A[Microphone Capture] --> B[Silero VAD] --> C[Parakeet STT] --> D[Gatekeeper LLM] --> E[OpenCode Brain] --> F[Orpheus 3B TTS]\n```",
        ));

        let mut rt =
            rune::Runtime::new(st, overlay_view, (440.0, 720.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.016);
        let els = rt.elements();
        let entry = els
            .iter()
            .find(|e| e.key.as_deref() == Some("overlay-entry-wide-graph"))
            .expect("entry card");
        let diagram = els
            .iter()
            .find(|e| e.key.as_deref() == Some("diagram"))
            .expect("mermaid diagram");
        assert!(
            diagram.rect[0] >= entry.rect[0]
                && diagram.rect[0] + diagram.rect[2] <= entry.rect[0] + entry.rect[2] + 1.0,
            "wide mermaid diagram must scale to fit inside fixed overlay width: entry={:?} diagram={:?}",
            entry.rect,
            diagram.rect
        );
    }

    #[test]
    fn headless_overlay_renders_pill_and_chat_in_dark_and_light() {
        for dark in [true, false] {
            let mut st = OverlayState::default();
            st.snapshot = snap_with_overlay(true);
            st.snapshot.phase = VoicePhase::Thinking;
            st.snapshot.active_turn_tools = vec!["read".into(), "grep".into(), "bash".into()];
            st.mode = OverlayVisualMode::Pill;

            let mut rt =
                rune::Runtime::new(st, overlay_view, (440.0, 200.0), rune::Env::new(dark, 1.0));
            rt.frame(0.0);
            assert!(rt.find("overlay-pill").is_some());
            assert!(rt.find("overlay-chat-card").is_none());
            rt.update(|s, _| s.mode = OverlayVisualMode::ModelWarning);
            rt.frame(0.01);
            assert!(rt.elements().iter().any(|e| {
                e.key.as_deref() == Some("overlay-model-warning") && e.rect[2] <= 300.
            }));

            // Stage 1: mid-width grow (curtain height 0, measuring natural feed height via on_layout).
            rt.update(|s, _| {
                s.mode = OverlayVisualMode::Chat;
                s.expand_width = 0.5;
                s.expand_height = 0.0;
                s.snapshot.phase = VoicePhase::Listening;
                s.snapshot.overlay_pinned = true;
                s.snapshot.chat.push(assistant_msg(
                    "hud-1",
                    "Found **3 matches** in `overlay.rs`:\n\n```rust\nlet hud = OverlayVisualMode::Chat;\n```",
                ));
            });
            rt.frame(0.016);
            assert!(rt.find("overlay-chat-card").is_some());
            assert!(rt.find("overlay-curtain").is_some());
            assert!(
                rt.state.measured_feed_height > 40.0,
                "on_layout should measure real feed height, got {}",
                rt.state.measured_feed_height
            );

            // Stage 2: mid-height pull-down.
            rt.update(|s, _| {
                s.expand_width = 1.0;
                s.expand_height = 0.5;
            });
            rt.frame(0.032);
            assert!(rt.find("overlay-curtain").is_some());

            // Settled: full chat scroll view.
            rt.update(|s, _| {
                s.expand_width = 1.0;
                s.expand_height = 1.0;
            });
            rt.frame(0.048);
            assert!(rt.find("overlay-chat-scroll").is_some());
            assert!(rt.find("overlay-entry-hud-1").is_some());
        }
    }

    #[test]
    fn voice_only_pill_waits_for_response_then_fades_when_window_closes() {
        let mut ctrl = OverlayController::new();
        let mut snap = snap_with_overlay(true);
        snap.config.output_mode = OutputMode::VoiceOnly;
        snap.config.overlay.fade_secs = 10;
        let t0 = Instant::now();
        let epoch0 = 1_700_000_000_000u64;

        // Init idle -> hidden.
        assert_eq!(
            ctrl.sync_at(&snap, t0, epoch0).mode,
            OverlayVisualMode::Hidden
        );

        // Kova speaks -> Pill active, not waiting yet.
        snap.phase = VoicePhase::Speaking;
        let p = ctrl.sync_at(&snap, t0 + Duration::from_secs(1), epoch0 + 1_000);
        assert_eq!(p.mode, OverlayVisualMode::Pill);
        assert!(!p.waiting_for_response);

        // Playback finishes -> follow-up window opens for 10s, phase returns to Listening.
        snap.phase = VoicePhase::Listening;
        snap.follow_up_until_ms = Some(epoch0 + 12_000);
        let p_wait = ctrl.sync_at(&snap, t0 + Duration::from_secs(2), epoch0 + 2_000);
        assert_eq!(p_wait.mode, OverlayVisualMode::Pill);
        assert!(p_wait.waiting_for_response);
        assert!((p_wait.alpha - 1.0).abs() < 0.01);

        // Still open 9s later (1s left in respond window) -> full opacity, still waiting.
        let p_hold = ctrl.sync_at(&snap, t0 + Duration::from_secs(11), epoch0 + 11_000);
        assert_eq!(p_hold.mode, OverlayVisualMode::Pill);
        assert!(p_hold.waiting_for_response);
        assert!((p_hold.alpha - 1.0).abs() < 0.01);

        // 1.5s after respond window expired -> smoothly fading out over 3s, no longer waiting.
        let p_fade = ctrl.sync_at(&snap, t0 + Duration::from_millis(13_500), epoch0 + 13_500);
        assert_eq!(p_fade.mode, OverlayVisualMode::Pill);
        assert!(!p_fade.waiting_for_response);
        assert!(p_fade.alpha > 0.2 && p_fade.alpha < 0.8);
        assert!(p_fade.animating);

        // After 3s fade -> completely hidden.
        let p_done = ctrl.sync_at(&snap, t0 + Duration::from_secs(16), epoch0 + 16_000);
        assert_eq!(p_done.mode, OverlayVisualMode::Hidden);
    }

    #[test]
    fn chat_overlay_fades_in_lockstep_with_follow_up_respond_window() {
        let mut ctrl = OverlayController::new();
        let mut snap = snap_with_overlay(true);
        snap.config.output_mode = OutputMode::Both;
        snap.config.overlay.fade_secs = 15;
        let t0 = Instant::now();
        let epoch0 = 1_700_000_000_000u64;

        assert_eq!(
            ctrl.sync_at(&snap, t0, epoch0).mode,
            OverlayVisualMode::Hidden
        );

        // Reply arrives while speaking -> Chat opens, not waiting yet.
        snap.phase = VoicePhase::Speaking;
        snap.chat.push(assistant_msg("a1", "Done! Anything else?"));
        let p_speak = ctrl.sync_at(&snap, t0 + Duration::from_secs(1), epoch0 + 1_000);
        assert_eq!(p_speak.mode, OverlayVisualMode::Chat);
        assert!(!p_speak.waiting_for_response);

        // Playback finishes -> follow-up window opens for 15s (exact match to overlay fade).
        snap.phase = VoicePhase::Listening;
        snap.follow_up_until_ms = Some(epoch0 + 17_000);
        let p_open = ctrl.sync_at(&snap, t0 + Duration::from_secs(2), epoch0 + 2_000);
        assert_eq!(p_open.mode, OverlayVisualMode::Chat);
        assert!(p_open.waiting_for_response);

        // At 16.5s (0.5s before window closes) -> still full opacity & waiting.
        let p_still = ctrl.sync_at(&snap, t0 + Duration::from_millis(16_500), epoch0 + 16_500);
        assert_eq!(p_still.mode, OverlayVisualMode::Chat);
        assert!(p_still.waiting_for_response);
        assert!((p_still.alpha - 1.0).abs() < 0.01);

        // At 18.5s (1.5s after respond window closed) -> mid 3s fade-out.
        let p_fade = ctrl.sync_at(&snap, t0 + Duration::from_millis(18_500), epoch0 + 18_500);
        assert_eq!(p_fade.mode, OverlayVisualMode::Chat);
        assert!(!p_fade.waiting_for_response);
        assert!(p_fade.alpha > 0.2 && p_fade.alpha < 0.8);

        // At 20.5s -> completely hidden.
        let p_done = ctrl.sync_at(&snap, t0 + Duration::from_millis(20_500), epoch0 + 20_500);
        assert_eq!(p_done.mode, OverlayVisualMode::Hidden);
    }
}
