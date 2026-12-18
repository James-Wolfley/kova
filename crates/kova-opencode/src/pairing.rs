use std::fmt;

use reqwest::redirect::Policy;
use serde::Deserialize;
use thiserror::Error;
use url::Url;

pub(crate) fn http_builder(base: &url::Url) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder().redirect(Policy::none());
    if matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) {
        builder.no_proxy()
    } else {
        builder
    }
}

#[derive(Debug, Error)]
pub enum OpenCodeError {
    #[error("invalid URL or pairing input: {0}")]
    InvalidInput(String),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("OpenCode server returned status {status}: {detail}")]
    Status { status: u16, detail: String },
    #[error("unexpected response from OpenCode: {0}")]
    Protocol(String),
}

/// Verified OpenCode server connection produced by redeeming an `opencode pair` link/QR.
#[derive(Clone)]
pub struct PairedServer {
    pub base_url: String,
    pub token: Option<String>,
}

impl fmt::Debug for PairedServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairedServer")
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct QrPayload {
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RedeemResponse {
    token: Option<String>,
    data: Option<RedeemData>,
}

#[derive(Debug, Deserialize)]
struct RedeemData {
    token: Option<String>,
}

/// Parses an `opencode pair` link, QR JSON payload, or direct server URL into candidate
/// `(base_url, Option<code>)` pairs.
pub fn parse_pair_candidates(input: &str) -> Result<Vec<(Url, Option<String>)>, OpenCodeError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(OpenCodeError::InvalidInput("empty pairing input".into()));
    }

    // 1. JSON payload from an `opencode pair` QR code.
    if trimmed.starts_with('{') {
        let payload: QrPayload = serde_json::from_str(trimmed)
            .map_err(|e| OpenCodeError::InvalidInput(format!("invalid QR JSON: {e}")))?;
        let mut urls = payload.urls;
        if let Some(u) = payload.url {
            urls.push(u);
        }
        if urls.is_empty() {
            return Err(OpenCodeError::InvalidInput("QR payload has no URLs".into()));
        }
        let mut out = Vec::new();
        for raw in urls {
            let parsed = Url::parse(raw.trim())
                .map_err(|e| OpenCodeError::InvalidInput(format!("bad URL in QR: {e}")))?;
            if let Some((base, code)) = split_connect_url(&parsed) {
                out.push((base, Some(code)));
            } else {
                out.push((canonical_base(&parsed)?, payload.code.clone()));
            }
        }
        return Ok(out);
    }

    // 2. Direct URL (either `.../auth/connect/<code>` or plain base URL).
    let parsed = Url::parse(trimmed)
        .map_err(|e| OpenCodeError::InvalidInput(format!("invalid URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(OpenCodeError::InvalidInput(format!(
            "unsupported URL scheme: {}",
            parsed.scheme()
        )));
    }
    if let Some((base, code)) = split_connect_url(&parsed) {
        Ok(vec![(base, Some(code))])
    } else {
        Ok(vec![(canonical_base(&parsed)?, None)])
    }
}

fn split_connect_url(url: &Url) -> Option<(Url, String)> {
    let path = url.path();
    let idx = path.find("/auth/connect/")?;
    let prefix = &path[..idx];
    let code = path[idx + "/auth/connect/".len()..].trim_matches('/');
    if code.is_empty() {
        return None;
    }
    let mut base = url.clone();
    base.set_query(None);
    base.set_fragment(None);
    base.set_path(if prefix.is_empty() { "/" } else { prefix });
    Some((base, code.to_string()))
}

fn canonical_base(url: &Url) -> Result<Url, OpenCodeError> {
    let mut base = url.clone();
    base.set_query(None);
    base.set_fragment(None);
    if !base.username().is_empty() || base.password().is_some() {
        return Err(OpenCodeError::InvalidInput(
            "URL must not contain embedded credentials".into(),
        ));
    }
    Ok(base)
}

/// Redeems an `opencode pair` link (or verifies a direct unauthenticated server URL) and checks
/// the V2 version, projects and session list before returning.
pub async fn redeem_and_verify(pair_input: &str) -> Result<PairedServer, OpenCodeError> {
    let candidates = parse_pair_candidates(pair_input)?;
    let mut last_err: Option<OpenCodeError> = None;

    for (base, code) in candidates {
        let base_str = base.as_str().trim_end_matches('/').to_string();
        let token = if let Some(code) = code {
            let http = http_builder(&base)
                .timeout(std::time::Duration::from_secs(10))
                .build()?;
            let redeem_url = format!("{base_str}/auth/connect/{code}");
            match http
                .get(&redeem_url)
                .header(reqwest::header::ACCEPT, "application/json")
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    let parsed: RedeemResponse = resp.json().await.map_err(|e| {
                        OpenCodeError::Protocol(format!("invalid redeem JSON: {e}"))
                    })?;
                    let tok = parsed
                        .token
                        .or_else(|| parsed.data.and_then(|d| d.token))
                        .filter(|t| !t.trim().is_empty())
                        .ok_or_else(|| {
                            OpenCodeError::Protocol("redeem response contained no token".into())
                        })?;
                    Some(tok)
                }
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let detail = resp.text().await.unwrap_or_default();
                    last_err = Some(OpenCodeError::Status { status, detail });
                    continue;
                }
                Err(e) => {
                    last_err = Some(OpenCodeError::Http(e));
                    continue;
                }
            }
        } else {
            None
        };

        let client = crate::OpenCodeClient::new(&base_str, token.clone())?;
        match tokio::time::timeout(std::time::Duration::from_secs(10), async {
            client.check_compatibility().await?;
            client.list_projects().await.map_err(|_| {
                OpenCodeError::Protocol("Expected OpenCode V2 projects from /api/project".into())
            })?;
            client.list_sessions(None).await.map_err(|_| {
                OpenCodeError::Protocol("Expected OpenCode V2 history from /api/session".into())
            })?;
            Ok(())
        })
        .await
        {
            Ok(Ok(())) => {
                return Ok(PairedServer {
                    base_url: base_str,
                    token,
                });
            }
            Ok(Err(err)) => last_err = Some(err),
            Err(_) => {
                last_err = Some(OpenCodeError::Protocol(
                    "OpenCode compatibility check timed out".into(),
                ))
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        OpenCodeError::InvalidInput("could not reach any candidate server URL".into())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connect_link() {
        let c = parse_pair_candidates("http://127.0.0.1:4096/auth/connect/abc123").unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0.as_str(), "http://127.0.0.1:4096/");
        assert_eq!(c[0].1.as_deref(), Some("abc123"));
    }

    #[test]
    fn parses_qr_json() {
        let raw = r#"{"urls":["http://127.0.0.1:4096","http://server.example:4096"],"code":"xyz"}"#;
        let c = parse_pair_candidates(raw).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].1.as_deref(), Some("xyz"));
    }
}
