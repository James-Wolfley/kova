use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use arrow_array::{ArrayRef, BooleanArray, Float32Array, Int32Array, Int64Array, RecordBatch, StringArray};
use arrow_schema::{DataType, Field, Schema};
use kova_core::DatasetStats;
use parquet::arrow::ArrowWriter;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::{FileReader, SerializedFileReader};
use serde::Serialize;
use time::OffsetDateTime;

use crate::gatekeeper::BufferedUtterance;

/// Auto-flush threshold for buffered rows before compacting into today's daily Parquet file.
pub const AUTO_FLUSH_BATCH_SIZE: usize = 20;

/// Serializable mirror of a buffered utterance stored in `recent_buffer_json`.
#[derive(Debug, Clone, Serialize)]
pub struct BufferRow<'a> {
    pub age_secs: u64,
    pub source: &'a str,
    pub text: &'a str,
}

pub fn serialize_recent_buffer(buf: &[BufferedUtterance]) -> String {
    let rows: Vec<BufferRow<'_>> = buf
        .iter()
        .map(|b| BufferRow {
            age_secs: b.age_secs,
            source: b.source.tag(),
            text: &b.text,
        })
        .collect();
    serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into())
}

/// One permanent training-data row captured by Kova's ambient pipeline / Gatekeeper.
#[derive(Debug, Clone)]
pub struct DatasetRecord {
    pub timestamp_ms: i64,
    /// Pipeline stage: `gatekeeper`, `local_filter`, `voiceprint_filtered`, `no_address_skipped`,
    /// `gate_error`, `feedback_stop`, `feedback_backoff`.
    pub stage: String,
    pub mode: String,
    pub transcript: String,
    pub duration_ms: Option<i64>,
    pub speaker_score: Option<f32>,
    pub voiceprint_threshold: f32,
    pub voiceprint_enabled: bool,
    pub address_phrases: String,
    pub address_matched: Option<String>,
    pub pending_continuation: bool,
    pub in_active_conversation: bool,
    pub secs_since_kova_spoke: Option<i64>,
    pub last_kova_reply: Option<String>,
    pub pending_question: Option<String>,
    pub active_workers: i32,
    pub pending_approvals: i32,
    pub recent_buffer_json: String,
    pub gate_backend: String,
    pub gate_model: Option<String>,
    pub latency_ms: i64,
    pub action: String,
    pub confidence: f32,
    pub threshold: f32,
    pub extracted_request: Option<String>,
    pub extracted_context: Option<String>,
    pub needs_screenshot: bool,
    pub needs_clipboard: bool,
    pub stop_requested: bool,
    pub triggered_backoff: bool,
    pub reason: String,
    pub forwarded: bool,
}

fn dataset_schema() -> Arc<Schema> {
    Arc::new(Schema::new(vec![
        Field::new("timestamp_ms", DataType::Int64, false),
        Field::new("stage", DataType::Utf8, false),
        Field::new("mode", DataType::Utf8, false),
        Field::new("transcript", DataType::Utf8, false),
        Field::new("duration_ms", DataType::Int64, true),
        Field::new("speaker_score", DataType::Float32, true),
        Field::new("voiceprint_threshold", DataType::Float32, false),
        Field::new("voiceprint_enabled", DataType::Boolean, false),
        Field::new("address_phrases", DataType::Utf8, false),
        Field::new("address_matched", DataType::Utf8, true),
        Field::new("pending_continuation", DataType::Boolean, false),
        Field::new("in_active_conversation", DataType::Boolean, false),
        Field::new("secs_since_kova_spoke", DataType::Int64, true),
        Field::new("last_kova_reply", DataType::Utf8, true),
        Field::new("pending_question", DataType::Utf8, true),
        Field::new("active_workers", DataType::Int32, false),
        Field::new("pending_approvals", DataType::Int32, false),
        Field::new("recent_buffer_json", DataType::Utf8, false),
        Field::new("gate_backend", DataType::Utf8, false),
        Field::new("gate_model", DataType::Utf8, true),
        Field::new("latency_ms", DataType::Int64, false),
        Field::new("action", DataType::Utf8, false),
        Field::new("confidence", DataType::Float32, false),
        Field::new("threshold", DataType::Float32, false),
        Field::new("extracted_request", DataType::Utf8, true),
        Field::new("extracted_context", DataType::Utf8, true),
        Field::new("needs_screenshot", DataType::Boolean, false),
        Field::new("needs_clipboard", DataType::Boolean, false),
        Field::new("stop_requested", DataType::Boolean, false),
        Field::new("triggered_backoff", DataType::Boolean, false),
        Field::new("reason", DataType::Utf8, false),
        Field::new("forwarded", DataType::Boolean, false),
    ]))
}

fn records_to_batch(records: &[DatasetRecord]) -> Result<RecordBatch, String> {
    let schema = dataset_schema();
    let cols: Vec<ArrayRef> = vec![
        Arc::new(Int64Array::from_iter_values(records.iter().map(|r| r.timestamp_ms))),
        Arc::new(StringArray::from_iter_values(records.iter().map(|r| r.stage.as_str()))),
        Arc::new(StringArray::from_iter_values(records.iter().map(|r| r.mode.as_str()))),
        Arc::new(StringArray::from_iter_values(records.iter().map(|r| r.transcript.as_str()))),
        Arc::new(Int64Array::from_iter(records.iter().map(|r| r.duration_ms))),
        Arc::new(Float32Array::from_iter(records.iter().map(|r| r.speaker_score))),
        Arc::new(Float32Array::from_iter_values(records.iter().map(|r| r.voiceprint_threshold))),
        Arc::new(BooleanArray::from_iter(records.iter().map(|r| Some(r.voiceprint_enabled)))),
        Arc::new(StringArray::from_iter_values(records.iter().map(|r| r.address_phrases.as_str()))),
        Arc::new(StringArray::from_iter(records.iter().map(|r| r.address_matched.as_deref()))),
        Arc::new(BooleanArray::from_iter(records.iter().map(|r| Some(r.pending_continuation)))),
        Arc::new(BooleanArray::from_iter(records.iter().map(|r| Some(r.in_active_conversation)))),
        Arc::new(Int64Array::from_iter(records.iter().map(|r| r.secs_since_kova_spoke))),
        Arc::new(StringArray::from_iter(records.iter().map(|r| r.last_kova_reply.as_deref()))),
        Arc::new(StringArray::from_iter(records.iter().map(|r| r.pending_question.as_deref()))),
        Arc::new(Int32Array::from_iter_values(records.iter().map(|r| r.active_workers))),
        Arc::new(Int32Array::from_iter_values(records.iter().map(|r| r.pending_approvals))),
        Arc::new(StringArray::from_iter_values(records.iter().map(|r| r.recent_buffer_json.as_str()))),
        Arc::new(StringArray::from_iter_values(records.iter().map(|r| r.gate_backend.as_str()))),
        Arc::new(StringArray::from_iter(records.iter().map(|r| r.gate_model.as_deref()))),
        Arc::new(Int64Array::from_iter_values(records.iter().map(|r| r.latency_ms))),
        Arc::new(StringArray::from_iter_values(records.iter().map(|r| r.action.as_str()))),
        Arc::new(Float32Array::from_iter_values(records.iter().map(|r| r.confidence))),
        Arc::new(Float32Array::from_iter_values(records.iter().map(|r| r.threshold))),
        Arc::new(StringArray::from_iter(records.iter().map(|r| r.extracted_request.as_deref()))),
        Arc::new(StringArray::from_iter(records.iter().map(|r| r.extracted_context.as_deref()))),
        Arc::new(BooleanArray::from_iter(records.iter().map(|r| Some(r.needs_screenshot)))),
        Arc::new(BooleanArray::from_iter(records.iter().map(|r| Some(r.needs_clipboard)))),
        Arc::new(BooleanArray::from_iter(records.iter().map(|r| Some(r.stop_requested)))),
        Arc::new(BooleanArray::from_iter(records.iter().map(|r| Some(r.triggered_backoff)))),
        Arc::new(StringArray::from_iter_values(records.iter().map(|r| r.reason.as_str()))),
        Arc::new(BooleanArray::from_iter(records.iter().map(|r| Some(r.forwarded)))),
    ];
    RecordBatch::try_new(schema, cols).map_err(|e| format!("Arrow RecordBatch error: {e}"))
}

fn utc_day_string(timestamp_ms: i64) -> String {
    let nanos = (timestamp_ms as i128) * 1_000_000;
    let dt = OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH);
    let date = dt.date();
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// Appends `records` into ZSTD-compressed daily Parquet files (`gatekeeper-YYYY-MM-DD.parquet`)
/// inside `dir` using atomic temp-file swaps so crashes never corrupt existing files.
pub fn write_records_to_parquet(dir: &Path, records: &[DatasetRecord]) -> Result<(), String> {
    if records.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(dir)
        .map_err(|e| format!("Failed to create dataset directory {}: {e}", dir.display()))?;

    let mut by_day: BTreeMap<String, Vec<DatasetRecord>> = BTreeMap::new();
    for rec in records {
        by_day
            .entry(utc_day_string(rec.timestamp_ms))
            .or_default()
            .push(rec.clone());
    }

    let zstd_level = ZstdLevel::try_new(3).map_err(|e| format!("Invalid ZSTD level: {e}"))?;
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(zstd_level))
        .build();

    for (day, day_records) in by_day {
        let target_path = dir.join(format!("gatekeeper-{day}.parquet"));
        let new_batch = records_to_batch(&day_records)?;
        let expected_schema = new_batch.schema();

        let mut batches: Vec<RecordBatch> = Vec::new();
        let mut fallback_suffix: Option<String> = None;

        if target_path.is_file() {
            match File::open(&target_path).and_then(|f| {
                ParquetRecordBatchReaderBuilder::try_new(f)
                    .map_err(std::io::Error::other)
            }) {
                Ok(builder) => {
                    if builder.schema().as_ref() == expected_schema.as_ref() {
                        match builder.build() {
                            Ok(reader) => {
                                let mut read_ok = true;
                                for batch_res in reader {
                                    match batch_res {
                                        Ok(b) => batches.push(b),
                                        Err(_) => {
                                            read_ok = false;
                                            break;
                                        }
                                    }
                                }
                                if !read_ok {
                                    batches.clear();
                                    fallback_suffix = Some(format!(
                                        "{}",
                                        day_records[0].timestamp_ms
                                    ));
                                }
                            }
                            Err(_) => {
                                fallback_suffix = Some(format!("{}", day_records[0].timestamp_ms));
                            }
                        }
                    } else {
                        // Schema evolved across versions — preserve older file untouched and write a new shard.
                        fallback_suffix = Some(format!("v2-{}", day_records[0].timestamp_ms));
                    }
                }
                Err(_) => {
                    fallback_suffix = Some(format!("{}", day_records[0].timestamp_ms));
                }
            }
        }

        batches.push(new_batch);

        let final_path = match fallback_suffix {
            Some(suf) => dir.join(format!("gatekeeper-{day}-{suf}.parquet")),
            None => target_path,
        };
        let tmp_path = final_path.with_extension("parquet.tmp");
        let tmp_file = File::create(&tmp_path)
            .map_err(|e| format!("Failed to create {}: {e}", tmp_path.display()))?;
        let mut writer = ArrowWriter::try_new(tmp_file, expected_schema, Some(props.clone()))
            .map_err(|e| format!("Failed to initialize Parquet writer: {e}"))?;
        for batch in &batches {
            writer
                .write(batch)
                .map_err(|e| format!("Failed to write Parquet batch: {e}"))?;
        }
        writer
            .close()
            .map_err(|e| format!("Failed to finalize Parquet file: {e}"))?;
        fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            format!(
                "Failed to commit Parquet file {}: {e}",
                final_path.display()
            )
        })?;
    }

    Ok(())
}

/// Scans Parquet metadata footers in `dir` (fast O(files), zero row decoding) for UI stats.
pub fn scan_dataset_dir(dir: &Path, buffered_rows: usize, last_error: Option<String>) -> DatasetStats {
    let mut files = 0usize;
    let mut total_rows = 0u64;
    let mut total_bytes = 0u64;

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("parquet") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if !meta.is_file() {
                    continue;
                }
                files += 1;
                total_bytes = total_bytes.saturating_add(meta.len());
                if let Ok(f) = File::open(&path) {
                    if let Ok(reader) = SerializedFileReader::new(f) {
                        let rows = reader.metadata().file_metadata().num_rows().max(0) as u64;
                        total_rows = total_rows.saturating_add(rows);
                    }
                }
            }
        }
    }

    DatasetStats {
        files,
        total_rows,
        buffered_rows,
        total_bytes,
        last_error,
    }
}

struct DatasetState {
    enabled: bool,
    dir: PathBuf,
    buffer: Vec<DatasetRecord>,
    stats: DatasetStats,
}

/// Thread-safe, buffered daily Parquet dataset writer for Gatekeeper training logs.
#[derive(Clone)]
pub struct ParquetDatasetLogger {
    inner: Arc<Mutex<DatasetState>>,
    write_lock: Arc<tokio::sync::Mutex<()>>,
}

impl ParquetDatasetLogger {
    pub async fn clear(&self) -> std::io::Result<()> {
        let _lock = self.write_lock.lock().await;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.enabled {
            return Err(std::io::Error::other(
                "Turn off data collection before deleting recordings",
            ));
        }
        if guard.dir.is_dir() {
            for entry in fs::read_dir(&guard.dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(day) = name
                    .to_str()
                    .and_then(|s| s.strip_prefix("gatekeeper-"))
                    .and_then(|s| s.strip_suffix(".parquet"))
                else {
                    continue;
                };
                let Some((day, suffix)) = day.split_at_checked(10) else {
                    continue;
                };
                if !suffix.is_empty()
                    && !suffix
                        .strip_prefix("-v2-")
                        .or_else(|| suffix.strip_prefix('-'))
                        .is_some_and(|ts| ts.parse::<u64>().is_ok())
                {
                    continue;
                }
                if day.bytes().enumerate().all(|(i, b)| {
                    if i == 4 || i == 7 {
                        b == b'-'
                    } else {
                        b.is_ascii_digit()
                    }
                }) && entry.file_type()?.is_file()
                {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        guard.buffer.clear();
        guard.stats = scan_dataset_dir(&guard.dir, 0, None);
        Ok(())
    }
    pub fn new(enabled: bool, dir: PathBuf) -> Self {
        let stats = scan_dataset_dir(&dir, 0, None);
        Self {
            inner: Arc::new(Mutex::new(DatasetState {
                enabled,
                dir,
                buffer: Vec::new(),
                stats,
            })),
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn stats(&self) -> DatasetStats {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.stats.clone()
    }

    /// Updates enabled flag / storage directory; flushes buffered rows to the previous directory
    /// first if either changed so no buffered records are ever dropped.
    pub async fn configure(&self, enabled: bool, dir: PathBuf) -> DatasetStats {
        let needs_flush = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            !guard.buffer.is_empty() && (guard.dir != dir || (guard.enabled && !enabled))
        };
        if needs_flush {
            let _ = self.flush().await;
        }
        let dir_changed = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let changed = guard.dir != dir;
            guard.enabled = enabled;
            guard.dir = dir.clone();
            changed
        };
        if dir_changed {
            let buffered = self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .buffer
                .len();
            let scanned = tokio::task::spawn_blocking(move || scan_dataset_dir(&dir, buffered, None))
                .await
                .unwrap_or_default();
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.stats = scanned.clone();
            return scanned;
        }
        self.stats()
    }

    /// Buffers a record and returns `true` if `AUTO_FLUSH_BATCH_SIZE` was reached.
    pub fn push(&self, record: DatasetRecord) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.enabled {
            return false;
        }
        guard.buffer.push(record);
        guard.stats.buffered_rows = guard.buffer.len();
        guard.buffer.len() >= AUTO_FLUSH_BATCH_SIZE
    }

    /// Flushes all buffered rows into daily ZSTD Parquet files and refreshes on-disk stats.
    pub async fn flush(&self) -> Result<DatasetStats, String> {
        let _guard = self.write_lock.lock().await;
        let (dir, pending) = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let drained = std::mem::take(&mut st.buffer);
            st.stats.buffered_rows = 0;
            (st.dir.clone(), drained)
        };

        let dir_for_io = dir.clone();
        let pending_clone = pending.clone();
        let res = tokio::task::spawn_blocking(move || {
            let write_res = write_records_to_parquet(&dir_for_io, &pending_clone);
            match write_res {
                Ok(()) => Ok(scan_dataset_dir(&dir_for_io, 0, None)),
                Err(err) => Err(err),
            }
        })
        .await
        .map_err(|e| format!("Dataset flush task failed: {e}"))?;

        match res {
            Ok(mut stats) => {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                stats.buffered_rows = st.buffer.len();
                st.stats = stats.clone();
                Ok(stats)
            }
            Err(err) => {
                // Re-queue unsaved rows at the front so data is not lost on transient disk error.
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let mut restored = pending;
                restored.append(&mut st.buffer);
                st.buffer = restored;
                st.stats.buffered_rows = st.buffer.len();
                st.stats.last_error = Some(err.clone());
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(ts: i64, transcript: &str, action: &str, forwarded: bool) -> DatasetRecord {
        DatasetRecord {
            timestamp_ms: ts,
            stage: "gatekeeper".into(),
            mode: "ambient_live".into(),
            transcript: transcript.into(),
            duration_ms: Some(1400),
            speaker_score: Some(0.71),
            voiceprint_threshold: 0.25,
            voiceprint_enabled: true,
            address_phrases: "Kova, Hey Kova".into(),
            address_matched: Some("Kova".into()),
            pending_continuation: false,
            in_active_conversation: false,
            secs_since_kova_spoke: None,
            last_kova_reply: None,
            pending_question: None,
            active_workers: 0,
            pending_approvals: 0,
            recent_buffer_json: r#"[{"age_secs":4,"source":"You","text":"testing"}]"#.into(),
            gate_backend: "opencode".into(),
            gate_model: Some("opencode/test".into()),
            latency_ms: 420,
            action: action.into(),
            confidence: 0.94,
            threshold: 0.62,
            extracted_request: Some("Open Imgur".into()),
            extracted_context: None,
            needs_screenshot: false,
            needs_clipboard: false,
            stop_requested: false,
            triggered_backoff: false,
            reason: "Direct command".into(),
            forwarded,
        }
    }

    #[test]
    fn writes_and_compacts_daily_zstd_parquet_files() {
        let dir = std::env::temp_dir().join(format!("kova-parquet-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        // First batch on 2026-12-15.
        let ts1 = 1_797_367_200_000i64;
        write_records_to_parquet(
            &dir,
            &[
                sample_record(ts1, "Hey Kova open Imgur", "respond", true),
                sample_record(ts1 + 5_000, "Random friend banter", "ignore", false),
            ],
        )
        .unwrap();

        let stats1 = scan_dataset_dir(&dir, 0, None);
        assert_eq!(stats1.files, 1);
        assert_eq!(stats1.total_rows, 2);
        assert!(stats1.total_bytes > 0);

        // Second batch on the same day compacts cleanly into the single daily Parquet file.
        write_records_to_parquet(
            &dir,
            &[sample_record(ts1 + 10_000, "Kova check tests", "respond", true)],
        )
        .unwrap();

        let stats2 = scan_dataset_dir(&dir, 0, None);
        assert_eq!(stats2.files, 1);
        assert_eq!(stats2.total_rows, 3);

        // Verify all 3 rows decode cleanly back through Arrow.
        let day = utc_day_string(ts1);
        let file = File::open(dir.join(format!("gatekeeper-{day}.parquet"))).unwrap();
        let reader = ParquetRecordBatchReaderBuilder::try_new(file)
            .unwrap()
            .build()
            .unwrap();
        let total_decoded: usize = reader.map(|b| b.unwrap().num_rows()).sum();
        assert_eq!(total_decoded, 3);

        let _ = fs::remove_dir_all(&dir);
    }
}
