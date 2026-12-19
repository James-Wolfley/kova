use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::Mutex;

const CAP: usize = 400;
static EVENTS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

// Portable and foreground sessions may not have a service journal. Retain
// bounded, filtered events in memory, never an extra copy of raw transcripts.
pub struct LogWriter;
impl Write for LogWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        std::io::stdout().write_all(data)?;
        if let Ok(mut events) = EVENTS.lock() {
            if let Some(line) = sanitize(&String::from_utf8_lossy(data)) {
                if events.len() >= CAP {
                    events.pop_front();
                }
                events.push_back(line);
            }
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

fn sanitize(raw: &str) -> Option<String> {
    let mut line = String::new();
    let mut escape = false;
    for ch in raw.lines().next()?.chars().take(2048) {
        if ch == '\x1b' {
            escape = true;
        } else if escape {
            escape = ch != 'm';
        } else if !ch.is_control() {
            line.push(ch);
        }
    }
    let mut words = line.split_whitespace();
    let stamp = words.next()?;
    let level = words.next()?;
    let target = words.next()?;
    if !stamp.ends_with('Z')
        || stamp.len() > 36
        || !stamp
            .bytes()
            .all(|b| b.is_ascii_digit() || b"-:.TZ".contains(&b))
        || !matches!(level, "INFO" | "WARN" | "ERROR" | "DEBUG" | "TRACE")
        || !target.starts_with("kova")
        || target.len() > 96
        || !target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_:".contains(&b))
    {
        return None;
    }
    // Only retain known operational fields. Never include free-form error
    // payloads, user text, credentials, URLs, prompts or file contents.
    let body = words.collect::<Vec<_>>().join(" ");
    let mut safe = format!("{stamp} {level} {target}");
    let Some(message) = [
        "Wake word detected",
        "Voice capture ended",
        "Dictation ending awaiting silence",
        "Dictation delete matched",
        "Dictation cancel matched",
        "Dictation stop matched",
        "User voice turn",
        "Wake Gatekeeper decision",
        "Wake Gatekeeper failed, using local controls",
        "Wake capture expired without detected speech",
        "Removed spoken ending before Brain dispatch",
        "Parakeet STT error",
        "Speech recognition error",
        "Ambient gate decision",
        "Ambient gatekeeper error",
        "Gatekeeper model unavailable",
        "Buffered speaker context",
        "Preserving active capture across repeated wake",
        "Spoken stop command detected",
        "Named voice dismissal",
        "Ambient barge-in",
        "Failed to reload wake engine",
        "Sherpa KWS wake engine loaded",
        "Speaker verifier loaded",
        "Voiceprint enrollment failed",
        "Turn forwarded to Brain",
        "Brain accepted user prompt",
        "Brain prompt delivered",
        "Brain prompt cancelled",
        "Repeated worker status request",
        "Brain reply received",
        "Failed to forward turn to Brain",
        "Failed to nudge Brain",
        "Brain turn finished",
        "Stopping speech & interrupting active Brain turn",
        "Kova daemon ready",
        "Kova embedded MCP server listening",
        "Failed to bind Kova MCP server",
        "Received SIGTERM",
        "Received SIGINT",
        "Quit requested",
        "Spawned Kova overlay HUD",
        "Showing Kova overlay HUD",
        "Hiding Kova overlay HUD",
        "Failed to spawn Kova overlay HUD",
        "Audio capture failed to start",
        "PipeWire WebRTC AEC failed to start",
        "Speech request failed",
        "Skipping TTS load in Chat Only mode",
        "Failed to start speaker monitor",
        "Speaker monitor active",
        "WASAPI capture",
        "WASAPI output",
        "Kokoro optimized graph unavailable",
        "On-demand screen capture failed",
        "On-demand clipboard read failed",
        "Failed to attach file",
        "Parquet dataset batch flush failed",
        "Periodic Parquet dataset flush failed",
    ]
    .into_iter()
    .find(|m| body.starts_with(m)) else {
        return Some(format!("{safe} [details withheld]"));
    };
    safe.push(' ');
    safe.push_str(message);
    for word in body[message.len()..].split_whitespace() {
        if let Some((name, value)) = word.split_once('=') {
            let numeric = value.parse::<u64>().is_ok();
            let known = matches!(name, "action" | "reason")
                && matches!(
                    value.trim_matches('"'),
                    "keep" | "finish" | "dismiss" | "limit" | "silence" | "command" | "spoken"
                );
            if !(known
                || numeric
                    && matches!(
                        name,
                        "quiet_ms"
                            | "repeats"
                            | "audio_ms"
                            | "latency_ms"
                            | "chars"
                            | "samples"
                            | "retry_seconds"
                            | "ms"
                    ))
            {
                break;
            }
        } else {
            break;
        }
        safe.push(' ');
        safe.push_str(word);
        if safe.len() >= 320 {
            break;
        }
    }
    Some(safe)
}

#[cfg(target_os = "linux")]
async fn service_log() -> Option<Vec<String>> {
    let mut cmd = tokio::process::Command::new("/usr/bin/journalctl");
    cmd.args([
        "--user",
        "--unit=kova.service",
        "--no-pager",
        "--output=cat",
        "--lines",
        &CAP.to_string(),
    ])
    .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(sanitize)
            .collect(),
    )
}

#[cfg(windows)]
async fn service_log() -> Option<Vec<String>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file =
        tokio::fs::File::open(kova_core::KovaPaths::resolve().state_dir.join("daemon.log"))
            .await
            .ok()?;
    let start = file.metadata().await.ok()?.len().saturating_sub(256 * 1024);
    file.seek(std::io::SeekFrom::Start(start)).await.ok()?;
    let mut data = Vec::new();
    file.take(256 * 1024).read_to_end(&mut data).await.ok()?;
    Some(
        String::from_utf8_lossy(&data)
            .lines()
            .rev()
            .take(CAP)
            .filter_map(sanitize)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect(),
    )
}

pub async fn recent(args: Value) -> Result<Value, String> {
    let limit = args["limit"].as_u64().unwrap_or(40).clamp(1, 100) as usize;
    let filter = args["contains"].as_str().unwrap_or("").to_lowercase();
    let source = args["source"].as_str().unwrap_or("auto");
    if !matches!(source, "auto" | "service" | "runtime") {
        return Err("Invalid log source".into());
    }
    let logs = if source == "runtime"
        || (source == "auto" && kova_core::KovaPaths::resolve().is_portable())
    {
        None
    } else {
        service_log().await.filter(|v| !v.is_empty())
    };
    let (origin, rows) = match logs {
        Some(v) => ("service", v),
        None if source == "service" => {
            return Err("No Kova service log available. Try runtime.".into());
        }
        None => (
            "runtime",
            EVENTS
                .lock()
                .map_err(|_| "Log unavailable")?
                .iter()
                .cloned()
                .collect(),
        ),
    };
    let mut entries: Vec<_> = rows
        .into_iter()
        .rev()
        .filter(|s| {
            s.to_lowercase().contains(&filter)
                && (args["warnings_only"] != true
                    || matches!(s.split_whitespace().nth(1), Some("WARN" | "ERROR")))
        })
        .take(limit)
        .collect();
    entries.reverse();
    Ok(json!({"source":origin,"redacted":true,"entries":entries}))
}

#[test]
fn filtering_keeps_wake_timing_and_drops_private_fields() {
    let line = |body: &str| {
        sanitize(&format!(
            "2026-12-19T09:21:00Z \x1b[32mINFO\x1b[0m kova::daemon: {body}"
        ))
        .unwrap()
    };
    assert!(line("Voice capture ended reason=\"limit\" quiet_ms=0").ends_with("quiet_ms=0"));
    assert!(
        line("User voice turn transcript=personal text\nsecond line").ends_with("User voice turn")
    );
    assert!(line("Failed to forward turn to Brain error=Bearer secret").ends_with("Brain"));
    assert!(line("arbitrary personal text").ends_with("[details withheld]"));
    assert!(sanitize("continuation of private message").is_none());
}
