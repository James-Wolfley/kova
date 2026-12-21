use super::*;
use kova_core::dictation::{Action, Destination, Mode};

fn locked(state: &UiState) -> bool {
    state.snapshot.dictation.active || !state.connected_to_daemon
}

fn picker(
    key: &str,
    label: &str,
    options: Vec<SelectOption>,
    current: &str,
    state: &UiState,
) -> Select {
    Select::options(key, options)
        .label(label)
        .appearance(SelectAppearance::Inline)
        .width(240.)
        .menu_min_width(340.)
        .current(Some(current))
        .disabled(locked(state))
}

pub(super) fn mode_row(state: &UiState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let (id, description) = match state.snapshot.config.dictation.mode {
        Mode::Assistant => (
            "assistant",
            "Use your assistant. Enable voice starts under Recording to dictate too.",
        ),
        Mode::Dictation => (
            "dictation",
            "Turn speech into text locally without OpenCode.",
        ),
        Mode::Both => (
            "both",
            "Use dictation shortcuts alongside your assistant.",
        ),
    };
    let select = picker(
        "dictation-mode",
        "Kova mode",
        vec![
            SelectOption::new("assistant", "Assistant").detail("Ask questions and run tasks"),
            SelectOption::new("dictation", "Dictation only").detail("Local speech to text"),
            SelectOption::new("both", "Both").detail("Assistant and dictation"),
        ],
        id,
        state,
    )
    .open_state(&state.panel.dictation_mode, |s: &mut UiState| {
        &mut s.panel.dictation_mode
    })
    .on_choose(|s: &mut UiState, id, _| {
        if locked(s) {
            return;
        }
        let mut config = s.snapshot.config.clone();
        config.dictation.mode = match id {
            "assistant" => Mode::Assistant,
            "dictation" => Mode::Dictation,
            "both" => Mode::Both,
            _ => return,
        };
        s.send(ControlRequest::UpdateConfig { config });
    })
    .build(k, overlays);
    setting_row("Kova mode", description, select, k)
}

fn action_button(label: &'static str, action: Action, disabled: bool, k: &Kit) -> El {
    Button::new(label)
        .disabled(disabled)
        .on_press(move |s: &mut UiState| {
            s.panel.clear_dictations = false;
            s.send(ControlRequest::Dictation {
                action: action.clone(),
            });
        })
        .build(k)
}

fn missing_models(snap: &RuntimeSnapshot) -> bool {
    let wake = if snap.config.voice.wake_engine == WakeWordEngine::SherpaKws {
        "kws"
    } else {
        "openwakeword"
    };
    snap.models
        .iter()
        .any(|m| !m.installed && ["silero_vad", snap.config.voice.stt_model.id(), wake].contains(&m.id.as_str()))
}

pub(super) fn test(state: &UiState, k: &Kit) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config.dictation;
    let live = &snap.dictation;
    let offline = !state.connected_to_daemon;
    let mut actions = row().flex_wrap().gap(8.);
    let mut rows = vec![];
    if live.active {
        actions = actions
            .child(action_button("Stop", Action::Stop, offline, k).key("dictation-stop"))
            .child(action_button("Cancel", Action::Cancel, offline, k));
    } else if cfg.mode == Mode::Assistant && !cfg.start_by_voice {
        return el().h(0.);
    } else if cfg.mode == Mode::Assistant {
        rows.push(hint(
            "Say a start phrase and wait for the pill before speaking.",
            k,
        ));
    } else if missing_models(snap) {
        rows.push(hint(
            "Install the listening models below to start dictating.",
            k,
        ));
    } else {
        let preview = state.panel.wizard.is_some() || cfg.destination == Destination::Paste;
        if preview {
            rows.push(hint(
                "A test stays in Kova. It won't copy, paste or press Enter.",
                k,
            ));
        } else {
            rows.push(hint(
                "Raw dictation skips formatting, vocabulary and signatures.",
                k,
            ));
        }
        if snap.muted {
            actions = actions.child(
                Button::new("Unmute")
                    .on_press(|s: &mut UiState| s.send(ControlRequest::SetMuted { muted: false }))
                    .build(k),
            );
        }
        if preview {
            actions = actions.child(
                action_button("Test dictation", Action::Test, offline || snap.muted, k)
                    .key("dictation-test"),
            );
        } else {
            actions = actions
                .child(
                    action_button("Start dictation", Action::Toggle, offline || snap.muted, k)
                        .key("dictation-start"),
                )
                .child(action_button(
                    "Dictate raw",
                    Action::Raw,
                    offline || snap.muted,
                    k,
                ));
        }
    }
    if !live.status.is_empty() {
        rows.push(hint(&live.status, k));
    }
    if live.active {
        if !live.preview.is_empty() {
            rows.push(
                text(&live.preview)
                    .font(k.ty.ui)
                    .color(k.c.text_base)
                    .wrap(),
            );
        }
    } else if let Some(entry) = state.dictations.first() {
        rows.push(setting_row(
            "Latest dictation",
            &entry.text,
            action_button("Copy", Action::Copy(entry.id), offline, k).key("dictation-copy-latest"),
            k,
        ));
    } else if cfg.destination == Destination::Scratchpad {
        rows.push(hint(
            "Your latest dictation will appear here. Choose Copy when you're ready.",
            k,
        ));
    }
    if live.active || !missing_models(snap) {
        rows.insert(0, actions);
    }
    let card = section_card("Dictate", rows, k);
    if missing_models(snap) {
        col()
            .w_full()
            .gap(12.)
            .child(card)
            .child(voice_installer(state, k))
    } else {
        card
    }
}

pub(super) fn output(state: &UiState, k: &Kit, overlays: &mut Vec<El>, include_mode: bool) -> El {
    let cfg = &state.snapshot.config.dictation;
    let mut rows = Vec::new();
    if include_mode {
        rows.push(mode_row(state, k, overlays));
    }
    let (id, description) = match cfg.destination {
        Destination::Clipboard => (
            "clipboard",
            "Replace the clipboard with your text so you can paste it yourself.",
        ),
        Destination::Paste => (
            "paste",
            "Focus a text field before starting. If you switch windows, paste manually.",
        ),
        Destination::Scratchpad => (
            "local",
            "Show text in Kova without changing your clipboard or pasting into another app.",
        ),
    };
    let select = picker(
        "dictation-destination",
        "Destination",
        vec![
            SelectOption::new("clipboard", "Clipboard").detail("Copy for later"),
            SelectOption::new("paste", "Paste").detail("Insert in the focused app"),
            SelectOption::new("local", "Keep in Kova").detail("Leave clipboard unchanged"),
        ],
        id,
        state,
    )
    .open_state(&state.panel.destination, |s: &mut UiState| {
        &mut s.panel.destination
    })
    .on_choose(|s: &mut UiState, id, _| {
        if locked(s) {
            return;
        }
        let mut config = s.snapshot.config.clone();
        config.dictation.destination = match id {
            "clipboard" => Destination::Clipboard,
            "paste" => Destination::Paste,
            "local" => Destination::Scratchpad,
            _ => return,
        };
        s.send(ControlRequest::UpdateConfig { config });
    })
    .build(k, overlays);
    rows.push(setting_row("Destination", description, select, k));
    if cfg.destination == Destination::Paste {
        paste_options(state, k, overlays, &mut rows);
    }
    section_card("Mode and destination", rows, k)
}

fn phrase_list(input: &str) -> String {
    input
        .split(',')
        .map(str::trim)
        .filter(|phrase| phrase.chars().any(char::is_alphanumeric))
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Copy, PartialEq)]
enum Phrase {
    Start,
    Stop,
    Cancel,
    Delete,
    Send,
}

fn phrase_editor(state: &UiState, k: &Kit, kind: Phrase) -> El {
    use Phrase::*;
    let cfg = &state.snapshot.config.dictation;
    let (label, hint_text, placeholder, saved, edit, key) = match kind {
        Start => (
            "Start phrases",
            "Separate English phrases with commas. Say one on its own and wait for the pill.",
            "start typing, take a note",
            &cfg.start_phrases,
            &state.panel.start_phrases,
            "save-start-phrases",
        ),
        Cancel => (
            "Cancel phrases",
            "Separate phrases with commas. Say one at the end to discard the entire dictation.",
            "cancel dictation, discard dictation",
            &cfg.cancel_phrases,
            &state.panel.cancel_phrases,
            "save-cancel-phrases",
        ),
        Delete => (
            "Delete last sentence phrases",
            "Separate phrases with commas. Say the command as its own sentence. A brief pause helps Kova hear the break.",
            "delete last sentence, scratch that",
            &cfg.delete_phrases,
            &state.panel.delete_phrases,
            "save-delete-phrases",
        ),
        Send => (
            "Send phrases",
            "Separate phrases with commas. Pause for about 700 ms after the phrase to paste and press Enter. Keep talking before then to retract it. Stop phrases take priority.",
            "paste and send, YOLO",
            &cfg.send_phrase,
            &state.send_phrase,
            "save-send-phrases",
        ),
        Stop => (
            "Stop phrases",
            "Separate phrases with commas. Say any one at the end to finish.",
            "stop dictation, finish dictation",
            &cfg.stop_phrase,
            &state.panel.stop_phrase,
            "save-stop-phrases",
        ),
    };
    let phrases = phrase_list(&edit.text);
    let invalid = kind == Start
        && !phrases
            .split(',')
            .all(kova_core::dictation::Settings::valid_start);
    let hint_text = if invalid {
        "Use English letters, spaces and apostrophes. Separate phrases with commas."
    } else {
        hint_text
    };
    col()
        .w_full()
        .gap(6.)
        .child(text(label).font(k.ty.ui_medium).color(k.c.text_base))
        .child(hint(hint_text, k))
        .child(
            row()
                .w_full()
                .gap(8.)
                .child(
                    TextInput::new(edit)
                        .label(label)
                        .placeholder(placeholder)
                        .on_edit(move |s: &mut UiState| match kind {
                            Start => &mut s.panel.start_phrases,
                            Stop => &mut s.panel.stop_phrase,
                            Cancel => &mut s.panel.cancel_phrases,
                            Delete => &mut s.panel.delete_phrases,
                            Send => &mut s.send_phrase,
                        })
                        .build(k)
                        .grow(1.)
                        .min_w(0.),
                )
                .child(
                    Button::new("Save")
                        .disabled(
                            locked(state) || invalid || phrases.is_empty() || &phrases == saved,
                        )
                        .on_press(move |s: &mut UiState| {
                            let mut config = s.snapshot.config.clone();
                            match kind {
                                Start => config.dictation.start_phrases = phrases.clone(),
                                Stop => config.dictation.stop_phrase = phrases.clone(),
                                Cancel => config.dictation.cancel_phrases = phrases.clone(),
                                Delete => config.dictation.delete_phrases = phrases.clone(),
                                Send => config.dictation.send_phrase = phrases.clone(),
                            }
                            s.send(ControlRequest::UpdateConfig { config });
                        })
                        .build(k)
                        .key(key),
                ),
        )
}

pub(super) fn recording(state: &UiState, k: &Kit) -> El {
    let cfg = &state.snapshot.config.dictation;
    let mute_dictation = state.snapshot.config.mute_speakers_dictation;
    let mute_dictation_row = setting_row(
        "Mute speakers for dictation",
        "Mute other audio until you finish or cancel dictation.",
        Switch::new(mute_dictation)
            .label("Mute speakers for dictation")
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut next = s.snapshot.config.clone();
                next.mute_speakers_dictation = !mute_dictation;
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k)
            .key("mute-dictation-toggle"),
        k,
    );
    let pause_dictation = state.snapshot.config.pause_media_dictation;
    let pause_dictation_row = setting_row(
        "Pause media for dictation",
        "Pause music and video until you finish or cancel dictation.",
        Switch::new(pause_dictation)
            .label("Pause media for dictation")
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut next = s.snapshot.config.clone();
                next.pause_media_dictation = !pause_dictation;
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k)
            .key("pause-dictation-toggle"),
        k,
    );
    let mut rows = vec![
        shortcut_row(state, "dictate", "Start or stop dictation", k),
        toggle(
            "Keep recording through pauses",
            "Turn off to finish when you pause.",
            cfg.continuous,
            |c, v| c.dictation.continuous = v,
            k,
        ),
        mute_dictation_row,
        pause_dictation_row,
    ];
    if cfg.mode == Mode::Assistant {
        rows.push(hint("Choose Both in Kova mode to use dictation shortcuts alongside the assistant.", k));
    }
    if cfg.mode == Mode::Dictation {
        rows.push(toggle(
            "Wake word",
            "Start dictation with your wake word.",
            cfg.wake,
            |c, v| c.dictation.wake = v,
            k,
        ));
    }
    if state.snapshot.config.voice.wake_engine == WakeWordEngine::SherpaKws {
        rows.push(toggle(
            "Start and stop dictation by voice",
            "Use spoken phrases to begin and finish dictation.",
            cfg.start_by_voice,
            |c, v| c.dictation.start_by_voice = v,
            k,
        ));
        if cfg.start_by_voice {
            rows.push(phrase_editor(state, k, Phrase::Start));
            rows.push(phrase_editor(state, k, Phrase::Stop));
        }
    } else {
        rows.push(hint(
            "Choose Sherpa KWS in Listening to start dictation by voice.",
            k,
        ));
    }
    for kind in [Phrase::Cancel, Phrase::Delete] {
        rows.push(phrase_editor(state, k, kind));
    }
    section_card("Recording", rows, k)
}

fn paste_options(state: &UiState, k: &Kit, overlays: &mut Vec<El>, rows: &mut Vec<El>) {
    let cfg = &state.snapshot.config.dictation;
    rows.push(toggle(
        "Keep on clipboard",
        "Turn off to restore previous plain text after paste. Other clipboard formats may be lost.",
        cfg.keep_clipboard,
        |c, v| c.dictation.keep_clipboard = v,
        k,
    ));
    let current = if cfg.yolo {
        "always"
    } else if cfg.spoken_send {
        "phrase"
    } else {
        "never"
    };
    let send = picker(
        "dictation-send",
        "YOLO mode",
        vec![
            SelectOption::new("never", "Never"),
            SelectOption::new("phrase", "Only with send phrase"),
            SelectOption::new("always", "Always"),
        ],
        current,
        state,
    )
    .open_state(&state.panel.send_mode, |s: &mut UiState| {
        &mut s.panel.send_mode
    })
    .on_choose(|s: &mut UiState, id, _| {
        if locked(s) {
            return;
        }
        let mut config = s.snapshot.config.clone();
        config.dictation.yolo = id == "always";
        config.dictation.spoken_send = id == "phrase";
        s.send(ControlRequest::UpdateConfig { config });
    })
    .build(k, overlays);
    rows.push(setting_row(
        "YOLO mode",
        "Choose when to press Enter after paste. Enter can send a message even if the app ignores the paste.",
        send,
        k,
    ));
    if cfg.spoken_send {
        rows.push(phrase_editor(state, k, Phrase::Send));
    }
    rows.push(hint("Use clipboard for terminals and multiline text. Kova checks the window, but cannot verify the field inside every app.", k));
}

fn history(state: &UiState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let days = state.snapshot.config.dictation.history_days;
    let mut options = vec![SelectOption::new("0", "Latest this session")];
    let mut choices = vec![1, 7, 30, 90];
    if days != 0 && !choices.contains(&days) {
        choices.push(days);
    }
    for n in choices {
        let label = if n == 1 {
            "1 day".into()
        } else {
            format!("{n} days")
        };
        options.push(SelectOption::new(&n.to_string(), &label));
    }
    let retention = picker(
        "dictation-retention",
        "Keep dictations",
        options,
        &days.to_string(),
        state,
    )
    .open_state(&state.panel.retention, |s: &mut UiState| {
        &mut s.panel.retention
    })
    .on_choose(|s: &mut UiState, id, _| {
        if let Ok(days) = id.parse() {
            let mut config = s.snapshot.config.clone();
            config.dictation.history_days = days;
            s.send(ControlRequest::UpdateConfig { config });
        }
    })
    .build(k, overlays);
    let mut rows = vec![setting_row(
        "Keep dictations",
        "Up to 100 dictations stay on this device. Clearing history leaves the system clipboard unchanged.",
        retention,
        k,
    )];
    let limit = state.panel.history_limit.max(10);
    for entry in state.dictations.iter().take(limit) {
        let id = entry.id;
        let stamp = time::OffsetDateTime::from_unix_timestamp((entry.timestamp_ms / 1000) as i64)
            .map(|d| format!("{} {:02}:{:02} UTC", d.date(), d.hour(), d.minute()))
            .unwrap_or_default();
        rows.push(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    col()
                        .min_w(0.)
                        .grow(1.)
                        .gap(4.)
                        .child(hint(&stamp, k))
                        .child(text(&entry.text).font(k.ty.ui).color(k.c.text_base).wrap()),
                )
                .child(action_button(
                    "Copy",
                    Action::Copy(id),
                    !state.connected_to_daemon,
                    k,
                ))
                .child(action_button(
                    "Delete",
                    Action::Delete(id),
                    !state.connected_to_daemon,
                    k,
                ))
                .key(format!("dictation-{id}")),
        );
    }
    if state.dictations.len() > limit {
        rows.push(
            Button::new("Show more")
                .on_press(move |s: &mut UiState| s.panel.history_limit = limit + 10)
                .build(k),
        );
    }
    if state.dictations.is_empty() {
        rows.push(hint("No dictations yet.", k));
    } else if state.panel.clear_dictations {
        rows.push(
            row()
                .gap(6.)
                .child(action_button(
                    "Delete all dictations",
                    Action::Clear,
                    false,
                    k,
                ))
                .child(
                    Button::new("Cancel")
                        .on_press(|s: &mut UiState| s.panel.clear_dictations = false)
                        .build(k),
                ),
        );
    } else {
        rows.push(
            Button::new("Clear history")
                .on_press(|s: &mut UiState| s.panel.clear_dictations = true)
                .build(k),
        );
    }
    section_card("History", rows, k)
}

pub(super) fn page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, page: El) -> El {
    let cfg = &state.snapshot.config.dictation;
    let mut page = page.child(output(state, k, overlays, true));
    if cfg!(all(target_os = "linux", feature = "native-voice")) {
        page = page.child(panel::link(NavPage::Dictation, NavPage::Ambient,
            "Speech recognition", "Listening", "Choose the model and processor shared with voice commands.", k));
    }
    if cfg.mode != Mode::Assistant || cfg.start_by_voice || state.snapshot.dictation.active {
        page = page.child(test(state, k));
    }
    let mut signature = vec![toggle(
        "Add signature",
        "Append your text to finished dictations. Raw dictation skips it.",
        cfg.signature,
        |c, v| c.dictation.signature = v,
        k,
    )];
    if cfg.signature {
        signature.push(setting_row(
            "Signature text",
            "",
            row()
                .gap(6.)
                .child(
                    TextInput::new(&state.signature)
                        .label("Signature text")
                        .on_edit(|s: &mut UiState| &mut s.signature)
                        .build(k)
                        .w(200.),
                )
                .child(
                    Button::new("Save")
                        .disabled(
                            locked(state)
                                || state.signature.text.trim().is_empty()
                                || state.signature.text.trim() == cfg.signature_text,
                        )
                        .on_press(|s: &mut UiState| {
                            let mut config = s.snapshot.config.clone();
                            config.dictation.signature_text = s.signature.text.trim().into();
                            s.send(ControlRequest::UpdateConfig { config });
                        })
                        .build(k),
                ),
            k,
        ));
        signature.push(toggle(
            "Same line",
            "Turn off to put the signature on a new line.",
            cfg.signature_same_line,
            |c, v| c.dictation.signature_same_line = v,
            k,
        ));
    }
    page.child(recording(state, k))
        .child(section_card("Signature", signature, k))
        .child(section_card(
            "Formatting",
            vec![
                toggle(
                    "Format text",
                    "Apply spoken formatting commands.",
                    cfg.formatting,
                    |c, v| c.dictation.formatting = v,
                    k,
                ),
                toggle(
                    "Spoken symbols",
                    "Convert spoken symbol names to characters.",
                    cfg.symbols,
                    |c, v| c.dictation.symbols = v,
                    k,
                ),
                toggle(
                    "Remove filler words",
                    "Leave out hesitations such as um and uh.",
                    cfg.fillers,
                    |c, v| c.dictation.fillers = v,
                    k,
                ),
            ],
            k,
        ))
        .child(history(state, k, overlays))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_on_shows_voice_controls_and_clear_removes_only_its_binding() {
        for (page, id) in [(NavPage::Dictation, "dictate"), (NavPage::Shortcuts, "overlay")] {
            let mut state = preview_state(page);
            let cfg = &mut state.snapshot.config;
            cfg.ambient.mode = ListeningMode::AmbientLive;
            cfg.voice.wake_engine = WakeWordEngine::SherpaKws;
            cfg.dictation.mode = Mode::Both;
            cfg.dictation.start_by_voice = true;
            cfg.panel.shortcuts.insert("dictate".into(), "F7".into());
            cfg.overlay.toggle_hotkey = Some("F10".into());
            state.panel.system.sync(&state.snapshot);
            let (tx, rx) = std_mpsc::channel();
            state.cmd_tx = Some(tx);
            let mut rt = rune::Runtime::new(state, view, (980., 2400.), rune::Env::new(false, 1.));
            rt.frame(0.);
            if page == NavPage::Dictation {
                for key in ["dictation-mode-trigger", "save-start-phrases", "save-stop-phrases"] {
                    assert!(rt.find(key).is_some(), "{key}");
                }
            }
            let (x, y) = rt.find(&format!("clear-hotkey-{id}")).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.1);
            let (ControlRequest::UpdateConfig { config }, _) = rx.try_recv().unwrap() else {
                panic!("expected shortcut update")
            };
            assert_eq!(config.panel.shortcuts.contains_key("dictate"), id != "dictate");
            assert_eq!(config.overlay.toggle_hotkey.is_some(), id != "overlay");
        }
    }

    #[test]
    fn dictation_phrase_lists_save_independently() {
        for key in ["start", "stop", "cancel", "delete"] {
            let mut state = preview_state(NavPage::Dictation);
            state.snapshot.config.dictation.start_by_voice = true;
            state.snapshot.config.voice.wake_engine = WakeWordEngine::SherpaKws;
            state.snapshot.config.dictation.mode = Mode::Dictation;
            let mut expected = state.snapshot.config.dictation.clone();
            let (edit, saved) = match key {
                "start" => (&mut state.panel.start_phrases, &mut expected.start_phrases),
                "stop" => (&mut state.panel.stop_phrase, &mut expected.stop_phrase),
                "cancel" => (
                    &mut state.panel.cancel_phrases,
                    &mut expected.cancel_phrases,
                ),
                _ => (
                    &mut state.panel.delete_phrases,
                    &mut expected.delete_phrases,
                ),
            };
            *edit = TextEdit::new("first phrase,  , second phrase, ");
            *saved = "first phrase, second phrase".into();
            let (tx, rx) = std_mpsc::channel();
            state.cmd_tx = Some(tx);
            let mut rt = rune::Runtime::new(state, view, (980., 2200.), rune::Env::new(false, 1.));
            rt.frame(0.);
            let (x, y) = rt.find(&format!("save-{key}-phrases")).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.1);
            let (ControlRequest::UpdateConfig { config }, _) = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(config.dictation, expected);
        }
    }

    #[test]
    fn save_send_phrases_preserves_stop_phrases() {
        let mut state = preview_state(NavPage::Dictation);
        state.snapshot.config.dictation.destination = Destination::Paste;
        state.snapshot.config.dictation.spoken_send = true;
        state.send_phrase = TextEdit::new("paste and send,  YOLO, , send it, ");
        let (tx, rx) = std_mpsc::channel();
        state.cmd_tx = Some(tx);
        let mut rt = rune::Runtime::new(state, view, (890., 760.), rune::Env::new(false, 1.));
        rt.frame(0.);
        let (x, y) = rt.find("save-send-phrases").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.);
        let (ControlRequest::UpdateConfig { config }, _) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(
            config.dictation.send_phrase,
            "paste and send, YOLO, send it"
        );
        assert_eq!(
            config.dictation.stop_phrase,
            rt.state.snapshot.config.dictation.stop_phrase
        );
        assert!(config.dictation.spoken_send && !config.dictation.yolo);
    }

    #[test]
    fn keep_in_kova_copies_the_displayed_entry() {
        let mut state = preview_state(NavPage::Dictation);
        state.snapshot.config.dictation.mode = Mode::Both;
        state.snapshot.config.dictation.destination = Destination::Scratchpad;
        state.snapshot.config.voice.wake_engine = WakeWordEngine::SherpaKws;
        state.dictations.push(kova_core::dictation::Entry {
            id: 42,
            timestamp_ms: 1,
            text: "Kept locally".into(),
        });
        let (tx, rx) = std_mpsc::channel();
        state.cmd_tx = Some(tx);
        let mut rt = rune::Runtime::new(state, view, (960., 760.), rune::Env::new(false, 1.));
        rt.frame(0.);
        assert!(rt.find("setting-Live text").is_none());
        assert!(rt.find("setting-Labs").is_none());
        assert!(rt.find("dictation-send-trigger").is_none());
        let (x, y) = rt.find("dictation-copy-latest").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.);
        assert!(matches!(
            rx.try_recv(),
            Ok((
                ControlRequest::Dictation {
                    action: Action::Copy(42)
                },
                _
            ))
        ));
    }

    #[test]
    fn live_chat_preview_preserves_typed_message() {
        for compact in [true, false] {
            let mut state = preview_state(NavPage::Chat);
            state.compact_chat = compact;
            state.chat_input = TextEdit::new("Unsent typed message");
            state.snapshot.phase = VoicePhase::Capturing;
            state.snapshot.listening = true;
            state.snapshot.muted = false;
            state.snapshot.assistant_preview = "My spoken question".into();
            state.snapshot.chat.clear();
            let mut rt = rune::Runtime::new(state, view, (890., 530.), rune::Env::new(compact, 1.));
            rt.frame(0.);
            assert!(rt.find("live-message").is_some());
            rt.update(|s, _| s.snapshot.phase = VoicePhase::Listening);
            rt.frame(0.);
            assert!(rt.find("live-message").is_none());
            assert!(rt.state.snapshot.chat.is_empty());
            assert_eq!(rt.state.chat_input.text.as_str(), "Unsent typed message");
        }
    }

    #[test]
    fn device_pickers_only_appear_in_system_outside_setup() {
        for page in [
            NavPage::General,
            NavPage::Ambient,
            NavPage::Assistant,
            NavPage::Dictation,
            NavPage::System,
        ] {
            let mut rt = rune::Runtime::new(
                preview_state(page),
                view,
                (890., 530.),
                rune::Env::new(true, 1.),
            );
            rt.frame(0.);
            for key in ["audio-mic-trigger", "audio-speaker-trigger"] {
                assert_eq!(
                    rt.find(key).is_some(),
                    page == NavPage::System,
                    "{page:?} {key}"
                );
            }
        }
    }

    #[test]
    fn dictation_dropdowns_dispatch_and_lock_during_capture() {
        for (key, choice) in [
            ("mode", "both"),
            ("destination", "local"),
            ("send", "phrase"),
        ] {
            for active in [false, true] {
                let mut state = preview_state(NavPage::Dictation);
                state.snapshot.config.dictation.mode = Mode::Dictation;
                state.snapshot.dictation.active = active;
                if key == "send" {
                    state.snapshot.config.dictation.destination = Destination::Paste;
                    state.snapshot.config.dictation.yolo = true;
                }
                let (tx, rx) = std_mpsc::channel();
                state.cmd_tx = Some(tx);
                let mut rt =
                    rune::Runtime::new(state, view, (890., 530.), rune::Env::new(active, 1.));
                rt.frame(0.);
                let (x, y) = rt.find(&format!("dictation-{key}-trigger")).unwrap();
                assert_eq!(rt.find("setting-YOLO mode").is_some(), key == "send");
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.);
                rt.frame(0.2);
                let option = rt.find(&format!("dictation-{key}-option-{choice}"));
                if active {
                    assert!(option.is_none());
                    continue;
                }
                let (x, y) = option.expect(key);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.3);
                let (ControlRequest::UpdateConfig { config }, _) = rx.try_recv().expect(key) else {
                    panic!()
                };
                match key {
                    "mode" => assert_eq!(config.dictation.mode, Mode::Both),
                    "destination" => {
                        assert_eq!(config.dictation.destination, Destination::Scratchpad)
                    }
                    _ => assert!(config.dictation.spoken_send && !config.dictation.yolo),
                }
            }
        }
    }

    #[test]
    #[cfg(target_os="linux")]
    fn local_setup_skips_brain_and_spoken_replies() {
        let mut state = UiState::default();
        state.snapshot.config.dictation.mode = Mode::Dictation;
        state.panel.wizard = Some(0);
        state.draft.mode_chosen = true;
        state.draft.background = Some(false);
        let mut rt = rune::Runtime::new(state, view, (890.,530.), rune::Env::new(false,1.));
        rt.frame(0.);
        for expected in ["setting-How will you use Kova?", "setting-Input device", "accept-licenses"] {
            assert!(rt.find(expected).is_some(), "{expected}");
            assert!(rt.find("setting-Speaker").is_none());
            assert!(rt.find("setting-OpenCode").is_none());
            let key = if expected=="accept-licenses" {"setup-Install"} else {"setup-Next"};
            let (x,y) = rt.find(key).unwrap();
            assert!(y < 530., "{key} at {y}");
            rt.pointer_down(x,y);
            rt.pointer_up(x,y);
            rt.frame(0.);
        }
        assert_eq!(rt.state.panel.wizard,Some(5));
    }

    #[cfg(not(target_os = "linux"))]
    fn click(rt: &mut rune::Runtime<UiState>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
    }

    #[cfg(not(target_os = "linux"))]
    fn choose(rt: &mut rune::Runtime<UiState>, index: usize, option: &str) {
        click(rt, &format!("first-{index}-trigger"));
        rt.frame(0.2);
        click(rt, &format!("first-{index}-option-{option}"));
        rt.frame(0.2);
    }

    #[cfg(not(target_os = "linux"))]
    fn is_disabled(rt: &rune::Runtime<UiState>, key: &str) -> bool {
        rt.elements()
            .iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .disabled
    }

    #[cfg(not(target_os = "linux"))]
    fn rendered_text(rt: &rune::Runtime<UiState>) -> String {
        rt.elements()
            .iter()
            .filter_map(|element| element.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    #[cfg(windows)]
    fn windows_setup_uses_shared_onboarding_consent_and_completion() {
        for (mode, option) in [(Mode::Assistant, "assistant"), (Mode::Both, "both")] {
            let mut state = preview_state(NavPage::General);
            state.snapshot.config.dictation.mode = Mode::Assistant;
            state.snapshot.config.panel.setup_pending = true;
            state.panel.wizard = Some(0);
            let (tx, rx) = std_mpsc::channel();
            state.cmd_tx = Some(tx);
            let mut rt =
                rune::Runtime::new(state, view, (1100., 1400.), rune::Env::new(true, 1.));
            rt.frame(0.);
            let page = rendered_text(&rt);
            assert!(page.contains("1 of 6"), "{mode:?}: {page}");
            assert!(rt.find("setup-Skip setup").is_none());
            assert!(is_disabled(&rt, "setup-Next"));
            choose(&mut rt, 0, option);
            choose(&mut rt, 1, "window");
            assert_eq!(rt.state.snapshot.config.dictation.mode, mode);
            assert!(!is_disabled(&rt, "setup-Next"));
            click(&mut rt, "setup-Next");
            assert_eq!(rt.state.panel.wizard, Some(1));
            assert!(rendered_text(&rt).contains("2 of 6"));
            assert!(is_disabled(&rt, "setup-Next"));
            assert!(rendered_text(&rt).contains("Choose how to connect your assistant."));
            choose(&mut rt, 2, "managed");
            assert_eq!(rt.state.panel.wizard, Some(1));
            assert!(is_disabled(&rt, "setup-Next"));
            assert!(rendered_text(&rt).contains("Check the connection before continuing."));
            click(&mut rt, "setup-Next");
            assert_eq!(rt.state.panel.wizard, Some(1));

            rt.update(|s, _| s.panel.wizard = Some(3));
            rt.frame(0.);
            assert!(rendered_text(&rt).contains("3 of 6"));
            for key in [
                "setting-Input device",
                "setting-Speaker",
                "setting-Output voice model",
            ] {
                assert!(rt.find(key).is_some(), "{mode:?} {key}");
            }
            assert!(!is_disabled(&rt, "setup-Next"));
            click(&mut rt, "setup-Next");
            assert_eq!(rt.state.panel.wizard, Some(5));
            assert!(rendered_text(&rt).contains("4 of 6"));
            assert!(rt.find("accept-licenses").is_some());
            assert!(is_disabled(&rt, "setup-Install"));
            assert!(rt.find("setup-Skip setup").is_none());
            assert!(rt.find("setup-Finish").is_none());

            rt.update(|s, _| s.panel.wizard = Some(2));
            rt.frame(0.);
            assert!(rendered_text(&rt).contains("5 of 6"));
            assert!(rt.find("setup-Skip setup").is_none());
            assert!(!is_disabled(&rt, "setup-Next"));
            click(&mut rt, "setup-Next");
            assert_eq!(rt.state.panel.wizard, Some(6));
            assert!(rendered_text(&rt).contains("6 of 6"));
            assert!(rt.find("setup-Finish").is_none());
            assert!(rt.find("setup-Skip setup").is_none());
            assert!(!is_disabled(&rt, "setup-Continue to Kova"));
            click(&mut rt, "setup-Continue to Kova");
            assert_eq!(rt.state.panel.wizard, Some(6));

            let requests: Vec<_> = rx.try_iter().map(|(req, _)| req).collect();
            assert_eq!(requests.len(), 2, "{mode:?}: {requests:?}");
            assert!(matches!(requests[0], ControlRequest::ArmSetupCompletion));
            assert!(matches!(requests[1], ControlRequest::FinishSetup));
            assert!(
                !requests
                    .iter()
                    .any(|req| matches!(req, ControlRequest::UpdateConfig { .. }))
            );
            assert!(rt.state.snapshot.config.panel.setup_pending);
        }

        let mut state = preview_state(NavPage::General);
        state.snapshot.config.dictation.mode = Mode::Assistant;
        state.snapshot.config.panel.setup_pending = true;
        state.panel.wizard = Some(0);
        let (tx, rx) = std_mpsc::channel();
        state.cmd_tx = Some(tx);
        let mut rt = rune::Runtime::new(state, view, (1100., 1400.), rune::Env::new(true, 1.));
        rt.frame(0.);
        assert!(rendered_text(&rt).contains("1 of 6"));
        assert!(rt.find("setup-Skip setup").is_none());
        assert!(is_disabled(&rt, "setup-Next"));
        choose(&mut rt, 0, "dictation");
        assert!(rendered_text(&rt).contains("1 of 4"));
        choose(&mut rt, 1, "service");
        assert_eq!(rt.state.snapshot.config.dictation.mode, Mode::Dictation);
        assert!(!is_disabled(&rt, "setup-Next"));
        click(&mut rt, "setup-Next");
        assert_eq!(rt.state.panel.wizard, Some(3));
        assert!(rendered_text(&rt).contains("2 of 4"));
        for key in ["setting-Input device", "setting-Dictated text"] {
            assert!(rt.find(key).is_some(), "{key}");
        }
        for key in [
            "setting-OpenCode",
            "setting-Speaker",
            "setting-Output voice model",
            "setup-test-brain",
            "setup-Skip setup",
            "setup-Finish",
        ] {
            assert!(rt.find(key).is_none(), "{key}");
        }
        click(&mut rt, "setup-Next");
        assert_eq!(rt.state.panel.wizard, Some(5));
        assert!(rendered_text(&rt).contains("3 of 4"));
        assert!(rt.find("accept-licenses").is_some());
        assert!(is_disabled(&rt, "setup-Install"));
        assert!(rt.find("setup-Skip setup").is_none());
        assert!(rt.find("setup-Finish").is_none());
        click(&mut rt, "setup-Install");
        assert_eq!(rt.state.panel.wizard, Some(5));
        assert!(!rt.state.draft.busy);
        assert!(rx.try_recv().is_err());
        click(&mut rt, "accept-licenses");
        assert!(!is_disabled(&rt, "setup-Install"));
        click(&mut rt, "setup-Install");
        assert_eq!(rt.state.panel.wizard, Some(5));
        assert!(!rt.state.draft.busy);
        assert!(rt.state.snapshot.config.panel.setup_pending);
        assert!(rx.try_recv().is_err());
        rt.update(|s, _| s.panel.wizard = Some(6));
        rt.frame(0.);
        assert!(rendered_text(&rt).contains("4 of 4"));
        assert!(rt.find("setup-Finish").is_none());
        assert!(rt.find("setup-Skip setup").is_none());
        assert!(!is_disabled(&rt, "setup-Continue to Kova"));
        click(&mut rt, "setup-Continue to Kova");
        let requests: Vec<_> = rx.try_iter().map(|(req, _)| req).collect();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(matches!(requests[0], ControlRequest::FinishSetup));
        assert!(
            !requests
                .iter()
                .any(|req| matches!(req, ControlRequest::UpdateConfig { .. }))
        );
        assert!(rt.state.snapshot.config.panel.setup_pending);
    }

    #[test]
    #[cfg(not(target_os="linux"))]
    fn local_setup_skips_brain_and_spoken_replies() {
        let mut state = preview_state(NavPage::General);
        state.snapshot.config.dictation.mode = Mode::Dictation;
        state.snapshot.config.panel.setup_pending = true;
        state.panel.wizard = Some(0);
        state.draft.mode_chosen = true;
        state.draft.background = Some(false);
        let mut rt = rune::Runtime::new(state, view, (1100., 1400.), rune::Env::new(false, 1.));
        rt.frame(0.);
        assert!(rendered_text(&rt).contains("1 of 4"));
        assert!(rt.find("setting-How will you use Kova?").is_some());
        assert!(rt.find("setup-Skip setup").is_none());
        assert!(!is_disabled(&rt, "setup-Next"));
        click(&mut rt, "setup-Next");
        assert_eq!(rt.state.panel.wizard, Some(3));
        assert!(rendered_text(&rt).contains("2 of 4"));
        for expected in ["setting-Input device", "setting-Dictated text"] {
            assert!(rt.find(expected).is_some(), "{expected}");
        }
        for absent in [
            "setting-Speaker",
            "setting-Output voice model",
            "setting-OpenCode",
            "setup-test-brain",
        ] {
            assert!(rt.find(absent).is_none(), "{absent}");
        }
        assert!(!is_disabled(&rt, "setup-Next"));
        click(&mut rt, "setup-Next");
        assert_eq!(rt.state.panel.wizard, Some(5));
        assert!(rendered_text(&rt).contains("3 of 4"));
        assert!(rt.find("accept-licenses").is_some());
        assert!(rt.find("setup-Install").is_some());
        assert!(rt.find("setup-Finish").is_none());
        assert!(rt.find("setup-Skip setup").is_none());
    }

    #[test]
    fn recording_controls_dispatch_dictation_actions() {
        for (active, destination, key, expected) in [
            (
                false,
                Destination::Clipboard,
                "dictation-start",
                Action::Toggle,
            ),
            (false, Destination::Paste, "dictation-test", Action::Test),
            (
                true,
                Destination::Scratchpad,
                "dictation-stop",
                Action::Stop,
            ),
        ] {
            let mut state = preview_state(NavPage::Dictation);
            state.snapshot.config.dictation.destination = destination;
            state.snapshot.config.dictation.mode = Mode::Both;
            state.snapshot.config.voice.wake_engine = WakeWordEngine::SherpaKws;
            state.snapshot.dictation.active = active;
            state.snapshot.muted = false;
            let (tx, rx) = std_mpsc::channel();
            state.cmd_tx = Some(tx);
            let mut rt = rune::Runtime::new(state, view, (890., 850.), rune::Env::new(true, 1.));
            rt.frame(0.);
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.);
            assert!(
                matches!(rx.try_recv(), Ok((ControlRequest::Dictation { action }, None)) if action == expected)
            );
        }
    }
}
