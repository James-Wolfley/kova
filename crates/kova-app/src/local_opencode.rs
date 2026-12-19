//! Passive discovery. Only an explicit pairing request may run the CLI.
use anyhow::{Context, Result, ensure};
use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[derive(Default, serde::Serialize, serde::Deserialize, Clone)]
pub(crate) struct Local {
    pub cli: Option<PathBuf>,
    pub configured: bool,
    pub running: Option<String>,
    pub incompatible: bool,
    #[serde(default)]
    pub version: Option<String>,
}

// A wildcard listener is reachable locally. Never follow a registration to another host.
fn endpoint(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw.trim()).ok()?;
    if url.scheme() != "http"
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let host = match url.host_str()? {
        "127.0.0.1" | "localhost" | "0.0.0.0" => "127.0.0.1",
        "[::1]" | "[::]" => "[::1]",
        _ => return None,
    };
    Some(format!("http://{host}:{}", url.port_or_known_default()?))
}

pub(crate) fn same_server(a: &str, b: &str) -> bool {
    endpoint(a).is_some_and(|a| Some(a) == endpoint(b))
}

fn executable(path: &Path, private: &Path) -> bool {
    if !path.is_absolute() || !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !path
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        {
            return false;
        }
    }
    path.canonicalize().is_ok_and(|p| !p.starts_with(private))
}

pub(crate) fn inspect(data: &Path) -> Local {
    let Some(home) = dirs::home_dir() else {
        return Local::default();
    };
    let xdg = |key: &str, fallback: &str| {
        env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(fallback))
    };
    let private = data.canonicalize().unwrap_or_else(|_| data.to_owned());
    let mut bins: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    bins.extend([
        home.join(".opencode/bin"),
        home.join(".local/bin"),
        home.join(".bun/bin"),
    ]);
    #[cfg(windows)]
    {
        bins.push(home.join("scoop/apps/opencode/current"));
        if let Some(local) = dirs::data_local_dir() {
            bins.extend([local.join("Programs/OpenCode"), local.join("OpenCode")]);
        }
        if let Some(roaming) = dirs::data_dir() {
            bins.push(
                roaming.join("npm/node_modules/opencode-ai/node_modules/opencode-windows-x64/bin"),
            );
        }
    }
    #[cfg(unix)]
    bins.extend([PathBuf::from("/usr/local/bin"), PathBuf::from("/usr/bin")]);
    #[cfg(target_os = "linux")]
    bins.insert(0, home.join(".opencode/bin"));
    let cli = bins
        .into_iter()
        .flat_map(|dir| {
            let names: &[&str] = if cfg!(windows) {
                &["opencode-cli.exe", "opencode.exe"]
            } else {
                &["opencode"]
            };
            names.iter().map(move |name| dir.join(name))
        })
        .find(|p| executable(p, &private));
    let config = xdg("XDG_CONFIG_HOME", ".config").join("opencode");
    let configured = config.is_dir()
        || xdg("XDG_DATA_HOME", ".local/share")
            .join("opencode/opencode.db")
            .is_file();
    let registration = xdg("XDG_STATE_HOME", ".local/state").join("opencode/service.json");
    let local = inspect_registration(
        &registration,
        Local {
            cli,
            configured,
            ..Default::default()
        },
    );
    #[cfg(target_os = "linux")]
    if local.running.is_some() && !local.incompatible {
        // Desktop PATH may lead to an unrelated distro build. Only accept the
        // running binary inside Rune's own versioned CLI directory.
        let root = xdg("XDG_DATA_HOME", ".local/share").join("rune-opencode.stable/cli");
        if let Some(path) = desktop_cli(&registration, &root, &local)
            && executable(&path, &private)
        {
            return Local {
                cli: Some(path),
                ..local
            };
        }
    }
    local
}

#[cfg(target_os = "linux")]
fn desktop_cli(registration: &Path, root: &Path, local: &Local) -> Option<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Record {
        pid: u32,
        url: String,
        version: String,
    }
    let record: Record = serde_json::from_slice(&std::fs::read(registration).ok()?).ok()?;
    if !same_server(&record.url, local.running.as_deref()?)
        || local.version.as_ref() != Some(&record.version)
    {
        return None;
    }
    let path = std::fs::read_link(format!("/proc/{}/exe", record.pid)).ok()?;
    let folder = path.parent()?;
    (path.file_name()? == "opencode-cli"
        && folder.parent()? == root
        && folder
            .file_name()?
            .to_str()?
            .starts_with(&format!("{}-", record.version)))
    .then_some(path)
}

fn inspect_registration(registration: &Path, mut local: Local) -> Local {
    #[derive(serde::Deserialize)]
    struct Registration {
        url: String,
        version: Option<String>,
    }
    local.configured |= registration.exists();
    let record = registration
        .symlink_metadata()
        .ok()
        .filter(|m| m.is_file() && m.len() < 65536)
        .and_then(|_| std::fs::read(registration).ok())
        .and_then(|data| serde_json::from_slice::<Registration>(&data).ok());
    local.running = record
        .as_ref()
        .and_then(|r| endpoint(&r.url))
        .filter(|base| {
            base[7..].parse().is_ok_and(|addr| {
                std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
            })
        });
    local.version = record.and_then(|r| r.version);
    local.incompatible = local.running.is_some()
        && local.version.as_ref().is_some_and(|v| {
            kova_opencode::compatibility::check_version(v.trim_start_matches('v')).is_err()
        });
    local
}

pub(crate) async fn discover(data: PathBuf) -> Local {
    tokio::task::spawn_blocking(move || inspect(&data))
        .await
        .unwrap_or_default()
}

async fn run(cli: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = tokio::process::Command::new(cli);
    cmd.args(args)
        .current_dir(dirs::home_dir().context("Missing home directory")?)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let out = tokio::time::timeout(Duration::from_secs(25), cmd.output())
        .await
        .context("OpenCode took too long to respond. Reopen OpenCode and try again or use a pairing link.")?
        .context("Could not run the selected OpenCode CLI. Try a pairing link.")?;
    ensure!(
        out.status.success(),
        "OpenCode could not complete setup. Reopen OpenCode and try again or use a pairing link."
    );
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub(crate) async fn start(cli: &Path) -> Result<String> {
    let version = run(cli, &["--version"]).await?;
    kova_opencode::compatibility::check_version(
        version
            .split_whitespace()
            .last()
            .unwrap_or_default()
            .trim_start_matches('v'),
    )?;
    let mut status = run(cli, &["service", "status"]).await?;
    if status == "stopped" {
        run(cli, &["service", "start"]).await?;
        status = run(cli, &["service", "status"]).await?;
    }
    endpoint(&status).context("No local OpenCode service found. Use a pairing link instead.")
}

#[cfg(target_os = "linux")]
pub(crate) async fn verify_running(cli: &Path, base: &str) -> Result<()> {
    let version = run(cli, &["--version"])
        .await
        .context("Can't read the OpenCode version. Choose managed OpenCode or a pairing link.")?;
    kova_opencode::compatibility::check_version(
        version
            .split_whitespace()
            .last()
            .unwrap_or_default()
            .trim_start_matches('v'),
    )?;
    let status = run(cli, &["service", "status"])
        .await
        .context("OpenCode status failed. Reopen OpenCode and scan again.")?;
    ensure!(
        same_server(&status, base),
        "OpenCode changed. Scan again or use a pairing link."
    );
    Ok(())
}

pub(crate) async fn pair(cli: &Path, base: &str) -> Result<kova_opencode::PairedServer> {
    let output = run(cli, &["pair", "--url", base])
        .await
        .context("OpenCode couldn't create a link. Reopen OpenCode or paste a fresh link.")?;
    let prefix = format!("{base}/auth/connect/");
    let link = output
        .split_whitespace()
        .find(|s| {
            s.strip_prefix(&prefix).is_some_and(|code| {
                !code.is_empty()
                    && code
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            })
        })
        .context("OpenCode did not return a local link. Try manual pairing.")?;
    Ok(kova_opencode::redeem_and_verify(link).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_addresses_only() {
        assert!(same_server("http://0.0.0.0:1234", "http://localhost:1234/"));
        assert!(same_server("http://[::]:1234", "http://[::1]:1234"));
        for url in [
            "http://example.org",
            "http://localhost@host",
            "http://user:secret@localhost",
            "http://localhost/path",
            "http://localhost/?secret",
            "file:///x",
        ] {
            assert!(endpoint(url).is_none());
        }
    }

    #[test]
    fn registration_is_a_hint_and_never_exports_credentials() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("service.json");
        let inspect = || inspect_registration(&path, Local::default());
        assert!(!inspect().configured);
        std::fs::write(&path, "{")?;
        assert!(inspect().running.is_none());
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let base = format!("http://{}", listener.local_addr()?);
        std::fs::write(
            &path,
            serde_json::json!({
                "url": base, "version":"2.5.9", "password":"private-value"
            })
            .to_string(),
        )?;
        let found = inspect();
        assert!(found.incompatible);
        assert_eq!(found.running.as_ref(), Some(&base));
        assert!(!serde_json::to_string(&found)?.contains("private-value"));
        drop(listener);
        assert!(inspect().running.is_none());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "run with an isolated OpenCode profile and CLI on PATH"]
    async fn isolated_local_pairing() -> Result<()> {
        ensure!(
            env::var("KOVA_TEST_ISOLATED_SERVICE").as_deref() == Ok("1"),
            "Use a disposable home"
        );
        let data = tempfile::tempdir()?;
        let local = inspect(data.path());
        assert!(local.running.is_none());
        let cli = local.cli.context("No CLI")?;
        let first = pair(&cli, &start(&cli).await?).await?;
        assert!(first.token.is_some());
        let active = inspect(data.path());
        assert!(same_server(
            &first.base_url,
            active.running.as_deref().unwrap()
        ));
        assert_eq!(
            pair(&cli, &start(&cli).await?).await?.base_url,
            first.base_url
        );
        Ok(())
    }
}
