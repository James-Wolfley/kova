use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ort::environment::Environment;
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::Tensor;
use serde::{Deserialize, Serialize};

use crate::error::VoiceError;

static ORT_ENV: OnceLock<Result<Environment, String>> = OnceLock::new();

pub fn ort_env() -> Result<&'static Environment, VoiceError> {
    let res = ORT_ENV.get_or_init(|| {
        ort::init()
            .with_name("kova")
            .build()
            .map_err(|e| e.to_string())
    });
    res.as_ref().map_err(|e| VoiceError::Onnx(e.clone()))
}

pub fn build_cpu_session(path: &Path, threads: usize) -> Result<Session, VoiceError> {
    let env = ort_env()?;
    if !path.is_file() {
        return Err(VoiceError::MissingModel(path.display().to_string()));
    }
    Session::builder(env)
        .map_err(|e| VoiceError::Onnx(e.to_string()))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| VoiceError::Onnx(e.to_string()))?
        .with_intra_threads(threads)
        .map_err(|e| VoiceError::Onnx(e.to_string()))?
        .with_inter_threads(1)
        .map_err(|e| VoiceError::Onnx(e.to_string()))?
        .with_intra_op_spinning(false)
        .map_err(|e| VoiceError::Onnx(e.to_string()))?
        .commit_from_file(path)
        .map_err(|e| VoiceError::Onnx(format!("failed to load {}: {e}", path.display())))
}

/// 3-stage openWakeWord detector (melspectrogram -> embedding -> wake classifier).
/// Works with `hey_jarvis_v0.1.onnx` or any compatible custom `[1, 16, 96]` openWakeWord classifier.
pub struct WakeWordDetector {
    mel_session: Session,
    emb_session: Session,
    cls_session: Session,
    mel_buffer: VecDeque<[f32; 32]>,
    emb_buffer: VecDeque<[f32; 96]>,
    frames_since_emb: usize,
    threshold: f32,
    cooldown_chunks: usize,
}

impl WakeWordDetector {
    pub const CHUNK_SAMPLES: usize = 1280; // 80 ms @ 16 kHz

    pub fn load(
        mel_path: &Path,
        emb_path: &Path,
        cls_path: &Path,
        threshold: f32,
    ) -> Result<Self, VoiceError> {
        let mel_session = build_cpu_session(mel_path, 2)?;
        let emb_session = build_cpu_session(emb_path, 2)?;
        let cls_session = build_cpu_session(cls_path, 1)?;
        Ok(Self {
            mel_session,
            emb_session,
            cls_session,
            mel_buffer: VecDeque::with_capacity(96),
            emb_buffer: VecDeque::with_capacity(20),
            frames_since_emb: 0,
            threshold,
            cooldown_chunks: 0,
        })
    }

    pub fn reset(&mut self) {
        self.mel_buffer.clear();
        self.emb_buffer.clear();
        self.frames_since_emb = 0;
        self.cooldown_chunks = 0;
    }

    pub fn set_threshold(&mut self, threshold: f32) {
        self.threshold = threshold.clamp(0.1, 0.95);
    }

    /// Processes one 1280-sample (80 ms) 16 kHz f32 chunk in `[-1.0, 1.0]`.
    /// Returns `Ok(Some(score))` when wake word triggers above threshold.
    pub fn process_chunk(&mut self, samples: &[f32]) -> Result<Option<f32>, VoiceError> {
        if samples.len() != Self::CHUNK_SAMPLES {
            return Ok(None);
        }

        // openWakeWord melspectrogram expects int16-scaled float32 audio.
        let scaled: Vec<f32> = samples
            .iter()
            .map(|&s| s.clamp(-1.0, 1.0) * 32767.0)
            .collect();
        let mel_in = Tensor::from_array(([1usize, Self::CHUNK_SAMPLES], scaled))
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let mel_out = self
            .mel_session
            .run(ort::inputs![mel_in])
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let (_, mel_data) = mel_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;

        // Typically 5 frames x 32 mel bins per 80 ms chunk.
        for frame in mel_data.chunks_exact(32) {
            let mut norm = [0.0f32; 32];
            for (dst, &v) in norm.iter_mut().zip(frame.iter()) {
                *dst = v / 10.0 + 2.0;
            }
            self.mel_buffer.push_back(norm);
            while self.mel_buffer.len() > 80 {
                self.mel_buffer.pop_front();
            }
            self.frames_since_emb += 1;
        }

        if self.cooldown_chunks > 0 {
            self.cooldown_chunks -= 1;
        }

        // Run embedding model every ~8 new mel frames once we have at least 76 frames.
        if self.mel_buffer.len() < 76 || self.frames_since_emb < 5 {
            return Ok(None);
        }
        self.frames_since_emb = 0;

        let start = self.mel_buffer.len() - 76;
        let mut emb_input = Vec::with_capacity(76 * 32);
        for i in start..self.mel_buffer.len() {
            emb_input.extend_from_slice(&self.mel_buffer[i]);
        }
        let emb_tensor = Tensor::from_array(([1usize, 76, 32, 1], emb_input))
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let emb_out = self
            .emb_session
            .run(ort::inputs![emb_tensor])
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let (_, emb_data) = emb_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        if emb_data.len() < 96 {
            return Ok(None);
        }
        let mut emb = [0.0f32; 96];
        emb.copy_from_slice(&emb_data[..96]);
        self.emb_buffer.push_back(emb);
        while self.emb_buffer.len() > 16 {
            self.emb_buffer.pop_front();
        }

        if self.emb_buffer.len() < 16 {
            return Ok(None);
        }

        let mut cls_input = Vec::with_capacity(16 * 96);
        for frame in &self.emb_buffer {
            cls_input.extend_from_slice(frame);
        }
        let cls_tensor = Tensor::from_array(([1usize, 16, 96], cls_input))
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let cls_out = self
            .cls_session
            .run(ort::inputs![cls_tensor])
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let (_, score_data) = cls_out[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let score = score_data.first().copied().unwrap_or(0.0);

        if score >= self.threshold && self.cooldown_chunks == 0 {
            // ~1.5 s cooldown (19 chunks * 80 ms) to avoid double triggers.
            self.cooldown_chunks = 19;
            return Ok(Some(score));
        }

        Ok(None)
    }
}

/// Silero VAD v5 with proper 64-sample context carry at 16 kHz.
pub struct SileroVad {
    session: Session,
    state: Vec<f32>,
    context: [f32; Self::CONTEXT_SAMPLES],
}

impl SileroVad {
    pub const HOP_SAMPLES: usize = 512; // 32 ms @ 16 kHz
    pub const CONTEXT_SAMPLES: usize = 64;

    pub fn load(path: &Path) -> Result<Self, VoiceError> {
        let session = build_cpu_session(path, 1)?;
        Ok(Self {
            session,
            state: vec![0.0f32; 2 * 1 * 128],
            context: [0.0f32; Self::CONTEXT_SAMPLES],
        })
    }

    pub fn reset(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
    }

    /// Processes one 512-sample 16 kHz f32 frame in `[-1.0, 1.0]` and returns speech probability.
    pub fn probability(&mut self, samples: &[f32]) -> Result<f32, VoiceError> {
        if samples.len() != Self::HOP_SAMPLES {
            return Ok(0.0);
        }
        let mut input = Vec::with_capacity(Self::CONTEXT_SAMPLES + Self::HOP_SAMPLES);
        input.extend_from_slice(&self.context);
        input.extend_from_slice(samples);
        self.context
            .copy_from_slice(&samples[Self::HOP_SAMPLES - Self::CONTEXT_SAMPLES..]);

        let x = Tensor::from_array(([1usize, Self::CONTEXT_SAMPLES + Self::HOP_SAMPLES], input))
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let state = Tensor::from_array(([2usize, 1, 128], self.state.clone()))
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let sr = Tensor::from_array(([1usize], vec![16_000i64]))
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;

        let outputs = self
            .session
            .run(ort::inputs!["input" => x, "state" => state, "sr" => sr])
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;

        let (_, prob_data) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| VoiceError::Onnx(e.to_string()))?;
        let prob = prob_data.first().copied().unwrap_or(0.0);

        if outputs.len() > 1 {
            if let Ok((_, next_state)) = outputs[1].try_extract_tensor::<f32>() {
                if next_state.len() == self.state.len() {
                    self.state.copy_from_slice(next_state);
                }
            }
        }
        Ok(prob)
    }
}

/// Parakeet TDT offline speech recognizer on CPU via `sherpa-onnx`.
pub struct ParakeetStt {
    recognizer: sherpa_onnx::OfflineRecognizer,
}

impl ParakeetStt {
    pub fn load(model_dir: &Path) -> Result<Self, VoiceError> {
        let encoder = model_dir.join("encoder.int8.onnx");
        let decoder = model_dir.join("decoder.int8.onnx");
        let joiner = model_dir.join("joiner.int8.onnx");
        let tokens = model_dir.join("tokens.txt");
        for p in [&encoder, &decoder, &joiner, &tokens] {
            if !p.is_file() {
                return Err(VoiceError::MissingModel(p.display().to_string()));
            }
        }

        let mut cfg = sherpa_onnx::OfflineRecognizerConfig::default();
        cfg.model_config.transducer.encoder = Some(encoder.to_string_lossy().into_owned());
        cfg.model_config.transducer.decoder = Some(decoder.to_string_lossy().into_owned());
        cfg.model_config.transducer.joiner = Some(joiner.to_string_lossy().into_owned());
        cfg.model_config.tokens = Some(tokens.to_string_lossy().into_owned());
        cfg.model_config.model_type = Some("nemo_transducer".to_string());
        cfg.model_config.num_threads = 4;
        cfg.model_config.provider = Some("cpu".to_string());

        let recognizer = sherpa_onnx::OfflineRecognizer::create(&cfg)
            .ok_or_else(|| VoiceError::Stt("failed to initialize sherpa-onnx Parakeet recognizer".into()))?;
        Ok(Self { recognizer })
    }

    pub fn transcribe(&self, samples_16k: &[f32]) -> Result<String, VoiceError> {
        if samples_16k.is_empty() {
            return Ok(String::new());
        }
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(16_000, samples_16k);
        self.recognizer.decode(&stream);
        let text = stream
            .get_result()
            .map(|r| r.text.trim().to_string())
            .unwrap_or_default();
        Ok(text)
    }
}

/// Finds a model file inside `dir` starting with `prefix`, preferring `.int8.onnx` over `.onnx`.
pub fn find_kws_model_file(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut fallback: Option<PathBuf> = None;
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with(prefix) || !name.ends_with(".onnx") {
            continue;
        }
        if name.ends_with(".int8.onnx") {
            return Some(path);
        }
        if fallback.is_none() {
            fallback = Some(path);
        }
    }
    fallback
}

/// Tokenizes comma- or newline-separated custom wake phrases into sherpa-onnx BPE `keywords.txt` format
/// using greedy longest-match against `tokens.txt` (SentencePiece `▁`-prefixed English BPE).
pub fn tokenize_kws_phrases_from_tokens(
    phrases_csv: &str,
    tokens: &HashSet<String>,
) -> Result<String, VoiceError> {
    let mut lines = Vec::new();

    for raw_phrase in phrases_csv.split(|c| c == ',' || c == ';' || c == '\n') {
        let display = raw_phrase.trim().replace('@', "");
        if display.is_empty() {
            continue;
        }

        let mut pieces: Vec<String> = Vec::new();
        for raw_word in display.split_whitespace() {
            let cleaned: String = raw_word
                .chars()
                .filter(|c| c.is_ascii_alphabetic() || *c == '\'')
                .map(|c| c.to_ascii_uppercase())
                .collect();
            if cleaned.is_empty() {
                continue;
            }
            // The bundled Sherpa BPE model merges ATION before TA. Greedy
            // longest-prefix matching would incorrectly produce TA TION.
            if cleaned == "DICTATION" && ["▁DI", "C", "T", "ATION"].iter().all(|t| tokens.contains(*t)) {
                pieces.extend(["▁DI", "C", "T", "ATION"].map(String::from));
                continue;
            }
            let prefixed = format!("\u{2581}{cleaned}");
            let mut rest = prefixed.as_str();
            while !rest.is_empty() {
                // Find the longest UTF-8 prefix present in `tokens`.
                let mut matched: Option<&str> = None;
                for (byte_idx, _) in rest.char_indices().skip(1) {
                    let candidate = &rest[..byte_idx];
                    if tokens.contains(candidate) {
                        matched = Some(candidate);
                    }
                }
                if tokens.contains(rest) {
                    matched = Some(rest);
                }

                if let Some(tok) = matched {
                    pieces.push(tok.to_string());
                    rest = &rest[tok.len()..];
                } else {
                    // Advance one character if an unknown symbol slips through.
                    let first_len = rest.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                    rest = &rest[first_len..];
                }
            }
        }

        if !pieces.is_empty() {
            // sherpa-onnx splits each keywords line on whitespace, so `@display` must not contain spaces.
            let tag = display
                .split_whitespace()
                .collect::<Vec<_>>()
                .join("_");
            lines.push(format!("{} @{tag}", pieces.join(" ")));
        }
    }

    if lines.is_empty() {
        return Err(VoiceError::Onnx(
            "wake phrases did not produce any valid KWS tokens".into(),
        ));
    }
    Ok(lines.join("\n"))
}

pub fn load_kws_token_set(tokens_path: &Path) -> Result<HashSet<String>, VoiceError> {
    if !tokens_path.is_file() {
        return Err(VoiceError::MissingModel(tokens_path.display().to_string()));
    }
    let content = std::fs::read_to_string(tokens_path)
        .map_err(|e| VoiceError::Onnx(format!("failed to read {}: {e}", tokens_path.display())))?;
    let mut set = HashSet::new();
    for line in content.lines() {
        let Some(tok) = line.split_whitespace().next() else {
            continue;
        };
        if tok.starts_with('<') && tok.ends_with('>') {
            continue;
        }
        set.insert(tok.to_string());
    }
    Ok(set)
}

pub fn tokenize_kws_phrases(phrases_csv: &str, tokens_path: &Path) -> Result<String, VoiceError> {
    let tokens = load_kws_token_set(tokens_path)?;
    tokenize_kws_phrases_from_tokens(phrases_csv, &tokens)
}

/// Compensate for low PipeWire echo-cancelled input on the wake copy only.
#[cfg(all(unix, feature = "pipewire"))]
#[derive(Default)]
pub(crate) struct WakeGain {
    peak: f32,
}

#[cfg(all(unix, feature = "pipewire"))]
impl WakeGain {
    pub(crate) fn apply(&mut self, chunk: &mut [f32]) {
        // Follow loud peaks immediately, then decay over successive 80 ms
        // chunks so the gain stays fairly steady between syllables.
        self.peak = chunk.iter().map(|x| x.abs()).fold(self.peak * 0.9, f32::max);
        if self.peak > 0.0 && self.peak < 0.18 {
            let gain = (0.18 / self.peak).min(12.0);
            for sample in chunk {
                *sample *= gain;
            }
        }
    }
}

/// Zero-shot streaming keyword spotter powered by `sherpa-onnx` Zipformer KWS.
/// Supports arbitrary user-defined wake phrases like `"Hey Kova"` or `"Kova"` without training.
pub struct SherpaKwsDetector {
    // Drop stream before spotter.
    stream: sherpa_onnx::OnlineStream,
    spotter: sherpa_onnx::KeywordSpotter,
    compiled_keywords: String,
    cooldown_samples: usize,
    samples_since_reset: usize,
    quiet_samples: usize,
    quiet_tail: VecDeque<f32>,
}

impl SherpaKwsDetector {
    const COOLDOWN_SAMPLES: usize = 7_680; // 480 ms @ 16 kHz
    const QUIET_PAUSE: usize = 12_800; // 800 ms
    const PRE_ROLL: usize = 1_920; // 120 ms

    pub fn load(
        model_dir: &Path,
        phrases_csv: &str,
        keywords_score: f32,
        keywords_threshold: f32,
    ) -> Result<Self, VoiceError> {
        Self::load_paths(model_dir, phrases_csv, keywords_score, keywords_threshold, 4)
    }

    pub(crate) fn load_paths(
        model_dir: &Path,
        phrases_csv: &str,
        keywords_score: f32,
        keywords_threshold: f32,
        paths: i32,
    ) -> Result<Self, VoiceError> {
        let encoder = find_kws_model_file(model_dir, "encoder")
            .ok_or_else(|| VoiceError::MissingModel(model_dir.join("encoder*.onnx").display().to_string()))?;
        let decoder = find_kws_model_file(model_dir, "decoder")
            .ok_or_else(|| VoiceError::MissingModel(model_dir.join("decoder*.onnx").display().to_string()))?;
        let joiner = find_kws_model_file(model_dir, "joiner")
            .ok_or_else(|| VoiceError::MissingModel(model_dir.join("joiner*.onnx").display().to_string()))?;
        let tokens = model_dir.join("tokens.txt");
        if !tokens.is_file() {
            return Err(VoiceError::MissingModel(tokens.display().to_string()));
        }

        let compiled_keywords = tokenize_kws_phrases(phrases_csv, &tokens)?;

        let mut cfg = sherpa_onnx::KeywordSpotterConfig::default();
        cfg.model_config.transducer.encoder = Some(encoder.to_string_lossy().into_owned());
        cfg.model_config.transducer.decoder = Some(decoder.to_string_lossy().into_owned());
        cfg.model_config.transducer.joiner = Some(joiner.to_string_lossy().into_owned());
        cfg.model_config.tokens = Some(tokens.to_string_lossy().into_owned());
        cfg.model_config.num_threads = 2;
        cfg.model_config.provider = Some("cpu".to_string());
        cfg.max_active_paths = paths;
        cfg.num_trailing_blanks = 1;
        cfg.keywords_score = keywords_score.clamp(0.1, 5.0);
        cfg.keywords_threshold = keywords_threshold.clamp(0.05, 0.95);
        cfg.keywords_buf = Some(compiled_keywords.clone());

        let spotter = sherpa_onnx::KeywordSpotter::create(&cfg).ok_or_else(|| {
            VoiceError::Onnx("failed to initialize sherpa-onnx KeywordSpotter".into())
        })?;
        let stream = spotter.create_stream();

        Ok(Self {
            stream,
            spotter,
            compiled_keywords,
            cooldown_samples: 0,
            samples_since_reset: 0,
            quiet_samples: 0,
            quiet_tail: VecDeque::with_capacity(Self::PRE_ROLL),
        })
    }

    pub fn compiled_keywords(&self) -> &str {
        &self.compiled_keywords
    }

    pub fn samples_since_reset(&self) -> usize {
        self.samples_since_reset
    }

    pub fn reset(&mut self) {
        self.spotter.reset(&self.stream);
        self.samples_since_reset = 0;
        self.quiet_samples = 0;
        self.quiet_tail.clear();
    }

    /// Feeds 16 kHz mono f32 audio into the streaming keyword spotter.
    /// Returns `Some(keyword)` when a configured wake phrase is spotted.
    pub fn process_samples(&mut self, samples_16k: &[f32]) -> Option<String> {
        let mut hit = None;
        for frame in samples_16k.chunks(160) {
            hit = hit.or(self.process_frame(frame));
        }
        hit
    }

    fn process_frame(&mut self, samples_16k: &[f32]) -> Option<String> {
        // Sherpa resets after 1.5 s of decoder blanks. With encoder lookahead
        // that can discard the first syllable of speech already in flight.
        // Start fresh on a rise after quiet, replaying the soft onset. Always
        // decode quiet audio too: this level is not a microphone gate.
        let energy: f32 = samples_16k.iter().map(|x| x * x).sum();
        if energy < samples_16k.len() as f32 * 0.003_f32.powi(2) {
            self.quiet_samples = self.quiet_samples.saturating_add(samples_16k.len());
            let excess = (self.quiet_tail.len() + samples_16k.len()).saturating_sub(Self::PRE_ROLL);
            self.quiet_tail.drain(..excess);
            self.quiet_tail.extend(samples_16k);
        } else {
            if self.quiet_samples >= Self::QUIET_PAUSE {
                self.stream = self.spotter.create_stream();
                self.stream
                    .accept_waveform(16_000, self.quiet_tail.make_contiguous());
                self.samples_since_reset = 0;
            }
            self.quiet_samples = 0;
            self.quiet_tail.clear();
        }
        self.samples_since_reset = self.samples_since_reset.saturating_add(samples_16k.len());

        // Suppress duplicate hits, not microphone input. A quick retry still
        // needs the beginning of the word in the streaming decoder.
        self.cooldown_samples = self.cooldown_samples.saturating_sub(samples_16k.len());
        self.stream.accept_waveform(16_000, samples_16k);
        while self.spotter.is_ready(&self.stream) {
            self.spotter.decode(&self.stream);
            if let Some(res) = self.spotter.get_result(&self.stream) {
                let kw = res.keyword.trim();
                if !kw.is_empty() {
                    let hit = kw.replace('_', " ");
                    self.reset();
                    if self.cooldown_samples > 0 {
                        continue;
                    }
                    self.cooldown_samples = Self::COOLDOWN_SAMPLES;
                    return Some(hit);
                }
            }
        }
        None
    }
}

/// Optional CPU speaker embedding extractor via `sherpa-onnx` (WeSpeaker / 3D-Speaker).
/// Used in Ambient Mode to verify that speech came from the enrolled user rather than
/// another person in the room or uncancelled desktop speakers.
pub struct SpeakerVerifier {
    extractor: sherpa_onnx::SpeakerEmbeddingExtractor,
}

impl SpeakerVerifier {
    pub fn load(model_path: &Path) -> Result<Self, VoiceError> {
        if !model_path.is_file() {
            return Err(VoiceError::MissingModel(model_path.display().to_string()));
        }
        let mut cfg = sherpa_onnx::SpeakerEmbeddingExtractorConfig::default();
        cfg.model = Some(model_path.to_string_lossy().into_owned());
        cfg.num_threads = 2;
        cfg.provider = Some("cpu".to_string());
        let extractor = sherpa_onnx::SpeakerEmbeddingExtractor::create(&cfg).ok_or_else(|| {
            VoiceError::Onnx("failed to initialize sherpa-onnx SpeakerEmbeddingExtractor".into())
        })?;
        Ok(Self { extractor })
    }

    pub fn extract(&self, samples_16k: &[f32]) -> Result<Vec<f32>, VoiceError> {
        // Require at least 0.4 s of speech so embeddings are stable.
        if samples_16k.len() < 6_400 {
            return Err(VoiceError::Onnx("audio too short for speaker embedding".into()));
        }
        let stream = self
            .extractor
            .create_stream()
            .ok_or_else(|| VoiceError::Onnx("failed to create speaker stream".into()))?;
        stream.accept_waveform(16_000, samples_16k);
        stream.input_finished();
        if !self.extractor.is_ready(&stream) {
            return Err(VoiceError::Onnx("speaker stream not ready".into()));
        }
        self.extractor
            .compute(&stream)
            .ok_or_else(|| VoiceError::Onnx("failed to compute speaker embedding".into()))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VoiceprintProfile {
    pub samples: Vec<Vec<f32>>,
}

impl VoiceprintProfile {
    pub(crate) fn matches_wake(&self, threshold: f32, extract: impl FnOnce() -> Option<Vec<f32>>) -> bool {
        !self.samples.is_empty() && extract().is_some_and(|embedding| self.score(&embedding) >= threshold)
    }

    pub fn load(path: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(path).ok()?;
        let parsed: Self = serde_json::from_str(&raw).ok()?;
        if parsed.samples.is_empty() {
            None
        } else {
            Some(parsed)
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), VoiceError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| VoiceError::Onnx(format!("voiceprint dir error: {e}")))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| VoiceError::Onnx(format!("voiceprint serialize error: {e}")))?;
        std::fs::write(path, body)
            .map_err(|e| VoiceError::Onnx(format!("voiceprint write error: {e}")))?;
        Ok(())
    }

    pub fn add_sample(&mut self, emb: Vec<f32>) {
        // Keep up to 5 recent enrollment samples so voiceprint stays crisp.
        if self.samples.len() >= 5 {
            self.samples.remove(0);
        }
        self.samples.push(emb);
    }

    pub fn score(&self, candidate: &[f32]) -> f32 {
        self.samples
            .iter()
            .map(|s| cosine_similarity(s, candidate))
            .fold(0.0f32, f32::max)
    }
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = x as f64;
        let yf = y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    if na <= 1e-12 || nb <= 1e-12 {
        return 0.0;
    }
    (dot / (na.sqrt() * nb.sqrt())) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(unix, feature = "pipewire"))]
    #[test]
    fn wake_gain_limits_boost_and_recovers_after_loud_speech() {
        let mut gain = WakeGain::default();
        let mut quiet = [0.01, -0.005];
        gain.apply(&mut quiet);
        assert_eq!(quiet, [0.12, -0.06]);
        let mut loud = [0.01, -0.95];
        gain.apply(&mut loud);
        assert_eq!(loud, [0.01, -0.95]);
        let mut tail = [0.02];
        gain.apply(&mut tail);
        assert_eq!(tail, [0.02]);
        for _ in 0..40 {
            gain.apply(&mut [0.0]);
        }
        gain.apply(&mut tail);
        assert!((tail[0] - 0.18).abs() < 1e-6);
    }

    #[cfg(all(unix, feature = "pipewire"))]
    #[test]
    #[ignore = "requires KOVA_TEST_KWS_DIR, KOVA_TEST_WAKE_WAV and KOVA_TEST_NEGATIVE_WAV"]
    fn echo_cancelled_wake_from_quiet_wav() {
        let dir = std::env::var_os("KOVA_TEST_KWS_DIR").unwrap();
        for (key, expected) in [("KOVA_TEST_WAKE_WAV", true), ("KOVA_TEST_NEGATIVE_WAV", false)] {
            let path = std::env::var_os(key).unwrap();
            let (rate, samples) = crate::read_wav_mono_f32(Path::new(&path)).unwrap();
            let samples = crate::resample_linear(&samples, rate, 16_000);
            let peak = samples.iter().map(|s| s.abs()).fold(0.0, f32::max);
            assert!(peak > 0.0);
            let mut audio = vec![0.0; 16_000];
            // Approximate the -37 dBFS peak measured on an echo-cancelled mic.
            audio.extend(samples.iter().map(|s| s / peak * 10f32.powf(-37.0 / 20.0)));
            audio.extend([0.0; 16_000]);
            let mut detector = SherpaKwsDetector::load(
                Path::new(&dir),
                "Hey Kova, Hey Cova, start dictation, start typing, take a note, begin dictation",
                1.5,
                0.25,
            ).unwrap();
            let mut gain = WakeGain::default();
            let hit = audio.chunks_mut(WakeWordDetector::CHUNK_SAMPLES).find_map(|chunk| {
                gain.apply(chunk);
                detector.process_samples(chunk)
            });
            if expected {
                assert!(matches!(hit.as_deref(), Some("Hey Kova" | "Hey Cova")), "{hit:?}");
            } else {
                assert!(hit.is_none(), "{hit:?}");
            }
        }
    }

    fn probe_wav(wav: &Path, lead: usize, chunk: usize) -> Result<Vec<String>, String> {
        let dir = std::env::var_os("KOVA_TEST_KWS_DIR").ok_or("Missing KWS directory")?;
        let (rate, samples) = crate::read_wav_mono_f32(wav)?;
        let phrases = crate::ending::wake_keywords("Hey Kova, Hey Cova");
        let mut detector = SherpaKwsDetector::load(Path::new(&dir), &phrases, 1.5, 0.25)
            .map_err(|e| e.to_string())?;
        let mut stream = vec![0.0; lead];
        stream.extend(crate::resample_linear(&samples, rate, 16000));
        stream.extend([0.0; 32000]);
        Ok(stream
            .chunks(chunk)
            .filter_map(|frame| detector.process_samples(frame))
            .collect())
    }

    #[test]
    #[ignore = "requires KOVA_TEST_KWS_DIR, KOVA_TEST_STOP_WAV and KOVA_TEST_NEGATIVE_WAV"]
    fn spoken_stop_from_wav() -> Result<(), String> {
        let dir = std::env::var_os("KOVA_TEST_KWS_DIR").ok_or("Missing KWS directory")?;
        let cfg = kova_core::config::VoiceConfig::default();
        let mut detector = SherpaKwsDetector::load(
            Path::new(&dir),
            &cfg.stop_phrases,
            (cfg.kws_score * 0.95).clamp(0.5, 4.0),
            cfg.kws_threshold.max(0.28),
        )
        .map_err(|e| e.to_string())?;
        for (key, expected) in [
            ("KOVA_TEST_STOP_WAV", true),
            ("KOVA_TEST_NEGATIVE_WAV", false),
        ] {
            let wav = std::env::var_os(key).ok_or(key)?;
            let (rate, samples) = crate::read_wav_mono_f32(Path::new(&wav))?;
            for lead in [0, 16_000, 41_600] {
                detector.reset();
                let mut stream = vec![0.0; lead];
                stream.extend(crate::resample_linear(&samples, rate, 16000));
                stream.extend([0.0; 16000]);
                let hit = stream
                    .chunks_exact(WakeWordDetector::CHUNK_SAMPLES)
                    .find_map(|chunk| detector.process_samples(chunk));
                assert_eq!(hit.is_some(), expected, "{key}, lead={lead}, hit={hit:?}");
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires KOVA_TEST_KWS_DIR and KOVA_TEST_WAKE_WAV with a single Hey Kova"]
    fn wake_phrase_from_wav() -> Result<(), String> {
        let wav = std::env::var_os("KOVA_TEST_WAKE_WAV").ok_or("Missing wake clip")?;
        // Include two consecutive Sherpa silence reset boundaries and live chunk sizes.
        for (lead, chunk) in [(0, 160), (16_000, 160), (41_600, WakeWordDetector::CHUNK_SAMPLES)] {
            let hits = probe_wav(Path::new(&wav), lead, chunk)?;
            assert_eq!(hits.len(), 1, "lead={lead}, hits={hits:?}");
            assert!(matches!(hits[0].as_str(), "Hey Kova" | "Hey Cova"));
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires KOVA_TEST_KWS_DIR and KOVA_TEST_NEGATIVE_WAV without the wake phrase"]
    fn reject_unrelated_speech_from_wav() -> Result<(), String> {
        let wav = std::env::var_os("KOVA_TEST_NEGATIVE_WAV").ok_or("Missing negative clip")?;
        let hits = probe_wav(Path::new(&wav), 16_000, WakeWordDetector::CHUNK_SAMPLES)?;
        assert!(hits.is_empty(), "unexpected wake hits: {hits:?}");
        Ok(())
    }

    #[test]
    fn start_dictation_matches_sherpa_bpe() {
        let tokens = ["▁START", "▁DI", "C", "T", "ATION", "TA", "TION"]
            .into_iter().map(String::from).collect();
        assert_eq!(tokenize_kws_phrases_from_tokens("start dictation", &tokens).unwrap(),
            "▁START ▁DI C T ATION @start_dictation");
    }

    #[test]
    fn tokenize_hey_kova_and_cova() {
        let tokens: HashSet<String> = [
            "\u{2581}", "\u{2581}HE", "\u{2581}K", "\u{2581}CO", "Y", "O", "V", "A", "K", "C",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let out = tokenize_kws_phrases_from_tokens("Hey Kova, Hey Cova", &tokens).unwrap();
        assert_eq!(
            out,
            "\u{2581}HE Y \u{2581}K O V A @Hey_Kova\n\u{2581}HE Y \u{2581}CO V A @Hey_Cova"
        );
    }

    #[test]
    fn tokenize_single_word_kova_with_punctuation() {
        let tokens: HashSet<String> = ["\u{2581}", "\u{2581}K", "O", "V", "A"]
            .into_iter()
            .map(String::from)
            .collect();

        let out = tokenize_kws_phrases_from_tokens("Kova!", &tokens).unwrap();
        assert_eq!(out, "\u{2581}K O V A @Kova!");
    }

    #[test]
    fn voiceprint_cosine_similarity_works() {
        let a = vec![1.0, 0.0, 0.0];
        let b = vec![1.0, 0.0, 0.0];
        let c = vec![0.0, 1.0, 0.0];
        assert!((cosine_similarity(&a, &b) - 1.0).abs() < 1e-5);
        assert!(cosine_similarity(&a, &c).abs() < 1e-5);
        let mut vp = VoiceprintProfile::default();
        vp.add_sample(a);
        assert!((vp.score(&b) - 1.0).abs() < 1e-5);
        assert!(vp.matches_wake(0.25, || Some(b.clone())));
        assert!(!vp.matches_wake(0.25, || Some(b.iter().map(|x| -x).collect())));
        assert!(!vp.matches_wake(0.25, || None));
        assert!(!VoiceprintProfile::default().matches_wake(0.25, || panic!("no samples")));
    }
}
