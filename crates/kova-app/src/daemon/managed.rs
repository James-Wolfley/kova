use super::*;
use anyhow::ensure;
#[cfg(target_os = "linux")]
use anyhow::Context;
#[cfg(target_os = "linux")]
use kova_core::BrainConfig;
#[cfg(target_os = "linux")]
use kova_opencode::{installer, managed::ManagedRuntime};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;

pub(super) const ID: &str = "@managed";

#[cfg(not(target_os = "linux"))]
const UNSUPPORTED: &str = "Managed OpenCode requires Linux. Pair an OpenCode server instead.";

pub(super) fn selected(config: &KovaConfig) -> bool {
    config.brain.connection_id.as_deref() == Some(ID)
}

fn project(paths: &KovaPaths) -> PathBuf {
    paths.data_dir.join("managed/assistant")
}

pub(super) fn validate(config: &KovaConfig, paths: &KovaPaths) -> Result<()> {
    ensure!(
        config.connection(ID).is_none() && config.target.connection_id.as_deref() != Some(ID),
        "Managed OpenCode is reserved for the Brain"
    );
    #[cfg(not(target_os = "linux"))]
    ensure!(!selected(config), UNSUPPORTED);
    if selected(config) {
        ensure!(
            config.brain.project_dir == project(paths),
            "Unexpected managed assistant directory"
        );
    }
    Ok(())
}

pub(super) fn notebook(paths: &KovaPaths, managed: bool) -> Result<Notebook> {
    Notebook::open(&paths.state_dir.join(if managed {
        "managed-memory.sqlite3"
    } else {
        "working-memory.sqlite3"
    }))
}

#[cfg(target_os = "linux")]
fn switch(config: &mut KovaConfig, paths: &KovaPaths, enable: bool) -> Result<()> {
    if selected(config) == enable {
        return Ok(());
    }
    let mut next = config
        .inactive_brain
        .clone()
        .unwrap_or_else(|| BrainConfig {
            connection_id: enable.then(|| ID.to_owned()),
            project_dir: if enable {
                project(paths)
            } else {
                paths.default_brain_project_dir()
            },
            ..Default::default()
        });
    ensure!(
        (next.connection_id.as_deref() == Some(ID)) == enable,
        "Invalid saved Brain destination"
    );
    next.mcp_bind = config.brain.mcp_bind.clone();
    config.inactive_brain = Some(std::mem::replace(&mut config.brain, next));
    validate(config, paths)
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(super) struct Supervisor {
    child: Option<ManagedRuntime>,
    installed: Option<bool>,
    error: Option<String>,
    attempts: u8,
    started: Option<Instant>,
    retry: Option<Instant>,
    closing: bool,
}

#[cfg(target_os = "linux")]
impl Supervisor {
    async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.shutdown().await;
        }
    }

    pub(super) async fn shutdown(&mut self) {
        self.closing = true;
        self.stop().await;
    }
}

#[cfg(target_os = "linux")]
async fn verified(root: PathBuf) -> Result<PathBuf> {
    tokio::task::spawn_blocking(move || installer::current(&root)).await?
}

#[cfg(not(target_os = "linux"))]
impl DaemonCore {
    pub(super) async fn managed_request(
        &self,
        action: &str,
        _source: Option<String>,
    ) -> ControlResponse {
        if action != "status" {
            return ControlResponse::Error { message: UNSUPPORTED.into() };
        }
        let status = json!({
            "supported": false,
            "selected": false,
            "project": project(&self.paths),
            "installed": false,
            "running": false,
            "download": false,
            "error": UNSUPPORTED,
        });
        ControlResponse::Ok {
            message: Some(status.to_string()),
            snapshot: None,
        }
    }
}

#[cfg(target_os = "linux")]
impl DaemonCore {
    fn runtime_dir(&self) -> PathBuf {
        self.paths.data_dir.join("runtime/opencode")
    }

    async fn select_mode(&self, enable: bool) -> Result<()> {
        let _send = self.brain_send.try_lock().context("Brain is busy")?;
        let mut book = self.memory.lock().await;
        let mut inner = self.inner.write().await;
        if selected(&inner.config) == enable {
            return Ok(());
        }
        ensure!(
            inner.quiet(),
            "Finish the current turn before switching Brains"
        );
        let mut next = inner.config.clone();
        switch(&mut next, &self.paths, enable)?;
        let next_book = notebook(&self.paths, enable)?;
        next.save(&self.paths)?;
        *book = next_book;
        self.memory_version.fetch_add(1, Ordering::Relaxed);
        inner.config = next;
        inner.reset_brain_session();
        inner.recent_turns.clear();
        inner.gatekeeper_unavailable_at_ms = None;
        inner.health.brain = match inner
            .config
            .brain
            .connection_id
            .as_ref()
            .and_then(|id| inner.inventories.get(id))
        {
            Some(inv) if inv.connected => SubsystemHealth::ready("Connected".to_string()),
            _ => SubsystemHealth::issue("Waiting for a Brain connection".to_string()),
        };
        drop(inner);
        drop(book);
        *self.ambient_ring.lock().await = AmbientRingBuffer::default();
        self.publish_snapshot().await;
        Ok(())
    }

    async fn detach_managed(&self) {
        let mut inner = self.inner.write().await;
        if let Some(watcher) = inner.watchers.remove(ID) {
            watcher.abort();
        }
        inner.clients.remove(ID);
        inner.inventories.remove(ID);
        inner.approvals.retain(|a| a.connection_id != ID);
        if selected(&inner.config) {
            inner.reset_brain_session();
            inner.health.brain = SubsystemHealth::issue("Managed OpenCode stopped".to_owned());
        }
    }

    async fn launch(&self, state: &mut Supervisor, binary: &Path) -> Result<()> {
        let root = self.paths.data_dir.join("managed");
        let child = ManagedRuntime::start(binary, &root).await?;
        let bind = self.inner.read().await.config.brain.mcp_bind.clone();
        init_or_adopt_brain_project(&project(&self.paths), &bind, true)?;
        self.select_mode(true).await?;
        let client = child.client();
        state.child = Some(child);
        state.started = Some(Instant::now());
        state.error = None;
        if tokio::time::timeout(
            Duration::from_secs(15),
            self.attach_client(ID.into(), "managed OpenCode", client),
        )
        .await
        .is_err()
        {
            state.error =
                Some("OpenCode started. Refresh the model list in Brain settings.".into());
        }
        self.sync_memory().await;
        self.publish_snapshot().await;
        Ok(())
    }

    async fn manage(
        &self,
        state: &mut Supervisor,
        action: &str,
        source: Option<String>,
    ) -> Result<()> {
        ensure!(!state.closing, "Kova is shutting down");
        match action {
            "status" => {
                if state.installed.is_none() {
                    state.installed = Some(verified(self.runtime_dir()).await.is_ok());
                }
                return Ok(());
            }
            "stop" => {
                self.select_mode(false).await?;
                self.detach_managed().await;
                state.stop().await;
                state.error = None;
                self.sync_memory().await;
                self.publish_snapshot().await;
            }
            "start" | "install" => {
                ensure!(state.child.is_none(), "Managed OpenCode is already running");
                let root = self.runtime_dir();
                state.installed = None;
                let binary = if action == "install" {
                    installer::install(&root, source.as_deref().map(Path::new)).await?
                } else {
                    verified(root).await?
                };
                state.installed = Some(true);
                self.launch(state, &binary).await?;
            }
            _ => anyhow::bail!("Unknown managed Brain action"),
        }
        state.attempts = 0;
        state.retry = None;
        Ok(())
    }

    pub(super) async fn managed_request(
        &self,
        action: &str,
        source: Option<String>,
    ) -> ControlResponse {
        let mut state = self.managed.lock().await;
        if let Err(err) = self.manage(&mut state, action, source).await {
            return ControlResponse::Error {
                message: format!("{err:#}"),
            };
        }
        let status = json!({
            "supported": true,
            "selected": selected(&self.inner.read().await.config),
            "project": project(&self.paths),
            "installed": state.installed.unwrap_or(false),
            "running": state.child.is_some(),
            "error": state.error,
            "download": cfg!(all(target_os="linux", target_arch="x86_64", target_env="gnu")),
        });
        ControlResponse::Ok {
            message: Some(status.to_string()),
            snapshot: None,
        }
    }

    pub(super) async fn supervise_managed(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            tick.tick().await;
            let mut state = self.managed.lock().await;
            if state.closing || !selected(&self.inner.read().await.config) {
                continue;
            }
            if let Some(child) = &mut state.child {
                if child.is_running() {
                    if state
                        .started
                        .is_some_and(|t| t.elapsed() >= Duration::from_secs(120))
                    {
                        state.attempts = 0;
                    }
                    continue;
                }
                self.detach_managed().await;
                state.stop().await;
                state.error = Some(
                    "Managed OpenCode exited unexpectedly. Restart it in Brain settings.".into(),
                );
                self.publish_snapshot().await;
            }
            if state.attempts >= 4 || state.retry.is_some_and(|t| t > Instant::now()) {
                continue;
            }
            state.attempts += 1;
            let result = self.manage_start(&mut state).await;
            state.retry = Some(Instant::now() + Duration::from_secs(1 << state.attempts));
            if let Err(err) = result {
                state.error = Some(format!("{err:#}"));
                self.inner.write().await.health.brain =
                    SubsystemHealth::issue(format!("Managed OpenCode: {err}"));
                self.publish_snapshot().await;
            }
        }
    }

    async fn manage_start(&self, state: &mut Supervisor) -> Result<()> {
        let binary = verified(self.runtime_dir()).await;
        state.installed = Some(binary.is_ok());
        self.launch(state, &binary?).await
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn switching_preserves_each_session_across_restart() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let paths = KovaPaths {
            data_dir: tmp.path().join("data"),
            state_dir: tmp.path().join("state"),
            config_dir: tmp.path().join("config"),
            runtime_dir: tmp.path().join("runtime"),
        };
        let mut cfg = KovaConfig::default();
        cfg.brain.connection_id = Some("desktop".into());
        cfg.brain.session_id = Some("paired-chat".into());
        cfg.brain.project_dir = tmp.path().join("custom");
        let original = serde_json::to_value(&cfg.brain)?;
        switch(&mut cfg, &paths, true)?;
        assert!(cfg.brain.session_id.is_none() && cfg.brain.model.is_none());
        assert_eq!(cfg.brain.project_dir, project(&paths));
        cfg.brain.session_id = Some("private-chat".into());
        cfg.save(&paths)?;
        let mut cfg = KovaConfig::load(&paths)?;
        switch(&mut cfg, &paths, false)?;
        assert_eq!(serde_json::to_value(&cfg.brain)?, original);
        switch(&mut cfg, &paths, true)?;
        assert_eq!(cfg.brain.session_id.as_deref(), Some("private-chat"));
        cfg.remove_connection("desktop");
        switch(&mut cfg, &paths, false)?;
        assert!(cfg.brain.connection_id.is_none() && cfg.brain.session_id.is_none());
        Ok(())
    }
}
