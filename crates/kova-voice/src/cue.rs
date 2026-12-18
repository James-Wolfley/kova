use std::f32::consts::TAU;

pub const PLAYBACK_SAMPLE_RATE: u32 = 24_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueKind {
    CaptureStart,
    CaptureEnd,
}

/// Synthesizes a gentle, non-jarring two-tone soft cue at 24 kHz mono f32.
pub fn synthesize_cue(kind: CueKind, volume_pct: u8) -> Vec<f32> {
    if volume_pct == 0 {
        return Vec::new();
    }
    let gain = (volume_pct.min(100) as f32 / 100.0) * 0.18;
    let (f1, f2) = match kind {
        CueKind::CaptureStart => (523.25_f32, 659.25_f32), // C5 -> E5
        CueKind::CaptureEnd => (659.25_f32, 493.88_f32),   // E5 -> B4
    };
    let tone_samples = (PLAYBACK_SAMPLE_RATE as f32 * 0.065) as usize;
    let gap_samples = (PLAYBACK_SAMPLE_RATE as f32 * 0.015) as usize;
    let mut out = Vec::with_capacity(tone_samples * 2 + gap_samples);
    append_tone(&mut out, f1, tone_samples, gain);
    out.resize(out.len() + gap_samples, 0.0);
    append_tone(&mut out, f2, tone_samples, gain * 0.9);
    out
}

fn append_tone(out: &mut Vec<f32>, freq: f32, len: usize, gain: f32) {
    let sr = PLAYBACK_SAMPLE_RATE as f32;
    let fade = (len / 5).max(1);
    for i in 0..len {
        let env = if i < fade {
            0.5 * (1.0 - (std::f32::consts::PI * i as f32 / fade as f32).cos())
        } else if i >= len - fade {
            let rem = len - 1 - i;
            0.5 * (1.0 - (std::f32::consts::PI * rem as f32 / fade as f32).cos())
        } else {
            1.0
        };
        let t = i as f32 / sr;
        let sample = (TAU * freq * t).sin() * gain * env;
        out.push(sample);
    }
}
