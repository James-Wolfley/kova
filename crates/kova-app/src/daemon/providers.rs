use super::{ControlResponse, DaemonCore};
use kova_core::providers::{Action, Reply, Target};
use kova_opencode::OpenCodeClient;
use std::collections::HashMap;
use std::time::Duration;

fn selected(
    config: &kova_core::KovaConfig,
    clients: &HashMap<String, OpenCodeClient>,
    target: &Target,
) -> Option<OpenCodeClient> {
    let current = Target::selected(config)?;
    if &current != target {
        return None;
    }
    clients.get(&current.connection_id).cloned()
}

impl DaemonCore {
    pub(super) async fn provider_request(&self, target: Target, action: Action) -> ControlResponse {
        let unavailable = || ControlResponse::Error {
            message: "Selected Brain unavailable or changed. Check the server and project.".into(),
        };
        let client = {
            let inner = self.inner.read().await;
            let Some(client) = selected(&inner.config, &inner.clients, &target) else {
                return unavailable();
            };
            client
        };
        let refresh = !matches!(action, Action::ReloadAccounts);
        let reply = match client.provider_action(&target.directory, action).await {
            Ok(reply) => reply,
            Err(message) => {
                return ControlResponse::Error {
                    message: message.into(),
                };
            }
        };
        // Refresh only the Brain models. General inventory refresh can prefer the
        // worker directory and requires local filesystem access to remote paths.
        let mut refreshed = None;
        if refresh && matches!(reply, Reply::Catalog(_) | Reply::Changed) {
            let models = tokio::time::timeout(
                Duration::from_secs(12),
                client.list_models(Some(&target.directory)),
            )
            .await;
            let mut inner = self.inner.write().await;
            if Target::selected(&inner.config).as_ref() != Some(&target)
                || inner
                    .clients
                    .get(&target.connection_id)
                    .map(|c| c.base_url())
                    != Some(client.base_url())
            {
                return unavailable();
            }
            refreshed = models.ok().and_then(Result::ok);
            // A worker on the same server may use a different model catalog.
            // Return the Brain list privately and leave the worker cache intact.
            if inner.config.target.connection_id.as_ref() == Some(&target.connection_id)
                && inner
                    .config
                    .target
                    .project_dir
                    .as_ref()
                    .is_some_and(|dir| dir != &target.directory)
            {
                return ControlResponse::Provider {
                    reply,
                    models: refreshed,
                };
            }
            let inv = inner
                .inventories
                .entry(target.connection_id.clone())
                .or_default();
            inv.connection_id = target.connection_id;
            match &refreshed {
                Some(models) => {
                    inv.connected = true;
                    inv.models = models.clone();
                    inv.last_error = None;
                }
                _ => {
                    inv.last_error =
                        Some("Brain model refresh failed. Refresh providers to retry.".into())
                }
            }
            drop(inner);
            self.publish_snapshot().await;
        }
        ControlResponse::Provider {
            reply,
            models: refreshed,
        }
    }
}

#[cfg(test)]
mod tests;
