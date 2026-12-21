use std::sync::Arc;

use kova_core::{ControlRequest, OutputMode, RuntimeSnapshot, VoicePhase};
use tokio::sync::watch;

use crate::ipc::ControlHandler;

/// Number of frames in the shared tray icon pulse/sweep animation.
pub const FRAME_COUNT: u8 = 16;

fn animation_timer() -> tokio::time::Interval {
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(125));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    tick
}

pub fn illumination(phase: VoicePhase, frame: u8) -> (f32, f32) {
    let t = frame as f32 / FRAME_COUNT as f32;
    let intensity = match phase {
        VoicePhase::Listening | VoicePhase::Capturing => {
            0.72 + 0.28 * (t * std::f32::consts::TAU).cos()
        }
        VoicePhase::Speaking => 0.76 + 0.24 * (t * std::f32::consts::TAU * 3.).cos(),
        _ => 1.,
    };
    let offset = if phase == VoicePhase::Thinking {
        t
    } else {
        0.5
    };
    (intensity, offset)
}

pub fn indicator(snap: &RuntimeSnapshot) -> VoicePhase {
    if snap.muted {
        VoicePhase::Muted
    } else if !snap.health.brain.ok {
        VoicePhase::Error
    } else {
        snap.status_phase()
    }
}

/// Whether the shared tray icon should advance its animation frame.
pub fn animates(snapshot: &RuntimeSnapshot) -> bool {
    !snapshot.config.panel.reduced_motion
        && snapshot.health.brain.ok
        && !snapshot.muted
        && matches!(
            snapshot.phase,
            VoicePhase::Listening
                | VoicePhase::Capturing
                | VoicePhase::Speaking
                | VoicePhase::Thinking
        )
}

/// Shared tray state used by both the Linux StatusNotifierItem and the native
/// Windows notification-area adapter.
#[derive(Clone, Debug)]
pub struct TrayState {
    pub snapshot: RuntimeSnapshot,
    pub frame: u8,
}

impl TrayState {
    pub fn new(snapshot: RuntimeSnapshot) -> Self {
        Self { snapshot, frame: 0 }
    }

    pub fn set_snapshot(&mut self, snapshot: RuntimeSnapshot) {
        if snapshot.config.panel.reduced_motion {
            self.frame = 0;
        }
        self.snapshot = snapshot;
    }

    pub fn advance_frame(&mut self) {
        self.frame = (self.frame + 1) % FRAME_COUNT;
    }

    pub fn animates(&self) -> bool {
        animates(&self.snapshot)
    }

    pub fn phase(&self) -> VoicePhase {
        indicator(&self.snapshot)
    }

    pub fn title(&self) -> String {
        title(&self.snapshot)
    }

    pub fn menu(&self) -> Vec<TrayMenuItem> {
        menu(&self.snapshot)
    }
}

pub fn title(snapshot: &RuntimeSnapshot) -> String {
    format!("Kova — {}", snapshot.status_label())
}

/// A square, premultiplied RGBA icon bitmap rendered from the shared Kova SVG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconImage {
    pub size: u32,
    pub rgba: Vec<u8>,
}

const ICON_SIZES: [u32; 4] = [16, 22, 32, 48];

fn icon_tree(phase: VoicePhase, frame: u8) -> Option<resvg::usvg::Tree> {
    let color = crate::ui::phase_hex(phase);
    let (intensity, offset) = illumination(phase, frame);
    let svg = include_str!("../assets/kova.svg")
        .replace("#37def6", color)
        .replace(
            "#bcfaff",
            if phase == VoicePhase::Thinking {
                "#fcfaff"
            } else {
                color
            },
        )
        .replace("offset=\".5\"", &format!("offset=\"{offset}\""))
        .replace(
            "stroke-width=\"4\"",
            &format!("stroke-width=\"4\" opacity=\"{intensity}\""),
        );
    resvg::usvg::Tree::from_str(&svg, &Default::default()).ok()
}

fn render_tree(tree: &resvg::usvg::Tree, size: u32) -> Option<IconImage> {
    if size == 0 {
        return None;
    }
    let mut pix = resvg::tiny_skia::Pixmap::new(size, size)?;
    let scale = size as f32 / 64.;
    resvg::render(
        tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pix.as_mut(),
    );
    Some(IconImage {
        size,
        rgba: pix.take(),
    })
}

/// Render the shared tray icon at one size.
pub fn render_icon(phase: VoicePhase, frame: u8, size: u32) -> Option<IconImage> {
    let tree = icon_tree(phase, frame)?;
    render_tree(&tree, size)
}

/// Render the full icon set used by the Linux StatusNotifierItem.
pub fn render_icon_set(phase: VoicePhase, frame: u8) -> Vec<IconImage> {
    let Some(tree) = icon_tree(phase, frame) else {
        return Vec::new();
    };
    ICON_SIZES
        .into_iter()
        .filter_map(|size| render_tree(&tree, size))
        .collect()
}

/// Actions shared by the Linux and Windows tray menus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    OpenChat,
    OpenControlPanel,
    ListenNow,
    ToggleMute,
    StopSpeaking,
    ToggleOverlay,
    SetOutputMode(OutputMode),
    Quit,
}

/// Platform-neutral menu description rendered by each tray adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayMenuItem {
    Action {
        label: &'static str,
        action: TrayAction,
        enabled: bool,
        /// `Some` renders a checkmark item; `None` renders a standard item.
        checked: Option<bool>,
    },
    Submenu {
        label: &'static str,
        items: Vec<TrayMenuItem>,
    },
    Separator,
}

fn action(
    label: &'static str,
    action: TrayAction,
    enabled: bool,
    checked: Option<bool>,
) -> TrayMenuItem {
    TrayMenuItem::Action {
        label,
        action,
        enabled,
        checked,
    }
}

/// Build the shared tray menu from the current runtime snapshot.
pub fn menu(snapshot: &RuntimeSnapshot) -> Vec<TrayMenuItem> {
    let muted = snapshot.muted;
    let listening = snapshot.listening;
    let output_mode = snapshot.config.output_mode;
    let active_speech = matches!(snapshot.phase, VoicePhase::Speaking | VoicePhase::Thinking);

    vec![
        action("Open chat", TrayAction::OpenChat, true, None),
        action(
            "Open control panel",
            TrayAction::OpenControlPanel,
            true,
            None,
        ),
        action(
            "Listen now",
            TrayAction::ListenNow,
            listening && !muted,
            None,
        ),
        action("Mute microphone", TrayAction::ToggleMute, true, Some(muted)),
        action(
            "Stop responding",
            TrayAction::StopSpeaking,
            active_speech,
            None,
        ),
        action(
            "Pin overlay",
            TrayAction::ToggleOverlay,
            true,
            Some(snapshot.overlay_pinned),
        ),
        TrayMenuItem::Submenu {
            label: "Output mode",
            items: vec![
                action(
                    "Voice",
                    TrayAction::SetOutputMode(OutputMode::VoiceOnly),
                    true,
                    Some(output_mode == OutputMode::VoiceOnly),
                ),
                action(
                    "Chat",
                    TrayAction::SetOutputMode(OutputMode::ChatOnly),
                    true,
                    Some(output_mode == OutputMode::ChatOnly),
                ),
                action(
                    "Both",
                    TrayAction::SetOutputMode(OutputMode::Both),
                    true,
                    Some(output_mode == OutputMode::Both),
                ),
            ],
        },
        TrayMenuItem::Separator,
        action("Quit Kova", TrayAction::Quit, true, None),
    ]
}

/// The action performed by activating the tray icon itself.
pub fn activate_action() -> TrayAction {
    TrayAction::OpenChat
}

/// Window subcommand opened by a tray action, if any.
pub fn window_command(action: TrayAction) -> Option<&'static str> {
    match action {
        TrayAction::OpenChat => Some("chat"),
        TrayAction::OpenControlPanel => Some("ui"),
        _ => None,
    }
}

/// Control request sent to the daemon for a tray action, if any.
pub fn control_request(action: TrayAction, snapshot: &RuntimeSnapshot) -> Option<ControlRequest> {
    match action {
        TrayAction::ListenNow => Some(ControlRequest::ListenNow),
        TrayAction::ToggleMute => Some(ControlRequest::SetMuted {
            muted: !snapshot.muted,
        }),
        TrayAction::StopSpeaking => Some(ControlRequest::StopSpeaking),
        TrayAction::ToggleOverlay => Some(ControlRequest::ToggleOverlay),
        TrayAction::SetOutputMode(mode) => Some(ControlRequest::SetOutputMode { mode }),
        TrayAction::Quit => Some(ControlRequest::UserQuit),
        TrayAction::OpenChat | TrayAction::OpenControlPanel => None,
    }
}

pub fn spawn_window(subcmd: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg(subcmd).spawn();
    }
}

/// Run a tray action: open the requested window or dispatch the control
/// request through the runtime. Shared by both tray backends.
pub fn run_action(
    handler: Arc<dyn ControlHandler>,
    runtime: tokio::runtime::Handle,
    snapshot: RuntimeSnapshot,
    action: TrayAction,
) {
    if let Some(subcmd) = window_command(action) {
        spawn_window(subcmd);
        return;
    }
    let Some(request) = control_request(action, &snapshot) else {
        return;
    };
    runtime.spawn(async move {
        let _ = handler.handle(request).await;
    });
}

#[cfg(unix)]
#[path = "tray_linux.rs"]
mod linux;
#[cfg(unix)]
pub use linux::spawn_tray;

#[cfg(windows)]
#[path = "tray_windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::spawn_tray;

/// Common outer loop driving a platform tray handle from watch updates and
/// animation ticks. Kept here so Linux and Windows advance state identically.
pub(crate) fn next_animation_tick(rx: &watch::Receiver<RuntimeSnapshot>) -> bool {
    animates(&rx.borrow())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready_snapshot() -> RuntimeSnapshot {
        let mut snapshot = RuntimeSnapshot::default();
        snapshot.health.brain.ok = true;
        snapshot.listening = true;
        snapshot.phase = VoicePhase::Listening;
        snapshot
    }

    #[test]
    fn menu_matches_snapshot_state() {
        let mut snapshot = ready_snapshot();
        snapshot.muted = true;
        snapshot.listening = true;
        snapshot.phase = VoicePhase::Thinking;
        snapshot.overlay_pinned = true;
        snapshot.config.output_mode = OutputMode::ChatOnly;
        let items = menu(&snapshot);
        let TrayMenuItem::Action {
            label: listen_label,
            action: listen_action,
            enabled: listen_enabled,
            checked: listen_checked,
        } = &items[2]
        else {
            panic!("Listen now should be an action");
        };
        assert_eq!(*listen_label, "Listen now");
        assert_eq!(*listen_action, TrayAction::ListenNow);
        assert!(!*listen_enabled);
        assert_eq!(*listen_checked, None);
        let TrayMenuItem::Action {
            action: mute_action,
            checked: mute_checked,
            ..
        } = &items[3]
        else {
            panic!("Mute microphone should be an action");
        };
        assert_eq!(*mute_action, TrayAction::ToggleMute);
        assert_eq!(*mute_checked, Some(true));
        let TrayMenuItem::Action {
            enabled: stop_enabled,
            ..
        } = &items[4]
        else {
            panic!("Stop responding should be an action");
        };
        assert!(*stop_enabled);
        let TrayMenuItem::Action {
            checked: pin_checked,
            ..
        } = &items[5]
        else {
            panic!("Pin overlay should be an action");
        };
        assert_eq!(*pin_checked, Some(true));
        let TrayMenuItem::Submenu {
            label,
            items: modes,
        } = &items[6]
        else {
            panic!("Output mode should be a submenu");
        };
        assert_eq!(*label, "Output mode");
        assert_eq!(
            modes
                .iter()
                .map(|item| match item {
                    TrayMenuItem::Action { label, checked, .. } => (*label, *checked),
                    _ => panic!("output mode entries must be checkmarks"),
                })
                .collect::<Vec<_>>(),
            vec![
                ("Voice", Some(false)),
                ("Chat", Some(true)),
                ("Both", Some(false)),
            ]
        );
        assert_eq!(items[7], TrayMenuItem::Separator);
        let TrayMenuItem::Action { label, action, .. } = &items[8] else {
            panic!("Quit should be an action");
        };
        assert_eq!(*label, "Quit Kova");
        assert_eq!(*action, TrayAction::Quit);
        assert_eq!(items.len(), 9);
    }

    #[test]
    fn stop_responding_tracks_active_speech_only() {
        for (phase, enabled) in [
            (VoicePhase::Idle, false),
            (VoicePhase::Listening, false),
            (VoicePhase::Speaking, true),
            (VoicePhase::Thinking, true),
        ] {
            let mut snapshot = ready_snapshot();
            snapshot.phase = phase;
            let items = menu(&snapshot);
            let TrayMenuItem::Action {
                enabled: actual, ..
            } = &items[4]
            else {
                panic!("Stop responding should be an action");
            };
            assert_eq!(*actual, enabled, "phase {phase:?}");
        }
    }

    #[test]
    fn actions_map_to_shared_control_requests() {
        let mut snapshot = ready_snapshot();
        snapshot.muted = false;
        assert!(matches!(
            control_request(TrayAction::ToggleMute, &snapshot),
            Some(ControlRequest::SetMuted { muted: true })
        ));
        snapshot.muted = true;
        assert!(matches!(
            control_request(TrayAction::ToggleMute, &snapshot),
            Some(ControlRequest::SetMuted { muted: false })
        ));
        assert!(matches!(
            control_request(TrayAction::SetOutputMode(OutputMode::VoiceOnly), &snapshot),
            Some(ControlRequest::SetOutputMode {
                mode: OutputMode::VoiceOnly
            })
        ));
        assert!(matches!(
            control_request(TrayAction::ToggleOverlay, &snapshot),
            Some(ControlRequest::ToggleOverlay)
        ));
        assert!(matches!(
            control_request(TrayAction::Quit, &snapshot),
            Some(ControlRequest::UserQuit)
        ));
        assert_eq!(window_command(TrayAction::OpenChat), Some("chat"));
        assert_eq!(window_command(TrayAction::OpenControlPanel), Some("ui"));
        assert_eq!(window_command(TrayAction::ListenNow), None);
        assert_eq!(activate_action(), TrayAction::OpenChat);
    }

    #[test]
    fn tray_state_animates_and_resets_like_both_platforms() {
        let mut snapshot = ready_snapshot();
        assert!(animates(&snapshot));
        snapshot.muted = true;
        assert!(!animates(&snapshot));
        snapshot.muted = false;
        snapshot.health.brain.ok = false;
        assert!(!animates(&snapshot));
        snapshot.health.brain.ok = true;
        snapshot.config.panel.reduced_motion = true;
        assert!(!animates(&snapshot));

        let mut state = TrayState::new(ready_snapshot());
        for _ in 0..FRAME_COUNT {
            state.advance_frame();
        }
        assert_eq!(state.frame, 0);
        state.advance_frame();
        assert_eq!(state.frame, 1);
        let mut reduced = ready_snapshot();
        reduced.config.panel.reduced_motion = true;
        state.set_snapshot(reduced);
        assert_eq!(state.frame, 0);
        assert!(!state.animates());
    }

    #[test]
    fn title_uses_status_label() {
        let snapshot = ready_snapshot();
        assert_eq!(title(&snapshot), "Kova — Waiting for wake word");
    }

    #[test]
    fn icons_render_from_shared_svg_at_all_sizes() {
        for size in ICON_SIZES {
            let image = render_icon(VoicePhase::Thinking, 5, size).expect("icon renders");
            assert_eq!(image.size, size);
            assert_eq!(image.rgba.len(), (size * size * 4) as usize);
        }
        let set = render_icon_set(VoicePhase::Listening, 3);
        assert_eq!(
            set.iter().map(|image| image.size).collect::<Vec<_>>(),
            ICON_SIZES.to_vec()
        );
        assert!(render_icon(VoicePhase::Idle, 0, 0).is_none());
    }
}
