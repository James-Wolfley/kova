//! Offline migration. Keep the same managed-root lock across snapshot,
//! candidate startup and validation. A published `pending` directory always
//! means restore, even if the current executable link has already changed.
use super::*;
use crate::managed::{ManagedRuntime, lock_root};
use std::sync::Arc;

// Include the whole SQLite directory (WAL and SHM), project, and account state.
// Runtime sockets and temporary files are never copied into the backup.
const STATE: &[&str] = &[
    "home",
    "config",
    "data",
    "state",
    "assistant",
    "cache",
    #[cfg(windows)]
    "roaming",
    #[cfg(windows)]
    "local",
];

struct Locked {
    runtime: PathBuf,
    data: PathBuf,
    install_lock: File,
    data_lock: Arc<File>,
}

#[cfg(windows)]
use crate::windows::plain;

#[cfg(unix)]
fn plain(path: &Path) -> Result<fs::Metadata> {
    Ok(path.symlink_metadata()?)
}

// Bind the complete snapshot (including empty directories) to its prior pin.
// This catches incomplete or damaged backups before removing any live state.
fn fingerprint(root: &Path, binary: &Path) -> Result<Vec<u8>> {
    fn visit(path: &Path, hash: &mut Sha256) -> Result<()> {
        let meta = plain(path)?;
        ensure!(
            meta.is_dir() || meta.is_file(),
            "Invalid managed backup entry"
        );
        let name = path
            .file_name()
            .context("Invalid backup name")?
            .as_encoded_bytes();
        hash.update(name.len().to_le_bytes());
        hash.update(name);
        if meta.is_file() {
            hash.update(b"file");
            hash.update(meta.len().to_le_bytes());
            let mut file = File::open(path)?;
            let mut buf = vec![0; 65536];
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
            }
        } else {
            hash.update(b"dir");
            let mut children = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            children.sort_by_key(|entry| entry.file_name());
            hash.update(children.len().to_le_bytes());
            for child in children {
                visit(&child.path(), hash)?;
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    hash.update(
        binary
            .parent()
            .and_then(Path::file_name)
            .context("Missing version")?
            .as_encoded_bytes(),
    );
    for name in STATE {
        visit(&root.join(name), &mut hash)?;
    }
    Ok(hash.finalize().to_vec())
}

fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    ensure!(plain(src)?.is_dir(), "Expected managed state directory");
    #[cfg(unix)]
    fs::DirBuilder::new().mode(0o700).create(dest)?;
    #[cfg(windows)]
    fs::create_dir(dest)?;
    for entry in src.read_dir()? {
        let entry = entry?;
        let path = entry.path();
        let out = dest.join(entry.file_name());
        let kind = plain(&path)?.file_type();
        if kind.is_dir() {
            copy_tree(&path, &out)?;
        } else {
            ensure!(
                kind.is_file(),
                "Cannot back up links or special files in managed state"
            );
            #[cfg(unix)]
            {
                fs::copy(&path, &out)?;
                File::open(out)?.sync_all()?;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                // Refuse a still-open database. Create the copy with the
                // destination's private inherited ACL and flush a writable handle.
                let mut source = File::options().read(true).share_mode(0).open(&path)?;
                let mut copy = File::create_new(out)?;
                io::copy(&mut source, &mut copy)?;
                copy.sync_all()?;
            }
        }
    }
    #[cfg(unix)]
    File::open(dest)?.sync_all()?;
    Ok(())
}

impl Locked {
    fn open(base: &Path) -> Result<Self> {
        let runtime = base.join("runtime/opencode");
        private_dir(&runtime, false)?;
        #[cfg(unix)]
        ensure!(
            runtime.canonicalize()? == runtime,
            "Expected canonical runtime directory"
        );
        let install_lock = lock_file(&runtime)?;
        install_lock
            .try_lock()
            .context("Managed installer is busy")?;
        let data = base.join("managed");
        let data_lock = Arc::new(lock_root(&data)?);
        Ok(Self {
            runtime,
            data,
            install_lock,
            data_lock,
        })
    }

    fn snapshot(&self, old: &Path) -> Result<()> {
        let stage = tempfile::tempdir_in(&self.runtime)?;
        #[cfg(unix)]
        fs::set_permissions(stage.path(), fs::Permissions::from_mode(0o700))?;
        #[cfg(windows)]
        private_dir(stage.path(), true)?;
        for name in STATE {
            let source = self.data.join(name);
            private_dir(&source, false)?;
            copy_tree(&source, &stage.path().join(name))?;
        }
        let mut checksum = File::create_new(stage.path().join("sha256"))?;
        io::Write::write_all(&mut checksum, &fingerprint(stage.path(), old)?)?;
        checksum.sync_all()?;
        drop(checksum);
        #[cfg(unix)]
        File::open(stage.path())?.sync_all()?;
        switch(&self.runtime, old, "previous")?;
        self.install_lock.sync_all()?;
        publish(stage.path(), &self.runtime.join("pending"))?;
        self.install_lock.sync_all()?;
        Ok(())
    }

    fn recover(&self, pins: &[Release]) -> Result<()> {
        let pending = self.runtime.join("pending");
        match pending.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
            Ok(_) => private_dir(&pending, false)?,
        }
        let prior = selected(&self.runtime, "previous", pins)?;
        let checksum = pending.join("sha256");
        let meta = plain(&checksum)?;
        ensure!(
            meta.is_file()
                && meta.len() == 32
                && fs::read(checksum)? == fingerprint(&pending, &prior)?,
            "Managed backup is damaged or belongs to another version"
        );
        // Keep pending intact until every restored directory is durable.
        // Recovery can restart after interruption at any point in this loop.
        for name in STATE {
            private_dir(&pending.join(name), false)?;
        }
        for name in STATE {
            let dest = self.data.join(name);
            match fs::remove_dir_all(&dest) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
            copy_tree(&pending.join(name), &dest)?;
        }
        self.data_lock.sync_all()?;
        switch(&self.runtime, &prior, "current")?;
        self.install_lock.sync_all()?;
        self.finish()
    }

    fn finish(&self) -> Result<()> {
        let backup = self.runtime.join("backup");
        if backup.try_exists()? {
            private_dir(&backup, false)?;
            fs::remove_dir_all(&backup)?;
        }
        publish(&self.runtime.join("pending"), &backup)?;
        self.install_lock.sync_all()?;
        Ok(())
    }

    async fn launch(&self, path: &Path, pins: &[Release]) -> Result<ManagedRuntime> {
        let version = pins
            .iter()
            .find(|p| self.runtime.join(p.target()) == path)
            .context("Unrecognized managed version")?
            .version;
        ManagedRuntime::start_locked(path, &self.data, self.data_lock.clone(), version).await
    }
}

/// Resume only after resolving an interrupted upgrade. The base is Kova's data directory.
pub async fn start(base: &Path) -> Result<ManagedRuntime> {
    let base = base.to_owned();
    let (locked, binary) = tokio::task::spawn_blocking(move || {
        let locked = Locked::open(&base)?;
        locked.recover(SUPPORTED)?;
        let binary = current(&locked.runtime)?;
        Ok::<_, anyhow::Error>((locked, binary))
    })
    .await??;
    locked.launch(&binary, SUPPORTED).await
}

/// The caller must quiesce the managed Brain and stop its child first.
pub async fn upgrade(
    base: &Path,
    staged: Staged,
    session: Option<&str>,
    history: &[String],
) -> Result<ManagedRuntime> {
    platform()?;
    migrate(base, staged, session, history, &RELEASE, SUPPORTED).await
}

async fn migrate(
    base: &Path,
    staged: Staged,
    session: Option<&str>,
    history: &[String],
    release: &'static Release,
    pins: &'static [Release],
) -> Result<ManagedRuntime> {
    let base = base.to_owned();
    let (locked, binary) = tokio::task::spawn_blocking(move || {
        let locked = Locked::open(&base)?;
        locked.recover(pins)?;
        let old = selected(&locked.runtime, "current", pins)?;
        ensure!(
            old != locked.runtime.join(release.target()),
            "Managed OpenCode is already current"
        );
        let binary = persist(&locked.runtime, staged.0, release)?;
        locked.snapshot(&old)?;
        Ok::<_, anyhow::Error>((locked, binary))
    })
    .await??;
    let result = async {
        let dir = locked.data.join("assistant");
        let directory = dir.to_str().context("Invalid assistant path")?;
        let mut child = locked.launch(&binary, pins).await?;
        let client = child.client();
        let validation = tokio::time::timeout(Duration::from_secs(20), async {
            client.list_projects().await?;
            let sessions = client.list_sessions(Some(directory)).await?;
            ensure!(
                history
                    .iter()
                    .all(|id| sessions.iter().any(|s| &s.id == id)),
                "Managed history missing after migration"
            );
            if let Some(id) = session {
                client.verify_session(id, directory).await?;
            }
            client.list_agents(Some(directory)).await?;
            client.list_models(Some(directory)).await?;
            ensure!(
                child.is_running(),
                "Managed OpenCode exited during validation"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await;
        if !matches!(validation, Ok(Ok(()))) {
            child.shutdown().await;
            anyhow::bail!("Managed OpenCode failed migration validation");
        }
        if let Err(err) = switch(&locked.runtime, &binary, "current")
            .and_then(|_| Ok(locked.install_lock.sync_all()?))
            .and_then(|_| locked.finish())
        {
            child.shutdown().await;
            return Err(err);
        }
        Ok(child)
    }
    .await;
    if result.is_err() {
        tokio::task::spawn_blocking(move || locked.recover(pins)).await??
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &[u8] = b"#!/bin/sh\necho broken > \"$XDG_DATA_HOME/opencode.db\"\nexit 1\n";

    fn fixture() -> Result<(tempfile::TempDir, &'static [Release])> {
        let temp = tempfile::tempdir()?;
        let base = temp.path();
        let root = base.join("runtime/opencode");
        private_dir(&root, true)?;
        const PINS: &[Release] = &[
            Release {
                version: "old",
                bytes: 3,
                sha: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            },
            Release {
                version: "new",
                bytes: SCRIPT.len() as u64,
                sha: "498c192b8274c026f58a84f9c5b51d45a5583c698c79ddf52d6b421cf62dd0a7",
            },
        ];
        let file = tempfile::NamedTempFile::new_in(&root)?;
        fs::write(file.path(), b"abc")?;
        activate(&root, file, &PINS[0], PINS)?;
        for name in STATE {
            private_dir(&base.join("managed").join(name), true)?;
        }
        fs::write(base.join("managed/data/opencode.db"), b"original")?;
        fs::write(base.join("managed/data/opencode.db-wal"), b"wal")?;
        Ok((temp, PINS))
    }

    #[cfg(windows)]
    #[test]
    fn open_database_blocks_snapshot_and_appdata_is_restored() -> Result<()> {
        let _guard = crate::managed::LOCK_TEST.blocking_lock();
        let (temp, pins) = fixture()?;
        let locked = Locked::open(temp.path())?;
        let old = selected(&locked.runtime, "current", pins)?;
        let open = File::open(locked.data.join("data/opencode.db"))?;
        assert!(locked.snapshot(&old).is_err());
        assert!(!locked.runtime.join("pending").exists());
        drop(open);
        let local = locked.data.join("local/settings");
        let roaming = locked.data.join("roaming/settings");
        fs::write(&local, b"local")?;
        fs::write(&roaming, b"roaming")?;
        locked.snapshot(&old)?;
        fs::remove_file(&local)?;
        fs::write(&roaming, b"changed")?;
        locked.recover(pins)?;
        assert_eq!(fs::read(local)?, b"local");
        assert_eq!(fs::read(roaming)?, b"roaming");
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_start_restores_matching_state_and_executable() -> Result<()> {
        let _guard = crate::managed::LOCK_TEST.lock().await;
        let (temp, pins) = fixture()?;
        let base = temp.path();
        let root = base.join("runtime/opencode");
        let staged = tempfile::NamedTempFile::new_in(&root)?;
        fs::write(staged.path(), SCRIPT)?;
        assert!(
            migrate(base, Staged(staged), None, &[], &pins[1], pins)
                .await
                .is_err()
        );
        assert_eq!(
            selected(&root, "current", pins)?,
            root.join(pins[0].target())
        );
        assert_eq!(
            fs::read(base.join("managed/data/opencode.db"))?,
            b"original"
        );
        assert_eq!(fs::read(root.join("backup/data/opencode.db-wal"))?, b"wal");
        assert!(!root.join("pending").exists());
        Ok(())
    }

    #[test]
    fn interrupted_switch_rechecks_previous_and_recovers_offline() -> Result<()> {
        let _guard = crate::managed::LOCK_TEST.blocking_lock();
        let (temp, pins) = fixture()?;
        let base = temp.path();
        let locked = Locked::open(base)?;
        assert!(Locked::open(base).is_err());
        let old = selected(&locked.runtime, "current", pins)?;
        locked.snapshot(&old)?;
        fs::remove_dir_all(locked.data.join("data"))?;
        fs::write(locked.data.join("assistant/new"), b"partial")?;
        switch(
            &locked.runtime,
            &locked.runtime.join(pins[1].target()),
            "current",
        )?;
        drop(locked);
        let restarted = Locked::open(base)?;
        fs::write(&old, b"bad")?;
        assert!(restarted.recover(pins).is_err());
        assert!(restarted.runtime.join("pending").is_dir());
        fs::write(&old, b"abc")?;
        let wal = restarted.runtime.join("pending/data/opencode.db-wal");
        fs::write(&wal, b"bad")?;
        assert!(restarted.recover(pins).is_err());
        assert!(restarted.data.join("assistant/new").exists());
        fs::write(wal, b"wal")?;
        restarted.recover(pins)?;
        restarted.recover(pins)?;
        assert_eq!(selected(&restarted.runtime, "current", pins)?, old);
        assert_eq!(
            fs::read(restarted.data.join("data/opencode.db-wal"))?,
            b"wal"
        );
        assert!(!restarted.data.join("assistant/new").exists());
        Ok(())
    }

    #[test]
    fn completed_switch_does_not_replay_backup() -> Result<()> {
        let _guard = crate::managed::LOCK_TEST.blocking_lock();
        let (temp, pins) = fixture()?;
        let locked = Locked::open(temp.path())?;
        let old = selected(&locked.runtime, "current", pins)?;
        let staged = tempfile::NamedTempFile::new_in(&locked.runtime)?;
        fs::write(staged.path(), SCRIPT)?;
        let new = persist(&locked.runtime, staged, &pins[1])?;
        locked.snapshot(&old)?;
        fs::write(locked.data.join("data/opencode.db"), b"migrated")?;
        switch(&locked.runtime, &new, "current")?;
        locked.finish()?;
        drop(locked);
        let restarted = Locked::open(temp.path())?;
        restarted.recover(pins)?;
        assert_eq!(selected(&restarted.runtime, "current", pins)?, new);
        assert_eq!(
            fs::read(restarted.data.join("data/opencode.db"))?,
            b"migrated"
        );
        assert_eq!(
            fs::read(restarted.runtime.join("backup/data/opencode.db"))?,
            b"original"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn redirected_state_fails_before_switch() -> Result<()> {
        let _guard = crate::managed::LOCK_TEST.blocking_lock();
        let (temp, pins) = fixture()?;
        let locked = Locked::open(temp.path())?;
        let old = selected(&locked.runtime, "current", pins)?;
        symlink(temp.path(), locked.data.join("data/link"))?;
        assert!(locked.snapshot(&old).is_err());
        assert!(!locked.runtime.join("pending").exists());
        assert_eq!(selected(&locked.runtime, "current", pins)?, old);
        Ok(())
    }
}
