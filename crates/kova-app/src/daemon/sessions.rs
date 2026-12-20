use super::*;
use anyhow::{Context, bail, ensure};
use futures_util::{StreamExt, stream};
use kova_core::attachments::{Attachment, Attachments};

/// Elapsed time changes on every poll even when no worker has made progress.
#[derive(Default)]
pub(super) struct StatusReads {
    previous: Option<(u64, Instant)>,
    repeats: u32,
}

impl StatusReads {
    pub(super) fn response(&mut self, status: Value) -> Value {
        use std::hash::{DefaultHasher, Hash, Hasher};

        // Keep no approval text or attachment data between calls.
        let mut hash = DefaultHasher::new();
        let mut snapshot = status.clone();
        for worker in snapshot["workers"].as_array_mut().into_iter().flatten() {
            if let Some(fields) = worker.as_object_mut() {
                fields.remove("elapsed_secs");
            }
        }
        snapshot.hash(&mut hash);
        let key = hash.finish();
        // Recover from missed inbox/idle events after a gap in polling.
        let last = self.previous.replace((key, Instant::now()));
        if last.is_none_or(|(old, at)| old != key || at.elapsed() >= Duration::from_secs(10)) {
            self.repeats = 0;
            return status;
        }
        self.repeats = self.repeats.saturating_add(1);
        if self.repeats.is_power_of_two() {
            warn!(repeats = self.repeats, "Repeated worker status request");
        }
        json!({"unchanged":true,"message":"Use the previous snapshot. Stop polling and finish this turn. Kova sends worker updates automatically."})
    }
}

#[test]
fn status_reads_distinguish_progress_from_elapsed_time() {
    let mut reads = StatusReads::default();
    let mut status = json!({"workers":[{"elapsed_secs":1}],"approvals":[]});
    assert_eq!(reads.response(status.clone()), status);
    status["workers"][0]["elapsed_secs"] = json!(2);
    assert_eq!(reads.response(status.clone())["unchanged"], true);
    status["approvals"] = json!([{"id":"new"}]);
    assert_eq!(reads.response(status.clone()), status);
    status["workers"][0]["progress"] = json!("done");
    assert_eq!(reads.response(status.clone()), status);
}

fn field<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args[name]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing or empty {name}"))
}

fn endpoint(client: &OpenCodeClient) -> Result<&str> {
    let url = reqwest::Url::parse(client.base_url())?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Use a server URL without embedded credentials, query or fragment"
    );
    Ok(client.base_url())
}

fn attachment_info(a: &Attachment) -> Value {
    json!({"handle":a.handle,"connection_id":a.connection_id,"session_id":a.session_id,
        "directory":a.directory,"project_id":a.project_id,"title":a.title,"pinned":a.pinned})
}

impl DaemonCore {
    async fn find_sessions(&self, args: &Value) -> Result<Value> {
        let connection = args["connection"].as_str();
        let cursor = args["cursor"].as_str();
        ensure!(
            cursor.is_none() || connection.is_some(),
            "A cursor requires a connection ID"
        );
        let (entries, brain) = {
            let inner = self.inner.read().await;
            let entries = inner
                .config
                .connections
                .iter()
                .filter(|c| connection.is_none_or(|id| c.id == id))
                .map(|c| {
                    (
                        c.id.clone(),
                        c.name.clone(),
                        inner.clients.get(&c.id).cloned(),
                    )
                })
                .collect::<Vec<_>>();
            let brain = if managed::selected(&inner.config) {
                inner.config.inactive_brain.as_ref().and_then(|b| b.session_id.clone())
            } else {
                inner.config.brain.session_id.clone()
            };
            (entries, brain)
        };
        ensure!(!entries.is_empty(), "No matching paired server");
        let search = args["search"].as_str();
        let directory = args["directory"].as_str();
        let mut results = stream::iter(entries)
            .map(|(id, name, client)| async move {
                let page = async {
                    let cli = client.context("Server unavailable")?;
                    let page = tokio::time::timeout(
                        Duration::from_secs(8),
                        cli.search_sessions(search, directory, cursor),
                    )
                    .await
                    .context("Search timed out")??;
                    Ok::<_, anyhow::Error>(page)
                }
                .await;
                (id, name, page)
            })
            .buffer_unordered(4);
        let mut sessions = Vec::new();
        let mut pages = Vec::new();
        let mut errors = Vec::new();
        while let Some((id, name, page)) = results.next().await {
            match page {
                Ok(page) => {
                    for item in page.items {
                        if brain.as_ref() == Some(&item.id) {
                            continue;
                        }
                        let mut row = serde_json::to_value(item)?;
                        row["connection"] = json!(id);
                        row["server"] = json!(name);
                        sessions.push(row);
                    }
                    if let Some(next) = page.next {
                        pages.push(json!({"connection":id,"next":next}));
                    }
                }
                Err(err) => errors.push(format!("{name}: {err}")),
            }
        }
        sessions.sort_by_key(|s| std::cmp::Reverse(s["updated"].as_i64()));
        Ok(json!({"sessions":sessions,"pages":pages,"errors":errors}))
    }

    async fn session_client(&self, cid: &str, sid: &str) -> Result<OpenCodeClient> {
        ensure!(cid != managed::ID, "Select a paired worker server");
        let inner = self.inner.read().await;
        ensure!(
            inner.config.brain.session_id.as_deref() != Some(sid)
                && inner.config.inactive_brain.as_ref().and_then(|b| b.session_id.as_deref()) != Some(sid),
            "The Brain cannot be its own worker"
        );
        inner
            .clients
            .get(cid)
            .cloned()
            .context("This server is unavailable. Check the paired connection.")
    }

    pub(super) async fn session_action(&self, action: &str, args: Value) -> Result<Value> {
        match action {
            "start_project" => return self.start_project(&args).await,
            "search_sessions" => return self.find_sessions(&args).await,
            "attach_session" | "inspect_session" => {
                let cid = field(&args, "connection")?;
                let sid = field(&args, "session_id")?;
                let client = self.session_client(cid, sid).await?;
                let excerpt = action == "inspect_session" && args["excerpt"] == true;
                let inspection = tokio::time::timeout(
                    Duration::from_secs(10),
                    client.inspect_session(sid, excerpt),
                )
                .await
                .context("Inspection timed out")??;
                if action == "inspect_session" {
                    return Ok(serde_json::to_value(inspection)?);
                }
                let s = inspection.session;
                let _lock = self.attachment_lock.lock().await;
                let a = Attachments::load()?.attach(
                    cid,
                    endpoint(&client)?,
                    sid,
                    &s.directory,
                    &s.project_id,
                    &s.title,
                )?;
                return Ok(json!({"attachment":attachment_info(&a)}));
            }
            "send_to_session" => return self.send_attached(&args).await,
            _ => {}
        }
        let _lock = self.attachment_lock.lock().await;
        let mut registry = Attachments::load()?;
        match action {
            "worker_status" => {}
            "focus_session" => registry.set_focus(
                args.get("handle")
                    .map(|_| field(&args, "handle"))
                    .transpose()?,
            )?,
            "pin_session" => registry.set_pinned(
                field(&args, "handle")?,
                args["pinned"].as_bool().context("Missing pinned flag")?,
            )?,
            "detach_session" => registry.detach(field(&args, "handle")?)?,
            _ => bail!("Unknown worker action"),
        }
        Ok(
            json!({"attachments":registry.items.iter().map(attachment_info).collect::<Vec<_>>(),
            "focus":registry.focus}),
        )
    }

    async fn send_attached(&self, args: &Value) -> Result<Value> {
        let handle = field(args, "handle")?;
        ensure!(
            args.get("prompt").is_some() ^ args.get("relay_turn").is_some(),
            "Supply either prompt or relay_turn"
        );
        let delivery = worker_delivery_mode(args).map_err(anyhow::Error::msg)?;
        let prompt = worker_prompt(args, &self.inner.read().await.recent_turns)
            .map_err(anyhow::Error::msg)?;
        // Serialize local sends without blocking inbox events during inspection.
        let _lock = self.attachment_lock.lock().await;
        let a = Attachments::load()?
            .items
            .into_iter()
            .find(|a| a.handle == handle)
            .context("Unknown attachment. Check worker_status.")?;
        let cid = &a.connection_id;
        let sid = &a.session_id;
        let client = self.session_client(cid, sid).await?;
        ensure!(
            endpoint(&client)? == a.endpoint,
            "Server changed. Verify the attachment again."
        );
        let inspection =
            tokio::time::timeout(Duration::from_secs(10), client.inspect_session(sid, false))
                .await
                .context("Session verification timed out")??;
        let live = inspection.session;
        ensure!(
            live.id == *sid && live.directory == a.directory && live.project_id == a.project_id,
            "The chat moved. Verify its new location before attaching again."
        );
        ensure!(
            inspection.pending_permissions == 0 && inspection.pending_forms == 0,
            "Resolve the pending question or approval before sending."
        );
        {
            let _send = self.worker_send.lock().await;
            ensure!(
                self.session_client(cid, sid).await?.base_url() == a.endpoint,
                "Connection changed"
            );
            let inbox = tokio::time::timeout(Duration::from_secs(20), client.worker_prompt(sid, &prompt,delivery))
                .await
                .context("Delivery uncertain. Check the chat before retrying.")?
                .context("Could not confirm delivery. Check the chat before retrying.")?;
            self.inner.write().await.tracker.queue(
                cid.clone(),
                sid.clone(),
                inbox,
                PendingWorker {
                    project_dir: a.directory,
                    title: live.title.clone(),
                    model: "Session model".into(),
                },
            );
        }
        self.publish_snapshot().await;
        Ok(
            json!({"dispatched":true,"queued":live.busy && delivery=="queue","steered":live.busy && delivery=="steer","delivery":delivery,"handle":handle,"connection":cid,"session_id":sid,"title":live.title}),
        )
    }
}
