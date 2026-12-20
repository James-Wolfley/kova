use super::*;
use anyhow::{Context, ensure};
use std::path::{Path, PathBuf};

fn project_path(home: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        name.starts_with(char::is_alphanumeric)
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || "-_. ".contains(c))
            && !name.ends_with(['.', ' ']),
        "Supply a project name without a path"
    );
    Ok(home.join("Projects").join(name))
}

fn create_project_folder(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path.parent().context("Missing project root")?)?;
    std::fs::create_dir(path).with_context(|| {
        format!(
            "Could not create {}. Never overwrite an existing project.",
            path.display()
        )
    })
}

fn verify_lead(expected: &ModelRef, actual: Option<&ModelRef>) -> Result<()> {
    ensure!(
        actual.is_some_and(|m| m.key() == expected.key()
            && expected
                .effective_variant()
                .is_none_or(|v| m.variant.as_ref() == Some(&v))),
        "Could not verify the requested lead model. No task sent."
    );
    Ok(())
}

// Keep session creation independent of target persistence and prompt delivery.
// Non-Git directories may share a project ID, so verify the exact directory.
async fn open_project(
    client: &OpenCodeClient,
    path: PathBuf,
    name: &str,
    model: &ModelRef,
) -> Result<kova_opencode::SessionSummary> {
    let dir = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        create_project_folder(&path)?;
        Ok(path.canonicalize()?)
    })
    .await??;
    let dir = dir.to_str().context("Invalid project path")?;
    let created = client
        .create_session(dir, None, Some(model), Some(name))
        .await
        .map_err(|_| {
            anyhow::anyhow!("Created {dir}. Session creation unconfirmed. Check search_sessions.")
        })?;
    let sid = created.id;
    let session = client
        .inspect_session(&sid, false)
        .await
        .map_err(|_| {
            anyhow::anyhow!("Created {dir}, session {sid}. Inspection failed. No task sent.")
        })?
        .session;
    ensure!(
        session.directory == dir && !session.busy,
        "Unexpected project or busy session {sid}. No task sent."
    );
    verify_lead(model, session.model.as_ref()).with_context(|| {
        format!("Created {dir}, session {sid}. Lead verification failed. No task sent.")
    })?;
    Ok(session)
}

impl DaemonCore {
    pub(super) async fn start_project(&self, args: &Value) -> Result<Value> {
        ensure!(
            args.as_object().is_some_and(|fields| fields
                .keys()
                .all(|k| matches!(k.as_str(), "name" | "model" | "prompt"))),
            "start_project accepts only name, model and prompt"
        );
        let name = args["name"]
            .as_str()
            .context("Missing project name")?
            .trim();
        let path = project_path(&dirs::home_dir().context("Missing home directory")?, name)?;
        let prompt = args
            .get("prompt")
            .map(|_| worker_prompt(args, &[]))
            .transpose()
            .map_err(anyhow::Error::msg)?;
        let (target, client, cid) = {
            let inner = self.inner.read().await;
            let target = inner.config.target.clone();
            let cid = target
                .connection_id
                .clone()
                .context("Select a local server first")?;
            let client = inner
                .clients
                .get(&cid)
                .cloned()
                .context("Target server unavailable")?;
            (target, client, cid)
        };
        let url = reqwest::Url::parse(client.base_url())?;
        ensure!(
            matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
            "Creating a project requires a local OpenCode server"
        );
        let model = match args.get("model") {
            Some(value) => {
                let key = value.as_str().context("Expected provider/model")?;
                let (provider, id) = key
                    .split_once('/')
                    .context("Use the exact provider/model")?;
                ModelRef {
                    provider_id: provider.into(),
                    model_id: id.into(),
                    variant: None,
                }
            }
            None => target
                .model
                .clone()
                .context("Which lead model should the project use?")?,
        };
        let models = match client.list_models(None).await {
            Ok(models) if !models.is_empty() => models,
            _ => client
                .list_models(target.project_dir.as_deref())
                .await
                .map_err(|_| anyhow::anyhow!("Cannot check models"))?,
        };
        ensure!(
            models.iter().any(|m| m.key() == model.key()),
            "Unknown lead. Check list_inventory for the exact provider/model."
        );
        let session = open_project(&client, path, name, &model).await?;
        let sid = session.id;
        let dir = session.directory;
        {
            let mut inner = self.inner.write().await;
            ensure!(
                inner.config.target == target && inner.config.project_routing,
                "Target changed. Created {dir}, session {sid}. No task sent."
            );
            let mut config = inner.config.clone();
            config.target.project_dir = Some(dir.clone());
            config.target.session_id = Some(sid.clone());
            config.target.model = Some(model.clone());
            config.target.agent = None;
            config.save(&self.paths).with_context(|| {
                format!("Created {dir}, session {sid}. Could not save target. No task sent.")
            })?;
            inner.config = config;
        }
        self.publish_snapshot().await;
        if let Some(prompt) = prompt {
            return self
                .dispatch_task(
                    json!({"connection":cid,"project":dir,"session_id":sid,"prompt":prompt,
                        "expected_model":session.model}),
                )
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Created {dir}, session {sid}. Delivery unconfirmed: {e}. Do not resend."
                    )
                });
        }
        Ok(
            json!({"project_dir":dir,"connection":cid,"session_id":sid,"model":model.display(),"dispatched":false}),
        )
    }
}

#[tokio::test]
async fn setup_only_opens_the_exact_non_git_folder_without_sending_work() {
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    use std::sync::atomic::AtomicUsize;

    let home = tempfile::tempdir().unwrap();
    let path = project_path(&home.path().canonicalize().unwrap(), "New Project").unwrap();
    let model = ModelRef {
        provider_id: "openai".into(),
        model_id: "gpt-6.3-astra".into(),
        variant: None,
    };
    let result = json!({"data":{"id":"ses_new","projectID":"global","location":{"directory":path},
        "model":{"providerID":"openai","id":"gpt-6.3-astra"},"time":{"updated":1}}});
    let unexpected = Arc::new(AtomicUsize::new(0));
    let count = unexpected.clone();
    let app = Router::new()
        .route(
            "/api/session",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["model"]["id"], "gpt-6.3-astra");
                assert_eq!(body["model"]["providerID"], "openai");
                assert!(body.get("prompt").is_none());
                Json(json!({"data":{"id":"ses_new"}}))
            }),
        )
        .route(
            "/api/session/ses_new",
            get(move || async move { Json(result) }),
        )
        .route(
            "/api/session/active",
            get(|| async { Json(json!({"data":{}})) }),
        )
        .route(
            "/api/session/ses_new/permission",
            get(|| async { Json(json!({"data":[]})) }),
        )
        .route(
            "/api/session/ses_new/form",
            get(|| async { Json(json!({"data":[]})) }),
        )
        .fallback(move || async move {
            count.fetch_add(1, Ordering::SeqCst);
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client =
        OpenCodeClient::new(format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let session = open_project(&client, path.clone(), "New Project", &model)
        .await
        .unwrap();
    assert_eq!(session.id, "ses_new");
    assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
    let other = project_path(home.path(), "Other").unwrap();
    assert!(open_project(&client, other, "Other", &model).await.is_err());
    assert_eq!(unexpected.load(Ordering::SeqCst), 0);
    server.abort();
}

#[test]
fn project_creation_rejects_paths_and_existing_directories() {
    let home = tempfile::tempdir().unwrap();
    for name in [
        "",
        ".",
        "..",
        "../other",
        "/absolute",
        "a/b",
        "a\\b",
        ".git",
    ] {
        assert!(project_path(home.path(), name).is_err());
    }
    let path = project_path(home.path(), "GearSpec").unwrap();
    std::fs::create_dir_all(&path).unwrap();
    assert!(create_project_folder(&path).is_err());
    assert!(!path.join(".git").exists());
}

#[test]
fn project_requires_verified_lead() {
    let lead = ModelRef {
        provider_id: "openai".into(),
        model_id: "gpt-6.3-astra".into(),
        variant: None,
    };
    assert!(verify_lead(&lead, Some(&lead)).is_ok());
    assert!(verify_lead(&lead, None).is_err());
    let other = ModelRef {
        provider_id: "wolfwire".into(),
        ..lead.clone()
    };
    assert!(verify_lead(&lead, Some(&other)).is_err());
    let high = ModelRef {
        variant: Some("high".into()),
        ..lead.clone()
    };
    assert!(verify_lead(&high, Some(&lead)).is_err());
}
