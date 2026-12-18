use std::{collections::HashMap, time::Duration};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::{DataEnvelope, OpenCodeClient};

#[derive(Clone, Debug, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub directory: String,
    pub project_id: String,
    pub busy: bool,
    pub updated: i64,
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

    fn summary(self, active: &Active) -> SessionSummary {
        // A previous turn's outcome and idle timestamp can survive a new execution.
        let busy = active.contains_key(&self.id) || self.time.busy > self.time.idle;
        SessionSummary {
            title: self.title.unwrap_or_else(|| self.id.clone()),
            id: self.id,
            directory: self.location.directory,
            project_id: self.project_id,
            busy,
            updated: self.time.updated,
        }
    }
}

impl OpenCodeClient {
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

    /// Compare this marker before and after an out-of-band generation.
    pub async fn idle_marker(&self, id: &str) -> Result<String> {
        let info = self.inspect_session(id, false).await?;
        ensure!(
            !info.session.busy && info.pending_forms == 0 && info.pending_permissions == 0,
            "Brain has active work"
        );
        let inbox: Vec<Value> = self.session_data(&format!("{id}/inbox")).await?;
        ensure!(inbox.is_empty(), "Brain has queued input");
        let messages: Vec<Value> = self
            .session_data(&format!("{id}/message?order=desc&limit=1"))
            .await?;
        let last = messages
            .first()
            .and_then(|m| m["id"].as_str())
            .ok_or_else(|| anyhow::anyhow!("Missing latest message"))?;
        Ok(last.to_owned())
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
