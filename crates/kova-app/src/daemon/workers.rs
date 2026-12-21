use super::*;
use kova_opencode::WorkerCompletion;
use tokio::time::{sleep, timeout};

async fn retry_notice<F: std::future::Future<Output = bool> + Send>(
    mut send: impl FnMut() -> F,
    unit: Duration,
) {
    let mut delay = 1;
    while !send().await {
        warn!(
            retry_seconds = delay,
            "Worker completion not confirmed, retrying"
        );
        sleep(unit * delay).await;
        delay = (delay * 2).min(60);
    }
}

#[tokio::test]
async fn worker_retries_until_accepted() {
    let mut attempts = 0;
    retry_notice(
        || {
            attempts += 1;
            std::future::ready(attempts == 3)
        },
        Duration::ZERO,
    )
    .await;
    assert_eq!(attempts, 3);
}

impl DaemonCore {
    // Check history even when SSE looks healthy: a Desktop delivery may
    // have been missed, or the worker may report during daemon startup.
    pub(super) async fn verified_dispatch(
        &self,
        session: &str,
        requested: Option<&str>,
    ) -> Option<(kova_core::ActiveWorker, String)> {
        let (worker, inbox, client, peers) = {
            let inner = self.inner.read().await;
            let (w, i) = inner.tracker.candidate(session, requested)?;
            let client = inner.clients.get(&w.connection_id)?.clone();
            let peers = inner.tracker.peers(&w.connection_id, &w.session_id, &i);
            (w, i, client, peers)
        };
        let (phase, _) = timeout(
            Duration::from_secs(15),
            client.dispatch_turn(&worker.session_id, &inbox, peers),
        )
        .await
        .ok()?
        .ok()??;
        if phase != kova_opencode::ExecutionPhase::Started {
            return None;
        }
        Some((worker, inbox))
    }

    // A reconnect cannot replay missed events. Match the original inbox ID
    // before accepting reports or completing a restored worker.
    pub(super) async fn worker_recovery(self: Arc<Self>) {
        let mut watchdog = Instant::now();
        loop {
            let scan = watchdog.elapsed() >= Duration::from_secs(20);
            if scan {
                watchdog = Instant::now();
            }
            let checks = self.inner.read().await.tracker.recovery_checks(scan);
            for (cid, sid, inbox, children) in checks {
                let (client, peers) = {
                    let inner = self.inner.read().await;
                    (
                        inner.clients.get(&cid).cloned(),
                        inner.tracker.peers(&cid, &sid, &inbox),
                    )
                };
                let Some(client) = client else { continue };
                let Ok(Ok(Some((phase, _)))) = timeout(
                    Duration::from_secs(20),
                    client.dispatch_turn(&sid, &inbox, peers.clone()),
                )
                .await
                else {
                    continue;
                };
                let mut finished = Vec::new();
                for child in children {
                    if client.child_finished(&child).await.unwrap_or(false) {
                        finished.push(child);
                    }
                }
                {
                    let _send = self.worker_send.lock().await;
                    let mut inner = self.inner.write().await;
                    // A steer may have arrived while fetching message pages.
                    if inner.tracker.peers(&cid, &sid, &inbox) != peers {
                        continue;
                    }
                    inner
                        .tracker
                        .reconcile(&cid, &sid, &inbox, phase, &finished);
                }
                self.publish_snapshot().await;
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    async fn completion_notice(&self, done: &WorkerCompletion) -> String {
        let (server, client) = {
            let inner = self.inner.read().await;
            (
                inner
                    .config
                    .connection(&done.connection_id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| done.connection_id.clone()),
                inner.clients.get(&done.connection_id).cloned(),
            )
        };
        let status = match done.status {
            WorkerStatus::Succeeded => "succeeded",
            WorkerStatus::Failed => "failed",
            WorkerStatus::Interrupted => "interrupted",
            _ => "finished",
        };
        let (source, body) = if let Some(rep) = &done.report {
            let text = match &rep.details {
                Some(d) if !d.is_empty() => format!("{}\nDetails: {d}", rep.summary),
                _ => rep.summary.clone(),
            };
            ("worker_report", text)
        } else if done.status == WorkerStatus::Interrupted {
            ("interrupted", String::new())
        } else {
            let text = if let Some(client) = client {
                timeout(
                    Duration::from_secs(10),
                    client.worker_turn(&done.session_id, &done.inbox),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|(_, text)| text)
            } else {
                None
            };
            ("last_message_excerpt", text.unwrap_or_default())
        };
        format!(
            "[Worker finished: session_id={} | server={} | project={} | title={} | status={} | source={} | dispatch={}]\n{}",
            done.session_id, server, done.project_dir, done.title, status, source, done.inbox, body
        )
    }

    // One sender keeps delivery ordered. Never hold the daemon lock across
    // network calls. A Stop or conversation change cancels the queued notice.
    pub(super) async fn worker_delivery(self: Arc<Self>) {
        loop {
            let (next, epoch) = {
                let inner = self.inner.read().await;
                (inner.tracker.next_notice(), inner.stop_epoch)
            };
            let Some(done) = next else {
                sleep(Duration::from_millis(500)).await;
                continue;
            };
            let notice = delivery::Notice {
                text: self.completion_notice(&done).await,
                epoch,
                approval: None,
            };
            self.record_turn(TurnRole::System, notice.text.clone()).await;
            retry_notice(
                || async {
                    let brain = {
                        let inner = self.inner.read().await;
                        if inner.stop_epoch != epoch {
                            return true;
                        }
                        let cfg = &inner.config.brain;
                        cfg.connection_id
                            .as_ref()
                            .and_then(|id| inner.clients.get(id))
                            .cloned()
                            .zip(cfg.session_id.clone())
                    };
                    // A POST can succeed even if its response is lost.
                    if let Some((client, sid)) = brain
                        && client
                            .has_worker_notice(&sid, &done.inbox)
                            .await
                            .unwrap_or(false)
                    {
                        return true;
                    }
                    // Bound queue wait and POST separately. If the response is
                    // lost, recovery retains the registered inbox and slot.
                    self.send_brain_notice(&notice, Some(&done.inbox)).await.is_ok()
                        || self.inner.read().await.stop_epoch != epoch
                },
                Duration::from_secs(1),
            )
            .await;
            self.inner.write().await.tracker.acknowledge(&done.inbox);
            info!("Worker completion notice settled");
            self.publish_snapshot().await;
        }
    }
}
