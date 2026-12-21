//! Bounded ZIP export for operational diagnostics or an explicit recording.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
const MAX_PAIRS: usize = 200;
const MAX_TOTAL: u64 = 180 * 1024 * 1024;
const MAX_TIMELINE: u64 = 32 * 1024 * 1024;
const MAX_DIR_ENTRIES: usize = 4096;
const MAX_OMISSIONS: usize = 256;
/// Write a new ZIP at `destination` with `timeline.json`, newest valid
/// wake-replay pairs from this session only, and `omissions.json`.
/// Returns `(clips, omissions)`. Existing destinations are refused.
pub fn export(destination: &Path, root: &Path, timeline: &str) -> Result<(usize, usize)> {
    #[derive(Deserialize)]
    struct Header {
        session: u64,
    }
    ensure!(timeline.len() as u64 <= MAX_TIMELINE, "timeline exceeds 32 MiB limit");
    let Header { session } = serde_json::from_str(timeline)?;
    ensure!(
        session != 0 && root.file_name().and_then(|n| n.to_str()) == Some(session.to_string().as_str()),
        "recording and timeline sessions differ"
    );
    write_archive(destination, Some((root, session)), timeline)
}

/// No recording path is resolved or inspected in this mode.
pub fn export_diagnostics(destination: &Path, timeline: &str) -> Result<(usize, usize)> {
    ensure!(timeline.len() as u64 <= MAX_TIMELINE, "timeline exceeds 32 MiB limit");
    let checked = crate::support_report::checked_diagnostics(timeline)
        .context("invalid diagnostics timeline")?;
    write_archive(destination, None, &checked)
}

fn write_archive(
    destination: &Path,
    recording: Option<(&Path, u64)>,
    timeline: &str,
) -> Result<(usize, usize)> {
    ensure!(
        timeline.len() as u64 <= MAX_TIMELINE,
        "timeline exceeds 32 MiB limit"
    );
    let parent = prepare_destination(destination)?;
    let mut omissions = Omissions::default();
    let (pairs, session) = match recording {
        Some((root, session)) => (scan_pairs(&locate_wake_dir(root)?, &mut omissions)?, session),
        None => (BTreeMap::new(), 0),
    };
    let mut temp = tempfile::Builder::new()
        .prefix(".kova-support-")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    let mut clips = 0usize;
    let mut used = timeline.len() as u64;
    {
        let mut zip = zip::ZipWriter::new(temp.as_file_mut());
        write_entry(
            &mut zip,
            "timeline.json",
            timeline.as_bytes(),
            zip::CompressionMethod::Deflated,
        )?;
        for (id, files) in pairs.into_iter().rev() {
            if clips >= MAX_PAIRS {
                omissions.add(format!("wake-replay/{id}"), "clip count limit reached");
                continue;
            }
            let Some((wav_path, json_path)) = files.wav.zip(files.json) else {
                omissions.add(
                    format!("wake-replay/{id}"),
                    "incomplete wake-replay clip pair",
                );
                continue;
            };
            let left = MAX_TOTAL.saturating_sub(used);
            let wav = match read_file(&wav_path, left, Kind::Wav, session) {
                Ok(bytes) => bytes,
                Err(reason) => {
                    omissions.add(format!("wake-replay/{id}.wav"), reason);
                    continue;
                }
            };
            let json = match read_file(&json_path, left - wav.len() as u64, Kind::Json, session) {
                Ok(bytes) => bytes,
                Err(reason) => {
                    omissions.add(format!("wake-replay/{id}.json"), reason);
                    continue;
                }
            };
            used += (wav.len() + json.len()) as u64;
            write_entry(
                &mut zip,
                &format!("wake-replay/{id}.wav"),
                &wav,
                zip::CompressionMethod::Stored,
            )?;
            write_entry(
                &mut zip,
                &format!("wake-replay/{id}.json"),
                &json,
                zip::CompressionMethod::Deflated,
            )?;
            clips += 1;
        }
        let manifest = omissions.manifest()?;
        write_entry(
            &mut zip,
            "omissions.json",
            &manifest,
            zip::CompressionMethod::Deflated,
        )?;
        zip.finish()?.sync_all()?;
    }
    temp.persist_noclobber(destination).map_err(|err| {
        let msg = if err.error.kind() == ErrorKind::AlreadyExists {
            "destination already exists"
        } else {
            "could not save support archive"
        };
        anyhow::anyhow!("{msg}: {}", err.error)
    })?;
    Ok((clips, omissions.total))
}
fn write_entry(
    zip: &mut zip::ZipWriter<&mut File>,
    name: &str,
    bytes: &[u8],
    method: zip::CompressionMethod,
) -> Result<()> {
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(method)
        .unix_permissions(0o600);
    zip.start_file(name, opts)?;
    zip.write_all(bytes)?;
    Ok(())
}
fn prepare_destination(destination: &Path) -> Result<&Path> {
    ensure!(
        destination.file_name().is_some(),
        "destination has no file name"
    );
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    ensure!(
        fs::metadata(parent).is_ok_and(|m| m.is_dir()),
        "destination folder is not a directory"
    );
    match fs::symlink_metadata(destination) {
        Ok(_) => bail!("destination already exists"),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(parent),
        Err(err) => Err(err.into()),
    }
}
fn locate_wake_dir(root: &Path) -> Result<PathBuf> {
    let support = root.parent().context("support root has no parent")?;
    ensure!(
        support.file_name().and_then(|n| n.to_str()) == Some("support"),
        "root must be state_dir/support/<session_id>"
    );
    let state = support
        .parent()
        .context("support directory has no state_dir parent")?;
    for path in [root, support, state] {
        match fs::symlink_metadata(path) {
            Ok(m) if is_link_or_reparse(&m) => {
                bail!("support path contains a symlink or reparse point")
            }
            Ok(m) if !m.is_dir() => bail!("support path component is not a directory"),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("could not inspect support path"),
        }
    }
    Ok(root.join("wake-replay"))
}
#[derive(Clone, Copy)]
enum Kind {
    Wav,
    Json,
}
#[derive(Default)]
struct ClipFiles {
    wav: Option<PathBuf>,
    json: Option<PathBuf>,
}
#[derive(Default)]
struct Omissions {
    items: Vec<(String, &'static str)>,
    total: usize,
}
impl Omissions {
    fn add(&mut self, path: impl Into<String>, reason: &'static str) {
        self.total += 1;
        if self.items.len() < MAX_OMISSIONS {
            self.items.push((path.into(), reason));
        }
    }
    fn manifest(&self) -> Result<Vec<u8>> {
        let items: Vec<_> = self
            .items
            .iter()
            .map(|(p, r)| serde_json::json!({"path": p, "reason": r}))
            .collect();
        let value = serde_json::json!({
            "version": 1, "omissions_total": self.total,
            "omissions_truncated": self.total > self.items.len(), "omissions": items
        });
        Ok(serde_json::to_vec(&value)?)
    }
}
fn scan_pairs(wake_dir: &Path, omissions: &mut Omissions) -> Result<BTreeMap<u64, ClipFiles>> {
    let meta = match fs::symlink_metadata(wake_dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(_) => {
            omissions.add("wake-replay", "directory could not be inspected");
            return Ok(BTreeMap::new());
        }
    };
    if is_link_or_reparse(&meta) {
        omissions.add("wake-replay", "symlink or reparse point");
        return Ok(BTreeMap::new());
    }
    if !meta.is_dir() {
        omissions.add("wake-replay", "not a regular directory");
        return Ok(BTreeMap::new());
    }
    let mut entries = match fs::read_dir(wake_dir) {
        Ok(entries) => entries,
        Err(_) => {
            omissions.add("wake-replay", "directory could not be read");
            return Ok(BTreeMap::new());
        }
    };
    let mut files = BTreeMap::new();
    for scanned in 0..=MAX_DIR_ENTRIES {
        let Some(next) = entries.next() else {
            break;
        };
        if scanned == MAX_DIR_ENTRIES {
            omissions.add("wake-replay", "directory entry limit reached");
            break;
        }
        let Ok(entry) = next else {
            omissions.add("wake-replay", "directory entry could not be read");
            continue;
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            omissions.add("wake-replay/<non-utf8>", "unsupported file name");
            continue;
        };
        let Some((id, kind)) = parse_clip_name(name) else {
            omissions.add("wake-replay", "unrecognized wake-replay entry");
            continue;
        };
        let slot = files.entry(id).or_insert_with(ClipFiles::default);
        if matches!(kind, Kind::Wav) {
            slot.wav = Some(wake_dir.join(name));
        } else {
            slot.json = Some(wake_dir.join(name));
        }
    }
    Ok(files)
}
fn parse_clip_name(name: &str) -> Option<(u64, Kind)> {
    let (stem, kind) = name
        .strip_suffix(".wav")
        .map(|s| (s, Kind::Wav))
        .or_else(|| name.strip_suffix(".json").map(|s| (s, Kind::Json)))?;
    if stem.is_empty() || stem.len() > 20 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id = stem.parse::<u64>().ok()?;
    (id.to_string() == stem).then_some((id, kind))
}
fn read_file(path: &Path, max: u64, kind: Kind, session: u64) -> std::result::Result<Vec<u8>, &'static str> {
    let max = max.min(match kind {
        Kind::Wav => 8 * 1024 * 1024,
        Kind::Json => 256 * 1024,
    });
    let pre = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err("removed during export"),
        Err(_) => return Err("unreadable"),
    };
    validate_meta(&pre)?;
    if pre.len() > max {
        return Err("archive size limit reached");
    }
    let mut file = File::open(path).map_err(|_| "unreadable or removed during export")?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // The owned File keeps the handle alive for this synchronous query.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.nNumberOfLinks != 1
        {
            return Err("cannot verify single link");
        }
    }
    let opened = file.metadata().map_err(|_| "unreadable")?;
    validate_meta(&opened)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if pre.dev() != opened.dev() || pre.ino() != opened.ino() {
            return Err("changed during export");
        }
    }
    if pre.len() != opened.len() {
        return Err("changed during export");
    }
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    if (&mut file)
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Err("unreadable");
    }
    if bytes.len() as u64 > max {
        return Err("archive size limit reached");
    }
    if file.metadata().map_err(|_| "unreadable")?.len() != bytes.len() as u64 {
        return Err("changed during export");
    }
    match kind {
        Kind::Wav if !valid_wav(&bytes) => Err("invalid WAV clip"),
        Kind::Json => {
            let clean = checked_sidecar(&bytes, session).ok_or("invalid metadata JSON")?;
            if clean.len() as u64 > max {
                return Err("archive size limit reached");
            }
            Ok(clean)
        }
        Kind::Wav => Ok(bytes),
    }
}

// Mirror the two consented writers in kova-voice. Never copy original JSON
// bytes or accept developer replay's free-form error strings.
#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Sidecar {
    Continuous {
        unix_ms: u64,
        session: u64,
        kind: String,
        source: String,
        sample_rate: u32,
        samples: u32,
        duration_ms: u64,
        chunk: u64,
    },
    Wake {
        unix_ms: u64,
        session: u64,
        hit: String,
        phrases: String,
        engine: kova_core::WakeWordEngine,
        threshold: f32,
        score: f32,
        voice_rejection_offsets_ms: Vec<u32>,
        echo_cancel_requested: bool,
        device: Option<String>,
        sample_rate: u32,
        stage: String,
        stt_model: kova_core::config::SttModel,
        samples: u32,
        peak: f32,
        #[serde(skip_serializing_if = "Option::is_none")]
        transcript: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

fn checked_sidecar(bytes: &[u8], expected: u64) -> Option<Vec<u8>> {
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return None;
    }
    let metadata: Sidecar = serde_json::from_slice(bytes).ok()?;
    match &metadata {
        Sidecar::Continuous {
            session, kind, source, sample_rate: 16_000, ..
        } if *session == expected && kind == "continuous" && source == "assistant_mic" => {}
        Sidecar::Wake {
            session, stage, sample_rate: 16_000, transcript, error, threshold, score, peak, ..
        } if *session == expected && stage == "before wake gain"
            && threshold.is_finite() && score.is_finite() && peak.is_finite()
            && matches!(
                (transcript.as_deref(), error.as_deref()),
                (Some(_), None) | (None, Some("transcription_unavailable"))
            ) => {}
        _ => return None,
    }
    serde_json::to_vec(&metadata).ok()
}
fn validate_meta(meta: &fs::Metadata) -> std::result::Result<(), &'static str> {
    if is_link_or_reparse(meta) {
        return Err("symlink or reparse point");
    }
    if !meta.is_file() {
        return Err("not a regular file");
    }
    if is_hardlink(meta) {
        return Err("hard link not allowed");
    }
    Ok(())
}
fn valid_wav(bytes: &[u8]) -> bool {
    bytes.len() >= 44
        && &bytes[..4] == b"RIFF"
        && &bytes[8..12] == b"WAVE"
        && (u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize).checked_add(8)
            == Some(bytes.len())
}
fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}
fn is_hardlink(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() != 1
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const REPORT: &str = r#"{"session":1,"events":[]}"#;
    fn setup(dir: &Path) -> (PathBuf, PathBuf) {
        let state = dir.join("state");
        let root = state.join("support/1");
        fs::create_dir_all(&root).unwrap();
        (state, root)
    }
    fn wav() -> Vec<u8> {
        b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x80\x3e\x00\x00\x00\x7d\x00\x00\x02\x00\x10\x00data\x00\x00\x00\x00".to_vec()
    }
    fn clip(state: &Path, id: u64) {
        let dir = state.join("wake-replay");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{id}.wav")), wav()).unwrap();
        fs::write(
            dir.join(format!("{id}.json")),
            serde_json::json!({
                "unix_ms": id, "session": 1, "kind": "continuous", "source": "assistant_mic",
                "sample_rate": 16000, "samples": 0, "duration_ms": 0, "chunk": id
            }).to_string(),
        )
        .unwrap();
    }
    fn read_zip(path: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut files = BTreeMap::new();
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).unwrap();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            files.insert(entry.name().unwrap().into_owned(), bytes);
        }
        files
    }
    #[test]
    fn blocked_recording_exports_only_its_own_frozen_timeline() {
        use crate::support_report as report;
        use kova_voice::support;

        // The recorder is process-global. Isolate its storage and consent state.
        let Some(root) = std::env::var_os("KOVA_TEST_BLOCKED_ZIP") else {
            let temp = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "support_archive::tests::blocked_recording_exports_only_its_own_frozen_timeline"])
                .env("KOVA_TEST_BLOCKED_ZIP", temp.path())
                .env("KOVA_STATE_DIR", temp.path())
                .env("KOVA_CONFIG_DIR", temp.path())
                .env_remove("KOVA_SETUP_SOURCE")
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}");
            return;
        };
        let root = PathBuf::from(root);
        assert_eq!(kova_core::KovaPaths::resolve().state_dir, root);
        assert!(!root.join("support").exists());
        support::set_blocked(true);
        for mode in ["muted", "paused", "immediate"] {
            let id = support::start().unwrap();
            let mut snap = kova_core::RuntimeSnapshot::default();
            snap.support_session = id;
            snap.support_active = true;
            snap.listening = mode != "paused";
            snap.muted = mode == "muted";
            if mode != "immediate" {
                report::observe(&snap);
            }
            report::text(support::origin(), "user", "PRIVATE");
            support::stop();
            let timeline = report::report(id).unwrap();
            snap.support_active = false;
            snap.config.voice.input_device = Some("AFTER STOP".into());
            report::observe(&snap);
            assert_eq!(timeline, report::report(id).unwrap());
            assert!(!timeline.contains("PRIVATE"));
            let parsed: serde_json::Value = serde_json::from_str(&timeline).unwrap();
            assert_eq!(parsed["session"], id);
            if mode != "immediate" {
                assert_eq!(parsed["events"][0]["data"]["muted"], snap.muted);
                assert_eq!(parsed["events"][0]["data"]["listen"], snap.listening);
            }
            let dest = root.join(format!("{mode}.zip"));
            let session = root.join("support").join(id.to_string());
            assert_eq!(export(&dest, &session, &timeline).unwrap(), (0, 0));
            let files = read_zip(&dest);
            assert_eq!(files["timeline.json"], timeline.as_bytes());
            assert_eq!(files.len(), 2);
        }
    }

    #[test]
    fn diagnostics_zip_has_no_recording_entries_and_rejects_private_reports() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = setup(dir.path());
        clip(&root, 10);
        clip(&state, 20);
        let destination = dir.path().join("diagnostics.zip");
        let timeline = r#"{"skipped":0,"events":[{"elapsed_ms":1,"event":"wake"}]}"#;
        assert_eq!(export_diagnostics(&destination, timeline).unwrap(), (0, 0));
        let files = read_zip(&destination);
        assert_eq!(files.len(), 2);
        assert_eq!(files["timeline.json"], timeline.as_bytes());
        assert!(files.contains_key("omissions.json"));
        assert!(export_diagnostics(&destination, timeline).is_err());
        let blocked = dir.path().join("blocked.zip");
        let private = r#"{"session":1,"settings":{"input":"SECRET"},"events":[]}"#;
        assert!(export_diagnostics(&blocked, private).is_err());
        assert!(!blocked.exists());
        assert_eq!(export_diagnostics(&blocked, r#"{"events":[]}"#).unwrap(), (0, 0));
    }

    #[test]
    fn only_voice_writer_sidecars_are_accepted() {
        let wake = serde_json::json!({
            "session": 1, "unix_ms": 42, "hit": "wake", "phrases": "wake", "engine": "sherpa_kws",
            "threshold": 0.5, "score": 1.5, "voice_rejection_offsets_ms": [2, 5],
            "echo_cancel_requested": true, "device": null, "sample_rate": 16000,
            "stage": "before wake gain", "stt_model": "sherpa", "samples": 2400,
            "peak": 0.5, "transcript": "consented"
        });
        let check = |v: &serde_json::Value| checked_sidecar(v.to_string().as_bytes(), 1).is_some();
        assert!(check(&wake));
        for (key, value) in [
            ("extra", serde_json::json!("SECRET")),
            ("session", serde_json::json!(2)),
            ("stage", serde_json::json!("SECRET")),
            ("device", serde_json::json!({"name":"SECRET"})),
            ("voice_rejection_offsets_ms", serde_json::json!([1,"SECRET"])),
            ("sample_rate", serde_json::json!("16000")),
            ("engine", serde_json::json!("SECRET")),
            ("transcript", serde_json::json!(12)),
        ] {
            let mut bad = wake.clone();
            bad[key] = value;
            assert!(!check(&bad), "{key}");
        }
        let mut failed = wake;
        failed.as_object_mut().unwrap().remove("transcript");
        failed["error"] = serde_json::json!("transcription_unavailable");
        assert!(check(&failed));
        failed["error"] = serde_json::json!("/home/SECRET");
        assert!(!check(&failed));
        assert!(checked_sidecar(br#"{"unix_ms":1,"unix_ms":2}"#, 1).is_none());
    }

    #[test]
    fn unexpected_sidecar_fields_omit_the_entire_pair_without_echoing_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let (_, root) = setup(dir.path());
        clip(&root, 42);
        let sidecar = root.join("wake-replay/42.json");
        let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&sidecar).unwrap()).unwrap();
        data["transcript"] = serde_json::json!("SECRET");
        fs::write(sidecar, data.to_string()).unwrap();
        let destination = dir.path().join("audio.zip");
        assert_eq!(export(&destination, &root, REPORT).unwrap(), (0, 1));
        let files = read_zip(&destination);
        assert_eq!(files.len(), 2);
        let manifest = std::str::from_utf8(&files["omissions.json"]).unwrap();
        assert!(manifest.contains("invalid metadata JSON"));
        assert!(!manifest.contains("SECRET"));
    }

    #[test]
    fn refuses_overwrite_and_leaves_no_partial() {
        let dir = tempfile::tempdir().unwrap();
        let (_state, root) = setup(dir.path());
        let destination = dir.path().join("out.zip");
        fs::write(&destination, b"keep").unwrap();
        assert!(
            export(&destination, &root, REPORT)
                .unwrap_err()
                .to_string()
                .contains("already exists")
        );
        assert_eq!(fs::read(&destination).unwrap().as_slice(), b"keep");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
    #[test]
    fn recording_zip_keeps_delivery_chronology_and_excludes_mismatched_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let (_, root) = setup(dir.path());
        clip(&root, 10);
        clip(&root, 20);
        let path = root.join("wake-replay/20.json");
        let mut previous: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        previous["session"] = 2.into();
        fs::write(path, previous.to_string()).unwrap();
        let dest = dir.path().join("Kova export.zip");
        assert!(export(&dest, &root, r#"{"session":2,"events":[]}"#).is_err());
        assert!(!dest.exists());
        let timeline = r#"{"session":1,"events":[{"unix_ms":15,"event":"delivery","data":{"step":"chat_accepted","nudged":false,"chat_pending":false,"speech_pending":true,"duplicates":0}}]}"#;
        assert_eq!(export(&dest, &root, timeline).unwrap(), (1, 1));
        let files = read_zip(&dest);
        assert_eq!(files["timeline.json"], timeline.as_bytes());
        assert!(files.contains_key("wake-replay/10.wav"));
        assert!(!files.contains_key("wake-replay/20.wav"));
        assert!(!files.contains_key("wake-replay/20.json"));
    }

    #[test]
    fn writes_timeline_and_valid_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = setup(dir.path());
        clip(&state, 99);
        clip(&state.join("support/previous"), 88);
        clip(&root, 10);
        clip(&root, 20);
        let destination = dir.path().join("out.zip");
        assert_eq!(
            export(&destination, &root, REPORT).unwrap(),
            (2, 0)
        );
        let files = read_zip(&destination);
        assert_eq!(files.len(), 6, "included out-of-session data");
        assert_eq!(files["timeline.json"].as_slice(), REPORT.as_bytes());
        for id in [10, 20] {
            assert_eq!(files[&format!("wake-replay/{id}.wav")], wav());
            assert!(files.contains_key(&format!("wake-replay/{id}.json")));
        }
        let manifest: serde_json::Value = serde_json::from_slice(&files["omissions.json"]).unwrap();
        assert_eq!(manifest["omissions_total"], 0);
    }
    #[test]
    fn bounds_pairs_and_records_omissions() {
        let dir = tempfile::tempdir().unwrap();
        let (_, root) = setup(dir.path());
        for id in 1..=201u64 {
            clip(&root, id);
        }
        let replay = root.join("wake-replay");
        fs::write(replay.join("300.wav"), b"bad").unwrap();
        fs::write(replay.join("300.json"), b"{\"ok\":true}").unwrap();
        fs::write(replay.join("301.wav"), wav()).unwrap();
        fs::write(replay.join("other.wav"), wav()).unwrap();
        let destination = dir.path().join("out.zip");
        assert_eq!(export(&destination, &root, REPORT).unwrap(), (200, 4));
        let files = read_zip(&destination);
        assert!(
            !files.contains_key("wake-replay/1.wav") && files.contains_key("wake-replay/201.wav")
        );
        let text = String::from_utf8(files["omissions.json"].clone()).unwrap();
        for reason in [
            "clip count limit reached",
            "invalid WAV clip",
            "incomplete wake-replay clip pair",
            "unrecognized wake-replay entry",
        ] {
            assert!(text.contains(reason), "missing {reason}");
        }
    }
    #[cfg(unix)]
    #[test]
    fn omits_links_and_rejects_linked_support_parents() {
        use std::{fs::hard_link, os::unix::fs::symlink};
        let dir = tempfile::tempdir().unwrap();
        let (_, root) = setup(dir.path());
        clip(&root, 10);
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("wav"), wav()).unwrap();
        fs::write(outside.join("json"), b"{\"ok\":true}").unwrap();
        let replay = root.join("wake-replay");
        symlink(outside.join("wav"), replay.join("20.wav")).unwrap();
        symlink(outside.join("json"), replay.join("20.json")).unwrap();
        clip(&root, 30);
        fs::remove_file(replay.join("30.wav")).unwrap();
        hard_link(outside.join("wav"), replay.join("30.wav")).unwrap();
        let destination = dir.path().join("out.zip");
        assert_eq!(export(&destination, &root, REPORT).unwrap(), (1, 2));
        let files = read_zip(&destination);
        assert!(files.contains_key("wake-replay/10.wav"));
        assert!(
            !files.contains_key("wake-replay/20.wav") && !files.contains_key("wake-replay/30.wav")
        );
        let text = String::from_utf8(files["omissions.json"].clone()).unwrap();
        assert!(
            text.contains("symlink or reparse point") && text.contains("hard link not allowed")
        );
        let linked_state = dir.path().join("linked-state");
        let outside_support = dir.path().join("outside-support");
        fs::create_dir_all(outside_support.join("1")).unwrap();
        fs::create_dir_all(&linked_state).unwrap();
        symlink(&outside_support, linked_state.join("support")).unwrap();
        let blocked = dir.path().join("blocked.zip");
        let root = linked_state.join("support/1");
        assert!(
            export(&blocked, &root, REPORT)
                .unwrap_err()
                .to_string()
                .contains("symlink")
        );
        assert!(!blocked.exists());
    }
}
