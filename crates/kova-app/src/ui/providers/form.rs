use super::*;

impl Panel {
    pub(super) fn choose(&mut self, index: usize) {
        self.clear_login();
        self.message.clear();
        self.method = Some(index);
        let Some(method) = self.method().cloned() else {
            return;
        };
        for f in method.form {
            if !f.default.is_null() {
                self.choices.insert(f.key.clone(), f.default);
            }
            self.fields
                .insert(f.key, SecretInput::empty().single_line());
        }
    }

    fn value(&self, f: &Field) -> Result<Value, &'static str> {
        let Some(input) = self.fields.get(&f.key).filter(|v| !v.is_empty()) else {
            return Ok(self.choices.get(&f.key).cloned().unwrap_or_default());
        };
        input.expose_secret(|v| match f.kind.as_str() {
            "integer" => v
                .parse::<i64>()
                .map(Value::from)
                .map_err(|_| "Enter a whole number."),
            "number" => v
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .ok_or("Enter a number."),
            "multiselect" => {
                let mut values = self
                    .choices
                    .get(&f.key)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                values.extend(
                    v.split(',')
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(Value::from),
                );
                Ok(Value::Array(values))
            }
            _ => Ok(Value::from(v)),
        })
    }

    fn visible(&self, method: &Method, f: &Field) -> bool {
        f.when.iter().all(|condition| {
            let Some(other) = method.form.iter().find(|v| v.key == condition.key) else {
                return false;
            };
            let Ok(value) = self.value(other) else {
                return false;
            };
            match condition.op.as_str() {
                "eq" => value == condition.value,
                "neq" => value != condition.value,
                _ => false,
            }
        })
    }

    pub(super) fn connect(&self) -> Result<Action, &'static str> {
        const UNKNOWN: &str = "Use /connect on this Brain server for this sign-in method.";
        let integration = self.selected.clone().ok_or(UNKNOWN)?;
        let method = self.method().ok_or(UNKNOWN)?;
        let mut answer = Map::new();
        for f in &method.form {
            if !self.visible(method, f) || f.kind == "external" {
                continue;
            }
            if !matches!(
                f.kind.as_str(),
                "string" | "integer" | "number" | "boolean" | "multiselect"
            ) {
                return Err(UNKNOWN);
            }
            let v = self.value(f)?;
            if f.required
                && (v.is_null()
                    || v.as_array().is_some_and(Vec::is_empty)
                    || v.as_str().is_some_and(str::is_empty))
            {
                return Err("Complete the required fields.");
            }
            if !v.is_null() {
                answer.insert(f.key.clone(), v);
            }
        }
        let id = || method.id.clone().ok_or(UNKNOWN);
        let method = match method.kind.as_str() {
            "key" if !self.secret.is_empty() => {
                Login::Key(self.secret.expose_secret(|v| v.trim().to_owned()))
            }
            "key" => return Err("Enter an API key."),
            "external" => Login::External(id()?),
            "command" => Login::Command(id()?),
            "oauth" => Login::OAuth(id()?),
            _ => return Err(UNKNOWN),
        };
        Ok(Action::Connect {
            integration,
            method,
            answer,
        })
    }
}

pub(super) fn render(p: &Panel, m: &Method, k: &Kit) -> El {
    let mut content = col()
        .w_full()
        .gap(8.)
        .child(hint(m.label.as_deref().unwrap_or("API key"), k));
    if m.kind == "command" {
        content = content.child(hint(
            "OpenCode will run this provider's login command on the Brain server.",
            k,
        ));
    }
    for f in &m.form {
        if !p.visible(m, f) {
            continue;
        }
        let title = f.title.as_ref().unwrap_or(&f.key);
        content = content.child(hint(
            &format!("{title}{}", if f.required { " (required)" } else { "" }),
            k,
        ));
        if let Some(description) = &f.description {
            content = content.child(hint(description, k));
        }
        if f.kind == "external" {
            if let Some(url) = &f.url {
                content = content.child(link(url, k));
            }
            continue;
        }
        let multi = f.kind == "multiselect";
        let choices = if f.kind == "boolean" {
            vec![("Yes", Value::Bool(true)), ("No", Value::Bool(false))]
        } else {
            f.options
                .iter()
                .map(|o| (o.label.as_str(), Value::from(o.value.as_str())))
                .collect()
        };
        for (label, value) in choices {
            let key = f.key.clone();
            let selected = p.choices.get(&key).is_some_and(|v| {
                v == &value || v.as_array().is_some_and(|items| items.contains(&value))
            });
            content = content.child(button(
                k,
                &format!("{}{label}", if selected { "✓ " } else { "" }),
                p.pending,
                move |s| {
                    let p = &mut s.providers;
                    if multi {
                        let mut items = p
                            .choices
                            .get(&key)
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        if items.contains(&value) {
                            items.retain(|v| v != &value);
                        } else {
                            items.push(value.clone());
                        }
                        p.choices.insert(key.clone(), Value::Array(items));
                    } else {
                        if let Some(field) = p.fields.get_mut(&key) {
                            field.clear_and_hide();
                        }
                        p.choices.insert(key.clone(), value.clone());
                    }
                },
            ));
        }
        if f.kind != "boolean" && (f.options.is_empty() || f.custom) {
            let key = f.key.clone();
            if let Some(field) = p.fields.get(&key) {
                content = content.child(
                    rune::secret_input(field, rune::TextStyle::new(14., 400.))
                        .w_full()
                        .px(10.)
                        .py(8.)
                        .border(1., k.c.border_muted)
                        .radius(6.)
                        .color(k.c.text_base)
                        .on_secret_edit_opt(move |s: &mut UiState| {
                            s.providers.fields.get_mut(&key)
                        }),
                );
            }
        }
    }
    if m.kind == "key" {
        content = content
            .child(hint("API key (required)", k))
            .child(secret(p, k));
    }
    content.child(
        row()
            .gap(6.)
            .child(
                button(k, "Connect", p.pending, |s| match s.providers.connect() {
                    Ok(action) => {
                        s.providers.clear_login();
                        s.provider(action);
                    }
                    Err(message) => s.providers.message = message.into(),
                })
                .key("provider-connect"),
            )
            .child(button(k, "Back", p.pending, |s| s.providers.clear_login())),
    )
}
