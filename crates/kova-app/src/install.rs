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
use std::{fs, time::Duration};
use std::path::Path;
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
    let mut ids = vec!["silero_vad", cfg.voice.stt_model.id()];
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
            let base = local.running.clone().ok_or(
                "Open OpenCode on this computer, then scan again. Or choose managed OpenCode.",
            )?;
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
                let base = found.running.context("Open OpenCode and scan again.")?;
                local_opencode::verify_running(&cli, &base).await?;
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
        ["silero_vad", plan.config.voice.stt_model.id(), "kws"]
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
        assert_eq!(ids, ["silero_vad", model.id(), "kws"]);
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

fn wipe_personal(paths: &KovaPaths) -> Result<()> {
    for path in [
        paths.tokens_dir(),
        paths.media_cache_dir(),
        paths.data_dir.join("managed"),
        paths.data_dir.join("voices"),
        paths.default_dataset_dir(),
    ] {
        if path.try_exists()? {
            ensure!(
                path.symlink_metadata()?.is_dir(),
                "Check local data folders for links."
            );
            fs::remove_dir_all(path)?;
        }
    }
    for path in [
        "dictations.json",
        "working-memory.sqlite3",
        "managed-memory.sqlite3",
        "working-memory.sqlite3-shm",
        "working-memory.sqlite3-wal",
        "managed-memory.sqlite3-shm",
        "managed-memory.sqlite3-wal",
        "voiceprint.json",
        "attachments.toml",
        "pending_handoff.json",
    ]
    .map(|file| paths.state_dir.join(file))
    .into_iter()
    .chain([paths.chat_log()])
    {
        if path.try_exists()? {
            fs::remove_file(path)?;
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
        #[cfg(target_os = "linux")]
        {
            let foreground = plan.config.panel.foreground_only;
            let p = destination;
            tokio::task::spawn_blocking(move || {
                if foreground {
                    if !p.is_portable() && service::is_enabled() {
                        service::set_enabled(false)?;
                    }
                    service::start_foreground(&p)
                } else {
                    service::set_enabled(true)?;
                    service::start_service(&p)
                }
            })
            .await??;
        }
        #[cfg(windows)]
        {
            let p = destination;
            tokio::task::spawn_blocking(move || service::start_foreground(&p)).await??;
        }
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
