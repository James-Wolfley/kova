#![cfg_attr(all(windows, feature = "ui", not(test)), windows_subsystem = "windows")]

mod brain_project;
mod context_capture;
mod daemon;
mod diagnostics;
mod support_archive;
mod support_report;
mod dictation_output;
mod dataset;
mod gatekeeper;
mod ipc;
mod mcp;
mod memory;
mod model_manager;
#[cfg_attr(windows, path = "windows/service.rs")]
mod service;
#[cfg(all(windows, feature = "ui"))]
#[path = "windows/icon.rs"]
mod icon;
mod tts_cli;
mod voice_preview;
#[cfg(any(target_os = "linux", windows))]
mod updates;

#[cfg(feature = "ui")]
mod overlay;
#[cfg(feature = "ui")]
mod tray;
#[cfg(feature = "ui")]
mod ui;
#[cfg(feature = "ui")]
mod uninstall;
#[cfg(feature = "ui")]
mod removal_window;
mod local_opencode;

use anyhow::Result;
use clap::{Parser, Subcommand};
use kova_core::{ControlRequest, ControlResponse, KovaPaths, OutputMode, VoicePhase};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "kova",
    version,
    about = "Always-on voice assistant and OpenCode orchestrator"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[cfg(bundled_licenses)]
    /// Print the license and third-party notices included in this download.
    Licenses,
    #[cfg(any(target_os = "linux", windows))]
    /// Check, install or roll back signed Kova releases.
    Update {
        #[command(subcommand)]
        action: updates::Action,
    },
    /// Discover installed voices and render speech to WAV without playback.
    Tts(tts_cli::Tts),
    /// Transcribe a WAV file locally using the selected input model.
    Transcribe { wav: std::path::PathBuf },
    /// Run the background voice/MCP/IPC/tray daemon in the foreground.
    Daemon,
    /// Manage the Kova background user service (start, stop, restart, enable, disable, status, logs).
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Open the Rune Control Panel window attached to the running daemon.
    Ui {
        /// Extra arguments passed through to Rune (e.g. `--snap`, `--scene`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rune_args: Vec<String>,
    },
    /// Open the compact standalone Kova Chat window (no Control Panel chrome).
    Chat {
        /// Extra arguments passed through to Rune (e.g. `--snap`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rune_args: Vec<String>,
    },
    /// Run the transparent click-through HUD overlay attached to the running daemon.
    Overlay,
    /// Control or inspect the running Kova daemon (for Waybar, keybinds, scripts).
    Ctl {
        #[command(subcommand)]
        action: CtlAction,
    },
}

#[derive(Subcommand)]
enum ServiceAction {
    /// Start the Kova background service.
    Start,
    /// Stop the Kova background service.
    Stop,
    /// Restart the Kova background service.
    Restart,
    /// Enable starting Kova automatically at login.
    Enable,
    /// Disable starting Kova automatically at login.
    Disable,
    /// Show background service status.
    Status,
    /// Install or refresh per-user startup settings.
    #[cfg(unix)]
    Install,
    /// Stop the daemon and remove per-user startup settings.
    Uninstall,
    /// View background daemon logs.
    Logs {
        /// Follow log output live.
        #[arg(short, long)]
        follow: bool,
        /// Number of recent lines to show.
        #[arg(short = 'n', long, default_value_t = 80)]
        lines: usize,
    },
}

#[derive(Subcommand)]
enum CtlAction {
    Dictate,
    DictateRaw,
    DictateCancel,
    CopyLast,
    ReadClipboard,
    /// Print daemon status (`--json` or `--waybar` for Waybar custom modules).
    Status {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        waybar: bool,
    },
    /// Trigger one-shot command capture right now (useful for a compositor hotkey).
    ListenNow,
    ToggleMute,
    NewConversation,
    /// Mute the microphone (closes capture stream) and stop active speech.
    Mute,
    /// Unmute the microphone.
    Unmute,
    /// Pause wake-word listening.
    Pause,
    /// Resume wake-word listening.
    Resume,
    /// Speak a test phrase through Kova's TTS engine.
    Speak { text: String },
    /// Stop active speech and interrupt Kova's current Brain turn.
    Stop,
    /// Switch output mode (`voice` / `chat` / `both`).
    Output { mode: String },
    /// Control the transparent HUD overlay (`toggle` / `show` / `hide`) for compositor keybinds.
    Overlay {
        #[command(subcommand)]
        action: OverlayCtlAction,
    },
    /// Send a text turn directly to Kova's OpenCode Brain.
    Say {
        text: String,
        #[arg(long)]
        screen: bool,
        #[arg(long)]
        clipboard: bool,
        #[arg(long = "file")]
        files: Vec<String>,
    },
    /// Unload local voice/TTS models to free VRAM without quitting.
    Unload,
    /// Reload local voice/TTS models.
    Reload,
    /// Stop the running Kova daemon cleanly.
    Quit,
}

#[derive(Subcommand)]
enum OverlayCtlAction {
    /// Toggle pinned HUD overlay visibility (stays visible until toggled off).
    Toggle,
    /// Pin the HUD overlay visible indefinitely until hidden or toggled off.
    Show,
    /// Unpin and hide the HUD overlay.
    Hide,
}

mod install;

fn main() -> Result<()> {
    #[cfg(feature = "ui")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--finish-uninstall")) {
        return uninstall::finish();
    }
    #[cfg(all(windows, feature = "ui"))]
    {
        use windows_sys::Win32::System::Console::*;
        // Explorer launches must never create a console. Preserve redirected
        // handles for automation and reuse the caller's console for CLI tools.
        if std::env::args_os().len() > 1 {
            unsafe {
                if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
                    AttachConsole(ATTACH_PARENT_PROCESS);
                }
            }
        }
    }
    #[cfg(windows)]
    updates::remember_executable();
    let cli = Cli::parse();
    let rendering = matches!(cli.command, Some(Command::Tts(_) | Command::Transcribe { .. }));
    tracing_subscriber::fmt()
        .with_writer(move || -> Box<dyn std::io::Write> {
            if rendering { Box::new(std::io::stderr()) } else { Box::new(diagnostics::LogWriter) }
        })
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let paths = KovaPaths::resolve();
    #[cfg(feature = "ui")]
    let _in_use = match &cli.command {
        None | Some(Command::Daemon | Command::Overlay | Command::Chat { .. }
            | Command::Ui { .. } | Command::Update { .. }) => Some(uninstall::in_use(&paths)?),
        _ => None,
    };

    match cli.command {
        #[cfg(bundled_licenses)]
        Some(Command::Licenses) => {
            use std::io::Write;
            let mut out = std::io::stdout().lock();
            out.write_all(include_bytes!("../../../LICENSE"))?;
            out.write_all(b"\n")?;
            out.write_all(include_bytes!(env!("KOVA_LINUX_NOTICES")))?;
            Ok(())
        }
        #[cfg(any(target_os = "linux", windows))]
        Some(Command::Update { action }) => {
            println!("{}", updates::run(&paths, action)?);
            Ok(())
        }
        Some(Command::Tts(tts)) => tts.run(&paths),
        Some(Command::Transcribe { wav }) => transcribe(&paths, &wav),
        None => {
            if install::installer_entry(&paths)
                || kova_core::KovaConfig::load(&paths)?.panel.setup_pending
            {
                return launch_ui(paths);
            }
            if let Err(error) = ensure_daemon_started(&paths) {
                #[cfg(windows)]
                unsafe {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
                    MessageBoxW(
                        std::ptr::null_mut(),
                        windows_sys::w!("Kova couldn't start. Check that the application and data folders are writable, then try again."),
                        windows_sys::w!("Kova"),
                        MB_ICONERROR,
                    );
                }
                return Err(error);
            }
            launch_ui(paths)
        }
        Some(Command::Daemon) => {
            anyhow::ensure!(
                !paths.is_portable() || std::env::var_os("KOVA_WINDOW_PIPE").is_some(),
                "Open portable Kova in its window."
            );
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(daemon::DaemonCore::run(paths))
        }
        Some(Command::Service { action }) => {
            anyhow::ensure!(!paths.is_portable(), "Portable Kova runs only while open.");
            run_service(&paths, action)
        }
        Some(Command::Ui { rune_args }) => {
            if kova_core::KovaConfig::load(&paths)?.panel.setup_pending {
                return launch_ui(paths);
            }
            // Skip spawning the daemon during headless Rune tooling runs (--snap, --tree, etc.).
            let is_headless_tool = rune_args
                .iter()
                .any(|a| matches!(a.as_str(), "--snap" | "--tree" | "--html" | "--list-scenes"));
            if !is_headless_tool {
                ensure_daemon_started(&paths)?;
            }
            launch_ui(paths)
        }
        Some(Command::Chat { rune_args }) => {
            if kova_core::KovaConfig::load(&paths)?.panel.setup_pending {
                return launch_ui(paths);
            }
            let is_headless_tool = rune_args
                .iter()
                .any(|a| matches!(a.as_str(), "--snap" | "--tree" | "--html" | "--list-scenes"));
            if !is_headless_tool {
                ensure_daemon_started(&paths)?;
            }
            launch_chat(paths)
        }
        Some(Command::Overlay) => launch_overlay(paths),
        Some(Command::Ctl { action }) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            rt.block_on(run_ctl(&paths, action))
        }
    }
}

fn launch_ui(paths: KovaPaths) -> Result<()> {
    #[cfg(feature = "ui")]
    {
        #[cfg(windows)]
        let _setup_lock = if install::installer_entry(&paths)
            || kova_core::KovaConfig::load(&paths)?.panel.setup_pending {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::create_dir_all(&paths.runtime_dir)?;
            match std::fs::File::options().write(true).create(true).truncate(false)
                .share_mode(0).open(paths.runtime_dir.join("setup.lock"))
            {
                Ok(lock) => Some(lock),
                Err(err) if err.raw_os_error() == Some(32) => {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_OK};
                    // SAFETY: both messages are static, null-terminated UTF-16.
                    unsafe {
                        MessageBoxW(std::ptr::null_mut(), windows_sys::w!("Setup is already open. Finish it in the first Kova window."), windows_sys::w!("Kova"), MB_OK);
                    }
                    return Ok(());
                }
                Err(err) => return Err(err.into()),
            }
        } else { None };
        ui::run_ui(paths);
        Ok(())
    }
    #[cfg(not(feature = "ui"))]
    {
        let _ = paths;
        anyhow::bail!("Kova was built without the `ui` feature")
    }
}

fn launch_chat(paths: KovaPaths) -> Result<()> {
    #[cfg(feature = "ui")]
    {
        ui::run_chat_window(paths);
        Ok(())
    }
    #[cfg(not(feature = "ui"))]
    {
        let _ = paths;
        anyhow::bail!("Kova was built without the `ui` feature")
    }
}

fn launch_overlay(paths: KovaPaths) -> Result<()> {
    #[cfg(feature = "ui")]
    {
        overlay::run_overlay(paths);
        Ok(())
    }
    #[cfg(not(feature = "ui"))]
    {
        let _ = paths;
        anyhow::bail!("Kova was built without the `ui` feature")
    }
}

fn run_service(paths: &KovaPaths, action: ServiceAction) -> Result<()> {
    match action {
        ServiceAction::Start => {
            service::start_service(paths)?;
            println!("Kova service started.");
        }
        ServiceAction::Stop => {
            service::stop_service(paths)?;
            println!("Kova service stopped.");
        }
        ServiceAction::Restart => {
            service::restart_service(paths)?;
            println!("Kova service restarted.");
        }
        ServiceAction::Enable => {
            anyhow::ensure!(
                !kova_core::KovaConfig::load(paths)?.panel.setup_pending,
                "Finish setup before enabling startup at login."
            );
            service::set_enabled(true)?;
            println!("Kova service enabled at login.");
        }
        ServiceAction::Disable => {
            service::set_enabled(false)?;
            println!("Kova service disabled at login.");
        }
        ServiceAction::Status => {
            service::print_status(paths)?;
        }
        #[cfg(unix)]
        ServiceAction::Install => {
            let p = service::install_unit()?;
            println!("Installed user service: {}", p.display());
        }
        ServiceAction::Uninstall => {
            service::uninstall_unit(paths)?;
            println!("Uninstalled Kova user service.");
        }
        ServiceAction::Logs { follow, lines } => {
            service::tail_logs(follow, lines)?;
        }
    }
    Ok(())
}

fn ensure_daemon_started(paths: &KovaPaths) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    if rt.block_on(ipc::is_daemon_running(paths)) {
        return Ok(());
    }
    let config = kova_core::KovaConfig::load(paths)?;
    if config.panel.setup_pending || config.panel.foreground_only {
        return service::start_foreground(paths);
    }
    service::start_service(paths)
}

#[cfg(any(feature = "native-voice", feature = "windows-voice"))]
fn transcribe(paths: &KovaPaths, wav: &std::path::Path) -> Result<()> {
    use anyhow::{Context, ensure};
    use std::io::Read;
    const LIMIT: u64 = 64 * 1024 * 1024;
    let file = std::fs::File::open(wav).context("Could not open the recording")?;
    ensure!(file.metadata()?.is_file(), "Choose a WAV file.");
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT as usize, "Choose a WAV up to 64 MiB.");
    let (rate, pcm) = kova_voice::parse_wav_bytes(&bytes).map_err(anyhow::Error::msg)?;
    drop(bytes);
    ensure!((8000..=192000).contains(&rate), "Choose a WAV sampled at 8 to 192 kHz.");
    ensure!(!pcm.is_empty() && pcm.iter().all(|s| s.is_finite()), "No valid audio in the WAV.");
    let cfg = kova_core::KovaConfig::load(paths)?;
    let stt = kova_voice::stt::Recognizer::load(&cfg)
        .context("Could not load the selected input model")?;
    let mut parts = Vec::new();
    for chunk in pcm.chunks(rate as usize * 25) {
        let text = stt.transcribe(&kova_voice::resample_linear(chunk, rate, 16_000))?;
        if !text.trim().is_empty() {
            parts.push(text.trim().to_owned());
        }
    }
    ensure!(!parts.is_empty(), "No speech detected in the recording.");
    println!("{}", parts.join(" "));
    Ok(())
}

#[cfg(not(any(feature = "native-voice", feature = "windows-voice")))]
fn transcribe(_: &KovaPaths, _: &std::path::Path) -> Result<()> {
    anyhow::bail!("This build lacks local speech recognition.")
}

async fn run_ctl(paths: &KovaPaths, action: CtlAction) -> Result<()> {
    match action {
        CtlAction::Status { json, waybar } => {
            let resp = ipc::send_request(paths, &ControlRequest::GetSnapshot).await?;
            let ControlResponse::Ok {
                snapshot: Some(snap),
                ..
            } = resp
            else {
                anyhow::bail!("unexpected daemon response");
            };
            if waybar {
                let class = if !snap.approvals.is_empty() {
                    "approval_needed"
                } else {
                    match snap.phase {
                        VoicePhase::Listening | VoicePhase::Idle => "idle",
                        VoicePhase::Capturing => "listening",
                        VoicePhase::Thinking | VoicePhase::Speaking => "working",
                        VoicePhase::Muted | VoicePhase::Paused => "muted",
                        VoicePhase::Error => "error",
                    }
                };
                let icon = match class {
                    "listening" => "󰍬",
                    "working" => "󰔟",
                    "approval_needed" => "󰀪",
                    "muted" => "󰍭",
                    "error" => "󰅚",
                    _ => "󰍬",
                };
                let out = serde_json::json!({
                    "text": icon,
                    "class": class,
                    "tooltip": format!("Kova: {} ({})", snap.status_label(), snap.health.brain.detail),
                });
                println!("{out}");
            } else if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                println!("Phase:      {}", snap.status_label());
                println!("Listening:  {}", snap.listening);
                println!("Muted:      {}", snap.muted);
                println!("Voice:      {}", snap.health.voice.detail);
                println!("TTS:        {}", snap.health.tts.detail);
                println!("Brain:      {}", snap.health.brain.detail);
                println!("MCP:        {}", snap.health.mcp.detail);
                println!("Workers:    {}", snap.workers.len());
                println!("Approvals:  {}", snap.approvals.len());
            }
            Ok(())
        }
        other => {
            let req = match other {
                CtlAction::ToggleMute => ControlRequest::ToggleMute,
                CtlAction::Dictate => ControlRequest::Dictation { action: kova_core::dictation::Action::Toggle },
                CtlAction::DictateRaw => ControlRequest::Dictation { action: kova_core::dictation::Action::Raw },
                CtlAction::DictateCancel => ControlRequest::Dictation { action: kova_core::dictation::Action::Cancel },
                CtlAction::CopyLast => ControlRequest::Dictation { action: kova_core::dictation::Action::CopyLast },
                CtlAction::ReadClipboard => ControlRequest::Dictation { action: kova_core::dictation::Action::ReadClipboard },
                CtlAction::NewConversation => ControlRequest::NewBrainSession,
                CtlAction::ListenNow => ControlRequest::ListenNow,
                CtlAction::Mute => ControlRequest::SetMuted { muted: true },
                CtlAction::Unmute => ControlRequest::SetMuted { muted: false },
                CtlAction::Pause => ControlRequest::SetListening { enabled: false },
                CtlAction::Resume => ControlRequest::SetListening { enabled: true },
                CtlAction::Speak { text } => ControlRequest::SpeakTest { text },
                CtlAction::Stop => ControlRequest::StopSpeaking,
                CtlAction::Output { mode } => {
                    let parsed = OutputMode::parse(&mode).ok_or_else(|| {
                        anyhow::anyhow!(
                            "Unknown output mode '{mode}'. Use 'voice', 'chat', or 'both'."
                        )
                    })?;
                    ControlRequest::SetOutputMode { mode: parsed }
                }
                CtlAction::Overlay { action } => match action {
                    OverlayCtlAction::Toggle => ControlRequest::ToggleOverlay,
                    OverlayCtlAction::Show => ControlRequest::SetOverlayPinned { pinned: true },
                    OverlayCtlAction::Hide => ControlRequest::SetOverlayPinned { pinned: false },
                },
                CtlAction::Say {
                    text,
                    screen,
                    clipboard,
                    files,
                } => ControlRequest::SendTextTurn {
                    text,
                    attach_screen: screen,
                    attach_clipboard: clipboard,
                    attach_files: files,
                },
                CtlAction::Unload => ControlRequest::UnloadModels,
                CtlAction::Reload => ControlRequest::ReloadModels,
                CtlAction::Quit => ControlRequest::UserQuit,
                CtlAction::Status { .. } => unreachable!(),
            };
            match ipc::send_request(paths, &req).await? {
                ControlResponse::Ok { message, .. } => {
                    if let Some(m) = message {
                        println!("{m}");
                    }
                    Ok(())
                }
                ControlResponse::Error { message } => anyhow::bail!("{message}"),
                ControlResponse::UserQuit | ControlResponse::AudioLevels { .. } | ControlResponse::Dictations { .. } | ControlResponse::Snapshot { .. } | ControlResponse::Memory { .. } | ControlResponse::Provider { .. } => Ok(()),
            }
        }
    }
}
