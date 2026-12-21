use super::*;
use crate::dictation_output;
use kova_core::dictation::{Action, Destination, Entry, Status};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct State {
    pub status: Status,
    pub entries: Vec<Entry>,
    target: Option<String>,
    test: bool,
    origin: kova_voice::support::Origin,
}

impl State {
    fn remember(&mut self, paths: &KovaPaths, days: u32, text: String) {
        let timestamp_ms = now_ms();
        let id = self.entries.first().map_or(timestamp_ms, |e| timestamp_ms.max(e.id + 1));
        self.entries.insert(0, Entry { text, timestamp_ms, id });
        self.retain(paths, days);
    }

    // A dismissal never goes through the output path, even in Always send mode.
    pub(super) fn dismiss(&mut self, paths: &KovaPaths, days: u32, text: String) {
        self.target = None;
        self.test = false;
        let preview = std::mem::take(&mut self.status.preview);
        if !std::mem::take(&mut self.status.active) {
            return;
        }
        let draft = if preview.starts_with(&text) { preview } else { text };
        self.status.status = "Dictation dismissed.".into();
        if !draft.trim().is_empty() {
            self.status.status = "Dismissed. Partial draft saved in Dictation.".into();
            self.remember(paths, days, draft);
        }
    }

    fn path(paths: &KovaPaths) -> PathBuf {
        paths.state_dir.join("dictations.json")
    }

    pub fn load(paths: &KovaPaths, days: u32) -> Self {
        let mut state = Self::default();
        if days > 0 {
            match std::fs::read(Self::path(paths)) {
                Ok(data) => match serde_json::from_slice(&data) {
                    Ok(entries) => state.entries = entries,
                    Err(_) => {
                        state.status.status = "Could not read dictation history.".into();
                        return state;
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return state,
                Err(_) => {
                    state.status.status = "Could not open dictation history.".into();
                    return state;
                }
            }
        }
        state.retain(paths, days);
        state
    }

    pub fn retain(&mut self, paths: &KovaPaths, days: u32) {
        if days == 0 {
            self.entries.truncate(1);
        } else {
            let cutoff = now_ms().saturating_sub(u64::from(days) * 86400000);
            self.entries.retain(|e| e.timestamp_ms >= cutoff);
            self.entries.truncate(100);
        }
        self.status.revision += 1;
        if self.save(paths, days).is_err() {
            self.status
                .status
                .push_str(" Could not update history on disk.");
        }
    }

    fn save(&self, paths: &KovaPaths, days: u32) -> anyhow::Result<()> {
        let path = Self::path(paths);
        if days == 0 || self.entries.is_empty() {
            if path.try_exists()? {
                std::fs::remove_file(path)?;
            }
        } else {
            let temp = tempfile::NamedTempFile::new_in(&paths.state_dir)?;
            serde_json::to_writer(temp.as_file(), &self.entries)?;
            temp.persist(path)?;
        }
        Ok(())
    }
}

impl DaemonCore {
    pub(super) async fn expire_dictations(&self) {
        let mut inner = self.inner.write().await;
        let days = inner.config.dictation.history_days;
        if days > 0
            && inner.dictation.entries.last().is_some_and(|e| {
                now_ms().saturating_sub(e.timestamp_ms) > u64::from(days) * 86400000
            })
        {
            inner.dictation.retain(&self.paths, days);
            drop(inner);
            self.publish_snapshot().await;
        }
    }

    pub(super) async fn dictation_event(&self, ev: VoiceEvent) {
        match ev {
            VoiceEvent::Dictating {
                test,
                origin,
            } => {
                let paste = {
                    let mut ring = self.ambient_ring.lock().await;
                    let mut inner = self.inner.write().await;
                    ring.clear_follow_up_window();
                    inner.follow_up_until_ms = None;
                    inner.assistant_preview.clear();
                    inner.dictation.test = test;
                    { inner.dictation.origin = origin; }
                    inner.dictation.status.active = true;
                    inner.dictation.status.stats = Default::default();
                    inner.dictation.status.status = "Dictating…".into();
                    inner.dictation.status.preview.clear();
                    !test && inner.config.dictation.destination == Destination::Paste
                };
                let target = if paste {
                    tokio::task::spawn_blocking(dictation_output::target)
                        .await
                        .unwrap_or_default()
                } else {
                    None
                };
                self.inner.write().await.dictation.target = target;
            }
            VoiceEvent::DictationPreview(text) => {
                let mut inner = self.inner.write().await;
                if inner.dictation.status.active && inner.config.dictation.live_text {
                    let stats = inner.config.ambient.diagnostics_enabled && inner.config.dictation.preview_stats;
                    let stats = stats && inner.dictation.origin.current();
                    let status = &mut inner.dictation.status;
                    if stats && status.preview != text {
                        status.stats.record(&status.preview, &text);
                        tracing::info!(?status.stats, "Dictation preview");
                    }
                    status.preview = text;
                }
            }
            VoiceEvent::DictationDone(result) => {
                let mut inner = self.inner.write().await;
                let cfg = inner.config.dictation.clone();
                let valid = inner.dictation.status.active
                    && !inner.muted
                    && inner.listening
                    && (cfg.mode != VoiceMode::Assistant || cfg.start_by_voice);
                inner.dictation.status.active = false;
                inner.dictation.status.preview.clear();
                let target = inner.dictation.target.take();
                let test = std::mem::take(&mut inner.dictation.test);
                match result {
                    Err(message) => inner.dictation.status.status = message.into(),
                    Ok(_) if !valid => inner.dictation.status.status = "Dictation canceled.".into(),
                    Ok(done) if done.text.trim().is_empty() => {
                        inner.dictation.status.status = "No words detected.".into()
                    }
                    Ok(done) => {
                        let text = done.text;
                        crate::support_report::text(inner.dictation.origin, "dictation", &text);
                        inner.dictation.status.status = "Dictation ready.".into();
                        inner.dictation.remember(&self.paths, cfg.history_days, text.clone());
                        drop(inner);
                        if !test && cfg.destination != Destination::Scratchpad {
                            let message = tokio::task::spawn_blocking(move || {
                                dictation_output::deliver(
                                    &text,
                                    cfg.destination == Destination::Paste,
                                    target.as_deref(),
                                    cfg.keep_clipboard,
                                    done.send,
                                    done.signature_break,
                                )
                            })
                            .await
                            .unwrap_or_else(|_| Err("Couldn't copy. Use Copy in Dictation.".into()))
                            .map(String::from)
                            .unwrap_or_else(|e| e);
                            self.inner.write().await.dictation.status.status = message;
                        }
                    }
                }
            }
            _ => return,
        }
        self.publish_snapshot().await;
    }

    pub(super) async fn dictate(&self, action: Action) -> ControlResponse {
        match action {
            Action::Toggle | Action::Test | Action::Raw | Action::Cancel | Action::Stop => {
                if action == Action::Cancel {
                    self.inner.write().await.dictation.status.active = false;
                }
                self.voice.dictate(action).await;
                return self.ok_snap(None);
            }
            Action::ReadClipboard => {
                let Ok(Ok(ClipboardPayload::Text(text))) = tokio::task::spawn_blocking(|| {
                    crate::context_capture::read_clipboard(256, 8000)
                })
                .await
                else {
                    return ControlResponse::Error {
                        message: "Copy some text first.".into(),
                    };
                };
                if let Err(message) = self.voice.read_local(text).await {
                    return ControlResponse::Error { message };
                }
            }
            Action::Clear | Action::Delete(_) => {
                let mut inner = self.inner.write().await;
                let days = inner.config.dictation.history_days;
                inner
                    .dictation
                    .entries
                    .retain(|e| matches!(action, Action::Delete(id) if e.id != id));
                inner.dictation.status.status = "History updated.".into();
                inner.dictation.retain(&self.paths, days);
            }
            Action::CopyLast | Action::Copy(_) => {
                let text = self
                    .inner
                    .read()
                    .await
                    .dictation
                    .entries
                    .iter()
                    .find(|e| action == Action::CopyLast || action == Action::Copy(e.id))
                    .map(|e| e.text.clone());
                let Some(text) = text else {
                    return ControlResponse::Error {
                        message: "No dictation available.".into(),
                    };
                };
                if !matches!(
                    tokio::task::spawn_blocking(move || dictation_output::deliver(
                        &text, false, None, true, false, None
                    ))
                    .await,
                    Ok(Ok(_))
                ) {
                    return ControlResponse::Error {
                        message: "Couldn't copy the dictation.".into(),
                    };
                }
                self.inner.write().await.dictation.status.status = "Copied.".into();
            }
        }
        self.publish_snapshot().await;
        self.ok_snap(None)
    }
}

#[test]
fn dismissal_recovers_only_an_active_draft_and_forgets_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let paths = KovaPaths { state_dir: dir.path().to_owned(), ..KovaPaths::resolve() };
    let mut state = State::default();
    state.status.active = true;
    state.target = Some("hypr:0x123".into());
    state.status.preview = "First sentence. Next".into();
    state.dismiss(&paths, 0, "First sentence.".into());
    assert!(!state.status.active && state.status.preview.is_empty() && state.target.is_none());
    assert_eq!(state.entries[0].text, "First sentence. Next");
    assert!(!State::path(&paths).exists());
    state.dismiss(&paths, 7, "late".into());
    assert_eq!(state.entries.len(), 1);
    assert!(!State::path(&paths).exists());
}

#[test]
fn session_only_history_does_not_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let paths = KovaPaths {
        state_dir: dir.path().to_owned(),
        ..KovaPaths::resolve()
    };
    let mut state = State::default();
    for (id, age) in [(3, 0), (2, 1), (1, 8)] {
        state.entries.push(Entry {
            id,
            timestamp_ms: now_ms() - age * 86400000,
            text: "example".into(),
        });
    }
    state.retain(&paths, 7);
    assert_eq!(State::load(&paths, 7).entries.len(), 2);
    state.retain(&paths, 0);
    assert_eq!(state.entries.len(), 1);
    assert!(!State::path(&paths).exists());
    assert!(State::load(&paths, 7).entries.is_empty());
}
