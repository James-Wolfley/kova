//! Private OpenCode server. The executable and managed project are trusted:
//! separate settings and credentials do not sandbox plugins or tools.
#[cfg(unix)]
use std::{
    fs::DirBuilder,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};
#[cfg(unix)]
use tokio::process::Child;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::Server;

use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    process::Command,
    sync::mpsc,
    time::{sleep, timeout},
};

use crate::OpenCodeClient;

use crate::compatibility::RECOMMENDED as VERSION;
const DIRS: &[(&str, &str)] = &[
    ("HOME", "home"),
    ("TMPDIR", "tmp"),
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
    ("XDG_STATE_HOME", "state"),
    ("XDG_RUNTIME_DIR", "runtime"),
    #[cfg(windows)]
    ("USERPROFILE", "home"),
    #[cfg(windows)]
    ("APPDATA", "roaming"),
    #[cfg(windows)]
    ("LOCALAPPDATA", "local"),
    #[cfg(windows)]
    ("TEMP", "tmp"),
    #[cfg(windows)]
    ("TMP", "tmp"),
];

#[cfg(windows)]
fn private_dir(path: &Path) -> Result<()> {
    crate::windows::private_dir(path, true)
}

#[cfg(unix)]
fn private_dir(path: &Path) -> Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "Expected private, user-owned directory (0700): {}",
        path.display()
    );
    Ok(())
}

fn reject_inherited(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => anyhow::bail!("Inherited OpenCode configuration: {}", path.display()),
    }
}

pub(crate) fn lock_root(root: &Path) -> Result<File> {
    private_dir(root)?;
    #[cfg(unix)]
    ensure!(
        root.canonicalize()? == root,
        "Expected canonical managed root"
    );
    #[cfg(unix)]
    let lock = File::open(root)?;
    #[cfg(windows)]
    let lock = crate::windows::lock_file(root)?;
    lock.try_lock()
        .context("Cannot lock managed OpenCode root")?;
    Ok(lock)
}

fn prepare(root: &Path) -> Result<File> {
    let lock = lock_root(root)?;
    configure(root)?;
    Ok(lock)
}

fn configure(root: &Path) -> Result<()> {
    #[cfg(unix)]
    reject_inherited(Path::new("/etc/opencode"))?;
    #[cfg(windows)]
    windows::check_policy()?;
    for dir in root.ancestors() {
        #[cfg(windows)]
        for name in [
            ".agents/skills",
            ".claude/skills",
            ".claude/agents",
            ".claude/commands",
        ] {
            reject_inherited(&dir.join(name))?;
        }
        for name in ["opencode.json", "opencode.jsonc", "AGENTS.md", "CLAUDE.md"] {
            reject_inherited(&dir.join(name))?;
        }
        // The installed CLI itself commonly lives in ~/.opencode/bin.
        let dot = dir.join(".opencode");
        match dot.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
            Ok(m) => ensure!(m.is_dir(), "Unexpected {}", dot.display()),
        }
        #[cfg(windows)]
        crate::windows::plain(&dot)?;
        for entry in dot.read_dir()? {
            let entry = entry?;
            ensure!(
                matches!(
                    entry.file_name().to_str(),
                    Some(
                        "bin"
                            | ".gitignore"
                            | "bun.lock"
                            | "bun.lockb"
                            | "node_modules"
                            | "package.json"
                            | "package-lock.json"
                    )
                ),
                "Inherited OpenCode extension or configuration: {}",
                entry.path().display()
            );
        }
    }
    for (_, name) in DIRS {
        private_dir(&root.join(name))?;
    }
    private_dir(&root.join("assistant"))?;
    let config = root.join("config").join("opencode");
    private_dir(&config)?;
    #[cfg(windows)]
    for name in ["tmp", "data", "state", "cache"] {
        private_dir(&root.join(name).join("opencode"))?;
    }
    let path = config.join("opencode.json");
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.mode(0o600);
    match options.write(true).create_new(true).open(&path) {
        Ok(mut f) => f.write_all(b"{\"update\":\"disable\"}\n")?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            #[cfg(windows)]
            crate::windows::plain(&path)?;
            ensure!(
                path.symlink_metadata()?.is_file(),
                "Invalid managed configuration"
            );
            let settings: serde_json::Value = serde_json::from_reader(File::open(path)?)?;
            ensure!(
                settings["update"] == "disable",
                "Managed OpenCode updates must be disabled"
            );
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

enum Announcement {
    Port(u16),
    Password(String),
}

fn parse(line: &str) -> Option<Announcement> {
    if let Some(port) = line.strip_prefix("server listening on http://127.0.0.1:") {
        return port
            .parse()
            .ok()
            .filter(|p| *p != 0)
            .map(Announcement::Port);
    }
    let secret = line.strip_prefix("server password ")?;
    (secret.len() >= 32 && secret.bytes().all(|b| b.is_ascii_graphic()))
        .then(|| Announcement::Password(secret.to_owned()))
}

async fn drain(stream: impl AsyncRead + Unpin, tx: mpsc::Sender<Announcement>) {
    let mut reader = BufReader::new(stream);
    // Bound startup lines, then discard all output including any repeated secrets.
    let mut buf = Vec::new();
    while !tx.is_closed() {
        buf.clear();
        match (&mut reader).take(4096).read_until(b'\n', &mut buf).await {
            Ok(1..=4095) => {}
            _ => break,
        }
        if let Ok(line) = std::str::from_utf8(&buf)
            && let Some(item) = parse(line.trim())
            && tx.send(item).await.is_err()
        {
            break;
        }
    }
    drop(tx);
    let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
}

async fn connect(
    mut rx: mpsc::Receiver<Announcement>,
    pid: u32,
    root: &Path,
    version: &str,
) -> Result<OpenCodeClient> {
    let (mut port, mut password) = (None, None);
    while port.is_none() || password.is_none() {
        match rx
            .recv()
            .await
            .context("Missing OpenCode startup credentials")?
        {
            Announcement::Port(p) => port = Some(p),
            Announcement::Password(s) => password = Some(s),
        }
    }
    drop(rx);
    let client = OpenCodeClient::managed(port.unwrap(), password.unwrap())?;
    let url = format!("{}/api/info", client.base_url());
    let probe = || client.http().get(&url).timeout(Duration::from_secs(3));
    ensure!(
        probe().send().await?.status() == 401,
        "OpenCode must require authentication"
    );
    let response = client.auth(probe()).send().await?;
    ensure!(response.status() == 200, "OpenCode authentication failed");
    let info: serde_json::Value = response.json().await?;
    ensure!(info["pid"] == pid, "Unexpected OpenCode server PID");
    ensure!(info["version"] == version, "Expected OpenCode {version}");
    let tmp = info["paths"]["tmp"]
        .as_str()
        .map(Path::new)
        .context("Missing OpenCode temporary directory")?;
    #[cfg(unix)]
    let private = tmp == root.join("tmp/opencode");
    #[cfg(windows)]
    let private =
        tmp.is_absolute() && tmp.canonicalize()? == root.join("tmp/opencode").canonicalize()?;
    ensure!(
        info["urls"] == serde_json::json!([client.base_url()]) && private,
        "Unexpected OpenCode listener or temporary directory"
    );
    Ok(client)
}

#[cfg(unix)]
struct Server {
    child: Child,
    _lock: Arc<File>,
}

#[cfg(unix)]
impl Server {
    // Leave the leader unreaped until the last group signal. This keeps its PID
    // reserved even if it crashes while a descendant still holds the pipes.
    fn running(&self) -> bool {
        let Some(pid) = self.child.id() else {
            return false;
        };
        unsafe {
            let mut info = std::mem::zeroed::<libc::siginfo_t>();
            libc::waitid(
                libc::P_PID,
                pid,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
                && info.si_pid() == 0
        }
    }

    fn signal(&self, signal: i32) {
        if let Some(pid) = self.child.id().filter(|&id| id > 1) {
            // SAFETY: this child leads its own group and has not been reaped.
            unsafe { libc::kill(-(pid as i32), signal) };
        }
    }
}

#[cfg(unix)]
impl Drop for Server {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL);
        let _ = self.child.try_wait();
        // Tokio reaps a still-exiting child via kill_on_drop.
    }
}

pub struct ManagedRuntime {
    server: Option<Server>,
    client: OpenCodeClient,
}

impl ManagedRuntime {
    /// Start a verified executable in a private, canonical directory.
    pub async fn start(binary: &Path, root: &Path) -> Result<Self> {
        ensure!(
            binary.is_absolute() && root.is_absolute(),
            "Expected absolute managed paths"
        );
        let lock = prepare(root)?;
        Self::spawn(binary, root, Arc::new(lock), VERSION).await
    }

    pub(crate) async fn start_locked(
        binary: &Path,
        root: &Path,
        lock: Arc<File>,
        version: &str,
    ) -> Result<Self> {
        configure(root)?;
        Self::spawn(binary, root, lock, version).await
    }

    async fn spawn(binary: &Path, root: &Path, lock: Arc<File>, version: &str) -> Result<Self> {
        let mut command = Command::new(binary);
        command
            .args(["serve", "--hostname", "127.0.0.1", "--port", "0"])
            .current_dir(root.join("assistant"))
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (key, name) in DIRS {
            command.env(key, root.join(name));
        }
        let (tx, rx) = mpsc::channel(4);
        #[cfg(windows)]
        let (server, pid) = windows::launch(command, lock, tx)?;
        #[cfg(unix)]
        let (server, pid) = {
            command.env("PATH", "/usr/bin:/bin").process_group(0);
            let parent = std::process::id();
            // SAFETY: only async-signal-safe operations between fork and exec.
            unsafe {
                command.pre_exec(move || {
                    libc::umask(0o077);
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent as i32 {
                        return Err(io::Error::from_raw_os_error(libc::ESRCH));
                    }
                    Ok(())
                });
            }
            let mut server = Server {
                child: command.spawn().context("Launching managed OpenCode")?,
                _lock: lock,
            };
            tokio::spawn(drain(server.child.stdout.take().unwrap(), tx.clone()));
            tokio::spawn(drain(server.child.stderr.take().unwrap(), tx));
            let pid = server.child.id().unwrap();
            (server, pid)
        };
        let connected = timeout(Duration::from_secs(20), connect(rx, pid, root, version))
            .await
            .context("Managed OpenCode startup timed out")
            .and_then(|result| result)
            .and_then(|client| {
                ensure!(server.running(), "Managed OpenCode exited during startup");
                Ok(client)
            });
        let client = match connected {
            Ok(client) => client,
            Err(error) => {
                // Migration may immediately restore the database on this error.
                Self::stop_server(server).await;
                return Err(error);
            }
        };
        Ok(Self {
            server: Some(server),
            client,
        })
    }

    pub fn client(&self) -> OpenCodeClient {
        self.client.clone()
    }

    pub fn is_running(&mut self) -> bool {
        self.server.as_ref().is_some_and(Server::running)
    }

    pub async fn shutdown(&mut self) {
        if let Some(server) = self.server.take() {
            Self::stop_server(server).await;
        }
    }

    async fn stop_server(mut server: Server) {
        #[cfg(windows)]
        server.shutdown().await;
        #[cfg(unix)]
        {
            server.signal(libc::SIGTERM);
            let _ = timeout(Duration::from_secs(3), async {
                while server.running() {
                    sleep(Duration::from_millis(30)).await;
                }
            })
            .await;
            server.signal(libc::SIGKILL);
            let _ = timeout(Duration::from_secs(2), server.child.wait()).await;
        }
    }
}

// A concurrent fork temporarily inherits open file descriptions until exec.
// Keep child launches apart from tests that drop and immediately reacquire locks.
#[cfg(test)]
pub(crate) static LOCK_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn rejects_foreign_config_and_redirected_storage() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("managed");
        let inherited = temp.path().join(".opencode/plugins");
        fs::create_dir_all(&inherited)?;
        assert!(prepare(&root).is_err());
        fs::remove_dir(inherited)?;
        let config = root.join("opencode.jsonc");
        fs::write(&config, "{}")?;
        assert!(prepare(&root).is_err());
        fs::remove_file(config)?;
        #[cfg(unix)]
        symlink(temp.path(), root.join("data"))?;
        #[cfg(windows)]
        fs::write(root.join("data"), b"invalid")?;
        assert!(prepare(&root).is_err());
        Ok(())
    }

    #[test]
    fn private_root_excludes_other_supervisors() -> Result<()> {
        let _guard = LOCK_TEST.blocking_lock();
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("managed");
        let lock = prepare(&root)?;
        assert!(prepare(&root).is_err());
        #[cfg(unix)]
        for (_, dir) in DIRS {
            assert_eq!(root.join(dir).metadata()?.mode() & 0o777, 0o700);
        }
        drop(lock);
        prepare(&root)?;
        Ok(())
    }

    #[test]
    fn only_accept_loopback_port() {
        for url in [
            "http://localhost:80",
            "http://127.0.0.1:0",
            "http://127.0.0.1:80@host",
            "http://0.0.0.0:123",
        ] {
            assert!(parse(&format!("server listening on {url}")).is_none());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_start_kills_child_and_releases_lock() -> Result<()> {
        let _guard = LOCK_TEST.lock().await;
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("managed");
        let executable = temp.path().join("stub");
        fs::write(
            &executable,
            r#"#!/bin/sh
test "$PATH" = /usr/bin:/bin || exit 1
test "$HOME" = "${PWD%/*}/home" || exit 1
test -z "${OPENCODE_SERVER_PASSWORD+x}${CARGO_MANIFEST_DIR+x}" || exit 1
echo $$ > pid
exec sleep 60
"#,
        )?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let pid = root.join("assistant/pid");
        tokio::select! {
            _ = ManagedRuntime::start(&executable, &root) => panic!("unexpected startup completion"),
            result = timeout(Duration::from_secs(3), async {
                while !pid.exists() { sleep(Duration::from_millis(10)).await; }
            }) => result?,
        }
        prepare(&root)?;
        let pid = fs::read_to_string(pid)?.trim().parse::<u32>()?;
        let proc_path = format!("/proc/{pid}");
        timeout(Duration::from_secs(3), async {
            while Path::new(&proc_path).exists() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires KOVA_TEST_OPENCODE and network access for a fresh provider catalog"]
    async fn fresh_provider_catalog() -> Result<()> {
        use kova_core::providers::{Action, Reply};
        let binary = std::env::var("KOVA_TEST_OPENCODE")?;
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("managed");
        let mut runtime = ManagedRuntime::start(Path::new(&binary), &root).await?;
        let dir = root.join("assistant");
        let client = runtime.client();
        let reply = client
            .provider_action(dir.to_str().unwrap(), Action::Discover)
            .await
            .map_err(anyhow::Error::msg)?;
        runtime.shutdown().await;
        let Reply::Catalog(catalog) = reply else {
            anyhow::bail!("Expected a provider catalog");
        };
        ensure!(catalog.accounts.is_some_and(|a| a.is_empty()));
        ensure!(
            catalog.integrations.iter().any(|i| !i.methods.is_empty()),
            "No sign-in methods"
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "set KOVA_TEST_OPENCODE to an absolute path to the tested OpenCode executable"]
    async fn private_servers_coexist_and_restart() -> Result<()> {
        let binary = std::env::var("KOVA_TEST_OPENCODE")?;
        let binary = Path::new(&binary);
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("managed");
        let mut other = ManagedRuntime::start(binary, &temp.path().join("other")).await?;
        let mut runtime = ManagedRuntime::start(binary, &root).await?;
        let client = runtime.client();
        assert_ne!(client.base_url(), other.client().base_url());
        assert!(runtime.is_running());
        assert!(ManagedRuntime::start(binary, &root).await.is_err());
        let info = format!("{}/api/info", client.base_url());
        let sibling = other.client();
        assert_eq!(
            sibling
                .auth(sibling.http().get(info))
                .send()
                .await?
                .status(),
            401
        );
        assert!(client.list_sessions(None).await?.is_empty());
        assert!(root.join("data/opencode/opencode.db").is_file());
        runtime.shutdown().await;
        assert!(!runtime.is_running());
        let restarted = ManagedRuntime::start(binary, &root).await?;
        let info = format!("{}/api/info", restarted.client().base_url());
        assert_eq!(
            client.auth(client.http().get(info)).send().await?.status(),
            401
        );
        drop(restarted);
        assert!(sibling.list_sessions(None).await?.is_empty());
        other.shutdown().await;
        Ok(())
    }
}
