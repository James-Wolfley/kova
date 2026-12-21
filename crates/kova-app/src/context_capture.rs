//! Portable on-demand screen capture (cursor monitor / active window) and clipboard reader
//! (both text and images). Keeps platform-specific commands isolated behind a tiny boundary so
//! Linux Wayland and Windows can share image normalization and privacy controls.

#[cfg(windows)]
#[path = "windows/screen.rs"]
mod screen;

use std::io::Cursor;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbaImage};
use serde::Serialize;
#[cfg(target_os = "linux")]
use serde::Deserialize;

/// Input to the daemon's privacy checks. Neither classifier output nor quoted
/// desktop audio can independently authorize a capture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureIntent {
    pub screen: bool,
    pub clipboard: bool,
}

const NEGATED_PHRASES: &[&str] = &[
    "don't",
    "dont",
    "do not",
    "never",
    "without",
    "stop",
    "tell it",
    "tell the agent",
    "tell that session",
    "send this to",
    "forward this to",
];

const SCREEN_CAPTURE_PHRASES: &[&str] = &[
    "look at my screen",
    "look at the screen",
    "look at this screen",
    "what's on my screen",
    "whats on my screen",
    "what is on my screen",
    "see my screen",
    "check my screen",
    "read my screen",
    "show me on the screen",
    "take a screenshot",
    "grab a screenshot",
    "capture my screen",
    "screenshot my screen",
    "look at my monitor",
    "what's on my monitor",
];

const CLIPBOARD_CAPTURE_PHRASES: &[&str] = &[
    "look at my clipboard",
    "read my clipboard",
    "check my clipboard",
    "what's on my clipboard",
    "what is on my clipboard",
    "what's in my clipboard",
    "read the clipboard",
    "from my clipboard",
    "from the clipboard",
    "summarize my clipboard",
    "what i copied",
    "what i just copied",
    "check this link i copied",
    "check my paste",
];

// "look at my screenshot" may refer to an image already in the conversation or
// a file the user meant to attach. It must never silently authorize a capture.
const EXISTING_SCREENSHOT_PHRASES: &[&str] = &[
    "look at my screenshot",
    "look at the screenshot",
    "look at this screenshot",
    "check my screenshot",
    "check the screenshot",
    "read my screenshot",
    "see my screenshot",
    "what's on my screenshot",
    "what is on my screenshot",
    "what's in my screenshot",
    "what is in my screenshot",
];

fn normalized_phrase(text: &str) -> String {
    let words = text
        .to_lowercase()
        .replace('’', "'")
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!(" {words} ").replace(" screen shot ", " screenshot ")
}

fn has_any_phrase(phrase: &str, patterns: &[&str]) -> bool {
    patterns
        .iter()
        .any(|pattern| phrase.contains(&format!(" {pattern} ")))
}

fn is_negated_phrase(phrase: &str) -> bool {
    has_any_phrase(phrase, NEGATED_PHRASES)
}

impl CaptureIntent {
    /// Resolve positions from the current layout, not the pointer. Even a
    /// generic screenshot request can be qualified later in the sentence.
    pub fn needs_display_selection(text: &str) -> bool {
        let phrase = normalized_phrase(text);
        has_any_phrase(&phrase, &["monitor", "display", "screens", "active window",
            "left screen", "right screen", "other screen", "second screen",
            "first screen", "third screen", "primary screen", "screen number"])
            || phrase.split_once(" screen ").is_some_and(|(_, tail)| {
                tail.starts_with(|c: char| c.is_ascii_digit())
            })
    }

    pub fn intersect(self, other: Self) -> Self {
        Self {
            screen: self.screen && other.screen,
            clipboard: self.clipboard && other.clipboard,
        }
    }

    pub fn from_text(text: &str) -> Self {
        let phrase = normalized_phrase(text);
        // Prefer asking for an attachment over guessing from a negated or relayed request.
        if is_negated_phrase(&phrase) {
            return Self::default();
        }
        Self {
            screen: has_any_phrase(&phrase, SCREEN_CAPTURE_PHRASES)
                || asks_for_display(&phrase),
            clipboard: has_any_phrase(&phrase, CLIPBOARD_CAPTURE_PHRASES),
        }
    }

    pub fn refers_to_existing_screenshot(text: &str) -> bool {
        let phrase = normalized_phrase(text);
        !is_negated_phrase(&phrase)
            && has_any_phrase(&phrase, EXISTING_SCREENSHOT_PHRASES)
    }
}

fn asks_for_display(phrase: &str) -> bool {
    ["look at", "capture", "what's on", "what is on", "check"].iter().any(|verb| {
        let Some((_, rest)) = phrase.split_once(&format!(" {verb} ")) else { return false; };
        let mut words = rest.split_whitespace().peekable();
        words.next_if(|w| matches!(*w, "my" | "the" | "this"));
        words.next_if(|w| matches!(*w, "left" | "right" | "other" | "first" | "second" | "third" | "primary"));
        matches!(words.next(), Some("monitor" | "display" | "screen"))
    })
}

#[test]
fn specific_display_requests_do_not_default_to_the_pointer() {
    for request in ["Look at my left monitor", "Take a screenshot of the right display",
        "What's on my second screen?", "Look at the screen 2"] {
        assert!(CaptureIntent::from_text(request).screen);
        assert!(CaptureIntent::needs_display_selection(request));
    }
    assert!(!CaptureIntent::from_text("Don't look at my left monitor").screen);
    assert!(!CaptureIntent::from_text("Look at my notes about a monitor").screen);
    assert!(!CaptureIntent::needs_display_selection("Look at my screen"));
}

#[test]
fn capture_intent_requires_a_request_in_the_current_and_selected_speech() {
    let previous = CaptureIntent::from_text("Kova, read my clipboard.\nWhat do you think?");
    assert!(previous.clipboard);
    assert_eq!(
        previous.intersect(CaptureIntent::from_text("What do you think?")),
        CaptureIntent::default()
    );
    assert!(CaptureIntent::from_text("Hey Kova, look at my screen.").screen);
    assert_eq!(
        CaptureIntent::from_text("Don't read my clipboard or look at my screen."),
        CaptureIntent::default()
    );
    assert_eq!(
        CaptureIntent::from_text("Tell that session to take a screenshot."),
        CaptureIntent::default()
    );
}

#[test]
fn screen_shot_variant_captures_but_an_existing_screenshot_does_not() {
    assert!(CaptureIntent::from_text("Kova, take a screen shot.").screen);
    assert!(!CaptureIntent::from_text("Kova, take a screenshot.").clipboard);

    let reference = "Kova, look at my screenshot.";
    assert!(!CaptureIntent::from_text(reference).screen);
    assert!(!CaptureIntent::from_text("Look at my screen shot.").screen);
    assert!(CaptureIntent::refers_to_existing_screenshot(reference));
    assert!(CaptureIntent::refers_to_existing_screenshot(
        "What's in my screenshot?"
    ));
    assert!(!CaptureIntent::refers_to_existing_screenshot(
        "Don't look at my screenshot."
    ));
    assert!(!CaptureIntent::refers_to_existing_screenshot(
        "Take a screenshot."
    ));
    assert!(!CaptureIntent::refers_to_existing_screenshot(
        "Look at my screen."
    ));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    CursorMonitor,
    ActiveWindow,
    Monitor(String),
}

impl CaptureTarget {
    pub fn parse(s: &str) -> Result<Self, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("Capture target cannot be empty".into());
        }
        if trimmed.eq_ignore_ascii_case("cursor_monitor") {
            return Ok(Self::CursorMonitor);
        }
        if trimmed.eq_ignore_ascii_case("active_window")
            || trimmed.eq_ignore_ascii_case("window")
            || trimmed.eq_ignore_ascii_case("focused_window")
        {
            return Ok(Self::ActiveWindow);
        }
        if let Some((kind, name)) = trimmed.split_once(':') {
            if kind.trim().eq_ignore_ascii_case("monitor") {
                let name = name.trim();
                if name.is_empty() {
                    return Err("Monitor target requires a monitor name after 'monitor:'".into());
                }
                // Monitor names are case-sensitive and owned so later resolution uses the exact id.
                return Ok(Self::Monitor(name.to_string()));
            }
        }
        Err(format!(
            "Invalid capture target '{s}'. Expected 'cursor_monitor', 'active_window', or 'monitor:<id>'."
        ))
    }
}

/// Bounds in a single desktop coordinate space (physical on Windows, logical on Wayland).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MonitorInfo {
    pub id: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub cursor: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct CapturedImage {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub description: String,
}

impl CapturedImage {
    pub fn to_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(&self.bytes)
    }

    pub fn to_data_uri(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.to_base64())
    }

    pub fn extension(&self) -> &'static str {
        match self.mime.as_str() {
            "image/png" => "png",
            "image/webp" => "webp",
            "image/svg+xml" => "svg",
            _ => "jpg",
        }
    }

    /// Saves this captured image into Kova's media cache directory and prunes old entries
    /// (keeping the newest 80 files) so Kova Chat can render thumbnails cleanly from disk.
    pub fn save_to_cache(&self, dir: &Path, prefix: &str) -> Result<PathBuf, String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create media cache dir: {e}"))?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let safe_prefix: String = prefix
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let path = dir.join(format!("{safe_prefix}-{ts}.{}", self.extension()));
        std::fs::write(&path, &self.bytes)
            .map_err(|e| format!("Failed to write cached image: {e}"))?;
        prune_cache_dir(dir, 80);
        Ok(path)
    }
}

#[derive(Debug, Clone)]
pub enum ClipboardPayload {
    Text(String),
    Image(CapturedImage),
    Empty,
}

#[derive(Debug, Clone)]
pub enum AttachedFilePayload {
    Image {
        image: CapturedImage,
        name: String,
    },
    Text {
        name: String,
        content: String,
    },
    Binary {
        name: String,
        mime: String,
        data_uri: String,
    },
}

/// Loads a user-picked local file so it can be attached to an OpenCode Brain turn:
/// - Raster images (PNG/JPEG/WebP/GIF/BMP/ICO) are normalized/downscaled to JPEG.
/// - UTF-8 text/code files are read safely with truncation.
/// - PDF/SVG/other files (up to 16 MB) are base64-encoded as `data:` URIs.
pub fn load_attached_file(
    path: &Path,
    max_image_width: u32,
    max_text_chars: usize,
) -> Result<AttachedFilePayload, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("'{}' is not a file", path.display()));
    }
    if meta.len() > 16 * 1024 * 1024 {
        return Err(format!(
            "'{}' exceeds the 16 MB attachment limit",
            path.display()
        ));
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment")
        .to_string();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed reading '{}': {e}", path.display()))?;

    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico") {
        let img = normalize_encoded_image(&bytes, max_image_width, format!("Attached image: {name}"))?;
        return Ok(AttachedFilePayload::Image { image: img, name });
    }

    if ext == "pdf" || ext == "svg" {
        let mime = if ext == "pdf" {
            "application/pdf"
        } else {
            "image/svg+xml"
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Ok(AttachedFilePayload::Binary {
            name,
            mime: mime.to_string(),
            data_uri: format!("data:{mime};base64,{b64}"),
        });
    }

    if let Ok(text) = std::str::from_utf8(&bytes) {
        if !text.contains('\0') {
            return Ok(AttachedFilePayload::Text {
                name,
                content: truncate_chars(text, max_text_chars),
            });
        }
    }

    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(AttachedFilePayload::Binary {
        name,
        mime: "application/octet-stream".to_string(),
        data_uri: format!("data:application/octet-stream;base64,{b64}"),
    })
}

/// Returns the names of connected monitors when discoverable on this platform (e.g. `["DP-1", "DP-2"]`).
pub fn list_monitors() -> Vec<String> {
    monitor_layout()
        .map(|layout| layout.into_iter().map(|monitor| monitor.id).collect())
        .unwrap_or_default()
}

/// Returns the current logical monitor layout (position and size already account for
/// scale and rotation). Fails closed instead of inventing an all-screens fallback.
pub fn monitor_layout() -> Result<Vec<MonitorInfo>, String> {
    #[cfg(target_os = "linux")]
    {
        monitor_layout_linux()
    }
    #[cfg(windows)]
    { screen::monitor_layout() }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Err("Monitor layout discovery is not implemented for this OS yet.".into())
    }
}

fn normalized_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.05 {
        scale
    } else {
        1.0
    }
}

fn is_rotated_transform(transform: u8) -> bool {
    matches!(transform, 1 | 3 | 5 | 7)
}

fn monitor_logical_size(width: i32, height: i32, scale: f32, rotated: bool) -> Option<(i32, i32)> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let scale = normalized_scale(scale);
    let (w, h) = if rotated {
        (height, width)
    } else {
        (width, height)
    };
    Some((
        (w as f32 / scale).round().max(1.0) as i32,
        (h as f32 / scale).round().max(1.0) as i32,
    ))
}

fn find_monitor_exact<'a>(layout: &'a [MonitorInfo], name: &str) -> Option<&'a MonitorInfo> {
    layout.iter().find(|monitor| monitor.id == name)
}

/// Never substitute an unrelated monitor when the pointer cannot be located.
pub fn cursor_monitor_name() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            return hyprland_cursor_monitor().map(|(name, _)| name);
        }
        None
    }
    #[cfg(windows)]
    { screen::cursor().map(|m| m.0) }
    #[cfg(not(any(target_os = "linux", windows)))]
    None
}

/// Captures the monitor currently containing the mouse cursor, the active window,
/// or a specifically named monitor.
pub fn capture_screen(target: CaptureTarget, max_width: u32) -> Result<CapturedImage, String> {
    let max_width = max_width.clamp(640, 3840);
    #[cfg(target_os = "linux")]
    {
        capture_screen_linux(target, max_width)
    }
    #[cfg(windows)]
    { screen::capture(target, max_width) }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (target, max_width);
        Err("Screen capture backend is not implemented for this OS yet (planned via xcap).".into())
    }
}

/// Reads the system clipboard — returning an image if one is copied, otherwise text.
/// Uses cross-platform `arboard` first (Linux Wayland/X11, Windows, macOS) and falls back to
/// `wl-paste` on Linux Wayland compositors where `arboard` cannot read clipboard offers.
pub fn read_clipboard(max_image_width: u32, max_text_chars: usize) -> Result<ClipboardPayload, String> {
    let max_image_width = max_image_width.clamp(640, 3840);
    let max_text_chars = max_text_chars.clamp(256, 64_000);

    // 1. Portable Rust clipboard via arboard.
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if let Ok(img) = cb.get_image() {
            if img.width > 0 && img.height > 0 {
                if let Some(rgba) =
                    RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())
                {
                    let captured = encode_normalized_jpeg(
                        DynamicImage::ImageRgba8(rgba),
                        max_image_width,
                        "Clipboard image".into(),
                    )?;
                    return Ok(ClipboardPayload::Image(captured));
                }
            }
        }
        if let Ok(text) = cb.get_text() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Ok(ClipboardPayload::Text(truncate_chars(trimmed, max_text_chars)));
            }
        }
    }

    // 2. Linux Wayland fallback (`wl-paste`) for compositors where arboard data-control is unavailable.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return read_clipboard_wl_paste(max_image_width, max_text_chars);
    }

    Ok(ClipboardPayload::Empty)
}

/// Persists a `data:image/...;base64,...` URI into the local media cache directory and returns
/// its on-disk path so Rune's `ImageCache::file` can display it natively.
pub fn cache_data_uri_image(dir: &Path, data_uri: &str, prefix: &str) -> Result<PathBuf, String> {
    let rest = data_uri
        .strip_prefix("data:")
        .ok_or_else(|| "Not a data URI".to_string())?;
    let (meta, payload) = rest
        .split_once(',')
        .ok_or_else(|| "Malformed data URI".to_string())?;
    if !meta.contains(";base64") {
        return Err("Only base64 data URIs are supported for cached images".into());
    }
    let mime = meta.split(';').next().unwrap_or("image/png").trim().to_string();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .map_err(|e| format!("Invalid base64 image data: {e}"))?;
    let cap = CapturedImage {
        bytes,
        mime,
        width: 0,
        height: 0,
        description: "Reply image".into(),
    };
    cap.save_to_cache(dir, prefix)
}

/// Downloads an `http://` or `https://` image URL into the local media cache directory so both
/// Kova Chat and the HUD Overlay can render it instantly via `ImageCache::file` without blocking UI frames.
pub fn cache_remote_image(dir: &Path, url: &str, prefix: &str) -> Result<PathBuf, String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err("Not an HTTP(S) image URL".into());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .user_agent("Mozilla/5.0 (X11; Linux x86_64) KovaAssistant/1.0")
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let resp = client
        .get(trimmed)
        .send()
        .map_err(|e| format!("Failed to fetch image {trimmed}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Image HTTP {} for {trimmed}", resp.status()));
    }
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let bytes = resp
        .bytes()
        .map_err(|e| format!("Failed to read image bytes: {e}"))?;
    if bytes.is_empty() || bytes.len() > 10 * 1024 * 1024 {
        return Err(format!("Image size out of bounds ({} bytes)", bytes.len()));
    }
    let mime = if ct.starts_with("image/") {
        ct
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png".to_string()
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg".to_string()
    } else if bytes.starts_with(b"RIFF") && bytes.len() >= 12 && &bytes[8..12] == b"WEBP" {
        "image/webp".to_string()
    } else if bytes.starts_with(b"GIF8") {
        "image/gif".to_string()
    } else if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        "image/svg+xml".to_string()
    } else {
        return Err(format!("URL did not return an image (content-type={ct})"));
    };
    let cap = CapturedImage {
        bytes: bytes.to_vec(),
        mime,
        width: 0,
        height: 0,
        description: "Remote reply image".into(),
    };
    cap.save_to_cache(dir, prefix)
}

/// Scans Markdown outside fenced code blocks for inline `![alt](https://...)` images, downloads
/// each remote image into `dir` using `resolver`, and rewrites the URL to the local cached path.
pub fn rewrite_markdown_remote_images<F>(markdown: &str, mut resolver: F) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let mut out = String::with_capacity(markdown.len());
    let mut in_fence = false;
    for (idx, line) in markdown.split_inclusive('\n').enumerate() {
        let _ = idx;
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence || !line.contains("![") {
            out.push_str(line);
            continue;
        }

        let mut cursor = 0usize;
        let bytes = line.as_bytes();
        while cursor < bytes.len() {
            let Some(rel_bang) = line[cursor..].find("![") else {
                out.push_str(&line[cursor..]);
                break;
            };
            let bang = cursor + rel_bang;
            out.push_str(&line[cursor..bang]);
            let after_alt_open = bang + 2;
            let Some(rel_alt_close) = line[after_alt_open..].find("](") else {
                out.push_str(&line[bang..]);
                break;
            };
            let url_start = after_alt_open + rel_alt_close + 2;
            let Some(rel_url_end) = line[url_start..].find(')') else {
                out.push_str(&line[bang..]);
                break;
            };
            let url_end = url_start + rel_url_end;
            let raw_target = line[url_start..url_end].trim();
            // Strip optional Markdown title (`url "title"`) and angle brackets (`<url>`).
            let raw_url = raw_target
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_start_matches('<')
                .trim_end_matches('>');
            if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
                if let Some(local) = resolver(raw_url) {
                    out.push_str(&line[bang..url_start]);
                    out.push_str(&local);
                    out.push(')');
                    cursor = url_end + 1;
                    continue;
                }
            }
            out.push_str(&line[bang..=url_end]);
            cursor = url_end + 1;
        }
    }
    out
}

/// Convenience wrapper that downloads and caches all inline `http(s)://` images in `markdown`.
pub fn cache_markdown_remote_images(dir: &Path, markdown: &str) -> String {
    let mut seen: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    rewrite_markdown_remote_images(markdown, |url| {
        if let Some(cached) = seen.get(url) {
            return cached.clone();
        }
        let res = cache_remote_image(dir, url, "web")
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        seen.insert(url.to_string(), res.clone());
        res
    })
}

#[cfg(target_os = "linux")]
fn capture_screen_linux(target: CaptureTarget, max_width: u32) -> Result<CapturedImage, String> {
    let is_hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some();

    match target {
        CaptureTarget::ActiveWindow => {
            if !is_hyprland {
                return Err(
                    "Active window capture on Linux requires Hyprland (`hyprctl` + `grim`)."
                        .into(),
                );
            }
            let (geom, title) = hyprland_active_window_geometry()
                .ok_or_else(|| "Cannot determine the active window geometry.".to_string())?;
            let raw = run_grim(&["-g", &geom, "-t", "png", "-"])?;
            let desc = if title.is_empty() {
                "Active window screenshot".to_string()
            } else {
                format!("Active window screenshot ({title})")
            };
            normalize_encoded_image(&raw, max_width, desc)
        }
        CaptureTarget::CursorMonitor => {
            if !is_hyprland {
                return Err(
                    "Cursor monitor capture on Linux requires Hyprland (`hyprctl` + `grim`)."
                        .into(),
                );
            }
            let (mon_name, desc) = hyprland_cursor_monitor()
                .ok_or_else(|| "Cannot determine the monitor under the cursor.".to_string())?;
            let raw = run_grim(&["-o", &mon_name, "-t", "png", "-"])?;
            normalize_encoded_image(&raw, max_width, desc)
        }
        CaptureTarget::Monitor(name) => {
            let layout = monitor_layout()?;
            let monitor = find_monitor_exact(&layout, &name)
                .ok_or_else(|| format!("Monitor '{name}' was not found."))?;
            let raw = run_grim(&["-o", &monitor.id, "-t", "png", "-"])?;
            normalize_encoded_image(
                &raw,
                max_width,
                format!("Monitor {} screenshot", monitor.id),
            )
        }
    }
}

#[cfg(target_os = "linux")]
fn monitor_layout_linux() -> Result<Vec<MonitorInfo>, String> {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        match hyprland_monitor_layout() {
            Ok(layout) => return Ok(layout),
            Err(hypr_error) => {
                return wlr_randr_layout().map_err(|wlr_error| {
                    format!(
                        "Hyprland monitor layout failed ({hypr_error}); wlr-randr fallback failed ({wlr_error})"
                    )
                });
            }
        }
    }
    wlr_randr_layout()
}

#[cfg(target_os = "linux")]
fn run_grim(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("grim")
        .args(args)
        .output()
        .map_err(|e| format!("Failed to run `grim` (is grim installed?): {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("`grim` failed: {stderr}"));
    }
    if out.stdout.is_empty() {
        return Err("`grim` returned empty image bytes".into());
    }
    Ok(out.stdout)
}

#[cfg(target_os = "linux")]
fn read_clipboard_wl_paste(
    max_image_width: u32,
    max_text_chars: usize,
) -> Result<ClipboardPayload, String> {
    let types_out = Command::new("wl-paste")
        .arg("--list-types")
        .output()
        .map_err(|e| format!("Failed to run `wl-paste`: {e}"))?;
    if !types_out.status.success() {
        return Ok(ClipboardPayload::Empty);
    }
    let types = String::from_utf8_lossy(&types_out.stdout);
    let image_mime = ["image/png", "image/jpeg", "image/webp"]
        .into_iter()
        .find(|m| types.lines().any(|line| line.trim() == *m));

    if let Some(mime) = image_mime {
        let out = Command::new("wl-paste")
            .args(["--type", mime])
            .output()
            .map_err(|e| format!("Failed to read clipboard image via `wl-paste`: {e}"))?;
        if out.status.success() && !out.stdout.is_empty() {
            let cap = normalize_encoded_image(&out.stdout, max_image_width, "Clipboard image".into())?;
            return Ok(ClipboardPayload::Image(cap));
        }
    }

    let text_out = Command::new("wl-paste")
        .arg("--no-newline")
        .output()
        .map_err(|e| format!("Failed to read clipboard text via `wl-paste`: {e}"))?;
    if text_out.status.success() {
        let text = String::from_utf8_lossy(&text_out.stdout);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Ok(ClipboardPayload::Text(truncate_chars(trimmed, max_text_chars)));
        }
    }
    Ok(ClipboardPayload::Empty)
}

#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
struct HyprCursorPos {
    x: i32,
    y: i32,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
struct HyprMonitor {
    name: String,
    #[serde(default)]
    description: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    #[serde(default = "default_scale")]
    scale: f32,
    #[serde(default)]
    transform: u8,
    #[serde(default)]
    focused: bool,
}

#[cfg(target_os = "linux")]
fn default_scale() -> f32 {
    1.0
}

#[cfg(target_os = "linux")]
fn default_true() -> bool {
    true
}

#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
struct HyprActiveWindow {
    at: [i32; 2],
    size: [i32; 2],
    #[serde(default)]
    title: String,
}

#[cfg(target_os = "linux")]
fn select_hyprland_monitor<'a>(
    cursor: &HyprCursorPos,
    monitors: &'a [HyprMonitor],
) -> Option<&'a HyprMonitor> {
    // Prefer the monitor whose logical rectangle contains the cursor position.
    monitors.iter().find(|m| {
        let Some((log_w, log_h)) = monitor_logical_size(
            m.width,
            m.height,
            m.scale,
            is_rotated_transform(m.transform),
        ) else {
            return false;
        };
        cursor.x >= m.x && cursor.x < m.x + log_w && cursor.y >= m.y && cursor.y < m.y + log_h
    })
}

#[cfg(target_os = "linux")]
fn hypr_monitors_to_layout(
    monitors: &[HyprMonitor],
    cursor: Option<&HyprCursorPos>,
) -> Result<Vec<MonitorInfo>, String> {
    let mut layout = Vec::new();
    for monitor in monitors {
        let Some((width, height)) = monitor_logical_size(
            monitor.width,
            monitor.height,
            monitor.scale,
            is_rotated_transform(monitor.transform),
        ) else {
            continue;
        };
        let cursor_flag = cursor.map(|position| {
            position.x >= monitor.x
                && position.x < monitor.x + width
                && position.y >= monitor.y
                && position.y < monitor.y + height
        });
        layout.push(MonitorInfo {
            id: monitor.name.clone(),
            x: monitor.x,
            y: monitor.y,
            width,
            height,
            cursor: cursor_flag,
        });
    }
    if layout.is_empty() {
        return Err("No active Hyprland monitors were reported.".into());
    }
    Ok(layout)
}

#[cfg(target_os = "linux")]
fn hyprland_monitor_layout() -> Result<Vec<MonitorInfo>, String> {
    let mon_out = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .map_err(|e| format!("Failed to run `hyprctl monitors -j`: {e}"))?;
    if !mon_out.status.success() {
        return Err(format!(
            "`hyprctl monitors -j` failed: {}",
            String::from_utf8_lossy(&mon_out.stderr).trim()
        ));
    }
    let monitors: Vec<HyprMonitor> = serde_json::from_slice(&mon_out.stdout)
        .map_err(|e| format!("Invalid `hyprctl monitors -j` JSON: {e}"))?;
    let cursor = Command::new("hyprctl")
        .args(["cursorpos", "-j"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<HyprCursorPos>(&out.stdout).ok());
    hypr_monitors_to_layout(&monitors, cursor.as_ref())
}

#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
struct WlrRandrOutput {
    name: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    position: Option<serde_json::Value>,
    #[serde(default = "default_scale")]
    scale: f32,
    #[serde(default)]
    transform: serde_json::Value,
    #[serde(default)]
    current_mode: Option<WlrMode>,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
struct WlrMode {
    width: i32,
    height: i32,
}

#[cfg(target_os = "linux")]
fn wlr_transform_code(value: &serde_json::Value) -> u8 {
    match value {
        serde_json::Value::Number(number) => {
            number.as_u64().map(|v| v as u8).unwrap_or(0)
        }
        serde_json::Value::String(text) => {
            let normalized = text.trim().to_ascii_lowercase().replace(['_', ' '], "-");
            match normalized.as_str() {
                "90" | "rotate-90" => 1,
                "180" | "rotate-180" => 2,
                "270" | "rotate-270" => 3,
                "flipped" | "flip" => 4,
                "flipped-90" | "flip-90" => 5,
                "flipped-180" | "flip-180" => 6,
                "flipped-270" | "flip-270" => 7,
                _ => 0,
            }
        }
        _ => 0,
    }
}

#[cfg(target_os = "linux")]
fn wlr_position(value: Option<&serde_json::Value>) -> (i32, i32) {
    match value {
        Some(serde_json::Value::Object(map)) => (
            map.get("x").and_then(serde_json::Value::as_i64).unwrap_or(0) as i32,
            map.get("y").and_then(serde_json::Value::as_i64).unwrap_or(0) as i32,
        ),
        Some(serde_json::Value::Array(values)) if values.len() >= 2 => (
            values[0].as_i64().unwrap_or(0) as i32,
            values[1].as_i64().unwrap_or(0) as i32,
        ),
        _ => (0, 0),
    }
}

#[cfg(target_os = "linux")]
fn wlr_outputs_to_layout(outputs: &[WlrRandrOutput]) -> Result<Vec<MonitorInfo>, String> {
    let mut layout = Vec::new();
    for output in outputs {
        if !output.enabled {
            continue;
        }
        let Some(mode) = output.current_mode.as_ref() else {
            continue;
        };
        let Some((width, height)) = monitor_logical_size(
            mode.width,
            mode.height,
            output.scale,
            is_rotated_transform(wlr_transform_code(&output.transform)),
        ) else {
            continue;
        };
        let (x, y) = wlr_position(output.position.as_ref());
        layout.push(MonitorInfo {
            id: output.name.clone(),
            x,
            y,
            width,
            height,
            cursor: None,
        });
    }
    if layout.is_empty() {
        return Err("No enabled outputs were reported by wlr-randr.".into());
    }
    Ok(layout)
}

#[cfg(target_os = "linux")]
fn wlr_randr_layout() -> Result<Vec<MonitorInfo>, String> {
    let out = Command::new("wlr-randr")
        .arg("--json")
        .output()
        .map_err(|e| format!("Failed to run `wlr-randr --json`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`wlr-randr --json` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let outputs: Vec<WlrRandrOutput> = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Invalid `wlr-randr --json` output: {e}"))?;
    wlr_outputs_to_layout(&outputs)
}

#[cfg(target_os = "linux")]
fn hyprland_cursor_monitor() -> Option<(String, String)> {
    let cur_out = Command::new("hyprctl")
        .args(["cursorpos", "-j"])
        .output()
        .ok()?;
    let mon_out = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .ok()?;
    if !cur_out.status.success() || !mon_out.status.success() {
        return None;
    }
    let cursor: HyprCursorPos = serde_json::from_slice(&cur_out.stdout).ok()?;
    let monitors: Vec<HyprMonitor> = serde_json::from_slice(&mon_out.stdout).ok()?;
    let mon = select_hyprland_monitor(&cursor, &monitors)?;
    let desc = if mon.description.trim().is_empty() {
        format!("Monitor {} under cursor", mon.name)
    } else {
        format!("Monitor {} ({}) under cursor", mon.name, mon.description.trim())
    };
    Some((mon.name.clone(), desc))
}

#[cfg(target_os = "linux")]
fn hyprland_active_window_geometry() -> Option<(String, String)> {
    let out = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let win: HyprActiveWindow = serde_json::from_slice(&out.stdout).ok()?;
    if win.size[0] <= 0 || win.size[1] <= 0 {
        return None;
    }
    Some((
        format!("{},{} {}x{}", win.at[0], win.at[1], win.size[0], win.size[1]),
        win.title.trim().to_string(),
    ))
}

fn normalize_encoded_image(
    raw_bytes: &[u8],
    max_width: u32,
    description: String,
) -> Result<CapturedImage, String> {
    let img = image::load_from_memory(raw_bytes)
        .map_err(|e| format!("Failed to decode captured image: {e}"))?;
    encode_normalized_jpeg(img, max_width, description)
}

fn encode_normalized_jpeg(
    img: DynamicImage,
    max_width: u32,
    description: String,
) -> Result<CapturedImage, String> {
    let resized = if img.width() > max_width {
        let new_h = ((img.height() as u64 * max_width as u64) / img.width().max(1) as u64)
            .max(1) as u32;
        img.resize_exact(max_width, new_h, FilterType::Triangle)
    } else {
        img
    };
    let width = resized.width();
    let height = resized.height();
    let rgb = resized.to_rgb8();
    let mut buf = Cursor::new(Vec::with_capacity((width * height / 6) as usize));
    let mut enc = JpegEncoder::new_with_quality(&mut buf, 84);
    enc.encode_image(&rgb)
        .map_err(|e| format!("Failed to encode JPEG screenshot: {e}"))?;
    let bytes = buf.into_inner();
    // Sanity fallback: if JPEG encoding ever failed to produce bytes, fall back to PNG.
    if bytes.is_empty() {
        let mut png_buf = Cursor::new(Vec::new());
        resized
            .write_to(&mut png_buf, ImageFormat::Png)
            .map_err(|e| format!("Failed to encode PNG screenshot: {e}"))?;
        return Ok(CapturedImage {
            bytes: png_buf.into_inner(),
            mime: "image/png".to_string(),
            width,
            height,
            description,
        });
    }
    Ok(CapturedImage {
        bytes,
        mime: "image/jpeg".to_string(),
        width,
        height,
        description,
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for ch in s.chars() {
        if count >= max_chars {
            out.push_str("\n...[truncated]");
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

fn prune_cache_dir(dir: &Path, keep_newest: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            Some((modified, e.path()))
        })
        .collect();
    if files.len() <= keep_newest {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in files.into_iter().skip(keep_newest) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn selects_hyprland_monitor_under_cursor_including_scale_and_rotation() {
        let monitors = vec![
            HyprMonitor {
                name: "DP-1".into(),
                description: "Left 4K".into(),
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
                scale: 1.5, // logical 2560x1440
                transform: 0,
                focused: true,
            },
            HyprMonitor {
                name: "DP-2".into(),
                description: "Right Vertical".into(),
                x: 2560,
                y: 0,
                width: 2560,
                height: 1440,
                scale: 1.0,
                transform: 1, // 90 deg -> logical 1440x2560
                focused: false,
            },
        ];

        let left = select_hyprland_monitor(&HyprCursorPos { x: 1200, y: 700 }, &monitors).unwrap();
        assert_eq!(left.name, "DP-1");

        let right = select_hyprland_monitor(&HyprCursorPos { x: 3000, y: 2000 }, &monitors).unwrap();
        assert_eq!(right.name, "DP-2");

        assert!(select_hyprland_monitor(&HyprCursorPos { x: 9999, y: 9999 }, &monitors).is_none());
    }

    #[test]
    fn parses_capture_targets_without_invalid_fallback() {
        assert_eq!(
            CaptureTarget::parse("cursor_monitor"),
            Ok(CaptureTarget::CursorMonitor)
        );
        assert_eq!(
            CaptureTarget::parse(" active_window "),
            Ok(CaptureTarget::ActiveWindow)
        );
        assert_eq!(
            CaptureTarget::parse("monitor:DP-1"),
            Ok(CaptureTarget::Monitor("DP-1".into()))
        );
        assert_eq!(
            CaptureTarget::parse("MONITOR: DP-2 "),
            Ok(CaptureTarget::Monitor("DP-2".into()))
        );
        assert!(CaptureTarget::parse("").is_err());
        assert!(CaptureTarget::parse("monitor:").is_err());
        assert!(CaptureTarget::parse("monitor:   ").is_err());
        assert!(CaptureTarget::parse("screen").is_err());
        assert!(CaptureTarget::parse("all").is_err());
    }

    #[test]
    fn logical_monitor_size_accounts_for_scale_and_rotation() {
        assert_eq!(monitor_logical_size(3840, 2160, 1.5, false), Some((2560, 1440)));
        assert_eq!(monitor_logical_size(2560, 1440, 1.0, true), Some((1440, 2560)));
        assert_eq!(monitor_logical_size(1920, 1080, 1.25, true), Some((864, 1536)));
        assert_eq!(monitor_logical_size(0, 1080, 1.0, false), None);
        assert_eq!(monitor_logical_size(1920, 1080, 0.0, false), Some((1920, 1080)));
    }

    #[test]
    fn resolves_named_monitor_by_exact_id_only() {
        let layout = vec![
            MonitorInfo {
                id: "DP-1".into(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                cursor: Some(true),
            },
            MonitorInfo {
                id: "DP-10".into(),
                x: 2560,
                y: 0,
                width: 1920,
                height: 1080,
                cursor: Some(false),
            },
        ];
        assert_eq!(find_monitor_exact(&layout, "DP-1").unwrap().id, "DP-1");
        assert!(find_monitor_exact(&layout, "dp-1").is_none());
        assert!(find_monitor_exact(&layout, "DP").is_none());
    }

    #[test]
    fn monitor_info_serializes_logical_layout_fields() {
        let value = serde_json::to_value(MonitorInfo {
            id: "DP-1".into(),
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
            cursor: Some(true),
        })
        .unwrap();
        assert_eq!(value["id"], "DP-1");
        assert_eq!(value["x"], -1920);
        assert_eq!(value["y"], 0);
        assert_eq!(value["width"], 1920);
        assert_eq!(value["height"], 1080);
        assert_eq!(value["cursor"], true);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn builds_hyprland_monitor_layout_with_scale_rotation_and_cursor() {
        let monitors = vec![
            HyprMonitor {
                name: "DP-1".into(),
                description: "Left 4K".into(),
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
                scale: 1.5,
                transform: 0,
                focused: true,
            },
            HyprMonitor {
                name: "DP-2".into(),
                description: "Right Vertical".into(),
                x: 2560,
                y: 0,
                width: 2560,
                height: 1440,
                scale: 1.0,
                transform: 1,
                focused: false,
            },
        ];
        let layout = hypr_monitors_to_layout(&monitors, Some(&HyprCursorPos { x: 3000, y: 2000 }))
            .unwrap();
        assert_eq!(
            layout,
            vec![
                MonitorInfo {
                    id: "DP-1".into(),
                    x: 0,
                    y: 0,
                    width: 2560,
                    height: 1440,
                    cursor: Some(false),
                },
                MonitorInfo {
                    id: "DP-2".into(),
                    x: 2560,
                    y: 0,
                    width: 1440,
                    height: 2560,
                    cursor: Some(true),
                },
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn builds_wlr_randr_monitor_layout_from_json() {
        let outputs: Vec<WlrRandrOutput> = serde_json::from_str(
            r#"[
                {
                    "name": "HDMI-A-1",
                    "enabled": true,
                    "position": {"x": 0, "y": 0},
                    "scale": 1.5,
                    "transform": "90",
                    "current_mode": {"width": 1920, "height": 1080}
                },
                {
                    "name": "eDP-1",
                    "enabled": false,
                    "position": {"x": 1280, "y": 0},
                    "scale": 1.0,
                    "transform": "normal",
                    "current_mode": {"width": 2560, "height": 1600}
                }
            ]"#,
        )
        .unwrap();
        let layout = wlr_outputs_to_layout(&outputs).unwrap();
        assert_eq!(
            layout,
            vec![MonitorInfo {
                id: "HDMI-A-1".into(),
                x: 0,
                y: 0,
                width: 720,
                height: 1280,
                cursor: None,
            }]
        );
    }

    #[test]
    fn downscales_and_encodes_jpeg_data_uri() {
        let raw = DynamicImage::ImageRgba8(RgbaImage::new(2400, 1200));
        let cap = encode_normalized_jpeg(raw, 1200, "test".into()).unwrap();
        assert_eq!(cap.width, 1200);
        assert_eq!(cap.height, 600);
        assert_eq!(cap.mime, "image/jpeg");
        assert!(cap.to_data_uri().starts_with("data:image/jpeg;base64,"));
    }

    #[test]
    fn truncates_utf8_safely() {
        let s = "hello 🌍 world";
        let t = truncate_chars(s, 7);
        assert!(t.starts_with("hello 🌍"));
        assert!(t.ends_with("...[truncated]"));
    }

    #[test]
    fn rewrites_inline_remote_markdown_images_outside_fences() {
        let md = "Intro ![otter](https://example.com/a.jpg)\n```mermaid\nA[\"![skip](https://example.com/b.jpg)\"]\n```\nAfter ![pup](https://example.com/c.png \"Pup\") and ![local](/tmp/x.png)\n";
        let rewritten = rewrite_markdown_remote_images(md, |url| {
            Some(format!("/cache/{}", url.rsplit('/').next().unwrap()))
        });
        assert!(rewritten.contains("![otter](/cache/a.jpg)"));
        assert!(rewritten.contains("![skip](https://example.com/b.jpg)"));
        assert!(rewritten.contains("![pup](/cache/c.png)"));
        assert!(rewritten.contains("![local](/tmp/x.png)"));
    }
}
