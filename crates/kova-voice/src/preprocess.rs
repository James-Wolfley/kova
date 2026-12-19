use std::sync::LazyLock;

use regex::Regex;

const VALID_ORPHEUS_TAGS: &[&str] = &[
    "laugh", "chuckle", "sigh", "cough", "sniffle", "groan", "yawn", "gasp",
];

/// Keep the transcript of a spoken answer readable without changing Markdown.
pub fn spoken_caption(raw: &str) -> String {
    let mut caption = raw.to_owned();
    for tag in VALID_ORPHEUS_TAGS {
        caption = caption.replace(&format!("<{tag}>"), "");
    }
    caption.trim().to_owned()
}

#[test]
fn expressive_caption_preserves_content() {
    assert_eq!(
        spoken_caption("<chuckle> Ook! **Bananas** <gasp>"),
        "Ook! **Bananas**"
    );
}

static CODE_BLOCK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```.*?```").expect("valid regex"));
static INLINE_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`([^`]+)`").expect("valid regex"));
static MD_LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]\([^)]+\)").expect("valid regex"));
static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://\S+").expect("valid regex"));
static VERSION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bv(\d+)\.(\d+)(?:\.(\d+))?\b").expect("valid regex"));
static ANGLE_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<([^>]+)>").expect("valid regex"));
static BRACKET_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]]+)\]").expect("valid regex"));
static MD_MARKERS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[*_~#]+").expect("valid regex"));
static WHITESPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid regex"));

/// Cleans assistant text for natural TTS playback and enforces Orpheus expressive tags.
pub fn prepare_for_speech(raw: &str, expressive: bool) -> String {
    let mut text = CODE_BLOCK_RE.replace_all(raw, " ").into_owned();
    text = INLINE_CODE_RE.replace_all(&text, "$1").into_owned();
    text = MD_LINK_RE.replace_all(&text, "$1").into_owned();
    text = URL_RE.replace_all(&text, "a link").into_owned();
    text = VERSION_RE
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            let maj = &caps[1];
            let min = &caps[2];
            if let Some(patch) = caps.get(3) {
                format!("version {maj} point {min} point {}", patch.as_str())
            } else {
                format!("version {maj} point {min}")
            }
        })
        .into_owned();

    text = BRACKET_TAG_RE.replace_all(&text, "").into_owned();

    // Strip or filter `<...>` angle-bracket tags.
    text = ANGLE_TAG_RE
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            if !expressive {
                return String::new();
            }
            let inner = caps[1].trim().to_ascii_lowercase();
            if VALID_ORPHEUS_TAGS.contains(&inner.as_str()) {
                format!("<{inner}>")
            } else {
                String::new()
            }
        })
        .into_owned();

    text = MD_MARKERS_RE.replace_all(&text, "").into_owned();
    WHITESPACE_RE.replace_all(text.trim(), " ").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_when_expressive_off_and_keeps_valid_when_on() {
        let input = "Done! <chuckle> Updated **v2.4.5** <invalid> `cargo.toml`.";
        assert_eq!(
            prepare_for_speech(input, false),
            "Done! Updated version 2 point 4 point 5 cargo.toml."
        );
        assert_eq!(
            prepare_for_speech(input, true),
            "Done! <chuckle> Updated version 2 point 4 point 5 cargo.toml."
        );

        assert_eq!(
            prepare_for_speech("[deep sigh] Alright <sigh> done.", true),
            "Alright <sigh> done."
        );
    }
}
