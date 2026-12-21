use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use kova_core::kokoro_voice_sid;
use ort::session::Session;
use ort::value::Tensor;
use tracing::{debug, info};

use crate::error::VoiceError;
use crate::playback::AudioSink;
use crate::preprocess::prepare_for_speech;
use crate::tts::{SpeakRequest, TtsEngine};
use crate::wake_vad_stt::build_cpu_session;

const KOKORO_STYLE_DIM: usize = 256;
const KOKORO_MAX_PHONEME_LEN: usize = 510;

// scripts/optimize-kokoro.py only supports this specific INT8 graph. Ignore
// stale or partial derivatives after an upgrade or interrupted transfer.
fn matches_hash(path: &Path, expected: &str) -> bool {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut digest = Sha256::new();
    let mut buf = [0; 16384];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => digest.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        == expected
}

fn kokoro_session(path: &Path) -> Result<Session, VoiceError> {
    let fast = path.with_file_name("model.matmul.onnx");
    if fast.is_file()
        && matches_hash(
            path,
            "75635ea3b85a32d00094dcdd61a258aba87c160f7c264c304a7b3ae9d734195e",
        )
        && matches_hash(
            &fast,
            "ff9999ed815eb70964c0ca925cee0dd436d929eb13ab6be72948ebb4d72046b7",
        )
    {
        match build_cpu_session(&fast, 4) {
            Ok(session) => {
                info!("Kokoro INT8 matrix multiplication graph loaded");
                return Ok(session);
            }
            Err(err) => tracing::warn!("Kokoro optimized graph unavailable: {err}"),
        }
    }
    build_cpu_session(path, 4)
}

/// Tier 1 CPU-Only TTS engine powered by Kokoro-82M directly on `ort` (ONNX Runtime CPU).
/// Runs completely in-process with 0 MB VRAM, 50+ voices (`voices.bin`), and sentence-by-sentence
/// streaming into PipeWire playback without pulling in `sherpa-onnx`'s C++ TTS objects.
pub struct KokoroTts {
    session: Mutex<Session>,
    voices: Vec<f32>,
    num_speakers: usize,
    tokens: HashMap<String, i64>,
    lexicon: HashMap<String, String>,
    input_names: KokoroInputNames,
}

struct KokoroInputNames {
    tokens: String,
    style: String,
    speed: String,
}

impl KokoroTts {
    pub fn load(kokoro_dir: &Path) -> Result<Self, VoiceError> {
        let model_path = ["model.int8.onnx", "model.onnx"]
            .iter()
            .map(|f| kokoro_dir.join(f))
            .find(|p| p.is_file())
            .ok_or_else(|| {
                VoiceError::MissingModel(kokoro_dir.join("model.int8.onnx").display().to_string())
            })?;
        let voices_path = kokoro_dir.join("voices.bin");
        let tokens_path = kokoro_dir.join("tokens.txt");
        if !voices_path.is_file() {
            return Err(VoiceError::MissingModel(voices_path.display().to_string()));
        }
        if !tokens_path.is_file() {
            return Err(VoiceError::MissingModel(tokens_path.display().to_string()));
        }

        let session = kokoro_session(&model_path)?;
        let input_names = resolve_input_names(&session);

        let voices_bytes = fs::read(&voices_path)
            .map_err(|e| VoiceError::Tts(format!("failed to read voices.bin: {e}")))?;
        if voices_bytes.len() % 4 != 0 {
            return Err(VoiceError::Tts("corrupt voices.bin size".into()));
        }
        let voices: Vec<f32> = voices_bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let stride = KOKORO_MAX_PHONEME_LEN * KOKORO_STYLE_DIM;
        let num_speakers = (voices.len() / stride).max(1);

        let tokens = load_tokens(&tokens_path)?;
        let lexicon = load_lexicon(kokoro_dir);

        info!(
            dir = %kokoro_dir.display(),
            speakers = num_speakers,
            lexicon_words = lexicon.len(),
            "Kokoro-82M CPU ONNX TTS loaded (0 VRAM)"
        );

        Ok(Self {
            session: Mutex::new(session),
            voices,
            num_speakers,
            tokens,
            lexicon,
            input_names,
        })
    }

    fn style_vector(&self, sid: i32, phoneme_len: usize) -> Vec<f32> {
        let spk = (sid.max(0) as usize).min(self.num_speakers.saturating_sub(1));
        let idx = phoneme_len.min(KOKORO_MAX_PHONEME_LEN - 1);
        let offset = (spk * KOKORO_MAX_PHONEME_LEN + idx) * KOKORO_STYLE_DIM;
        if offset + KOKORO_STYLE_DIM <= self.voices.len() {
            self.voices[offset..offset + KOKORO_STYLE_DIM].to_vec()
        } else {
            vec![0.0; KOKORO_STYLE_DIM]
        }
    }

    fn text_to_token_ids(&self, text: &str) -> Vec<i64> {
        let phonemes = text_to_phonemes(text, &self.lexicon);
        let mut ids = Vec::with_capacity(phonemes.chars().count() + 2);
        ids.push(0); // BOS pad
        for ch in phonemes.chars() {
            let key = ch.to_string();
            if let Some(&id) = self.tokens.get(&key) {
                ids.push(id);
                if ids.len() >= KOKORO_MAX_PHONEME_LEN + 1 {
                    break;
                }
            }
        }
        ids.push(0); // EOS pad
        ids
    }
}

impl TtsEngine for KokoroTts {
    fn name(&self) -> &'static str {
        "kokoro-82m-cpu"
    }

    fn synthesize_stream(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError> {
        let cleaned = prepare_for_speech(&req.text, false);
        if cleaned.is_empty() {
            return Ok(());
        }
        let sid = kokoro_voice_sid(&req.voice);
        let speed = req.speed.clamp(0.5, 2.0);
        let started = std::time::Instant::now();

        for sentence in split_sentences(&cleaned) {
            if cancel.load(Ordering::SeqCst) {
                return Err(VoiceError::Cancelled);
            }
            let ids = self.text_to_token_ids(&sentence);
            if ids.len() <= 2 {
                continue;
            }
            let phoneme_len = ids.len().saturating_sub(2);
            let style = self.style_vector(sid, phoneme_len);

            let tokens_tensor = Tensor::from_array(([1usize, ids.len()], ids))
                .map_err(|e| VoiceError::Tts(format!("Kokoro tokens tensor: {e}")))?;
            let style_tensor = Tensor::from_array(([1usize, KOKORO_STYLE_DIM], style))
                .map_err(|e| VoiceError::Tts(format!("Kokoro style tensor: {e}")))?;
            let speed_tensor = Tensor::from_array(([1usize], vec![speed]))
                .map_err(|e| VoiceError::Tts(format!("Kokoro speed tensor: {e}")))?;

            let mut pcm: Vec<f32> = {
                let mut sess = self.session.lock().unwrap_or_else(|e| e.into_inner());
                let outputs = sess
                    .run(ort::inputs![
                        self.input_names.tokens.as_str() => tokens_tensor,
                        self.input_names.style.as_str() => style_tensor,
                        self.input_names.speed.as_str() => speed_tensor,
                    ])
                    .map_err(|e| VoiceError::Tts(format!("Kokoro ONNX inference failed: {e}")))?;
                let (_shape, data) = outputs[0]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| VoiceError::Tts(format!("Kokoro audio extract failed: {e}")))?;
                data.to_vec()
            };

            if !pcm.is_empty() {
                suppress_kokoro_whine(&mut pcm);
                let pcm = trim_sentence_padding(&pcm);
                // Push in ~200 ms chunks so cancellation feels instant.
                for chunk in pcm.chunks(4800) {
                    sink.push_samples(chunk, cancel)?;
                }
            }
        }

        debug!(
            voice = %req.voice,
            sid,
            elapsed_ms = started.elapsed().as_millis(),
            "Kokoro CPU utterance finished"
        );
        Ok(())
    }
}

/// Raw 24 kHz Kokoro output has narrow lines at 4.8 and 9.6 kHz across voices.
/// Run each 80 Hz notch both ways over the whole sentence to avoid phase shift
/// and restarting the filter at every playback chunk.
fn suppress_kokoro_whine(pcm: &mut [f32]) {
    use std::f64::consts::{PI, TAU};

    fn filter<'a>(mut samples: impl Iterator<Item = &'a mut f32>, gain: f64, b1: f64) {
        // Second-order notch with unity gain at DC and Nyquist.
        let a2 = 2.0 * gain - 1.0;
        // Assume a constant signal beyond the sentence boundary.
        let Some(first) = samples.next() else { return };
        let mut z1 = (1.0 - gain) * f64::from(*first);
        let mut z2 = z1;
        for sample in samples {
            let x = f64::from(*sample);
            let y = gain * x + z1;
            z1 = b1 * (x - y) + z2;
            z2 = gain * x - a2 * y;
            *sample = y as f32;
        }
    }

    let rate = f64::from(crate::PLAYBACK_SAMPLE_RATE);
    let gain = 1.0 / (1.0 + (PI * 80.0 / rate).tan());
    for hz in [4800.0, 9600.0] {
        let b1 = -2.0 * gain * (TAU * hz / rate).cos();
        filter(pcm.iter_mut(), gain, b1);
        filter(pcm.iter_mut().rev(), gain, b1);
    }
}

fn resolve_input_names(session: &Session) -> KokoroInputNames {
    let names: Vec<String> = session.inputs().iter().map(|i| i.name().to_string()).collect();
    let tokens = names
        .iter()
        .find(|n| n.contains("token") || n.contains("input_id"))
        .cloned()
        .unwrap_or_else(|| "tokens".to_string());
    let style = names
        .iter()
        .find(|n| n.contains("style"))
        .cloned()
        .unwrap_or_else(|| "style".to_string());
    let speed = names
        .iter()
        .find(|n| n.contains("speed"))
        .cloned()
        .unwrap_or_else(|| "speed".to_string());
    KokoroInputNames {
        tokens,
        style,
        speed,
    }
}

fn load_tokens(path: &Path) -> Result<HashMap<String, i64>, VoiceError> {
    let raw = fs::read_to_string(path)
        .map_err(|e| VoiceError::Tts(format!("failed to read tokens.txt: {e}")))?;
    let mut map = HashMap::new();
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        // Format: `<symbol> <id>` where `<symbol>` itself may be a single space (`"  16"`).
        if let Some(last_space) = line.rfind(' ') {
            let sym = &line[..last_space];
            let id_str = line[last_space + 1..].trim();
            if let Ok(id) = id_str.parse::<i64>() {
                map.insert(sym.to_string(), id);
            }
        }
    }
    Ok(map)
}

fn load_lexicon(dir: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for fname in ["lexicon-us-en.txt", "lexicon-en-us.txt", "lexicon-gb-en.txt"] {
        let p = dir.join(fname);
        if let Ok(raw) = fs::read_to_string(&p) {
            for line in raw.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Some((word, rest)) = line.split_once(|c: char| c.is_whitespace()) {
                    let key = word.to_ascii_lowercase();
                    // Sherpa lexicon stores space-separated IPA phonemes; Kokoro expects compact IPA.
                    let compact: String = rest.split_whitespace().collect();
                    if !compact.is_empty() {
                        map.entry(key).or_insert(compact);
                    }
                }
            }
            if !map.is_empty() {
                break;
            }
        }
    }
    map
}

// Kokoro pads each inference independently. Keep a short breath on either
// side, including room for quiet consonants. Never cut inside the sentence.
fn trim_sentence_padding(pcm: &[f32]) -> &[f32] {
    const FRAME: usize = 240; // 10 ms at 24 kHz
    let audible = |frame: &[f32]| {
        frame.iter().map(|x| x * x).sum::<f32>() > frame.len() as f32 * 1e-6
    };
    let Some(first) = pcm.chunks(FRAME).position(audible) else {
        return pcm;
    };
    let last = pcm.chunks(FRAME).rposition(audible).unwrap();
    let start = first.saturating_sub(10) * FRAME;
    let end = ((last + 1 + 16) * FRAME).min(pcm.len());
    &pcm[start..end]
}

fn split_sentences(text: &str) -> Vec<String> {
    // Expand only in the speech copy. Keep the period for a real sentence
    // ending, and spell out both initials so "a.m." isn't read as the verb.
    static TITLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\bDr\. (\p{Lu})").unwrap()
    });
    static TIME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"([0-9]) ?([aApP])\.[mM]\. (\p{Ll})").unwrap()
    });
    let text = TITLE.replace_all(text, "Doctor $1");
    let text = TIME.replace_all(&text, "$1 $2 M $3");
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        cur.push(c);
        let at_end = i + 1 == chars.len();
        let next_space = chars.get(i + 1).is_some_and(|n| n.is_whitespace());
        if (matches!(c, '.' | '!' | '?' | ';') && (at_end || next_space)) || cur.len() >= 220 {
            let t = cur.trim().to_string();
            if t.chars().any(char::is_alphanumeric) {
                out.push(t);
            }
            cur.clear();
        }
    }
    let rem = cur.trim().to_string();
    if rem.chars().any(char::is_alphanumeric) {
        out.push(rem);
    }
    out
}

fn text_to_phonemes(text: &str, lexicon: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut word = String::new();

    let flush_word = |w: &mut String, out: &mut String| {
        if w.is_empty() {
            return;
        }
        let lower = w.to_ascii_lowercase();
        let bare = lower.trim_matches('\'');
        if let Some(ipa) = lexicon.get(&lower).or_else(|| lexicon.get(bare)) {
            out.push_str(ipa);
        } else if let Some((left, right)) = bare.split_once('\'')
            && right.len() > 1 && !matches!(right, "ll" | "ve" | "re")
            && let (Some(a), Some(b)) = (lexicon.get(left), lexicon.get(right))
        {
            // A closing quote without whitespace can separate two ordinary words.
            out.push_str(a);
            out.push(' ');
            out.push_str(b);
        } else {
            out.push_str(&fallback_grapheme_to_ipa(&lower));
        }
        w.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphabetic() || matches!(ch, '\'' | '’') {
            word.push(if ch == '’' { '\'' } else { ch });
        } else {
            flush_word(&mut word, &mut out);
            match ch {
                // A dash is a word boundary, not a long prosodic pause.
                ' ' | '\t' | '\n' | '—' | '–' | '―' | '‒' | '‑' | '-' | '…' => {
                    if !out.ends_with(' ') && !out.is_empty() {
                        out.push(' ');
                    }
                }
                ',' | '.' | '!' | '?' | ';' | ':' => out.push(ch),
                '0'..='9' => {
                    let digit_word = match ch {
                        '0' => "zero",
                        '1' => "one",
                        '2' => "two",
                        '3' => "three",
                        '4' => "four",
                        '5' => "five",
                        '6' => "six",
                        '7' => "seven",
                        '8' => "eight",
                        _ => "nine",
                    };
                    if let Some(ipa) = lexicon.get(digit_word) {
                        out.push_str(ipa);
                    } else {
                        out.push_str(digit_word);
                    }
                    out.push(' ');
                }
                _ => {}
            }
        }
    }
    flush_word(&mut word, &mut out);
    out.trim().to_string()
}

/// Simple English grapheme-to-IPA fallback for words absent from the lexicon (e.g. "Kova").
fn fallback_grapheme_to_ipa(word: &str) -> String {
    let bytes = word.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &word[i..];
        if rest.starts_with("sh") {
            out.push('ʃ');
            i += 2;
        } else if rest.starts_with("ch") {
            out.push_str("tʃ");
            i += 2;
        } else if rest.starts_with("th") {
            out.push('θ');
            i += 2;
        } else if rest.starts_with("ng") {
            out.push('ŋ');
            i += 2;
        } else if rest.starts_with("ph") {
            out.push('f');
            i += 2;
        } else if rest.starts_with("ee") || rest.starts_with("ea") {
            out.push('i');
            i += 2;
        } else if rest.starts_with("oo") {
            out.push('u');
            i += 2;
        } else {
            let c = bytes[i] as char;
            match c {
                'c' => out.push('k'),
                'j' => out.push_str("dʒ"),
                'q' => out.push('k'),
                'x' => out.push_str("ks"),
                'y' => out.push('j'),
                '\'' => {}
                other => out.push(other),
            }
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_and_times_do_not_split_continuing_sentences() {
        assert_eq!(split_sentences("Ask Dr. Smith."), ["Ask Doctor Smith."]);
        assert_eq!(split_sentences("At 3:15 p.m. today."), ["At 3:15 p M today."]);
        assert_eq!(split_sentences("At 8A.M. tomorrow."), ["At 8 A M tomorrow."]);
        assert_eq!(split_sentences("At 8 a.m. Then go."), ["At 8 a.m.", "Then go."]);
        assert_eq!(split_sentences("I am ready."), ["I am ready."]);
    }

    #[test]
    fn kokoro_preserves_word_boundaries_and_skips_punctuation_only_segments() {
        let lex = HashMap::from([
            ("yes".into(), "jɛs".into()),
            ("now".into(), "naʊ".into()),
            ("it's".into(), "ɪts".into()),
        ]);
        for mark in ["—", " — ", "–", " - ", "——", "…", "‑"] {
            assert_eq!(text_to_phonemes(&format!("Yes{mark}now"), &lex), "jɛs naʊ");
        }
        assert_eq!(text_to_phonemes("It’s now.", &lex), "ɪts naʊ.");
        assert_eq!(text_to_phonemes("Yes’now", &lex), "jɛs naʊ");
        assert_eq!(text_to_phonemes("‘Yes’ now", &lex), "jɛs naʊ");
        assert_eq!(split_sentences("Yes . . . now!"), ["Yes .", "now!"]);
    }

    #[test]
    fn padding_trim_leaves_quiet_speech_and_internal_breaks_untouched() {
        let mut pcm = vec![0.0001; 200 * 240];
        pcm[50 * 240..51 * 240].fill(0.002);
        pcm[150 * 240..151 * 240].fill(0.002);
        assert_eq!(trim_sentence_padding(&pcm), &pcm[40 * 240..167 * 240]);
        assert_eq!(trim_sentence_padding(&pcm[..100]), &pcm[..100]);
        assert_eq!(trim_sentence_padding(&pcm[50 * 240..151 * 240]), &pcm[50 * 240..151 * 240]);
    }

    #[test]
    fn notch_handles_short_or_silent_sentences() {
        for len in [0, 1, 7, 4801] {
            let mut pcm = vec![0.0; len];
            suppress_kokoro_whine(&mut pcm);
            assert!(pcm.iter().all(|&x| x == 0.0));
        }
    }

    #[test]
    fn removes_kokoro_tones_without_dulling_speech() {
        let rate = crate::PLAYBACK_SAMPLE_RATE as usize;
        for hz in [200, 3200, 4400, 4800, 5200, 8000, 9600, 10500] {
            let mut pcm: Vec<_> = (0..rate)
                .map(|i| (std::f64::consts::TAU * hz as f64 * i as f64 / rate as f64).sin() as f32)
                .collect();
            suppress_kokoro_whine(&mut pcm);
            // Exclude the onset and end of the synthetic continuous tone.
            let middle = &pcm[rate / 10..9 * rate / 10];
            let gain = (2.0 * middle.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>()
                / middle.len() as f64)
                .sqrt();
            if matches!(hz, 4800 | 9600) {
                assert!(gain < 0.001, "{hz} Hz gain {gain}");
            } else {
                assert!((gain - 1.0).abs() < 0.012, "{hz} Hz gain {gain}");
            }
        }
    }

    #[test]
    fn splits_sentences_and_maps_lexicon_phonemes() {
        let parts = split_sentences("Hello Kova! Tests passed cleanly. What next?");
        assert_eq!(parts.len(), 3);
        let mut lex = HashMap::new();
        lex.insert("hello".into(), "həloʊ".into());
        let ipa = text_to_phonemes("Hello Kova!", &lex);
        assert!(ipa.starts_with("həloʊ "));
        assert!(ipa.ends_with('!'));
    }
}
