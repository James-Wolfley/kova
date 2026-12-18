use std::path::PathBuf;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use kova_core::{
    ClonedVoiceProfile, FishS2Quant, KOKORO_VOICES, KovaConfig, KovaPaths, ORPHEUS_VOICES,
    TtsBackendKind as Backend, TtsConfig, missing_model_ids_for_tts, required_model_ids_for_tts,
};
use kova_voice::{AudioSink, PLAYBACK_SAMPLE_RATE, SpeakRequest, VoiceError, write_wav_mono_f32};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Args)]
pub struct Tts {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Install or refresh the global voiceover and audio cue skills.
    InstallSkill,
    /// List local models and the configured remote speech server.
    Models,
    /// List usable voice IDs and controls for one model.
    Voices {
        #[arg(long)]
        model: String,
    },
    /// Render a single clip. Use --input - for UTF-8 stdin.
    Generate {
        #[arg(long)]
        model: String,
        #[arg(long, required_unless_present = "input", conflicts_with = "input")]
        text: Option<String>,
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long)]
        output: PathBuf,
        #[command(flatten)]
        options: Options,
    },
    /// Render a JSON array of clips with a single model load.
    Batch {
        #[arg(long)]
        model: String,
        #[arg(long)]
        input: PathBuf,
    },
}

#[derive(Args, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Options {
    /// Voice ID from `tts voices`.
    #[arg(long)]
    voice: Option<String>,
    /// Kokoro or remote, 0.5 to 2.
    #[arg(long)]
    speed: Option<f32>,
    /// Enable expression tags for Orpheus or Fish.
    #[arg(long)]
    #[serde(default)]
    expressive: bool,
}

#[derive(Deserialize)]
struct Clip {
    text: String,
    output: PathBuf,
    #[serde(flatten)]
    options: Options,
}

struct Model {
    id: &'static str,
    tts: TtsConfig,
    missing: Vec<&'static str>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn fish_tokenizer_rejects_truncated_files() {
        let dir = tempfile::tempdir().unwrap();
        let spec = kova_core::find_model_spec("fish_s2_tokenizer").unwrap();
        let path = spec.target_path(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"partial").unwrap();
        assert!(!spec.is_installed(dir.path()));
        assert!(!spec.sources[0].url.contains("/main/"));
    }

    #[test]
    fn discovers_relocated_voices_for_fish_before_install() {
        let dir = tempfile::tempdir().unwrap();
        let paths = KovaPaths {
            config_dir: dir.path().join("cfg"),
            data_dir: dir.path().join("data"),
            state_dir: dir.path().join("state"),
            runtime_dir: dir.path().join("runtime"),
        };
        let root = paths.voices_dir();
        fs::create_dir_all(root.join("presets")).unwrap();
        for (slug, id) in [
            ("presets/elena", "preset:elena"),
            ("first", "first"),
            ("second", "second"),
            ("gone", "gone"),
        ] {
            let profile = json!({
                "id": id, "name": id, "transcript": id, "duration_secs": 3.0,
                "wav_path": dir.path().join("old").join(format!("{slug}.wav"))
            });
            fs::write(root.join(format!("{slug}.json")), profile.to_string()).unwrap();
            if id != "gone" {
                fs::write(root.join(format!("{slug}.wav")), b"fixture").unwrap();
            }
        }
        let profiles = crate::model_manager::list_cloned_voices(&root);
        let id = "fish_s2_q4_k_m";
        let action = Action::Voices { model: id.into() };
        let result = action.execute(&paths).unwrap();
        let ids: Vec<_> = result["voices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["preset:elena", "first", "second"]);
        let model = catalog(&paths, &TtsConfig::default())
            .into_iter()
            .find(|m| m.id == id)
            .unwrap();
        for voice in ["first", "second"] {
            let clip = Clip {
                text: "Test".into(),
                output: root.join("test.wav"),
                options: Options {
                    voice: Some(voice.into()),
                    ..Default::default()
                },
            };
            let (_, req) = model.request(clip, &profiles).unwrap();
            assert_eq!(req.reference_text.as_deref(), Some(voice));
            assert_eq!(req.reference_wav, Some(root.join(format!("{voice}.wav"))));
        }
    }
}

fn catalog(paths: &KovaPaths, settings: &TtsConfig) -> Vec<Model> {
    let mut models = Vec::new();
    let mut add = |backend, fish_quant| {
        let tts = TtsConfig {
            backend,
            fish_quant,
            models_dir: settings.models_dir.clone(),
            snac_model: settings.snac_model.clone(),
            orpheus_gguf: settings.orpheus_gguf.clone(),
            ..Default::default()
        };
        let id = *required_model_ids_for_tts(&tts).last().unwrap();
        let mut missing = missing_model_ids_for_tts(&tts, &tts.models_dir);
        missing.retain(|id| match *id {
            "snac" => !tts.snac_model.is_file(),
            "orpheus" => !tts.orpheus_gguf.is_file(),
            _ => true,
        });
        if backend == Backend::FishS2 && kova_voice::find_native_engine(paths, "s2").is_none() {
            missing.push("s2");
        }
        models.push(Model { id, tts, missing });
    };
    for backend in [Backend::Kokoro, Backend::Orpheus] {
        add(backend, FishS2Quant::default());
    }
    for quant in FishS2Quant::ALL {
        add(Backend::FishS2, quant);
    }
    if !settings.remote_base_url.trim().is_empty() {
        let mut tts = settings.clone();
        tts.backend = Backend::RemoteOpenAi;
        tts.remote_voices = settings.remote_voice_choices();
        models.push(Model {
            id: "remote",
            tts,
            missing: vec![],
        });
    }
    models
}

impl Model {
    fn voices<'a>(&'a self, profiles: &'a [ClonedVoiceProfile]) -> Vec<(&'a str, &'a str)> {
        match self.tts.backend {
            Backend::RemoteOpenAi => self
                .tts
                .remote_voices
                .iter()
                .map(|(id, name)| (id.as_str(), name.as_str()))
                .collect(),
            Backend::Kokoro => KOKORO_VOICES
                .iter()
                .map(|&(_, id, label)| (id, label))
                .collect(),
            Backend::Orpheus => ORPHEUS_VOICES.iter().map(|&v| (v, v)).collect(),
            Backend::FishS2 => profiles
                .iter()
                .map(|p| (p.id.as_str(), p.name.as_str()))
                .collect(),
        }
    }

    fn controls(&self) -> Vec<&'static str> {
        match self.tts.backend {
            Backend::RemoteOpenAi => match self.tts.active_skill_name() {
                "tts-fish-s2" | "tts-orpheus" => vec!["voice", "speed", "expressive"],
                _ => vec!["voice", "speed"],
            },
            Backend::Kokoro => vec!["voice", "speed"],
            _ => vec!["voice", "expressive"],
        }
    }

    fn request(
        &self,
        clip: Clip,
        profiles: &[ClonedVoiceProfile],
    ) -> Result<(PathBuf, SpeakRequest)> {
        let Clip {
            text,
            output,
            options: o,
        } = clip;
        ensure!(!text.trim().is_empty(), "Empty script");
        ensure!(
            output
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav")),
            "Output must end in .wav"
        );
        ensure!(!output.exists(), "{} already exists", output.display());
        let controls = self.controls();
        for (name, present) in [
            ("speed", o.speed.is_some()),
            ("voice", o.voice.is_some()),
            ("expressive", o.expressive),
        ] {
            ensure!(
                !present || controls.contains(&name),
                "{} does not support --{name}",
                self.id
            );
        }
        let mut req = SpeakRequest::simple(text, String::new(), o.expressive);
        let remote = self.tts.backend == Backend::RemoteOpenAi;
        req.speed = o
            .speed
            .unwrap_or(if remote { self.tts.remote_speed } else { 1.0 });
        ensure!((0.5..=2.0).contains(&req.speed), "Speed must be 0.5 to 2");
        let id = o
            .voice
            .or_else(|| remote.then(|| self.tts.remote_voice.clone()))
            .context("Supply --voice from `kova tts voices --model <id>`")?;
        ensure!(
            self.voices(profiles).iter().any(|v| v.0 == id),
            "Unknown voice {id} for {}",
            self.id
        );
        if self.uses_reference() {
            let profile = profiles
                .iter()
                .find(|p| p.id == id)
                .context("Missing voice reference")?;
            req.reference_id = Some(id.clone());
            req.reference_wav = Some(profile.wav_path.clone());
            req.reference_text = Some(profile.transcript.clone());
        }
        req.voice = id;
        Ok((output, req))
    }

    fn uses_reference(&self) -> bool {
        self.tts.backend == Backend::FishS2
    }
}

#[derive(Default)]
struct Samples {
    pcm: Mutex<Vec<f32>>,
    first: std::sync::OnceLock<std::time::Instant>,
}

impl AudioSink for Samples {
    fn push_samples(&self, samples: &[f32], _: &Arc<AtomicBool>) -> Result<(), VoiceError> {
        if !samples.is_empty() {
            self.first.get_or_init(std::time::Instant::now);
            self.pcm.lock().unwrap().extend_from_slice(samples);
        }
        Ok(())
    }
    fn finish_utterance(&self) {}
}

fn read(input: PathBuf) -> Result<String> {
    if input.as_os_str() == "-" {
        Ok(std::io::read_to_string(std::io::stdin())?)
    } else {
        std::fs::read_to_string(&input).with_context(|| format!("Reading {}", input.display()))
    }
}

impl Tts {
    pub fn run(self, paths: &KovaPaths) -> Result<()> {
        let value = self.action.execute(paths)?;
        if self.json {
            println!("{value}");
        } else {
            println!("{}", serde_json::to_string_pretty(&value)?);
        }
        Ok(())
    }
}

fn install_skill(dir: PathBuf, skill: &str) -> Result<Value> {
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("SKILL.md");
    let previous = dir.join(".kova-installed");
    // Refresh only our own unmodified copy on upgrades.
    if path.try_exists()? {
        let current = std::fs::read_to_string(&path)?;
        if current != skill && std::fs::read_to_string(&previous).ok().as_ref() != Some(&current) {
            return Ok(json!({"path":path, "status":"skipped: locally modified skill"}));
        }
    }
    for target in [&path, &previous] {
        if std::fs::read_to_string(target).as_deref().ok() != Some(skill) {
            let tmp = tempfile::NamedTempFile::new_in(&dir)?;
            std::fs::write(tmp.path(), skill)?;
            tmp.persist(target)?;
        }
    }
    Ok(json!({"path":path,"status":"installed"}))
}

impl Action {
    fn execute(self, paths: &KovaPaths) -> Result<Value> {
        if matches!(self, Self::InstallSkill) {
            let home = std::env::home_dir().context("Cannot locate home directory")?;
            let root = home.join(".agents/skills");
            let mut result = install_skill(
                root.join("kova-tts"),
                include_str!("../../../skills/kova-tts/SKILL.md"),
            )?;
            result["audio_cues"] = install_skill(
                root.join("kova-audio-cues"),
                include_str!("../../../skills/kova-audio-cues/SKILL.md"),
            )?;
            return Ok(result);
        }
        let mut cfg = KovaConfig::load(paths)?;
        let models = catalog(paths, &cfg.tts);
        let id = match &self {
            Self::InstallSkill => unreachable!(),
            Self::Models => return Ok(Value::Array(models.iter().map(|m| json!({
                "id":m.id, "name":if m.tts.backend == Backend::RemoteOpenAi {m.tts.remote_model.as_str()} else {m.tts.backend.label()},
                "remote":m.tts.backend == Backend::RemoteOpenAi,
                "installed":m.tts.backend != Backend::RemoteOpenAi && m.missing.is_empty(),
                "missing":m.missing, "controls":m.controls()
            })).collect())),
            Self::Voices {model} | Self::Generate {model,..} | Self::Batch {model,..} => model,
        };
        let model = models
            .into_iter()
            .find(|m| m.id == id)
            .with_context(|| format!("Unknown model {id}. Run `kova tts models`"))?;
        ensure!(
            matches!(self, Self::Voices { .. }) || model.missing.is_empty(),
            "Install {} in Kova Models. Missing: {}",
            id,
            model.missing.join(", ")
        );
        let mut profiles = vec![];
        if model.uses_reference() {
            let dir = paths.voices_dir();
            profiles = crate::model_manager::list_cloned_voices(&dir.join("presets"));
            profiles.extend(crate::model_manager::list_cloned_voices(&dir));
        }
        let clips: Vec<Clip> = match self {
            Self::Voices { .. } => {
                let voices: Vec<_> = model
                    .voices(&profiles)
                    .into_iter()
                    .map(|(id, label)| json!({"id":id,"label":label}))
                    .collect();
                let mut value = json!({"model":model.id,"controls":model.controls(),"voices":voices,"missing":model.missing});
                if model.tts.backend == Backend::RemoteOpenAi {
                    value["default_voice"] = json!(model.tts.remote_voice);
                    value["server_model"] = json!(model.tts.remote_model);
                }
                return Ok(value);
            }
            Self::Generate {
                text,
                input,
                output,
                options,
                ..
            } => vec![Clip {
                text: match input {
                    Some(path) => read(path)?,
                    None => text.context("Supply --text or --input")?,
                },
                output,
                options,
            }],
            Self::Batch { input, .. } => serde_json::from_str(&read(input)?)?,
            Self::Models | Self::InstallSkill => unreachable!(),
        };
        ensure!(!clips.is_empty(), "No clips supplied");
        let mut outputs = std::collections::HashSet::new();
        let jobs = clips
            .into_iter()
            .map(|clip| {
                ensure!(
                    outputs.insert(clip.output.clone()),
                    "Duplicate output {}",
                    clip.output.display()
                );
                model.request(clip, &profiles)
            })
            .collect::<Result<Vec<_>>>()?;
        cfg.tts = model.tts;
        let started = std::time::Instant::now();
        let engine = kova_voice::engine::load_render_engine(&cfg).map_err(anyhow::Error::msg)?;
        let load_seconds = started.elapsed().as_secs_f64();
        let mut files = Vec::new();
        for (output, req) in jobs {
            let samples = Samples::default();
            let started = std::time::Instant::now();
            engine.synthesize_stream(&req, &samples, &Arc::new(AtomicBool::new(false)))?;
            let generation_seconds = started.elapsed().as_secs_f64();
            let pcm = samples.pcm.into_inner().unwrap();
            if pcm.is_empty() {
                bail!("No audio generated for {}", output.display());
            }
            let path = std::path::absolute(&output)?;
            let dir = path.parent().context("Invalid output path")?;
            std::fs::create_dir_all(dir)?;
            let tmp = tempfile::NamedTempFile::new_in(dir)?;
            write_wav_mono_f32(tmp.path(), PLAYBACK_SAMPLE_RATE, &pcm)
                .map_err(anyhow::Error::msg)?;
            tmp.persist_noclobber(&path)?;
            let duration = pcm.len() as f64 / PLAYBACK_SAMPLE_RATE as f64;
            let first = samples
                .first
                .get()
                .context("Missing first audio timestamp")?;
            files.push(json!({
                "path": path, "voice": req.voice, "duration_seconds": duration,
                "first_pcm_seconds": first.duration_since(started).as_secs_f64(),
                "generation_seconds": generation_seconds, "real_time_factor": generation_seconds / duration
            }));
        }
        Ok(
            json!({"model":model.id,"sample_rate":PLAYBACK_SAMPLE_RATE,"load_seconds":load_seconds,"files":files}),
        )
    }
}
