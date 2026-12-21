use super::*;
use crate::{
    install::{self, Connection, Plan},
    local_opencode,
    model_manager::ModelManager,
};
use kova_core::{
    KovaConfig,
    dictation::{Destination, Mode},
    paths::Locations,
};
use std::sync::atomic::{AtomicBool, Ordering};

type Gate = Arc<Mutex<std_mpsc::Receiver<()>>>;
type Start = std_mpsc::Sender<()>;

#[cfg(all(test, unix))]
mod sandbox;

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(feature = "native-voice")]
    #[test]
    fn fresh_defaults_follow_hardware_and_preserve_choices() {
        let mut s = UiState::default();
        s.draft.offline = true;
        s.panel.wizard = Some(3);
        s.snapshot.config = KovaConfig::default();
        suggest_models(&mut s);
        assert_eq!(s.snapshot.config.voice.stt_model, SttModel::Sherpa);
        assert_eq!(s.snapshot.config.tts.backend, TtsBackendKind::Kokoro);
        s.panel.system.hardware = Some(system::Hardware::test_gpu(8 << 30));
        suggest_models(&mut s);
        assert_eq!(s.snapshot.config.voice.stt_model, SttModel::ParakeetUnified);
        assert_eq!(s.snapshot.config.tts.backend, TtsBackendKind::Orpheus);
        assert!(s.snapshot.config.output_mode.speaks_aloud());
        for (reuse, imported, chosen) in [(true,false,false), (false,true,false), (false,false,true)] {
            s.draft.reuse = reuse;
            s.draft.imported = imported;
            s.draft.models_chosen = chosen;
            s.snapshot.config.voice.stt_model = SttModel::Nemotron35;
            s.snapshot.config.tts.backend = TtsBackendKind::Kokoro;
            s.snapshot.config.output_mode = OutputMode::ChatOnly;
            let saved = s.snapshot.config.clone();
            suggest_models(&mut s);
            assert_eq!(s.snapshot.config, saved);
        }
    }

    #[test]
    fn setup_cancel_discards_choices_and_never_opens_bridge() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = KovaPaths {
            config_dir: tmp.path().join("config"),
            state_dir: tmp.path().join("state"),
            data_dir: tmp.path().join("data"),
            runtime_dir: tmp.path().join("runtime"),
        };
        let (draft, gate) = prepare(&paths);
        let (cfg, start) = draft.unwrap();
        let mut state = UiState::default();
        begin(&mut state, cfg.clone(), Some(start));
        let mut change = cfg.clone();
        change.voice.input_device = Some("Test microphone".into());
        state.send(ControlRequest::UpdateConfig { config: change });
        assert_ne!(state.snapshot.config, cfg);
        let mut rt = rune::Runtime::new(state, view, (980., 760.), rune::Env::new(true, 1.));
        rt.frame(0.);
        let (x, y) = rt.find("setup-Next").unwrap();
        assert!(x > 600. && x < 850. && y > 390. && y < 700., "{x}, {y}");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(rt.state.panel.wizard, Some(0));
        drop(rt);
        assert_eq!(
            gate.unwrap().lock().unwrap().try_recv(),
            Err(std_mpsc::TryRecvError::Disconnected)
        );
        assert_eq!(KovaConfig::load(&paths).unwrap(), cfg);
        assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn fresh_settings_zip_restores_preferences_without_importing_identity() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir()?;
        let paths = KovaPaths {
            config_dir: tmp.path().join("config"),
            state_dir: tmp.path().join("state"),
            data_dir: tmp.path().join("data"),
            runtime_dir: tmp.path().join("run"),
        };
        let mut cfg = KovaConfig::default();
        cfg.dictation.mode = Mode::Dictation;
        cfg.brain.connection_id = Some("private".into());
        cfg.save(&paths)?;
        let before = std::fs::read(paths.config_file())?;
        install::backup_settings(&paths)?;
        install::backup_settings(&paths)?;
        assert_eq!(paths.state_dir.join("backups").read_dir()?.count(), 1);
        let zip = paths
            .state_dir
            .join("backups")
            .read_dir()?
            .next()
            .unwrap()?
            .path();
        assert_eq!(zip.metadata()?.permissions().mode() & 0o077, 0);
        let mut s = UiState::default();
        begin(&mut s, KovaConfig::default(), None);
        choose_source(&mut s, true);
        for valid in [&paths.config_dir, &paths.config_file(), &zip] {
            check_source(&mut s, TextEdit::new(tmp.path().to_string_lossy()));
            assert!(!s.draft.mode_chosen);
            assert!(
                s.draft
                    .input_error
                    .as_deref()
                    .unwrap()
                    .contains("config.toml")
            );
            check_source(&mut s, TextEdit::new(valid.to_string_lossy()));
            assert!(s.draft.mode_chosen && s.draft.input_error.is_none());
        }
        assert_eq!(s.snapshot.config.dictation.mode, Mode::Dictation);
        assert!(s.snapshot.config.brain.connection_id.is_none());
        assert_eq!(std::fs::read(paths.config_file())?, before);
        std::fs::rename(paths.config_file(), paths.config_dir.join("other"))?;
        std::os::unix::fs::symlink(paths.config_dir.join("other"), paths.config_file())?;
        assert!(install::backup_settings(&paths).is_err());
        Ok(())
    }

    #[test]
    fn setup_connection_next_requires_successful_probe() {
        for verified in [false, true] {
            let mut s = UiState::default();
            s.panel.wizard = Some(1);
            s.draft.offline = true;
            s.draft.source = Some("managed");
            s.draft.verified = verified;
            let mut rt = rune::Runtime::new(s, view, (890., 530.), rune::Env::new(false, 1.));
            rt.frame(0.);
            let (x, y) = rt.find("setup-Next").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.1);
            assert_eq!(rt.state.panel.wizard, Some(if verified { 3 } else { 1 }));
            if verified {
                assert!(
                    rt.state
                        .draft
                        .events
                        .iter()
                        .any(|e| e.ends_with("Next down"))
                );
                assert!(
                    rt.state
                        .draft
                        .events
                        .iter()
                        .any(|e| e.ends_with("Next release"))
                );
            }
        }
    }

    #[test]
    fn closed_local_cli_requires_explicit_start_and_connect() {
        let cli = std::path::PathBuf::from(if cfg!(windows) {
            r"C:\Users\test\AppData\Local\rune-opencode.stable\cli\2.6.0-test\opencode-cli.exe"
        } else {
            "/home/test/.local/share/rune-opencode.stable/cli/2.6.0-test/opencode-cli"
        });
        let local = local_opencode::Local {
            cli: Some(cli),
            running: None,
            ..Default::default()
        };
        assert!(local_startable(&local));
        let mut s = UiState::default();
        s.draft.local = local.clone();
        s.draft.source = Some("local-start");
        s.draft.verified = true;
        assert!(matches!(s.draft.connection(), Connection::Local(_)));
        assert_eq!(s.draft.connection_error(), "");
        s.draft.source = Some("local");
        assert!(!s.draft.connection_error().is_empty());
        assert!(!local_startable(&local_opencode::Local {
            running: Some("http://127.0.0.1:4321".into()),
            ..local.clone()
        }));
        assert!(!local_startable(&local_opencode::Local {
            incompatible: true,
            ..local.clone()
        }));
        assert!(!local_startable(&local_opencode::Local {
            cli: None,
            ..local
        }));
    }

    #[test]
    fn setup_voice_previews_cover_every_included_voice() {
        let voices = KOKORO_VOICES
            .iter()
            .map(|&(_, id, _)| id)
            .chain(ORPHEUS_VOICES.iter().copied());
        for voice in voices {
            let (_, bytes) = greetings::CLIPS
                .iter()
                .find(|(id, _)| *id == voice)
                .expect(voice);
            let (rate, pcm) = kova_voice::parse_wav_bytes(bytes).unwrap();
            assert!(
                pcm.len() > rate as usize / 2 && pcm.iter().any(|s| s.abs() > 0.01),
                "{voice}"
            );
        }
    }
}

#[derive(Default)]
pub(super) struct Draft {
    #[cfg(all(test, unix))]
    updates: Option<std_mpsc::Sender<sandbox::Update>>,
    portable: bool,
    locations: Option<Locations>,
    folders: bool,
    wipe: bool,
    reuse: bool,
    input: TextEdit,
    input_error: Option<String>,
    pub(super) history: Option<Vec<ChatEntry>>,
    existing: bool,
    fresh: bool,
    checking: bool,
    check_id: u64,
    verified: bool,
    detail: String,
    failure: String,
    cancelled: Arc<AtomicBool>,
    events: std::collections::VecDeque<String>,
    recording: bool,
    last_downloads: std::collections::HashMap<String, (DownloadState, u64)>,
    pub offline: bool,
    pub busy: bool,
    start: Option<Start>,
    original: Option<KovaConfig>,
    managed_progress: Arc<std::sync::atomic::AtomicU64>,
    pub(super) mode_chosen: bool,
    pub(super) imported: bool,
    pub(super) background: Option<bool>,
    source: Option<&'static str>,
    local: local_opencode::Local,
    link: TextEdit,
    accepted: bool,
    menus: [SelectState; 11],
    test: Option<Arc<AtomicBool>>,
    level: f32,
    audio_error: &'static str,
    pub(super) playing: bool,
    downloads: ModelManager,
    status: &'static str,
    failed: bool,
    managed_present: bool,
    models_chosen: bool,
}

fn suggest_models(s: &mut UiState) {
    if s.draft.reuse || s.draft.imported || s.draft.models_chosen || !s.draft.offline
        || s.draft.busy || s.draft.accepted || !matches!(s.panel.wizard, Some(0 | 1 | 3))
    {
        return;
    }
    let advice = recommendations::Advice::for_state(s);
    let cfg = &mut s.snapshot.config;
    cfg.voice.stt_model = advice.input();
    cfg.tts.backend = advice.output();
}

pub(super) fn prepare(paths: &KovaPaths) -> (Option<(KovaConfig, Start)>, Option<Gate>) {
    let Ok(cfg) = KovaConfig::load(paths) else {
        return (None, None);
    };
    if !cfg.panel.setup_pending && !install::installer_entry(paths) {
        return (None, None);
    }
    let (tx, rx) = std_mpsc::channel();
    (Some((cfg, tx)), Some(Arc::new(Mutex::new(rx))))
}

pub(super) fn begin(s: &mut UiState, cfg: KovaConfig, start: Option<Start>) {
    s.draft = Draft::default();
    s.draft.offline = true;
    s.draft.original = Some(cfg.clone());
    s.draft.existing = KovaPaths::resolve().config_file().is_file();
    s.draft.portable = KovaPaths::resolve().is_portable();
    s.draft.locations = Some(Locations::installed());
    s.draft.input = TextEdit::new(KovaPaths::resolve().config_dir.to_string_lossy());
    s.draft.reuse = s.draft.existing;
    if s.draft.portable {
        s.draft.background = Some(false);
    }
    s.draft.mode_chosen = s.draft.existing;
    s.draft.start = start;
    s.draft.source = cfg.brain.connection_id.as_ref().map(|_| "saved");
    s.panel.wizard = Some(0);
    s.snapshot.config = cfg;
    suggest_models(s);
    s.custom_persona_input = TextEdit::new(&s.snapshot.config.tts.custom_persona);
    if !s.draft.existing
        || (s.snapshot.config.panel.setup_pending
            && s.snapshot.config.connections.is_empty()
            && s.draft.source.is_none())
    {
        s.snapshot.config.project_routing = false;
    }
    s.draft.event("welcome");
}

pub(super) fn reopen(s: &mut UiState) {
    let paths = KovaPaths::resolve();
    if let Ok(cfg) = KovaConfig::load(&paths) {
        begin(s, cfg, None);
        s.draft.mode_chosen = true;
        s.draft.background = Some(s.snapshot.config.autostart);
        if let Some(handle) = s.ui_handle.clone() {
            std::thread::spawn(move || discover(&paths, &handle));
        }
    }
}

pub(super) fn discover(paths: &KovaPaths, handle: &rune::AppHandle<UiState>) {
    let (inputs, outputs) = kova_voice::list_audio_devices();
    handle.update(move |s, _| {
        s.snapshot.audio_inputs = inputs;
        s.snapshot.audio_outputs = outputs;
    });
    let data = paths.data_dir.clone();
    let installed = kova_opencode::installer::current(&data.join("runtime/opencode")).is_ok();
    let hardware = system::Hardware::detect();
    handle.update(move |s, _| {
        if s.draft.paths().data_dir == data {
            s.draft.managed_present = installed;
        }
        s.panel.system.hardware = Some(hardware);
        suggest_models(s);
    });
}

impl Draft {
    fn paths(&self) -> KovaPaths {
        if self.portable {
            KovaPaths::portable_paths().unwrap_or_else(KovaPaths::resolve)
        } else {
            KovaPaths::resolve()
        }
    }
    pub(super) fn log_progress(&mut self) {
        if !self.recording {
            return;
        }
        for p in self.downloads.snapshot() {
            let marker = (p.state, p.downloaded_bytes / (64 * 1024 * 1024));
            if self.last_downloads.insert(p.model_id.clone(), marker) != Some(marker) {
                self.event(&format!(
                    "{} {:?} {}/{} bytes",
                    p.model_id, p.state, p.downloaded_bytes, p.total_bytes
                ));
            }
        }
    }
    // Callers pass control names and fixed messages only. Never serialize edits, URLs or UI state.
    fn event(&mut self, name: &str) {
        use std::io::Write;
        if crate::updates::NEW_INSTALL_CHANNEL != crate::updates::Channel::Dev {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        if self.events.len() >= 256 {
            self.events.pop_front();
        }
        self.events.push_back(format!("{now} {name}"));
        if !self.recording {
            return;
        }
        let dir = self.paths().state_dir;
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let path = dir.join("setup.log");
        if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
            return;
        }
        if path.metadata().is_ok_and(|m| m.len() > 256 * 1024) {
            let _ = std::fs::rename(&path, dir.join("setup.previous.log"));
        }
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        if let Ok(mut file) = options.create(true).append(true).open(path) {
            for event in self.events.drain(..) {
                let _ = writeln!(file, "{event}");
            }
        }
    }
    fn connection(&self) -> Connection {
        match self.source {
            Some("local" | "local-start") => Connection::Local(self.local.clone()),
            Some("link") => Connection::Link(self.link.text.trim().into()),
            Some("managed") => Connection::Managed,
            _ => Connection::Saved,
        }
    }
    pub fn stop_test(&mut self) {
        if let Some(stop) = self.test.take() {
            stop.store(true, Ordering::Release);
        }
        self.level = 0.;
        self.audio_error = "";
    }
    fn connection_error(&self) -> &'static str {
        if self.checking {
            return "Checking OpenCode…";
        }
        match self.source {
            Some("link") if !install::valid_link(&self.link.text) => {
                "Paste a complete pairing link, including the one-time code."
            }
            Some("local" | "local-start") if self.local.incompatible => {
                "This version needs an update. Choose managed OpenCode or update it first."
            }
            Some("local" | "local-start") if self.local.cli.is_none() => {
                "No local OpenCode found. Choose managed OpenCode or a pairing link."
            }
            Some("local") if local_startable(&self.local) => {
                "OpenCode is installed here. Choose Start OpenCode here and connect."
            }
            None => "Choose how to connect your assistant.",
            _ if !self.verified => "Check the connection before continuing.",
            _ => "",
        }
    }
}

fn scan(s: &mut UiState) {
    let Some(handle) = s.ui_handle.clone() else {
        return;
    };
    let d = &mut s.draft;
    d.check_id += 1;
    let id = d.check_id;
    d.verified = false;
    d.checking = true;
    d.detail.clear();
    d.event("check connection");
    let source = d.source;
    let connection = d.connection();
    let cfg = s.snapshot.config.clone();
    let paths = d.paths();
    std::thread::spawn(move || {
        let local = local_opencode::inspect(&paths.data_dir);
        let recommended = local.cli.is_some() && local.running.is_some() && !local.incompatible;
        let choice = source.unwrap_or(if recommended { "local" } else { "managed" });
        let connection = match choice {
            "local" | "local-start" => Connection::Local(local.clone()),
            "managed" => Connection::Managed,
            _ => connection,
        };
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(install::probe(&connection, &cfg, &paths));
        handle.update(move |s, _| {
            let d = &mut s.draft;
            if d.check_id != id || !d.offline || s.panel.wizard != Some(1) {
                return;
            }
            d.local = local;
            d.source = Some(choice);
            d.checking = false;
            d.verified = result.is_ok();
            d.event(&format!(
                "check {choice}: {}",
                if d.verified { "available" } else { "failed" }
            ));
            d.detail = result.unwrap_or_else(str::to_owned);
        });
    });
}

#[cfg(any(
    all(target_os = "linux", feature = "native-voice"),
    all(windows, feature = "windows-voice")
))]
fn test_mic(s: &mut UiState) {
    #[cfg(all(target_os = "linux", feature = "native-voice"))]
    use kova_voice::capture::PipeWireCapture as Capture;
    #[cfg(all(windows, feature = "windows-voice"))]
    use kova_voice::WasapiCapture as Capture;
    if s.draft.test.is_some() {
        s.draft.stop_test();
        return;
    }
    let Some(handle) = s.ui_handle.clone() else {
        return;
    };
    let input = s.snapshot.config.voice.input_device.clone();
    let stop = Arc::new(AtomicBool::new(false));
    s.draft.test = Some(stop.clone());
    s.draft.audio_error = "";
    std::thread::spawn(move || {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        if let Ok(_capture) = Capture::spawn(input, tx) {
            let mut last = Instant::now();
            let mut heard = last;
            let mut peak = 0f32;
            while !stop.load(Ordering::Acquire) {
                while let Ok(data) = rx.try_recv() {
                    heard = Instant::now();
                    for sample in data {
                        peak = peak.max(sample.abs());
                    }
                }
                if heard.elapsed() > Duration::from_secs(3) {
                    break;
                }
                if last.elapsed() >= Duration::from_millis(50) {
                    let level = peak;
                    let token = stop.clone();
                    handle.update(move |s, _| {
                        if !token.load(Ordering::Acquire) {
                            let scale = s.snapshot.config.voice.microphone_level as f32 / 100.;
                            s.draft.level = (level * scale).min(1.).max(s.draft.level * 0.72);
                        }
                    });
                    peak = 0.;
                    last = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        handle.update(move |s, _| {
            if !stop.load(Ordering::Acquire) {
                s.draft.stop_test();
                s.draft.audio_error = "No input. Check microphone access or select another device.";
            }
        });
    });
}

fn voice(cfg: &KovaConfig) -> &str {
    if cfg.tts.backend == TtsBackendKind::Kokoro {
        &cfg.tts.kokoro_voice
    } else {
        &cfg.tts.voice
    }
}

#[cfg(any(
    all(target_os = "linux", feature = "native-voice"),
    all(windows, feature = "windows-voice")
))]
pub(super) fn play(s: &mut UiState) {
    use kova_voice::{PLAYBACK_SAMPLE_RATE, PlaybackBuffer};
    let Some(handle) = s.ui_handle.clone() else {
        return;
    };
    let Some(&(_, bytes)) = greetings::CLIPS
        .iter()
        .find(|(id, _)| *id == voice(&s.snapshot.config))
    else {
        return;
    };
    let output = s.snapshot.config.voice.output_device.clone();
    let volume = s.snapshot.config.voice.speech_volume.min(150) as f32 / 100.;
    s.draft.playing = true;
    s.draft.audio_error = "";
    std::thread::spawn(move || {
        let play_clip = || -> anyhow::Result<()> {
            let (rate, pcm) = kova_voice::parse_wav_bytes(bytes).map_err(anyhow::Error::msg)?;
            let buffer = PlaybackBuffer::new();
            #[cfg(target_os = "linux")]
            let _stream = kova_voice::playback::PipeWirePlayback::spawn(buffer.clone(), output)?;
            #[cfg(windows)]
            let _stream = kova_voice::WasapiPlayback::spawn(
                buffer.clone(), output, Arc::new(AtomicBool::new(false)),
            )?;
            // Bundled greetings bypass the daemon's speech queue.
            let mut samples = kova_voice::resample_linear(&pcm, rate, PLAYBACK_SAMPLE_RATE);
            for sample in &mut samples {
                *sample *= volume;
            }
            buffer.push_immediate(&samples);
            std::thread::sleep(Duration::from_secs_f32(
                pcm.len() as f32 / rate as f32 + 0.3,
            ));
            Ok(())
        };
        let failed = play_clip().is_err();
        handle.update(move |s, _| {
            s.draft.playing = false;
            if failed {
                s.draft.audio_error = "Couldn't play audio. Choose another speaker.";
                if !s.draft.offline {
                    s.notice = Some((s.draft.audio_error.into(), true));
                }
            }
        });
    });
}

#[cfg(not(any(
    all(target_os = "linux", feature = "native-voice"),
    all(windows, feature = "windows-voice")
)))]
pub(super) fn play(_: &mut UiState) {}
#[cfg(not(any(
    all(target_os = "linux", feature = "native-voice"),
    all(windows, feature = "windows-voice")
)))]
fn test_mic(_: &mut UiState) {}

fn run(s: &mut UiState) {
    #[cfg(not(all(test, unix)))]
    let Some(handle) = s.ui_handle.clone() else {
        return;
    };
    #[cfg(all(test, unix))]
    let Some(handle) = sandbox::Handle::for_state(s) else {
        return;
    };
    let d = &mut s.draft;
    if d.busy || !d.accepted {
        return;
    }
    let mut config = s.snapshot.config.clone();
    config.autostart = d.background == Some(true);
    config.panel.foreground_only = !config.autostart;
    let assistant = config.dictation.mode != Mode::Dictation;
    let connection = d.connection();
    let Some(mut original) = d.original.clone() else {
        return;
    };
    let paths = d.paths();
    if d.portable {
        if let Err(err) = install::activate_portable(&paths) {
            s.notice = Some((format!("Couldn't set up portable storage: {err}"), true));
            return;
        }
        config.make_portable(&paths);
        original.make_portable(&paths);
    }
    let locations = d.locations.clone().unwrap_or_else(Locations::installed);
    let wipe = d.wipe;
    let history = d.history.clone();
    d.cancelled = Default::default();
    d.recording = true;
    d.event(if d.failed { "retry" } else { "install" });
    d.event(&format!(
        "mode {:?}, background {}, project routing {}, fresh settings {}",
        config.dictation.mode, config.autostart, config.project_routing, d.fresh
    ));
    for spec in install::models(&config) {
        d.event(&format!(
            "{} {}",
            spec.id,
            if spec.is_installed(&config.tts.models_dir) {
                "found"
            } else {
                "requested"
            }
        ));
    }
    let plan = Plan {
        fresh: d.fresh,
        cancelled: d.cancelled.clone(),
        original,
        config,
        connection,
        accepted: d.accepted,
    };
    d.busy = true;
    d.failed = false;
    d.status = "Checking the installation.";
    let downloads = d.downloads.clone();
    let managed_progress = d.managed_progress.clone();
    std::thread::spawn(move || {
        let result = tokio::runtime::Runtime::new().unwrap().block_on(async {
            install::install(
                plan,
                paths.clone(),
                locations,
                wipe,
                history,
                downloads,
                managed_progress,
                |message| {
                    handle.update(move |s, _| {
                        s.draft.status = message;
                        s.draft.event(message);
                    });
                },
                |cfg| {
                    handle.update(move |s, _| {
                        s.draft.original = Some(cfg.clone());
                        s.draft.fresh = false;
                        s.draft.wipe = false;
                        s.draft.history = None;
                        s.draft.existing = true;
                        s.snapshot.config = cfg;
                        if s.snapshot.config.brain.connection_id.is_some() {
                            s.draft.source = Some("saved");
                            s.draft.link = TextEdit::default();
                        }
                    });
                },
            )
            .await?;
            install::snapshot(&paths).await
        });
        handle.update(move |s, _| {
            s.draft.log_progress();
            s.draft.busy = false;
            match result {
                Ok(snap) => {
                    s.draft.event("verification complete");
                    s.draft.offline = false;
                    s.draft.link = TextEdit::default();
                    s.panel.wizard = Some(if assistant { 2 } else { 6 });
                    s.apply_snapshot(snap);
                    if let Some(start) = s.draft.start.take() {
                        let _ = start.send(());
                    }
                    let model_ready = s.draft.reuse
                        && s.draft.source == Some("saved")
                        && s.snapshot.config.brain.model.is_some()
                        && model_error(s).is_none();
                    if !assistant || model_ready {
                        s.panel.wizard = Some(6);
                        s.send(ControlRequest::ArmSetupCompletion);
                    }
                }
                Err(error) => {
                    let d = &mut s.draft;
                    d.failure = install::explain(&error, d.status);
                    d.event(&format!("failed: {}", d.failure));
                    tracing::warn!("Setup failed: {} {}", d.status, d.failure);
                    if d.source == Some("link") && d.status == "Connecting OpenCode." {
                        d.verified = false;
                        d.link = TextEdit::default();
                        d.failure
                            .push_str(" Choose Change connection and paste a new link.");
                    }
                    s.draft.failed = true;
                }
            }
        });
    });
}

fn select(
    s: &UiState,
    n: usize,
    label: &'static str,
    value: Option<&str>,
    opts: Vec<SelectOption>,
    change: fn(&mut UiState, &str),
    k: &Kit,
    overlays: &mut Vec<El>,
) -> El {
    let voice = label == "Output voice model";
    let current = value.and_then(TtsBackendKind::parse).filter(|_| voice);
    Select::options(format!("first-{n}"), opts)
        .label(label)
        .placeholder("Choose…")
        .width(278.)
        .menu_min_width(if voice { 385. } else { 315. })
        .current(value)
        .current_label(current.map(|engine| engine.short_label()))
        .open_state(&s.draft.menus[n], move |s: &mut UiState| {
            &mut s.draft.menus[n]
        })
        .on_choose(move |s: &mut UiState, id, _| {
            s.draft.event(label);
            change(s, id);
            s.draft.accepted = false;
        })
        .build(k, overlays)
}

fn options(items: &[(&str, &str)]) -> Vec<SelectOption> {
    items
        .iter()
        .map(|&(id, label)| SelectOption::new(id, label))
        .collect()
}

fn choose_source(s: &mut UiState, reuse: bool) {
    let d = &mut s.draft;
    let Some(mut cfg) = d.original.clone() else {
        return;
    };
    d.reuse = reuse;
    d.models_chosen = false;
    d.input_error = None;
    d.fresh = !reuse && d.existing;
    d.wipe = false;
    d.history = None;
    d.imported = false;
    d.mode_chosen = reuse && d.existing;
    d.input = TextEdit::new(d.paths().config_dir.to_string_lossy());
    d.locations = Some(if reuse {
        Locations::installed()
    } else {
        Locations::defaults()
    });
    if !reuse {
        let mut defaults = KovaConfig::default();
        defaults.panel.shortcuts = cfg.panel.shortcuts;
        defaults.overlay.toggle_hotkey = cfg.overlay.toggle_hotkey;
        cfg = KovaConfig {
            connections: cfg.connections,
            brain: cfg.brain,
            inactive_brain: cfg.inactive_brain,
            project_routing: false,
            ..defaults
        };
        cfg.panel.setup_pending = true;
    }
    if d.portable {
        cfg.make_portable(&d.paths());
    }
    d.source = cfg.brain.connection_id.as_ref().map(|_| "saved");
    s.snapshot.config = cfg;
    suggest_models(s);
    s.custom_persona_input = TextEdit::new(&s.snapshot.config.tts.custom_persona);
}

fn check_source(s: &mut UiState, input: TextEdit) {
    let path = Path::new(input.text.trim());
    let result = load_source(s, path);
    s.draft.input_error = result.err().map(|e| e.to_string());
    s.draft.input = input;
}

fn load_source(s: &mut UiState, path: &Path) -> anyhow::Result<()> {
    if !s.draft.offline || !s.draft.reuse || s.panel.wizard != Some(0) {
        return Ok(());
    }
    let locations = s.draft.locations.clone();
    let models = s.snapshot.config.tts.models_dir.clone();
    choose_source(s, true);
    s.draft.locations = locations;
    if models != s.snapshot.config.tts.models_dir {
        s.snapshot.config.set_models_folder(models);
    }
    let local = s.draft.paths().config_dir;
    if (path == local || path == local.join("config.toml"))
        && s.draft.existing
        && local.join("config.toml").is_file()
    {
        return Ok(());
    }
    s.draft.mode_chosen = false;
    system::import_setup(s, path)
}

fn welcome(s: &UiState, k: &Kit, o: &mut Vec<El>) -> El {
    let d = &s.draft;
    let mode = s.snapshot.config.dictation.mode;
    let (id, desc) = match mode {
        Mode::Assistant => (
            "assistant",
            "Ask questions and give OpenCode tasks by voice.",
        ),
        Mode::Both => (
            "both",
            "Use your assistant and dictate text into other apps.",
        ),
        Mode::Dictation => (
            "dictation",
            "Turn speech into text locally. No OpenCode account needed.",
        ),
    };
    let modes = select(
        s,
        0,
        "How you'll use Kova",
        d.mode_chosen.then_some(id),
        vec![
            SelectOption::new("assistant", "Assistant").detail("Ask questions and delegate tasks"),
            SelectOption::new("dictation", "Dictation only")
                .detail("Turn speech into text locally"),
            SelectOption::new("both", "Both").detail("Assistant and local dictation"),
        ],
        |s, id| {
            s.draft.mode_chosen = true;
            s.snapshot.config.dictation.mode = match id {
                "both" => Mode::Both,
                "dictation" => Mode::Dictation,
                _ => Mode::Assistant,
            };
        },
        k,
        o,
    );
    let startup = select(
        s,
        1,
        "When to run Kova",
        d.background.map(|b| if b { "service" } else { "window" }),
        options(&[
            ("window", "Only while Kova is open"),
            ("service", "Start at login"),
        ]),
        |s, id| s.draft.background = Some(id == "service"),
        k,
        o,
    );
    let mut rows = Vec::new();
    let resolve = KovaPaths::resolve();
    let installed_bin = Locations::installed()
        .bin
        .join(format!("kova{}", std::env::consts::EXE_SUFFIX));
    if !resolve.is_portable()
        && (install::installer_entry(&resolve)
            || std::env::current_exe().ok() != Some(installed_bin))
    {
        rows.push(setting_row(
            "Run Kova",
            if d.portable {
                "Keep this file and its KovaData folder together. No service or login startup."
            } else {
                "Copy Kova to the application folder and add it to your applications menu."
            },
            select(
                s,
                10,
                "Installation type",
                Some(if d.portable { "portable" } else { "installed" }),
                options(&[
                    ("installed", "Install on this computer"),
                    ("portable", "Portable"),
                ]),
                |s, id| {
                    let portable = id == "portable";
                    let paths = if portable {
                        let Some(paths) = KovaPaths::portable_paths() else {
                            s.notice = Some((
                                "Couldn't find the folder beside Kova for portable storage.".into(),
                                true,
                            ));
                            return;
                        };
                        paths
                    } else {
                        KovaPaths::resolve()
                    };
                    if portable
                        && !paths.is_portable()
                        && paths.data_dir.parent().is_some_and(|p| {
                            p.exists() && p.read_dir().map_or(true, |mut r| r.next().is_some())
                        })
                    {
                        s.notice = Some((
                            "KovaData already contains files. Move Kova to an empty folder.".into(),
                            true,
                        ));
                        return;
                    }
                    if let Ok(mut cfg) = KovaConfig::load(&paths) {
                        if portable {
                            cfg.make_portable(&paths);
                        }
                        let d = &mut s.draft;
                        d.original = Some(cfg);
                        d.portable = portable;
                        d.managed_present = false;
                        d.verified = false;
                        d.background = portable.then_some(false);
                        d.existing = paths.config_file().is_file();
                        choose_source(s, s.draft.existing);
                        if let Some(handle) = s.ui_handle.clone() {
                            std::thread::spawn(move || {
                                let installed = kova_opencode::installer::current(
                                    &paths.data_dir.join("runtime/opencode"),
                                ).is_ok();
                                handle.update(move |s, _| {
                                    if s.draft.paths().data_dir == paths.data_dir {
                                        s.draft.managed_present = installed;
                                    }
                                });
                            });
                        }
                    }
                },
                k,
                o,
            ),
            k,
        ));
    }
    if d.portable {
        rows.push(hint(
            &format!(
                "Portable storage: {}",
                d.paths().data_dir.parent().unwrap().display()
            ),
            k,
        ));
    } else if let Some(loc) = &d.locations {
        rows.push(setting_row(
            "Install location",
            &loc.bin.display().to_string(),
            Button::new(if d.folders {
                "Hide folders"
            } else {
                "Change folders"
            })
            .on_press(|s: &mut UiState| s.draft.folders ^= true)
            .build(k),
            k,
        ));
        if d.folders {
            for (i, (label, path)) in [
                ("Application", &loc.bin),
                ("Settings", &loc.settings),
                ("Models", &s.snapshot.config.tts.models_dir),
                ("Local chat", &loc.chat),
            ]
            .into_iter()
            .enumerate()
            {
                rows.push(setting_row(
                    label,
                    &path.display().to_string(),
                    Button::new("Choose folder")
                        .on_press(move |_: &mut UiState, tx: &mut Tx| {
                            tx.open_folder(Default::default(), move |s: &mut UiState, r, _| {
                                dialog(s, r, |s, p| {
                                    anyhow::ensure!(
                                        p.is_absolute() && p.is_dir(),
                                        "Choose an existing folder."
                                    );
                                    if !s.draft.offline
                                        || s.draft.portable
                                        || s.panel.wizard != Some(0)
                                    {
                                        return Ok(());
                                    }
                                    let l = s.draft.locations.as_mut().unwrap();
                                    let current = Locations::installed();
                                    let name = match i {
                                        0 if cfg!(windows) => "kova.exe",
                                        0 => "kova",
                                        1 => "config.toml",
                                        2 => "",
                                        _ => "chat.jsonl",
                                    };
                                    let old = [
                                        &current.bin,
                                        &current.settings,
                                        &current.bin,
                                        &current.chat,
                                    ][i];
                                    anyhow::ensure!(
                                        i == 2 || p == old || !p.join(name).exists(),
                                        "Choose a folder without an existing {name}."
                                    );
                                    match i {
                                        0 => l.bin = p.into(),
                                        1 => l.settings = p.into(),
                                        2 => s.snapshot.config.set_models_folder(p.into()),
                                        _ => l.chat = p.into(),
                                    }
                                    Ok(())
                                })
                            });
                        })
                        .build(k),
                    k,
                ));
            }
        }
    }
    rows.push(setting_row(
        "Settings",
        if d.existing {
            "Kova settings found on this computer."
        } else {
            "Start with defaults or load a Kova folder or ZIP."
        },
        select(
            s,
            9,
            "Settings source",
            Some(if d.reuse { "reuse" } else { "fresh" }),
            options(&[("fresh", "Start fresh"), ("reuse", "Use existing")]),
            |s, id| choose_source(s, id == "reuse"),
            k,
            o,
        ),
        k,
    ));
    if d.reuse {
        rows.push(
            col()
                .w_full()
                .gap(6.)
                .child(
                    row()
                        .w_full()
                        .gap(6.)
                        .child(
                            TextInput::new(&d.input)
                                .placeholder("Settings folder or backup ZIP")
                                .on_edit(|s: &mut UiState| &mut s.draft.input)
                                .on_change(|s: &mut UiState, _| {
                                    let input = std::mem::take(&mut s.draft.input);
                                    check_source(s, input);
                                })
                                .build(k)
                                .grow(1.)
                                .min_w(0.)
                                .key("settings-source"),
                        )
                        .child(system::source_picker(k, check_source)),
                )
                .child(system::source_hint(
                    d.input_error.as_deref(),
                    d.mode_chosen,
                    k,
                )),
        );
    } else if d.existing {
        rows.push(rune_kit::Checkbox::new(d.wipe).label("Also erase local Kova accounts and conversations")
            .description("On Install, remove Kova credentials, chat, memory, dictations, voiceprint, worker turns, diagnostic recordings and wake replays, training data, custom voices, and managed OpenCode state. Assistant workspaces (including personal skills and edits), external projects, settings backups, speech models, updates, the OpenCode runtime and shared OpenCode stay intact. Leave unchecked to save a settings ZIP and keep accounts.")
            .on_toggle(|s:&mut UiState|{
                s.draft.wipe^=true;
                let cfg=&mut s.snapshot.config;
                let original=s.draft.original.as_ref().unwrap();
                if s.draft.wipe {cfg.connections.clear();cfg.brain=Default::default();cfg.inactive_brain=None;}
                else {cfg.connections=original.connections.clone();cfg.brain=original.brain.clone();cfg.inactive_brain=original.inactive_brain.clone();}
                s.draft.source=cfg.brain.connection_id.as_ref().map(|_|"saved");
                s.draft.accepted=false;
            }).build(k));
    }
    if !d.reuse {
        rows.push(setting_row(
            "How will you use Kova?",
            if d.mode_chosen {
                desc
            } else {
                "Choose an assistant, local dictation or both."
            },
            modes,
            k,
        ));
    }
    if !d.portable {
        rows.push(setting_row(
            "When should Kova run?",
            match d.background {
                Some(true) => "Start at login and keep running when the window closes.",
                Some(false) => "Closing the window stops Kova and releases the microphone.",
                None => "Choose whether Kova should stay available after you close it.",
            },
            startup,
            k,
        ));
    }
    let backups = d.paths().state_dir.join("backups");
    if backups.is_dir() {
        rows.push(
            Button::new("Show settings backups")
                .on_press(move |_: &mut UiState| {
                    let path = backups.clone();
                    std::thread::spawn(move || setup::show_directory(&path));
                })
                .build(k),
        );
    }
    section_card("", rows, k)
}

fn local_startable(local: &local_opencode::Local) -> bool {
    local.cli.is_some() && local.running.is_none() && !local.incompatible
}

fn connect(s: &UiState, k: &Kit, o: &mut Vec<El>) -> El {
    let d = &s.draft;
    let detected = d.local.running.is_some() && d.local.cli.is_some() && !d.local.incompatible;
    let mut choices = vec![(
        "local",
        if detected {
            "This computer (recommended)"
        } else {
            "Connect automatically here"
        },
    )];
    if local_startable(&d.local) || d.source == Some("local-start") {
        choices.push(("local-start", "Start OpenCode here and connect"));
    }
    choices.extend([
        ("managed", "Managed by Kova"),
        ("link", "Connect with a pairing link"),
    ]);
    if s.snapshot.config.brain.connection_id.is_some() {
        choices.push(("saved", "Keep my assistant"));
    }
    let picker = select(
        s,
        2,
        "OpenCode connection",
        d.source,
        options(&choices),
        |s, id| {
            s.draft.source = Some(match id {
                "managed" => "managed",
                "local" => "local",
                "local-start" => "local-start",
                "link" => "link",
                _ => "saved",
            });
            s.draft.verified = false;
            s.draft.checking = false;
            s.draft.check_id += 1;
            s.draft.detail.clear();
            if id != "link" {
                scan(s);
            }
        },
        k,
        o,
    );
    let desc = match d.source {
        Some("managed") => "Kova installs a private copy of OpenCode and starts it for you.",
        Some("saved") => "Keep the current connection, model and conversation.",
        Some("local") if d.local.running.is_some() => {
            "OpenCode is running here. Kova will pair with it when you install."
        }
        Some("local") if local_startable(&d.local) => {
            "OpenCode is installed here. Choose Start OpenCode here and connect to start its local service on Install."
        }
        Some("local") => "Open OpenCode on this computer, then scan again.",
        Some("local-start") if d.local.running.is_some() => {
            "OpenCode is running here. Kova will pair with it when you install."
        }
        Some("local-start") => {
            "OpenCode is installed here. Kova will start its local service and pair with it when you install."
        }
        Some("link") => "Use a one-time link from a trusted OpenCode server.",
        _ => "Choose a private copy or connect to OpenCode you already use.",
    };
    let mut group = col()
        .w_full()
        .gap(12.)
        .child(setting_row("OpenCode", desc, picker, k));
    if let Some(base) = &d.local.running {
        group = group.child(hint(&format!("Detected on this computer: {base}"), k));
    }
    if matches!(d.source, Some("local" | "local-start"))
        && let Some(cli) = &d.local.cli
    {
        group = group.child(hint(&format!("OpenCode program: {}", cli.display()), k));
    }
    if d.source == Some("link") {
        group = group.child(
            TextInput::new(&d.link)
                .placeholder("Paste your OpenCode pairing link")
                .on_edit(|s: &mut UiState| {
                    s.draft.check_id += 1;
                    s.draft.verified = false;
                    s.draft.checking = false;
                    s.draft.detail.clear();
                    &mut s.draft.link
                })
                .build(k)
                .w_full(),
        );
    }
    let message = if d.detail.is_empty()
        || d.source == Some("local") && local_startable(&d.local)
        || matches!(d.source, Some("local" | "local-start")) && d.local.cli.is_none()
    {
        d.connection_error()
    } else {
        &d.detail
    };
    group = group.child(
        row()
            .center_y()
            .w_full()
            .gap(12.)
            .child(
                col()
                    .grow(1.)
                    .min_h(38.)
                    .child(text(message).font(k.ty.ui).color(k.c.text_base).wrap()),
            )
            .child(
                Button::new(if d.source == Some("link") {
                    "Check link"
                } else {
                    "Check again"
                })
                .disabled(d.checking)
                .on_press(scan)
                .build(k)
                .on_pressing_change(|s: &mut UiState, down, _| {
                    s.draft
                        .event(if down { "check down" } else { "check release" })
                }),
            ),
    );
    group = group.child(panel::toggle(
        "Allow project tasks",
        "Let the Brain find projects and send work to OpenCode sessions. Leave off for a standalone assistant.",
        s.snapshot.config.project_routing,
        |cfg,on|cfg.project_routing=on,
        k,
    ));
    section_card("", vec![group], k)
}

fn bar(fraction: f32, k: &Kit) -> El {
    row().w(146.).h(7.).radius(4.).fill(k.c.border_muted).child(
        el().w(146. * fraction.clamp(0., 1.))
            .h(7.)
            .radius(4.)
            .fill(k.c.icon_accent),
    )
}

fn audio(s: &UiState, k: &Kit, o: &mut Vec<El>) -> El {
    let cfg = &s.snapshot.config;
    let d = &s.draft;
    let testing = d.test.is_some();
    let meter = row().center_y().gap(12.).child(level_meter(d.level, k)).child(
        Button::new(if testing {
            "Stop test"
        } else {
            "Test microphone"
        })
        .help("Show live volume without recording or saving audio")
        .on_press(test_mic)
        .build(k)
        .on_pressing_change(|s: &mut UiState, down, _| {
            s.draft.event(if down {
                "microphone down"
            } else {
                "microphone release"
            })
        }),
    );
    let mut rows = vec![setting_row(
        "Input device",
        "Choose the microphone Kova listens to.",
        microphone_select(s, k, o),
        k,
    )];
    #[cfg(any(
        all(target_os = "linux", feature = "native-voice"),
        all(windows, feature = "windows-voice")
    ))]
    {
        rows.push(setting_row(
            "Input model",
            &format!("Recommended for this computer: {}.", recommendations::Advice::for_state(s).input().label()),
            input_model_picker(s, cfg.voice.stt_model.effective(), true)
                .on_choose(|s: &mut UiState, id, _| {
                    if let Some(model) = SttModel::ALL.into_iter().find(|m| m.id() == id && m.available()) {
                        s.snapshot.config.voice.stt_model = model;
                        s.draft.models_chosen = true;
                        s.draft.accepted = false;
                    }
                })
                .build(k, o),
            k,
        ));
    }
    rows.extend([
        setting_row(
            "Input level",
            if !d.audio_error.is_empty() {
                d.audio_error.into()
            } else if testing {
                "Listening locally. Aim for green when you speak. Red means very loud.".to_owned()
            } else {
                "Speak during the test to check your volume.".to_owned()
            }
            .as_str(),
            col().gap(6.).child(level_controls(s, true, k)).child(meter),
            k,
        ),
    ]);
    if cfg.dictation.mode != Mode::Dictation {
        let mut speakers = options(&[(NONE_ID, "System default")]);
        speakers.extend(
            s.snapshot
                .audio_outputs
                .iter()
                .map(|dev| SelectOption::new(dev, dev)),
        );
        rows.push(setting_row(
            "Speaker",
            "Play previews and replies here.",
            select(
                s,
                3,
                "Speaker",
                Some(cfg.voice.output_device.as_deref().unwrap_or(NONE_ID)),
                speakers,
                |s, id| s.snapshot.config.voice.output_device = (id != NONE_ID).then(|| id.into()),
                k,
                o,
            ),
            k,
        ));
        rows.push(setting_row("Assistant volume", "Applies to voice previews and replies.", level_controls(s, false, k), k));
        let follow = cfg.ambient.mode == ListeningMode::WakeWordFollowUp;
        let ambient = cfg.ambient.mode.is_ambient();
        let mut modes = options(&[("wake", "Wake phrase"), ("follow", "Allow follow-ups")]);
        if ambient {
            modes.push(SelectOption::new("ambient", cfg.ambient.mode.label()));
        }
        rows.push(setting_row(
            "Listening mode",
            if ambient {
                "Keep your existing ambient listening settings."
            } else if follow {
                "After a reply, speak again without repeating the wake phrase."
            } else {
                "Say the wake phrase before each request."
            },
            select(
                s,
                4,
                "Listening mode",
                Some(if ambient {
                    "ambient"
                } else if follow {
                    "follow"
                } else {
                    "wake"
                }),
                modes,
                |s, id| {
                    if id != "ambient" {
                        s.snapshot.config.ambient.mode = if id == "wake" {
                            ListeningMode::WakeWord
                        } else {
                            ListeningMode::WakeWordFollowUp
                        };
                    }
                },
                k,
                o,
            ),
            k,
        ));
        let advice = recommendations::Advice::for_state(s);
        let mut engines = vec![SelectOption::new("silent", "Text replies only")];
        for engine in [TtsBackendKind::Kokoro, TtsBackendKind::Orpheus] {
            let mut tts = cfg.tts.clone();
            tts.backend = engine;
            let size = kova_core::missing_model_ids_for_tts(&tts, &tts.models_dir)
                .into_iter()
                .filter_map(kova_core::find_model_spec)
                .map(|m| m.expected_bytes)
                .sum();
            let amount = if size == 0 {
                "Installed".into()
            } else {
                human_bytes(size)
            };
            let badge = if advice.output() == engine { " · Recommended" } else { "" };
            engines.push(
                SelectOption::new(
                    engine.as_str(),
                    format!("{}{badge} · {amount}", engine.short_label()),
                )
                .detail(advice.label(engine)),
            );
        }
        let spoken = cfg.output_mode.speaks_aloud();
        rows.push(setting_row(
            "Output voice model",
            if spoken {
                advice.label(cfg.tts.backend)
            } else {
                "Read replies in chat without downloading a voice."
            },
            select(
                s,
                5,
                "Output voice model",
                Some(if spoken {
                    cfg.tts.backend.as_str()
                } else {
                    "silent"
                }),
                engines,
                |s, id| {
                    s.draft.models_chosen = true;
                    let c = &mut s.snapshot.config;
                    c.output_mode = if id == "silent" {
                        OutputMode::ChatOnly
                    } else {
                        OutputMode::Both
                    };
                    if let Some(engine) = TtsBackendKind::parse(id) {
                        c.tts.backend = engine;
                    }
                },
                k,
                o,
            ),
            k,
        ));
        if spoken {
            let voices = if cfg.tts.backend == TtsBackendKind::Kokoro {
                KOKORO_VOICES
                    .iter()
                    .map(|&(_, id, name)| SelectOption::new(id, name))
                    .collect()
            } else {
                ORPHEUS_VOICES
                    .iter()
                    .map(|&id| {
                        SelectOption::new(id, format!("{}{}", &id[..1].to_uppercase(), &id[1..]))
                    })
                    .collect()
            };
            let picker = select(
                s,
                6,
                "Voice",
                Some(voice(cfg)),
                voices,
                |s, id| {
                    let t = &mut s.snapshot.config.tts;
                    if t.backend == TtsBackendKind::Kokoro {
                        t.kokoro_voice = id.into();
                    } else {
                        t.voice = id.into();
                    }
                },
                k,
                o,
            );
            rows.push(setting_row(
                "Voice",
                "Hear a recorded greeting.",
                row().gap(8.).center_y().child(picker).child(
                    Button::new(if d.playing {
                        "Playing…"
                    } else {
                        "Play sample"
                    })
                    .disabled(d.playing)
                    .on_press(play)
                    .build(k)
                    .on_pressing_change(|s: &mut UiState, down, _| {
                        s.draft.event(if down {
                            "preview down"
                        } else {
                            "preview release"
                        })
                    }),
                ),
                k,
            ));
        }
        let personas = VoicePersona::choices(cfg.tts.persona)
            .into_iter()
            .map(|p| SelectOption::new(p.as_str(), p.label()))
            .collect();
        rows.push(setting_row(
            "Personality",
            if cfg.tts.persona == VoicePersona::MonkeySpeak {
                "Unhinged pep talks for a tiny monkey."
            } else {
                "Choose the tone of your assistant's replies."
            },
            select(
                s,
                7,
                "Personality",
                Some(cfg.tts.persona.as_str()),
                personas,
                |s, id| {
                    if let Some(p) = VoicePersona::parse(id) {
                        s.snapshot.config.tts.persona = p;
                    }
                },
                k,
                o,
            ),
            k,
        ));
        if cfg.tts.persona == VoicePersona::Custom {
            rows.push(setting_row(
                "Custom personality",
                "Describe how Kova should act and speak.",
                TextInput::new(&s.custom_persona_input)
                    .placeholder("Describe Kova's persona…")
                    .on_edit(|s: &mut UiState| &mut s.custom_persona_input)
                    .on_change(|s: &mut UiState, _| {
                        s.snapshot.config.tts.custom_persona =
                            s.custom_persona_input.text.trim().to_string();
                    })
                    .build(k)
                    .w(278.),
                k,
            ));
        }
    }
    if cfg.dictation.mode != Mode::Assistant {
        let (id, desc) = match cfg.dictation.destination {
            Destination::Clipboard => ("copy", "Copy finished text so you can paste it yourself."),
            Destination::Paste => ("paste", "Paste into the focused app after dictation stops."),
            Destination::Scratchpad => ("pad", "Keep the text inside Kova for review."),
        };
        rows.push(setting_row(
            "Dictated text",
            desc,
            select(
                s,
                8,
                "Dictation destination",
                Some(id),
                options(&[
                    ("copy", "Clipboard"),
                    ("paste", "Paste into active app"),
                    ("pad", "Scratchpad"),
                ]),
                |s, id| {
                    s.snapshot.config.dictation.destination = match id {
                        "paste" => Destination::Paste,
                        "pad" => Destination::Scratchpad,
                        _ => Destination::Clipboard,
                    }
                },
                k,
                o,
            ),
            k,
        ));
        if cfg.voice.wake_engine == WakeWordEngine::SherpaKws {
            rows.push(
                panel::toggle("Start and stop dictation by voice","Use spoken phrases such as “start typing” and “stop typing”. Change phrases in Dictation.",cfg.dictation.start_by_voice,|cfg,on|cfg.dictation.start_by_voice=on,k),
            );
        }
    }
    section_card("", rows, k)
}

// Keep in sync with the pinned managed OpenCode release in kova-opencode.
const OPENCODE_INSTALLED_BYTES: u64 = if cfg!(windows) {
    270_463_880
} else {
    268_363_952
};

fn app_bytes() -> u64 {
    let Ok(exe) = std::env::current_exe() else {
        return 0;
    };
    let total = exe.metadata().map_or(0, |m| m.len());
    #[cfg(windows)]
    let mut total = total;
    #[cfg(windows)]
    if let Some(dir) = exe.parent() {
        for name in crate::updates::portable::REQUIRED
            .into_iter()
            .chain(crate::updates::portable::DATA)
        {
            let path = dir.join(name);
            if path != exe {
                total = total.saturating_add(path.metadata().map_or(0, |m| m.len()));
            }
        }
    }
    total
}

fn review(s: &UiState, k: &Kit) -> El {
    let d = &s.draft;
    let c = &s.snapshot.config;
    let input_model = c.voice.stt_model.effective();
    let assistant = c.dictation.mode != Mode::Dictation;
    let mut total = 0;
    let mut footprint = app_bytes();
    #[cfg(windows)]
    if d.portable {
        // The portable launcher stays alongside the unpacked application.
        if let Some(source) = std::env::var_os("KOVA_SETUP_SOURCE") {
            footprint = footprint.saturating_add(std::fs::metadata(source).map_or(0, |m| m.len()));
        }
    }
    let progress = d.downloads.snapshot();
    let mut list = col().w_full().gap(10.);
    let mut item = |name: &str, status: String, fraction: f32| {
        list = std::mem::replace(&mut list, col()).child(
            row()
                .w_full()
                .gap(12.)
                .center_y()
                .child(text(name).font(k.ty.ui).color(k.c.text_base).grow(1.))
                .child(text(status).font(k.ty.caption()).color(k.c.text_muted))
                .child(bar(fraction, k)),
        );
    };
    for spec in install::models(c) {
        let name = match spec.id {
            "silero_vad" => "Speech detection".to_owned(),
            "kws" | "openwakeword" => "Wake phrase".to_owned(),
            "snac" => "Voice decoder".to_owned(),
            "orpheus" => "Orpheus · Built with Llama".to_owned(),
            "kokoro" => "Kokoro".to_owned(),
            id if id == input_model.id() => format!("Speech recognition · {}", input_model.label()),
            _ => spec.label.to_owned(),
        };
        let installed_bytes = spec.installed_bytes(&c.tts.models_dir);
        let installed = installed_bytes.is_some();
        footprint = footprint.saturating_add(installed_bytes.unwrap_or(spec.extracted_bytes));
        if !installed {
            total += spec.expected_bytes;
        }
        if let Some(p) = progress.iter().find(|p| p.model_id == spec.id) {
            let f = (p.downloaded_bytes as f32 / p.total_bytes.max(1) as f32).min(1.);
            let status = match p.state {
                DownloadState::Completed => "✓ Installed".into(),
                DownloadState::Extracting => "Unpacking".into(),
                DownloadState::Downloading => format!("{:.0}%", 100. * f),
                DownloadState::Cancelled => "Stopped".into(),
                _ => "Failed".into(),
            };
            item(&name, status, f);
        } else if installed {
            item(&name, "✓ Found".into(), 1.);
        } else {
            item(&name, human_bytes(spec.expected_bytes), 0.);
        }
    }
    let managed = assistant
        && (d.source == Some("managed")
            || (d.source == Some("saved") && c.brain.connection_id.as_deref() == Some("@managed")));
    if managed {
        footprint = footprint.saturating_add(OPENCODE_INSTALLED_BYTES);
        let bytes = kova_opencode::installer::DOWNLOAD_BYTES;
        if !d.managed_present {
            total += bytes;
        }
        let fraction = d.managed_progress.load(Ordering::Relaxed) as f32 / bytes as f32;
        item(
            "Managed OpenCode",
            if d.managed_present {
                "✓ Found".into()
            } else if fraction > 0. {
                format!("{:.0}%", 100. * fraction)
            } else {
                human_bytes(bytes)
            },
            if d.managed_present { 1. } else { fraction },
        );
    }
    let mut rows = vec![list];
    rows.push(hint(
        &format!(
            "Internet is required during installation. Estimated space after install: {}.",
            human_bytes(footprint)
        ),
        k,
    ));
    let startup = if d.portable {
        "Portable · Window only"
    } else if d.background == Some(true) {
        "Start at login"
    } else {
        "Only while open"
    };
    let summary = format!("{startup} · About {} to download", human_bytes(total));
    if d.wipe {
        rows.push(hint("Install permanently erases local Kova personal data and managed OpenCode state. Assistant workspaces, personal skills, external projects, backups, speech models, updates, the OpenCode runtime and shared OpenCode are kept. No automatic backup will be made.",k));
    }
    if let Some(chat) = &d.history {
        rows.push(hint(
            &format!(
                "Replace local chat with {} messages from the backup.",
                chat.len()
            ),
            k,
        ));
    }
    if d.busy || d.failed {
        rows.push(hint(
            &format!(
                "{}{} {}",
                if d.failed { "Couldn't finish. " } else { "" },
                d.status,
                if d.failed { &d.failure } else { "" }
            ),
            k,
        ));
        if d.busy && d.status.starts_with("Downloading") {
            rows.push(
                Button::new("Stop downloads")
                    .on_press(|s: &mut UiState| {
                        s.draft.cancelled.store(true, Ordering::Release);
                        for spec in install::models(&s.snapshot.config) {
                            if s.draft.downloads.is_downloading(spec.id) {
                                s.draft.downloads.cancel(spec.id);
                            }
                        }
                        s.draft.event("stop downloads");
                    })
                    .build(k)
                    .key("setup-stop-downloads"),
            );
        }
        if d.failed {
            if d.recording && crate::updates::NEW_INSTALL_CHANNEL == crate::updates::Channel::Dev {
                rows.push(
                    Button::new("Show setup log in folder")
                        .on_press(|_: &mut UiState| {
                            std::thread::spawn(|| {
                                setup::show_directory(&KovaPaths::resolve().state_dir)
                            });
                        })
                        .build(k),
                );
            }
            let (label, page) = if assistant && d.status.contains("OpenCode") {
                ("Change connection", 1)
            } else if d.status.contains("settings") || d.status.contains("Starting") {
                ("Review settings", 0)
            } else {
                ("Review audio", 3)
            };
            rows.push(
                Button::new(label)
                    .on_press(move |s: &mut UiState, tx: &mut Tx| {
                        s.draft.event(label);
                        s.draft.failed = false;
                        s.draft.accepted = false;
                        s.panel.wizard = Some(page);
                        if page == 1 {
                            scan(s);
                        }
                        tx.scroll_to_instant("setup", 0., 0.);
                    })
                    .build(k),
            );
        }
    } else {
        let mut links = row()
            .gap(6.)
            .child(
                Button::new("Kova license")
                    .on_press(|_: &mut UiState| {
                        open_external_url("https://github.com/James-Wolfley/kova/blob/main/LICENSE")
                    })
                    .build(k),
            )
            .child(
                Button::new("Model licenses")
                    .on_press(|_: &mut UiState| open_external_url(MODEL_LICENSES))
                    .build(k),
            );
        if managed {
            links = links.child(
                Button::new("OpenCode license")
                    .on_press(|_: &mut UiState| {
                        open_external_url(
                            "https://github.com/anomalyco/opencode/blob/v2.6.0/LICENSE",
                        )
                    })
                    .build(k),
            );
        }
        rows.push(setting_row(
            if d.portable {
                "Portable Kova"
            } else {
                "Kova and application shortcut"
            },
            &summary,
            links,
            k,
        ));
        let mut readable = k.clone();
        readable.c.std_text = k.c.text_base;
        rows.push(
            rune_kit::Checkbox::new(d.accepted)
                .label("I accept the licenses for the selected components")
                .on_toggle(|s: &mut UiState| {
                    s.draft.accepted = !s.draft.accepted;
                    s.draft.event("license toggle");
                })
                .build(&readable)
                .on_pressing_change(|s: &mut UiState, down, _| {
                    s.draft.event(if down {
                        "license down"
                    } else {
                        "license release"
                    })
                })
                .key("accept-licenses"),
        );
    }
    section_card("", rows, k)
}

fn available_models(s: &UiState) -> &[InventoryModel] {
    let snap = &s.snapshot;
    s.providers
        .models
        .as_deref()
        .or_else(|| {
            snap.inventories
                .iter()
                .find(|i| {
                    i.connected
                        && Some(&i.connection_id) == snap.config.brain.connection_id.as_ref()
                })
                .map(|i| i.models.as_slice())
        })
        .unwrap_or(&[])
}

fn model_error(s: &UiState) -> Option<&'static str> {
    let models = available_models(s);
    if models.is_empty() {
        Some("No models available yet. Browse providers to sign in or refresh your accounts.")
    } else if s
        .snapshot
        .config
        .brain
        .model
        .as_ref()
        .is_some_and(|m| !models.iter().any(|i| i.key() == m.key()))
    {
        Some("Your saved model is unavailable. Check your account or choose another model.")
    } else {
        None
    }
}

fn account(s: &UiState, k: &Kit, o: &mut Vec<El>) -> El {
    let snap = &s.snapshot;
    let models = available_models(s);
    let picker = model_combobox(
        s,
        "brain-model",
        "Assistant model",
        snap.config.brain.model.as_ref(),
        models,
        &s.brain_model_dd,
        |s| &mut s.brain_model_dd,
        |s, id, _| {
            s.send(ControlRequest::SetBrainModel {
                model: parse_model_choice(id, None),
            })
        },
        k,
        o,
    );
    col()
        .gap(14.)
        .w_full()
        .child(providers::card(s, k, o))
        .child(section_card(
            "",
            vec![setting_row(
                "Assistant model",
                model_error(s)
                    .unwrap_or("Use the server default or pick a model from your account."),
                picker,
                k,
            )],
            k,
        ))
}

fn first_steps(cfg: &KovaConfig) -> Vec<String> {
    let mut steps = Vec::new();
    if cfg.dictation.mode != Mode::Dictation {
        let phrase = cfg.voice.wake_phrases.split(',').map(str::trim).find(|s| !s.is_empty());
        let example = match (cfg.ambient.mode, cfg.voice.wake_engine, phrase) {
            (ListeningMode::AmbientLive, _, _) => "Always-on mode checks speech for requests. Address Kova directly, or switch to Wake word in Listening.".into(),
            (_, WakeWordEngine::SherpaKws, Some(p)) => format!("Try saying \"{p}, what can you help me with?\" Pause when you're finished."),
            _ => "Say your wake phrase, ask a question, then pause.".into(),
        };
        steps.push(example);
        if cfg.ambient.mode == ListeningMode::WakeWordFollowUp {
            steps.push(format!("After Kova replies, you have {} seconds to ask another question without the wake word.", cfg.effective_respond_window_secs()));
        }
        steps.push("If Kova misses you, click Listen now in General. Dismiss hides the overlay. Cancel stops the response.".into());
    }
    if cfg.dictation.mode != Mode::Assistant {
        let destination = match cfg.dictation.destination {
            Destination::Clipboard => "Press Ctrl+V to paste the result.",
            Destination::Paste => "Keep your cursor where you want the words pasted.",
            Destination::Scratchpad => "Find the result in your scratchpad.",
        };
        steps.push(format!("For dictation, start and stop recording in Dictation. {destination}"));
    }
    steps
}

#[test]
fn guide_uses_the_selected_wake_phrase_and_mode() {
    let mut cfg = KovaConfig::default();
    cfg.voice.wake_engine = WakeWordEngine::SherpaKws;
    cfg.voice.wake_phrases = "Hello Nova, Hi Nova".into();
    cfg.ambient.mode = ListeningMode::WakeWordFollowUp;
    let guide = first_steps(&cfg).join(" ");
    assert!(guide.contains("Hello Nova, what") && guide.contains("without the wake word"));
    cfg.dictation.mode = Mode::Dictation;
    assert!(!first_steps(&cfg).join(" ").contains("Listen now"));
}

pub(super) fn wizard(s: &UiState, step: usize, k: &Kit, o: &mut Vec<El>, height: f32) -> El {
    let d = &s.draft;
    let cfg = &s.snapshot.config;
    let assistant = cfg.dictation.mode != Mode::Dictation;
    let route: &[usize] = if d.reuse
        && step != 3
        && (!assistant
            || !cfg.output_mode.speaks_aloud()
            || matches!(
                cfg.tts.backend,
                TtsBackendKind::Kokoro | TtsBackendKind::Orpheus
            )) {
        if !assistant {
            &[0, 5, 6]
        } else if d.source == Some("saved") && step != 1 {
            &[0, 5, 2, 6]
        } else {
            &[0, 1, 5, 2, 6]
        }
    } else if assistant {
        &[0, 1, 3, 5, 2, 6]
    } else {
        &[0, 3, 5, 6]
    };
    let index = route.iter().position(|&i| i == step).unwrap_or(0);
    let (title, subtitle, body, allowed) = match step {
        1 => (
            "Connect your assistant",
            "OpenCode runs Kova's Brain, manages its conversation and connects it to the AI model you'll choose after installation.",
            connect(s, k, o),
            d.connection_error().is_empty(),
        ),
        3 => (
            "Listening and voice",
            "Try your audio here. Nothing from the microphone test is saved.",
            audio(s, k, o),
            !d.playing
                && (!assistant
                    || !cfg.output_mode.speaks_aloud()
                    || (matches!(
                        cfg.tts.backend,
                        TtsBackendKind::Orpheus | TtsBackendKind::Kokoro
                    ) && greetings::CLIPS.iter().any(|(id, _)| *id == voice(cfg)))),
        ),
        5 => (
            "Review and install",
            "Kova will install the selected components and check them automatically.",
            review(s, k),
            d.accepted
                && !d.busy
                && !(d.failed && d.source == Some("link") && d.status == "Connecting OpenCode."),
        ),
        2 => (
            "Choose your assistant model",
            "OpenCode is connected. Sign in here if your model needs an account.",
            account(s, k, o),
            s.connected_to_daemon && model_error(s).is_none() && !s.providers.busy(),
        ),
        6 => {
            let phrase = if assistant && !s.snapshot.muted
                && s.snapshot.listening
                && cfg.voice.wake_engine == WakeWordEngine::SherpaKws
                && cfg.voice.wake_phrases.split([',', ';', '\n'])
                    .any(|phrase| phrase.trim().eq_ignore_ascii_case("hey kova"))
            {
                "Say “Hey Kova, I'm done!” or use the button below."
            } else if assistant {
                "Open Kova whenever you're ready. Your microphone settings are unchanged."
            } else {
                "Open Dictation, start recording and speak. Your words stay on this computer."
            };
            (
                "You're ready!",
                "Installation complete.",
                col().gap(12.).w_full()
                    .child(text(phrase).font(k.ty.body_medium).color(k.c.text_base).wrap())
                    .child(section_card("After setup", first_steps(cfg).iter().map(|s| hint(s,k)).collect(), k)),
                s.connected_to_daemon,
            )
        }
        _ => (
            "Welcome to Kova",
            "Make your choices first. Nothing is installed or saved until you click Install.",
            welcome(s, k, o),
            d.mode_chosen && d.background.is_some(),
        ),
    };
    let mut progress = row().w_full().gap(6.);
    for i in 0..route.len() {
        progress = progress.child(el().grow(1.).h(4.).radius(2.).fill(if i <= index {
            k.c.icon_accent
        } else {
            k.c.border_muted
        }));
    }
    let mut heading = k.ty.body_medium;
    heading.size *= 1.65;
    heading.line_height = heading.size * 1.25;
    let label = match step {
        5 if d.busy => "Installing…",
        5 if d.failed => "Retry",
        5 => "Install",
        6 => "Continue to Kova",
        _ => "Next",
    };
    let mut actions = row().w_full().center_y();
    if index > 0 && !d.busy && !matches!(step, 2 | 6) {
        let previous = route[index - 1];
        actions = actions.child(
            Button::new("Back")
                .control_size(rune_kit::ControlSize::Large)
                .on_press(move |s: &mut UiState, tx: &mut Tx| {
                    s.draft.event("Back");
                    s.draft.stop_test();
                    s.draft.accepted = false;
                    s.draft.failed = false;
                    s.panel.wizard = Some(previous);
                    if previous == 1 {
                        scan(s);
                    }
                    tx.scroll_to_instant("setup", 0., 0.);
                })
                .build(k)
                .on_pressing_change(|s: &mut UiState, down, _| {
                    s.draft
                        .event(if down { "Back down" } else { "Back release" })
                })
                .key("setup-Back"),
        );
    }
    let next = route.get(index + 1).copied();
    actions = actions.child(el().grow(1.)).child(
        Button::new(label)
            .variant(ButtonVariant::Contrast)
            .control_size(rune_kit::ControlSize::ExtraLarge)
            .disabled(!allowed)
            .on_press(move |s: &mut UiState, tx: &mut Tx| {
                s.draft.event(label);
                s.draft.stop_test();
                s.notice = None;
                match step {
                    5 => run(s),
                    6 => s.send(ControlRequest::FinishSetup),
                    _ => {
                        s.panel.wizard = next;
                        if next == Some(5) {
                            s.draft.models_chosen = true;
                        }
                        if next == Some(1) {
                            scan(s);
                        }
                        if next == Some(6) {
                            s.send(ControlRequest::ArmSetupCompletion);
                        }
                    }
                }
                tx.scroll_to_instant("setup", 0., 0.);
            })
            .build(k)
            .on_pressing_change(move |s: &mut UiState, down, _| {
                s.draft.event(&format!(
                    "{label} {}",
                    if down { "down" } else { "release" }
                ))
            })
            .w(184.)
            .key(format!("setup-{label}")),
    );
    let content = col()
        .w_full()
        .max_w(710.)
        .gap(18.)
        .child(progress)
        .child(
            col()
                .gap(7.)
                .child(
                    text(format!("KOVA    /    {} of {}", index + 1, route.len()))
                        .font(k.ty.caption())
                        .color(k.c.icon_accent),
                )
                .child(text(title).font(heading).color(k.c.text_base))
                .child(text(subtitle).font(k.ty.ui).color(k.c.text_muted).wrap()),
        )
        .child(
            col()
                .key("setup")
                .w_full()
                .min_h(0.)
                .max_h(height - 265.)
                .scroll(ScrollSpec::default())
                .child(body),
        )
        .child(actions);
    col()
        .w_full()
        .grow(1.)
        .min_h(0.)
        .justify_center()
        .on_any_press(move |s: &mut UiState, _, p, _| {
            s.draft
                .event(&format!("page {step} pointer down {:.0} {:.0}", p.x, p.y))
        })
        .child(row().w_full().justify_center().child(content))
}

#[cfg(test)]
mod shots {
    use super::*;

    fn screenshot_state(portable: bool, step: usize) -> UiState {
        let mut s = crate::ui::preview_state(NavPage::General);
        s.panel.wizard = Some(step);
        s.snapshot.config.panel.setup_pending = true;
        s.draft.offline = true;
        s.draft.portable = portable;
        s.draft.background = Some(false);
        s.draft.mode_chosen = true;
        s.draft.locations = Some(Locations::installed());
        s.draft.existing = false;
        s.draft.reuse = false;
        s.draft.original = Some(s.snapshot.config.clone());
        s.snapshot.config.dictation.mode = Mode::Assistant;
        s
    }

    fn rendered_text(rt: &rune::Runtime<UiState>) -> String {
        rt.elements()
            .iter()
            .filter_map(|element| element.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn save_png(rt: &mut rune::Runtime<UiState>, name: &str) {
        rt.frame(0.);
        rt.frame(0.1);
        use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
        let Gpu { device, queue, .. } = Gpu::headless();
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let (width, height) = (1100, 1400);
        let target = Offscreen::new(&device, width, height);
        renderer.render_runtime_to_offscreen(&device, &queue, &target, rt);
        let rgba = target.read(&device);
        let dir = std::env::var_os("KOVA_SETUP_SHOTS_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("kova-setup-shots"));
        std::fs::create_dir_all(&dir).unwrap();
        rune::render::write_png(&dir.join(format!("{name}.png")), width, height, &rgba)
            .expect("write setup screenshot");
    }

    #[test]
    fn setup_review_states_internet_and_install_size() {
        let mut state = screenshot_state(false, 5);
        state.draft.source = Some("managed");
        let mut rt = rune::Runtime::new(state, view, (1100., 1400.), rune::Env::new(true, 1.));
        rt.frame(0.);
        let text = rendered_text(&rt);
        assert!(text.contains("Internet is required during installation."), "{text}");
        assert!(text.contains("Estimated space after install:"), "{text}");
        assert!(text.contains("Managed OpenCode"), "{text}");
    }

    #[test]
    fn setup_review_names_the_active_recognition_fallback() {
        let Some(unavailable) = SttModel::ALL
            .into_iter()
            .find(|model| !model.available())
        else {
            return;
        };
        let mut state = screenshot_state(false, 5);
        state.snapshot.config.voice.stt_model = unavailable;
        state.draft.source = Some("managed");
        let mut rt = rune::Runtime::new(state, view, (1100., 1400.), rune::Env::new(true, 1.));
        rt.frame(0.);
        let text = rendered_text(&rt);
        let active = unavailable.effective();
        assert!(
            text.contains(&format!("Speech recognition · {}", active.label())),
            "{text}"
        );
        assert!(
            !text.contains(&format!("Speech recognition · {}", unavailable.label())),
            "{text}"
        );
        assert_eq!(rt.state.snapshot.config.voice.stt_model, unavailable);
    }

    #[test]
    fn setup_welcome_shares_installation_and_folder_choices() {
        let mut state = screenshot_state(false, 0);
        state.draft.folders = true;
        let mut rt = rune::Runtime::new(state, view, (1100., 1400.), rune::Env::new(true, 1.));
        rt.frame(0.);
        let text = rendered_text(&rt);
        for expected in [
            "Run Kova",
            "Install on this computer",
            "Hide folders",
            "Application",
            "Settings",
            "Models",
            "Local chat",
        ] {
            assert!(text.contains(expected), "missing {expected}: {text}");
        }
        assert!(!text.contains("DLL"), "{text}");
    }

    #[test]
    fn setup_shots() {
        if std::env::var_os("KOVA_SETUP_SHOTS").is_none() {
            return;
        }
        let mut rt = rune::Runtime::new(
            screenshot_state(false, 0),
            view,
            (1100., 1400.),
            rune::Env::new(true, 1.),
        );
        save_png(&mut rt, "installed");

        let mut rt = rune::Runtime::new(
            screenshot_state(true, 0),
            view,
            (1100., 1400.),
            rune::Env::new(true, 1.),
        );
        save_png(&mut rt, "portable");

        let mut state = screenshot_state(false, 0);
        state.draft.folders = true;
        let mut rt = rune::Runtime::new(state, view, (1100., 1400.), rune::Env::new(true, 1.));
        save_png(&mut rt, "folders");

        let mut state = screenshot_state(false, 5);
        state.draft.source = Some("managed");
        let mut rt = rune::Runtime::new(state, view, (1100., 1400.), rune::Env::new(true, 1.));
        save_png(&mut rt, "review");
    }
}
