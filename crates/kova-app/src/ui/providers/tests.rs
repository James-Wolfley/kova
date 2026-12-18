use super::*;
use serde_json::json;

fn ready() -> UiState {
    let mut state = preview_state(NavPage::Brain);
    let p = &mut state.providers;
    p.sync(&state.snapshot.config);
    p.catalog = Some(serde_json::from_value(json!({
        "providers":[], "accounts":[],
        "integrations":[{"name":"Test provider","id":"test","methods":[
            {"type":"key","form":[
                {"key":"custom","type":"boolean","default":false},
                {"key":"region","type":"string","required":true,"when":[{"key":"custom","op":"eq","value":true}]}
            ]}
        ]}]
    })).unwrap());
    p.select(Some("test".into()));
    p.choose(0);
    p.secret.replace_str("never-display-this-key");
    state
}

#[test]
fn masked_form_submits_once_and_clears_in_both_themes() {
    for dark in [true, false] {
        let mut state = ready();
        let (tx, rx) = std_mpsc::channel();
        state.cmd_tx = Some(tx);
        let mut rt = rune::Runtime::new(state, view, (1080., 1600.), rune::Env::new(dark, 1.));
        rt.frame(0.);
        assert!(rt.find("provider-secret").is_some());
        assert!(!format!("{:?}", rt.elements()).contains("never-display-this-key"));
        let (x, y) = rt.find("provider-connect").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        let (req, _) = rx.try_recv().unwrap();
        assert!(!format!("{req:?}").contains("never-display-this-key"));
        let ControlRequest::Provider {
            target,
            action:
                Action::Connect {
                    method: Login::Key(key),
                    answer,
                    ..
                },
            ..
        } = req
        else {
            panic!()
        };
        assert_eq!(target.connection_id, "desktop");
        assert_eq!(key, "never-display-this-key");
        assert_eq!(answer["custom"], false);
        assert!(!answer.contains_key("region"));
        assert!(rt.state.providers.secret.is_empty());
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn target_switch_discards_secrets_and_accounts() {
    let mut state = ready();
    let mut snap = state.snapshot.clone();
    snap.config.brain.connection_id = Some("other".into());
    state.apply_snapshot(snap);
    assert!(state.providers.catalog.is_none());
    assert!(state.providers.secret.is_empty());
    assert!(state.providers.fields.is_empty());
}

#[test]
fn conditional_fields_and_expiry_allow_retry() {
    let mut state = ready();
    state
        .providers
        .choices
        .insert("custom".into(), Value::Bool(true));
    assert!(state.providers.connect().is_err());
    state
        .providers
        .fields
        .get_mut("region")
        .unwrap()
        .replace_str("west");
    assert!(state.providers.connect().is_ok());
    state.provider_reply(Ok(Reply::Expired));
    assert!(state.providers.secret.is_empty());
    assert!(state.providers.method.is_none());
    assert!(state.providers.integration().is_some());
}

#[test]
fn interrupted_login_can_expire_and_restart_without_old_attempt_data() {
    let mut state = ready();
    let (tx, rx) = std_mpsc::channel();
    state.cmd_tx = Some(tx);
    let attempt = Attempt {
        integration: "test".into(),
        id: "old".into(),
        command: true,
    };
    state.provider_reply(Ok(Reply::Started {
        attempt: attempt.clone(),
        browser: None,
    }));
    state.provider_reply(Ok(Reply::Pending {
        prompt: Some(DevicePrompt {
            url: "https://auth.invalid".into(),
            code: Some("TEST-1234".into()),
        }),
    }));
    state.provider_reply(Err("Connection interrupted".into()));
    assert!(state.providers.interrupted);
    assert!(rx.try_recv().is_err());
    state.provider(Action::Status(attempt));
    assert!(
        matches!(rx.try_recv().unwrap().0, ControlRequest::Provider {
        action: Action::Status(a), .. } if a.id == "old")
    );
    state.provider_reply(Ok(Reply::Expired));
    let p = &mut state.providers;
    assert!(!p.interrupted && !p.pending);
    assert!(p.secret.is_empty() && p.attempt.is_none() && p.device.is_none());
    assert!(rx.try_recv().is_err());
    p.choose(0);
    p.secret.replace_str("replacement");
    let action = p.connect().unwrap();
    state.provider(action);
    assert!(
        matches!(rx.try_recv().unwrap().0, ControlRequest::Provider {
        action: Action::Connect {method: Login::Key(key), ..}, .. } if key == "replacement")
    );
    state.provider_reply(Ok(Reply::Changed));
    assert!(matches!(
        rx.try_recv().unwrap().0,
        ControlRequest::Provider {
            action: Action::ReloadAccounts,
            ..
        }
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn oauth_instructions_keep_device_code_and_conceal_urls() {
    let mut state = ready();
    state.providers.clear_login();
    state.provider_reply(Ok(Reply::Started {
        attempt: Attempt {
            integration: "test".into(),
            id: "a".into(),
            command: false,
        },
        browser: Some(Browser {
            url: "https://auth.invalid/?state=private-state".into(),
            instructions: "Open https://auth.invalid/?state=private-state and enter ABCD-1234"
                .into(),
            mode: "code".into(),
            paste: false,
            notice: None,
        }),
    }));
    state.providers.secret.replace_str("private-manual-code");
    let mut rt = rune::Runtime::new(state, view, (1080., 1600.), rune::Env::new(false, 1.));
    rt.frame(0.);
    let frame = format!("{:?}", rt.elements());
    assert!(frame.contains("ABCD-1234"));
    assert!(!frame.contains("private-state"));
    assert!(!frame.contains("private-manual-code"));
}

#[test]
fn changed_account_refreshes_only_selected_brain() {
    let mut state = ready();
    let (tx, rx) = std_mpsc::channel();
    state.cmd_tx = Some(tx);
    state.provider_reply(Ok(Reply::Changed));
    let (req, _) = rx.try_recv().unwrap();
    let wire = serde_json::to_vec(&req).unwrap();
    let req: ControlRequest = serde_json::from_slice(&wire).unwrap();
    assert!(
        matches!(req,ControlRequest::Provider{target,action:Action::ReloadAccounts,..} if Some(&target)==Target::selected(&state.snapshot.config).as_ref())
    );
    assert!(state.providers.catalog.is_some());
}
