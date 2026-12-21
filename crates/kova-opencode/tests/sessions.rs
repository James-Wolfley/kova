use kova_opencode::OpenCodeClient;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};

// Every expected GET is consumed once. Concurrent permission/form reads may arrive in either order.
async fn fixture(mut routes: Vec<(&'static str, Value)>) -> (OpenCodeClient, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        while !routes.is_empty() {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut socket).lines();
            let request = lines.next_line().await.unwrap().unwrap();
            while !lines.next_line().await.unwrap().unwrap().is_empty() {}
            let index = routes
                .iter()
                .position(|(path, _)| request == format!("GET /api/session{path} HTTP/1.1"))
                .unwrap_or_else(|| panic!("unexpected request: {request}"));
            let body = routes.remove(index).1.to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    (OpenCodeClient::new(url, None).unwrap(), server)
}

fn session(id: &str) -> Value {
    json!({
        "id":id, "projectID":"proj", "location":{"directory":"/my app"},
        "title":"A&B", "time":{"created":1,"updated":1700000000000_i64}
    })
}

#[tokio::test]
async fn steering_and_retry_use_native_delivery_and_stable_notice_ids() {
    use tokio::io::AsyncReadExt;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client =
        OpenCodeClient::new(format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
    let server = tokio::spawn(async move {
        for (sid, delivery, id) in [
            ("ses_worker", "steer", None),
            ("ses_worker", "queue", None),
            ("ses_brain", "queue", Some("msg_kova_msg_task")),
            ("ses_brain", "queue", Some("msg_kova_msg_task")),
            ("ses_brain", "queue", Some("msg_kova_user")),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).await.unwrap() > 0);
            }
            assert!(headers.starts_with(&format!("POST /api/session/{sid}/prompt ")));
            let length = headers
                .lines()
                .find_map(|l| {
                    l.to_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse::<usize>()
                        .ok()
                })
                .unwrap();
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).await.unwrap();
            let payload: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(payload["delivery"], delivery);
            assert_eq!(payload["id"].as_str(), id);
            if id == Some("msg_kova_user") {
                assert_eq!(payload["files"][0]["uri"], "data:text/plain;base64,QQ==");
            }
            let body = json!({"data":{"id":id.unwrap_or("msg_task")}}).to_string();
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    for mode in ["steer", "queue"] {
        client
            .worker_prompt("ses_worker", "update", mode)
            .await
            .unwrap();
    }
    for _ in 0..2 {
        client
            .completion_prompt("ses_brain", "done", "msg_task")
            .await
            .unwrap();
    }
    let file = kova_opencode::PromptFileAttachment {
        uri: "data:text/plain;base64,QQ==".into(),
        name: None,
        description: None,
    };
    assert_eq!(
        client.brain_prompt("ses_brain", "msg_kova_user", "question", &[file]).await.unwrap(),
        "msg_kova_user"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn recovery_requires_idle_empty_queue_and_no_approvals() {
    for state in ["empty", "orphan", "queued", "approval", "active", "busy"] {
        let mut info = session("ses_a");
        if state == "busy" {
            info["time"]["busy"] = json!(8);
            info["time"]["idle"] = json!(7);
        }
        let mut routes = vec![
            ("/ses_a", json!({"data":info})),
            ("/ses_a/permission", if state == "approval" {
                json!({"data":[{"sessionID":"ses_a"}]})
            } else { json!({"data":[]}) }),
            ("/ses_a/form", json!({"data":[]})),
            ("/active", if state == "active" {
                json!({"data":{"ses_a":{"type":"running"}}})
            } else { json!({"data":{}}) }),
        ];
        if matches!(state, "empty" | "orphan" | "queued") {
            routes.push(("/ses_a/inbox", if state == "queued" {
                json!({"data":[{"id":"msg_a"}]})
            } else { json!({"data":[]}) }));
        }
        if matches!(state, "empty" | "orphan") {
            routes.push(("/ses_a/message?order=desc&limit=1", if state == "empty" {
                json!({"data":[]})
            } else { json!({"data":[{"id":"msg_a","type":"user"}]}) }));
        }
        let (client, server) = fixture(routes).await;
        let expected = match state {
            "empty" => Some(None),
            "orphan" => Some(Some("msg_a".to_owned())),
            _ => None,
        };
        assert_eq!(client.brain_idle_head("ses_a").await.unwrap(), expected, "{state}");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn follows_opaque_cursor_past_fifty_and_checks_live_and_persisted_activity() {
    let mut rows: Vec<_> = (0..50).map(|i| session(&format!("ses_{i}"))).collect();
    rows[0]["time"]["busy"] = json!(10);
    rows[0]["time"]["idle"] = json!(8);
    rows[0]["outcome"] = json!("succeeded");
    rows[1]["time"]["busy"] = json!(8);
    rows[1]["time"]["idle"] = json!(10);
    rows[2]["time"]["busy"] = json!(9);
    let mut child = session("ses_child");
    child["parentID"] = json!("ses_0");
    let mut archived = session("ses_old");
    archived["time"]["archived"] = json!(42);
    let (client, server) = fixture(vec![
        (
            "?limit=50&order=desc&archived=false&parentID=null&search=A%26B&directory=%2Fmy+app",
            json!({"data":rows,"cursor":{"next":"a+/="}}),
        ),
        ("/active", json!({"data":{"ses_3":{"type":"running"}}})),
        (
            "?limit=50&cursor=a%2B%2F%3D",
            json!({"data":[child,archived,session("ses_50")],"cursor":{"next":null}}),
        ),
        ("/active", json!({"data":{}})),
    ])
    .await;
    let first = client
        .search_sessions(Some("A&B"), Some("/my app"), None)
        .await
        .unwrap();
    assert_eq!(first.items.len(), 50);
    assert!(first.items[0].busy);
    assert!(!first.items[1].busy);
    assert!(first.items[2].busy);
    assert!(first.items[3].busy);
    assert!(!first.items[4].busy);
    let last = client
        .search_sessions(Some("A&B"), Some("/my app"), first.next.as_deref())
        .await
        .unwrap();
    assert_eq!(last.items.len(), 1);
    assert_eq!(last.items[0].id, "ses_50");
    assert!(last.next.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn inspection_only_reads_visible_messages_on_request() {
    for excerpt in [false, true] {
        let mut routes = vec![
            ("/ses_a", json!({"data":session("ses_a")})),
            ("/ses_a/permission", json!({"data":[{"sessionID":"ses_a"}]})),
            ("/ses_a/form", json!({"data":[]})),
            ("/active", json!({"data":{"ses_a":{"type":"running"}}})),
        ];
        if excerpt {
            routes.push((
                "/ses_a/message?order=desc&limit=12",
                json!({"data":[
                    {"type":"assistant","content":[
                        {"type":"reasoning","text":"private"},
                        {"type":"tool","text":"private"},
                        {"type":"text","text":"done"}
                    ]},
                    {"type":"synthetic","text":"private"},
                    {"type":"user","text":"λ".repeat(500)}
                ],"cursor":{}}),
            ));
        }
        let (client, server) = fixture(routes).await;
        let result = client.inspect_session("ses_a", excerpt).await.unwrap();
        assert!(result.session.busy);
        assert_eq!(result.session.updated, 1700000000000);
        assert_eq!((result.pending_permissions, result.pending_forms), (1, 0));
        assert_eq!(result.excerpt.is_some(), excerpt);
        if let Some(messages) = result.excerpt {
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].role, "user");
            assert_eq!(messages[0].text, "λ".repeat(420));
            assert_eq!(messages[1].text, "done");
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn rejects_invalid_targets_before_reading_requests_or_messages() {
    let mut child = session("ses_a");
    child["parentID"] = json!("ses_parent");
    let mut archived = session("ses_a");
    archived["time"]["archived"] = json!(0);
    let mut missing = session("ses_a");
    missing["projectID"] = json!("");
    let mut moved = session("ses_a");
    moved["location"]["directory"] = json!("relative");
    let routes = [child, archived, missing, moved, session("ses_b")]
        .map(|row| ("/ses_a", json!({"data":row})));
    let (client, server) = fixture(routes.into()).await;
    assert!(client.inspect_session("ses_../active", true).await.is_err());
    for _ in 0..5 {
        assert!(client.inspect_session("ses_a", true).await.is_err());
    }
    server.await.unwrap();
}
