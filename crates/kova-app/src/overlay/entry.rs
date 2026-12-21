use super::*;
use crate::ui::{Message, build_entry_markdown, format_tool_summary};
use kova_core::{ChatEntry, TurnRole};
use rune::{El, col, row, text};
use rune_kit::Kit;

const QUESTION_FOLD_CHARS: usize = 110;
const QUESTION_SUMMARY_MAX_CHARS: usize = 96;
const CHEVRON_RIGHT: &str = "›";
const CHEVRON_DOWN: &str = "⌄";

/// A long single-line question or any multi-line question folds to a compact summary.
fn question_is_foldable(question: &str) -> bool {
    let trimmed = question.trim();
    trimmed.chars().count() >= QUESTION_FOLD_CHARS
        || trimmed.contains('\n')
        || trimmed.contains('\r')
}

/// One-line, character-safe summary used by the collapsed question control.
fn question_summary(question: &str) -> String {
    let normalized = question.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= QUESTION_SUMMARY_MAX_CHARS {
        return normalized;
    }
    let mut preview: String = normalized
        .chars()
        .take(QUESTION_SUMMARY_MAX_CHARS - 1)
        .collect();
    let trimmed_len = preview.trim_end().len();
    preview.truncate(trimmed_len);
    preview.push('…');
    preview
}

fn folded_user_question(entry: &ChatEntry) -> Option<String> {
    if entry.role != TurnRole::User || !question_is_foldable(&entry.markdown) {
        return None;
    }
    Some(question_summary(&entry.markdown))
}

fn question_toggle(entry_id: &str, summary: &str, expanded: bool, label: El, k: &Kit) -> El {
    let toggle_id = entry_id.to_string();
    let description = if expanded {
        format!("Collapse question: {summary}")
    } else {
        format!("Show full question: {summary}")
    };
    let mut toggle = row()
        .key(format!("overlay-question-toggle-{entry_id}"))
        .w_full()
        .min_w(0.0)
        .center_y()
        .justify_end()
        .gap(6.0)
        .py(1.0)
        .radius(6.0)
        .hit()
        .label(description)
        .expanded(expanded)
        .hover_fill(k.c.hover)
        .on_press(move |state: &mut OverlayState, tx: &mut rune::Tx| {
            state.reading.lock().unwrap().interact();
            if !state.expanded_questions.remove(&toggle_id) {
                state.expanded_questions.insert(toggle_id.clone());
                tx.scroll_into_view(format!("overlay-question-toggle-{toggle_id}"));
            }
        });

    if expanded {
        toggle = toggle
            .child(text(CHEVRON_DOWN).font(k.ty.ui).color(k.c.text_muted))
            .child(label);
    } else {
        toggle = toggle
            .child(
                text(summary.to_string())
                    .font(k.ty.ui)
                    .color(k.c.text_base)
                    .truncate()
                    .min_w(0.0),
            )
            .child(text(CHEVRON_RIGHT).font(k.ty.ui_medium).color(k.c.text_muted))
            .child(label);
    }
    toggle
}

pub(super) fn entry_view(
    state: &OverlayState,
    entry: &ChatEntry,
    reveal: Option<usize>,
    width: f32,
    k: &Kit,
) -> El {
    let opacity = state.snapshot.config.overlay.opacity.clamp(0.25, 1.0);
    let surface_alpha = (opacity * 0.90).clamp(0.25, 1.0);
    let show_tools = state.snapshot.config.show_tool_summary;

    let full_md = build_entry_markdown(entry);
    let full_md = reveal
        .and_then(|end| full_md.get(..end))
        .unwrap_or(&full_md);

    let folded_summary = folded_user_question(entry);
    let is_user = entry.role == TurnRole::User;
    let message = Message::new(entry.role, width);
    let frame = |contents| {
        message
            .row(format!("overlay-entry-{}", entry.id), contents)
            .scroll_anchor()
    };
    let body = || {
        message.markdown(
            full_md,
            format!("overlay-md-{}", entry.id),
            &state.image_cache,
            &state.loaded_images,
            k,
            Some(surface_alpha),
        )
    };

    if is_user {
        let expanded = folded_summary.is_some() && state.expanded_questions.contains(&entry.id);

        if let Some(summary) = folded_summary.as_deref().filter(|_| !expanded) {
            return frame(question_toggle(
                &entry.id,
                summary,
                false,
                message.label(k),
                k,
            ));
        }

        let header = if let Some(summary) = folded_summary.as_deref() {
            question_toggle(&entry.id, summary, true, message.label(k), k)
        } else {
            message.label(k)
        };
        return frame(
            col()
                .min_w(0.)
                .items_end()
                .gap(4.)
                .child(header)
                .child(body()),
        );
    }

    let tool_summary = if show_tools && entry.role == TurnRole::Assistant {
        format_tool_summary(&entry.tools_used)
    } else {
        None
    };

    let role_caption = message.label(k);
    let header = if entry.title.is_none() && tool_summary.is_none() {
        role_caption
    } else {
        let mut header = row()
            .w_full()
            .min_w(0.0)
            .flex_wrap()
            .center_y()
            .gap(6.0)
            .child(role_caption);
        if let Some(ref title) = entry.title {
            header = header.child(
                text(title.as_str())
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base)
                    .wrap()
                    .wrap_anywhere()
                    .min_w(0.0),
            );
        }
        if let Some(summary) = tool_summary {
            header = header.child(
                text(summary)
                    .font(k.ty.caption())
                    .color(k.c.text_muted)
                    .wrap()
                    .wrap_anywhere()
                    .min_w(0.0),
            );
        }
        header
    };

    frame(col().min_w(0.).gap(4.).child(header).child(body()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat_entry(role: TurnRole, markdown: &str) -> ChatEntry {
        ChatEntry {
            id: "entry-1".into(),
            timestamp_ms: 0,
            role,
            title: None,
            markdown: markdown.into(),
            attachments: vec![],
            tools_used: vec![],
            spoken: false,
        }
    }

    #[test]
    fn folds_at_110_chars_or_any_multiline_question() {
        assert!(!question_is_foldable("short question"));
        assert!(!question_is_foldable(&"a".repeat(QUESTION_FOLD_CHARS - 1)));
        assert!(question_is_foldable(&"a".repeat(QUESTION_FOLD_CHARS)));
        assert!(question_is_foldable("first line\nsecond line"));
        assert!(question_is_foldable("first line\r\nsecond line"));
        assert!(!question_is_foldable("  padded single line  "));
    }

    #[test]
    fn summary_collapses_whitespace_to_one_line() {
        assert_eq!(
            question_summary("  first\n\nsecond\tthird  "),
            "first second third"
        );
    }

    #[test]
    fn summary_truncates_on_a_character_boundary_with_ellipsis() {
        let question = format!("{} café", "é".repeat(130));
        let summary = question_summary(&question);
        assert!(summary.ends_with('…'));
        assert_eq!(summary.chars().count(), QUESTION_SUMMARY_MAX_CHARS);
        let without_ellipsis = &summary[..summary.len() - '…'.len_utf8()];
        assert!(!without_ellipsis.ends_with(' '));
    }

    #[test]
    fn fits_summary_without_truncation() {
        let short = "a".repeat(QUESTION_SUMMARY_MAX_CHARS);
        assert_eq!(question_summary(&short), short);
    }

    #[test]
    fn only_long_or_multiline_user_questions_fold() {
        let mut entry = chat_entry(TurnRole::User, "short question");
        assert!(folded_user_question(&entry).is_none());

        entry.markdown = "line one\nline two".into();
        assert_eq!(
            folded_user_question(&entry).as_deref(),
            Some("line one line two")
        );

        entry.role = TurnRole::Assistant;
        assert!(folded_user_question(&entry).is_none());
    }
}
