use kova_core::{KovaConfig, apply_vocabulary, dictation_text::*};

#[derive(Default)]
pub(super) struct Capture {
    pub raw: bool,
    pub text: String,
    pub samples: usize,
    pub send: bool,
}

impl Capture {
    pub fn sign(&self, mut text: String, cfg: &KovaConfig) -> String {
        let d = &cfg.dictation;
        let signature = d.signature_text.trim();
        if !self.raw && d.signature && !signature.is_empty() && !text.trim().is_empty() {
            text.truncate(text.trim_end().len());
            text.push(if d.signature_same_line { ' ' } else { '\n' });
            text.push_str(signature);
        }
        text
    }
    pub fn append(&mut self, text: &str, cfg: &KovaConfig) -> Option<Command> {
        let d = &cfg.dictation;
        let (mut body, mut command) = configured_command(text, d);
        if command.is_none()
            && d.spoken_send
            && !self.raw
            && d.destination == kova_core::dictation::Destination::Paste
            && let Some(prefix) = phrase_suffix(text, &d.send_phrase)
        {
            (body, command) = (prefix, Some(Command::Stop));
            self.send = true;
        }
        if command == Some(Command::Cancel) {
            self.text.clear();
            return command;
        }
        if command == Some(Command::DeleteLastSentence) && !self.raw {
            delete_last_sentence(&mut self.text);
            return None;
        }
        let body = if self.raw {
            if command == Some(Command::DeleteLastSentence) {
                text
            } else {
                body
            }
            .to_owned()
        } else {
            format_text(
                &apply_vocabulary(body, &cfg.vocabulary),
                d.formatting,
                d.symbols,
                d.fillers,
            )
        };
        if !self.text.is_empty()
            && !body.is_empty()
            && !self.text.ends_with(char::is_whitespace)
            && !body.starts_with(char::is_whitespace)
            && !body.starts_with([',', '.', '!', '?', ':', ';'])
        {
            self.text.push(' ');
        }
        self.text.push_str(&body);
        command
    }
}

#[test]
fn custom_edit_commands_win_over_send() {
    let mut cfg = KovaConfig::default();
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
    assert_eq!(d.sign(d.text.clone(), &cfg), "Okay\nSent by Alex");
    assert!(d.sign(String::new(), &cfg).is_empty());
    d.raw = true;
    assert_eq!(d.sign("Raw".into(), &cfg), "Raw");
}

#[cfg(test)]
#[test]
fn commands_stay_local_across_pauses() {
    let cfg = KovaConfig::default();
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
