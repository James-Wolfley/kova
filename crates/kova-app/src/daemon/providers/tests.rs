use super::*;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::IntoResponse,
};
use kova_core::providers::Login;
use serde_json::{Value, json};

#[test]
fn exact_brain_only_even_when_managed_is_absent_from_paired_servers() {
    let mut config = kova_core::KovaConfig::default();
    config.brain.connection_id = Some("managed".into());
    config.target.connection_id = Some("worker".into());
    let target = Target::selected(&config).unwrap();
    let mut clients = HashMap::from([(
        "worker".into(),
        OpenCodeClient::new("http://worker.invalid", None).unwrap(),
    )]);
    assert!(selected(&config, &clients, &target).is_none());
    clients.insert(
        "managed".into(),
        OpenCodeClient::new("http://brain.invalid", None).unwrap(),
    );
    assert_eq!(
        selected(&config, &clients, &target).unwrap().base_url(),
        "http://brain.invalid"
    );
    config.brain.project_dir = "/changed".into();
    assert!(selected(&config, &clients, &target).is_none());
    config.brain.connection_id = None;
    assert!(selected(&config, &clients, &target).is_none());
}

const DIR: &str = "/remote/brain project";
async fn mock(req: Request<Body>) -> axum::response::Response {
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, 4096).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let path = parts.uri.path();
    if path.starts_with("/api/credential") {
        assert!(parts.uri.query().is_none());
    } else {
        assert_eq!(
            parts.uri.query(),
            Some("location%5Bdirectory%5D=%2Fremote%2Fbrain+project")
        );
    }
    assert!(parts.headers.contains_key("authorization"));
    let integration = json!({"id":"custom","name":"Custom","methods":[
        {"type":"key"},{"type":"external","id":"profile"},{"type":"oauth","id":"browser"},{"type":"command","id":"cli"}
    ]});
    let data = match (parts.method.as_str(), path) {
        ("GET", "/api/integration") => json!([integration]),
        ("GET", "/api/integration/custom") => integration,
        ("GET", "/api/provider") => json!([{"name":"Custom","headers":{"key":"private"}}]),
        ("GET", "/api/credential") => {
            json!([{"id":"cred","integrationID":"custom","active":true,"label":"work","value":{"key":"private"}}])
        }
        ("POST", "/api/integration/custom/connect/key") => {
            if body["key"] == "bad" {
                return (StatusCode::BAD_REQUEST, "private").into_response();
            }
            assert_eq!(body, json!({"key":"private","answer":{"region":"west"}}));
            Value::Null
        }
        ("POST", "/api/integration/custom/connect/external") => {
            assert_eq!(body, json!({"methodID":"profile"}));
            Value::Null
        }
        ("POST", "/api/integration/custom/connect/oauth") => {
            assert_eq!(body, json!({"methodID":"browser"}));
            json!({"attemptID":"a","url":"https://auth.invalid/?state=private","instructions":"Sign in","mode":"code"})
        }
        ("POST", "/api/integration/custom/connect/command") => {
            assert_eq!(body, json!({"methodID":"cli"}));
            json!({"attemptID":"a"})
        }
        ("GET", "/api/integration/custom/connect/oauth/a") => json!({"status":"complete"}),
        ("GET", "/api/integration/custom/connect/command/a") => {
            json!({"status":"pending","message":"private"})
        }
        ("GET", "/api/integration/custom/connect/command/device") => {
            json!({"status":"pending","message":"private https://auth.invalid/device ABCD-1234"})
        }
        ("GET", "/api/integration/custom/connect/oauth/failure") => {
            json!({"status":"failed","message":"private"})
        }
        ("GET", "/api/integration/custom/connect/oauth/expired") => {
            json!({"status":"expired"})
        }
        ("POST", "/api/integration/custom/connect/oauth/a/complete") => {
            assert_eq!(body, json!({"code":"private"}));
            Value::Null
        }
        (
            "DELETE",
            "/api/integration/custom/connect/command/a"
            | "/api/integration/custom/connect/oauth/a"
            | "/api/credential/cred",
        )
        | ("POST", "/api/credential/cred/activate") => Value::Null,
        ("PATCH", "/api/credential/cred") => {
            assert_eq!(body, json!({"label":"new"}));
            Value::Null
        }
        _ => panic!("unexpected route"),
    };
    if data.is_null() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        Json(json!({"data":data})).into_response()
    }
}

#[tokio::test]
async fn expired_sign_in_and_denied_key_require_explicit_retry() {
    use axum::routing::{get, post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let app = Router::new()
        .route(
            "/api/integration/test",
            get(|| async {
                Json(json!({"data":{"id":"test","name":"Test","methods":[{"type":"key"}]}}))
            }),
        )
        .route(
            "/api/integration/test/connect/oauth/old",
            get(|| async { (StatusCode::GONE, "private response") }),
        )
        .route(
            "/api/integration/test/connect/key",
            post(move |Json(body): Json<Value>| {
                count.fetch_add(1, Ordering::SeqCst);
                async move {
                    if body["key"] == "replacement" {
                        StatusCode::NO_CONTENT.into_response()
                    } else {
                        (StatusCode::UNAUTHORIZED, "private response").into_response()
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client =
        OpenCodeClient::new(format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let run = |action| client.provider_action(DIR, action);
    let attempt = kova_core::providers::Attempt {
        integration: "test".into(),
        id: "old".into(),
        command: false,
    };
    assert!(matches!(
        run(Action::Status(attempt)).await,
        Ok(Reply::Expired)
    ));
    let key = |value: &str| Action::Connect {
        integration: "test".into(),
        method: Login::Key(value.into()),
        answer: Default::default(),
    };
    let error = run(key("expired")).await.unwrap_err();
    assert!(error.contains("denied access"));
    assert!(!error.contains("private"));
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    assert!(matches!(run(key("replacement")).await, Ok(Reply::Changed)));
    assert_eq!(writes.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn v2_sign_in_and_account_contract() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = OpenCodeClient::new(
        format!("http://{}", listener.local_addr().unwrap()),
        Some("test".into()),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().fallback(mock))
            .await
            .unwrap()
    });
    let run = |action| client.provider_action(DIR, action);
    let catalog = run(Action::Discover).await.unwrap();
    assert!(!serde_json::to_string(&catalog).unwrap().contains("private"));
    let Reply::Catalog(catalog) = catalog else {
        panic!()
    };
    assert_eq!(catalog.accounts.unwrap().len(), 1);
    assert_eq!(catalog.providers.len(), 1);
    let connect = |method| Action::Connect {
        integration: "custom".into(),
        answer: if matches!(method, Login::Key(_)) {
            json!({"region":"west"}).as_object().unwrap().clone()
        } else {
            Default::default()
        },
        method,
    };
    let key = connect(Login::Key("private".into()));
    assert!(!format!("{key:?}").contains("private"));
    assert!(
        !run(connect(Login::Key("bad".into())))
            .await
            .unwrap_err()
            .contains("private")
    );
    assert!(
        run(connect(Login::OAuth("unsupported".into())))
            .await
            .is_err()
    );
    for action in [
        key,
        connect(Login::External("profile".into())),
        Action::Activate("cred".into()),
        Action::Rename {
            id: "cred".into(),
            label: "new".into(),
        },
        Action::Remove("cred".into()),
    ] {
        assert!(matches!(run(action).await, Ok(Reply::Changed)));
    }
    for login in [Login::OAuth("browser".into()), Login::Command("cli".into())] {
        let start = run(connect(login)).await.unwrap();
        assert!(!format!("{start:?}").contains("private"));
        let Reply::Started { attempt, browser } = start else {
            panic!()
        };
        if attempt.command {
            assert!(browser.is_none());
            assert!(matches!(
                run(Action::Status(attempt.clone())).await,
                Ok(Reply::Pending { prompt: None })
            ));
        } else {
            assert_eq!(browser.unwrap().mode, "code");
            assert!(matches!(
                run(Action::Complete {
                    attempt: attempt.clone(),
                    code: "private".into()
                })
                .await,
                Ok(Reply::Submitted)
            ));
            assert!(matches!(
                run(Action::Status(attempt.clone())).await,
                Ok(Reply::Changed)
            ));
        }
        assert!(matches!(
            run(Action::Cancel(attempt)).await,
            Ok(Reply::Cancelled)
        ));
    }
    let status = |id: &str| {
        Action::Status(kova_core::providers::Attempt {
            integration: "custom".into(),
            id: id.into(),
            command: id == "device",
        })
    };
    let device = run(status("device")).await.unwrap();
    assert!(!serde_json::to_string(&device).unwrap().contains("private"));
    assert!(
        matches!(device,Reply::Pending {prompt:Some(p)} if p.code.as_deref()==Some("ABCD-1234"))
    );
    assert!(matches!(run(status("expired")).await, Ok(Reply::Expired)));
    assert!(matches!(run(status("failure")).await, Ok(Reply::Failed)));
    assert!(run(Action::Remove("../bad".into())).await.is_err());
    server.abort();
}
