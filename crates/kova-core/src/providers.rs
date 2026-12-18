//! Private request/reply only. Provider data never enters config or snapshots.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub connection_id: String,
    pub directory: String,
}

impl Target {
    pub fn selected(config: &crate::KovaConfig) -> Option<Self> {
        let brain = &config.brain;
        let id = brain.connection_id.as_ref()?;
        // Paired Linux servers use POSIX paths even when the panel runs on Windows.
        let absolute = brain.project_dir.is_absolute() || brain.project_dir.to_str()?.starts_with('/');
        (absolute && !id.trim().is_empty()).then_some(Self {
            connection_id: id.clone(),
            directory: brain.project_dir.to_str()?.into(),
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Action {
    Discover,
    ReloadAccounts,
    Connect {
        integration: String,
        method: Login,
        answer: serde_json::Map<String, Value>,
    },
    Status(Attempt),
    Cancel(Attempt),
    Complete {
        attempt: Attempt,
        code: String,
    },
    Activate(String),
    Rename {
        id: String,
        label: String,
    },
    Remove(String),
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Login {
    Key(String),
    External(String),
    OAuth(String),
    Command(String),
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attempt {
    pub integration: String,
    pub id: String,
    pub command: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Reply {
    Catalog(Catalog),
    Started {
        attempt: Attempt,
        browser: Option<Browser>,
    },
    Pending {
        prompt: Option<DevicePrompt>,
    },
    Submitted,
    Cancelled,
    Changed,
    Failed,
    Expired,
}

// Neither Debug nor the generic IPC notice path may reveal keys, answers or auth URLs.
macro_rules! redact {
    ($t:ty) => {
        impl std::fmt::Debug for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Provider [redacted]")
            }
        }
    };
}
redact!(Action);
redact!(Reply);

#[derive(Clone, Serialize, Deserialize)]
pub struct Browser {
    pub url: String,
    pub instructions: String,
    pub mode: String,
    #[serde(default)]
    pub paste: bool,
    pub notice: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DevicePrompt {
    pub url: String,
    pub code: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub integrations: Vec<Integration>,
    pub providers: Vec<Provider>,
    pub accounts: Option<Vec<Account>>,
}

// Allowlist only. In particular omit Credential.Entry.value and Provider.Info.headers.
#[derive(Clone, Serialize, Deserialize)]
pub struct Provider {
    pub name: String,
    #[serde(rename = "integrationID")]
    pub integration: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    #[serde(rename = "integrationID")]
    pub integration: String,
    pub label: String,
    pub active: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Integration {
    pub id: String,
    pub name: String,
    pub methods: Vec<Method>,
    #[serde(default)]
    pub connections: Vec<Connection>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Connection {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: Option<String>,
    pub label: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Method {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: Option<String>,
    pub label: Option<String>,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub form: Vec<Field>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Field {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub options: Vec<Choice>,
    #[serde(default)]
    pub when: Vec<Condition>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    pub value: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Condition {
    pub key: String,
    pub op: String,
    pub value: Value,
}
