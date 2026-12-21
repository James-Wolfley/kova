use super::*;
use kova_core::providers::*;
use rune::SecretInput;
use serde_json::{Map, Value};
use std::sync::atomic::{AtomicU64, Ordering};

mod form;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Panel {
    target: Option<Target>,
    catalog: Option<Catalog>,
    pub(super) models: Option<Vec<InventoryModel>>,
    model_error: bool,
    picker: ComboboxState,
    selected: Option<String>,
    method: Option<usize>,
    fields: HashMap<String, SecretInput>,
    choices: Map<String, Value>,
    secret: SecretInput,
    attempt: Option<Attempt>,
    browser: Option<Browser>,
    device: Option<DevicePrompt>,
    editing: Option<String>,
    label: TextEdit,
    removing: Option<String>,
    pending: bool,
    request_id: u64,
    interrupted: bool,
    message: String,
}

impl Panel {
    pub(super) fn keep_on_quit(&self) -> bool {
        self.busy() || self.editing.is_some() || !self.secret.is_empty()
            || self.fields.values().any(|field| !field.is_empty())
    }

    pub(super) fn busy(&self) -> bool {
        self.pending || self.attempt.is_some()
    }
    pub(super) fn sync(&mut self, config: &kova_core::KovaConfig) {
        let target = Target::selected(config);
        if self.target != target {
            *self = Self {
                target,
                ..Default::default()
            };
        }
    }

    fn select(&mut self, id: Option<String>) {
        self.selected = id;
        self.editing = None;
        self.removing = None;
        self.label = TextEdit::default();
        self.clear_login();
        self.message.clear();
    }

    fn clear_login(&mut self) {
        self.secret.clear_and_hide();
        self.fields.clear();
        self.choices.clear();
        self.method = None;
        self.attempt = None;
        self.browser = None;
        self.device = None;
        self.interrupted = false;
    }

    fn integration(&self) -> Option<&Integration> {
        let id = self.selected.as_ref()?;
        self.catalog
            .as_ref()?
            .integrations
            .iter()
            .find(|i| i.id == *id)
    }

    fn browser_link_finished(&mut self, opened: bool) {
        const FAILURE: &str = "Could not open your browser.";
        if !opened {
            self.message = FAILURE.into();
        } else if self.message == FAILURE {
            self.message.clear();
        }
    }

    fn method(&self) -> Option<&Method> {
        self.integration()?.methods.get(self.method?)
    }
}

impl UiState {
    fn provider(&mut self, action: Action) {
        self.providers.sync(&self.snapshot.config);
        let p = &mut self.providers;
        let Some(target) = p.target.clone() else {
            return;
        };
        if p.pending {
            return;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        p.request_id = NEXT.fetch_add(1, Ordering::Relaxed);
        let req = ControlRequest::Provider {
            request_id: p.request_id,
            target,
            action,
        };
        if self
            .cmd_tx
            .as_ref()
            .is_some_and(|tx| tx.send((req, None)).is_ok())
        {
            p.pending = true;
        } else {
            p.message = "Cannot reach the Kova daemon.".into();
        }
    }

    fn provider_reply(&mut self, result: Result<Reply, String>) {
        let p = &mut self.providers;
        p.pending = false;
        p.interrupted = result.is_err() && p.attempt.is_some();
        match result {
            Err(message) => p.message = message,
            Ok(Reply::Catalog(catalog)) => {
                p.catalog = Some(catalog);
                if p.integration().is_none() {
                    p.selected = None;
                }
            }
            Ok(Reply::Started { attempt, browser }) => {
                p.attempt = Some(attempt);
                p.browser = browser;
                p.message = "Waiting for OpenCode to confirm sign-in…".into();
            }
            Ok(Reply::Pending {
                prompt: Some(prompt),
            }) => {
                p.device = Some(prompt);
                p.message = "Finish sign-in in your browser.".into();
            }
            Ok(Reply::Pending { .. } | Reply::Submitted) => {
                p.message = "Waiting for OpenCode to confirm sign-in…".into();
            }
            Ok(Reply::Changed) => {
                p.select(p.selected.clone());
                p.message = "Account updated.".into();
                self.provider(Action::ReloadAccounts);
            }
            Ok(reply) => {
                p.clear_login();
                p.message = match reply {
                    Reply::Cancelled => "Sign-in cancelled.",
                    Reply::Expired => "Sign-in expired. Choose a method to retry.",
                    _ => "Sign-in failed. Choose a method to retry.",
                }
                .into();
            }
        }
    }
}

// The command thread remains available during network I/O. Only successful
// pending responses schedule another read. Never automatically repeat a write.
pub(super) async fn dispatch(
    paths: KovaPaths,
    handle: rune::AppHandle<UiState>,
    req: ControlRequest,
) {
    let ControlRequest::Provider { request_id, .. } = req else {
        return;
    };
    let reload = matches!(
        req,
        ControlRequest::Provider {
            action: Action::ReloadAccounts,
            ..
        }
    );
    let (result, models) = match tokio::time::timeout(
        Duration::from_secs(70),
        crate::ipc::send_request(&paths, &req),
    )
    .await
    {
        Ok(Ok(ControlResponse::Provider { reply, models })) => (Ok(reply), models),
        Ok(Ok(ControlResponse::Error { message })) => (Err(message), None),
        _ => (
            Err("No provider response. Check accounts before retrying.".into()),
            None,
        ),
    };
    let poll = matches!(
        result,
        Ok(Reply::Started { .. } | Reply::Pending { .. } | Reply::Submitted)
    );
    drop(req);
    handle.update(move |s, _| {
        if s.providers.request_id == request_id {
            if !reload && matches!(result, Ok(Reply::Catalog(_) | Reply::Changed)) {
                s.providers.model_error = models.is_none();
                if models.is_some() {
                    s.providers.models = models;
                }
            }
            s.provider_reply(result);
        }
    });
    if poll {
        tokio::time::sleep(Duration::from_secs(2)).await;
        handle.update(move |s, _| {
            if s.providers.request_id == request_id
                && let Some(attempt) = s.providers.attempt.clone()
            {
                s.provider(Action::Status(attempt));
            }
        });
    }
}

fn button(k: &Kit, label: &str, disabled: bool, f: impl Fn(&mut UiState) + 'static) -> El {
    Button::new(label)
        .variant(ButtonVariant::Neutral)
        .disabled(disabled)
        .on_press(f)
        .build(k)
}

pub(super) fn card(state: &UiState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let p = &state.providers;
    let Some(target) = Target::selected(&state.snapshot.config) else {
        return section_card(
            "Providers and accounts",
            vec![hint("Choose a Brain server and project first.", k)],
            k,
        );
    };
    let busy = p.pending || p.attempt.is_some();
    let server = state
        .snapshot
        .config
        .connections
        .iter()
        .find(|c| c.id == target.connection_id)
        .and_then(|c| reqwest::Url::parse(&c.base_url).ok())
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_else(|| target.connection_id.clone());
    let mut rows = vec![setting_row(
        "Provider sign-in",
        &if state.panel.wizard.is_some() {
            "OpenCode stores sign-ins on the selected server. Existing accounts stay connected.".into()
        } else {format!(
            "OpenCode stores credentials on {} for all its projects. Brain project: {}",
            server, target.directory
        )},
        button(
            k,
            if p.pending {
                "Connecting…"
            } else if p.catalog.is_some() {
                "Refresh providers"
            } else {
                "Browse providers"
            },
            busy,
            |s| {
                s.providers.select(s.providers.selected.clone());
                s.provider(Action::Discover);
            },
        )
        .key("provider-refresh"),
        k,
    )];
    let mut help = row().w_full().center_y().gap(8.);
    if p.pending {
        help = help
            .child(rune_kit::Spinner::new().size(18.).build(k))
            .child(hint("Contacting OpenCode…", k));
    }
    rows.push(help.child(el().grow(1.)).child(button(
        k,
        "Provider setup guide ↗",
        false,
        |_| {
            open_external_url("https://opencode.ai/docs/providers/");
        },
    )));
    if p.model_error {
        rows.push(hint(
            "Could not refresh Brain models. Refresh providers to retry.",
            k,
        ));
    }
    if !p.message.is_empty() {
        rows.push(hint(&p.message, k));
    }
    let Some(catalog) = &p.catalog else {
        return section_card("Providers and accounts", rows, k);
    };
    if catalog.integrations.is_empty() && p.attempt.is_none() {
        rows.push(hint(
            "OpenCode returned no providers. Check the server's internet connection, then choose Refresh providers.",
            k,
        ));
    } else if p.attempt.is_none() {
        let mut options: Vec<_> = catalog
            .integrations
            .iter()
            .map(|i| {
                let mut option = ComboboxOption::new(&i.id, &i.name);
                option.detail = catalog
                    .providers
                    .iter()
                    .filter(|v| v.integration.as_ref() == Some(&i.id))
                    .map(|v| v.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                if option.detail.is_empty() {
                    option.detail = i.id.clone();
                }
                option
            })
            .collect();
        options.sort_by_key(|o| o.label.to_lowercase());
        rows.push(
            Combobox::new("provider-picker", &p.picker, &options, |s: &mut UiState| {
                &mut s.providers.picker
            })
            .label("Provider")
            .placeholder("Choose a provider…")
            .search_placeholder("Search providers…")
            .current(p.selected.as_deref())
            .current_label(p.integration().map(|i| i.name.as_str()))
            .width(340.)
            .on_choose(|s: &mut UiState, id, _| {
                if !s.providers.pending {
                    s.providers.select(Some(id.into()));
                }
            })
            .build(k, overlays),
        );
        if p.selected.is_some() {
            rows.push(button(k, "Show all accounts", busy, |s| {
                s.providers.select(None)
            }));
        }
    }
    if catalog.accounts.is_none() {
        rows.push(hint("Account management is unavailable on this server.", k));
    }
    if let Some(attempt) = &p.attempt {
        rows.push(waiting(p, attempt, k));
    } else {
        if let Some(accounts) = &catalog.accounts {
            for account in accounts
                .iter()
                .filter(|a| p.selected.as_ref().is_none_or(|id| *id == a.integration))
            {
                rows.push(account_row(p, account, k));
            }
        }
        if let Some(i) = p.integration() {
            for connection in &i.connections {
                if connection.kind == "env" || catalog.accounts.is_none() {
                    rows.push(hint(
                        &format!(
                            "Connected: {}",
                            connection
                                .name
                                .as_ref()
                                .or(connection.label.as_ref())
                                .unwrap_or(&i.name)
                        ),
                        k,
                    ));
                }
            }
            if let Some(method) = p.method() {
                rows.push(form::render(p, method, k));
            } else {
                if i.methods.is_empty() {
                    rows.push(hint("No sign-in methods advertised.", k));
                }
                for (n, m) in i.methods.iter().enumerate() {
                    match m.kind.as_str() {
                        "env" => rows.push(hint(
                            &format!("Server environment: {}", m.names.join(", ")),
                            k,
                        )),
                        "key" | "oauth" | "external" | "command" => rows.push(button(
                            k,
                            m.label.as_deref().unwrap_or("API key"),
                            busy,
                            move |s| s.providers.choose(n),
                        )),
                        _ => rows.push(hint(
                            "Use /connect in this Brain's OpenCode instance for this method.",
                            k,
                        )),
                    }
                }
            }
        }
    }
    section_card("Providers and accounts", rows, k)
}

fn account_row(p: &Panel, account: &Account, k: &Kit) -> El {
    let id = account.id.clone();
    let mut controls = row().gap(6.).center_y().w_full();
    if p.removing.as_ref() == Some(&id) {
        controls = controls
            .child(button(k, "Confirm removal", p.pending, move |s| {
                s.provider(Action::Remove(id.clone()))
            }))
            .child(button(k, "Keep", p.pending, |s| {
                s.providers.removing = None
            }));
    } else if p.editing.as_ref() == Some(&id) {
        controls = controls
            .child(
                TextInput::new(&p.label)
                    .on_edit(|s: &mut UiState| &mut s.providers.label)
                    .build(k)
                    .grow(1.),
            )
            .child(button(
                k,
                "Save",
                p.pending || p.label.text.trim().is_empty(),
                move |s| {
                    s.provider(Action::Rename {
                        id: id.clone(),
                        label: s.providers.label.text.trim().into(),
                    })
                },
            ))
            .child(button(k, "Cancel", p.pending, |s| {
                s.providers.editing = None
            }));
    } else {
        if !account.active {
            let id = id.clone();
            controls = controls.child(button(k, "Activate", p.pending, move |s| {
                s.provider(Action::Activate(id.clone()))
            }));
        }
        let edit = id.clone();
        let label = account.label.clone();
        controls = controls
            .child(button(k, "Rename", p.pending, move |s| {
                s.providers.removing = None;
                s.providers.editing = Some(edit.clone());
                s.providers.label = TextEdit::new(&label);
            }))
            .child(button(k, "Remove", p.pending, move |s| {
                s.providers.editing = None;
                s.providers.removing = Some(id.clone());
            }));
    }
    col()
        .w_full()
        .gap(6.)
        .child(hint(
            &format!(
                "{} · {}{}",
                account.integration,
                account.label,
                if account.active { " · Active" } else { "" }
            ),
            k,
        ))
        .child(controls)
}

#[test]
fn retry_clears_only_the_browser_launch_error() {
    let mut panel = Panel::default();
    panel.browser_link_finished(false);
    assert_eq!(panel.message, "Could not open your browser.");
    panel.browser_link_finished(true);
    assert!(panel.message.is_empty());
    panel.message = "Waiting for confirmation".into();
    panel.browser_link_finished(true);
    assert_eq!(panel.message, "Waiting for confirmation");
}

fn link(url: &str, k: &Kit) -> El {
    let Ok(url) = reqwest::Url::parse(url) else {
        return hint("Invalid sign-in link.", k);
    };
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return hint(
            "OpenCode returned an unsafe link. Cancel and check the provider.",
            k,
        );
    }
    button(
        k,
        &format!("Open {}", url.host_str().unwrap_or_default()),
        false,
        move |s| {
            let opened = open_http_url(url.as_str()).is_some();
            s.providers.browser_link_finished(opened);
        },
    )
}

fn secret(p: &Panel, k: &Kit) -> El {
    rune::secret_input(&p.secret, rune::TextStyle::new(14., 400.))
        .key("provider-secret")
        .w_full()
        .px(10.)
        .py(8.)
        .border(1., k.c.border_muted)
        .radius(6.)
        .color(k.c.text_base)
        .on_secret_edit(|s: &mut UiState| &mut s.providers.secret)
}

fn waiting(p: &Panel, a: &Attempt, k: &Kit) -> El {
    let mut content = col().w_full().gap(8.);
    if let Some(b) = &p.browser {
        content = content
            .child(hint(&instructions(&b.instructions), k))
            .child(link(&b.url, k));
        if let Some(notice) = &b.notice {
            content = content.child(hint(&instructions(notice), k));
        }
        if b.mode == "code" || b.paste {
            let attempt = a.clone();
            content = content
                .child(hint("Paste the returned code or callback URL.", k))
                .child(secret(p, k))
                .child(button(
                    k,
                    "Complete sign-in",
                    p.pending || p.secret.is_empty(),
                    move |s| {
                        let code = s.providers.secret.expose_secret(|v| v.trim().to_owned());
                        s.providers.secret.clear_and_hide();
                        s.provider(Action::Complete {
                            attempt: attempt.clone(),
                            code,
                        });
                    },
                ));
        }
    } else if let Some(device) = &p.device {
        content = content.child(link(&device.url, k));
        if let Some(code) = &device.code {
            content = content.child(hint(&format!("Device code: {code}"), k));
        }
    } else {
        content = content.child(hint("Complete the command login on the Brain server.", k));
    }
    let check = a.clone();
    let cancel = a.clone();
    if p.interrupted {
        content = content.child(button(
            k,
            "Stop checking without cancelling",
            p.pending,
            |s| {
                s.providers.clear_login();
                s.providers.message =
                    "The server may still complete sign-in. Refresh accounts before retrying."
                        .into();
            },
        ));
    }
    content.child(
        row()
            .gap(6.)
            .child(button(k, "Check status", p.pending, move |s| {
                s.provider(Action::Status(check.clone()))
            }))
            .child(button(k, "Cancel sign-in", p.pending, move |s| {
                s.provider(Action::Cancel(cancel.clone()))
            })),
    )
}

// Browser instructions can repeat a full authorization URL. Display device
// codes and directions, but keep callback state and query strings out of text.
fn instructions(text: &str) -> String {
    text.split_whitespace()
        .take(160)
        .map(|word| {
            if word.contains("://") || word.contains('?') || word.len() > 48 {
                "[hidden]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
