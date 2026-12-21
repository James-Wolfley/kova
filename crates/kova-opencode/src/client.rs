use kova_core::{
    ApprovalKind, ConnectionInventory, InventoryAgent, InventoryModel, InventoryProject,
    InventorySession, ModelRef, PendingApproval, destructive_reason,
};
use reqwest::{RequestBuilder, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::pairing::OpenCodeError;

mod sessions;
mod providers;
pub use sessions::{SessionExcerpt, SessionInspection, SessionPage, SessionSummary};

#[derive(Clone)]
pub struct OpenCodeClient {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
}

impl OpenCodeClient {
    #[cfg(any(target_os = "linux", windows))]
    pub(crate) fn managed(port: u16, password: String) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .build()?,
            base_url: format!("http://127.0.0.1:{port}"),
            token: Some(password),
        })
    }

    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Result<Self, OpenCodeError> {
        let raw = base_url.into();
        let parsed = Url::parse(raw.trim())
            .map_err(|e| OpenCodeError::InvalidInput(format!("invalid base_url: {e}")))?;
        let base_url = parsed.as_str().trim_end_matches('/').to_string();
        let http = crate::pairing::http_builder(&parsed).build()?;
        Ok(Self {
            http,
            base_url,
            token,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(crate) fn auth(&self, req: RequestBuilder) -> RequestBuilder {
        match &self.token {
            Some(tok) => req.basic_auth("opencode", Some(tok)),
            None => req,
        }
    }

    pub(crate) fn http(&self) -> &reqwest::Client {
        &self.http
    }

    async fn check_json<T: for<'de> Deserialize<'de>>(
        resp: reqwest::Response,
    ) -> Result<T, OpenCodeError> {
        let status = resp.status();
        if !status.is_success() {
            let detail = resp.text().await.unwrap_or_default();
            return Err(OpenCodeError::Status {
                status: status.as_u16(),
                detail,
            });
        }
        resp.json::<T>()
            .await
            .map_err(|e| OpenCodeError::Protocol(e.to_string()))
    }

    async fn check_empty(resp: reqwest::Response) -> Result<(), OpenCodeError> {
        let status = resp.status();
        if !status.is_success() {
            let detail = resp.text().await.unwrap_or_default();
            return Err(OpenCodeError::Status {
                status: status.as_u16(),
                detail,
            });
        }
        Ok(())
    }

    pub async fn list_projects(&self) -> Result<Vec<InventoryProject>, OpenCodeError> {
        let url = format!("{}/api/project", self.base_url);
        let resp = self.auth(self.http.get(&url)).send().await?;
        let raw: Vec<WireProject> = Self::check_json(resp).await?;
        Ok(raw
            .into_iter()
            .filter_map(|p| {
                let path = p.canonical.or(p.worktree).or(p.path)?;
                Some(InventoryProject { id: p.id, path })
            })
            .collect())
    }

    fn instruction_entries(&self, session: &str) -> Result<String, OpenCodeError> {
        if !session.starts_with("ses_") || !session.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err(OpenCodeError::InvalidInput("Invalid Brain session ID".into()));
        }
        Ok(format!("{}/api/experimental/session/{session}/instructions/entries", self.base_url))
    }

    /// Replace only Kova's current settings, independently of notebook retention.
    pub async fn set_brain_settings(&self, session: &str, settings: &Value) -> Result<(), OpenCodeError> {
        let url = format!("{}/kova.settings", self.instruction_entries(session)?);
        let request = self.http.put(url).json(&serde_json::json!({"value": settings}));
        Self::check_empty(self.auth(request).send().await?).await
    }

    /// Only reconcile the Brain's notebook. Never touch other instruction sources.
    pub async fn sync_memory(
        &self,
        session: &str,
        desired: &std::collections::BTreeMap<String, Value>,
    ) -> Result<(), OpenCodeError> {
        let url = self.instruction_entries(session)?;
        let resp = self.auth(self.http.get(&url)).send().await?;
        let remote: DataEnvelope<Vec<Value>> = Self::check_json(resp).await?;
        let current: std::collections::BTreeMap<_,_> = remote.data.iter().filter_map(|item| {
            let key = item["key"].as_str()?;
            key.starts_with("kova.memory.").then_some((key,&item["value"]))
        }).collect();
        let entry_url = |key: &str| -> Result<Url, OpenCodeError> {
            let mut entry = Url::parse(&url)
                .map_err(|e| OpenCodeError::InvalidInput(e.to_string()))?;
            entry.path_segments_mut()
                .map_err(|_| OpenCodeError::InvalidInput("Invalid session URL".into()))?
                .push(key);
            Ok(entry)
        };
        for key in current.keys().filter(|k| !desired.contains_key(**k)) {
            let resp = self.auth(self.http.delete(entry_url(key)?)).send().await?;
            Self::check_empty(resp).await?;
        }
        for (key,value) in desired {
            if current.get(key.as_str()).copied() == Some(value) { continue; }
            let resp = self.auth(self.http.put(entry_url(key)?).json(&serde_json::json!({"value": value}))).send().await?;
            Self::check_empty(resp).await?;
        }
        Ok(())
    }

    pub async fn list_sessions(
        &self,
        directory: Option<&str>,
    ) -> Result<Vec<InventorySession>, OpenCodeError> {
        let mut url = Url::parse(&format!("{}/api/session", self.base_url))
            .map_err(|e| OpenCodeError::InvalidInput(e.to_string()))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("limit", "50");
            if let Some(dir) = directory {
                q.append_pair("directory", dir);
            }
        }
        let resp = self.auth(self.http.get(url)).send().await?;
        let wrapped: DataEnvelope<Vec<WireSession>> = Self::check_json(resp).await?;
        Ok(wrapped
            .data
            .into_iter()
            .map(|s| InventorySession {
                id: s.id,
                title: s.title.unwrap_or_default(),
                parent_id: s.parent_id,
                outcome: s.outcome,
            })
            .collect())
    }

    /// Resolve the live location rather than trusting a cached title or a previous project.
    pub async fn verify_session(&self, id: &str, directory: &str) -> Result<String, OpenCodeError> {
        if !id.starts_with("ses_") || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err(OpenCodeError::InvalidInput(
                "Invalid OpenCode session ID".into(),
            ));
        }
        let url = format!("{}/api/session/{id}", self.base_url);
        let resp = self.auth(self.http.get(url)).send().await?;
        let session = Self::check_json::<DataEnvelope<Value>>(resp).await?.data;
        if session["id"] != id
            || session["location"]["directory"] != directory
            || !session["time"]["archived"].is_null()
        {
            return Err(OpenCodeError::InvalidInput(
                "Session is archived or does not match the selected project".into(),
            ));
        }
        Ok(session["title"].as_str().unwrap_or(id).to_owned())
    }

    pub async fn list_agents(
        &self,
        directory: Option<&str>,
    ) -> Result<Vec<InventoryAgent>, OpenCodeError> {
        let mut url = Url::parse(&format!("{}/api/agent", self.base_url))
            .map_err(|e| OpenCodeError::InvalidInput(e.to_string()))?;
        if let Some(dir) = directory {
            url.query_pairs_mut().append_pair("location[directory]", dir);
        }
        let resp = self.auth(self.http.get(url.clone())).send().await?;
        let wrapped: DataEnvelope<Vec<WireAgent>> = Self::check_json(resp).await?;
        tracing::debug!(%url, raw_count = wrapped.data.len(), "OpenCode list_agents response");
        Ok(wrapped
            .data
            .into_iter()
            .filter(|a| !a.hidden.unwrap_or(false))
            .map(|a| InventoryAgent {
                name: a.name,
                description: a.description,
            })
            .collect())
    }

    pub async fn list_models(
        &self,
        directory: Option<&str>,
    ) -> Result<Vec<InventoryModel>, OpenCodeError> {
        let mut url = Url::parse(&format!("{}/api/model", self.base_url))
            .map_err(|e| OpenCodeError::InvalidInput(e.to_string()))?;
        if let Some(dir) = directory {
            url.query_pairs_mut().append_pair("location[directory]", dir);
        }
        let resp = self.auth(self.http.get(url.clone())).send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(OpenCodeError::Status {
                status: status.as_u16(),
                detail: body,
            });
        }
        let wrapped: DataEnvelope<Vec<WireModel>> = serde_json::from_str(&body).map_err(|e| {
            OpenCodeError::Protocol(format!("{e}: {}", &body[..body.len().min(200)]))
        })?;
        tracing::debug!(%url, raw_count = wrapped.data.len(), "OpenCode list_models response");
        Ok(wrapped
            .data
            .into_iter()
            .filter(|m| m.enabled.unwrap_or(true))
            .filter_map(WireModel::into_inventory)
            .collect())
    }

    pub async fn fetch_inventory(
        &self,
        connection_id: &str,
        directory: Option<&str>,
    ) -> ConnectionInventory {
        let projects = async {
            self.check_compatibility().await?;
            self.list_projects().await.map_err(|_| {
                OpenCodeError::Protocol("Cannot read OpenCode V2 projects from /api/project".into())
            })
        };
        let projects = match projects.await {
            Ok(p) => p,
            Err(e) => {
                return ConnectionInventory {
                    connection_id: connection_id.to_string(),
                    connected: false,
                    last_error: Some(e.to_string()),
                    ..Default::default()
                };
            }
        };
        // OpenCode V2 returns 0 models when `location[directory]` is omitted, so always
        // supply either the requested directory or the first known project path.
        let effective_dir = directory
            .filter(|d| !d.trim().is_empty())
            .or_else(|| projects.first().map(|p| p.path.as_str()));
        let sessions = match self.list_sessions(effective_dir).await {
            Ok(v) => v,
            Err(_) => {
                return ConnectionInventory {
                    connection_id: connection_id.to_string(),
                    connected: false,
                    last_error: Some(
                        "Cannot read OpenCode V2 history from /api/session. Check the server version and pairing.".into(),
                    ),
                    ..Default::default()
                };
            }
        };
        let agents = match self.list_agents(effective_dir).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(connection = connection_id, dir = ?effective_dir, error = %e, "list_agents failed");
                Vec::new()
            }
        };
        let models = match self.list_models(effective_dir).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(connection = connection_id, dir = ?effective_dir, error = %e, "list_models failed");
                Vec::new()
            }
        };
        ConnectionInventory {
            connection_id: connection_id.to_string(),
            connected: true,
            last_error: None,
            projects,
            sessions,
            agents,
            models,
        }
    }

    pub async fn create_session(
        &self,
        directory: &str,
        agent: Option<&str>,
        model: Option<&ModelRef>,
        title: Option<&str>,
    ) -> Result<InventorySession, OpenCodeError> {
        let url = format!("{}/api/session", self.base_url);
        let body = CreateSessionBody {
            location: Some(LocationBody {
                directory: directory.to_string(),
            }),
            agent: agent.map(ToString::to_string),
            model: model.map(|m| WireModelRef {
                id: m.model_id.clone(),
                provider_id: m.provider_id.clone(),
                variant: m.effective_variant(),
            }),
            title: title.map(ToString::to_string),
        };
        let resp = self.auth(self.http.post(&url).json(&body)).send().await?;
        let wrapped: DataEnvelope<WireSession> = Self::check_json(resp).await?;
        Ok(InventorySession {
            id: wrapped.data.id,
            title: wrapped.data.title.unwrap_or_default(),
            parent_id: wrapped.data.parent_id,
            outcome: wrapped.data.outcome,
        })
    }

    pub async fn set_session_agent(
        &self,
        session_id: &str,
        agent: &str,
    ) -> Result<(), OpenCodeError> {
        let url = format!("{}/api/session/{session_id}/agent", self.base_url);
        let resp = self
            .auth(
                self.http
                    .post(&url)
                    .json(&serde_json::json!({ "agent": agent })),
            )
            .send()
            .await?;
        Self::check_empty(resp).await
    }

    pub async fn set_session_model(
        &self,
        session_id: &str,
        model: &ModelRef,
    ) -> Result<(), OpenCodeError> {
        let url = format!("{}/api/session/{session_id}/model", self.base_url);
        let mut model_obj = serde_json::json!({
            "id": model.model_id,
            "providerID": model.provider_id
        });
        if let Some(ref variant) = model.effective_variant() {
            if !variant.is_empty() {
                model_obj["variant"] = Value::String(variant.clone());
            }
        }
        let resp = self
            .auth(
                self.http
                    .post(&url)
                    .json(&serde_json::json!({ "model": model_obj })),
            )
            .send()
            .await?;
        Self::check_empty(resp).await
    }

    /// Sends an async prompt to an OpenCode V2 session (`POST /api/session/{id}/prompt`).
    pub async fn prompt(&self, session_id: &str, text: &str) -> Result<String, OpenCodeError> {
        self.prompt_with_files(session_id, text, &[]).await
    }

    pub async fn worker_prompt(&self, session_id: &str, text: &str, delivery: &str) -> Result<String, OpenCodeError> {
        self.post_prompt(session_id, serde_json::json!({"text": text, "delivery": delivery})).await
    }

    pub async fn completion_prompt(&self, session_id: &str, text: &str, inbox: &str) -> Result<String, OpenCodeError> {
        self.brain_prompt(session_id, &format!("msg_kova_{inbox}"), text, &[]).await
    }

    /// Register this ID locally before sending. V2 returns the same item on retries.
    pub async fn brain_prompt(
        &self, session_id: &str, inbox: &str, text: &str, files: &[PromptFileAttachment],
    ) -> Result<String, OpenCodeError> {
        let mut body = serde_json::json!({ "id": inbox, "text": text, "delivery": "queue" });
        if !files.is_empty() {
            body["files"] = serde_json::json!(files);
        }
        self.post_prompt(session_id, body).await
    }

    /// Sends an async prompt with optional file/image attachments (`data:` URIs or `file:` URIs)
    /// to an OpenCode V2 session (`POST /api/session/{id}/prompt`).
    pub async fn prompt_with_files(
        &self,
        session_id: &str,
        text: &str,
        files: &[PromptFileAttachment],
    ) -> Result<String, OpenCodeError> {
        let body = if files.is_empty() {
            serde_json::json!({ "text": text })
        } else {
            serde_json::json!({ "text": text, "files": files })
        };
        self.post_prompt(session_id, body).await
    }

    async fn post_prompt(&self, session_id: &str, body: serde_json::Value) -> Result<String, OpenCodeError> {
        let url = format!("{}/api/session/{session_id}/prompt", self.base_url);
        let resp = self.auth(self.http.post(&url).json(&body)).send().await?;
        let wrapped: DataEnvelope<WireInbox> = Self::check_json(resp).await?;
        Ok(wrapped.data.id)
    }

    pub async fn interrupt(&self, session_id: &str) -> Result<(), OpenCodeError> {
        let url = format!("{}/api/session/{session_id}/interrupt", self.base_url);
        let resp = self.auth(self.http.post(&url)).send().await?;
        Self::check_empty(resp).await
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<(), OpenCodeError> {
        let url = format!("{}/api/session/{session_id}", self.base_url);
        let resp = self.auth(self.http.delete(&url)).send().await?;
        Self::check_empty(resp).await
    }

    pub async fn list_permissions(
        &self,
        connection_id: &str,
    ) -> Result<Vec<PendingApproval>, OpenCodeError> {
        let url = format!("{}/api/permission/request", self.base_url);
        let resp = self.auth(self.http.get(&url)).send().await?;
        let wrapped: DataEnvelope<Vec<Value>> = Self::check_json(resp).await?;
        Ok(wrapped
            .data
            .iter()
            .filter_map(|v| parse_permission_value(connection_id, v))
            .collect())
    }

    pub async fn reply_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: &str,
        message: Option<&str>,
    ) -> Result<(), OpenCodeError> {
        let url = format!(
            "{}/api/session/{session_id}/permission/{request_id}/reply",
            self.base_url
        );
        let mut payload = serde_json::json!({ "decision": decision });
        if let Some(msg) = message {
            payload["message"] = Value::String(msg.to_string());
        }
        let resp = self.auth(self.http.post(&url).json(&payload)).send().await?;
        Self::check_empty(resp).await
    }

    pub async fn list_forms(
        &self,
        connection_id: &str,
    ) -> Result<Vec<PendingApproval>, OpenCodeError> {
        let url = format!("{}/api/form", self.base_url);
        let resp = self.auth(self.http.get(&url)).send().await?;
        let wrapped: DataEnvelope<Vec<Value>> = Self::check_json(resp).await?;
        Ok(wrapped
            .data
            .iter()
            .filter_map(|v| parse_form_value(connection_id, v))
            .collect())
    }

    pub async fn reply_form(
        &self,
        session_id: &str,
        form_id: &str,
        field_key: &str,
        answer: &str,
    ) -> Result<(), OpenCodeError> {
        let url = format!("{}/api/session/{session_id}/form/{form_id}/reply", self.base_url);
        let payload = serde_json::json!({
            "answer": {
                field_key: answer
            }
        });
        let resp = self.auth(self.http.post(&url).json(&payload)).send().await?;
        Self::check_empty(resp).await
    }

    /// Dynamically registers (or updates) a remote MCP server on OpenCode at runtime via
    /// `PUT /api/experimental/mcp/{server}` without touching disk config files.
    pub async fn register_remote_mcp(
        &self,
        server_name: &str,
        mcp_url: &str,
        directory: Option<&str>,
    ) -> Result<(), OpenCodeError> {
        let mut url = Url::parse(&format!(
            "{}/api/experimental/mcp/{server_name}",
            self.base_url
        ))
        .map_err(|e| OpenCodeError::InvalidInput(e.to_string()))?;
        if let Some(dir) = directory.filter(|d| !d.trim().is_empty()) {
            url.query_pairs_mut().append_pair("location[directory]", dir);
        }
        let body = serde_json::json!({
            "config": {
                "type": "remote",
                "url": mcp_url,
                "oauth": false,
                "codemode": false
            }
        });
        let resp = self.auth(self.http.put(url).json(&body)).send().await?;
        Self::check_empty(resp).await
    }

    /// Runs a stateless, session-free text generation via `POST /api/experimental/generate/text`.
    /// Creates zero sessions and stores nothing in any OpenCode project.
    pub async fn generate_text(
        &self,
        prompt: &str,
        model: Option<&ModelRef>,
    ) -> Result<String, OpenCodeError> {
        let url = format!("{}/api/experimental/generate/text", self.base_url);
        let send_once = |mref: Option<&WireModelRef>| {
            let mut payload = serde_json::json!({ "prompt": prompt });
            if let Some(m) = mref {
                payload["model"] = serde_json::to_value(m).unwrap_or(Value::Null);
            }
            self.auth(self.http.post(&url).json(&payload)).send()
        };

        let wire_model = model.map(|m| WireModelRef {
            id: m.model_id.clone(),
            provider_id: m.provider_id.clone(),
            variant: m.effective_variant(),
        });
        let has_variant = wire_model
            .as_ref()
            .and_then(|m| m.variant.as_ref())
            .is_some();

        let mut resp = send_once(wire_model.as_ref()).await?;
        // Dynamic providers can briefly return ModelNotFoundError while loading.
        // Retry the exact route first, without dropping the requested effort.
        if model.is_some() && resp.status() == reqwest::StatusCode::NOT_FOUND {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            resp = send_once(wire_model.as_ref()).await?;
        }
        // If a saved variant isn't recognized by the stateless endpoint, retry without variant.
        if has_variant
            && matches!(
                resp.status(),
                reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::BAD_REQUEST
            )
        {
            let fallback_model = model.map(|m| WireModelRef {
                id: m.model_id.clone(),
                provider_id: m.provider_id.clone(),
                variant: None,
            });
            resp = send_once(fallback_model.as_ref()).await?;
        }

        let wrapped: DataEnvelope<WireGenerateText> = Self::check_json(resp).await?;
        Ok(wrapped.data.text)
    }

    /// Queues OpenCode V2 native session compaction (`POST /api/session/{session_id}/compact`).
    pub async fn compact_session(&self, session_id: &str) -> Result<(), OpenCodeError> {
        let url = format!("{}/api/session/{session_id}/compact", self.base_url);
        let resp = self
            .auth(
                self.http
                    .post(&url)
                    .json(&serde_json::json!({"delivery": "queue"})),
            )
            .send()
            .await?;
        Self::check_empty(resp).await
    }

    /// Reads the latest measured context token occupancy (`input + cache.read + cache.write + output`)
    /// from the most recent assistant message in `session_id`.
    pub async fn latest_session_context_tokens(
        &self,
        session_id: &str,
    ) -> Result<Option<u64>, OpenCodeError> {
        let url = format!(
            "{}/api/session/{session_id}/message?order=desc&limit=8",
            self.base_url
        );
        let resp = self.auth(self.http.get(&url)).send().await?;
        let wrapped: DataEnvelope<Vec<Value>> = Self::check_json(resp).await?;
        Ok(Self::context_tokens_since_checkpoint(&wrapped.data))
    }

    fn context_tokens_since_checkpoint(messages: &[Value]) -> Option<u64> {
        for msg in messages {
            // A summary's generation cost is not the new context occupancy. Wait
            // for the first measured assistant step after the checkpoint.
            if msg["type"] == "compaction" && msg["status"] == "completed" {
                return None;
            }
            if msg["type"] != "assistant" {
                continue;
            }
            let Some(tokens) = msg.get("tokens").and_then(Value::as_object) else {
                continue;
            };
            let input = tokens.get("input").and_then(Value::as_u64).unwrap_or(0);
            let output = tokens.get("output").and_then(Value::as_u64).unwrap_or(0);
            let cache = tokens.get("cache").and_then(Value::as_object);
            let cache_read = cache
                .and_then(|c| c.get("read"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_write = cache
                .and_then(|c| c.get("write"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let total = input
                .saturating_add(cache_read)
                .saturating_add(cache_write)
                .saturating_add(output);
            if total > 0 {
                return Some(total);
            }
        }
        None
    }

    /// Reads `(message_id, text)` of the latest assistant message from a session.
    pub async fn latest_assistant_message(
        &self,
        session_id: &str,
    ) -> Result<Option<(String, String)>, OpenCodeError> {
        let url = format!(
            "{}/api/session/{session_id}/message?order=desc&limit=12",
            self.base_url
        );
        let resp = self.auth(self.http.get(&url)).send().await?;
        let wrapped: DataEnvelope<Vec<Value>> = Self::check_json(resp).await?;
        for msg in wrapped.data {
            let msg_type = msg
                .get("type")
                .or_else(|| msg.get("role"))
                .or_else(|| msg.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if msg_type != "assistant" {
                continue;
            }
            let msg_id = msg
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(parts) = msg.get("content").and_then(Value::as_array) {
                let mut texts = Vec::new();
                for part in parts {
                    // Only include visible text parts, skipping internal reasoning/tool payloads.
                    let part_type = part.get("type").and_then(Value::as_str).unwrap_or("text");
                    if part_type != "text" {
                        continue;
                    }
                    if let Some(t) = part.get("text").and_then(Value::as_str) {
                        let t = t.trim();
                        if !t.is_empty() {
                            texts.push(t.to_string());
                        }
                    }
                }
                if !texts.is_empty() {
                    let joined = texts.join("\n");
                    let snippet: String = joined.chars().take(420).collect();
                    return Ok(Some((msg_id, snippet)));
                }
            }
        }
        Ok(None)
    }

    /// Reads recent messages of the Brain session, newest first.
    pub async fn brain_history(&self, sid: &str) -> Result<Vec<Value>, OpenCodeError> {
        let url = format!(
            "{}/api/session/{sid}/message?order=desc&limit=100",
            self.base_url
        );
        let resp = self.auth(self.http.get(&url)).send().await?;
        let wrapped: DataEnvelope<Vec<Value>> = Self::check_json(resp).await?;
        Ok(wrapped.data)
    }

    /// Stages a revert to `message_id` without reverting files.
    pub async fn stage_revert(&self, sid: &str, message_id: &str) -> Result<(), OpenCodeError> {
        let url = format!("{}/api/session/{sid}/revert/stage", self.base_url);
        let resp = self
            .auth(
                self.http
                    .post(&url)
                    .json(&serde_json::json!({"messageID": message_id, "files": false})),
            )
            .send()
            .await?;
        let wrapped: DataEnvelope<Value> = Self::check_json(resp).await?;
        let staged = wrapped.data.get("messageID").and_then(Value::as_str);
        if staged != Some(message_id) || message_id.is_empty() {
            return Err(OpenCodeError::Protocol(
                "Revert stage response did not confirm the requested messageID".into(),
            ));
        }
        Ok(())
    }

    /// Clears the active revert for a session.
    pub async fn undo_revert(&self, sid: &str) -> Result<(), OpenCodeError> {
        let url = format!("{}/api/session/{sid}/revert", self.base_url);
        let resp = self.auth(self.http.delete(&url)).send().await?;
        Self::check_empty(resp).await
    }

    /// Reads the session record's `data` payload.
    pub async fn brain_state(&self, sid: &str) -> Result<Value, OpenCodeError> {
        let url = format!("{}/api/session/{sid}", self.base_url);
        let resp = self.auth(self.http.get(&url)).send().await?;
        let wrapped: DataEnvelope<Value> = Self::check_json(resp).await?;
        Ok(wrapped.data)
    }

    /// Reads a concise plain-text excerpt of the latest assistant reply from a session
    /// (used only as a fallback when a worker finishes without calling `report_to_kova`).
    pub async fn latest_assistant_text(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, OpenCodeError> {
        Ok(self
            .latest_assistant_message(session_id)
            .await?
            .map(|(_, text)| text))
    }
}

pub(crate) fn parse_permission_value(connection_id: &str, v: &Value) -> Option<PendingApproval> {
    let id = v.get("id").or_else(|| v.get("requestID"))?.as_str()?.to_string();
    let session_id = v.get("sessionID")?.as_str()?.to_string();
    let permission = v
        .get("permission")
        .or_else(|| v.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("permission");
    let command = v
        .pointer("/metadata/command")
        .and_then(Value::as_str)
        .or_else(|| v.get("pattern").and_then(Value::as_str))
        .or_else(|| {
            v.get("patterns")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let detail = if command.is_empty() {
        permission.to_string()
    } else {
        format!("{permission}: {command}")
    };
    let destructive = destructive_reason(&detail).map(ToString::to_string);
    Some(PendingApproval {
        id,
        connection_id: connection_id.to_string(),
        session_id,
        kind: ApprovalKind::Permission,
        title: format!("Permission: {permission}"),
        detail,
        destructive_reason: destructive,
        field_keys: Vec::new(),
    })
}

pub(crate) fn parse_form_value(connection_id: &str, v: &Value) -> Option<PendingApproval> {
    let form = v.get("form").unwrap_or(v);
    let id = form.get("id")?.as_str()?.to_string();
    let session_id = form
        .get("sessionID")
        .or_else(|| v.get("sessionID"))?
        .as_str()?
        .to_string();
    let title = form
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Question")
        .to_string();
    let mut field_keys = Vec::new();
    let mut prompts = Vec::new();
    if let Some(fields) = form.get("fields").and_then(Value::as_array) {
        for f in fields {
            if let Some(k) = f.get("key").or_else(|| f.get("name")).and_then(Value::as_str) {
                field_keys.push(k.to_string());
            }
            if let Some(label) = f
                .get("label")
                .or_else(|| f.get("prompt"))
                .and_then(Value::as_str)
            {
                prompts.push(label.to_string());
            }
        }
    }
    let detail = if prompts.is_empty() {
        title.clone()
    } else {
        prompts.join(" / ")
    };
    Some(PendingApproval {
        id,
        connection_id: connection_id.to_string(),
        session_id,
        kind: ApprovalKind::Form,
        title,
        detail,
        destructive_reason: None,
        field_keys,
    })
}

#[derive(Deserialize)]
struct DataEnvelope<T> {
    data: T,
}

#[derive(Deserialize)]
struct WireProject {
    id: String,
    canonical: Option<String>,
    worktree: Option<String>,
    path: Option<String>,
}

#[derive(Deserialize)]
struct WireSession {
    id: String,
    #[serde(rename = "parentID")]
    parent_id: Option<String>,
    title: Option<String>,
    outcome: Option<String>,
}

#[derive(Deserialize)]
struct WireAgent {
    name: String,
    description: Option<String>,
    hidden: Option<bool>,
}

#[derive(Deserialize)]
struct WireModel {
    id: String,
    #[serde(rename = "providerID")]
    provider_id: Option<String>,
    name: Option<String>,
    enabled: Option<bool>,
    #[serde(default)]
    variants: Vec<WireVariant>,
    #[serde(default)]
    limit: Option<WireModelLimit>,
    #[serde(default)]
    capabilities: Option<WireModelCapabilities>,
}

impl WireModel {
    fn into_inventory(self) -> Option<InventoryModel> {
        let provider_id = self.provider_id?;
        let model_id = self.id;
        let name = self
            .name
            .unwrap_or_else(|| format!("{provider_id}/{model_id}"));
        let variants = self
            .variants
            .into_iter()
            .map(|v| v.id)
            .filter(|v| ModelRef::accepts_variant(&provider_id, &model_id, v))
            .collect();
        let (context_limit, input_limit) = self
            .limit
            .map(|l| (l.context, l.input))
            .unwrap_or((None, None));
        let input_capabilities = self
            .capabilities
            .map(|capabilities| capabilities.input)
            .unwrap_or_default();
        Some(InventoryModel {
            provider_id,
            model_id,
            name,
            variants,
            context_limit,
            input_limit,
            input_capabilities,
        })
    }
}

#[derive(Deserialize)]
struct WireModelCapabilities {
    #[serde(default)]
    input: Vec<String>,
}

#[derive(Deserialize)]
struct WireModelLimit {
    #[serde(default)]
    context: Option<u64>,
    #[serde(default)]
    input: Option<u64>,
}

#[derive(Deserialize)]
struct WireVariant {
    id: String,
}

#[derive(Deserialize)]
struct WireInbox {
    id: String,
}

#[derive(Deserialize)]
struct WireGenerateText {
    text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptFileAttachment {
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Serialize)]
struct CreateSessionBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    location: Option<LocationBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<WireModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

#[derive(Serialize)]
struct LocationBody {
    directory: String,
}

#[derive(Serialize)]
struct WireModelRef {
    id: String,
    #[serde(rename = "providerID")]
    provider_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    variant: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{OpenCodeClient, WireModel};
    use serde_json::json;

    #[test]
    fn v2_model_inventory_preserves_explicit_input_capabilities() {
        let image_model: WireModel = serde_json::from_value(json!({
            "id": "vision",
            "providerID": "provider",
            "name": "Vision",
            "capabilities": { "input": ["text", "image"], "output": ["text"] }
        }))
        .unwrap();
        let image_model = image_model.into_inventory().unwrap();
        assert!(image_model.supports_image_input());

        let missing_capabilities: WireModel = serde_json::from_value(json!({
            "id": "text-only",
            "providerID": "provider"
        }))
        .unwrap();
        assert!(
            !missing_capabilities
                .into_inventory()
                .unwrap()
                .supports_image_input()
        );

        let other_input: WireModel = serde_json::from_value(json!({
            "id": "files",
            "providerID": "provider",
            "capabilities": { "input": ["text", "file"] }
        }))
        .unwrap();
        assert!(
            !other_input
                .into_inventory()
                .unwrap()
                .supports_image_input()
        );
    }

    #[tokio::test]
    async fn brain_turn_control_routes_and_envelopes() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            OpenCodeClient::new(format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let server = tokio::spawn(async move {
            let expected = [
                (
                    "GET /api/session/ses_brain/message?order=desc&limit=100".to_string(),
                    None,
                    r#"{"data":[{"id":"msg_new"},{"id":"msg_old"}]}"#,
                ),
                (
                    "POST /api/session/ses_brain/revert/stage".to_string(),
                    Some(json!({"messageID": "msg_old", "files": false})),
                    r#"{"data":{"messageID":"msg_old"}}"#,
                ),
                (
                    "DELETE /api/session/ses_brain/revert".to_string(),
                    None,
                    r#"{"data":true}"#,
                ),
                (
                    "GET /api/session/ses_brain".to_string(),
                    None,
                    r#"{"data":{"id":"ses_brain","title":"Brain"}}"#,
                ),
            ];
            for (line, body, reply_body) in expected {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut headers).await.unwrap() > 0);
                }
                assert!(headers.starts_with(&format!("{line} HTTP/1.1\r\n")));
                let length = headers
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length: ")?
                            .parse::<usize>()
                            .ok()
                    })
                    .unwrap_or(0);
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).await.unwrap();
                if let Some(expected_body) = body {
                    let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(payload, expected_body);
                }
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply_body}",
                    reply_body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });

        let history = client.brain_history("ses_brain").await.unwrap();
        assert_eq!(history[0]["id"], "msg_new");
        assert_eq!(history[1]["id"], "msg_old");
        client.stage_revert("ses_brain", "msg_old").await.unwrap();
        client.undo_revert("ses_brain").await.unwrap();
        let state = client.brain_state("ses_brain").await.unwrap();
        assert_eq!(state["id"], "ses_brain");
        assert_eq!(state["title"], "Brain");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn stage_revert_requires_staged_message_id() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        for body in [r#"{"data":{}}"#, r#"{"data":{"messageID":""}}"#, r#"{"data":{"messageID":"msg_other"}}"#] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = OpenCodeClient::new(
                format!("http://{}", listener.local_addr().unwrap()),
                None,
            )
            .unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut headers).await.unwrap() > 0);
                }
                let length = headers
                    .lines()
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length: ")?
                            .parse::<usize>()
                            .ok()
                    })
                    .unwrap_or(0);
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).await.unwrap();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            });
            let err = client.stage_revert("ses_brain", "msg_1").await.unwrap_err();
            assert!(matches!(err, crate::OpenCodeError::Protocol(_)));
            server.await.unwrap();
        }
    }

    #[test]
    fn idle_compaction_does_not_reuse_summary_cost_or_old_prompt_size() {
        let messages = [
            json!({"type":"assistant","tokens":{"input":5000,"cache":{"read":21000},"output":82}}),
            json!({"type":"idle"}),
            json!({"type":"compaction","status":"completed","tokens":{"input":61000}}),
            json!({"type":"assistant","tokens":{"input":65064}}),
        ];
        let usage = OpenCodeClient::context_tokens_since_checkpoint;
        assert_eq!(usage(&messages[3..]), Some(65064));
        assert_eq!(usage(&messages[1..]), None);
        assert_eq!(usage(&messages), Some(26082));
    }
}
