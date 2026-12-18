use anyhow::{Result, bail, ensure};
use kova_core::memory::{MemoryAction, MemoryLimits, MemoryPolicy, MemoryRevision, MemoryView};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// One local notebook. OpenCode entries are a projection, never the source of truth.
pub struct Notebook {
    db: Connection,
    pub synced: Option<(String, String)>,
    pub sync_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(key: &str, value: &str) -> MemoryAction {
        MemoryAction::Set {
            key: key.into(),
            value: value.into(),
            reason: "Temporary decision".into(),
        }
    }

    #[test]
    fn legacy_notebook_survives_policy_changes_and_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("policy.db");
        let mut book = Notebook::open(&file)?;
        let limits = MemoryLimits {
            entries: 2,
            ..Default::default()
        };
        book.configure(limits)?;
        book.edit(set("a", "first"), "panel", None, 1)?;
        let projection = book.projection()?;
        book.db.execute("DROP TABLE memory_policy", [])?;
        drop(book);

        let mut book = Notebook::open(&file)?;
        assert_eq!(book.policy()?, MemoryPolicy::default());
        let mut legacy = serde_json::to_value(book.view("", None, None, 10)?)?;
        legacy.as_object_mut().unwrap().remove("policy");
        assert_eq!(
            serde_json::from_value::<MemoryView>(legacy)?.policy,
            MemoryPolicy::default()
        );
        assert!(
            book.apply_housekeeping(vec![set("a", "new")], "ses", 2)
                .is_err()
        );
        let disabled = MemoryPolicy {
            enabled: false,
            ..Default::default()
        };
        book.synced = Some(("project".into(), "session".into()));
        book.set_policy(disabled)?;
        assert!(book.synced.is_none());
        drop(book);

        let mut book = Notebook::open(&file)?;
        assert!(book.projection()?.is_empty());
        assert!(
            book.apply_housekeeping(vec![set("a", "new")], "ses", 3)
                .is_err()
        );
        let view = book.view("", None, None, 10)?;
        assert_eq!(view.policy, disabled);
        assert_eq!(view.limits, limits);
        assert_eq!(view.entries["a"], "first");
        assert_eq!(view.history.len(), 1);
        book.set_policy(MemoryPolicy::default())?;
        assert_eq!(book.projection()?, projection);
        Ok(())
    }

    #[test]
    fn invalid_policy_leaves_saved_settings_unchanged() -> Result<()> {
        let mut book = Notebook::open(Path::new(":memory:"))?;
        let valid = MemoryPolicy {
            housekeeping: true,
            turns: 100,
            quiet_seconds: 10,
            ..Default::default()
        };
        book.set_policy(valid)?;
        for invalid in [
            MemoryPolicy {
                enabled: false,
                ..valid
            },
            MemoryPolicy { turns: 0, ..valid },
            MemoryPolicy {
                turns: 101,
                ..valid
            },
            MemoryPolicy {
                quiet_seconds: 9,
                ..valid
            },
            MemoryPolicy {
                quiet_seconds: 3601,
                ..valid
            },
        ] {
            assert!(book.set_policy(invalid).is_err());
            assert_eq!(book.policy()?, valid);
        }
        Ok(())
    }

    #[test]
    fn housekeeping_rolls_back_edits_and_history_trimming() -> Result<()> {
        let mut book = Notebook::open(Path::new(":memory:"))?;
        book.configure(MemoryLimits {
            entries: 1,
            revisions: 1,
            ..Default::default()
        })?;
        book.set_policy(MemoryPolicy {
            housekeeping: true,
            ..Default::default()
        })?;
        book.edit(set("a", "old"), "panel", None, 1)?;
        book.synced = Some(("project".into(), "session".into()));
        for invalid in [
            set("b", "full"),
            set("b", &"x".repeat(201)),
            MemoryAction::Remove {
                key: "a".into(),
                reason: "duplicate".into(),
            },
            MemoryAction::Restore {
                revision: 2,
                reason: "unsupported".into(),
            },
            MemoryAction::Policy {
                policy: MemoryPolicy::default(),
            },
        ] {
            assert!(
                book.apply_housekeeping(vec![set("a", "new"), invalid], "ses", 2)
                    .is_err()
            );
            let view = book.view("", None, None, 10)?;
            assert_eq!(view.entries["a"], "old");
            assert_eq!(view.history.len(), 1);
            assert_eq!(view.history[0].id, 1);
            assert!(book.synced.is_some());
        }
        Ok(())
    }

    #[test]
    fn housekeeping_counts_changes_and_records_restorable_deletions() -> Result<()> {
        let mut book = Notebook::open(Path::new(":memory:"))?;
        book.set_policy(MemoryPolicy {
            housekeeping: true,
            ..Default::default()
        })?;
        book.edit(set("a", "old"), "panel", None, 1)?;
        book.edit(set("b", "same"), "panel", None, 2)?;
        book.synced = Some(("project".into(), "session".into()));
        let actions = vec![
            MemoryAction::Remove {
                key: "a".into(),
                reason: "resolved".into(),
            },
            set("b", "same"),
            set("c", "new"),
        ];
        assert_eq!(book.apply_housekeeping(actions, "ses", 3)?, 2);
        assert!(book.synced.is_none());
        let view = book.view("", None, None, 10)?;
        assert_eq!(view.history.len(), 4);
        assert_eq!(view.entries["c"], "new");
        assert!(!view.entries.contains_key("a"));
        for revision in &view.history[..2] {
            assert_eq!(revision.source, "housekeeping");
            assert_eq!(revision.session_id.as_deref(), Some("ses"));
            assert_eq!(revision.timestamp_ms, 3);
        }
        book.edit(
            MemoryAction::Restore {
                revision: view.history[1].id,
                reason: "reopened".into(),
            },
            "panel",
            None,
            4,
        )?;
        assert_eq!(book.entries()?["a"], "old");
        Ok(())
    }

    #[test]
    fn full_notebook_allows_replacement_but_never_truncates_or_evicts() {
        let mut book = Notebook::open(Path::new(":memory:")).unwrap();
        assert_eq!(book.limits().unwrap().capacity(), 4224);
        let value = "é".repeat(200);
        for n in 0..16 {
            let key = format!("{n:064}");
            book.edit(set(&key, &value), "brain", Some("ses_test"), 42)
                .unwrap();
        }
        let full = book.projection().unwrap();
        assert_eq!(full["kova.memory.limits"]["free"], 0);
        let key = "0".repeat(64);
        for invalid in [
            set("extra", "x"),
            set(&key, &format!("{value}x")),
            set(&"x".repeat(65), "x"),
        ] {
            assert!(book.edit(invalid, "brain", None, 43).is_err());
        }
        assert!(
            book.configure(MemoryLimits {
                value_chars: 199,
                ..Default::default()
            })
            .is_err()
        );
        assert_eq!(full, book.projection().unwrap());
        book.edit(set(&key, "short"), "panel", None, 44).unwrap();
        let view = book.view("", None, None, 50).unwrap();
        assert_eq!(view.entries.len(), 16);
        assert_eq!(view.history.len(), 17);
        assert_eq!(view.history[0].previous.as_ref(), Some(&value));
        assert_eq!(
            book.projection().unwrap()["kova.memory.1"]["value"],
            "short"
        );
    }

    #[test]
    fn rolling_history_search_and_restore_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notebook.db");
        let mut book = Notebook::open(&file).unwrap();
        book.configure(MemoryLimits {
            revisions: 2,
            ..Default::default()
        })
        .unwrap();
        book.edit(set("a", "first"), "brain", Some("ses_1"), 1)
            .unwrap();
        book.edit(set("a", "second"), "brain", Some("ses_1"), 2)
            .unwrap();
        book.edit(
            MemoryAction::Remove {
                key: "a".into(),
                reason: "Resolved".into(),
            },
            "panel",
            None,
            3,
        )
        .unwrap();
        drop(book);
        let mut book = Notebook::open(&file).unwrap();
        let page = book.view("SECOND", Some("a"), None, 1).unwrap();
        assert!(page.more && page.entries.is_empty());
        assert_eq!(page.history[0].id, 3);
        let older = book.view("", None, Some(3), 10).unwrap();
        assert_eq!(older.history.len(), 1);
        assert_eq!(older.history[0].session_id.as_deref(), Some("ses_1"));
        let restore = |revision| MemoryAction::Restore {
            revision,
            reason: "Still needed".into(),
        };
        assert!(book.edit(restore(1), "panel", None, 4).is_err());
        book.edit(restore(3), "panel", None, 5).unwrap();
        assert_eq!(book.entries().unwrap()["a"], "second");
        assert_eq!(
            book.view("still needed", None, None, 5).unwrap().history[0].restored_from,
            Some(3)
        );
    }
}

impl Notebook {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        #[cfg(unix)]
        if path != Path::new(":memory:") {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings(id INTEGER PRIMARY KEY, limits TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS memory_policy(id INTEGER PRIMARY KEY, policy TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS entries(slot INTEGER PRIMARY KEY, key TEXT UNIQUE NOT NULL, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS revisions(
               id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp_ms INTEGER NOT NULL,
               key TEXT NOT NULL, previous TEXT, value TEXT, reason TEXT NOT NULL,
               source TEXT NOT NULL, session_id TEXT, restored_from INTEGER
             );",
        )?;
        Ok(Self {
            db,
            synced: None,
            sync_error: None,
        })
    }

    pub fn policy(&self) -> Result<MemoryPolicy> {
        Self::read_policy(&self.db)
    }

    fn read_policy(db: &Connection) -> Result<MemoryPolicy> {
        let row: Option<String> = db
            .query_row("SELECT policy FROM memory_policy WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()?;
        let policy: MemoryPolicy = row
            .map(|v| serde_json::from_str(&v))
            .transpose()?
            .unwrap_or_default();
        policy.validate().map_err(anyhow::Error::msg)?;
        Ok(policy)
    }

    pub fn set_policy(&mut self, policy: MemoryPolicy) -> Result<()> {
        policy.validate().map_err(anyhow::Error::msg)?;
        self.db.execute(
            "INSERT OR REPLACE INTO memory_policy(id,policy) VALUES(1,?)",
            [serde_json::to_string(&policy)?],
        )?;
        self.synced = None;
        Ok(())
    }

    pub fn limits(&self) -> Result<MemoryLimits> {
        Self::read_limits(&self.db)
    }

    fn read_limits(db: &Connection) -> Result<MemoryLimits> {
        let row: Option<String> = db
            .query_row("SELECT limits FROM settings WHERE id=1", [], |r| r.get(0))
            .optional()?;
        let limits: MemoryLimits = row
            .map(|v| serde_json::from_str(&v))
            .transpose()?
            .unwrap_or_default();
        limits.validate().map_err(anyhow::Error::msg)?;
        Ok(limits)
    }

    fn entries(&self) -> Result<BTreeMap<String, String>> {
        let mut q = self.db.prepare("SELECT key,value FROM entries")?;
        Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn trim(db: &Connection, retain: usize) -> Result<()> {
        db.execute("DELETE FROM revisions WHERE id <= (SELECT id FROM revisions ORDER BY id DESC LIMIT 1 OFFSET ?)", [retain])?;
        Ok(())
    }

    pub fn configure(&mut self, limits: MemoryLimits) -> Result<()> {
        limits.validate().map_err(anyhow::Error::msg)?;
        let entries = self.entries()?;
        ensure!(
            entries.len() <= limits.entries,
            "Remove entries before reducing the slot count."
        );
        for (k, v) in entries {
            ensure!(
                k.chars().count() <= limits.key_chars && v.chars().count() <= limits.value_chars,
                "Shorten or remove '{k}' before lowering these limits."
            );
        }
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO settings VALUES(1,?)",
            [serde_json::to_string(&limits)?],
        )?;
        Self::trim(&tx, limits.revisions)?;
        tx.commit()?;
        self.synced = None;
        Ok(())
    }

    pub fn edit(
        &mut self,
        action: MemoryAction,
        source: &str,
        session: Option<&str>,
        now: u64,
    ) -> Result<Value> {
        let tx = self.db.transaction()?;
        let limits = Self::read_limits(&tx)?;
        let result = Self::edit_in_transaction(&tx, limits, action, source, session, now)?;
        tx.commit()?;
        if result["changed"] == true {
            self.synced = None;
        }
        Ok(result)
    }

    pub fn apply_housekeeping(
        &mut self,
        actions: Vec<MemoryAction>,
        session: &str,
        now: u64,
    ) -> Result<usize> {
        let tx = self.db.transaction()?;
        let policy = Self::read_policy(&tx)?;
        ensure!(
            policy.enabled && policy.housekeeping,
            "Memory housekeeping is disabled."
        );
        let limits = Self::read_limits(&tx)?;
        let mut keys = HashSet::new();
        let mut changed = 0;
        for action in actions {
            let key = match &action {
                MemoryAction::Set { key, .. } | MemoryAction::Remove { key, .. } => key,
                _ => bail!("Housekeeping can only set or remove entries."),
            };
            ensure!(keys.insert(key.clone()), "Duplicate housekeeping key.");
            let result =
                Self::edit_in_transaction(&tx, limits, action, "housekeeping", Some(session), now)?;
            if result["changed"] == true {
                changed += 1;
            }
        }
        tx.commit()?;
        if changed > 0 {
            self.synced = None;
        }
        Ok(changed)
    }

    fn edit_in_transaction(
        tx: &Transaction<'_>,
        limits: MemoryLimits,
        action: MemoryAction,
        source: &str,
        session: Option<&str>,
        now: u64,
    ) -> Result<Value> {
        let (key, value, reason, restored_from) = match action {
            MemoryAction::Set { key, value, reason } => (key, Some(value), reason, None),
            MemoryAction::Remove { key, reason } => (key, None, reason, None),
            MemoryAction::Restore { revision, reason } => {
                // A deletion has no resulting value. Restore what it removed.
                let (k, v): (String, String) = tx
                    .query_row(
                        "SELECT key,coalesce(value,previous) FROM revisions WHERE id=?",
                        [revision],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?
                    .ok_or_else(|| anyhow::anyhow!("Revision not found or expired."))?;
                (k, Some(v), reason, Some(revision))
            }
            _ => bail!("Expected a memory edit."),
        };
        ensure!(
            !key.trim().is_empty()
                && key.trim() == key
                && !key.chars().any(char::is_control)
                && key.chars().count() <= limits.key_chars,
            "Use a nonblank key of at most {} characters without outer spaces or control characters.",
            limits.key_chars
        );
        ensure!(
            !reason.trim().is_empty() && reason.chars().count() <= 300,
            "Give a reason of 1–300 characters."
        );
        let previous: Option<String> = tx
            .query_row("SELECT value FROM entries WHERE key=?", [&key], |r| {
                r.get(0)
            })
            .optional()?;
        let other_entries: usize =
            tx.query_row("SELECT count(*) FROM entries WHERE key<>?", [&key], |r| {
                r.get(0)
            })?;
        if let Some(v) = &value {
            ensure!(
                !v.trim().is_empty() && v.chars().count() <= limits.value_chars,
                "Use a nonblank value of at most {} characters.",
                limits.value_chars
            );
            ensure!(
                other_entries < limits.entries,
                "All {} slots are full. Consolidate or remove an obsolete entry first.",
                limits.entries
            );
        } else {
            ensure!(previous.is_some(), "No such memory key.");
        }
        let used = other_entries + usize::from(value.is_some());
        let mut result = json!({"key":key,"used":used,"free":limits.entries-used,"limits":limits,"changed":previous!=value});
        if previous == value {
            return Ok(result);
        }
        if let Some(v) = &value {
            // Reuse the lowest vacant slot so deleted instruction keys don't accumulate.
            tx.execute("INSERT INTO entries(slot,key,value)
                        VALUES((SELECT min(candidate) FROM (SELECT 1 AS candidate UNION SELECT slot+1 FROM entries)
                                WHERE candidate NOT IN (SELECT slot FROM entries)),?,?)
                        ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key,v])?;
        } else {
            tx.execute("DELETE FROM entries WHERE key=?", [&key])?;
        }
        tx.execute("INSERT INTO revisions(timestamp_ms,key,previous,value,reason,source,session_id,restored_from)
                    VALUES(?,?,?,?,?,?,?,?)",params![now,key,previous,value,reason,source,session,restored_from])?;
        result["revision"] = json!(tx.last_insert_rowid());
        Self::trim(tx, limits.revisions)?;
        Ok(result)
    }

    pub fn view(
        &self,
        query: &str,
        key: Option<&str>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<MemoryView> {
        let limit = limit.clamp(1, 50);
        let mut q = self.db.prepare(
            "SELECT id,timestamp_ms,key,previous,value,reason,source,session_id,restored_from FROM revisions
             WHERE (?1 IS NULL OR key=?1) AND id < ?2 AND
             (?3='' OR instr(lower(key||char(10)||coalesce(previous,'')||char(10)||coalesce(value,'')||char(10)||reason||char(10)||source||char(10)||coalesce(session_id,'')),lower(?3))>0)
             ORDER BY id DESC LIMIT ?4")?;
        let mut history = q
            .query_map(
                params![key, before.unwrap_or(i64::MAX), query, limit + 1],
                |r| {
                    Ok(MemoryRevision {
                        id: r.get(0)?,
                        timestamp_ms: r.get(1)?,
                        key: r.get(2)?,
                        previous: r.get(3)?,
                        value: r.get(4)?,
                        reason: r.get(5)?,
                        source: r.get(6)?,
                        session_id: r.get(7)?,
                        restored_from: r.get(8)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let more = history.len() > limit;
        history.truncate(limit);
        Ok(MemoryView {
            policy: self.policy()?,
            limits: self.limits()?,
            entries: self.entries()?,
            history,
            more,
            sync_error: self.sync_error.clone(),
        })
    }

    pub fn projection(&self) -> Result<BTreeMap<String, Value>> {
        let mut out = BTreeMap::new();
        if !self.policy()?.enabled {
            return Ok(out);
        }
        let limits = self.limits()?;
        let mut q = self.db.prepare("SELECT slot,key,value FROM entries")?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            let slot: i64 = row.get(0)?;
            out.insert(
                format!("kova.memory.{slot}"),
                json!({"key":row.get::<_,String>(1)?,"value":row.get::<_,String>(2)?}),
            );
        }
        out.insert("kova.memory.limits".into(),json!({"slots":limits.entries,"key_chars":limits.key_chars,"value_chars":limits.value_chars,"free":limits.entries-out.len()}));
        Ok(out)
    }
}
