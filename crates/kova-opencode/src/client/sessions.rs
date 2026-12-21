use std::{collections::HashMap, time::Duration};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::{DataEnvelope, OpenCodeClient};
use crate::ExecutionPhase;

#[derive(Debug, Default)]
struct TurnScan {
    peers: std::collections::HashSet<String>,
    phase: Option<ExecutionPhase>,
    excerpt: Option<String>,
    newer_user: bool,
}

impl TurnScan {
    fn outcome(&self, brain: bool) -> ExecutionPhase {
        self.phase.unwrap_or(if self.newer_user && !brain {
            ExecutionPhase::Interrupted
        } else {
            // A later Desktop message cannot prove that the Brain is idle.
            ExecutionPhase::Started
        })
    }

    // Pages are newest first. An idle marker belongs to the user immediately
    // before it. Never borrow text or an outcome from a later Desktop prompt.
    fn visit(&mut self, message: &Value, inbox: &str) -> bool {
        match message["type"].as_str() {
            Some("idle") => {
                self.excerpt = None;
                self.phase = match message["outcome"].as_str() {
                    Some("succeeded") => Some(ExecutionPhase::Succeeded),
                    Some("failed") => Some(ExecutionPhase::Failed),
                    Some("interrupted") => Some(ExecutionPhase::Interrupted),
                    _ => None,
                };
            }
            Some("assistant") if self.excerpt.is_none() => {
                self.excerpt = visible_text(message).map(|part| part.text);
            }
            Some("user") if message["id"] == inbox => return true,
            Some("user")
                if message["id"]
                    .as_str()
                    .is_some_and(|id| self.peers.contains(id)) =>
            {
                // Steered dispatches can share one idle marker. Never borrow
                // another dispatch's response text.
                self.excerpt = None;
            }
            Some("user") => {
                self.newer_user = true;
                self.phase = None;
                self.excerpt = None;
            }
            _ => {}
        }
        false
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub directory: String,
    pub project_id: String,
    pub busy: bool,
    pub updated: i64,
    pub model: Option<kova_core::ModelRef>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionPage {
    pub items: Vec<SessionSummary>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionInspection {
    pub session: SessionSummary,
    pub pending_permissions: usize,
    pub pending_forms: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<Vec<SessionExcerpt>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionExcerpt {
    pub role: String,
    pub text: String,
}

#[derive(Deserialize)]
struct Page {
    data: Vec<Session>,
    cursor: Cursor,
}

#[derive(Deserialize)]
struct Cursor {
    next: Option<String>,
}

#[derive(Deserialize)]
struct Session {
    id: String,
    title: Option<String>,
    #[serde(rename = "parentID")]
    parent_id: Option<String>,
    #[serde(rename = "projectID")]
    project_id: String,
    location: Location,
    time: Times,
    model: Option<SessionModel>,
}

#[derive(Deserialize)]
struct SessionModel {
    id: String,
    #[serde(rename = "providerID")]
    provider_id: String,
    variant: Option<String>,
}

#[derive(Deserialize)]
struct Location {
    directory: String,
}

#[derive(Deserialize)]
struct Times {
    updated: i64,
    archived: Option<i64>,
    busy: Option<i64>,
    idle: Option<i64>,
}

fn valid_id(id: &str) -> bool {
    id.starts_with("ses_")
        && id.len() > 4
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Activity {
    Running,
}

type Active = HashMap<String, Activity>;

const READ_TIMEOUT: Duration = Duration::from_secs(10);

impl Session {
    fn validate(&self) -> Result<()> {
        ensure!(valid_id(&self.id), "Invalid OpenCode session ID");
        ensure!(self.parent_id.is_none(), "Cannot target a child session");
        ensure!(self.time.archived.is_none(), "Session is archived");
        // A paired Linux server reports POSIX paths even when Kova runs on Windows.
        let directory = &self.location.directory;
        ensure!(
            !self.project_id.trim().is_empty()
                && (directory.starts_with('/') || std::path::Path::new(directory).is_absolute()),
            "Session has no valid project or directory"
        );
        Ok(())
    }

    fn selected_model(&self) -> Option<kova_core::ModelRef> {
        self.model.as_ref().map(|model| kova_core::ModelRef {
            provider_id: model.provider_id.clone(),
            model_id: model.id.clone(),
            variant: model.variant.clone(),
        })
    }

    fn summary(self, active: &Active) -> SessionSummary {
        // A previous turn's outcome and idle timestamp can survive a new execution.
        let busy = active.contains_key(&self.id) || self.time.busy > self.time.idle;
        let model = self.selected_model();
        SessionSummary {
            title: self.title.unwrap_or_else(|| self.id.clone()),
            id: self.id,
            directory: self.location.directory,
            project_id: self.project_id,
            busy,
            updated: self.time.updated,
            model,
        }
    }
}

impl OpenCodeClient {
    pub async fn has_worker_notice(&self, id: &str, inbox: &str) -> Result<bool> {
        ensure!(valid_id(id), "Invalid Brain session");
        let marker = format!(" | dispatch={inbox}]");
        let messages: Vec<Value> = self
            .session_data(&format!("{id}/message?type=user&order=desc&limit=16"))
            .await?;
        Ok(messages.iter().any(|msg| {
            msg["text"].as_str().is_some_and(|s| {
                s.lines()
                    .any(|line| line.starts_with("[Worker finished:") && line.ends_with(&marker))
            })
        }))
    }

    pub async fn worker_idle(&self, id: &str) -> Result<bool> {
        ensure!(valid_id(id), "Invalid worker session");
        let active: Active = self.session_data("active").await?;
        Ok(!active.contains_key(id))
    }

    pub async fn worker_turn(
        &self,
        id: &str,
        inbox: &str,
    ) -> Result<Option<(ExecutionPhase, Option<String>)>> {
        self.dispatch_turn(id, inbox, Default::default()).await
    }

    pub async fn dispatch_turn(
        &self,
        id: &str,
        inbox: &str,
        peers: std::collections::HashSet<String>,
    ) -> Result<Option<(ExecutionPhase, Option<String>)>> {
        self.scan_turn(id, inbox, peers, false).await
    }

    /// A missing marker is inconclusive. The daemon checks for stable idle separately.
    pub async fn brain_turn(
        &self,
        id: &str,
        inbox: &str,
    ) -> Result<Option<ExecutionPhase>> {
        Ok(self.scan_turn(id, inbox, Default::default(), true).await?.map(|(phase, _)| phase))
    }

    async fn scan_turn(
        &self,
        id: &str,
        inbox: &str,
        peers: std::collections::HashSet<String>,
        brain: bool,
    ) -> Result<Option<(ExecutionPhase, Option<String>)>> {
        ensure!(valid_id(id), "Invalid worker session");
        // A queued update has no history yet. Avoid walking the entire chat
        // every recovery tick while another request is running.
        let waiting: Vec<Value> = self.session_data(&format!("{id}/inbox")).await?;
        if waiting.iter().any(|item| item["id"] == inbox) {
            return Ok(None);
        }
        let mut scan = TurnScan {
            peers,
            ..Default::default()
        };
        let mut cursor = None::<String>;
        loop {
            let mut url = Url::parse(&format!("{}/api/session/{id}/message", self.base_url))?;
            url.query_pairs_mut().append_pair("limit", "32");
            if let Some(token) = &cursor {
                url.query_pairs_mut().append_pair("cursor", token);
            } else {
                url.query_pairs_mut().append_pair("order", "desc");
            }
            let response = self
                .auth(self.http.get(url))
                .timeout(READ_TIMEOUT)
                .send()
                .await?;
            let page: Value = Self::check_json(response).await?;
            let messages = page["data"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("Invalid worker history"))?;
            for msg in messages {
                if scan.visit(msg, inbox) {
                    return Ok(Some((scan.outcome(brain), scan.excerpt)));
                }
            }
            let Some(next) = page["cursor"]["next"].as_str() else {
                return Ok(None);
            };
            ensure!(
                cursor.as_deref() != Some(next),
                "Worker history cursor stalled"
            );
            cursor = Some(next.to_owned());
        }
    }

    pub async fn child_finished(&self, id: &str) -> Result<bool> {
        ensure!(valid_id(id), "Invalid child session");
        let messages: Vec<Value> = self
            .session_data(&format!("{id}/message?order=desc&limit=1"))
            .await?;
        Ok(messages.first().is_some_and(|m| m["type"] == "idle"))
    }

    async fn session_data<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let req = self
            .http
            .get(format!("{}/api/session/{path}", self.base_url))
            .timeout(READ_TIMEOUT);
        let resp = self.auth(req).send().await?;
        Ok(Self::check_json::<DataEnvelope<T>>(resp).await?.data)
    }

    /// V2 matches titles case-insensitively, with `%` and `_` as wildcards.
    /// A continuation cursor already contains the original filters and order.
    pub async fn search_sessions(
        &self,
        search: Option<&str>,
        directory: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<SessionPage> {
        let mut url = Url::parse(&format!("{}/api/session", self.base_url))?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("limit", "50");
            if let Some(cursor) = cursor {
                ensure!(!cursor.is_empty(), "Empty session cursor");
                q.append_pair("cursor", cursor);
            } else {
                q.append_pair("order", "desc")
                    .append_pair("archived", "false")
                    .append_pair("parentID", "null");
                if let Some(search) = search {
                    q.append_pair("search", search);
                }
                if let Some(directory) = directory {
                    q.append_pair("directory", directory);
                }
            }
        }
        let resp = self
            .auth(self.http.get(url))
            .timeout(READ_TIMEOUT)
            .send()
            .await?;
        let page: Page = Self::check_json(resp).await?;
        let active: Active = self.session_data("active").await?;
        let items = page
            .data
            .into_iter()
            .filter(|s| s.validate().is_ok())
            .filter(|s| directory.is_none_or(|d| d == s.location.directory))
            .map(|s| s.summary(&active))
            .collect();
        Ok(SessionPage {
            items,
            next: page.cursor.next,
        })
    }

    pub async fn inspect_session(&self, id: &str, excerpt: bool) -> Result<SessionInspection> {
        ensure!(valid_id(id), "Invalid OpenCode session ID");
        let session: Session = self.session_data(id).await?;
        ensure!(session.id == id, "OpenCode returned another session");
        session.validate()?;
        let (pending_permissions, pending_forms) = tokio::try_join!(
            self.pending_count(id, "permission"),
            self.pending_count(id, "form")
        )?;
        let excerpt = if excerpt {
            let messages: Vec<Value> = self
                .session_data(&format!("{id}/message?order=desc&limit=12"))
                .await?;
            let mut visible: Vec<_> = messages.iter().filter_map(visible_text).take(4).collect();
            visible.reverse();
            Some(visible)
        } else {
            None
        };
        let active: Active = self.session_data("active").await?;
        Ok(SessionInspection {
            session: session.summary(&active),
            pending_permissions,
            pending_forms,
            excerpt,
        })
    }

    /// Reads the model currently selected on the session, not Kova's saved picker preference.
    pub async fn session_model(&self, id: &str) -> Result<Option<kova_core::ModelRef>> {
        ensure!(valid_id(id), "Invalid OpenCode session ID");
        let session: Session = self.session_data(id).await?;
        ensure!(session.id == id, "OpenCode returned another session");
        session.validate()?;
        Ok(session.selected_model())
    }

    /// Compare this marker before and after an out-of-band generation.
    pub async fn idle_marker(&self, id: &str) -> Result<String> {
        self.brain_idle_head(id).await?
            .flatten()
            .ok_or_else(|| anyhow::anyhow!("Brain has active work, queued input or no latest message"))
    }

    /// Outer None means busy. An idle session can have no messages if its
    /// first prompt was cancelled before it left the queue.
    pub async fn brain_idle_head(&self, id: &str) -> Result<Option<Option<String>>> {
        let info = self.inspect_session(id, false).await?;
        if info.session.busy || info.pending_forms != 0 || info.pending_permissions != 0 {
            return Ok(None);
        }
        let inbox: Vec<Value> = self.session_data(&format!("{id}/inbox")).await?;
        if !inbox.is_empty() {
            return Ok(None);
        }
        let messages: Vec<Value> = self
            .session_data(&format!("{id}/message?order=desc&limit=1"))
            .await?;
        let last = messages.first().map(|m| {
            m["id"].as_str().map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("Missing latest message ID"))
        }).transpose()?;
        Ok(Some(last))
    }

    pub async fn generate_in_session(&self, id: &str, prompt: &str) -> Result<String> {
        ensure!(valid_id(id), "Invalid Brain session ID");
        let url = format!("{}/api/session/{id}/generate", self.base_url);
        let resp = self
            .auth(self.http.post(url))
            .json(&serde_json::json!({"prompt":prompt}))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Output {
            text: String,
        }
        let output: DataEnvelope<Output> = Self::check_json(resp).await?;
        Ok(output.data.text)
    }

    async fn pending_count(&self, id: &str, kind: &str) -> Result<usize> {
        let pending: Vec<Value> = self.session_data(&format!("{id}/{kind}")).await?;
        ensure!(
            pending.iter().all(|item| item["sessionID"] == id),
            "OpenCode returned a pending request for another session"
        );
        Ok(pending.len())
    }
}

fn visible_text(message: &Value) -> Option<SessionExcerpt> {
    let role = message["type"].as_str()?;
    let text: String = match role {
        "user" => message["text"].as_str()?.trim().chars().take(420).collect(),
        "assistant" => message["content"]
            .as_array()?
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .flat_map(|text| text.chars().chain(['\n']))
            .take(420)
            .collect(),
        _ => return None,
    };
    (!text.trim().is_empty()).then(|| SessionExcerpt {
        role: role.to_owned(),
        text: text.trim().to_owned(),
    })
}

#[test]
fn steering_shares_outcome_but_desktop_input_breaks_ownership() {
    use serde_json::json;
    for (id, expected) in [
        ("steer", Some(ExecutionPhase::Succeeded)),
        ("desktop", None),
    ] {
        let mut scan = TurnScan::default();
        scan.peers.insert("steer".into());
        for msg in [
            json!({"type":"idle","outcome":"succeeded"}),
            json!({"type":"assistant","content":[{"type":"text","text":"later response"}]}),
            json!({"type":"user","id":id}),
            json!({"type":"synthetic","id":"build"}),
        ] {
            assert!(!scan.visit(&msg, "original"));
        }
        assert!(scan.visit(&json!({"type":"user","id":"original"}), "original"));
        assert_eq!(scan.phase, expected);
        assert_eq!(scan.newer_user, id == "desktop");
        if id == "desktop" {
            assert_eq!(scan.outcome(true), ExecutionPhase::Started);
            assert_eq!(scan.outcome(false), ExecutionPhase::Interrupted);
        }
        assert_eq!(scan.excerpt, None);
    }
}

#[test]
fn recovery_scopes_results_to_dispatched_message() {
    use serde_json::json;
    let mut scan = TurnScan::default();
    for msg in [
        json!({"type":"idle","outcome":"succeeded"}),
        json!({"type":"assistant","content":[{"type":"text","text":"private desktop reply"}]}),
        json!({"type":"user","id":"desktop"}),
        json!({"type":"idle","outcome":"failed"}),
        json!({"type":"assistant","content":[{"type":"reasoning","text":"hidden"},{"type":"text","text":"worker reply"}]}),
    ] {
        assert!(!scan.visit(&msg, "dispatch"));
    }
    assert!(scan.visit(&json!({"type":"user","id":"dispatch"}), "dispatch"));
    assert_eq!(scan.phase, Some(ExecutionPhase::Failed));
    assert_eq!(scan.excerpt.as_deref(), Some("worker reply"));
}

#[test]
fn session_summary_exposes_optional_v2_model() {
    use serde_json::json;

    let base = json!({
        "id": "ses_a",
        "title": "Project",
        "projectID": "proj",
        "location": {"directory": "/project"},
        "time": {"updated": 42}
    });

    let mut with_model = base.clone();
    with_model["model"] = json!({
        "id": "deepseek-v4.1-flash",
        "providerID": "opencode-go",
        "variant": "high"
    });
    let session: Session = serde_json::from_value(with_model).unwrap();
    assert_eq!(
        session.selected_model(),
        Some(kova_core::ModelRef {
            provider_id: "opencode-go".into(),
            model_id: "deepseek-v4.1-flash".into(),
            variant: Some("high".into()),
        })
    );
    let summary = session.summary(&Active::new());
    assert_eq!(
        summary.model,
        Some(kova_core::ModelRef {
            provider_id: "opencode-go".into(),
            model_id: "deepseek-v4.1-flash".into(),
            variant: Some("high".into()),
        })
    );
    let serialized = serde_json::to_value(&summary).unwrap();
    assert_eq!(
        serialized["model"],
        json!({
            "provider_id": "opencode-go",
            "model_id": "deepseek-v4.1-flash",
            "variant": "high"
        })
    );

    let session: Session = serde_json::from_value(base).unwrap();
    let summary = session.summary(&Active::new());
    assert_eq!(summary.model, None);
    assert!(serde_json::to_value(&summary).unwrap()["model"].is_null());
}
