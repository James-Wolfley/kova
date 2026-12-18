//! Only the live engine lends its helper. A short-lived render must never
//! become responsible for the daemon's GPU allocation.
use super::{ManagedSidecar, VoiceError};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::Path;

// Abstract sockets disappear on exit, even after a crash. No pid files to clean up.
fn reserve(name: &str) -> Result<UnixDatagram, VoiceError> {
    SocketAddr::from_abstract_name(name)
        .and_then(|addr| UnixDatagram::bind_addr(&addr))
        .map_err(|e| VoiceError::Tts(format!("Cannot reserve Fish S2 helper: {e}")))
}

// Stamp the files at launch so replacing weights at the same path invalidates reuse.
fn stamp(path: &Path) -> Result<String, VoiceError> {
    let m = path
        .metadata()
        .map_err(|e| VoiceError::Tts(e.to_string()))?;
    Ok(format!(
        "{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.ctime(),
        m.ctime_nsec()
    ))
}

pub(super) struct Listener {
    pid: u32,
    socket: String,
    _registration: Option<UnixDatagram>,
}

impl Listener {
    // A listening TCP socket cannot be rebound to another address. Check
    // the original fd ownership again before sending text or a voice clip.
    pub(super) fn check(&self) -> Result<(), VoiceError> {
        if fs::read_dir(format!("/proc/{}/fd", self.pid)).is_ok_and(|fds| {
            fds.flatten().any(|fd| {
                fs::read_link(fd.path()).is_ok_and(|link| link == Path::new(&self.socket))
            })
        }) {
            Ok(())
        } else {
            Err(VoiceError::Tts(
                "Fish S2 helper no longer owns its listener".into(),
            ))
        }
    }
}

fn socket(port: u16) -> Result<Option<String>, VoiceError> {
    let addr = format!("0100007F:{port:04X}");
    let wildcard = format!("00000000:{port:04X}");
    let tcp = fs::read_to_string("/proc/net/tcp")
        .map_err(|e| VoiceError::Tts(format!("Cannot verify Fish S2 listener: {e}")))?;
    let mut sockets = tcp.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let local = fields.nth(1)?;
        if (local != addr && local != wildcard) || fields.nth(1)? != "0A" {
            return None;
        }
        Some(format!("socket:[{}]", fields.nth(5)?))
    });
    let first = sockets.next();
    if sockets.next().is_some() {
        return Err(VoiceError::Tts("Multiple Fish S2 listeners".into()));
    }
    Ok(first)
}

fn resident(bin: &Path, args: &[String], prefix: &str, socket: String) -> Option<Listener> {
    let exe = bin.canonicalize().ok()?;
    let uid = fs::metadata("/proc/self").ok()?.uid();
    let marker = format!("@{prefix}");
    for line in fs::read_to_string("/proc/net/unix").ok()?.lines() {
        let Some(pid) = line
            .split_whitespace()
            .nth(7)
            .and_then(|name| name.strip_prefix(&marker))
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = std::path::PathBuf::from(format!("/proc/{pid}"));
        if !fs::read_link(dir.join("exe")).is_ok_and(|link| link == exe)
            || !dir.metadata().is_ok_and(|m| m.uid() == uid)
        {
            continue;
        }
        let listener = Listener {
            pid,
            socket: socket.clone(),
            _registration: None,
        };
        if listener.check().is_ok()
            && fs::read(dir.join("cmdline")).is_ok_and(|cmd| {
                cmd.strip_suffix(&[0]).is_some_and(|cmd| {
                    cmd.split(|b| *b == 0)
                        .skip(1)
                        .eq(args.iter().map(|s| s.as_bytes()))
                })
            })
        {
            return Some(listener);
        }
    }
    None
}

pub(super) fn start(
    bin: &Path,
    args: &[String],
    model: &Path,
    tokenizer: &Path,
    port: u16,
    render: bool,
) -> Result<(Option<ManagedSidecar>, Listener), VoiceError> {
    let _startup = reserve(&format!("kova-fish-start-{port}"))?;
    let mut hash = DefaultHasher::new();
    (stamp(model)?, stamp(tokenizer)?).hash(&mut hash);
    let prefix = format!("kova-fish-{port}-{:x}-", hash.finish());
    if let Some(socket) = socket(port)? {
        if render && let Some(listener) = resident(bin, args, &prefix, socket) {
            tracing::info!(port, "Reusing resident Fish S2 helper");
            return Ok((None, listener));
        }
        return Err(VoiceError::Tts(format!(
            "Fish S2 port {port} is occupied. Unload the active engine or select its model."
        )));
    }
    let child = ManagedSidecar::spawn("s2", bin, args, tokenizer.parent(), &[], port, None)?;
    let pid = child
        .child
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .unwrap()
        .id();
    let listener = Listener {
        pid,
        _registration: if render {
            None
        } else {
            Some(reserve(&format!("{prefix}{pid}"))?)
        },
        socket: socket(port)?.ok_or_else(|| VoiceError::Tts("Missing Fish S2 listener".into()))?,
    };
    listener.check()?;
    Ok((Some(child), listener))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    #[ignore = "subprocess fixture launched by fish_reuses_only_matching_live_helper"]
    fn fake_helper() {
        use std::io::{BufRead, BufReader, Read, Write};
        let Some(port) = std::env::args().last().and_then(|s| s.parse::<u16>().ok()) else {
            return;
        };
        let server = TcpListener::bind(("127.0.0.1", port)).unwrap();
        drop(server.accept().unwrap()); // readiness probe
        let (mut client, _) = server.accept().unwrap();
        let mut reader = BufReader::new(&client);
        let mut headers = reader.by_ref().lines().map(Result::unwrap);
        assert_eq!(headers.next().unwrap(), "POST /generate HTTP/1.1");
        let mut len = 0;
        for header in headers.take_while(|h| !h.is_empty()) {
            if let Some(n) = header.to_lowercase().strip_prefix("content-length: ") {
                len = n.parse().unwrap();
            }
        }
        let mut body = vec![0; len];
        reader.read_exact(&mut body).unwrap();
        assert!(String::from_utf8(body).unwrap().contains("Test utterance"));
        client
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(15));
    }

    #[test]
    fn fish_reuses_only_matching_live_helper() {
        let bin = Path::new("/proc/self/exe");
        let model = Path::new("/proc/self/exe");
        let tokenizer = Path::new("/proc/version");
        let occupied = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = occupied.local_addr().unwrap().port();
        let args = vec![
            "--ignored".into(),
            "--exact".into(),
            "http_tts::fish_linux::tests::fake_helper".into(),
            "--skip".into(),
            port.to_string(),
        ];
        let launch = |model, render| start(bin, &args, model, tokenizer, port, render);
        assert!(launch(model, true).is_err());
        drop(occupied);
        let (owner, live) = launch(model, false).unwrap();
        assert!(owner.is_some());
        assert!(launch(tokenizer, true).is_err());
        assert!(start(bin, &[], model, tokenizer, port, true).is_err());
        assert!(launch(model, false).is_err());
        let (borrowed, listener) = launch(model, true).unwrap();
        assert!(borrowed.is_none());
        assert_eq!(listener.pid, live.pid);
        let engine = super::super::FishS2SidecarTts {
            _sidecar: borrowed,
            listener,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(3))
                .build()
                .unwrap(),
            base_url: format!("http://127.0.0.1:{port}"),
        };
        super::super::run_cancellable(&Default::default(), async {
            let response = engine.send_generate("Test utterance", "{}", None).await?;
            assert_eq!(response.text().await.unwrap(), "ok");
            Ok(())
        })
        .unwrap();
        drop(owner);
        assert!(engine.listener.check().is_err());
    }
}
