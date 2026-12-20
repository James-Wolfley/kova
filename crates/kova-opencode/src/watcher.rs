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
        error: Option<String>,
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
                error: (phase == ExecutionPhase::Failed).then(|| execution_error(data)),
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

/// Maps only allowlisted provider error categories to safe user-facing text.
/// Raw error messages and response bodies are intentionally never forwarded.
pub fn execution_error(data: &Value) -> String {
    let error = data.get("error");
    let kind = error
        .and_then(|err| err.get("type"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let status = error.and_then(|e| e.get("status")).and_then(Value::as_u64)
        .filter(|code| (100..=599).contains(code));
    let suggest_new = |explanation: &str| {
        let code = status.map(|s| format!(" (HTTP {s})")).unwrap_or_default();
        format!("{explanation}{code} First, open the Chat menu and choose New conversation. Then try your request again.")
    };
    let explanation = match kind {
        "provider.invalid-request" => return suggest_new("The model rejected this request."),
        "provider.authentication" | "provider.auth" | "provider.unauthorized" => {
            "Provider authentication failed. Check the provider sign-in."
        }
        "provider.permission"
        | "provider.permission-denied"
        | "provider.forbidden" => {
            "Provider access was denied. Check provider permissions."
        }
        "provider.rate-limit" | "provider.rate-limited" | "provider.too-many-requests" => {
            "Provider rate limit reached. Try again later."
        }
        "provider.not-found" | "provider.model-not-found" => {
            "Provider could not find the requested model or resource. Check the provider configuration."
        }
        "provider.context-length"
        | "provider.context-length-exceeded"
        | "provider.context-overflow" => return suggest_new("This conversation is too long for the model."),
        "provider.request-too-large" => return suggest_new("The request is too large for the model."),
        "provider.timeout" | "provider.timed-out" => {
            "The provider request timed out. Try again later."
        }
        "provider.unavailable"
        | "provider.overloaded"
        | "provider.server-error"
        | "provider.internal-error" => "Provider is temporarily unavailable. Try again later.",
        "provider.quota"
        | "provider.quota-exceeded"
        | "provider.insufficient-quota"
        | "provider.billing" => {
            "Provider quota or billing limit reached. Check the provider account."
        }
        "provider.network" | "provider.connection" => {
            "Could not reach the provider. Check the connection and try again."
        }
        "provider.cancelled" | "provider.aborted" => "The provider request was cancelled.",
        _ if status == Some(400) => return suggest_new("The model rejected this request."),
        _ => "Model execution failed.",
    };
    match status {
        Some(status) => format!("{explanation} (HTTP {status})"),
        None => explanation.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed_error(raw: &str) -> Option<String> {
        match parse_sse_frame("conn", raw) {
            Some(OpenCodeEvent::SessionExecution {
                phase: ExecutionPhase::Failed,
                error,
                ..
            }) => error,
            other => panic!("expected failed execution event, got {other:?}"),
        }
    }

    #[test]
    fn failed_invalid_request_maps_category_and_status() {
        let error = failed_error(
            r#"{"type":"session.execution.failed","data":{"sessionID":"s","error":{"type":"provider.invalid-request","status":400,"message":"SECRET","response":{"body":"SECRET"}}}}"#,
        )
        .expect("failed execution should include an error");
        assert!(error.contains("The model rejected this request."));
        assert!(error.contains("Chat menu and choose New conversation"));
        assert!(error.contains("HTTP 400"));
        assert!(!error.contains("SECRET"));
    }

    #[test]
    fn fresh_chat_advice_is_specific_to_request_failures() {
        for (kind, status, expected) in [
            ("provider.error", 400, true),
            ("provider.context-overflow", 413, true),
            ("provider.auth", 401, false),
            ("provider.rate-limit", 429, false),
        ] {
            let text = execution_error(&serde_json::json!({"error":{"type":kind,"status":status}}));
            assert_eq!(text.contains("New conversation"), expected);
        }
    }

    #[test]
    fn failed_missing_error_uses_generic_message() {
        let error = failed_error(
            r#"{"type":"session.execution.failed","data":{"sessionID":"s"}}"#,
        )
        .expect("failed execution should include an error");
        assert_eq!(error, "Model execution failed.");
    }

    #[test]
    fn failed_error_never_leaks_private_fields() {
        let error = failed_error(
            r#"{"type":"session.execution.failed","data":{"sessionID":"s","error":{"type":"provider.secret-category","message":"SECRET_MESSAGE","response":{"body":"SECRET_BODY"},"status":503}}}"#,
        )
        .expect("failed execution should include an error");
        assert_eq!(error, "Model execution failed. (HTTP 503)");
        for secret in ["SECRET_", "provider.secret-category"] {
            assert!(!error.contains(secret), "leaked private data: {error}");
        }
    }

    #[test]
    fn non_failed_execution_phases_have_no_error() {
        for ty in [
            "session.execution.started",
            "session.execution.succeeded",
            "session.execution.interrupted",
        ] {
            let raw = format!(
                r#"{{"type":"{ty}","data":{{"sessionID":"s","error":{{"type":"provider.invalid-request","message":"SECRET"}}}}}}"#
            );
            match parse_sse_frame("conn", &raw) {
                Some(OpenCodeEvent::SessionExecution { error, .. }) => assert!(error.is_none(), "{ty}"),
                other => panic!("expected execution event, got {other:?}"),
            }
        }
    }

    #[test]
    fn error_status_must_be_valid_http_status() {
        let error = failed_error(
            r#"{"type":"session.execution.failed","data":{"sessionID":"s","error":{"type":"provider.invalid-request","status":99}}}"#,
        )
        .unwrap();
        assert!(!error.contains("HTTP"));

        let error = failed_error(
            r#"{"type":"session.execution.failed","data":{"sessionID":"s","error":{"type":"provider.invalid-request","status":600}}}"#,
        )
        .unwrap();
        assert!(!error.contains("HTTP"));
    }
}
