use super::*;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct TasksPanel {
    status: Status,
    pending: bool,
    picker: Option<Picker>,
    drafts: HashMap<String, TextEdit>,
}

impl TasksPanel {
    pub(super) fn has_drafts(&self) -> bool {
        self.drafts.values().any(|draft| !draft.text.is_empty())
    }
}

#[derive(Default, Deserialize)]
struct Status {
    attachments: Vec<Attachment>,
    focus: Option<String>,
}

#[derive(Deserialize)]
struct Attachment {
    handle: String,
    connection_id: String,
    session_id: String,
    title: String,
    directory: String,
    pinned: bool,
}

#[derive(Default)]
struct Picker {
    server: SelectState,
    connection: Option<String>,
    search: TextEdit,
    directory: TextEdit,
    id: TextEdit,
    results: Option<Results>,
    inspected: Option<Inspection>,
}

#[derive(Deserialize)]
struct Inspection {
    session: Session,
    #[serde(default)]
    pending_permissions: usize,
    #[serde(default)]
    pending_forms: usize,
    excerpt: Option<Vec<Message>>,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    text: String,
}

#[derive(Deserialize)]
struct Results {
    sessions: Vec<Session>,
    pages: Vec<Page>,
    errors: Vec<String>,
    #[serde(skip)]
    filters: Value,
}

#[derive(Deserialize)]
struct Page {
    connection: String,
    next: String,
}

#[derive(Deserialize)]
struct Session {
    #[serde(default)]
    connection: String,
    id: String,
    title: String,
    directory: String,
    busy: Option<bool>,
    project_id: Option<String>,
}

pub(super) async fn dispatch(
    paths: KovaPaths,
    handle: rune::AppHandle<UiState>,
    req: ControlRequest,
) {
    let response = tokio::time::timeout(
        Duration::from_secs(60),
        crate::ipc::send_request(&paths, &req),
    )
    .await;
    let ControlRequest::WorkerSession { action, args } = req else {
        return;
    };
    let result = match response {
        Ok(Ok(ControlResponse::Ok {
            message: Some(message),
            ..
        })) => serde_json::from_str(&message).map_err(|e| e.to_string()),
        Ok(Ok(ControlResponse::Error { message })) => Err(message),
        Ok(Ok(_)) => Err("Unexpected worker response.".into()),
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err("Worker request timed out. Check the chat before retrying.".into()),
    };
    handle.update(move |s, _| {
        s.tasks.pending = false;
        if let Err(error) = result.and_then(|data| {
            s.worker_reply(&action, args, data)
                .map_err(|e| e.to_string())
        }) {
            s.notice = Some((error, true));
        }
    });
}

impl UiState {
    fn worker_request(&mut self, action: &str, args: Value) {
        if self.tasks.pending {
            return;
        }
        let req = ControlRequest::WorkerSession {
            action: action.into(),
            args,
        };
        if self
            .cmd_tx
            .as_ref()
            .is_some_and(|tx| tx.send((req, None)).is_ok())
        {
            self.tasks.pending = true;
            self.notice = None;
        }
    }

    pub(super) fn refresh_attachments(&mut self) {
        self.worker_request("worker_status", json!({}));
    }

    fn worker_reply(&mut self, action: &str, args: Value, data: Value) -> serde_json::Result<()> {
        match action {
            "worker_status" => {
                let status: Status = serde_json::from_value(data)?;
                self.tasks
                    .drafts
                    .retain(|handle, _| status.attachments.iter().any(|a| &a.handle == handle));
                self.tasks.status = status;
            }
            "search_sessions" => {
                let Some(p) = &mut self.tasks.picker else {
                    return Ok(());
                };
                let mut results: Results = serde_json::from_value(data)?;
                if let Some(old) = &mut p.results
                    && args.get("cursor").is_some()
                {
                    for session in results.sessions {
                        if !old
                            .sessions
                            .iter()
                            .any(|s| s.id == session.id && s.connection == session.connection)
                        {
                            old.sessions.push(session);
                        }
                    }
                    if results.errors.is_empty() {
                        old.pages
                            .retain(|item| args["connection"] != item.connection);
                        old.pages.extend(results.pages);
                    }
                    old.errors = results.errors;
                } else {
                    results.filters = args;
                    p.results = Some(results);
                }
            }
            "inspect_session" => {
                let Some(p) = &mut self.tasks.picker else {
                    return Ok(());
                };
                let mut info: Inspection = serde_json::from_value(data)?;
                info.session.connection = args["connection"].as_str().unwrap_or_default().into();
                if args["excerpt"] != true {
                    info.excerpt = None;
                }
                p.inspected = Some(info);
            }
            _ => {
                if action == "attach_session" {
                    self.tasks.picker = None;
                }
                if action == "send_to_session" {
                    if let Some(handle) = args["handle"].as_str()
                        && self
                            .tasks
                            .drafts
                            .get(handle)
                            .is_some_and(|d| d.text == args["prompt"])
                    {
                        self.tasks.drafts.remove(handle);
                    }
                    self.panel.notice_due = None;
                    let message = if data["queued"] == true {
                        "Message queued after the current request."
                    } else if data["steered"] == true {
                        "Update sent for the worker's next model call."
                    } else {
                        "Message sent."
                    };
                    self.notice = Some((message.into(), false));
                } else {
                    self.refresh_attachments();
                }
            }
        }
        Ok(())
    }
}

fn action_button(k: &Kit, label: &str, action: &'static str, args: Value, disabled: bool) -> El {
    Button::new(label)
        .disabled(disabled)
        .on_press(move |s: &mut UiState| s.worker_request(action, args.clone()))
        .build(k)
}

pub(super) fn attachments(state: &UiState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let t = &state.tasks;
    let count = t.status.attachments.len();
    let mut rows = vec![
        row()
            .w_full()
            .center_y()
            .gap(8.)
            .child(
                hint(
                    if t.pending {
                        "Working…"
                    } else if count == 0 {
                        "No chats attached."
                    } else {
                        "Focus sets the destination for follow-ups."
                    },
                    k,
                )
                .grow(1.),
            )
            .child(
                Button::new("Refresh")
                    .variant(ButtonVariant::Ghost)
                    .disabled(t.pending)
                    .on_press(UiState::refresh_attachments)
                    .build(k),
            )
            .child(
                Button::new(if t.picker.is_some() {
                    "Close picker"
                } else {
                    "Attach existing chat"
                })
                .disabled(t.pending)
                .on_press(|s: &mut UiState| {
                    if s.tasks.picker.take().is_none() {
                        s.tasks.picker = Some(Picker::default());
                        s.worker_request("search_sessions", json!({}));
                    }
                })
                .build(k)
                .key("tasks-picker"),
            ),
    ];
    if let Some(p) = &t.picker {
        rows.push(picker(state, p, k, overlays));
    }
    for a in &t.status.attachments {
        let focused = t.status.focus.as_ref() == Some(&a.handle);
        let target = json!({"handle": a.handle});
        let mut buttons = row().center_y().gap(6.);
        let collapsed = cfg!(feature = "labs")
            && state.snapshot.config.panel.labs_compact_tasks
            && !focused
            && !t.drafts.contains_key(&a.handle);
        if collapsed {
            let handle = a.handle.clone();
            buttons = buttons.child(
                Button::new("Message")
                    .on_press(move |s: &mut UiState| {
                        s.tasks.drafts.entry(handle.clone()).or_default();
                    })
                    .build(k)
                    .key(format!("message-{}", a.handle)),
            );
        }
        if focused {
            buttons = buttons.child(Badge::new("Focused").variant(BadgeVariant::Accent).build(k));
        }
        buttons = buttons
            .child(action_button(
                k,
                if focused { "Clear focus" } else { "Focus" },
                "focus_session",
                if focused { json!({}) } else { target.clone() },
                t.pending,
            ))
            .child(action_button(
                k,
                if a.pinned { "Unpin" } else { "Pin" },
                "pin_session",
                json!({"handle":a.handle, "pinned":!a.pinned}),
                t.pending,
            ))
            .child(action_button(
                k,
                "Detach",
                "detach_session",
                target,
                t.pending,
            ));
        let header = setting_row(
            &a.title,
            &format!(
                "{} · {} · {}",
                state.server_name(&a.connection_id),
                a.directory,
                a.session_id
            ),
            buttons,
            k,
        )
        .key(format!("attachment-{}", a.handle));
        if collapsed {
            rows.push(header);
            continue;
        }
        let empty = TextEdit::default();
        let draft = t.drafts.get(&a.handle).unwrap_or(&empty);
        let handle = a.handle.clone();
        rows.push(
            col().w_full().gap(6.).child(header).child(
                row()
                    .w_full()
                    .center_y()
                    .gap(8.)
                    .child(
                        TextInput::new(draft)
                            .placeholder("Message this chat…")
                            .on_edit(move |s: &mut UiState| {
                                s.tasks.drafts.entry(handle.clone()).or_default()
                            })
                            .build(k)
                            .grow(1.)
                            .min_w(0.)
                            .key(format!("draft-{}", a.handle)),
                    )
                    .child(
                        action_button(
                            k,
                            "Send",
                            "send_to_session",
                            json!({"handle":a.handle, "prompt":draft.text}),
                            t.pending || draft.text.trim().is_empty(),
                        )
                        .key(format!("send-{}", a.handle)),
                    ),
            ),
        );
    }
    section_card("Attached chats", rows, k)
}

fn picker(state: &UiState, p: &Picker, k: &Kit, overlays: &mut Vec<El>) -> El {
    let pending = state.tasks.pending;
    let mut options = vec![SelectOption::new(NONE_ID, "All servers")];
    options.extend(
        state
            .snapshot
            .config
            .connections
            .iter()
            .map(|c| SelectOption::new(&c.id, &c.name).detail(&c.id)),
    );
    let select = Select::options("tasks-server", options)
        .label("Server")
        .appearance(SelectAppearance::Inline)
        .width(175.)
        .current(Some(p.connection.as_deref().unwrap_or(NONE_ID)))
        .open_state(&p.server, |s: &mut UiState| {
            &mut s.tasks.picker.as_mut().unwrap().server
        })
        .on_choose(|s: &mut UiState, id, _| {
            if s.tasks.pending {
                return;
            }
            let p = s.tasks.picker.as_mut().unwrap();
            p.connection = (id != NONE_ID).then(|| id.to_owned());
            p.results = None;
            p.inspected = None;
        })
        .build(k, overlays);
    let mut filters = json!({});
    if let Some(id) = &p.connection {
        filters["connection"] = json!(id);
    }
    for (name, edit) in [("search", &p.search), ("directory", &p.directory)] {
        if !edit.text.trim().is_empty() {
            filters[name] = json!(edit.text.trim());
        }
    }
    let mut body = col()
        .w_full()
        .gap(8.)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.)
                .child(select)
                .child(
                    TextInput::new(&p.search)
                        .placeholder("Search chats…")
                        .on_edit(|s: &mut UiState| &mut s.tasks.picker.as_mut().unwrap().search)
                        .build(k)
                        .grow(1.)
                        .min_w(0.),
                )
                .child(
                    Button::new("Search")
                        .disabled(pending)
                        .on_press(move |s: &mut UiState| {
                            let p = s.tasks.picker.as_mut().unwrap();
                            p.results = None;
                            p.inspected = None;
                            s.worker_request("search_sessions", filters.clone());
                        })
                        .build(k),
                ),
        )
        .child(
            TextInput::new(&p.directory)
                .placeholder("Project directory (optional)")
                .on_edit(|s: &mut UiState| &mut s.tasks.picker.as_mut().unwrap().directory)
                .build(k)
                .w_full(),
        )
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.)
                .child(
                    TextInput::new(&p.id)
                        .placeholder("Paste session ID and choose a server")
                        .on_edit(|s: &mut UiState| &mut s.tasks.picker.as_mut().unwrap().id)
                        .build(k)
                        .grow(1.)
                        .min_w(0.),
                )
                .child(
                    action_button(
                        k,
                        "Inspect ID",
                        "inspect_session",
                        json!({"connection":p.connection, "session_id":p.id.text.trim()}),
                        pending || p.connection.is_none() || p.id.text.trim().is_empty(),
                    )
                    .key("tasks-inspect-id"),
                ),
        );
    if let Some(info) = &p.inspected {
        body = body.child(session_row(state, &info.session, true, k));
        body = body.child(hint(
            &format!(
                "Project: {} · Pending permissions: {} · Questions: {}",
                info.session.project_id.as_deref().unwrap_or("Unknown"),
                info.pending_permissions,
                info.pending_forms
            ),
            k,
        ));
        if let Some(messages) = &info.excerpt {
            if messages.is_empty() {
                body = body.child(hint("No messages available.", k));
            }
            for message in messages {
                body = body.child(hint(&format!("{}: {}", message.role, message.text), k));
            }
        }
        return body.child(
            Button::new("Back to results")
                .disabled(pending)
                .on_press(|s: &mut UiState| {
                    let p = s.tasks.picker.as_mut().unwrap();
                    p.inspected = None;
                })
                .build(k),
        );
    }
    if let Some(results) = &p.results {
        for error in &results.errors {
            body = body.child(
                text(error)
                    .font(k.ty.ui_compact)
                    .color(k.c.danger.fg)
                    .wrap(),
            );
        }
        if results.sessions.is_empty() {
            body = body.child(hint("No matching chats.", k));
        }
        let mut list = col()
            .key("tasks-results")
            .w_full()
            .gap(8.)
            .max_h(300.)
            .scroll(ScrollSpec::default());
        for chat in &results.sessions {
            list = list.child(session_row(state, chat, false, k));
        }
        for page in &results.pages {
            if !page.next.is_empty() {
                let mut args = results.filters.clone();
                args["connection"] = json!(page.connection);
                args["cursor"] = json!(page.next);
                list = list.child(action_button(
                    k,
                    &format!("More from {}", state.server_name(&page.connection)),
                    "search_sessions",
                    args,
                    pending,
                ));
            }
        }
        body = body.child(list);
    }
    body
}

fn session_row(state: &UiState, chat: &Session, inspected: bool, k: &Kit) -> El {
    let pending = state.tasks.pending;
    let attached = state
        .tasks
        .status
        .attachments
        .iter()
        .any(|a| a.connection_id == chat.connection && a.session_id == chat.id);
    let mut args = json!({"connection":chat.connection, "session_id":chat.id});
    let attach = action_button(
        k,
        if attached { "Attached" } else { "Attach" },
        "attach_session",
        args.clone(),
        pending || attached,
    );
    if inspected {
        args["excerpt"] = json!(true);
    }
    let buttons = row()
        .center_y()
        .gap(6.)
        .child(action_button(
            k,
            if inspected { "Show excerpt" } else { "Inspect" },
            "inspect_session",
            args,
            pending,
        ))
        .child(attach.key(format!("attach-{}-{}", chat.connection, chat.id)));
    let busy = match chat.busy {
        Some(true) => "Busy · ",
        Some(false) => "Idle · ",
        None => "",
    };
    setting_row(
        &chat.title,
        &format!(
            "{busy}{} · {} · {}",
            state.server_name(&chat.connection),
            chat.directory,
            chat.id
        ),
        buttons,
        k,
    )
    .key(format!("session-{}-{}", chat.connection, chat.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tasks() -> UiState {
        let mut s = preview_state(NavPage::Tasks);
        s.snapshot.approvals.clear();
        s
    }

    #[test]
    fn headless_labs_rollout_and_compact_chats() {
        for dark in [false, true] {
            let mut rt = rune::Runtime::new(
                preview_state(NavPage::Appearance),
                view,
                (1100., 1000.),
                rune::Env::new(dark, 1.),
            );
            rt.frame(0.);
            rt.frame(0.016);
            assert_eq!(rt.find("setting-Labs").is_some(), cfg!(feature = "labs"));

            let mut s = tasks();
            assert!(!s.snapshot.config.panel.labs_compact_tasks);
            s.worker_reply(
                "worker_status",
                json!({}),
                json!({
                    "attachments":[{"handle":"w1","connection_id":"desktop","session_id":"ses_1",
                    "title":"Deploy tests","directory":"/projects/kova","pinned":false}]
                }),
            )
            .unwrap();
            let mut rt = rune::Runtime::new(s, view, (890., 530.), rune::Env::new(dark, 1.));
            rt.frame(0.);
            rt.frame(0.016);
            assert!(rt.find("draft-w1").is_some());
            rt.update(|s, _| s.snapshot.config.panel.labs_compact_tasks = true);
            rt.frame(0.1);
            assert_eq!(rt.find("draft-w1").is_none(), cfg!(feature = "labs"));
            if cfg!(feature = "labs") {
                let (x, y) = rt.find("message-w1").unwrap();
                assert!(x < 890. && y < 530.);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.2);
                assert!(rt.find("draft-w1").is_some());
                rt.update(|s, _| s.tasks.drafts.clear());
                rt.frame(0.3);
                assert!(rt.find("draft-w1").is_none());
            }
            rt.update(|s, _| s.snapshot.config.panel.labs_compact_tasks = false);
            rt.frame(0.4);
            assert!(rt.find("draft-w1").is_some());
        }
    }

    #[test]
    fn labs_preference_round_trips_locally() {
        use kova_core::KovaConfig;

        let dir = tempfile::tempdir().unwrap();
        let paths = KovaPaths {
            config_dir: dir.path().join("config"),
            data_dir: dir.path().join("data"),
            state_dir: dir.path().join("state"),
            runtime_dir: dir.path().join("run"),
        };
        let mut config = KovaConfig::default();
        for enabled in [true, false] {
            config.panel.labs_compact_tasks = enabled;
            config.save(&paths).unwrap();
            config = KovaConfig::load(&paths).unwrap();
            assert_eq!(config.panel.labs_compact_tasks, enabled);
        }
    }

    #[test]
    fn headless_picker_and_explicit_send_in_both_themes() {
        for dark in [false, true] {
            for sending in [false, true] {
                let mut s = tasks();
                let (tx, rx) = std_mpsc::channel();
                s.cmd_tx = Some(tx);
                let (key, expected, payload) = if sending {
                    s.worker_reply("worker_status",json!({}), json!({
                        "attachments":[{"handle":"w1","connection_id":"desktop","session_id":"ses_1",
                        "title":"Deploy tests","directory":"/projects/kova","pinned":true}],"focus":"w1"
                    })).unwrap();
                    s.tasks
                        .drafts
                        .insert("w1".into(), TextEdit::new("Check tests"));
                    (
                        "send-w1",
                        "send_to_session",
                        json!({"handle":"w1","prompt":"Check tests"}),
                    )
                } else {
                    s.tasks.picker = Some(Picker {
                        connection: Some("desktop".into()),
                        id: TextEdit::new(" ses_1 "),
                        ..Default::default()
                    });
                    (
                        "tasks-inspect-id",
                        "inspect_session",
                        json!({"connection":"desktop","session_id":"ses_1"}),
                    )
                };
                let mut rt = rune::Runtime::new(s, view, (890., 530.), rune::Env::new(dark, 1.));
                rt.frame(0.);
                rt.frame(0.016);
                assert!(rx.try_recv().is_err());
                let (x, y) = rt.find(key).unwrap();
                assert!(x < 890. && y < 530.);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.1);
                let (ControlRequest::WorkerSession { action, args }, _) = rx.try_recv().unwrap()
                else {
                    panic!()
                };
                assert_eq!(action, expected);
                assert_eq!(args, payload);
                assert!(rx.try_recv().is_err());
            }
        }
    }

    #[test]
    fn headless_search_attaches_only_the_selected_server_and_chat() {
        for dark in [false, true] {
            let mut s = tasks();
            let (tx, rx) = std_mpsc::channel();
            s.cmd_tx = Some(tx);
            s.tasks.picker = Some(Picker::default());
            let sessions: Vec<_> = (0..12)
                .map(|id| {
                    json!({
                        "connection":"homelab", "id":format!("ses_{id}"), "title":"Tests",
                        "directory":"/example/project","busy":false
                    })
                })
                .collect();
            s.worker_reply(
                "search_sessions",
                json!({}),
                json!({
                    "sessions":sessions,"pages":[],"errors":["Desktop unavailable"]
                }),
            )
            .unwrap();
            let mut rt = rune::Runtime::new(s, view, (890., 760.), rune::Env::new(dark, 1.));
            rt.frame(0.);
            rt.frame(0.016);
            let (x, y) = rt.find("attach-homelab-ses_0").unwrap();
            assert!(x < 890. && y < 760.);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.1);
            let (ControlRequest::WorkerSession { action, args }, _) = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(action, "attach_session");
            assert_eq!(args, json!({"connection":"homelab","session_id":"ses_0"}));
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn pagination_retains_other_servers_and_removes_exhausted_cursor() {
        let mut s = tasks();
        s.tasks.picker = Some(Picker::default());
        let session = json!({"connection":"desktop","id":"ses_1","title":"Tests","directory":"/tmp","busy":true});
        s.worker_reply("search_sessions",json!({"search":"Tests"}),json!({
            "sessions":[session],"pages":[{"connection":"desktop","next":"1"},{"connection":"homelab","next":"2"}],"errors":[]
        })).unwrap();
        let mut other = session.clone();
        other["id"] = json!("ses_2");
        s.worker_reply(
            "search_sessions",
            json!({"connection":"desktop","cursor":"1"}),
            json!({
                "sessions":[session,other],"pages":[],"errors":[]
            }),
        )
        .unwrap();
        let results = s.tasks.picker.unwrap().results.unwrap();
        assert_eq!(results.sessions.len(), 2);
        assert_eq!(results.filters, json!({"search":"Tests"}));
        assert_eq!(results.pages.len(), 1);
        assert_eq!(results.pages[0].connection, "homelab");
    }
}
