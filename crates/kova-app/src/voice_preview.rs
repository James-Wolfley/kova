use kova_core::{RuntimeSnapshot, TtsBackendKind};

pub(super) fn text(snap: &RuntimeSnapshot, typed: &str) -> String {
    if typed.trim().is_empty() {
        line(snap)
    } else {
        typed.to_owned()
    }
}

pub(super) fn line(snap: &RuntimeSnapshot) -> String {
    let t = &snap.config.tts;
    match t.backend {
        TtsBackendKind::RemoteOpenAi => {
            let name = t
                .remote_voices
                .get(&t.remote_voice)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&t.remote_voice);
            if name == &t.remote_voice {
                if let Some((_, _, label)) = kova_core::KOKORO_VOICES
                    .iter()
                    .find(|(_, id, _)| id.eq_ignore_ascii_case(name.trim()))
                {
                    return introduction(label.split(" (").next().unwrap_or_default());
                }
                if name.trim().is_empty() || name.eq_ignore_ascii_case("alloy") {
                    return introduction("Alloy");
                }
            }
            return introduction(name);
        }
        TtsBackendKind::Kokoro => match t.kokoro_voice.trim().to_ascii_lowercase().as_str() {
            "af_alloy" => "Hi, I'm Alloy. How can I help today?",
            "af_aoede" => "Hello, I'm Aoede. I'd be glad to help.",
            "af_bella" => "Hey, I'm Bella. What can I help you with?",
            "af_jessica" => "Hi, I'm Jessica. I'm here to help whenever you need me.",
            "af_kore" => "Hello, I'm Kore. How can I help you?",
            "af_nicole" => "Hi there, I'm Nicole. I'd love to help.",
            "af_nova" => "Hey, I'm Nova. How can I help?",
            "af_river" => "Hi, I'm River. I'm happy to help you get started.",
            "af_sarah" => "Hello, I'm Sarah. What can I help you with today?",
            "af_sky" => "Hey, I'm Sky. I'm here if you need help.",
            "am_adam" => "Hi, I'm Adam. What would you like help with?",
            "am_echo" => "Hello, I'm Echo. I'm ready to help.",
            "am_eric" => "Hey, I'm Eric. How can I help you today?",
            "am_fenrir" => "Hi, I'm Fenrir. I'm here to help.",
            "am_liam" => "Hey, I'm Liam. I'd be happy to help out.",
            "am_michael" => "Hello, I'm Michael. What would you like help with today?",
            "am_onyx" => "Hi, I'm Onyx. I'm glad to help.",
            "bf_alice" => "Hello, I'm Alice. How may I help you?",
            "bf_emma" => "Hi, I'm Emma. I'd be happy to help.",
            "bf_isabella" => "Hello, I'm Isabella. How can I help today?",
            "bf_lily" => "Hi there, I'm Lily. What can I help you with?",
            "bm_daniel" => "Hello, I'm Daniel. I'm here if you need any help.",
            "bm_fable" => "Hi, I'm Fable. How can I help you get started?",
            "bm_george" => "Hello, I'm George. I'd be happy to help you.",
            "bm_lewis" => "Hi, I'm Lewis. What can I help you with today?",
            // kokoro_voice_sid also selects Heart for unknown IDs.
            _ => "Hey, I'm Heart, and I'm happy to help.",
        },
        TtsBackendKind::Orpheus => match t.voice.trim().to_ascii_lowercase().as_str() {
            "tara" | "" => "Hey, I'm Tara. I'm happy to help.",
            "leah" => "Hi, I'm Leah. How can I help you?",
            "jess" => "Hey, I'm Jess. What would you like help with?",
            "leo" => "Hi, I'm Leo. I'm ready to help when you are.",
            "dan" => "Hey, I'm Dan. How can I help today?",
            "mia" => "Hi there, I'm Mia. I'd be happy to help.",
            "zac" => "Hey, I'm Zac. What can I help you with today?",
            "zoe" => "Hi, I'm Zoe. I'm here to help you out.",
            _ => return introduction(&t.voice),
        },
    }
    .to_owned()
}

fn introduction(name: &str) -> String {
    let name = name.trim().replace('_', " ");
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if !name.starts_with(char::is_alphabetic)
        || !name.ends_with(char::is_alphabetic)
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "random" | "default" | "voice"
        )
        || name.chars().count() > 40
        || !name
            .chars()
            .all(|c| c.is_alphabetic() || " -'’".contains(c))
    {
        return "Hi there. How can I help you?".into();
    }
    format!("Hi, I'm {name}. I'm happy to help.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kova_core::{KOKORO_VOICES, ORPHEUS_VOICES};
    use std::collections::HashSet;

    #[test]
    fn every_builtin_has_a_distinct_script() {
        let mut snap = RuntimeSnapshot::default();
        let mut lines = HashSet::new();
        let mut check = |snap: &RuntimeSnapshot, name: &str| {
            let sample = line(snap);
            assert!(sample.contains("help"), "{sample}");
            assert!(sample.split_whitespace().count() <= 13, "{sample}");
            let expected = format!("i'm {}", name.to_lowercase());
            assert!(sample.to_lowercase().contains(&expected), "{sample}");
            assert_ne!(sample, introduction(""));
            assert!(lines.insert(sample.clone()), "Repeated script: {sample}");
        };
        snap.config.tts.backend = TtsBackendKind::Kokoro;
        for &(_, id, label) in KOKORO_VOICES {
            snap.config.tts.kokoro_voice = id.into();
            check(&snap, label.split(" (").next().unwrap());
        }
        snap.config.tts.backend = TtsBackendKind::Orpheus;
        for &id in ORPHEUS_VOICES {
            snap.config.tts.voice = id.into();
            check(&snap, id);
        }
    }

    #[test]
    fn defaults_follow_the_engine_and_unnamed_voices_offer_help() {
        let mut snap = RuntimeSnapshot::default();
        snap.config.tts.backend = TtsBackendKind::Kokoro;
        snap.config.tts.kokoro_voice = "missing".into();
        assert!(line(&snap).contains("Heart"));
        snap.config.tts.backend = TtsBackendKind::Orpheus;
        snap.config.tts.voice.clear();
        assert!(line(&snap).contains("Tara"));
    }

    #[test]
    fn custom_names_and_manual_comparisons() {
        let mut snap = RuntimeSnapshot::default();
        snap.config.tts.backend = TtsBackendKind::RemoteOpenAi;
        assert!(line(&snap).contains("Alloy"));
        snap.config.tts.remote_voice = "af_heart".into();
        assert!(line(&snap).contains("I'm Heart"));
        snap.config.tts.remote_voice = "voice-2".into();
        assert_eq!(line(&snap), introduction(""));
        snap.config
            .tts
            .remote_voices
            .insert("voice-2".into(), "Rose".into());
        assert!(text(&snap, " ").contains("Rose"));
        snap.config.tts.remote_voice = "rose_marie".into();
        assert!(line(&snap).contains("rose marie"));
        snap.config.tts.remote_voice = "https://example.com".into();
        assert!(!line(&snap).contains("example"));
        assert_eq!(text(&snap, "  My own sample. "), "  My own sample. ");
    }
}
