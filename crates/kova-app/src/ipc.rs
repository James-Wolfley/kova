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
    fn subscribe(&self) -> (watch::Receiver<RuntimeSnapshot>, watch::Receiver<bool>);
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
            let (mut rx, mut quit) = handler.subscribe();
            loop {
                if *quit.borrow_and_update() {
                    return write_json_line(&mut write_half, &ControlResponse::UserQuit).await;
                }
                let snapshot = Box::new(rx.borrow_and_update().clone());
                write_json_line(&mut write_half, &ControlResponse::Snapshot { snapshot }).await?;
                let next = tokio::select! {
                    result = quit.changed() => result,
                    result = rx.changed() => result,
                };
                if next.is_err() {
                    return Ok(());
                }
            }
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
    begin_request(paths, req).await?.await
}

/// Write in command order, but let callers await a long-running reply separately.
pub async fn begin_request(
    paths: &KovaPaths,
    req: &ControlRequest,
) -> Result<impl std::future::Future<Output = Result<ControlResponse>> + Send + 'static + use<>> {
    let sock = paths.control_socket();
    let mut stream = connect(&sock)
        .await
        .with_context(|| format!("could not connect to Kova daemon at {}", sock.display()))?;
    let mut bytes = serde_json::to_vec(req)?;
    bytes.push(b'\n');
    stream.write_all(&bytes).await?;
    stream.flush().await?;

    Ok(async move {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            anyhow::bail!("daemon closed connection without replying");
        }
        Ok(serde_json::from_str(line.trim())?)
    })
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

#[cfg(test)]
mod subscription_tests {
    use super::*;
    use std::sync::Arc;

    struct Handler {
        snapshots: watch::Receiver<RuntimeSnapshot>,
        quit: watch::Sender<bool>,
    }

    #[async_trait::async_trait]
    impl ControlHandler for Handler {
        async fn handle(&self, _: ControlRequest) -> ControlResponse {
            unreachable!()
        }

        fn subscribe(&self) -> (watch::Receiver<RuntimeSnapshot>, watch::Receiver<bool>) {
            (self.snapshots.clone(), self.quit.subscribe())
        }
    }

    async fn subscribe(handler: &Arc<Handler>) -> tokio::io::Lines<BufReader<tokio::io::DuplexStream>> {
        let (mut client, server) = tokio::io::duplex(1024);
        tokio::spawn(handle_connection(server, handler.clone()));
        client.write_all(b"{\"op\":\"subscribe\"}\n").await.unwrap();
        BufReader::new(client).lines()
    }

    #[tokio::test]
    async fn explicit_quit_reaches_both_windows_but_disconnect_does_not() {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            for explicit in [false, true] {
                let (tx, snapshots) = watch::channel(RuntimeSnapshot::default());
                let handler = Arc::new(Handler { snapshots, quit: watch::channel(false).0 });
                let mut windows = [subscribe(&handler).await, subscribe(&handler).await];
                for window in &mut windows {
                    let line = window.next_line().await.unwrap().unwrap();
                    assert!(matches!(serde_json::from_str(&line), Ok(ControlResponse::Snapshot { .. })));
                }
                if explicit {
                    handler.quit.send_replace(true);
                    handler.quit.closed().await;
                    for window in &mut windows {
                        let line = window.next_line().await.unwrap().unwrap();
                        assert!(matches!(serde_json::from_str(&line), Ok(ControlResponse::UserQuit)));
                    }
                    let line = subscribe(&handler).await.next_line().await.unwrap().unwrap();
                    assert!(matches!(serde_json::from_str(&line), Ok(ControlResponse::UserQuit)));
                }
                drop(tx);
                for window in &mut windows {
                    assert!(window.next_line().await.unwrap().is_none());
                }
            }
        }).await.unwrap();
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn stop_can_finish_before_a_preview_replies() {
    let dir = tempfile::tempdir().unwrap();
    let paths = KovaPaths {
        runtime_dir: dir.path().into(),
        config_dir: dir.path().into(),
        data_dir: dir.path().into(),
        state_dir: dir.path().into(),
    };
    let listener = UnixListener::bind(paths.control_socket()).unwrap();
    let server = async {
        let mut preview = BufReader::new(listener.accept().await.unwrap().0);
        let mut line = String::new();
        preview.read_line(&mut line).await.unwrap();
        assert!(matches!(serde_json::from_str(&line), Ok(ControlRequest::SpeakTest { .. })));
        let mut stop = BufReader::new(listener.accept().await.unwrap().0);
        line.clear();
        stop.read_line(&mut line).await.unwrap();
        assert!(matches!(serde_json::from_str(&line), Ok(ControlRequest::StopSpeaking)));
        let ok = ControlResponse::Ok { message: None, snapshot: None };
        write_json_line(stop.get_mut(), &ok).await.unwrap();
        write_json_line(preview.get_mut(), &ok).await.unwrap();
    };
    let client = async {
        let preview = begin_request(&paths, &ControlRequest::SpeakTest { text: "test".into() }).await.unwrap();
        send_request(&paths, &ControlRequest::StopSpeaking).await.unwrap();
        preview.await.unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(server, client);
    }).await.unwrap();
}
