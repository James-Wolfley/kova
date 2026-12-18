use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::token::LlamaToken;
use llama_cpp_2::token::{data::LlamaTokenData, data_array::LlamaTokenDataArray};
use ort::session::Session;
use ort::value::{DynValue, TensorRef};
use tracing::info;

use crate::error::VoiceError;
use crate::playback::AudioSink;
use crate::preprocess::{prepare_for_maya1, prepare_for_speech};
use crate::tts::{SpeakRequest, TtsEngine};
use crate::wake_vad_stt::build_cpu_session;

mod sampler;
use sampler::SnacSampler;

// Orpheus 3B special token IDs (Llama-3 extended vocabulary).
const TOKEN_BOS: i32 = 128_000;
const TOKEN_EOT: i32 = 128_009;
const TOKEN_START_OF_SPEECH: i32 = 128_257;
const TOKEN_END_OF_SPEECH: i32 = 128_258;
const TOKEN_START_OF_HUMAN: i32 = 128_259;
const TOKEN_END_OF_HUMAN: i32 = 128_260;
const TOKEN_START_OF_AI: i32 = 128_261;
const TOKEN_AUDIO_BASE: i32 = 128_266;
const CODEBOOK_SIZE: i32 = 4096;
const TOKENS_PER_FRAME: usize = 7;
const SAMPLES_PER_FRAME: usize = 2048;

/// Sliding-window SNAC overlap parameters for seamless, click-free streaming:
/// Decode `HOP_FRAMES` new frames at a time with `LEFT_CTX` frames before and
/// `RIGHT_CTX` frames after, then slice only the clean interior PCM samples.
const LEFT_CTX: usize = 2;
const HOP_FRAMES: usize = 4;
const RIGHT_CTX: usize = 1;
const WINDOW_FRAMES: usize = LEFT_CTX + HOP_FRAMES + RIGHT_CTX;

// Each SNAC position has a disjoint vocabulary. Sampling the entire text
// vocabulary here also lets an invalid code discard a whole frame of speech.
fn fill_candidates(
    candidates: &mut LlamaTokenDataArray,
    logits: &[f32],
    slot: usize,
    stops: &[i32],
) -> Result<(), VoiceError> {
    let start = TOKEN_AUDIO_BASE as usize + slot * CODEBOOK_SIZE as usize;
    let codes = logits
        .get(start..start + CODEBOOK_SIZE as usize)
        .ok_or_else(|| VoiceError::Tts("model lacks the required SNAC codebook".into()))?;
    candidates.selected = None;
    candidates.sorted = false;
    candidates.data.clear();
    for &id in stops {
        if let Some(&score) = logits.get(id as usize) {
            candidates
                .data
                .push(LlamaTokenData::new(LlamaToken(id), score, 0.0));
        }
    }
    candidates.data.extend(
        codes
            .iter()
            .enumerate()
            .map(|(i, &score)| LlamaTokenData::new(LlamaToken((start + i) as i32), score, 0.0)),
    );
    Ok(())
}

static LLAMA_BACKEND: OnceLock<Result<LlamaBackend, String>> = OnceLock::new();

fn llama_backend() -> Result<&'static LlamaBackend, VoiceError> {
    let res = LLAMA_BACKEND.get_or_init(|| {
        let mut backend = LlamaBackend::init().map_err(|e| e.to_string())?;
        backend.void_logs();
        log_inference_devices();
        Ok(backend)
    });
    res.as_ref().map_err(|e| VoiceError::Tts(e.clone()))
}

#[derive(Debug, Clone, Copy, Default)]
struct SnacFrame {
    c0: i64,
    c1: [i64; 2],
    c2: [i64; 4],
}

impl SnacFrame {
    fn from_tokens(raw: &[i32; TOKENS_PER_FRAME]) -> Option<Self> {
        let mut codes = [0i64; TOKENS_PER_FRAME];
        for (slot, (&tok, dst)) in raw.iter().zip(codes.iter_mut()).enumerate() {
            let offset = tok - TOKEN_AUDIO_BASE - (slot as i32) * CODEBOOK_SIZE;
            if !(0..CODEBOOK_SIZE).contains(&offset) {
                return None;
            }
            *dst = offset as i64;
        }
        Some(Self {
            c0: codes[0],
            c1: [codes[1], codes[4]],
            c2: [codes[2], codes[3], codes[5], codes[6]],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnacFlavor {
    Orpheus,
    Maya1,
}

#[test]
fn sampler_limits_each_position_to_its_codebook_and_stops() {
    let logits = vec![1.0; TOKEN_AUDIO_BASE as usize + TOKENS_PER_FRAME * CODEBOOK_SIZE as usize];
    let mut candidates = LlamaTokenDataArray::new(Vec::new(), true);
    for slot in 0..TOKENS_PER_FRAME {
        candidates.selected = Some(1);
        fill_candidates(&mut candidates, &logits, slot, &[TOKEN_END_OF_SPEECH]).unwrap();
        assert_eq!(candidates.selected, None);
        assert!(!candidates.sorted);
        assert_eq!(candidates.data.len(), CODEBOOK_SIZE as usize + 1);
        assert_eq!(candidates.data[0].id().0, TOKEN_END_OF_SPEECH);
        for (i, token) in candidates.data[1..].iter().enumerate() {
            assert_eq!(
                token.id().0,
                TOKEN_AUDIO_BASE + slot as i32 * CODEBOOK_SIZE + i as i32
            );
        }
    }
    assert!(fill_candidates(&mut candidates, &[], 0, &[]).is_err());
}

#[test]
#[ignore = "CPU context benchmark, requires KOVA_SNAC_GGUF"]
fn benchmark_snac_context_reset() {
    use std::time::{Duration, Instant};

    let backend = llama_backend().unwrap();
    let path = std::env::var_os("KOVA_SNAC_GGUF").unwrap();
    let params = LlamaModelParams::default().with_n_gpu_layers(0);
    let model = LlamaModel::load_from_file(backend, Path::new(&path), &params).unwrap();
    let create = || {
        model
            .new_context(
                backend,
                LlamaContextParams::default()
                    .with_n_ctx(NonZeroU32::new(2048))
                    .with_n_batch(512)
                    .with_n_threads(2)
                    .with_n_threads_batch(2)
                    .with_offload_kqv(false)
                    .with_op_offload(false),
            )
            .unwrap()
    };
    let mut batch = LlamaBatch::new(512, 1);
    let mut ctx = create();
    let mut fresh = Duration::ZERO;
    let mut reset = Duration::ZERO;
    for text in [42, 81, 42] {
        batch.clear();
        for id in [
            TOKEN_START_OF_HUMAN,
            TOKEN_BOS,
            text,
            TOKEN_EOT,
            TOKEN_END_OF_HUMAN,
            TOKEN_START_OF_AI,
            TOKEN_START_OF_SPEECH,
        ] {
            batch
                .add(
                    LlamaToken(id),
                    batch.n_tokens(),
                    &[0],
                    id == TOKEN_START_OF_SPEECH,
                )
                .unwrap();
        }
        let start = Instant::now();
        let mut reference = create();
        fresh += start.elapsed();
        let start = Instant::now();
        ctx.synchronize();
        ctx.clear_kv_cache();
        reset += start.elapsed();
        let mut expected = SnacSampler::new(&[TOKEN_EOT, TOKEN_END_OF_SPEECH]);
        let mut actual = SnacSampler::new(&[TOKEN_EOT, TOKEN_END_OF_SPEECH]);
        for slot in 0..TOKENS_PER_FRAME {
            reference.decode(&mut batch).unwrap();
            ctx.decode(&mut batch).unwrap();
            assert!(
                reference
                    .get_logits()
                    .iter()
                    .zip(ctx.get_logits())
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
            let token = expected.next(reference.get_logits(), slot).unwrap();
            assert_eq!(actual.next(ctx.get_logits(), slot).unwrap(), token);
            let Some(token) = token else { break };
            batch.clear();
            batch.add(token, 7 + slot as i32, &[0], true).unwrap();
        }
    }
    eprintln!("3 contexts: fresh={fresh:?} reset={reset:?}");
}

// Separate processes let llama.cpp initialize each graph from scratch.
#[test]
#[ignore = "requires KOVA_SNAC_GGUF and an idle supported GPU"]
fn compare_snac_projection() {
    let mut reference = None;
    for full in [true, false, false, true] {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["benchmark_snac_projection", "--ignored", "--nocapture"]);
        if full {
            cmd.env("KOVA_SNAC_FULL_LOGITS", "1");
        } else {
            cmd.env_remove("KOVA_SNAC_FULL_LOGITS");
        }
        let result = cmd.output().unwrap();
        let log = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "{log}");
        let (timing, digest) = log
            .lines()
            .find_map(|line| line.split_once(" logits="))
            .expect("missing SNAC benchmark result");
        eprintln!("{timing}");
        assert_eq!(reference.get_or_insert_with(|| digest.to_owned()), digest);
    }
}

// Identical input IDs isolate projection parity from sampling.
#[test]
#[ignore = "requires a SNAC GGUF and a build with native/snac.cmake"]
fn benchmark_snac_projection() {
    use sha2::{Digest, Sha256};
    let backend = llama_backend().unwrap();
    let path = std::env::var_os("KOVA_SNAC_GGUF").unwrap();
    let params = LlamaModelParams::default().with_n_gpu_layers(999);
    let model = LlamaModel::load_from_file(backend, Path::new(&path), &params).unwrap();
    let mut ctx = model
        .new_context(
            backend,
            LlamaContextParams::default()
                .with_n_ctx(NonZeroU32::new(2048))
                .with_n_batch(512),
        )
        .unwrap();
    let mut batch = LlamaBatch::new(512, 1);
    let mut pos = 0;
    for id in [
        TOKEN_START_OF_HUMAN,
        TOKEN_BOS,
        42,
        TOKEN_EOT,
        TOKEN_END_OF_HUMAN,
        TOKEN_START_OF_AI,
        TOKEN_START_OF_SPEECH,
    ] {
        batch
            .add(LlamaToken(id), pos, &[0], id == TOKEN_START_OF_SPEECH)
            .unwrap();
        pos += 1;
    }
    ctx.decode(&mut batch).unwrap();
    let full = std::env::var_os("KOVA_SNAC_FULL_LOGITS").is_some();
    assert_eq!(
        ctx.get_logits()[..TOKEN_BOS as usize]
            .iter()
            .any(|&v| v != 0.0),
        full
    );
    let mut elapsed = std::time::Duration::ZERO;
    // Cross several KV padding boundaries, including the one at token 256.
    let steps = 1536;
    let mut hash = Sha256::new();
    let mut bytes = Vec::new();
    let mut intervals = Vec::new();
    let mut interval = std::time::Duration::ZERO;
    for step in 0..=steps {
        // Compare every retained logit, including inactive slots and EOGs.
        let retained = &ctx.get_logits()[TOKEN_BOS as usize..];
        assert!(retained.iter().all(|v| v.is_finite()));
        bytes.clear();
        bytes.extend(retained.iter().flat_map(|v| v.to_le_bytes()));
        hash.update(&bytes);
        if step == steps {
            break;
        }
        let id = TOKEN_AUDIO_BASE + (step % TOKENS_PER_FRAME) as i32 * CODEBOOK_SIZE + step as i32;
        batch.clear();
        batch.add(LlamaToken(id), pos, &[0], true).unwrap();
        pos += 1;
        let start = std::time::Instant::now();
        ctx.decode(&mut batch).unwrap();
        let _ = ctx.get_logits();
        let time = start.elapsed();
        elapsed += time;
        interval += time;
        if (step + 1) % 256 == 0 {
            intervals.push((256.0 / interval.as_secs_f64()).round() as u32);
            interval = std::time::Duration::ZERO;
        }
    }
    eprintln!(
        "per_256={intervals:?} full={full} tok/s={:.2} logits={:02x?}",
        steps as f64 / elapsed.as_secs_f64(),
        &hash.finalize()[..]
    );
}

/// Orpheus 3B / Maya1 3B (`llama-cpp-2`) + SNAC ONNX streaming TTS engine.
///
/// Architecture:
/// 1. GPU thread generates audio tokens (7 tokens = 1 SNAC frame = 85.3 ms @ 24 kHz).
/// 2. Dedicated SNAC CPU thread decodes frames in overlapping sliding windows so chunk boundaries
///    are mathematically seamless (zero clicks or stutter) while GPU generation runs in parallel.
/// 3. Decoded PCM pushes into the prebuffered PipeWire playback ring with backpressure.
pub struct OrpheusTts {
    model: Arc<LlamaModel>,
    context_init: Mutex<()>,
    stops: Vec<i32>,
    snac: Arc<Mutex<Session>>,
    model_path: PathBuf,
    flavor: SnacFlavor,
}

// llama.cpp returns a generic null result for allocation failures. Keep the
// same GGUF and try roughly half of the 28 transformer layers, then CPU.
fn load_with_fallback<T>(
    mut load: impl FnMut(u32) -> Result<T, llama_cpp_2::LlamaModelLoadError>,
) -> Result<T, llama_cpp_2::LlamaModelLoadError> {
    let mut result = load(999);
    for layers in [14, 0] {
        if !matches!(result, Err(llama_cpp_2::LlamaModelLoadError::NullResult)) {
            break;
        }
        tracing::warn!(
            layers,
            "Speech model load failed, retrying with fewer GPU layers"
        );
        result = load(layers);
    }
    result
}

#[test]
fn retry_only_native_load_failures() {
    use llama_cpp_2::LlamaModelLoadError::{NullResult, PathToStrError};
    for (index, target) in [999, 14, 0].into_iter().enumerate() {
        let mut attempts = vec![];
        let result = load_with_fallback(|layers| {
            attempts.push(layers);
            (layers == target).then_some(layers).ok_or(NullResult)
        });
        assert_eq!(result, Ok(target));
        assert_eq!(attempts, [999, 14, 0][..=index]);
    }
    let mut count = 0;
    let _: Result<(), _> = load_with_fallback(|_| {
        count += 1;
        Err(PathToStrError(PathBuf::new()))
    });
    assert_eq!(count, 1);
}

impl OrpheusTts {
    pub fn load(gguf_path: &Path, snac_path: &Path) -> Result<Self, VoiceError> {
        Self::load_with_flavor(gguf_path, snac_path, SnacFlavor::Orpheus)
    }

    pub fn load_maya1(gguf_path: &Path, snac_path: &Path) -> Result<Self, VoiceError> {
        Self::load_with_flavor(gguf_path, snac_path, SnacFlavor::Maya1)
    }

    pub fn load_with_flavor(
        gguf_path: &Path,
        snac_path: &Path,
        flavor: SnacFlavor,
    ) -> Result<Self, VoiceError> {
        if !gguf_path.is_file() {
            return Err(VoiceError::MissingModel(gguf_path.display().to_string()));
        }
        if !snac_path.is_file() {
            return Err(VoiceError::MissingModel(snac_path.display().to_string()));
        }
        let backend = llama_backend()?;
        let label = match flavor {
            SnacFlavor::Orpheus => "Orpheus 3B",
            SnacFlavor::Maya1 => "Maya1 3B",
        };
        let model = load_with_fallback(|layers| {
            let params = LlamaModelParams::default().with_n_gpu_layers(layers);
            LlamaModel::load_from_file(backend, gguf_path, &params)
        })
        .map_err(|e| VoiceError::Tts(format!("failed to load {label} GGUF: {e}")))?;
        let vocab = model.vocab();
        let mut stops = vec![TOKEN_END_OF_SPEECH, TOKEN_EOT];
        stops.extend((0..vocab.n_tokens()).filter(|&id| vocab.is_eog(LlamaToken(id))));
        stops.sort_unstable();
        stops.dedup();
        let snac = build_cpu_session(snac_path, 4)?;
        info!(path = %gguf_path.display(), flavor = ?flavor, "{label} + SNAC loaded");
        Ok(Self {
            model: Arc::new(model),
            context_init: Mutex::new(()),
            stops,
            snac: Arc::new(Mutex::new(snac)),
            model_path: gguf_path.to_path_buf(),
            flavor,
        })
    }

    pub fn model_path(&self) -> &Path {
        &self.model_path
    }
}

// Available devices can include two APIs for one GPU. Report the inventory
// without claiming that a compiled backend actually received every layer.
fn log_inference_devices() {
    for device in llama_cpp_2::list_llama_ggml_backend_devices() {
        info!(
            backend = %device.backend,
            device = %device.description,
            free_mib = device.memory_free >> 20,
            total_mib = device.memory_total >> 20,
            "Available speech inference device"
        );
    }
}

impl TtsEngine for OrpheusTts {
    fn name(&self) -> &'static str {
        match self.flavor {
            SnacFlavor::Orpheus => "orpheus-3b-snac",
            SnacFlavor::Maya1 => "maya1-3b-snac",
        }
    }

    fn synthesize_stream(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError> {
        let cleaned = match self.flavor {
            SnacFlavor::Orpheus => prepare_for_speech(&req.text, req.expressive),
            SnacFlavor::Maya1 => prepare_for_maya1(&req.text, req.expressive),
        };
        if cleaned.is_empty() {
            return Ok(());
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(VoiceError::Cancelled);
        }

        let started = std::time::Instant::now();
        let backend = llama_backend()?;

        // Build prompt token sequence:
        // [START_OF_HUMAN, BOS, <text tokens>, EOT, END_OF_HUMAN, START_OF_AI, START_OF_SPEECH]
        let vocab = self.model.vocab();
        let prompt_str = match self.flavor {
            SnacFlavor::Orpheus => {
                let voice = if req.voice.trim().is_empty() {
                    "tara"
                } else {
                    req.voice.trim()
                };
                format!("{voice}: {cleaned}")
            }
            SnacFlavor::Maya1 => {
                let desc = req
                    .voice_description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Warm, natural, clear American female voice in her late 20s with relaxed conversational pacing");
                format!("<description=\"{desc}\"> {cleaned}")
            }
        };
        let mut text_tokens = Vec::new();
        vocab.tokenize_into(prompt_str.as_bytes(), &mut text_tokens, false, false);

        let mut prompt_tokens = Vec::with_capacity(text_tokens.len() + 6);
        prompt_tokens.push(LlamaToken(TOKEN_START_OF_HUMAN));
        prompt_tokens.push(LlamaToken(TOKEN_BOS));
        prompt_tokens.extend(text_tokens);
        prompt_tokens.push(LlamaToken(TOKEN_EOT));
        prompt_tokens.push(LlamaToken(TOKEN_END_OF_HUMAN));
        prompt_tokens.push(LlamaToken(TOKEN_START_OF_AI));
        prompt_tokens.push(LlamaToken(TOKEN_START_OF_SPEECH));

        // Generous max frames (~2.5s + 0.12s/char, clamped to [40, 1200] frames) to stop runaway loops.
        let est_secs = 2.5 + 0.12 * (cleaned.chars().count() as f32);
        let max_frames =
            ((est_secs * 24_000.0 / SAMPLES_PER_FRAME as f32) as usize).clamp(40, 1200);
        let max_gen_tokens = max_frames * TOKENS_PER_FRAME;
        let n_ctx = ((prompt_tokens.len() + max_gen_tokens + 64) as u32).clamp(2048, 8192);

        let ctx_params = || {
            LlamaContextParams::default()
                .with_n_ctx(NonZeroU32::new(n_ctx))
                .with_n_batch(512)
        };
        // llama-cpp-2 warns that concurrent context constructors can mutate
        // model metadata. Serialize both attempts, never playback or decoding.
        let init = self.context_init.lock().unwrap_or_else(|e| e.into_inner());
        let mut ctx = self
            .model
            .new_context(backend, ctx_params())
            .or_else(|_| {
                tracing::warn!(
                    "Speech context allocation failed, retrying with CPU attention cache"
                );
                self.model.new_context(
                    backend,
                    ctx_params().with_offload_kqv(false).with_op_offload(false),
                )
            })
            .map_err(|e| VoiceError::Tts(format!("failed to create llama context: {e}")))?;
        drop(init);

        // Prefill prompt.
        let mut batch = LlamaBatch::new(512, 1);
        for (idx, &tok) in prompt_tokens.iter().enumerate() {
            let is_last = idx + 1 == prompt_tokens.len();
            batch
                .add(tok, idx as i32, &[0], is_last)
                .map_err(|e| VoiceError::Tts(e.to_string()))?;
            if batch.n_tokens() == 512 || is_last {
                if cancel.load(Ordering::Relaxed) {
                    return Err(VoiceError::Cancelled);
                }
                ctx.decode(&mut batch)
                    .map_err(|e| VoiceError::Tts(format!("prefill decode failed: {e}")))?;
                batch.clear();
            }
        }

        let mut sampler = SnacSampler::new(&self.stops);

        // Run SNAC decoding concurrently on a dedicated thread so the GPU never waits on CPU ONNX.
        sink.measure_cadence(max_frames * SAMPLES_PER_FRAME);
        let (frame_tx, frame_rx) = std::sync::mpsc::sync_channel::<SnacFrame>(64);
        let snac_handle = self.snac.clone();
        let cancel_snac = cancel.clone();

        let result: Result<(), VoiceError> = std::thread::scope(|scope| {
            let decode_thread = scope.spawn(move || -> Result<usize, VoiceError> {
                run_snac_worker(snac_handle, frame_rx, sink, &cancel_snac)
            });

            let mut n_cur = prompt_tokens.len() as i32;
            let mut slot_buf = [0i32; TOKENS_PER_FRAME];
            let mut slot_idx = 0usize;
            let mut generated_frames = 0usize;

            for step in 0..max_gen_tokens {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let Some(next_tok) = sampler.next(ctx.get_logits(), slot_idx)? else {
                    break;
                };

                let raw = next_tok.0;
                if raw >= TOKEN_AUDIO_BASE {
                    slot_buf[slot_idx] = raw;
                    slot_idx += 1;
                    if slot_idx == TOKENS_PER_FRAME {
                        slot_idx = 0;
                        if let Some(frame) = SnacFrame::from_tokens(&slot_buf) {
                            generated_frames += 1;
                            if frame_tx.send(frame).is_err() {
                                break;
                            }
                        }
                    }
                }

                // No subsequent sample consumes logits from the final token.
                if step + 1 == max_gen_tokens || cancel.load(Ordering::Relaxed) {
                    break;
                }
                batch.clear();
                batch
                    .add(next_tok, n_cur, &[0], true)
                    .map_err(|e| VoiceError::Tts(e.to_string()))?;
                n_cur += 1;
                ctx.decode(&mut batch)
                    .map_err(|e| VoiceError::Tts(format!("decode step failed: {e}")))?;
            }

            // Close channel so SNAC worker flushes the remaining tail frames cleanly.
            drop(frame_tx);

            let total_samples = match decode_thread.join() {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err(VoiceError::Tts("SNAC decoder thread panicked".into())),
            };

            let elapsed = started.elapsed().as_secs_f32().max(0.001);
            let audio_secs = total_samples as f32 / 24_000.0;
            info!(
                model = ?self.flavor,
                tokens_per_second = (generated_frames * TOKENS_PER_FRAME) as f32 / elapsed,
                frames = generated_frames,
                audio_secs,
                elapsed_secs = elapsed,
                rtf = elapsed / audio_secs.max(0.01),
                "SNAC speech generated"
            );
            Ok(())
        });

        if cancel.load(Ordering::Relaxed) {
            return Err(VoiceError::Cancelled);
        }
        result
    }
}

/// Consumes SNAC frames and decodes them with overlap context (`LEFT_CTX` + `HOP_FRAMES` + `RIGHT_CTX`)
/// so every chunk boundary is seamless and glitch-free.
fn run_snac_worker(
    snac: Arc<Mutex<Session>>,
    rx: std::sync::mpsc::Receiver<SnacFrame>,
    sink: &dyn AudioSink,
    cancel: &Arc<AtomicBool>,
) -> Result<usize, VoiceError> {
    stream_windows(rx, cancel, |frames, skip, take| {
        push_snac_window(&snac, frames, skip, take, sink, cancel)
    })
}

fn stream_windows(
    input: impl IntoIterator<Item = SnacFrame>,
    cancel: &AtomicBool,
    mut emit: impl FnMut(&[SnacFrame], usize, Option<usize>) -> Result<usize, VoiceError>,
) -> Result<usize, VoiceError> {
    let mut frames = [SnacFrame::default(); WINDOW_FRAMES];
    let mut len = 0;
    let mut emitted_frames = 0usize;
    let mut total_samples = 0usize;

    for frame in input {
        if cancel.load(Ordering::Relaxed) {
            return Err(VoiceError::Cancelled);
        }
        frames[len] = frame;
        len += 1;

        // Once we have enough new frames + right lookahead, decode a seamless interior slice.
        if len == emitted_frames + HOP_FRAMES + RIGHT_CTX {
            total_samples += emit(&frames[..len], emitted_frames, Some(HOP_FRAMES))?;
            let emitted = emitted_frames + HOP_FRAMES;
            emitted_frames = emitted.min(LEFT_CTX);
            frames.copy_within(emitted - emitted_frames..len, 0);
            len = emitted_frames + RIGHT_CTX;
        }
    }

    // Flush remaining tail frames (if not cancelled).
    if !cancel.load(Ordering::Relaxed) && emitted_frames < len {
        total_samples += emit(&frames[..len], emitted_frames, None)?;
    }

    Ok(total_samples)
}

#[test]
fn sliding_windows_keep_exact_context_and_flush_each_tail_once() {
    let cancel = AtomicBool::new(false);
    for n in 0..=128 {
        let frames = (0..n).map(|i| SnacFrame {
            c0: i as i64,
            ..Default::default()
        });
        let mut next = 0usize;
        let count = stream_windows(frames, &cancel, |window, skip, take| {
            let start = next.saturating_sub(LEFT_CTX);
            let end = n.min(next + HOP_FRAMES + RIGHT_CTX);
            assert!(window.iter().map(|f| f.c0 as usize).eq(start..end));
            assert_eq!(skip, next - start);
            let emitted = take.unwrap_or(window.len() - skip);
            assert_eq!(emitted, HOP_FRAMES.min(n - next));
            next += emitted;
            Ok(emitted * SAMPLES_PER_FRAME)
        })
        .unwrap();
        assert_eq!(count, n * SAMPLES_PER_FRAME);
    }
}

fn push_snac_window(
    snac: &Mutex<Session>,
    window: &[SnacFrame],
    skip: usize,
    take: Option<usize>,
    sink: &dyn AudioSink,
    cancel: &Arc<AtomicBool>,
) -> Result<usize, VoiceError> {
    // The output owns its storage. Release the session before sink backpressure.
    let output = decode_snac_window(snac, window)?;
    let (_, audio) = output
        .try_extract_tensor::<f32>()
        .map_err(|e| VoiceError::Onnx(e.to_string()))?;
    let start = skip * SAMPLES_PER_FRAME;
    let end = take.map_or(audio.len(), |n| start + n * SAMPLES_PER_FRAME);
    let Some(slice) = audio.get(start..end).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    sink.push_samples(slice, cancel)?;
    Ok(slice.len())
}

fn decode_snac_window(snac: &Mutex<Session>, window: &[SnacFrame]) -> Result<DynValue, VoiceError> {
    let n = window.len();
    let mut c0 = [0; WINDOW_FRAMES];
    let mut c1 = [[0; 2]; WINDOW_FRAMES];
    let mut c2 = [[0; 4]; WINDOW_FRAMES];
    for (i, f) in window.iter().enumerate() {
        c0[i] = f.c0;
        c1[i] = f.c1;
        c2[i] = f.c2;
    }

    let t0 = TensorRef::from_array_view(([1usize, n], &c0[..n]))
        .map_err(|e| VoiceError::Onnx(e.to_string()))?;
    let t1 = TensorRef::from_array_view(([1usize, n * 2], c1[..n].as_flattened()))
        .map_err(|e| VoiceError::Onnx(e.to_string()))?;
    let t2 = TensorRef::from_array_view(([1usize, n * 4], c2[..n].as_flattened()))
        .map_err(|e| VoiceError::Onnx(e.to_string()))?;

    let mut session = snac.lock().unwrap_or_else(|e| e.into_inner());
    let outputs = session
        .run(ort::inputs![t0, t1, t2])
        .map_err(|e| VoiceError::Onnx(format!("SNAC decode failed: {e}")))?;
    outputs
        .into_iter()
        .next()
        .map(|(_, value)| value)
        .ok_or_else(|| VoiceError::Onnx("SNAC decoder returned no audio".into()))
}

#[test]
#[ignore = "CPU streaming parity check, requires KOVA_SNAC_ONNX"]
fn snac_stream_matches_owned_tensors_and_full_history() {
    use ort::value::Tensor;
    struct Sink<'a> {
        session: &'a Mutex<Session>,
        chunks: Mutex<Vec<Vec<f32>>>,
    }
    impl AudioSink for Sink<'_> {
        fn push_samples(&self, samples: &[f32], _: &Arc<AtomicBool>) -> Result<(), VoiceError> {
            assert!(self.session.try_lock().is_ok());
            self.chunks.lock().unwrap().push(samples.to_vec());
            Ok(())
        }
        fn finish_utterance(&self) {}
    }
    let path = std::env::var_os("KOVA_SNAC_ONNX").unwrap();
    // SNAC has RandomNormalLike nodes. Run both paths in lockstep on fresh
    // sessions so they consume the same noise sequence for each window.
    let snac = Arc::new(Mutex::new(build_cpu_session(Path::new(&path), 2).unwrap()));
    let mut reference = build_cpu_session(Path::new(&path), 2).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    for n in [1, 4, 5, 10, 23] {
        let frames: Vec<_> = (0..n)
            .map(|i| {
                let base = i * 7;
                SnacFrame {
                    c0: base,
                    c1: [base + 1, base + 4],
                    c2: [base + 2, base + 3, base + 5, base + 6],
                }
            })
            .collect();
        let sink = Sink {
            session: &snac,
            chunks: Mutex::default(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        for &frame in &frames {
            tx.send(frame).unwrap();
        }
        drop(tx);
        let total = run_snac_worker(snac.clone(), rx, &sink, &cancel).unwrap();
        assert_eq!(total, frames.len() * SAMPLES_PER_FRAME);
        let chunks = sink.chunks.into_inner().unwrap();
        let mut expected = Vec::new();
        for i in (0..frames.len()).step_by(HOP_FRAMES) {
            let start = i.saturating_sub(LEFT_CTX);
            let end = frames.len().min(i + HOP_FRAMES + RIGHT_CTX);
            let window = &frames[start..end];
            let tensor = |data: Vec<i64>| Tensor::from_array(([1, data.len()], data)).unwrap();
            let outputs = reference
                .run(ort::inputs![
                    tensor(window.iter().map(|f| f.c0).collect()),
                    tensor(window.iter().flat_map(|f| f.c1).collect()),
                    tensor(window.iter().flat_map(|f| f.c2).collect()),
                ])
                .unwrap();
            let (_, audio) = outputs[0].try_extract_tensor::<f32>().unwrap();
            let left = (i - start) * SAMPLES_PER_FRAME;
            let take = HOP_FRAMES.min(frames.len() - i) * SAMPLES_PER_FRAME;
            expected.push(audio[left..left + take].to_vec());
        }
        assert_eq!(chunks.len(), expected.len());
        for (chunk, (a, b)) in chunks.iter().zip(expected).enumerate() {
            assert_eq!(a.len(), b.len());
            for (sample, (&v, w)) in a.iter().zip(b).enumerate() {
                assert_eq!(
                    v.to_bits(),
                    w.to_bits(),
                    "{n} frames, chunk {chunk}, sample {sample}: {v} vs {w}"
                );
            }
        }
    }
}
