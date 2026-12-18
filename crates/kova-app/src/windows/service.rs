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

pub fn is_enabled() -> bool {
    CURRENT_USER
        .open(RUN)
        .and_then(|key| key.get_string(VALUE))
        .is_ok()
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    let key = CURRENT_USER.create(RUN)?;
    if enabled {
        let exe = std::env::current_exe()?;
        let command = format!(
            "\"{}\" service start",
            exe.to_str().context("invalid executable path")?
        );
        if command.encode_utf16().count() > 260 {
            bail!("Kova's login command exceeds the Windows Run key limit");
        }
        key.set_string(VALUE, command)?;
    } else if is_enabled() {
        key.remove_value(VALUE)?;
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
    let rt = runtime()?;
    if rt.block_on(crate::ipc::is_daemon_running(paths)) {
        return Ok(());
    }
    std::fs::create_dir_all(&paths.state_dir)?;
    let log = File::options()
        .create(true)
        .append(true)
        .open(paths.state_dir.join("daemon.log"))?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("daemon")
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    for _ in 0..150 {
        if rt.block_on(crate::ipc::is_daemon_running(paths)) {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            bail!("Kova stopped during startup ({status}). Check that you extracted the entire ZIP.");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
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
