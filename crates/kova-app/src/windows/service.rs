//! Run in the interactive user's session so audio and the desktop stay available.
use anyhow::{Context, Result, bail};
use kova_core::{ControlRequest, KovaPaths};
use std::{
    fs::File,
    io::{BufRead, BufReader},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    time::Duration,
};
use windows_registry::CURRENT_USER;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE: &str = "Kova";

pub fn keep_running_after_close(config: &kova_core::KovaConfig) -> bool {
    !config.panel.setup_pending && !config.panel.foreground_only && config.autostart
}

#[test]
fn windows_setup_owns_daemon_until_background_confirmed() {
    let mut config = kova_core::KovaConfig::default();
    for pending in [false, true] {
        for window in [false, true] {
            for enabled in [false, true] {
                config.panel.setup_pending = pending;
                config.panel.foreground_only = window;
                config.autostart = enabled;
                assert_eq!(
                    keep_running_after_close(&config),
                    (pending, window, enabled) == (false, false, true)
                );
            }
        }
    }
}

pub fn is_enabled() -> bool {
    !KovaPaths::resolve().is_portable() && !kova_core::paths::Locations::isolated() && login_command().is_some()
}

pub fn login_command() -> Option<String> {
    CURRENT_USER
        .open(RUN)
        .and_then(|key| key.get_string(VALUE))
        .ok()
}

pub fn restore_login(command: Option<String>) -> Result<()> {
    if KovaPaths::resolve().is_portable() || kova_core::paths::Locations::isolated() {
        return Ok(());
    }
    match command {
        Some(command) => CURRENT_USER.create(RUN)?.set_string(VALUE, command)?,
        None => set_enabled(false)?,
    }
    Ok(())
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    if KovaPaths::resolve().is_portable() || kova_core::paths::Locations::isolated() {
        return Ok(());
    }
    if enabled {
        let exe = crate::install::windows::application(&KovaPaths::resolve())?;
        let command = format!(
            "\"{}\" service start",
            exe.to_str().context("invalid executable path")?
        );
        if command.encode_utf16().count() > 260 {
            bail!("Kova's login command exceeds the Windows Run key limit");
        }
        CURRENT_USER.create(RUN)?.set_string(VALUE, command)?;
    } else if is_enabled() {
        CURRENT_USER.create(RUN)?.remove_value(VALUE)?;
    }
    Ok(())
}

pub fn uninstall_unit(paths: &KovaPaths) -> Result<()> {
    set_enabled(false)?;
    stop_service(paths)
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

pub fn start_service(paths: &KovaPaths) -> Result<()> {
    anyhow::ensure!(
        !kova_core::KovaConfig::load(paths)?.panel.setup_pending,
        "Open Kova to finish setup first."
    );
    start(paths, false)
}

// Setup also uses this pipe until the user confirms background startup.
pub fn start_foreground(paths: &KovaPaths) -> Result<()> {
    start(paths, true)
}

fn start(paths: &KovaPaths, window_owned: bool) -> Result<()> {
    let rt = runtime()?;
    let running = || rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), crate::ipc::is_daemon_running(paths))
            .await
            .context("Kova did not respond")
    });
    if running()? {
        anyhow::ensure!(!window_owned, "Another Kova window is already running.");
        return Ok(());
    }
    std::fs::create_dir_all(&paths.state_dir)?;
    let log = File::options()
        .create(true)
        .append(true)
        .open(paths.state_dir.join("daemon.log"))?;
    let mut command = Command::new(crate::install::windows::application(paths)?);
    command.env_remove("KOVA_SETUP_SOURCE");
    if window_owned {
        command.env("KOVA_WINDOW_PIPE", "1").stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command
        .arg("daemon")
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if running().unwrap_or(false) {
            let pid = std::fs::read_to_string(paths.control_socket())
                .ok().and_then(|value| value.parse::<u32>().ok());
            if pid != Some(child.id()) {
                child.kill()?;
                child.wait()?;
                bail!("Another Kova instance started. Close it and try again.");
            }
            if window_owned {
                let pipe = child.stdin.take().context("Missing window lifetime pipe")?;
                std::thread::spawn(move || {
                    let _pipe = pipe;
                    let _ = child.wait();
                });
            }
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            bail!("Kova stopped during startup ({status}). Check that you extracted the entire ZIP.");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    child.kill()?;
    child.wait()?;
    bail!("Kova took too long to start. Close it and try again.")
}

pub fn stop_service(paths: &KovaPaths) -> Result<()> {
    let rt = runtime()?;
    if !rt.block_on(crate::ipc::is_daemon_running(paths)) {
        return Ok(());
    }
    rt.block_on(crate::ipc::send_request(paths, &ControlRequest::Quit))?;
    for _ in 0..100 {
        if !paths.control_socket().exists() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("daemon is still shutting down")
}

pub fn restart_service(paths: &KovaPaths) -> Result<()> {
    stop_service(paths)?;
    start_service(paths)
}

pub fn print_status(paths: &KovaPaths) -> Result<()> {
    println!(
        "Running: {}\nStart at login: {}",
        runtime()?.block_on(crate::ipc::is_daemon_running(paths)),
        is_enabled()
    );
    Ok(())
}

fn read_tail(
    reader: &mut impl BufRead,
    lines: usize,
) -> Result<std::collections::VecDeque<String>> {
    let mut recent = std::collections::VecDeque::new();
    for line in reader.lines() {
        recent.push_back(line?);
        if recent.len() > lines {
            recent.pop_front();
        }
    }
    Ok(recent)
}

fn log_reader() -> Result<BufReader<File>> {
    Ok(BufReader::new(File::open(
        KovaPaths::resolve().state_dir.join("daemon.log"),
    )?))
}

#[cfg(feature = "ui")]
pub fn recent_logs(lines: usize) -> Result<std::collections::VecDeque<String>> {
    read_tail(&mut log_reader()?, lines)
}

pub fn tail_logs(follow: bool, lines: usize) -> Result<()> {
    let mut reader = log_reader()?;
    for line in read_tail(&mut reader, lines)? {
        println!("{line}");
    }
    while follow {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            std::thread::sleep(Duration::from_millis(200));
        } else {
            print!("{line}");
        }
    }
    Ok(())
}
