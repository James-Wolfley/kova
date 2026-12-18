use std::collections::{HashMap, HashSet};

use kova_core::{ActiveWorker, WorkerStatus};

use crate::watcher::ExecutionPhase;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerReport {
    pub summary: String,
    pub status: String,
    pub details: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkerCompletion {
    pub connection_id: String,
    pub session_id: String,
    pub project_dir: String,
    pub title: String,
    pub status: WorkerStatus,
    pub report: Option<WorkerReport>,
}

#[derive(Debug, Default)]
pub struct WorkerTracker {
    // A session can also be used directly in Desktop. Only a delivered inbox item
    // returned by our own POST /prompt starts a managed turn.
    pending: HashMap<(String, String, String), PendingWorker>,
    /// Tracked root workers keyed by (connection_id, session_id).
    roots: HashMap<(String, String), TrackedRoot>,
    /// Maps child session_id -> root session_id (within the same connection).
    child_to_root: HashMap<(String, String), String>,
}

#[derive(Debug)]
pub struct PendingWorker {
    pub project_dir: String,
    pub title: String,
    pub model: String,
}

#[derive(Debug)]
struct TrackedRoot {
    worker: ActiveWorker,
    started: std::time::Instant,
    root_running: bool,
    running_children: HashSet<String>,
    last_terminal: Option<WorkerStatus>,
    last_report: Option<WorkerReport>,
}

impl WorkerTracker {
    pub fn queue(
        &mut self,
        connection: String,
        session: String,
        inbox: String,
        work: PendingWorker,
    ) {
        self.pending.insert((connection, session, inbox), work);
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
            .remove(&(connection.clone(), session.clone(), inbox));
        if cancelled {
            return;
        }
        self.child_to_root
            .retain(|(cid, _), root| cid != &connection || root != &session);
        if let Some(work) = pending {
            self.register_worker(
                connection,
                session,
                work.project_dir,
                work.title,
                work.model,
            );
        } else if let Some(root) = self.roots.get_mut(&(connection, session)) {
            // A direct prompt superseded this turn before its terminal event.
            root.disarm();
        }
    }

    pub fn disconnect(&mut self, connection: &str) {
        self.pending.retain(|(cid, _, _), _| cid != connection);
        self.child_to_root.retain(|(cid, _), _| cid != connection);
        for root in self
            .roots
            .values_mut()
            .filter(|r| r.worker.connection_id == connection)
        {
            root.disarm();
        }
    }

    pub fn owns(&self, connection: &str, session: &str) -> bool {
        let key = (connection.to_owned(), session.to_owned());
        self.roots
            .get(&key)
            .or_else(|| {
                self.child_to_root
                    .get(&key)
                    .and_then(|id| self.roots.get(&(connection.to_owned(), id.clone())))
            })
            .is_some_and(TrackedRoot::active)
    }

    fn register_worker(
        &mut self,
        connection_id: String,
        session_id: String,
        project_dir: String,
        title: String,
        model: String,
    ) {
        let key = (connection_id.clone(), session_id.clone());
        let entry = self.roots.entry(key).or_insert_with(|| TrackedRoot {
            started: std::time::Instant::now(),
            worker: ActiveWorker {
                model: String::new(),
                elapsed_secs: 0,
                progress: None,
                connection_id,
                session_id,
                project_dir: project_dir.clone(),
                title: title.clone(),
                status: WorkerStatus::Running,
                active_children: 0,
            },
            root_running: true,
            running_children: HashSet::new(),
            last_terminal: None,
            last_report: None,
        });
        entry.started = std::time::Instant::now();
        entry.worker.model = model;
        entry.worker.elapsed_secs = 0;
        entry.worker.project_dir = project_dir;
        if !title.is_empty() {
            entry.worker.title = title;
        }
        entry.root_running = true;
        entry.running_children.clear();
        entry.worker.active_children = 0;
        entry.last_terminal = None;
        entry.last_report = None;
        entry.worker.status = WorkerStatus::Running;
    }

    /// Attaches a worker's explicit `report_to_kova` summary to the tracked root worker
    /// (also resolves child subagent session IDs back to their root worker).
    /// Returns the matched worker metadata if this session is tracked.
    pub fn record_report(
        &mut self,
        session_id: &str,
        report: WorkerReport,
    ) -> Option<(String, String, String, String)> {
        // Direct match on a tracked root worker.
        if let Some(root) = self
            .roots
            .values_mut()
            .find(|r| r.active() && r.worker.session_id == session_id)
        {
            root.last_report = Some(report);
            return Some((
                root.worker.connection_id.clone(),
                root.worker.session_id.clone(),
                root.worker.project_dir.clone(),
                root.worker.title.clone(),
            ));
        }
        // Match via child -> root mapping.
        let matched_root = self
            .child_to_root
            .iter()
            .find(|((_, child_sid), _)| child_sid == session_id)
            .map(|((cid, _), root_sid)| (cid.clone(), root_sid.clone()));
        if let Some(root_key) = matched_root {
            if let Some(root) = self.roots.get_mut(&root_key).filter(|r| r.active()) {
                root.last_report = Some(report);
                return Some((
                    root.worker.connection_id.clone(),
                    root.worker.session_id.clone(),
                    root.worker.project_dir.clone(),
                    root.worker.title.clone(),
                ));
            }
        }
        None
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
        let parent_key = (connection_id.to_string(), parent.to_string());
        let root_id = if self.roots.contains_key(&parent_key) {
            Some(parent.to_string())
        } else {
            self.child_to_root.get(&parent_key).cloned()
        };
        if let Some(root_id) = root_id {
            self.child_to_root
                .insert((connection_id.to_string(), session_id.to_string()), root_id);
        }
    }

    pub fn on_execution(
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

    fn disarm(&mut self) {
        if self.active() {
            self.worker.status = WorkerStatus::Interrupted;
            self.worker.elapsed_secs = self.started.elapsed().as_secs();
            self.worker.active_children = 0;
            self.root_running = false;
            self.running_children.clear();
            self.last_report = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(
            t.on_execution("local", "chat", ExecutionPhase::Succeeded)
                .unwrap()
                .report
                .is_some()
        );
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
            "/proj".into(),
            "Build".into(),
            "Default".into(),
        );
        tracker.on_session_created("local", "child1", Some("root"));
        assert!(tracker.on_execution("local", "child1", ExecutionPhase::Started).is_none());
        // Root pauses while child still runs -> WaitingOnChildren, no completion yet.
        assert!(tracker.on_execution("local", "root", ExecutionPhase::Succeeded).is_none());
        assert_eq!(tracker.snapshot()[0].status, WorkerStatus::WaitingOnChildren);
        // Child finishes -> completion fires.
        let done = tracker
            .on_execution("local", "child1", ExecutionPhase::Succeeded)
            .expect("should complete when last child finishes");
        assert_eq!(done.session_id, "root");
        assert_eq!(done.status, WorkerStatus::Succeeded);
    }
}
