use super::*;
use kova_opencode::ExecutionPhase;

pub(super) struct Notice {
    pub text: String,
    // Stop and every change of Brain destination invalidate queued work.
    pub epoch: u64,
    pub approval: Option<PendingApproval>,
}

impl Notice {
    pub(super) fn current(&self, inner: &DaemonInner) -> bool {
        self.pending(inner.stop_epoch, &inner.approvals)
            && inner.config.dictation.mode != VoiceMode::Dictation
    }

    fn pending(&self, epoch: u64, approvals: &[PendingApproval]) -> bool {
        self.epoch == epoch && self.approval.as_ref().is_none_or(|expected| {
            approvals.iter().any(|a| {
                a.connection_id == expected.connection_id
                    && a.session_id == expected.session_id && a.id == expected.id
            })
        })
    }
}

pub(super) fn prompt_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("msg_kova_{:x}_{:x}_{seq:x}", now_ms(), std::process::id())
}

impl Delivery {
    pub(super) fn register(&mut self, inbox: &str) {
        self.inbox = Some(inbox.to_owned());
        self.unconfirmed = true;
        self.idle_sample = None;
        self.recovery_errors = 0;
        self.delivery_warning = None;
        self.diagnostic(DeliveryStep::Submitted);
    }

    pub(super) fn confirm(&mut self) {
        if std::mem::take(&mut self.unconfirmed) {
            self.diagnostic(DeliveryStep::Confirmed);
        }
    }

    // One idle read can race dequeue, execution startup or marker persistence.
    fn stable_idle(&mut self, head: Option<String>, now: Instant) -> bool {
        if let Some((last, time)) = &self.idle_sample && last == &head {
            return now.duration_since(*time) >= Duration::from_secs(10);
        }
        self.idle_sample = Some((head, now));
        false
    }

    pub(super) fn owner(&self, session: Option<&str>) -> Option<&str> {
        if self.stopped
            || session.is_some_and(|sid| {
                self.session
                    .as_ref()
                    .is_none_or(|(_, current)| current != sid)
            })
        {
            return None;
        }
        self.inbox.as_deref()
    }

    pub(super) fn owns(&self, inbox: &str) -> bool {
        self.owner(None) == Some(inbox)
    }

    // A stopped turn still owns its slot until the server finishes it.
    pub(super) fn close_attempt(&mut self, inbox: &str) -> bool {
        if self.inbox.as_deref() != Some(inbox) {
            return false;
        }
        self.inbox = None;
        // An interrupt can cancel an MCP handler while it publishes the chat
        // snapshot, before the voice actor has received any audio request.
        if std::mem::take(&mut self.voice_reserved) {
            self.voice = true;
        }
        true
    }
}

impl DaemonCore {
    pub(super) async fn reserve_brain(&self, epoch: u64) -> Result<(
        tokio::sync::OwnedMutexGuard<()>, tokio::sync::MutexGuard<'_, ()>,
    ), String> {
        let stop = {
            let inner = self.inner.read().await;
            if inner.stop_epoch != epoch {
                return Err("Brain request cancelled.".into());
            }
            inner.stop_waiters.clone().notified_owned()
        };
        tokio::select! {
            biased;
            _ = stop => Err("Brain request cancelled.".into()),
            result = tokio::time::timeout(Duration::from_secs(30), async {
                let slot = self.brain_slot.clone().lock_owned().await;
                (slot, self.brain_send.lock().await)
            }) => result.map_err(|_| "The previous Brain request is still pending. This request was not sent.".into()),
        }
    }

    // The slot and ID already live in Delivery. Dropping this future, including
    // on a lost response, cannot admit a second prompt to the same session.
    pub(super) async fn post_registered(&self, client: &OpenCodeClient, sid: &str,
        inbox: &str, text: &str, files: &[PromptFileAttachment]) -> Result<(), String> {
        let result = tokio::time::timeout(Duration::from_secs(20),
            client.brain_prompt(sid, inbox, text, files)).await;
        let mut inner = self.inner.write().await;
        if inner.delivery.inbox.as_deref() != Some(inbox) || !inner.same_brain(client, sid) {
            return Err("Brain request cancelled.".into());
        }
        if !inner.delivery.unconfirmed {
            // The matching inbox delivery event is also an acknowledgement.
            return Ok(());
        }
        match result {
            Ok(Ok(id)) => {
                // Follow the returned ID even if the server generated its own.
                inner.delivery.inbox = Some(id);
                inner.delivery.confirm();
                return Ok(());
            }
            Ok(Err(kova_opencode::OpenCodeError::Status {
                status: 400 | 401 | 403 | 404 | 413 | 415 | 422, ..
            })) => {
                let message = "OpenCode rejected the prompt.";
                inner.delivery.diagnostic(DeliveryStep::Rejected);
                if inner.delivery.turn.is_some() {
                    inner.review.finish(false);
                    if !inner.delivery.stopped {
                        self.report_brain_failure(&mut inner, message.into());
                    }
                }
                inner.finish_brain_turn();
                drop(inner);
                self.publish_snapshot().await;
                return Err(message.into());
            }
            _ => {}
        }
        let message = "OpenCode did not confirm receipt. Kova is checking the request before sending another.";
        if !inner.delivery.stopped {
            inner.delivery.diagnostic(DeliveryStep::Unconfirmed);
            inner.delivery.delivery_warning = Some(message);
        }
        drop(inner);
        self.publish_snapshot().await;
        Err(message.into())
    }

    // SSE is a wakeup, not proof of which prompt finished. Also recover after
    // disconnects and events that race the commit of the idle marker.
    pub(super) async fn brain_recovery(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            if self.inner.read().await.delivery.inbox.is_some() {
                self.check_brain_end(None).await;
            }
        }
    }

    pub(super) async fn check_brain_end(&self, hint: Option<(String, ExecutionPhase, Option<String>)>) {
        use ExecutionPhase::*;
        let Ok(check) = self.brain_check.try_lock() else { return };
        let (client, sid, inbox) = {
            // A terminal event can beat the response to POST /prompt.
            let _send = self.brain_send.lock().await;
            let inner = self.inner.read().await;
            let Some((original, sid)) = inner.delivery.session.clone() else {
                return;
            };
            if !inner.same_brain(&original, &sid) { return; }
            let Some(client) = inner.config.brain.connection_id.as_ref()
                .and_then(|cid| inner.clients.get(cid)).cloned() else { return };
            let Some(inbox) = inner.delivery.inbox.clone() else {
                return;
            };
            if hint.as_ref().is_some_and(|(id, _, _)| id != &inbox) { return; }
            (client, sid, inbox)
        };
        let scan = tokio::time::timeout(Duration::from_secs(15), client.brain_turn(&sid, &inbox)).await;
        let (phase, recovered) = match scan {
            Ok(Ok(Some(phase))) if phase != Started => (phase, false),
            _ => {
                let probe = tokio::time::timeout(Duration::from_secs(10), client.brain_idle_head(&sid)).await;
                let mut inner = self.inner.write().await;
                if !inner.same_brain(&client, &sid) || inner.delivery.inbox.as_deref() != Some(&inbox) {
                    return;
                }
                let d = &mut inner.delivery;
                match probe {
                    Ok(Ok(head)) => {
                        d.recovery_errors = 0;
                        let Some(head) = head else {
                            d.idle_sample = None;
                            return;
                        };
                        if !d.stable_idle(head, Instant::now()) { return; }
                        (Interrupted, true)
                    }
                    _ => {
                        d.idle_sample = None;
                        d.recovery_errors = d.recovery_errors.saturating_add(1);
                        if d.recovery_errors == 2 {
                            d.delivery_warning = Some("Can't verify the current request. Check the OpenCode connection or start a new conversation.");
                            drop(inner);
                            self.publish_snapshot().await;
                        }
                        return;
                    }
                }
            }
        };
        let send = self.brain_send.lock().await;
        drop(check);
        let retry = {
            let mut inner = self.inner.write().await;
            if !inner.same_brain(&client, &sid) || !inner.delivery.close_attempt(&inbox) {
                return;
            }
            let mode = inner.config.output_mode;
            inner.delivery.respect_silence(mode);
            let retryable = !recovered && inner.delivery.retryable_end(phase);
            let stopped = inner.delivery.stopped || inner.turn_stopped;
            inner.delivery.diagnostic(match phase {
                Interrupted if recovered => DeliveryStep::IdleRecovered,
                Interrupted => DeliveryStep::Interrupted,
                Failed => DeliveryStep::ExecutionFailed,
                Succeeded => DeliveryStep::ExecutionSucceeded,
                Started => unreachable!("only terminal executions close an attempt"),
            });
            let missing = !stopped
                && retryable
                && inner.delivery.nudged
                && inner.delivery.pending()
                && !inner.dictation.status.active;
            let error = hint.filter(|(_, p, _)| *p == phase).and_then(|(_, _, e)| e);
            if recovered && !stopped && inner.delivery.pending() {
                let reason = if inner.delivery.unconfirmed {
                    "OpenCode is idle and the request could not be confirmed. Check the conversation before retrying."
                } else {
                    "OpenCode is idle but the request ended without a complete reply."
                };
                self.report_brain_failure(&mut inner, reason.into());
            } else if missing {
                let reason = match (inner.delivery.chat, inner.delivery.voice) {
                    (false, true) => "The spoken answer didn't arrive.",
                    (true, false) => "The written answer didn't arrive.",
                    _ => "The model finished without sending a reply to Kova.",
                };
                self.report_brain_failure(&mut inner, reason.into());
            } else if let Some(reason) = brain_failure_reason(phase, error, stopped, false) {
                let reason = turns::with_provider(
                    inner
                        .config
                        .brain
                        .model
                        .as_ref()
                        .map(|model| model.provider_id.as_str()),
                    reason,
                );
                self.report_brain_failure(&mut inner, reason);
            } else if phase == Succeeded && inner.delivery.turn.is_some() && !stopped {
                inner.brain_failure = None;
            }
            let retry = if retryable && !stopped && !inner.dictation.status.active {
                inner.delivery.nudge()
            } else {
                None
            };
            if retry.is_none() {
                if !stopped && inner.delivery.pending() {
                    inner.delivery.diagnostic(DeliveryStep::DeliveryFailed);
                }
                inner.review.finish(phase == Succeeded && !stopped);
                inner.finish_brain_turn();
            }
            retry.map(|message| (message, inner.stop_epoch))
        };
        if let Some((message, epoch)) = retry {
            let notice = Notice { text: message.into(), epoch, approval: None };
            let result = self
                .send_locked_notice(&client, &sid, &notice, None, None)
                .await;
            let mut inner = self.inner.write().await;
            if !inner.delivery.nudged || !inner.same_brain(&client, &sid) {
                return;
            }
            if let Err(err) = result && inner.delivery.inbox.is_none() {
                warn!(error = %err, "Failed to nudge Brain");
                if !inner.delivery.stopped && !inner.dictation.status.active {
                    inner.delivery.diagnostic(DeliveryStep::NudgeFailed);
                    self.report_brain_failure(&mut inner,
                        "The missing reply could not be requested. Check the OpenCode connection.".into());
                }
                inner.review.finish(false);
                inner.finish_brain_turn();
            }
        }
        drop(send);
        self.publish_snapshot().await;
        if retry.is_none() {
            // A slow history or token refresh must not stall the recovery loop.
            let _ = tokio::time::timeout(Duration::from_secs(15), async {
                self.refresh_turns().await;
                self.publish_snapshot().await;
                self.refresh_brain_context_tokens(true).await;
            }).await;
        }
    }
}

#[test]
fn pending_notices_expire_on_stop_or_approval_removal() {
    let approval = PendingApproval {
        id: "permission".into(), session_id: "ses_worker".into(), connection_id: "local".into(),
        kind: ApprovalKind::Permission, title: String::new(), detail: String::new(),
        destructive_reason: None, field_keys: Vec::new(),
    };
    let notice = Notice { text: String::new(), epoch: 4, approval: Some(approval.clone()) };
    assert!(notice.pending(4, std::slice::from_ref(&approval)));
    assert!(!notice.pending(5, std::slice::from_ref(&approval)));
    assert!(!notice.pending(4, &[]));
    assert!(!notice.pending(4, &[PendingApproval { connection_id: "another".into(), ..approval }]));
    let update = Notice { approval: None, ..notice };
    assert!(update.pending(4, &[]));
    assert!(!update.pending(5, &[]));
}

#[tokio::test]
async fn early_output_and_uncertain_posts_keep_the_same_slot() {
    let slot = Arc::new(Mutex::new(()));
    let mut d = Delivery::new(3, OutputMode::Both, "Hello");
    d.slot = Some(slot.clone().lock_owned().await);
    let first = prompt_id();
    d.register(&first);
    assert!(d.unconfirmed && d.owns(&first));
    assert!(d.take_chat());
    assert!(!d.close_attempt("another"));
    assert!(slot.try_lock().is_err());
    let now = Instant::now();
    assert!(!d.stable_idle(None, now));
    assert!(!d.stable_idle(None, now + Duration::from_secs(1)));
    assert!(!d.stable_idle(Some(first.clone()), now + Duration::from_secs(15)));
    assert!(d.stable_idle(Some(first.clone()), now + Duration::from_secs(30)));
    assert!(d.close_attempt(&first));
    let next = prompt_id();
    assert_ne!(first, next);
    d.register(&next);
    assert!(!d.stable_idle(Some(first), now + Duration::from_secs(45)));
    assert!(slot.try_lock().is_err());
}

#[test]
fn closed_and_stopped_attempts_reject_output_even_after_capture_resumes() {
    let mut d = Delivery::default();
    assert_eq!(d.owner(None), None);
    assert!(!d.take_voice() && !d.take_chat());
    d = Delivery::new(1, OutputMode::Both, "Hello");
    d.inbox = Some("first".into());
    assert!(d.owns("first"));
    assert_eq!(d.owner(Some("another-session")), None);
    d.stopped = true;
    assert!(!d.owns("first"));
    assert!(!d.take_chat() && !d.take_voice());
    assert!(d.nudge().is_none());
    assert!(d.close_attempt("first"));
    assert!(!d.close_attempt("first"));
}

#[test]
fn delivery_evidence_tracks_only_pending_channels_and_retry_state() {
    let mut d = Delivery::new(1234567, OutputMode::Both, "SECRET");
    d.register("SECRET");
    d.confirm();
    assert!(d.take_chat());
    for _ in 0..3 {
        d.repeated_reply();
    }
    let duplicate = serde_json::to_value(d.evidence(DeliveryStep::DuplicateChat)).unwrap();
    assert_eq!(duplicate, json!({
        "step":"duplicate_chat", "chat_pending":false, "speech_pending":true,
        "duplicates":3, "nudged":false
    }));
    assert!(d.close_attempt("SECRET"));
    assert!(d.nudge().is_some());
    let retry = d.evidence(DeliveryStep::Submitted);
    assert!(retry.nudged && retry.speech_pending && !retry.chat_pending);
    assert_eq!(retry.duplicates, 0);
    assert!(d.take_voice());
    d.voice_reserved = true;
    assert!(d.evidence(DeliveryStep::SpeechAttempt).speech_pending);
    d.voice_reserved = false;
    assert!(!d.evidence(DeliveryStep::SpeechAccepted).speech_pending);
}

#[test]
fn interruption_before_audio_submission_preserves_missing_speech() {
    let mut d = Delivery::new(2, OutputMode::Both, "Hello");
    d.inbox = Some("first".into());
    assert!(d.take_chat() && d.take_voice());
    d.voice_reserved = true;
    d.loop_interrupt = true;
    assert!(d.close_attempt("first"));
    assert!(d.retryable_end(ExecutionPhase::Interrupted));
    assert!(d.nudge().unwrap().contains("kova_speak"));
    assert!(!d.take_chat());
}

#[tokio::test]
async fn nudge_keeps_user_slot_and_rejects_old_terminals_and_image_work() {
    let slot = Arc::new(Mutex::new(()));
    let mut d = Delivery::new(7, OutputMode::Both, "Hello");
    d.slot = Some(slot.clone().lock_owned().await);
    d.inbox = Some("original".into());
    let image_owner = d.owner(None).unwrap().to_owned();
    assert!(d.take_chat());
    assert!(d.close_attempt("original"));
    assert!(d.nudge().unwrap().contains("kova_speak"));
    assert!(slot.try_lock().is_err());
    assert_eq!(d.owner(None), None);
    d.inbox = Some("retry".into());
    assert!(!d.owns(&image_owner));
    assert!(!d.close_attempt("original"));
    assert!(d.owns("retry"));
    assert!(!d.take_chat());
    assert!(d.take_voice());
    assert!(d.close_attempt("retry"));
    assert!(d.nudge().is_none());
    drop(d);
    assert!(slot.try_lock().is_ok());
}

#[test]
fn each_notice_has_optional_but_bounded_output() {
    for id in ["worker-1", "worker-2"] {
        let mut d = Delivery {
            inbox: Some(id.into()),
            voice: true,
            ..Default::default()
        };
        assert!(d.owns(id));
        assert!(d.nudge().is_none());
        assert!(d.take_chat() && !d.take_chat());
        assert!(d.take_voice() && !d.take_voice());
        assert!(d.close_attempt(id));
        assert!(!d.owns(id));
    }
}
