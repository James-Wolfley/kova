use super::*;
use crate::updates::{self, Action, Channel, Mode, Status};

#[derive(Default)]
pub(super) struct State {
    status: Status,
    busy: bool,
    pub confirm: Option<&'static str>,
}

impl UiState {
    pub(super) fn load_updates(&mut self, action: Option<Action>) {
        let Some(handle) = self.ui_handle.clone() else {
            return;
        };
        if self.panel.updates.busy {
            return;
        }
        self.panel.updates.busy = true;
        self.panel.updates.confirm = None;
        std::thread::spawn(move || {
            let paths = KovaPaths::resolve();
            let result = action.map(|a| updates::run(&paths, a));
            let status = updates::status(&paths);
            handle.update(move |s, _| {
                s.panel.updates.busy = false;
                match status {
                    Ok(status) => s.panel.updates.status = status,
                    Err(e) => s.notice = Some((e.to_string(), true)),
                }
                if let Some(result) = result {
                    s.notice = Some(match result {
                        Ok(message) => (message, false),
                        Err(e) => (e.to_string(), true),
                    });
                }
            });
        });
    }
}

pub(super) fn view_updates(state: &UiState, k: &Kit, page: El) -> El {
    let panel = &state.panel.updates;
    let mode = panel.status.mode;
    let ready = updates::configured();
    let channel = panel.status.channel;
    let next = if channel == Channel::Release { Channel::Dev } else { Channel::Release };
    let action = |label: &'static str, command: Action, enabled: bool, confirm: bool| {
        let pending = panel.confirm == Some(label);
        Button::new(if pending { "Confirm" } else { label })
            .disabled(panel.busy || !enabled)
            .on_press(move |s: &mut UiState| {
                if confirm && !pending {
                    s.panel.updates.confirm = Some(label);
                } else {
                    s.load_updates(Some(command));
                }
            })
            .build(k)
    };
    let info = if panel.busy {
        "Working…"
    } else if !ready {
        "This build has no configured release feed and signing key."
    } else if panel.status.message.is_empty() {
        "No checks yet."
    } else {
        &panel.status.message
    };
    let install = if cfg!(windows) {
        "Update kova.exe and its DLLs in this writable folder. Restart Kova and its service afterward."
    } else {
        "Check again and replace ~/.local/bin/kova if a newer release is available."
    };
    page.child(section_card("Kova updates", vec![
        setting_row(&format!("Running Kova {} · {}", env!("CARGO_PKG_VERSION"), updates::target()), info,
            action("Check now", Action::Check, ready, false), k),
        setting_row("Update channel", match (channel, mode) {
            (Channel::Release, Mode::Install) => "Release · Stable builds. Switching will automatically install newer Dev pre-releases.",
            (Channel::Release, _) => "Release · Stable builds. Dev offers early builds that may have bugs.",
            (Channel::Dev, _) => "Dev · Public pre-releases. Release waits for a newer stable build. Switching keeps your schedule.",
        }, action(if next == Channel::Dev { "Switch to Dev" } else { "Switch to Release" },
            Action::Channel { channel: next }, updates::dev_available() || channel == Channel::Dev,
            mode == Mode::Install).key("update-channel"), k),
        setting_row("Daily checks", "Check while the background service runs. Turning this off also stops automatic installs.",
            action(if mode == Mode::Off { "Enable" } else { "Disable" },
                Action::Schedule { mode: if mode == Mode::Off { Mode::Check } else { Mode::Off } },
                ready || mode != Mode::Off, false), k),
        setting_row("Automatic installs", "Install verified releases during daily checks. Restart Kova and its service to use the new binary.",
            action(if mode == Mode::Install { "Stop installs" } else { "Enable installs" },
                Action::Schedule { mode: if mode == Mode::Install { Mode::Check } else { Mode::Install } },
                ready && mode != Mode::Off, mode != Mode::Install), k),
        setting_row("Install latest", install,
            action("Install", Action::Apply, ready, true), k),
        setting_row("Previous version", "Restore the saved release and disable daily checks. Restart Kova and its service after rollback.",
            action("Roll back", Action::Rollback, true, true), k),
    ], k))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn updates_render_headlessly() {
        for dark in [false, true] {
            let mut rt = rune::Runtime::new(
                preview_state(NavPage::Updates),
                view,
                (890., 530.),
                rune::Env::new(dark, 1.),
            );
            rt.frame(0.);
            for row in [
                "Update channel",
                "Daily checks",
                "Automatic installs",
                "Install latest",
                "Previous version",
            ] {
                assert!(rt.find(&format!("setting-{row}")).is_some());
            }
        }
    }
}
