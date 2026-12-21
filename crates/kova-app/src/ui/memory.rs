use super::*;
use kova_core::memory::{MemoryAction, MemoryLimits, MemoryPolicy, MemoryView};

#[derive(Default)]
pub(super) struct MemoryPanel {
    view: MemoryView,
    loaded: bool,
    key: TextEdit,
    value: TextEdit,
    reason: TextEdit,
    query: TextEdit,
    limits: [TextEdit; 4],
    turns: TextEdit,
    quiet_seconds: TextEdit,
    editing: Option<String>,
    history: bool,
    cursors: Vec<i64>,
}

impl MemoryPanel {
    pub(super) fn keep_on_quit(&self) -> bool {
        !self.key.text.is_empty() || !self.value.text.is_empty() || !self.reason.text.is_empty()
            || self.loaded && (self.schedule().ok() != Some(self.view.policy)
                || self.parsed().ok() != Some(self.view.limits))
    }

    pub fn receive(&mut self, view: MemoryView) {
        let old = self.view.policy;
        let policy = view.policy;
        if !self.loaded
            || old.turns != policy.turns
            || old.quiet_seconds != policy.quiet_seconds
            || old.housekeeping != policy.housekeeping
        {
            self.turns = TextEdit::new(policy.turns.to_string());
            self.quiet_seconds = TextEdit::new(policy.quiet_seconds.to_string());
        }
        if !self.loaded || self.view.limits != view.limits {
            let l = view.limits;
            self.limits = [l.entries, l.key_chars, l.value_chars, l.revisions]
                .map(|v| TextEdit::new(v.to_string()));
        }
        self.view = view;
        self.loaded = true;
    }

    pub fn clear_editor(&mut self) {
        self.editing = None;
        self.key = TextEdit::default();
        self.value = TextEdit::default();
        self.reason = TextEdit::default();
    }

    fn schedule(&self) -> Result<MemoryPolicy, &'static str> {
        let turns = self.turns.text.trim().parse::<usize>().ok();
        let quiet_seconds = self.quiet_seconds.text.trim().parse::<u64>().ok();
        let Some(turns @ 1..=100) = turns else {
            return Err("Enter 1 to 100 completed turns.");
        };
        let Some(quiet_seconds @ 10..=3600) = quiet_seconds else {
            return Err("Enter 10 to 3,600 idle seconds.");
        };
        Ok(MemoryPolicy {
            turns,
            quiet_seconds,
            ..self.view.policy
        })
    }

    fn parsed(&self) -> Result<MemoryLimits, &'static str> {
        let mut numbers = [0; 4];
        for (input, dst) in self.limits.iter().zip(&mut numbers) {
            *dst = input
                .text
                .trim()
                .parse()
                .map_err(|_| "Enter whole numbers for all limits.")?;
        }
        let [entries, key_chars, value_chars, revisions] = numbers;
        let limits = MemoryLimits {
            entries,
            key_chars,
            value_chars,
            revisions,
        };
        limits.validate()?;
        Ok(limits)
    }
}

impl UiState {
    pub(super) fn load_memory(&mut self, before: Option<i64>) {
        if before.is_none() {
            self.memory.cursors.clear();
        }
        self.send(ControlRequest::Memory {
            action: MemoryAction::History {
                query: self.memory.query.text.clone(),
                key: None,
                before,
                limit: Some(10),
            },
        });
    }

    fn edit_memory(&mut self, action: MemoryAction) {
        self.send(ControlRequest::Memory { action });
    }
}

pub(super) fn page(state: &UiState, k: &Kit, mut page: El) -> El {
    let m = &state.memory;
    let l = m.view.limits;
    let used: usize = m
        .view
        .entries
        .iter()
        .map(|(key, value)| key.chars().count() + value.chars().count())
        .sum();
    page = page.child(page_header(
        "Working memory",
        "Short notes the Brain keeps across compaction and restarts.",
        k,
    ));
    if !m.loaded && state.cmd_tx.is_some() {
        return page.child(
            Button::new("Load notes")
                .on_press(|s: &mut UiState| s.load_memory(None))
                .build(k),
        );
    }
    if let Some(error) = &m.view.sync_error {
        page = page.child(hint(error, k));
    }
    page = page.child(setting_row(
        &format!("{} / {} entries", m.view.entries.len(), l.entries),
        &format!(
            "{used} / {} characters across keys and values",
            l.capacity()
        ),
        Button::new(if m.history {
            "Back to notes"
        } else {
            "Revision history"
        })
        .on_press(|s: &mut UiState| {
            s.memory.history = !s.memory.history;
            if s.memory.history {
                s.load_memory(None);
            }
        })
        .build(k)
        .key("memory-history"),
        k,
    ));
    if m.history {
        return history(m, k, page);
    }
    page = page.child(policy_card(m, k));

    let mut form = vec![
        if let Some(key) = &m.editing {
            hint(&format!("Key: {key}"), k)
        } else {
            TextInput::new(&m.key)
                .placeholder("Key")
                .on_edit(|s: &mut UiState| &mut s.memory.key)
                .build(k)
                .w_full()
        },
        TextInput::new(&m.value)
            .placeholder("Short working note")
            .on_edit(|s: &mut UiState| &mut s.memory.value)
            .build(k)
            .w_full(),
        TextInput::new(&m.reason)
            .placeholder("Reason for change (optional)")
            .on_edit(|s: &mut UiState| &mut s.memory.reason)
            .build(k)
            .w_full(),
    ];
    let mut buttons = row().center_y().gap(8.).w_full().child(
        hint(
            &format!(
                "Key {} / {}   ·   Value {} / {}",
                m.key.text.chars().count(),
                l.key_chars,
                m.value.text.chars().count(),
                l.value_chars
            ),
            k,
        )
        .grow(1.),
    );
    if m.editing.is_some() {
        buttons = buttons.child(
            Button::new("Cancel")
                .on_press(|s: &mut UiState| s.memory.clear_editor())
                .build(k),
        );
    }
    buttons = buttons.child(
        Button::new(if m.editing.is_some() {
            "Save"
        } else {
            "Add note"
        })
        .variant(ButtonVariant::Contrast)
        .on_press(|s: &mut UiState| {
            let key = s.memory.key.text.trim().to_owned();
            if s.memory.editing.is_none() && s.memory.view.entries.contains_key(&key) {
                s.notice = Some(("This key exists. Select Edit to change it.".into(), true));
                return;
            }
            let reason = s.memory.reason.text.trim();
            s.edit_memory(MemoryAction::Set {
                key,
                value: s.memory.value.text.clone(),
                reason: if reason.is_empty() {
                    "Saved from Control Panel".into()
                } else {
                    reason.into()
                },
            });
        })
        .build(k)
        .key("memory-save"),
    );
    form.push(buttons);
    page = page.child(section_card(
        if m.editing.is_some() {
            "Edit note"
        } else {
            "New note"
        },
        form,
        k,
    ));
    let mut notes = Vec::new();
    for (key, value) in &m.view.entries {
        let edit = key.clone();
        let remove = key.clone();
        notes.push(setting_row(
            key,
            value,
            row()
                .gap(6.)
                .child(
                    Button::new("Edit")
                        .on_press(move |s: &mut UiState, tx: &mut Tx| {
                            if let Some(v) = s.memory.view.entries.get(&edit) {
                                s.memory.editing = Some(edit.clone());
                                s.memory.key = TextEdit::new(&edit);
                                s.memory.value = TextEdit::new(v);
                                s.memory.reason = TextEdit::default();
                                tx.scroll_to_instant("detail-scroll", 0., 0.);
                            }
                        })
                        .build(k),
                )
                .child(
                    Button::new("Remove")
                        .on_press(move |s: &mut UiState| {
                            if s.memory.editing.as_ref() == Some(&remove) {
                                s.memory.clear_editor();
                            }
                            s.edit_memory(MemoryAction::Remove {
                                key: remove.clone(),
                                reason: "Removed from Control Panel".into(),
                            });
                        })
                        .build(k),
                ),
            k,
        ));
    }
    if notes.is_empty() {
        notes.push(hint("No working notes yet.", k));
    }
    page = page.child(section_card("Current notes", notes, k));
    let mut limits = vec![];
    for (i, (label, desc)) in [
        ("Entries", "1–128 slots"),
        ("Key length", "1–128 characters"),
        ("Value length", "1–2,000 characters"),
        (
            "Revisions",
            "1–100,000 edits. Reducing this deletes the oldest revisions.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        limits.push(setting_row(
            label,
            desc,
            TextInput::new(&m.limits[i])
                .on_edit(move |s: &mut UiState| &mut s.memory.limits[i])
                .build(k)
                .w(105.),
            k,
        ));
    }
    let capacity = m
        .parsed()
        .map(|v| format!("{} characters at full capacity", v.capacity()))
        .unwrap_or_else(str::to_string);
    limits.push(setting_row(
        &capacity,
        "",
        Button::new("Save limits")
            .on_press(|s: &mut UiState| match s.memory.parsed() {
                Ok(limits) => s.edit_memory(MemoryAction::Configure { limits }),
                Err(e) => s.notice = Some((e.into(), true)),
            })
            .build(k),
        k,
    ));
    page.child(section_card("Limits", limits, k))
}

fn policy_card(m: &MemoryPanel, k: &Kit) -> El {
    let policy = m.view.policy;
    let toggle = |label: &'static str, key: &'static str, on: bool, next: MemoryPolicy| {
        Switch::new(on)
            .label(label)
            .hide_label()
            .on_toggle(move |s: &mut UiState| s.edit_memory(MemoryAction::Policy { policy: next }))
            .build(k)
            .key(key)
    };
    let mut rows = vec![setting_row(
        "Enable memory",
        "Turning this off blocks Brain access and stops housekeeping. Saved notes stay here.",
        toggle(
            "Enable memory",
            "memory-enabled",
            policy.enabled,
            MemoryPolicy {
                enabled: !policy.enabled,
                housekeeping: false,
                ..policy
            },
        ),
        k,
    )];
    if policy.enabled {
        rows.push(setting_row(
            "Automatic housekeeping",
            "The same Brain reviews and updates notes. Each review uses model tokens.",
            toggle(
                "Automatic housekeeping",
                "memory-housekeeping",
                policy.housekeeping,
                MemoryPolicy {
                    housekeeping: !policy.housekeeping,
                    ..policy
                },
            ),
            k,
        ));
    }
    if policy.enabled && policy.housekeeping {
        rows.push(setting_row(
            "Review schedule",
            "After this many completed user turns (1–100), wait for 10–3,600 seconds of idle time.",
            row()
                .center_y()
                .gap(6.)
                .child(
                    TextInput::new(&m.turns)
                        .on_edit(|s: &mut UiState| &mut s.memory.turns)
                        .build(k)
                        .w(56.)
                        .key("memory-turns"),
                )
                .child(hint("turns", k))
                .child(
                    TextInput::new(&m.quiet_seconds)
                        .on_edit(|s: &mut UiState| &mut s.memory.quiet_seconds)
                        .build(k)
                        .w(66.)
                        .key("memory-quiet"),
                )
                .child(hint("sec idle", k))
                .child(
                    Button::new("Save")
                        .on_press(|s: &mut UiState| match s.memory.schedule() {
                            Ok(policy) => s.edit_memory(MemoryAction::Policy { policy }),
                            Err(e) => s.notice = Some((e.into(), true)),
                        })
                        .build(k)
                        .key("memory-save-schedule"),
                ),
            k,
        ));
        rows.push(setting_row(
            "Review before compaction",
            "Also review notes before Kova compacts the conversation.",
            toggle(
                "Review before compaction",
                "memory-before-compaction",
                policy.before_compaction,
                MemoryPolicy {
                    before_compaction: !policy.before_compaction,
                    ..policy
                },
            ),
            k,
        ));
    }
    section_card("", rows, k)
}

fn history(m: &MemoryPanel, k: &Kit, page: El) -> El {
    let mut rows = vec![
        row()
            .gap(8.)
            .center_y()
            .w_full()
            .child(
                TextInput::new(&m.query)
                    .placeholder("Search keys, values and reasons")
                    .on_edit(|s: &mut UiState| &mut s.memory.query)
                    .build(k)
                    .grow(1.),
            )
            .child(
                Button::new("Search")
                    .on_press(|s: &mut UiState| s.load_memory(None))
                    .build(k),
            ),
    ];
    for rev in &m.view.history {
        let id = rev.id;
        let stamp = time::OffsetDateTime::from_unix_timestamp((rev.timestamp_ms / 1000) as i64)
            .map(|d| format!("{} {:02}:{:02} UTC", d.date(), d.hour(), d.minute()))
            .unwrap_or_default();
        let title = format!("#{id} · {} · {} · {stamp}", rev.key, rev.source);
        let details = format!(
            "{}\n{} → {}",
            rev.reason,
            rev.previous.as_deref().unwrap_or("(new)"),
            rev.value.as_deref().unwrap_or("(removed)")
        );
        rows.push(setting_row(
            &title,
            &details,
            Button::new("Restore")
                .on_press(move |s: &mut UiState| {
                    s.edit_memory(MemoryAction::Restore {
                        revision: id,
                        reason: format!("Restored #{id} from Control Panel"),
                    });
                })
                .build(k),
            k,
        ));
    }
    if m.view.history.is_empty() {
        rows.push(hint("No matching revisions.", k));
    }
    let mut nav = row().gap(8.);
    if !m.cursors.is_empty() {
        nav = nav.child(
            Button::new("Newer")
                .on_press(|s: &mut UiState| {
                    s.memory.cursors.pop();
                    s.load_memory(s.memory.cursors.last().copied());
                })
                .build(k),
        );
    }
    if m.view.more
        && let Some(last) = m.view.history.last()
    {
        let id = last.id;
        nav = nav.child(
            Button::new("Older")
                .on_press(move |s: &mut UiState| {
                    s.memory.cursors.push(id);
                    s.load_memory(Some(id));
                })
                .build(k),
        );
    }
    rows.push(nav);
    page.child(section_card("Revision history", rows, k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_policy_controls_work_in_both_themes() {
        for dark in [false, true] {
            let mut state = preview_state(NavPage::Memory);
            let (tx, rx) = std_mpsc::channel();
            state.cmd_tx = Some(tx);
            state.memory.receive(MemoryView::default());
            let mut rt = rune::Runtime::new(state, view, (920., 760.), rune::Env::new(dark, 1.));
            rt.frame(0.);
            let mut policy = MemoryPolicy::default();
            let click = |rt: &mut rune::Runtime<UiState>, key: &str, expected: MemoryPolicy| {
                // Advance Rune's simulated clock between successive clicks.
                rt.frame(0.5);
                let (x, y) = rt.find(key).unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.);
                let (
                    ControlRequest::Memory {
                        action: MemoryAction::Policy { policy },
                    },
                    _,
                ) = rx
                    .try_recv()
                    .unwrap_or_else(|e| panic!("{key} at ({x}, {y}): {e}"))
                else {
                    panic!("Expected policy update from {key}");
                };
                assert_eq!(policy, expected);
                rt.update(|s, _| {
                    s.memory.receive(MemoryView {
                        policy,
                        ..Default::default()
                    })
                });
                rt.frame(0.);
            };
            assert!(rt.find("memory-turns").is_none());
            policy.housekeeping = true;
            click(&mut rt, "memory-housekeeping", policy);
            rt.update(|s, _| {
                s.memory.turns = TextEdit::new("100");
                s.memory.quiet_seconds = TextEdit::new("3600");
            });
            rt.frame(0.);
            policy.turns = 100;
            policy.quiet_seconds = 3600;
            click(&mut rt, "memory-save-schedule", policy);
            policy.before_compaction = false;
            click(&mut rt, "memory-before-compaction", policy);
            policy.enabled = false;
            policy.housekeeping = false;
            click(&mut rt, "memory-enabled", policy);
            assert!(rt.find("memory-housekeeping").is_none());
            assert!(rt.find("memory-save").is_some());
            policy.enabled = true;
            click(&mut rt, "memory-enabled", policy);
            assert!(rt.find("memory-housekeeping").is_some());
            assert!(rt.find("memory-before-compaction").is_none());
        }
    }

    #[test]
    fn memory_schedule_requires_bounded_whole_numbers() {
        let mut panel = MemoryPanel::default();
        for (turns, seconds, valid) in [
            ("1", "10", true),
            ("0", "60", false),
            ("101", "60", false),
            ("8", "9", false),
            ("8", "3601", false),
            ("1.5", "60", false),
        ] {
            panel.turns = TextEdit::new(turns);
            panel.quiet_seconds = TextEdit::new(seconds);
            assert_eq!(panel.schedule().is_ok(), valid);
        }
    }
}
