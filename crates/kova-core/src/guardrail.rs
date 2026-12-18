use std::sync::LazyLock;

use regex::Regex;

pub const DESTRUCTIVE_CONFIRM_PHRASE: &str = "confirm destructive action";

static DESTRUCTIVE_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [
        ("recursive force delete", r"(?i)\brm\s+[^\n]*-[a-z]*r[a-z]*f|\brm\s+[^\n]*-[a-z]*f[a-z]*r|\brm\s+[^\n]*--recursive[^\n]*--force"),
        ("force git push", r"(?i)\bgit\s+push\b[^\n]*(\s-f\b|--force\b|--force-with-lease\b)"),
        ("hard git reset", r"(?i)\bgit\s+reset\s+--hard\b"),
        ("destructive git clean", r"(?i)\bgit\s+clean\s+[^\n]*-[a-z]*f"),
        ("filesystem format", r"(?i)\b(mkfs(\.[a-z0-9]+)?|wipefs|fdisk|parted)\b"),
        ("raw block device write", r"(?i)\bdd\b[^\n]*\bof=/dev/"),
        ("system power action", r"(?i)\b(shutdown|reboot|poweroff|systemctl\s+(reboot|poweroff))\b"),
        ("database drop", r"(?i)\bdrop\s+(database|table|schema)\b"),
    ]
    .into_iter()
    .map(|(label, pat)| (label, Regex::new(pat).expect("valid static regex")))
    .collect()
});

/// Returns the matched reason if a permission command/detail looks destructive.
pub fn destructive_reason(text: &str) -> Option<&'static str> {
    for (label, re) in DESTRUCTIVE_PATTERNS.iter() {
        if re.is_match(text) {
            return Some(label);
        }
    }
    None
}

/// Checks whether a spoken confirmation satisfies the destructive-action guardrail.
pub fn matches_confirm_phrase(spoken: &str) -> bool {
    let normalized: String = spoken
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { ' ' })
        .collect();
    let collapsed = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.contains(DESTRUCTIVE_CONFIRM_PHRASE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_destructive_commands() {
        assert!(destructive_reason("rm -rf /tmp/foo").is_some());
        assert!(destructive_reason("git push origin main --force").is_some());
        assert!(destructive_reason("git reset --hard HEAD~1").is_some());
        assert!(destructive_reason("cargo test --workspace").is_none());
    }

    #[test]
    fn rejects_casual_yes_for_destructive_confirm() {
        assert!(!matches_confirm_phrase("yes"));
        assert!(!matches_confirm_phrase("yeah go ahead"));
        assert!(matches_confirm_phrase("Yes, confirm destructive action."));
    }
}
