use super::*;
use kova_core::{KovaConfig, TtsConfig};
use kova_voice::{AudioSink, PLAYBACK_SAMPLE_RATE, VoiceError};
use std::sync::atomic::{AtomicBool, Ordering};

const LINES: [&str; 3] = [
    "The rain has stopped and the sun is coming out.",
    "I checked the calendar. Your next meeting starts in twenty minutes.",
    "Here is the plan for the afternoon. First, let's review the changes together. Then we can run the tests and see how much faster the new version is.",
];

#[derive(Default)]
pub(super) struct State {
    pub(super) running: Option<Arc<AtomicBool>>,
    progress: String,
    result: Option<(TtsConfig, String)>,
}

// Count generated samples without opening an output device or writing audio files.
#[derive(Default)]
struct Meter(Mutex<(usize, Option<Instant>, bool)>);

impl AudioSink for Meter {
    fn push_samples(&self, pcm: &[f32], cancel: &Arc<AtomicBool>) -> Result<(), VoiceError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(VoiceError::Cancelled);
        }
        if !pcm.is_empty() {
            let mut m = self.0.lock().unwrap();
            m.1.get_or_insert_with(Instant::now);
            m.0 += pcm.len();
            m.2 |= pcm.iter().any(|v| v.abs() > 0.003);
        }
        Ok(())
    }
    fn finish_utterance(&self) {}
}

fn measure(
    cfg: &KovaConfig,
    cancel: &Arc<AtomicBool>,
    progress: impl Fn(usize),
) -> Result<String, &'static str> {
    if cfg.tts.backend == TtsBackendKind::RemoteOpenAi {
        return Err("Choose a local voice to test its speed.");
    }
    let loading = Instant::now();
    let engine = kova_voice::engine::load_render_engine(cfg).map_err(
        |_| "Couldn't load this voice. Check its installation or close other apps and retry.",
    )?;
    let load = loading.elapsed().as_secs_f64();
    let mut speeds = [0.; 6];
    let mut first = [0.; 6];
    for i in 0..6 {
        if cancel.load(Ordering::Relaxed) {
            return Err("Test stopped.");
        }
        progress(i + 1);
        let req = kova_voice::engine::build_speak_request(cfg, LINES[i % LINES.len()].into())
            .map_err(|_| "Choose an available voice and try again.")?;
        let meter = Meter::default();
        let start = Instant::now();
        engine.synthesize_stream(&req, &meter, cancel).map_err(
            |_| "This voice couldn't finish the test. Try another voice or close other apps.",
        )?;
        let elapsed = start.elapsed().as_secs_f64();
        let (count, Some(at), true) = meter.0.into_inner().unwrap() else {
            return Err("This voice produced no sound. Check the voice files and try again.");
        };
        speeds[i] = count as f64 / PLAYBACK_SAMPLE_RATE as f64 / elapsed.max(1e-6);
        first[i] = at.duration_since(start).as_secs_f64();
    }
    speeds.sort_by(f64::total_cmp);
    first.sort_by(f64::total_cmp);
    let median = (speeds[2] + speeds[3]) / 2.;
    let delay = (first[2] + first[3]) / 2.;
    let verdict = rating(cfg.tts.backend, median, speeds[0]);
    Ok(format!(
        "{verdict} Typical speed: {median:.2}× real time. Slowest: {:.2}×. Load: {load:.1} s. First sound after loading: {delay:.2} s.",
        speeds[0]
    ))
}

fn rating(engine: TtsBackendKind, median: f64, slowest: f64) -> &'static str {
    if median < 1. {
        if engine == TtsBackendKind::Kokoro {
            "Bad. Keep Kokoro and close other apps, or use text replies."
        } else {
            "Bad. Try Kokoro for faster replies."
        }
    } else if slowest < 1. || median < 1.25 {
        "Okay. Keep this model if occasional pauses are fine."
    } else if median >= 2. && engine == TtsBackendKind::Kokoro {
        "Good. Keep Kokoro or try Orpheus and test it on this computer."
    } else {
        "Good. Keep this model. All six samples were faster than playback."
    }
}

#[test]
fn rates_sustained_speed_and_slow_samples() {
    for (median, low, label) in [
        (0.9, 0.8, "Bad"),
        (1., 1., "Okay"),
        (2., 0.8, "Okay"),
        (2., 1.5, "Good"),
    ] {
        assert!(rating(TtsBackendKind::Kokoro, median, low).starts_with(label));
    }
}

fn toggle(s: &mut UiState) {
    if let Some(cancel) = &s.speed_test.running {
        cancel.store(true, Ordering::Relaxed);
        return;
    }
    let Some(handle) = s.ui_handle.clone() else {
        return;
    };
    let cfg = s.snapshot.config.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    s.speed_test.running = Some(cancel.clone());
    let name = cfg.tts.backend.short_label();
    s.speed_test.progress = format!("Loading {name}…");
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            measure(&cfg, &cancel, |i| {
                handle.update(move |s, _| {
                    s.speed_test.progress = format!("Testing {name} silently. Sample {i} of 6…");
                });
            })
        }))
        .unwrap_or(Err("The speed test stopped unexpectedly. Try again."));
        handle.update(move |s, _| {
            s.speed_test.running = None;
            if !cancel.load(Ordering::Relaxed) {
                s.speed_test.result = Some((cfg.tts, result.unwrap_or_else(String::from)));
            }
        });
    });
}

pub(super) fn view(s: &UiState, k: &Kit, installed: bool) -> El {
    let t = &s.speed_test;
    let cfg = &s.snapshot.config.tts;
    let (button, info, disabled) = match &t.running {
        Some(c) if c.load(Ordering::Relaxed) => {
            ("Stopping…", "Waiting for the voice to stop.", true)
        }
        Some(_) => ("Stop test", t.progress.as_str(), false),
        None if !installed => ("Test speed", "Install the selected voice first.", true),
        None => match &t.result {
            Some((tested, message)) if tested == cfg => ("Test again", message.as_str(), false),
            _ => (
                "Test speed",
                "Check whether this voice can keep up with speech. Six silent samples run on this computer.",
                false,
            ),
        },
    };
    setting_row(
        "Voice speed test",
        info,
        Button::new(button)
            .disabled(disabled)
            .on_press(toggle)
            .build(k)
            .key("test-speed"),
        k,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_test_blocks_remote_and_supports_stop() {
        let mut s = preview_state(NavPage::Assistant);
        s.snapshot.config.tts.backend = TtsBackendKind::RemoteOpenAi;
        let cancel = Arc::new(AtomicBool::new(false));
        assert!(measure(&s.snapshot.config, &cancel, |_| panic!()).is_err());
        s.speed_test.running = Some(cancel.clone());
        toggle(&mut s);
        assert!(matches!(
            Meter::default().push_samples(&[1.], &cancel),
            Err(VoiceError::Cancelled)
        ));
    }

    #[test]
    #[ignore = "requires installed Kokoro files"]
    fn installed_silent_voice_test() {
        let mut cfg = KovaConfig::load(&KovaPaths::resolve()).unwrap();
        cfg.tts.backend = TtsBackendKind::Kokoro;
        let count = std::cell::Cell::new(0);
        let report = measure(&cfg, &Arc::new(AtomicBool::new(false)), |n| count.set(n)).unwrap();
        assert_eq!(count.get(), 6);
        assert!(report.contains("Slowest:"));
        println!("{report}");
    }
}
