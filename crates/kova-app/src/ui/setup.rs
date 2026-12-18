use super::*;

pub(super) const MANAGED: &str = "@managed";

#[derive(serde::Deserialize)]
struct Status {
    #[serde(default)]
    local: crate::local_opencode::Local,
    installed: bool,
    running: bool,
    selected: bool,
    project: String,
    error: Option<String>,
    download: bool,
    #[serde(default)]
    upgrade_available: bool,
}

pub(super) enum Choice {
    Local(crate::local_opencode::Local),
    Install(Option<String>),
    Upgrade,
    Start,
    Stop,
    Server(String),
}

#[derive(Default)]
pub(super) struct Setup {
    status: Option<Status>,
    pending: Option<&'static str>,
    error: Option<String>,
    pub(super) confirm: Option<Choice>,
    pub(super) pair: bool,
    local: bool,
    path: TextEdit,
}

impl Setup {
    pub(super) fn switching(&self) -> bool {
        self.pending.is_some_and(|action| action != "status")
    }
}

impl UiState {
    pub(super) fn opencode_summary(&self) -> &'static str {
        let Some(status) = &self.setup.status else {
            return "Check OpenCode status in Brain setup.";
        };
        if status.selected && status.running {
            "Managed OpenCode is running."
        } else if !self.snapshot.config.connections.is_empty() {
            "Saved OpenCode connection found."
        } else if status.installed {
            "Managed OpenCode is installed. Resume it in setup."
        } else if status.local.incompatible {
            "Local OpenCode needs an update. Kova requires 2.6 or later in V2."
        } else if status.local.running.is_some() {
            "A local OpenCode service is listening."
        } else if status.local.cli.is_some() {
            "OpenCode CLI found. Start it in setup."
        } else if status.local.configured {
            "OpenCode settings found. Pair with a link or install the CLI."
        } else {
            "Install managed OpenCode or pair a server in setup."
        }
    }

    pub(super) fn managed_selected(&self) -> bool {
        self.snapshot.config.brain.connection_id.as_deref() == Some(MANAGED)
    }

    pub(super) fn refresh_managed(&mut self) {
        self.request_managed("status", None);
    }

    fn request_managed(&mut self, action: &'static str, source: Option<String>) {
        if self.setup.pending.is_some() || self.cmd_tx.is_none() {
            return;
        }
        self.setup.pending = Some(action);
        self.setup.error = None;
        self.send(ControlRequest::ManagedBrain {
            action: action.into(),
            source,
        });
    }

    fn confirm_switch(&mut self) {
        match self.setup.confirm.take() {
            Some(Choice::Local(local)) => {
                self.request_managed("pair-local", serde_json::to_string(&local).ok())
            }
            Some(Choice::Install(source)) => self.request_managed("install", source),
            Some(Choice::Upgrade) => self.request_managed("upgrade", None),
            Some(Choice::Start) => self.request_managed("start", None),
            Some(Choice::Stop) => self.request_managed("stop", None),
            Some(Choice::Server(id)) if !self.managed_selected() => {
                let mut config = self.snapshot.config.clone();
                config.brain.connection_id = Some(id);
                config.brain.session_id = None;
                config.brain.model = None;
                self.send(ControlRequest::UpdateConfig { config });
            }
            _ => {}
        }
    }
}

pub(super) async fn dispatch(
    paths: KovaPaths,
    handle: rune::AppHandle<UiState>,
    req: ControlRequest,
) {
    let response = tokio::time::timeout(
        Duration::from_secs(match &req {
            ControlRequest::ManagedBrain { action, .. } if action == "status" => 15,
            _ => 600,
        }),
        crate::ipc::send_request(&paths, &req),
    )
    .await;
    let result = match response {
        Ok(Ok(ControlResponse::Ok {
            message: Some(json),
            ..
        })) => {
            serde_json::from_str::<Status>(&json).map_err(|e| format!("Invalid Brain status: {e}"))
        }
        Ok(Ok(ControlResponse::Error { message })) => Err(message),
        Ok(Ok(_)) => Err("Missing Brain status.".into()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("No reply from Kova. Refresh status before retrying.".into()),
    };
    handle.update(move |s, _| {
        let pairing = s.setup.pending == Some("pair-local");
        let switching = s.setup.switching();
        s.setup.pending = None;
        match result {
            Ok(status) => {
                if switching {
                    s.setup.local = false;
                    s.setup.pair = !status.selected && !pairing;
                    if pairing {
                        s.notice = Some(("Local OpenCode connected. Review your Brain and model next.".into(), false));
                    }
                    if status.selected && status.running {
                        s.refresh_connection_debounced(Some(MANAGED.into()));
                    }
                }
                s.setup.status = Some(status);
            }
            Err(message) => {
                s.setup.status = None;
                if switching {
                    // Installation may have succeeded even if startup failed.
                    s.refresh_managed();
                }
                s.setup.error = Some(message);
            }
        }
    });
}

fn confirmation(state: &UiState, choice: &Choice, k: &Kit) -> El {
    let project = &state.snapshot.config.brain.project_dir;
    let destination = match choice {
        Choice::Local(local) => {
            let cli = local.cli.as_deref().unwrap_or(Path::new("opencode"));
            let effect = if state.snapshot.config.connections.is_empty() && state.snapshot.config.brain.connection_id.is_none() {
                "This will become your first Brain."
            } else {
                "Your current Brain will stay selected."
            };
            let target = local.running.as_deref().unwrap_or("the local service");
            format!("Run {} to connect to {target}? Kova can start OpenCode if needed and reuse a saved pairing or request a new link. This uses the server's accounts and settings. {effect}", cli.display())
        }
        Choice::Server(id) => format!(
            "Start a new conversation on {} in {}? Choose a model after switching.",
            state.server_name(id),
            project.display()
        ),
        Choice::Upgrade => "Download the tested OpenCode update? Kova will stop the idle managed Brain, back up its private data and restart it. If validation fails, Kova will restore the previous version and data.".into(),
        Choice::Stop => "Stop managed OpenCode and return to your saved paired Brain and conversation? If you have no paired Brain, connect a server next.".into(),
        other => {
            let verb = match other {
                Choice::Install(Some(path)) => format!("Verify and install OpenCode from {path}"),
                Choice::Install(None) => "Download, verify and install OpenCode".into(),
                _ => "Start managed OpenCode".into(),
            };
            let folder = state.setup.status.as_ref().map_or("", |s| &s.project);
            format!("{verb} and use the managed conversation in {folder}?")
        }
    };
    col().w_full().gap(8.)
        .child(text(destination).font(k.ty.ui_medium).color(k.c.text_base).wrap())
        .child(hint("Each conversation and its accounts stay on the original server. Managed OpenCode has a separate local working notebook. Kova's local Chat log stays shared.", k))
        .child(row().gap(8.)
            .child(Button::new(if matches!(choice, Choice::Local(_)) { "Connect locally" } else { "Confirm switch" }).variant(ButtonVariant::Contrast)
                .on_press(UiState::confirm_switch).build(k).key("brain-confirm"))
            .child(Button::new("Cancel").on_press(|s: &mut UiState| s.setup.confirm = None)
                .build(k).key("brain-cancel")))
}

fn install(state: &UiState, status: &Status, k: &Kit) -> El {
    let mut controls = row().w_full().gap(8.).center_y();
    if status.download && !state.setup.local {
        return controls
            .child(
                Button::new("Download and install")
                    .variant(if state.setup.status.as_ref().is_some_and(|s| s.local.cli.is_some())
                        || !state.snapshot.config.connections.is_empty() {
                        ButtonVariant::Ghost
                    } else {
                        ButtonVariant::Contrast
                    })
                    .on_press(|s: &mut UiState| s.setup.confirm = Some(Choice::Install(None)))
                    .build(k)
                    .key("brain-download"),
            )
            .child(
                Button::new("Use local file")
                    .on_press(|s: &mut UiState| s.setup.local = true)
                    .build(k)
                    .key("brain-local"),
            );
    }
    controls = controls
        .child(
            TextInput::new(&state.setup.path)
                .placeholder(if cfg!(windows) {
                    "OpenCode 2.6.0 x64 baseline ZIP or EXE (full path)"
                } else {
                    "OpenCode 2.6.0 executable or tar.gz (full path)"
                })
                .on_edit(|s: &mut UiState| &mut s.setup.path)
                .build(k)
                .grow(1.)
                .min_w(0.),
        )
        .child(
            Button::new("Verify and install")
                .disabled(!Path::new(state.setup.path.text.trim()).is_absolute())
                .on_press(|s: &mut UiState| {
                    s.setup.confirm = Some(Choice::Install(Some(s.setup.path.text.trim().into())));
                })
                .build(k)
                .key("brain-install"),
        );
    if status.download {
        controls = controls.child(
            Button::new("Back")
                .on_press(|s: &mut UiState| s.setup.local = false)
                .build(k),
        );
    }
    controls
}

#[cfg(windows)]
fn show_directory(folder: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the checked directory path is NUL terminated and lives through the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            windows_sys::w!("open"),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    result as isize > 32
}

#[cfg(not(windows))]
fn show_directory(folder: &Path) -> bool {
    std::process::Command::new("xdg-open")
        .arg(folder)
        .status()
        .is_ok_and(|s| s.success())
}

fn open_folder(state: &mut UiState) {
    let folder = state.snapshot.config.brain.project_dir.clone();
    let Some(handle) = state.ui_handle.clone() else {
        return;
    };
    std::thread::spawn(move || {
        if !folder.is_absolute() || !folder.is_dir() || !show_directory(&folder) {
            handle.update(move |s, _| {
                s.notice = Some((
                    format!("Could not open {} locally.", folder.display()),
                    true,
                ));
            });
        }
    });
}

pub(super) fn card(state: &UiState, k: &Kit) -> El {
    let setup = &state.setup;
    if let Some(choice) = &setup.confirm {
        let title = if matches!(choice, Choice::Local(_)) { "Connect local OpenCode" } else { "Switch Brain" };
        return section_card(title, vec![confirmation(state, choice, k)], k);
    }
    let brain = &state.snapshot.config.brain;
    let managed = state.managed_selected();
    let mut rows = vec![];
    let local = setup.status.as_ref().map(|s| &s.local);
    let saved = &state.snapshot.config.connections;
    let matching = local.and_then(|l| l.running.as_deref()).and_then(|url| {
        saved.iter().find(|c| crate::local_opencode::same_server(url, &c.base_url))
    });
    if let Some(id) = &brain.connection_id {
        rows.push(setting_row(
            &format!("Current Brain: {}", state.server_name(id)),
            &brain.project_dir.display().to_string(),
            Button::new("Open assistant folder")
                .disabled(!state.snapshot.brain_project_ready)
                .on_press(open_folder)
                .build(k)
                .key("brain-folder"),
            k,
        ));
    }
    if !managed && !setup.switching() {
        if let Some(conn) = brain.connection_id.as_deref().and_then(|id| state.snapshot.config.connection(id)).or(matching).or_else(|| saved.first()) {
            let online = state.snapshot.inventories.iter().any(|i| i.connection_id == conn.id && i.connected);
            let id = conn.id.clone();
            rows.push(setting_row(
                &format!("{} · {}", conn.name, if online { "Connected" } else { "Saved connection" }),
                if online { "Your server is ready. Choose a model in Brain settings." }
                else { "Check that OpenCode is running, then retry with your saved credentials." },
                Button::new(if online { "Refresh models" } else { "Reconnect" })
                    .on_press(move |s: &mut UiState| s.refresh_connection_debounced(Some(id.clone())))
                    .build(k).key("brain-reconnect"), k,
            ));
        }
        if let Some(local) = local.filter(|_| matching.is_none()) {
            if local.incompatible {
                rows.push(hint("Kova requires OpenCode 2.x starting at 2.6.0. Update your service or use managed OpenCode.", k));
            } else if local.cli.is_some() {
                let local = local.clone();
                let running = local.running.is_some();
                rows.push(setting_row(
                    if running { "OpenCode is running on this computer" } else { "OpenCode CLI found" },
                    if running { "Connect to use your existing providers and settings." }
                    else { "Kova can start the local service and verify compatibility." },
                    Button::new(if running { "Connect locally" } else { "Start and connect" })
                        .disabled(setup.pending.is_some())
                        .variant(if saved.is_empty() && !setup.status.as_ref().is_some_and(|s| s.installed) { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
                        .on_press(move |s: &mut UiState| s.setup.confirm = Some(Choice::Local(local.clone())))
                        .build(k).key("brain-connect-local"), k,
                ));
            } else if local.running.is_some() || local.configured {
                rows.push(hint(if local.running.is_some() {
                    "A local OpenCode service is listening. Use a pairing link or add the OpenCode CLI to PATH."
                } else {
                    "OpenCode settings found, but no CLI. Use a pairing link or install OpenCode V2."
                }, k));
            }
        }
    }
    let description = match setup.pending {
        Some("install") => "Installing and verifying OpenCode…",
        Some("pair-local") => "Connecting to local OpenCode and checking models…",
        Some("upgrade") => "Updating managed OpenCode and checking history…",
        Some("start") => "Starting managed OpenCode…",
        Some("stop") => "Returning to paired OpenCode…",
        Some(_) => "Checking managed OpenCode…",
        None => match &setup.status {
            Some(s) if s.selected != managed => "Waiting for the current Brain to update…",
            Some(s) if s.running => "Running locally with separate accounts and history.",
            Some(s) if s.installed => "Installed and stopped. Resume without reinstalling.",
            Some(s) if !s.download => {
                "Provide a compatible OpenCode executable for Kova to verify."
            }
            Some(_) => "Kova runs a private copy with separate accounts, settings and history.",
            None => "Managed status unavailable.",
        },
    };
    let title = if setup.status.is_some() && brain.connection_id.is_none() && saved.is_empty()
        && !local.is_some_and(|l| l.cli.is_some() || l.running.is_some()) {
        "Managed by Kova (recommended)"
    } else {
        "Managed by Kova"
    };
    let mut runtime = col().w_full().gap(8.).child(setting_row(
        title,
        description,
        Button::new(if managed {
            "Refresh status and models"
        } else {
            "Refresh status"
        })
        .disabled(setup.pending.is_some())
        .on_press(|s: &mut UiState| {
            s.refresh_managed();
            if s.managed_selected() {
                s.refresh_connection_debounced(Some(MANAGED.into()));
            }
        })
        .build(k)
        .key("brain-status"),
        k,
    ));
    if let Some(error) = setup
        .error
        .as_ref()
        .or_else(|| setup.status.as_ref()?.error.as_ref())
    {
        runtime = runtime.child(hint(error, k));
    }
    if setup.pending.is_none() {
        if let Some(status) = setup.status.as_ref().filter(|s| s.selected == managed) {
            if !status.installed {
                runtime = runtime.child(install(state, status, k));
            } else if !managed || !status.running {
                runtime = runtime.child(
                    Button::new("Resume managed Brain")
                        .on_press(|s: &mut UiState| s.setup.confirm = Some(Choice::Start))
                        .build(k)
                        .key("brain-resume"),
                );
            }
            if managed && status.running && status.upgrade_available {
                runtime = runtime.child(
                    Button::new("Update managed OpenCode")
                        .on_press(|s: &mut UiState| s.setup.confirm = Some(Choice::Upgrade))
                        .build(k)
                        .key("brain-upgrade"),
                );
            }
            if managed {
                runtime = runtime.child(
                    Button::new("Return to paired OpenCode")
                        .on_press(|s: &mut UiState| s.setup.confirm = Some(Choice::Stop))
                        .build(k)
                        .key("brain-stop"),
                );
            }
        }
    }
    if cfg!(any(target_os = "linux", all(windows, target_arch = "x86_64"))) {
        rows.push(runtime);
    }
    if !managed && !setup.switching() {
        let wizard = state.panel.wizard == Some(1);
        rows.push(setting_row(
            "Pair with a link",
            "Paste the one-time link from the person who manages your OpenCode server.",
            Button::new(if wizard && setup.pair {
                "Hide pairing"
            } else {
                "Pair a server"
            })
            .on_press(move |s: &mut UiState, tx: &mut Tx| {
                if wizard {
                    s.setup.pair = !s.setup.pair;
                } else if s.panel.wizard.is_some() {
                    s.panel.wizard = Some(1);
                    s.setup.pair = true;
                    tx.scroll_to_instant("setup", 0., 0.);
                } else {
                    navigate(s, tx, NavPage::Connections);
                }
            })
            .build(k)
            .key("brain-pair"),
            k,
        ));
    }
    section_card("OpenCode setup", rows, k)
}

#[cfg(all(test, any(target_os = "linux", all(windows, target_arch = "x86_64"))))]
mod tests {
    use super::*;

    fn click(rt: &mut rune::Runtime<UiState>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
    }

    fn status(installed: bool, selected: bool) -> Status {
        Status {
            local: Default::default(),
            installed,
            selected,
            running: selected,
            project: "/private/assistant".into(),
            error: None,
            download: true,
            upgrade_available: false,
        }
    }

    #[test]
    fn local_discovery_requires_consent_and_never_replaces_a_saved_brain() {
        for dark in [true, false] {
            for running in [true, false] {
                let mut state = UiState::default();
                state.panel.wizard = Some(1);
                state.connected_to_daemon = true;
                let (tx, rx) = std_mpsc::channel();
                state.cmd_tx = Some(tx);
                let mut initial = status(false, false);
                let path = if cfg!(windows) { r"C:\Program Files\OpenCode\opencode.exe" } else { "/opt/opencode" };
                initial.local.cli = Some(path.into());
                initial.local.running = running.then(|| "http://127.0.0.1:4000".into());
                state.setup.status = Some(initial);
                let mut rt = rune::Runtime::new(state, view, (890., 530.), rune::Env::new(dark, 1.));
                rt.frame(0.);
                click(&mut rt, "brain-connect-local");
                click(&mut rt, "brain-cancel");
                click(&mut rt, "brain-connect-local");
                assert!(rx.try_recv().is_err());
                click(&mut rt, "brain-confirm");
                assert!(matches!(rx.try_recv(), Ok((ControlRequest::ManagedBrain { action, source }, _))
                    if action == "pair-local" && source.as_deref().and_then(|s| serde_json::from_str::<crate::local_opencode::Local>(s).ok())
                        .is_some_and(|l| l.cli.as_deref() == Some(Path::new(path)) && l.running.is_some() == running)));
                assert!(rt.find("brain-connect-local").is_none());
                assert!(rt.find("brain-download").is_none());
            }
            let mut state = preview_state(NavPage::Brain);
            let (tx, rx) = std_mpsc::channel();
            state.cmd_tx = Some(tx);
            let mut initial = status(false, false);
            initial.local.cli = Some("opencode".into());
            initial.local.running = Some("http://127.0.0.1:4000".into());
            state.setup.status = Some(initial);
            state.snapshot.config.connections[0].base_url = "http://localhost:4000".into();
            let mut rt = rune::Runtime::new(state, view, (980., 760.), rune::Env::new(dark, 1.));
            rt.frame(0.);
            assert!(rt.find("brain-connect-local").is_none());
            click(&mut rt, "brain-reconnect");
            assert!(matches!(rx.try_recv(), Ok((ControlRequest::RefreshInventory { .. }, _))));
        }
    }

    #[test]
    fn first_run_offers_pairing_and_requires_install_confirmation() {
        for dark in [true, false] {
            for download in [true, false] {
                let mut state = UiState::default();
                state.panel.wizard = Some(1);
                state.connected_to_daemon = true;
                let (tx, rx) = std_mpsc::channel();
                state.cmd_tx = Some(tx);
                state.setup.status = Some(Status {
                    download,
                    ..status(false, false)
                });
                let local = if cfg!(windows) { r"C:\Downloads\OpenCode CLI.zip" } else { "/opt/opencode" };
                state.setup.path = TextEdit::new(local);
                let mut rt =
                    rune::Runtime::new(state, view, (890., 530.), rune::Env::new(dark, 1.));
                rt.frame(0.);
                click(&mut rt, "brain-pair");
                assert!(rt.find("setting-Pair OpenCode server").is_some());
                let key = if download {
                    "brain-download"
                } else {
                    "brain-install"
                };
                click(&mut rt, key);
                click(&mut rt, "brain-cancel");
                click(&mut rt, key);
                assert!(rx.try_recv().is_err());
                click(&mut rt, "brain-confirm");
                assert!(
                    matches!(rx.try_recv(), Ok((ControlRequest::ManagedBrain { action, source }, _))
                    if action == "install" && source.as_deref() == (!download).then_some(local))
                );
                assert!(rt.find(key).is_none());
            }
        }
    }

    #[test]
    fn managed_upgrade_requires_confirmation_and_a_private_server() {
        for managed in [false, true] {
            let mut state = preview_state(NavPage::Brain);
            if managed {
                state.snapshot.config.brain.connection_id = Some(MANAGED.into());
            }
            let (tx, rx) = std_mpsc::channel();
            state.cmd_tx = Some(tx);
            state.setup.status = Some(Status {
                upgrade_available: true,
                running: true,
                ..status(true, managed)
            });
            let mut rt = rune::Runtime::new(state, view, (980., 760.), rune::Env::new(true, 1.));
            rt.frame(0.);
            assert_eq!(rt.find("brain-upgrade").is_some(), managed);
            if managed {
                click(&mut rt, "brain-upgrade");
                assert!(rx.try_recv().is_err());
                click(&mut rt, "brain-confirm");
                assert!(
                    matches!(rx.try_recv(), Ok((ControlRequest::ManagedBrain { action, source: None }, _))
                    if action == "upgrade")
                );
            }
        }
    }

    #[test]
    fn paired_and_managed_brains_switch_only_on_confirmation() {
        for dark in [true, false] {
            for managed in [true, false] {
                let mut state = preview_state(NavPage::Brain);
                if managed {
                    state.snapshot.config.brain.connection_id = Some(MANAGED.into());
                    state.snapshot.inventories[0].connection_id = MANAGED.into();
                    state.snapshot.inventories[0].models.clear();
                }
                let (tx, rx) = std_mpsc::channel();
                state.cmd_tx = Some(tx);
                state.setup.status = Some(status(true, managed));
                let mut rt =
                    rune::Runtime::new(state, view, (980., 760.), rune::Env::new(dark, 1.));
                rt.frame(0.);
                assert_eq!(rt.find("setting-Brain server").is_none(), managed);
                assert!(rt.find("brain-folder").is_some());
                assert!(rt.find("brain-download").is_none());
                if managed {
                    click(&mut rt, "brain-model-value-trigger");
                    assert!(
                        matches!(rx.try_recv(), Ok((ControlRequest::RefreshInventory { connection_id }, _))
                        if connection_id == MANAGED)
                    );
                    rt.update(|s, _| s.brain_model_dd = Default::default());
                    rt.frame(0.1);
                }
                click(
                    &mut rt,
                    if managed {
                        "brain-stop"
                    } else {
                        "brain-resume"
                    },
                );
                assert!(rx.try_recv().is_err());
                click(&mut rt, "brain-confirm");
                assert!(
                    matches!(rx.try_recv(), Ok((ControlRequest::ManagedBrain { action, source: None }, _))
                    if action == if managed {"stop"} else {"start"})
                );
            }
        }
    }
}
