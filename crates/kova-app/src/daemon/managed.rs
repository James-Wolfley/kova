use super::*;
use anyhow::ensure;
#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
use anyhow::Context;
#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
use kova_core::BrainConfig;
#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
use kova_opencode::{installer, managed::ManagedRuntime};
#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
use std::path::Path;
use std::path::PathBuf;

pub(super) const ID: &str = "@managed";

#[cfg(not(any(target_os = "linux", all(windows, target_arch = "x86_64"))))]
const UNSUPPORTED: &str = "Managed OpenCode requires Linux or Windows x64. Pair an OpenCode server instead.";

pub(super) fn selected(config: &KovaConfig) -> bool {
    config.brain.connection_id.as_deref() == Some(ID)
}

fn project(paths: &KovaPaths) -> PathBuf {
    paths.data_dir.join("managed").join("assistant")
}

pub(super) fn validate(config: &KovaConfig, paths: &KovaPaths) -> Result<()> {
    ensure!(
        config.connection(ID).is_none() && config.target.connection_id.as_deref() != Some(ID),
        "Managed OpenCode is reserved for the Brain"
    );
    #[cfg(not(any(target_os = "linux", all(windows, target_arch = "x86_64"))))]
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

#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
pub(crate) fn switch(config: &mut KovaConfig, paths: &KovaPaths, enable: bool) -> Result<()> {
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

#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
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

#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
impl Supervisor {
    pub(super) async fn pause(&mut self) {
        self.stop().await;
        self.attempts = 0;
        self.retry = None;
    }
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

#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
async fn verified(root: PathBuf) -> Result<PathBuf> {
    tokio::task::spawn_blocking(move || installer::current(&root)).await?
}

#[cfg(not(any(target_os = "linux", all(windows, target_arch = "x86_64"))))]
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

#[cfg(any(target_os = "linux", all(windows, target_arch = "x86_64")))]
impl DaemonCore {
    fn runtime_dir(&self) -> PathBuf {
        self.paths.data_dir.join("runtime").join("opencode")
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

    async fn launch(&self, state: &mut Supervisor) -> Result<()> {
        let child = installer::start(&self.paths.data_dir).await?;
        state.installed = Some(true);
        let bind = self.inner.read().await.config.brain.mcp_bind.clone();
        init_or_adopt_brain_project(&project(&self.paths), &bind, true)?;
        self.select_mode(true).await?;
        self.attach_managed(state, child).await;
        Ok(())
    }

    async fn attach_managed(&self, state: &mut Supervisor, child: ManagedRuntime) {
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
    }

    async fn upgrade_managed(&self, state: &mut Supervisor, source: Option<&Path>) -> Result<()> {
        let runtime = self.runtime_dir();
        ensure!(
            selected(&self.inner.read().await.config) && state.child.is_some(),
            "Start the managed Brain before upgrading"
        );
        ensure!(
            installer::upgrade_available(&runtime),
            "No tested managed OpenCode upgrade available"
        );
        // Stage while the current server is available. Recheck idleness after I/O.
        let staged = installer::stage_release(&runtime, source).await?;
        let _send = self.brain_send.try_lock().context("Brain is busy")?;
        let client = state
            .child
            .as_ref()
            .context("Managed Brain stopped")?
            .client();
        let directory = project(&self.paths);
        let sessions = tokio::time::timeout(
            Duration::from_secs(10),
            client.list_sessions(Some(directory.to_str().context("Invalid assistant path")?)),
        )
        .await?
        .map_err(|_| anyhow::anyhow!("Cannot check managed history"))?;
        let history: Vec<_> = sessions.into_iter().map(|s| s.id).collect();
        ensure!(client.sessions_idle().await?, "Managed OpenCode is busy");
        let session = {
            let inner = self.inner.read().await;
            ensure!(
                selected(&inner.config)
                    && inner.quiet()
                    && !inner.approvals.iter().any(|a| a.connection_id == ID),
                "Finish the current turn before upgrading"
            );
            inner.config.brain.session_id.clone()
        };
        self.detach_managed().await;
        state.stop().await;
        state.attempts = 0;
        state.retry = None;
        let result =
            installer::upgrade(&self.paths.data_dir, staged, session.as_deref(), &history).await;
        let child = match result {
            Ok(child) => child,
            Err(err) => {
                // Normal startup also retries any interrupted recovery.
                let child = installer::start(&self.paths.data_dir)
                    .await
                    .context("Managed upgrade failed and recovery needs attention")?;
                self.attach_managed(state, child).await;
                return Err(err.context("Managed upgrade failed. Restarted the verified runtime"));
            }
        };
        self.attach_managed(state, child).await;
        Ok(())
    }

    async fn pair_local(&self, source: Option<String>) -> Result<()> {
        let local = crate::local_opencode::discover(self.paths.data_dir.clone()).await;
        let expected: crate::local_opencode::Local = serde_json::from_str(source.as_deref().context("Refresh status and confirm the CLI path.")?)?;
        let cli = local.cli.context("OpenCode CLI no longer found. Refresh status.")?;
        ensure!(expected.cli.as_deref() == Some(cli.as_path()) && expected.running == local.running && !local.incompatible,
            "OpenCode location changed. Refresh status and confirm the new path.");
        ensure!(!selected(&self.inner.read().await.config), "Return to paired mode first.");
        let base = crate::local_opencode::start(&cli).await?;
        if let Some(expected) = local.running {
            ensure!(expected == base, "The service address changed. Refresh status and confirm again.");
        }
        let saved = self.inner.read().await.config.connections.iter()
            .find(|c| crate::local_opencode::same_server(&c.base_url, &base)).cloned();
        if let Some(conn) = saved {
            let client = OpenCodeClient::new(&conn.base_url, load_token(&self.paths, &conn.id)?)?;
            client.check_compatibility().await.context("Check your saved pairing in Connections.")?;
            self.attach_connection(&conn).await;
            self.publish_snapshot().await;
            return Ok(());
        }
        let paired = crate::local_opencode::pair(&cli, &base).await?;
        let conn = {
            let mut inner = self.inner.write().await;
            ensure!(!selected(&inner.config), "Return to paired mode first.");
            ensure!(!inner.config.connections.iter().any(|c|
                crate::local_opencode::same_server(&c.base_url, &paired.base_url)),
                "This server is already paired. Refresh its connection in Connections.");
            let mut next = inner.config.clone();
            let mut name = "Local OpenCode".to_owned();
            let mut number = 1;
            while next.connection(&slugify(&name)).is_some() || self.paths.token_file(&slugify(&name)).try_exists()? {
                number += 1;
                name = format!("Local OpenCode {number}");
            }
            let conn = ServerConnection { id: slugify(&name), name, base_url: paired.base_url };
            next.upsert_connection(conn.clone());
            save_token(&self.paths, &conn.id, paired.token.as_deref().context("Missing pairing token")?)?;
            if let Err(error) = next.save(&self.paths) {
                let _ = delete_token(&self.paths, &conn.id);
                return Err(error.into());
            }
            inner.config = next;
            conn
        };
        self.attach_connection(&conn).await;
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
            "pair-local" => return self.pair_local(source).await,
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
            "upgrade" => {
                self.upgrade_managed(state, source.as_deref().map(Path::new))
                    .await?
            }
            "start" | "install" => {
                ensure!(state.child.is_none(), "Managed OpenCode is already running");
                let root = self.runtime_dir();
                state.installed = None;
                if action == "install" {
                    installer::install(&root, source.as_deref().map(Path::new)).await?;
                }
                self.launch(state).await?;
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
        let local = crate::local_opencode::discover(self.paths.data_dir.clone()).await;
        let status = json!({
            "local": local,
            "supported": true,
            "selected": selected(&self.inner.read().await.config),
            "project": project(&self.paths),
            "installed": state.installed.unwrap_or(false),
            "running": state.child.is_some(),
            "upgrade_available": state.child.is_some() && installer::upgrade_available(&self.runtime_dir()),
            "error": state.error,
            "download": cfg!(all(target_arch="x86_64", any(windows, all(target_os="linux", target_env="gnu")))),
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
            {
                let inner = self.inner.read().await;
                if state.closing || !selected(&inner.config) || inner.config.dictation.mode == VoiceMode::Dictation {
                    continue;
                }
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
        self.launch(state).await
    }
}

#[cfg(all(test, any(target_os = "linux", all(windows, target_arch = "x86_64"))))]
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
