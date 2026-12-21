use super::*;
use anyhow::{Context, ensure};

pub(super) fn view(config: &KovaConfig) -> Value {
    let mut v = json!(config);
    v.as_object_mut().unwrap().remove("inactive_brain");
    v["panel"]["labs_compact_tasks"] = json!(config.panel.labs_compact_tasks);
    v
}

pub(super) fn runtime(s: &RuntimeSnapshot) -> Value {
    json!({
        "listening":s.listening, "muted":s.muted, "phase":s.phase,
        "models_loaded":s.models_loaded, "model_downloads":s.model_downloads,
        "models":s.models.iter().map(|m| json!({"id":m.id,"installed":m.installed,"label":m.label})).collect::<Vec<_>>(),
        "voices":{"orpheus":kova_core::ORPHEUS_VOICES,"kokoro":kova_core::KOKORO_VOICES},
        "audio_inputs":s.audio_inputs,"audio_outputs":s.audio_outputs,"monitors":s.monitors,
        "overlay_pinned":s.overlay_pinned,"speaker_samples":s.speaker_samples,
        "gatekeeper_models":s.gatekeeper_models,"gatekeeper_has_api_key":s.gatekeeper_has_api_key,
        "remote_tts_has_api_key":s.remote_tts_has_api_key
    })
}

// User-only recording and privacy controls keep dedicated guidance.
pub(super) fn validate_flat_fields(args: &Value, schema: &Value) -> Result<(), String> {
    if args.get("dataset_logging_enabled").is_some() || args.get("dataset_dir").is_some() {
        return Err("Only the user can change recording preferences in Diagnostics.".into());
    }
    if args.get("allow_screen_capture").is_some() || args.get("allow_clipboard_context").is_some() {
        return Err("Only the user can change context access in Settings → Privacy.".into());
    }
    let fields = args.as_object().ok_or("Expected a settings object")?;
    if fields.is_empty() {
        return Err("Send at least one setting.".into());
    }
    let properties = schema["inputSchema"]["properties"]
        .as_object()
        .ok_or("Settings schema is unavailable")?;
    for key in fields.keys() {
        if !properties.contains_key(key) {
            return Err(format!("Unknown setting '{key}'"));
        }
    }
    Ok(())
}

// Validate every flat timing argument before changing the live configuration.
pub(super) fn recording_times(args: &Value) -> Result<Value, String> {
    let mut patch = json!({});
    for (section, key) in [
        ("voice", "end_silence_ms"),
        ("voice", "max_command_ms"),
        ("ambient", "ambient_end_silence_ms"),
        ("ambient", "ambient_max_turn_secs"),
    ] {
        if let Some(value) = args.get(key) {
            if !value.is_u64() {
                return Err(format!("{key} must be a nonnegative integer"));
            }
            patch[section][key] = value.clone();
        }
    }
    Ok(patch)
}

pub(super) fn apply_flat_speaker_mute(args: &Value, cfg: &mut KovaConfig) {
    if let Some(v) = args.get("mute_speakers_assistant").and_then(Value::as_bool) {
        cfg.mute_speakers_assistant = v;
    }
    if let Some(v) = args.get("mute_speakers_dictation").and_then(Value::as_bool) {
        cfg.mute_speakers_dictation = v;
    }
    if let Some(v) = args.get("pause_media_assistant").and_then(Value::as_bool) {
        cfg.pause_media_assistant = v;
    }
    if let Some(v) = args.get("pause_media_dictation").and_then(Value::as_bool) {
        cfg.pause_media_dictation = v;
    }
}

// Merge one level inside each settings section. Maps and lists are whole
// values, so empty maps clear shortcuts and null resets optional fields.
pub(super) fn patched(old: &KovaConfig, patch: &Value) -> Result<KovaConfig> {
    let sections = patch.as_object().context("Expected a settings object")?;
    ensure!(!sections.is_empty(), "Empty settings patch");
    let mut v = view(old);
    for (section, fields) in sections {
        match section.as_str() {
            "voice" | "tts" | "overlay" | "ambient" | "dictation" | "panel" | "brain" => {
                let changes = fields.as_object().context("Expected section fields")?;
                ensure!(!changes.is_empty(), "Empty section: {section}");
                for (key, value) in changes {
                    ensure!(
                        v[section].get(key).is_some(),
                        "Unknown setting {section}.{key}"
                    );
                    match (section.as_str(), key.as_str()) {
                        ("ambient", "diagnostics_enabled" | "detailed_logging" | "record_activity" | "dataset_logging_enabled"
                            | "dataset_dir" | "wake_replay") => {
                            anyhow::bail!("Only the user can change recording preferences in Diagnostics")
                        }
                        ("ambient", "allow_screen_capture" | "allow_clipboard_context") => {
                            anyhow::bail!("Only the user can change context access in Settings → Privacy")
                        }
                        ("panel", "setup_pending" | "foreground_only")
                        | ("brain", "session_id" | "mcp_bind" | "project_dir" | "model") => {
                            anyhow::bail!("Use dedicated controls for {section}.{key}")
                        }
                        _ => v[section][key] = value.clone(),
                    }
                }
            }
            "vocabulary" | "output_mode" | "chat_width" | "project_routing"
            | "show_tool_summary" | "mute_speakers_assistant" | "mute_speakers_dictation"
            | "pause_media_assistant" | "pause_media_dictation" => {
                v[section] = fields.clone()
            }
            _ => anyhow::bail!("Unknown or dedicated setting: {section}"),
        }
    }
    let mut cfg: KovaConfig = serde_json::from_value(v)?;
    cfg.inactive_brain = old.inactive_brain.clone();
    if old.brain.connection_id != cfg.brain.connection_id {
        ensure!(
            cfg.brain
                .connection_id
                .as_deref()
                .is_some_and(|id| old.connection(id).is_some()),
            "Select a paired server"
        );
        cfg.brain.session_id = None;
        cfg.brain.model = None;
    }
    if cfg.tts.models_dir != old.tts.models_dir {
        ensure!(
            cfg.tts.models_dir.is_absolute(),
            "Use an absolute model folder"
        );
        cfg.set_models_folder(cfg.tts.models_dir.clone());
    }
    if cfg.tts.voice != old.tts.voice {
        ensure!(
            kova_core::ORPHEUS_VOICES.contains(&cfg.tts.voice.as_str()),
            "Unknown Orpheus voice"
        );
    }
    if cfg.tts.kokoro_voice != old.tts.kokoro_voice {
        ensure!(
            kova_core::KOKORO_VOICES
                .iter()
                .any(|(_, id, _)| *id == cfg.tts.kokoro_voice),
            "Unknown Kokoro voice"
        );
    }
    if cfg.voice.wake_phrases != old.voice.wake_phrases {
        ensure!(
            cfg.voice
                .wake_phrases
                .split(',')
                .any(|s| !s.trim().is_empty()),
            "Empty wake phrases"
        );
    }
    Ok(cfg)
}

fn control(value: Value) -> Result<ControlRequest> {
    use ControlRequest::*;
    let confirmed = value["confirmed"] == true;
    let req: ControlRequest = serde_json::from_value(value)?;
    match &req {
        SetMuted { .. }
        | SetListening { .. }
        | SetOverlayPinned { .. }
        | PreviewOverlay
        | RefreshMonitors
        | ReloadModels
        | UnloadModels
        | SpeakTest { .. }
        | StopSpeaking
        | FetchGatekeeperModels
        | TestGatekeeper
        | EnrollSpeaker
        | CancelSpeakerEnroll
        | FlushDataset
        | RefreshInventory { .. }
        | SetBrainModel { .. }
        | DownloadModel { .. }
        | CancelModelDownload { .. }
        | DownloadTtsTierModels { .. } => (),
        ManagedBrain {
            source: None,
            action,
        } if action == "status" => (),
        ManagedBrain { source: None, .. }
        | SetAutostart { .. }
        | DeleteModel { .. }
        | DeleteDataset
        | ClearSpeaker
        | ClearAmbientLog
        | RemoveConnection { .. }
        | InitBrainProject { adopt: true, .. } => ensure!(
            confirmed,
            "Ask for confirmation first, then pass confirmed:true"
        ),
        _ => {
            anyhow::bail!("Unsupported settings control. Use the dedicated tool or Control Panel.")
        }
    }
    Ok(req)
}

impl DaemonCore {
    pub(super) async fn panel_settings(&self, args: Value) -> Result<Value, String> {
        if args.as_object().is_none_or(|m| m.len() != 1) {
            return Err("Send patch, control or flat settings separately".into());
        }
        let req = if args["control"]["op"] == "provider" {
            use kova_core::providers::{Action, Target};
            let action: Action = serde_json::from_value(args["control"]["provider_action"].clone())
                .map_err(|_| "Expected Discover, ReloadAccounts, Activate, Rename or Remove")?;
            match action {
                Action::Discover | Action::ReloadAccounts => (),
                Action::Activate(_) | Action::Rename { .. } | Action::Remove(_)
                    if args["control"]["confirmed"] == true =>
                {
                    ()
                }
                _ => {
                    return Err(
                        "Confirm account changes first. Sign in through the Control Panel.".into(),
                    );
                }
            }
            let target =
                Target::selected(&self.inner.read().await.config).ok_or("Select a Brain first")?;
            ControlRequest::Provider {
                request_id: 0,
                target,
                action,
            }
        } else if let Some(patch) = args.get("patch") {
            let old = self.inner.read().await.config.clone();
            let config = patched(&old, patch).map_err(|e| e.to_string())?;
            let snap = self.snapshot_tx.borrow();
            if (config.tts.remote_base_url != old.tts.remote_base_url
                && snap.remote_tts_has_api_key)
                || (config.ambient.openai_base_url != old.ambient.openai_base_url
                    && snap.gatekeeper_has_api_key)
            {
                return Err(
                    "Clear the saved key in the Control Panel before changing the remote server."
                        .into(),
                );
            }
            ControlRequest::UpdateConfig { config }
        } else {
            control(args["control"].clone()).map_err(|e| e.to_string())?
        };
        match self.handle(req).await {
            ControlResponse::Provider {
                reply: kova_core::providers::Reply::Catalog(c),
                ..
            } => Ok(json!({"accounts":c.accounts,"providers":c.providers})),
            ControlResponse::Provider {
                reply: kova_core::providers::Reply::Changed,
                ..
            } => Ok(json!({"updated":true})),
            ControlResponse::Ok { message, .. } => {
                let mut result = json!({"accepted":true,"message":message});
                if let Some(patch) = args.get("patch").and_then(Value::as_object) {
                    let current = view(&self.inner.read().await.config);
                    for key in patch.keys() {
                        result["settings"][key] = current[key].clone();
                    }
                }
                Ok(result)
            }
            ControlResponse::Error { message } => Err(message),
            _ => Err("Unexpected settings response".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_patch_preserves_siblings_and_hidden_state() {
        let mut old = KovaConfig::default();
        old.inactive_brain = Some(old.brain.clone());
        let mut expected = old.clone();
        expected.dictation.spoken_send = true;
        let phrase = json!({"dictation":{"yolo":false,"spoken_send":true}});
        assert_eq!(patched(&old, &phrase).unwrap(), expected);
        let cfg = patched(
            &old,
            &json!({
                "voice":{"wake_phrases":"Hello Kova","max_command_ms":90000},
                "tts":{"backend":"kokoro","kokoro_voice":"af_bella"},
                "panel":{"labs_compact_tasks":true},"overlay":{"monitor":null},
                "ambient":{"verify_wake_voice":true},"dictation":{"mode":"Both"},
                "vocabulary":[{"term":"Kova","sounds_like":["Cova"]}]
            }),
        )
        .unwrap();
        assert_eq!(cfg.voice.max_command_ms, 90000);
        assert_eq!(cfg.voice.end_silence_ms, old.voice.end_silence_ms);
        assert_eq!(cfg.tts.backend, TtsBackendKind::Kokoro);
        assert_eq!(cfg.inactive_brain, old.inactive_brain);
        assert!(cfg.panel.labs_compact_tasks && cfg.ambient.verify_wake_voice);
        let muted = patched(
            &old,
            &json!({
                "mute_speakers_assistant": true,
                "mute_speakers_dictation": true
            }),
        )
        .unwrap();
        assert!(muted.mute_speakers_assistant && muted.mute_speakers_dictation);
        let assistant_only = patched(&old, &json!({"mute_speakers_assistant": true})).unwrap();
        assert!(assistant_only.mute_speakers_assistant && !assistant_only.mute_speakers_dictation);
        let dictation_only = patched(&old, &json!({"mute_speakers_dictation": true})).unwrap();
        assert!(!dictation_only.mute_speakers_assistant && dictation_only.mute_speakers_dictation);
        let paused = patched(
            &old,
            &json!({
                "pause_media_assistant": true,
                "pause_media_dictation": true
            }),
        )
        .unwrap();
        assert!(paused.pause_media_assistant && paused.pause_media_dictation);
        let pause_assistant_only =
            patched(&old, &json!({"pause_media_assistant": true})).unwrap();
        assert!(
            pause_assistant_only.pause_media_assistant && !pause_assistant_only.pause_media_dictation
        );
        let pause_dictation_only =
            patched(&old, &json!({"pause_media_dictation": true})).unwrap();
        assert!(
            !pause_dictation_only.pause_media_assistant && pause_dictation_only.pause_media_dictation
        );
        for p in [
            json!({"voice":{"typo":true}}),
            json!({"tts":{"voice":"unknown"}}),
            json!({"brain":{"session_id":"other"}}),
            json!({"overlay":{"width":"wide"}}),
        ] {
            assert!(patched(&old, &p).is_err());
        }
    }

    #[test]
    fn flat_speaker_mute_settings_apply_independently() {
        let mut cfg = KovaConfig::default();
        apply_flat_speaker_mute(&json!({"mute_speakers_assistant": true}), &mut cfg);
        assert!(cfg.mute_speakers_assistant);
        assert!(!cfg.mute_speakers_dictation);

        apply_flat_speaker_mute(&json!({"mute_speakers_dictation": true}), &mut cfg);
        assert!(cfg.mute_speakers_assistant);
        assert!(cfg.mute_speakers_dictation);

        apply_flat_speaker_mute(&json!({"mute_speakers_assistant": false}), &mut cfg);
        assert!(!cfg.mute_speakers_assistant);
        assert!(cfg.mute_speakers_dictation);

        apply_flat_speaker_mute(&json!({"mute_speakers_dictation": false}), &mut cfg);
        assert!(!cfg.mute_speakers_assistant);
        assert!(!cfg.mute_speakers_dictation);
    }

    #[test]
    fn flat_settings_validate_against_mcp_schema() {
        let schema = crate::mcp::update_settings_schema();
        let properties = schema["inputSchema"]["properties"].as_object().unwrap();
        let all = Value::Object(
            properties
                .keys()
                .map(|key| (key.clone(), Value::Null))
                .collect(),
        );
        assert!(validate_flat_fields(&all, &schema).is_ok());
        let error = validate_flat_fields(
            &json!({"output_mode": "chat_only", "not_a_setting": true}),
            &schema,
        )
        .unwrap_err();
        assert!(error.contains("not_a_setting"));
        assert!(validate_flat_fields(&json!(null), &schema).is_err());
    }

    #[test]
    fn user_only_recording_and_privacy_controls_stay_rejected() {
        let schema = crate::mcp::update_settings_schema();
        for args in [
            json!({"dataset_logging_enabled": true}),
            json!({"dataset_logging_enabled": false}),
            json!({"dataset_dir": "/tmp/kova-private"}),
            json!({"allow_screen_capture": true}),
            json!({"allow_clipboard_context": true}),
        ] {
            assert!(validate_flat_fields(&args, &schema).is_err());
        }
        assert!(validate_flat_fields(&json!({}), &schema).is_err());
    }

    #[test]
    fn panel_patch_keeps_restricted_controls_and_aliases() {
        let old = KovaConfig::default();
        for patch in [
            json!({"ambient":{"dataset_logging_enabled":true}}),
            json!({"ambient":{"dataset_dir":"/tmp/elsewhere"}}),
            json!({"ambient":{"allow_screen_capture":true}}),
            json!({"ambient":{"allow_clipboard_context":"never"}}),
            json!({"ambient":{"diagnostics_enabled":true,"detailed_logging":true}}),
        ] {
            assert!(patched(&old, &patch).is_err());
        }
        let aliases = patched(
            &old,
            &json!({"output_mode":"text_only","ambient":{"mode":"ambient_shadow"}}),
        )
        .unwrap();
        assert_eq!(aliases.output_mode, OutputMode::ChatOnly);
        assert_eq!(aliases.ambient.mode, ListeningMode::AmbientLive);
    }

    #[test]
    fn flat_media_pause_settings_apply_independently() {
        let mut cfg = KovaConfig::default();
        apply_flat_speaker_mute(&json!({"pause_media_assistant": true}), &mut cfg);
        assert!(cfg.pause_media_assistant);
        assert!(!cfg.pause_media_dictation);
        assert!(!cfg.mute_speakers_assistant && !cfg.mute_speakers_dictation);

        apply_flat_speaker_mute(&json!({"pause_media_dictation": true}), &mut cfg);
        assert!(cfg.pause_media_assistant);
        assert!(cfg.pause_media_dictation);

        apply_flat_speaker_mute(&json!({"pause_media_assistant": false}), &mut cfg);
        assert!(!cfg.pause_media_assistant);
        assert!(cfg.pause_media_dictation);

        apply_flat_speaker_mute(&json!({"pause_media_dictation": false}), &mut cfg);
        assert!(!cfg.pause_media_assistant);
        assert!(!cfg.pause_media_dictation);
    }

    #[test]
    fn recording_times_preserve_other_settings_and_clamp() {
        let old = KovaConfig::default();
        let args = json!({"end_silence_ms":3500,"max_command_ms":60000,
            "ambient_end_silence_ms":3400,"ambient_max_turn_secs":47});
        let cfg = patched(&old, &recording_times(&args).unwrap()).unwrap();
        assert_eq!(cfg.voice.end_silence_ms, 3500);
        assert_eq!(cfg.voice.max_command_ms, 60000);
        assert_eq!(cfg.ambient.ambient_end_silence_ms, 3400);
        assert_eq!(cfg.ambient.ambient_max_turn_secs, 47);
        let mut partial = patched(&cfg, &recording_times(&json!({"max_command_ms":90000})).unwrap()).unwrap();
        assert_eq!(partial.voice.end_silence_ms, 3500);
        assert_eq!(partial.ambient.ambient_max_turn_secs, 47);
        assert_eq!(partial.voice.max_command_ms, 90000);
        for (value, expected) in [(0, [300,10000,600,15]), (999999, [5000,180000,3500,90])] {
            partial = patched(&cfg, &json!({
                "voice":{"end_silence_ms":value,"max_command_ms":value},
                "ambient":{"ambient_end_silence_ms":value,"ambient_max_turn_secs":value}
            })).unwrap();
            partial.voice.clamp();
            partial.ambient.clamp();
            assert_eq!([partial.voice.end_silence_ms, partial.voice.max_command_ms,
                partial.ambient.ambient_end_silence_ms, partial.ambient.ambient_max_turn_secs], expected);
        }
        assert!(recording_times(&json!({"end_silence_ms":-1})).is_err());
        assert!(recording_times(&json!({"ambient_max_turn_secs":1.5})).is_err());
    }

    #[test]
    fn settings_controls_allow_downloads_but_never_approvals() {
        assert!(control(json!({"op":"download_model","model_id":"kws"})).is_ok());
        assert!(control(json!({"op":"download_tts_tier_models","backend":"kokoro"})).is_ok());
        assert!(control(json!({"op":"delete_model","model_id":"kws"})).is_err());
        assert!(control(json!({"op":"quit","confirmed":true})).is_err());
        assert!(control(json!({"op":"user_quit","confirmed":true})).is_err());
        assert!(control(json!({"op":"update_config","config":{}})).is_err());
    }
}
