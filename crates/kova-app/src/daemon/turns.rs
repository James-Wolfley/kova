use super::*;
use kova_core::state::ChatTurn;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct History {
    pub entries: BTreeMap<String, ChatTurn>,
    pub boundary: Option<String>,
    messages: HashMap<String, String>,
}

// Only trust the marker in Kova's prompt header, never a quoted marker in user text.
fn turn_id(marker: &str) -> Option<u64> {
    marker
        .strip_prefix("[User turn: ")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

fn prompt_body(rest: &str) -> Option<(u64, &str)> {
    let rest = if rest.starts_with("[Handoff from previous Kova conversation]\n") {
        rest.split_once("\n[Current user message]\n")?.1
    } else {
        rest
    };
    let (marker, payload) = rest.split_once('\n')?;
    Some((turn_id(marker)?, payload))
}

fn legacy_prompt_body(text: &str) -> Option<&str> {
    let mut lines = text.splitn(4, '\n');
    lines.next()?.strip_prefix("[OutputMode: ")?;
    lines.next()?.strip_prefix("[Worker focus: ")?;
    lines.next()?.strip_prefix("[Working memory: ")?;
    lines.next()
}

fn user_prompt(message: &Value) -> Option<(u64, &str)> {
    let text = message["text"].as_str()?;
    if let Some(rest) = legacy_prompt_body(text) {
        return prompt_body(rest);
    }
    let (first, rest) = text.split_once('\n')?;
    if let Some(time) = turn_id(first) {
        return Some((time, rest));
    }
    if matches!(
        first,
        "[Kova turn: screen]"
            | "[Kova turn: clipboard]"
            | "[Kova turn: screen,clipboard]"
            | "[Kova turn: handoff]"
    ) {
        return prompt_body(rest);
    }
    None
}

fn provider_error(message: &Value) -> String {
    let reason = kova_opencode::watcher::execution_error(message);
    with_provider(message["model"]["providerID"].as_str(), reason)
}

pub(super) fn with_provider(provider: Option<&str>, reason: String) -> String {
    match provider.filter(|p| {
        !p.is_empty()
            && p.len() <= 60
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    }) {
        Some(provider) => format!("{provider}: {reason}"),
        None => reason,
    }
}

impl History {
    fn from_messages(chat: &[ChatEntry], state: &Value, messages: &[Value]) -> Self {
        let mut result = Self {
            boundary: state["revert"]["messageID"].as_str().map(str::to_owned),
            ..Default::default()
        };
        let mut current = None;
        let mut cutoff = None;
        for msg in messages.iter().rev() {
            match msg["type"].as_str() {
                Some("user") => {
                    current = None;
                    let Some((time, payload)) = user_prompt(msg) else {
                        continue;
                    };
                    let Some(mid) = msg["id"].as_str() else {
                        continue;
                    };
                    let Some((index, entry)) = chat
                        .iter()
                        .enumerate()
                        .find(|(_, e)| e.role == TurnRole::User && e.timestamp_ms == time)
                    else {
                        continue;
                    };
                    if result.boundary.as_deref() == Some(mid) {
                        cutoff = Some(index);
                    }
                    // Never recapture a screen, clipboard or changed file on retry.
                    let plain = entry.attachments.is_empty()
                        && payload == entry.markdown
                        && msg["files"].as_array().is_none_or(Vec::is_empty);
                    result.messages.insert(entry.id.clone(), mid.to_owned());
                    result.entries.insert(entry.id.clone(), ChatTurn::default());
                    current = Some((&entry.id, plain));
                }
                Some("assistant" | "idle") => {
                    // A failed continuation can follow an already delivered reply or action.
                    if let Some((_, plain)) = &mut current
                        && msg["content"]
                            .as_array()
                            .is_some_and(|parts| parts.iter().any(|part| part["type"] == "tool"))
                    {
                        *plain = false;
                    }
                    if let Some((id, plain)) = current
                        && (msg["finish"] == "error" || msg["outcome"] == "failed")
                        && let Some(turn) = result.entries.get_mut(id)
                    {
                        turn.error.get_or_insert_with(|| provider_error(msg));
                        turn.can_retry = plain;
                    }
                    if msg["type"] == "idle" {
                        current = None;
                    }
                }
                _ => {}
            }
        }
        if let Some(i) = cutoff {
            for entry in &chat[i..] {
                let turn = result.entries.entry(entry.id.clone()).or_default();
                turn.reverted = true;
                turn.can_retry = false;
            }
        }
        result
    }
}

fn target(inner: &DaemonInner) -> Option<(OpenCodeClient, String)> {
    let brain = &inner.config.brain;
    Some((
        inner.clients.get(brain.connection_id.as_ref()?)?.clone(),
        brain.session_id.clone()?,
    ))
}

impl DaemonCore {
    // A prompt implicitly commits the staged revert, even on startup before
    // we have loaded the local view of the conversation.
    pub(super) async fn check_background_prompt(
        client: &OpenCodeClient,
        sid: &str,
    ) -> Result<(), String> {
        let state = tokio::time::timeout(Duration::from_secs(5), client.brain_state(sid))
            .await
            .map_err(|_| "Timed out checking the conversation.")?
            .map_err(|_| "Could not verify the conversation.")?;
        if state["id"] != sid || !state["revert"].is_null() {
            return Err(
                "Background prompt paused until the conversation revert is resolved.".into(),
            );
        }
        Ok(())
    }

    async fn read_turns(
        &self,
        client: &OpenCodeClient,
        sid: &str,
    ) -> Result<(History, Value), String> {
        let (state, messages) = tokio::time::timeout(Duration::from_secs(8), async {
            tokio::try_join!(client.brain_state(sid), client.brain_history(sid))
        })
        .await
        .map_err(|_| "OpenCode timed out reading this conversation.")?
        .map_err(|_| "Could not load the conversation from OpenCode.")?;
        let inner = self.inner.read().await;
        if !inner.same_brain(client, sid)
            || state["id"] != sid
            || state["agent"] != inner.config.brain.agent
            || !state["parentID"].is_null()
            || state["location"]["directory"]
                .as_str()
                .map(std::path::Path::new)
                != Some(inner.config.brain.project_dir.as_path())
        {
            return Err("Conversation changed. Try again.".into());
        }
        Ok((
            History::from_messages(&inner.chat, &state, &messages),
            state,
        ))
    }

    pub(super) async fn refresh_turns(&self) {
        let _send = self.brain_send.lock().await;
        self.reload_turns().await;
    }

    async fn reload_turns(&self) {
        let Some((client, sid)) = target(&*self.inner.read().await) else {
            return;
        };
        let Ok((turns, state)) = self.read_turns(&client, &sid).await else {
            return;
        };
        let mut inner = self.inner.write().await;
        if !inner.same_brain(&client, &sid) {
            return;
        }
        if state["outcome"] == "failed"
            && turns.boundary.is_none()
            && let Some(last) = inner.chat.iter().rev().find(|e| e.role == TurnRole::User)
            && let Some(error) = turns.entries.get(&last.id).and_then(|t| t.error.clone())
        {
            inner.brain_failure = Some(error);
        }
        inner.turns = turns;
    }

    pub(super) async fn turn_action(
        &self, action: ControlRequest, origin: kova_voice::support::Origin,
    ) -> Result<(), String> {
        let epoch = self.inner.read().await.stop_epoch;
        let _send = self.brain_send.try_lock()
            .map_err(|_| "Wait for the active turn to finish.")?;
        if self.inner.read().await.delivery.slot.is_some() {
            return Err("Wait for the active turn to finish.".into());
        }
        let (client, sid) = target(&*self.inner.read().await).ok_or("No active conversation.")?;
        {
            tokio::time::timeout(Duration::from_secs(8), client.idle_marker(&sid))
                .await
                .map_err(|_| "OpenCode timed out checking for active work.")?
                .map_err(|_| "Could not confirm that the conversation is idle.")?;
        }
        let (turns, state) = self.read_turns(&client, &sid).await?;
        let inner = self.inner.read().await;
        if inner.stop_epoch != epoch || !inner.same_brain(&client, &sid)
            || inner.config.dictation.mode == VoiceMode::Dictation
            || inner.delivery.slot.is_some()
            || inner.dictation.status.active
            || matches!(
                inner.phase,
                VoicePhase::Thinking | VoicePhase::Speaking | VoicePhase::Capturing
            )
            || inner.brain_start.is_some()
            || state["time"]["busy"].as_u64().unwrap_or(0)
                > state["time"]["idle"].as_u64().unwrap_or(0)
        {
            return Err("Wait for the active turn to finish.".into());
        }
        let stale = "This turn changed or is no longer available.";
        if turns.boundary != inner.turns.boundary {
            return Err(stale.into());
        }
        match action {
            ControlRequest::RetryTurn { chat_id } => {
                if turns.boundary.is_some()
                    || inner.turns.messages.get(&chat_id) != turns.messages.get(&chat_id)
                    || !turns.entries.get(&chat_id).is_some_and(|t| t.can_retry)
                {
                    return Err(stale.into());
                }
                let text = inner
                    .chat
                    .iter()
                    .find(|e| e.id == chat_id)
                    .ok_or(stale)?
                    .markdown
                    .clone();
                let mode = inner.config.output_mode;
                let slot = self.brain_slot.clone().try_lock_owned()
                    .map_err(|_| "Wait for the active turn to finish.")?;
                drop(inner);
                self.ambient_ring.lock().await.clear_follow_up_window();
                return self
                    .submit_turn(
                        text.clone(),
                        text.clone(),
                        text,
                        vec![],
                        vec![],
                        super::DispatchGuard {
                            epoch,
                            dictation_started: None,
                            capture: CaptureIntent::default(),
                        },
                        mode,
                        slot,
                        origin,
                    )
                    .await;
            }
            ControlRequest::RevertTurn { chat_id } => {
                let mid = turns.messages.get(&chat_id).ok_or(stale)?;
                if turns.boundary.is_some() || inner.turns.messages.get(&chat_id) != Some(mid) {
                    return Err(stale.into());
                }
                drop(inner);
                tokio::time::timeout(Duration::from_secs(8), client.stage_revert(&sid, mid))
                    .await
                    .map_err(|_| "OpenCode timed out staging the revert.")?
                    .map_err(|_| "OpenCode could not revert this turn.")?;
            }
            ControlRequest::UndoRevert if turns.boundary.is_some() => {
                drop(inner);
                tokio::time::timeout(Duration::from_secs(8), client.undo_revert(&sid))
                    .await
                    .map_err(|_| "OpenCode timed out undoing the revert.")?
                    .map_err(|_| "OpenCode could not undo the revert.")?;
            }
            _ => return Err(stale.into()),
        }
        self.reload_turns().await;
        self.publish_snapshot().await;
        let inner = self.inner.read().await;
        if !inner.same_brain(&client, &sid) || inner.turns.boundary == turns.boundary {
            return Err("Could not confirm the revert status. Refresh the conversation.".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, time: u64, role: TurnRole) -> ChatEntry {
        ChatEntry {
            id: id.into(),
            timestamp_ms: time,
            role,
            title: None,
            markdown: "same question".into(),
            spoken: false,
            attachments: vec![],
            tools_used: vec![],
        }
    }

    fn user(time: u64, text: &str) -> Value {
        json!({"type":"user","id":format!("msg_{time}"),
            "text":format!("[OutputMode: chat_only]\n[Worker focus: none]\n[Working memory: on]\n[User turn: {time}]\n{text}")})
    }

    #[test]
    fn failures_track_the_correct_turn_and_never_replay_context() {
        let chat = [
            entry("first", 1, TurnRole::User),
            entry("second", 2, TurnRole::User),
            entry("third", 3, TurnRole::User),
            entry("fourth", 4, TurnRole::User),
        ];
        let error = json!({"type":"assistant","finish":"error","model":{"providerID":"wolfwire"},
            "error":{"type":"provider.invalid-request","status":400,"message":"private data"}});
        let mut with_image = user(4, "same question");
        with_image["files"] = json!([{"uri":"secret"}]);
        let history = History::from_messages(
            &chat,
            &Value::Null,
            &[
                error.clone(),
                with_image,
                error.clone(),
                user(3, "same question\n[Clipboard: private]"),
                json!({"type":"idle","outcome":"failed"}),
                error.clone(),
                user(2, "same question"),
                error,
                json!({"type":"user","text":"[Worker update: done]\n[User turn: 1]\nsame question"}),
                json!({"type":"idle","outcome":"succeeded"}),
                user(1, "same question"),
            ],
        );
        assert!(history.entries["first"].error.is_none());
        assert!(history.entries["second"].can_retry);
        let msg = history.entries["second"].error.as_ref().unwrap();
        assert!(msg.contains("wolfwire") && msg.contains("HTTP 400") && !msg.contains("private"));
        assert!(!history.entries["third"].can_retry);
        assert!(!history.entries["fourth"].can_retry);
    }

    #[test]
    fn failed_continuation_does_not_offer_to_repeat_tool_actions() {
        let chat = [entry("asked", 1, TurnRole::User)];
        let history = History::from_messages(
            &chat,
            &Value::Null,
            &[
                json!({"type":"idle","outcome":"failed"}),
                json!({"type":"assistant","content":[{"type":"tool","name":"kova_reply"}]}),
                user(1, "same question"),
            ],
        );
        assert!(history.entries["asked"].error.is_some());
        assert!(!history.entries["asked"].can_retry);
    }

    #[test]
    fn staged_boundary_includes_replies_and_undo_restores_them() {
        let chat = [
            entry("old", 1, TurnRole::User),
            entry("new", 2, TurnRole::User),
            entry("reply", 3, TurnRole::Assistant),
        ];
        let messages = [user(2, "same question"), user(1, "same question")];
        let state = json!({"revert":{"messageID":"msg_2"}});
        let history = History::from_messages(&chat, &state, &messages);
        assert!(!history.entries["old"].reverted);
        assert!(history.entries["new"].reverted && history.entries["reply"].reverted);
        let restored = History::from_messages(&chat, &Value::Null, &messages);
        assert!(restored.boundary.is_none() && restored.entries.values().all(|t| !t.reverted));
    }

    fn prompt(text: &str) -> Value {
        json!({"type":"user","text":text})
    }

    #[test]
    fn recognizes_legacy_and_compact_prompt_formats() {
        let legacy = prompt(
            "[OutputMode: chat_only]\n[Worker focus: none]\n[Working memory: on]\n[User turn: 12]\nhello",
        );
        assert_eq!(user_prompt(&legacy), Some((12, "hello")));

        let compact = prompt("[User turn: 13]\nhello\nworld");
        assert_eq!(user_prompt(&compact), Some((13, "hello\nworld")));

        for marker in ["screen", "clipboard", "screen,clipboard", "handoff"] {
            let message = prompt(&format!("[Kova turn: {marker}]\n[User turn: 14]\npayload"));
            assert_eq!(user_prompt(&message), Some((14, "payload")));
        }
    }

    #[test]
    fn handoffs_require_a_recognized_header_and_never_unwrap_user_text() {
        let legacy = prompt(
            "[OutputMode: chat_only]\n[Worker focus: none]\n[Working memory: on]\n[Handoff from previous Kova conversation]\nold\n\n[Current user message]\n[User turn: 21]\nnew",
        );
        assert_eq!(user_prompt(&legacy), Some((21, "new")));

        for marker in ["screen", "clipboard", "screen,clipboard", "handoff"] {
            let compact = prompt(&format!(
                "[Kova turn: {marker}]\n[Handoff from previous Kova conversation]\nold\n\n[Current user message]\n[User turn: 22]\nnew"
            ));
            assert_eq!(user_prompt(&compact), Some((22, "new")));
        }

        let fake = prompt(
            "[User turn: 23]\n[Handoff from previous Kova conversation]\nold\n\n[Current user message]\n[User turn: 99]\nnew",
        );
        assert_eq!(
            user_prompt(&fake),
            Some((
                23,
                "[Handoff from previous Kova conversation]\nold\n\n[Current user message]\n[User turn: 99]\nnew"
            ))
        );

        let bare = prompt(
            "[Handoff from previous Kova conversation]\nold\n\n[Current user message]\n[User turn: 24]\nnew",
        );
        assert_eq!(user_prompt(&bare), None);

        let truncated = prompt(
            "[Kova turn: screen]\n[Handoff from previous Kova conversation]\nold\n[User turn: 25]\nnew",
        );
        assert_eq!(user_prompt(&truncated), None);
    }

    #[test]
    fn ignores_fake_markers_outside_prompt_headers() {
        for text in [
            "[Worker update: done]\n[User turn: 1]\nsame question",
            "hello\n[User turn: 1]\nsame question",
            "[Kova turn: camera]\n[User turn: 1]\nsame question",
            "[Kova turn: screen, clipboard]\n[User turn: 1]\nsame question",
            "[Kova turn: screen]\nhello\n[User turn: 1]\nsame question",
            "[User turn: nope]\nhello",
        ] {
            assert_eq!(user_prompt(&prompt(text)), None, "{text}");
        }
        assert_eq!(
            user_prompt(&prompt("[User turn: 1]\n[User turn: 2]\nfake")),
            Some((1, "[User turn: 2]\nfake"))
        );
    }

    #[test]
    fn history_tracks_compact_prompt_turns() {
        let chat = [
            entry("first", 1, TurnRole::User),
            entry("second", 2, TurnRole::User),
        ];
        let history = History::from_messages(
            &chat,
            &Value::Null,
            &[
                json!({"type":"assistant","finish":"error","model":{"providerID":"wolfwire"},
                    "error":{"type":"provider.invalid-request","status":400,"message":"private data"}}),
                json!({"type":"user","id":"msg_2","text":"[User turn: 2]\nsame question"}),
                json!({"type":"user","id":"msg_1","text":"[Kova turn: screen,clipboard]\n[User turn: 1]\nsame question"}),
            ],
        );
        assert!(history.entries["first"].error.is_none());
        assert!(history.entries["second"].can_retry);
        assert_eq!(history.messages.get("first").map(String::as_str), Some("msg_1"));
        assert_eq!(history.messages.get("second").map(String::as_str), Some("msg_2"));
    }
}
