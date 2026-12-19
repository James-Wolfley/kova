use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Assistant,
    Dictation,
    Both,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Destination {
    #[default]
    Clipboard,
    Paste,
    Scratchpad,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    pub destination: Destination,
    pub wake: bool,
    pub start_by_voice: bool,
    pub start_phrases: String,
    pub cancel_phrases: String,
    pub delete_phrases: String,
    pub preview_stats: bool,
    pub continuous: bool,
    pub formatting: bool,
    pub symbols: bool,
    pub fillers: bool,
    pub history_days: u32,
    pub stop_phrase: String,
    pub live_text: bool,
    pub yolo: bool,
    pub spoken_send: bool,
    pub send_phrase: String,
    pub signature: bool,
    pub signature_text: String,
    pub signature_same_line: bool,
    pub keep_clipboard: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Assistant,
            destination: Destination::Clipboard,
            wake: true,
            start_by_voice: false,
            start_phrases: "start dictation, start typing, take a note, begin dictation".into(),
            cancel_phrases: "cancel dictation, discard dictation".into(),
            delete_phrases: "delete last sentence, scratch that".into(),
            preview_stats: false,
            continuous: true,
            formatting: true,
            symbols: true,
            fillers: true,
            history_days: 0,
            stop_phrase: "stop dictation, finish dictation, stop typing".into(),
            live_text: true,
            yolo: false,
            keep_clipboard: true,
            spoken_send: false,
            send_phrase: "paste and send, YOLO".into(),
            signature: false,
            signature_text: "Dictated with Kova".into(),
            signature_same_line: true,
        }
    }
}

impl Settings {
    pub fn valid_start(s: &str) -> bool {
        s.bytes().any(|b| b.is_ascii_alphabetic())
            && s.bytes()
                .all(|b| b.is_ascii_alphabetic() || matches!(b, b' ' | b'\''))
    }

    pub fn starts(&self) -> impl Iterator<Item = String> + '_ {
        self.start_phrases
            .split(',')
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| Self::valid_start(s))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Toggle,
    Test,
    Stop,
    Cancel,
    Raw,
    CopyLast,
    ReadClipboard,
    Clear,
    Delete(u64),
    Copy(u64),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    #[serde(default)]
    pub stats: PreviewStats,
    pub active: bool,
    pub status: String,
    pub preview: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewStats {
    pub updates: usize,
    pub revisions: usize,
    pub largest_backtrack: usize,
}

impl PreviewStats {
    pub fn record(&mut self, previous: &str, next: &str) {
        self.updates += 1;
        let shared = previous
            .split_whitespace()
            .zip(next.split_whitespace())
            .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
            .count();
        let backtrack = previous.split_whitespace().count() - shared;
        if backtrack > 0 {
            self.revisions += 1;
            self.largest_backtrack = self.largest_backtrack.max(backtrack);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub timestamp_ms: u64,
    pub text: String,
}

#[test]
fn preview_stats_distinguish_extensions_from_corrections() {
    let mut stats = PreviewStats::default();
    stats.record("one", "One two three");
    stats.record("One two three", "One other word");
    assert_eq!(
        (stats.updates, stats.revisions, stats.largest_backtrack),
        (2, 1, 2)
    );
}
