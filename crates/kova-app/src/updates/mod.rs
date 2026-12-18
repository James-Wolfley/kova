mod feed;
#[cfg(target_os = "linux")]
mod install;
#[cfg(any(windows, test))]
mod portable;
#[cfg(windows)]
use portable as install;
#[cfg(windows)]
pub use portable::remember_executable;

use anyhow::{Result, ensure};
use feed::Feed;
use kova_core::KovaPaths;
use ring::digest::{Context as Hash, SHA256};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

const fn backend() -> &'static str {
    if kova_voice::HAS_ORPHEUS_CUDA {
        "cuda"
    } else if kova_voice::HAS_ORPHEUS {
        "vulkan"
    } else {
        "cpu"
    }
}

pub(crate) fn target() -> String {
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    // Keep the existing Linux Vulkan manifest name.
    if cfg!(target_os = "linux") && backend() == "vulkan" {
        platform
    } else {
        format!("{platform}-{}", backend())
    }
}

fn state_dir(paths: &KovaPaths) -> Result<PathBuf> {
    let dir = paths.state_dir.join("updates");
    // Opting in for one portable copy must not opt in other installations.
    #[cfg(windows)]
    let dir = dir.join(portable::installation_id(&portable::running_root()?)?);
    Ok(dir)
}

fn copy_hash(input: impl Read, mut output: impl Write, size: u64) -> Result<String> {
    ensure!((1..=feed::MAX_SIZE).contains(&size), "Invalid file size");
    let mut hash = Hash::new(&SHA256);
    let mut input = input.take(size + 1);
    let mut buf = [0; 65536];
    let mut total = 0;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hash.update(&buf[..n]);
        output.write_all(&buf[..n])?;
    }
    ensure!(total == size, "File length mismatch");
    Ok(hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn digest(path: &Path) -> Result<String> {
    let file = File::open(path)?;
    copy_hash(&file, std::io::sink(), file.metadata()?.len())
}

#[derive(Clone, Copy, clap::Subcommand)]
pub enum Action {
    Status,
    Check,
    /// Recheck and install a newer build from the selected channel.
    Apply,
    /// Select signed stable releases or public development pre-releases.
    Channel {
        channel: Channel,
    },
    /// Restore the previous release and turn off automatic updates.
    Rollback,
    /// Repair an interrupted portable update in the current working directory.
    #[cfg(windows)]
    Recover,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Release,
    Dev,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Self::Release => "Release",
            Self::Dev => "Dev",
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Status {
    // Existing schedules must never silently opt in to pre-releases.
    #[serde(default)]
    pub channel: Channel,
    pub mode: Mode,
    last_attempt: u64,
    pub message: String,
}

// Set alongside the workspace version before building a public release.
const NEW_INSTALL_CHANNEL: Channel = Channel::Dev;

impl Default for Status {
    fn default() -> Self {
        Self {
            channel: if dev_available() {
                NEW_INSTALL_CHANNEL
            } else {
                Channel::Release
            },
            mode: Mode::Off,
            last_attempt: 0,
            message: String::new(),
        }
    }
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
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub fn status(paths: &KovaPaths) -> Result<Status> {
    status_in(&state_dir(paths)?)
}

fn status_in(dir: &Path) -> Result<Status> {
    match fs::read(dir.join("status.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Status::default()),
        Err(e) => Err(e.into()),
    }
}

pub fn configured() -> bool {
    Feed::configured().is_ok()
}

pub fn dev_available() -> bool {
    option_env!("KOVA_UPDATE_URL").is_none() && configured()
}

pub fn run(paths: &KovaPaths, action: Action) -> Result<String> {
    execute(paths, Some(action))
}

// Manual and scheduled operations share the same lock, policy and verifier.
fn execute(paths: &KovaPaths, action: Option<Action>) -> Result<String> {
    if matches!(action, Some(Action::Status)) {
        return Ok(format!(
            "Kova {} | {} | feed configured: {}\n{}",
            env!("CARGO_PKG_VERSION"),
            target(),
            configured(),
            serde_json::to_string_pretty(&status(paths)?)?
        ));
    }
    #[cfg(windows)]
    let root = if matches!(action, Some(Action::Recover)) {
        std::env::current_dir()?
    } else {
        portable::running_root()?
    };
    #[cfg(windows)]
    let dir = paths
        .state_dir
        .join("updates")
        .join(portable::installation_id(&root)?);
    #[cfg(unix)]
    let dir = state_dir(paths)?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    let lock = File::open(&dir)?;
    #[cfg(windows)]
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("update.lock"))?;
    lock.try_lock()
        .map_err(|_| anyhow::anyhow!("Update operation already running"))?;
    #[cfg(windows)]
    {
        if let Some(message) = portable::recover(&dir, &root)? {
            return Ok(message.into());
        }
        if matches!(action, Some(Action::Recover)) {
            return Ok("No pending update in the current folder".into());
        }
    }
    let mut state = status(paths)?;
    let action = match action {
        Some(action) => action,
        None if !state.due(now()) => return Ok(String::new()),
        None if state.mode == Mode::Install => Action::Apply,
        None => Action::Check,
    };
    match action {
        Action::Channel { channel } => {
            ensure!(
                channel == Channel::Release || dev_available(),
                "Dev requires an official Vulkan build"
            );
            state.channel = channel;
            state.last_attempt = 0;
            state.message = format!("{} selected. No checks yet.", channel.name());
            state.save(&dir)?;
            Ok(state.message)
        }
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
            state.message = "Previous version restored. Select Quit Kova and reopen the app.".into();
            state.save(&dir)?;
            Ok(state.message)
        }
        Action::Apply | Action::Check => {
            state.last_attempt = now();
            state.message = "Check started".into();
            state.save(&dir)?;
            let result = check(&dir, matches!(action, Action::Apply), state.channel);
            state.message = match &result {
                Ok(message) => message.clone(),
                Err(e) => format!("Update failed: {e}"),
            };
            state.save(&dir)?;
            result
        }
        Action::Status => unreachable!(),
        #[cfg(windows)]
        Action::Recover => unreachable!(),
    }
}

fn check(dir: &Path, apply: bool, channel: Channel) -> Result<String> {
    #[cfg(windows)]
    install::ensure_current()?;
    let Some(release) = Feed::configured()?.latest(channel)? else {
        return Ok(format!(
            "No {} build published for this platform yet.",
            channel.name()
        ));
    };
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let version = &release.version;
    if version.cmp_precedence(&current).is_lt() {
        return Ok(format!(
            "{} has {version}. Keeping newer Kova {current}.",
            channel.name()
        ));
    }
    if version.cmp_precedence(&current).is_eq() {
        return Ok(format!("Kova {current} is current"));
    }
    if !apply {
        return Ok(format!("Kova {version} is available"));
    }
    let path = install::installed()?;
    let input = feed::download(&release.url, release.size, 600)?;
    #[cfg(target_os = "linux")]
    install::apply(dir, &path, &File::open("/proc/self/exe")?, &release, input)?;
    #[cfg(windows)]
    install::apply(dir, &path, &release, input, backend() == "cuda")?;
    Ok(format!(
        "Installed Kova {version}. Select Quit Kova and reopen the app."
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
    fn changing_channels_preserves_policy_and_clears_old_results() -> Result<()> {
        let old: Status =
            serde_json::from_str(r#"{"mode":"check","last_attempt":42,"message":"old"}"#)?;
        assert_eq!(old.channel, Channel::Release);
        if !dev_available() {
            return Ok(());
        }
        let tmp = tempfile::tempdir()?;
        let mut paths = KovaPaths::resolve();
        paths.state_dir = tmp.path().into();
        let dir = state_dir(&paths)?;
        fs::create_dir_all(&dir)?;
        old.save(&dir)?;
        for channel in [Channel::Dev, Channel::Release] {
            run(&paths, Action::Channel { channel })?;
            let saved = status(&paths)?;
            assert_eq!(saved.channel, channel);
            assert!(saved.mode == Mode::Check && saved.last_attempt == 0);
            assert!(saved.message.contains(channel.name()));
        }
        Ok(())
    }
    #[test]
    fn schedule_is_opt_in_persistent_and_daily() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut paths = KovaPaths::resolve();
        paths.state_dir = tmp.path().into();
        assert!(!status(&paths)?.due(u64::MAX));
        let dir = state_dir(&paths)?;
        fs::create_dir_all(&dir)?;
        for mode in [Mode::Check, Mode::Install] {
            Status {
                channel: Channel::Release,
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
