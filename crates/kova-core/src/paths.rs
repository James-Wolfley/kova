use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Locations {
    pub bin: PathBuf,
    pub settings: PathBuf,
    pub chat: PathBuf,
}

impl Locations {
    pub fn defaults() -> Self {
        let paths = KovaPaths::platform();
        Self {
            #[cfg(not(windows))]
            bin: dirs::home_dir().unwrap_or_default().join(".local/bin"),
            #[cfg(windows)]
            bin: if Self::isolated() {
                paths.data_dir.join("app")
            } else {
                dirs::data_local_dir().unwrap_or_default().join("Programs/Kova")
            },
            settings: paths.config_dir,
            chat: paths.state_dir,
        }
    }
    pub fn isolated() -> bool {
        ["CONFIG", "DATA", "STATE", "RUNTIME"]
            .iter()
            .any(|key| std::env::var_os(format!("KOVA_{key}_DIR")).is_some())
    }
    pub fn file() -> PathBuf {
        KovaPaths::platform().state_dir.join("locations.json")
    }
    pub fn installed() -> Self {
        std::fs::read(Self::file())
            .ok()
            .and_then(|raw| serde_json::from_slice::<Self>(&raw).ok())
            .filter(|l| l.bin.is_absolute() && l.settings.is_absolute() && l.chat.is_absolute())
            .unwrap_or_else(Self::defaults)
    }
}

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
        if let Some(paths) = Self::portable_paths().filter(|p| p.is_portable()) {
            return paths;
        }
        let mut paths = Self::platform();
        if std::env::var_os("KOVA_CONFIG_DIR").is_none()
            || (cfg!(windows) && std::env::var_os("KOVA_STATE_DIR").is_some()
                && std::env::var_os("KOVA_USE_LOCATIONS").as_deref() == Some("1".as_ref()))
        {
            paths.config_dir = Locations::installed().settings;
        }
        paths
    }

    pub fn portable_paths() -> Option<Self> {
        #[cfg(windows)]
        if let Some(source) = std::env::var_os("KOVA_SETUP_SOURCE") {
            return Some(Self::beside(std::path::Path::new(&source).parent()?));
        }
        let exe = std::env::current_exe().ok()?;
        Self::for_executable(&exe)
    }

    pub fn for_executable(exe: &std::path::Path) -> Option<Self> {
        let parent = exe.parent()?;
        #[cfg(windows)]
        if parent.file_name()?.eq_ignore_ascii_case("app")
            && parent.parent()?.file_name()?.eq_ignore_ascii_case("KovaData")
        {
            return Some(Self::beside(parent.parent()?.parent()?));
        }
        Some(Self::beside(parent))
    }

    pub fn beside(parent: &std::path::Path) -> Self {
        let root = parent.join("KovaData");
        Self {
            config_dir: root.join("settings"),
            data_dir: root.join("data"),
            state_dir: root.join("state"),
            runtime_dir: root.join("run"),
        }
    }

    pub fn is_portable(&self) -> bool {
        self.data_dir.parent().is_some_and(|p| {
            p.ends_with("KovaData")
                && std::fs::read(p.join("portable")).is_ok_and(|s| s == b"Kova v1\n")
        })
    }

    pub fn platform() -> Self {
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
        if self.state_dir == Self::platform().state_dir {
            return Locations::installed().chat.join("chat.jsonl");
        }
        self.state_dir.join("chat.jsonl")
    }

    pub fn media_cache_dir(&self) -> PathBuf {
        self.state_dir.join("media")
    }

    pub fn default_dataset_dir(&self) -> PathBuf {
        self.data_dir.join("datasets")
    }
}
