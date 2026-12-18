use super::{illumination, indicator};
use std::sync::Arc;

use kova_core::{ControlRequest, OutputMode, RuntimeSnapshot, VoicePhase};
use ksni::TrayMethods;
use tokio::sync::watch;
use tracing::debug;

use crate::ipc::ControlHandler;

fn icon(phase: VoicePhase, frame: u8) -> Vec<ksni::Icon> {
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
    let Ok(tree) = resvg::usvg::Tree::from_str(&svg, &Default::default()) else {
        return vec![];
    };
    [16, 22, 32, 48]
        .into_iter()
        .map(|size| {
            let mut pix = resvg::tiny_skia::Pixmap::new(size, size).unwrap();
            let scale = size as f32 / 64.;
            resvg::render(
                &tree,
                resvg::tiny_skia::Transform::from_scale(scale, scale),
                &mut pix.as_mut(),
            );
            let mut data = pix.take();
            for pixel in data.chunks_exact_mut(4) {
                pixel.rotate_right(1);
            }
            ksni::Icon {
                width: size as i32,
                height: size as i32,
                data,
            }
        })
        .collect()
}

struct KovaTray {
    frame: u8,
    handler: Arc<dyn ControlHandler>,
    snapshot: RuntimeSnapshot,
}

impl ksni::Tray for KovaTray {
    fn id(&self) -> String {
        "kova".into()
    }

    fn title(&self) -> String {
        format!("Kova — {}", self.snapshot.phase.label())
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let phase = indicator(&self.snapshot);
        icon(phase, self.frame)
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        spawn_window("chat");
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::*;
        let muted = self.snapshot.muted;
        let listening = self.snapshot.listening;
        let output_mode = self.snapshot.config.output_mode;
        let active_speech = matches!(
            self.snapshot.phase,
            VoicePhase::Speaking | VoicePhase::Thinking
        );

        vec![
            StandardItem {
                label: "Open chat".into(),
                activate: Box::new(|_| spawn_window("chat")),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Open control panel".into(),
                activate: Box::new(|_| spawn_window("ui")),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Listen now".into(),
                enabled: listening && !muted,
                activate: Box::new(|this: &mut Self| {
                    let h = this.handler.clone();
                    tokio::spawn(async move {
                        let _ = h.handle(ControlRequest::ListenNow).await;
                    });
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Mute microphone".into(),
                checked: muted,
                activate: Box::new(|this: &mut Self| {
                    let h = this.handler.clone();
                    let next = !this.snapshot.muted;
                    tokio::spawn(async move {
                        let _ = h.handle(ControlRequest::SetMuted { muted: next }).await;
                    });
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Stop responding".into(),
                enabled: active_speech,
                activate: Box::new(|this: &mut Self| {
                    let h = this.handler.clone();
                    tokio::spawn(async move {
                        let _ = h.handle(ControlRequest::StopSpeaking).await;
                    });
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Pin overlay".into(),
                checked: self.snapshot.overlay_pinned,
                activate: Box::new(|this: &mut Self| {
                    let h = this.handler.clone();
                    tokio::spawn(async move {
                        let _ = h.handle(ControlRequest::ToggleOverlay).await;
                    });
                }),
                ..Default::default()
            }
            .into(),
            SubMenu {
                label: "Output mode".into(),
                submenu: vec![
                    CheckmarkItem {
                        label: "Voice".into(),
                        checked: output_mode == OutputMode::VoiceOnly,
                        activate: Box::new(|this: &mut Self| {
                            let h = this.handler.clone();
                            tokio::spawn(async move {
                                let _ = h
                                    .handle(ControlRequest::SetOutputMode {
                                        mode: OutputMode::VoiceOnly,
                                    })
                                    .await;
                            });
                        }),
                        ..Default::default()
                    }
                    .into(),
                    CheckmarkItem {
                        label: "Chat".into(),
                        checked: output_mode == OutputMode::ChatOnly,
                        activate: Box::new(|this: &mut Self| {
                            let h = this.handler.clone();
                            tokio::spawn(async move {
                                let _ = h
                                    .handle(ControlRequest::SetOutputMode {
                                        mode: OutputMode::ChatOnly,
                                    })
                                    .await;
                            });
                        }),
                        ..Default::default()
                    }
                    .into(),
                    CheckmarkItem {
                        label: "Both".into(),
                        checked: output_mode == OutputMode::Both,
                        activate: Box::new(|this: &mut Self| {
                            let h = this.handler.clone();
                            tokio::spawn(async move {
                                let _ = h
                                    .handle(ControlRequest::SetOutputMode {
                                        mode: OutputMode::Both,
                                    })
                                    .await;
                            });
                        }),
                        ..Default::default()
                    }
                    .into(),
                ],
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Quit Kova".into(),
                activate: Box::new(|this: &mut Self| {
                    let h = this.handler.clone();
                    tokio::spawn(async move {
                        let _ = h.handle(ControlRequest::Quit).await;
                    });
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub fn spawn_tray(
    handler: Arc<dyn ControlHandler>,
    mut rx: watch::Receiver<RuntimeSnapshot>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let initial = rx.borrow().clone();
        let tray = KovaTray {
            handler,
            snapshot: initial,
            frame: 0,
        };
        let handle = match tray.spawn().await {
            Ok(h) => h,
            Err(err) => {
                debug!(error = %err, "System tray unavailable; running headless");
                return;
            }
        };

        let mut tick = tokio::time::interval(std::time::Duration::from_millis(125));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let animate = {
                let s = rx.borrow();
                !s.config.panel.reduced_motion
                    && s.health.brain.ok
                    && !s.muted
                    && matches!(
                        s.phase,
                        VoicePhase::Listening
                            | VoicePhase::Capturing
                            | VoicePhase::Speaking
                            | VoicePhase::Thinking
                    )
            };
            tokio::select! {
                result=rx.changed()=>{if result.is_err(){break;}let snap=rx.borrow().clone();handle.update(move|t|{t.snapshot=snap;if t.snapshot.config.panel.reduced_motion{t.frame=0;}}).await;}
                _=tick.tick(),if animate=>{handle.update(|t|t.frame=(t.frame+1)%16).await;}
            }
        }
    })
}

fn spawn_window(subcmd: &str) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg(subcmd).spawn();
    }
}
