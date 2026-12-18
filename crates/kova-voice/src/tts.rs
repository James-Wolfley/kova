use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

use kova_core::FishPlaybackMode;

use crate::cue::PLAYBACK_SAMPLE_RATE;
use crate::error::VoiceError;
use crate::playback::AudioSink;

#[derive(Debug, Clone)]
pub struct SpeakRequest {
    pub text: String,
    pub voice: String,
    pub expressive: bool,
    pub speed: f32,
    pub playback_mode: FishPlaybackMode,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub top_k: Option<u32>,
    pub voice_description: Option<String>,
    pub language: Option<String>,
    pub reference_wav: Option<PathBuf>,
    pub reference_text: Option<String>,
    pub reference_id: Option<String>,
}

impl SpeakRequest {
    pub fn simple(text: String, voice: String, expressive: bool) -> Self {
        Self {
            text,
            voice,
            expressive,
            speed: 1.0,
            playback_mode: FishPlaybackMode::FullUtterance,
            temperature: None,
            top_p: None,
            top_k: None,
            voice_description: None,
            language: None,
            reference_wav: None,
            reference_text: None,
            reference_id: None,
        }
    }
}

/// Pluggable TTS backend interface.
/// Supports Tier 1 CPU (Kokoro), Tier 2 Mid GPU (Orpheus 3B), Tier 3 High GPU
/// (Maya1 Q8, Qwen3-TTS Q8, Fish S2 Pro), and Remote OpenAI-Compatible TTS.
pub trait TtsEngine: Send + Sync {
    fn name(&self) -> &'static str;

    /// Synthesizes `req` and streams 24 kHz mono f32 PCM into `sink`.
    /// Must stop promptly when `cancel` becomes true.
    fn synthesize_stream(
        &self,
        req: &SpeakRequest,
        sink: &dyn AudioSink,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), VoiceError>;
}

/// Linearly resamples mono f32 audio from `from_hz` to `to_hz`.
pub fn resample_linear(input: &[f32], from_hz: u32, to_hz: u32) -> Vec<f32> {
    if input.is_empty() || from_hz == 0 || to_hz == 0 {
        return Vec::new();
    }
    if from_hz == to_hz {
        return input.to_vec();
    }
    let ratio = from_hz as f64 / to_hz as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = (i as f64) * ratio;
        let idx = src.floor() as usize;
        let frac = (src - idx as f64) as f32;
        let a = input.get(idx).copied().unwrap_or(0.0);
        let b = input.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

/// Cleans and normalizes a voice-cloning reference clip:
/// 1. Removes DC offset.
/// 2. Trims excess leading/trailing silence (keeps a 120 ms natural pad) and caps at 12 s.
/// 3. Scales active-speech RMS to ~-18 dBFS (0.125) with a soft peak ceiling (~0.88) so quiet
///    WebRTC/AEC mic recordings become clear, full-volume studio references.
pub fn normalize_voice_reference(input: &[f32], sample_rate: u32) -> Vec<f32> {
    if input.is_empty() || sample_rate == 0 {
        return Vec::new();
    }
    // 1. DC offset removal.
    let mean = input.iter().map(|&s| s as f64).sum::<f64>() / input.len() as f64;
    let mut buf: Vec<f32> = input.iter().map(|&s| (s as f64 - mean) as f32).collect();

    let raw_peak = buf
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
    if raw_peak < 1e-6 {
        return buf;
    }

    // 2. Trim excess leading/trailing silence using 20 ms energy windows.
    let win = ((sample_rate / 50) as usize).max(16);
    let pad = ((sample_rate as usize) * 120) / 1000;
    let thresh = (raw_peak * 0.035).max(1e-4);
    let first_active = buf
        .chunks(win)
        .position(|c| c.iter().any(|&s| s.abs() >= thresh))
        .map(|i| (i * win).saturating_sub(pad))
        .unwrap_or(0);
    let last_active = buf
        .chunks(win)
        .rposition(|c| c.iter().any(|&s| s.abs() >= thresh))
        .map(|i| ((i + 1) * win + pad).min(buf.len()))
        .unwrap_or(buf.len());
    if last_active > first_active + win {
        buf = buf[first_active..last_active].to_vec();
    }

    // Cap reference audio to 12 seconds for clean, fast zero-shot conditioning.
    let max_samples = (sample_rate as usize) * 12;
    if buf.len() > max_samples {
        buf.truncate(max_samples);
    }

    // 3. Active-frame RMS normalization targeting -18 dBFS (0.125), soft-limited at 0.88.
    let active_thresh = raw_peak * 0.05;
    let mut sum_sq = 0.0f64;
    let mut active_n = 0usize;
    for &s in &buf {
        if s.abs() >= active_thresh {
            sum_sq += (s as f64) * (s as f64);
            active_n += 1;
        }
    }
    let rms = if active_n > 0 {
        (sum_sq / active_n as f64).sqrt() as f32
    } else {
        raw_peak * 0.3
    };
    let target_rms = 0.16f32;
    let max_peak_gain = 0.88f32 / raw_peak;
    let gain = (target_rms / rms.max(1e-6)).min(max_peak_gain * 1.4).min(60.0);

    for s in &mut buf {
        let scaled = *s * gain;
        // Smooth soft-knee ceiling above 0.80 so peaks never clip harshly.
        *s = if scaled.abs() > 0.80 {
            let sign = scaled.signum();
            let over = (scaled.abs() - 0.80) / 0.20;
            sign * (0.80 + 0.12 * over.tanh())
        } else {
            scaled
        };
    }
    buf
}

/// Checks an existing WAV file on disk and normalizes it in-place if it is noticeably quiet
/// (peak < -12 dBFS / 0.25), upgrading older quiet recordings transparently.
pub fn ensure_normalized_wav(path: &Path) -> Result<bool, String> {
    let (sr, mono) = read_wav_mono_f32(path)?;
    let peak = mono.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
    if peak >= 0.25 || peak < 1e-6 {
        return Ok(false);
    }
    let normalized = normalize_voice_reference(&mono, sr);
    let pcm_24k = resample_linear(&normalized, sr, PLAYBACK_SAMPLE_RATE);
    write_wav_mono_f32(path, PLAYBACK_SAMPLE_RATE, &pcm_24k)?;
    Ok(true)
}

/// Whole-utterance loudness normalizer for finalized (non-chunked) TTS audio.
/// Uses a single constant gain across the whole clip (zero volume pumping) with soft peak limiting.
pub fn normalize_speech_output(samples: &mut [f32]) {
    if samples.is_empty() {
        return;
    }
    let peak = samples.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
    if peak < 1e-5 {
        return;
    }
    let active_thresh = (peak * 0.05).max(0.004);
    let mut sum_sq = 0.0f64;
    let mut active = 0usize;
    for &s in samples.iter() {
        if s.abs() >= active_thresh {
            sum_sq += (s as f64) * (s as f64);
            active += 1;
        }
    }
    if active < 64 {
        return;
    }
    let rms = (sum_sq / active as f64).sqrt() as f32;
    let target_rms = 0.16f32;
    let max_peak_gain = 0.90f32 / peak;
    let gain = (target_rms / rms.max(1e-5))
        .min(max_peak_gain * 1.35)
        .clamp(0.75, 4.5);

    for s in samples.iter_mut() {
        let v = *s * gain;
        *s = if v.abs() > 0.85 {
            let sign = v.signum();
            let over = (v.abs() - 0.85) / 0.15;
            sign * (0.85 + 0.10 * over.tanh())
        } else {
            v
        };
    }
}

/// Gentle real-time streaming output gain normalizer for chunked TTS playback.
/// Brings quiet chunked streams cleanly up toward conversational loudness without pumping.
pub struct StreamingOutputNormalizer {
    gain: f32,
}

impl Default for StreamingOutputNormalizer {
    fn default() -> Self {
        Self { gain: 1.0 }
    }
}

impl StreamingOutputNormalizer {
    pub fn process(&mut self, samples: &mut [f32]) {
        if samples.is_empty() {
            return;
        }
        let mut sum_sq = 0.0f64;
        let mut active = 0usize;
        let mut chunk_peak = 0.0f32;
        for &s in samples.iter() {
            let a = s.abs();
            if a > chunk_peak {
                chunk_peak = a;
            }
            if a > 0.004 {
                sum_sq += (s as f64) * (s as f64);
                active += 1;
            }
        }
        if active >= 64 && chunk_peak > 0.008 {
            let rms = (sum_sq / active as f64).sqrt() as f32;
            let desired = (0.14 / rms.max(1e-4)).clamp(0.75, 4.5);
            // Smoothly track desired gain (faster down to avoid clipping, gentler up).
            let alpha = if desired < self.gain { 0.35 } else { 0.18 };
            self.gain += (desired - self.gain) * alpha;
        }
        let g = self.gain;
        for s in samples.iter_mut() {
            let v = *s * g;
            *s = if v.abs() > 0.85 {
                let sign = v.signum();
                let over = (v.abs() - 0.85) / 0.15;
                sign * (0.85 + 0.10 * over.tanh())
            } else {
                v
            };
        }
    }
}

/// Writes mono f32 samples (`[-1.0, 1.0]`) to a standard 16-bit PCM RIFF WAV file.
pub fn write_wav_mono_f32(path: &Path, sample_rate: u32, samples: &[f32]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create WAV directory: {e}"))?;
    }
    let mut file =
        File::create(path).map_err(|e| format!("failed to create {}: {e}", path.display()))?;
    let num_samples = samples.len();
    let data_bytes = (num_samples * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate * 2;

    file.write_all(b"RIFF").map_err(|e| e.to_string())?;
    file.write_all(&riff_size.to_le_bytes())
        .map_err(|e| e.to_string())?;
    file.write_all(b"WAVE").map_err(|e| e.to_string())?;
    file.write_all(b"fmt ").map_err(|e| e.to_string())?;
    file.write_all(&16u32.to_le_bytes())
        .map_err(|e| e.to_string())?;
    file.write_all(&1u16.to_le_bytes()) // PCM
        .map_err(|e| e.to_string())?;
    file.write_all(&1u16.to_le_bytes()) // Mono
        .map_err(|e| e.to_string())?;
    file.write_all(&sample_rate.to_le_bytes())
        .map_err(|e| e.to_string())?;
    file.write_all(&byte_rate.to_le_bytes())
        .map_err(|e| e.to_string())?;
    file.write_all(&2u16.to_le_bytes()) // Block align
        .map_err(|e| e.to_string())?;
    file.write_all(&16u16.to_le_bytes()) // Bits per sample
        .map_err(|e| e.to_string())?;
    file.write_all(b"data").map_err(|e| e.to_string())?;
    file.write_all(&data_bytes.to_le_bytes())
        .map_err(|e| e.to_string())?;

    let mut pcm_bytes = Vec::with_capacity(num_samples * 2);
    for &s in samples {
        let clamped = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        pcm_bytes.extend_from_slice(&clamped.to_le_bytes());
    }
    file.write_all(&pcm_bytes).map_err(|e| e.to_string())?;
    Ok(())
}

/// Reads a WAV file (16-bit PCM or 32-bit float, mono or stereo) and returns `(sample_rate, mono_f32)`.
pub fn read_wav_mono_f32(path: &Path) -> Result<(u32, Vec<f32>), String> {
    let mut data = Vec::new();
    File::open(path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))?
        .read_to_end(&mut data)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_wav_bytes(&data)
}

pub fn parse_wav_bytes(data: &[u8]) -> Result<(u32, Vec<f32>), String> {
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("not a valid RIFF WAVE file".into());
    }
    let mut pos = 12usize;
    let mut audio_format = 1u16;
    let mut channels = 1u16;
    let mut sample_rate = 24_000u32;
    let mut bits_per_sample = 16u16;
    let mut pcm_slice: Option<&[u8]> = None;

    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        pos += 8;
        if id == b"fmt " {
            if pos + 16 > data.len() {
                return Err("truncated WAV fmt chunk".into());
            }
            audio_format = u16::from_le_bytes([data[pos], data[pos + 1]]);
            channels = u16::from_le_bytes([data[pos + 2], data[pos + 3]]).max(1);
            sample_rate = u32::from_le_bytes([
                data[pos + 4],
                data[pos + 5],
                data[pos + 6],
                data[pos + 7],
            ]);
            bits_per_sample = u16::from_le_bytes([data[pos + 14], data[pos + 15]]);
        } else if id == b"data" {
            let end = if size == 0 || size == u32::MAX as usize || pos + size > data.len() {
                data.len()
            } else {
                pos + size
            };
            pcm_slice = Some(&data[pos..end]);
            break;
        }
        let step = size + (size % 2);
        pos = pos.saturating_add(step);
    }

    let raw = pcm_slice.ok_or_else(|| "WAV missing data chunk".to_string())?;
    let mono = decode_pcm_bytes(raw, audio_format, channels, bits_per_sample)?;
    Ok((sample_rate, mono))
}

fn decode_pcm_bytes(
    raw: &[u8],
    audio_format: u16,
    channels: u16,
    bits_per_sample: u16,
) -> Result<Vec<f32>, String> {
    let ch = channels.max(1) as usize;
    match (audio_format, bits_per_sample) {
        (1, 16) => {
            let frame_bytes = 2 * ch;
            let frames = raw.len() / frame_bytes;
            let mut out = Vec::with_capacity(frames);
            for f in 0..frames {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    let off = f * frame_bytes + c * 2;
                    let s = i16::from_le_bytes([raw[off], raw[off + 1]]);
                    sum += s as f32 / 32768.0;
                }
                out.push(sum / ch as f32);
            }
            Ok(out)
        }
        (3, 32) => {
            let frame_bytes = 4 * ch;
            let frames = raw.len() / frame_bytes;
            let mut out = Vec::with_capacity(frames);
            for f in 0..frames {
                let mut sum = 0.0f32;
                for c in 0..ch {
                    let off = f * frame_bytes + c * 4;
                    let s = f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
                    sum += s;
                }
                out.push((sum / ch as f32).clamp(-1.0, 1.0));
            }
            Ok(out)
        }
        _ => Err(format!(
            "unsupported WAV format={audio_format} bits={bits_per_sample} (expected 16-bit PCM or 32-bit float)"
        )),
    }
}

/// Incremental HTTP audio stream decoder supporting both raw 24 kHz s16le PCM and
/// streaming/chunked RIFF WAV (including provisional headers with unknown data size).
pub struct StreamingAudioDecoder {
    header_buf: Vec<u8>,
    header_parsed: bool,
    is_wav: bool,
    audio_format: u16,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    pcm_carry: Vec<u8>,
    aligned_blocks: bool,
}

impl StreamingAudioDecoder {
    /// Creates a decoder that auto-detects RIFF WAV headers vs raw s16le PCM at `default_rate`.
    pub fn new(default_rate: u32) -> Self {
        Self {
            header_buf: Vec::new(),
            header_parsed: false,
            is_wav: false,
            audio_format: 1,
            channels: 1,
            sample_rate: default_rate,
            bits_per_sample: 16,
            pcm_carry: Vec::new(),
            aligned_blocks: false,
        }
    }

    /// Feeds incoming bytes and returns decoded 24 kHz mono f32 samples ready for playback.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<f32>, String> {
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        if !self.header_parsed {
            self.header_buf.extend_from_slice(bytes);
            if self.header_buf.len() < 4 {
                return Ok(Vec::new());
            }
            if &self.header_buf[0..4] != b"RIFF" {
                self.header_parsed = true;
                self.is_wav = false;
                let data = std::mem::take(&mut self.header_buf);
                return self.decode_chunk(&data);
            }
            self.is_wav = true;
            // Parse RIFF header chunks until we locate the `data` chunk payload offset.
            if self.header_buf.len() < 44 {
                return Ok(Vec::new());
            }
            if &self.header_buf[8..12] != b"WAVE" {
                return Err("invalid RIFF stream (expected WAVE)".into());
            }
            let mut pos = 12usize;
            while pos + 8 <= self.header_buf.len() {
                let id = &self.header_buf[pos..pos + 4];
                let size = u32::from_le_bytes([
                    self.header_buf[pos + 4],
                    self.header_buf[pos + 5],
                    self.header_buf[pos + 6],
                    self.header_buf[pos + 7],
                ]) as usize;
                pos += 8;
                if id == b"fmt " {
                    if pos + 16 > self.header_buf.len() {
                        return Ok(Vec::new());
                    }
                    self.audio_format =
                        u16::from_le_bytes([self.header_buf[pos], self.header_buf[pos + 1]]);
                    self.channels = u16::from_le_bytes([
                        self.header_buf[pos + 2],
                        self.header_buf[pos + 3],
                    ])
                    .max(1);
                    self.sample_rate = u32::from_le_bytes([
                        self.header_buf[pos + 4],
                        self.header_buf[pos + 5],
                        self.header_buf[pos + 6],
                        self.header_buf[pos + 7],
                    ]);
                    self.bits_per_sample = u16::from_le_bytes([
                        self.header_buf[pos + 14],
                        self.header_buf[pos + 15],
                    ]);
                } else if id == b"data" {
                    self.header_parsed = true;
                    let remaining = self.header_buf[pos..].to_vec();
                    self.header_buf.clear();
                    return self.decode_chunk(&remaining);
                }
                let step = size.saturating_add(size % 2);
                if pos.saturating_add(step) > self.header_buf.len() {
                    return Ok(Vec::new());
                }
                pos = pos.saturating_add(step);
            }
            return Ok(Vec::new());
        }

        self.decode_chunk(bytes)
    }

    /// Fish uses 44.1 kHz input. Whole 40 ms blocks map to exactly 960
    /// output samples, keeping both interpolation and gain independent of
    /// HTTP fragmentation. Flush the final partial block at EOF.
    pub(crate) fn align_blocks(&mut self) {
        self.aligned_blocks = true;
    }

    pub(crate) fn finish(&mut self) -> Result<Vec<f32>, String> {
        self.aligned_blocks = false;
        self.decode_chunk(&[])
    }

    fn decode_chunk(&mut self, bytes: &[u8]) -> Result<Vec<f32>, String> {
        self.pcm_carry.extend_from_slice(bytes);
        let bytes_per_sample = (self.bits_per_sample as usize / 8).max(2);
        let frame_bytes = bytes_per_sample * self.channels.max(1) as usize;
        let block_bytes = if self.aligned_blocks && matches!(self.sample_rate, 44_100 | 24_000) {
            frame_bytes * (self.sample_rate as usize / 25)
        } else {
            frame_bytes
        };
        let usable = (self.pcm_carry.len() / block_bytes) * block_bytes;
        if usable == 0 {
            return Ok(Vec::new());
        }
        let chunk = self.pcm_carry[..usable].to_vec();
        self.pcm_carry.drain(..usable);
        let mono = decode_pcm_bytes(&chunk, self.audio_format, self.channels, self.bits_per_sample)?;
        if self.sample_rate != PLAYBACK_SAMPLE_RATE {
            Ok(resample_linear(&mono, self.sample_rate, PLAYBACK_SAMPLE_RATE))
        } else {
            Ok(mono)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fish_resampling_preserves_phase_and_tail_across_odd_reads() {
        let raw: Vec<_> = (0..9137_i16).flat_map(i16::to_le_bytes).collect();
        let mut decoder = StreamingAudioDecoder::new(44_100);
        decoder.align_blocks();
        let mut pcm = Vec::new();
        for chunk in raw.chunks(17) {
            pcm.extend(decoder.push(chunk).unwrap());
        }
        assert_eq!(pcm.len(), 5 * 960);
        pcm.extend(decoder.finish().unwrap());
        let expected = StreamingAudioDecoder::new(44_100).push(&raw).unwrap();
        assert_eq!(pcm, expected);
    }

    #[test]
    fn wav_roundtrip_and_streaming_decoder_handle_provisional_headers() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("kova-wav-test-{}.wav", std::process::id()));
        let samples: Vec<f32> = (0..2400).map(|i| ((i as f32) * 0.05).sin() * 0.4).collect();
        write_wav_mono_f32(&path, 24_000, &samples).unwrap();
        let (sr, decoded) = read_wav_mono_f32(&path).unwrap();
        assert_eq!(sr, 24_000);
        assert_eq!(decoded.len(), samples.len());

        // Stream in tiny 19-byte chunks with provisional unknown data size (0xFFFFFFFF).
        let mut raw = std::fs::read(&path).unwrap();
        raw[40..44].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let mut dec = StreamingAudioDecoder::new(24_000);
        let mut streamed = Vec::new();
        for chunk in raw.chunks(19) {
            streamed.extend(dec.push(chunk).unwrap());
        }
        assert_eq!(streamed.len(), samples.len());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn normalizes_quiet_mic_reference_up_to_studio_level() {
        // Simulate a -33 dBFS mic recording with speech-like crest factor and leading/trailing silence.
        let mut quiet = vec![0.0f32; 24_000];
        for i in 0..48_000 {
            let carrier = ((i as f32) * 0.05).sin();
            // Speech-like amplitude envelope (syllable bursts + peaks) at ~-33 dBFS peak.
            let env = 0.25 + 0.75 * (((i as f32) * 0.0012).sin().abs().powf(3.0));
            quiet.push(carrier * env * 0.022);
        }
        quiet.extend(vec![0.0f32; 24_000]);

        let norm = normalize_voice_reference(&quiet, 24_000);
        assert!(
            norm.len() < quiet.len(),
            "leading/trailing silence should be trimmed"
        );
        let peak = norm.iter().fold(0.0f32, |a, &s| a.max(s.abs()));
        let rms = (norm.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>()
            / norm.len().max(1) as f64)
            .sqrt() as f32;
        assert!(
            peak >= 0.25 && peak <= 0.95,
            "unexpected normalized peak: {peak}"
        );
        assert!(rms >= 0.11 && rms <= 0.25, "unexpected normalized rms: {rms}");
    }
}
