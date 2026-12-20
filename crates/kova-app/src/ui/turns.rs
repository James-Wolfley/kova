use super::*;

/// Title used by the daemon when a Brain execution fails.
const BRAIN_FAILURE_TITLE: &str = "Brain request failed";

/// True while a turn or Brain response is in flight. Turn controls that mutate daemon state
/// stay unavailable until it settles.
pub(super) fn chat_busy(state: &UiState) -> bool {
    state.panel.sending
        || state.snapshot.dictation.active
        || matches!(
            state.snapshot.phase,
            VoicePhase::Capturing | VoicePhase::Thinking | VoicePhase::Speaking
        )
}

/// Hides the system failure copy when the failed user turn already shows the same provider
/// reason inline in warning styling.
pub(super) fn duplicate_brain_failure(snap: &RuntimeSnapshot, index: usize) -> bool {
    let Some(entry) = snap.chat.get(index) else {
        return false;
    };
    if entry.role != TurnRole::System || entry.title.as_deref() != Some(BRAIN_FAILURE_TITLE) {
        return false;
    }
    let reason = entry.markdown.trim();
    if reason.is_empty() {
        return false;
    }
    let matches_inline = |neighbor: usize| {
        snap.chat.get(neighbor).is_some_and(|adjacent| {
            adjacent.role == TurnRole::User
                && snap
                    .chat_turns
                    .get(&adjacent.id)
                    .and_then(|turn| turn.error.as_deref())
                    .is_some_and(|error| {
                        let detail = error.split_once(": ").map_or(error, |(_, text)| text);
                        let old = reason.split_once(": ").map_or(reason, |(_, text)| text);
                        error.trim() == reason || detail == reason ||
                            (matches!(old, "The model rejected the request. Check the input and supported parameters. (HTTP 400)"
                                | "Invalid model request. Check the input and supported parameters. (HTTP 400)")
                            && detail.starts_with("The model rejected this request. (HTTP 400)"))
                    })
        })
    };
    index > 0 && matches_inline(index - 1)
}

pub(super) fn user_error_notice(entry_id: &str, error: &str, k: &Kit) -> El {
    col()
        .key(format!("chat-user-error-{entry_id}"))
        .role("alert")
        .label(format!("Provider failure: {error}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .px(10.0)
        .py(8.0)
        .radius(k.radius.md)
        .fill(k.c.warning.bg)
        .border(1.0, k.c.warning.border)
        .child(
            row()
                .center_y()
                .gap(6.0)
                .child(status_dot(k.c.warning.icon, 7.0))
                .child(
                    text("Provider failure")
                        .font(k.ty.ui_medium)
                        .color(k.c.warning.fg),
                ),
        )
        .child(
            text(error)
                .font(k.ty.caption())
                .color(k.c.warning.fg)
                .wrap(),
        )
}

fn edit_message(s: &mut UiState, message: &str) {
    if chat_busy(s) {
        return;
    }
    let current = s.chat_input.text.to_string();
    if !current.trim().is_empty() && current != message && s.chat_draft_backup.is_none() {
        s.chat_draft_backup = Some(current);
    }
    s.chat_input = TextEdit::new(message);
    s.chat_attach_menu_open = false;
    s.chat_revert_confirm = None;
    s.chat_auto_scroll = true;
}

/// Per-user-turn actions: Edit copies into the composer, Revert asks for confirmation first, and
/// Retry appears only when the daemon marks the failed turn retryable.
pub(super) fn user_actions(
    entry: &ChatEntry,
    turn: Option<&ChatTurn>,
    busy: bool,
    revert_pending: bool,
    k: &Kit,
) -> Vec<El> {
    let reverted = turn.is_some_and(|turn| turn.reverted);
    let locked = busy || reverted || revert_pending || turn.is_none();
    let mut actions = Vec::new();

    let message = entry.markdown.clone();
    let edit_id = entry.id.clone();
    actions.push(
        Button::new("Edit")
            .variant(ButtonVariant::Ghost)
            .disabled(busy)
            .on_press(move |s: &mut UiState| edit_message(s, &message))
            .build(k)
            .key(format!("chat-edit-{edit_id}")),
    );

    let revert_id = entry.id.clone();
    actions.push(
        Button::new("Revert")
            .variant(ButtonVariant::Ghost)
            .disabled(locked)
            .on_press(move |s: &mut UiState| {
                if chat_busy(s)
                    || s.snapshot.revert_pending
                    || s.snapshot
                        .chat_turns
                        .get(&revert_id)
                        .is_some_and(|turn| turn.reverted)
                {
                    return;
                }
                s.chat_revert_confirm = Some(revert_id.clone());
            })
            .build(k)
            .key(format!("chat-revert-{}", entry.id)),
    );

    if turn.is_some_and(|turn| turn.can_retry) {
        let retry_id = entry.id.clone();
        actions.push(
            Button::new("Retry")
                .variant(ButtonVariant::Ghost)
                .disabled(locked)
                .on_press(move |s: &mut UiState| {
                    if chat_busy(s)
                        || s.snapshot.revert_pending
                        || s.snapshot
                            .chat_turns
                            .get(&retry_id)
                            .is_some_and(|turn| turn.reverted)
                    {
                        return;
                    }
                    s.chat_revert_confirm = None;
                    s.send(ControlRequest::RetryTurn {
                        chat_id: retry_id.clone(),
                    });
                })
                .build(k)
                .key(format!("chat-retry-{}", entry.id)),
        );
    }

    actions
}

/// Reconciles local confirmation state with fresh daemon snapshots.
pub(super) fn reconcile_chat_state(state: &mut UiState) {
    if let Some(chat_id) = state.chat_revert_confirm.as_ref() {
        let present = state
            .snapshot
            .chat
            .iter()
            .any(|entry| entry.id == *chat_id && entry.role == TurnRole::User);
        let reverted = state
            .snapshot
            .chat_turns
            .get(chat_id)
            .is_some_and(|turn| turn.reverted);
        if !present || reverted {
            state.chat_revert_confirm = None;
        }
    }
}

/// Cards shown above the composer for edit-draft recovery, revert confirmation, and undo.
pub(super) fn composer_panels(state: &UiState, k: &Kit) -> Vec<El> {
    let mut panels = Vec::new();
    let busy = chat_busy(state);

    if let Some(saved) = &state.chat_draft_backup {
        panels.push(
            row()
                .key("chat-draft-backup")
                .w_full()
                .gap(8.0)
                .center_y()
                .px(10.0)
                .py(7.0)
                .radius(k.radius.md)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_muted)
                .child(
                    text(format!("Draft kept: {saved}"))
                        .font(k.ty.caption())
                        .color(k.c.text_muted)
                        .wrap()
                        .grow(1.0),
                )
                .child(
                    Button::new("Restore draft")
                        .variant(ButtonVariant::Ghost)
                        .on_press(|s: &mut UiState| {
                            if let Some(saved) = s.chat_draft_backup.take() {
                                s.chat_input = TextEdit::new(&saved);
                            }
                        })
                        .build(k)
                        .key("chat-draft-restore"),
                ),
        );
    }

    if state.snapshot.revert_pending {
        panels.push(
            col()
                .key("chat-revert-pending")
                .role("status")
                .w_full()
                .gap(6.0)
                .px(12.0)
                .py(9.0)
                .radius(k.radius.md)
                .fill(k.c.warning.bg)
                .border(1.0, k.c.warning.border)
                .child(
                    text("Reverted messages are set aside")
                        .font(k.ty.ui_medium)
                        .color(k.c.warning.fg),
                )
                .child(
                    text("No files were changed. Send your next message to replace them, or undo revert before sending.")
                        .font(k.ty.caption())
                        .color(k.c.warning.fg)
                        .wrap(),
                )
                .child(
                    row().w_full().justify_end().child(
                        Button::new("Undo revert")
                            .variant(ButtonVariant::Neutral)
                            .disabled(busy)
                            .on_press(|s: &mut UiState| {
                                if chat_busy(s) {
                                    return;
                                }
                                s.chat_revert_confirm = None;
                                s.send(ControlRequest::UndoRevert);
                            })
                            .build(k)
                            .key("chat-undo-revert"),
                    ),
                ),
        );
    }

    if state.chat_revert_confirm.is_some() {
        panels.push(
            col()
                .key("chat-revert-confirm")
                .role("alertdialog")
                .label("Confirm revert")
                .w_full()
                .gap(6.0)
                .px(12.0)
                .py(9.0)
                .radius(k.radius.md)
                .fill(k.c.warning.bg)
                .border(1.0, k.c.warning.border)
                .child(
                    text("Revert this turn and later messages?")
                        .font(k.ty.ui_medium)
                        .color(k.c.warning.fg),
                )
                .child(
                    text("This turn and later messages will be set aside. No files are changed. Your next message replaces them.")
                        .font(k.ty.caption())
                        .color(k.c.warning.fg)
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .justify_end()
                        .gap(6.0)
                        .child(
                            Button::new("Cancel")
                                .variant(ButtonVariant::Ghost)
                                .on_press(|s: &mut UiState| {
                                    s.chat_revert_confirm = None;
                                })
                                .build(k)
                                .key("chat-revert-cancel"),
                        )
                        .child(
                            Button::new("Confirm revert")
                                .variant(ButtonVariant::Danger)
                                .disabled(busy)
                                .on_press(|s: &mut UiState| {
                                    if chat_busy(s) {
                                        return;
                                    }
                                    if let Some(chat_id) = s.chat_revert_confirm.take() {
                                        s.send(ControlRequest::RevertTurn { chat_id });
                                    }
                                })
                                .build(k)
                                .key("chat-revert-confirm-button"),
                        ),
                ),
        );
    }

    panels
}
