use super::feed::{MAX_SIZE, Release};
use anyhow::{Context, Result, ensure};
use ring::digest::{Context as Hash, SHA256};
use std::{
    fs::{self, File, Permissions},
    io::{Read, Write},
    os::unix::fs::{FileExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(super) fn installed() -> Result<PathBuf> {
    let path = destination()?;
    let meta = path.symlink_metadata()?;
    let running = fs::metadata("/proc/self/exe")?;
    ensure!(
        meta.is_file() && (meta.dev(), meta.ino()) == (running.dev(), running.ino()),
        "Run the current ~/.local/bin/kova binary to change the installation"
    );
    Ok(path)
}

fn destination() -> Result<PathBuf> {
    let path = dirs::home_dir()
        .context("No home directory")?
        .join(".local/bin/kova");
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Expected regular ~/.local/bin/kova"
    );
    Ok(path)
}

pub(super) fn recovery_path(dir: &Path) -> Result<PathBuf> {
    let path = destination()?;
    let current = digest(&path)?;
    let previous = receipt(dir, &current)?;
    let running = digest(Path::new("/proc/self/exe"))?;
    ensure!(
        running == current || running == previous,
        "Run the installed or preceding Kova binary"
    );
    Ok(path)
}

fn verify_target(file: &File) -> Result<()> {
    let mut header = [0; 64];
    file.read_exact_at(&mut header, 0)?;
    let machine = match std::env::consts::ARCH {
        "x86_64" => 62,
        "aarch64" => 183,
        _ => anyhow::bail!("Unsupported architecture"),
    };
    ensure!(
        &header[..6] == b"\x7fELF\x02\x01"
            && matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
            && u16::from_le_bytes([header[18], header[19]]) == machine,
        "Expected a native ELF executable"
    );
    Ok(())
}

fn copy_hash(input: impl Read, mut output: impl Write, size: u64) -> Result<String> {
    ensure!((1..=MAX_SIZE).contains(&size), "Invalid file size");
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
    ensure!(total == size, "Binary length mismatch");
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

fn replace(file: NamedTempFile, path: &Path) -> Result<()> {
    file.as_file()
        .set_permissions(Permissions::from_mode(0o755))?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}

// Name the receipt after the replacement so an interrupted update cannot
// destroy the rollback path for the still-installed executable.
pub(super) fn apply(
    dir: &Path,
    path: &Path,
    current: &File,
    release: &Release,
    input: impl Read,
) -> Result<()> {
    let mut stage = NamedTempFile::new_in(path.parent().unwrap())?;
    ensure!(
        copy_hash(input, &mut stage, release.size)? == release.sha256,
        "Binary SHA-256 mismatch"
    );
    verify_target(stage.as_file())?;
    let mut backup = NamedTempFile::new_in(dir)?;
    let previous = copy_hash(current, &mut backup, current.metadata()?.len())?;
    ensure!(previous != release.sha256, "Release has identical binary");
    backup.as_file().sync_all()?;
    backup.persist(dir.join(format!("backup-{previous}")))?;
    super::write_atomic(
        dir,
        &format!("previous-{}", release.sha256),
        previous.as_bytes(),
    )?;
    ensure!(
        super::now() < release.expires,
        "Release expired during download"
    );
    ensure!(digest(path)? == previous, "Installation changed");
    replace(stage, path)?;
    if let Ok(older) = receipt(dir, &previous) {
        let _ = fs::remove_file(dir.join(format!("backup-{older}")));
        let _ = fs::remove_file(dir.join(format!("previous-{previous}")));
    }
    Ok(())
}

fn receipt(dir: &Path, current: &str) -> Result<String> {
    let hash = fs::read_to_string(dir.join(format!("previous-{current}")))
        .context("No rollback for this installation")?;
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid backup record"
    );
    Ok(hash)
}

pub(super) fn rollback(dir: &Path, path: &Path) -> Result<()> {
    let current = digest(path)?;
    let previous = receipt(dir, &current)?;
    let backup = dir.join(format!("backup-{previous}"));
    let file = File::open(&backup)?;
    let mut stage = NamedTempFile::new_in(path.parent().unwrap())?;
    ensure!(
        copy_hash(&file, &mut stage, file.metadata()?.len())? == previous,
        "Backup SHA-256 mismatch"
    );
    ensure!(digest(path)? == current, "Installation changed");
    replace(stage, path)?;
    let _ = fs::remove_file(backup);
    let _ = fs::remove_file(dir.join(format!("previous-{current}")));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tampering_and_failed_updates_leave_install_and_rollback_intact() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let path = dir.join("kova");
        fs::write(&path, "old")?;
        let old = digest(&path)?;
        let mut binary = [0u8; 64];
        binary[..6].copy_from_slice(b"\x7fELF\x02\x01");
        binary[16] = 3;
        binary[18] = if cfg!(target_arch = "x86_64") {
            62
        } else {
            183
        };
        let mut release = Release {
            version: semver::Version::new(1, 0, 0),
            size: 64,
            sha256: copy_hash(binary.as_slice(), std::io::sink(), 64)?,
            url: "https://localhost/".parse()?,
            expires: u64::MAX,
        };
        let running = File::open(&path)?;
        let mut wrong = binary;
        wrong[18] = 0;
        let expected = release.sha256.clone();
        release.sha256 = copy_hash(wrong.as_slice(), std::io::sink(), 64)?;
        assert!(apply(dir, &path, &running, &release, wrong.as_slice()).is_err());
        release.sha256 = expected;
        assert!(apply(dir, &path, &running, &release, wrong.as_slice()).is_err());
        assert_eq!(fs::read(&path)?, b"old");
        apply(dir, &path, &running, &release, binary.as_slice())?;
        assert_ne!(running.metadata()?.ino(), path.metadata()?.ino());
        assert_eq!(path.metadata()?.mode() & 0o777, 0o755);
        for bad in [vec![0; 63], vec![0; 65]] {
            assert!(apply(dir, &path, &running, &release, bad.as_slice()).is_err());
            assert_eq!(fs::read(&path)?, binary);
        }
        let backup = dir.join(format!("backup-{old}"));
        fs::write(&backup, "bad")?;
        assert!(rollback(dir, &path).is_err());
        assert_eq!(fs::read(&path)?, binary);
        fs::write(&backup, "old")?;
        rollback(dir, &path)?;
        assert_eq!(fs::read(&path)?, b"old");
        assert!(rollback(dir, &path).is_err());
        Ok(())
    }
}
