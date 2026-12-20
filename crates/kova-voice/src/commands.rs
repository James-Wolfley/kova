//! Capture-only spotters. A hit starts transcription early. Only a matching
//! transcript can authorize a command, especially one that presses Enter.
use crate::{dictation::Capture, ending, stt::Recognizer, wake_vad_stt::SherpaKwsDetector};
use kova_core::{KovaConfig, dictation::Destination};
use std::sync::Arc;
use tokio::sync::oneshot;

#[derive(Default)]
pub(crate) struct Commands {
    assistant: Option<SherpaKwsDetector>,
    dictation: Option<SherpaKwsDetector>,
    pending: Option<oneshot::Receiver<Option<String>>>,
    hit: Option<String>,
}

impl Commands {
    pub fn load(cfg: &KovaConfig) -> Self {
        let load = |phrases: String| {
            if phrases.trim_matches([',', ' ']).is_empty() || !cfg.voice.kws_model_dir.is_dir() {
                return None;
            }
            SherpaKwsDetector::load_wake(
                &cfg.voice.kws_model_dir,
                &phrases,
                cfg.voice.kws_score,
                cfg.voice.kws_threshold,
            )
            .map_err(|e| tracing::warn!(error = %e, "Using transcript command fallback"))
            .ok()
        };
        let d = &cfg.dictation;
        let mut phrases = vec![d.cancel_phrases.as_str(), &d.delete_phrases];
        if d.start_by_voice {
            phrases.push(if d.stop_phrase.trim().is_empty() {
                "stop dictation"
            } else {
                &d.stop_phrase
            });
        }
        if d.spoken_send && d.destination == Destination::Paste {
            phrases.push(&d.send_phrase);
        }
        Self {
            assistant: load(ending::finish_keywords(&cfg.voice.finish_phrases)),
            dictation: load(phrases.join(",")),
            ..Default::default()
        }
    }

    pub fn reset(&mut self) {
        self.pending = None;
        self.hit = None;
        for det in [&mut self.assistant, &mut self.dictation]
            .into_iter()
            .flatten()
        {
            if det.samples_since_reset() > 0 {
                det.reset();
            }
        }
    }

    pub fn feed(&mut self, hop: &[f32], dictating: bool) -> bool {
        let detector = if dictating {
            &mut self.dictation
        } else {
            &mut self.assistant
        };
        if let Some(hit) = detector.as_mut().and_then(|d| d.process_samples(hop)) {
            tracing::debug!(%hit, "Capture keyword");
            self.hit = Some(hit);
            self.pending = None;
            return true;
        }
        false
    }

    pub fn probe(&mut self, stt: &Option<Arc<Recognizer>>, audio: &[f32], raw: bool) {
        if self.hit.is_none() {
            return;
        }
        self.transcribe(stt, audio, raw);
    }

    pub fn transcribe(&mut self, stt: &Option<Arc<Recognizer>>, audio: &[f32], raw: bool) {
        if self.pending.is_some() {
            return;
        }
        let Some(stt) = stt.clone() else { return };
        let samples = audio.to_vec();
        let (tx, rx) = oneshot::channel();
        self.pending = Some(rx);
        tokio::task::spawn_blocking(move || {
            if !tx.is_closed() {
                let _ = tx.send(stt.decode(&samples, raw).ok());
            }
        });
    }

    fn take_result(&mut self) -> Option<(String, Option<String>)> {
        let result = match self.pending.as_mut()?.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return None,
            Err(oneshot::error::TryRecvError::Closed) => None,
            Ok(result) => result,
        };
        self.pending = None;
        let hit = self.hit.take();
        result.map(|words| (words, hit))
    }

    pub fn assistant_result(&mut self, cfg: &KovaConfig) -> Option<String> {
        let (raw, _) = self.take_result()?;
        let text = kova_core::apply_vocabulary(&raw, &cfg.vocabulary);
        ending::explicit_finish(&text, &cfg.voice.finish_phrases).map(|_| raw)
    }

    pub fn dictation_result(&mut self, capture: &Capture, cfg: &KovaConfig) -> Option<String> {
        let (words, hit) = self.take_result()?;
        if kova_core::dictation_text::phrase_suffix(&words, &hit?).is_none() {
            return None;
        }
        (capture.needs_confirmation(&words, cfg)
            || (!capture.raw
                && kova_core::dictation_text::configured_command(&words, &cfg.dictation).1
                    == Some(kova_core::dictation_text::Command::DeleteLastSentence)))
        .then_some(words)
    }
}

#[cfg(test)]
#[test]
fn rejected_candidate_releases_the_probe() {
    let (tx, rx) = oneshot::channel();
    let mut commands = Commands {
        hit: Some("I'm done Kova".into()),
        pending: Some(rx),
        ..Default::default()
    };
    let cfg = KovaConfig::default();
    assert!(commands.assistant_result(&cfg).is_none());
    assert!(commands.pending.is_some());
    tx.send(Some("I'm done Nova".into())).unwrap();
    assert!(commands.assistant_result(&cfg).is_none());
    assert!(commands.pending.is_none() && commands.hit.is_none());
}

#[cfg(test)]
#[test]
fn resumed_speech_discards_ready_send_and_raw_never_sends() {
    let mut cfg = KovaConfig::default();
    cfg.dictation.destination = Destination::Paste;
    cfg.dictation.spoken_send = true;
    let pending = || {
        let (tx, rx) = oneshot::channel();
        tx.send(Some("Check it. Paste and send.".into())).unwrap();
        Commands {
            hit: Some("paste and send".into()),
            pending: Some(rx),
            ..Default::default()
        }
    };
    let mut commands = pending();
    let mut capture = Capture::default();
    commands.reset();
    assert!(commands.dictation_result(&capture, &cfg).is_none());
    assert!(pending().dictation_result(&capture, &cfg).is_some());
    capture.raw = true;
    assert!(pending().dictation_result(&capture, &cfg).is_none());
}

#[cfg(test)]
#[test]
#[ignore = "KOVA_COMMAND_AUDIO directory of numbered WAVs and installed models"]
fn replay_commands() {
    use crate::tts::{read_wav_mono_f32, resample_linear};
    let mut cfg = KovaConfig::default();
    cfg.dictation.destination = Destination::Paste;
    cfg.dictation.spoken_send = true;
    cfg.dictation.start_by_voice = true;
    let stt = Recognizer::load(&cfg).unwrap();
    let mut files = std::fs::read_dir(std::env::var_os("KOVA_COMMAND_AUDIO").unwrap())
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension().is_some_and(|s| s == "wav"))
        .collect::<Vec<_>>();
    files.sort();
    let mut commands = Commands::load(&cfg);
    let mut hits = 0;
    let mut cost = std::time::Duration::ZERO;
    let mut total = 0;
    for path in files {
        let name = path.file_stem().unwrap().to_str().unwrap();
        let number = name[..2].parse::<usize>().unwrap();
        let (rate, pcm) = read_wav_mono_f32(&path).unwrap();
        let mut samples = vec![0.; 8000];
        samples.extend(resample_linear(&pcm, rate, 16000));
        let end = samples.iter().rposition(|x| x.abs() > 0.01).unwrap();
        samples.resize(samples.len() + 16000, 0.);
        if std::env::var_os("KOVA_PROBE_NOISE").is_some() {
            let mut seed = 42u32;
            for s in &mut samples {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *s += 0.008 * (seed as i32 as f32 / i32::MAX as f32);
            }
        }
        commands.reset();
        let mut first = None;
        let start = std::time::Instant::now();
        for (i, hop) in samples.chunks(512).enumerate() {
            if commands.feed(hop, number >= 6) {
                first.get_or_insert((i + 1) * 512);
            }
        }
        cost += start.elapsed();
        total += samples.len();
        let words = stt
            .transcribe(&samples[..first.unwrap_or(samples.len()).min(samples.len())])
            .unwrap();
        let ms = first.map(|n| (n as i64 - end as i64) / 16);
        eprintln!("{name} {:?} {ms:?}ms {words:?}", commands.hit);
        if matches!(number, 4 | 5) {
            assert_eq!(
                ending::explicit_finish(&words, &cfg.voice.finish_phrases),
                None
            );
        } else {
            if number == 1 {
                assert!(first.is_some());
                assert_eq!(
                    ending::explicit_finish(&words, &cfg.voice.finish_phrases),
                    Some(ending::Ending::Send("What time is it?"))
                );
            }
            if number == 9 {
                assert_eq!(commands.hit.as_deref(), Some("paste and send"));
            }
            hits += usize::from(first.is_some());
        }
    }
    eprintln!("{hits} hits. {cost:?} for {}ms audio", total / 16);
    assert!(hits >= 6);

    // Local wake history is useful as unrelated speech. Never log its text.
    if let Some(dir) = std::env::var_os("KOVA_TEST_REPLAY") {
        let mut clips = 0;
        let mut candidates = 0;
        for file in std::fs::read_dir(dir).unwrap() {
            let path = file.unwrap().path();
            if !path.extension().is_some_and(|s| s == "wav") {
                continue;
            }
            let (rate, audio) = read_wav_mono_f32(&path).unwrap();
            assert_eq!(rate, 16000);
            clips += 1;
            commands.reset();
            for (i, hop) in audio.chunks(512).enumerate() {
                if commands.feed(hop, false) {
                    candidates += 1;
                    let end = ((i + 1) * 512).min(audio.len());
                    let words = stt.transcribe(&audio[..end]).unwrap();
                    assert!(ending::explicit_finish(&words, &cfg.voice.finish_phrases).is_none());
                }
            }
        }
        eprintln!("{clips} wake clips, {candidates} finish candidates");
    }
}
