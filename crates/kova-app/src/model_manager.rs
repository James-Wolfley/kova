use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use bzip2::read::BzDecoder;
use futures_util::StreamExt;
use kova_core::{
    ClonedVoiceProfile, DownloadState, ModelArchive, ModelDownloadProgress, ModelSpec,
    find_model_spec,
};
use kova_voice::{
    PLAYBACK_SAMPLE_RATE, normalize_voice_reference, read_wav_mono_f32, resample_linear,
    write_wav_mono_f32,
};
use tar::Archive;
use tracing::{info, warn};

struct DownloadEntry {
    progress: ModelDownloadProgress,
    cancel: Arc<AtomicBool>,
}

/// Pure-Rust, resumable in-app model downloader & storage manager (zero shell dependencies).
#[derive(Clone, Default)]
pub struct ModelManager {
    active: Arc<Mutex<HashMap<String, DownloadEntry>>>,
}

impl ModelManager {
    pub fn snapshot(&self) -> Vec<ModelDownloadProgress> {
        let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<ModelDownloadProgress> =
            guard.values().map(|e| e.progress.clone()).collect();
        list.sort_by(|a, b| a.model_id.cmp(&b.model_id));
        list
    }

    pub fn is_downloading(&self, model_id: &str) -> bool {
        let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(model_id).is_some_and(|e| {
            matches!(
                e.progress.state,
                DownloadState::Downloading | DownloadState::Extracting
            )
        })
    }

    pub fn cancel(&self, model_id: &str) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(model_id) {
            entry.cancel.store(true, Ordering::SeqCst);
            entry.progress.state = DownloadState::Cancelled;
            entry.progress.error = Some("Cancelled".into());
        }
    }

    /// Starts an async background download for `model_id` into `models_dir`.
    /// Calls `on_progress` on throttled updates and `on_done(ok)` when finished.
    pub fn start_download<F, D>(
        &self,
        model_id: &str,
        models_dir: PathBuf,
        on_progress: F,
        on_done: D,
    ) -> Result<(), String>
    where
        F: Fn() + Send + Sync + 'static,
        D: Fn(bool) + Send + Sync + 'static,
    {
        let spec = find_model_spec(model_id)
            .ok_or_else(|| format!("Unknown model ID '{model_id}'"))?;
        if spec.manual_only() {
            return Err(format!(
                "Fish requires manual setup. Review the license in Voice and copy {} into the models directory.",
                spec.rel_path
            ));
        }
        if self.is_downloading(model_id) {
            return Ok(());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                model_id.to_string(),
                DownloadEntry {
                    progress: ModelDownloadProgress {
                        model_id: spec.id.to_string(),
                        label: spec.label.to_string(),
                        downloaded_bytes: 0,
                        total_bytes: spec.expected_bytes,
                        state: DownloadState::Downloading,
                        error: None,
                    },
                    cancel: cancel.clone(),
                },
            );
        }
        on_progress();

        let mgr = self.clone();
        let id = spec.id.to_string();
        let on_prog = Arc::new(on_progress);
        tokio::spawn(async move {
            let res =
                download_spec(&mgr, spec, &models_dir, cancel.clone(), on_prog.clone()).await;
            let ok = match res {
                Ok(()) => {
                    info!(model = %id, "Model download completed");
                    let mut guard = mgr.active.lock().unwrap_or_else(|e| e.into_inner());
                    guard.remove(&id);
                    true
                }
                Err(err) => {
                    let cancelled = cancel.load(Ordering::SeqCst);
                    if !cancelled {
                        warn!(model = %id, error = %err, "Model download failed");
                    }
                    let mut guard = mgr.active.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = guard.get_mut(&id) {
                        entry.progress.state = if cancelled {
                            DownloadState::Cancelled
                        } else {
                            DownloadState::Failed
                        };
                        entry.progress.error = Some(err);
                    }
                    false
                }
            };
            on_prog();
            on_done(ok);
        });

        Ok(())
    }

    fn update_progress(
        &self,
        model_id: &str,
        downloaded: u64,
        total: u64,
        state: DownloadState,
    ) {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(model_id) {
            entry.progress.downloaded_bytes = downloaded;
            if total > 0 {
                entry.progress.total_bytes = total;
            }
            entry.progress.state = state;
        }
    }
}

async fn download_spec(
    mgr: &ModelManager,
    spec: &'static ModelSpec,
    models_dir: &Path,
    cancel: Arc<AtomicBool>,
    on_progress: Arc<dyn Fn() + Send + Sync>,
) -> Result<(), String> {
    fs::create_dir_all(models_dir)
        .map_err(|e| format!("failed to create {}: {e}", models_dir.display()))?;

    let client = reqwest::Client::builder()
        .user_agent("Kova/0.1")
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    match spec.archive {
        ModelArchive::SingleFile => {
            let src = spec
                .sources
                .first()
                .ok_or_else(|| "model has no source URL".to_string())?;
            let target = spec.target_path(models_dir);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let part = part_path(&target);
            let bytes = download_file_resumable(
                &client,
                src.url,
                src.github_asset_header,
                &part,
                spec.expected_bytes,
                0,
                &cancel,
                |dl, tot| {
                    mgr.update_progress(spec.id, dl, tot, DownloadState::Downloading);
                    on_progress();
                },
            )
            .await?;
            if let Some(expected) = spec.pinned_size()
                && bytes != expected
            {
                return Err(format!("{}: received {bytes} bytes, expected {expected}", spec.id));
            }
            fs::rename(&part, &target).map_err(|e| {
                format!("failed to finalize {}: {e}", target.display())
            })?;
        }
        ModelArchive::MultiFile => {
            let mut base_offset = 0u64;
            for src in spec.sources {
                let target = models_dir.join(src.filename);
                if target.is_file() {
                    base_offset += fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                    continue;
                }
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let part = part_path(&target);
                let sz = download_file_resumable(
                    &client,
                    src.url,
                    src.github_asset_header,
                    &part,
                    spec.expected_bytes,
                    base_offset,
                    &cancel,
                    |dl, tot| {
                        mgr.update_progress(spec.id, dl, tot.max(spec.expected_bytes), DownloadState::Downloading);
                        on_progress();
                    },
                )
                .await?;
                fs::rename(&part, &target).map_err(|e| e.to_string())?;
                base_offset += sz;
            }
        }
        ModelArchive::TarBz2Strip1 => {
            let src = spec
                .sources
                .first()
                .ok_or_else(|| "archive model has no source URL".to_string())?;
            let target_dir = spec.target_path(models_dir);
            let archive_part = models_dir.join(format!(".{}.tar.bz2.part", spec.id));
            let total_dl = download_file_resumable(
                &client,
                src.url,
                src.github_asset_header,
                &archive_part,
                spec.expected_bytes,
                0,
                &cancel,
                |dl, tot| {
                    mgr.update_progress(spec.id, dl, tot, DownloadState::Downloading);
                    on_progress();
                },
            )
            .await?;

            if cancel.load(Ordering::SeqCst) {
                return Err("Cancelled".into());
            }

            mgr.update_progress(spec.id, total_dl, total_dl, DownloadState::Extracting);
            on_progress();

            let archive_clone = archive_part.clone();
            let target_clone = target_dir.clone();
            let stage_dir = models_dir.join(format!(".{}.stage", spec.id));
            let stage_clone = stage_dir.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                let _ = fs::remove_dir_all(&stage_clone);
                fs::create_dir_all(&stage_clone).map_err(|e| e.to_string())?;
                extract_tar_bz2_strip1(&archive_clone, &stage_clone)?;
                let _ = fs::remove_dir_all(&target_clone);
                fs::rename(&stage_clone, &target_clone).map_err(|e| {
                    format!("failed to move extracted dir {}: {e}", target_clone.display())
                })?;
                let _ = fs::remove_file(&archive_clone);
                Ok(())
            })
            .await
            .map_err(|e| format!("extraction task failed: {e}"))??;
        }
    }

    Ok(())
}

fn part_path(target: &Path) -> PathBuf {
    let fname = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model");
    target.with_file_name(format!(".{fname}.part"))
}

#[allow(clippy::too_many_arguments)]
async fn download_file_resumable<F>(
    client: &reqwest::Client,
    url: &str,
    github_asset: bool,
    part_file: &Path,
    expected_total: u64,
    progress_base: u64,
    cancel: &Arc<AtomicBool>,
    on_tick: F,
) -> Result<u64, String>
where
    F: Fn(u64, u64),
{
    let existing = fs::metadata(part_file).map(|m| m.len()).unwrap_or(0);
    let mut req = client.get(url);
    if github_asset {
        req = req.header(reqwest::header::ACCEPT, "application/octet-stream");
    }
    if existing > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={existing}-"));
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("download failed ({url}): {e}"))?;
    let status = resp.status();

    // If server returns 416 (already complete or stale .part), restart fresh once.
    let (resp, mut written) = if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = fs::remove_file(part_file);
        let mut retry = client.get(url);
        if github_asset {
            retry = retry.header(reqwest::header::ACCEPT, "application/octet-stream");
        }
        let r = retry
            .send()
            .await
            .map_err(|e| format!("download retry failed: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("HTTP {} downloading {url}", r.status()));
        }
        (r, 0u64)
    } else if status == reqwest::StatusCode::PARTIAL_CONTENT {
        (resp, existing)
    } else if status.is_success() {
        (resp, 0u64)
    } else {
        return Err(format!("HTTP {status} downloading {url}"));
    };

    let content_len = resp.content_length().unwrap_or(0);
    let total = if content_len > 0 {
        written.saturating_add(content_len)
    } else {
        expected_total
    };

    let mut file = if written > 0 {
        OpenOptions::new()
            .append(true)
            .open(part_file)
            .map_err(|e| format!("failed to reopen {}: {e}", part_file.display()))?
    } else {
        File::create(part_file)
            .map_err(|e| format!("failed to create {}: {e}", part_file.display()))?
    };

    let mut stream = resp.bytes_stream();
    let mut last_emit = Instant::now();
    on_tick(progress_base + written, progress_base + total);

    while let Some(chunk_res) = stream.next().await {
        if cancel.load(Ordering::SeqCst) {
            return Err("Cancelled".into());
        }
        let chunk = chunk_res.map_err(|e| format!("download stream error: {e}"))?;
        file.write_all(&chunk)
            .map_err(|e| format!("disk write error: {e}"))?;
        written = written.saturating_add(chunk.len() as u64);
        if last_emit.elapsed() >= Duration::from_millis(250) {
            on_tick(progress_base + written, progress_base + total);
            last_emit = Instant::now();
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    on_tick(progress_base + written, progress_base + total.max(written));
    Ok(written)
}

fn extract_tar_bz2_strip1(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let f = File::open(archive_path)
        .map_err(|e| format!("failed to open archive {}: {e}", archive_path.display()))?;
    let dec = BzDecoder::new(f);
    let mut tar = Archive::new(dec);
    let entries = tar
        .entries()
        .map_err(|e| format!("failed to read tar entries: {e}"))?;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("corrupt tar entry: {e}"))?;
        let raw_path = entry
            .path()
            .map_err(|e| format!("invalid tar path: {e}"))?
            .into_owned();
        let mut comps = raw_path.components();
        // Strip first path component (standard sherpa-onnx release archive layout).
        let _first = comps.next();
        let rel: PathBuf = comps.collect();
        if rel.as_os_str().is_empty() {
            continue;
        }
        // Guard against path traversal.
        if rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            continue;
        }
        let out_path = dest_dir.join(&rel);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
        } else if entry.header().entry_type().is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            entry
                .unpack(&out_path)
                .map_err(|e| format!("failed to unpack {}: {e}", out_path.display()))?;
        }
    }
    Ok(())
}

#[test]
fn fish_weights_and_tokenizer_never_enter_the_download_queue() {
    let manager = ModelManager::default();
    let mut checked = 0;
    for spec in kova_core::MODEL_CATALOG.iter().filter(|s| s.rel_path.starts_with("fish-s2/")) {
        let error = manager
            .start_download(spec.id, PathBuf::new(), || panic!(), |_| panic!())
            .unwrap_err();
        assert!(error.contains(spec.rel_path));
        checked += 1;
    }
    assert_eq!(checked, 5);
    assert!(manager.snapshot().is_empty());
}

/// Deletes an installed model (and any partial download) from `models_dir`.
pub fn delete_model_files(models_dir: &Path, model_id: &str) -> Result<(), String> {
    let spec = find_model_spec(model_id)
        .ok_or_else(|| format!("Unknown model ID '{model_id}'"))?;
    match spec.archive {
        ModelArchive::SingleFile => {
            let target = spec.target_path(models_dir);
            let _ = fs::remove_file(part_path(&target));
            if target.exists() {
                fs::remove_file(&target)
                    .map_err(|e| format!("failed to remove {}: {e}", target.display()))?;
            }
        }
        ModelArchive::TarBz2Strip1 => {
            let target = spec.target_path(models_dir);
            let _ = fs::remove_file(models_dir.join(format!(".{}.tar.bz2.part", spec.id)));
            let _ = fs::remove_dir_all(models_dir.join(format!(".{}.stage", spec.id)));
            if target.exists() {
                fs::remove_dir_all(&target)
                    .map_err(|e| format!("failed to remove {}: {e}", target.display()))?;
            }
        }
        ModelArchive::MultiFile => {
            for src in spec.sources {
                let target = models_dir.join(src.filename);
                let _ = fs::remove_file(part_path(&target));
                if target.exists() {
                    fs::remove_file(&target)
                        .map_err(|e| format!("failed to remove {}: {e}", target.display()))?;
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Cloned Voice Profile Store (`~/.local/share/kova/voices/`)
// ---------------------------------------------------------------------------

pub fn list_cloned_voices(voices_dir: &Path) -> Vec<ClonedVoiceProfile> {
    let mut list = Vec::new();
    if let Ok(entries) = fs::read_dir(voices_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Some(profile) = ClonedVoiceProfile::load(&path) {
                list.push(profile);
            }
        }
    }
    list.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    list
}

pub fn save_cloned_voice_meta(voices_dir: &Path, profile: &ClonedVoiceProfile) -> Result<(), String> {
    fs::create_dir_all(voices_dir)
        .map_err(|e| format!("failed to create {}: {e}", voices_dir.display()))?;
    let meta = voices_dir.join(format!("{}.json", profile.id));
    let body = serde_json::to_string_pretty(profile).map_err(|e| e.to_string())?;
    fs::write(&meta, body).map_err(|e| format!("failed to save {}: {e}", meta.display()))
}

pub fn import_cloned_voice_wav(
    voices_dir: &Path,
    id: &str,
    name: &str,
    src_wav: &Path,
    transcript: String,
) -> Result<ClonedVoiceProfile, String> {
    let (sr, mono) = read_wav_mono_f32(src_wav)?;
    if mono.is_empty() {
        return Err("Reference WAV contains no audio samples".into());
    }
    let normalized = normalize_voice_reference(&mono, sr);
    let pcm_24k = resample_linear(&normalized, sr, PLAYBACK_SAMPLE_RATE);
    let duration_secs = pcm_24k.len() as f32 / PLAYBACK_SAMPLE_RATE as f32;
    let dest_wav = voices_dir.join(format!("{id}.wav"));
    write_wav_mono_f32(&dest_wav, PLAYBACK_SAMPLE_RATE, &pcm_24k)?;
    let profile = ClonedVoiceProfile {
        id: id.to_string(),
        name: name.to_string(),
        wav_path: dest_wav,
        transcript,
        duration_secs,
    };
    save_cloned_voice_meta(voices_dir, &profile)?;
    Ok(profile)
}

pub fn delete_cloned_voice(voices_dir: &Path, voice_id: &str) -> Result<(), String> {
    let meta = voices_dir.join(format!("{voice_id}.json"));
    let wav = voices_dir.join(format!("{voice_id}.wav"));
    if meta.exists() {
        fs::remove_file(&meta).map_err(|e| e.to_string())?;
    }
    if wav.exists() {
        fs::remove_file(&wav).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloned_voice_import_list_and_delete_roundtrip() {
        let dir = std::env::temp_dir().join(format!("kova-voices-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src_wav = dir.join("source.wav");
        let pcm: Vec<f32> = (0..16_000 * 3).map(|i| ((i as f32) * 0.02).sin() * 0.3).collect();
        write_wav_mono_f32(&src_wav, 16_000, &pcm).unwrap();

        let prof = import_cloned_voice_wav(
            &dir,
            "my-voice",
            "My Voice",
            &src_wav,
            "Hello there, this is a reference sample.".into(),
        )
        .unwrap();
        assert!((prof.duration_secs - 3.0).abs() < 0.05);
        assert!(prof.wav_path.is_file());

        let listed = list_cloned_voices(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "my-voice");
        assert_eq!(listed[0].transcript, "Hello there, this is a reference sample.");

        delete_cloned_voice(&dir, "my-voice").unwrap();
        assert!(list_cloned_voices(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
