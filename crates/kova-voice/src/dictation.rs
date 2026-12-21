use kova_core::{KovaConfig, VocabEntry, apply_vocabulary, dictation_text::*};

#[derive(Default)]
pub(super) struct Capture {
    pub raw: bool,
    pub text: String,
    pub samples: usize,
    pub chunk_hold_until: usize,
    pub send: bool,
    #[cfg(feature = "onnx")]
    pub previous: Option<(Vec<f32>, String)>,
}

fn format_body(
    raw: bool,
    body: &str,
    vocabulary: &[VocabEntry],
    formatting: bool,
    symbols: bool,
    fillers: bool,
) -> String {
    if raw {
        body.to_owned()
    } else {
        format_text(
            &apply_vocabulary(body, vocabulary),
            formatting,
            symbols,
            fillers,
        )
    }
}

fn join_body(text: &mut String, body: &str) {
    if !text.is_empty()
        && !body.is_empty()
        && !text.ends_with(char::is_whitespace)
        && !body.starts_with(char::is_whitespace)
        && !body.starts_with([',', '.', '!', '?', ':', ';'])
    {
        text.push(' ');
    }
    text.push_str(body);
}

/// Formatting snapshot for a partial dictation transcript. Building this avoids
/// cloning the full config and lets the transcript transform run off the audio
/// thread while the capture itself continues to own its previous audio.
pub(super) struct PartialFormatter {
    raw: bool,
    vocabulary: Vec<VocabEntry>,
    formatting: bool,
    symbols: bool,
    fillers: bool,
}

impl PartialFormatter {
    pub fn new(raw: bool, cfg: &KovaConfig) -> Self {
        Self {
            raw,
            vocabulary: if raw { Vec::new() } else { cfg.vocabulary.clone() },
            formatting: cfg.dictation.formatting,
            symbols: cfg.dictation.symbols,
            fillers: cfg.dictation.fillers,
        }
    }

    pub fn raw(&self) -> bool {
        self.raw
    }

    pub fn text(&self, transcript: &str) -> Option<String> {
        // Hold back the unfinished last word until more audio arrives.
        let trimmed = transcript.trim();
        let (complete, _) = trimmed.rsplit_once(char::is_whitespace)?;
        Some(format_body(
            self.raw,
            complete.trim_end(),
            &self.vocabulary,
            self.formatting,
            self.symbols,
            self.fillers,
        ))
    }
}

#[cfg(feature = "onnx")]
pub(super) fn confirm_edit(
    previous: &(Vec<f32>, String),
    samples: &[f32],
    text: &str,
    cfg: &KovaConfig,
    stt: &crate::stt::Recognizer,
) -> bool {
    // A keyword alone also fires on "scratch the surface". Require the whole
    // previous segment unchanged and exactly one new command after it.
    const EDIT: &str = "scratch that";
    if samples.len() > 3 * 16000 || text.split_whitespace().count() > 2
        || text.trim().is_empty() || configured_command(text, &cfg.dictation).1.is_some()
        || phrase_suffix(text, &cfg.dictation.send_phrase).is_some()
        || configured_command(EDIT, &cfg.dictation).1 != Some(Command::DeleteLastSentence)
    {
        return false;
    }
    let mut joined = previous.0.clone();
    joined.extend_from_slice(samples);
    let Ok(context) = stt.decode(&joined, true) else { return false };
    if !exact_extension(&previous.1, &context) {
        return false;
    }
    crate::wake_vad_stt::SherpaKwsDetector::load_paths(
        &cfg.voice.kws_model_dir, EDIT, 1.5, 0.25, 12,
    ).ok().and_then(|mut det| det.process_samples(samples))
        .is_some_and(|hit| hit.eq_ignore_ascii_case(EDIT))
}

#[cfg(any(test, feature = "onnx"))]
fn exact_extension(before: &str, combined: &str) -> bool {
    let words = |s: &str| s.split_whitespace().map(|w| {
        w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase()
    }).filter(|w| !w.is_empty()).collect::<Vec<_>>();
    let mut expected = words(before);
    if expected.is_empty() { return false; }
    expected.extend(["scratch".to_owned(), "that".to_owned()]);
    words(combined) == expected
}

#[test]
fn paste_and_send_respects_signature_layout() {
    use kova_core::dictation::Destination;
    let mut cfg = KovaConfig::default();
    cfg.dictation.signature = true;
    cfg.dictation.signature_same_line = false;
    cfg.dictation.spoken_send = true;
    cfg.dictation.destination = Destination::Paste;
    let mut d = Capture::default();
    assert_eq!(d.append("Message. Paste and send.", &cfg), Some(Command::Stop));
    assert!(d.send);
    assert_eq!(d.sign(d.text.clone(), &cfg), ("Message.\nDictated with Kova".into(), Some(8)));
    assert_eq!(d.sign("first\nsecond".into(), &cfg).1, Some(12));
    cfg.dictation.signature_same_line = true;
    assert_eq!(d.sign("Hello".into(), &cfg), ("Hello Dictated with Kova".into(), None));
    cfg.dictation.signature_same_line = false;
    for destination in [Destination::Clipboard, Destination::Scratchpad] {
        cfg.dictation.destination = destination;
        assert_eq!(d.sign("Hello".into(), &cfg).0, "Hello\nDictated with Kova");
    }
}

#[test]
fn contextual_edit_requires_unchanged_prefix_and_isolated_command() {
    assert!(exact_extension("At noon.", "At noon, scratch that!"));
    for text in ["At night. Scratch that.", "At noon. Scratch the surface.",
        "At noon. Scratch that idea.", "At noon. Don't scratch that.", "Scratch that."] {
        assert!(!exact_extension("At noon.", text));
    }
}

#[cfg(all(test, unix, feature = "transcribe"))]
#[test]
#[ignore = "requires installed models and KOVA_EDIT_FIXTURES containing context.wav, positive*.wav, negative*.wav at 16 kHz"]
fn contextual_edit_audio() {
    let root = std::path::PathBuf::from(std::env::var_os("KOVA_EDIT_FIXTURES").unwrap());
    let cfg = KovaConfig::default();
    let stt = crate::stt::Recognizer::load(&cfg).unwrap();
    let read = |path: &std::path::Path| {
        let (rate, audio) = crate::tts::read_wav_mono_f32(path).unwrap();
        assert_eq!(rate, 16000);
        audio
    };
    let audio = read(&root.join("context.wav"));
    let previous = (audio.clone(), stt.transcribe(&audio).unwrap());
    let mut recovered = 0;
    let mut negatives = 0;
    for file in std::fs::read_dir(root).unwrap() {
        let path = file.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if !name.starts_with("positive") && !name.starts_with("negative") { continue; }
        let samples = read(&path);
        let text = stt.transcribe(&samples).unwrap();
        let hit = confirm_edit(&previous, &samples, &text, &cfg, &stt);
        eprintln!("{name}: {text:?} recovered={hit}");
        if name.starts_with("negative") {
            negatives += 1;
            assert!(!hit);
        } else if hit {
            recovered += 1;
        }
    }
    assert!(recovered > 0 && negatives > 0);
}

impl Capture {
    pub fn sign(&self, mut text: String, cfg: &KovaConfig) -> (String, Option<usize>) {
        let mut signature_break = None;
        let d = &cfg.dictation;
        let signature = d.signature_text.trim();
        if !self.raw && d.signature && !signature.is_empty() && !text.trim().is_empty() {
            text.truncate(text.trim_end().len());
            if !d.signature_same_line {
                signature_break = Some(text.len());
            }
            text.push(if d.signature_same_line { ' ' } else { '\n' });
            text.push_str(signature);
        }
        (text, signature_break)
    }
    fn classify<'a>(&self, text: &'a str, cfg: &KovaConfig) -> (&'a str, Option<Command>, bool) {
        let d = &cfg.dictation;
        let (mut body, mut command) = configured_command(text, d);
        if !d.start_by_voice && command == Some(Command::Stop) {
            // An overlapping send phrase must never turn a disabled stop into Enter.
            body = text;
            command = None;
        } else if command.is_none()
            && d.spoken_send
            && !self.raw
            && d.destination == kova_core::dictation::Destination::Paste
            && let Some(prefix) = phrase_suffix(text, &d.send_phrase)
        {
            return (prefix, Some(Command::Stop), true);
        }
        (body, command, false)
    }

    pub fn needs_confirmation(&self, text: &str, cfg: &KovaConfig) -> bool {
        matches!(self.classify(text, cfg).1, Some(Command::Stop | Command::Cancel))
    }

    pub fn append(&mut self, text: &str, cfg: &KovaConfig) -> Option<Command> {
        let (body, command, send) = self.classify(text, cfg);
        self.send = send;
        if command == Some(Command::Cancel) {
            tracing::info!("Dictation cancel matched");
            self.text.clear();
            return command;
        }
        if command == Some(Command::Stop) {
            tracing::info!(send, "Dictation stop matched");
        }
        // Include a terminal edit in the same ordered pass as earlier edits.
        let body = if command == Some(Command::DeleteLastSentence) { text } else { body };
        if self.raw {
            self.append_text(body, cfg);
            return command;
        }
        let mut start = 0;
        for edit in edit_sentences(body, &cfg.dictation) {
            self.append_text(body[start..edit.start].trim(), cfg);
            delete_last_sentence(&mut self.text);
            tracing::info!("Dictation sentence edit matched");
            start = edit.end;
        }
        self.append_text(&body[start..], cfg);
        command.filter(|c| *c != Command::DeleteLastSentence)
    }

    pub fn append_text(&mut self, body: &str, cfg: &KovaConfig) {
        let d = &cfg.dictation;
        let body = format_body(
            self.raw,
            body,
            &cfg.vocabulary,
            d.formatting,
            d.symbols,
            d.fillers,
        );
        join_body(&mut self.text, &body);
    }

    /// Join an already formatted partial transcript with committed dictation
    /// using the same separator rules, without applying edits, commands or a
    /// signature.
    pub fn preview_text(&self, body: &str) -> String {
        let mut preview = self.text.clone();
        join_body(&mut preview, body);
        preview
    }
}

#[test]
fn edit_pause_does_not_commit_an_ending() {
    let mut cfg = KovaConfig::default();
    cfg.dictation.destination = kova_core::dictation::Destination::Paste;
    cfg.dictation.start_by_voice = true;
    cfg.dictation.spoken_send = true;
    let mut d = Capture::default();
    for ending in ["Paste and send.", "Stop dictation!", "Cancel dictation."] {
        assert!(d.needs_confirmation(ending, &cfg));
        assert!(!d.send);
        assert_eq!(d.append(&format!("{ending} Oh wait."), &cfg), None);
        assert!(!d.send && d.text.contains(ending));
    }
    assert!(!d.needs_confirmation("Scratch that.", &cfg));
    d.append("Scratch that.", &cfg);
    assert!(d.text.ends_with("Cancel dictation."));
}

#[test]
fn stop_phrases_are_text_until_enabled() {
    let mut cfg = KovaConfig::default();
    cfg.dictation.destination = kova_core::dictation::Destination::Paste;
    cfg.dictation.spoken_send = true;
    cfg.dictation.send_phrase = "stop typing".into();
    let mut d = Capture::default();
    assert_eq!(d.append("Please stop typing", &cfg), None);
    assert_eq!(d.text, "Please stop typing");
    assert!(!d.send);
}

#[test]
fn custom_edit_commands_win_over_send() {
    let mut cfg = KovaConfig::default();
    cfg.dictation.start_by_voice = true;
    cfg.dictation.cancel_phrases = "abort, throw it away".into();
    cfg.dictation.delete_phrases = "undo that, remove last".into();
    cfg.dictation.destination = kova_core::dictation::Destination::Paste;
    cfg.dictation.spoken_send = true;
    cfg.dictation.send_phrase = "throw it away, stop typing, remove last".into();
    let mut d = Capture::default();
    d.append("First. Second.", &cfg);
    assert_eq!(d.append("Remove last!", &cfg), None);
    assert_eq!(d.text, "First.");
    assert_eq!(d.append("Stop typing.", &cfg), Some(Command::Stop));
    assert_eq!(
        d.append("Oops, throw it away.", &cfg),
        Some(Command::Cancel)
    );
    assert!(!d.send && d.text.is_empty());
}

#[test]
fn send_phrases_only_trigger_at_the_end_of_normal_paste_dictation() {
    use kova_core::dictation::Destination;
    let mut cfg = KovaConfig::default();
    cfg.dictation.destination = Destination::Paste;
    cfg.dictation.spoken_send = true;
    for phrase in ["YOLO!", "yolo.", "Paste and send."] {
        let mut d = Capture::default();
        assert_eq!(
            d.append(&format!("Ready, {phrase}"), &cfg),
            Some(Command::Stop)
        );
        assert!(d.send);
        assert_eq!(d.text, "Ready");
    }
    let mut d = Capture::default();
    assert_eq!(d.append("Say YOLO tomorrow.", &cfg), None);
    assert!(!d.send);
    assert_eq!(d.append("yolo", &cfg), Some(Command::Stop));
    assert!(d.send);
    assert_eq!(d.text, "Say YOLO tomorrow.");
    cfg.dictation.send_phrase = "send, , go ahead and send".into();
    let mut d = Capture::default();
    assert_eq!(
        d.append("Ready go ahead and send", &cfg),
        Some(Command::Stop)
    );
    assert_eq!(d.text, "Ready");
    assert!(d.send);
    for (raw, enabled, phrase) in [
        (false, true, "YOLO"),
        (true, true, "send"),
        (false, false, "send"),
    ] {
        cfg.dictation.spoken_send = enabled;
        let mut d = Capture {
            raw,
            ..Default::default()
        };
        assert_eq!(d.append(phrase, &cfg), None);
        assert!(!d.send);
    }
}

#[test]
fn spoken_send_is_explicit_and_only_for_paste() {
    let mut cfg = KovaConfig::default();
    cfg.dictation.start_by_voice = true;
    cfg.dictation.spoken_send = true;
    let mut d = Capture::default();
    assert_eq!(d.append("Please paste and send", &cfg), None);
    cfg.dictation.destination = kova_core::dictation::Destination::Paste;
    let mut d = Capture::default();
    assert_eq!(d.append("Okay, paste and send.", &cfg), Some(Command::Stop));
    assert!(d.send);
    assert_eq!(d.text, "Okay");
    let mut d = Capture::default();
    assert_eq!(d.append("Okay, stop dictation.", &cfg), Some(Command::Stop));
    assert!(!d.send);
    cfg.dictation.signature = true;
    cfg.dictation.signature_text = "Sent by Alex".into();
    cfg.dictation.signature_same_line = false;
    assert_eq!(d.sign(d.text.clone(), &cfg).0, "Okay\nSent by Alex");
    assert!(d.sign(String::new(), &cfg).0.is_empty());
    d.raw = true;
    assert_eq!(d.sign("Raw".into(), &cfg), ("Raw".into(), None));
}

#[test]
fn edits_within_a_transcript_preserve_following_speech() {
    let mut cfg = KovaConfig::default();
    let mut d = Capture::default();
    let prefix = "Hey, so I'm doing this thing or whatever I also have sentence two that I am worried about But I want to know how this works.";
    d.append(&format!("{prefix} I want to know how that works too. Scratch that. Well scratch that didn't work."), &cfg);
    assert_eq!(d.text, format!("{prefix} Well scratch that didn't work."));
    for text in ["Please scratch that idea.", "He said. \"Scratch that.\"", "Don't scratch that.", "Scratch that didn't work."] {
        let mut d = Capture::default();
        d.append(text, &cfg);
        assert_eq!(d.text, text);
    }
    cfg.dictation.delete_phrases = "undo that".into();
    let mut d = Capture::default();
    d.append("One. Scratch that. Two. Undo that! Three.", &cfg);
    assert_eq!(d.text, "One. Scratch that. Three.");
    cfg.dictation.destination = kova_core::dictation::Destination::Paste;
    cfg.dictation.spoken_send = true;
    cfg.dictation.send_phrase = "undo that".into();
    assert_eq!(d.append("Four. Undo that. Undo that.", &cfg), None);
    assert!(!d.send);
    assert_eq!(d.text, "One. Scratch that.");
    d.raw = true;
    d.append("Four. Undo that.", &cfg);
    assert!(d.text.ends_with("Four. Undo that."));
}

#[cfg(test)]
#[test]
fn commands_stay_local_across_pauses() {
    let mut cfg = KovaConfig::default();
    cfg.dictation.start_by_voice = true;
    let mut cap = Capture::default();
    assert_eq!(cap.append("Stop talking.", &cfg), None);
    assert_eq!(
        cap.append("Open my clipboard. Stop dictation!", &cfg),
        Some(Command::Stop)
    );
    assert_eq!(cap.text, "Stop talking. Open my clipboard.");
    assert_eq!(cap.append("Cancel dictation.", &cfg), Some(Command::Cancel));
    assert!(cap.text.is_empty());
}

#[test]
fn partial_preview_uses_shared_transforms_and_holds_last_word() {
    use kova_core::dictation::Destination;
    let mut cfg = KovaConfig::default();
    cfg.vocabulary.push(VocabEntry {
        term: "Kova".into(),
        sounds_like: vec!["coba".into()],
    });
    cfg.dictation.signature = true;
    cfg.dictation.signature_text = "Sent by Kova".into();
    cfg.dictation.formatting = true;
    cfg.dictation.symbols = true;
    cfg.dictation.fillers = true;
    cfg.dictation.start_by_voice = true;
    cfg.dictation.spoken_send = true;
    cfg.dictation.destination = Destination::Paste;
    let mut d = Capture::default();
    let formatter = PartialFormatter::new(d.raw, &cfg);
    assert_eq!(formatter.text(""), None);
    assert_eq!(formatter.text("hello"), None);
    assert_eq!(
        formatter.text("hello coba comma um world").as_deref(),
        Some("hello Kova,")
    );
    let body = formatter.text("hello coba comma um world again").unwrap();
    assert_eq!(body, "hello Kova, world");
    assert_eq!(d.preview_text(&body), "hello Kova, world");

    d.append("First sentence.", &cfg);
    let body = formatter.text("second coba comma next").unwrap();
    assert_eq!(body, "second Kova,");
    let preview = d.preview_text(&body);
    assert_eq!(preview, "First sentence. second Kova,");
    let mut committed = Capture::default();
    committed.append("First sentence.", &cfg);
    committed.append("second coba comma next", &cfg);
    assert_eq!(committed.text, "First sentence. second Kova, next");
    assert!(committed.text.starts_with(&preview));
}

#[test]
fn partial_preview_defers_edits_commands_signatures_and_mutation() {
    use kova_core::dictation::Destination;
    let mut cfg = KovaConfig::default();
    cfg.dictation.signature = true;
    cfg.dictation.signature_text = "Sent by Kova".into();
    cfg.dictation.start_by_voice = true;
    cfg.dictation.spoken_send = true;
    cfg.dictation.destination = Destination::Paste;
    cfg.dictation.delete_phrases = "scratch that".into();
    cfg.dictation.cancel_phrases = "cancel dictation".into();
    let mut d = Capture::default();
    let formatter = PartialFormatter::new(d.raw, &cfg);
    let body = formatter
        .text("One. Scratch that. Two cancel dictation paste and send done")
        .unwrap();
    assert_eq!(
        body,
        "One. Scratch that. Two cancel dictation paste and send"
    );
    let preview = d.preview_text(&body);
    assert_eq!(preview, body);
    assert!(d.text.is_empty() && !d.send);

    d.append("Committed", &cfg);
    let body = formatter.text("cancel dictation now").unwrap();
    assert_eq!(body, "cancel dictation");
    assert_eq!(d.preview_text(&body), "Committed cancel dictation");
    assert_eq!(d.text, "Committed");
    assert!(!d.send);
    assert!(!d.text.contains("Sent by Kova"));
}

#[test]
fn raw_partial_preview_preserves_spoken_words_and_uses_shared_join() {
    let mut cfg = KovaConfig::default();
    cfg.vocabulary.push(VocabEntry {
        term: "Kova".into(),
        sounds_like: vec!["coba".into()],
    });
    cfg.dictation.signature = true;
    let mut raw = Capture {
        raw: true,
        ..Default::default()
    };
    let formatter = PartialFormatter::new(raw.raw, &cfg);
    let body = formatter.text("um coba comma new line end").unwrap();
    assert_eq!(body, "um coba comma new line");
    assert_eq!(raw.preview_text(&body), "um coba comma new line");
    raw.append_text("Committed", &cfg);
    assert_eq!(raw.text, "Committed");
    assert_eq!(
        raw.preview_text(&body),
        "Committed um coba comma new line"
    );
}

#[test]
fn partial_preview_join_matches_append_text_boundaries() {
    let cfg = KovaConfig::default();
    for (committed, body) in [
        ("", "second"),
        ("First.", "second"),
        ("First.\n", "second"),
        ("First", ", second"),
    ] {
        let mut appended = Capture::default();
        appended.text = committed.into();
        appended.append_text(body, &cfg);
        let mut previewed = Capture::default();
        previewed.text = committed.into();
        assert_eq!(previewed.preview_text(body), appended.text);
    }
}
