use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use kova_core::{ControlRequest, KovaConfig, KovaPaths};

const UNIT_NAME: &str = "kova.service";

pub fn unit_file_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("systemd/user")
        .join(UNIT_NAME)
}

fn legacy_autostart_file() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("autostart/kova.desktop")
}

fn resolve_kova_binary() -> String {
    if !KovaPaths::resolve().is_portable() {
        let installed = kova_core::paths::Locations::installed().bin.join("kova");
        if installed.is_file() {
            return installed.to_string_lossy().into_owned();
        }
    }
    crate::install::installer_binary()
        .ok()
        .and_then(|p| p.to_str().map(ToString::to_string))
        .unwrap_or_else(|| "kova".to_string())
}

pub(crate) fn unit_exec(exe: &str) -> String {
    let exe = exe
        .replace('%', "%%")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("ExecStart=\"{exe}\" daemon")
}

fn unit_contents() -> String {
    let exec = unit_exec(&resolve_kova_binary());
    format!(
        "[Unit]\n\
         Description=Kova Voice Assistant & OpenCode Orchestrator\n\
         After=graphical-session.target pipewire.service wireplumber.service\n\
         Wants=pipewire.service\n\
         \n\
         [Service]\n\
         Type=simple\n\
         {exec}\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         Environment=RUST_LOG=info\n\
         \n\
         [Install]\n\
         WantedBy=graphical-session.target\n"
    )
}

fn has_systemd_user() -> bool {
    if KovaPaths::resolve().is_portable() {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_systemctl(args: &[&str]) -> Result<String> {
    let out = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .with_context(|| format!("failed to run systemctl --user {}", args.join(" ")))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        bail!("systemctl --user {} failed: {msg}", args.join(" "));
    }
    Ok(stdout)
}

pub fn install_unit() -> Result<PathBuf> {
    anyhow::ensure!(
        !KovaPaths::resolve().is_portable(),
        "Portable Kova runs only while open."
    );
    let path = unit_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Remove legacy XDG autostart desktop file if present so systemd is the single manager.
    let legacy = legacy_autostart_file();
    if legacy.exists() {
        let _ = fs::remove_file(legacy);
    }
    fs::write(&path, unit_contents())
        .with_context(|| format!("failed to write {}", path.display()))?;
    if has_systemd_user() {
        run_systemctl(&["daemon-reload"])?;
    }
    Ok(path)
}

pub fn uninstall_unit(paths: &KovaPaths) -> Result<()> {
    let _ = stop_service(paths);
    if has_systemd_user() {
        let _ = run_systemctl(&["disable", UNIT_NAME]);
    }
    let path = unit_file_path();
    if path.exists() {
        fs::remove_file(&path)?;
    }
    if has_systemd_user() {
        let _ = run_systemctl(&["daemon-reload"]);
    }
    Ok(())
}

pub fn is_enabled() -> bool {
    if !has_systemd_user() {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "is-enabled", "--quiet", UNIT_NAME])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn is_active() -> bool {
    if !has_systemd_user() {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", UNIT_NAME])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    if KovaPaths::resolve().is_portable() {
        if enabled {
            bail!("Portable Kova runs only while open.");
        }
        return Ok(());
    }
    if !has_systemd_user() {
        if enabled {
            bail!("systemd --user is not available in this session");
        }
        return Ok(());
    }
    if enabled {
        install_unit()?;
        run_systemctl(&["enable", UNIT_NAME])?;
    } else if unit_file_path().exists() && is_enabled() {
        run_systemctl(&["disable", UNIT_NAME])?;
    }
    Ok(())
}

pub fn login_snapshot() -> bool {
    is_enabled()
}

pub fn restore_login(previous: bool) -> Result<()> {
    set_enabled(previous)
}

// Only this window owns the write end. Even a crashed UI closes it.
#[cfg(target_os = "linux")]
pub fn start_foreground(paths: &KovaPaths) -> Result<()> {
    let child = Command::new(resolve_kova_binary())
        .arg("daemon")
        .env("KOVA_WINDOW_PIPE", "1")
        .stdin(Stdio::piped())
        .spawn()?;
    crate::install::own_window_daemon(child)?;
    wait_for_ready(paths);
    anyhow::ensure!(daemon_running_sync(paths), "Could not start Kova");
    Ok(())
}

pub fn start_service(paths: &KovaPaths) -> Result<()> {
    anyhow::ensure!(!paths.is_portable(), "Portable Kova runs only while open.");
    anyhow::ensure!(
        !KovaConfig::load(paths)?.panel.setup_pending,
        "Open Kova to finish setup first."
    );
    if has_systemd_user() {
        install_unit()?;
        // If an unmanaged daemon was started manually outside systemd, quit it cleanly first.
        if !is_active() && daemon_running_sync(paths) {
            let _ = quit_via_ipc_sync(paths);
            wait_for_stop(paths);
        }
        run_systemctl(&["start", UNIT_NAME])?;
        wait_for_ready(paths);
        return Ok(());
    }

    if !daemon_running_sync(paths) {
        let exe = resolve_kova_binary();
        Command::new(exe)
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        wait_for_ready(paths);
    }
    Ok(())
}

pub fn stop_service(paths: &KovaPaths) -> Result<()> {
    if has_systemd_user() && unit_file_path().exists() {
        let _ = run_systemctl(&["stop", UNIT_NAME]);
    }
    if daemon_running_sync(paths) {
        let _ = quit_via_ipc_sync(paths);
        wait_for_stop(paths);
    }
    Ok(())
}

pub fn restart_service(paths: &KovaPaths) -> Result<()> {
    anyhow::ensure!(!paths.is_portable(), "Portable Kova runs only while open.");
    anyhow::ensure!(
        !KovaConfig::load(paths)?.panel.setup_pending,
        "Open Kova to finish setup first."
    );
    if has_systemd_user() {
        install_unit()?;
        // If an unmanaged daemon is holding the socket, quit it before systemd starts the unit.
        if !is_active() && daemon_running_sync(paths) {
            let _ = quit_via_ipc_sync(paths);
            wait_for_stop(paths);
        }
        run_systemctl(&["restart", UNIT_NAME])?;
        wait_for_ready(paths);
        return Ok(());
    }

    stop_service(paths)?;
    start_service(paths)
}

pub fn print_status(paths: &KovaPaths) -> Result<()> {
    let unit_path = unit_file_path();
    let installed = unit_path.exists();
    let systemd = has_systemd_user();
    let enabled = if systemd { is_enabled() } else { false };
    let active = if systemd { is_active() } else { false };
    let ipc_up = daemon_running_sync(paths);

    println!("Unit:       {} ({})", UNIT_NAME, if installed { "installed" } else { "not installed" });
    if systemd {
        println!("Autostart:  {}", if enabled { "enabled" } else { "disabled" });
        println!("Service:    {}", if active { "active (running)" } else { "inactive" });
    } else {
        println!("Systemd:    unavailable");
    }
    println!("Daemon IPC: {}", if ipc_up { "reachable" } else { "stopped" });
    Ok(())
}

pub fn tail_logs(follow: bool, lines: usize) -> Result<()> {
    let mut cmd = Command::new("journalctl");
    cmd.args(["--user", "-u", UNIT_NAME, "-n", &lines.to_string(), "--no-pager"]);
    if follow {
        cmd.arg("-f");
    }
    let status = cmd.status().context("failed to run journalctl")?;
    if !status.success() {
        bail!("journalctl exited with status {status}");
    }
    Ok(())
}

fn daemon_running_sync(paths: &KovaPaths) -> bool {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    rt.block_on(crate::ipc::is_daemon_running(paths))
}

fn quit_via_ipc_sync(paths: &KovaPaths) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let _ = rt.block_on(crate::ipc::send_request(paths, &ControlRequest::Quit))?;
    Ok(())
}

fn wait_for_ready(paths: &KovaPaths) {
    for _ in 0..40 {
        if daemon_running_sync(paths) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_stop(paths: &KovaPaths) {
    for _ in 0..30 {
        if !daemon_running_sync(paths) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn start_service_rejects_pending_setup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let paths = KovaPaths {
        config_dir: tmp.path().join("config"),
        state_dir: tmp.path().join("state"),
        data_dir: tmp.path().join("data"),
        runtime_dir: tmp.path().join("runtime"),
    };
    let mut config = KovaConfig::default();
    config.ambient.dataset_dir = tmp.path().join("datasets");
    config.panel.setup_pending = true;
    config.save(&paths)?;
    let error = start_service(&paths).unwrap_err().to_string();
    assert!(error.contains("finish setup"), "{error}");
    Ok(())
}
