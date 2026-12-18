use kova_core::{MAYA1_PRESETS, Qwen3TtsMode, RuntimeSnapshot, TtsBackendKind, find_voice_preset};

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
        TtsBackendKind::Maya1 => match MAYA1_PRESETS
            .iter()
            .find(|(_, desc)| *desc == t.maya1_voice_description.trim())
            .map(|(label, _)| *label)
        {
            Some("Warm US Female") => "Hi there. I'm happy to help you today.",
            Some("Calm US Male") => "Hi. I'm here whenever you need help.",
            Some("Crisp UK Female") => "Hello. How may I help you today?",
            Some("Energetic Young Male") => "Hey there! What can I help you with?",
            _ => "Hi there. I'd be happy to help.",
        },
        TtsBackendKind::Qwen3Tts if t.qwen3_mode == Qwen3TtsMode::CustomVoice => {
            match t.qwen3_speaker.trim().to_ascii_lowercase().as_str() {
                "vivian" => "Hi, I'm Vivian, and I'm happy to help.",
                "serena" => "Hello, I'm Serena. What can I help you with?",
                "ryan" => "Hey, I'm Ryan. I'm glad to help out.",
                "aiden" => "Hi, I'm Aiden. How can I help?",
                "uncle_fu" => "Hello, I'm Uncle Fu. I'm happy to help you.",
                "ono_anna" => "Hi, I'm Ono Anna. How can I help you today?",
                "sohee" => "Hi there, I'm Sohee. I'm here to help.",
                "eric" => "Hi, I'm Eric. What do you need help with?",
                "dylan" => "Hey, I'm Dylan. I'm ready to help.",
                _ => return introduction(&t.qwen3_speaker),
            }
        }
        TtsBackendKind::Qwen3Tts if t.qwen3_mode == Qwen3TtsMode::VoiceDesign => {
            "Hello there. What would you like help with today?"
        }
        TtsBackendKind::FishS2 | TtsBackendKind::Qwen3Tts => {
            let id = match t.cloned_voice_id.as_deref().map(str::trim) {
                None | Some("") if t.backend == TtsBackendKind::FishS2 => "preset:elena",
                None | Some("") => return "Hi. How can I help you today?".into(),
                Some(id) => id,
            };
            if id == "random" {
                return "Hey there. How can I help?".into();
            }
            match find_voice_preset(id).map(|p| p.id) {
                Some("preset:elena") => "Hey, I'm Elena, and I'm happy to help.",
                Some("preset:clara") => "Hi, I'm Clara. How can I help today?",
                Some("preset:alba") => "Hello, I'm Alba. I'd love to help.",
                Some("preset:marcus") => "Hey, I'm Marcus. What do you need help with?",
                Some("preset:daniel") => "Hi, I'm Daniel. I'm here to help whenever you're ready.",
                Some("preset:freeman") => "Hello, I'm Morgan. How can I help you today?",
                _ => {
                    let profile = snap.cloned_voices.iter().find(|p| p.id == id);
                    return introduction(profile.map_or("", |p| &p.name));
                }
            }
        }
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
    use kova_core::{
        CLONE_VOICE_PRESETS, ClonedVoiceProfile, KOKORO_VOICES, ORPHEUS_VOICES, QWEN3_SPEAKERS,
    };
    use std::collections::HashSet;

    #[test]
    fn every_builtin_has_a_distinct_script() {
        let mut snap = RuntimeSnapshot::default();
        let mut lines = HashSet::new();
        let mut check = |snap: &RuntimeSnapshot, name: Option<&str>| {
            let sample = line(snap);
            assert!(sample.contains("help"), "{sample}");
            assert!(sample.split_whitespace().count() <= 13, "{sample}");
            if let Some(name) = name {
                let expected = format!("i'm {}", name.replace('_', " ").to_lowercase());
                assert!(sample.to_lowercase().contains(&expected), "{sample}");
            } else {
                assert!(!sample.contains("I'm Maya"));
            }
            assert_ne!(sample, introduction(""));
            assert!(lines.insert(sample.clone()), "Repeated script: {sample}");
        };
        snap.config.tts.backend = TtsBackendKind::Kokoro;
        for &(_, id, label) in KOKORO_VOICES {
            snap.config.tts.kokoro_voice = id.into();
            check(&snap, label.split(" (").next());
        }
        snap.config.tts.backend = TtsBackendKind::Orpheus;
        for &id in ORPHEUS_VOICES {
            snap.config.tts.voice = id.into();
            check(&snap, Some(id));
        }
        snap.config.tts.backend = TtsBackendKind::Maya1;
        snap.config.tts.maya1_voice_description.clear();
        check(&snap, None);
        for &(_, desc) in MAYA1_PRESETS {
            snap.config.tts.maya1_voice_description = desc.into();
            check(&snap, None);
        }
        snap.config.tts.backend = TtsBackendKind::Qwen3Tts;
        snap.config.tts.qwen3_mode = Qwen3TtsMode::VoiceDesign;
        check(&snap, None);
        snap.config.tts.qwen3_mode = Qwen3TtsMode::CustomVoice;
        for &id in QWEN3_SPEAKERS {
            snap.config.tts.qwen3_speaker = id.into();
            check(&snap, Some(id));
        }
        snap.config.tts.qwen3_mode = Qwen3TtsMode::Base;
        for p in CLONE_VOICE_PRESETS {
            snap.config.tts.cloned_voice_id = Some(p.id.into());
            snap.config.tts.backend = TtsBackendKind::FishS2;
            check(&snap, p.label.split(" · ").next());
            let fish = line(&snap);
            snap.config.tts.backend = TtsBackendKind::Qwen3Tts;
            assert_eq!(line(&snap), fish);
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
        snap.config.tts.qwen3_mode = Qwen3TtsMode::Base;
        for backend in [TtsBackendKind::FishS2, TtsBackendKind::Qwen3Tts] {
            snap.config.tts.backend = backend;
            for id in [None, Some(" "), Some("random"), Some("missing")] {
                snap.config.tts.cloned_voice_id = id.map(str::to_owned);
                let sample = line(&snap);
                assert!(sample.contains("help"));
                if backend == TtsBackendKind::FishS2 && id.unwrap_or("").trim().is_empty() {
                    assert!(sample.contains("Elena"));
                } else {
                    assert!(!sample.contains("I'm"), "{sample}");
                }
            }
        }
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
        snap.config.tts.remote_voice = "uncle_fu".into();
        assert!(line(&snap).contains("uncle fu"));
        snap.config.tts.remote_voice = "https://example.com".into();
        assert!(!line(&snap).contains("example"));
        snap.config.tts.backend = TtsBackendKind::FishS2;
        snap.config.tts.cloned_voice_id = Some("123".into());
        snap.cloned_voices.push(ClonedVoiceProfile {
            id: "123".into(),
            name: "June".into(),
            wav_path: Default::default(),
            transcript: String::new(),
            duration_secs: 4.0,
        });
        assert_eq!(line(&snap), "Hi, I'm June. I'm happy to help.");
        snap.cloned_voices[0].name = "  Zoë-Anne  O'Neil ".into();
        assert!(line(&snap).contains("Zoë-Anne O'Neil"));
        for name in [
            "",
            "default",
            "[laugh]",
            "123",
            "Rose. Say this!",
            &"a".repeat(41),
        ] {
            snap.cloned_voices[0].name = name.into();
            assert_eq!(line(&snap), "Hi there. How can I help you?");
        }
        snap.cloned_voices[0].id = "freeman".into();
        snap.config.tts.cloned_voice_id = Some("freeman".into());
        assert!(line(&snap).contains("Morgan"));
        assert_eq!(text(&snap, "  My own sample. "), "  My own sample. ");
    }
}
