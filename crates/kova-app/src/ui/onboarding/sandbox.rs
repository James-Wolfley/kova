use super::*;
use crate::ipc;
use anyhow::{Result, ensure};
use std::{fs, path::Path};

pub(super) type Update = Box<dyn FnOnce(&mut UiState, &mut Tx) + Send>;

pub(super) enum Handle {
    Window(rune::AppHandle<UiState>),
    Headless(std_mpsc::Sender<Update>),
}

impl Handle {
    pub(super) fn for_state(s: &UiState) -> Option<Self> {
        s.ui_handle
            .clone()
            .map(Self::Window)
            .or_else(|| s.draft.updates.clone().map(Self::Headless))
    }

    pub(super) fn update(&self, callback: impl FnOnce(&mut UiState, &mut Tx) + Send + 'static) {
        match self {
            Self::Window(handle) => handle.update(callback),
            Self::Headless(tx) => tx.send(Box::new(callback)).unwrap(),
        }
    }
}

#[test]
#[ignore = "run only through scripts/test-install-linux.py"]
fn install_workflow() -> Result<()> {
    let case = std::env::var("KOVA_INSTALL_CASE")?;
    ensure!(std::env::var("HOME")? == "/home/test" && Path::new("/work/kova").is_file());
    ensure!(std::process::id() < 1000 && !Path::new("/run/user").exists());
    let portable = case == "portable";
    let background = case == "service";
    let assistant = matches!(case.as_str(), "assistant" | "both" | "orpheus");
    let existing = matches!(case.as_str(), "fresh" | "reuse" | "erase");
    let imported = matches!(case.as_str(), "zip" | "folder");
    let retry = portable || matches!(case.as_str(), "cancel" | "retry");
    let paths = if portable {
        KovaPaths::portable_paths().unwrap()
    } else {
        KovaPaths::resolve()
    };
    if existing {
        let mut old = KovaConfig::default();
        old.panel.setup_pending = true;
        old.voice.cue_enabled = false;
        old.voice.echo_cancel = false;
        old.dictation.mode = Mode::Dictation;
        old.tts.persona = kova_core::VoicePersona::MonkeySpeak;
        old.save(&paths)?;
        fs::create_dir_all(&paths.state_dir)?;
        fs::write(paths.chat_log(), "")?;
    }
    let (draft, _gate) = prepare(&paths);
    let (original, start) = draft.unwrap();
    let mut s = UiState::default();
    begin(&mut s, original.clone(), Some(start));
    assert_eq!(s.draft.existing, existing);
    s.draft.portable = portable;
    choose_source(&mut s, case == "reuse" || imported);
    if imported {
        let mut source = paths.clone();
        source.config_dir = "/home/test/Old settings".into();
        source.state_dir = "/home/test/Old state".into();
        let mut old = KovaConfig::default();
        old.dictation.mode = Mode::Dictation;
        old.tts.persona = kova_core::VoicePersona::MonkeySpeak;
        old.brain.connection_id = Some("private".into());
        old.save(&source)?;
        install::backup_settings(&source)?;
        let input = if case == "zip" {
            source
                .state_dir
                .join("backups")
                .read_dir()?
                .next()
                .unwrap()?
                .path()
        } else {
            source.config_dir
        };
        check_source(&mut s, TextEdit::new(input.to_string_lossy()));
        assert!(s.draft.imported && s.draft.mode_chosen);
        assert_eq!(s.snapshot.config.dictation.mode, Mode::Dictation);
    }
    s.draft.background = Some(background);
    s.draft.mode_chosen = true;
    s.snapshot.config.dictation.mode = match case.as_str() {
        "assistant" | "orpheus" => Mode::Assistant,
        "both" => Mode::Both,
        _ => Mode::Dictation,
    };
    let runtime = tokio::runtime::Runtime::new()?;
    if assistant {
        runtime.block_on(local_opencode::start(Path::new("/opt/opencode")))?;
        s.draft.local = local_opencode::inspect(&paths.data_dir);
        s.draft.source = Some("local");
        s.snapshot.config.output_mode = OutputMode::ChatOnly;
        if case == "orpheus" {
            s.snapshot.config.output_mode = OutputMode::Both;
            s.snapshot.config.tts.backend = TtsBackendKind::Orpheus;
        }
    }
    let (updates, inbox) = std_mpsc::channel();
    s.draft.updates = Some(updates);
    let (commands, requests) = std_mpsc::channel();
    s.cmd_tx = Some(commands);
    s.draft.wipe = case == "erase";
    let mut locations = Locations::defaults();
    if case == "custom" {
        locations.bin = "/home/test/My App".into();
        locations.settings = "/home/test/Preferences".into();
        locations.chat = "/home/test/My Chat".into();
        s.snapshot
            .config
            .set_models_folder("/home/test/Speech Models".into());
        s.draft.locations = Some(locations.clone());
    }
    let occupied = Path::new("/home/test/Occupied/kova");
    if case == "occupied" {
        fs::create_dir_all(occupied.parent().unwrap())?;
        fs::write(occupied, "other program")?;
        let mut conflict = locations.clone();
        conflict.bin = occupied.parent().unwrap().into();
        s.draft.locations = Some(conflict);
    }
    let mut rt = rune::Runtime::new(s, view, (1100., 1400.), rune::Env::new(true, 1.));
    rt.frame(0.);
    let click = |rt: &mut rune::Runtime<UiState>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
    };
    click(&mut rt, "setup-Next");
    if assistant {
        assert_eq!(rt.state.panel.wizard, Some(1));
        runtime
            .block_on(install::probe(
                &rt.state.draft.connection(),
                &rt.state.snapshot.config,
                &paths,
            ))
            .map_err(anyhow::Error::msg)?;
        rt.update(|s, _| s.draft.verified = true);
        rt.frame(0.);
        click(&mut rt, "setup-Next");
    }
    if case != "reuse" && !imported {
        assert_eq!(rt.state.panel.wizard, Some(3));
        click(&mut rt, "setup-Next");
    }
    assert_eq!(rt.state.panel.wizard, Some(5));
    click(&mut rt, "setup-Install");
    assert!(!rt.state.draft.accepted);
    assert_eq!(paths.config_file().exists(), existing);
    assert!(!Locations::file().exists());
    let config = rt.state.snapshot.config.clone();
    click(&mut rt, "accept-licenses");
    assert!(rt.state.draft.accepted);
    if case == "changed" {
        let mut external = KovaConfig::default();
        external.tts.persona = kova_core::VoicePersona::MonkeySpeak;
        external.save(&paths)?;
    }
    let models = &config.tts.models_dir;
    if !retry {
        fs::create_dir_all(models.parent().unwrap())?;
        std::os::unix::fs::symlink("/models", models)?;
    }
    for label in ["setup-Install", "setup-Retry"] {
        click(&mut rt, label);
        assert!(rt.state.draft.busy, "{:?}", rt.state.notice);
        while rt.state.draft.busy {
            let update = inbox.recv_timeout(std::time::Duration::from_secs(75))?;
            rt.update(update);
            rt.frame(0.);
            if case == "cancel"
                && label == "setup-Install"
                && rt.state.draft.busy
                && rt.state.draft.status.starts_with("Downloading")
            {
                rt.frame(0.2);
                click(&mut rt, "setup-stop-downloads");
                assert!(rt.state.draft.cancelled.load(Ordering::Acquire));
            }
        }
        if label == "setup-Install" && matches!(case.as_str(), "occupied" | "changed") {
            assert!(rt.state.draft.failed);
            assert!(!Locations::file().exists());
            if case == "occupied" {
                assert_eq!(fs::read_to_string(occupied)?, "other program");
                assert!(!paths.config_file().exists());
                rt.update(|s, _| s.draft.locations = Some(locations.clone()));
            } else {
                assert_eq!(
                    KovaConfig::load(&paths)?.tts.persona,
                    kova_core::VoicePersona::MonkeySpeak
                );
                fs::remove_file(paths.config_file())?;
            }
            rt.frame(0.);
            continue;
        }
        if label == "setup-Install" && retry {
            if case == "cancel" {
                assert!(rt.state.draft.cancelled.load(Ordering::Acquire));
            }
            assert!(rt.state.draft.failed);
            assert!(!paths.config_file().exists());
            assert!(!Locations::file().exists());
            fs::create_dir_all(models.parent().unwrap())?;
            if models.exists() {
                fs::rename(models, models.with_file_name("partial"))?;
            }
            std::os::unix::fs::symlink("/models", models)?;
            continue;
        }
        ensure!(!rt.state.draft.failed, "{}", rt.state.draft.failure);
        break;
    }
    let dest = KovaPaths::resolve();
    assert_eq!(dest.is_portable(), portable);
    let desktop = Path::new("/home/test/.local/share/applications/kova.desktop");
    assert_eq!(desktop.exists(), !portable);
    if !portable {
        assert_eq!(Locations::installed(), locations);
        assert_eq!(dest.config_dir, locations.settings);
        assert_eq!(dest.chat_log(), locations.chat.join("chat.jsonl"));
        let app = locations.bin.join("kova");
        ensure!(fs::read_to_string(desktop)?.contains(&format!("Exec=\"{}\"", app.display())));
        ensure!(
            std::process::Command::new(app)
                .args(["ctl", "status", "--json"])
                .output()?
                .status
                .success()
        );
    }
    assert!(!crate::service::unit_file_path().exists());
    assert_eq!(paths.state_dir.join("backups").exists(), case == "fresh");
    assert_eq!(paths.chat_log().exists(), existing && case != "erase");
    let snap = runtime.block_on(install::snapshot(&dest))?;
    assert!(snap.config.panel.setup_pending);
    assert_eq!(snap.config.autostart, background);
    assert!(!snap.lifetime_restart_pending);
    assert!(!Path::new("/tmp/enabled").exists());
    assert!(matches!(
        runtime.block_on(ipc::send_request(&dest, &ControlRequest::SetAutostart { enabled: true }))?,
        ControlResponse::Error { .. }
    ));
    assert_eq!(snap.config.voice.cue_enabled, case != "reuse");
    assert_eq!(snap.config.voice.echo_cancel, case != "reuse");
    if case == "assistant" {
        let graph = std::process::Command::new("pw-dump").output()?;
        ensure!(
            graph.status.success()
                && String::from_utf8_lossy(&graph.stdout).contains("kova-aec-source"),
            "Missing PipeWire echo cancellation source"
        );
    }
    assert_eq!(snap.config.dictation.mode, config.dictation.mode);
    assert_eq!(snap.config.tts.models_dir, config.tts.models_dir);
    assert_eq!(
        snap.config.tts.persona == kova_core::VoicePersona::MonkeySpeak,
        case == "reuse" || imported
    );
    assert_eq!(snap.config.brain.connection_id.is_some(), assistant);
    if assistant {
        assert_eq!(rt.state.panel.wizard, Some(2));
        if available_models(&rt.state).is_empty() {
            click(&mut rt, "setup-Next");
            assert_eq!(rt.state.panel.wizard, Some(2));
            rt.update(|s, _| {
                s.providers.models = Some(
                    preview_state(NavPage::Brain).snapshot.inventories[0]
                        .models
                        .clone(),
                )
            });
            rt.frame(0.);
        }
        click(&mut rt, "setup-Next");
    }
    assert_eq!(rt.state.panel.wizard, Some(6));
    click(&mut rt, "setup-Continue to Kova");
    let mut delivered = 0;
    for (request, _) in requests.try_iter() {
        if matches!(
            request,
            ControlRequest::ArmSetupCompletion | ControlRequest::FinishSetup
        ) {
            if background && matches!(request, ControlRequest::FinishSetup) {
                fs::write("/tmp/fail-login", "")?;
                assert!(matches!(
                    runtime.block_on(ipc::send_request(&dest, &request))?,
                    ControlResponse::Error { .. }
                ));
                assert!(KovaConfig::load(&dest)?.panel.setup_pending);
                assert!(!Path::new("/tmp/enabled").exists());
                fs::remove_file("/tmp/fail-login")?;
            }
            ensure!(matches!(
                runtime.block_on(ipc::send_request(&dest, &request))?,
                ControlResponse::Ok { .. }
            ));
            delivered += 1;
        }
    }
    assert_eq!(delivered, 2);
    assert!(!KovaConfig::load(&dest)?.panel.setup_pending);
    assert_eq!(crate::service::unit_file_path().exists(), background);
    if background {
        assert!(Path::new("/tmp/enabled").exists());
        for enabled in [false, true] {
            let request = ControlRequest::SetAutostart { enabled };
            assert!(matches!(
                runtime.block_on(ipc::send_request(&dest, &request))?,
                ControlResponse::Ok { .. }
            ));
            assert_eq!(Path::new("/tmp/enabled").exists(), enabled);
            let saved = KovaConfig::load(&dest)?;
            assert_eq!(saved.autostart, enabled);
            assert_eq!(saved.panel.foreground_only, !enabled);
            assert!(!runtime.block_on(install::snapshot(&dest))?.lifetime_restart_pending);
        }
    }
    assert_eq!(
        install::installed_panel(&dest)?,
        (!portable).then(|| locations.bin.join("kova"))
    );
    assert!(prepare(&dest).0.is_none());
    runtime.block_on(ipc::send_request(&dest, &ControlRequest::Quit))?;
    Ok(())
}
