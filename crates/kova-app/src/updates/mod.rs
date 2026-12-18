mod feed;
mod install;

use anyhow::{Result, ensure};
use feed::Feed;
use kova_core::KovaPaths;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, clap::Subcommand)]
pub enum Action {
    Status,
    Check,
    /// Recheck and install the latest stable release.
    Apply,
    /// Restore the previous binary and turn off automatic updates.
    Rollback,
    /// Choose off, daily checks or daily automatic installs.
    Schedule {
        mode: Mode,
    },
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Off,
    Check,
    Install,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Status {
    pub mode: Mode,
    last_attempt: u64,
    pub message: String,
}

impl Status {
    fn due(&self, now: u64) -> bool {
        self.mode != Mode::Off && now.saturating_sub(self.last_attempt) >= 86400
    }

    fn save(&self, dir: &Path) -> Result<()> {
        write_atomic(dir, "status.json", &serde_json::to_vec(self)?)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join(name))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub fn status(paths: &KovaPaths) -> Result<Status> {
    match fs::read(paths.state_dir.join("updates/status.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Status::default()),
        Err(e) => Err(e.into()),
    }
}

pub fn configured() -> bool {
    Feed::configured().is_ok()
}

pub fn run(paths: &KovaPaths, action: Action) -> Result<String> {
    execute(paths, Some(action))
}

// Manual and scheduled operations share the same lock, policy and verifier.
fn execute(paths: &KovaPaths, action: Option<Action>) -> Result<String> {
    if matches!(action, Some(Action::Status)) {
        return Ok(format!(
            "Kova {} | feed configured: {}\n{}",
            env!("CARGO_PKG_VERSION"),
            configured(),
            serde_json::to_string_pretty(&status(paths)?)?
        ));
    }
    let dir = paths.state_dir.join("updates");
    fs::create_dir_all(&dir)?;
    let lock = File::open(&dir)?;
    lock.try_lock()
        .map_err(|_| anyhow::anyhow!("Update operation already running"))?;
    let mut state = status(paths)?;
    let action = match action {
        Some(action) => action,
        None if !state.due(now()) => return Ok(String::new()),
        None if state.mode == Mode::Install => Action::Apply,
        None => Action::Check,
    };
    match action {
        Action::Schedule { mode } => {
            if mode != Mode::Off {
                Feed::configured()?;
            }
            if mode == Mode::Install {
                install::installed()?;
            }
            state.mode = mode;
            state.save(&dir)?;
            Ok("Update schedule saved".into())
        }
        Action::Rollback => {
            let path = install::recovery_path(&dir)?;
            state.mode = Mode::Off;
            state.save(&dir)?;
            install::rollback(&dir, &path)?;
            state.message = "Previous binary restored. Restart Kova and its service.".into();
            state.save(&dir)?;
            Ok(state.message)
        }
        Action::Apply | Action::Check => {
            state.last_attempt = now();
            state.message = "Check started".into();
            state.save(&dir)?;
            let result = check(&dir, matches!(action, Action::Apply));
            state.message = match &result {
                Ok(message) => message.clone(),
                Err(e) => format!("Update failed: {e}"),
            };
            state.save(&dir)?;
            result
        }
        Action::Status => unreachable!(),
    }
}

fn check(dir: &Path, apply: bool) -> Result<String> {
    let release = Feed::configured()?.latest()?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let version = &release.version;
    ensure!(
        version.cmp_precedence(&current).is_ge(),
        "Feed version is older than Kova {current}"
    );
    if version.cmp_precedence(&current).is_eq() {
        return Ok(format!("Kova {current} is current"));
    }
    if !apply {
        return Ok(format!("Kova {version} is available"));
    }
    let path = install::installed()?;
    let current = File::open("/proc/self/exe")?;
    let input = feed::download(&release.url, release.size, 600)?;
    install::apply(dir, &path, &current, &release, input)?;
    Ok(format!(
        "Installed Kova {version}. Restart Kova and its service."
    ))
}

pub fn start_scheduler(paths: KovaPaths) {
    if !configured() {
        return;
    }
    std::thread::spawn(move || {
        loop {
            let result = status(&paths).and_then(|state| {
                if state.due(now()) {
                    execute(&paths, None)?;
                }
                Ok(())
            });
            if let Err(err) = result {
                tracing::warn!("Scheduled update: {err}");
            }
            std::thread::sleep(Duration::from_secs(300));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schedule_is_opt_in_persistent_and_daily() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut paths = KovaPaths::resolve();
        paths.state_dir = tmp.path().into();
        assert!(!status(&paths)?.due(u64::MAX));
        let dir = paths.state_dir.join("updates");
        fs::create_dir(&dir)?;
        for mode in [Mode::Check, Mode::Install] {
            Status {
                mode,
                last_attempt: 10,
                message: String::new(),
            }
            .save(&dir)?;
            assert!(!status(&paths)?.due(86409));
            assert!(status(&paths)?.due(86410));
        }
        run(&paths, Action::Schedule { mode: Mode::Off })?;
        assert!(!status(&paths)?.due(u64::MAX));
        if !configured() {
            assert!(
                run(
                    &paths,
                    Action::Schedule {
                        mode: Mode::Install
                    }
                )
                .is_err()
            );
            assert!(run(&paths, Action::Apply).is_err());
        }
        Ok(())
    }
}
