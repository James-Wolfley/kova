use std::path::PathBuf;

/// Per-user platform paths for Kova, with env-var overrides for isolated testing.
#[derive(Debug, Clone)]
pub struct KovaPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
}

impl KovaPaths {
    pub fn resolve() -> Self {
        let config_dir = std::env::var_os("KOVA_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::config_dir()
                    .unwrap_or_else(|| PathBuf::from(".config"))
                    .join("kova")
            });
        let data_dir = std::env::var_os("KOVA_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .unwrap_or_else(|| PathBuf::from(".local/share"))
                    .join("kova")
            });
        let state_dir = std::env::var_os("KOVA_STATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs::state_dir()
                    .or_else(dirs::data_local_dir)
                    .unwrap_or_else(|| PathBuf::from(".local/state"))
                    .join("kova")
            });
        let runtime_dir = std::env::var_os("KOVA_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                #[cfg(windows)]
                { data_dir.join("runtime") }
                #[cfg(not(windows))]
                dirs::runtime_dir()
                    .unwrap_or_else(|| std::env::temp_dir())
                    .join("kova")
            });
        Self {
            config_dir,
            data_dir,
            state_dir,
            runtime_dir,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn models_dir(&self) -> PathBuf {
        self.data_dir.join("models")
    }

    pub fn voices_dir(&self) -> PathBuf {
        self.data_dir.join("voices")
    }

    pub fn engines_bin_dir(&self) -> PathBuf {
        self.data_dir.join("bin")
    }

    pub fn default_brain_project_dir(&self) -> PathBuf {
        self.data_dir.join("assistant")
    }

    pub fn tokens_dir(&self) -> PathBuf {
        self.state_dir.join("tokens")
    }

    pub fn token_file(&self, connection_id: &str) -> PathBuf {
        let safe: String = connection_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.tokens_dir().join(format!("{safe}.token"))
    }

    pub fn control_socket(&self) -> PathBuf {
        self.runtime_dir.join("control.sock")
    }

    pub fn voiceprint_file(&self) -> PathBuf {
        self.state_dir.join("voiceprint.json")
    }

    pub fn aec_config_file(&self) -> PathBuf {
        self.state_dir.join("aec.conf")
    }

    pub fn pending_handoff_file(&self) -> PathBuf {
        self.state_dir.join("pending_handoff.json")
    }

    pub fn chat_log(&self) -> PathBuf {
        self.state_dir.join("chat.jsonl")
    }

    pub fn media_cache_dir(&self) -> PathBuf {
        self.state_dir.join("media")
    }

    pub fn default_dataset_dir(&self) -> PathBuf {
        self.data_dir.join("datasets")
    }
}
