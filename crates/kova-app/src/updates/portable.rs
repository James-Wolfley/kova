//! Windows portable installs. Never overwrite a mapped image: move it to a
//! private sibling on the same volume, then give the new image its public name.
use super::{copy_hash, digest, feed::Release, now, write_atomic};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const EXE: &str = "kova.exe";
const REQUIRED: [&str; 5] = [
    EXE,
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
    "sherpa-onnx-c-api.dll",
    "sherpa-onnx-cxx-api.dll",
];
const CUDA: [&str; 3] = ["cudart64_", "cublas64_", "cublaslt64_"];
const DOC: &str = "windows.md";
const INSTALLER: &str = "install-tts-engines.py";
const LICENSE: &str = "LICENSE";
const NOTICES: &str = "THIRD-PARTY-NOTICES.txt";
const DATA: [&str; 4] = [DOC, INSTALLER, LICENSE, NOTICES];
type Files = BTreeMap<String, String>;

pub(super) fn backend() -> &'static str {
    if kova_voice::HAS_ORPHEUS_CUDA {
        "cuda"
    } else if kova_voice::HAS_ORPHEUS {
        "vulkan"
    } else {
        "cpu"
    }
}

#[cfg(windows)]
mod running {
    use super::*;
    use std::{os::windows::io::AsRawHandle, sync::OnceLock};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    // A panel or daemon can outlive an update. GetModuleFileName keeps
    // returning the original path even after the loaded image was renamed.
    static IMAGE: OnceLock<(u32, u32, u32)> = OnceLock::new();

    fn identity(path: &Path) -> Result<(u32, u32, u32)> {
        let file = File::open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file remains open and info is writable for the entire call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }

    pub fn remember_executable() {
        if let Ok(id) = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|path| identity(&path))
        {
            let _ = IMAGE.set(id);
        }
    }

    pub(crate) fn ensure_current() -> Result<()> {
        ensure!(
            IMAGE.get() == Some(&identity(&std::env::current_exe()?)?),
            "Restart Kova and its service before checking for updates"
        );
        Ok(())
    }

    pub(crate) fn running_root() -> Result<PathBuf> {
        Ok(std::env::current_exe()?
            .parent()
            .context("Missing installation directory")?
            .to_owned())
    }

    fn destination() -> Result<PathBuf> {
        let path = std::env::current_exe()?;
        ensure!(
            path.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(EXE)),
            "Run the portable kova.exe"
        );
        let root = path.parent().context("Missing installation directory")?;
        tempfile::tempdir_in(root).context("Kova needs a writable installation folder")?;
        Ok(root.to_owned())
    }

    pub(crate) fn installed() -> Result<PathBuf> {
        ensure_current()?;
        let root = destination()?;
        inventory(&root, backend() == "cuda")?;
        Ok(root)
    }

    pub(crate) fn recovery_path(dir: &Path) -> Result<PathBuf> {
        let root = destination()?;
        let record = receipt(dir, &root)?;
        // The still-open panel must be able to undo an update even if the
        // replacement cannot start on this machine.
        ensure!(
            ensure_current().is_ok()
                || IMAGE.get() == Some(&identity(&root.join(record.folder).join(EXE))?),
            "Run the installed or preceding Kova executable"
        );
        Ok(root)
    }
}
#[cfg(windows)]
pub use running::remember_executable;
#[cfg(windows)]
pub(super) use running::{ensure_current, installed, recovery_path, running_root};

// Resolve the directory only. During a swap kova.exe may have no public name.
pub(super) fn installation_id(root: &Path) -> Result<String> {
    let path = root.canonicalize()?.join(EXE);
    let bytes = path.as_os_str().as_encoded_bytes();
    copy_hash(bytes, std::io::sink(), bytes.len() as u64)
}

fn cuda_slot(name: &str) -> Option<usize> {
    CUDA.iter().position(|prefix| {
        name.strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(".dll"))
            .is_some_and(|s| (1..=4).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn package_name(name: &str) -> String {
    for text in [LICENSE, NOTICES] {
        if name.eq_ignore_ascii_case(text) {
            return text.to_owned();
        }
    }
    name.to_ascii_lowercase()
}

fn valid_name(name: &str, cuda: bool) -> bool {
    REQUIRED.contains(&name) || DATA.contains(&name) || (cuda && cuda_slot(name).is_some())
}

// Keep these limits in sync with scripts/cross/package.py. Older installations
// may lack either file, but entries present in a swap must always be bounded.
fn check_notice_size(name: &str, size: u64) -> Result<()> {
    let max = match name {
        LICENSE => 64 << 10,
        NOTICES => 16 << 20,
        _ => return Ok(()),
    };
    ensure!((1..=max).contains(&size), "Invalid notice size: {name}");
    Ok(())
}

fn validate(files: &Files, cuda: bool) -> Result<()> {
    ensure!(
        REQUIRED.iter().all(|name| files.contains_key(*name))
            && files.keys().all(|name| valid_name(name, cuda)),
        "Incomplete or unexpected Windows package"
    );
    if cuda {
        for i in 0..CUDA.len() {
            ensure!(
                files.keys().filter(|s| cuda_slot(s) == Some(i)).count() == 1,
                "Expected one DLL per CUDA runtime"
            );
        }
    }
    Ok(())
}

fn plain(path: &Path, directory: bool) -> Result<()> {
    let meta = path.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        ensure!(
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Unexpected reparse point"
        );
    }
    ensure!(
        if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        },
        "Unexpected file type: {}",
        path.display()
    );
    Ok(())
}

fn inventory(root: &Path, cuda: bool) -> Result<Files> {
    let files = scan(root, cuda)?;
    validate(&files, cuda)?;
    Ok(files)
}

fn scan(root: &Path, cuda: bool) -> Result<Files> {
    plain(root, true)?;
    let mut files = Files::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = package_name(&entry.file_name().to_string_lossy());
        if valid_name(&name, cuda) {
            plain(&entry.path(), false)?;
            check_notice_size(&name, entry.metadata()?.len())?;
            ensure!(
                files.insert(name, digest(&entry.path())?).is_none(),
                "Duplicate package file"
            );
        }
    }
    Ok(files)
}

fn verify_pe(file: &mut File, dll: bool) -> Result<()> {
    file.rewind()?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    ensure!(&dos[..2] == b"MZ", "Expected Windows image");
    file.seek(SeekFrom::Start(
        u32::from_le_bytes(dos[60..].try_into()?) as u64
    ))?;
    let mut pe = [0; 26];
    file.read_exact(&mut pe)?;
    ensure!(
        &pe[..6] == b"PE\0\0\x64\x86"
            && pe[22] & 2 != 0
            && (pe[23] & 0x20 != 0) == dll
            && pe[24..] == [0x0b, 2],
        "Expected Windows x64 executable or DLL"
    );
    Ok(())
}

fn unpack(input: impl Read, release: &Release, stage: &Path, cuda: bool) -> Result<Files> {
    let mut zip = tempfile::tempfile_in(stage)?;
    ensure!(
        copy_hash(input, &mut zip, release.size)? == release.sha256,
        "ZIP SHA-256 mismatch"
    );
    zip.rewind()?;
    let mut archive = zip::ZipArchive::new(zip)?;
    ensure!(
        archive.len() <= REQUIRED.len() + CUDA.len() + DATA.len(),
        "Too many ZIP entries"
    );
    archive.validate_header_consistency()?;
    let mut files = Files::new();
    let mut remaining = 2_u64 << 30;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = package_name(std::str::from_utf8(entry.name_raw())?);
        ensure!(
            valid_name(&name, cuda)
                && entry.is_file()
                && entry
                    .unix_mode()
                    .is_none_or(|m| matches!(m & 0o170000, 0 | 0o100000)),
            "Unexpected ZIP entry"
        );
        let size = entry.size();
        check_notice_size(&name, size)?;
        remaining = remaining
            .checked_sub(size)
            .context("Oversized Windows package")?;
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(stage.join(&name))?;
        let hash = copy_hash(&mut entry, &mut file, size)?;
        file.sync_all()?;
        if !DATA.contains(&name.as_str()) {
            verify_pe(&mut file, name != EXE)?;
        }
        files.insert(name, hash);
    }
    validate(&files, cuda)?;
    Ok(files)
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    folder: String,
    previous: Files,
    current: Files,
}

fn receipt(dir: &Path, root: &Path) -> Result<Receipt> {
    let hash = digest(&root.join(EXE))?;
    let record: Receipt = serde_json::from_slice(
        &fs::read(dir.join(format!("previous-{hash}")))
            .context("No rollback for this installation")?,
    )?;
    ensure!(
        folder_name(&record.folder, ".kova-backup-"),
        "Invalid backup folder"
    );
    ensure!(
        record.current.get(EXE) == Some(&hash),
        "Invalid backup record"
    );
    Ok(record)
}

fn folder_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

const JOURNAL: &str = "swap.json";

// A single flushed record suffices: each atomic rename advances one position
// through this deterministic sequence. Recovery walks that same sequence back.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    source: String,
    backup: String,
    old: Files,
    new: Files,
    cuda: bool,
}

impl Journal {
    fn check(&self) -> Result<()> {
        ensure!(
            (folder_name(&self.source, ".kova-stage-")
                && folder_name(&self.backup, ".kova-backup-"))
                || (folder_name(&self.source, ".kova-backup-")
                    && folder_name(&self.backup, ".kova-retired-")),
            "Invalid update recovery folders"
        );
        validate(&self.old, self.cuda)?;
        validate(&self.new, self.cuda)?;
        ensure!(self.old[EXE] != self.new[EXE], "Ambiguous recovery images");
        Ok(())
    }

    fn save(&self, dir: &Path) -> Result<()> {
        self.check()?;
        ensure!(
            !dir.join(JOURNAL).try_exists()?,
            "An interrupted update needs recovery"
        );
        write_atomic(dir, JOURNAL, &serde_json::to_vec(self)?)
    }
}

type Move = (PathBuf, PathBuf);

// The executable disappears first and returns last, so a new launch cannot
// load a partially replaced set of DLLs. Keep the original files on any error.
fn plan(root: &Path, from: &Path, old: &Files, new: &Files, backup: &Path) -> Vec<Move> {
    std::iter::once(EXE)
        .chain(old.keys().map(String::as_str).filter(|&n| n != EXE))
        .map(|n| (root.join(n), backup.join(n)))
        .chain(
            new.keys()
                .map(String::as_str)
                .filter(|&n| n != EXE)
                .chain([EXE])
                .map(|n| (from.join(n), root.join(n))),
        )
        .collect()
}

fn undo(moves: &[Move]) -> Result<()> {
    // Stop at the first blocked move so a later retry still sees a valid prefix.
    for (src, dst) in moves.iter().rev() {
        move_file(dst, src).context("Recovery interrupted. Close Kova and retry update recover")?;
    }
    Ok(())
}

fn swap(dir: &Path, root: &Path, journal: &Journal) -> Result<()> {
    journal.save(dir)?;
    let moves = plan(
        root,
        &root.join(&journal.source),
        &journal.old,
        &journal.new,
        &root.join(&journal.backup),
    );
    for (i, (src, dst)) in moves.iter().enumerate() {
        if let Err(error) = move_file(src, dst) {
            undo(&moves[..i])?;
            fs::remove_file(dir.join(JOURNAL))?;
            return Err(error)
                .context("Could not replace Kova files. Original installation restored");
        }
    }
    fs::remove_file(dir.join(JOURNAL))
        .context("Swap completed. Run update recover to finish cleanup")?;
    Ok(())
}

pub(super) fn recover(dir: &Path, root: &Path) -> Result<Option<&'static str>> {
    let path = dir.join(JOURNAL);
    if !path.try_exists()? {
        return Ok(None);
    }
    plain(&path, false)?;
    ensure!(path.metadata()?.len() <= 16384, "Oversized recovery record");
    let journal: Journal = serde_json::from_slice(&fs::read(&path)?)?;
    journal.check()?;
    let from = root.join(&journal.source);
    let backup = root.join(&journal.backup);
    let moves = plan(root, &from, &journal.old, &journal.new, &backup);
    let mut observed = BTreeMap::new();
    for folder in [root, &from, &backup] {
        for (name, hash) in scan(folder, journal.cuda)? {
            observed.insert(folder.join(name), hash);
        }
    }
    let mut expected = BTreeMap::new();
    for (folder, files) in [(root, &journal.old), (from.as_path(), &journal.new)] {
        for (name, hash) in files {
            expected.insert(folder.join(name), hash.clone());
        }
    }
    // Check all paths and digests before changing anything, including files
    // which may be identical in both releases or absent in one of them.
    let mut count = 0;
    while expected != observed {
        let (src, dst) = moves
            .get(count)
            .context("Recovery files changed. Preserve the installation for manual repair")?;
        let hash = expected.remove(src).context("Invalid recovery sequence")?;
        expected.insert(dst.clone(), hash);
        count += 1;
    }
    let committed = count == moves.len();
    if !committed {
        undo(&moves[..count])?;
    }
    // Leave the journal retryable until the opt-out has also been persisted.
    let message = if committed {
        "Verified the completed swap. Daily updates disabled. Restart Kova and its service."
    } else {
        "Restored the installation from before the interrupted swap. Daily updates disabled. Restart Kova and its service."
    };
    let mut state = super::status_in(dir)?;
    state.mode = super::Mode::Off;
    state.message = message.into();
    state.save(dir)?;
    fs::remove_file(path)?;
    let rollback = journal.backup.starts_with(".kova-retired-");
    if committed == rollback {
        // Completed rollback or cancelled install. Only discard verified files
        // in the temporary directory that no longer holds the active backup.
        let (folder, files) = if committed {
            (&backup, &journal.old)
        } else {
            (&from, &journal.new)
        };
        let _ = fs::remove_file(dir.join(format!("previous-{}", files[EXE])));
        for name in files.keys() {
            let _ = fs::remove_file(folder.join(name));
        }
        let _ = fs::remove_dir(folder);
    }
    let _ = fs::remove_dir(if committed { &from } else { &backup });
    Ok(Some(message))
}

fn move_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        // SAFETY: both buffers are NUL-terminated and valid through the call.
        // MoveFileW refuses to replace an unexpected destination.
        if unsafe { MoveFileW(wide(src).as_ptr(), wide(dst).as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    fs::rename(src, dst)
}

pub(super) fn apply(
    dir: &Path,
    root: &Path,
    release: &Release,
    input: impl Read,
    cuda: bool,
) -> Result<()> {
    let stage = tempfile::Builder::new()
        .prefix(".kova-stage-")
        .tempdir_in(root)?;
    let current = unpack(input, release, stage.path(), cuda)?;
    ensure!(
        inventory(stage.path(), cuda)? == current,
        "Staged package changed"
    );
    let previous = inventory(root, cuda)?;
    ensure!(
        current[EXE] != previous[EXE],
        "Release has identical executable"
    );
    let older = receipt(dir, root).ok();
    let backup = tempfile::Builder::new()
        .prefix(".kova-backup-")
        .tempdir_in(root)?;
    let record = Receipt {
        folder: backup
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        previous,
        current,
    };
    let name = format!("previous-{}", record.current[EXE]);
    write_atomic(dir, &name, &serde_json::to_vec(&record)?)?;
    ensure!(now() < release.expires, "Release expired during download");
    #[cfg(windows)]
    ensure_current()?;
    let journal = Journal {
        source: stage
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        backup: record.folder.clone(),
        old: record.previous.clone(),
        new: record.current.clone(),
        cuda,
    };
    let backup = backup.keep();
    if let Err(error) = swap(dir, root, &journal) {
        if dir.join(JOURNAL).try_exists().unwrap_or(true) {
            let _ = stage.keep();
        } else {
            let _ = fs::remove_dir(&backup);
            let _ = fs::remove_file(dir.join(name));
        }
        return Err(error);
    }
    if let Some(old) = older {
        let folder = root.join(old.folder);
        if inventory(&folder, cuda).is_ok_and(|v| v == old.previous) {
            for name in old.previous.keys() {
                let _ = fs::remove_file(folder.join(name));
            }
            let _ = fs::remove_dir(folder);
        }
        let _ = fs::remove_file(dir.join(format!("previous-{}", record.previous[EXE])));
    }
    Ok(())
}

pub(super) fn rollback(dir: &Path, root: &Path) -> Result<()> {
    restore(dir, root, backend() == "cuda")
}

fn restore(dir: &Path, root: &Path, cuda: bool) -> Result<()> {
    let record = receipt(dir, root)?;
    let folder = root.join(&record.folder);
    ensure!(
        inventory(root, cuda)? == record.current,
        "Installation changed"
    );
    ensure!(
        inventory(&folder, cuda)? == record.previous,
        "Backup changed"
    );
    let retired = tempfile::Builder::new()
        .prefix(".kova-retired-")
        .tempdir_in(root)?
        .keep();
    let journal = Journal {
        source: record.folder.clone(),
        backup: retired.file_name().unwrap().to_string_lossy().into_owned(),
        old: record.current.clone(),
        new: record.previous.clone(),
        cuda,
    };
    if let Err(error) = swap(dir, root, &journal) {
        if !dir.join(JOURNAL).try_exists().unwrap_or(true) {
            let _ = fs::remove_dir(&retired);
        }
        return Err(error);
    }
    let _ = fs::remove_dir(folder);
    let _ = fs::remove_file(dir.join(format!("previous-{}", record.current[EXE])));
    for name in record.current.keys() {
        let _ = fs::remove_file(retired.join(name));
    }
    let _ = fs::remove_dir(retired);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn image(name: &str, version: u8) -> Vec<u8> {
        let mut bytes = vec![0; 96];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[60] = 64;
        bytes[64..70].copy_from_slice(b"PE\0\0\x64\x86");
        bytes[86] = 2;
        bytes[87] = if name == EXE { 0 } else { 0x20 };
        bytes[88..90].copy_from_slice(&[0x0b, 2]);
        bytes[95] = version;
        bytes
    }

    fn package(names: &[&str], version: u8) -> Result<(Release, Vec<u8>)> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for name in names {
            zip.start_file(*name, SimpleFileOptions::default())?;
            if DATA.contains(name) {
                zip.write_all(b"optional data\n")?;
            } else {
                zip.write_all(&image(name, version))?;
            }
        }
        let data = zip.finish()?.into_inner();
        let size = data.len() as u64;
        Ok((
            Release {
                version: semver::Version::new(1, 0, 0),
                size,
                sha256: copy_hash(&data[..], std::io::sink(), size)?,
                url: "https://localhost/".parse()?,
                expires: u64::MAX,
            },
            data,
        ))
    }

    #[test]
    fn reject_unexpected_entries_and_wrong_images() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        for name in [
            "../kova.exe",
            "dir\\kova.exe",
            "D:evil",
            "kova.exe:stream",
            "KOVA.EXE",
            "other.dll",
            "cudart64_12.dll",
        ] {
            let mut names = REQUIRED.to_vec();
            names.push(name);
            let (release, zip) = package(&names, 1)?;
            let stage = tempfile::tempdir_in(tmp.path())?;
            assert!(
                unpack(&zip[..], &release, stage.path(), false).is_err(),
                "{name}"
            );
        }
        assert!(!tmp.path().join(EXE).exists());
        let (release, zip) = package(&REQUIRED, 1)?;
        assert!(unpack(&zip[..], &release, tmp.path(), true).is_err());
        let mut exe = File::open(tmp.path().join(EXE))?;
        assert!(verify_pe(&mut exe, true).is_err());
        let mut arm = image(EXE, 1);
        arm[68] = 0;
        fs::write(tmp.path().join("wrong"), arm)?;
        assert!(verify_pe(&mut File::open(tmp.path().join("wrong"))?, false).is_err());
        Ok(())
    }

    #[test]
    fn notice_limits_apply_to_installed_files_and_packages() -> Result<()> {
        let root = tempfile::tempdir()?;
        for (name, max) in [(LICENSE, 64 << 10), (NOTICES, 16 << 20)] {
            assert_eq!(package_name(&name.to_ascii_lowercase()), name);
            assert!(check_notice_size(name, 0).is_err());
            check_notice_size(name, max)?;
            let path = root.path().join(name);
            File::create(&path)?.set_len(max + 1)?;
            assert!(scan(root.path(), false).is_err());
            fs::remove_file(path)?;
        }
        Ok(())
    }

    #[test]
    fn apply_rollback_and_integrity_checks_cover_the_whole_package() -> Result<()> {
        #[cfg(windows)]
        remember_executable();
        for cuda in [false, true] {
            let app = tempfile::tempdir()?;
            let state = tempfile::tempdir()?;
            let (root, dir) = (app.path(), state.path());
            let mut names = REQUIRED.to_vec();
            if cuda {
                names.extend(["cudart64_12.dll", "cublas64_12.dll", "cublaslt64_12.dll"]);
            }
            for name in &names {
                fs::write(root.join(name), image(name, 0))?;
            }
            if cuda {
                for name in [LICENSE, NOTICES] {
                    fs::write(root.join(name), "old text")?;
                }
            }
            fs::write(root.join("user.txt"), "user")?;
            let old = inventory(root, cuda)?;
            if cuda {
                names[5] = "cudart64_13.dll";
            }
            names.extend(DATA);
            let (mut release, zip) = package(&names, 1)?;
            let mut bad = zip.clone();
            bad[0] ^= 1;
            for input in [&bad[..], &zip[1..]] {
                assert!(apply(dir, root, &release, input, cuda).is_err());
                assert_eq!(inventory(root, cuda)?, old);
            }
            release.expires = 1;
            assert!(apply(dir, root, &release, &zip[..], cuda).is_err());
            assert_eq!(inventory(root, cuda)?, old);
            release.expires = u64::MAX;
            apply(dir, root, &release, &zip[..], cuda)?;
            let record = receipt(dir, root)?;
            assert_eq!(inventory(root, cuda)?, record.current);
            for name in DATA {
                assert_eq!(fs::read(root.join(name))?, b"optional data\n");
                fs::write(root.join(name), b"tampered")?;
                assert!(restore(dir, root, cuda).is_err());
                fs::write(root.join(name), b"optional data\n")?;
            }
            if cuda {
                for name in [LICENSE, NOTICES] {
                    let backup = root.join(&record.folder).join(name);
                    fs::write(&backup, "tampered")?;
                    assert!(restore(dir, root, cuda).is_err());
                    fs::write(backup, "old text")?;
                }
            }
            let dll = REQUIRED[1];
            let backup = root.join(record.folder).join(dll);
            fs::write(&backup, "bad")?;
            assert!(restore(dir, root, cuda).is_err());
            assert_eq!(inventory(root, cuda)?, record.current);
            fs::write(backup, image(dll, 0))?;
            fs::write(root.join(dll), "changed")?;
            assert!(restore(dir, root, cuda).is_err());
            fs::write(root.join(dll), image(dll, 1))?;
            if cuda == (backend() == "cuda") {
                rollback(dir, root)?;
            } else {
                restore(dir, root, cuda)?;
            }
            assert_eq!(inventory(root, cuda)?, old);
            assert!(!root.join(INSTALLER).exists());
            assert_eq!(fs::read(root.join("user.txt"))?, b"user");
            assert!(restore(dir, root, cuda).is_err());
        }
        Ok(())
    }

    #[test]
    fn modified_receipt_cannot_redirect_rollback() -> Result<()> {
        #[cfg(windows)]
        remember_executable();
        let app = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let (root, dir) = (app.path(), state.path());
        for name in REQUIRED {
            fs::write(root.join(name), image(name, 0))?;
        }
        for version in 1..=2 {
            let (release, zip) = package(&REQUIRED, version)?;
            apply(dir, root, &release, &zip[..], false)?;
        }
        let mut record = receipt(dir, root)?;
        let name = format!("previous-{}", record.current[EXE]);
        let original = record.folder.clone();
        record.folder = ".kova-backup-../../other".into();
        write_atomic(dir, &name, &serde_json::to_vec(&record)?)?;
        assert!(restore(dir, root, false).is_err());
        assert_eq!(inventory(root, false)?, record.current);
        record.folder = original;
        write_atomic(dir, &name, &serde_json::to_vec(&record)?)?;
        restore(dir, root, false)?;
        assert_eq!(fs::read(root.join(EXE))?, image(EXE, 1));
        assert!(restore(dir, root, false).is_err());
        Ok(())
    }

    fn fixture(root: &Path, rollback: bool) -> Result<Journal> {
        let (source, backup) = if rollback {
            (".kova-backup-test", ".kova-retired-test")
        } else {
            (".kova-stage-test", ".kova-backup-test")
        };
        let stage = root.join(source);
        fs::create_dir(&stage)?;
        fs::create_dir(root.join(backup))?;
        for name in REQUIRED {
            fs::write(root.join(name), image(name, 0))?;
            fs::write(stage.join(name), image(name, u8::from(name == EXE)))?;
        }
        for name in DATA {
            fs::write(if rollback { root } else { &stage }.join(name), "data")?;
        }
        fs::write(root.join("user.txt"), "untouched")?;
        Ok(Journal {
            source: source.into(),
            backup: backup.into(),
            old: inventory(root, false)?,
            new: inventory(&stage, false)?,
            cuda: false,
        })
    }

    #[test]
    fn every_interruption_point_recovers_install_and_rollback() -> Result<()> {
        for rollback in [false, true] {
            for count in 0..=REQUIRED.len() * 2 + DATA.len() {
                let app = tempfile::tempdir()?;
                let state = tempfile::tempdir()?;
                let root = app.path();
                let dir = state.path().join(installation_id(root)?);
                fs::create_dir(&dir)?;
                let journal = fixture(root, rollback)?;
                super::super::Status {
                    mode: super::super::Mode::Install,
                    ..Default::default()
                }
                .save(&dir)?;
                journal.save(&dir)?;
                let from = root.join(&journal.source);
                let backup = root.join(&journal.backup);
                let moves = plan(root, &from, &journal.old, &journal.new, &backup);
                for (src, dst) in &moves[..count] {
                    move_file(src, dst)?;
                }
                assert_eq!(root.join(EXE).exists(), count == 0 || count == moves.len());
                // The rescue copy can locate the same state without kova.exe.
                let rescue = state.path().join(installation_id(root)?);
                assert!(recover(&rescue, root)?.is_some());
                assert!(super::super::status_in(&dir)?.mode == super::super::Mode::Off);
                let committed = count == moves.len();
                assert_eq!(
                    &inventory(root, false)?,
                    if committed {
                        &journal.new
                    } else {
                        &journal.old
                    }
                );
                if committed != rollback {
                    let saved = if rollback { &from } else { &backup };
                    assert_eq!(
                        &inventory(saved, false)?,
                        if rollback { &journal.new } else { &journal.old }
                    );
                }
                assert_eq!(fs::read(root.join("user.txt"))?, b"untouched");
                assert!(recover(&dir, root)?.is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn recovery_refuses_tampered_files_and_unsafe_journals() -> Result<()> {
        let app = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let (root, dir) = (app.path(), state.path());
        let mut journal = fixture(root, false)?;
        journal.save(dir)?;
        let saved = root.join(&journal.backup).join(EXE);
        move_file(&root.join(EXE), &saved)?;
        fs::write(&saved, b"changed")?;
        assert!(recover(dir, root).is_err());
        assert!(!root.join(EXE).exists());
        fs::write(&saved, image(EXE, 0))?;
        journal.source = ".kova-stage-../other".into();
        write_atomic(dir, JOURNAL, &serde_json::to_vec(&journal)?)?;
        assert!(recover(dir, root).is_err());
        assert!(!root.join(EXE).exists());
        assert!(dir.join(JOURNAL).is_file());
        Ok(())
    }

    #[test]
    fn recovery_can_resume_after_undo_and_before_status_save() -> Result<()> {
        let app = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let (root, dir) = (app.path(), state.path());
        let journal = fixture(root, false)?;
        journal.save(dir)?;
        move_file(&root.join(EXE), &root.join(&journal.backup).join(EXE))?;
        fs::create_dir(dir.join("status.json"))?;
        assert!(recover(dir, root).is_err());
        assert_eq!(inventory(root, false)?, journal.old);
        assert!(dir.join(JOURNAL).is_file());
        fs::remove_dir(dir.join("status.json"))?;
        assert!(recover(dir, root)?.is_some());
        assert_eq!(inventory(root, false)?, journal.old);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn recovery_does_not_follow_a_redirected_backup() -> Result<()> {
        let app = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let (root, dir) = (app.path(), state.path());
        let journal = fixture(root, true)?;
        journal.save(dir)?;
        let backup = root.join(&journal.backup);
        move_file(&root.join(EXE), &backup.join(EXE))?;
        fs::rename(&backup, root.join("elsewhere"))?;
        std::os::unix::fs::symlink(root.join("elsewhere"), &backup)?;
        assert!(recover(dir, root).is_err());
        assert!(!root.join(EXE).exists());
        assert!(dir.join(JOURNAL).is_file());
        Ok(())
    }

    #[test]
    fn failed_final_rename_restores_every_file() -> Result<()> {
        let app = tempfile::tempdir()?;
        let state = tempfile::tempdir()?;
        let (root, dir) = (app.path(), state.path());
        let journal = fixture(root, false)?;
        fs::remove_file(root.join(&journal.source).join(EXE))?;
        assert!(swap(dir, root, &journal).is_err());
        assert_eq!(inventory(root, false)?, journal.old);
        assert_eq!(fs::read_dir(root.join(&journal.backup))?.count(), 0);
        assert!(!dir.join(JOURNAL).exists());
        Ok(())
    }
}
