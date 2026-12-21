use std::sync::Arc;

use kova_core::{RuntimeSnapshot, VoicePhase};
use ksni::TrayMethods;
use tokio::sync::watch;
use tracing::debug;

use super::{
    TrayMenuItem, TrayState, activate_action, next_animation_tick, render_icon_set, run_action,
};
use crate::ipc::ControlHandler;

fn icon(phase: VoicePhase, frame: u8) -> Vec<ksni::Icon> {
    render_icon_set(phase, frame)
        .into_iter()
        .map(|image| {
            let size = image.size as i32;
            let mut data = image.rgba;
            for pixel in data.chunks_exact_mut(4) {
                pixel.rotate_right(1);
            }
            ksni::Icon {
                width: size,
                height: size,
                data,
            }
        })
        .collect()
}

struct KovaTray {
    state: TrayState,
    handler: Arc<dyn ControlHandler>,
    runtime: tokio::runtime::Handle,
}

fn menu_item(
    item: TrayMenuItem,
    handler: &Arc<dyn ControlHandler>,
    runtime: &tokio::runtime::Handle,
) -> ksni::MenuItem<KovaTray> {
    use ksni::menu::*;
    match item {
        TrayMenuItem::Separator => MenuItem::Separator,
        TrayMenuItem::Submenu { label, items } => SubMenu {
            label: label.into(),
            submenu: items
                .into_iter()
                .map(|item| menu_item(item, handler, runtime))
                .collect(),
            ..Default::default()
        }
        .into(),
        TrayMenuItem::Action {
            label,
            action,
            enabled,
            checked,
        } => {
            let handler = handler.clone();
            let runtime = runtime.clone();
            let activate: Box<dyn Fn(&mut KovaTray) + Send> =
                Box::new(move |this: &mut KovaTray| {
                    run_action(
                        handler.clone(),
                        runtime.clone(),
                        this.state.snapshot.clone(),
                        action,
                    );
                });
            if let Some(checked) = checked {
                CheckmarkItem {
                    label: label.into(),
                    enabled,
                    checked,
                    activate,
                    ..Default::default()
                }
                .into()
            } else {
                StandardItem {
                    label: label.into(),
                    enabled,
                    activate,
                    ..Default::default()
                }
                .into()
            }
        }
    }
}

impl ksni::Tray for KovaTray {
    fn id(&self) -> String {
        "kova".into()
    }

    fn title(&self) -> String {
        self.state.title()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        icon(self.state.phase(), self.state.frame)
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        run_action(
            self.handler.clone(),
            self.runtime.clone(),
            self.state.snapshot.clone(),
            activate_action(),
        );
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        self.state
            .menu()
            .into_iter()
            .map(|item| menu_item(item, &self.handler, &self.runtime))
            .collect()
    }
}

pub fn spawn_tray(
    handler: Arc<dyn ControlHandler>,
    mut rx: watch::Receiver<RuntimeSnapshot>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let initial = rx.borrow().clone();
        let tray = KovaTray {
            state: TrayState::new(initial),
            handler,
            runtime: tokio::runtime::Handle::current(),
        };
        let handle = match tray.spawn().await {
            Ok(h) => h,
            Err(err) => {
                debug!(error = %err, "System tray unavailable; running headless");
                return;
            }
        };

        let mut tick = super::animation_timer();
        loop {
            let animate = next_animation_tick(&rx);
            tokio::select! {
                result=rx.changed()=>{if result.is_err(){break;}let snap=rx.borrow().clone();handle.update(move|t|t.state.set_snapshot(snap)).await;}
                _=tick.tick(),if animate=>{handle.update(|t|t.state.advance_frame()).await;}
            }
        }
    })
}
