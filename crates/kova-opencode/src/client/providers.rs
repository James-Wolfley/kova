use super::{DataEnvelope, OpenCodeClient, Url};
use kova_core::providers::*;
use reqwest::{Method as Verb, Response};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::time::Duration;

const INVALID: &str = "Unexpected provider response. Check the OpenCode version.";
const UNAVAILABLE: &str = "Provider request failed. Refresh accounts before retrying.";

// The built-in catalog can arrive before project integrations, even when
// OpenCode already lists their saved credentials.
fn catalog_ready(catalog: &Catalog) -> bool {
    !catalog.integrations.is_empty()
        && catalog
            .accounts
            .iter()
            .flatten()
            .filter(|a| a.active)
            .all(|a| catalog.integrations.iter().any(|i| i.id == a.integration))
}

#[test]
fn discovery_waits_for_active_custom_integration() {
    let mut catalog: Catalog = serde_json::from_value(json!({
        "integrations":[{"id":"builtin","name":"Built-in","methods":[]}],
        "providers":[],
        "accounts":[{"id":"test","integrationID":"custom","label":"Test","active":true}]
    }))
    .unwrap();
    assert!(!catalog_ready(&catalog));
    catalog.integrations[0].id = "custom".into();
    assert!(catalog_ready(&catalog));
    catalog.accounts = None;
    assert!(catalog_ready(&catalog));
    catalog.integrations.clear();
    assert!(!catalog_ready(&catalog));
}

#[derive(Deserialize)]
struct Start {
    #[serde(rename = "attemptID")]
    id: String,
    #[serde(flatten)]
    browser: std::collections::HashMap<String, Value>,
}

#[derive(Deserialize)]
struct Status {
    status: String,
    message: Option<String>,
}

// Command output can contain tokens or diagnostics. Only forward a browser
// destination and a recognisable short device code, never the transcript.
fn device_prompt(message: &str) -> Option<DevicePrompt> {
    let mut words = message
        .split_whitespace()
        .map(|w| w.trim_matches(['(', ')', ',', '.', '<', '>', '`', '"']));
    let url = words
        .clone()
        .find(|w| w.starts_with("https://"))?
        .to_owned();
    let code = words
        .find(|word| {
            let Some((left, right)) = word.split_once('-') else {
                return false;
            };
            [left, right].iter().all(|s| {
                (3..=5).contains(&s.len())
                    && s.bytes()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            })
        })
        .map(str::to_owned);
    Some(DevicePrompt { url, code })
}

async fn data<T: DeserializeOwned>(response: Response) -> Result<T, &'static str> {
    response
        .json::<DataEnvelope<T>>()
        .await
        .map(|r| r.data)
        .map_err(|_| INVALID)
}

impl OpenCodeClient {
    // Never propagate reqwest errors, remote messages, bodies or URLs to logs or the UI.
    async fn provider_send(
        &self,
        directory: &str,
        verb: Verb,
        path: &[&str],
        body: Option<Value>,
    ) -> Result<Response, &'static str> {
        let mut url = Url::parse(&self.base_url).map_err(|_| INVALID)?;
        if path
            .iter()
            .any(|s| matches!(*s, "" | "." | "..") || s.contains(['/', '\\', '\n', '\r', '\t']))
        {
            return Err(INVALID);
        }
        url.path_segments_mut()
            .map_err(|_| INVALID)?
            .pop_if_empty()
            .push("api")
            .extend(path);
        if path[0] != "credential" {
            url.query_pairs_mut()
                .append_pair("location[directory]", directory);
        }
        let mut req = self
            .auth(self.http.request(verb, url))
            .timeout(Duration::from_secs(25));
        if let Some(body) = body {
            req = req.json(&body);
        }
        req.send().await.map_err(|_| UNAVAILABLE)
    }

    async fn provider_http(
        &self,
        directory: &str,
        verb: Verb,
        path: &[&str],
        body: Option<Value>,
    ) -> Result<Response, &'static str> {
        Self::provider_response(self.provider_send(directory, verb, path, body).await?)
    }

    fn provider_response(response: Response) -> Result<Response, &'static str> {
        match response.status().as_u16() {
            200 | 204 => Ok(response),
            401 | 403 => Err("OpenCode denied access. Check the Brain server connection."),
            404 => Err("Provider operation or attempt unavailable. Refresh and try again."),
            400 | 422 => Err("OpenCode rejected the request. Check the sign-in fields."),
            _ => Err(UNAVAILABLE),
        }
    }

    async fn provider_get<T: DeserializeOwned>(
        &self,
        dir: &str,
        path: &[&str],
    ) -> Result<T, &'static str> {
        data(self.provider_http(dir, Verb::GET, path, None).await?).await
    }

    pub async fn provider_action(&self, dir: &str, action: Action) -> Result<Reply, &'static str> {
        match action {
            Action::Discover | Action::ReloadAccounts => {
                // A fresh server accepts requests before its provider catalog loads.
                // Retry only read-only discovery. Never repeat a login or account edit.
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                loop {
                    let (integrations, providers, accounts) = tokio::join!(
                        self.provider_get(dir, &["integration"]),
                        self.provider_get(dir, &["provider"]),
                        self.provider_get(dir, &["credential"]),
                    );
                    let catalog = Catalog {
                        integrations: integrations?,
                        providers: providers.unwrap_or_default(),
                        accounts: accounts.ok(),
                    };
                    if !matches!(action, Action::Discover)
                        || catalog_ready(&catalog)
                        || tokio::time::Instant::now() >= deadline
                    {
                        return Ok(Reply::Catalog(catalog));
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
            Action::Connect {
                integration,
                method,
                answer,
            } => {
                let info: Integration = self
                    .provider_get(dir, &["integration", &integration])
                    .await?;
                let (kind, id) = match &method {
                    Login::Key(_) => ("key", None),
                    Login::External(id) => ("external", Some(id)),
                    Login::OAuth(id) => ("oauth", Some(id)),
                    Login::Command(id) => ("command", Some(id)),
                };
                if info.id != integration
                    || !info
                        .methods
                        .iter()
                        .any(|m| m.kind == kind && m.id.as_ref() == id)
                {
                    return Err("Sign-in method changed. Refresh providers.");
                }
                let mut body = match &method {
                    Login::Key(key) if !key.trim().is_empty() => json!({"key":key}),
                    Login::Key(_) => return Err("Enter an API key."),
                    _ => json!({"methodID":id}),
                };
                if !answer.is_empty() && kind != "command" {
                    body["answer"] = Value::Object(answer);
                }
                let response = self
                    .provider_http(
                        dir,
                        Verb::POST,
                        &["integration", &integration, "connect", kind],
                        Some(body),
                    )
                    .await?;
                if matches!(kind, "key" | "external") {
                    return changed(response);
                }
                let start: Start = data(response).await?;
                let command = kind == "command";
                let browser = if command {
                    None
                } else {
                    Some(
                        serde_json::from_value(Value::Object(start.browser.into_iter().collect()))
                            .map_err(|_| INVALID)?,
                    )
                };
                Ok(Reply::Started {
                    attempt: Attempt {
                        integration,
                        id: start.id,
                        command,
                    },
                    browser,
                })
            }
            Action::Status(ref a)
            | Action::Cancel(ref a)
            | Action::Complete { attempt: ref a, .. } => {
                let kind = if a.command { "command" } else { "oauth" };
                let mut path = vec!["integration", &a.integration, "connect", kind, &a.id];
                let (verb, body) = match &action {
                    Action::Cancel(_) => (Verb::DELETE, None),
                    Action::Status(_) => (Verb::GET, None),
                    Action::Complete { code, .. } if !a.command => {
                        path.push("complete");
                        let body = if code.is_empty() {
                            json!({})
                        } else {
                            json!({"code":code})
                        };
                        (Verb::POST, Some(body))
                    }
                    _ => return Err(INVALID),
                };
                let response = self.provider_send(dir, verb, &path, body).await?;
                // A gone attempt cannot resume. Preserve retryable errors for manual checks.
                if response.status() == reqwest::StatusCode::GONE {
                    return Ok(Reply::Expired);
                }
                let response = Self::provider_response(response)?;
                match action {
                    Action::Cancel(_) => changed(response).map(|_| Reply::Cancelled),
                    Action::Complete { .. } => changed(response).map(|_| Reply::Submitted),
                    Action::Status(_) => {
                        let status: Status = data(response).await?;
                        match status.status.as_str() {
                            "pending" => Ok(Reply::Pending {
                                prompt: status
                                    .message
                                    .as_deref()
                                    .filter(|_| a.command)
                                    .and_then(device_prompt),
                            }),
                            "failed" => Ok(Reply::Failed),
                            "expired" => Ok(Reply::Expired),
                            "complete" => Ok(Reply::Changed),
                            _ => Err(INVALID),
                        }
                    }
                    _ => Err(INVALID),
                }
            }
            Action::Activate(id) => changed(
                self.provider_http(dir, Verb::POST, &["credential", &id, "activate"], None)
                    .await?,
            ),
            Action::Rename { id, label } => changed(
                self.provider_http(
                    dir,
                    Verb::PATCH,
                    &["credential", &id],
                    Some(json!({"label":label})),
                )
                .await?,
            ),
            Action::Remove(id) => changed(
                self.provider_http(dir, Verb::DELETE, &["credential", &id], None)
                    .await?,
            ),
        }
    }
}

fn changed(response: Response) -> Result<Reply, &'static str> {
    (response.status().as_u16() == 204)
        .then_some(Reply::Changed)
        .ok_or(INVALID)
}
