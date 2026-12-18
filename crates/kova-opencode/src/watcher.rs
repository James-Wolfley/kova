use std::time::Duration;

use futures_util::StreamExt;
use kova_core::PendingApproval;
use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::client::{OpenCodeClient, parse_form_value, parse_permission_value};

const SSE_TYPES: &[&str] = &[
    "session.created",
    "session.inbox.delivered",
    "session.inbox.cancelled",
    "session.execution.started",
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
    "session.tool.input.started",
    "permission.asked",
    "permission.replied",
    "form.created",
    "form.replied",
    "form.cancelled",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionPhase {
    Started,
    Succeeded,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone)]
pub enum OpenCodeEvent {
    Connected {
        connection_id: String,
    },
    Disconnected {
        connection_id: String,
        error: String,
    },
    SessionCreated {
        connection_id: String,
        session_id: String,
        parent_id: Option<String>,
    },
    Inbox {
        connection_id: String,
        session_id: String,
        inbox_id: String,
        cancelled: bool,
    },
    SessionExecution {
        connection_id: String,
        session_id: String,
        phase: ExecutionPhase,
    },
    ToolStarted {
        connection_id: String,
        session_id: String,
        tool_name: String,
    },
    ApprovalsBootstrapped {
        connection_id: String,
        approvals: Vec<PendingApproval>,
    },
    ApprovalAdded(PendingApproval),
    ApprovalRemoved {
        connection_id: String,
        approval_id: String,
    },
}

/// Runs a resilient SSE watcher loop for one OpenCode server connection.
/// Re-bootstraps pending permissions and forms on every connect/reconnect.
pub async fn run_sse_watcher(
    connection_id: String,
    client: OpenCodeClient,
    tx: mpsc::Sender<OpenCodeEvent>,
) {
    let mut backoff = Duration::from_secs(1);

    loop {
        if tx.is_closed() {
            return;
        }
        match watch_once(&connection_id, &client, &tx).await {
            Ok(()) => {
                backoff = Duration::from_secs(1);
                let _ = tx
                    .send(OpenCodeEvent::Disconnected {
                        connection_id: connection_id.clone(),
                        error: "SSE stream ended; reconnecting".into(),
                    })
                    .await;
            }
            Err(err) => {
                warn!(connection = %connection_id, error = %err, "OpenCode SSE disconnected");
                let _ = tx
                    .send(OpenCodeEvent::Disconnected {
                        connection_id: connection_id.clone(),
                        error: err,
                    })
                    .await;
            }
        }

        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(20));
    }
}

async fn watch_once(
    connection_id: &str,
    client: &OpenCodeClient,
    tx: &mpsc::Sender<OpenCodeEvent>,
) -> Result<(), String> {
    let mut url = url::Url::parse(&format!("{}/api/event", client.base_url()))
        .map_err(|e| e.to_string())?;
    {
        let mut q = url.query_pairs_mut();
        for ty in SSE_TYPES {
            q.append_pair("types", ty);
        }
    }

    let resp = client
        .auth(
            client
                .http()
                .get(url)
                .header(reqwest::header::ACCEPT, "text/event-stream"),
        )
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("SSE HTTP {}", resp.status()));
    }

    let _ = tx
        .send(OpenCodeEvent::Connected {
            connection_id: connection_id.to_string(),
        })
        .await;

    // Bootstrap ephemeral pending permissions and forms right after connecting.
    let mut approvals = Vec::new();
    if let Ok(perms) = client.list_permissions(connection_id).await {
        approvals.extend(perms);
    }
    if let Ok(forms) = client.list_forms(connection_id).await {
        approvals.extend(forms);
    }
    let _ = tx
        .send(OpenCodeEvent::ApprovalsBootstrapped {
            connection_id: connection_id.to_string(),
            approvals,
        })
        .await;

    let mut stream = resp.bytes_stream();
    let mut buf = String::new();

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&bytes);
        buf.push_str(&text);

        while let Some(pos) = buf.find('\n') {
            let line = buf[..pos].trim_end_matches('\r').to_string();
            buf.drain(..=pos);

            if line.is_empty() || line.starts_with(':') {
                continue;
            }
            if let Some(payload) = line.strip_prefix("data:") {
                let payload = payload.trim();
                if payload.is_empty() {
                    continue;
                }
                if let Some(ev) = parse_sse_frame(connection_id, payload) {
                    if tx.send(ev).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }

    Ok(())
}

fn parse_sse_frame(connection_id: &str, raw: &str) -> Option<OpenCodeEvent> {
    let env: Value = serde_json::from_str(raw).ok()?;
    let ty = env.get("type")?.as_str()?;
    let data = env.get("data").unwrap_or(&Value::Null);

    match ty {
        "session.inbox.delivered" | "session.inbox.cancelled" => Some(OpenCodeEvent::Inbox {
            connection_id: connection_id.to_owned(),
            session_id: data.get("sessionID")?.as_str()?.to_owned(),
            inbox_id: data.get("inboxID")?.as_str()?.to_owned(),
            cancelled: ty == "session.inbox.cancelled",
        }),
        "session.created" => {
            let session_id = data
                .get("sessionID")
                .or_else(|| data.get("id"))
                .and_then(Value::as_str)?
                .to_string();
            let parent_id = data
                .get("parentID")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            Some(OpenCodeEvent::SessionCreated {
                connection_id: connection_id.to_string(),
                session_id,
                parent_id,
            })
        }
        "session.execution.started"
        | "session.execution.succeeded"
        | "session.execution.failed"
        | "session.execution.interrupted" => {
            let session_id = data.get("sessionID").and_then(Value::as_str)?.to_string();
            let phase = match ty {
                "session.execution.started" => ExecutionPhase::Started,
                "session.execution.succeeded" => ExecutionPhase::Succeeded,
                "session.execution.failed" => ExecutionPhase::Failed,
                _ => ExecutionPhase::Interrupted,
            };
            Some(OpenCodeEvent::SessionExecution {
                connection_id: connection_id.to_string(),
                session_id,
                phase,
            })
        }
        "session.tool.input.started" => {
            let session_id = data.get("sessionID").and_then(Value::as_str)?.to_string();
            let tool_name = data
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_string();
            Some(OpenCodeEvent::ToolStarted {
                connection_id: connection_id.to_string(),
                session_id,
                tool_name,
            })
        }
        "permission.asked" => parse_permission_value(connection_id, data).map(OpenCodeEvent::ApprovalAdded),
        "permission.replied" => {
            let approval_id = data
                .get("requestID")
                .or_else(|| data.get("id"))
                .and_then(Value::as_str)?
                .to_string();
            Some(OpenCodeEvent::ApprovalRemoved {
                connection_id: connection_id.to_string(),
                approval_id,
            })
        }
        "form.created" => parse_form_value(connection_id, data).map(OpenCodeEvent::ApprovalAdded),
        "form.replied" | "form.cancelled" => {
            let approval_id = data
                .get("id")
                .or_else(|| data.get("formID"))
                .and_then(Value::as_str)?
                .to_string();
            Some(OpenCodeEvent::ApprovalRemoved {
                connection_id: connection_id.to_string(),
                approval_id,
            })
        }
        other => {
            debug!(event = other, "ignoring unhandled OpenCode SSE event");
            None
        }
    }
}
