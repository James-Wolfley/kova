use super::*;
use kova_core::dictation::Mode;
use kova_core::{KovaConfig, config::PanelPreferences};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    process::{Command, Stdio},
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Backup {
    version: u8,
    preferences: Value,
    vocabulary: Option<Vec<VocabEntry>>,
    skills: Vec<Package>,
}
// Paths, server URLs, pairing state, secrets and session IDs stay on the original device.
const PORTABLE: &[(&str, &[&str])] = &[
    (
        "dictation",
        &[
            "mode", "destination", "continuous", "wake", "formatting", "symbols",
            "fillers", "history_days", "stop_phrase", "live_text",
            "signature", "signature_text", "signature_same_line", "keep_clipboard", "send_phrase",
        ],
    ),
    (
        "panel",
        &[
            "color_mode",
            "theme",
            "custom_theme",
            "accent",
            "text_scale",
            "reduced_motion",
            "favorites",
            "shortcuts",
        ],
    ),
    (
        "voice",
        &[
            "wake_phrases",
            "stop_phrases",
            "wake_threshold",
            "kws_threshold",
            "cue_enabled",
            "cue_volume",
            "end_silence_ms",
            "max_command_ms",
            "wake_grace_ms",
            "kws_score",
            "echo_cancel",
            "wake_engine",
        ],
    ),
    (
        "ambient",
        &[
            "mode",
            "address_phrases",
            "allow_follow_ups",
            "follow_up_window_secs",
            "conversation_window_secs",
            "context_window_secs",
            "confidence_threshold",
            "transcript_mode",
            "speaker_threshold",
            "ambient_end_silence_ms",
            "ambient_max_turn_secs",
        ],
    ),
    (
        "tts",
        &[
            "backend",
            "voice",
            "expressive",
            "persona",
            "custom_persona",
            "kokoro_voice",
            "kokoro_speed",
            "fish_quant",
            "fish_temperature",
            "fish_playback_mode",
            "fish_top_p",
            "fish_top_k",
            "remote_speed",
            "remote_format",
        ],
    ),
    (
        "overlay",
        &[
            "enabled",
            "always_on",
            "auto_fade",
            "sync_follow_up",
            "fade_secs",
            "opacity",
            "corner",
            "width",
            "max_messages",
            "toggle_hotkey",
        ],
    ),
    ("", &["output_mode", "chat_width", "show_tool_summary"]),
];
fn transfer(target: &mut Value, source: &Value, section: Option<&str>) {
    for &(group, keys) in PORTABLE {
        if section.is_some_and(|s| s != group) {
            continue;
        }
        for &key in keys {
            let value = if group.is_empty() {
                source.get(key)
            } else {
                source[group].get(key)
            };
            if let Some(v) = value {
                if group.is_empty() {
                    target[key] = v.clone();
                } else {
                    target[group][key] = v.clone();
                }
            }
        }
    }
}
fn apply_preferences(
    s: &mut UiState,
    data: &Value,
    section: Option<&str>,
    vocab: Option<Vec<VocabEntry>>,
    skills: &[Package],
) -> anyhow::Result<()> {
    let mut current = serde_json::to_value(&s.snapshot.config)?;
    transfer(&mut current, data, section);
    let mut config: KovaConfig = serde_json::from_value(current)?;
    anyhow::ensure!(
        config.panel.custom_theme.len() < 128000 && (0.85..=1.5).contains(&config.panel.text_scale),
        "Invalid appearance preferences"
    );
    let mut shortcuts = std::collections::HashSet::new();
    for (id, _) in KEYS {
        let value = if id == "overlay" {
            config.overlay.toggle_hotkey.as_ref()
        } else {
            config.panel.shortcuts.get(id)
        };
        if let Some(value) = value {
            let chord = value
                .parse::<rune::Shortcut>()
                .map_err(|_| anyhow::anyhow!("Invalid shortcut: {value}"))?;
            anyhow::ensure!(
                shortcuts.insert(chord.to_string()),
                "Duplicate shortcut: {value}"
            );
        }
    }
    if let Some(terms) = vocab {
        config.vocabulary = terms;
    }
    s.tts_inputs_synced = false;
    s.address_phrases_synced = false;
    s.stop_phrases_synced = false;
    s.wake_phrases_synced = false;
    let installed = Package::restore_all(&config, skills)?;
    s.cmd_tx
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Daemon disconnected"))?
        .send((ControlRequest::UpdateConfig { config }, Some(installed)))
        .map_err(|_| anyhow::anyhow!("Daemon disconnected"))?;
    Ok(())
}
pub(super) fn general_controls(state: &UiState, k: &Kit, mut page: El) -> El {
    let sys = &state.panel.system;
    let options = row()
        .flex_wrap()
        .gap(12.)
        .child(
            Switch::new(sys.backup_vocab)
                .label("Include vocabulary")
                .on_toggle(|s: &mut UiState| s.panel.system.backup_vocab ^= true)
                .build(k),
        )
        .child(
            Switch::new(sys.backup_skills)
                .label("Include enabled personal skills")
                .on_toggle(|s: &mut UiState| s.panel.system.backup_skills ^= true)
                .build(k),
        );
    let actions = row()
        .gap(8.)
        .child(
            Button::new("Run setup")
                .on_press(|s: &mut UiState| {
                    s.check_system(false);
                    s.panel.wizard = Some(0);
                })
                .build(k),
        )
        .child(
            Button::new("Export settings")
                .on_press(|_: &mut UiState, tx: &mut Tx| {
                    tx.save_file(Default::default(), |s: &mut UiState, r, _| {
                        dialog(s, r, |s, path| {
                            let cfg = &s.snapshot.config;
                            let mut preferences = json!({});
                            transfer(&mut preferences, &serde_json::to_value(cfg)?, None);
                            let backup = Backup {
                                version: 1,
                                preferences,
                                vocabulary: s
                                    .panel
                                    .system
                                    .backup_vocab
                                    .then(|| cfg.vocabulary.clone()),
                                skills: if s.panel.system.backup_skills {
                                    Package::personal(cfg)?
                                } else {
                                    vec![]
                                },
                            };
                            fs::write(path, serde_json::to_vec(&backup)?)?;
                            Ok(())
                        })
                    })
                })
                .build(k),
        )
        .child(
            Button::new("Import settings")
                .on_press(|_: &mut UiState, tx: &mut Tx| {
                    tx.open_file(Default::default(), |s: &mut UiState, r, _| {
                        dialog(s, r, |s, path| {
                            anyhow::ensure!(
                                path.metadata()?.len() <= 128 * 1024 * 1024,
                                "Settings file exceeds 128 MB"
                            );
                            let backup: Backup = serde_json::from_slice(&fs::read(path)?)?;
                            anyhow::ensure!(backup.version == 1, "Unknown settings version");
                            s.panel.system.pending = Some(backup);
                            Ok(())
                        })
                    })
                })
                .build(k),
        );
    page = page.child(section_card(
        "Settings",
        vec![
            actions,
            options,
            hint(
                "Portable preferences only. Connections, credentials and device paths stay here.",
                k,
            ),
        ],
        k,
    ));
    if let Some(b) = &sys.pending {
        let current = serde_json::to_value(&state.snapshot.config).unwrap_or_default();
        let mut changes = vec![];
        for &(group, keys) in PORTABLE {
            for key in keys {
                let path = if group.is_empty() {
                    format!("/{key}")
                } else {
                    format!("/{group}/{key}")
                };
                if let Some(value) = b.preferences.pointer(&path)
                    && current.pointer(&path) != Some(value)
                {
                    changes.push(format!(
                        "{key}: {}",
                        value.to_string().chars().take(100).collect::<String>()
                    ));
                }
            }
        }
        if let Some(terms) = &b.vocabulary {
            changes.push(format!("Replace vocabulary with {} terms", terms.len()));
        }
        changes.push(format!("{} personal skills", b.skills.len()));
        page = page.child(section_card(
            "Review import",
            vec![
                hint(&changes.join("\n"), k),
                row()
                    .gap(8.)
                    .child(
                        Button::new("Apply")
                            .on_press(|s: &mut UiState| {
                                if let Some(b) = s.panel.system.pending.take() {
                                    if let Err(err) = apply_preferences(
                                        s,
                                        &b.preferences,
                                        None,
                                        b.vocabulary,
                                        &b.skills,
                                    ) {
                                        s.notice = Some((err.to_string(), true));
                                        return;
                                    }
                                }
                            })
                            .build(k),
                    )
                    .child(
                        Button::new("Cancel")
                            .on_press(|s: &mut UiState| s.panel.system.pending = None)
                            .build(k),
                    ),
            ],
            k,
        ));
    }
    let mut reset = vec![];
    for (name, group) in [
        ("Appearance", Some("panel")),
        ("Microphone", Some("voice")),
        ("Listening", Some("ambient")),
        ("Speech", Some("tts")),
        ("Overlay", Some("overlay")),
        ("All preferences", None),
    ] {
        let confirm = sys.confirm == Some(name);
        reset.push(setting_row(
            name,
            "Restore default preferences.",
            Button::new(if confirm { "Confirm reset" } else { "Reset" })
                .on_press(move |s: &mut UiState| {
                    if !confirm {
                        s.panel.system.confirm = Some(name);
                        return;
                    }
                    s.panel.system.confirm = None;
                    let mut default = serde_json::to_value(KovaConfig::default()).unwrap();
                    default["overlay"]["toggle_hotkey"] = Value::Null;
                    if let Err(e) = apply_preferences(s, &default, group, None, &[]) {
                        s.notice = Some((e.to_string(), true));
                    }
                })
                .build(k),
            k,
        ));
    }
    page.child(section_card("Restore defaults", reset, k))
}

#[derive(Default)]
pub(super) struct SystemState {
    mcp: TextEdit,
    mcp_synced: bool,
    recorders: HashMap<&'static str, ShortcutRecorderState>,
    logs: String,
    filter: TextEdit,
    errors_only: bool,
    backup_vocab: bool,
    backup_skills: bool,
    pending: Option<Backup>,
    confirm: Option<&'static str>,
    pub hardware: Option<Hardware>,
    checking_hardware: bool,
    loading_logs: bool,
}
const KEYS: [(&str, &str); 9] = [
    ("mute", "Mute or unmute"),
    ("overlay", "Toggle overlay"),
    ("listen", "Listen now"),
    ("stop", "Stop responding"),
    ("new", "New conversation"),
    ("dictate", "Start or stop dictation"),
    ("dictate-raw", "Dictate raw text"),
    ("dictate-cancel", "Cancel dictation"),
    ("copy-last", "Copy last dictation"),
];
impl SystemState {
    pub fn clear_confirmation(&mut self) {
        self.confirm = None;
    }
    pub fn sync(&mut self, snap: &RuntimeSnapshot) {
        if !self.mcp_synced {
            self.mcp = TextEdit::new(&snap.config.brain.mcp_bind);
            self.mcp_synced = true;
        }
        for (id, _) in KEYS {
            let shortcut = if id == "overlay" {
                snap.config.overlay.toggle_hotkey.as_ref()
            } else {
                snap.config.panel.shortcuts.get(id)
            };
            let rec = self
                .recorders
                .entry(id)
                .or_insert_with(|| ShortcutRecorderState::new(None));
            if !rec.is_recording() {
                *rec = ShortcutRecorderState::new(shortcut.and_then(|v| v.parse().ok()));
            }
        }
    }
}
impl UiState {
    pub(super) fn check_system(&mut self, logs: bool) {
        self.refresh_managed();
        let Some(handle) = self.ui_handle.clone() else {
            return;
        };
        let sys = &mut self.panel.system;
        if !sys.checking_hardware {
            sys.checking_hardware = true;
            let handle = handle.clone();
            std::thread::spawn(move || {
                let hw = Hardware::detect();
                handle.update(move |s, _| {
                    s.panel.system.hardware = Some(hw);
                    s.panel.system.checking_hardware = false;
                });
            });
        }
        if logs && !sys.loading_logs {
            sys.loading_logs = true;
            std::thread::spawn(move || {
                #[cfg(windows)]
                let output = crate::service::recent_logs(150)
                    .map(|lines| lines.into_iter().collect::<Vec<_>>().join("\n"))
                    .unwrap_or_else(|e| format!("Cannot read daemon.log: {e}"));
                #[cfg(unix)]
                let output = command(
                    "journalctl",
                    &[
                        "--user",
                        "-u",
                        "kova.service",
                        "-n",
                        "150",
                        "--no-pager",
                        "-o",
                        "short-iso",
                    ],
                )
                .unwrap_or_else(|| "No logs available".into());
                handle.update(move |s, _| {
                    s.panel.system.logs = output;
                    s.panel.system.loading_logs = false;
                });
            });
        }
    }
}
fn command(program: &str, args: &[&str]) -> Option<String> {
    command_with_timeout(Command::new(program).args(args), PROBE_TIMEOUT)
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;

fn read_report(reader: impl Read) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(MAX_OUTPUT + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_OUTPUT).then_some(bytes)
}

fn command_with_timeout(cmd: &mut Command, timeout: Duration) -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    // Vulkan reports can fill a pipe before the process exits. A descendant
    // may also inherit the writer, so bound the wait for EOF by the same deadline.
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = std_mpsc::channel();
    std::thread::spawn(move || {
        if let Some(bytes) = read_report(stdout) {
            let _ = tx.send(bytes);
        }
    });
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let bytes = rx.recv_timeout(remaining).ok()?;
                return Some(String::from_utf8_lossy(&bytes).trim().to_owned());
            }
            Ok(None) if !remaining.is_zero() => {
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(unix)]
fn vulkan_report() -> Option<String> {
    command("vulkaninfo", &["--text"])
}

#[cfg(windows)]
fn vulkan_report() -> Option<String> {
    vulkan_file_report(&mut Command::new("vulkaninfo"))
}

#[cfg(any(windows, test))]
fn vulkan_file_report(cmd: &mut Command) -> Option<String> {
    // Windows vulkaninfo waits for console dismissal unless writing to a file.
    let dir = tempfile::tempdir().ok()?;
    let path = dir.path().join("vulkan.txt");
    command_with_timeout(cmd.args(["--text", "--output"]).arg(&path), PROBE_TIMEOUT)?;
    let bytes = read_report(fs::File::open(path).ok()?)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) struct Hardware {
    pub(super) gpu: Option<(String, u64)>,
    disk: String,
    audio_ready: bool,
}
impl Hardware {
    pub fn detect() -> Self {
        let gpu = if kova_voice::HAS_ORPHEUS {
            kova_voice::voice_gpu()
        } else {
            vulkan_report().and_then(|report| recommendations::vulkan_device_zero(&report))
        };
        #[cfg(unix)]
        let disk = command(
            "df",
            &[
                "-B1",
                "--output=avail",
                &KovaPaths::resolve().data_dir.to_string_lossy(),
            ],
        )
        .and_then(|v| v.lines().last()?.trim().parse().ok())
        .map(human_bytes)
        .unwrap_or_else(|| "Unknown".into());
        #[cfg(windows)]
        let disk = {
            use std::os::windows::ffi::OsStrExt;
            let data = KovaPaths::resolve().data_dir;
            let path: Vec<_> = data.as_os_str().encode_wide().chain([0]).collect();
            let mut available = 0;
            // SAFETY: path is NUL terminated and available is writable.
            let ok = unsafe {
                windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                    path.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut(),
                )
            };
            if ok != 0 { human_bytes(available) } else { "Unknown".into() }
        };
        Self {
            gpu,
            disk,
            #[cfg(unix)]
            audio_ready: command("pw-cli", &["info", "0"]).is_some(),
            #[cfg(windows)]
            audio_ready: {
                let (inputs, outputs) = kova_voice::list_audio_devices();
                !inputs.is_empty() && !outputs.is_empty()
            },
        }
    }
}
fn health(state: &UiState, k: &Kit) -> El {
    let snap = &state.snapshot;
    let h = &snap.health;
    let mut rows = vec![];
    for (label, status) in [
        ("Voice", &h.voice),
        ("Speech", &h.tts),
        ("OpenCode", &h.brain),
        ("MCP", &h.mcp),
    ] {
        rows.push(setting_row(
            label,
            &status.detail,
            Badge::new(if status.ok { "Ready" } else { "Check" })
                .variant(if status.ok {
                    BadgeVariant::Success
                } else {
                    BadgeVariant::Warning
                })
                .build(k),
            k,
        ));
    }
    for inv in &snap.inventories {
        rows.push(setting_row(
            &state.server_name(&inv.connection_id),
            inv.last_error.as_deref().unwrap_or("OpenCode connection"),
            Badge::new(if inv.connected {
                "Connected"
            } else {
                "Offline"
            })
            .build(k),
            k,
        ));
    }
    let missing = snap
        .models
        .iter()
        .filter(|m| {
            [
                "silero_vad",
                "parakeet_stt",
                if snap.config.voice.wake_engine == WakeWordEngine::SherpaKws {
                    "kws"
                } else {
                    "openwakeword"
                },
            ]
            .contains(&m.id.as_str())
                && !m.installed
        })
        .count();
    if missing > 0 {
        rows.push(hint("Listening models are missing. Install them in the listening step or in System / Models & storage.",k));
    }
    if let Some(hw) = &state.panel.system.hardware {
        rows.push(hint(
            &format!(
                "{} inputs · {} outputs · {} free\n{}\n{}\n{}",
                snap.audio_inputs.len(),
                snap.audio_outputs.len(),
                hw.disk,
                if cfg!(windows) && hw.audio_ready {
                    "WASAPI input and output detected"
                } else if cfg!(windows) {
                    "Check your Windows input and output devices."
                } else if hw.audio_ready {
                    "PipeWire ready"
                } else {
                    "Check PipeWire and install pw-cli for audio checks."
                },
                state.opencode_summary(),
                hw.voice_summary(state)
            ),
            k,
        ));
    }
    section_card("System health", rows, k)
}

impl Hardware {
    pub(super) fn voice_summary(&self, state: &UiState) -> String {
        let gpu = match &self.gpu {
            Some((name, bytes)) => format!("{name} · {:.2} GiB dedicated VRAM.", *bytes as f64 / (1u64 << 30) as f64),
            None => "Dedicated VRAM unconfirmed.".into(),
        };
        format!("{gpu} {}", recommendations::Advice::for_state(state).summary())
    }
}

// Step IDs are shared with the setup, audio and voice controls.
fn setup_route(mode: Mode) -> &'static [usize] {
    match mode {
        Mode::Dictation => &[0, 3, 7, 6],
        Mode::Assistant => &[0, 1, 2, 3, 4, 5, 6],
        Mode::Both => &[0, 1, 2, 3, 4, 7, 5, 6],
    }
}

pub(super) fn wizard(state: &UiState, step: usize, k: &Kit, overlays: &mut Vec<El>) -> El {
    let mode = state.snapshot.config.dictation.mode;
    let route = setup_route(mode);
    let position = route.iter().position(|&id| id == step).unwrap_or(0);
    let step = route[position];
    let names = [
        "How will you use Kova?",
        "Connect OpenCode",
        "Choose your Brain",
        "Audio devices",
        "Listening mode",
        "Choose a voice (optional)",
        "Test Kova",
        "Set up dictation",
    ];
    let mut content = col()
        .w_full()
        .gap(16.)
        .px(20.)
        .py(12.)
        .scroll(ScrollSpec::default())
        .grow(1.)
        .min_h(0.);
    content = match step {
        0 => {
            let content = content.child(section_card("", vec![dictation::mode_row(state, k, overlays)], k));
            if mode == Mode::Dictation {
                content.child(hint("You only need a microphone and the local listening models. You can add a voice later in Voice.", k))
            } else {
                content.child(health(state, k)).child(
                    Button::new("Check again")
                        .on_press(|s: &mut UiState| s.check_system(false))
                        .build(k),
                )
            }
        }
        1 => {
            let content = content.child(setup::card(state, k));
            if state.setup.pair && !state.setup.switching() && state.setup.confirm.is_none() {
                connections_page(state, k, overlays, content)
            } else {
                content
            }
        }
        2 => brain_page(state, k, overlays, content),
        3 if mode == Mode::Dictation => content
            .child(audio_devices(state, k, overlays))
            .child(voice_installer(state, k)),
        3 => content.child(audio_devices(state, k, overlays)),
        4 => ambient_page(state, k, overlays, content),
        5 => voice_page(state, k, overlays, content),
        7 => content.child(dictation::output(state, k, overlays, false)).child(dictation::recording(state, k)),
        6 if mode == Mode::Dictation => content.child(dictation::test(state, k)),
        _ => content
            .child(health(state, k))
            .child(setting_row(
                "Test Brain reply",
                "Send \"Hello, Kova!\" to the current conversation. The reply appears below.",
                Button::new("Send test message")
                    .disabled(state.panel.sending || !state.connected_to_daemon
                        || state.snapshot.config.brain.connection_id.is_none()
                        || !state.snapshot.brain_project_ready)
                    .on_press(|s: &mut UiState| {
                        s.panel.sending = true;
                        s.send(ControlRequest::SendTextTurn {
                            text: "Hello, Kova!".into(),
                            attach_screen: false,
                            attach_clipboard: false,
                            attach_files: Vec::new(),
                        });
                    })
                    .build(k)
                    .key("setup-test-brain"),
                k,
            ))
            .child(
                Button::new("Play test voice")
                    .on_press(|s: &mut UiState| {
                        s.send(ControlRequest::SpeakTest {
                            text: crate::voice_preview::line(&s.snapshot),
                        })
                    })
                    .build(k),
            )
            .child(
                Button::new("Test microphone")
                    .on_press(|s: &mut UiState| s.send(ControlRequest::ListenNow))
                    .build(k),
            )
            .child(hint("Try saying “Hello Kova”. Check the response here.", k))
            .child(hint(
                &state
                    .snapshot
                    .chat
                    .iter()
                    .rev()
                    .take(2)
                    .map(|e| e.markdown.clone())
                    .collect::<Vec<_>>()
                    .join("\n"),
                k,
            )),
    };
    if step == 6 && mode == Mode::Both {
        content = content.child(dictation::test(state, k));
    }
    let mut actions = row().gap(8.).px(18.).py(12.);
    for (label, next) in [
        ("Skip setup", None),
        ("Back", position.checked_sub(1).map(|i| route[i])),
        (
            if step == 6 { "Finish" } else { "Next" },
            route.get(position + 1).copied(),
        ),
    ] {
        if label == "Back" && step == 0 {
            continue;
        }
        actions = actions.child(
            Button::new(label)
                .disabled(state.setup.switching() || state.setup.confirm.is_some())
                .variant(if label == "Next" || label == "Finish" {
                    ButtonVariant::Contrast
                } else {
                    ButtonVariant::Ghost
                })
                .on_press(move |s: &mut UiState, tx: &mut Tx| {
                    s.panel.wizard = next;
                    if next == Some(1) {
                        s.refresh_managed();
                    }
                    if next == Some(6) && mode != Mode::Assistant {
                        s.refresh_dictations();
                    }
                    s.notice = None;
                    tx.scroll_to_instant("setup", 0., 0.);
                    if next.is_none() {
                        let mut config = s.snapshot.config.clone();
                        config.panel.setup_pending = false;
                        s.send(ControlRequest::UpdateConfig { config });
                        if mode == Mode::Dictation {
                            navigate(s, tx, NavPage::Dictation);
                        }
                    }
                })
                .build(k)
                .key(format!("setup-{label}")),
        );
    }
    col()
        .grow(1.)
        .min_h(0.)
        .child(
            row().px(20.).py(14.).child(
                text(format!("Setup  ·  {} of {}    {}", position + 1, route.len(), names[step]))
                    .font(k.ty.body_medium)
                    .color(k.c.text_base),
            ),
        )
        .child(content.key("setup"))
        .child(actions)
}

pub(super) fn diagnostics(state: &UiState, k: &Kit, mut page: El) -> El {
    let snap = &state.snapshot;
    let sys = &state.panel.system;
    let logs = sys
        .logs
        .lines()
        .filter(|l| {
            l.to_lowercase().contains(&sys.filter.text.to_lowercase())
                && (!sys.errors_only || l.contains("ERROR") || l.contains("WARN"))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let gate = snap
        .ambient_events
        .iter()
        .rev()
        .find(|e| e.latency_ms > 0)
        .map(|e| e.latency_ms);
    let timing = |ms: Option<u64>| ms.map(|n| format!("{n} ms")).unwrap_or_else(|| "—".into());
    page = page.child(health(state, k)).child(section_card(
        "Last measured latency",
        vec![hint(
            &format!(
                "Transcription {}   ·   Gatekeeper {}   ·   Brain {}   ·   Speech {}",
                timing(snap.timings.transcription),
                timing(gate),
                timing(snap.timings.brain),
                timing(snap.timings.speech)
            ),
            k,
        )],
        k,
    ));
    let actions=row().flex_wrap().gap(4.).child(Button::new("Refresh").on_press(|s:&mut UiState|s.check_system(true)).build(k))
        .child(Button::new("Copy").on_press({let logs=logs.clone();move|s:&mut UiState|{
            if let Err(e)=arboard::Clipboard::new().and_then(|mut c|c.set_text(logs.clone())){s.notice=Some((e.to_string(),true));}
        }}).build(k))
        .child(Button::new("Export diagnostics").on_press(|_:&mut UiState,tx:&mut Tx|tx.save_file(Default::default(),|s:&mut UiState,r,_|dialog(s,r,|s,p|{
            // Allowlist only. Raw logs and health detail can contain transcriptions, paths and URLs.
            let snap=&s.snapshot;let h=&snap.health;
            let report=json!({"version":env!("CARGO_PKG_VERSION"),"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
                "health":{"voice":h.voice.ok,"tts":h.tts.ok,"brain":h.brain.ok,"mcp":h.mcp.ok},
                "input_count":snap.audio_inputs.len(),"output_count":snap.audio_outputs.len(),"backend":snap.config.tts.backend,
                "models":snap.models.iter().map(|m|(&m.id,m.installed)).collect::<Vec<_>>(),"timings":snap.timings,
                "gate_ms":snap.ambient_events.iter().map(|e|e.latency_ms).collect::<Vec<_>>(),
                "errors":s.panel.system.logs.lines().filter(|l|l.contains("ERROR")).count()});
            fs::write(p,serde_json::to_vec_pretty(&report)?)?;Ok(())
        }))).build(k));
    page.child(section_card(
        "Logs",
        vec![
            actions,
            row()
                .gap(8.)
                .child(
                    TextInput::new(&sys.filter)
                        .placeholder("Search recent logs")
                        .on_edit(|s: &mut UiState| &mut s.panel.system.filter)
                        .build(k)
                        .grow(1.),
                )
                .child(
                    Switch::new(sys.errors_only)
                        .label("Warnings and errors")
                        .on_toggle(|s: &mut UiState| s.panel.system.errors_only ^= true)
                        .build(k),
                ),
            col()
                .h(200.)
                .scroll(ScrollSpec::stick_bottom())
                .child(text(logs).font(k.ty.mono).color(k.c.text_muted).wrap()),
        ],
        k,
    ))
}

pub(super) fn shortcut_row(state: &UiState, id: &'static str, label: &str, k: &Kit) -> El {
    let fallback = ShortcutRecorderState::new(None);
    let rec = state.panel.system.recorders.get(id).unwrap_or(&fallback);
    let record = ShortcutRecorder::new(format!("hotkey-{id}"), rec, move |s: &mut UiState| {
        s.panel
            .system
            .recorders
            .entry(id)
            .or_insert_with(|| ShortcutRecorderState::new(None))
    })
    .label(label)
    .width(208.)
    .on_change(move |s: &mut UiState, shortcut, _| {
        let mut config = s.snapshot.config.clone();
        let value = shortcut.map(|x| x.to_string());
        if let Some(v) = &value {
            if config
                .panel
                .shortcuts
                .iter()
                .any(|(key, x)| key != id && v == x)
                || id != "overlay" && config.overlay.toggle_hotkey.as_ref() == Some(v)
            {
                s.notice = Some(("Shortcut is already assigned".into(), true));
                s.panel.system.sync(&s.snapshot);
                return Err(rune::ShortcutError::Conflict);
            }
        }
        if id == "overlay" {
            config.overlay.toggle_hotkey = value;
        } else if let Some(v) = value {
            config.panel.shortcuts.insert(id.into(), v);
        } else {
            config.panel.shortcuts.remove(id);
        }
        s.send(ControlRequest::UpdateConfig { config });
        Ok(())
    })
    .build(k);
    setting_row(
        label,
        "",
        record.help("Record a shortcut. Backspace clears it."),
        k,
    )
}
pub(super) fn shortcuts_page(state: &UiState, k: &Kit, page: El) -> El {
    let mut rows: Vec<_> = KEYS
        .iter()
        .map(|&(id, name)| shortcut_row(state, id, name, k))
        .collect();
    if let Some(error) = &state.snapshot.overlay_hotkey_error {
        rows.push(hint(error, k));
    }
    rows.push(
        Button::new("Restore defaults")
            .on_press(|s: &mut UiState| {
                let mut config = s.snapshot.config.clone();
                config.panel.shortcuts = PanelPreferences::default().shortcuts;
                config.overlay.toggle_hotkey = None;
                s.send(ControlRequest::UpdateConfig { config });
            })
            .build(k),
    );
    page.child(hint(
        "Select an action to record a shortcut. Press Backspace to clear it.",
        k,
    ))
    .child(section_card("Global shortcuts", rows, k))
}
pub(super) fn overlay_controls(state: &UiState, k: &Kit, page: El) -> El {
    let ov = &state.snapshot.config.overlay;
    let mut choices = row().gap(6.);
    for (id, label) in ["Off", "Show during activity", "Always visible"]
        .iter()
        .enumerate()
    {
        let active = if !ov.enabled {
            0
        } else if ov.always_on {
            2
        } else {
            1
        };
        choices = choices.child(
            Button::new(*label)
                .variant(if id == active {
                    ButtonVariant::Contrast
                } else {
                    ButtonVariant::Neutral
                })
                .on_press(move |s: &mut UiState| {
                    let mut config = s.snapshot.config.clone();
                    config.overlay.enabled = id != 0;
                    config.overlay.always_on = id == 2;
                    config.overlay.auto_fade = true;
                    s.send(ControlRequest::UpdateConfig { config });
                })
                .build(k),
        );
    }
    page.child(section_card(
        "Visibility",
        vec![
            choices,
            shortcut_row(state, "overlay", "Toggle overlay", k),
            setting_row(
                "Preview",
                "Show a sample reply for three seconds.",
                Button::new("Preview overlay")
                    .on_press(|s: &mut UiState| s.send(ControlRequest::PreviewOverlay))
                    .build(k),
                k,
            ),
        ],
        k,
    ))
}
pub(super) fn privacy_storage(state: &UiState, k: &Kit, page: El) -> El {
    let amb = &state.snapshot.config.ambient;
    let mut rows = vec![
        hint(
            "Clearing local history removes the transcript. OpenCode sessions and cached attachment files are separate.",
            k,
        ),
        toggle(
            "Record training data",
            "Store ambient transcripts and decisions locally for training.",
            amb.dataset_logging_enabled,
            |c, v| c.ambient.dataset_logging_enabled = v,
            k,
        ),
    ];
    for (name, path, action) in [
        (
            "Chat history",
            KovaPaths::resolve().chat_log(),
            "Clear local history",
        ),
        (
            "Training data",
            amb.dataset_dir.clone(),
            "Delete training data",
        ),
    ] {
        let confirm = state.panel.system.confirm == Some(action);
        rows.push(setting_row(
            name,
            &path.display().to_string(),
            Button::new(if confirm { "Confirm deletion" } else { action })
                .variant(ButtonVariant::Danger)
                .on_press(move |s: &mut UiState| {
                    if !confirm {
                        s.panel.system.confirm = Some(action);
                        return;
                    }
                    s.panel.system.confirm = None;
                    s.send(if name == "Chat history" {
                        ControlRequest::ClearChat
                    } else {
                        ControlRequest::DeleteDataset
                    });
                })
                .build(k),
            k,
        ));
    }
    page.child(section_card("Local data", rows, k))
}
pub(super) fn advanced_controls(state: &UiState, k: &Kit, page: El) -> El {
    page.child(section_card(
        "Developer options",
        vec![
            setting_row(
                "MCP server address",
                "Local address and port. Restart Kova after saving.",
                row()
                    .gap(6.)
                    .child(
                        TextInput::new(&state.panel.system.mcp)
                            .on_edit(|s: &mut UiState| &mut s.panel.system.mcp)
                            .build(k)
                            .w(190.),
                    )
                    .child(
                        Button::new("Save")
                            .on_press(|s: &mut UiState| {
                                let Ok(addr) = s
                                    .panel
                                    .system
                                    .mcp
                                    .text
                                    .trim()
                                    .parse::<std::net::SocketAddr>()
                                else {
                                    s.notice = Some((
                                        "Enter an address such as 127.0.0.1:4197".into(),
                                        true,
                                    ));
                                    return;
                                };
                                if !addr.ip().is_loopback() || addr.port() == 0 {
                                    s.notice = Some((
                                        "Use a loopback address and a nonzero port".into(),
                                        true,
                                    ));
                                    return;
                                }
                                let mut config = s.snapshot.config.clone();
                                config.brain.mcp_bind = addr.to_string();
                                s.send(ControlRequest::UpdateConfig { config });
                            })
                            .build(k),
                    ),
                k,
            ),
            toggle(
                "Ambient testing",
                "Log listening decisions without responding.",
                state.snapshot.config.ambient.mode == ListeningMode::AmbientShadow,
                |c, on| {
                    c.ambient.mode = if on {
                        ListeningMode::AmbientShadow
                    } else {
                        ListeningMode::WakeWord
                    }
                },
                k,
            ),
        ],
        k,
    ))
}

fn theme_color(theme: &Value, key: &str, dark: bool) -> Option<rune::Color> {
    let mut value = &theme["theme"][key];
    for _ in 0..6 {
        if value.is_object() {
            value = &value[if dark { "dark" } else { "light" }];
            continue;
        }
        let name = value.as_str()?;
        if let Some(color) = rune::hex(name) {
            return Some(color);
        }
        value = &theme["defs"][name];
    }
    None
}
pub(crate) fn panel_kit(snap: &RuntimeSnapshot, dark: bool, scale: f32, contrast: bool) -> Kit {
    let prefs = &snap.config.panel;
    let dark = match prefs.color_mode.as_str() {
        "Dark" => true,
        "Light" => false,
        _ => dark,
    };
    let mut kit =
        rune_theme_opencode::kit(dark).with_text_scale((scale * prefs.text_scale).clamp(0.8, 2.));
    let c = &mut kit.c;
    if prefs.theme == "Custom"
        && let Ok(data) = serde_json::from_str::<Value>(&prefs.custom_theme)
    {
        let get = |key| theme_color(&data, key, dark);
        c.bg_base = get("background").unwrap_or(c.bg_base);
        c.bg_deep = get("backgroundPanel").unwrap_or(c.bg_deep);
        c.layer_01 = get("backgroundElement").unwrap_or(c.layer_01);
        c.text_base = get("text").unwrap_or(c.text_base);
        c.text_muted = get("textMuted").unwrap_or(c.text_muted);
        c.border_muted = get("border").unwrap_or(c.border_muted);
        c.icon_accent = get("primary").unwrap_or(c.icon_accent);
    }
    let accent = rune::hex(&prefs.accent).unwrap_or(c.icon_accent);
    c.icon_accent = accent;
    c.text_accent = accent;
    c.border_focus = accent;
    if contrast || prefs.theme == "High contrast" {
        kit.increased_contrast()
    } else {
        kit
    }
}
pub(super) fn appearance_page(state: &UiState, k: &Kit, _: &mut Vec<El>, page: El) -> El {
    let p = &state.snapshot.config.panel;
    let choices =
        |labels: &[&'static str], current: &str, change: fn(&mut PanelPreferences, &str)| {
            let mut r = row().gap(6.);
            for &label in labels {
                r = r.child(
                    Button::new(label)
                        .variant(if label == current {
                            ButtonVariant::Contrast
                        } else {
                            ButtonVariant::Neutral
                        })
                        .on_press(move |s: &mut UiState| {
                            let mut config = s.snapshot.config.clone();
                            change(&mut config.panel, label);
                            s.send(ControlRequest::UpdateConfig { config });
                        })
                        .build(k),
                );
            }
            r
        };
    let themes = if p.custom_theme.is_empty() {
        &["OpenCode", "High contrast"][..]
    } else {
        &["OpenCode", "High contrast", "Custom"][..]
    };
    let page = page.child(section_card(
        "Theme",
        vec![
            choices(&["System", "Light", "Dark"], &p.color_mode, |p, v| {
                p.color_mode = v.into()
            }),
            choices(themes, &p.theme, |p, v| p.theme = v.into()),
            row()
                .center_y()
                .gap(10.)
                .px(12.)
                .py(10.)
                .radius(k.radius.md)
                .fill(k.c.bg_base)
                .border(1., k.c.border_muted)
                .child(status_dot(k.c.icon_accent, 9.))
                .child(text("Kova").font(k.ty.ui_medium).color(k.c.text_base))
                .child(hint("Theme preview", k)),
            Button::new("Import OpenCode theme")
                .on_press(|_: &mut UiState, tx: &mut Tx| {
                    tx.open_file(Default::default(), |s: &mut UiState, r, _| {
                        dialog(s, r, |s, path| {
                            anyhow::ensure!(
                                path.metadata()?.len() < 128000,
                                "Theme must be under 128 KB"
                            );
                            let raw = fs::read_to_string(path)?;
                            let json: Value = serde_json::from_str(&raw)?;
                            anyhow::ensure!(
                                json["theme"].is_object() && raw.len() < 128000,
                                "Expected OpenCode theme JSON under 128 KB"
                            );
                            let mut config = s.snapshot.config.clone();
                            config.panel.theme = "Custom".into();
                            config.panel.custom_theme = raw;
                            s.send(ControlRequest::UpdateConfig { config });
                            Ok(())
                        })
                    })
                })
                .build(k),
            setting_row(
                "Accent",
                "Applies to the panel and overlay.",
                choices(
                    &["Default", "Cyan", "Purple", "Green"],
                    match p.accent.as_str() {
                        "#31bbde" => "Cyan",
                        "#ab82fc" => "Purple",
                        "#40be89" => "Green",
                        _ => "Default",
                    },
                    |p, v| {
                        p.accent = match v {
                            "Cyan" => "#31bbde",
                            "Purple" => "#ab82fc",
                            "Green" => "#40be89",
                            _ => "",
                        }
                        .into()
                    },
                ),
                k,
            ),
        ],
        k,
    ))
    .child(section_card(
        "Accessibility",
        vec![
            setting_row(
                "Text scale",
                "Relative to your system text size.",
                slider(
                    state,
                    "scale",
                    p.text_scale,
                    0.85,
                    1.5,
                    0.05,
                    |c, v| c.panel.text_scale = v,
                    k,
                ),
                k,
            ),
            toggle(
                "Reduce motion",
                "Minimize animations in Kova.",
                p.reduced_motion,
                |c, v| c.panel.reduced_motion = v,
                k,
            ),
        ],
        k,
    ));
    #[cfg(feature = "labs")]
    let page = page.child(section_card(
        "Labs",
        vec![toggle(
            "Compact attached chats",
            "In Tasks, hide empty message boxes for unfocused chats until you choose Message. Turn off to show all boxes.",
            p.labs_compact_tasks,
            |c, v| c.panel.labs_compact_tasks = v,
            k,
        )],
        k,
    ));
    page
}

const FEATURES: &[(&str, &[&str])] = &[
    ("Voice commands", &["kws", "silero_vad", "parakeet_stt"]),
    (
        "Alternative wake word",
        &["openwakeword", "silero_vad", "parakeet_stt"],
    ),
    ("Speaker recognition", &["wespeaker"]),
    ("Kokoro", &["kokoro"]),
    ("Orpheus", &["orpheus", "snac"]),
    ("Fish S2 · Q4", &["fish_s2_q4_k_m", "fish_s2_tokenizer"]),
    ("Fish S2 · Q5", &["fish_s2_q5_k_m", "fish_s2_tokenizer"]),
    ("Fish S2 · Q6", &["fish_s2_q6_k", "fish_s2_tokenizer"]),
    ("Fish S2 · Q8", &["fish_s2_q8_0", "fish_s2_tokenizer"]),
];
pub(super) fn voice_installer(state: &UiState, k: &Kit) -> El {
    let alternative =
        state.snapshot.config.voice.wake_engine == kova_core::config::WakeWordEngine::OpenWakeWord;
    section_card(
        "Install listening models",
        feature_rows(
            state,
            k,
            &FEATURES[alternative as usize..=alternative as usize],
        ),
        k,
    )
}
pub(super) fn model_groups(state: &UiState, k: &Kit) -> Vec<El> {
    feature_rows(state, k, FEATURES)
}
fn feature_rows(state: &UiState, k: &Kit, features: &'static [(&str, &[&str])]) -> Vec<El> {
    let snap = &state.snapshot;
    let advice = recommendations::Advice::for_state(state);
    let mut rows = vec![hint(
        &format!(
            "Installed: {} · Shared components count once.",
            human_bytes(snap.models.iter().filter_map(|m| m.size_bytes).sum())
        ),
        k,
    )];
    rows.push(setting_row(
        "Model licenses",
        "Review the terms before downloading. The pretrained openWakeWord models are for noncommercial use. Orpheus: Built with Llama. Fish S2: Built with Fish Audio.",
        Button::new("Licenses")
            .on_press(|_: &mut UiState| open_external_url(MODEL_LICENSES))
            .build(k),
        k,
    ));
    for &(label, ids) in features {
        let mut bytes = 0;
        let mut done = 0;
        let mut missing = vec![];
        let mut active = vec![];
        let mut details = vec![];
        let mut error = None;
        for id in ids {
            let Some(m) = snap.models.iter().find(|m| m.id == *id) else {
                continue;
            };
            details.push(format!(
                "{} · {}",
                m.label,
                if m.installed {
                    "installed".into()
                } else {
                    human_bytes(m.expected_bytes)
                }
            ));
            if m.installed {
                continue;
            }
            missing.push(m.id.clone());
            bytes += m.expected_bytes;
            if let Some(dl) = snap.model_downloads.iter().find(|d| d.model_id == m.id) {
                match dl.state {
                    DownloadState::Downloading | DownloadState::Extracting => {
                        active.push(m.id.clone());
                        done += dl.downloaded_bytes;
                    }
                    DownloadState::Failed => error = dl.error.clone(),
                    _ => {}
                }
            }
        }
        if details.len() != ids.len() {
            continue;
        }
        let installed = missing.is_empty();
        let manual = kova_core::find_model_spec(ids[0]).is_some_and(|s| s.manual_only());
        let running = !active.is_empty()
            && (active.iter().any(|id| id == ids[0]) || !missing.iter().any(|id| id == ids[0]));
        let mut status = if installed {
            "Installed".into()
        } else if manual {
            format!("Manual setup · {} · See Voice for instructions", human_bytes(bytes))
        } else if running {
            format!("{} / {}", human_bytes(done), human_bytes(bytes))
        } else {
            format!("{} to download", human_bytes(bytes))
        };
        let tier = match ids[0] {
            "kokoro" => advice.label(TtsBackendKind::Kokoro, snap.config.tts.fish_quant),
            "orpheus" => advice.label(TtsBackendKind::Orpheus, snap.config.tts.fish_quant),
            id => id.strip_prefix("fish_s2_").and_then(FishS2Quant::parse)
                .map_or("", |q| advice.label(TtsBackendKind::FishS2, q)),
        };
        if !tier.is_empty() {
            status.push_str(&format!(" · {tier}"));
        }
        if let Some(err) = error {
            status.push_str(&format!(" · {err}"));
        }
        let expanded = state.panel.expanded.contains(label);
        if expanded {
            status.push_str(&format!("\n{}", details.join("\n")));
        }
        let actions = row()
            .gap(6.)
            .child(
                Button::new(if expanded { "Less" } else { "Details" })
                    .variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut UiState| {
                        if !s.panel.expanded.remove(label) {
                            s.panel.expanded.insert(label.into());
                        }
                    })
                    .build(k),
            )
            .child(
                Button::new(if manual {
                    "View files"
                } else if installed {
                    "Remove"
                } else if running {
                    "Cancel"
                } else {
                    "Install"
                })
                .on_press(move |s: &mut UiState| {
                    if manual {
                        open_external_url(FISH_FILES);
                    } else if installed {
                        // Remove the unique model first. Keep dependencies while another variant is installed or downloading.
                        for &id in ids {
                            if dependency_in_use(&s.snapshot, label, id) {
                                continue;
                            }
                            s.send(ControlRequest::DeleteModel {
                                model_id: id.into(),
                            });
                        }
                    } else if running {
                        for id in &active {
                            if dependency_in_use(&s.snapshot, label, id) {
                                continue;
                            }
                            s.send(ControlRequest::CancelModelDownload {
                                model_id: id.clone(),
                            });
                        }
                    } else {
                        for id in &missing {
                            if active.contains(id) {
                                continue;
                            }
                            s.send(ControlRequest::DownloadModel {
                                model_id: id.clone(),
                            });
                        }
                    }
                })
                .build(k),
            );
        rows.push(setting_row(label, &status, actions, k));
    }
    rows
}

fn dependency_in_use(snap: &RuntimeSnapshot, label: &str, id: &str) -> bool {
    FEATURES.iter().any(|&(other, deps)| {
        other != label
            && deps.contains(&id)
            && (snap.models.iter().any(|m| m.id == deps[0] && m.installed)
                || snap.model_downloads.iter().any(|d| {
                    d.model_id == deps[0]
                        && matches!(
                            d.state,
                            DownloadState::Downloading | DownloadState::Extracting
                        )
                }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn vulkan_file_probe_reads_and_removes_private_report() {
        let report = vulkan_file_report(Command::new("sh").args([
            "-c",
            r#"[ "$0" = --text ] && [ "$1" = --output ] || exit 1
               echo ignored
               printf '%s' "$2" > "$2""#,
        ]))
        .unwrap();
        let path = std::path::Path::new(&report);
        assert!(path.ends_with("vulkan.txt"));
        assert!(!path.parent().unwrap().exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stalled_probe_is_killed_and_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let start = Instant::now();
        let result = command_with_timeout(
            Command::new("sh").args([
                "-c",
                r#"echo $$ > "$1"; echo partial; exec sleep 10"#,
                "probe",
                pid_file.to_str().unwrap(),
            ]),
            Duration::from_millis(300),
        );
        assert!(result.is_none());
        assert!(start.elapsed() < Duration::from_secs(3));
        let pid = fs::read_to_string(pid_file).unwrap();
        assert!(!std::path::Path::new("/proc").join(pid.trim()).exists());
    }

    #[cfg(unix)]
    #[test]
    fn probe_drains_large_stdout_before_exit() {
        let output = command("sh", &["-c", "head -c 1048576 /dev/zero; echo end"]).unwrap();
        assert_eq!(output.len(), 1048576 + 3);
        assert!(output.ends_with("end"));
    }

    #[cfg(unix)]
    #[test]
    fn failed_probe_discards_partial_output() {
        assert!(command("sh", &["-c", "echo partial; exit 1"]).is_none());
        assert!(command("head", &["-c", "8388609", "/dev/zero"]).is_none());
    }

    #[test]
    #[ignore = "manual hardware check with local Vulkan drivers"]
    fn recommendations_local_vulkan_probe() {
        let report = vulkan_report().expect("vulkaninfo");
        let (name, bytes) = recommendations::vulkan_device_zero(&report).unwrap();
        eprintln!("Vulkan device 0: {name}, {bytes} bytes");
        if kova_voice::HAS_ORPHEUS {
            let (ggml_name, ggml_bytes) = kova_voice::voice_gpu().unwrap();
            eprintln!("ggml: {ggml_name}, {ggml_bytes} bytes");
            assert_eq!(name, ggml_name);
        }
    }

    #[test]
    fn voice_recommendations_render_without_switching_engines() {
        for dark in [true, false] {
            let mut state = preview_state(NavPage::Voice);
            state.snapshot.config.tts.backend = TtsBackendKind::Kokoro;
            state.snapshot.native_engines.s2_installed = true;
            state.panel.system.hardware = Some(Hardware {
                gpu: Some(("Test GPU".into(), 8 << 30)),
                disk: String::new(),
                audio_ready: true,
            });
            let mut rt = rune::Runtime::new(state, view, (890., 530.), rune::Env::new(dark, 1.0));
            rt.frame(0.);
            assert!(rt.find("voice-recommendation").is_some());
            assert_eq!(rt.state.snapshot.config.tts.backend, TtsBackendKind::Kokoro);
            assert!(recommendations::Advice::for_state(&rt.state).summary().contains("Fish S2 Q8_0"));
        }
    }

    #[test]
    fn shared_tokenizer_survives_removing_a_fish_quantization() {
        let mut snap = preview_state(NavPage::Models).snapshot;
        let tokenizer = "fish_s2_tokenizer";
        for m in &mut snap.models {
            m.installed = matches!(
                m.id.as_str(),
                "fish_s2_q4_k_m" | "fish_s2_q5_k_m" | "fish_s2_tokenizer"
            );
        }
        assert!(dependency_in_use(&snap, "Fish S2 · Q4", tokenizer));
        snap.models
            .iter_mut()
            .find(|m| m.id == "fish_s2_q5_k_m")
            .unwrap()
            .installed = false;
        assert!(!dependency_in_use(&snap, "Fish S2 · Q4", tokenizer));
    }

    #[test]
    fn portable_settings_exclude_servers_session_ids_and_tokens() {
        let mut cfg = preview_state(NavPage::General).snapshot.config;
        cfg.tts.remote_base_url = "https://secret@example.org".into();
        cfg.ambient.openai_base_url = "https://secret@example.org".into();
        cfg.panel.text_scale = 1.25;
        let mut portable = json!({});
        transfer(&mut portable, &serde_json::to_value(cfg).unwrap(), None);
        assert_eq!(portable["panel"]["text_scale"], 1.25);
        assert!(!portable.to_string().contains("secret"));
        assert!(portable.get("brain").is_none());
        assert!(portable.get("connections").is_none());
        let mut dest = serde_json::to_value(KovaConfig::default()).unwrap();
        transfer(
            &mut dest,
            &json!({"brain":{"session_id":"foreign"},"panel":{"text_scale":1.5}}),
            None,
        );
        assert_eq!(dest["panel"]["text_scale"], 1.5);
        assert!(dest["brain"]["session_id"].is_null());
    }
}
