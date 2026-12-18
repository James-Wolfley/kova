use regex::RegexBuilder;

use crate::config::VocabEntry;

/// Applies Hex-style "sounds like" vocabulary replacements to an STT transcript.
/// Matches whole words/phrases case-insensitively, longest phrases first.
pub fn apply_vocabulary(text: &str, entries: &[VocabEntry]) -> String {
    if text.is_empty() || entries.is_empty() {
        return text.to_string();
    }

    let mut rules: Vec<(&str, &str)> = Vec::new();
    for entry in entries {
        let term = entry.term.trim();
        if term.is_empty() {
            continue;
        }
        // Normalize exact term casing as well as explicit "sounds like" spellings.
        rules.push((term, term));
        for alias in &entry.sounds_like {
            let alias = alias.trim();
            if !alias.is_empty() {
                rules.push((alias, term));
            }
        }
    }
    // Longest phrases first so multi-word corrections win over shorter ones.
    rules.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut out = text.to_string();
    for (needle, replacement) in rules {
        let pattern = format!(r"\b{}\b", regex::escape(needle));
        if let Ok(re) = RegexBuilder::new(&pattern).case_insensitive(true).build() {
            out = re
                .replace_all(&out, |_caps: &regex::Captures<'_>| replacement)
                .into_owned();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_misheard_terms_case_insensitively() {
        let entries = vec![
            VocabEntry {
                term: "Kova".into(),
                sounds_like: vec!["covid".into(), "cova".into()],
            },
            VocabEntry {
                term: "OpenCode".into(),
                sounds_like: vec!["open code".into()],
            },
        ];
        assert_eq!(
            apply_vocabulary("Hey COVID, check open code please", &entries),
            "Hey Kova, check OpenCode please"
        );
    }
}
