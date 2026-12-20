use super::*;

fn audio(root: &std::path::Path, name: &str) -> Vec<f32> {
    let (rate, pcm) = read_wav_mono_f32(&root.join(format!("{name}.wav"))).unwrap();
    resample_linear(&pcm, rate, 16_000)
}

#[tokio::test]
#[ignore = "requires installed speech models and KOVA_EDIT_AUDIO with positive.wav, end.wav, negative.wav and stop.wav"]
async fn inline_edit_audio_respects_sentence_context() {
    let root = PathBuf::from(std::env::var_os("KOVA_EDIT_AUDIO").unwrap());
    let stop = audio(&root, "stop");
    let mut cfg = KovaConfig::default();
    cfg.dictation.mode = Mode::Both;
    cfg.dictation.destination = kova_core::dictation::Destination::Paste;
    cfg.dictation.start_by_voice = true;
    cfg.dictation.continuous = true;
    cfg.dictation.spoken_send = true;
    cfg.dictation.signature = true;
    cfg.dictation.signature_same_line = false;
    cfg.voice.end_silence_ms = 3500;
    cfg.ambient.mode = ListeningMode::AmbientLive;
    cfg.output_mode = kova_core::OutputMode::ChatOnly;

    for clip in ["positive", "end", "negative"] {
        let mut samples = vec![0.; 8000];
        samples.extend(audio(&root, clip));
        samples.resize(samples.len() + 64_000, 0.);
        samples.extend_from_slice(&stop);
        samples.resize(samples.len() + 64_000, 0.);

        let (tx, mut rx) = mpsc::channel(64);
        let voice = VoiceHandle::spawn(cfg.clone(), tx);
        voice.dictate(Action::Toggle).await;
        voice.tx.send(VoiceCmd::Fixture(samples)).await.unwrap();
        let done = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match rx.recv().await.unwrap() {
                    VoiceEvent::DictationDone(Ok(done)) => break done,
                    VoiceEvent::DictationDone(Err(err)) => panic!("{clip}: {err}"),
                    VoiceEvent::Transcript(..)
                    | VoiceEvent::AssistantPreview(_)
                    | VoiceEvent::AmbientUtterance { .. } => panic!("dictation escaped: {clip}"),
                    VoiceEvent::SpeechStopRequested { .. } => {
                        panic!("unexpected dismissal during dictation: {clip}")
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        voice.shutdown().await;

        assert!(!done.send, "{clip}: {}", done.text);
        let body = match done.text.strip_suffix("\nDictated with Kova") {
            Some(body) => body,
            None => panic!("{clip}: missing signature: {}", done.text),
        };
        let lower = body.to_lowercase().replace('’', "'");
        let words = lower
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        match clip {
            "positive" => {
                let first = words
                    .find("i want to know how this works")
                    .unwrap_or_else(|| panic!("{clip}: first sentence removed: {body}"));
                assert!(
                    !words.contains("how that works") && !words.contains("that works too"),
                    "{clip}: second sentence kept: {body}"
                );
                let comment = words
                    .find("well scratch that")
                    .unwrap_or_else(|| panic!("{clip}: comment removed: {body}"));
                assert!(comment > first, "{clip}: comment moved: {body}");
                assert!(
                    words.ends_with("didn't work") || words.ends_with("did not work"),
                    "{clip}: comment truncated: {body}"
                );
            }
            "end" => assert_eq!(words, "the color is green", "{clip}: {body}"),
            "negative" => assert_eq!(
                words, "the color is green please scratch that idea",
                "{clip}: {body}"
            ),
            _ => unreachable!(),
        }
    }
}
