use crate::{error::VoiceError, wake_vad_stt::ParakeetStt};
use kova_core::{KovaConfig, config::SttModel};

pub enum Recognizer {
    Legacy(ParakeetStt),
    #[cfg(all(unix, feature = "transcribe"))]
    Native(
        std::sync::Mutex<(transcribe_cpp::Session, Option<std::path::PathBuf>)>,
        transcribe_cpp::RunOptions,
    ),
}

#[cfg(all(unix, feature = "transcribe"))]
fn session(
    path: &std::path::Path,
    backend: transcribe_cpp::Backend,
) -> transcribe_cpp::Result<transcribe_cpp::Session> {
    use transcribe_cpp::{Model, ModelOptions, SessionOptions};
    let model = Model::load_with(
        path,
        &ModelOptions {
            backend,
            ..Default::default()
        },
    )?;
    model.session_with(&SessionOptions {
        n_threads: 4,
        ..Default::default()
    })
}

impl Recognizer {
    pub fn load(cfg: &KovaConfig) -> Result<Self, VoiceError> {
        let model = cfg.voice.stt_model.effective();
        if model == SttModel::Sherpa {
            return ParakeetStt::load(&cfg.voice.stt_model_dir).map(Self::Legacy);
        }
        #[cfg(all(unix, feature = "transcribe"))]
        {
            use kova_core::config::SttDevice;
            use transcribe_cpp::{Backend, RunOptions};
            static LOG: std::sync::Once = std::sync::Once::new();
            LOG.call_once(transcribe_cpp::init_logging);
            let id = model.id();
            let path = kova_core::find_model_spec(id)
                .unwrap()
                .target_path(&cfg.tts.models_dir);
            if !path.is_file() {
                return Err(VoiceError::MissingModel(path.display().to_string()));
            }
            let load = |backend| session(&path, backend);
            let mut retry = None;
            let session = match cfg.voice.stt_device {
                SttDevice::Auto => load(Backend::Vulkan)
                    .inspect(|_| retry = Some(path.clone()))
                    .or_else(|err| {
                        tracing::warn!(%err, "Speech recognition falling back to CPU");
                        load(Backend::Cpu)
                    }),
                SttDevice::Cpu => load(Backend::Cpu),
                SttDevice::Vulkan => load(Backend::Vulkan),
            }
            .map_err(|e| VoiceError::Stt(e.to_string()))?;
            tracing::info!(model = id, backend = %session.model().backend(), "Speech recognizer ready");
            let mut options = RunOptions::default();
            if model == SttModel::Nemotron35 {
                options.language = Some("en".into());
            }
            for entry in cfg.vocabulary.iter().take(128) {
                let term = entry.term.trim();
                if !term.is_empty() && term.len() <= 128 && !term.contains('\0') {
                    options.vocabulary.push(term.to_owned());
                }
            }
            Ok(Self::Native(
                std::sync::Mutex::new((session, retry)),
                options,
            ))
        }
        #[cfg(not(all(unix, feature = "transcribe")))]
        Err(VoiceError::Stt(
            "This build requires Sherpa speech recognition".into(),
        ))
    }

    pub fn transcribe(&self, samples: &[f32]) -> Result<String, VoiceError> {
        self.decode(samples, false)
    }

    pub fn decode(&self, samples: &[f32], raw: bool) -> Result<String, VoiceError> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        match self {
            Self::Legacy(stt) => stt.transcribe(samples),
            #[cfg(all(unix, feature = "transcribe"))]
            Self::Native(state, options) => {
                let plain = transcribe_cpp::RunOptions {
                    language: options.language.clone(),
                    ..Default::default()
                };
                let run = if raw { &plain } else { options };
                let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                let mut result = state.0.run(samples, run);
                if let Err(error) = &result
                    && let Some(path) = state.1.take()
                {
                    tracing::warn!(%error, "Retrying speech recognition on CPU");
                    state.0 = session(&path, transcribe_cpp::Backend::Cpu)
                        .map_err(|e| VoiceError::Stt(e.to_string()))?;
                    result = state.0.run(samples, run);
                }
                result
                    .map(|r| r.text.trim().to_owned())
                    .map_err(|e| VoiceError::Stt(e.to_string()))
            }
        }
    }
}

#[test]
fn unavailable_input_model_loads_sherpa_fallback() {
    let Some(unavailable) = SttModel::ALL
        .into_iter()
        .find(|model| !model.available())
    else {
        return;
    };
    let missing = std::env::temp_dir().join(format!(
        "kova-missing-asr-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut cfg = KovaConfig::default();
    cfg.voice.stt_model = unavailable;
    cfg.voice.stt_model_dir = missing.clone();
    let error = match Recognizer::load(&cfg) {
        Ok(_) => panic!("missing model folder should fail"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains(&missing.join("encoder.int8.onnx").display().to_string()),
        "{error}"
    );
    assert!(!error.contains("requires Sherpa"), "{error}");
    assert_eq!(cfg.voice.stt_model, unavailable);
}

#[cfg(all(test, unix, feature = "transcribe"))]
#[test]
#[ignore = "requires KOVA_TEST_MODELS with all five input models and KOVA_TEST_WAV"]
fn input_models_decode_speech() {
    use crate::tts::{read_wav_mono_f32, resample_linear};
    use kova_core::config::SttDevice;
    let (rate, audio) = read_wav_mono_f32(std::path::Path::new(&std::env::var("KOVA_TEST_WAV").unwrap())).unwrap();
    let samples = resample_linear(&audio, rate, 16000);
    let mut cfg = KovaConfig::default();
    cfg.set_models_folder(std::env::var_os("KOVA_TEST_MODELS").unwrap().into());
    cfg.vocabulary.push(kova_core::VocabEntry { term: "Kova".into(), sounds_like: vec![] });
    for model in SttModel::ALL {
        cfg.voice.stt_model = model;
        for device in [SttDevice::Cpu, SttDevice::Vulkan] {
            if device == SttDevice::Vulkan && model == SttModel::Sherpa {
                continue;
            }
            cfg.voice.stt_device = device;
            let recognizer = Recognizer::load(&cfg).unwrap();
            for raw in [false, true] {
                let text = recognizer.decode(&samples, raw).unwrap();
                eprintln!("{model:?} {device:?} raw={raw}: {text}");
                assert!(text.chars().any(char::is_alphabetic));
            }
        }
    }
}
