use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{FishS2Quant, Qwen3TtsMode, TtsBackendKind, TtsConfig};
use crate::state::ModelAssetStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCategory {
    CoreVoice,
    TtsTier1,
    TtsTier2,
    TtsTier3,
}

impl ModelCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::CoreVoice => "Core Voice (Wake / VAD / STT)",
            Self::TtsTier1 => "TTS Tier 1 · CPU-Only",
            Self::TtsTier2 => "TTS Tier 2 · Mid GPU",
            Self::TtsTier3 => "TTS Tier 3 · High GPU",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelArchive {
    /// Single file downloaded directly to `<models_dir>/<relative_path>`.
    SingleFile,
    /// `.tar.bz2` archive extracted with top-level directory stripped into `<models_dir>/<relative_path>`.
    TarBz2Strip1,
    /// Multi-file bundle where each `(filename, url)` is downloaded into `<models_dir>/`.
    MultiFile,
}

#[derive(Debug, Clone, Copy)]
pub struct ModelSourceFile {
    pub filename: &'static str,
    pub url: &'static str,
    pub github_asset_header: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub category: ModelCategory,
    /// Relative path inside `models_dir` (file or directory).
    pub rel_path: &'static str,
    /// Sentinel file inside `rel_path` (for directory archives) or `""` for single files.
    pub sentinel_file: &'static str,
    pub archive: ModelArchive,
    pub expected_bytes: u64,
    pub sources: &'static [ModelSourceFile],
}

impl ModelSpec {
    /// The Fish and Qwen entries use fixed Hugging Face revisions with exact
    /// LFS sizes. Other catalog entries can be estimates.
    pub fn pinned_size(&self) -> Option<u64> {
        (self.id.starts_with("fish_s2_") || self.id.starts_with("qwen3_"))
            .then_some(self.expected_bytes)
    }

    pub fn target_path(&self, models_dir: &Path) -> PathBuf {
        if self.rel_path.is_empty() {
            models_dir.to_path_buf()
        } else {
            models_dir.join(self.rel_path)
        }
    }

    pub fn is_installed(&self, models_dir: &Path) -> bool {
        match self.archive {
            ModelArchive::SingleFile => self.target_path(models_dir).metadata().is_ok_and(|m| {
                m.is_file() && self.pinned_size().is_none_or(|bytes| bytes == m.len())
            }),
            ModelArchive::TarBz2Strip1 => {
                let dir = self.target_path(models_dir);
                if self.sentinel_file.is_empty() {
                    dir.is_dir()
                } else {
                    dir.join(self.sentinel_file).is_file()
                }
            }
            ModelArchive::MultiFile => self
                .sources
                .iter()
                .all(|s| models_dir.join(s.filename).is_file()),
        }
    }

    pub fn installed_bytes(&self, models_dir: &Path) -> Option<u64> {
        if !self.is_installed(models_dir) {
            return None;
        }
        match self.archive {
            ModelArchive::SingleFile => fs::metadata(self.target_path(models_dir))
                .ok()
                .map(|m| m.len()),
            ModelArchive::TarBz2Strip1 => Some(dir_size(&self.target_path(models_dir))),
            ModelArchive::MultiFile => Some(
                self.sources
                    .iter()
                    .filter_map(|s| fs::metadata(models_dir.join(s.filename)).ok().map(|m| m.len()))
                    .sum(),
            ),
        }
    }

    pub fn status(&self, models_dir: &Path) -> ModelAssetStatus {
        let size_bytes = self.installed_bytes(models_dir);
        ModelAssetStatus {
            id: self.id.to_string(),
            label: self.label.to_string(),
            description: self.description.to_string(),
            category: self.category,
            path: self.target_path(models_dir),
            installed: size_bytes.is_some(),
            size_bytes,
            expected_bytes: self.expected_bytes,
        }
    }
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    total = total.saturating_add(meta.len());
                } else if meta.is_dir() {
                    total = total.saturating_add(dir_size(&p));
                }
            }
        }
    }
    total
}

/// Complete catalog of downloadable weights managed directly inside Kova.
pub const MODEL_CATALOG: &[ModelSpec] = &[
    // --- Core Voice Pipeline ---
    ModelSpec {
        id: "kws",
        label: "Sherpa KWS (Custom Wake Word)",
        description: "CPU keyword spotter for custom wake & stop phrases.",
        category: ModelCategory::CoreVoice,
        rel_path: "kws",
        sentinel_file: "tokens.txt",
        archive: ModelArchive::TarBz2Strip1,
        expected_bytes: 19_000_000,
        sources: &[ModelSourceFile {
            filename: "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2",
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/kws-models/sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01.tar.bz2",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "silero_vad",
        label: "Silero VAD",
        description: "CPU voice activity detection for speech segmentation.",
        category: ModelCategory::CoreVoice,
        rel_path: "silero_vad.onnx",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 2_327_524,
        sources: &[ModelSourceFile {
            filename: "silero_vad.onnx",
            url: "https://raw.githubusercontent.com/snakers4/silero-vad/57053ec6ef95ab4704d380e3ff5b98c2f093586c/src/silero_vad/data/silero_vad.onnx",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "parakeet_stt",
        label: "Parakeet TDT 0.6B STT (INT8)",
        description: "Fast offline CPU speech-to-text transcription.",
        category: ModelCategory::CoreVoice,
        rel_path: "parakeet",
        sentinel_file: "encoder.int8.onnx",
        archive: ModelArchive::TarBz2Strip1,
        expected_bytes: 465_000_000,
        sources: &[ModelSourceFile {
            filename: "sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2",
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "wespeaker",
        label: "Voiceprint Filter (WeSpeaker)",
        description: "CPU speaker-embedding model used by Assistant Mode -> Voiceprint Filter.",
        category: ModelCategory::CoreVoice,
        rel_path: "wespeaker_en_voxceleb_resnet34_LM.onnx",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 26_600_000,
        sources: &[ModelSourceFile {
            filename: "wespeaker_en_voxceleb_resnet34_LM.onnx",
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/wespeaker_en_voxceleb_resnet34_LM.onnx",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "openwakeword",
        label: "OpenWakeWord (Hey Jarvis ONNX)",
        description: "Optional ONNX wake-word classifier bundle.",
        category: ModelCategory::CoreVoice,
        rel_path: "",
        sentinel_file: "",
        archive: ModelArchive::MultiFile,
        expected_bytes: 14_500_000,
        sources: &[
            ModelSourceFile {
                filename: "melspectrogram.onnx",
                url: "https://api.github.com/repos/dscripka/openWakeWord/releases/assets/129656233",
                github_asset_header: true,
            },
            ModelSourceFile {
                filename: "embedding_model.onnx",
                url: "https://api.github.com/repos/dscripka/openWakeWord/releases/assets/129656245",
                github_asset_header: true,
            },
            ModelSourceFile {
                filename: "hey_jarvis_v0.1.onnx",
                url: "https://api.github.com/repos/dscripka/openWakeWord/releases/assets/129656242",
                github_asset_header: true,
            },
        ],
    },
    // --- TTS Tier 1: CPU-Only ---
    ModelSpec {
        id: "kokoro",
        label: "Kokoro-82M v1.0 (INT8 CPU)",
        description: "Natural CPU-only TTS with 50+ voices and 0 MB VRAM.",
        category: ModelCategory::TtsTier1,
        rel_path: "kokoro",
        sentinel_file: "model.int8.onnx",
        archive: ModelArchive::TarBz2Strip1,
        expected_bytes: 132_353_410,
        sources: &[ModelSourceFile {
            filename: "kokoro-int8-multi-lang-v1_0.tar.bz2",
            url: "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/kokoro-int8-multi-lang-v1_0.tar.bz2",
            github_asset_header: false,
        }],
    },
    // --- TTS Tier 2: Mid GPU ---
    ModelSpec {
        id: "snac",
        label: "SNAC 24 kHz Audio Decoder",
        description: "Shared neural audio codec used by Orpheus 3B and Maya1 3B.",
        category: ModelCategory::TtsTier2,
        rel_path: "snac.onnx",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 80_200_000,
        sources: &[ModelSourceFile {
            filename: "snac.onnx",
            url: "https://huggingface.co/onnx-community/snac_24khz-ONNX/resolve/f317cdff7efb7b2a63148c9e68bbb0320fe629a1/onnx/decoder_model.onnx",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "orpheus",
        label: "Orpheus 3B (Q4_K_M GGUF)",
        description: "Mid-tier Vulkan GPU expressive TTS (~2.5 GB VRAM, 8 voices).",
        category: ModelCategory::TtsTier2,
        rel_path: "orpheus-3b-q4_k_m.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 2_019_000_000,
        sources: &[ModelSourceFile {
            filename: "orpheus-3b-q4_k_m.gguf",
            url: "https://huggingface.co/unsloth/orpheus-3b-0.1-ft-GGUF/resolve/e2b00302c46af8205f521f60016600aa25a068e6/orpheus-3b-0.1-ft-Q4_K_M.gguf",
            github_asset_header: false,
        }],
    },
    // --- TTS Tier 3: High GPU ---
    ModelSpec {
        id: "maya1_q8",
        label: "Maya1 3B (Q8_0 GGUF)",
        description: "High-precision Vulkan GPU TTS with natural-language voice design & 20+ emotion tags (~3.8 GB VRAM).",
        category: ModelCategory::TtsTier3,
        rel_path: "maya1-q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 3_516_496_288,
        sources: &[ModelSourceFile {
            filename: "maya1-q8_0.gguf",
            url: "https://huggingface.co/Mungert/maya1-GGUF/resolve/main/maya1-q8_0.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "qwen3_tokenizer_q8",
        label: "Qwen3-TTS 12Hz Codec (Q8_0)",
        description: "Shared 12Hz neural audio codec required by all Qwen3-TTS 1.7B modes.",
        category: ModelCategory::TtsTier3,
        rel_path: "qwen3-tts/qwen-tokenizer-12hz-Q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 291_150_624,
        sources: &[ModelSourceFile {
            filename: "qwen3-tts/qwen-tokenizer-12hz-Q8_0.gguf",
            url: "https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/b7ee2e8c7459c3bea99da23e3d178125a7d1713c/qwen-tokenizer-12hz-Q8_0.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "qwen3_base_q8",
        label: "Qwen3-TTS 1.7B Base · Cloning (Q8_0)",
        description: "Zero-shot 3s voice cloning + #1 streaming TTFA on Vulkan GPU (~2.6 GB VRAM).",
        category: ModelCategory::TtsTier3,
        rel_path: "qwen3-tts/qwen-talker-1.7b-base-Q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 2_079_448_256,
        sources: &[ModelSourceFile {
            filename: "qwen3-tts/qwen-talker-1.7b-base-Q8_0.gguf",
            url: "https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/b7ee2e8c7459c3bea99da23e3d178125a7d1713c/qwen-talker-1.7b-base-Q8_0.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "qwen3_customvoice_q8",
        label: "Qwen3-TTS 1.7B CustomVoice (Q8_0)",
        description: "Built-in speakers (Vivian, Serena, Ryan, Aiden, etc.) with Vulkan streaming.",
        category: ModelCategory::TtsTier3,
        rel_path: "qwen3-tts/qwen-talker-1.7b-customvoice-Q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 2_042_834_304,
        sources: &[ModelSourceFile {
            filename: "qwen3-tts/qwen-talker-1.7b-customvoice-Q8_0.gguf",
            url: "https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/b7ee2e8c7459c3bea99da23e3d178125a7d1713c/qwen-talker-1.7b-customvoice-Q8_0.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "qwen3_voicedesign_q8",
        label: "Qwen3-TTS 1.7B VoiceDesign (Q8_0)",
        description: "Describe any target voice style in plain text with Vulkan streaming.",
        category: ModelCategory::TtsTier3,
        rel_path: "qwen3-tts/qwen-talker-1.7b-voicedesign-Q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 2_042_833_824,
        sources: &[ModelSourceFile {
            filename: "qwen3-tts/qwen-talker-1.7b-voicedesign-Q8_0.gguf",
            url: "https://huggingface.co/Serveurperso/Qwen3-TTS-GGUF/resolve/b7ee2e8c7459c3bea99da23e3d178125a7d1713c/qwen-talker-1.7b-voicedesign-Q8_0.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "fish_s2_tokenizer",
        label: "Fish Audio S2 Pro Tokenizer",
        description: "Tokenizer required by all Fish Audio S2 Pro quantizations.",
        category: ModelCategory::TtsTier3,
        rel_path: "fish-s2/tokenizer.json",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 12_217_872,
        sources: &[ModelSourceFile {
            filename: "fish-s2/tokenizer.json",
            url: "https://huggingface.co/rodrigomt/s2-pro-gguf/resolve/a7320690b5585b03b20ed6484b55926f3015f48d/tokenizer.json",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "fish_s2_q8_0",
        label: "Fish Audio S2 Pro (Q8_0 · 5.6 GB)",
        description: "Flagship 4.6B Dual-AR realism + zero-shot voice cloning, near-lossless Q8_0 (~6+ GB VRAM).",
        category: ModelCategory::TtsTier3,
        rel_path: "fish-s2/s2-pro-q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 5_630_037_088,
        sources: &[ModelSourceFile {
            filename: "fish-s2/s2-pro-q8_0.gguf",
            url: "https://huggingface.co/rodrigomt/s2-pro-gguf/resolve/a7320690b5585b03b20ed6484b55926f3015f48d/s2-pro-q8_0.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "fish_s2_q6_k",
        label: "Fish Audio S2 Pro (Q6_K · 4.5 GB)",
        description: "Flagship 4.6B Dual-AR realism + cloning, balanced Q6_K (~5–6 GB VRAM).",
        category: ModelCategory::TtsTier3,
        rel_path: "fish-s2/s2-pro-q6_k.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 4_525_266_528,
        sources: &[ModelSourceFile {
            filename: "fish-s2/s2-pro-q6_k.gguf",
            url: "https://huggingface.co/rodrigomt/s2-pro-gguf/resolve/a7320690b5585b03b20ed6484b55926f3015f48d/s2-pro-q6_k.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "fish_s2_q5_k_m",
        label: "Fish Audio S2 Pro (Q5_K_M · 4.0 GB)",
        description: "Flagship 4.6B Dual-AR realism + cloning, compact Q5_K_M (~4.5–5 GB VRAM).",
        category: ModelCategory::TtsTier3,
        rel_path: "fish-s2/s2-pro-q5_k_m.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 4_031_183_968,
        sources: &[ModelSourceFile {
            filename: "fish-s2/s2-pro-q5_k_m.gguf",
            url: "https://huggingface.co/rodrigomt/s2-pro-gguf/resolve/a7320690b5585b03b20ed6484b55926f3015f48d/s2-pro-q5_k_m.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "fish_s2_q4_k_m",
        label: "Fish Audio S2 Pro (Q4_K_M · 3.6 GB)",
        description: "Flagship 4.6B Dual-AR realism + cloning, smallest recommended quant (~4 GB VRAM).",
        category: ModelCategory::TtsTier3,
        rel_path: "fish-s2/s2-pro-q4_k_m.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 3_566_165_088,
        sources: &[ModelSourceFile {
            filename: "fish-s2/s2-pro-q4_k_m.gguf",
            url: "https://huggingface.co/rodrigomt/s2-pro-gguf/resolve/a7320690b5585b03b20ed6484b55926f3015f48d/s2-pro-q4_k_m.gguf",
            github_asset_header: false,
        }],
    },
];

pub fn find_model_spec(id: &str) -> Option<&'static ModelSpec> {
    MODEL_CATALOG.iter().find(|m| m.id == id)
}

pub fn inspect_model_catalog(models_dir: &Path) -> Vec<ModelAssetStatus> {
    MODEL_CATALOG.iter().map(|m| m.status(models_dir)).collect()
}

/// Returns the model IDs required for the currently configured TTS backend, mode, and quant.
pub fn required_model_ids_for_tts(tts: &TtsConfig) -> Vec<&'static str> {
    match tts.backend {
        TtsBackendKind::Kokoro => vec!["kokoro"],
        TtsBackendKind::Orpheus => vec!["snac", "orpheus"],
        TtsBackendKind::Maya1 => vec!["snac", "maya1_q8"],
        TtsBackendKind::Qwen3Tts => {
            let talker = match tts.qwen3_mode {
                Qwen3TtsMode::Base => "qwen3_base_q8",
                Qwen3TtsMode::CustomVoice => "qwen3_customvoice_q8",
                Qwen3TtsMode::VoiceDesign => "qwen3_voicedesign_q8",
            };
            vec!["qwen3_tokenizer_q8", talker]
        }
        TtsBackendKind::FishS2 => {
            let gguf = match tts.fish_quant {
                FishS2Quant::Q4KM => "fish_s2_q4_k_m",
                FishS2Quant::Q5KM => "fish_s2_q5_k_m",
                FishS2Quant::Q6K => "fish_s2_q6_k",
                FishS2Quant::Q8_0 => "fish_s2_q8_0",
            };
            vec!["fish_s2_tokenizer", gguf]
        }
        TtsBackendKind::RemoteOpenAi => Vec::new(),
    }
}

pub fn missing_model_ids_for_tts(tts: &TtsConfig, models_dir: &Path) -> Vec<&'static str> {
    required_model_ids_for_tts(tts)
        .into_iter()
        .filter(|id| {
            find_model_spec(id)
                .map(|spec| !spec.is_installed(models_dir))
                .unwrap_or(false)
        })
        .collect()
}
