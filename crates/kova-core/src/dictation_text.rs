//! Local edits for a dictation transcript, before it is pasted.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Stop,
    Cancel,
    DeleteLastSentence,
}

// Ignore punctuation added around words by the recognizer. Keep internal
// punctuation so a command can't match part of a URL or a hyphenated word.
fn word(token: &str) -> &str {
    token.trim_matches(|c: char| !c.is_alphanumeric() && c != '_')
}

fn suffix<'a>(text: &'a str, phrase: &str) -> Option<&'a str> {
    let mut rest = text;
    let mut matched = false;
    for expected in phrase
        .split_whitespace()
        .rev()
        .map(word)
        .filter(|s| !s.is_empty())
    {
        loop {
            rest = rest.trim_end();
            let token = rest.split_whitespace().next_back()?;
            rest = &rest[..rest.len() - token.len()];
            let actual = word(token);
            if actual.is_empty() {
                continue;
            }
            if actual.to_lowercase() != expected.to_lowercase() {
                return None;
            }
            matched = true;
            break;
        }
    }
    matched.then(|| rest.trim_end_matches(|c: char| c.is_whitespace() || c == ','))
}

pub fn phrase_suffix<'a>(text: &'a str, list: &str) -> Option<&'a str> {
    list.split(',')
        .filter_map(|phrase| suffix(text, phrase))
        .min_by_key(|prefix| prefix.len())
}

pub fn split_command<'a>(text: &'a str, stop_phrase: &str) -> (&'a str, Option<Command>) {
    configured_command(
        text,
        &crate::dictation::Settings {
            stop_phrase: stop_phrase.into(),
            ..Default::default()
        },
    )
}

/// Destructive commands and normal stops take priority over spoken send.
pub fn configured_command<'a>(
    text: &'a str,
    cfg: &crate::dictation::Settings,
) -> (&'a str, Option<Command>) {
    if let Some(prefix) = phrase_suffix(text, &cfg.cancel_phrases) {
        return (prefix, Some(Command::Cancel));
    }
    let trimmed = text.trim_end();
    if let Some(edit) = edit_sentences(trimmed, cfg).find(|edit| edit.end == trimmed.len())
    {
        return (trimmed[..edit.start].trim_end(), Some(Command::DeleteLastSentence));
    }
    let stop = if cfg.stop_phrase.trim().is_empty() {
        "stop dictation"
    } else {
        &cfg.stop_phrase
    };
    // Prefer the longest match when one phrase ends with another.
    match phrase_suffix(text, stop) {
        Some(prefix) => (prefix, Some(Command::Stop)),
        None => (text, None),
    }
}

fn is_edit(text: &str, cfg: &crate::dictation::Settings) -> bool {
    !text.contains(['"', '“', '”', '‘', '`'])
        && !text.starts_with('\'')
        && !text.trim_end_matches(['.', '?', '!', '…']).ends_with(['\'', '’'])
        && phrase_suffix(text, &cfg.delete_phrases) == Some("")
}

/// Find complete edit sentences without splitting the surrounding prose for formatting.
pub fn edit_sentences<'a>(
    text: &'a str,
    cfg: &'a crate::dictation::Settings,
) -> impl Iterator<Item = std::ops::Range<usize>> + 'a {
    let mut start = 0;
    let mut quoted = false;
    text.char_indices().filter_map(move |(i, c)| {
        if matches!(c, '"' | '“' | '”' | '`') {
            quoted = !quoted;
        }
        let end = i + c.len_utf8();
        if end != text.len()
            && !(matches!(c, '.' | '?' | '!' | '…') && text[end..].starts_with(char::is_whitespace))
        {
            return None;
        }
        let range = start..end;
        start = end;
        (!quoted && is_edit(text[range.clone()].trim(), cfg)).then_some(range)
    })
}

#[test]
fn comma_separated_stops_choose_longest_and_preserve_cancel() {
    let list = "done, , all done, finish dictation";
    assert_eq!(
        split_command("Ready, all done.", list),
        ("Ready", Some(Command::Stop))
    );
    assert_eq!(
        split_command("Ready finish dictation", list),
        ("Ready", Some(Command::Stop))
    );
    assert_eq!(split_command("Not done yet", list), ("Not done yet", None));
    assert_eq!(
        split_command("Cancel dictation", list),
        ("", Some(Command::Cancel))
    );
}

fn symbol(first: &str, second: &str) -> Option<(&'static str, usize)> {
    let pair = match (first, second) {
        ("question", "mark") => "?",
        ("exclamation", "mark" | "point") => "!",
        ("full", "stop") => ".",
        ("at", "sign") => "@",
        ("percent", "sign") => "%",
        ("dollar", "sign") => "$",
        ("hash" | "pound", "sign") => "#",
        ("plus", "sign") => "+",
        ("equals", "sign") => "=",
        ("forward", "slash") => "/",
        ("open", "parenthesis" | "paren") => "(",
        ("close", "parenthesis" | "paren") => ")",
        _ => {
            let single = match first {
                "comma" => ",",
                "period" => ".",
                "colon" => ":",
                "semicolon" => ";",
                "ellipsis" => "...",
                "dot" => ".",
                "slash" => "/",
                "backslash" => "\\",
                "hyphen" => "-",
                "underscore" => "_",
                "ampersand" => "&",
                "percent" => "%",
                _ => return None,
            };
            return Some((single, 1));
        }
    };
    Some((pair, 2))
}

/// Apply only the enabled substitutions. Keep trailing layout commands so a
/// following utterance can continue on the requested line.
pub fn format_text(text: &str, formatting: bool, symbols: bool, fillers: bool) -> String {
    if !(formatting || symbols || fillers) {
        return text.to_owned();
    }
    text.split('\n')
        .map(|line| format_line(line, formatting, symbols, fillers))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_line(text: &str, formatting: bool, symbols: bool, fillers: bool) -> String {
    let tokens: Vec<_> = text.split_whitespace().collect();
    let words: Vec<_> = tokens
        .iter()
        .map(|t| word(t).to_ascii_lowercase())
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut attach = false;
    let mut i = 0;
    while i < tokens.len() {
        let first = words[i].as_str();
        let second = words.get(i + 1).map_or("", String::as_str);
        if fillers && matches!(first, "um" | "umm" | "uh" | "uhh" | "erm") {
            i += 1;
            continue;
        }
        if formatting {
            let layout = match (first, second) {
                ("new", "paragraph") => Some("\n\n"),
                ("new", "line") => Some("\n"),
                ("bullet", "point") if out.is_empty() || out.ends_with('\n') => Some("- "),
                ("bullet", "point") => Some("\n- "),
                _ => None,
            };
            if let Some(layout) = layout {
                out.truncate(out.trim_end_matches([' ', ',']).len());
                out.push_str(layout);
                attach = false;
                i += 2;
                continue;
            }
        }
        if symbols && let Some((s, count)) = symbol(first, second) {
            let join = matches!(s, "@" | "/" | "\\" | "-" | "_") || first == "dot";
            if matches!(s, "." | "," | "?" | "!" | ":" | ";" | "...") {
                out.truncate(out.trim_end_matches([',', '.', '?', '!', ':', ';']).len());
            }
            if !attach
                && matches!(s, "(" | "$" | "#" | "&" | "+" | "=")
                && !out.is_empty()
                && !out.ends_with(char::is_whitespace)
            {
                out.push(' ');
            }
            out.push_str(s);
            attach = join || matches!(s, "(" | "$" | "#");
            i += count;
            continue;
        }
        let token = tokens[i];
        if !attach
            && !out.is_empty()
            && !out.ends_with(char::is_whitespace)
            && !token.starts_with([',', '.', '?', '!', ':', ';', ')'])
        {
            out.push(' ');
        }
        out.push_str(token);
        attach = false;
        i += 1;
    }
    out
}

/// Remove the last sentence or unfinished line. A period inside a number
/// or web address is not a boundary.
pub fn delete_last_sentence(text: &mut String) {
    let mut end = 0;
    let mut previous = None;
    for (i, c) in text.trim_end().char_indices() {
        if c == '\n' || (c.is_whitespace() && matches!(previous, Some('.' | '?' | '!' | '…'))) {
            end = i;
        }
        if !matches!(c, '"' | '\'' | '”' | '’' | ')' | ']') {
            previous = Some(c);
        }
    }
    text.truncate(text[..end].trim_end().len());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_terminal_and_word_bounded() {
        assert_eq!(
            split_command("Café. STOP, dictation!", " "),
            ("Café.", Some(Command::Stop))
        );
        assert_eq!(
            split_command("Done, wrap it up.", "Wrap it up"),
            ("Done", Some(Command::Stop))
        );
        assert_eq!(
            split_command("Oops CANCEL dictation.", "finish"),
            ("Oops", Some(Command::Cancel))
        );
        assert_eq!(
            split_command("Delete last sentence.", ""),
            ("", Some(Command::DeleteLastSentence))
        );
        for text in [
            "nonstop dictation",
            "stop dictations",
            "stop dictation now",
            "please delete last sentence",
            "",
        ] {
            assert_eq!(split_command(text, ""), (text, None));
        }
        assert_eq!(split_command("stop dictation", "finish").1, None);
    }

    #[test]
    fn layout_handles_recognizer_punctuation() {
        assert_eq!(
            format_text(
                "Title. New paragraph, bullet point One. Bullet point Two new line.",
                true,
                false,
                false
            ),
            "Title.\n\n- One.\n- Two\n"
        );
        assert_eq!(
            format_text("New line. Bullet point.", true, false, false),
            "\n- "
        );
    }

    #[test]
    fn spoken_symbols_control_spacing() {
        assert_eq!(
            format_text("Hello, comma world. Question mark.", false, true, false),
            "Hello, world?"
        );
        assert_eq!(
            format_text(
                "Email a at sign b dot com period Thanks",
                false,
                true,
                false
            ),
            "Email a@b.com. Thanks"
        );
        assert_eq!(
            format_text("Cost open paren 20 percent close paren", false, true, false),
            "Cost (20%)"
        );
    }

    #[test]
    fn options_are_independent() {
        let raw = "Um,  I like summer new line comma";
        assert_eq!(format_text(raw, false, false, false), raw);
        assert_eq!(
            format_text(raw, false, false, true),
            "I like summer new line comma"
        );
        assert_eq!(
            format_text(
                "Um, hello comma world new line thanks!\nBye.",
                true,
                true,
                true
            ),
            "hello, world\nthanks!\nBye."
        );
    }

    #[test]
    fn deletion_preserves_previous_sentences() {
        let mut text = String::from("Café! “Ready?”\n\nNext line\nVersion 3.14.  ");
        for expected in [
            "Café! “Ready?”\n\nNext line",
            "Café! “Ready?”",
            "Café!",
            "",
            "",
        ] {
            delete_last_sentence(&mut text);
            assert_eq!(text, expected);
        }
    }
}
