#![cfg_attr(windows, windows_subsystem = "windows")]

//! Tiny Windows bootstrap for the single-file Kova download.
//!
//! The signed update ZIP is appended to this executable with a small footer.
//! A normal launch extracts the allowlisted flat package to a private unique
//! temporary directory, starts kova.exe with KOVA_SETUP_SOURCE pointing at
//! this executable, waits for it, and removes the temporary directory.
//!
//! When the sibling KovaData folder has the portable marker and its app image,
//! the stub starts that image directly without a wrapper process (GUI) or
//! waits for it and returns its exit code (CLI). If the portable app folder is
//! entirely absent after a Keep Data uninstall, the stub behaves like a normal
//! first run so the UI can reuse the retained portable profile.

use std::{
    collections::HashSet,
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

const PACKAGE_FILES: [&str; 8] = [
    "kova.exe",
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
    "sherpa-onnx-c-api.dll",
    "sherpa-onnx-cxx-api.dll",
    "LICENSE",
    "THIRD-PARTY-NOTICES.txt",
    "windows.md",
];
const REQUIRED_FILES: [&str; 5] = [
    "kova.exe",
    "onnxruntime.dll",
    "onnxruntime_providers_shared.dll",
    "sherpa-onnx-c-api.dll",
    "sherpa-onnx-cxx-api.dll",
];
const PORTABLE_MARKER: &[u8] = b"Kova v1\n";
const FOOTER_MAGIC: &[u8; 8] = b"KOVASET1";
const FOOTER_SIZE: u64 = 24;
const MAX_TAIL_SCAN: u64 = 1024 * 1024;
const MAX_PACKAGE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
const LICENSE_LIMIT: u64 = 64 * 1024;
const NOTICES_LIMIT: u64 = 16 * 1024 * 1024;

fn main() {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let gui = args.is_empty();
    #[cfg(windows)]
    if !gui {
        attach_parent_console();
    }
    match run(&args) {
        Ok(code) => std::process::exit(code),
        Err(message) => {
            report_error(&message, gui);
            std::process::exit(1);
        }
    }
}

fn run(args: &[OsString]) -> Result<i32, String> {
    let exe = env::current_exe().map_err(|error| {
        format!("Kova could not locate its own executable to start setup: {error}")
    })?;
    let exe = absolute_path(&exe)?;
    let parent = exe
        .parent()
        .ok_or_else(|| "Kova could not locate the folder containing its executable.".to_owned())?;

    match portable_state(parent)? {
        PortableState::Launch(app) => launch_portable(&app, args),
        PortableState::Install => run_embedded(&exe, args),
    }
}

enum PortableState {
    Launch(PathBuf),
    Install,
}

fn plain_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let redirected = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let redirected = meta.is_symlink();
    if redirected {
        return Err(io::Error::other("Portable Kova cannot follow links or junctions"));
    }
    Ok(meta)
}

fn portable_state(parent: &Path) -> Result<PortableState, String> {
    let data_dir = parent.join("KovaData");
    let marker = data_dir.join("portable");
    for path in [&data_dir, &marker] {
        match plain_metadata(path) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(PortableState::Install),
            Err(err) => return Err(format!("Could not check {}: {err}", path.display())),
        }
    }
    let marked = match fs::read(&marker) {
        Ok(bytes) => bytes == PORTABLE_MARKER,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(format!(
                "Kova could not read its portable marker at {}: {error}",
                marker.display()
            ));
        }
    };
    if !marked {
        return Ok(PortableState::Install);
    }

    let app_dir = data_dir.join("app");
    match plain_metadata(&app_dir) {
        Ok(metadata) if metadata.is_dir() => {
            let app = app_dir.join("kova.exe");
            match plain_metadata(&app) {
                Ok(metadata) if metadata.is_file() => Ok(PortableState::Launch(app)),
                Ok(_) => Err(format!(
                    "Kova's portable app file {} is not a regular executable. Restore the portable app files or download Kova again.",
                    app.display()
                )),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Err(format!(
                    "Kova's portable app folder is present but {} is missing. Restore the portable app files or download Kova again.",
                    app.display()
                )),
                Err(error) => Err(format!(
                    "Kova could not check its portable app file at {}: {error}",
                    app.display()
                )),
            }
        }
        Ok(_) => Err(format!(
            "Kova's portable app folder {} is not a folder. Restore the portable app files or download Kova again.",
            app_dir.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Keep Data uninstall removes KovaData/app but leaves the marker
            // and profile. Treat the next launch as a reinstall.
            Ok(PortableState::Install)
        }
        Err(error) => Err(format!(
            "Kova could not check its portable app folder at {}: {error}",
            app_dir.display()
        )),
    }
}

fn launch_portable(app: &Path, args: &[OsString]) -> Result<i32, String> {
    let mut command = Command::new(app);
    command.args(args);
    command.env_remove("KOVA_SETUP_SOURCE");
    command.stdin(Stdio::inherit());
    command.stdout(Stdio::inherit());
    command.stderr(Stdio::inherit());
    if args.is_empty() {
        // Explorer launches must not leave a bootstrap parent behind for the
        // lifetime of the portable GUI.
        command.spawn().map_err(|error| {
            format!(
                "Kova could not start its portable app at {}: {error}",
                app.display()
            )
        })?;
        Ok(0)
    } else {
        let status = command.status().map_err(|error| {
            format!(
                "Kova could not start its portable app at {}: {error}",
                app.display()
            )
        })?;
        Ok(status.code().unwrap_or(1))
    }
}

fn run_embedded(exe: &Path, args: &[OsString]) -> Result<i32, String> {
    let (file, payload) = locate_payload(exe)?;
    let temp = tempfile::Builder::new()
        .prefix("kova-setup-")
        .tempdir()
        .map_err(|error| format!("Kova could not create a temporary folder: {error}"))?;

    let outcome = (|| -> Result<i32, String> {
        extract_payload(file, payload, temp.path())?;
        let child = temp.path().join("kova.exe");
        let mut command = Command::new(&child);
        command.args(args);
        command.env("KOVA_SETUP_SOURCE", exe);
        command.stdin(Stdio::inherit());
        command.stdout(Stdio::inherit());
        command.stderr(Stdio::inherit());
        let status = command.status().map_err(|error| {
            format!(
                "Kova could not start setup from {}: {error}",
                child.display()
            )
        })?;
        Ok(status.code().unwrap_or(1))
    })();

    let cleanup = cleanup_temp(&temp);
    match (outcome, cleanup) {
        (Err(error), _) => Err(error),
        (Ok(code), Ok(())) => Ok(code),
        (Ok(_), Err(error)) => Err(error),
    }
}

fn cleanup_temp(temp: &tempfile::TempDir) -> Result<(), String> {
    let path = temp.path();
    let mut last = None;
    for attempt in 0..20 {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                last = Some(error);
                if attempt < 19 {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    Err(format!(
        "Kova could not clean its temporary files at {}: {}",
        path.display(),
        last.map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_owned())
    ))
}

fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_owned())
    } else {
        Ok(env::current_dir()
            .map_err(|error| format!("Kova could not resolve its working folder: {error}"))?
            .join(path))
    }
}

#[derive(Clone, Copy)]
struct Payload {
    offset: u64,
    size: u64,
}

fn locate_payload(exe: &Path) -> Result<(File, Payload), String> {
    let mut file = File::open(exe)
        .map_err(|error| format!("Kova could not open its own executable: {error}"))?;
    let file_len = file
        .metadata()
        .map_err(|error| format!("Kova could not inspect its own executable: {error}"))?
        .len();
    if file_len < FOOTER_SIZE {
        return Err(damaged_package());
    }
    let scan = file_len.min(MAX_TAIL_SCAN);
    let scan_start = file_len - scan;
    file.seek(SeekFrom::Start(scan_start))
        .map_err(|error| format!("Kova could not read its embedded package: {error}"))?;
    let mut tail = vec![0u8; scan as usize];
    file.read_exact(&mut tail)
        .map_err(|error| format!("Kova could not read its embedded package: {error}"))?;

    let footer_size = FOOTER_SIZE as usize;
    let mut candidate = tail.len() - footer_size;
    loop {
        if tail[candidate..candidate + 8] == FOOTER_MAGIC[..] {
            let offset = u64::from_le_bytes(
                tail[candidate + 8..candidate + 16]
                    .try_into()
                    .expect("footer offset width"),
            );
            let size = u64::from_le_bytes(
                tail[candidate + 16..candidate + 24]
                    .try_into()
                    .expect("footer size width"),
            );
            let footer_pos = scan_start + candidate as u64;
            if size >= 22 && offset < footer_pos && offset.checked_add(size) == Some(footer_pos) {
                return Ok((file, Payload { offset, size }));
            }
        }
        if candidate == 0 {
            break;
        }
        candidate -= 1;
    }
    Err(damaged_package())
}

fn damaged_package() -> String {
    "Kova's embedded setup files are missing or damaged. Download Kova again.".to_owned()
}

struct PayloadReader {
    file: File,
    start: u64,
    len: u64,
    pos: u64,
}

impl PayloadReader {
    fn new(mut file: File, payload: Payload) -> Result<Self, String> {
        file.seek(SeekFrom::Start(payload.offset))
            .map_err(|error| format!("Kova could not read its embedded package: {error}"))?;
        Ok(Self {
            file,
            start: payload.offset,
            len: payload.size,
            pos: 0,
        })
    }
}

impl Read for PayloadReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let remaining = self.len - self.pos;
        let max = usize::try_from(remaining)
            .map(|remaining| remaining.min(buf.len()))
            .unwrap_or(buf.len());
        let read = self.file.read(&mut buf[..max])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "embedded package ended unexpectedly",
            ));
        }
        self.pos += read as u64;
        Ok(read)
    }
}

impl Seek for PayloadReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(pos) => i128::from(pos),
            SeekFrom::End(delta) => i128::from(self.len) + i128::from(delta),
            SeekFrom::Current(delta) => i128::from(self.pos) + i128::from(delta),
        };
        if target < 0 || target > i128::from(self.len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek outside embedded package",
            ));
        }
        let target = target as u64;
        self.file.seek(SeekFrom::Start(self.start + target))?;
        self.pos = target;
        Ok(target)
    }
}

fn extract_payload(file: File, payload: Payload, dir: &Path) -> Result<(), String> {
    let reader = PayloadReader::new(file, payload)?;
    let mut archive =
        zip::ZipArchive::new(reader).map_err(|error| format!("{} ({error})", damaged_package()))?;
    archive
        .validate_header_consistency()
        .map_err(|error| format!("{} ({error})", damaged_package()))?;
    if archive.len() > PACKAGE_FILES.len() {
        return Err(damaged_package());
    }

    let mut seen = HashSet::new();
    let mut total = 0u64;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("{} ({error})", damaged_package()))?;
        let raw = std::str::from_utf8(entry.name_raw()).map_err(|_| damaged_package())?;
        let name = canonical_package_name(raw).ok_or_else(damaged_package)?;
        if !entry.is_file() {
            return Err(damaged_package());
        }
        if let Some(mode) = entry.unix_mode() {
            if !matches!(mode & 0o170000, 0 | 0o100000) {
                return Err(damaged_package());
            }
        }
        if !seen.insert(name) {
            return Err(damaged_package());
        }
        let size = entry.size();
        if size == 0 || size > package_file_limit(name) {
            return Err(damaged_package());
        }
        total = total.checked_add(size).ok_or_else(damaged_package)?;
        if total > MAX_PACKAGE_SIZE {
            return Err(damaged_package());
        }

        let path = dir.join(name);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| {
                format!(
                    "Kova could not extract {} to {}: {error}",
                    name,
                    path.display()
                )
            })?;
        let mut written = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = entry
                .read(&mut buffer)
                .map_err(|error| format!("{} ({error})", damaged_package()))?;
            if read == 0 {
                break;
            }
            written = written
                .checked_add(read as u64)
                .ok_or_else(damaged_package)?;
            if written > size {
                return Err(damaged_package());
            }
            output
                .write_all(&buffer[..read])
                .map_err(|error| format!("Kova could not extract {}: {error}", name))?;
        }
        if written != size {
            return Err(damaged_package());
        }
        output
            .flush()
            .map_err(|error| format!("Kova could not extract {}: {error}", name))?;
    }

    if REQUIRED_FILES.iter().any(|name| !seen.contains(name)) {
        return Err(damaged_package());
    }
    Ok(())
}

fn canonical_package_name(raw: &str) -> Option<&'static str> {
    if raw.is_empty() || raw == "." || raw == ".." || raw.contains(['/', '\\', ':', '\0']) {
        return None;
    }
    match raw.to_ascii_lowercase().as_str() {
        "kova.exe" => Some("kova.exe"),
        "onnxruntime.dll" => Some("onnxruntime.dll"),
        "onnxruntime_providers_shared.dll" => Some("onnxruntime_providers_shared.dll"),
        "sherpa-onnx-c-api.dll" => Some("sherpa-onnx-c-api.dll"),
        "sherpa-onnx-cxx-api.dll" => Some("sherpa-onnx-cxx-api.dll"),
        "license" => Some("LICENSE"),
        "third-party-notices.txt" => Some("THIRD-PARTY-NOTICES.txt"),
        "windows.md" => Some("windows.md"),
        _ => None,
    }
}

fn package_file_limit(name: &str) -> u64 {
    match name {
        "LICENSE" => LICENSE_LIMIT,
        "THIRD-PARTY-NOTICES.txt" => NOTICES_LIMIT,
        _ => MAX_PACKAGE_SIZE,
    }
}

#[cfg(windows)]
fn attach_parent_console() {
    unsafe {
        if windows::GetStdHandle(windows::STD_OUTPUT_HANDLE).is_null() {
            windows::AttachConsole(windows::ATTACH_PARENT_PROCESS);
        }
    }
}

fn report_error(message: &str, gui: bool) {
    #[cfg(windows)]
    if gui {
        let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
        let caption: Vec<u16> = "Kova".encode_utf16().chain([0]).collect();
        // SAFETY: both strings are NUL-terminated UTF-16 buffers that remain
        // alive for the duration of the call.
        unsafe {
            windows::MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                windows::MB_ICONERROR,
            );
        }
        return;
    }
    #[cfg(not(windows))]
    let _ = gui;
    let _ = writeln!(io::stderr(), "Kova: {message}");
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;

    pub const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    pub const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    pub const MB_ICONERROR: u32 = 0x0000_0010;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetStdHandle(nstdhandle: u32) -> *mut c_void;
        pub fn AttachConsole(dwprocessid: u32) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn MessageBoxW(
            hwnd: *mut c_void,
            lptext: *const u16,
            lpcaption: *const u16,
            utype: u32,
        ) -> i32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zip::{ZipWriter, write::SimpleFileOptions};

    const TEST_FILES: [(&str, &[u8]); 5] = [
        ("kova.exe", b"MZtest"),
        ("onnxruntime.dll", b"ort"),
        ("onnxruntime_providers_shared.dll", b"ortshared"),
        ("sherpa-onnx-c-api.dll", b"sherpac"),
        ("sherpa-onnx-cxx-api.dll", b"sherpacxx"),
    ];

    fn package(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn embedded(entries: &[(&str, &[u8])]) -> (tempfile::TempDir, PathBuf) {
        let zip = package(entries);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kova-windows-x64.exe");
        let offset = 6u64;
        let mut bytes = b"MZstub".to_vec();
        bytes.extend_from_slice(&zip);
        let footer_pos = bytes.len() as u64;
        bytes.extend_from_slice(FOOTER_MAGIC);
        bytes.extend_from_slice(&offset.to_le_bytes());
        bytes.extend_from_slice(&(footer_pos - offset).to_le_bytes());
        fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    #[test]
    fn extracts_flat_allowlisted_package() {
        let (_source, exe) = embedded(&TEST_FILES);
        let (file, payload) = locate_payload(&exe).unwrap();
        let out = tempfile::tempdir().unwrap();
        extract_payload(file, payload, out.path()).unwrap();
        for (name, expected) in TEST_FILES {
            assert_eq!(fs::read(out.path().join(name)).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_missing_or_unexpected_members() {
        let (_source, exe) = embedded(&TEST_FILES[..4]);
        let (file, payload) = locate_payload(&exe).unwrap();
        let out = tempfile::tempdir().unwrap();
        assert!(extract_payload(file, payload, out.path()).is_err());

        let mut entries = TEST_FILES.to_vec();
        entries.push(("extra.exe", b"no"));
        let (_source, exe) = embedded(&entries);
        let (file, payload) = locate_payload(&exe).unwrap();
        let out = tempfile::tempdir().unwrap();
        assert!(extract_payload(file, payload, out.path()).is_err());

        let mut nested = TEST_FILES.to_vec();
        nested[0] = ("../kova.exe", b"MZtest");
        let (_source, exe) = embedded(&nested);
        let (file, payload) = locate_payload(&exe).unwrap();
        let out = tempfile::tempdir().unwrap();
        assert!(extract_payload(file, payload, out.path()).is_err());
    }

    #[test]
    fn rejects_missing_or_corrupt_footer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bare.exe");
        fs::write(&path, b"MZstub").unwrap();
        assert!(locate_payload(&path).is_err());

        let (_source, exe) = embedded(&TEST_FILES);
        let mut bytes = fs::read(&exe).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&exe, bytes).unwrap();
        assert!(locate_payload(&exe).is_err());
    }

    #[test]
    fn portable_state_handles_launch_missing_and_reinstall() {
        let root = tempfile::tempdir().unwrap();
        assert!(matches!(
            portable_state(root.path()).unwrap(),
            PortableState::Install
        ));

        let data = root.path().join("KovaData");
        fs::create_dir_all(data.join("app")).unwrap();
        fs::write(data.join("portable"), PORTABLE_MARKER).unwrap();
        let error = portable_state(root.path()).err().unwrap();
        assert!(error.contains("missing"), "{error}");

        fs::write(data.join("app/kova.exe"), b"MZ").unwrap();
        match portable_state(root.path()).unwrap() {
            PortableState::Launch(app) => assert_eq!(app, data.join("app/kova.exe")),
            PortableState::Install => panic!("expected portable launch"),
        }

        fs::remove_dir_all(data.join("app")).unwrap();
        assert!(matches!(
            portable_state(root.path()).unwrap(),
            PortableState::Install
        ));

        fs::write(data.join("portable"), b"wrong").unwrap();
        assert!(matches!(
            portable_state(root.path()).unwrap(),
            PortableState::Install
        ));
    }

    #[test]
    fn package_names_are_flat_and_case_normalized() {
        assert_eq!(canonical_package_name("kova.exe"), Some("kova.exe"));
        assert_eq!(canonical_package_name("LICENSE"), Some("LICENSE"));
        assert_eq!(
            canonical_package_name("third-party-notices.txt"),
            Some("THIRD-PARTY-NOTICES.txt")
        );
        for name in [
            "",
            ".",
            "..",
            "../kova.exe",
            "a/kova.exe",
            "a\\kova.exe",
            "C:kova.exe",
            "extra.exe",
        ] {
            assert_eq!(canonical_package_name(name), None, "{name}");
        }
    }
}
