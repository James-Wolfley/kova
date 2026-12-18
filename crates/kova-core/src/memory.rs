use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MemoryPolicy {
    pub enabled: bool,
    pub housekeeping: bool,
    pub turns: usize,
    pub quiet_seconds: u64,
    pub before_compaction: bool,
}

impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            housekeeping: false,
            turns: 8,
            quiet_seconds: 60,
            before_compaction: true,
        }
    }
}

impl MemoryPolicy {
    pub fn validate(self) -> Result<(), &'static str> {
        if self.housekeeping && !self.enabled {
            return Err("Enable working memory before enabling housekeeping.");
        }
        if !(1..=100).contains(&self.turns) {
            return Err("Choose 1–100 turns.");
        }
        if !(10..=3600).contains(&self.quiet_seconds) {
            return Err("Choose 10–3,600 quiet seconds.");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryLimits {
    pub entries: usize,
    pub key_chars: usize,
    pub value_chars: usize,
    pub revisions: usize,
}

impl Default for MemoryLimits {
    fn default() -> Self {
        Self {
            entries: 16,
            key_chars: 64,
            value_chars: 200,
            revisions: 1000,
        }
    }
}

impl MemoryLimits {
    pub fn capacity(self) -> usize {
        (self.key_chars + self.value_chars) * self.entries
    }

    pub fn validate(self) -> Result<(), &'static str> {
        if !(1..=128).contains(&self.entries) {
            return Err("Choose 1–128 entries.");
        }
        if !(1..=128).contains(&self.key_chars) {
            return Err("Choose 1–128 characters per key.");
        }
        if !(1..=2000).contains(&self.value_chars) {
            return Err("Choose 1–2,000 characters per value.");
        }
        if !(1..=100_000).contains(&self.revisions) {
            return Err("Choose 1–100,000 revisions.");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MemoryAction {
    Policy {
        policy: MemoryPolicy,
    },
    Configure {
        limits: MemoryLimits,
    },
    Set {
        key: String,
        value: String,
        reason: String,
    },
    Remove {
        key: String,
        reason: String,
    },
    Restore {
        revision: i64,
        reason: String,
    },
    History {
        #[serde(default)]
        query: String,
        key: Option<String>,
        limit: Option<usize>,
        before: Option<i64>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryRevision {
    pub id: i64,
    pub timestamp_ms: u64,
    pub key: String,
    pub previous: Option<String>,
    pub value: Option<String>,
    pub reason: String,
    pub source: String,
    pub session_id: Option<String>,
    pub restored_from: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct MemoryView {
    #[serde(default)]
    pub policy: MemoryPolicy,
    pub limits: MemoryLimits,
    pub entries: BTreeMap<String, String>,
    pub history: Vec<MemoryRevision>,
    pub more: bool,
    pub sync_error: Option<String>,
}
