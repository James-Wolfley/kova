use kova_core::{KovaConfig, KovaPaths};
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
        if let Some(line) = write_filtered(data, std::io::stdout())? {
            crate::support_report::log(&line);
            if let Ok(mut events) = EVENTS.lock() {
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

// tracing-subscriber writes one formatted event per buffer. Never forward
// continuations, unrecognized headers or raw bytes, even at TRACE level.
fn write_filtered(data: &[u8], mut out: impl Write) -> std::io::Result<Option<String>> {
    let line = std::str::from_utf8(data).ok().and_then(sanitize);
    if let Some(safe) = &line {
        out.write_all(format!("{safe}\n").as_bytes())?;
    }
    Ok(line)
}

fn valid_stamp(stamp: &str) -> Option<()> {
    let stamp = stamp.strip_suffix('Z')?;
    let (base, fraction) = stamp.split_once('.').unwrap_or((stamp, "0"));
    if base.len() != 19
        || !(1..=9).contains(&fraction.len())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || !base
            .bytes()
            .zip(b"0000-00-00T00:00:00")
            .all(|(b, &pattern)| {
                if pattern == b'0' {
                    b.is_ascii_digit()
                } else {
                    b == pattern
                }
            })
    {
        return None;
    }
    let month = time::Month::try_from(base[5..7].parse::<u8>().ok()?).ok()?;
    time::Date::from_calendar_date(base[..4].parse().ok()?, month, base[8..10].parse().ok()?)
        .ok()?;
    time::Time::from_hms(
        base[11..13].parse().ok()?,
        base[14..16].parse().ok()?,
        base[17..].parse().ok()?,
    )
    .ok()?;
    Some(())
}

fn safe_target(target: &str) -> Option<&str> {
    let path = target.strip_suffix(':')?;
    let root = path.split("::").next()?;
    if !matches!(root, "kova" | "kova_voice" | "kova_core" | "kova_opencode")
        || path.len() > 96
        || !path.split("::").all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    {
        return None;
    }
    Some(match path {
        "kova::daemon"
        | "kova::daemon::dictation"
        | "kova::daemon::workers"
        | "kova::daemon::sessions"
        | "kova::mcp"
        | "kova::overlay"
        | "kova::gatekeeper"
        | "kova_voice::engine"
        | "kova_voice::stt"
        | "kova_voice::support"
        | "kova_opencode::client" => path,
        _ => root,
    })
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
    let mut words = line.split_ascii_whitespace();
    let stamp = words.next()?;
    valid_stamp(stamp)?;
    let level = words.next()?;
    let target = safe_target(words.next()?)?;
    if !matches!(level, "INFO" | "WARN" | "ERROR" | "DEBUG" | "TRACE") {
        return None;
    }
    // Only retain known operational fields. Never include free-form error
    // payloads, user text, credentials, URLs, prompts or file contents.
    let body = words.collect::<Vec<_>>().join(" ");
    let mut safe = format!("{stamp} {level} {target}:");
    let Some(message) = [
        "Wake word detected",
        "Voice capture ended",
        "Confirmed dictation keyword",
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
        "Speech recognizer ready",
        "Ambient utterance filtered by voiceprint",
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
        "Voiceprint sample enrolled",
        "Turn forwarded to Brain",
        "Brain accepted user prompt",
        "Brain prompt delivered",
        "Brain prompt cancelled",
        "Repeated worker status request",
        "Worker completion not confirmed, retrying",
        "Brain request failed",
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
        "Support capture gap",
        "Support capture buffer full",
        "Support capture writer stopped unexpectedly",
    ]
    .into_iter()
    .find(|m| {
        body.strip_prefix(*m)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', ':', ';']))
    }) else {
        return Some(format!("{safe} [details withheld]"));
    };
    safe.push(' ');
    safe.push_str(message);
    // Accept only fields belonging to this event, in emission order. Stop
    // at the first mismatch so text inside an error cannot supply metrics.
    let fields: &[&str] = match message {
        "Voice capture ended" => &["reason", "quiet_ms", "audio_ms"],
        "Confirmed dictation keyword" => &["quiet_ms"],
        "Brain reply received" => &["chars"],
        "Repeated worker status request" => &["repeats"],
        "Worker completion not confirmed, retrying" => &["retry_seconds"],
        "Voiceprint sample enrolled" => &["samples", "duration_ms"],
        "Wake Gatekeeper decision" => &["action", "latency_ms"],
        "Ambient gate decision" => &["latency_ms", "forwarded"],
        _ => &[],
    };
    for (expected, word) in fields
        .iter()
        .zip(body[message.len()..].split_ascii_whitespace())
    {
        let Some((name, value)) = word.split_once('=') else {
            break;
        };
        if name != *expected {
            break;
        }
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        let valid = match name {
            "reason" => matches!(
                value,
                "keyword" | "spoken" | "limit" | "silence" | "command"
            ),
            "action" => matches!(value, "keep" | "finish" | "dismiss"),
            "forwarded" => matches!(value, "true" | "false"),
            _ => value.parse::<u32>().is_ok_and(|n| n.to_string() == value),
        };
        if !valid {
            break;
        }
        safe.push_str(&format!(" {name}={value}"));
    }
    Some(safe)
}

pub(crate) fn runtime_logs() -> Vec<String> {
    EVENTS
        .lock()
        .map(|events| events.iter().cloned().collect())
        .unwrap_or_default()
}

// The Linux journal is shared by the user's installed systemd service. Its
// unit invokes the same `daemon` command as a manual foreground run, so only
// processes in the kova.service cgroup may read it. Portable, isolated,
// foreground and manually launched daemons keep their own bounded events.
// Windows daemon.log is already scoped by KovaPaths.
fn service_source_allowed(
    paths: &KovaPaths,
    foreground_only: bool,
    isolated: bool,
    window_owned: bool,
    service_invocation: bool,
) -> bool {
    #[cfg(target_os = "linux")]
    {
        service_invocation
            && !paths.is_portable()
            && !foreground_only
            && !isolated
            && !window_owned
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (
            paths,
            foreground_only,
            isolated,
            window_owned,
            service_invocation,
        );
        true
    }
}

#[cfg(target_os = "linux")]
fn in_kova_service() -> bool {
    static IN_SERVICE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IN_SERVICE.get_or_init(|| {
        std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|cgroups| {
            cgroups
                .lines()
                .any(|line| line.split('/').any(|part| part == "kova.service"))
        })
    })
}

#[cfg(not(target_os = "linux"))]
fn in_kova_service() -> bool {
    false
}

fn daemon_source_allowed(paths: &KovaPaths, foreground_only: bool) -> bool {
    service_source_allowed(
        paths,
        foreground_only,
        kova_core::paths::Locations::isolated(),
        std::env::var_os("KOVA_WINDOW_PIPE").is_some(),
        in_kova_service(),
    )
}

pub(crate) async fn daemon_logs(paths: &KovaPaths, foreground_only: bool) -> Vec<String> {
    if daemon_source_allowed(paths, foreground_only)
        && let Some(rows) = service_log(paths).await.filter(|rows| !rows.is_empty())
    {
        return rows;
    }
    runtime_logs()
}

#[cfg(feature = "ui")]
pub(crate) async fn panel_logs() -> Option<String> {
    let paths = KovaPaths::resolve();
    let rows = daemon_selected_logs(&paths).await?;
    let start = rows.len().saturating_sub(150);
    (!rows.is_empty()).then(|| rows[start..].join("\n"))
}

#[cfg(feature = "ui")]
async fn daemon_selected_logs(paths: &KovaPaths) -> Option<Vec<String>> {
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        crate::ipc::send_request(paths, &kova_core::ControlRequest::PanelLogs),
    )
    .await
    .ok()?
    .ok()?;
    let kova_core::ControlResponse::Ok {
        message: Some(message),
        ..
    } = response
    else {
        return None;
    };
    let rows: Vec<String> = serde_json::from_str(&message).ok()?;
    Some(
        rows.into_iter()
            .filter_map(|line| sanitize(&line))
            .take(CAP)
            .collect(),
    )
}

#[cfg(target_os = "linux")]
async fn service_log(_paths: &KovaPaths) -> Option<Vec<String>> {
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
async fn service_log(paths: &KovaPaths) -> Option<Vec<String>> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(paths.state_dir.join("daemon.log"))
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
    let paths = KovaPaths::resolve();
    let foreground_only = KovaConfig::load(&paths).is_ok_and(|cfg| cfg.panel.foreground_only);
    let service_allowed = daemon_source_allowed(&paths, foreground_only);
    if source == "service" && !service_allowed {
        return Err("No Kova service log available. Try runtime.".into());
    }
    let logs = if source == "runtime" || (source == "auto" && !service_allowed) {
        None
    } else {
        service_log(&paths).await.filter(|v| !v.is_empty())
    };
    let (origin, rows) = match logs {
        Some(v) => ("service", v),
        None if source == "service" => {
            return Err("No Kova service log available. Try runtime.".into());
        }
        None => ("runtime", runtime_logs()),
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

#[test]
fn stdout_and_service_reader_only_expose_canonical_events() {
    let stamp = "2026-12-19T09:21:00.123456Z";
    for level in ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"] {
        for (raw, expected) in [
            ("WASAPI capture: SECRET", "WASAPI capture"),
            (
                "User voice turn transcript=SECRET chars=123",
                "User voice turn",
            ),
            ("Brain request failed reason=SECRET", "Brain request failed"),
            (
                "Brain reply received chars=42 error=SECRET",
                "Brain reply received chars=42",
            ),
            ("Brain reply received chars=+123", "Brain reply received"),
            (
                "Brain reply received chars=4294967296",
                "Brain reply received",
            ),
            (
                "Voice capture ended reason=\"\"limit\"\" quiet_ms=123",
                "Voice capture ended",
            ),
            (
                "Voice capture ended reason=\"keyword\" quiet_ms=45 audio_ms=900 SECRET",
                "Voice capture ended reason=keyword quiet_ms=45 audio_ms=900",
            ),
            ("Wake word detectedSECRET", "[details withheld]"),
            ("https://SECRET/path token=SECRET", "[details withheld]"),
        ] {
            let raw = format!("{stamp} {level} kova::SECRET: {raw}\nSECRET\n");
            let expected = format!("{stamp} {level} kova: {expected}");
            let mut out = Vec::new();
            let retained = write_filtered(raw.as_bytes(), &mut out).unwrap().unwrap();
            assert_eq!(retained, expected);
            assert_eq!(out, format!("{expected}\n").as_bytes());
            assert_eq!(sanitize(&retained), Some(expected.clone()));
            assert_eq!(
                raw.lines().filter_map(sanitize).collect::<Vec<_>>(),
                [expected]
            );
        }
    }
}

#[test]
fn invalid_headers_and_unstructured_bytes_never_reach_stdout() {
    let mut out = Vec::new();
    for raw in [
        "SECRET",
        "12345Z INFO kova: SECRET",
        "2026-02-30T09:21:00Z INFO kova: SECRET",
        "2026-12-19T09:21:00Z SECRET kova: SECRET",
        "2026-12-19T09:21:00Z DEBUG kovaSECRET: SECRET",
        "2026-12-19T09:21:00Z TRACE kova:::SECRET: SECRET",
        "2026-12-19T09:21:00Z TRACE reqwest: SECRET",
    ] {
        assert!(write_filtered(raw.as_bytes(), &mut out).unwrap().is_none());
    }
    assert!(write_filtered(b"\xffSECRET", &mut out).unwrap().is_none());
    assert!(out.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn portable_foreground_and_manual_profiles_never_read_the_shared_service_journal() {
    let dir = tempfile::tempdir().unwrap();
    let normal = KovaPaths {
        config_dir: dir.path().join("config"),
        data_dir: dir.path().join("data"),
        state_dir: dir.path().join("state"),
        runtime_dir: dir.path().join("run"),
    };
    // A manually launched foreground daemon is not the systemd service, even
    // when foreground_only is false.
    assert!(!service_source_allowed(&normal, false, false, false, false));
    assert!(service_source_allowed(&normal, false, false, false, true));
    assert!(!service_source_allowed(&normal, true, false, false, true));
    assert!(!service_source_allowed(&normal, false, true, false, true));
    assert!(!service_source_allowed(&normal, false, false, true, true));

    let portable = KovaPaths::beside(dir.path());
    std::fs::create_dir_all(portable.data_dir.parent().unwrap()).unwrap();
    std::fs::write(portable.data_dir.parent().unwrap().join("portable"), b"Kova v1\n")
        .unwrap();
    assert!(portable.is_portable());
    assert!(!service_source_allowed(&portable, false, false, false, true));
}

#[cfg(all(test, unix, feature = "ui"))]
#[tokio::test]
async fn panel_logs_come_from_the_daemon_ipc_and_are_sanitized() -> anyhow::Result<()> {
    use kova_core::{ControlResponse, RuntimeSnapshot};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let dir = tempfile::tempdir()?;
    let paths = KovaPaths {
        config_dir: dir.path().join("config"),
        data_dir: dir.path().join("data"),
        state_dir: dir.path().join("state"),
        runtime_dir: dir.path().join("run"),
    };
    std::fs::create_dir_all(&paths.runtime_dir)?;
    let listener = tokio::net::UnixListener::bind(paths.control_socket())?;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut line = String::new();
        let mut reader = BufReader::new(read_half);
        reader.read_line(&mut line).await.unwrap();
        assert!(matches!(
            serde_json::from_str::<kova_core::ControlRequest>(line.trim()).unwrap(),
            kova_core::ControlRequest::PanelLogs
        ));
        let rows = serde_json::to_string(&vec![
            "2026-12-19T09:21:00Z INFO kova: Kova daemon ready".to_string(),
            "2026-12-19T09:21:00Z INFO kova: transcript=SECRET".to_string(),
            "raw private output".to_string(),
        ])
        .unwrap();
        let response: ControlResponse = ControlResponse::Ok {
            message: Some(rows),
            snapshot: None::<Box<RuntimeSnapshot>>,
        };
        let mut bytes = serde_json::to_vec(&response).unwrap();
        bytes.push(b'\n');
        write_half.write_all(&bytes).await.unwrap();
        write_half.flush().await.unwrap();
    });
    let rows = daemon_selected_logs(&paths).await.unwrap();
    assert_eq!(
        rows,
        [
            "2026-12-19T09:21:00Z INFO kova: Kova daemon ready",
            "2026-12-19T09:21:00Z INFO kova: [details withheld]",
        ]
    );
    server.await?;
    Ok(())
}
