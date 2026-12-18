//! Release policy and read-only V2 probes. Never install or update a paired server.
use crate::{OpenCodeClient, OpenCodeError};
use semver::Version;
use std::time::Duration;

pub const MINIMUM: Version = Version::new(2, 6, 0);
pub const RECOMMENDED: &str = "2.6.0";
pub const TESTED: &[&str] = &[RECOMMENDED];

pub fn check_version(version: &str) -> Result<(), OpenCodeError> {
    if Version::parse(version).is_ok_and(|v| v.major == 2 && v >= MINIMUM) {
        return Ok(());
    }
    Err(OpenCodeError::Protocol(format!(
        "Kova requires OpenCode V2 {MINIMUM} or later. Pair a compatible server or use managed OpenCode {RECOMMENDED}."
    )))
}

impl OpenCodeClient {
    /// Refuse maintenance when OpenCode reports a running session or cannot
    /// confirm that the private server is idle.
    pub async fn sessions_idle(&self) -> Result<bool, OpenCodeError> {
        let request = self
            .http()
            .get(format!("{}/api/session/active", self.base_url()));
        let response = self
            .auth(request)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| OpenCodeError::Http(e.without_url()))?;
        #[derive(serde::Deserialize)]
        struct Active {
            data: std::collections::HashMap<String, serde::de::IgnoredAny>,
        }
        let active: Active = response
            .error_for_status()
            .map_err(|e| OpenCodeError::Http(e.without_url()))?
            .json()
            .await
            .map_err(|_| OpenCodeError::Protocol("Cannot confirm that OpenCode is idle".into()))?;
        Ok(active.data.is_empty())
    }

    pub async fn check_compatibility(&self) -> Result<(), OpenCodeError> {
        let request = self.http().get(format!("{}/api/info", self.base_url()));
        let response = self
            .auth(request)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| OpenCodeError::Http(e.without_url()))?;
        if !response.status().is_success() {
            return Err(OpenCodeError::Status {
                status: response.status().as_u16(),
                detail: "Cannot read OpenCode V2 server information. Check the server version and pairing.".into(),
            });
        }
        #[derive(serde::Deserialize)]
        struct Info {
            version: String,
        }
        let info: Info = response.json().await.map_err(|_| {
            OpenCodeError::Protocol("Expected an OpenCode V2 version from /api/info".into())
        })?;
        check_version(&info.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_version_policy() {
        for version in ["1.99.0", "2.5.99", "2.6.0-beta", "3.0.0", "unknown"] {
            assert!(check_version(version).is_err());
        }
        for version in [RECOMMENDED, "2.10.0", "2.6.0+build"] {
            assert!(check_version(version).is_ok());
        }
    }

    #[tokio::test]
    async fn paired_probes_only_read_and_reject_missing_history() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        for (history, accepted) in [(r#"{"data":[]}"#, true), ("[]", false)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                for (route, body) in [
                    ("info", r#"{"version":"2.6.0"}"#),
                    ("project", "[]"),
                    ("session?limit=50", history),
                ] {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut lines = BufReader::new(&mut socket).lines();
                    assert_eq!(
                        lines.next_line().await.unwrap().unwrap(),
                        format!("GET /api/{route} HTTP/1.1")
                    );
                    while !lines.next_line().await.unwrap().unwrap().is_empty() {}
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
            });
            let result = crate::redeem_and_verify(&url).await;
            assert_eq!(result.is_ok(), accepted, "{result:?}");
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
        }
    }
}
