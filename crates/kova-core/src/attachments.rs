//! Persistent worker references. Only store routing metadata and display titles.
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Error, ErrorKind, Result, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::KovaPaths;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub handle: String,
    pub connection_id: String,
    pub endpoint: String,
    pub session_id: String,
    pub directory: String,
    pub project_id: String,
    pub title: String,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachments {
    pub items: Vec<Attachment>,
    pub focus: Option<String>,
    // Detached handles must never address another worker.
    last_handle: u64,
    #[serde(skip)]
    path: PathBuf,
}

impl Attachments {
    pub fn load() -> Result<Self> {
        Self::load_at(KovaPaths::resolve().state_dir.join("attachments.toml"))
    }

    fn load_at(path: PathBuf) -> Result<Self> {
        let mut registry: Self = match fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text)
                .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid attachments.toml"))?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    items: vec![],
                    focus: None,
                    last_handle: 0,
                });
            }
            Err(e) => return Err(e),
        };
        registry.path = path;
        registry.validate()?;
        Ok(registry)
    }

    fn validate(&self) -> Result<()> {
        let mut handles = HashSet::new();
        let mut sessions = HashSet::new();
        let mut endpoints = HashMap::new();
        for item in &self.items {
            let number = item
                .handle
                .strip_prefix('w')
                .and_then(|s| s.parse::<u64>().ok());
            if !number.is_some_and(|n| n > 0 && n <= self.last_handle)
                || !handles.insert(&item.handle)
                || !sessions.insert((&item.connection_id, &item.session_id))
            {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "invalid or duplicate attachment",
                ));
            }
            if item.connection_id.trim().is_empty()
                || item.session_id.trim().is_empty()
                || item.directory.trim().is_empty()
                || item.endpoint.trim().is_empty()
                || item.endpoint.contains(['@', '?', '#'])
            {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "missing worker identity or unsafe endpoint",
                ));
            }
            if endpoints
                .insert(&item.connection_id, &item.endpoint)
                .is_some_and(|old| old != &item.endpoint)
            {
                return Err(Error::other("attachment connection has been rebound"));
            }
        }
        if self.focus.as_ref().is_some_and(|h| !handles.contains(h)) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "unknown attachment focus",
            ));
        }
        Ok(())
    }

    pub fn attach(
        &mut self,
        connection_id: &str,
        endpoint: &str,
        session_id: &str,
        directory: &str,
        project_id: &str,
        title: &str,
    ) -> Result<Attachment> {
        let mut next = self.clone();
        let item = if let Some(item) = next
            .items
            .iter_mut()
            .find(|a| a.connection_id == connection_id && a.session_id == session_id)
        {
            if item.endpoint != endpoint
                || item.directory != directory
                || item.project_id != project_id
            {
                return Err(Error::other(
                    "attached session moved or connection was rebound",
                ));
            }
            item.title = title.into();
            item.clone()
        } else {
            next.last_handle = next
                .last_handle
                .checked_add(1)
                .ok_or_else(|| Error::other("no handles left"))?;
            let item = Attachment {
                handle: format!("w{}", next.last_handle),
                connection_id: connection_id.into(),
                endpoint: endpoint.into(),
                session_id: session_id.into(),
                directory: directory.into(),
                project_id: project_id.into(),
                title: title.into(),
                pinned: false,
            };
            next.items.push(item.clone());
            item
        };
        self.commit(next)?;
        Ok(item)
    }

    fn index(&self, handle: &str) -> Result<usize> {
        self.items
            .iter()
            .position(|a| a.handle == handle)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "unknown attachment handle"))
    }

    pub fn detach(&mut self, handle: &str) -> Result<()> {
        let mut next = self.clone();
        next.items.remove(self.index(handle)?);
        if next.focus.as_deref() == Some(handle) {
            next.focus = None;
        }
        self.commit(next)
    }

    pub fn set_focus(&mut self, handle: Option<&str>) -> Result<()> {
        let mut next = self.clone();
        next.focus = handle.map(str::to_owned);
        self.commit(next)
    }

    pub fn set_pinned(&mut self, handle: &str, pinned: bool) -> Result<()> {
        let mut next = self.clone();
        next.items[self.index(handle)?].pinned = pinned;
        self.commit(next)
    }

    fn commit(&mut self, next: Self) -> Result<()> {
        next.validate()?;
        let dir = self.path.parent().expect("registry has a state directory");
        fs::create_dir_all(dir)?;
        // Serialize the comparison and rename across processes, even on first creation.
        #[cfg(not(windows))]
        let guard = File::open(dir)?;
        // Windows requires a regular file for locking. Keep it across registry replacements.
        #[cfg(windows)]
        let guard = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))?;
        guard.lock()?;
        if Self::load_at(self.path.clone())? != *self {
            return Err(Error::other(
                "attachments changed on disk, reload before editing",
            ));
        }
        if next == *self {
            return Ok(());
        }
        let data = toml::to_string(&next).map_err(Error::other)?;
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        let mut options = File::options();
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.write(true).create_new(true).open(&tmp)?;
        let result = file
            .write_all(data.as_bytes())
            .and_then(|_| file.sync_all())
            .and_then(|_| fs::rename(&tmp, &self.path));
        if let Err(e) = result {
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn isolated(test: impl FnOnce(&mut Attachments) -> Result<()>) -> Result<()> {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!(
                "attachments-test-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir(&dir)?;
        let mut registry = Attachments::load_at(dir.join("attachments.toml"))?;
        let result = test(&mut registry);
        fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn explicit_focus_pin_and_handle_survive_restart() -> Result<()> {
        isolated(|r| {
            let a = r.attach("c", "https://host", "s", "/dir", "p", "title")?;
            assert_eq!(r.focus, None);
            r.set_pinned(&a.handle, true)?;
            r.set_focus(Some(&a.handle))?;
            let b = r.attach("c", "https://host", "other", "/dir", "p", "other")?;
            let mut loaded = Attachments::load_at(r.path.clone())?;
            assert_eq!(&loaded, r);
            let updated = loaded.attach("c", "https://host", "s", "/dir", "p", "new")?;
            assert!(updated.pinned);
            assert_eq!(updated.handle, a.handle);
            assert_eq!(updated.title, "new");
            assert_eq!(loaded.items.len(), 2);
            loaded.detach(&b.handle)?;
            assert_eq!(loaded.focus.as_ref(), Some(&a.handle));
            loaded.set_focus(None)?;
            loaded.set_focus(Some(&a.handle))?;
            loaded.detach(&a.handle)?;
            let mut empty = Attachments::load_at(r.path.clone())?;
            assert!(empty.items.is_empty() && empty.focus.is_none());
            let new = empty.attach("c", "https://host", "new", "/dir", "p", "")?;
            assert!(new.handle != a.handle && new.handle != b.handle);
            #[cfg(unix)]
            assert_eq!(fs::metadata(&r.path)?.permissions().mode() & 0o777, 0o600);
            Ok(())
        })
    }

    #[test]
    fn rejects_changed_bindings_secrets_and_unknown_handles() -> Result<()> {
        isolated(|r| {
            r.attach("c", "https://host", "s", "/dir", "p", "")?;
            let before = r.clone();
            assert!(
                r.attach("c", "https://host", "s", "/moved", "p", "")
                    .is_err()
            );
            assert!(
                r.attach("c", "https://host", "s", "/dir", "other", "")
                    .is_err()
            );
            assert!(r.attach("c", "https://new", "s", "/dir", "p", "").is_err());
            assert!(
                r.attach("c", "https://new", "other", "/dir", "p", "")
                    .is_err()
            );
            for endpoint in [
                "https://user:pass@host",
                "https://host/?token=x",
                "https://host/#token",
            ] {
                assert!(r.attach("other", endpoint, "s", "/dir", "p", "").is_err());
            }
            assert!(r.detach("missing").is_err());
            assert!(r.set_pinned("missing", true).is_err());
            assert!(r.set_focus(Some("missing")).is_err());
            assert_eq!(*r, before);
            assert_eq!(Attachments::load_at(r.path.clone())?, before);
            Ok(())
        })
    }

    #[test]
    fn failed_writes_and_stale_snapshots_preserve_state() -> Result<()> {
        isolated(|r| {
            let a = r.attach("c", "https://host", "s", "/dir", "p", "")?;
            let before = r.clone();
            let tmp = r.path.with_extension(format!("{}.tmp", std::process::id()));
            fs::write(&tmp, "occupied")?;
            assert!(
                r.attach("c", "https://host", "new", "/dir", "p", "")
                    .is_err()
            );
            assert!(r.set_focus(Some(&a.handle)).is_err());
            assert!(r.set_pinned(&a.handle, true).is_err());
            assert!(r.detach(&a.handle).is_err());
            assert_eq!(*r, before);
            assert_eq!(Attachments::load_at(r.path.clone())?, before);
            fs::remove_file(tmp)?;
            let mut stale = before;
            r.set_pinned(&a.handle, true)?;
            assert!(stale.detach(&a.handle).is_err());
            assert_eq!(Attachments::load_at(r.path.clone())?, *r);
            Ok(())
        })
    }
}
