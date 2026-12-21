//! Private, pinned OpenCode runtime for Linux and Windows x86-64.
//!
//! `current` and `previous` are relative symlinks on Linux and small files
//! on Windows (no developer mode or elevation required). Only compiled-in releases
//! can be selected. Keep the prior pin when adding a compatible upgrade.

#[cfg(windows)]
use crate::windows::{lock_file, private_dir};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

mod migration;
pub use migration::{start, upgrade};

// GitHub release API: https://api.github.com/repos/anomalyco/opencode/releases/tags/v2.6.0
#[cfg(unix)]
mod linux {
    use super::*;
    pub(super) const EXE: &str = "opencode";
    // The only member, opencode, also matches docs/runtime-probe.md.
    pub(super) const URL: &str =
        "https://github.com/anomalyco/opencode/releases/download/v2.6.0/opencode-linux-x64.tar.gz";
    pub(super) const ARCHIVE_BYTES: u64 = 127_194_263;
    pub(super) const ARCHIVE_SHA: &str =
        "140fc95561a32f527cd2508b5e4929df080c218d49865e8b87e11676e0d54541";
    pub(super) const RELEASE: Release = Release {
        version: crate::compatibility::RECOMMENDED,
        bytes: 268_363_952,
        sha: "ec9508cf530fc83a9b438eac6e2ce150f8684b557a52c94fa5ee535b4baf26b7",
    };
}
#[cfg(unix)]
use linux::*;

pub const DOWNLOAD_BYTES: u64 = ARCHIVE_BYTES;
pub const DOWNLOAD_URL: &str = URL;
#[cfg(any(windows, test))]
mod win {
    use super::*;
    pub(super) const EXE: &str = "opencode.exe";
    // The baseline build works with and without AVX2.
    pub(super) const URL: &str = "https://github.com/anomalyco/opencode/releases/download/v2.6.0/opencode-windows-x64-baseline.zip";
    pub(super) const ARCHIVE_BYTES: u64 = 128_683_237;
    pub(super) const ARCHIVE_SHA: &str =
        "fa590f1aedf22c427ad7a537ceded2dfa94f486e0a588a0007d25662f607e76c";
    pub(super) const RELEASE: Release = Release {
        version: crate::compatibility::RECOMMENDED,
        bytes: 270_463_880,
        sha: "12fa72336c5db7e9d560c1da86ce176cc16f66016d0f79168c7d2f9aece7906d",
    };

    pub(super) fn extract(mut archive: File, out: &mut File) -> Result<()> {
        verify(&mut archive, ARCHIVE_BYTES, ARCHIVE_SHA).context("verify OpenCode archive")?;
        let mut zip = zip::ZipArchive::new(archive)?;
        ensure!(zip.len() == 1, "unexpected OpenCode archive entries");
        let entry = zip.by_index(0)?;
        ensure!(
            entry.name()? == EXE && entry.is_file() && entry.size() == RELEASE.bytes,
            "unexpected OpenCode archive member"
        );
        io::copy(&mut entry.take(RELEASE.bytes + 1), out)?;
        Ok(())
    }
}
#[cfg(windows)]
use win::*;
const SUPPORTED: &[Release] = &[RELEASE];

struct Release {
    version: &'static str,
    bytes: u64,
    sha: &'static str,
}

impl Release {
    fn target(&self) -> PathBuf {
        Path::new("versions").join(self.version).join(EXE)
    }
}

fn platform() -> Result<()> {
    #[cfg(windows)]
    {
        ensure!(
            cfg!(target_arch = "x86_64"),
            "managed OpenCode requires Windows x64"
        );
        #[cfg(target_arch = "x86_64")]
        ensure!(
            std::is_x86_feature_detected!("sse4.2") && std::is_x86_feature_detected!("popcnt"),
            "OpenCode requires SSE4.2 and POPCNT"
        );
    }
    #[cfg(unix)]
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

#[cfg(unix)]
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

fn marker_target(root: &Path, name: &str) -> Result<PathBuf> {
    private_dir(root, false)?;
    #[cfg(unix)]
    let target = fs::read_link(root.join(name))?;
    #[cfg(windows)]
    let target = {
        let marker = root.join(name);
        let meta = crate::windows::plain(&marker)?;
        ensure!(
            meta.is_file() && meta.len() < 128,
            "Invalid OpenCode version marker"
        );
        PathBuf::from(fs::read_to_string(marker)?)
    };
    Ok(target)
}

fn selected(root: &Path, name: &str, pins: &[Release]) -> Result<PathBuf> {
    let target = marker_target(root, name)?;
    let pin = pins
        .iter()
        .find(|p| p.target().as_os_str() == target.as_os_str())
        .context("unrecognized OpenCode version link")?;
    private_dir(&root.join("versions"), false)?;
    private_dir(&root.join("versions").join(pin.version), false)?;
    let path = root.join(target);
    #[cfg(windows)]
    ensure!(
        crate::windows::plain(&path)?.is_file(),
        "Invalid OpenCode executable"
    );
    #[cfg(unix)]
    let meta = path.symlink_metadata()?;
    #[cfg(unix)]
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

pub fn upgrade_available(root: &Path) -> bool {
    marker_target(root, "current").is_ok_and(|path| {
        path != RELEASE.target() && SUPPORTED.iter().any(|pin| path == pin.target())
    })
}

async fn download(root: &Path, progress: impl Fn(u64)) -> Result<File> {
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
        progress(size);
    }
    file.flush().await?;
    Ok(file.into_std().await)
}

#[cfg(unix)]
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

#[cfg(unix)]
fn lock_file(root: &Path) -> Result<File> {
    Ok(File::open(root)?)
}

#[cfg(windows)]
fn publish(source: &Path, target: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let source = wide(source);
    let target = wide(target);
    // SAFETY: the paths are NUL-terminated, live throughout the synchronous
    // call and reside under the same private runtime directory.
    let ok = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(unix)]
fn publish(source: &Path, target: &Path) -> Result<()> {
    Ok(fs::rename(source, target)?)
}

#[cfg(windows)]
fn switch(root: &Path, target: &Path, name: &str) -> Result<()> {
    use std::io::Write;
    let stage = tempfile::tempdir_in(root)?;
    let path = stage.path().join(name);
    let mut marker = File::create_new(&path)?;
    marker.write_all(target.strip_prefix(root)?.as_os_str().as_encoded_bytes())?;
    marker.sync_all()?;
    drop(marker);
    publish(&path, &root.join(name))
}

#[cfg(unix)]
fn switch(root: &Path, target: &Path, name: &str) -> Result<()> {
    let stage = tempfile::tempdir_in(root)?;
    let link = stage.path().join(name);
    symlink(target.strip_prefix(root)?, &link)?;
    fs::rename(link, root.join(name))?;
    Ok(())
}

fn persist(root: &Path, staged: tempfile::NamedTempFile, pin: &Release) -> Result<PathBuf> {
    let mut staged = staged;
    verify(staged.as_file_mut(), pin.bytes, pin.sha).context("verify OpenCode executable")?;
    #[cfg(unix)]
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    staged.as_file().sync_all()?;

    let versions = root.join("versions");
    private_dir(&versions, true)?;
    let dir = versions.join(pin.version);
    private_dir(&dir, true)?;
    let path = dir.join(EXE);
    drop(staged.persist(&path)?);
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
        File::open(versions)?.sync_all()?;
        File::open(root)?.sync_all()?;
    }
    Ok(path)
}

fn activate(
    root: &Path,
    staged: tempfile::NamedTempFile,
    pin: &Release,
    pins: &[Release],
) -> Result<PathBuf> {
    let lock = lock_file(root)?;
    lock.try_lock()?;
    ensure!(
        !root.join("pending").try_exists()?,
        "Managed migration needs recovery"
    );
    // A damaged or missing marker is repairable only for an unambiguous install.
    if marker_target(root, "current").ok().as_ref() != Some(&pin.target()) {
        let versions = root.join("versions");
        if versions.try_exists()? {
            private_dir(&versions, false)?;
            for entry in versions.read_dir()? {
                ensure!(
                    entry?.file_name() == pin.version,
                    "Use managed upgrade to change OpenCode versions"
                );
            }
        }
    } else if let Ok(current) = selected(root, "current", pins) {
        return Ok(current);
    }
    let path = persist(root, staged, pin)?;
    switch(root, &path, "current")?;
    lock.sync_all()?;
    Ok(path)
}

/// Download the official archive or import its raw executable offline.
/// The offline path also accepts the original, unmodified tar.gz or ZIP.
pub async fn install(root: &Path, source: Option<&Path>) -> Result<PathBuf> {
    install_with_progress(root, source, |_| {}).await
}

pub async fn install_with_progress(root: &Path, source: Option<&Path>, progress: impl Fn(u64)) -> Result<PathBuf> {
    let staged = stage_with_progress(root, source, progress).await?;
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || activate(&root, staged.0, &RELEASE, SUPPORTED)).await?
}

pub struct Staged(tempfile::NamedTempFile);

pub async fn stage_release(root: &Path, source: Option<&Path>) -> Result<Staged> {
    stage_with_progress(root, source, |_| {}).await
}

async fn stage_with_progress(root: &Path, source: Option<&Path>, progress: impl Fn(u64)) -> Result<Staged> {
    platform()?;
    private_dir(root, true)?;
    let mut input = match source {
        Some(path) => {
            ensure!(path.is_file(), "expected a regular OpenCode file");
            File::open(path)?
        }
        None => download(root, progress).await.context("download managed OpenCode")?,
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
        verify(staged.as_file_mut(), RELEASE.bytes, RELEASE.sha)
            .context("verify OpenCode executable")?;
        Ok(Staged(staged))
    })
    .await?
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
    fn reinstall_repairs_tampered_binary_and_marker() -> Result<()> {
        let _guard = crate::managed::LOCK_TEST.blocking_lock();
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("runtime");
        let path = stage(&root, b"abc", 1)?;
        fs::write(&path, b"bad")?;
        assert!(selected(&root, "current", PINS).is_err());
        assert_eq!(stage(&root, b"abc", 1)?, path);
        fs::remove_file(root.join("current"))?;
        fs::write(root.join("current"), "../unknown")?;
        assert!(selected(&root, "current", PINS).is_err());
        stage(&root, b"abc", 1)?;
        assert_eq!(selected(&root, "current", PINS)?, path);
        Ok(())
    }

    #[test]
    fn install_cannot_bypass_migration() -> Result<()> {
        let _guard = crate::managed::LOCK_TEST.blocking_lock();
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("runtime");
        let old = stage(root, b"abc", 0)?;
        assert!(stage(root, b"bad", 1).is_err());
        assert_eq!(selected(root, "current", PINS)?, old);
        assert!(stage(root, b"abc", 1).is_err());
        assert_eq!(selected(root, "current", PINS)?, old);
        fs::write(old, b"bad")?;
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
        #[cfg(unix)]
        symlink(&fake, root.join("current"))?;
        #[cfg(windows)]
        fs::write(root.join("current"), r"..\fake")?;
        assert!(current(root).is_err());
        #[cfg(unix)]
        symlink(temp.path(), root.join("versions"))?;
        #[cfg(windows)]
        fs::write(root.join("versions"), b"invalid")?;
        assert!(stage(root, b"abc", 0).is_err());
        assert!(!temp.path().join("old").exists());
        Ok(())
    }

    #[test]
    #[ignore = "set KOVA_TEST_WINDOWS_ZIP to the official Windows x64 baseline ZIP"]
    fn verified_windows_archive() -> Result<()> {
        assert!(win::URL.ends_with("opencode-windows-x64-baseline.zip"));
        let input = File::open(std::env::var_os("KOVA_TEST_WINDOWS_ZIP").unwrap())?;
        let mut output = tempfile::tempfile()?;
        win::extract(input, &mut output)?;
        verify(&mut output, win::RELEASE.bytes, win::RELEASE.sha)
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
