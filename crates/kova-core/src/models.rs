use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{TtsBackendKind, TtsConfig};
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
    /// Estimated installed size after extraction, in bytes.
    pub extracted_bytes: u64,
    pub sources: &'static [ModelSourceFile],
}

impl ModelSpec {
    pub fn target_path(&self, models_dir: &Path) -> PathBuf {
        if self.rel_path.is_empty() {
            models_dir.to_path_buf()
        } else {
            models_dir.join(self.rel_path)
        }
    }

    pub fn is_installed(&self, models_dir: &Path) -> bool {
        match self.archive {
            ModelArchive::SingleFile => self.target_path(models_dir).is_file(),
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
        expected_bytes: 17_626_723,
        extracted_bytes: 20_126_636,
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
        extracted_bytes: 2_327_524,
        sources: &[ModelSourceFile {
            filename: "silero_vad.onnx",
            url: "https://raw.githubusercontent.com/snakers4/silero-vad/57053ec6ef95ab4704d380e3ff5b98c2f093586c/src/silero_vad/data/silero_vad.onnx",
            github_asset_header: false,
        }],
    },
    // Official Hex v3.9.1 artifact: NVIDIA Parakeet Unified English 0.6B
    // (nvidia/parakeet-unified-en-0.6b), GGUF/Q8_0 by handy-computer.
    // License: NVIDIA Open Model License
    // https://www.nvidia.com/en-us/agreements/enterprise-software/nvidia-open-model-license/
    ModelSpec {
        id: "parakeet_unified_en",
        label: "Parakeet Unified English",
        description: "NVIDIA Parakeet Unified English 0.6B Q8, transcribe.cpp on Vulkan or CPU.",
        category: ModelCategory::CoreVoice,
        rel_path: "parakeet-unified-en-0.6b-Q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 731_357_568,
        extracted_bytes: 731_357_568,
        sources: &[ModelSourceFile {
            filename: "parakeet-unified-en-0.6b-Q8_0.gguf",
            url: "https://huggingface.co/handy-computer/parakeet-unified-en-0.6b-gguf/resolve/7e948f21b7bdbac698d3318db9d350f1096f3b6c/parakeet-unified-en-0.6b-Q8_0.gguf",
            github_asset_header: false,
        }],
    },
    // Official Hex v3.9.1 artifact: NVIDIA Nemotron 3.5 ASR Streaming 0.6B
    // (nvidia/nemotron-3.5-asr-streaming-0.6b), GGUF/Q8_0 by handy-computer.
    // License: Open Model Development Weight License 1.1 (OpenMDW-1.1)
    // https://openmdw.ai/license/1-1/
    ModelSpec {
        id: "nemotron_3_5_asr",
        label: "Nemotron 3.5 ASR",
        description: "NVIDIA Nemotron 3.5 ASR Streaming 0.6B Q8, transcribe.cpp on Vulkan or CPU.",
        category: ModelCategory::CoreVoice,
        rel_path: "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 751_094_240,
        extracted_bytes: 751_094_240,
        sources: &[ModelSourceFile {
            filename: "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
            url: "https://huggingface.co/handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf/resolve/53ce288f69326b415aeef030cfcb02a08a8096dd/nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "parakeet_v2",
        label: "Parakeet v2 · English",
        description: "NVIDIA Parakeet TDT 0.6B Q8, transcribe.cpp on Vulkan or CPU.",
        category: ModelCategory::CoreVoice,
        rel_path: "parakeet-tdt-0.6b-v2-Q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 729_574_912,
        extracted_bytes: 729_574_912,
        sources: &[ModelSourceFile {
            filename: "parakeet-tdt-0.6b-v2-Q8_0.gguf",
            url: "https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v2-gguf/resolve/58239cf6d0ecb0af921e7936c1e5e0a8dba91dbb/parakeet-tdt-0.6b-v2-Q8_0.gguf",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "parakeet_v3",
        label: "Parakeet v3",
        description: "Alternate NVIDIA Parakeet TDT 0.6B Q8, transcribe.cpp on Vulkan or CPU.",
        category: ModelCategory::CoreVoice,
        rel_path: "parakeet-tdt-0.6b-v3-Q8_0.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 739_508_576,
        extracted_bytes: 739_508_576,
        sources: &[ModelSourceFile {
            filename: "parakeet-tdt-0.6b-v3-Q8_0.gguf",
            url: "https://huggingface.co/handy-computer/parakeet-tdt-0.6b-v3-gguf/resolve/d8d8c32cb2017c57e5307767343e97870f8a7f53/parakeet-tdt-0.6b-v3-Q8_0.gguf",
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
        expected_bytes: 482_440_461,
        extracted_bytes: 661_532_833,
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
        extracted_bytes: 26_600_000,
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
        extracted_bytes: 14_500_000,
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
        extracted_bytes: 189_884_007,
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
        description: "Neural audio codec used by Orpheus 3B.",
        category: ModelCategory::TtsTier2,
        rel_path: "snac.onnx",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 80_200_000,
        extracted_bytes: 80_200_000,
        sources: &[ModelSourceFile {
            filename: "snac.onnx",
            url: "https://huggingface.co/onnx-community/snac_24khz-ONNX/resolve/f317cdff7efb7b2a63148c9e68bbb0320fe629a1/onnx/decoder_model.onnx",
            github_asset_header: false,
        }],
    },
    ModelSpec {
        id: "orpheus",
        label: "Orpheus 3B (Q4_K_M GGUF)",
        description: "Eight expressive voices with sounds like laughter and sighs.",
        category: ModelCategory::TtsTier2,
        rel_path: "orpheus-3b-q4_k_m.gguf",
        sentinel_file: "",
        archive: ModelArchive::SingleFile,
        expected_bytes: 2_019_000_000,
        extracted_bytes: 2_019_000_000,
        sources: &[ModelSourceFile {
            filename: "orpheus-3b-q4_k_m.gguf",
            url: "https://huggingface.co/unsloth/orpheus-3b-0.1-ft-GGUF/resolve/e2b00302c46af8205f521f60016600aa25a068e6/orpheus-3b-0.1-ft-Q4_K_M.gguf",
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

/// Returns the model IDs required for the currently configured TTS backend.
pub fn required_model_ids_for_tts(tts: &TtsConfig) -> Vec<&'static str> {
    match tts.backend {
        TtsBackendKind::Kokoro => vec!["kokoro"],
        TtsBackendKind::Orpheus => vec!["snac", "orpheus"],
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SttModel;

    #[test]
    fn every_stt_model_has_a_catalog_entry() {
        for model in SttModel::ALL {
            let spec = find_model_spec(model.id())
                .unwrap_or_else(|| panic!("missing catalog entry for {}", model.id()));
            assert_eq!(spec.id, model.id());
            if model != SttModel::Sherpa {
                assert!(matches!(spec.archive, ModelArchive::SingleFile));
                assert_eq!(spec.sources[0].filename, spec.rel_path);
                assert!(spec.sources[0].url.ends_with(spec.rel_path));
            }
        }
    }
}
