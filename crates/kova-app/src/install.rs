//! First-run plan. Only `install` crosses the consent boundary.
use crate::{ipc, local_opencode, model_manager::ModelManager, service};
use anyhow::{Context, Result, ensure};
use kova_core::{
    ControlRequest, ControlResponse, KovaConfig, KovaPaths, ModelSpec, RuntimeSnapshot,
    TtsBackendKind, WakeWordEngine, dictation::Mode,
};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    time::Duration,
};
#[cfg(windows)]
#[path = "windows/install.rs"]
pub(crate) mod windows;

#[derive(Clone)]
pub enum Connection {
    Managed,
    Local(local_opencode::Local),
    Link(String),
    Saved,
}

// Errors from HTTP, CLI output, OS paths and TOML may contain private data.
pub fn explain(error: &anyhow::Error, stage: &str) -> String {
    use kova_opencode::OpenCodeError;
    if let Some(e) = error.downcast_ref::<OpenCodeError>() {
        return match e {
            OpenCodeError::Status { status, .. } => format!(
                "OpenCode returned HTTP {status}. Check the server or use a fresh pairing link."
            ),
            OpenCodeError::Http(e) if e.is_timeout() => {
                "OpenCode timed out. Reopen it and check the connection.".into()
            }
            OpenCodeError::Http(_) => {
                "Can't reach OpenCode. Check the server address and network.".into()
            }
            OpenCodeError::Protocol(p) if p.contains("requires OpenCode") => {
                "Update OpenCode to 2.6 or later in the 2.x series, or choose managed OpenCode."
                    .into()
            }
            OpenCodeError::Protocol(p) if p.contains("session") => {
                "OpenCode didn't return V2 session history. Check your server version.".into()
            }
            OpenCodeError::Protocol(p) if p.contains("project") => {
                "OpenCode didn't return V2 projects. Check your server version.".into()
            }
            _ => "OpenCode didn't confirm pairing. Check its version and use a fresh link.".into(),
        };
    }
    if let Some(msg) = error.downcast_ref::<&'static str>() {
        return (*msg).into();
    }
    if stage.starts_with("Downloading") {
        for spec in kova_core::models::MODEL_CATALOG {
            if error.to_string().starts_with(spec.label) {
                return format!(
                    "{} failed. Check internet access and disk space, then retry.",
                    spec.label
                );
            }
        }
    }
    if let Some(e) = error.downcast_ref::<std::io::Error>() {
        return format!(
            "File or service error: {:?}. Check permissions and available space.",
            e.kind()
        );
    }
    if stage.contains("OpenCode") {
        return "Check access to OpenCode and GitHub, then retry or change connection.".into();
    }
    "Check the selected settings and retry.".into()
}

pub struct Plan {
    pub cancelled: Arc<std::sync::atomic::AtomicBool>,
    pub fresh: bool,
    pub original: KovaConfig,
    pub config: KovaConfig,
    pub connection: Connection,
    pub accepted: bool,
}

pub fn models(cfg: &KovaConfig) -> Vec<&'static ModelSpec> {
    let mut ids = vec!["silero_vad", cfg.voice.stt_model.effective().id()];
    ids.push(if cfg.voice.wake_engine == WakeWordEngine::OpenWakeWord {
        "openwakeword"
    } else {
        "kws"
    });
    if cfg.dictation.mode != Mode::Dictation && cfg.output_mode.speaks_aloud() {
        ids.extend(kova_core::required_model_ids_for_tts(&cfg.tts));
    }
    ids.into_iter()
        .map(|id| kova_core::find_model_spec(id).expect("known model"))
        .collect()
}

pub fn valid_link(value: &str) -> bool {
    kova_opencode::parse_pair_candidates(value).is_ok_and(|items| {
        !items.is_empty()
            && items.iter().all(|(url, code)| {
                matches!(url.scheme(), "http" | "https")
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.host().is_some()
                    && code.as_deref().is_some_and(|c| !c.trim().is_empty())
            })
    })
}

// Never follow a redirect or send a one-time code during discovery.
pub async fn probe(
    connection: &Connection,
    cfg: &KovaConfig,
    paths: &KovaPaths,
) -> Result<String, &'static str> {
    const OFFLINE: &str = "Can't reach OpenCode. Check the address and network, then check again.";
    const VERSION: &str =
        "Use OpenCode 2.6.0 or later in the 2.x series, or choose managed OpenCode.";
    let managed = || async {
        let root = paths.data_dir.join("runtime/opencode");
        if kova_opencode::installer::current(&root).is_err() {
            reqwest::Client::new()
                .head(kova_opencode::installer::DOWNLOAD_URL)
                .timeout(Duration::from_secs(12))
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(
                    |_| "Can't reach the OpenCode download. Check access to GitHub and try again.",
                )?;
        }
        Ok("Managed OpenCode 2.6.0 is available. Kova will start it after Install.".into())
    };
    let (base, version) = match connection {
        Connection::Managed => return managed().await,
        Connection::Saved => {
            let id = cfg.brain.connection_id.as_deref().ok_or(OFFLINE)?;
            if id == "@managed" {
                return managed().await;
            }
            let server = cfg.connection(id).ok_or(OFFLINE)?;
            let token = kova_core::load_token(paths, id).map_err(|_| OFFLINE)?;
            let client =
                kova_opencode::OpenCodeClient::new(&server.base_url, token).map_err(|_| OFFLINE)?;
            client.check_compatibility().await.map_err(|_| "Saved connection failed. Reconnect with a new link or choose managed OpenCode.")?;
            return Ok("Saved OpenCode connection verified.".into());
        }
        Connection::Local(local) => {
            if local.incompatible {
                return Err(VERSION);
            }
            if local.cli.is_none() {
                return Err(
                    "No local OpenCode program found. Choose managed OpenCode or a pairing link.",
                );
            }
            let Some(base) = local.running.clone() else {
                // A closed local service is only offered through the explicit
                // Start and connect choice. Probing never starts it; Install does.
                return Ok(
                    "OpenCode is installed here. Kova will start it and connect when you install."
                        .into(),
                );
            };
            (base, local.version.as_deref())
        }
        Connection::Link(link) => {
            if !valid_link(link) {
                return Err("Paste a one-time OpenCode link.");
            }
            let (url, _) = kova_opencode::parse_pair_candidates(link)
                .map_err(|_| OFFLINE)?
                .remove(0);
            (url.as_str().trim_end_matches('/').to_owned(), None)
        }
    };
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6));
    if version.is_some() {
        builder = builder.no_proxy();
    }
    let response = builder
        .build()
        .map_err(|_| OFFLINE)?
        .get(format!("{base}/api/info"))
        .send()
        .await
        .map_err(|_| OFFLINE)?;
    let reported = match response.status().as_u16() {
        200 => {
            #[derive(serde::Deserialize)]
            struct Info { version:String }
            response.json::<Info>().await.map_err(|_|VERSION)?.version
        }
        401 if version.is_some() => version.unwrap().to_owned(),
        401 if response.headers().contains_key("www-authenticate") =>
            return Ok("Server reached. It requires pairing to verify the version. Kova will check it at Install.".into()),
        _ => return Err("This address didn't respond as OpenCode. Check the server and try again.")
    };
    kova_opencode::compatibility::check_version(reported.trim_start_matches('v'))
        .map_err(|_| VERSION)?;
    Ok(format!(
        "OpenCode {reported} is reachable. Pairing waits until Install."
    ))
}

pub fn installer_entry(paths: &KovaPaths) -> bool {
    #[cfg(target_os = "linux")]
    {
        !paths.is_portable()
            && std::env::current_exe().is_ok_and(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("kova-linux-"))
            })
    }
    #[cfg(windows)]
    {
        std::env::var_os("KOVA_SETUP_SOURCE").is_some()
            && (!paths.is_portable() || !paths.data_dir.parent().unwrap().join("app/kova.exe").is_file())
    }
}

// Keep the write end separate from the waiter so setup can release its own
// daemon without stopping a systemd unit or sending Quit to another process.
#[cfg_attr(not(feature = "ui"), allow(dead_code))]
struct WindowDaemon {
    pipe: std::process::ChildStdin,
    exited: std::sync::mpsc::Receiver<std::io::Result<std::process::ExitStatus>>,
}

impl WindowDaemon {
    fn new(mut child: std::process::Child) -> Result<Self> {
        let pipe = child.stdin.take().context("Missing window lifetime pipe")?;
        let (tx, exited) = std::sync::mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let _ = tx.send(child.wait());
        })?;
        Ok(Self { pipe, exited })
    }

    #[cfg(feature = "ui")]
    fn release(self) -> Result<()> {
        drop(self.pipe);
        self.exited.recv_timeout(Duration::from_secs(20))??;
        Ok(())
    }
}

static WINDOW_DAEMON: std::sync::Mutex<Option<WindowDaemon>> = std::sync::Mutex::new(None);

pub(crate) fn own_window_daemon(child: std::process::Child) -> Result<()> {
    *WINDOW_DAEMON.lock().unwrap() = Some(WindowDaemon::new(child)?);
    Ok(())
}

// Windows setup runs from a temporary extraction. The bootstrap waits for
// that UI to exit, even after a portable install has created KovaData/app.
#[cfg(feature = "ui")]
pub(crate) fn installed_panel(paths: &KovaPaths) -> Result<Option<std::path::PathBuf>> {
    #[cfg(windows)]
    let target = {
        if std::env::var_os("KOVA_SETUP_SOURCE").is_none() {
            return Ok(None);
        }
        windows::application(paths)?
    };
    #[cfg(target_os = "linux")]
    let target = {
        // Linux portable mode uses the download itself as its launcher.
        if paths.is_portable() {
            return Ok(None);
        }
        let installed = kova_core::paths::Locations::installed().bin.join("kova");
        if std::env::current_exe()? == installed.canonicalize()? {
            return Ok(None);
        }
        installed
    };
    ensure!(
        target.is_absolute() && target.is_file(),
        "Missing installed application"
    );
    let portable = KovaPaths::for_executable(&target).filter(KovaPaths::is_portable);
    ensure!(
        portable.as_ref().map(|p| &p.data_dir) == paths.is_portable().then_some(&paths.data_dir),
        "Installed application uses a different profile"
    );
    ensure!(
        !KovaConfig::load(paths)?.panel.setup_pending,
        "Setup is incomplete"
    );
    Ok(Some(target))
}

#[cfg(feature = "ui")]
fn panel_command(target: &Path) -> Result<std::process::Command> {
    let mut command = std::process::Command::new(target);
    command
        .current_dir(target.parent().context("Missing application folder")?)
        .env_remove("KOVA_SETUP_SOURCE")
        .env_remove("KOVA_WINDOW_PIPE")
        .stdin(std::process::Stdio::null());
    Ok(command)
}

#[cfg(feature = "ui")]
const PANEL_HANDOFF: &str = "KOVA_PANEL_HANDOFF";

#[cfg(feature = "ui")]
pub fn panel_ready(paths: &KovaPaths) {
    let Ok(name) = std::env::var(PANEL_HANDOFF) else {
        return;
    };
    if name.starts_with("panel-") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        // Only acknowledge inside the setup process's existing temporary
        // directory. Descendant processes can't acknowledge for this PID.
        let _ = fs::create_dir(
            paths.runtime_dir.join(name).join(std::process::id().to_string()),
        );
    }
}

#[cfg(feature = "ui")]
pub fn launch_installed_panel(foreground: bool) -> Result<bool> {
    let paths = KovaPaths::resolve();
    let Some(target) = installed_panel(&paths)? else {
        return Ok(false);
    };
    let ready = tempfile::Builder::new()
        .prefix("panel-")
        .tempdir_in(&paths.runtime_dir)?;
    let mut command = panel_command(&target)?;
    command.env(PANEL_HANDOFF, ready.path().file_name().unwrap());
    if foreground {
        let daemon = WINDOW_DAEMON
            .lock()
            .unwrap()
            .take()
            .context("Missing setup daemon")?;
        daemon.release()?;
    }
    // The saved config is complete and the setup environment is gone. The
    // ordinary entry point skips setup.lock and attaches to a background
    // daemon or creates its own lifetime pipe for window-only mode.
    let mut child = command.spawn()?;
    let marker = ready.path().join(child.id().to_string());
    wait_for_panel(&mut child, &marker, Duration::from_secs(30))?;
    Ok(true)
}

#[cfg(feature = "ui")]
fn wait_for_panel(child: &mut std::process::Child, marker: &Path, timeout: Duration) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    while !marker.is_dir() {
        ensure!(
            child.try_wait()?.is_none(),
            "Installed application stopped during startup"
        );
        ensure!(
            std::time::Instant::now() < deadline,
            "The installed app hasn't confirmed startup. Check for a Kova window or an error dialog."
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

#[cfg(feature = "ui")]
#[test]
fn installed_panel_handoff() -> Result<()> {
    use std::io::Read;
    use std::process::Stdio;

    // Re-enter just this test as a disposable child. No UI or service runs.
    if let Some(root) = std::env::var_os("KOVA_HANDOFF_TEST_ROOT") {
        let paths = KovaPaths::beside(Path::new(&root));
        assert!(std::env::var_os("KOVA_SETUP_SOURCE").is_none());
        assert!(std::env::var_os("KOVA_WINDOW_PIPE").is_none());
        panel_ready(&paths);
        assert_eq!(std::io::stdin().read(&mut [0])?, 0);
        fs::write(paths.runtime_dir.join("closed"), b"")?;
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let paths = KovaPaths::beside(root.path());
    fs::create_dir_all(&paths.runtime_dir)?;
    let ready = tempfile::Builder::new()
        .prefix("panel-")
        .tempdir_in(&paths.runtime_dir)?;
    let app = std::env::current_exe()?;
    let mut command = panel_command(&app)?;
    assert_eq!(command.get_program(), app.as_os_str());
    assert_eq!(command.get_current_dir(), app.parent());
    assert_eq!(command.get_args().count(), 0);
    for key in ["KOVA_SETUP_SOURCE", "KOVA_WINDOW_PIPE"] {
        assert!(command.get_envs().any(|(k, v)| k == key && v.is_none()));
    }
    let mut child = command
        .env("KOVA_HANDOFF_TEST_ROOT", root.path())
        .env(PANEL_HANDOFF, ready.path().file_name().unwrap())
        .args(["--exact", "install::installed_panel_handoff"])
        .stdin(Stdio::piped())
        .spawn()?;
    let marker = ready.path().join(child.id().to_string());
    // The child waits for EOF, so a missing marker must fail even while alive.
    assert!(wait_for_panel(&mut child, &ready.path().join("missing"), Duration::ZERO)
        .unwrap_err().to_string().contains("hasn't confirmed"));
    wait_for_panel(&mut child, &marker, Duration::from_secs(10))?;
    let daemon = WindowDaemon::new(child)?;
    daemon.release()?;
    assert!(marker.is_dir());
    assert!(paths.runtime_dir.join("closed").is_file());
    Ok(())
}

pub(crate) fn backup_settings(paths: &KovaPaths) -> Result<()> {
    use std::io::Read;
    let root = &paths.config_dir;
    ensure!(root.symlink_metadata()?.is_dir(), "Check settings folder");
    let dest = paths.state_dir.join("backups");
    ensure!(
        paths.config_file().symlink_metadata()?.is_file(),
        "Check the settings file"
    );
    fs::create_dir_all(&dest)?;
    let mut file = tempfile::Builder::new()
        .prefix("settings-")
        .suffix(".zip")
        .tempfile_in(&dest)?;
    let mut archive = zip::ZipWriter::new(file.as_file_mut());
    #[cfg(unix)]
    let options = zip::write::SimpleFileOptions::default().unix_permissions(0o600);
    #[cfg(not(unix))]
    let options = zip::write::SimpleFileOptions::default();
    archive.start_file("config.toml", options)?;
    let limit = 64 * 1024 * 1024;
    ensure!(
        std::io::copy(
            &mut fs::File::open(paths.config_file())?.take(limit + 1),
            &mut archive
        )? <= limit,
        "Settings exceed 64 MiB"
    );
    archive.finish()?.sync_all()?;
    let mut check = zip::ZipArchive::new(file.reopen()?)?;
    for i in 0..check.len() {
        let mut entry = check.by_index(i)?;
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        ensure!(
            bytes == fs::read(root.join(entry.enclosed_name().context("Invalid backup path")?))?,
            "Settings changed"
        );
    }
    ensure!(check.by_name("config.toml").is_ok(), "Missing settings");
    // A failed connection can return here before any settings have changed.
    // Reuse only a byte-identical private archive from the previous attempt.
    let previous = fs::read_dir(&dest)?
        .flatten()
        .filter(|entry| entry.path() != file.path())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("settings-") && name.ends_with(".zip")
        })
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            private_backup(&meta).then_some((meta.modified().ok()?, entry.path()))
        })
        .max();
    if let Some((_, path)) = previous {
        let mut old = fs::File::open(path)?;
        let mut new = file.reopen()?;
        let mut a = [0; 16384];
        let mut b = [0; 16384];
        loop {
            let n = new.read(&mut a)?;
            if n == 0 {
                if old.read(&mut b)? == 0 {
                    return Ok(());
                }
                break;
            }
            if old.read_exact(&mut b[..n]).is_err() || a[..n] != b[..n] {
                break;
            }
        }
    }
    file.keep()?;
    Ok(())
}

#[cfg(unix)]
fn private_backup(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.is_file() && meta.permissions().mode() & 0o077 == 0
}

#[cfg(not(unix))]
fn private_backup(meta: &fs::Metadata) -> bool {
    meta.is_file()
}

impl Plan {
    fn validate(&self) -> Result<()> {
        ensure!(self.accepted, "Accept the licenses first.");
        if self.config.dictation.mode == Mode::Dictation {
            return Ok(());
        }
        if self.config.output_mode.speaks_aloud() {
            ensure!(
                matches!(
                    self.config.tts.backend,
                    TtsBackendKind::Orpheus | TtsBackendKind::Kokoro
                ),
                "Choose an included voice."
            );
        }
        match &self.connection {
            Connection::Link(link) => ensure!(valid_link(link), "Enter a pairing link."),
            Connection::Local(l) => ensure!(
                l.cli.is_some() && !l.incompatible,
                "Check your OpenCode installation."
            ),
            Connection::Saved => ensure!(
                self.config.brain.connection_id.is_some(),
                "Choose an assistant."
            ),
            Connection::Managed => {}
        }
        Ok(())
    }

    async fn connect(&mut self, paths: &KovaPaths, progress: &AtomicU64) -> Result<()> {
        if self.config.dictation.mode == Mode::Dictation {
            return Ok(());
        }
        let saved_managed = matches!(self.connection, Connection::Saved)
            && self.config.brain.connection_id.as_deref() == Some("@managed");
        if matches!(self.connection, Connection::Saved) && !saved_managed {
            return Ok(());
        }
        let managed = matches!(self.connection, Connection::Managed) || saved_managed;
        crate::daemon::select_setup_brain(&mut self.config, paths, managed)?;
        if managed {
            let root = paths.data_dir.join("runtime/opencode");
            if kova_opencode::installer::current(&root).is_err() {
                kova_opencode::installer::install_with_progress(&root, None, |n| {
                    progress.store(n, Ordering::Relaxed)
                })
                .await?;
            }
            return Ok(());
        }
        let paired = match &self.connection {
            Connection::Local(expected) => {
                let found = local_opencode::discover(paths.data_dir.clone()).await;
                ensure!(
                    found.cli == expected.cli
                        && found.running == expected.running
                        && !found.incompatible,
                    "OpenCode changed. Return to Connection and scan again."
                );
                let cli = found.cli.context("Missing OpenCode")?;
                let base = match found.running {
                    Some(base) => {
                        local_opencode::verify_running(&cli, &base).await?;
                        base
                    }
                    None => local_opencode::start(&cli).await?,
                };
                local_opencode::pair(&cli, &base).await?
            }
            Connection::Link(link) => kova_opencode::redeem_and_verify(link).await?,
            _ => unreachable!(),
        };
        // Keep older server records and their credentials. Never attach a session ID to a different server.
        if let Some(old) = self.config.brain.connection_id.as_deref() {
            if self
                .config
                .connection(old)
                .is_some_and(|c| c.base_url == paired.base_url)
            {
                if let Some(token) = paired.token {
                    kova_core::save_token(paths, old, &token)?;
                }
                return Ok(());
            }
            self.config.brain.session_id = None;
            self.config.brain.model = None;
        }
        let id = (1..)
            .map(|n| format!("opencode-{n}"))
            .find(|id| self.config.connection(id).is_none() && !paths.token_file(id).exists())
            .unwrap();
        if let Some(token) = paired.token {
            kova_core::save_token(paths, &id, &token)?;
        }
        self.config.upsert_connection(kova_core::ServerConnection {
            id: id.clone(),
            name: "OpenCode".into(),
            base_url: paired.base_url,
        });
        self.config.brain.connection_id = Some(id);
        Ok(())
    }
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().context("Missing folder")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn installer_binary() -> std::io::Result<std::path::PathBuf> {
    #[cfg(test)]
    if std::env::var_os("KOVA_INSTALL_CASE").is_some() {
        return Ok("/work/kova".into());
    }
    std::env::current_exe()
}

#[cfg(target_os = "linux")]
fn launcher(folder: &Path, data: &Path, source: &Path) -> Result<()> {
    let bin = folder.join("kova");
    if bin != source {
        fs::create_dir_all(bin.parent().unwrap())?;
        let tmp = tempfile::NamedTempFile::new_in(bin.parent().unwrap())?;
        fs::copy(source, tmp.path())?;
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
        tmp.persist(&bin)?;
    }
    publish(
        &data.join("icons/hicolor/scalable/apps/dev.kova.app.svg"),
        include_bytes!("../assets/kova.svg"),
    )?;
    let exe = bin
        .to_str()
        .context("Invalid launcher path")?
        .replace('%', "%%");
    ensure!(
        !exe.contains(['"', '`', '$', '\\']),
        "Unsupported launcher path"
    );
    ensure!(!exe.contains(['\n', '\r']), "Invalid launcher path");
    publish(&data.join("applications/kova.desktop"),
        format!("[Desktop Entry]\nType=Application\nName=Kova\nExec=\"{exe}\"\nIcon=dev.kova.app\nTerminal=false\nCategories=Utility;\n").as_bytes())
}

#[test]
fn private_failure_details_are_never_shown() {
    let err = kova_opencode::OpenCodeError::Status {
        status: 401,
        detail: "private code".into(),
    };
    let text = explain(&err.into(), "Connecting OpenCode.");
    assert!(text.contains("401") && !text.contains("private"));
}

#[tokio::test]
async fn closed_local_start_is_explicit_and_does_not_run_the_cli() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let marker = tmp.path().join("ran");
    let cli = tmp.path().join(if cfg!(windows) {
        "opencode-cli.exe"
    } else {
        "opencode-cli"
    });
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            &cli,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )?;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    std::fs::write(&cli, b"not run")?;
    let local = local_opencode::Local {
        cli: Some(cli.clone()),
        configured: true,
        running: None,
        incompatible: false,
        version: Some("2.6.0".into()),
    };
    let paths = KovaPaths {
        config_dir: tmp.path().join("config"),
        state_dir: tmp.path().join("state"),
        data_dir: tmp.path().join("data"),
        runtime_dir: tmp.path().join("runtime"),
    };
    let mut cfg = KovaConfig::default();
    cfg.dictation.mode = Mode::Assistant;
    cfg.output_mode = kova_core::OutputMode::ChatOnly;
    let detail = probe(&Connection::Local(local.clone()), &cfg, &paths)
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(detail.contains("start it"));
    assert!(!marker.exists());
    let running = local_opencode::Local {
        running: Some("http://127.0.0.1:1".into()),
        ..local.clone()
    };
    assert!(probe(&Connection::Local(running), &cfg, &paths).await.is_err());
    assert!(!marker.exists());
    let mut plan = Plan {
        cancelled: Default::default(),
        fresh: false,
        original: cfg.clone(),
        config: cfg,
        connection: Connection::Local(local.clone()),
        accepted: true,
    };
    assert!(plan.validate().is_ok());
    plan.connection = Connection::Local(local_opencode::Local {
        incompatible: true,
        ..local.clone()
    });
    assert!(plan.validate().is_err());
    plan.connection = Connection::Local(local_opencode::Local {
        cli: None,
        ..local
    });
    assert!(plan.validate().is_err());
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires a running Rune OpenCode service on Linux"]
async fn desktop_discovery_uses_running_cli_without_pairing() -> Result<()> {
    let paths = KovaPaths::resolve();
    let local = local_opencode::inspect(&paths.data_dir);
    ensure!(
        local
            .cli
            .as_ref()
            .is_some_and(|p| p.ends_with("opencode-cli"))
    );
    let result = probe(&Connection::Local(local), &KovaConfig::default(), &paths)
        .await
        .map_err(anyhow::Error::msg)?;
    ensure!(result.contains("reachable"));
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires an isolated OpenCode service and disposable Kova directories"]
async fn paired_install_retry_keeps_one_connection() -> Result<()> {
    ensure!(std::env::var("KOVA_TEST_ISOLATED_SERVICE").as_deref() == Ok("1"));
    let paths = KovaPaths::resolve();
    let local = local_opencode::inspect(&paths.data_dir);
    let original = KovaConfig::load(&paths)?;
    let mut plan = Plan {
        original: original.clone(),
        config: original,
        accepted: true,
        connection: Connection::Local(local),
        cancelled: Default::default(),
        fresh: false,
    };
    let progress = AtomicU64::default();
    probe(&plan.connection, &plan.config, &paths)
        .await
        .map_err(anyhow::Error::msg)?;
    plan.connect(&paths, &progress).await?;
    let id = plan
        .config
        .brain
        .connection_id
        .clone()
        .context("Missing connection")?;
    let first = kova_core::load_token(&paths, &id)?;
    ensure!(first.is_some());
    plan.connection = Connection::Saved;
    probe(&plan.connection, &plan.config, &paths)
        .await
        .map_err(anyhow::Error::msg)?;
    plan.connect(&paths, &progress).await?;
    ensure!(plan.config.connections.len() == 1 && first == kova_core::load_token(&paths, &id)?);
    Ok(())
}

#[tokio::test]
async fn link_check_does_not_redeem_and_rejects_old_servers() {
    use std::io::{Read, Write};
    for (version, expected) in [("2.5.1", false), ("2.6.4", true)] {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let link = Connection::Link(format!(
            "http://{}/auth/connect/private",
            socket.local_addr().unwrap()
        ));
        let server = std::thread::spawn(move || {
            let (mut client, _) = socket.accept().unwrap();
            let mut req = [0; 4096];
            let n = client.read(&mut req).unwrap();
            let text = String::from_utf8_lossy(&req[..n]);
            assert!(text.starts_with("GET /api/info ") && !text.contains("private"));
            let body = format!(r#"{{"version":"{version}"}}"#);
            write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        assert_eq!(
            probe(&link, &KovaConfig::default(), &KovaPaths::resolve())
                .await
                .is_ok(),
            expected
        );
        server.join().unwrap();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn setup_launcher_stays_in_the_selected_home() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().join("Test User");
    let data = home.join(".local/share");
    let src = tmp.path().join("test");
    fs::write(&src, "test")?;
    fs::set_permissions(&src, fs::Permissions::from_mode(0o755))?;
    launcher(&home.join(".local/bin"), &data, &src)?;
    let bin = home.join(".local/bin/kova");
    ensure!(bin.metadata()?.permissions().mode() & 0o100 != 0);
    ensure!(
        fs::read_to_string(data.join("applications/kova.desktop"))?
            .contains(&format!("Exec=\"{}\"", bin.display()))
    );
    ensure!(!home.join(".config/systemd").exists());
    Ok(())
}

#[test]
fn setup_consent_and_dictation_downloads() {
    let mut config = KovaConfig::default();
    config.dictation.mode = Mode::Dictation;
    let mut plan = Plan {
        cancelled: Default::default(),
        fresh: false,
        original: config.clone(),
        config,
        connection: Connection::Saved,
        accepted: false,
    };
    assert!(plan.validate().is_err());
    plan.accepted = true;
    assert!(plan.validate().is_ok());
    assert_eq!(
        models(&plan.config)
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>(),
        ["silero_vad", plan.config.voice.stt_model.effective().id(), "kws"]
    );
    plan.config.dictation.mode = Mode::Assistant;
    assert!(plan.validate().is_err());
    assert!(!valid_link("https://example.com"));
}

#[test]
fn install_downloads_new_transcription_models_and_explains_failures() {
    use kova_core::config::SttModel;

    let mut config = KovaConfig::default();
    config.dictation.mode = Mode::Dictation;
    for model in SttModel::ALL {
        config.voice.stt_model = model;
        let ids = models(&config)
            .into_iter()
            .map(|spec| spec.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, ["silero_vad", model.effective().id(), "kws"]);
        assert_eq!(config.voice.stt_model, model);
    }
    if let Some(unavailable) = SttModel::ALL.into_iter().find(|model| !model.available()) {
        config.voice.stt_model = unavailable;
        let ids = models(&config)
            .into_iter()
            .map(|spec| spec.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, ["silero_vad", SttModel::Sherpa.id(), "kws"]);
        assert_eq!(config.voice.stt_model, unavailable);
    }
    for label in ["Parakeet Unified English", "Nemotron 3.5 ASR"] {
        let err = anyhow::anyhow!("{label} failed: private network details");
        assert_eq!(
            explain(&err, "Downloading speech models."),
            format!("{label} failed. Check internet access and disk space, then retry.")
        );
    }
}

pub async fn snapshot(paths: &KovaPaths) -> Result<RuntimeSnapshot> {
    match tokio::time::timeout(
        Duration::from_secs(4),
        ipc::send_request(paths, &ControlRequest::GetSnapshot),
    )
    .await??
    {
        ControlResponse::Ok {
            snapshot: Some(s), ..
        } => Ok(*s),
        _ => anyhow::bail!("No status"),
    }
}

pub(crate) fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(unix)]
    meta.is_symlink()
}

// Never interpret a redirected path as permission to erase what it points at.
pub(crate) fn inspect(path: &Path) -> Result<Option<fs::Metadata>> {
    ensure!(
        path.is_absolute()
            && !path
                .components()
                .any(|c| c == Component::ParentDir),
        "Invalid local data path: {}",
        path.display()
    );
    for ancestor in path.ancestors() {
        match ancestor.symlink_metadata() {
            Ok(meta) => ensure!(!linked(&meta), "Check the linked path: {}", ancestor.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect {}", ancestor.display()));
            }
        }
    }
    Ok(Some(path.symlink_metadata()?))
}

const PRIVATE_STATE_FILES: &[&str] = &[
    "dictations.json",
    "voiceprint.json",
    "worker-turns-v1.json",
    "attachments.toml",
    "pending_handoff.json",
    "pending_handoff.tmp",
];
const PRIVATE_MEMORY_DBS: &[&str] = &["working-memory.sqlite3", "managed-memory.sqlite3"];
const PRIVATE_MEMORY_SUFFIXES: &[&str] = &["", "-wal", "-shm", "-journal"];
const PRIVATE_STATE_TREES: &[&str] = &["tokens", "media", "wake-replay", "support"];
const PRIVATE_DATA_TREES: &[&str] = &["voices", "datasets"];
const MANAGED_STATE_DIRS: &[&str] = &["home", "tmp", "config", "data", "cache", "state", "runtime"];

/// Kova-owned personal data. Assistant workspaces and the installed runtime are
/// intentionally absent so user files, skills and settings survive.
pub(crate) fn private_inventory(paths: &KovaPaths) -> Result<Vec<(PathBuf, bool)>> {
    let mut targets = Vec::new();
    let mut file = |path: PathBuf| targets.push((path, false));
    file(paths.chat_log());
    for name in PRIVATE_STATE_FILES {
        file(paths.state_dir.join(name));
    }
    for db in PRIVATE_MEMORY_DBS {
        for suffix in PRIVATE_MEMORY_SUFFIXES {
            file(paths.state_dir.join(format!("{db}{suffix}")));
        }
    }
    if inspect(&paths.state_dir)?.is_some_and(|meta| meta.is_dir()) {
        let mut pending = Vec::new();
        for entry in fs::read_dir(&paths.state_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name
                .strip_prefix("attachments.")
                .and_then(|name| name.strip_suffix(".tmp"))
                .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
            {
                pending.push(entry.path());
            }
        }
        pending.sort();
        for path in pending {
            file(path);
        }
    }
    for name in PRIVATE_STATE_TREES {
        targets.push((paths.state_dir.join(name), true));
    }
    for name in PRIVATE_DATA_TREES {
        targets.push((paths.data_dir.join(name), true));
    }
    // Managed OpenCode state is private, but its assistant workspace is not.
    let managed = paths.data_dir.join("managed");
    for name in MANAGED_STATE_DIRS {
        targets.push((managed.join(name), true));
    }
    #[cfg(windows)]
    for name in ["roaming", "local"] {
        targets.push((managed.join(name), true));
    }
    Ok(targets)
}

fn check_erase_target(path: &Path, tree: bool) -> Result<bool> {
    let Some(meta) = inspect(path)? else {
        return Ok(false);
    };
    ensure!(
        if tree { meta.is_dir() } else { meta.is_file() },
        "Unexpected file type: {}",
        path.display()
    );
    Ok(true)
}

fn wipe_personal(paths: &KovaPaths) -> Result<()> {
    let targets = private_inventory(paths)?;
    // Refuse redirected targets before removing anything, then recheck each
    // target immediately before deletion.
    for (path, tree) in &targets {
        check_erase_target(path, *tree)?;
    }
    for (path, tree) in targets {
        if check_erase_target(&path, tree)? {
            if tree { fs::remove_dir_all(&path) } else { fs::remove_file(&path) }
                .with_context(|| format!("Could not erase {}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn portable_setup_relocates_and_wipes_only_local_data() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let original = KovaPaths::beside(tmp.path());
    let mut cfg = KovaConfig::load(&original)?;
    cfg.make_portable(&original);
    assert!(!original.data_dir.parent().unwrap().exists());
    activate_portable(&original)?;
    assert_eq!(KovaConfig::load(&original)?, cfg);
    cfg.save(&original)?;
    let moved = tmp.path().join("moved");
    fs::create_dir(&moved)?;
    fs::rename(tmp.path().join("KovaData"), moved.join("KovaData"))?;
    let paths = KovaPaths::beside(&moved);
    let loaded = KovaConfig::load(&paths)?;
    assert!(paths.is_portable() && !loaded.autostart && loaded.panel.foreground_only);
    assert_eq!(loaded.tts.models_dir, paths.models_dir());
    assert_eq!(
        loaded.voice.stt_model_dir,
        paths.models_dir().join("parakeet")
    );
    assert_eq!(loaded.brain.project_dir, paths.default_brain_project_dir());
    fs::create_dir_all(paths.tokens_dir())?;
    fs::write(paths.token_file("example"), "local")?;
    fs::write(paths.chat_log(), "private")?;
    fs::write(tmp.path().join("external"), "shared")?;
    wipe_personal(&paths)?;
    assert!(!paths.chat_log().exists() && !paths.tokens_dir().exists());
    assert!(paths.config_file().exists() && tmp.path().join("external").exists());
    Ok(())
}

#[test]
fn setup_erase_uses_shared_inventory_and_preserves_workspaces() -> Result<()> {
    fn write(path: &Path, body: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, body)?;
        Ok(())
    }
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = KovaPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        state_dir: root.join("state"),
        runtime_dir: root.join("run"),
    };
    let mut removed = vec![paths.chat_log()];
    for name in [
        "dictations.json",
        "voiceprint.json",
        "worker-turns-v1.json",
        "attachments.toml",
        "pending_handoff.json",
        "pending_handoff.tmp",
        "attachments.123.tmp",
    ] {
        removed.push(paths.state_dir.join(name));
    }
    for db in ["working-memory.sqlite3", "managed-memory.sqlite3"] {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            removed.push(paths.state_dir.join(format!("{db}{suffix}")));
        }
    }
    for name in [
        "tokens/opencode-1.token",
        "media/image.png",
        "wake-replay/1.wav",
        "support/1/.kova-support-session",
        "support/1/wake-replay/1.wav",
    ] {
        removed.push(paths.state_dir.join(name));
    }
    for name in [
        "voices/voice.bin",
        "datasets/day.parquet",
        "managed/config/opencode/opencode.json",
        "managed/data/opencode/opencode.db",
        "managed/state/opencode/state.json",
    ] {
        removed.push(paths.data_dir.join(name));
    }
    for path in &removed {
        write(path, "private")?;
    }
    let assistant_config = paths.data_dir.join("assistant/opencode.json");
    let managed_config = paths.data_dir.join("managed/assistant/opencode.json");
    write(&assistant_config, "edited assistant config")?;
    write(&managed_config, "edited managed config")?;
    let kept = [
        paths.config_file(),
        paths.state_dir.join("attachments.notes.tmp"),
        paths.state_dir.join("backups/settings-a1b2c3.zip"),
        paths.state_dir.join("backups/Kova-backup.zip"),
        paths.data_dir.join("models/model.bin"),
        paths
            .data_dir
            .join("runtime/opencode/versions/2.6.0/opencode"),
        assistant_config.clone(),
        paths
            .data_dir
            .join("assistant/.opencode/skills/kova-projects/SKILL.md"),
        paths
            .data_dir
            .join("assistant/.opencode/skills/kova-projects/user-note.txt"),
        paths
            .data_dir
            .join("assistant/.opencode/skills/personal/my-skill/SKILL.md"),
        managed_config.clone(),
        paths
            .data_dir
            .join("managed/assistant/.opencode/skills/kova-projects/user-note.txt"),
        paths
            .data_dir
            .join("managed/assistant/.opencode/skills/personal/managed-skill/SKILL.md"),
        root.join("Projects/external/README.md"),
        root.join("shared-opencode/opencode.json"),
    ];
    for path in &kept {
        if path != &assistant_config && path != &managed_config {
            write(path, "keep")?;
        }
    }
    let inventory = private_inventory(&paths)?;
    for required in [
        "worker-turns-v1.json",
        "wake-replay",
        "support",
        "managed/config",
        "managed/data",
    ] {
        assert!(
            inventory
                .iter()
                .any(|(path, _)| path.ends_with(Path::new(required))),
            "missing shared inventory entry: {required}"
        );
    }
    for preserved in ["assistant", "managed/assistant", "runtime/opencode"] {
        assert!(
            !inventory
                .iter()
                .any(|(path, _)| path.ends_with(Path::new(preserved))),
            "preserved path should not be in the erase inventory: {preserved}"
        );
    }
    wipe_personal(&paths)?;
    for path in &removed {
        assert!(!path.exists(), "private data remained: {}", path.display());
    }
    for path in &kept {
        assert!(path.exists(), "preserved data was removed: {}", path.display());
    }
    assert_eq!(
        fs::read_to_string(&assistant_config)?,
        "edited assistant config"
    );
    assert_eq!(fs::read_to_string(&managed_config)?, "edited managed config");
    assert!(paths.data_dir.join("assistant").is_dir());
    assert!(paths.data_dir.join("managed/assistant").is_dir());
    Ok(())
}

#[cfg(unix)]
#[test]
fn setup_erase_rejects_redirected_targets_and_unlinks_descendants() -> Result<()> {
    fn write(path: &Path, body: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, body)?;
        Ok(())
    }
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = KovaPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        state_dir: root.join("state"),
        runtime_dir: root.join("run"),
    };
    let outside = root.join("outside");
    write(&outside.join("keep.txt"), "outside")?;
    fs::create_dir_all(paths.state_dir.join("tokens"))?;
    std::os::unix::fs::symlink(outside.join("keep.txt"), paths.state_dir.join("tokens/link"))?;
    wipe_personal(&paths)?;
    assert!(outside.join("keep.txt").is_file());
    assert!(
        paths
            .state_dir
            .join("tokens/link")
            .symlink_metadata()
            .is_err()
    );

    fs::create_dir_all(&paths.state_dir)?;
    std::os::unix::fs::symlink(&outside, paths.state_dir.join("support"))?;
    write(&paths.chat_log(), "not erased on failed preflight")?;
    assert!(wipe_personal(&paths).is_err());
    assert!(paths.chat_log().exists());
    assert!(outside.join("keep.txt").is_file());
    assert!(paths.state_dir.join("support").symlink_metadata().is_ok());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn portable_setup_refuses_an_occupied_folder() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let paths = KovaPaths::beside(tmp.path());
    fs::create_dir_all(&paths.data_dir)?;
    assert!(activate_portable(&paths).is_err());
    assert!(!paths.is_portable());
    Ok(())
}

pub fn activate_portable(paths: &KovaPaths) -> Result<()> {
    let root = paths.data_dir.parent().context("Missing portable folder")?;
    ensure!(root.ends_with("KovaData"), "Invalid portable folder");
    if paths.is_portable() {
        return Ok(());
    }
    if !root.exists() {
        #[cfg(unix)]
        use std::os::unix::fs::DirBuilderExt;
        #[cfg(unix)]
        fs::DirBuilder::new().mode(0o700).create(root)?;
        #[cfg(windows)]
        fs::create_dir(root)?;
    }
    ensure!(
        root.symlink_metadata()?.is_dir() && root.read_dir()?.next().is_none(),
        "KovaData already contains files. Move the executable into an empty folder."
    );
    publish(&root.join("portable"), b"Kova v1\n")
}

pub async fn install(
    mut plan: Plan,
    paths: KovaPaths,
    locations: kova_core::paths::Locations,
    wipe: bool,
    history: Option<Vec<kova_core::ChatEntry>>,
    downloads: ModelManager,
    managed_progress: Arc<AtomicU64>,
    report: impl Fn(&'static str),
    saved: impl Fn(KovaConfig),
) -> Result<()> {
    plan.validate()?;
    if !paths.is_portable() {
        let current = kova_core::paths::Locations::installed();
        for (folder, old, name) in [
            (&locations.bin, &current.bin, if cfg!(windows) { "kova.exe" } else { "kova" }),
            (&locations.settings, &paths.config_dir, "config.toml"),
            (&locations.chat, &current.chat, "chat.jsonl"),
        ] {
            ensure!(
                folder.is_absolute() && (folder == old || !folder.join(name).try_exists()?),
                "Choose an empty destination for {name}."
            );
        }
        ensure!(
            !KovaPaths::beside(&locations.bin).is_portable(),
            "Choose an application folder without portable Kova."
        );
        #[cfg(unix)]
        ensure!(
            !locations
                .bin
                .to_string_lossy()
                .contains(['"', '`', '$', '\\', '\n', '\r']),
            "Choose another application folder."
        );
    }
    #[cfg(windows)]
    windows::preflight(&paths, &locations)?;
    {
        report("Checking saved settings.");
        ensure!(
            KovaConfig::load(&paths)? == plan.original,
            "Settings changed. Reopen Kova before installing."
        );
        if plan.config.dictation.mode != Mode::Dictation {
            report("Checking OpenCode.");
            probe(&plan.connection, &plan.config, &paths)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        let root = &plan.config.tts.models_dir;
        // The plan has at most five independent packages. Drain every job before allowing retry.
        let mut pending = Vec::new();
        for spec in models(&plan.config) {
            if spec.is_installed(root) {
                continue;
            }
            if plan.cancelled.load(Ordering::Acquire) {
                break;
            }
            if pending.is_empty() {
                report("Downloading speech models. Retry resumes partial downloads.");
            }
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            downloads
                .start_download(
                    spec.id,
                    root.clone(),
                    || {},
                    move |ok| {
                        let _ = tx.try_send(ok);
                    },
                )
                .map_err(anyhow::Error::msg)?;
            pending.push((spec, rx));
        }
        let mut failed = None;
        for (spec, mut rx) in pending {
            if rx.recv().await != Some(true) || !spec.is_installed(root) {
                failed = Some(spec.label);
            }
        }
        ensure!(
            !plan.cancelled.load(Ordering::Acquire),
            "Downloads stopped. Retry to resume."
        );
        if let Some(name) = failed {
            anyhow::bail!("{name} failed. Check internet access and disk space, then retry.")
        }
        if tokio::time::timeout(Duration::from_secs(5), ipc::is_daemon_running(&paths))
            .await
            .context("Kova isn't responding. Close Kova and try again.")?
        {
            report("Finish active work before restarting Kova.");
            let snap = snapshot(&paths).await?;
            ensure!(
                !snap.dictation.active
                    && matches!(
                        snap.phase,
                        kova_core::VoicePhase::Idle
                            | kova_core::VoicePhase::Muted
                            | kova_core::VoicePhase::Listening
                            | kova_core::VoicePhase::Paused
                            | kova_core::VoicePhase::Error
                    )
                    && snap.workers.is_empty()
                    && snap.approvals.is_empty(),
                "Kova is busy"
            );
            let p = paths.clone();
            tokio::task::spawn_blocking(move || service::stop_service(&p)).await??;
            ensure!(
                !ipc::is_daemon_running(&paths).await,
                "Kova is still running"
            );
        }
        ensure!(
            KovaConfig::load(&paths)? == plan.original,
            "Settings changed during download"
        );
        if wipe {
            report("Erasing local Kova accounts and history.");
            wipe_personal(&paths)?;
        } else if plan.fresh {
            report("Backing up previous settings.");
            backup_settings(&paths).context("Could not verify the settings ZIP. Check disk space and permissions or reuse your settings.")?;
        }
        if plan.config.dictation.mode != Mode::Dictation {
            report("Connecting OpenCode.");
            plan.connect(&paths, &managed_progress).await?;
        }
        report("Saving settings.");
        plan.config.panel.setup_pending = true;
        let destination = {
            let mut destination = paths.clone();
            if !paths.is_portable() {
                destination.config_dir = locations.settings.clone();
                ensure!(
                    destination.config_dir == paths.config_dir
                        || !destination.config_file().exists(),
                    "The destination already has settings. Choose an empty settings folder."
                );
                report("Installing Kova and its application shortcut.");
                #[cfg(unix)]
                launcher(
                    &locations.bin,
                    &dirs::data_local_dir().context("No application directory")?,
                    &installer_binary()?,
                )?;
            } else {
                plan.config.make_portable(&paths);
            }
            destination
        };
        #[cfg(windows)]
        windows::deploy(&destination, &locations)?;
        plan.config.save(&destination)?;
        if !paths.is_portable() {
            publish(
                &kova_core::paths::Locations::file(),
                &serde_json::to_vec(&locations)?,
            )?;
            if wipe
                && paths.config_file() != destination.config_file()
                && paths.config_file().try_exists()?
            {
                fs::remove_file(paths.config_file())?;
            }
        }
        saved(KovaConfig::load(&destination)?);
        if let Some(entries) = history {
            crate::daemon::replace_chat_log(&destination.chat_log(), &entries)?;
        }
        report("Starting Kova. If startup fails, try running only while open.");
        let p = destination;
        tokio::task::spawn_blocking(move || service::start_foreground(&p)).await??;
    }
    report("Checking the microphone, speech models and selected connections.");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while tokio::time::Instant::now() < deadline {
        let Ok(s) = snapshot(&paths).await else {
            tokio::time::sleep(Duration::from_millis(500)).await;
            continue;
        };
        let assistant = s.config.dictation.mode != Mode::Dictation;
        if s.models_loaded && !s.health.voice.ok {
            report(if s.health.voice.detail.contains("microphone") {
                "Check microphone access or choose a different input."
            } else {
                "Speech recognition couldn't start. Check the listening models."
            });
            anyhow::bail!("Voice startup failed");
        }
        if s.models_loaded && assistant && s.config.output_mode.speaks_aloud() && !s.health.tts.ok {
            report("Check the speaker or try another speech model.");
            anyhow::bail!("Voice output failed");
        }
        if s.health.voice.ok
            && s.models_loaded
            && (!assistant
                || ((!s.config.output_mode.speaks_aloud() || s.health.tts.ok)
                    && s.brain_project_ready
                    && s.health.mcp.ok
                    && s.inventories.iter().any(|i| {
                        i.connected
                            && Some(&i.connection_id) == s.config.brain.connection_id.as_ref()
                    })))
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    report("Check that OpenCode is available and the microphone is connected.");
    anyhow::bail!("Check failed")
}
