use std::collections::{HashMap, HashSet};

use kova_core::{ActiveWorker, WorkerStatus};

use crate::watcher::ExecutionPhase;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerReport {
    pub summary: String,
    pub status: String,
    pub details: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerCompletion {
    pub inbox: String,
    pub connection_id: String,
    pub session_id: String,
    pub project_dir: String,
    pub title: String,
    pub status: WorkerStatus,
    pub report: Option<WorkerReport>,
}

#[derive(Debug, Default)]
pub struct WorkerTracker {
    path: Option<PathBuf>,
    outbox: VecDeque<WorkerCompletion>,
    // A session can also be used directly in Desktop. Only a delivered inbox item
    // returned by our own POST /prompt starts a managed turn.
    pending: HashMap<(String, String, String), PendingWorker>,
    /// Each dispatch owns its report and children, even within a shared chat.
    /// Key: (connection_id, inbox_id).
    roots: HashMap<(String, String), TrackedRoot>,
    /// Maps child session_id -> dispatch inbox (within the same connection).
    child_to_root: HashMap<(String, String), String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingWorker {
    pub project_dir: String,
    pub title: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrackedRoot {
    inbox: String,
    #[serde(default)]
    sequence: u64,
    // Remember overlapping dispatches even after one notice is acknowledged.
    #[serde(default)]
    peers: HashSet<String>,
    #[serde(skip)]
    recovering: bool,
    worker: ActiveWorker,
    #[serde(skip, default = "std::time::Instant::now")]
    started: std::time::Instant,
    root_running: bool,
    running_children: HashSet<String>,
    last_terminal: Option<WorkerStatus>,
    last_report: Option<WorkerReport>,
}

#[derive(Serialize, Deserialize)]
struct Journal {
    pending: Vec<((String, String, String), PendingWorker)>,
    roots: Vec<TrackedRoot>,
    children: Vec<((String, String), String)>,
    outbox: VecDeque<WorkerCompletion>,
}

impl WorkerTracker {
    pub fn open(dir: &Path) -> Self {
        let path = dir.join("worker-turns-v1.json");
        let mut t = Self {
            path: Some(path.clone()),
            ..Default::default()
        };
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Journal>(&bytes) {
                Ok(j) => {
                    t.pending = j.pending.into_iter().collect();
                    for ((cid, child), parent) in j.children {
                        // Older journals stored the parent session instead.
                        let inbox = j
                            .roots
                            .iter()
                            .find(|r| {
                                r.worker.connection_id == cid && r.worker.session_id == parent
                            })
                            .map(|r| r.inbox.clone())
                            .unwrap_or(parent);
                        t.child_to_root.insert((cid, child), inbox);
                    }
                    t.outbox = j.outbox;
                    for mut r in j.roots {
                        r.recovering = true;
                        t.roots
                            .insert((r.worker.connection_id.clone(), r.inbox.clone()), r);
                    }
                }
                Err(e) => tracing::warn!(error=%e, "Unreadable worker journal"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => tracing::warn!(error=%e, "Cannot read worker journal"),
        }
        t
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let result = (|| -> anyhow::Result<()> {
            let dir = path.parent().unwrap();
            std::fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(
                &mut file,
                &Journal {
                    pending: self.pending.clone().into_iter().collect(),
                    roots: self
                        .roots
                        .values()
                        .filter(|r| r.active())
                        .cloned()
                        .collect(),
                    children: self
                        .child_to_root
                        .iter()
                        .filter(|((cid, _), root)| {
                            self.roots
                                .get(&(cid.clone(), (*root).clone()))
                                .is_some_and(TrackedRoot::active)
                        })
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    outbox: self.outbox.clone(),
                },
            )?;
            file.as_file().sync_all()?;
            file.persist(path)?;
            Ok(())
        })();
        if let Err(e) = result {
            tracing::warn!(error=%e, "Cannot persist worker tracking");
        }
    }

    pub fn next_notice(&self) -> Option<WorkerCompletion> {
        self.outbox.front().cloned()
    }

    pub fn recovery_checks(&self, watchdog: bool) -> Vec<(String, String, String, Vec<String>)> {
        let mut checks = Vec::new();
        for ((c, _), r) in &self.roots {
            if r.active() && (r.recovering || !r.root_running || watchdog) {
                checks.push((
                    c.clone(),
                    r.worker.session_id.clone(),
                    r.inbox.clone(),
                    r.running_children.iter().cloned().collect(),
                ));
            }
        }
        // Reconcile an interrupted connection's original turn before any
        // follow-ups delivered while Kova was offline.
        let mut pending: Vec<_> = self.pending.keys().collect();
        pending.sort_unstable();
        checks.extend(
            pending
                .into_iter()
                .map(|(c, s, i)| (c.clone(), s.clone(), i.clone(), vec![])),
        );
        checks
    }

    pub fn reconcile(
        &mut self,
        cid: &str,
        sid: &str,
        inbox: &str,
        phase: ExecutionPhase,
        finished: &[String],
    ) {
        let key = (cid.to_owned(), inbox.to_owned());
        if self
            .pending
            .contains_key(&(cid.to_owned(), sid.to_owned(), inbox.to_owned()))
        {
            self.on_inbox(cid.into(), sid.into(), inbox.into(), false);
        }
        let Some(root) = self.roots.get_mut(&key) else {
            return;
        };
        if !root.active() || root.worker.session_id != sid {
            return;
        }
        root.recovering = false;
        if root.root_running && phase != ExecutionPhase::Started {
            self.advance_dispatch(cid, inbox, phase);
        }
        for child in finished {
            if self
                .child_to_root
                .get(&(cid.into(), child.clone()))
                .is_some_and(|i| i == inbox)
            {
                self.on_execution(cid, child, ExecutionPhase::Succeeded);
            }
        }
    }

    pub fn acknowledge(&mut self, inbox: &str) {
        if self.outbox.front().is_some_and(|n| n.inbox == inbox) {
            self.outbox.pop_front();
            self.save();
        }
    }

    pub fn queue(
        &mut self,
        connection: String,
        session: String,
        inbox: String,
        work: PendingWorker,
    ) {
        self.pending.insert((connection, session, inbox), work);
        self.save();
    }

    pub fn on_inbox(
        &mut self,
        connection: String,
        session: String,
        inbox: String,
        cancelled: bool,
    ) {
        let pending = self
            .pending
            .remove(&(connection.clone(), session.clone(), inbox.clone()));
        if cancelled {
            if pending.is_some() {
                self.save();
            }
            return;
        }
        if let Some(work) = pending {
            self.register_worker(
                connection,
                session,
                inbox,
                work.project_dir,
                work.title,
                work.model,
            );
        } else {
            // SSE has no message type. Suspend privileges until history
            // distinguishes a Desktop prompt from a synthetic notification.
            self.recheck(&connection, &session);
            return;
        }
        self.save();
    }

    pub fn disconnect(&mut self, connection: &str) {
        for root in self
            .roots
            .values_mut()
            .filter(|r| r.worker.connection_id == connection)
        {
            root.recovering = true;
        }
    }

    pub fn recheck(&mut self, connection: &str, session: &str) {
        for root in self.roots.values_mut().filter(|r| {
            r.worker.connection_id == connection && r.worker.session_id == session && r.active()
        }) {
            root.recovering = true;
        }
    }

    pub fn peers(&self, cid: &str, sid: &str, inbox: &str) -> HashSet<String> {
        let mut ids = self
            .roots
            .get(&(cid.into(), inbox.into()))
            .map(|r| r.peers.clone())
            .unwrap_or_default();
        ids.extend(
            self.pending
                .keys()
                .filter(|(c, s, _)| c == cid && s == sid)
                .map(|(_, _, i)| i.clone()),
        );
        ids.extend(
            self.roots
                .values()
                .filter(|r| {
                    r.active() && r.worker.connection_id == cid && r.worker.session_id == sid
                })
                .map(|r| r.inbox.clone()),
        );
        ids
    }

    fn current(&self, connection: &str, session: &str) -> Option<&TrackedRoot> {
        let child = self.child_to_root.get(&(connection.into(), session.into()));
        self.roots
            .values()
            .filter(|r| {
                r.active()
                    && r.worker.connection_id == connection
                    && (r.worker.session_id == session || child == Some(&r.inbox))
            })
            .max_by_key(|r| r.sequence)
    }

    pub fn owns(&self, connection: &str, session: &str) -> bool {
        self.current(connection, session)
            .is_some_and(|r| !r.recovering)
    }

    fn register_worker(
        &mut self,
        connection_id: String,
        session_id: String,
        inbox: String,
        project_dir: String,
        title: String,
        model: String,
    ) {
        let key = (connection_id.clone(), inbox.clone());
        let sequence = self.roots.values().map(|r| r.sequence).max().unwrap_or(0) + 1;
        let peers = self.peers(&connection_id, &session_id, &inbox);
        self.roots.retain(|_, r| {
            r.active()
                || r.worker.connection_id != connection_id
                || r.worker.session_id != session_id
        });
        self.child_to_root
            .retain(|(c, _), i| self.roots.contains_key(&(c.clone(), i.clone())));
        for r in self.roots.values_mut().filter(|r| {
            r.worker.connection_id == connection_id && r.worker.session_id == session_id
        }) {
            r.peers.insert(inbox.clone());
        }
        self.roots.entry(key).or_insert_with(|| TrackedRoot {
            inbox,
            sequence,
            peers,
            recovering: false,
            started: std::time::Instant::now(),
            worker: ActiveWorker {
                model,
                elapsed_secs: 0,
                progress: None,
                connection_id,
                session_id,
                project_dir,
                title,
                status: WorkerStatus::Running,
                active_children: 0,
            },
            root_running: true,
            running_children: HashSet::new(),
            last_terminal: None,
            last_report: None,
        });
    }

    pub fn candidate(
        &self,
        session: &str,
        requested: Option<&str>,
    ) -> Option<(ActiveWorker, String)> {
        let r = self
            .roots
            .values()
            .filter(|r| {
                r.active()
                    && requested.is_none_or(|i| i == r.inbox)
                    && (r.worker.session_id == session
                        || self
                            .child_to_root
                            .get(&(r.worker.connection_id.clone(), session.into()))
                            == Some(&r.inbox))
            })
            .max_by_key(|r| r.sequence)?;
        Some((r.worker.clone(), r.inbox.clone()))
    }

    #[cfg(test)]
    pub fn record_report(
        &mut self,
        session_id: &str,
        report: WorkerReport,
    ) -> Option<(String, String, String, String)> {
        let (w, i) = self.candidate(session_id, None)?;
        self.record_dispatch(&w.connection_id, &i, report)
    }

    pub fn record_dispatch(
        &mut self,
        connection: &str,
        inbox: &str,
        report: WorkerReport,
    ) -> Option<(String, String, String, String)> {
        let root = self
            .roots
            .get_mut(&(connection.into(), inbox.into()))
            .filter(|r| r.active())?;
        root.last_report = Some(report);
        let w = root.worker.clone();
        self.save();
        Some((w.connection_id, w.session_id, w.project_dir, w.title))
    }

    pub fn on_session_created(
        &mut self,
        connection_id: &str,
        session_id: &str,
        parent_id: Option<&str>,
    ) {
        let Some(parent) = parent_id else { return };
        if !self.owns(connection_id, parent) {
            return;
        }
        let root_id = self.current(connection_id, parent).map(|r| r.inbox.clone());
        if let Some(root_id) = root_id {
            self.child_to_root
                .insert((connection_id.to_string(), session_id.to_string()), root_id);
            self.save();
        }
    }

    pub fn on_execution(
        &mut self,
        connection_id: &str,
        session_id: &str,
        phase: ExecutionPhase,
    ) -> Option<WorkerCompletion> {
        if !self
            .child_to_root
            .contains_key(&(connection_id.into(), session_id.into()))
        {
            // Session-wide execution events cannot identify which dispatch ended.
            if phase != ExecutionPhase::Started {
                self.recheck(connection_id, session_id);
            }
            return None;
        }
        self.advance_dispatch(connection_id, session_id, phase)
    }

    fn advance_dispatch(
        &mut self,
        connection_id: &str,
        id: &str,
        phase: ExecutionPhase,
    ) -> Option<WorkerCompletion> {
        let done = self.advance(connection_id, id, phase);
        if let Some(item) = &done {
            self.outbox.push_back(item.clone());
        }
        self.save();
        done
    }

    fn advance(
        &mut self,
        connection_id: &str,
        session_id: &str,
        phase: ExecutionPhase,
    ) -> Option<WorkerCompletion> {
        let key = (connection_id.to_string(), session_id.to_string());

        // Case 1: event for a tracked root worker.
        if let Some(root) = self.roots.get_mut(&key) {
            if !root.active() || !root.root_running {
                return None;
            }
            match phase {
                ExecutionPhase::Started => {
                    root.root_running = true;
                    root.last_terminal = None;
                    root.worker.status = WorkerStatus::Running;
                    return None;
                }
                ExecutionPhase::Succeeded
                | ExecutionPhase::Failed
                | ExecutionPhase::Interrupted => {
                    root.root_running = false;
                    let status = match phase {
                        ExecutionPhase::Succeeded => WorkerStatus::Succeeded,
                        ExecutionPhase::Failed => WorkerStatus::Failed,
                        _ => WorkerStatus::Interrupted,
                    };
                    root.last_terminal = Some(status);
                    if root.running_children.is_empty() {
                        root.worker.elapsed_secs = root.started.elapsed().as_secs();
                        root.worker.status = status;
                        return Some(WorkerCompletion {
                            inbox: root.inbox.clone(),
                            connection_id: root.worker.connection_id.clone(),
                            session_id: root.worker.session_id.clone(),
                            project_dir: root.worker.project_dir.clone(),
                            title: root.worker.title.clone(),
                            status,
                            report: root.last_report.take(),
                        });
                    } else {
                        root.worker.status = WorkerStatus::WaitingOnChildren;
                        return None;
                    }
                }
            }
        }

        // Case 2: event for a child session of a tracked root worker.
        if let Some(root_id) = self.child_to_root.get(&key).cloned() {
            let root_key = (connection_id.to_string(), root_id);
            if let Some(root) = self.roots.get_mut(&root_key).filter(|r| r.active()) {
                match phase {
                    ExecutionPhase::Started => {
                        root.running_children.insert(session_id.to_string());
                        root.worker.active_children = root.running_children.len();
                        if !root.root_running {
                            root.worker.status = WorkerStatus::WaitingOnChildren;
                        }
                    }
                    ExecutionPhase::Succeeded
                    | ExecutionPhase::Failed
                    | ExecutionPhase::Interrupted => {
                        if !root.running_children.remove(session_id) {
                            return None;
                        }
                        root.worker.active_children = root.running_children.len();
                        if !root.root_running && root.running_children.is_empty() {
                            let status = root.last_terminal.unwrap_or(WorkerStatus::Succeeded);
                            root.worker.elapsed_secs = root.started.elapsed().as_secs();
                            root.worker.status = status;
                            return Some(WorkerCompletion {
                                inbox: root.inbox.clone(),
                                connection_id: root.worker.connection_id.clone(),
                                session_id: root.worker.session_id.clone(),
                                project_dir: root.worker.project_dir.clone(),
                                title: root.worker.title.clone(),
                                status,
                                report: root.last_report.take(),
                            });
                        }
                    }
                }
            }
        }

        None
    }

    pub fn snapshot(&self) -> Vec<ActiveWorker> {
        let mut list: Vec<ActiveWorker> = self
            .roots
            .values()
            .map(|r| {
                let mut w = r.worker.clone();
                w.progress = r
                    .last_report
                    .as_ref()
                    .map(|report| report.summary.chars().take(180).collect())
                    .or_else(|| {
                        (w.active_children > 0)
                            .then(|| format!("{} active subtasks", w.active_children))
                    });
                if matches!(
                    w.status,
                    WorkerStatus::Running | WorkerStatus::WaitingOnChildren
                ) {
                    w.elapsed_secs = r.started.elapsed().as_secs();
                }
                w
            })
            .collect();
        list.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        list
    }
}

impl TrackedRoot {
    fn active(&self) -> bool {
        matches!(
            self.worker.status,
            WorkerStatus::Running | WorkerStatus::WaitingOnChildren
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_disconnect_and_retry_preserve_one_completion() {
        let dir = tempfile::tempdir().unwrap();
        let open = || WorkerTracker::open(dir.path());
        let mut t = open();
        t.queue(
            "c".into(),
            "s".into(),
            "msg".into(),
            PendingWorker {
                project_dir: "/project".into(),
                title: "Test".into(),
                model: "test".into(),
            },
        );
        let mut t = open();
        assert_eq!(t.recovery_checks(false).len(), 1);
        t.reconcile("c", "s", "msg", ExecutionPhase::Started, &[]);
        t.on_session_created("c", "child", Some("s"));
        t.on_execution("c", "child", ExecutionPhase::Started);
        t.record_report(
            "s",
            WorkerReport {
                summary: "saved".into(),
                details: None,
                status: "done".into(),
            },
        )
        .unwrap();
        t.disconnect("c");
        assert!(!t.owns("c", "s"));
        let mut t = open();
        t.reconcile("c", "s", "wrong", ExecutionPhase::Succeeded, &[]);
        assert!(!t.owns("c", "s"));
        t.reconcile("c", "s", "msg", ExecutionPhase::Succeeded, &[]);
        assert!(t.next_notice().is_none());
        let mut t = open();
        t.reconcile(
            "c",
            "s",
            "msg",
            ExecutionPhase::Succeeded,
            &["child".into()],
        );
        t.on_execution("c", "s", ExecutionPhase::Succeeded);
        assert_eq!(t.next_notice().unwrap().report.unwrap().summary, "saved");
        // Failed send or daemon crash before acknowledgement.
        let mut t = open();
        t.acknowledge("wrong");
        assert_eq!(open().next_notice().unwrap().inbox, "msg");
        t.acknowledge("msg");
        assert!(open().next_notice().is_none());
        assert!(open().recovery_checks(true).is_empty());
    }

    #[test]
    fn queued_update_keeps_the_original_report_separate_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = WorkerTracker::open(dir.path());
        for id in ["original", "update"] {
            t.queue(
                "c".into(),
                "s".into(),
                id.into(),
                PendingWorker {
                    project_dir: "/project".into(),
                    title: "Test".into(),
                    model: "default".into(),
                },
            );
            if id == "original" {
                t.on_inbox("c".into(), "s".into(), id.into(), false);
            }
        }
        t.record_report(
            "s",
            WorkerReport {
                summary: "first".into(),
                details: None,
                status: "done".into(),
            },
        )
        .unwrap();
        let mut t = WorkerTracker::open(dir.path());
        for (c, s, i, _) in t.recovery_checks(false) {
            t.reconcile(&c, &s, &i, ExecutionPhase::Succeeded, &[]);
        }
        assert_eq!(t.next_notice().unwrap().report.unwrap().summary, "first");
        t.acknowledge("original");
        let update = t.next_notice().unwrap();
        assert_eq!(update.inbox, "update");
        assert!(update.report.is_none());
    }

    #[test]
    fn synthetic_delivery_and_steering_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let open = || WorkerTracker::open(dir.path());
        let mut t = open();
        for id in ["original", "steer"] {
            t.queue(
                "c".into(),
                "s".into(),
                id.into(),
                PendingWorker {
                    project_dir: "/project".into(),
                    title: "Test".into(),
                    model: "default".into(),
                },
            );
            t.on_inbox("c".into(), "s".into(), id.into(), false);
        }
        t.on_inbox("c".into(), "s".into(), "build-notification".into(), false);
        assert!(!t.owns("c", "s"));
        let mut t = open();
        assert_eq!(t.recovery_checks(false).len(), 2);
        assert_eq!(t.candidate("s", None).unwrap().1, "steer");
        for id in ["steer", "original"] {
            t.reconcile("c", "s", id, ExecutionPhase::Started, &[]);
            t.record_dispatch(
                "c",
                id,
                WorkerReport {
                    summary: id.into(),
                    status: "done".into(),
                    details: None,
                },
            )
            .unwrap();
        }
        assert!(t.owns("c", "s"));
        t.on_execution("c", "s", ExecutionPhase::Succeeded);
        assert!(t.next_notice().is_none());
        for id in ["steer", "original"] {
            let mut t = open();
            assert!(t.peers("c", "s", id).contains("steer"));
            for _ in 0..2 {
                t.reconcile("c", "s", id, ExecutionPhase::Succeeded, &[]);
            }
            let mut t = open();
            assert_eq!(t.next_notice().unwrap().report.unwrap().summary, id);
            t.acknowledge(id);
        }
        assert!(open().next_notice().is_none());
    }

    #[test]
    fn only_kova_inbox_turns_can_report_or_complete() {
        let mut t = WorkerTracker::default();
        let queue = |t: &mut WorkerTracker, id: &str| {
            t.queue(
                "local".into(),
                "chat".into(),
                id.into(),
                PendingWorker {
                    project_dir: "/project".into(),
                    title: "Existing".into(),
                    model: "Default".into(),
                },
            );
        };
        let deliver = |t: &mut WorkerTracker, id: &str| {
            t.on_inbox("local".into(), "chat".into(), id.into(), false);
        };
        let report = || WorkerReport {
            summary: "done".into(),
            status: "done".into(),
            details: None,
        };
        queue(&mut t, "kova-1");
        deliver(&mut t, "desktop-1");
        assert!(
            t.on_execution("local", "chat", ExecutionPhase::Succeeded)
                .is_none()
        );
        deliver(&mut t, "kova-1");
        assert!(t.record_report("chat", report()).is_some());
        t.reconcile("local", "chat", "kova-1", ExecutionPhase::Succeeded, &[]);
        assert!(t.next_notice().unwrap().report.is_some());
        // Even if the next delivery event is missed, a terminal root stays closed.
        t.on_execution("local", "chat", ExecutionPhase::Started);
        assert!(!t.owns("local", "chat"));
        assert!(t.record_report("chat", report()).is_none());
        assert!(
            t.on_execution("local", "chat", ExecutionPhase::Succeeded)
                .is_none()
        );
        queue(&mut t, "kova-2");
        deliver(&mut t, "kova-2");
        assert!(t.owns("local", "chat"));
        deliver(&mut t, "desktop-2");
        assert!(!t.owns("local", "chat"));
        assert!(
            t.on_execution("local", "chat", ExecutionPhase::Succeeded)
                .is_none()
        );
    }

    #[test]
    fn waits_for_child_before_completing_root() {
        let mut tracker = WorkerTracker::default();
        tracker.register_worker(
            "local".into(),
            "root".into(),
            "dispatch".into(),
            "/proj".into(),
            "Build".into(),
            "Default".into(),
        );
        tracker.on_session_created("local", "child1", Some("root"));
        assert!(
            tracker
                .on_execution("local", "child1", ExecutionPhase::Started)
                .is_none()
        );
        // Root pauses while child still runs -> WaitingOnChildren, no completion yet.
        tracker.reconcile("local", "root", "dispatch", ExecutionPhase::Succeeded, &[]);
        assert!(tracker.next_notice().is_none());
        assert_eq!(
            tracker.snapshot()[0].status,
            WorkerStatus::WaitingOnChildren
        );
        // Child finishes -> completion fires.
        let done = tracker
            .on_execution("local", "child1", ExecutionPhase::Succeeded)
            .expect("should complete when last child finishes");
        assert_eq!(done.session_id, "root");
        assert_eq!(done.status, WorkerStatus::Succeeded);
    }
}
