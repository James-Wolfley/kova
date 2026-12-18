use std::path::Path;

use anyhow::{Context, Result};
use kova_core::{ControlRequest, ControlResponse, KovaPaths, RuntimeSnapshot};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(windows)]
#[path = "windows/ipc.rs"]
mod pipe;
#[cfg(windows)]
pub use pipe::{connect, serve_ipc};

#[cfg(unix)]
pub async fn connect(path: &Path) -> std::io::Result<UnixStream> {
    UnixStream::connect(path).await
}
use tokio::sync::watch;
use tracing::{debug, warn};

/// Handler trait for incoming daemon control requests.
#[async_trait::async_trait]
pub trait ControlHandler: Send + Sync + 'static {
    async fn handle(&self, req: ControlRequest) -> ControlResponse;
    fn subscribe(&self) -> watch::Receiver<RuntimeSnapshot>;
}

#[cfg(unix)]
pub async fn serve_ipc(
    paths: &KovaPaths,
    handler: std::sync::Arc<dyn ControlHandler>,
) -> Result<()> {
    let sock_path = paths.control_socket();
    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    if sock_path.exists() {
        let _ = std::fs::remove_file(&sock_path);
    }

    let listener = UnixListener::bind(&sock_path)
        .with_context(|| format!("failed to bind IPC socket {}", sock_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
    }

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let h = handler.clone();
                    tokio::spawn(async move {
                        if let Err(err) = handle_connection(stream, h).await {
                            debug!(error = %err, "IPC client disconnected");
                        }
                    });
                }
                Err(err) => {
                    warn!(error = %err, "IPC accept error");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    });

    Ok(())
}

async fn handle_connection(
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    handler: std::sync::Arc<dyn ControlHandler>,
) -> Result<()> {
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    while reader.read_line(&mut line).await? > 0 {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            line.clear();
            continue;
        }
        let req: ControlRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err = ControlResponse::Error {
                    message: format!("invalid request JSON: {e}"),
                };
                write_json_line(&mut write_half, &err).await?;
                line.clear();
                continue;
            }
        };
        line.clear();

        if matches!(req, ControlRequest::Subscribe) {
            let mut rx = handler.subscribe();
            let initial = ControlResponse::Snapshot {
                snapshot: Box::new(rx.borrow().clone()),
            };
            write_json_line(&mut write_half, &initial).await?;
            while rx.changed().await.is_ok() {
                let snap = rx.borrow().clone();
                let msg = ControlResponse::Snapshot {
                    snapshot: Box::new(snap),
                };
                if write_json_line(&mut write_half, &msg).await.is_err() {
                    break;
                }
            }
            return Ok(());
        }

        let resp = handler.handle(req).await;
        write_json_line(&mut write_half, &resp).await?;
    }
    Ok(())
}

async fn write_json_line(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    resp: &ControlResponse,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(resp)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

/// Sends a single control request to the running Kova daemon.
pub async fn send_request(paths: &KovaPaths, req: &ControlRequest) -> Result<ControlResponse> {
    let sock = paths.control_socket();
    let mut stream = connect(&sock)
        .await
        .with_context(|| format!("could not connect to Kova daemon at {}", sock.display()))?;
    let mut bytes = serde_json::to_vec(req)?;
    bytes.push(b'\n');
    stream.write_all(&bytes).await?;
    stream.flush().await?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        anyhow::bail!("daemon closed connection without replying");
    }
    let resp: ControlResponse = serde_json::from_str(line.trim())?;
    Ok(resp)
}

pub async fn is_daemon_running(paths: &KovaPaths) -> bool {
    let sock = paths.control_socket();
    if !Path::new(&sock).exists() {
        return false;
    }
    matches!(
        send_request(paths, &ControlRequest::GetSnapshot).await,
        Ok(ControlResponse::Ok { .. })
    )
}
