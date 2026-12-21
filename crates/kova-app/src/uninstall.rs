//! The panel reviews a fixed inventory. The independent removal window rebuilds
//! it locally and checks the receipt before stopping or removing anything.
use crate::install::{inspect, linked, private_inventory};
use anyhow::{Context, Result, ensure};
use kova_core::KovaPaths;
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::Sender,
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct Plan {
    pub groups: Vec<(String, u64, Vec<String>)>,
    wipe: bool,
    exe: PathBuf,
    targets: Vec<(PathBuf, bool)>,
    empty_dirs: Vec<PathBuf>,
    startup: Option<String>,
}

fn isolated() -> bool {
    kova_core::paths::Locations::isolated()
}

fn lock_file(paths: &KovaPaths) -> Result<fs::File> {
    fs::create_dir_all(&paths.runtime_dir)?;
    Ok(fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(paths.runtime_dir.join("in-use.lock"))?)
}

pub fn in_use(paths: &KovaPaths) -> Result<fs::File> {
    let file = lock_file(paths)?;
    file.try_lock_shared()
        .context("Kova is being uninstalled")?;
    Ok(file)
}

fn size(path: &Path, meta: &fs::Metadata) -> Result<u64> {
    if linked(meta) {
        return Ok(0);
    }
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut bytes = 0;
    for entry in fs::read_dir(path)? {
        let child = entry?.path();
        match child.symlink_metadata() {
            Ok(m) => bytes += size(&child, &m)?,
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(bytes)
}

impl Plan {
    #[cfg(test)]
    pub(crate) fn sample(groups: Vec<(String, u64, Vec<String>)>) -> Self {
        Self {
            groups,
            wipe: false,
            exe: PathBuf::new(),
            targets: vec![],
            empty_dirs: vec![],
            startup: None,
        }
    }

    fn group(&mut self, title: &str) {
        self.groups.push((title.into(), 0, vec![]));
    }

    fn add(&mut self, path: PathBuf, tree: bool) -> Result<()> {
        if self.targets.iter().any(|(p, _)| p == &path) {
            return Ok(());
        }
        if let Some(meta) = inspect(&path)? {
            ensure!(
                meta.is_dir() == tree,
                "Unexpected file type: {}",
                path.display()
            );
            let (_, bytes, names) = self.groups.last_mut().unwrap();
            *bytes += size(&path, &meta)?;
            names.push(path.display().to_string());
        } else if tree {
            // A newly appeared directory must be reviewed before it can
            // become a recursive deletion target.
            return Ok(());
        }
        // Include optional and transient files (e.g. a SQLite WAL) even if
        // currently absent. The daemon may flush them during shutdown.
        self.targets.push((path, tree));
        Ok(())
    }

    fn profile(&mut self, p: &KovaPaths) -> Result<()> {
        self.group("Settings, saved credentials and logs");
        self.add(p.config_file(), false)?;
        let owned_settings = p.is_portable() || p.config_dir == KovaPaths::platform().config_dir;
        if owned_settings {
            self.add(p.config_file().with_extension("tmp"), false)?;
        }
        #[cfg(windows)]
        self.add(p.state_dir.join("attachments.lock"), false)?;
        for name in [
            "locations.json",
            "muted",
            "aec.conf",
            "daemon.log",
            "setup.log",
            "setup.previous.log",
        ] {
            self.add(p.state_dir.join(name), false)?;
        }
        self.add(p.state_dir.join("updates"), true)?;
        let backups = p.state_dir.join("backups");
        if inspect(&backups)?.is_some() {
            let mut files = vec![];
            for entry in fs::read_dir(&backups)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name
                    .strip_prefix("settings-")
                    .and_then(|s| s.strip_suffix(".zip"))
                    .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
                {
                    files.push(entry.path());
                }
            }
            files.sort();
            for file in files {
                self.add(file, false)?;
            }
            self.empty_dirs.push(backups);
        }
        self.group("Chat, credentials, dictations and voice profile");
        for (path, tree) in private_inventory(p)? {
            self.add(path, tree)?;
        }
        self.group("Speech models and OpenCode runtime");
        self.add(p.data_dir.join("models"), true)?;
        self.add(p.data_dir.join("runtime/opencode"), true)?;
        self.empty_dirs.push(p.data_dir.join("runtime"));
        // A custom settings location may be a shared, user-created directory.
        if owned_settings {
            self.empty_dirs.push(p.config_dir.clone());
        }
        self.empty_dirs
            .extend([p.state_dir.clone(), p.data_dir.clone()]);
        if p.is_portable() {
            let root = p.data_dir.parent().unwrap();
            self.add(root.join("portable"), false)?;
            self.empty_dirs.push(root.to_owned());
        }
        Ok(())
    }

    fn receipt(&self) -> Result<String> {
        // Sizes change while running. Bind the decision to the paths instead.
        let raw = serde_json::to_vec(&(self.wipe, &self.targets, &self.empty_dirs, &self.startup))?;
        Ok(format!(
            "{:?}",
            ring::digest::digest(&ring::digest::SHA256, &raw)
        ))
    }
}

pub fn preview(wipe: bool) -> Result<Plan> {
    if isolated() && wipe {
        ensure!(
            ["CONFIG", "DATA", "STATE", "RUNTIME"]
                .iter()
                .all(|key| env::var_os(format!("KOVA_{key}_DIR")).is_some()),
            "Use a complete isolated profile or remove the directory overrides first."
        );
    }
    let mut exe = env::current_exe()?;
    #[cfg(windows)]
    {
        crate::updates::portable::ensure_current()?;
        let app = crate::install::windows::application(&KovaPaths::resolve())?;
        if app != exe {
            ensure!(crate::updates::digest(&app)? == crate::updates::digest(&exe)?,
                "Open the installed Kova application to uninstall it.");
        }
        exe = app.parent().unwrap().join("kova.exe");
    }
    #[cfg(unix)]
    if !isolated() && !KovaPaths::resolve().is_portable() {
        let installed = kova_core::paths::Locations::installed().bin.join("kova");
        if installed != exe && installed.is_file() {
            ensure!(
                crate::updates::digest(&installed)? == crate::updates::digest(&exe)?,
                "Open the installed Kova application to uninstall it."
            );
            exe = installed;
        }
    }
    inventory(exe, wipe, &KovaPaths::resolve())
}

fn inventory(exe: PathBuf, wipe: bool, p: &KovaPaths) -> Result<Plan> {
    ensure!(
        inspect(&exe)?.is_some_and(|m| m.is_file()),
        "Cannot find the installed Kova executable"
    );
    let mut plan = Plan {
        groups: vec![],
        wipe,
        exe: exe.clone(),
        targets: vec![],
        empty_dirs: vec![],
        startup: None,
    };
    plan.group("Kova app and startup entries");
    plan.add(p.runtime_dir.join("in-use.lock"), false)?;
    plan.add(exe.clone(), false)?;
    #[cfg(windows)]
    windows_package(&mut plan, exe.parent().unwrap())?;
    #[cfg(windows)]
    let mut launcher = None;
    #[cfg(windows)]
    if p.is_portable() {
        let root = p.data_dir.parent().unwrap();
        let receipt = root.join("launcher.json");
        if inspect(&receipt)?.is_some() {
            let (name, hash): (String, String) = serde_json::from_slice(&fs::read(&receipt)?)?;
            ensure!(Path::new(&name).file_name() == Some(name.as_ref())
                && !name.contains(':') && name.to_ascii_lowercase().ends_with(".exe"),
                "Invalid portable launcher name.");
            let stub = root.parent().unwrap().join(name);
            // Removal runs in reverse. Keep the receipt if the launcher is locked.
            plan.add(receipt, false)?;
            if inspect(&stub)?.is_some() && crate::updates::digest(&stub)? == hash {
                plan.add(stub.clone(), false)?;
                launcher = Some(stub);
            }
        }
    } else if !isolated() {
        if let Some(link) = crate::install::windows::shortcut(&exe, false)? {
            plan.add(link, false)?;
        }
    }
    if !isolated() && !p.is_portable() {
        #[cfg(unix)]
        {
            let data = dirs::data_local_dir().context("Missing application folder")?;
            let unit = crate::service::unit_file_path();
            if inspect(&unit)?.is_some() {
                let contents = fs::read_to_string(&unit)?;
                let exec = crate::service::unit_exec(&exe.to_string_lossy());
                ensure!(
                    contents.contains("Description=Kova Voice Assistant")
                        && contents.lines().any(|line| line == exec),
                    "Check the custom Kova service before uninstalling."
                );
                plan.startup = Some(contents);
            }
            for file in [
                unit,
                dirs::config_dir()
                    .context("Missing configuration folder")?
                    .join("autostart/kova.desktop"),
                data.join("applications/kova.desktop"),
                data.join("icons/hicolor/scalable/apps/dev.kova.app.svg"),
            ] {
                plan.add(file, false)?;
            }
        }
        #[cfg(windows)]
        if let Some(command) = crate::service::login_command() {
            ensure!(
                command.eq_ignore_ascii_case(&format!("\"{}\" service start", exe.display())),
                "The Kova login entry points elsewhere. Check Startup Apps and disable the other installation’s login option first."
            );
            plan.startup = Some(command);
            plan.groups[0]
                .2
                .push(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Kova".into());
        }
        if let Some(home) = dirs::home_dir() {
            for name in ["kova-tts", "kova-audio-cues"] {
                let dir = home.join(".agents/skills").join(name);
                let marker = dir.join(".kova-installed");
                let skill = dir.join("SKILL.md");
                if inspect(&marker)?.is_some() {
                    if inspect(&skill)?.is_some() && fs::read(&skill)? == fs::read(&marker)? {
                        plan.add(skill, false)?;
                    }
                    plan.add(marker, false)?;
                    plan.empty_dirs.push(dir);
                }
            }
        }
    }
    plan.add(p.runtime_dir.join("setup.lock"), false)?;
    plan.empty_dirs.push(p.runtime_dir.clone());
    if wipe {
        plan.profile(p)?;
    }
    #[cfg(windows)]
    if let Some(stub) = launcher {
        // Try the waiting setup executable before touching any profile data.
        plan.targets.sort_by_key(|(path, _)| path == &stub);
    }
    for (dir, tree) in &plan.targets {
        ensure!(
            !tree || !exe.starts_with(dir),
            "Move Kova outside {} before uninstalling.",
            dir.display()
        );
    }
    plan.groups.retain(|g| !g.2.is_empty());
    Ok(plan)
}

#[cfg(windows)]
fn windows_package(plan: &mut Plan, root: &Path) -> Result<()> {
    use crate::updates::portable::{DATA, REQUIRED, folder_name};
    let mut folders = vec![root.to_owned()];
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if [".kova-stage-", ".kova-backup-", ".kova-retired-"]
            .iter()
            .any(|prefix| folder_name(&entry.file_name().to_string_lossy(), prefix))
            && inspect(&entry.path())?.is_some_and(|m| m.is_dir())
            && entry.path().join("kova.exe").is_file()
        {
            folders.push(entry.path());
        }
    }
    folders.sort();
    for folder in folders.into_iter().rev() {
        for name in REQUIRED {
            plan.add(folder.join(name), false)?;
        }
        for name in DATA {
            let file = folder.join(name);
            if inspect(&file)?.is_some_and(|m| m.is_file() && m.len() <= 16 << 20) {
                let bytes = fs::read(&file)?;
                if bytes.starts_with(b"# Kova on Windows")
                    || bytes.starts_with(b"# Third-party attribution index: windows")
                    || bytes == include_bytes!("../../../LICENSE")
                {
                    plan.add(file, false)?;
                }
            }
        }
        plan.empty_dirs.push(folder);
    }
    Ok(())
}

pub fn launch(plan: &Plan) -> Result<()> {
    let receipt = plan.receipt()?;
    #[cfg(unix)]
    let helper = env::current_exe()?;
    #[cfg(windows)]
    let temp = tempfile::Builder::new().prefix("KovaRemove-").tempdir()?;
    #[cfg(windows)]
    let helper = {
        // Windows holds the running image and its imports open. Run the
        // progress window from a private copy outside the install directory.
        for name in crate::updates::portable::REQUIRED {
            fs::copy(
                plan.exe.parent().unwrap().join(name),
                temp.path().join(name),
            )?;
        }
        temp.path().join("kova.exe")
    };
    let _child = Command::new(&helper)
        .arg("--finish-uninstall")
        .env_remove("KOVA_SETUP_SOURCE")
        .env("KOVA_REMOVE_EXE", &plan.exe)
        .env("KOVA_REMOVE_RECEIPT", receipt)
        .env("KOVA_REMOVE_MODE", if plan.wipe { "wipe" } else { "keep" })
        .current_dir(env::temp_dir())
        .spawn()
        .context("Cannot open the removal window")?;
    #[cfg(windows)]
    {
        // Hand foreground activation to the window replacing this panel.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(_child.id());
        }
        let _ = temp.keep();
    }
    Ok(())
}

#[cfg(windows)]
fn cleanup_helper() -> Result<()> {
    use std::os::windows::process::CommandExt;
    let exe = env::current_exe()?;
    let dir = exe.parent().unwrap();
    ensure!(
        dir.parent() == Some(env::temp_dir().as_path())
            && crate::updates::portable::folder_name(
                &dir.file_name().unwrap().to_string_lossy(),
                "KovaRemove-"
            ),
        "Unexpected removal directory"
    );
    // Only fixed package filenames, no recursive deletion or shell interpolation.
    let shell = PathBuf::from(env::var_os("SystemRoot").context("Missing Windows directory")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    Command::new(shell)
        .creation_flags(0x08000000)
        .env("KOVA_HELPER_PID", std::process::id().to_string())
        .env("KOVA_HELPER_DIR", dir)
        .env(
            "KOVA_HELPER_FILES",
            crate::updates::portable::REQUIRED.join(";"),
        )
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"
            Wait-Process -Id $env:KOVA_HELPER_PID -ErrorAction SilentlyContinue
            foreach ($name in $env:KOVA_HELPER_FILES.Split(';')) {
                [IO.File]::Delete([IO.Path]::Combine($env:KOVA_HELPER_DIR,$name))
            }
            [IO.Directory]::Delete($env:KOVA_HELPER_DIR)
        "#,
        ])
        .spawn()?;
    Ok(())
}

pub fn finish() -> Result<()> {
    let wipe = env::var("KOVA_REMOVE_MODE")? == "wipe";
    let receipt = env::var("KOVA_REMOVE_RECEIPT")?;
    let exe = PathBuf::from(env::var_os("KOVA_REMOVE_EXE").context("Missing installed path")?);
    crate::removal_window::run(wipe, move |progress| {
        #[cfg(windows)]
        cleanup_helper()?;
        let p = KovaPaths::for_executable(&exe)
            .filter(KovaPaths::is_portable).unwrap_or_else(KovaPaths::resolve);
        let plan = inventory(exe, wipe, &p)?;
        ensure!(
            plan.receipt()? == receipt,
            "Installation changed. Reopen Kova and review the files again."
        );
        ensure!(
            crate::updates::digest(&plan.exe)? == crate::updates::digest(&env::current_exe()?)?,
            "Kova changed during uninstall. Reopen the installed app."
        );
        let _ = progress.send((10, "Stopping background processes…".into()));
        if plan.startup.is_some() {
            crate::service::stop_service(&p)?;
        } else {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(5), async {
                    if crate::ipc::is_daemon_running(&p).await {
                        let _ =
                            crate::ipc::send_request(&p, &kova_core::ControlRequest::Quit).await;
                    }
                })
                .await;
            });
        }
        let lock = lock_file(&p)?;
        for _ in 0..150 {
            if lock.try_lock().is_ok() {
                ensure!(
                    !p.control_socket().exists(),
                    "Kova is still running. Close it and try again."
                );
                // An update or settings change can finish while the daemon exits.
                let plan = inventory(plan.exe.clone(), wipe, &p)?;
                ensure!(
                    plan.receipt()? == receipt
                        && crate::updates::digest(&plan.exe)?
                            == crate::updates::digest(&env::current_exe()?)?,
                    "Installation changed during shutdown. Reopen Kova and review again."
                );
                if plan.startup.is_some() {
                    crate::service::uninstall_unit(&p)?;
                }
                remove(&plan, &progress)?;
                drop(lock);
                return prune(&plan);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        anyhow::bail!("Close all other Kova windows and try again.")
    })
}

fn remove(plan: &Plan, progress: &Sender<(u8, String)>) -> Result<()> {
    let total = plan.targets.len();
    for (i, (path, tree)) in plan.targets.iter().rev().enumerate() {
        let Some(meta) = inspect(path)? else { continue };
        ensure!(
            meta.is_dir() == *tree,
            "Changed file type: {}",
            path.display()
        );
        let _ = progress.send((
            (20 + i * 78 / total) as u8,
            format!("Removing {}…", path.file_name().unwrap().to_string_lossy()),
        ));
        if *tree {
            fs::remove_dir_all(path)
        } else if cfg!(windows) && i == 0 && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
            let mut result = fs::remove_file(path);
            for _ in 0..50 {
                if !matches!(result.as_ref().err().and_then(|e| e.raw_os_error()), Some(5 | 32)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
                result = fs::remove_file(path);
            }
            result
        } else {
            fs::remove_file(path)
        }
        .with_context(|| {
            format!(
                "Cannot remove {}. Close any programs using it and try again.",
                path.display()
            )
        })?;
    }
    Ok(())
}

fn prune(plan: &Plan) -> Result<()> {
    for dir in &plan.empty_dirs {
        if inspect(dir)?.is_none() {
            continue;
        }
        match fs::remove_dir(dir) {
            Ok(()) => (),
            Err(e) if matches!(e.kind(), ErrorKind::DirectoryNotEmpty | ErrorKind::NotFound) => (),
            Err(e) => return Err(e).with_context(|| format!("Cannot remove {}", dir.display())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn portable_launcher_and_package_removal() -> anyhow::Result<()> {
        use super::*;
        for (wipe, replaced) in [(false, false), (true, false), (true, true)] {
            let temp = tempfile::tempdir()?;
            let p = KovaPaths::beside(temp.path());
            crate::install::activate_portable(&p)?;
            let root = temp.path().join("KovaData");
            let app = root.join("app");
            fs::create_dir(&app)?;
            for name in crate::updates::portable::REQUIRED {
                fs::write(app.join(name), "test package")?;
            }
            let stub = temp.path().join("Download.exe");
            fs::write(&stub, "launcher")?;
            fs::write(root.join("launcher.json"), serde_json::to_vec(&("Download.exe", crate::updates::digest(&stub)?))?)?;
            if replaced {
                fs::write(&stub, "different application")?;
            }
            fs::create_dir_all(&p.config_dir)?;
            fs::write(p.config_file(), "settings")?;
            let exe = app.join("kova.exe");
            let resolved = KovaPaths::for_executable(&exe).unwrap();
            assert_eq!(resolved.config_dir, p.config_dir);
            let plan = inventory(exe, wipe, &resolved)?;
            assert!(plan.targets.iter().all(|(path, _)| path.starts_with(temp.path())));
            remove(&plan, &std::sync::mpsc::channel().0)?;
            prune(&plan)?;
            assert_eq!(stub.exists(), replaced);
            assert!(!app.exists());
            assert_eq!(p.config_file().exists(), !wipe);
            assert_eq!(p.is_portable(), !wipe);
        }
        Ok(())
    }
    use super::*;

    fn fixture(root: &Path) -> Result<(Plan, KovaPaths)> {
        let p = KovaPaths::beside(root);
        for dir in [&p.config_dir, &p.runtime_dir, &p.state_dir, &p.data_dir] {
            fs::create_dir_all(dir)?;
        }
        fs::write(root.join("KovaData/portable"), "Kova v1\n")?;
        fs::write(p.config_file(), "settings")?;
        fs::write(p.chat_log(), "history")?;
        fs::create_dir_all(p.models_dir())?;
        fs::write(p.models_dir().join("model"), "weights")?;
        let exe = root.join("kova");
        fs::write(&exe, "binary")?;
        let mut plan = Plan {
            groups: vec![],
            wipe: false,
            exe: exe.clone(),
            targets: vec![],
            empty_dirs: vec![],
            startup: None,
        };
        plan.group("Application");
        plan.add(exe, false)?;
        Ok((plan, p))
    }

    #[test]
    fn keep_removes_only_app() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (plan, p) = fixture(root.path())?;
        remove(&plan, &std::sync::mpsc::channel().0)?;
        assert!(!plan.exe.exists());
        assert!(p.config_file().exists() && p.models_dir().exists() && p.chat_log().exists());
        Ok(())
    }

    #[test]
    fn wipe_preserves_exports_and_unrelated_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (mut plan, p) = fixture(root.path())?;
        let exports = p.state_dir.join("backups");
        fs::create_dir_all(&exports)?;
        fs::write(exports.join("settings-a1b2c3.zip"), "automatic")?;
        fs::write(exports.join("Kova-backup.zip"), "export")?;
        fs::write(p.config_dir.join("unrelated"), "keep")?;
        fs::write(p.state_dir.join("attachments.124.tmp"), "private")?;
        fs::write(p.state_dir.join("attachments.notes.tmp"), "keep")?;
        let before = plan.receipt()?;
        plan.wipe = true;
        plan.profile(&p)?;
        assert_ne!(before, plan.receipt()?);
        assert!(plan.groups.iter().any(|g| g.1 >= 7));
        remove(&plan, &std::sync::mpsc::channel().0)?;
        prune(&plan)?;
        assert!(!p.config_file().exists() && !p.chat_log().exists() && !p.models_dir().exists());
        assert!(!exports.join("settings-a1b2c3.zip").exists());
        assert!(!p.state_dir.join("attachments.124.tmp").exists());
        assert!(p.state_dir.join("attachments.notes.tmp").exists());
        assert!(
            exports.join("Kova-backup.zip").exists() && p.config_dir.join("unrelated").exists()
        );
        Ok(())
    }

    #[test]
    fn wipe_uses_shared_inventory_and_keeps_workspaces() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (mut plan, p) = fixture(root.path())?;
        let write = |path: &Path, body: &str| -> Result<()> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, body)?;
            Ok(())
        };
        let removed = [
            p.state_dir.join("worker-turns-v1.json"),
            p.state_dir.join("support/1/.kova-support-session"),
            p.state_dir.join("support/1/wake-replay/1.wav"),
            p.state_dir.join("wake-replay/1.wav"),
            p.state_dir.join("attachments.456.tmp"),
            p.state_dir.join("working-memory.sqlite3-journal"),
            p.data_dir.join("managed/config/opencode/opencode.json"),
            p.data_dir.join("managed/data/opencode/opencode.db"),
            p.data_dir.join("managed/state/opencode/state.json"),
            p.data_dir.join("runtime/opencode/current"),
        ];
        for path in &removed {
            write(path, "private")?;
        }
        let assistant_config = p.data_dir.join("assistant/opencode.json");
        let managed_config = p.data_dir.join("managed/assistant/opencode.json");
        write(&assistant_config, "edited assistant config")?;
        write(&managed_config, "edited managed config")?;
        let kept = [
            assistant_config.clone(),
            p.data_dir
                .join("assistant/.opencode/skills/kova-projects/SKILL.md"),
            p.data_dir
                .join("assistant/.opencode/skills/kova-projects/user-note.txt"),
            p.data_dir
                .join("assistant/.opencode/skills/personal/my-skill/SKILL.md"),
            managed_config.clone(),
            p.data_dir
                .join("managed/assistant/.opencode/skills/kova-projects/user-note.txt"),
            p.data_dir
                .join("managed/assistant/.opencode/skills/personal/managed-skill/SKILL.md"),
            p.state_dir.join("backups/Kova-backup.zip"),
            root.path().join("Projects/external/README.md"),
            root.path().join("shared-opencode/opencode.json"),
        ];
        for path in &kept {
            if path != &assistant_config && path != &managed_config {
                write(path, "keep")?;
            }
        }
        plan.wipe = true;
        plan.profile(&p)?;
        remove(&plan, &std::sync::mpsc::channel().0)?;
        prune(&plan)?;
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
        assert!(p.data_dir.join("assistant").is_dir());
        assert!(p.data_dir.join("managed/assistant").is_dir());
        assert!(!p.data_dir.join("runtime/opencode").exists());
        Ok(())
    }

    #[test]
    fn another_window_blocks_removal() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (_, p) = fixture(root.path())?;
        let panel = in_use(&p)?;
        let lock = lock_file(&p)?;
        assert!(lock.try_lock().is_err());
        drop(panel);
        lock.try_lock()?;
        assert!(in_use(&p).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linux_custom_locations_and_launchers() -> Result<()> {
        // No environment mutation in the parallel test runner. The child
        // sees only the temporary XDG roots and a disposable fake executable.
        if env::var_os("KOVA_UNINSTALL_TEST_HOME").is_none() {
            let home = tempfile::tempdir()?;
            let status = Command::new(env::current_exe()?)
                .args([
                    "--exact",
                    "uninstall::tests::linux_custom_locations_and_launchers",
                ])
                .env_clear()
                .env("HOME", home.path())
                .env("XDG_RUNTIME_DIR", home.path())
                .env("KOVA_UNINSTALL_TEST_HOME", home.path())
                .status()?;
            ensure!(status.success());
            return Ok(());
        }
        let home = dirs::home_dir().unwrap();
        ensure!(
            home == PathBuf::from(env::var_os("KOVA_UNINSTALL_TEST_HOME").unwrap())
                && home.starts_with(env::temp_dir())
                && home.read_dir()?.next().is_none()
        );
        let locations = kova_core::paths::Locations {
            bin: home.join("custom bin"),
            settings: home.join("settings"),
            chat: home.join("chat"),
        };
        let file = kova_core::paths::Locations::file();
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(&file, serde_json::to_vec(&locations)?)?;
        let p = KovaPaths::resolve();
        let exe = locations.bin.join("kova");
        let launcher = home.join(".local/share/applications/kova.desktop");
        let skill = home.join(".agents/skills/kova-tts/SKILL.md");
        let files = [
            exe.clone(),
            crate::service::unit_file_path(),
            launcher,
            p.config_file(),
            p.chat_log(),
            skill.with_file_name(".kova-installed"),
        ];
        for f in &files {
            fs::create_dir_all(f.parent().unwrap())?;
            fs::write(f, "original")?;
        }
        fs::write(&skill, "edited")?;
        assert!(inventory(exe.clone(), true, &p).is_err());
        let exec = crate::service::unit_exec(&exe.to_string_lossy());
        fs::write(
            crate::service::unit_file_path(),
            format!("Description=Kova Voice Assistant\n{exec}\n"),
        )?;
        let plan = inventory(exe, true, &p)?;
        assert!(plan.startup.is_some());
        remove(&plan, &std::sync::mpsc::channel().0)?;
        prune(&plan)?;
        assert!(files.iter().all(|f| !f.exists()));
        assert!(skill.exists() && locations.settings.exists() && !file.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn redirected_directory_after_review_aborts_deletion() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (mut plan, p) = fixture(root.path())?;
        plan.profile(&p)?;
        let outside = root.path().join("outside");
        fs::rename(&p.data_dir, &outside)?;
        std::os::unix::fs::symlink(&outside, &p.data_dir)?;
        assert!(remove(&plan, &std::sync::mpsc::channel().0).is_err());
        assert!(outside.join("models/model").is_file());
        Ok(())
    }
}
