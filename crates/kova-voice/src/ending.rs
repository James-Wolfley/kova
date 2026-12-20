/// A finish phrase submits preceding speech. A standalone control dismisses
/// the current interaction. Keep byte offsets into the original transcript.
#[derive(Debug, PartialEq)]
pub enum Ending<'a> {
    Send(&'a str),
    Dismiss,
}

// With a trailing name, the dismissal has already passed by the time
// wake capture opens. Spot the whole phrase in the same microphone stream.
const NAMED_CONTROLS: &[&str] = &[
    "Stop",
    "Go away",
];

pub(crate) fn wake_keywords(configured: &str) -> String {
    let mut keywords = configured.to_owned();
    for name in configured.split([',', ';', '\n']).map(str::trim) {
        if name.eq_ignore_ascii_case("kova") || name.eq_ignore_ascii_case("cova") {
            for control in NAMED_CONTROLS {
                keywords.push_str(&format!(", {control} {name}"));
            }
        }
    }
    keywords
}

pub(crate) fn named_control(hit: &str) -> bool {
    hit.rsplit_once(' ').is_some_and(|(control, name)| {
        (name.eq_ignore_ascii_case("kova") || name.eq_ignore_ascii_case("cova"))
            && NAMED_CONTROLS.iter().any(|c| c.eq_ignore_ascii_case(control))
    })
}

// STT can return a full phrase before the streaming spotter has seen enough
// trailing blanks. Only use configured named controls, never a generic stop.
pub fn dismissal_suffix<'a>(text: &'a str, configured: &str) -> Option<(&'a str, String)> {
    configured.split([',', ';', '\n']).map(str::trim).filter(|s| named_control(s))
        .find_map(|phrase| {
            let (control, _) = phrase.rsplit_once(' ')?;
            let variants = format!("{control} Kova,{control} Cova");
            kova_core::dictation_text::phrase_suffix(text, &variants)
                .map(|body| (body, phrase.to_owned()))
        })
}

// A retry can land in the same capture as the first dismissal. Consume
// complete commands only, so "stop the build" still reaches the Brain.
fn dismissal_sequence(mut words: &[&str]) -> bool {
    let mut count = 0;
    while !words.is_empty() {
        words = match words {
            ["go", "away", tail @ ..]
            | ["stop", "listening" | "talking", tail @ ..]
            | ["hide" | "close" | "dismiss", "the", "overlay", tail @ ..]
            | ["hide" | "close" | "dismiss", "overlay", tail @ ..]
            | ["stop" | "dismiss" | "cancel", tail @ ..] => tail,
            _ => return false,
        };
        count += 1;
        while let [
            "kova" | "cova" | "koba" | "coba" | "cover" | "please" | "okay" | "ok",
            tail @ ..,
        ] = words
        {
            words = tail;
        }
    }
    count > 1
}

pub fn spoken_ending(text: &str, whole: bool) -> Option<Ending<'_>> {
    configured_ending(text, whole, "I'm done Kova")
}

pub(crate) fn finish_keywords(configured: &str) -> String {
    let mut list = Vec::new();
    for phrase in configured.split([',', ';', '\n']).map(str::trim).filter(|p| !p.is_empty()) {
        list.push(phrase.replace('’', "'"));
        if phrase.replace('’', "'").eq_ignore_ascii_case("I'm done Kova") {
            list.extend(["I am done Kova", "I'm done Cova", "I am done Cova"].map(String::from));
        }
    }
    list.join(",")
}

pub fn configured_ending<'a>(text: &'a str, whole: bool, configured: &str) -> Option<Ending<'a>> {
    parse_ending(text, whole, configured, false)
}

pub fn explicit_finish<'a>(text: &'a str, configured: &str) -> Option<Ending<'a>> {
    parse_ending(text, true, configured, true)
}

fn parse_ending<'a>(text: &'a str, whole: bool, configured: &str, explicit_only: bool) -> Option<Ending<'a>> {
    let mut words = Vec::new();
    let mut offsets = Vec::new();
    let mut tail = text.trim_start();
    while let Some(word) = tail.split_whitespace().next() {
        offsets.push(text.len() - tail.len());
        tail = tail[word.len()..].trim_start();
        words.push(
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .replace('’', "'")
                .to_ascii_lowercase(),
        );
    }
    let tokens = words.iter().map(String::as_str).collect::<Vec<_>>();
    let explicit = finish_keywords(configured).split(',').filter_map(|phrase| {
        let expected = phrase.split_whitespace().map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase()
        }).collect::<Vec<_>>();
        let start = tokens.len().checked_sub(expected.len())?;
        (!expected.is_empty() && tokens[start..] == expected).then_some(start)
    }).min();
    if explicit_only && explicit.is_none() { return None; }
    let mut rest = tokens.as_slice();
    loop {
        match rest {
            [before @ .., "thank", "you"] => rest = before,
            [before @ .., "please" | "thanks" | "kova" | "cova" | "koba" | "coba" | "cover"] => rest = before,
            _ => break,
        }
    }
    let mut prefix = if let Some(start) = explicit {
        &tokens[..start]
    } else {
        match rest {
            [.., "i'm" | "im", "done"] | [.., "i", "am", "done"]
                if matches!(tokens.get(rest.len()), Some(&"kova" | &"cova")) => return None,
            [before @ .., "stop", "listening"] => before,
            [before @ .., "i", "am", "done" | "finished"]
            | [before @ .., "i'm" | "im", "done" | "finished"]
            | [before @ .., "that's" | "thats", "all" | "it"]
            | [before @ .., "that", "is", "all" | "it"] => before,
            _ => rest,
        }
    };
    let finished = explicit.is_some() || prefix.len() != rest.len();
    if finished {
        loop {
            prefix = match prefix {
                [before @ .., "okay" | "ok" | "alright" | "um" | "uh"] => before,
                [before @ .., "all", "right"] => before,
                _ => break,
            };
        }
    }
    let mut command = prefix;
    loop {
        command = match command {
            [
                "hey" | "kova" | "cova" | "koba" | "cover" | "please" | "okay" | "ok" | "alright"
                | "uh" | "um",
                after @ ..,
            ] => after,
            ["all", "right", after @ ..] => after,
            _ => break,
        };
    }
    if whole && dismissal_sequence(command) {
        return Some(Ending::Dismiss);
    }
    if whole
        && matches!(
            command,
            ["go", "away"]
                | ["never", "mind"]
                | ["nevermind"]
                | ["hide" | "close" | "dismiss", "the", "overlay"]
                | ["hide" | "close" | "dismiss", "overlay"]
                | ["you", "can", "go", "away"]
        )
    {
        return Some(Ending::Dismiss);
    }
    if !finished {
        return None;
    }
    if command.is_empty() {
        return whole.then_some(Ending::Dismiss);
    }
    let request = text[..offsets[prefix.len()]].trim_end();
    // Protect quoted examples and instructions like "tell him to stop listening".
    const MENTIONS: &[&str] = &[
        "say", "says", "said", "saying", "phrase", "words", "to", "don't", "not", "never",
        "should", "when", "why", "please", "you", "i", "can", "will", "if", "about", "mean",
        "until", "once", "after", "before", "whether", "that", "think", "know", "guess", "because",
    ];
    // A completion clause can be the message itself, as in "Tell Alex
    // I'm done". Leave ambiguous reported speech intact for the Brain.
    let clause = request.rsplit(['.', '!', '?']).next().unwrap_or_default();
    let relaying = clause.split_whitespace().any(|w| matches!(
        w.trim_matches(|c: char| !c.is_alphanumeric()).to_ascii_lowercase().as_str(),
        "tell" | "text" | "message" | "email" | "send" | "write" | "type" | "quote"
        | "translate" | "repeat" | "say" | "saying" | "said" | "explain" | "ask"
    ));
    // "Tell me ..." addresses the assistant, while "Tell Sam I'm done"
    // can be the entire message. Keep the older unnamed endings conservative.
    let addressed = explicit.is_some() && prefix.windows(2).any(|pair| {
        matches!(pair, ["tell" | "show" | "write" | "send" | "give", "me"])
    });
    let mentioned = (relaying && !addressed && !matches!(tokens.get(prefix.len()), Some(&"ok" | &"okay" | &"alright")))
        || (!request.ends_with(['.', '!', '?']) && if explicit.is_some() {
            matches!(*prefix.last()?, "say" | "says" | "said" | "phrase" | "words" | "quote" | "repeat" | "translate" | "saying")
        } else {
            MENTIONS.contains(prefix.last()?)
        });
    if request.ends_with(['"', '\'', '“', '‘', '`'])
        || mentioned
        || text[offsets[prefix.len()]..].starts_with(['"', '\'', '“', '‘', '`'])
        || text
            .trim_end_matches(['.', '!', '?'])
            .ends_with(['"', '\'', '”', '’', '`'])
    {
        return None;
    }
    Some(Ending::Send(request.trim_end_matches(',')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_finish_is_configurable_and_preserves_mentions() {
        for text in ["What time is it? I’m done, Kova.", "What time is it? I am done Cova!"] {
            assert_eq!(spoken_ending(text, true), Some(Ending::Send("What time is it?")));
            assert_eq!(configured_ending(text, true, ""), None);
        }
        assert_eq!(configured_ending("Check it. Your turn!", true, "all set, your turn"),
            Some(Ending::Send("Check it.")));
        assert_eq!(spoken_ending("I'm done Kova", true), Some(Ending::Dismiss));
        assert_eq!(spoken_ending("Tell Sam I'm ready. I'm done Kova", true),
            Some(Ending::Send("Tell Sam I'm ready.")));
        assert_eq!(spoken_ending("Tell me the time I'm done Kova", true),
            Some(Ending::Send("Tell me the time")));
        for text in ["Tell Sam I'm done Kova", "Say I'm done Kova", "Quote \"I'm done Kova\"", "I'm done cooking",
            "What time is it? I'm done Nova", "I'm done Kova and another thing"] {
            assert_eq!(spoken_ending(text, true), None, "{text}");
        }
    }

    #[test]
    fn weather_request_and_dismissal_retries_from_live_capture() {
        for whole in [false, true] {
            assert_eq!(
                spoken_ending("What's the weather Okay, I'm done.", whole),
                Some(Ending::Send("What's the weather"))
            );
            assert_eq!(
                spoken_ending("What's the weather? OK I am done.", whole),
                Some(Ending::Send("What's the weather?"))
            );
        }
        for text in [
            "Go away Kova stop",
            "Stop, Kova, go away!",
            "Kova stop stop",
        ] {
            assert_eq!(spoken_ending(text, true), Some(Ending::Dismiss));
            assert_eq!(spoken_ending(text, false), None);
        }
        for text in [
            "Go away Kova stop the build",
            "Say okay I'm done",
            "Tell Alex I'm done",
        ] {
            assert_eq!(spoken_ending(text, true), None);
        }
    }

    #[test]
    fn named_fallback_respects_the_enabled_list() {
        let list = "Stop Kova, Go away Kova, Quiet";
        assert_eq!(dismissal_suffix("Draft. Go away, Cova!", list).unwrap().0, "Draft.");
        for phrase in ["Quiet", "Stop dictation", "Stop coffee", "Stop Kova tomorrow"] {
            assert!(dismissal_suffix(phrase, list).is_none());
        }
        assert!(dismissal_suffix("Stop Kova", "").is_none());
    }

    #[test]
    fn trailing_name_controls_require_a_configured_bare_wake_name() {
        assert_eq!(wake_keywords("Hey Kova"), "Hey Kova");
        assert!(wake_keywords("Kova, Cova").contains("Go away Cova"));
        assert!(named_control("Stop Kova"));
        assert!(named_control("go away KOVA"));
        for old in ["Cancel", "Quiet", "Stop talking", "Dismiss Kova", "I am done Kova"] {
            assert!(!named_control(old));
        }
        assert!(!named_control("Hey Kova"));
        assert!(!named_control("Kova"));
    }

    #[test]
    fn finish_preserves_request_and_standalone_controls_dismiss() {
        for phrase in [
            "Okay, I am done Kova.",
            "I’m done.",
            "All right, I'm finished, thanks.",
            "That's it, thank you.",
            "That is all.",
            "I'm done, Cova!",
            "Stop listening.",
            "That's all Kova.",
        ] {
            let text = format!("Check café #3. {phrase}");
            assert_eq!(
                spoken_ending(&text, true),
                Some(Ending::Send("Check café #3."))
            );
            assert_eq!(spoken_ending(phrase, true), Some(Ending::Dismiss));
        }
        assert_eq!(spoken_ending("Go away Kova", false), None);
        assert_eq!(
            spoken_ending("Hey Kova, go away", true),
            Some(Ending::Dismiss)
        );
    }

    #[test]
    fn leaves_mentions_and_incomplete_requests_alone() {
        for text in [
            "Don't stop listening",
            "Why did you stop listening?",
            "Tell him to stop listening",
            "Say okay I am done Kova",
            "Type \"stop listening\"",
            "Stop the build",
            "Let me know when I'm done",
            "Tell Alex I'm done",
            "Let them know I'm finished",
            "Wait until I'm done",
            "Text Sarah that's all",
            "Kova, stop listening to that device",
        ] {
            assert_eq!(spoken_ending(text, true), None, "{text}");
        }
    }
}
