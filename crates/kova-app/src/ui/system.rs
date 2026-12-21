use super::*;
use kova_core::{KovaConfig, config::PanelPreferences};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    process::{Command, Stdio},
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Backup {
    #[serde(default)]
    history: Option<Vec<ChatEntry>>,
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
            "mode",
            "destination",
            "continuous",
            "wake",
            "formatting",
            "symbols",
            "start_by_voice",
            "start_phrases",
            "cancel_phrases",
            "delete_phrases",
            "preview_stats",
            "fillers",
            "history_days",
            "stop_phrase",
            "live_text",
            "signature",
            "signature_text",
            "signature_same_line",
            "keep_clipboard",
            "send_phrase",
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
            "finish_phrases",
            "wake_threshold",
            "kws_threshold",
            "cue_enabled",
            "cue_volume",
            "microphone_level",
            "speech_volume",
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
            "diagnostics_enabled",
            "detailed_logging",
            "record_activity",
            "dataset_logging_enabled",
            "wake_replay",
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
    (
        "",
        &[
            "output_mode",
            "chat_width",
            "show_tool_summary",
            "mute_speakers_assistant",
            "mute_speakers_dictation",
            "pause_media_assistant",
            "pause_media_dictation",
        ],
    ),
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
    if section.is_none_or(|s| s == "tts" || s.is_empty())
        && matches!(
            source["tts"]["backend"].as_str(),
            Some("maya1" | "qwen3_tts" | "fish_s2")
        )
    {
        if let Some(tts) = target.get_mut("tts").and_then(Value::as_object_mut) {
            tts.remove("backend");
        }
        target["output_mode"] = json!(OutputMode::ChatOnly);
    }
}
fn portable_preferences(source: &Value) -> Value {
    let mut target = json!({});
    transfer(&mut target, source, None);
    target
}
fn validate_preferences(config: &KovaConfig) -> anyhow::Result<()> {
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
    Ok(())
}
// Restored backups must never opt a device into new recording. Turning an
// already enabled flag off remains allowed.
fn preserve_disabled_opt_ins(
    current: &KovaConfig,
    config: &mut KovaConfig,
) -> Vec<(&'static str, &'static str)> {
    let mut skipped = Vec::new();
    if !current.dictation.preview_stats && config.dictation.preview_stats {
        config.dictation.preview_stats = false;
        skipped.push(("preview_stats", "Preview diagnostics"));
    }
    if !current.ambient.diagnostics_enabled && config.ambient.diagnostics_enabled {
        config.ambient.diagnostics_enabled = false;
        skipped.push(("diagnostics_enabled", "Record diagnostics"));
    }
    if !current.ambient.wake_replay && config.ambient.wake_replay {
        config.ambient.wake_replay = false;
        skipped.push(("wake_replay", "Wake replay"));
    }
    if !current.ambient.record_activity && config.ambient.record_activity {
        config.ambient.record_activity = false;
        skipped.push(("record_activity", "Listening activity history"));
    }
    if !current.ambient.detailed_logging && config.ambient.detailed_logging {
        config.ambient.detailed_logging = false;
        skipped.push(("detailed_logging", "Detailed logging"));
    }
    if !current.ambient.dataset_logging_enabled && config.ambient.dataset_logging_enabled {
        config.ambient.dataset_logging_enabled = false;
        skipped.push(("dataset_logging_enabled", "Gatekeeper dataset"));
    }
    skipped
}
fn merge_preferences(
    current: &KovaConfig,
    source: &Value,
    section: Option<&str>,
) -> anyhow::Result<(KovaConfig, Vec<(&'static str, &'static str)>)> {
    let mut merged = serde_json::to_value(current)?;
    transfer(&mut merged, source, section);
    let mut config: KovaConfig = serde_json::from_value(merged)
        .map_err(|_| anyhow::anyhow!("These settings are incompatible with Kova."))?;
    validate_preferences(&config)?;
    let skipped = preserve_disabled_opt_ins(current, &mut config);
    Ok((config, skipped))
}
fn skipped_opt_in_note(skipped: &[&str]) -> Option<String> {
    (!skipped.is_empty()).then(|| {
        format!(
            "These options will stay off on this device: {}. You can turn them on in Diagnostics.",
            skipped.join(", ")
        )
    })
}
fn read_backup(path: &Path) -> anyhow::Result<Backup> {
    let folder = path.join("config.toml");
    anyhow::ensure!(path.exists(), "That path doesn't exist or can't be opened.");
    let from_folder = path.is_dir() || path.file_name().is_some_and(|f| f == "config.toml");
    let path = if path.is_dir() {
        folder.as_path()
    } else {
        path
    };
    anyhow::ensure!(path.is_file(), "This folder has no config.toml file.");
    anyhow::ensure!(
        path.metadata()?.len() <= 128 * 1024 * 1024,
        "The backup exceeds 128 MiB."
    );
    let bytes = fs::read(path)?;
    let backup: Backup = if from_folder || bytes.starts_with(b"PK") {
        // Read one bounded entry in memory. A restore never extracts paths or imports server credentials.
        let mut raw=String::new();
        if from_folder {
            raw = String::from_utf8(bytes)
                .map_err(|_| anyhow::anyhow!("The config.toml file isn't readable text."))?;
        } else {
            let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
                .map_err(|_| anyhow::anyhow!("The ZIP is damaged or incomplete."))?;
            let portable = zip.index_for_name("backup.json").is_some();
            anyhow::ensure!(
                portable || zip.index_for_name("config.toml").is_some(),
                "The ZIP has no backup.json or config.toml at the top level."
            );
            zip.by_name(if portable {
                "backup.json"
            } else {
                "config.toml"
            })?
            .take(64 * 1024 * 1024 + 1)
            .read_to_string(&mut raw)?;
            anyhow::ensure!(raw.len() <= 64 * 1024 * 1024, "Settings backup too large.");
            if portable {
                let b: Backup = serde_json::from_str(&raw)
                    .map_err(|_| anyhow::anyhow!("The ZIP contains invalid Kova backup data."))?;
                anyhow::ensure!(b.version == 1, "Unknown settings version.");
                return Ok(b);
            }
        }
        anyhow::ensure!(raw.len() <= 64 * 1024 * 1024, "Settings backup too large.");
        anyhow::ensure!(
            raw.lines().any(|l| matches!(
                l.trim(),
                "[panel]" | "[dictation]" | "[brain]" | "[voice]" | "[tts]"
            )),
            "The config.toml file has no recognizable Kova settings."
        );
        let cfg =
            KovaConfig::parse_file(&raw).map_err(|_| anyhow::anyhow!("Invalid Kova settings."))?;
        Backup {
            version: 1,
            preferences: serde_json::to_value(&cfg)?,
            vocabulary: Some(cfg.vocabulary),
            skills: vec![],
            history: None,
        }
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("This file isn't a readable Kova backup."))?
    };
    anyhow::ensure!(backup.version == 1, "Unsupported backup version.");
    Ok(backup)
}

fn write_backup(path: &Path, b: &Backup) -> anyhow::Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec(b)?;
    anyhow::ensure!(bytes.len() <= 64 * 1024 * 1024, "Backup exceeds 64 MiB.");
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    let mut zip = zip::ZipWriter::new(file.as_file_mut());
    zip.start_file(
        "backup.json",
        zip::write::SimpleFileOptions::default().unix_permissions(0o600),
    )?;
    zip.write_all(&bytes)?;
    zip.finish()?.sync_all()?;
    anyhow::ensure!(
        serde_json::to_vec(&read_backup(file.path())?)? == bytes,
        "Could not verify the backup."
    );
    file.persist(path)?;
    Ok(())
}

pub(super) fn import_setup(s: &mut UiState, path: &std::path::Path) -> anyhow::Result<()> {
    let backup = read_backup(path)?;
    anyhow::ensure!(
        backup
            .preferences
            .as_object()
            .is_some_and(|p| !p.is_empty()),
        "Choose a backup containing settings. Restore chat-only backups in Preferences."
    );
    anyhow::ensure!(
        backup
            .history
            .iter()
            .flatten()
            .all(|e| e.attachments.is_empty()),
        "Only text chat can be restored."
    );
    let mut current = serde_json::to_value(&s.snapshot.config)?;
    for section in ["dictation", "voice", "tts", ""] {
        transfer(&mut current, &backup.preferences, Some(section));
    }
    let mut config:KovaConfig=serde_json::from_value(current)
        .map_err(|_|anyhow::anyhow!("These settings are incompatible with Kova."))?;
    preserve_disabled_opt_ins(&s.snapshot.config, &mut config);
    config.voice.clamp();
    if !config.voice.stt_model.available() {
        let fallback = config.voice.stt_model.effective();
        s.notice = Some((format!(
            "This build uses {} for speech recognition. Your saved {} choice is kept for builds that support it.",
            fallback.label(),
            config.voice.stt_model.label()
        ), false));
    }
    config.tts.clamp();
    if let Some(terms) = backup.vocabulary {
        config.vocabulary = terms;
    }
    s.snapshot.config = config;
    s.draft.mode_chosen = true;
    s.draft.imported = true;
    s.draft.history = backup.history;
    Ok(())
}

fn apply_preferences(
    s: &mut UiState,
    data: &Value,
    section: Option<&str>,
    vocab: Option<Vec<VocabEntry>>,
    skills: &[Package],
) -> anyhow::Result<()> {
    let (mut config, _) = merge_preferences(&s.snapshot.config, data, section)?;
    if let Some(terms) = vocab {
        config.vocabulary = terms;
    }
    s.tts_inputs_synced = false;
    s.address_phrases_synced = false;
    s.stop_phrases_synced = false;
    s.finish_phrases_synced = false;
    s.wake_phrases_synced = false;
    let installed = Package::restore_all(&config, skills)?;
    s.cmd_tx
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Daemon disconnected"))?
        .send((ControlRequest::UpdateConfig { config }, Some(installed)))
        .map_err(|_| anyhow::anyhow!("Daemon disconnected"))?;
    Ok(())
}
#[test]
fn local_chat_and_settings_can_be_restored_independently() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("combined.zip");
    let entry = ChatEntry {
        id: "example".into(),
        timestamp_ms: 7,
        role: TurnRole::User,
        title: None,
        markdown: "hello".into(),
        attachments: vec![],
        tools_used: vec![],
        spoken: false,
    };
    let backup = Backup {
        history: Some(vec![entry.clone()]),
        version: 1,
        preferences: json!({"voice":{"cue_volume":11}}),
        vocabulary: None,
        skills: vec![],
    };
    write_backup(&path, &backup)?;
    for (settings, chat) in [(true, false), (false, true), (true, true)] {
        let mut s = UiState::default();
        s.panel.system.exclude_settings = !settings;
        s.panel.system.include_chat = chat;
        review_backup(&mut s, &path)?;
        let data = s.panel.system.pending.unwrap();
        assert_eq!(data.preferences.get("voice").is_some(), settings);
        assert_eq!(data.history, chat.then(|| vec![entry.clone()]));
    }
    let log = tmp.path().join("chat.jsonl");
    crate::daemon::replace_chat_log(&log, &[entry.clone()])?;
    assert_eq!(
        serde_json::from_str::<ChatEntry>(&fs::read_to_string(log)?)?,
        entry
    );
    Ok(())
}

#[test]
fn restore_keeps_saved_input_model_and_custom_folder() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("settings.zip");
    let backup = Backup {
        history: None,
        version: 1,
        preferences: json!({"voice":{"cue_volume":11}}),
        vocabulary: None,
        skills: vec![],
    };
    write_backup(&path, &backup)?;
    let mut s = UiState::default();
    let model = SttModel::ALL
        .into_iter()
        .find(|&model| !model.available())
        .unwrap_or(SttModel::Sherpa);
    let custom = std::path::PathBuf::from("/custom/asr");
    s.snapshot.config.voice.stt_model = model;
    s.snapshot.config.voice.stt_model_dir = custom.clone();
    import_setup(&mut s, &path)?;
    assert_eq!(s.snapshot.config.voice.stt_model, model);
    assert_eq!(s.snapshot.config.voice.stt_model_dir, custom);
    assert_eq!(s.snapshot.config.voice.cue_volume, 11);
    if model.available() {
        assert!(s.notice.is_none());
    } else {
        let (text, error) = s.notice.as_ref().expect("fallback notice");
        assert!(!error);
        assert!(text.contains(model.label()));
        assert!(text.contains(model.effective().label()));
    }
    Ok(())
}

pub(super) fn source_picker(k: &Kit, select: fn(&mut UiState, TextEdit)) -> El {
    Button::new("Browse…")
        .on_press(move |_: &mut UiState, tx: &mut Tx| {
            let opts = FileDialogOptions::default()
                .filter("Kova backup ZIP or config.toml", &["zip", "toml"])
                .allow_directories(true);
            tx.open_file(opts, move |s: &mut UiState, r, _| {
                dialog(s, r, |s, path| {
                    select(s, TextEdit::new(path.to_string_lossy()));
                    Ok(())
                })
            })
        })
        .build(k)
        .key("browse-settings")
}

pub(super) fn source_hint(error: Option<&str>, ready: bool, k: &Kit) -> El {
    let help =
        "Browse for a Kova backup ZIP or config.toml, or paste the folder containing config.toml.";
    if let Some(reason) = error {
        text(format!("{reason} {help}"))
            .font(k.ty.caption())
            .color(k.c.danger.fg)
            .wrap()
            .key("settings-path-error")
    } else {
        hint(
            if ready {
                "Settings ready. Kova skips completed steps."
            } else {
                help
            },
            k,
        )
    }
}

fn check_restore(s: &mut UiState, input: TextEdit) {
    let path = Path::new(input.text.trim());
    s.panel.system.pending = None;
    s.panel.system.restore_skipped.clear();
    let error = if input.text.trim().is_empty() {
        None
    } else {
        review_backup(s, path).err().map(|e| e.to_string())
    };
    s.panel.system.restore_error = error;
    s.panel.system.restore_path = input;
}

fn recheck_restore(s: &mut UiState) {
    let input = std::mem::take(&mut s.panel.system.restore_path);
    check_restore(s, input);
}

fn review_backup(s: &mut UiState, path: &Path) -> anyhow::Result<()> {
    let sys = &mut s.panel.system;
    sys.pending = None;
    sys.restore_skipped.clear();
    let mut backup = read_backup(path)?;
    let mut preferences = portable_preferences(&backup.preferences);
    if !sys.exclude_settings && preferences.as_object().is_some_and(|p| !p.is_empty()) {
        let (_, skipped) = merge_preferences(&s.snapshot.config, &preferences, None)?;
        for (key, _) in &skipped {
            let group = if *key == "preview_stats" { "dictation" } else { "ambient" };
            preferences[group][*key] = json!(false);
        }
        sys.restore_skipped = skipped.iter().map(|(_, label)| *label).collect();
    }
    if !sys.include_chat {
        backup.history = None;
    }
    if sys.exclude_settings {
        preferences = json!({});
        backup.vocabulary = None;
        backup.skills.clear();
    }
    backup.preferences = preferences;
    anyhow::ensure!(
        backup
            .preferences
            .as_object()
            .is_some_and(|p| !p.is_empty())
            || backup.history.is_some(),
        "Select settings or local chat available in this backup."
    );
    anyhow::ensure!(
        backup
            .history
            .iter()
            .flatten()
            .all(|e| e.attachments.is_empty()),
        "Only text chat can be restored."
    );
    sys.pending = Some(backup);
    Ok(())
}

pub(super) fn general_controls(state: &UiState, k: &Kit, mut page: El) -> El {
    let sys = &state.panel.system;
    let options = row()
        .flex_wrap()
        .gap(12.)
        .child(
            Switch::new(!sys.exclude_settings)
                .label("Settings")
                .on_toggle(|s: &mut UiState| {
                    s.panel.system.pending = None;
                    s.panel.system.exclude_settings ^= true;
                    recheck_restore(s);
                })
                .build(k),
        )
        .child(
            Switch::new(sys.include_chat)
                .label("Local chat text")
                .on_toggle(|s: &mut UiState| {
                    s.panel.system.pending = None;
                    s.panel.system.include_chat ^= true;
                    recheck_restore(s);
                })
                .build(k),
        )
        .child(
            Switch::new(sys.backup_vocab)
                .disabled(sys.exclude_settings)
                .label("Include vocabulary")
                .on_toggle(|s: &mut UiState| s.panel.system.backup_vocab ^= true)
                .build(k),
        )
        .child(
            Switch::new(sys.backup_skills)
                .disabled(sys.exclude_settings)
                .label("Include enabled personal skills")
                .on_toggle(|s: &mut UiState| s.panel.system.backup_skills ^= true)
                .build(k),
        );
    let actions = row()
        .gap(8.)
        .child(
            Button::new("Run setup")
                .on_press(|s: &mut UiState| {
                    onboarding::reopen(s);
                })
                .build(k),
        )
        .child(
            Button::new("Export ZIP")
                .disabled(sys.exclude_settings && !sys.include_chat)
                .on_press(|_: &mut UiState, tx: &mut Tx| {
                    tx.save_file(
                        FileDialogOptions {
                            file_name: Some("Kova-backup.zip".into()),
                            ..Default::default()
                        },
                        |s: &mut UiState, r, _| {
                            dialog(s, r, |s, path| {
                                let cfg = &s.snapshot.config;
                                let mut preferences = json!({});
                                let settings = !s.panel.system.exclude_settings;
                                if settings {
                                    transfer(&mut preferences, &serde_json::to_value(cfg)?, None);
                                }
                                let history = if s.panel.system.include_chat {
                                    let log = KovaPaths::resolve().chat_log();
                                    let mut entries = Vec::new();
                                    if log.try_exists()? {
                                        anyhow::ensure!(
                                            log.metadata()?.len() <= 64 * 1024 * 1024,
                                            "Chat exceeds 64 MiB."
                                        );
                                        for line in fs::read_to_string(log)?.lines() {
                                            let mut entry: ChatEntry = serde_json::from_str(line)?;
                                            entry.attachments.clear();
                                            entries.push(entry);
                                        }
                                    }
                                    Some(entries)
                                } else {
                                    None
                                };
                                let backup = Backup {
                                    history,
                                    version: 1,
                                    preferences,
                                    vocabulary: (settings && s.panel.system.backup_vocab)
                                        .then(|| cfg.vocabulary.clone()),
                                    skills: if settings && s.panel.system.backup_skills {
                                        Package::personal(cfg)?
                                    } else {
                                        vec![]
                                    },
                                };
                                let mut output = path.to_owned();
                                if output.extension().is_none() {
                                    output.set_extension("zip");
                                    anyhow::ensure!(
                                        !output.exists(),
                                        "Choose another name. That ZIP already exists."
                                    );
                                }
                                write_backup(&output, &backup)?;
                                s.notice = Some(("Backup saved and verified.".into(), false));
                                Ok(())
                            })
                        },
                    )
                })
                .build(k),
        )
        .child(
            Button::new(if sys.confirm == Some("chat") {
                "Confirm clear local chat"
            } else {
                "Clear local chat"
            })
            .on_press(|s: &mut UiState| {
                if s.panel.system.confirm == Some("chat") {
                    s.panel.system.confirm = None;
                    s.send(ControlRequest::ClearChat);
                } else {
                    s.panel.system.confirm = Some("chat");
                }
            })
            .build(k),
        );
    page = page.child(section_card(
        "Backup and restore",
        vec![
            options,
            actions,
            row().gap(6.).w_full()
                .child(TextInput::new(&sys.restore_path).placeholder("Settings folder or backup ZIP")
                    .on_edit(|s:&mut UiState| &mut s.panel.system.restore_path)
                    .on_change(|s:&mut UiState,_|recheck_restore(s)).build(k).grow(1.).min_w(0.))
                .child(source_picker(k,check_restore)),
            source_hint(sys.restore_error.as_deref(),false,k),
            hint(
                "Choose what to export or restore. ZIPs are unencrypted and exclude credentials, device paths and attachments. Clearing local chat leaves OpenCode sessions intact.",
                k,
            ),
        ],
        k,
    ));
    if let Some(b) = &sys.pending {
        let current = serde_json::to_value(&state.snapshot.config).unwrap_or_default();
        let mut changes = vec![];
        if let Some(history) = &b.history {
            changes.push(format!(
                "Replace local chat with {} messages. OpenCode sessions stay unchanged.",
                history.len()
            ));
        }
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
        if let Some(note) = skipped_opt_in_note(&sys.restore_skipped) {
            changes.push(note);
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
                                    if b.preferences.as_object().is_some_and(|p| !p.is_empty())
                                        && let Err(err) = apply_preferences(
                                            s,
                                            &b.preferences,
                                            None,
                                            b.vocabulary,
                                            &b.skills,
                                        )
                                    {
                                        s.notice = Some((err.to_string(), true));
                                        return;
                                    }
                                    if let Some(entries) = b.history {
                                        s.send(ControlRequest::RestoreChat { entries });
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
    restore_path: TextEdit,
    restore_error: Option<String>,
    exclude_settings: bool,
    include_chat: bool,
    mcp: TextEdit,
    mcp_synced: bool,
    recorders: HashMap<&'static str, ShortcutRecorderState>,
    logs: String,
    filter: TextEdit,
    errors_only: bool,
    backup_vocab: bool,
    backup_skills: bool,
    pending: Option<Backup>,
    restore_skipped: Vec<&'static str>,
    confirm: Option<&'static str>,
    pub hardware: Option<Hardware>,
    checking_hardware: bool,
    loading_logs: bool,
    exporting_test: bool,
    delete_recording: Option<u64>,
}
pub(super) fn shortcut_count() -> String {
    format!("{} actions", KEYS.len())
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

    pub(super) fn keep_on_quit(&self, snap: &RuntimeSnapshot) -> bool {
        self.exporting_test || self.pending.is_some()
            || self.mcp_synced && self.mcp.text.trim() != snap.config.brain.mcp_bind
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
                let output = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok()
                    .and_then(|rt| rt.block_on(crate::diagnostics::panel_logs()))
                    .unwrap_or_else(|| "No logs available".into());
                handle.update(move |s, _| {
                    s.panel.system.logs = output;
                    s.panel.system.loading_logs = false;
                });
            });
        }
    }
}
#[cfg(unix)]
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
    #[cfg(test)]
    pub(super) fn test_gpu(bytes: u64) -> Self {
        Self { gpu: Some(("Test GPU".into(), bytes)), disk: String::new(), audio_ready: true }
    }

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
fn missing_listening_models(snap: &RuntimeSnapshot) -> usize {
    let input = snap.config.voice.stt_model.effective();
    snap.models
        .iter()
        .filter(|m| {
            [
                "silero_vad",
                input.id(),
                if snap.config.voice.wake_engine == WakeWordEngine::SherpaKws {
                    "kws"
                } else {
                    "openwakeword"
                },
            ]
            .contains(&m.id.as_str())
                && !m.installed
        })
        .count()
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
    let missing = missing_listening_models(snap);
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
        recommendations::Advice::for_state(state).summary()
    }
}

fn export_test(s: &mut UiState, destination: &Path, id: u64) -> anyhow::Result<()> {
    anyhow::ensure!(id == s.snapshot.support_session, "Recording changed. Select Export again.");
    anyhow::ensure!(id != 0 && !s.snapshot.support_active && !s.snapshot.support_saving, "Wait for recording to finish saving.");
    export_zip(s, destination, Some(id))
}

fn export_logs(s: &mut UiState, destination: &Path) -> anyhow::Result<()> {
    export_zip(s, destination, None)
}

fn export_zip(s: &mut UiState, destination: &Path, session: Option<u64>) -> anyhow::Result<()> {
    let handle = s.ui_handle.clone().ok_or_else(|| anyhow::anyhow!("Panel is unavailable"))?;
    let dest = destination.to_owned();
    s.panel.system.exporting_test = true;
    std::thread::spawn(move || {
        let result = (|| -> anyhow::Result<(usize,usize)> {
            let paths = KovaPaths::resolve();
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let request = match session {
                Some(session) => ControlRequest::SupportReport { session },
                None => ControlRequest::DiagnosticReport,
            };
            let data = match rt.block_on(crate::ipc::send_request(&paths, &request))? {
                ControlResponse::Ok {message:Some(data),..} => data,
                ControlResponse::Error {message} => anyhow::bail!("{message}"),
                _ => anyhow::bail!("No support report available."),
            };
            let Some(id) = session else {
                return crate::support_archive::export_diagnostics(&dest, &data);
            };
            let root = paths.state_dir.join("support").join(id.to_string());
            crate::support_archive::export(&dest, &root, &data)
        })();
        handle.update(move |s, _| {
            s.panel.system.exporting_test = false;
            s.notice = Some(match result {
                Ok(_) if session.is_none() => ("Saved diagnostics ZIP without audio or transcripts.".into(), false),
                Ok((clips, skipped)) => (format!("Saved ZIP with {clips} audio clips. {skipped} omitted. Review before sharing."), skipped > 0 || clips == 0),
                Err(e) => (format!("Couldn't save the test: {e:#}"), true),
            });
        });
    });
    Ok(())
}

pub(super) fn diagnostics(state: &UiState, k: &Kit, mut page: El) -> El {
    let snap = &state.snapshot;
    let sys = &state.panel.system;
    {
        let active = snap.support_active;
        let session = snap.support_session;
        let confirming = sys.delete_recording == Some(session);
        let button = if active { "Stop recording" } else if snap.support_saving { "Saving recording…" } else { "Start 15-minute recording" };
        page = page.child(section_card("Microphone diagnostics", vec![
            hint("Records microphone audio between wake words, dictation, transcripts, typed requests, device names, settings and reply delivery events. Only start with everyone's permission. Avoid passwords and private conversations.", k),
            hint("Stops after 15 minutes or when you stop it. Mute or pause to skip audio. Export before starting another test or quitting Kova. Nothing is uploaded automatically.", k),
            hint("Raw recordings stay on this device after export. Kova keeps up to five tests and checks for recordings older than 72 hours at startup and hourly while running. Review the unencrypted ZIP before sharing.", k),
            row().flex_wrap().gap(6.)
                .child(Button::new(button).disabled(!active && (sys.exporting_test || snap.support_saving))
                    .on_press(move |s: &mut UiState| s.send(ControlRequest::SupportRecording { start: !active })).build(k))
                .child(Button::new(if sys.exporting_test { "Saving…" } else { "Export private ZIP" })
                    .disabled(sys.exporting_test || active || snap.support_saving || snap.support_session == 0)
                    .on_press(move |_: &mut UiState, tx: &mut Tx| tx.save_file(
                        FileDialogOptions {file_name:Some("Kova export.zip".into()),..Default::default()},
                        move |s: &mut UiState,r,_| dialog(s,r,|s,p| export_test(s,p,session))
                    )).build(k))
                .child(Button::new(if confirming { "Confirm deletion" } else { "Delete recording" })
                    .disabled(sys.exporting_test || active || snap.support_saving || session == 0)
                    .on_press(move |s: &mut UiState| {
                        if confirming {
                            s.panel.system.delete_recording = None;
                            s.send(ControlRequest::DeleteRecording { session });
                        } else {
                            s.panel.system.delete_recording = Some(session);
                        }
                    }).build(k)),
        ], k));
    }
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
    page = page.child(section_card("Technical diagnostics", vec![
        toggle("Detailed logging",
            "Keep up to 4,096 technical events in memory without audio or transcripts. Turn off to freeze the log. Turning it back on clears previous events.",
            snap.config.ambient.detailed_logging, |c, on| c.ambient.detailed_logging = on, k),
        Button::new("Export diagnostics ZIP").disabled(sys.exporting_test)
            .on_press(|_: &mut UiState, tx: &mut Tx| tx.save_file(
                FileDialogOptions {file_name:Some("Kova diagnostics.zip".into()),..Default::default()},
                |s: &mut UiState,r,_| dialog(s,r,export_logs)
            )).build(k),
    ], k));
    let mut listening = vec![toggle(
        "Record diagnostics",
        if snap.config.ambient.diagnostics_enabled {
            "Record the selected items below. Listening, replies and dictation work as usual."
        } else {
            "Listening history and the options below are off. This does not stop a microphone recording or detailed logging."
        },
        snap.config.ambient.diagnostics_enabled,
        |c, on| c.ambient.diagnostics_enabled = on,
        k,
    )];
    listening.push(toggle(
        "Preview diagnostics",
        "Count live text revisions during dictation. The diagnostic log contains counts only.",
        snap.config.dictation.preview_stats,
        |c, v| c.dictation.preview_stats = v,
        k,
    ));
    if snap.config.ambient.diagnostics_enabled && snap.config.dictation.preview_stats {
        let stats = &snap.dictation.stats;
        listening.push(hint(
            &format!(
                "{} updates · {} revisions · largest revision reached back {} words",
                stats.updates, stats.revisions, stats.largest_backtrack
            ),
            k,
        ));
    }
    listening.push(toggle(
            "Wake replay",
            "During a microphone diagnostic recording, include up to 30 seconds of audio and a local transcript before each wake.",
            snap.config.ambient.wake_replay,
            |c, on| c.ambient.wake_replay = on,
            k,
        ));
    if snap.config.gatekeeper_active() {
        listening.push(toggle(
            "Listening activity history",
            "Keep recent transcripts and Gatekeeper decisions in memory for this page.",
            snap.config.ambient.record_activity,
            |c, on| c.ambient.record_activity = on,
            k,
        ));
        listening.push(toggle(
            "Gatekeeper dataset",
            "Save transcripts, recent context, voice match scores and decisions to local Parquet files until deleted.",
            snap.config.ambient.dataset_logging_enabled,
            |c, on| c.ambient.dataset_logging_enabled = on,
            k,
        ));
    }
    let gate_time = if snap.config.gatekeeper_active() {
        format!("   ·   Gatekeeper {}", timing(gate))
    } else { String::new() };
    page = page.child(section_card("Listening diagnostics", listening, k))
        .child(health(state, k)).child(section_card(
        "Last measured latency",
        vec![hint(
            &format!(
                "Transcription {}{}   ·   Brain {}   ·   Speech {}",
                timing(snap.timings.transcription),
                gate_time,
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

fn save_shortcut(s: &mut UiState, id: &'static str, value: Option<String>) {
    let mut config = s.snapshot.config.clone();
    if id == "overlay" {
        config.overlay.toggle_hotkey = value;
    } else if let Some(v) = value {
        config.panel.shortcuts.insert(id.into(), v);
    } else {
        config.panel.shortcuts.remove(id);
    }
    s.send(ControlRequest::UpdateConfig { config });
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
        let config = &s.snapshot.config;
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
        save_shortcut(s, id, value);
        Ok(())
    })
    .build(k);
    let cfg = &state.snapshot.config;
    let assigned = if id == "overlay" {
        cfg.overlay.toggle_hotkey.is_some()
    } else {
        cfg.panel.shortcuts.contains_key(id)
    };
    let mut controls = row().gap(6.).center_y()
        .child(record.help("Record a shortcut. Backspace clears it."));
    if assigned {
        controls = controls.child(
            Button::new("Clear")
                .on_press(move |s: &mut UiState| {
                    s.panel.system.recorders.insert(id, ShortcutRecorderState::new(None));
                    save_shortcut(s, id, None);
                })
                .build(k)
                .key(format!("clear-hotkey-{id}")),
        );
    }
    setting_row(label, "", controls, k)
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
    let active_input = snap.config.voice.stt_model.effective();
    let mut rows = vec![hint(
        &format!(
            "Installed: {} · Shared components count once.",
            human_bytes(snap.models.iter().filter_map(|m| m.size_bytes).sum())
        ),
        k,
    )];
    for &(label, deps) in features {
        let ids: Vec<_> = deps.iter().map(|&id| {
            if id == "parakeet_stt" { active_input.id() } else { id }
        }).collect();
        let mut bytes = 0;
        let mut done = 0;
        let mut missing = vec![];
        let mut active = vec![];
        let mut details = vec![];
        let mut error = None;
        for id in &ids {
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
        let running = !active.is_empty()
            && (active.iter().any(|id| id == ids[0]) || !missing.iter().any(|id| id == ids[0]));
        let mut status = if installed {
            "Installed".into()
        } else if running {
            format!("{} / {}", human_bytes(done), human_bytes(bytes))
        } else {
            format!("{} to download", human_bytes(bytes))
        };
        let tier = match ids[0] {
            "kokoro" => advice.label(TtsBackendKind::Kokoro),
            "orpheus" => advice.label(TtsBackendKind::Orpheus),
            _ => "",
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
                Button::new(if installed {
                    "Remove"
                } else if running {
                    "Cancel"
                } else {
                    "Install"
                })
                .on_press(move |s: &mut UiState| {
                    if installed {
                        // Remove the unique model first. Keep dependencies while another variant is installed or downloading.
                        for &id in &ids {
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
    let active_input = snap.config.voice.stt_model.effective();
    let id = if id == active_input.id() { "parakeet_stt" } else { id };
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
    fn listening_model_check_uses_the_effective_input_model() {
        let Some(unavailable) = SttModel::ALL
            .into_iter()
            .find(|model| !model.available())
        else {
            return;
        };
        let mut snap = preview_state(NavPage::System).snapshot;
        snap.config.voice.stt_model = unavailable;
        snap.config.voice.wake_engine = WakeWordEngine::SherpaKws;
        let active = unavailable.effective();
        for model in &mut snap.models {
            model.installed = model.id == "silero_vad"
                || model.id == "kws"
                || model.id == active.id();
        }
        assert_eq!(missing_listening_models(&snap), 0);
        assert_eq!(snap.config.voice.stt_model, unavailable);
        let openwake = snap
            .models
            .iter_mut()
            .find(|model| model.id == active.id())
            .unwrap();
        openwake.installed = false;
        assert_eq!(missing_listening_models(&snap), 1);
    }

    #[test]
    fn voice_recommendations_render_without_switching_engines() {
        for dark in [true, false] {
            let mut state = preview_state(NavPage::Assistant);
            state.snapshot.config.tts.backend = TtsBackendKind::Kokoro;
            state.panel.system.hardware = Some(Hardware::test_gpu(8 << 30));
            let mut rt = rune::Runtime::new(state, view, (890., 530.), rune::Env::new(dark, 1.0));
            rt.frame(0.);
            assert!(rt.find("voice-recommendation").is_some());
            assert_eq!(rt.state.snapshot.config.tts.backend, TtsBackendKind::Kokoro);
            assert!(
                recommendations::Advice::for_state(&rt.state)
                    .summary()
                    .contains("Orpheus")
            );
        }
    }

    #[test]
    fn portable_settings_exclude_servers_session_ids_and_tokens() {
        let mut cfg = preview_state(NavPage::General).snapshot.config;
        cfg.tts.remote_base_url = "https://secret@example.org".into();
        cfg.ambient.openai_base_url = "https://secret@example.org".into();
        cfg.panel.text_scale = 1.25;
        cfg.voice.finish_phrases = "Wrap up now".into();
        cfg.pause_media_assistant = true;
        cfg.pause_media_dictation = true;
        cfg.ambient.detailed_logging = true;
        cfg.ambient.dataset_logging_enabled = true;
        cfg.ambient.dataset_dir = std::path::PathBuf::from("/device/private/datasets");
        cfg.ambient.allow_screen_capture = kova_core::config::ContextAccess::AnyTime;
        cfg.ambient.capture_speaker_context = true;
        let mut portable = json!({});
        transfer(&mut portable, &serde_json::to_value(&cfg).unwrap(), None);
        assert_eq!(portable["panel"]["text_scale"], 1.25);
        assert_eq!(portable["voice"]["finish_phrases"], "Wrap up now");
        assert_eq!(portable["pause_media_assistant"], true);
        assert_eq!(portable["pause_media_dictation"], true);
        assert_eq!(portable["ambient"]["detailed_logging"], true);
        assert_eq!(portable["ambient"]["dataset_logging_enabled"], true);
        assert!(portable["ambient"].get("dataset_dir").is_none());
        assert!(portable["ambient"].get("allow_screen_capture").is_none());
        assert!(portable["ambient"].get("capture_speaker_context").is_none());
        assert!(!portable.to_string().contains("secret"));
        assert!(!portable.to_string().contains("private/datasets"));
        assert!(portable.get("brain").is_none());
        assert!(portable.get("connections").is_none());
        let mut dest = serde_json::to_value(KovaConfig::default()).unwrap();
        let dataset = dest["ambient"]["dataset_dir"].clone();
        let consent = dest["ambient"]["allow_screen_capture"].clone();
        transfer(
            &mut dest,
            &json!({
                "brain":{"session_id":"foreign"},
                "panel":{"text_scale":1.5},
                "ambient":{
                    "detailed_logging":true,
                    "dataset_logging_enabled":true,
                    "dataset_dir":"/foreign/datasets",
                    "allow_screen_capture":"any_time"
                }
            }),
            None,
        );
        assert_eq!(dest["panel"]["text_scale"], 1.5);
        assert_eq!(dest["ambient"]["detailed_logging"], true);
        assert_eq!(dest["ambient"]["dataset_logging_enabled"], true);
        assert_eq!(dest["ambient"]["dataset_dir"], dataset);
        assert_eq!(dest["ambient"]["allow_screen_capture"], consent);
        assert!(dest["brain"]["session_id"].is_null());
        let defaults = serde_json::to_value(KovaConfig::default()).unwrap();
        transfer(&mut dest, &defaults, Some("voice"));
        assert_eq!(dest["voice"]["finish_phrases"], "I'm done Kova");
    }

    #[test]
    fn reset_all_preferences_disables_logging_and_preserves_paths_and_consent() {
        use kova_core::config::ContextAccess;

        let mut cfg = KovaConfig::default();
        cfg.ambient.diagnostics_enabled = true;
        cfg.ambient.detailed_logging = true;
        cfg.ambient.dataset_logging_enabled = true;
        cfg.ambient.record_activity = true;
        cfg.ambient.wake_replay = true;
        cfg.ambient.allow_screen_capture = ContextAccess::AnyTime;
        cfg.ambient.allow_clipboard_context = ContextAccess::Never;
        cfg.ambient.capture_speaker_context = true;
        let dataset = std::path::PathBuf::from("/device/datasets");
        let models = std::path::PathBuf::from("/device/models");
        cfg.ambient.dataset_dir = dataset.clone();
        cfg.tts.models_dir = models.clone();

        let defaults = serde_json::to_value(KovaConfig::default()).unwrap();
        let (reset, skipped) = merge_preferences(&cfg, &defaults, None).unwrap();
        assert!(skipped.is_empty());
        assert!(!reset.ambient.diagnostics_enabled);
        assert!(!reset.ambient.detailed_logging);
        assert!(!reset.ambient.dataset_logging_enabled);
        assert!(!reset.ambient.record_activity);
        assert!(!reset.ambient.wake_replay);
        assert_eq!(reset.ambient.dataset_dir, dataset);
        assert_eq!(reset.tts.models_dir, models);
        assert_eq!(reset.ambient.allow_screen_capture, ContextAccess::AnyTime);
        assert_eq!(reset.ambient.allow_clipboard_context, ContextAccess::Never);
        assert!(reset.ambient.capture_speaker_context);

        let (reset_listening, skipped) =
            merge_preferences(&cfg, &defaults, Some("ambient")).unwrap();
        assert!(skipped.is_empty());
        assert!(!reset_listening.ambient.detailed_logging);
        assert!(!reset_listening.ambient.dataset_logging_enabled);
        assert_eq!(reset_listening.ambient.dataset_dir, dataset);
    }

    #[test]
    fn merge_preferences_never_enables_disabled_logging_opt_ins() {
        let current = KovaConfig::default();
        let (config, skipped) = merge_preferences(
            &current,
            &json!({
                "dictation": {"preview_stats": true},
                "ambient": {
                    "diagnostics_enabled": true,
                    "wake_replay": true,
                    "record_activity": true,
                    "detailed_logging": true,
                    "dataset_logging_enabled": true,
                    "dataset_dir": "/foreign/device/datasets"
                }
            }),
            None,
        )
        .unwrap();
        assert!(!config.ambient.detailed_logging);
        assert!(!config.dictation.preview_stats);
        assert!(!config.ambient.diagnostics_enabled);
        assert!(!config.ambient.record_activity);
        assert!(!config.ambient.wake_replay);
        assert!(!config.ambient.dataset_logging_enabled);
        assert_eq!(config.ambient.dataset_dir, current.ambient.dataset_dir);
        assert_eq!(
            skipped.iter().map(|(_, label)| *label).collect::<Vec<_>>(),
            ["Preview diagnostics", "Record diagnostics", "Wake replay", "Listening activity history", "Detailed logging", "Gatekeeper dataset"]
        );
    }

    #[test]
    fn backup_review_skips_disabled_logging_opt_ins_and_excludes_paths_and_consent()
    -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("settings.zip");
        let backup = Backup {
            history: None,
            version: 1,
            preferences: json!({
                "ambient": {
                    "detailed_logging": true,
                    "dataset_logging_enabled": true,
                    "dataset_dir": "/foreign/device/datasets",
                    "allow_screen_capture": "any_time",
                    "capture_speaker_context": true
                },
                "brain": {"session_id": "foreign"},
                "connections": [{"id": "foreign"}]
            }),
            vocabulary: None,
            skills: vec![],
        };
        write_backup(&path, &backup)?;
        let mut s = UiState::default();
        let dataset = s.snapshot.config.ambient.dataset_dir.clone();
        let consent = s.snapshot.config.ambient.allow_screen_capture;
        review_backup(&mut s, &path)?;
        let pending = s.panel.system.pending.as_ref().unwrap();
        assert_eq!(pending.preferences["ambient"]["detailed_logging"], false);
        assert_eq!(
            pending.preferences["ambient"]["dataset_logging_enabled"],
            false
        );
        assert!(pending.preferences["ambient"].get("dataset_dir").is_none());
        assert!(pending.preferences["ambient"].get("allow_screen_capture").is_none());
        assert!(pending.preferences.get("brain").is_none());
        assert!(pending.preferences.get("connections").is_none());
        assert_eq!(
            s.panel.system.restore_skipped,
            ["Detailed logging", "Gatekeeper dataset"]
        );
        let note = skipped_opt_in_note(&s.panel.system.restore_skipped).unwrap();
        assert!(note.contains("Detailed logging"));
        assert!(note.contains("Gatekeeper dataset"));
        assert!(note.contains("off on this device"));

        let (merged, skipped) =
            merge_preferences(&s.snapshot.config, &pending.preferences, None)?;
        assert!(skipped.is_empty());
        assert!(!merged.ambient.detailed_logging);
        assert!(!merged.ambient.dataset_logging_enabled);
        assert_eq!(merged.ambient.dataset_dir, dataset);
        assert_eq!(merged.ambient.allow_screen_capture, consent);

        let mut s = preview_state(NavPage::Preferences);
        review_backup(&mut s, &path)?;
        let mut rt = rune::Runtime::new(s, view, (1100., 5000.), rune::Env::new(false, 1.));
        rt.frame(0.);
        let copy = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            copy.contains("stay off on this device: Detailed logging, Gatekeeper dataset"),
            "{copy}"
        );
        Ok(())
    }

    #[test]
    fn backup_review_keeps_enabled_logging_and_allows_turning_it_off() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("enabled.zip");
        write_backup(
            &path,
            &Backup {
                history: None,
                version: 1,
                preferences: json!({
                    "ambient": {
                        "detailed_logging": true,
                        "dataset_logging_enabled": true
                    }
                }),
                vocabulary: None,
                skills: vec![],
            },
        )?;
        let mut s = UiState::default();
        s.snapshot.config.ambient.detailed_logging = true;
        s.snapshot.config.ambient.dataset_logging_enabled = true;
        review_backup(&mut s, &path)?;
        assert!(s.panel.system.restore_skipped.is_empty());
        let pending = s.panel.system.pending.as_ref().unwrap();
        let (merged, skipped) =
            merge_preferences(&s.snapshot.config, &pending.preferences, None)?;
        assert!(skipped.is_empty());
        assert!(merged.ambient.detailed_logging);
        assert!(merged.ambient.dataset_logging_enabled);

        let off = tmp.path().join("off.zip");
        write_backup(
            &off,
            &Backup {
                history: None,
                version: 1,
                preferences: json!({
                    "ambient": {
                        "detailed_logging": false,
                        "dataset_logging_enabled": false
                    }
                }),
                vocabulary: None,
                skills: vec![],
            },
        )?;
        review_backup(&mut s, &off)?;
        let pending = s.panel.system.pending.as_ref().unwrap();
        let (merged, skipped) =
            merge_preferences(&s.snapshot.config, &pending.preferences, None)?;
        assert!(skipped.is_empty());
        assert!(!merged.ambient.detailed_logging);
        assert!(!merged.ambient.dataset_logging_enabled);
        Ok(())
    }

    #[test]
    fn backup_review_rejects_invalid_or_excluded_only_settings() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let invalid = tmp.path().join("invalid.zip");
        write_backup(
            &invalid,
            &Backup {
                history: None,
                version: 1,
                preferences: json!({"panel":{"text_scale":2.0}}),
                vocabulary: None,
                skills: vec![],
            },
        )?;
        let mut s = UiState::default();
        assert_eq!(
            review_backup(&mut s, &invalid).unwrap_err().to_string(),
            "Invalid appearance preferences"
        );
        assert!(s.panel.system.pending.is_none());

        let excluded = tmp.path().join("excluded.zip");
        write_backup(
            &excluded,
            &Backup {
                history: None,
                version: 1,
                preferences: json!({
                    "ambient": {
                        "dataset_dir": "/foreign/datasets",
                        "allow_screen_capture": "any_time"
                    }
                }),
                vocabulary: None,
                skills: vec![],
            },
        )?;
        assert!(
            review_backup(&mut s, &excluded)
                .unwrap_err()
                .to_string()
                .contains("Select settings or local chat")
        );
        assert!(s.panel.system.pending.is_none());
        Ok(())
    }
}
