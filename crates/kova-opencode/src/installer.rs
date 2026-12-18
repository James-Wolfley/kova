//! Private, pinned OpenCode runtime for Linux x86-64.
//!
//! `current` and `previous` are relative symlinks. Only compiled-in releases
//! can be selected. Keep the prior pin when adding a compatible upgrade.

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    os::unix::fs::{DirBuilderExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

// GitHub release API: https://api.github.com/repos/anomalyco/opencode/releases/tags/v2.6.0
// The only member, opencode, also matches docs/runtime-probe.md.
const URL: &str =
    "https://github.com/anomalyco/opencode/releases/download/v2.6.0/opencode-linux-x64.tar.gz";
const ARCHIVE_BYTES: u64 = 127_194_263;
const ARCHIVE_SHA: &str = "140fc95561a32f527cd2508b5e4929df080c218d49865e8b87e11676e0d54541";
const RELEASE: Release = Release {
    version: "2.6.0",
    bytes: 268_363_952,
    sha: "ec9508cf530fc83a9b438eac6e2ce150f8684b557a52c94fa5ee535b4baf26b7",
};
const SUPPORTED: &[Release] = &[RELEASE];

struct Release {
    version: &'static str,
    bytes: u64,
    sha: &'static str,
}

impl Release {
    fn target(&self) -> PathBuf {
        Path::new("versions").join(self.version).join("opencode")
    }
}

fn platform() -> Result<()> {
    ensure!(
        cfg!(all(
            target_os = "linux",
            target_arch = "x86_64",
            target_env = "gnu"
        )),
        "managed OpenCode requires Linux x86-64 with glibc"
    );
    Ok(())
}

fn private_dir(path: &Path, create: bool) -> Result<()> {
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
    }
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "expected private directory (0700): {}",
        path.display()
    );
    Ok(())
}

fn verify(file: &mut File, bytes: u64, sha: &str) -> Result<()> {
    ensure!(
        file.metadata()?.len() == bytes,
        "unexpected OpenCode file size"
    );
    file.rewind()?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let actual: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    ensure!(actual == sha, "OpenCode SHA-256 mismatch");
    file.rewind()?;
    Ok(())
}

fn selected(root: &Path, name: &str, pins: &[Release]) -> Result<PathBuf> {
    private_dir(root, false)?;
    let target = fs::read_link(root.join(name))?;
    let pin = pins
        .iter()
        .find(|p| p.target().as_os_str() == target.as_os_str())
        .context("unrecognized OpenCode version link")?;
    private_dir(&root.join("versions"), false)?;
    private_dir(&root.join("versions").join(pin.version), false)?;
    let path = root.join(target);
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o7777 == 0o700,
        "expected private OpenCode executable"
    );
    verify(&mut File::open(&path)?, pin.bytes, pin.sha)?;
    Ok(path)
}

/// Resolve a verified, version-specific path for the supervisor.
pub fn current(root: &Path) -> Result<PathBuf> {
    platform()?;
    selected(root, "current", SUPPORTED).context("verify managed OpenCode runtime")
}

async fn download(root: &Path) -> Result<File> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(600))
        .build()?;
    let mut response = client
        .get(URL)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)?;
    let mut file = tokio::fs::File::from_std(tempfile::tempfile_in(root)?);
    let mut size = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        size += chunk.len() as u64;
        ensure!(size <= ARCHIVE_BYTES, "oversized OpenCode download");
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok(file.into_std().await)
}

fn extract(mut archive: File, out: &mut File) -> Result<()> {
    verify(&mut archive, ARCHIVE_BYTES, ARCHIVE_SHA).context("verify OpenCode archive")?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    let mut entries = tar.entries()?;
    let mut entry = entries.next().context("empty OpenCode archive")??;
    ensure!(
        entry.path()? == Path::new("opencode")
            && entry.header().entry_type().is_file()
            && entry.size() == RELEASE.bytes,
        "unexpected OpenCode archive member"
    );
    io::copy(&mut entry, out)?;
    ensure!(
        entries.next().is_none(),
        "unexpected extra OpenCode archive entry"
    );
    Ok(())
}

fn switch(root: &Path, target: &Path, name: &str) -> Result<()> {
    let stage = tempfile::tempdir_in(root)?;
    let link = stage.path().join(name);
    symlink(target.strip_prefix(root)?, &link)?;
    fs::rename(link, root.join(name))?;
    Ok(())
}

fn activate(
    root: &Path,
    staged: tempfile::NamedTempFile,
    pin: &Release,
    pins: &[Release],
) -> Result<PathBuf> {
    let mut staged = staged;
    verify(staged.as_file_mut(), pin.bytes, pin.sha).context("verify OpenCode executable")?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    staged.as_file().sync_all()?;

    let lock = File::open(root)?;
    lock.lock()?;
    let versions = root.join("versions");
    private_dir(&versions, true)?;
    let dir = versions.join(pin.version);
    private_dir(&dir, true)?;
    let path = dir.join("opencode");
    if let Ok(old) = selected(root, "current", pins) {
        if old == path {
            return Ok(old);
        }
        switch(root, &old, "previous")?;
        lock.sync_all()?;
    }
    drop(staged.persist(&path)?);
    File::open(dir)?.sync_all()?;
    File::open(versions)?.sync_all()?;
    switch(root, &path, "current")?;
    lock.sync_all()?;
    Ok(path)
}

/// Download the official archive or import its raw executable offline.
/// The offline path also accepts the original, unmodified tar.gz.
pub async fn install(root: &Path, source: Option<&Path>) -> Result<PathBuf> {
    platform()?;
    private_dir(root, true)?;
    let mut input = match source {
        Some(path) => {
            ensure!(path.is_file(), "expected a regular OpenCode file");
            File::open(path)?
        }
        None => download(root).await.context("download OpenCode 2.6.0")?,
    };
    let archive = source.is_none() || input.metadata()?.len() == ARCHIVE_BYTES;
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut staged = tempfile::NamedTempFile::new_in(&root)?;
        if archive {
            extract(input, staged.as_file_mut())?;
        } else {
            io::copy(
                &mut input.by_ref().take(RELEASE.bytes + 1),
                staged.as_file_mut(),
            )?;
        }
        activate(&root, staged, &RELEASE, SUPPORTED)
    })
    .await?
}

/// Re-select the last verified executable. The supervisor must stop the
/// child and restore any matching private state backup before restarting.
pub fn rollback(root: &Path) -> Result<PathBuf> {
    platform()?;
    restore(root, SUPPORTED)
}

fn restore(root: &Path, pins: &[Release]) -> Result<PathBuf> {
    private_dir(root, false)?;
    let lock = File::open(root)?;
    lock.lock()?;
    let prior = selected(root, "previous", pins)?;
    switch(root, &prior, "current")?;
    lock.sync_all()?;
    Ok(prior)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PINS: &[Release] = &[
        Release {
            version: "old",
            bytes: 3,
            sha: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        },
        Release {
            version: "new",
            bytes: 3,
            sha: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        },
    ];

    fn stage(root: &Path, bytes: &[u8], pin: usize) -> Result<PathBuf> {
        private_dir(root, true)?;
        let file = tempfile::NamedTempFile::new_in(root)?;
        fs::write(file.path(), bytes)?;
        activate(root, file, &PINS[pin], PINS)
    }

    #[test]
    fn failed_upgrade_preserves_runtime_and_rollback_rechecks_bytes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("runtime");
        let old = stage(root, b"abc", 0)?;
        assert!(stage(root, b"bad", 1).is_err());
        assert_eq!(selected(root, "current", PINS)?, old);
        let new = stage(root, b"abc", 1)?;
        assert_eq!(restore(root, PINS)?, old);
        assert_eq!(selected(root, "current", PINS)?, old);
        stage(root, b"abc", 1)?;
        fs::write(old, b"bad")?;
        assert!(restore(root, PINS).is_err());
        assert_eq!(selected(root, "current", PINS)?, new);
        fs::write(new, b"bad")?;
        assert!(selected(root, "current", PINS).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn rejects_untrusted_import_and_link_escape() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("runtime");
        let fake = temp.path().join("fake");
        fs::write(&fake, b"fake")?;
        assert!(install(root, Some(&fake)).await.is_err());
        assert_eq!(fs::read_dir(root)?.count(), 0);
        symlink(&fake, root.join("current"))?;
        assert!(current(root).is_err());
        symlink(temp.path(), root.join("versions"))?;
        assert!(stage(root, b"abc", 0).is_err());
        assert!(!temp.path().join("old").exists());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "downloads the official 127 MB archive"]
    async fn official_download_and_offline_import() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("download");
        let binary = install(root, None).await?;
        assert_eq!(current(root)?, binary);
        let offline = &temp.path().join("offline");
        let copy = install(offline, Some(&binary)).await?;
        assert_eq!(current(offline)?, copy);
        Ok(())
    }
}
