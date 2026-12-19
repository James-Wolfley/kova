use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use base64::Engine;
use kova_core::{
    ActiveTarget, AmbientDecisionKind, ApprovalAction, CLONE_VOICE_PRESETS, ChatEntry, ChatWidth,
    ControlRequest, ControlResponse, DownloadState, FishPlaybackMode, FishS2Quant,
    GatekeeperBackend, InventoryModel, KOKORO_VOICES, KovaPaths, ListeningMode,
    ModelRef, ORPHEUS_VOICES, OutputMode, OverlayCorner,
    RuntimeSnapshot, SessionReusePolicy, TranscriptMode, TtsBackendKind, TurnRole, VocabEntry,
    VoicePersona, VoicePhase, WakeWordEngine, WorkerStatus, missing_model_ids_for_tts,
};
use rune::{
    Anim, App, AppSpec, ColorScheme, Cx, El, FileDialogOptions, Image, ImageCache, ScrollSpec,
    SurfaceFit, TextEdit, Tx, col, el, row, text,
};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, Combobox, ComboboxOption, ComboboxState, Divider,
    Kit, Markdown, MarkdownStyle, Menu, MenuItem, Placement, Select, SelectAppearance,
    SelectOption, SelectState, ShortcutRecorder, ShortcutRecorderState, Switch, TextInput,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const NONE_ID: &str = "__default__";
mod dictation;
mod icons;
mod library;
mod memory;
mod panel;
mod recommendations;
mod setup;
mod speed_test;
mod system;
mod tasks;
use crate::voice_preview;
#[cfg(any(target_os = "linux", windows))]
mod update_page;
mod providers;
use library::*;
use panel::*;
pub(crate) use system::panel_kit;
use system::*;

type UiCommand = (ControlRequest, Option<InstalledSkills>);
pub struct UiState {
    pub page: NavPage,
    pub compact_chat: bool,
    pub snapshot: RuntimeSnapshot,
    pub connected_to_daemon: bool,
    pub notice: Option<(String, bool)>,
    cmd_tx: Option<std_mpsc::Sender<UiCommand>>,
    ui_handle: Option<rune::AppHandle<UiState>>,

    // Text inputs
    panel: Panel,
    setup: setup::Setup,
    dictations: Vec<kova_core::dictation::Entry>,
    signature: TextEdit,
    send_phrase: TextEdit,
    memory: memory::MemoryPanel,
    tasks: tasks::TasksPanel,
    providers: providers::Panel,
    pub chat_input: TextEdit,
    pub chat_attach_screen: bool,
    pub chat_attach_clipboard: bool,
    pub chat_attach_files: Vec<String>,
    pub chat_attach_menu_open: bool,
    pub chat_auto_scroll: bool,
    pub pair_name: TextEdit,
    pub pair_link: TextEdit,
    pub brain_dir: TextEdit,
    pub wake_phrases: TextEdit,
    pub stop_phrases: TextEdit,
    pub wake_model_path: TextEdit,
    pub address_phrases: TextEdit,
    pub gate_base_url: TextEdit,
    pub gate_api_key: TextEdit,
    pub gate_model_custom: TextEdit,
    pub dataset_dir: TextEdit,
    pub models_dir_input: TextEdit,
    pub remote_tts_url: TextEdit,
    pub remote_tts_api_key: TextEdit,
    pub remote_tts_model: TextEdit,
    pub remote_tts_voice: TextEdit,
    pub remote_tts_name: TextEdit,
    pub clone_voice_name: TextEdit,
    pub clone_voice_transcript: TextEdit,
    pub custom_persona_input: TextEdit,
    pub vocab_term: TextEdit,
    pub vocab_sounds_like: TextEdit,
    pub test_speech: TextEdit,
    speed_test: speed_test::State,
    answers: HashMap<String, TextEdit>,
    pub brain_dir_synced: bool,
    pub wake_phrases_synced: bool,
    pub stop_phrases_synced: bool,
    pub wake_path_synced: bool,
    pub address_phrases_synced: bool,
    pub gate_url_synced: bool,
    pub gate_model_synced: bool,
    pub dataset_dir_synced: bool,
    pub tts_inputs_synced: bool,

    // Dropdown / Combobox states
    pub overview_mode_dd: SelectState,
    pub overview_output_dd: SelectState,
    pub chat_output_dd: SelectState,
    pub voice_output_dd: SelectState,
    pub general_chat_width_dd: SelectState,
    pub overlay_monitor_dd: SelectState,
    pub overlay_corner_dd: SelectState,

    pub target_server_dd: SelectState,
    pub target_project_dd: ComboboxState,
    pub target_session_dd: SelectState,
    pub pinned_session_dd: ComboboxState,
    pub target_agent_dd: SelectState,
    pub target_model_dd: ComboboxState,
    pub target_effort_dd: SelectState,

    pub brain_server_dd: SelectState,
    pub brain_model_dd: ComboboxState,
    pub brain_effort_dd: SelectState,
    pub brain_ctx_dd: SelectState,

    pub mic_dd: SelectState,
    pub speaker_dd: SelectState,
    pub wake_engine_dd: SelectState,
    pub tts_backend_dd: SelectState,
    pub voice_dd: SelectState,
    pub kokoro_voice_dd: SelectState,
    pub fish_quant_dd: SelectState,
    pub cloned_voice_dd: SelectState,
    pub remote_tts_fmt_dd: SelectState,
    pub persona_dd: SelectState,

    pub ambient_mode_dd: SelectState,
    pub gate_backend_dd: SelectState,
    pub transcript_mode_dd: SelectState,
    pub gate_openai_model_dd: ComboboxState,
    pub gate_oc_server_dd: SelectState,
    pub gate_oc_model_dd: ComboboxState,

    pub image_cache: Arc<ImageCache>,
    pub loaded_images: Arc<Mutex<HashMap<String, Image>>>,
    last_refresh_at: HashMap<String, Instant>,
}

impl Default for UiState {
    fn default() -> Self {
        let snap = RuntimeSnapshot::default();
        let brain_dir = snap.config.brain.project_dir.to_string_lossy().into_owned();
        let wake_phrases = snap.config.voice.wake_phrases.clone();
        let stop_phrases = snap.config.voice.stop_phrases.clone();
        let wake_path = snap
            .config
            .voice
            .wake_word_model
            .to_string_lossy()
            .into_owned();
        let address_phrases = snap.config.ambient.address_phrases.clone();
        let gate_url = snap.config.ambient.openai_base_url.clone();
        let gate_model = snap.config.ambient.openai_model.clone();
        let dataset_dir = snap
            .config
            .ambient
            .dataset_dir
            .to_string_lossy()
            .into_owned();
        let models_dir = snap.config.tts.models_dir.to_string_lossy().into_owned();
        let remote_url = snap.config.tts.remote_base_url.clone();
        let remote_model = snap.config.tts.remote_model.clone();
        let remote_voice = snap.config.tts.remote_voice.clone();
        let remote_name = snap.config.tts.remote_voices.get(&remote_voice).cloned().unwrap_or_default();
        let custom_persona = snap.config.tts.custom_persona.clone();
        Self {
            page: NavPage::General,
            compact_chat: false,
            snapshot: snap,
            connected_to_daemon: false,
            notice: None,
            cmd_tx: None,
            ui_handle: None,
            panel: Panel::default(),
            setup: Default::default(),
            dictations: Vec::new(),
            signature: Default::default(),
            send_phrase: Default::default(),
            memory: Default::default(),
            tasks: Default::default(),
            providers: Default::default(),
            chat_input: TextEdit::new(""),
            chat_attach_screen: false,
            chat_attach_clipboard: false,
            chat_attach_files: Vec::new(),
            chat_attach_menu_open: false,
            chat_auto_scroll: true,
            pair_name: TextEdit::new("Desktop"),
            pair_link: TextEdit::new(""),
            brain_dir: TextEdit::new(brain_dir),
            wake_phrases: TextEdit::new(wake_phrases),
            stop_phrases: TextEdit::new(stop_phrases),
            wake_model_path: TextEdit::new(wake_path),
            address_phrases: TextEdit::new(address_phrases),
            gate_base_url: TextEdit::new(gate_url),
            gate_api_key: TextEdit::new(""),
            gate_model_custom: TextEdit::new(gate_model),
            dataset_dir: TextEdit::new(dataset_dir),
            models_dir_input: TextEdit::new(models_dir),
            remote_tts_url: TextEdit::new(remote_url),
            remote_tts_api_key: TextEdit::new(""),
            remote_tts_model: TextEdit::new(remote_model),
            remote_tts_voice: TextEdit::new(remote_voice),
            remote_tts_name: TextEdit::new(remote_name),
            clone_voice_name: TextEdit::new(""),
            clone_voice_transcript: TextEdit::new(""),
            custom_persona_input: TextEdit::new(custom_persona),
            vocab_term: TextEdit::new(""),
            vocab_sounds_like: TextEdit::new(""),
            test_speech: TextEdit::new(""),
            speed_test: Default::default(),
            answers: HashMap::new(),
            brain_dir_synced: false,
            wake_phrases_synced: false,
            stop_phrases_synced: false,
            wake_path_synced: false,
            address_phrases_synced: false,
            gate_url_synced: false,
            gate_model_synced: false,
            dataset_dir_synced: false,
            tts_inputs_synced: false,
            overview_mode_dd: SelectState::default(),
            overview_output_dd: SelectState::default(),
            chat_output_dd: SelectState::default(),
            voice_output_dd: SelectState::default(),
            general_chat_width_dd: SelectState::default(),
            overlay_monitor_dd: SelectState::default(),
            overlay_corner_dd: SelectState::default(),

            target_server_dd: SelectState::default(),
            target_project_dd: ComboboxState::default(),
            target_session_dd: SelectState::default(),
            pinned_session_dd: ComboboxState::default(),
            target_agent_dd: SelectState::default(),
            target_model_dd: ComboboxState::default(),
            target_effort_dd: SelectState::default(),
            brain_server_dd: SelectState::default(),
            brain_model_dd: ComboboxState::default(),
            brain_effort_dd: SelectState::default(),
            brain_ctx_dd: SelectState::default(),
            mic_dd: SelectState::default(),
            speaker_dd: SelectState::default(),
            wake_engine_dd: SelectState::default(),
            tts_backend_dd: SelectState::default(),
            voice_dd: SelectState::default(),
            kokoro_voice_dd: SelectState::default(),
            fish_quant_dd: SelectState::default(),
            cloned_voice_dd: SelectState::default(),
            remote_tts_fmt_dd: SelectState::default(),
            persona_dd: SelectState::default(),
            ambient_mode_dd: SelectState::default(),
            gate_backend_dd: SelectState::default(),
            transcript_mode_dd: SelectState::default(),
            gate_openai_model_dd: ComboboxState::default(),
            gate_oc_server_dd: SelectState::default(),
            gate_oc_model_dd: ComboboxState::default(),
            image_cache: Arc::new(ImageCache::new(Arc::new(|| {}))),
            loaded_images: Arc::new(Mutex::new(HashMap::new())),
            last_refresh_at: HashMap::new(),
        }
    }
}

impl UiState {
    fn expand_panel(&mut self, tx: &mut Tx) {
        if self.compact_chat {
            tx.set_window_size_limits(Some((890., 530.)), None);
            if self.panel.started_compact {
                tx.resize_window((960., 680.));
                self.panel.started_compact = false;
            }
            self.compact_chat = false;
        }
    }
    fn refresh_dictations(&mut self) {
        self.send(ControlRequest::GetDictations);
    }

    fn send(&mut self, req: ControlRequest) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send((req, None));
        }
    }

    fn apply_snapshot(&mut self, snap: RuntimeSnapshot) {
        let first = !self.connected_to_daemon;
        if first
            && !self.compact_chat
            && !snap.config.panel.setup_pending
            && self.page == NavPage::General
            && snap.config.dictation.mode == kova_core::dictation::Mode::Dictation
        {
            self.page = NavPage::Dictation;
        }
        let show_history = match self.panel.wizard {
            Some(6) => snap.config.dictation.mode != kova_core::dictation::Mode::Assistant,
            Some(_) => false,
            None => self.page == NavPage::Dictation && !snap.config.panel.setup_pending,
        };
        let refresh_history = show_history
            && (first || self.snapshot.dictation.revision != snap.dictation.revision);
        let old = &self.snapshot.config.dictation;
        let new = &snap.config.dictation;
        if first || old.start_phrases != new.start_phrases {
            self.panel.start_phrases = TextEdit::new(&new.start_phrases);
        }
        if first || old.cancel_phrases != new.cancel_phrases {
            self.panel.cancel_phrases = TextEdit::new(&new.cancel_phrases);
        }
        if first || old.delete_phrases != new.delete_phrases {
            self.panel.delete_phrases = TextEdit::new(&new.delete_phrases);
        }
        if first || self.snapshot.config.dictation.stop_phrase != snap.config.dictation.stop_phrase {
            self.panel.stop_phrase = TextEdit::new(&snap.config.dictation.stop_phrase);
        }
        if first || self.snapshot.config.dictation.signature_text != snap.config.dictation.signature_text {
            self.signature = TextEdit::new(&snap.config.dictation.signature_text);
        }
        if first || self.snapshot.config.dictation.send_phrase != snap.config.dictation.send_phrase {
            self.send_phrase = TextEdit::new(&snap.config.dictation.send_phrase);
        }
        self.providers.sync(&snap.config);
        if self.page == NavPage::Memory && self.snapshot.memory_version != snap.memory_version {
            self.load_memory(None);
        }
        let changed = self.snapshot.config.brain.connection_id != snap.config.brain.connection_id
            || self.snapshot.config.brain.project_dir != snap.config.brain.project_dir;
        if !self.connected_to_daemon || changed {
            self.setup.confirm = None;
            self.refresh_managed();
        }
        if changed {
            self.brain_model_dd = Default::default();
            self.brain_server_dd = Default::default();
            self.brain_effort_dd = Default::default();
        }
        if !self.brain_dir_synced || changed {
            self.brain_dir = TextEdit::new(snap.config.brain.project_dir.to_string_lossy());
            self.brain_dir_synced = true;
        }
        if !self.wake_phrases_synced {
            self.wake_phrases = TextEdit::new(&snap.config.voice.wake_phrases);
            self.wake_phrases_synced = true;
        }
        if !self.stop_phrases_synced {
            self.stop_phrases = TextEdit::new(&snap.config.voice.stop_phrases);
            self.stop_phrases_synced = true;
        }
        if !self.wake_path_synced {
            self.wake_model_path =
                TextEdit::new(snap.config.voice.wake_word_model.to_string_lossy());
            self.wake_path_synced = true;
        }
        if !self.address_phrases_synced {
            self.address_phrases = TextEdit::new(&snap.config.ambient.address_phrases);
            self.address_phrases_synced = true;
        }
        if !self.gate_url_synced {
            self.gate_base_url = TextEdit::new(&snap.config.ambient.openai_base_url);
            self.gate_url_synced = true;
        }
        if !self.gate_model_synced {
            self.gate_model_custom = TextEdit::new(&snap.config.ambient.openai_model);
            self.gate_model_synced = true;
        }
        if !self.dataset_dir_synced {
            self.dataset_dir = TextEdit::new(snap.config.ambient.dataset_dir.to_string_lossy());
            self.dataset_dir_synced = true;
        }
        if !self.tts_inputs_synced {
            self.models_dir_input = TextEdit::new(snap.config.tts.models_dir.to_string_lossy());
            self.remote_tts_url = TextEdit::new(&snap.config.tts.remote_base_url);
            self.remote_tts_model = TextEdit::new(&snap.config.tts.remote_model);
            self.remote_tts_voice = TextEdit::new(&snap.config.tts.remote_voice);
            self.remote_tts_name = TextEdit::new(snap.config.tts.remote_voices.get(&snap.config.tts.remote_voice).cloned().unwrap_or_default());
            self.custom_persona_input = TextEdit::new(&snap.config.tts.custom_persona);
            self.tts_inputs_synced = true;
        }
        self.answers
            .retain(|key, _| snap.approvals.iter().any(|a| &a.id == key));
        for a in &snap.approvals {
            self.answers
                .entry(a.id.clone())
                .or_insert_with(|| TextEdit::new(""));
        }
        if !self.connected_to_daemon
            || self.snapshot.config.brain.project_dir != snap.config.brain.project_dir
        {
            self.panel.library.refresh(&snap.config);
        }
        self.panel.sync(&snap, !self.connected_to_daemon);
        if !self.connected_to_daemon {
            self.check_system(false);
        }
        self.panel.worker_refresh = Some(Instant::now());
        self.snapshot = snap;
        self.connected_to_daemon = true;
        if refresh_history {
            self.refresh_dictations();
        }
    }

    fn apply_snapshot_with_tx(&mut self, snap: RuntimeSnapshot, tx: &mut Tx) {
        let draft_changed = snap.live_message().is_some() && snap.live_message() != self.snapshot.live_message();
        let prev_empty = self.snapshot.chat.is_empty();
        let prev_last_id = self.snapshot.chat.last().map(|e| e.id.clone());
        self.apply_snapshot(snap);
        let next_last_id = self.snapshot.chat.last().map(|e| e.id.clone());
        if self.chat_auto_scroll && (draft_changed || next_last_id.is_some() && next_last_id != prev_last_id) {
            if prev_empty {
                tx.scroll_to_bottom_instant("chat-scroll");
            } else {
                tx.scroll_to_bottom("chat-scroll");
            }
        }
    }

    fn server_name(&self, connection_id: &str) -> String {
        if connection_id == setup::MANAGED {
            return "Managed by Kova".into();
        }
        self.snapshot
            .config
            .connection(connection_id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| connection_id.to_string())
    }

    fn load_missing_models(&mut self, connection_id: Option<String>) {
        let Some(cid) = connection_id else { return };
        if !self
            .snapshot
            .inventories
            .iter()
            .any(|inv| inv.connection_id == cid && !inv.models.is_empty())
        {
            self.refresh_connection_debounced(Some(cid));
        }
    }

    fn refresh_connection_debounced(&mut self, connection_id: Option<String>) {
        let Some(cid) = connection_id else { return };
        let now = Instant::now();
        if self
            .last_refresh_at
            .get(&cid)
            .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(2))
        {
            return;
        }
        self.last_refresh_at.insert(cid.clone(), now);
        self.send(ControlRequest::RefreshInventory { connection_id: cid });
    }
}

pub fn run_ui(paths: KovaPaths) {
    run_window(paths, false);
}

pub fn run_chat_window(paths: KovaPaths) {
    run_window(paths, true);
}

fn run_window(paths: KovaPaths, compact_chat: bool) {
    let (cmd_tx, cmd_rx) = std_mpsc::channel::<UiCommand>();
    let (title, size) = if compact_chat {
        ("Kova Chat", (460.0, 680.0))
    } else {
        ("Kova", (980., 760.))
    };
    let mut spec = AppSpec::new(title, size, UiState::default, view);
    spec.min_size = Some(if compact_chat {
        (440., 400.)
    } else {
        (890., 530.)
    });
    spec.poll = Some(|s, now, tx| {
        let mut changed = false;
        if matches!(s.page, NavPage::General | NavPage::Tasks)
            && s.snapshot.workers.iter().any(|w| {
                matches!(
                    w.status,
                    WorkerStatus::Running | WorkerStatus::WaitingOnChildren
                )
            })
        {
            tx.wake_at(now + 1.);
            if let Some(last) = s.panel.worker_refresh
                && last.elapsed() >= Duration::from_secs(1)
            {
                let delta = last.elapsed().as_secs();
                for w in &mut s.snapshot.workers {
                    if matches!(
                        w.status,
                        WorkerStatus::Running | WorkerStatus::WaitingOnChildren
                    ) {
                        w.elapsed_secs += delta;
                    }
                }
                s.panel.worker_refresh = Some(last + Duration::from_secs(delta));
                changed = true;
            }
        }
        if let Some((message, false)) = &s.notice {
            let duration = if message == "Settings saved" { 1.5 } else { 3. };
            let due = *s.panel.notice_due.get_or_insert(now + duration);
            if now >= due {
                s.notice = None;
                s.panel.notice_due = None;
                return true;
            }
            tx.wake_at(due);
        } else {
            s.panel.notice_due = None;
        }
        if let Some((_, start)) = &s.panel.highlight {
            if start.elapsed() >= Duration::from_secs(2) {
                s.panel.highlight = None;
                return true;
            }
            tx.wake_at(now + 0.25);
        }
        changed
    });
    spec.fonts = rune_theme_opencode::FONTS;
    spec.families = rune_theme_opencode::FAMILIES;
    spec.scenes = &[
        ("overview", |s| *s = preview_state(NavPage::General)),
        ("chat", |s| *s = preview_state(NavPage::Chat)),
        ("chat-compact", |s| {
            let mut st = preview_state(NavPage::Chat);
            st.compact_chat = true;
            *s = st;
        }),
        ("overlay", |s| *s = preview_state(NavPage::Overlay)),
        ("targets", |s| *s = preview_state(NavPage::Targets)),
        ("connections", |s| *s = preview_state(NavPage::Connections)),
        ("voice", |s| *s = preview_state(NavPage::Voice)),
        ("dictation", |s| *s = preview_state(NavPage::Dictation)),
        ("ambient", |s| *s = preview_state(NavPage::Ambient)),
        ("vocabulary", |s| *s = preview_state(NavPage::Vocabulary)),
        ("search", |s| {
            *s = preview_state(NavPage::General);
            s.panel.search = TextEdit::new("mic");
        }),
        ("setup", |s| {
            *s = preview_state(NavPage::General);
            s.panel.wizard = Some(0);
        }),
        ("general", |s| *s = preview_state(NavPage::General)),
        ("system", |s| *s = preview_state(NavPage::System)),
        ("opencode", |s| *s = preview_state(NavPage::OpenCode)),
        ("preferences", |s| *s = preview_state(NavPage::Preferences)),
        ("updates", |s| *s = preview_state(NavPage::Updates)),
        ("appearance", |s| *s = preview_state(NavPage::Appearance)),
        ("diagnostics", |s| *s = preview_state(NavPage::Diagnostics)),
        ("tasks", |s| *s = preview_state(NavPage::Tasks)),
        ("models", |s| *s = preview_state(NavPage::Models)),
        ("brain", |s| *s = preview_state(NavPage::Brain)),
        ("memory", |s| *s = preview_state(NavPage::Memory)),
        ("shortcuts", |s| *s = preview_state(NavPage::Shortcuts)),
        ("privacy", |s| *s = preview_state(NavPage::Privacy)),
        ("skills", |s| *s = preview_state(NavPage::Skills)),
        ("advanced", |s| *s = preview_state(NavPage::Advanced)),
    ];

    rune::set_app_id(if compact_chat {
        "dev.kova.chat"
    } else {
        "dev.kova.app"
    });
    let app = App::new(spec).color_scheme(ColorScheme::System);
    let handle = app.handle();
    let img_handle = handle.clone();

    let cmd_tx_init = cmd_tx.clone();
    let mut cmd_rx_slot = Some(cmd_rx);
    app.init(move || UiState {
        page: if compact_chat {
            NavPage::Chat
        } else {
            NavPage::General
        },
        compact_chat,
        panel: Panel {
            started_compact: compact_chat,
            ..Default::default()
        },
        cmd_tx: Some(cmd_tx_init),
        ui_handle: Some(img_handle.clone()),
        image_cache: Arc::new(ImageCache::new(Arc::new(move || {
            img_handle.update(|_, _| {});
        }))),
        ..UiState::default()
    })
    .on_ready(move |_| {
        let Some(cmd_rx) = cmd_rx_slot.take() else {
            return;
        };
        let handle = handle.clone();
        let paths = paths.clone();
        std::thread::Builder::new()
            .name("kova-ui-bridge".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime for UI bridge");
                rt.block_on(run_ui_bridge(paths, handle, cmd_rx));
            })
            .ok();
    })
    .run();
}

async fn run_ui_bridge(
    paths: KovaPaths,
    handle: rune::AppHandle<UiState>,
    cmd_rx: std_mpsc::Receiver<UiCommand>,
) {
    let paths_cmd = paths.clone();
    let handle_cmd = handle.clone();
    let runtime = tokio::runtime::Handle::current();
    std::thread::Builder::new()
        .name("kova-ui-cmd".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime for UI cmds");
            while let Ok((req, installed)) = cmd_rx.recv() {
                if matches!(req, ControlRequest::ManagedBrain { .. }) {
                    runtime.spawn(setup::dispatch(paths_cmd.clone(), handle_cmd.clone(), req));
                    continue;
                }
                if matches!(req, ControlRequest::Provider { .. }) {
                    runtime.spawn(providers::dispatch(paths_cmd.clone(), handle_cmd.clone(), req));
                    continue;
                }
                if matches!(req, ControlRequest::WorkerSession { .. }) {
                    runtime.spawn(tasks::dispatch(paths_cmd.clone(), handle_cmd.clone(), req));
                    continue;
                }
                let is_quit = matches!(req, ControlRequest::Quit);
                let saving_note = matches!(&req,ControlRequest::Memory { action:kova_core::memory::MemoryAction::Set {..} });
                let resp = rt.block_on(crate::ipc::send_request(&paths_cmd, &req));
                if let ControlRequest::SendTextTurn {
                    text,
                    attach_files,
                    attach_screen,
                    attach_clipboard,
                } = req
                {
                    let accepted = matches!(resp, Ok(ControlResponse::Ok { .. }));
                    handle_cmd.update(move |s, _| {
                        s.panel.sending = false;
                        if accepted {
                            if s.chat_input.text == text {
                                s.chat_input = TextEdit::new("");
                            }
                            s.chat_attach_files
                                .retain(|file| !attach_files.contains(file));
                            if attach_screen {
                                s.chat_attach_screen = false;
                            }
                            if attach_clipboard {
                                s.chat_attach_clipboard = false;
                            }
                        }
                    });
                }
                match resp {
                    Ok(ControlResponse::Dictations { entries }) => {
                        handle_cmd.update(move |s, _| s.dictations = entries);
                    }
                    Ok(ControlResponse::Provider { .. }) => {}
                    Ok(ControlResponse::Memory { view }) => {
                        handle_cmd.update(move |s, _| s.memory.receive(view));
                    }
                    Ok(ControlResponse::Ok { message, snapshot }) => {
                        if let Some(guard) = installed {
                            guard.commit();
                        }
                        handle_cmd.update(move |s, tx| {
                            if saving_note { s.memory.clear_editor(); }
                            if let Some(snap) = snapshot {
                                s.apply_snapshot_with_tx(*snap, tx);
                            }
                            if let Some(msg) = message {
                                s.panel.notice_due = None;
                                s.notice = Some((msg, false));
                            }
                        });
                        if is_quit {
                            std::process::exit(0);
                        }
                    }
                    Ok(ControlResponse::Error { message }) => {
                        handle_cmd.update(move |s, _| {
                            s.notice = Some((message, true));
                        });
                    }
                    Ok(ControlResponse::Snapshot { snapshot }) => {
                        handle_cmd.update(move |s, tx| {
                            s.apply_snapshot_with_tx(*snapshot, tx);
                        });
                    }
                    Err(err) => {
                        let msg = format!("Daemon unreachable: {err}");
                        handle_cmd.update(move |s, _| {
                            s.connected_to_daemon = false;
                            s.notice = Some((msg, true));
                        });
                    }
                }
            }
        })
        .ok();

    loop {
        let sock = paths.control_socket();
        if let Ok(mut stream) = crate::ipc::connect(&sock).await {
            if let Ok(mut payload) = serde_json::to_vec(&ControlRequest::Subscribe) {
                payload.push(b'\n');
                if stream.write_all(&payload).await.is_ok() {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    while let Ok(n) = reader.read_line(&mut line).await {
                        if n == 0 {
                            break;
                        }
                        if let Ok(ControlResponse::Snapshot { snapshot }) =
                            serde_json::from_str::<ControlResponse>(line.trim())
                        {
                            handle.update(move |s, tx| {
                                s.apply_snapshot_with_tx(*snapshot, tx);
                            });
                        }
                        line.clear();
                    }
                }
            }
        }
        handle.update(|s, _| {
            s.connected_to_daemon = false;
        });
        tokio::time::sleep(std::time::Duration::from_millis(750)).await;
    }
}

const SIDEBAR_WIDTH: f32 = 221.;

pub fn view(state: &UiState, cx: &mut Cx<UiState>) -> El {
    let width = cx.window_size().0;
    cx.reduced_motion(state.snapshot.config.panel.reduced_motion || cx.system_reduced_motion());
    let k = &panel_kit(
        &state.snapshot,
        cx.system_dark(),
        cx.system_text_scale(),
        cx.system_increased_contrast(),
    );
    let mut overlays: Vec<El> = Vec::new();

    let window = if state.compact_chat {
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(k.c.bg_base)
            .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
            .child(chat_surface(state, k, &mut overlays, true, width))
    } else {
        let mut shell = row()
            .key("root")
            .w_full()
            .h_full()
            .py(10.)
            .pr(10.)
            .fill(k.c.bg_deep)
            .hover_motion_within(Anim::INSTANT, Anim::INSTANT);
        let mut width = width - 10.;
        if state.panel.wizard.is_none() {
            shell = shell.child(navigation(state, k));
            width -= SIDEBAR_WIDTH;
        } else {
            shell = shell.pl(10.);
        }
        shell.child(
            panel_body(state, k, &mut overlays, width)
                .fill(k.c.bg_base)
                .radius(8.)
                .clip_rounded(8.)
                .border(1., k.c.border_muted),
        )
    };

    // Keep feedback out of the page layout and below any open picker or dialog.
    if let Some((msg, error)) = &state.notice {
        overlays.insert(0, notice_overlay(state, msg, *error, cx.window_size(), k));
    }
    rune_kit::root(window, overlays)
}

fn notice_overlay(state: &UiState, msg: &str, error: bool, (width, height): (f32, f32), k: &Kit) -> El {
    let bottom = if state.panel.wizard.is_some() {
        80.
    } else if state.compact_chat || state.page == NavPage::Chat {
        100.
    } else {
        24.
    };
    let preferred: f32 = if !error && msg == "Settings saved" { 164. } else { 360. };
    let toast_width = preferred.min((width - 32.).max(0.));
    let toast = if error {
        // Keep the close button reachable even for a long diagnostic.
        rune_kit::Toast::new("app-notice", "Error")
            .role("alert")
            .lead(status_dot(k.c.danger.icon, 8.))
            .on_close(|s: &mut UiState| s.notice = None)
            .child(
                col().w_full().max_h(height * 0.4).scroll(ScrollSpec::default())
                    .child(text(msg).font(k.ty.ui).color(k.c.text_base).wrap()),
            )
    } else {
        rune_kit::Toast::new("app-notice", msg)
            .wrap_title(true)
            .lead(rune::icon(k.glyph.check, 16.).color(k.c.success.icon))
    };
    rune_kit::ToastRegion::new()
        .pin(Some((width - toast_width) / 2.), None, None, Some(bottom))
        .toast(toast.width(toast_width).build(k))
        .build(k)
}

fn detail_pane(state: &UiState, k: &Kit, overlays: &mut Vec<El>, width: f32) -> El {
    if state.page == NavPage::Chat {
        return chat_surface(state, k, overlays, false, width);
    }

    let mut inner = col().w_full().px(16.).py(14.).gap(20.);
    inner = inner.max_w(1040.);

    let previous = HIGHLIGHT.replace(state.panel.highlight.as_ref().map(|(key, _)| key.clone()));
    inner = match state.page {
        NavPage::General => home_page(state, k, overlays, inner),
        NavPage::Tasks => tasks_page(state, k, overlays, inner),
        NavPage::OpenCode | NavPage::System => settings_index(state, k, overlays, inner),
        NavPage::Chat => unreachable!(),
        NavPage::Overlay => overlay_page(state, k, overlays, inner),
        NavPage::Targets => targets_page(state, k, overlays, inner),
        NavPage::Connections => connections_page(state, k, overlays, inner),
        NavPage::Voice => voice_page(state, k, overlays, inner),
        NavPage::Dictation => dictation::page(state, k, overlays, inner),
        NavPage::Ambient => ambient_page(state, k, overlays, inner),
        NavPage::Vocabulary => vocabulary_page(state, k, inner),
        NavPage::Preferences => preferences_page(state, k, overlays, inner),
        NavPage::Brain => brain_page(state, k, overlays, inner),
        NavPage::Memory => memory::page(state, k, inner),
        NavPage::Privacy => privacy_page(state, k, inner),
        NavPage::Models => models_page(state, k, inner),
        NavPage::Skills => skills_page(state, k, inner),
        NavPage::Diagnostics => diagnostics_page(state, k, inner),
        NavPage::Advanced => advanced_page(state, k, inner),
        #[cfg(any(target_os = "linux", windows))]
        NavPage::Updates => update_page::view_updates(state, k, inner),
        #[cfg(not(any(target_os = "linux", windows)))]
        NavPage::Updates => inner.child(section_card(
            "Kova updates",
            vec![hint("Automatic updates and rollback are available on Linux and Windows.", k)],
            k,
        )),
        NavPage::Appearance => appearance_page(state, k, overlays, inner),
        NavPage::Shortcuts => shortcuts_page(state, k, inner),
    };
    HIGHLIGHT.set(previous);

    col()
        .key("detail-scroll")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.)
        .scroll(ScrollSpec::default())
        .child(row().w_full().justify_center().child(inner))
}


// ---------------------------------------------------------------------------
// 1. Overview
// ---------------------------------------------------------------------------

fn tasks_page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, mut page: El) -> El {
    let snap = &state.snapshot;
    // Pending approvals banner
    if !snap.approvals.is_empty() {
        let mut rows = Vec::new();
        for app in &snap.approvals {
            let app_id = app.id.clone();
            let app_id_always = app.id.clone();
            let app_id_deny = app.id.clone();
            let is_form = app.kind == kova_core::ApprovalKind::Form;
            let srv = state.server_name(&app.connection_id);

            let mut item = col().w_full().gap(8.0).child(
                row()
                    .w_full()
                    .center_y()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text(format!("{} · {srv}", app.title))
                            .font(k.ty.ui_medium)
                            .color(k.c.text_base),
                    )
                    .child(if let Some(reason) = &app.destructive_reason {
                        Badge::new(format!("Destructive: {reason}"))
                            .variant(BadgeVariant::Danger)
                            .build(k)
                    } else {
                        Badge::new(if is_form { "Question" } else { "Permission" })
                            .variant(BadgeVariant::Warning)
                            .build(k)
                    }),
            );
            item = item.child(
                text(&app.detail)
                    .font(k.ty.mono)
                    .color(k.c.text_muted)
                    .wrap(),
            );

            if is_form {
                let ans_id = app.id.clone();
                let edit_id = app.id.clone();
                let blank = TextEdit::new("");
                item = item.child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(
                            TextInput::new(state.answers.get(&ans_id).unwrap_or(&blank))
                                .placeholder("Type answer…")
                                .on_edit(move |s: &mut UiState| {
                                    s.answers
                                        .entry(edit_id.clone())
                                        .or_insert_with(|| TextEdit::new(""))
                                })
                                .build(k)
                                .grow(1.0),
                        )
                        .child(
                            Button::new("Answer")
                                .variant(ButtonVariant::Contrast)
                                .on_press(move |s: &mut UiState| {
                                    let Some(ans) = s
                                        .answers
                                        .get(&ans_id)
                                        .map(|a| a.text.to_string())
                                        .filter(|a| !a.trim().is_empty())
                                    else {
                                        return;
                                    };
                                    s.send(ControlRequest::ReplyApproval {
                                        approval_id: ans_id.clone(),
                                        action: ApprovalAction::Answer,
                                        answer: Some(ans),
                                        confirmed_by_ui: true,
                                    });
                                })
                                .build(k),
                        ),
                );
            } else {
                item = item.child(
                    row()
                        .gap(8.0)
                        .child(
                            Button::new(if app.destructive_reason.is_some() {
                                "Approve destructive action"
                            } else {
                                "Approve once"
                            })
                            .variant(if app.destructive_reason.is_some() {
                                ButtonVariant::Danger
                            } else {
                                ButtonVariant::Contrast
                            })
                            .on_press(move |s: &mut UiState| {
                                s.send(ControlRequest::ReplyApproval {
                                    approval_id: app_id.clone(),
                                    action: ApprovalAction::Approve,
                                    answer: None,
                                    confirmed_by_ui: true,
                                });
                            })
                            .build(k),
                        )
                        .child(
                            Button::new("Always")
                                .variant(ButtonVariant::Neutral)
                                .on_press(move |s: &mut UiState| {
                                    s.send(ControlRequest::ReplyApproval {
                                        approval_id: app_id_always.clone(),
                                        action: ApprovalAction::ApproveAlways,
                                        answer: None,
                                        confirmed_by_ui: true,
                                    });
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Deny")
                                .variant(ButtonVariant::Ghost)
                                .on_press(move |s: &mut UiState| {
                                    s.send(ControlRequest::ReplyApproval {
                                        approval_id: app_id_deny.clone(),
                                        action: ApprovalAction::Deny,
                                        answer: None,
                                        confirmed_by_ui: true,
                                    });
                                })
                                .build(k),
                        ),
                );
            }
            rows.push(item);
        }
        page = page.child(section_card("Needs attention", rows, k));
    }

    page = page.child(tasks::attachments(state, k, overlays));
    for active in [true, false] {
        let mut worker_rows = Vec::new();
        for w in snap.workers.iter().filter(|w| {
            matches!(
                w.status,
                WorkerStatus::Running | WorkerStatus::WaitingOnChildren
            ) == active
        }) {
            let badge_v = match w.status {
                WorkerStatus::Running | WorkerStatus::WaitingOnChildren => BadgeVariant::Accent,
                WorkerStatus::Succeeded => BadgeVariant::Success,
                WorkerStatus::Failed => BadgeVariant::Danger,
                WorkerStatus::Interrupted => BadgeVariant::Neutral,
            };
            let status_txt = match w.status {
                WorkerStatus::Running => "Running".to_string(),
                WorkerStatus::WaitingOnChildren => {
                    format!("Waiting ({} child)", w.active_children)
                }
                WorkerStatus::Succeeded => "Done".to_string(),
                WorkerStatus::Failed => "Failed".to_string(),
                WorkerStatus::Interrupted => "Stopped".to_string(),
            };
            let cid = w.connection_id.clone();
            let sid = w.session_id.clone();
            let srv = state.server_name(&w.connection_id);
            let running = matches!(
                w.status,
                WorkerStatus::Running | WorkerStatus::WaitingOnChildren
            );
            let mut right = row()
                .gap(8.0)
                .center_y()
                .child(Badge::new(status_txt).variant(badge_v).build(k));
            if running {
                right = right.child(
                    Button::new("Stop")
                        .variant(ButtonVariant::Ghost)
                        .on_press(move |s: &mut UiState| {
                            s.send(ControlRequest::AbortWorker {
                                connection_id: cid.clone(),
                                session_id: sid.clone(),
                            });
                        })
                        .build(k),
                );
            }
            let url = worker_url(snap, w);
            if let Some(url) = url {
                right = right.child(
                    Button::new("Open")
                        .on_press(move |_: &mut UiState| open_external_url(&url))
                        .build(k),
                );
            }
            worker_rows.push(setting_row(
                &w.title,
                &(format!(
                    "{srv} · {} · {} · {}s",
                    short_path(&w.project_dir),
                    w.model,
                    w.elapsed_secs
                ) + &w
                    .progress
                    .as_ref()
                    .map(|v| format!("\n{v}"))
                    .unwrap_or_default()),
                right,
                k,
            ));
        }
        if !worker_rows.is_empty() {
            page = page.child(section_card(
                if active { "Running" } else { "Completed" },
                worker_rows,
                k,
            ));
        }
    }
    // Recent Activity
    let mut turn_rows = Vec::new();
    if snap.recent_turns.is_empty() {
        turn_rows.push(
            text("No turns yet. Start a conversation in Chat.")
                .font(k.ty.caption())
                .color(k.c.text_muted),
        );
    } else {
        for turn in snap.recent_turns.iter().rev().take(8) {
            let (who, badge_v) = match turn.role {
                TurnRole::User => ("You", BadgeVariant::Neutral),
                TurnRole::Assistant => ("Kova", BadgeVariant::Accent),
                TurnRole::System => ("System", BadgeVariant::Subtle),
            };
            turn_rows.push(
                row()
                    .w_full()
                    .gap(10.0)
                    .child(Badge::new(who).variant(badge_v).build(k))
                    .child(
                        text(&turn.text)
                            .font(k.ty.ui_compact)
                            .color(k.c.text_base)
                            .wrap()
                            .grow(1.0),
                    ),
            );
        }
    }
    page = page.child(section_card("Recent activity", turn_rows, k));

    page
}

// ---------------------------------------------------------------------------
// 1b. Kova Chat (Clean rich Markdown, syntax-highlighted code, diffs, Mermaid, images)
// ---------------------------------------------------------------------------

fn output_mode_options() -> Vec<SelectOption> {
    vec![
        SelectOption::new(
            OutputMode::VoiceOnly.as_str(),
            OutputMode::VoiceOnly.label(),
        ),
        SelectOption::new(OutputMode::ChatOnly.as_str(), OutputMode::ChatOnly.label()),
        SelectOption::new(OutputMode::Both.as_str(), OutputMode::Both.label()),
    ]
}

fn submit_chat_composer(s: &mut UiState, tx: &mut Tx) {
    let text = s.chat_input.text.to_string();
    let has_attachments =
        s.chat_attach_screen || s.chat_attach_clipboard || !s.chat_attach_files.is_empty();
    if s.panel.sending || (text.trim().is_empty() && !has_attachments) {
        return;
    }
    let attach_screen = s.chat_attach_screen;
    let attach_clipboard = s.chat_attach_clipboard;
    let attach_files = s.chat_attach_files.clone();
    s.panel.sending = true;
    s.chat_attach_menu_open = false;
    s.chat_auto_scroll = true;
    tx.scroll_to_bottom("chat-scroll");
    s.send(ControlRequest::SendTextTurn {
        text,
        attach_screen,
        attach_clipboard,
        attach_files,
    });
}

const MODEL_LICENSES: &str = "https://github.com/James-Wolfley/kova/blob/main/docs/model-licenses.md";
const FISH_FILES: &str = "https://huggingface.co/rodrigomt/s2-pro-gguf/tree/a7320690b5585b03b20ed6484b55926f3015f48d";
const FISH_LICENSE: &str = "https://huggingface.co/rodrigomt/s2-pro-gguf/blob/a7320690b5585b03b20ed6484b55926f3015f48d/LICENSE.md";

fn open_external_url(url: &str) {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(trimmed).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(trimmed).spawn();
    #[cfg(target_os = "windows")]
    if let Ok(url) = reqwest::Url::parse(trimmed) {
        if matches!(url.scheme(), "https" | "http") {
            use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
            let wide: Vec<u16> = url.as_str().encode_utf16().chain([0]).collect();
            // SAFETY: wide is NUL terminated and remains live throughout the call.
            unsafe {
                ShellExecuteW(std::ptr::null_mut(), windows_sys::w!("open"), wide.as_ptr(),
                    std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
            }
        }
    }
}

pub(crate) fn resolve_chat_image(
    cache: &ImageCache,
    store: &Mutex<HashMap<String, Image>>,
    src: &str,
) -> Option<Image> {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(existing) = store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(trimmed)
        .cloned()
    {
        return Some(existing);
    }
    let loaded = if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, payload) = rest.split_once(',')?;
        if !meta.contains(";base64") {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload.trim())
            .ok()?;
        let mime = meta.split(';').next().unwrap_or("image/png").trim();
        cache.load_mime(bytes, mime, 720.0, 2.0)
    } else {
        let local = trimmed.strip_prefix("file://").unwrap_or(trimmed);
        let path = Path::new(local);
        if !path.is_file() {
            return None;
        }
        cache.file(path, 720.0, 2.0)
    };
    let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() > 64 {
        guard.clear();
    }
    guard.insert(trimmed.to_string(), loaded.clone());
    Some(loaded)
}

fn friendly_tool_label(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty()
        || matches!(
            lower.as_str(),
            "speak" | "reply" | "kova_speak" | "kova_reply"
        )
    {
        return None;
    }
    let label = match lower.as_str() {
        "bash" | "shell" | "run_command" | "terminal" => "Shell",
        "websearch" | "web_search" | "search_web" => "Web Search",
        "webfetch" | "web_fetch" | "fetch" => "Web Fetch",
        "read" | "read_file" => "Read",
        "edit" | "edit_file" | "patch" | "apply_patch" => "Edit",
        "write" | "write_file" => "Write",
        "grep" | "rg" | "search" => "Search",
        "glob" | "find" | "ls" | "list" | "list_dir" => "Files",
        "kova_capture_screen" | "capture_screen" => "Screen",
        "kova_read_clipboard" | "read_clipboard" => "Clipboard",
        "kova_dispatch_task" | "dispatch_task" | "task" => "Worker",
        "kova_worker_status" | "worker_status" => "Workers",
        "kova_update_settings" | "update_settings" | "kova_get_settings" | "get_settings" => {
            "Settings"
        }
        "kova_list_inventory" | "list_inventory" => "Inventory",
        "kova_reply_or_control" | "reply_or_control" => "Control",
        _ if lower.starts_with("browser") || lower.starts_with("browse") => "Browser",
        _ if lower.starts_with("blender") => "Blender",
        _ if lower.starts_with("godot") => "Godot",
        _ if lower.starts_with("memory") || lower.starts_with("notes") => "Memory",
        _ => {
            let head = lower
                .split(|c| c == '_' || c == '-' || c == '.' || c == ':')
                .find(|seg| !seg.is_empty() && *seg != "mcp" && *seg != "kova")
                .unwrap_or(&lower);
            return Some(capitalize(head));
        }
    };
    Some(label.to_string())
}

/// Formats a compact, OpenCode-style single-line tool summary (e.g. `"Used 5 · Shell, Search, Edit"`).
pub(crate) fn format_tool_summary(tools: &[String]) -> Option<String> {
    let mut total = 0usize;
    let mut unique: Vec<String> = Vec::new();
    for raw in tools {
        let Some(label) = friendly_tool_label(raw) else {
            continue;
        };
        total += 1;
        if !unique.iter().any(|u| u == &label) {
            unique.push(label);
        }
    }
    if total == 0 {
        return None;
    }
    const MAX_LABELS: usize = 4;
    let shown = if unique.len() > MAX_LABELS {
        let extra = unique.len() - MAX_LABELS;
        format!("{} +{extra}", unique[..MAX_LABELS].join(", "))
    } else {
        unique.join(", ")
    };
    Some(format!("Used {total} · {shown}"))
}

pub(crate) fn build_entry_markdown(entry: &ChatEntry) -> String {
    let mut full_md = entry.markdown.clone();
    for att in &entry.attachments {
        if !att.source.trim().is_empty() && !full_md.contains(&att.source) {
            if !full_md.is_empty() {
                full_md.push_str("\n\n");
            }
            let alt = if att.alt.trim().is_empty() {
                "Attachment"
            } else {
                att.alt.trim()
            };
            full_md.push_str(&format!("![{alt}]({})", att.source));
        }
    }
    full_md
}

pub(crate) fn kova_markdown_style(k: &Kit, avail_w: f32, surface_alpha: f32) -> MarkdownStyle {
    let code_surface = if surface_alpha < 0.999 {
        k.c.layer_01.alpha(surface_alpha.clamp(0.2, 1.0))
    } else {
        k.c.layer_01
    };
    let subgraph = k.alpha(k.c.text_base, if k.dark { 0.04 } else { 0.03 });
    // Soft elevated grey surface (`layer_01`) with no harsh wireframe outline for Mermaid diagrams
    // and code blocks. Keep diagram surface opaque per rune-kit guidance so internal lines stay
    // crisp without overlapping alpha brightening (overlay outer fade handles translucency).
    MarkdownStyle::from_kit(k)
        .diagram_max_width(avail_w.max(160.0))
        .diagram_min_scale(0.0)
        .diagram_surface(k.c.layer_01, rune::Color::TRANSPARENT, subgraph)
        .code_block(code_surface, rune::Color::TRANSPARENT)
        .code_block_radius(8.0)
}

fn render_chat_entry(
    entry: &ChatEntry,
    show_tools: bool,
    max_content_w: f32,
    img_cache: &Arc<ImageCache>,
    img_store: &Arc<Mutex<HashMap<String, Image>>>,
    k: &Kit,
) -> El {
    let is_user = entry.role == TurnRole::User;
    let full_md = build_entry_markdown(entry);

    if is_user {
        let user_max_w = (max_content_w * 0.78).max(200.0);
        let md_style = kova_markdown_style(k, user_max_w, 1.0);
        let cache_for_md = Arc::clone(img_cache);
        let store_for_md = Arc::clone(img_store);
        let body = Markdown::new(&full_md)
            .images(move |src| resolve_chat_image(&cache_for_md, &store_for_md, src))
            .image_frame(move |_el, frame| {
                let (draw_w, draw_h) = if let Some([iw, ih]) = frame.image.size() {
                    let iw = iw.max(1) as f32;
                    let ih = ih.max(1) as f32;
                    let scale = (user_max_w / iw).min(1.0);
                    (iw * scale, ih * scale)
                } else {
                    (user_max_w, user_max_w * 0.5625)
                };
                el().role("image")
                    .label(if frame.alt.is_empty() {
                        "Image preview"
                    } else {
                        frame.alt
                    })
                    .w(draw_w)
                    .h(draw_h)
                    .pixels_fit(frame.image.pixels(), SurfaceFit::Fit)
                    .radius(6.0)
            })
            .on_link(|_s: &mut UiState, url| open_external_url(url))
            .render(&md_style)
            .key(format!("chat-md-{}", entry.id))
            .min_w(0.0);

        let misheard = entry.markdown.clone();
        let user_col = col()
            .max_w(user_max_w)
            .min_w(0.0)
            .items_end()
            .gap(4.0)
            .child(
                row()
                    .center_y()
                    .gap(8.)
                    .child(
                        Button::new("Correct")
                            .variant(ButtonVariant::Ghost)
                            .on_press(move |s: &mut UiState, tx: &mut Tx| {
                                s.expand_panel(tx);
                                s.vocab_sounds_like = TextEdit::new(&misheard);
                                s.vocab_term = TextEdit::new("");
                                s.panel.library.editing = None;
                                navigate(s, tx, NavPage::Vocabulary);
                            })
                            .build(k)
                            .help("Add a vocabulary correction"),
                    )
                    .child(text("You").font(k.ty.caption()).color(k.c.text_muted)),
            )
            .child(body);

        return row()
            .key(format!("chat-entry-{}", entry.id))
            .w_full()
            .min_w(0.0)
            .py(4.0)
            .justify_end()
            .child(user_col);
    }

    let (role_label, role_badge) = match entry.role {
        TurnRole::Assistant => ("Kova", BadgeVariant::Accent),
        TurnRole::System => ("System", BadgeVariant::Subtle),
        TurnRole::User => unreachable!(),
    };

    let tool_summary = if show_tools && entry.role == TurnRole::Assistant {
        format_tool_summary(&entry.tools_used)
    } else {
        None
    };

    let mut right_meta = row().center_y().gap(6.0).min_w(0.);
    if let Some(ref summary) = tool_summary {
        right_meta = right_meta.child(
            text(summary.as_str())
                .font(k.ty.caption())
                .wrap()
                .color(k.c.text_muted),
        );
    }
    if entry.spoken {
        right_meta = right_meta.child(Badge::new("Spoken").variant(BadgeVariant::Subtle).build(k));
    }

    let mut header = row()
        .flex_wrap()
        .w_full()
        .center_y()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .center_y()
                .gap(8.0)
                .child(Badge::new(role_label).variant(role_badge).build(k))
                .child(if let Some(ref title) = entry.title {
                    text(title.as_str())
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base)
                        .wrap()
                } else {
                    el().w(0.0).h(0.0)
                }),
        );

    if tool_summary.is_some() || entry.spoken {
        header = header.child(right_meta);
    }

    let md_avail_w = max_content_w.max(200.0);
    let md_style = kova_markdown_style(k, md_avail_w, 1.0);

    let cache_for_md = Arc::clone(img_cache);
    let store_for_md = Arc::clone(img_store);
    let body = Markdown::new(&full_md)
        .images(move |src| resolve_chat_image(&cache_for_md, &store_for_md, src))
        .image_frame(move |_el, frame| {
            let (draw_w, draw_h) = if let Some([iw, ih]) = frame.image.size() {
                let iw = iw.max(1) as f32;
                let ih = ih.max(1) as f32;
                let scale = (md_avail_w / iw).min(1.0);
                (iw * scale, ih * scale)
            } else {
                (md_avail_w, md_avail_w * 0.5625)
            };
            el().role("image")
                .label(if frame.alt.is_empty() {
                    "Image preview"
                } else {
                    frame.alt
                })
                .w(draw_w)
                .h(draw_h)
                .pixels_fit(frame.image.pixels(), SurfaceFit::Fit)
                .radius(6.0)
        })
        .on_link(|_s: &mut UiState, url| open_external_url(url))
        .render(&md_style)
        .key(format!("chat-md-{}", entry.id))
        .w_full()
        .min_w(0.0);

    col()
        .key(format!("chat-entry-{}", entry.id))
        .w_full()
        .min_w(0.0)
        .py(4.0)
        .gap(8.0)
        .child(header)
        .child(body)
}

fn chat_title(snap: &RuntimeSnapshot) -> String {
    let Some(id) = snap.config.brain.session_id.as_ref() else {
        return "New conversation".into();
    };
    snap.inventories
        .iter()
        .flat_map(|i| &i.sessions)
        .find(|s| s.id == *id)
        .map(|s| s.title.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Kova Chat".into())
}
fn chat_surface(state: &UiState, k: &Kit, overlays: &mut Vec<El>, compact: bool, width: f32) -> El {
    let snap = &state.snapshot;
    let output_mode = snap.config.output_mode;
    let active_speech = matches!(snap.phase, VoicePhase::Speaking | VoicePhase::Thinking);

    let output_select = Select::options("chat-output-mode", output_mode_options())
        .label("Output mode")
        .appearance(SelectAppearance::Inline)
        .width(if compact { 142.0 } else { 170.0 })
        .menu_min_width(180.0)
        .current(Some(output_mode.as_str()))
        .open_state(&state.chat_output_dd, |s: &mut UiState| {
            &mut s.chat_output_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(mode) = OutputMode::parse(id) {
                s.send(ControlRequest::SetOutputMode { mode });
            }
        })
        .build(k, overlays);

    // Compact slim header for standalone `kova chat` or full-pane header inside Control Panel.
    let mut right_actions = row().flex_wrap().gap(6.0).center_y().child(output_select);
    if active_speech {
        right_actions = right_actions.child(
            Button::new("Stop")
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut UiState| s.send(ControlRequest::StopSpeaking))
                .build(k),
        );
    }
    if !state.chat_auto_scroll && !snap.chat.is_empty() && !(compact && active_speech) {
        right_actions = right_actions.child(
            Button::new("↓ Latest")
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut UiState, tx: &mut Tx| {
                    s.chat_auto_scroll = true;
                    tx.scroll_to_bottom("chat-scroll");
                })
                .build(k)
                .key("chat-jump-latest"),
        );
    }
    let title = chat_title(snap);
    let limit = snap.config.brain.max_context_tokens.or_else(|| {
        let model = snap.config.brain.model.as_ref()?;
        snap.inventories
            .iter()
            .find(|inv| Some(&inv.connection_id) == snap.config.brain.connection_id.as_ref())?
            .models
            .iter()
            .find(|m| m.key() == model.key())?
            .context_limit
    });
    let usage = match (snap.brain_context_tokens, limit) {
        (Some(n), Some(max)) if max > 0 => format!("{}% context", n.saturating_mul(100) / max),
        (Some(n), _) => format!("{n} tokens"),
        _ => String::new(),
    };
    if !compact && state.chat_auto_scroll {
        right_actions = right_actions.child(hint(&usage, k));
    }
    let trigger = Button::new("⋯")
        .variant(ButtonVariant::Ghost)
        .on_press(|s: &mut UiState| s.panel.menu ^= true)
        .build(k)
        .help("Conversation actions");
    let menu = Menu::new("conversation-actions")
        .trigger(trigger)
        .open(state.panel.menu)
        .placement(Placement::BottomEnd)
        .on_close(|s: &mut UiState| s.panel.menu = false)
        .item(
            MenuItem::new("New conversation").on_select(|s: &mut UiState| {
                s.panel.menu = false;
                s.send(ControlRequest::NewBrainSession);
            }),
        )
        .item(
            MenuItem::new("New with handoff").on_select(|s: &mut UiState| {
                s.panel.menu = false;
                s.panel.handoff = Some(TextEdit::new(""));
            }),
        )
        .item(
            MenuItem::new("Compact conversation").on_select(|s: &mut UiState| {
                s.panel.menu = false;
                s.send(ControlRequest::CompactBrain);
            }),
        )
        .item(
            MenuItem::new("Clear local history").on_select(|s: &mut UiState| {
                s.panel.menu = false;
                s.panel.clear_chat = true;
            }),
        )
        .item(
            MenuItem::new("Conversation details").on_select(|s: &mut UiState| {
                s.panel.menu = false;
                s.panel.details ^= true;
            }),
        )
        .build(k, overlays);
    right_actions = right_actions.child(menu);

    let mut left_header = row().center_y().gap(8.0).min_w(0.);
    if compact {
        left_header = left_header.child(
            Button::new("Panel")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut UiState, tx: &mut Tx| {
                    s.expand_panel(tx);
                    s.page = NavPage::Chat;
                })
                .build(k)
                .key("toggle-sidebar"),
        );
    } else {
        left_header = left_header.child(
            Button::new("Compact")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut UiState| s.compact_chat = true)
                .build(k)
                .key("sidebar-collapse-to-chat"),
        );
    }
    left_header = left_header
        .child(status_dot(phase_color(snap.phase, k), 8.0))
        .child(
            text(if compact {
                "Kova".to_string()
            } else {
                title.chars().take(21).collect()
            })
            .font(k.ty.body_medium)
            .color(k.c.text_base),
        );

    let header_bar = row()
        .flex_wrap()
        .key("chat-header")
        .w_full()
        .px(if compact { 16.0 } else { 24.0 })
        .py(if compact { 10.0 } else { 14.0 })
        .justify_between()
        .center_y()
        .gap(10.0)
        .fill(k.c.bg_deep)
        .child(left_header)
        .child(right_actions);

    // Centered website-style chat column width (Compact / Normal / Wide / Full).
    let chat_max_w = snap.config.chat_width.max_width_px();
    let pad_x = if compact { 16.0 } else { 28.0 };
    let mut feed_inner = col().key("chat-feed").w_full().px(pad_x).py(18.0).gap(16.0);
    if let Some(mw) = chat_max_w {
        feed_inner = feed_inner.max_w(mw);
    }

    if snap.chat.is_empty() && snap.live_message().is_none() {
        feed_inner = feed_inner.child(
            col()
                .w_full()
                .px(16.0)
                .py(20.0)
                .gap(6.0)
                .radius(k.radius.lg)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_muted)
                .child(
                    text("Ready to chat")
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text("Talk to Kova or message below. Use + to attach files, your screen, or clipboard.")
                        .font(k.ty.caption())
                        .color(k.c.text_muted)
                        .wrap(),
                ),
        );
    } else {
        let show_tools = snap.config.show_tool_summary;
        let entry_max_w = chat_max_w.unwrap_or(width).min(width) - pad_x * 2.0;
        for entry in &snap.chat {
            feed_inner = feed_inner.child(render_chat_entry(
                entry,
                show_tools,
                entry_max_w,
                &state.image_cache,
                &state.loaded_images,
                k,
            ));
        }
    }

    if let Some(draft) = snap.live_message() {
        feed_inner = feed_inner.child(live_message_row(draft, k));
    }
    if snap.phase == VoicePhase::Thinking {
        let live_summary = if snap.config.show_tool_summary {
            format_tool_summary(&snap.active_turn_tools)
        } else {
            None
        };
        let status_label = match live_summary {
            Some(s) => format!("Thinking · {s}"),
            None => "Thinking…".to_string(),
        };
        feed_inner = feed_inner.child(
            row()
                .key("chat-thinking-bar")
                .w_full()
                .px(12.0)
                .py(8.0)
                .center_y()
                .gap(8.0)
                .radius(k.radius.md)
                .fill(k.c.layer_01)
                .border(1.0, k.c.border_muted)
                .child(status_dot(phase_color(VoicePhase::Thinking, k), 7.0))
                .child(
                    text(status_label)
                        .font(k.ty.caption())
                        .color(k.c.text_muted),
                ),
        );
    }

    let feed_scroll = col()
        .key("chat-scroll")
        .grow(1.0)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::stick_bottom())
        .on_scroll_tail_gap_if(64.0, |s: &mut UiState, far| {
            let next = !far;
            let changed = s.chat_auto_scroll != next;
            s.chat_auto_scroll = next;
            changed
        })
        .child(row().w_full().justify_center().child(feed_inner));

    // Unified `+` attachment popover menu (Files, Screen, Clipboard).
    let allow_screen = snap.config.ambient.allow_screen_capture;
    let allow_clip = snap.config.ambient.allow_clipboard_context;
    let plus_trigger = Button::new("+")
        .variant(ButtonVariant::Neutral)
        .on_press(|s: &mut UiState| {
            s.chat_attach_menu_open = !s.chat_attach_menu_open;
        })
        .build(k);

    let mut attach_menu = Menu::new("chat-attach-menu")
        .trigger(plus_trigger)
        .open(state.chat_attach_menu_open)
        .placement(Placement::TopStart)
        .min_width(220.0)
        .on_close(|s: &mut UiState| {
            s.chat_attach_menu_open = false;
        })
        .item(
            MenuItem::new("Attach file…")
                .key("attach-file")
                .on_select_tx(|s: &mut UiState, tx: &mut Tx| {
                    s.chat_attach_menu_open = false;
                    let opts = FileDialogOptions {
                        title: "Attach files to Kova".into(),
                        ..Default::default()
                    };
                    tx.open_files::<UiState>(opts, |s, res, _| match res {
                        Ok(Some(paths)) => {
                            for p in paths {
                                let pstr = p.to_string_lossy().into_owned();
                                if !s.chat_attach_files.contains(&pstr) {
                                    s.chat_attach_files.push(pstr);
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            s.notice = Some((format!("File dialog error: {e}"), true));
                        }
                    });
                }),
        );

    if allow_screen {
        attach_menu = attach_menu.item(
            MenuItem::new("Attach screen under cursor")
                .key("attach-screen")
                .checked(state.chat_attach_screen)
                .on_select(|s: &mut UiState| {
                    s.chat_attach_screen = !s.chat_attach_screen;
                    s.chat_attach_menu_open = false;
                }),
        );
    }
    if allow_clip {
        attach_menu = attach_menu.item(
            MenuItem::new("Attach clipboard")
                .key("attach-clipboard")
                .checked(state.chat_attach_clipboard)
                .on_select(|s: &mut UiState| {
                    s.chat_attach_clipboard = !s.chat_attach_clipboard;
                    s.chat_attach_menu_open = false;
                }),
        );
    }

    let plus_control = attach_menu.build(k, overlays);

    // Removable pending attachment chips (only visible when something is attached).
    let has_chips = state.chat_attach_screen
        || state.chat_attach_clipboard
        || !state.chat_attach_files.is_empty();
    let mut composer_box = col()
        .w_full()
        .px(pad_x)
        .py(if compact { 10.0 } else { 14.0 })
        .gap(8.0);
    if let Some(mw) = chat_max_w {
        composer_box = composer_box.max_w(mw);
    }

    if state.panel.details {
        composer_box = composer_box.child(hint(
            &format!(
                "{title} · {usage} · {} · {}",
                snap.config
                    .brain
                    .model
                    .as_ref()
                    .map(ModelRef::display)
                    .unwrap_or_else(|| "Server default".into()),
                snap.config
                    .brain
                    .session_id
                    .as_deref()
                    .unwrap_or("New session")
            ),
            k,
        ));
    }
    if state.panel.clear_chat {
        composer_box = composer_box.child(setting_row(
            "Clear local history?",
            "The Brain keeps its OpenCode conversation.",
            row()
                .gap(4.)
                .child(
                    Button::new("Clear")
                        .variant(ButtonVariant::Danger)
                        .on_press(|s: &mut UiState| {
                            s.panel.clear_chat = false;
                            s.send(ControlRequest::ClearChat);
                        })
                        .build(k),
                )
                .child(
                    Button::new("Cancel")
                        .on_press(|s: &mut UiState| s.panel.clear_chat = false)
                        .build(k),
                ),
            k,
        ));
    }
    if let Some(edit) = &state.panel.handoff {
        composer_box = composer_box.child(
            row()
                .gap(4.)
                .child(
                    TextInput::new(edit)
                        .placeholder("Summary for the next chat")
                        .on_edit(|s: &mut UiState| s.panel.handoff.as_mut().unwrap())
                        .build(k)
                        .grow(1.),
                )
                .child(
                    Button::new("Start")
                        .disabled(edit.text.trim().is_empty())
                        .on_press(|s: &mut UiState| {
                            if let Some(edit) = s.panel.handoff.take() {
                                s.send(ControlRequest::Handoff {
                                    summary: edit.text.to_string(),
                                });
                            }
                        })
                        .build(k),
                )
                .child(
                    Button::new("Cancel")
                        .on_press(|s: &mut UiState| s.panel.handoff = None)
                        .build(k),
                ),
        );
    }
    if has_chips {
        let mut chips = row().w_full().gap(6.0).center_y();
        if state.chat_attach_screen {
            chips = chips.child(
                Button::new("Screen ×")
                    .variant(ButtonVariant::Neutral)
                    .on_press(|s: &mut UiState| s.chat_attach_screen = false)
                    .build(k),
            );
        }
        if state.chat_attach_clipboard {
            chips = chips.child(
                Button::new("Clipboard ×")
                    .variant(ButtonVariant::Neutral)
                    .on_press(|s: &mut UiState| s.chat_attach_clipboard = false)
                    .build(k),
            );
        }
        for (idx, path) in state.chat_attach_files.iter().enumerate() {
            let fname = Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path.as_str());
            chips = chips.child(
                Button::new(format!("{fname} ×"))
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        if idx < s.chat_attach_files.len() {
                            s.chat_attach_files.remove(idx);
                        }
                    })
                    .build(k),
            );
        }
        composer_box = composer_box.child(chips);
    }

    let can_send = !state.chat_input.text.trim().is_empty() || has_chips;
    let input_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(plus_control)
        .child(
            TextInput::new(&state.chat_input)
                .placeholder("Message Kova…")
                .on_edit(|s: &mut UiState| &mut s.chat_input)
                .on_submit(|s: &mut UiState, tx: &mut Tx| submit_chat_composer(s, tx))
                .build(k)
                .grow(1.0),
        )
        .child(
            Button::new("Send")
                .variant(ButtonVariant::Contrast)
                .disabled(!can_send || state.panel.sending)
                .on_press(|s: &mut UiState, tx: &mut Tx| submit_chat_composer(s, tx))
                .build(k),
        );

    composer_box = composer_box.child(input_row);

    let composer_dock = col()
        .key("chat-composer")
        .w_full()
        .fill(k.c.bg_deep)
        .child(Divider::horizontal().build(k))
        .child(row().w_full().justify_center().child(composer_box));

    col()
        .key("chat-surface")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(header_bar)
        .child(Divider::horizontal().build(k))
        .child(feed_scroll)
        .child(composer_dock)
}

// ---------------------------------------------------------------------------
// 1c. Transparent Overlay HUD Settings
// ---------------------------------------------------------------------------

fn overlay_page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, mut page: El) -> El {
    let snap = &state.snapshot;
    let ov = &snap.config.overlay;

    page = page.child(page_header(
        "Overlay",
        "Show status and replies above other windows without taking focus.",
        k,
    ));

    // Monitor dropdown: Cursor Screen (spawns where cursor is, stays put) + every detected display
    let mut mon_opts = vec![
        SelectOption::new(NONE_ID, "Cursor Screen")
            .detail("Spawns on whichever screen your cursor is on, then stays there until hidden"),
    ];
    for m in &snap.monitors {
        mon_opts.push(SelectOption::new(m, m).detail("Pinned display"));
    }
    if let Some(ref saved) = ov.monitor {
        if !snap.monitors.iter().any(|m| m == saved) {
            mon_opts.push(SelectOption::new(saved, saved).detail("Saved display (disconnected)"));
        }
    }
    let current_mon = ov.monitor.as_deref().unwrap_or(NONE_ID);
    let monitor_select = Select::options("overlay-monitor", mon_opts)
        .label("Overlay display")
        .appearance(SelectAppearance::Inline)
        .width(260.0)
        .menu_min_width(340.0)
        .current(Some(current_mon))
        .open_state(&state.overlay_monitor_dd, |s: &mut UiState| {
            &mut s.overlay_monitor_dd
        })
        .on_toggle(|s: &mut UiState| {
            if s.overlay_monitor_dd.is_open() {
                s.send(ControlRequest::RefreshMonitors);
            }
        })
        .on_choose(|s: &mut UiState, id, _| {
            let mut cfg = s.snapshot.config.clone();
            cfg.overlay.monitor = if id == NONE_ID {
                None
            } else {
                Some(id.to_owned())
            };
            s.send(ControlRequest::UpdateConfig { config: cfg });
        })
        .build(k, overlays);

    // Corner dropdown
    let corner_opts = vec![
        SelectOption::new(
            OverlayCorner::TopRight.as_str(),
            OverlayCorner::TopRight.label(),
        ),
        SelectOption::new(
            OverlayCorner::BottomRight.as_str(),
            OverlayCorner::BottomRight.label(),
        ),
        SelectOption::new(
            OverlayCorner::TopLeft.as_str(),
            OverlayCorner::TopLeft.label(),
        ),
        SelectOption::new(
            OverlayCorner::BottomLeft.as_str(),
            OverlayCorner::BottomLeft.label(),
        ),
    ];
    let corner_select = Select::options("overlay-corner", corner_opts)
        .label("Overlay corner")
        .appearance(SelectAppearance::Inline)
        .width(260.0)
        .current(Some(ov.corner.as_str()))
        .open_state(&state.overlay_corner_dd, |s: &mut UiState| {
            &mut s.overlay_corner_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(corner) = OverlayCorner::parse(id) {
                let mut cfg = s.snapshot.config.clone();
                cfg.overlay.corner = corner;
                s.send(ControlRequest::UpdateConfig { config: cfg });
            }
        })
        .build(k, overlays);

    let enabled = ov.enabled;
    let always_on = ov.always_on;
    let auto_fade = ov.auto_fade;
    let fade_secs = ov.fade_secs;
    let opacity_pct = (ov.opacity * 100.0).round() as i32;
    let width_px = ov.width;
    let max_msgs = ov.max_messages;

    page = overlay_controls(state, k, page);
    page = page.child(section_card(
        "Placement",
        vec![
            setting_row(
                "Display",
                "Choose a monitor or follow the cursor when the overlay opens.",
                monitor_select,
                k,
            ),
            setting_row("Screen corner", "", corner_select, k),
        ],
        k,
    ));

    if enabled && !always_on {
        page=page.child(section_card("Behavior",vec![
        toggle("Sync follow-up duration", "Use the fade delay as the time to reply without a wake word.",ov.sync_follow_up,|c,v|c.overlay.sync_follow_up=v,k),
            setting_row(
                if snap.config.follow_up_enabled() && ov.sync_follow_up {
                    "Fade delay and reply window"
                } else {
                    "Fade delay"
                },
                &if snap.config.follow_up_enabled() && ov.sync_follow_up {
                    format!(
                        "Hold at full opacity for {fade_secs}s while you can reply without saying Kova's name, then fade out over 3s once the respond window closes."
                    )
                } else {
                    format!(
                        "Hold at full configured opacity for {fade_secs}s after Kova finishes responding, then smoothly fade out to 0% over 3s."
                    )
                },
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        Button::new("− 5s")
                            .variant(ButtonVariant::Neutral)
                            .disabled(always_on || !auto_fade || fade_secs <= 3)
                            .on_press(|s: &mut UiState| {
                                let mut cfg = s.snapshot.config.clone();
                                let next_secs = cfg.overlay.fade_secs.saturating_sub(5).max(3);
                                cfg.overlay.fade_secs = next_secs;

                                s.send(ControlRequest::UpdateConfig { config: cfg });
                            })
                            .build(k),
                    )
                    .child(
                        text(format!("{fade_secs}s"))
                            .font(k.ty.ui_medium)
                            .color(k.c.text_base),
                    )
                    .child(
                        Button::new("+ 5s")
                            .variant(ButtonVariant::Neutral)
                            .disabled(always_on || !auto_fade || fade_secs >= 120)
                            .on_press(|s: &mut UiState| {
                                let mut cfg = s.snapshot.config.clone();
                                let next_secs = (cfg.overlay.fade_secs + 5).min(120);
                                cfg.overlay.fade_secs = next_secs;

                                s.send(ControlRequest::UpdateConfig { config: cfg });
                            })
                            .build(k),
                    ),
                k,
            ),
        ],
        k,
    ));
    }
    if (!enabled || always_on)
        && state
            .panel
            .highlight
            .as_ref()
            .is_some_and(|(key, _)| key == "setting-Behavior")
    {
        page = page.child(section_card(
            "Behavior",
            vec![hint(
                "Choose Show during activity to adjust fade and follow-up timing.",
                k,
            )],
            k,
        ));
    }
    page = page.child(section_card(
        "Appearance",
        vec![setting_row("Opacity",&format!("Background opacity: {opacity_pct}%"),slider(state,"opacity",ov.opacity,0.25,1.,0.05,|cfg,v|cfg.overlay.opacity=v,k),k),
            setting_row(
                "Overlay width",
                &format!("Chat card width: {width_px} px (300 – 760 px)."),
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        Button::new("− 40")
                            .variant(ButtonVariant::Neutral)
                            .disabled(width_px <= 300)
                            .on_press(|s: &mut UiState| {
                                let mut cfg = s.snapshot.config.clone();
                                cfg.overlay.width = cfg.overlay.width.saturating_sub(40).max(300);
                                s.send(ControlRequest::UpdateConfig { config: cfg });
                            })
                            .build(k),
                    )
                    .child(
                        text(format!("{width_px} px"))
                            .font(k.ty.ui_medium)
                            .color(k.c.text_base),
                    )
                    .child(
                        Button::new("+ 40")
                            .variant(ButtonVariant::Neutral)
                            .disabled(width_px >= 760)
                            .on_press(|s: &mut UiState| {
                                let mut cfg = s.snapshot.config.clone();
                                cfg.overlay.width = (cfg.overlay.width + 40).min(760);
                                s.send(ControlRequest::UpdateConfig { config: cfg });
                            })
                            .build(k),
                    ),
                k,
            ),
            setting_row(
                "Recent exchanges",
                &format!("Show {max_msgs} recent exchanges with all replies. Scroll when the screen fills."),
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        Button::new("−")
                            .variant(ButtonVariant::Neutral)
                            .disabled(max_msgs <= 1)
                            .on_press(|s: &mut UiState| {
                                let mut cfg = s.snapshot.config.clone();
                                cfg.overlay.max_messages = cfg.overlay.max_messages.saturating_sub(1).max(1);
                                s.send(ControlRequest::UpdateConfig { config: cfg });
                            })
                            .build(k),
                    )
                    .child(
                        text(format!("{max_msgs}"))
                            .font(k.ty.ui_medium)
                            .color(k.c.text_base),
                    )
                    .child(
                        Button::new("+")
                            .variant(ButtonVariant::Neutral)
                            .disabled(max_msgs >= 6)
                            .on_press(|s: &mut UiState| {
                                let mut cfg = s.snapshot.config.clone();
                                cfg.overlay.max_messages = (cfg.overlay.max_messages + 1).min(6);
                                s.send(ControlRequest::UpdateConfig { config: cfg });
                            })
                            .build(k),
                    ),
                k,
            ),
        ],
        k,
    ));

    page
}

// ---------------------------------------------------------------------------
// 2. Project defaults (Dedicated page with real Select & searchable Combobox)
// ---------------------------------------------------------------------------

fn targets_page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, mut page: El) -> El {
    let snap = &state.snapshot;
    let target = &snap.config.target;
    let active_inv = target
        .connection_id
        .as_deref()
        .and_then(|cid| snap.inventories.iter().find(|i| i.connection_id == cid));

    page = page.child(page_header(
        "Project defaults",
        "Choose where Kova sends work. Existing conversations keep their own agent and model.",
        k,
    ));

    // Server dropdown
    let server_opts: Vec<SelectOption> = snap
        .config
        .connections
        .iter()
        .map(|c| SelectOption::new(&c.id, &c.name).detail(&c.base_url))
        .collect();
    let server_select = Select::options("target-server", server_opts)
        .label("Target server")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .placeholder(if snap.config.connections.is_empty() {
            "No servers paired"
        } else {
            "Select server…"
        })
        .current(target.connection_id.as_deref())
        .open_state(&state.target_server_dd, |s: &mut UiState| {
            &mut s.target_server_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            let mut next = s.snapshot.config.target.clone();
            if next.connection_id.as_deref() == Some(id) {
                return;
            }
            next.model = None;
            next.agent = None;
            next.connection_id = Some(id.to_owned());
            next.project_dir = None;
            next.session_id = None;
            s.send(ControlRequest::SetTarget { target: next });
        })
        .build(k, overlays);

    // Searchable Project Combobox — selected server's projects only, with project name + full path on right!
    let mut project_opts: Vec<ComboboxOption> = Vec::new();
    if let Some(inv) = active_inv {
        for p in &inv.projects {
            let mut opt = ComboboxOption::new(&p.path, project_name(&p.path));
            opt.detail = p.path.clone();
            project_opts.push(opt);
        }
    }
    let current_proj_label = target.project_dir.as_deref().map(project_name);
    let project_desc = target
        .project_dir
        .as_deref()
        .unwrap_or("Project directory Kova uses by default when launching or checking work.");
    let project_combo = Combobox::new(
        "target-project",
        &state.target_project_dd,
        &project_opts,
        |s: &mut UiState| {
            if !s.target_project_dd.is_open() {
                let cid = s.snapshot.config.target.connection_id.clone();
                s.refresh_connection_debounced(cid);
            }
            &mut s.target_project_dd
        },
    )
    .label("Default project")
    .current(target.project_dir.as_deref())
    .current_label(current_proj_label.as_deref())
    .placeholder("Select project…")
    .search_placeholder("Filter projects…")
    .width(340.0)
    .menu_min_width(480.0)
    .placement(Placement::BottomEnd)
    .on_choose(|s: &mut UiState, path, _| {
        let mut next = s.snapshot.config.target.clone();
        if next.project_dir.as_deref() != Some(path) {
            next.session_id = None;
        }
        next.project_dir = Some(path.to_owned());
        s.send(ControlRequest::SetTarget { target: next });
    })
    .build(k, overlays);

    let session_opts = vec![
        SelectOption::new(
            SessionReusePolicy::AlwaysNew.as_str(),
            SessionReusePolicy::AlwaysNew.label(),
        ),
        SelectOption::new(
            SessionReusePolicy::NewPerTask.as_str(),
            SessionReusePolicy::NewPerTask.label(),
        ),
        SelectOption::new(
            SessionReusePolicy::AlwaysReuseProject.as_str(),
            SessionReusePolicy::AlwaysReuseProject.label(),
        ),
    ];
    let session_select = Select::options("target-session-policy", session_opts)
        .label("Conversation reuse")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .menu_min_width(380.0)
        .current(Some(target.session_policy.as_str()))
        .open_state(&state.target_session_dd, |s: &mut UiState| {
            &mut s.target_session_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(policy) = SessionReusePolicy::parse(id) {
                let mut next = s.snapshot.config.target.clone();
                next.session_policy = policy;
                if policy != SessionReusePolicy::AlwaysReuseProject {
                    next.session_id = None;
                }
                s.send(ControlRequest::SetTarget { target: next });
            }
        })
        .build(k, overlays);

    let mut sessions = vec![ComboboxOption::new(NONE_ID, "No pinned session")];
    if let Some(inv) = active_inv.filter(|_| target.project_dir.is_some()) {
        for session in &inv.sessions {
            if session.parent_id.is_none()
                && !(target.connection_id == snap.config.brain.connection_id
                    && snap.config.brain.session_id.as_ref() == Some(&session.id))
            {
                let mut option = ComboboxOption::new(&session.id, &session.title);
                option.detail = session.id.clone();
                sessions.push(option);
            }
        }
    }
    let selected = target.session_id.as_deref().unwrap_or(NONE_ID);
    let pin = Combobox::new(
        "target-pin",
        &state.pinned_session_dd,
        &sessions,
        |s: &mut UiState| &mut s.pinned_session_dd,
    )
    .label("Default session")
    .current(Some(selected))
    .current_label(
        target
            .session_id
            .as_deref()
            .filter(|id| !sessions.iter().any(|o| o.id == *id)),
    )
    .search_placeholder("Find a recent session…")
    .width(340.)
    .menu_min_width(440.)
    .placement(Placement::BottomEnd)
    .on_choose(|s: &mut UiState, id, _| {
        let mut next = s.snapshot.config.target.clone();
        next.session_id = (id != NONE_ID).then(|| id.to_owned());
        if next.session_id.is_some() {
            next.session_policy = SessionReusePolicy::AlwaysReuseProject;
        }
        s.send(ControlRequest::SetTarget { target: next });
    })
    .build(k, overlays);
    page = page.child(section_card(
        "Project & session",
        vec![
            setting_row(
                "OpenCode server",
                "Which paired OpenCode backend hosts target projects.",
                server_select,
                k,
            ),
            setting_row("Default project", project_desc, project_combo, k),
            setting_row(
                "Conversation reuse",
                "Reuse keeps the first dispatched session until you change it.",
                session_select,
                k,
            ),
            setting_row(
                "Default session",
                "Pin a conversation for this project. Direct OpenCode turns stay in OpenCode.",
                pin,
                k,
            ),
        ],
        k,
    ));

    // Agent dropdown (auto-refreshes inventory when opened!)
    let mut agent_opts = vec![SelectOption::new(NONE_ID, "Server default")];
    if let Some(inv) = active_inv {
        for a in &inv.agents {
            let mut opt = SelectOption::new(&a.name, &a.name);
            if let Some(desc) = &a.description {
                opt = opt.detail(desc);
            }
            agent_opts.push(opt);
        }
    }
    let current_agent = target.agent.as_deref().unwrap_or(NONE_ID);
    let agent_select = Select::options("target-agent", agent_opts)
        .label("Default agent")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .menu_min_width(400.0)
        .current(Some(current_agent))
        .open_state(&state.target_agent_dd, |s: &mut UiState| {
            &mut s.target_agent_dd
        })
        .on_toggle(|s: &mut UiState| {
            if s.target_agent_dd.is_open() {
                let cid = s.snapshot.config.target.connection_id.clone();
                s.refresh_connection_debounced(cid);
            }
        })
        .on_choose(|s: &mut UiState, id, _| {
            let mut next = s.snapshot.config.target.clone();
            next.agent = (id != NONE_ID).then(|| id.to_owned());
            s.send(ControlRequest::SetTarget { target: next });
        })
        .build(k, overlays);

    let target_models: &[InventoryModel] = active_inv.map(|i| i.models.as_slice()).unwrap_or(&[]);
    let target_model_combo = model_combobox(
        state,
        "target-model",
        "Default model",
        target.model.as_ref(),
        target_models,
        &state.target_model_dd,
        |s: &mut UiState| {
            if !s.target_model_dd.is_open() {
                let cid = s.snapshot.config.target.connection_id.clone();
                s.load_missing_models(cid);
            }
            &mut s.target_model_dd
        },
        |s: &mut UiState, id, _| {
            let mut next = s.snapshot.config.target.clone();
            next.model = parse_model_choice(id, None);
            s.send(ControlRequest::SetTarget { target: next });
        },
        k,
        overlays,
    );

    // Effort / Variant dropdown
    let target_effort_select = effort_select(
        "target-effort",
        "Default effort",
        target.model.as_ref(),
        target_models,
        &state.target_effort_dd,
        |s: &mut UiState| &mut s.target_effort_dd,
        |s: &mut UiState, id, _| {
            let mut next = s.snapshot.config.target.clone();
            if let Some(ref mut m) = next.model {
                m.variant = (id != NONE_ID).then(|| id.to_owned());
                s.send(ControlRequest::SetTarget { target: next });
            }
        },
        k,
        overlays,
    );

    page = page.child(section_card(
        "Agent, model & effort",
        vec![
            setting_row(
                "Default agent",
                "Agent role used when launching tasks (e.g. Build, Plan, or a project agent).",
                agent_select,
                k,
            ),
            setting_row(
                "Default model",
                &format!(
                    "Search all {} available models on this OpenCode server.",
                    target_models.len()
                ),
                target_model_combo,
                k,
            ),
            setting_row(
                "Effort level",
                "Reasoning effort / model variant passed to OpenCode (pick a model first).",
                target_effort_select,
                k,
            ),
        ],
        k,
    ));

    page
}

// ---------------------------------------------------------------------------
// 3. Connections & Brain (with Brain Server, Model & Effort dropdowns!)
// ---------------------------------------------------------------------------

fn connections_page(state: &UiState, k: &Kit, _overlays: &mut Vec<El>, mut page: El) -> El {
    let snap = &state.snapshot;
    page = page.child(page_header(
        "Connections",
        "Use setup to connect on this computer, or paste a one-time pairing link.",
        k,
    ));

    // Pair server card
    let pair_form = col()
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    TextInput::new(&state.pair_name)
                        .placeholder("Server name (e.g. Desktop, Homelab)")
                        .on_edit(|s: &mut UiState| &mut s.pair_name)
                        .build(k)
                        .w(180.0),
                )
                .child(
                    TextInput::new(&state.pair_link)
                        .placeholder("Paste a pairing link or server address")
                        .on_edit(|s: &mut UiState| &mut s.pair_link)
                        .build(k)
                        .grow(1.0),
                ),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Kova saves the pairing token in your local user profile.")
                        .font(k.ty.caption())
                        .color(k.c.text_faint),
                )
                .child(
                    Button::new("Pair server")
                        .disabled(state.pair_link.text.trim().is_empty())
                        .variant(ButtonVariant::Contrast)
                        .on_press(|s: &mut UiState| {
                            let name = s.pair_name.text.to_string();
                            let link = s.pair_link.text.to_string();
                            if !link.trim().is_empty() {
                                s.pair_link = TextEdit::new("");
                                s.send(ControlRequest::PairServer {
                                    name,
                                    pair_input: link,
                                });
                            }
                        })
                        .build(k),
                ),
        );

    page = page.child(section_card("Pair OpenCode server", vec![pair_form], k));

    // Paired servers list
    let mut conn_rows = Vec::new();
    if snap.config.connections.is_empty() {
        conn_rows.push(
            text("No connections yet. Open System → Preferences → Run setup to get started.")
                .font(k.ty.caption())
                .color(k.c.text_muted),
        );
    } else {
        for c in &snap.config.connections {
            let inv = snap.inventories.iter().find(|i| i.connection_id == c.id);
            let ok = inv.is_some_and(|i| i.connected);
            let model_count = inv.map(|i| i.models.len()).unwrap_or(0);
            let proj_count = inv.map(|i| i.projects.len()).unwrap_or(0);
            let cid_ref = c.id.clone();
            let cid_rem = c.id.clone();
            let controls = row()
                .gap(6.0)
                .center_y()
                .child(
                    Badge::new(if ok { "Connected" } else { "Offline" })
                        .variant(if ok {
                            BadgeVariant::Success
                        } else {
                            BadgeVariant::Warning
                        })
                        .build(k),
                )
                .child(
                    Button::new("Refresh")
                        .variant(ButtonVariant::Neutral)
                        .on_press(move |s: &mut UiState| {
                            s.send(ControlRequest::RefreshInventory {
                                connection_id: cid_ref.clone(),
                            });
                        })
                        .build(k),
                )
                .child(
                    Button::new("Remove")
                        .variant(ButtonVariant::Ghost)
                        .on_press(move |s: &mut UiState| {
                            s.send(ControlRequest::RemoveConnection {
                                connection_id: cid_rem.clone(),
                            });
                        })
                        .build(k),
                );
            let sub = format!(
                "{} · {proj_count} projects · {model_count} models",
                c.base_url
            );
            conn_rows.push(setting_row(&c.name, &sub, controls, k));
        }
    }
    page = page.child(section_card("Paired servers", conn_rows, k));

    page
}
fn brain_page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, mut page: El) -> El {
    page = page.child(setup::card(state, k));
    if state.setup.switching() || state.setup.confirm.is_some() {
        return page;
    }
    let snap = &state.snapshot;
    let brain_inv = snap
        .config
        .brain
        .connection_id
        .as_deref()
        .and_then(|cid| snap.inventories.iter().find(|i| i.connection_id == cid));
    let brain_models = state.providers.models.as_deref()
        .or_else(|| brain_inv.map(|i| i.models.as_slice())).unwrap_or(&[]);

    let brain_srv_opts: Vec<SelectOption> = snap
        .config
        .connections
        .iter()
        .map(|c| SelectOption::new(&c.id, &c.name).detail(&c.base_url))
        .collect();
    let brain_server_select = Select::options("brain-server", brain_srv_opts)
        .label("Brain server")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .placeholder(if snap.config.connections.is_empty() {
            "No servers paired"
        } else {
            "Select server…"
        })
        .current(snap.config.brain.connection_id.as_deref())
        .open_state(&state.brain_server_dd, |s: &mut UiState| {
            &mut s.brain_server_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if s.snapshot.config.brain.connection_id.as_deref() != Some(id) {
                s.setup.confirm = Some(setup::Choice::Server(id.to_owned()));
            }
        })
        .build(k, overlays);

    let brain_model_combo = model_combobox(
        state,
        "brain-model",
        "Brain model",
        snap.config.brain.model.as_ref(),
        brain_models,
        &state.brain_model_dd,
        |s: &mut UiState| {
            if !s.brain_model_dd.is_open() {
                let cid = s.snapshot.config.brain.connection_id.clone();
                s.load_missing_models(cid);
            }
            &mut s.brain_model_dd
        },
        |s: &mut UiState, id, _| {
            let next_model = parse_model_choice(id, None);
            s.send(ControlRequest::SetBrainModel { model: next_model });
        },
        k,
        overlays,
    );

    let brain_effort_select = effort_select(
        "brain-effort",
        "Brain effort",
        snap.config.brain.model.as_ref(),
        brain_models,
        &state.brain_effort_dd,
        |s: &mut UiState| &mut s.brain_effort_dd,
        |s: &mut UiState, id, _| {
            if let Some(mut m) = s.snapshot.config.brain.model.clone() {
                m.variant = (id != NONE_ID).then(|| id.to_owned());
                s.send(ControlRequest::SetBrainModel { model: Some(m) });
            }
        },
        k,
        overlays,
    );

    let default_dir = KovaPaths::resolve().default_brain_project_dir();
    let default_dir_str = default_dir.to_string_lossy().into_owned();
    let brain_project_row = col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .justify_between()
                .child(
                    text("Assistant project folder")
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    Badge::new(if snap.brain_project_ready {
                        "Ready"
                    } else {
                        "Setup required"
                    })
                    .variant(if snap.brain_project_ready {
                        BadgeVariant::Success
                    } else {
                        BadgeVariant::Warning
                    })
                    .build(k),
                ),
        )
        .child(
            text("Adds .opencode/agents/kova.md and merges only Kova's MCP entry into opencode.json. Never touches your global OpenCode config or tools.")
                .font(k.ty.caption())
                .color(k.c.text_muted)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    TextInput::new(&state.brain_dir)
                        .placeholder(&default_dir_str)
                        .on_edit(|s: &mut UiState| &mut s.brain_dir)
                        .build(k)
                        .grow(1.0),
                )
                .child(
                    Button::new("Use this folder")
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut UiState| {
                            let dir = PathBuf::from(s.brain_dir.text.trim());
                            if !dir.as_os_str().is_empty() {
                                s.send(ControlRequest::InitBrainProject { dir, adopt: true });
                            }
                        })
                        .build(k),
                )
                .child(
                    Button::new("Use default")
                        .variant(ButtonVariant::Ghost)
                        .on_press(move |s: &mut UiState| {
                            let d = KovaPaths::resolve().default_brain_project_dir();
                            s.brain_dir = TextEdit::new(d.to_string_lossy());
                            s.send(ControlRequest::InitBrainProject {
                                dir: d,
                                adopt: false,
                            });
                        })
                        .build(k),
                ),
        );

    let mut rows = Vec::new();
    if !state.managed_selected() {
        rows.push(setting_row(
            "Brain server",
            "Hosts your conversations with Kova.",
            brain_server_select,
            k,
        ));
    }
    rows.extend([
            setting_row(
                "Brain model",
                &format!(
                    "{} models available. Changes apply to this conversation.",
                    brain_models.len()
                ),
                brain_model_combo,
                k,
            ),
            setting_row(
                "Reasoning effort",
                "",
                brain_effort_select,
                k,
            ),
            {
                let ctx_opts = vec![
                    SelectOption::new("32768", "32k tokens (Ultra-Fast)"),
                    SelectOption::new("65536", "64k tokens (Recommended)"),
                    SelectOption::new("98304", "96k tokens"),
                    SelectOption::new("131072", "128k tokens"),
                    SelectOption::new(NONE_ID, "Model Default (Full Window)"),
                ];
                let current_ctx_id = snap
                    .config
                    .brain
                    .max_context_tokens
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| NONE_ID.to_string());
                let brain_ctx_select = Select::options("brain-ctx-limit", ctx_opts)
                    .label("Brain context limit")
                    .appearance(SelectAppearance::Inline)
                    .width(240.0)
                    .current(Some(current_ctx_id.as_str()))
                    .open_state(&state.brain_ctx_dd, |s: &mut UiState| &mut s.brain_ctx_dd)
                    .on_choose(|s: &mut UiState, id, _| {
                        let mut next = s.snapshot.config.clone();
                        next.brain.max_context_tokens = if id == NONE_ID {
                            None
                        } else {
                            id.parse::<u64>().ok()
                        };
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k, overlays);

                let model_limit = snap.config.brain.model.as_ref().and_then(|bm| {
                    brain_models
                        .iter()
                        .find(|m| m.provider_id == bm.provider_id && m.model_id == bm.model_id)
                        .and_then(|m| m.effective_input_limit())
                });
                let fmt_k = |n: u64| -> String {
                    if n >= 100_000 {
                        format!("{}k", (n + 500) / 1_000)
                    } else {
                        format!("{:.1}k", n as f64 / 1_000.0)
                    }
                };
                let ctx_desc = match (
                    snap.brain_context_tokens,
                    snap.config.brain.max_context_tokens,
                    model_limit,
                ) {
                    (Some(cur), Some(cap), Some(ml)) => format!(
                        "Current session: {} / {} cap (model limit {}). Kova queues compaction between turns at 90% of the cap.",
                        fmt_k(cur),
                        fmt_k(cap),
                        fmt_k(ml)
                    ),
                    (Some(cur), Some(cap), None) => format!(
                        "Current session: {} / {} cap. Kova queues compaction between turns at 90% of the cap.",
                        fmt_k(cur),
                        fmt_k(cap)
                    ),
                    (Some(cur), None, Some(ml)) => format!(
                        "Current session: {} / {} model default.",
                        fmt_k(cur),
                        fmt_k(ml)
                    ),
                    (None, Some(cap), Some(ml)) => format!(
                        "Brain cap: {} (model limit {}). Kova queues compaction between turns at 90% of the cap.",
                        fmt_k(cap),
                        fmt_k(ml)
                    ),
                    (None, Some(_), None) => "Kova queues compaction between turns at 90% of the cap.".to_string(),
                    _ => "OpenCode manages compaction using the model default.".to_string(),
                };
                setting_row(
                    "Context limit",
                    &ctx_desc,
                    brain_ctx_select,
                    k,
                )
            },
    ]);
    if !state.managed_selected() {
        rows.push(brain_project_row);
    }
    page = page.child(section_card("Kova Brain", rows, k));

    page.child(providers::card(state, k, overlays))
}

// ---------------------------------------------------------------------------
// 4. Voice & Audio (real Select dropdowns for Mic, Speaker, Orpheus Voice)
// ---------------------------------------------------------------------------

fn audio_devices(state: &UiState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config;
    let mut rows = vec![setting_row(
        "Input device",
        "Microphone for listening and dictation.",
        microphone_select(state, k, overlays),
        k,
    )];
    if state.panel.wizard == Some(3) && cfg.dictation.mode == kova_core::dictation::Mode::Dictation {
        return section_card("Audio devices", rows, k);
    }
    // Speaker dropdown
    let mut spk_opts = vec![SelectOption::new(NONE_ID, "System default")];
    for dev in &snap.audio_outputs {
        spk_opts.push(SelectOption::new(dev, dev));
    }
    let current_spk = cfg.voice.output_device.as_deref().unwrap_or(NONE_ID);
    let speaker_select = Select::options("audio-speaker", spk_opts)
        .label("Speaker output")
        .appearance(SelectAppearance::Inline)
        .width(300.)
        .menu_min_width(360.)
        .current(Some(current_spk))
        .open_state(&state.speaker_dd, |s: &mut UiState| &mut s.speaker_dd)
        .on_choose(|s: &mut UiState, id, _| {
            let mut next = s.snapshot.config.clone();
            next.voice.output_device = (id != NONE_ID).then(|| id.to_owned());
            s.send(ControlRequest::UpdateConfig { config: next });
        })
        .build(k, overlays);

    rows.push(setting_row("Speaker", "Output for spoken replies and previews.", speaker_select, k));
    section_card("Audio devices", rows, k)
}

fn voice_page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, mut page: El) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config;
    let voice_output_select = Select::options("voice-output-mode", output_mode_options())
        .label("Output mode")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .current(Some(cfg.output_mode.as_str()))
        .open_state(&state.voice_output_dd, |s: &mut UiState| {
            &mut s.voice_output_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(mode) = OutputMode::parse(id) {
                s.send(ControlRequest::SetOutputMode { mode });
            }
        })
        .build(k, overlays);

    let advice = recommendations::Advice::for_state(state);
    let tts_backend_opts: Vec<SelectOption> = TtsBackendKind::ALL
        .iter()
        .map(|b| {
            let tier = advice.label(*b, cfg.tts.fish_quant);
            let label = if tier.is_empty() {
                b.label().to_owned()
            } else {
                let name = if *b == TtsBackendKind::Kokoro {
                    "Kokoro"
                } else {
                    b.short_label()
                };
                format!("{name} · {tier}")
            };
            SelectOption::new(b.as_str(), label)
        })
        .collect();
    let tts_backend_select = Select::options("tts-backend-tier", tts_backend_opts)
        .label("TTS engine")
        .appearance(SelectAppearance::Inline)
        .width(380.0)
        .current(Some(cfg.tts.backend.as_str()))
        .open_state(&state.tts_backend_dd, |s: &mut UiState| {
            &mut s.tts_backend_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(kind) = TtsBackendKind::parse(id) {
                let mut next = s.snapshot.config.clone();
                next.tts.backend = kind;
                s.send(ControlRequest::UpdateConfig { config: next });
            }
        })
        .build(k, overlays);

    if state.panel.wizard.is_none() {
        page = page.child(section_card(
            "Output",
            vec![
                setting_row(
                    "Output mode",
                    "Chat only unloads the speech engine to free memory.",
                    voice_output_select,
                    k,
                ),
            ],
            k,
        ));
    }
    let mut tts_rows = vec![setting_row(
        "Speech engine",
        &format!("Status: {}", snap.health.tts.detail),
        tts_backend_select,
        k,
    )];

    if let Some(hw) = &state.panel.system.hardware {
        tts_rows.push(hint(&hw.voice_summary(state), k).key("voice-recommendation"));
    }

    // Inline 1-click download prompt if the selected TTS tier is missing weights.
    let missing_tts = missing_model_ids_for_tts(&cfg.tts, &cfg.tts.models_dir);
    if cfg.tts.backend == TtsBackendKind::FishS2 {
        let files = kova_core::required_model_ids_for_tts(&cfg.tts)
            .into_iter()
            .filter_map(kova_core::find_model_spec)
            .filter_map(|s| s.rel_path.strip_prefix("fish-s2/"))
            .collect::<Vec<_>>()
            .join(" and ");
        tts_rows.push(setting_row(
            "Built with Fish Audio",
            "Review the Research License first. Commercial use requires a separate written agreement.",
            Button::new("License")
                .on_press(|_: &mut UiState| open_external_url(FISH_LICENSE))
                .build(k),
            k,
        ));
        tts_rows.push(setting_row(
            if missing_tts.is_empty() { "Files detected" } else { "Manual setup" },
            &format!(
                "Save {files} in {}. Restart Kova after copying.",
                cfg.tts.models_dir.join("fish-s2").display()
            ),
            Button::new("View files")
                .on_press(|_: &mut UiState| open_external_url(FISH_FILES))
                .build(k),
            k,
        ));
    } else if !missing_tts.is_empty() {
        let backend_now = cfg.tts.backend;
        if backend_now == TtsBackendKind::Orpheus {
            tts_rows.push(setting_row(
                "Built with Llama",
                "Review the Llama 3.2 terms before downloading Orpheus.",
                Button::new("Model licenses")
                    .on_press(|_: &mut UiState| open_external_url(MODEL_LICENSES))
                    .build(k),
                k,
            ));
        }
        let downloading_any = missing_tts.iter().any(|mid| {
            snap.model_downloads.iter().any(|d| {
                d.model_id == *mid
                    && matches!(
                        d.state,
                        DownloadState::Downloading | DownloadState::Extracting
                    )
            })
        });
        tts_rows.push(setting_row(
            "Model download required",
            &format!(
                "Missing {} for {}. Download directly in Kova (no bundled weights).",
                missing_tts.join(", "),
                backend_now.short_label()
            ),
            Button::new(if downloading_any {
                "Downloading…"
            } else {
                "Install models"
            })
            .variant(ButtonVariant::Contrast)
            .disabled(downloading_any)
            .on_press(move |s: &mut UiState| {
                s.send(ControlRequest::DownloadTtsTierModels {
                    backend: backend_now,
                });
            })
            .build(k),
            k,
        ));
    }

    // Engine-specific controls
    match cfg.tts.backend {
        TtsBackendKind::Kokoro => {
            let k_opts: Vec<SelectOption> = KOKORO_VOICES
                .iter()
                .map(|(_, id, label)| SelectOption::new(*id, *label))
                .collect();
            let k_sel = Select::options("kokoro-voice", k_opts)
                .label("Kokoro voice")
                .appearance(SelectAppearance::Inline)
                .width(340.0)
                .current(Some(cfg.tts.kokoro_voice.as_str()))
                .open_state(&state.kokoro_voice_dd, |s: &mut UiState| {
                    &mut s.kokoro_voice_dd
                })
                .on_choose(|s: &mut UiState, id, _| {
                    let mut next = s.snapshot.config.clone();
                    next.tts.kokoro_voice = id.to_owned();
                    s.send(ControlRequest::UpdateConfig { config: next });
                })
                .build(k, overlays);
            tts_rows.push(setting_row(
                "Kokoro voice",
                "Natural CPU-only speaker identity (0 MB VRAM).",
                k_sel,
                k,
            ));
            let spd = cfg.tts.kokoro_speed;
            let cfg_slow = cfg.clone();
            let cfg_fast = cfg.clone();
            tts_rows.push(setting_row(
                "Speaking speed",
                &format!("Current speed: {:.2}×", spd),
                row()
                    .gap(6.0)
                    .child(
                        Button::new("− 0.1×")
                            .variant(ButtonVariant::Neutral)
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_slow.clone();
                                next.tts.kokoro_speed =
                                    ((next.tts.kokoro_speed - 0.1) * 10.0).round() / 10.0;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    )
                    .child(
                        Button::new("+ 0.1×")
                            .variant(ButtonVariant::Neutral)
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_fast.clone();
                                next.tts.kokoro_speed =
                                    ((next.tts.kokoro_speed + 0.1) * 10.0).round() / 10.0;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    ),
                k,
            ));
        }
        TtsBackendKind::Orpheus => {
            let voice_opts: Vec<SelectOption> = ORPHEUS_VOICES
                .iter()
                .map(|&v| SelectOption::new(v, capitalize(v)))
                .collect();
            let voice_select = Select::options("orpheus-voice", voice_opts)
                .label("Orpheus voice")
                .appearance(SelectAppearance::Inline)
                .width(340.0)
                .current(Some(cfg.tts.voice.as_str()))
                .open_state(&state.voice_dd, |s: &mut UiState| &mut s.voice_dd)
                .on_choose(|s: &mut UiState, id, _| {
                    let mut next = s.snapshot.config.clone();
                    next.tts.voice = id.to_owned();
                    s.send(ControlRequest::UpdateConfig { config: next });
                })
                .build(k, overlays);
            tts_rows.push(setting_row("Orpheus voice", "", voice_select, k));
        }
        TtsBackendKind::FishS2 => {
            let quant_opts: Vec<SelectOption> = FishS2Quant::ALL
                .iter()
                .map(|q| SelectOption::new(q.as_str(), q.label()))
                .collect();
            let quant_sel = Select::options("fish-s2-quant", quant_opts)
                .label("Fish S2 quant")
                .appearance(SelectAppearance::Inline)
                .width(340.0)
                .current(Some(cfg.tts.fish_quant.as_str()))
                .open_state(&state.fish_quant_dd, |s: &mut UiState| &mut s.fish_quant_dd)
                .on_choose(|s: &mut UiState, id, _| {
                    if let Some(q) = FishS2Quant::parse(id) {
                        let mut next = s.snapshot.config.clone();
                        next.tts.fish_quant = q;
                        s.send(ControlRequest::UpdateConfig { config: next });
                    }
                })
                .build(k, overlays);
            tts_rows.push(setting_row(
                "Quantization",
                "Pick the Fish Audio S2 Pro GGUF quantization (default Q8_0).",
                quant_sel,
                k,
            ));
            tts_rows.push(cloned_voice_selector_row(state, cfg, snap, k, overlays));
            let fish_temp = cfg.tts.fish_temperature;
            let cfg_cons = cfg.clone();
            let cfg_bal = cfg.clone();
            let cfg_expr = cfg.clone();
            tts_rows.push(setting_row(
                "Voice consistency",
                &format!(
                    "Current: {:.2} (lower = tighter voice lock & less variation; higher = wilder delivery).",
                    fish_temp
                ),
                row()
                    .gap(6.0)
                    .child(
                        Button::new("Consistent (0.45)")
                            .variant(if fish_temp <= 0.50 {
                                ButtonVariant::Contrast
                            } else {
                                ButtonVariant::Neutral
                            })
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_cons.clone();
                                next.tts.fish_temperature = 0.45;
                                next.tts.fish_top_p = 0.65;
                                next.tts.fish_top_k = 16;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    )
                    .child(
                        Button::new("Balanced (0.60)")
                            .variant(if fish_temp > 0.50 && fish_temp <= 0.68 {
                                ButtonVariant::Contrast
                            } else {
                                ButtonVariant::Neutral
                            })
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_bal.clone();
                                next.tts.fish_temperature = 0.60;
                                next.tts.fish_top_p = 0.70;
                                next.tts.fish_top_k = 20;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    )
                    .child(
                        Button::new("Expressive (0.75)")
                            .variant(if fish_temp > 0.68 {
                                ButtonVariant::Contrast
                            } else {
                                ButtonVariant::Neutral
                            })
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_expr.clone();
                                next.tts.fish_temperature = 0.75;
                                next.tts.fish_top_p = 0.80;
                                next.tts.fish_top_k = 30;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    ),
                k,
            ));
            let play_mode = cfg.tts.fish_playback_mode;
            let cfg_full = cfg.clone();
            let cfg_sent = cfg.clone();
            let cfg_live = cfg.clone();
            tts_rows.push(setting_row(
                "Playback buffering",
                match play_mode {
                    FishPlaybackMode::FullUtterance => {
                        "Renders the full reply before playing — zero mid-speech pauses even when slower than real-time."
                    }
                    FishPlaybackMode::SentenceBySentence => {
                        "Renders each sentence completely before playing — starts sooner on long replies without mid-sentence chops."
                    }
                    FishPlaybackMode::LiveStream => {
                        "Live chunked streaming with a 3 s startup buffer — best only if your GPU runs faster than real-time."
                    }
                },
                row()
                    .gap(6.0)
                    .child(
                        Button::new(FishPlaybackMode::FullUtterance.label())
                            .variant(if play_mode == FishPlaybackMode::FullUtterance {
                                ButtonVariant::Contrast
                            } else {
                                ButtonVariant::Neutral
                            })
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_full.clone();
                                next.tts.fish_playback_mode = FishPlaybackMode::FullUtterance;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    )
                    .child(
                        Button::new(FishPlaybackMode::SentenceBySentence.label())
                            .variant(if play_mode == FishPlaybackMode::SentenceBySentence {
                                ButtonVariant::Contrast
                            } else {
                                ButtonVariant::Neutral
                            })
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_sent.clone();
                                next.tts.fish_playback_mode = FishPlaybackMode::SentenceBySentence;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    )
                    .child(
                        Button::new(FishPlaybackMode::LiveStream.label())
                            .variant(if play_mode == FishPlaybackMode::LiveStream {
                                ButtonVariant::Contrast
                            } else {
                                ButtonVariant::Neutral
                            })
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_live.clone();
                                next.tts.fish_playback_mode = FishPlaybackMode::LiveStream;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    ),
                k,
            ));
            tts_rows.push(setting_row(
                "Fish voice helper",
                if snap.native_engines.s2_installed {
                    "Kova found the Fish voice helper."
                } else {
                    "Fish needs a separate helper. Choose Kokoro or Orpheus for setup inside Kova."
                },
                Badge::new(if snap.native_engines.s2_installed {
                    "Installed"
                } else {
                    "Missing"
                })
                .variant(if snap.native_engines.s2_installed {
                    BadgeVariant::Success
                } else {
                    BadgeVariant::Warning
                })
                .build(k),
                k,
            ));
        }
        TtsBackendKind::RemoteOpenAi => {
            let cfg_rem = cfg.clone();
            tts_rows.push(setting_row(
                "Remote Server URL",
                "Base URL of any OpenAI-compatible /v1/audio/speech TTS server (Kokoro-FastAPI, Fish, vLLM-Omni, OpenAI).",
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        TextInput::new(&state.remote_tts_url)
                            .placeholder("http://localhost:8880")
                            .on_edit(|s: &mut UiState| &mut s.remote_tts_url)
                            .build(k)
                            .w(280.0),
                    )
                    .child(
                        Button::new("Save")
                            .variant(ButtonVariant::Neutral)
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_rem.clone();
                                next.tts.remote_base_url = s.remote_tts_url.text.trim().to_string();
                                next.tts.remote_model = s.remote_tts_model.text.trim().to_string();
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    ),
                k,
            ));
            tts_rows.push(setting_row(
                "API key (optional)",
                if snap.remote_tts_has_api_key {
                    "Saved locally. Use Clear to remove it."
                } else {
                    "Optional Bearer token for authenticated remote TTS servers."
                },
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        TextInput::new(&state.remote_tts_api_key)
                            .secure()
                            .placeholder(if snap.remote_tts_has_api_key {
                                "•••••••• (saved)"
                            } else {
                                "Optional Bearer token"
                            })
                            .on_edit(|s: &mut UiState| &mut s.remote_tts_api_key)
                            .build(k)
                            .w(220.0),
                    )
                    .child(
                        Button::new("Save")
                            .disabled(state.remote_tts_api_key.text.trim().is_empty())
                            .variant(ButtonVariant::Neutral)
                            .on_press(|s: &mut UiState| {
                                let key = s.remote_tts_api_key.text.trim().to_string();
                                s.remote_tts_api_key = TextEdit::new("");
                                s.send(ControlRequest::SetRemoteTtsApiKey { api_key: key });
                            })
                            .build(k),
                    )
                    .child(
                        Button::new("Clear")
                            .variant(ButtonVariant::Ghost)
                            .on_press(|s: &mut UiState| {
                                s.remote_tts_api_key = TextEdit::new("");
                                s.send(ControlRequest::SetRemoteTtsApiKey {
                                    api_key: String::new(),
                                });
                            })
                            .build(k),
                    ),
                k,
            ));
            tts_rows.push(setting_row(
                "Remote model",
                "Model ID sent to the speech server.",
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        TextInput::new(&state.remote_tts_model)
                            .placeholder("tts-1")
                            .on_edit(|s: &mut UiState| &mut s.remote_tts_model)
                            .build(k)
                            .w(280.0),
                    )
                    .child(
                        Button::new("Save")
                            .variant(ButtonVariant::Neutral)
                            .on_press(move |s: &mut UiState| {
                                let mut next = s.snapshot.config.clone();
                                next.tts.remote_base_url = s.remote_tts_url.text.trim().to_string();
                                next.tts.remote_model = s.remote_tts_model.text.trim().to_string();
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k),
                    ),
                k,
            ));
            let voices = cfg.tts.remote_voice_choices();
            let selector = Select::options(
                "remote-tts-voice",
                voices.iter().map(|(id, name)| SelectOption::new(id, name).detail(id)),
            )
            .label("Remote voice")
            .appearance(SelectAppearance::Inline)
            .width(250.0)
            .current(Some(&cfg.tts.remote_voice))
            .open_state(&state.voice_dd, |s: &mut UiState| &mut s.voice_dd)
            .on_choose(|s: &mut UiState, id, _| {
                let mut next = s.snapshot.config.clone();
                next.tts.remote_voices = next.tts.remote_voice_choices();
                next.tts.remote_voice = id.to_owned();
                s.remote_tts_voice = TextEdit::new(id);
                s.remote_tts_name = TextEdit::new(&next.tts.remote_voices[id]);
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k, overlays);
            tts_rows.push(setting_row(
                "Remote voice",
                "Choose the assistant voice. Agents can use any saved ID.",
                row().gap(6.0).center_y().child(selector).child(
                    Button::new("Remove")
                        .variant(ButtonVariant::Ghost)
                        .disabled(voices.len() < 2)
                        .on_press(|s: &mut UiState| {
                            let mut next = s.snapshot.config.clone();
                            let mut voices = next.tts.remote_voice_choices();
                            voices.remove(&next.tts.remote_voice);
                            let Some((id, name)) = voices.first_key_value() else { return };
                            next.tts.remote_voice = id.clone();
                            s.remote_tts_voice = TextEdit::new(id);
                            s.remote_tts_name = TextEdit::new(name);
                            next.tts.remote_voices = voices;
                            s.send(ControlRequest::UpdateConfig { config: next });
                        }).build(k)
                ), k,
            ));
            tts_rows.push(setting_row(
                "Add or rename voice",
                "Enter a server ID and a display name. Reuse an ID to rename it.",
                row().gap(6.0).center_y()
                    .child(TextInput::new(&state.remote_tts_voice)
                        .placeholder("Voice ID")
                        .on_edit(|s: &mut UiState| &mut s.remote_tts_voice)
                        .build(k).w(130.0))
                    .child(TextInput::new(&state.remote_tts_name)
                        .placeholder("Display name")
                        .on_edit(|s: &mut UiState| &mut s.remote_tts_name)
                        .build(k).w(130.0))
                    .child(Button::new("Save")
                        .variant(ButtonVariant::Neutral)
                        .disabled(state.remote_tts_voice.text.trim().is_empty())
                        .on_press(|s: &mut UiState| {
                            let mut next = s.snapshot.config.clone();
                            let id = s.remote_tts_voice.text.trim().to_owned();
                            let name = s.remote_tts_name.text.trim();
                            next.tts.remote_voices = next.tts.remote_voice_choices();
                            next.tts.remote_voices.insert(id.clone(), if name.is_empty() { id } else { name.to_owned() });
                            s.remote_tts_name = TextEdit::new("");
                            s.remote_tts_voice = TextEdit::new("");
                            s.send(ControlRequest::UpdateConfig { config: next });
                        }).build(k)), k,
            ));
            let fmt_sel = Select::options(
                "remote-tts-fmt",
                vec![
                    SelectOption::new("pcm", "Raw 24 kHz PCM (Lowest Latency Streaming)"),
                    SelectOption::new("wav", "WAV (Universal Compatibility)"),
                ],
            )
            .label("Audio format")
            .appearance(SelectAppearance::Inline)
            .width(340.0)
            .current(Some(cfg.tts.remote_format.as_str()))
            .open_state(&state.remote_tts_fmt_dd, |s: &mut UiState| {
                &mut s.remote_tts_fmt_dd
            })
            .on_choose(|s: &mut UiState, id, _| {
                let mut next = s.snapshot.config.clone();
                next.tts.remote_format = id.to_owned();
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k, overlays);
            tts_rows.push(setting_row(
                "Response format",
                "PCM streams immediately; WAV auto-detects sample rate & channels.",
                fmt_sel,
                k,
            ));
        }
    }

    // Expressive speech and persona
    if cfg.tts.backend.supports_expressive_tags() {
        let expr = cfg.tts.expressive;
        let expr_desc = "Let Kova add sounds like laughter or sighs to spoken replies.";
        tts_rows.push(setting_row(
            "Expressive speech",
            expr_desc,
            Switch::new(expr)
                .label("Expressive Delivery")
                .hide_label()
                .on_toggle(move |s: &mut UiState| {
                    s.send(ControlRequest::SetExpressive { enabled: !expr });
                })
                .build(k),
            k,
        ));
    }

    let persona_opts: Vec<SelectOption> = VoicePersona::ALL
        .iter()
        .map(|p| SelectOption::new(p.as_str(), p.label()))
        .collect();
    let persona_select = Select::options("voice-persona", persona_opts)
        .label("Personality")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .current(Some(cfg.tts.persona.as_str()))
        .open_state(&state.persona_dd, |s: &mut UiState| &mut s.persona_dd)
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(p) = VoicePersona::parse(id) {
                let mut next = s.snapshot.config.clone();
                next.tts.persona = p;
                s.send(ControlRequest::UpdateConfig { config: next });
            }
        })
        .build(k, overlays);
    tts_rows.push(setting_row(
        "Personality",
        "Choose how Kova speaks to you.",
        persona_select,
        k,
    ));

    if cfg.tts.persona == VoicePersona::Custom {
        let cfg_cp = cfg.clone();
        tts_rows.push(setting_row(
            "Custom personality",
            "Describe how Kova should act and speak (e.g. 'grumpy medieval blacksmith who reluctantly helps with Rust').",
            row()
                .gap(6.0)
                .center_y()
                .child(
                    TextInput::new(&state.custom_persona_input)
                        .placeholder("Describe Kova's persona…")
                        .on_edit(|s: &mut UiState| &mut s.custom_persona_input)
                        .build(k)
                        .w(280.0),
                )
                .child(
                    Button::new("Save")
                        .variant(ButtonVariant::Neutral)
                        .on_press(move |s: &mut UiState| {
                            let cp = s.custom_persona_input.text.trim().to_string();
                            let mut next = cfg_cp.clone();
                            next.tts.custom_persona = cp;
                            s.send(ControlRequest::UpdateConfig { config: next });
                        })
                        .build(k),
                ),
            k,
        ));
    }

    let test_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            TextInput::new(&state.test_speech)
                .placeholder(voice_preview::line(snap))
                .on_edit(|s: &mut UiState| &mut s.test_speech)
                .build(k)
                .grow(1.0),
        )
        .child(
            Button::new("Test voice")
                .variant(ButtonVariant::Contrast)
                .on_press(|s: &mut UiState| {
                    let t = voice_preview::text(&s.snapshot, &s.test_speech.text);
                    s.send(ControlRequest::SpeakTest { text: t });
                })
                .build(k)
                .key("test-voice"),
        );

    let mut preview_rows = vec![test_row];
    if cfg.tts.backend != TtsBackendKind::RemoteOpenAi || state.speed_test.running.is_some() {
        preview_rows.push(speed_test::view(state, k, missing_tts.is_empty()));
    }
    page = page
        .child(section_card("Voice", tts_rows, k))
        .child(section_card("Voice preview", preview_rows, k));

    // Saved voices for Fish S2 Pro
    let mut clone_rows = vec![
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                TextInput::new(&state.clone_voice_name)
                    .placeholder("Voice name (e.g. Jarvis)")
                    .on_edit(|s: &mut UiState| &mut s.clone_voice_name)
                    .build(k)
                    .w(180.0),
            )
            .child(
                TextInput::new(&state.clone_voice_transcript)
                    .placeholder("Optional transcript (auto-transcribed via Parakeet if blank)")
                    .on_edit(|s: &mut UiState| &mut s.clone_voice_transcript)
                    .build(k)
                    .grow(1.0),
            )
            .child(if snap.voice_sample_recording {
                Button::new("Cancel Rec")
                    .variant(ButtonVariant::Danger)
                    .on_press(|s: &mut UiState| s.send(ControlRequest::CancelClonedVoiceRecord))
                    .build(k)
            } else {
                Button::new("Record 3–8s")
                    .variant(ButtonVariant::Contrast)
                    .on_press(|s: &mut UiState| {
                        let name = s.clone_voice_name.text.trim().to_string();
                        s.clone_voice_name = TextEdit::new("");
                        s.send(ControlRequest::RecordClonedVoice { name });
                    })
                    .build(k)
            })
            .child(
                Button::new("Import .wav")
                    .variant(ButtonVariant::Neutral)
                    .on_press(|_s: &mut UiState, tx: &mut Tx| {
                        let opts = FileDialogOptions {
                            title: "Import Reference Voice WAV (3–10 seconds)".into(),
                            ..Default::default()
                        };
                        tx.open_files::<UiState>(opts, |s, res, _| {
                            if let Ok(Some(paths)) = res {
                                if let Some(wav_path) = paths.into_iter().next() {
                                    let name = s.clone_voice_name.text.trim().to_string();
                                    let tr = s.clone_voice_transcript.text.trim().to_string();
                                    s.clone_voice_name = TextEdit::new("");
                                    s.clone_voice_transcript = TextEdit::new("");
                                    s.send(ControlRequest::ImportClonedVoice {
                                        name,
                                        wav_path,
                                        transcript: if tr.is_empty() { None } else { Some(tr) },
                                    });
                                }
                            }
                        });
                    })
                    .build(k),
            ),
    ];

    if snap.voice_sample_recording {
        clone_rows.push(
            text("Recording voice reference — speak naturally for 3–8 seconds, then pause. Parakeet will auto-transcribe it.")
                .font(k.ty.caption())
                .color(k.c.info.fg)
                .wrap(),
        );
    }

    if snap.cloned_voices.is_empty() {
        clone_rows.push(
            text("No cloned voices saved yet. Record a 3–8s sample or import a clean .wav file for zero-shot cloning in Fish S2 Pro.")
                .font(k.ty.caption())
                .color(k.c.text_faint)
                .wrap(),
        );
    } else {
        for prof in &snap.cloned_voices {
            let is_active = cfg.tts.cloned_voice_id.as_deref() == Some(prof.id.as_str());
            let pid_use = prof.id.clone();
            let pid_del = prof.id.clone();
            let cfg_use = cfg.clone();
            let snippet: String = prof.transcript.chars().take(72).collect();
            let desc = if snippet.is_empty() {
                format!(
                    "{:.1}s · {}",
                    prof.duration_secs,
                    short_path(&prof.wav_path.to_string_lossy())
                )
            } else {
                format!("{:.1}s · \"{snippet}\"", prof.duration_secs)
            };
            clone_rows.push(setting_row(
                &prof.name,
                &desc,
                row()
                    .gap(6.0)
                    .center_y()
                    .child(if is_active {
                        Badge::new("Active").variant(BadgeVariant::Success).build(k)
                    } else {
                        Button::new("Use")
                            .variant(ButtonVariant::Neutral)
                            .on_press(move |s: &mut UiState| {
                                let mut next = cfg_use.clone();
                                next.tts.cloned_voice_id = Some(pid_use.clone());
                                s.send(ControlRequest::UpdateConfig { config: next });
                            })
                            .build(k)
                    })
                    .child(
                        Button::new("Delete")
                            .variant(ButtonVariant::Ghost)
                            .on_press(move |s: &mut UiState| {
                                s.send(ControlRequest::DeleteClonedVoice {
                                    voice_id: pid_del.clone(),
                                });
                            })
                            .build(k),
                    ),
                k,
            ));
        }
    }

    page = page.child(section_card("Voice cloning", clone_rows, k));

    page
}
fn models_page(state: &UiState, k: &Kit, mut page: El) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config;
    let cfg_mdir_save = cfg.clone();
    let cfg_mdir_reset = cfg.clone();
    let mut model_rows = vec![setting_row(
        "Model storage folder",
        "Where Kova downloads and manages local voice & TTS weights (never bundled with the app).",
        row()
            .gap(6.0)
            .center_y()
            .child(
                TextInput::new(&state.models_dir_input)
                    .placeholder("~/.local/share/kova/models")
                    .on_edit(|s: &mut UiState| &mut s.models_dir_input)
                    .build(k)
                    .w(240.0),
            )
            .child(
                Button::new("Save")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let raw = s.models_dir_input.text.trim().to_string();
                        if !raw.is_empty() {
                            let mut next = cfg_mdir_save.clone();
                            next.tts.models_dir = PathBuf::from(raw);
                            s.send(ControlRequest::UpdateConfig { config: next });
                        }
                    })
                    .build(k),
            )
            .child(
                Button::new("Reset")
                    .variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut UiState| {
                        let def = KovaPaths::resolve().models_dir();
                        s.models_dir_input = TextEdit::new(def.to_string_lossy());
                        let mut next = cfg_mdir_reset.clone();
                        next.tts.models_dir = def;
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            ),
        k,
    )];

    model_rows.extend(model_groups(state, k));
    model_rows.push(
        row()
            .w_full()
            .justify_between()
            .center_y()
            .child(
                text(if snap.models_loaded {
                    "Models are loaded in memory/VRAM."
                } else {
                    "Models are currently unloaded."
                })
                .font(k.ty.caption())
                .color(k.c.text_muted),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(
                        Button::new("Reload models")
                            .variant(ButtonVariant::Neutral)
                            .on_press(|s: &mut UiState| s.send(ControlRequest::ReloadModels))
                            .build(k),
                    )
                    .child(
                        Button::new("Unload models")
                            .variant(ButtonVariant::Ghost)
                            .on_press(|s: &mut UiState| s.send(ControlRequest::UnloadModels))
                            .build(k),
                    ),
            ),
    );
    page = page.child(section_card("Models & storage", model_rows, k));

    page
}

fn cloned_voice_selector_row(
    state: &UiState,
    cfg: &kova_core::KovaConfig,
    snap: &RuntimeSnapshot,
    k: &Kit,
    overlays: &mut Vec<El>,
) -> El {
    let mut opts = Vec::new();
    let cur = cfg.tts.cloned_voice_id.as_deref().map(str::trim)
        .filter(|id| !id.is_empty()).unwrap_or("random");
    let presets = kova_core::KovaPaths::resolve().voices_dir().join("presets");
    for preset in CLONE_VOICE_PRESETS {
        if presets.join(format!("{}.wav", preset.slug)).is_file()
            && presets.join(format!("{}.json", preset.slug)).is_file()
        {
            opts.push(SelectOption::new(preset.id, preset.label));
        } else if cur == preset.id {
            opts.push(SelectOption::new(preset.id, "Missing reference · choose a voice"));
        }
    }
    for p in &snap.cloned_voices {
        opts.push(SelectOption::new(
            &p.id,
            format!("Cloned · {} ({:.1}s)", p.name, p.duration_secs),
        ));
    }
    opts.push(SelectOption::new("random", "Random Voice (Unconditioned)"));

    let sel = Select::options("cloned-voice-select", opts)
        .label("Voice / reference")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .current(Some(cur))
        .open_state(&state.cloned_voice_dd, |s: &mut UiState| {
            &mut s.cloned_voice_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            let mut next = s.snapshot.config.clone();
            next.tts.cloned_voice_id = Some(id.to_owned());
            s.send(ControlRequest::UpdateConfig { config: next });
        })
        .build(k, overlays);

    setting_row(
        "Fish voice",
        "Choose Random Voice or a local recording you have permission to use.",
        sel,
        k,
    )
}

// ---------------------------------------------------------------------------
// 5. Ambient Mode ("Person Beside Me" + Follow-Up + Shadow Monitor)
// ---------------------------------------------------------------------------

fn show_dev_modes() -> bool {
    cfg!(debug_assertions)
        || std::env::var("KOVA_DEV_MODES")
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
}

fn listening_mode_options(current: ListeningMode) -> Vec<SelectOption> {
    let mut opts = vec![
        SelectOption::new(
            ListeningMode::WakeWord.as_str(),
            ListeningMode::WakeWord.label(),
        )
        .detail("Classic mode — only listens after your wake phrase"),
        SelectOption::new(
            ListeningMode::WakeWordFollowUp.as_str(),
            ListeningMode::WakeWordFollowUp.label(),
        )
        .detail("Arms capture briefly after Kova speaks so replies flow naturally"),
        SelectOption::new(
            ListeningMode::AmbientLive.as_str(),
            ListeningMode::AmbientLive.label(),
        )
        .detail("Responds naturally when addressed without needing a wake word"),
    ];
    if show_dev_modes() || current == ListeningMode::AmbientShadow {
        opts.push(
            SelectOption::new(
                ListeningMode::AmbientShadow.as_str(),
                ListeningMode::AmbientShadow.label(),
            )
            .detail("Dev dry-run — logs gate decisions without responding"),
        );
    }
    opts
}

fn microphone_select(state: &UiState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let snap = &state.snapshot;
    // Microphone dropdown
    let mut mic_opts = vec![SelectOption::new(NONE_ID, "System default")];
    for dev in &snap.audio_inputs {
        mic_opts.push(SelectOption::new(dev, dev));
    }
    let current_mic = snap.config.voice.input_device.as_deref().unwrap_or(NONE_ID);
    Select::options("audio-mic", mic_opts)
        .label("Microphone")
        .appearance(SelectAppearance::Inline)
        .width(300.)
        .menu_min_width(360.)
        .current(Some(current_mic))
        .open_state(&state.mic_dd, |s: &mut UiState| &mut s.mic_dd)
        .on_choose(|s: &mut UiState, id, _| {
            let mut next = s.snapshot.config.clone();
            next.voice.input_device = (id != NONE_ID).then(|| id.to_owned());
            s.send(ControlRequest::UpdateConfig { config: next });
        })
        .build(k, overlays)
}
fn ambient_page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, mut page: El) -> El {
    let snap = &state.snapshot;
    let amb = &snap.config.ambient;

    let cfg = &snap.config;
    #[cfg(unix)]
    let aec_on = snap.config.voice.echo_cancel;
    #[cfg(unix)]
    let cfg_aec = snap.config.clone();
    #[cfg(unix)]
    let aec_row = setting_row(
        "Echo cancellation",
        "Reduce sound from your speakers in the microphone signal.",
        Switch::new(aec_on)
            .label("Speaker Echo Cancellation")
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut next = cfg_aec.clone();
                next.voice.echo_cancel = !aec_on;
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k),
        k,
    );

    if state.panel.wizard != Some(4) {
        page = page.child(section_card(
            "Background listening",
            vec![
                setting_row(
                    "Listen in the background",
                    "",
                    Switch::new(snap.listening)
                        .label("Listen in the background")
                        .hide_label()
                        .on_toggle(|s: &mut UiState| {
                            s.send(ControlRequest::SetListening {
                                enabled: !s.snapshot.listening,
                            })
                        })
                        .build(k),
                    k,
                ),
                #[cfg(unix)]
                aec_row,
            ],
            k,
        ));
    }
    // Listening mode
    let mode_select = Select::options("ambient-mode-select", listening_mode_options(amb.mode))
        .label("Listening mode")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .menu_min_width(420.0)
        .current(Some(amb.mode.as_str()))
        .open_state(&state.ambient_mode_dd, |s: &mut UiState| {
            &mut s.ambient_mode_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(mode) = ListeningMode::parse(id) {
                s.send(ControlRequest::SetListeningMode { mode });
            }
        })
        .build(k, overlays);

    let address_row = col()
        .w_full()
        .gap(8.0)
        .child(
            text("Names and phrases")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            text(
                "Kova listens for these phrases anywhere in a sentence. Separate them with commas.",
            )
            .font(k.ty.caption())
            .color(k.c.text_muted)
            .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    TextInput::new(&state.address_phrases)
                        .placeholder("Kova, Hey Kova, Hey Assistant, Assistant")
                        .on_edit(|s: &mut UiState| &mut s.address_phrases)
                        .build(k)
                        .grow(1.0),
                )
                .child(
                    Button::new("Save")
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut UiState| {
                            let phrases = s.address_phrases.text.trim().to_string();
                            if !phrases.is_empty() {
                                let mut next = s.snapshot.config.clone();
                                next.ambient.address_phrases = phrases;
                                s.send(ControlRequest::UpdateConfig { config: next });
                            }
                        })
                        .build(k),
                ),
        );

    let ctx_secs = amb.context_window_secs;
    let ctx_label = if ctx_secs % 60 == 0 {
        format!("{} min", ctx_secs / 60)
    } else {
        format!("{}m {}s", ctx_secs / 60, ctx_secs % 60)
    };
    let cfg_ctx_dec = snap.config.clone();
    let cfg_ctx_inc = snap.config.clone();
    let buffer_row = setting_row(
        "Recent context",
        &format!(
            "Keep the last {ctx_label} of speech locally in RAM so Kova understands what you were discussing when pulled in."
        ),
        row()
            .gap(6.0)
            .child(
                Button::new("− 30s")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_ctx_dec.clone();
                        next.ambient.context_window_secs =
                            next.ambient.context_window_secs.saturating_sub(30);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            )
            .child(
                Button::new("+ 30s")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_ctx_inc.clone();
                        next.ambient.context_window_secs =
                            next.ambient.context_window_secs.saturating_add(30);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            ),
        k,
    );

    let allow_fu = snap.config.follow_up_enabled();
    let tied_to_overlay = snap.config.overlay_ties_respond_window();
    let eff_convo_secs = snap.config.effective_respond_window_secs();
    let cfg_fu_tog = snap.config.clone();
    let cfg_fu_dec = snap.config.clone();
    let cfg_fu_inc = snap.config.clone();
    let follow_up_desc = if tied_to_overlay {
        "Reply without repeating the wake phrase. Linked to the overlay fade delay."
    } else {
        "Reply without repeating the wake phrase after Kova responds."
    };
    let follow_up_row = setting_row(
        "Follow-up replies",
        &follow_up_desc,
        row()
            .gap(6.0)
            .center_y()
            .child(
                Button::new("− 5s")
                    .variant(ButtonVariant::Neutral)
                    .disabled(!allow_fu)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_fu_dec.clone();
                        if next.overlay_ties_respond_window() {
                            let v = next.overlay.fade_secs.saturating_sub(5).max(3);
                            next.overlay.fade_secs = v;
                            next.ambient.conversation_window_secs = v.max(5);
                            next.ambient.follow_up_window_secs = v;
                        } else {
                            let secs = if next.ambient.mode == ListeningMode::WakeWordFollowUp {
                                &mut next.ambient.follow_up_window_secs
                            } else {
                                &mut next.ambient.conversation_window_secs
                            };
                            *secs = secs.saturating_sub(5);
                        }
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            )
            .child(
                text(format!("{eff_convo_secs}s"))
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base),
            )
            .child(
                Button::new("+ 5s")
                    .variant(ButtonVariant::Neutral)
                    .disabled(!allow_fu)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_fu_inc.clone();
                        if next.overlay_ties_respond_window() {
                            let v = (next.overlay.fade_secs + 5).min(120);
                            next.overlay.fade_secs = v;
                            next.ambient.conversation_window_secs = v.max(5);
                            next.ambient.follow_up_window_secs = v;
                        } else {
                            let secs = if next.ambient.mode == ListeningMode::WakeWordFollowUp {
                                &mut next.ambient.follow_up_window_secs
                            } else {
                                &mut next.ambient.conversation_window_secs
                            };
                            *secs = secs.saturating_add(5);
                        }
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            )
            .child(
                Switch::new(allow_fu)
                    .disabled(!amb.mode.is_ambient())
                    .label("Follow-up replies")
                    .hide_label()
                    .on_toggle(move |s: &mut UiState| {
                        let mut next = cfg_fu_tog.clone();
                        next.ambient.allow_follow_ups = !allow_fu;
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            ),
        k,
    );

    let pause_ms = amb.ambient_end_silence_ms;
    let max_turn_s = amb.ambient_max_turn_secs;
    let cfg_p_dec = snap.config.clone();
    let cfg_p_inc = snap.config.clone();
    let pause_row = setting_row(
        "Pause and duration",
        &format!(
            "Wait {:.1} s of silence before ending a turn (max {max_turn_s} s per turn so long thoughts aren't cut off).",
            pause_ms as f32 / 1000.0
        ),
        row()
            .gap(6.0)
            .child(
                Button::new("− 0.2s")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_p_dec.clone();
                        next.ambient.ambient_end_silence_ms =
                            next.ambient.ambient_end_silence_ms.saturating_sub(200);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            )
            .child(
                Button::new("+ 0.2s")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_p_inc.clone();
                        next.ambient.ambient_end_silence_ms =
                            next.ambient.ambient_end_silence_ms.saturating_add(200);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            ),
        k,
    );

    let thr = amb.confidence_threshold;
    let threshold_row = setting_row(
        "Response threshold",
        "Higher confidence reduces interruptions.",
        slider(
            state,
            "confidence",
            thr,
            0.05,
            1.0,
            0.05,
            |c, v| c.ambient.confidence_threshold = v,
            k,
        ),
        k,
    );

    page = page.child(section_card(
        "Listening mode",
        vec![setting_row("Mode", "", mode_select, k)],
        k,
    ));
    // Wake Word & Timing
    let wake_engine_opts = vec![
        SelectOption::new(
            WakeWordEngine::SherpaKws.as_str(),
            WakeWordEngine::SherpaKws.label(),
        )
        .detail("Any text phrase (e.g. Hey Kova or Kova)"),
        SelectOption::new(
            WakeWordEngine::OpenWakeWord.as_str(),
            WakeWordEngine::OpenWakeWord.label(),
        )
        .detail("Pretrained .onnx classifier (e.g. hey_jarvis)"),
    ];
    let wake_engine_select = Select::options("wake-engine", wake_engine_opts)
        .label("Wake word engine")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .menu_min_width(380.0)
        .current(Some(cfg.voice.wake_engine.as_str()))
        .open_state(&state.wake_engine_dd, |s: &mut UiState| {
            &mut s.wake_engine_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(eng) = WakeWordEngine::parse(id) {
                let mut next = s.snapshot.config.clone();
                next.voice.wake_engine = eng;
                s.send(ControlRequest::UpdateConfig { config: next });
            }
        })
        .build(k, overlays);

    let wake_engine_row = setting_row(
        "Wake word engine",
        "Use custom text wake phrases locally via Sherpa KWS, or a pretrained openWakeWord .onnx model.",
        wake_engine_select,
        k,
    );

    let (wake_config_row, sensitivity_row) = match cfg.voice.wake_engine {
        WakeWordEngine::SherpaKws => {
            let phrases_row = col()
                .w_full()
                .gap(8.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            text("Wake phrases")
                                .font(k.ty.ui_medium)
                                .color(k.c.text_base),
                        )
                        .child(
                            row()
                                .gap(6.0)
                                .child(
                                    Button::new("Preset: Hey Kova")
                                        .variant(ButtonVariant::Ghost)
                                        .on_press(|s: &mut UiState| {
                                            let val = "Hey Kova, Hey Cova".to_string();
                                            s.wake_phrases = TextEdit::new(&val);
                                            let mut next = s.snapshot.config.clone();
                                            next.voice.wake_phrases = val;
                                            s.send(ControlRequest::UpdateConfig { config: next });
                                        })
                                        .build(k),
                                )
                                .child(
                                    Button::new("Preset: Kova")
                                        .variant(ButtonVariant::Ghost)
                                        .on_press(|s: &mut UiState| {
                                            let val = "Kova, Cova".to_string();
                                            s.wake_phrases = TextEdit::new(&val);
                                            let mut next = s.snapshot.config.clone();
                                            next.voice.wake_phrases = val;
                                            s.send(ControlRequest::UpdateConfig { config: next });
                                        })
                                        .build(k),
                                ),
                        ),
                )
                .child(
                    text("Comma-separated phrases Kova listens for. Adding a phonetic spelling like \"Hey Kova, Hey Cova\" improves recognition.")
                        .font(k.ty.caption())
                        .color(k.c.text_muted)
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(
                            TextInput::new(&state.wake_phrases)
                                .placeholder("Hey Kova, Hey Cova")
                                .on_edit(|s: &mut UiState| &mut s.wake_phrases)
                                .build(k)
                                .grow(1.0),
                        )
                        .child(
                            Button::new("Save")
                                .variant(ButtonVariant::Neutral)
                                .on_press(|s: &mut UiState| {
                                    let phrases = s.wake_phrases.text.trim().to_string();
                                    if !phrases.is_empty() {
                                        let mut next = s.snapshot.config.clone();
                                        next.voice.wake_phrases = phrases;
                                        s.send(ControlRequest::UpdateConfig { config: next });
                                    }
                                })
                                .build(k),
                        ),
                );

            let thr = cfg.voice.kws_threshold;
            let sens = setting_row(
                "Wake sensitivity",
                "Lower thresholds make it easier to wake Kova.",
                slider(
                    state,
                    "wake",
                    thr,
                    0.05,
                    0.95,
                    0.05,
                    |c, v| c.voice.kws_threshold = v,
                    k,
                ),
                k,
            );
            (phrases_row, sens)
        }
        WakeWordEngine::OpenWakeWord => {
            let model_row = col()
                .w_full()
                .gap(8.0)
                .child(
                    text("Wake word model (.onnx)")
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text("Uses hey_jarvis_v0.1.onnx by default. Drop in any custom openWakeWord model and click Save.")
                        .font(k.ty.caption())
                        .color(k.c.text_muted)
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(
                            TextInput::new(&state.wake_model_path)
                                .placeholder("Path to wake word .onnx")
                                .on_edit(|s: &mut UiState| &mut s.wake_model_path)
                                .build(k)
                                .grow(1.0),
                        )
                        .child(
                            Button::new("Save")
                                .variant(ButtonVariant::Neutral)
                                .on_press(|s: &mut UiState| {
                                    let p = PathBuf::from(s.wake_model_path.text.trim());
                                    if !p.as_os_str().is_empty() {
                                        let mut next = s.snapshot.config.clone();
                                        next.voice.wake_word_model = p;
                                        s.send(ControlRequest::UpdateConfig { config: next });
                                    }
                                })
                                .build(k),
                        ),
                );

            let thr = cfg.voice.wake_threshold;
            let sens = setting_row(
                "Wake sensitivity",
                "Lower thresholds make it easier to wake Kova.",
                slider(
                    state,
                    "wake",
                    thr,
                    0.05,
                    0.95,
                    0.05,
                    |c, v| c.voice.wake_threshold = v,
                    k,
                ),
                k,
            );
            (model_row, sens)
        }
    };

    let cue_on = cfg.voice.cue_enabled;
    let cfg_cue = cfg.clone();
    let cue_row = setting_row(
        "Listening cue",
        "Play a chime when recording starts and ends.",
        Switch::new(cue_on)
            .label("Listening cue")
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut next = cfg_cue.clone();
                next.voice.cue_enabled = !cue_on;
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k),
        k,
    );

    let grace_ms = cfg.voice.wake_grace_ms;
    let end_ms = cfg.voice.end_silence_ms;
    let cfg_g_dec = cfg.clone();
    let cfg_g_inc = cfg.clone();
    let cfg_e_dec = cfg.clone();
    let cfg_e_inc = cfg.clone();

    let timing_row = setting_row(
        "Timing",
        &format!(
            "Wake grace: {:.1} s  ·  End silence: {:.1} s",
            grace_ms as f32 / 1000.0,
            end_ms as f32 / 1000.0
        ),
        row()
            .gap(6.0)
            .child(
                Button::new("Grace −")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_g_dec.clone();
                        next.voice.wake_grace_ms = next.voice.wake_grace_ms.saturating_sub(1000);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            )
            .child(
                Button::new("Grace +")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_g_inc.clone();
                        next.voice.wake_grace_ms = next.voice.wake_grace_ms.saturating_add(1000);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            )
            .child(
                Button::new("Silence −")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_e_dec.clone();
                        next.voice.end_silence_ms = next.voice.end_silence_ms.saturating_sub(300);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            )
            .child(
                Button::new("Silence +")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let mut next = cfg_e_inc.clone();
                        next.voice.end_silence_ms = next.voice.end_silence_ms.saturating_add(300);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            ),
        k,
    );

    let stop_phrases_row = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Stop phrases")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            text("Separate playback stop phrases with commas. After a wake-word request, say “I’m done” or “stop listening” to send it early. Said alone, either dismisses the overlay.")
                .font(k.ty.caption())
                .color(k.c.text_muted)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    TextInput::new(&state.stop_phrases)
                        .placeholder("Stop Kova, Kova stop, Stop talking, Shut up, Quiet, Cancel")
                        .on_edit(|s: &mut UiState| &mut s.stop_phrases)
                        .build(k)
                        .grow(1.0),
                )
                .child(
                    Button::new("Save")
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut UiState| {
                            let mut next = s.snapshot.config.clone();
                            next.voice.stop_phrases = s.stop_phrases.text.trim().to_string();
                            s.send(ControlRequest::UpdateConfig { config: next });
                        })
                        .build(k),
                ),
        );

    if state.panel.wizard == Some(4) {
        return page.child(voice_installer(state, k));
    }
    let mut activation = if amb.mode.is_ambient() {
        vec![address_row]
    } else {
        vec![wake_engine_row, wake_config_row, sensitivity_row]
    };
    activation.push(cue_row);
    activation.push(toggle(
        "Live text",
        "Preview your words in Chat when speaking to Kova and in the pill when dictating.",
        cfg.dictation.live_text,
        |c, v| c.dictation.live_text = v,
        k,
    ));
    page = page.child(section_card("Activation", activation, k));
    let mut conversation = vec![];
    if amb.mode != ListeningMode::WakeWord {
        conversation.push(follow_up_row);
    }
    conversation.push(if amb.mode.is_ambient() {
        pause_row
    } else {
        timing_row
    });
    conversation.push(stop_phrases_row);
    page = page.child(section_card("Conversation", conversation, k));
    if !amb.mode.is_ambient() {
        if let Some((key, _)) = &state.panel.highlight
            && matches!(
                key.as_str(),
                "setting-Speaker recognition"
            )
        {
            page = page.child(section_card(
                key.trim_start_matches("setting-"),
                vec![hint("Select Ambient listening to use this setting.", k)],
                k,
            ));
        }
    }
    const ENROLL_SCRIPTS: &[&str] = &[
        "Hey Kova, can you check on my current project and tell me what's running?",
        "What's the weather looking like today, and do I have any builds still going?",
        "Switch our active project, start a new agent, and let me know when the tests pass.",
    ];
    let spk_on = amb.speaker_verify_enabled;
    let cfg_spk = snap.config.clone();
    let speaker_model_installed = snap
        .models
        .iter()
        .any(|m| m.id == "wespeaker" && m.installed);
    let speaker_dl = snap.model_downloads.iter().find(|d| {
        d.model_id == "wespeaker"
            && matches!(
                d.state,
                DownloadState::Downloading | DownloadState::Extracting
            )
    });
    let speaker_dl_active = speaker_dl.is_some();
    let samples_n = snap.speaker_samples;
    let next_idx = samples_n.min(ENROLL_SCRIPTS.len() - 1);
    let next_script = ENROLL_SCRIPTS[next_idx];

    let spk_status_badge = if snap.speaker_enrolling {
        Badge::new(format!("Listening ({}/3)…", (samples_n + 1).min(3)))
            .variant(BadgeVariant::Accent)
            .build(k)
    } else if let Some(dl) = speaker_dl {
        let pct = if dl.total_bytes > 0 {
            ((dl.downloaded_bytes as f64 / dl.total_bytes as f64) * 100.0).min(100.0) as u32
        } else {
            0
        };
        Badge::new(format!("Downloading {pct}%…"))
            .variant(BadgeVariant::Accent)
            .build(k)
    } else if !speaker_model_installed {
        Badge::new("Model Missing")
            .variant(BadgeVariant::Warning)
            .build(k)
    } else if samples_n >= 3 {
        Badge::new(format!("Enrolled ({samples_n} samples)"))
            .variant(BadgeVariant::Success)
            .build(k)
    } else if samples_n > 0 {
        Badge::new(format!("{samples_n}/3 Samples"))
            .variant(BadgeVariant::Accent)
            .build(k)
    } else {
        Badge::new("Not Enrolled")
            .variant(BadgeVariant::Neutral)
            .build(k)
    };

    let voiceprint_row = setting_row(
        "Voiceprint filter",
        "Ignore voices that don’t match your samples.",
        row()
            .gap(8.0)
            .center_y()
            .child(spk_status_badge)
            .child(if snap.speaker_enrolling {
                Button::new("Cancel")
                    .variant(ButtonVariant::Danger)
                    .on_press(|s: &mut UiState| s.send(ControlRequest::CancelSpeakerEnroll))
                    .build(k)
            } else if speaker_dl_active {
                Button::new("Cancel")
                    .variant(ButtonVariant::Danger)
                    .on_press(|s: &mut UiState| {
                        s.send(ControlRequest::CancelModelDownload {
                            model_id: "wespeaker".into(),
                        })
                    })
                    .build(k)
            } else if !speaker_model_installed {
                Button::new("Download Model (26 MB)")
                    .variant(ButtonVariant::Contrast)
                    .on_press(|s: &mut UiState| {
                        s.send(ControlRequest::DownloadModel {
                            model_id: "wespeaker".into(),
                        })
                    })
                    .build(k)
            } else {
                Button::new(if samples_n == 0 {
                    "Record Sample 1/3"
                } else if samples_n < 3 {
                    if samples_n == 1 {
                        "Record Sample 2/3"
                    } else {
                        "Record Sample 3/3"
                    }
                } else {
                    "Add Sample"
                })
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut UiState| s.send(ControlRequest::EnrollSpeaker))
                .build(k)
            })
            .child(
                Button::new("Clear")
                    .variant(ButtonVariant::Ghost)
                    .disabled(snap.speaker_enrolling || !snap.speaker_enrolled)
                    .on_press(|s: &mut UiState| s.send(ControlRequest::ClearSpeaker))
                    .build(k),
            )
            .child(
                Switch::new(spk_on)
                    .label("Voiceprint filter")
                    .hide_label()
                    .on_toggle(move |s: &mut UiState| {
                        let mut next = cfg_spk.clone();
                        next.ambient.speaker_verify_enabled = !spk_on;
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            ),
        k,
    );

    let mut safeguard_rows = vec![voiceprint_row];
    // Show the guided enrollment script when actively recording or until 3 samples are enrolled.
    if speaker_model_installed && (snap.speaker_enrolling || samples_n < 3) {
        let prompt_header = if snap.speaker_enrolling {
            format!(
                "Listening now — read Sample {}/3 aloud naturally, then pause:",
                (samples_n + 1).min(3)
            )
        } else {
            format!(
                "Voiceprint Script (Sample {}/3) — click Record, then read aloud:",
                (samples_n + 1).min(3)
            )
        };
        let script_card = col()
            .w_full()
            .px(14.0)
            .py(10.0)
            .gap(4.0)
            .radius(k.radius.md)
            .fill(if snap.speaker_enrolling {
                k.c.info.bg
            } else {
                k.c.layer_01
            })
            .border(
                1.0,
                if snap.speaker_enrolling {
                    k.c.info.border
                } else {
                    k.c.border_muted
                },
            )
            .child(
                text(prompt_header)
                    .font(k.ty.caption())
                    .color(if snap.speaker_enrolling {
                        k.c.info.fg
                    } else {
                        k.c.text_muted
                    }),
            )
            .child(
                text(format!("\"{next_script}\""))
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base)
                    .wrap(),
            );
        safeguard_rows.push(script_card);
    }

    let spk_thr = amb.speaker_threshold;
    safeguard_rows.push(setting_row(
        "Voice match threshold",
        "Ignore voices below this score.",
        slider(
            state,
            "voice-match",
            spk_thr,
            0.0,
            1.0,
            0.01,
            |c, v| c.ambient.speaker_threshold = v,
            k,
        ),
        k,
    ));

    if amb.mode.is_ambient() {
        page = page.child(section_card("Speaker recognition", safeguard_rows, k));
    }

    // Card 2: Pluggable Gatekeeper Backend
    let backend_opts = vec![
        SelectOption::new(
            GatekeeperBackend::OpenAiCompatible.as_str(),
            GatekeeperBackend::OpenAiCompatible.short_label(),
        )
        .detail("Fast stateless /v1/chat/completions (vLLM, llama.cpp, Ollama, OpenRouter)"),
        SelectOption::new(
            GatekeeperBackend::OpenCode.as_str(),
            GatekeeperBackend::OpenCode.short_label(),
        )
        .detail("Reuse any paired OpenCode server & model with zero extra setup"),
        SelectOption::new(
            GatekeeperBackend::HeuristicsOnly.as_str(),
            GatekeeperBackend::HeuristicsOnly.short_label(),
        )
        .detail("Offline zero-LLM rule gate (0 ms)"),
    ];
    let backend_select = Select::options("gate-backend", backend_opts)
        .label("Gatekeeper backend")
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .menu_min_width(420.0)
        .current(Some(amb.gate_backend.as_str()))
        .open_state(&state.gate_backend_dd, |s: &mut UiState| {
            &mut s.gate_backend_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(b) = GatekeeperBackend::parse(id) {
                let mut next = s.snapshot.config.clone();
                next.ambient.gate_backend = b;
                s.send(ControlRequest::UpdateConfig { config: next });
            }
        })
        .build(k, overlays);

    let mut gate_rows = vec![setting_row(
        "Gatekeeper Backend",
        "Recognizes sign-offs and dismissals in wake-word requests and selects relevant speech in Assistant mode.",
        backend_select,
        k,
    )];
    if snap.gatekeeper_unavailable_at_ms.is_some() {
        let model = match amb.gate_backend {
            GatekeeperBackend::OpenCode => amb.opencode_model.as_ref()
                .or(snap.config.brain.model.as_ref()).map(ModelRef::display),
            GatekeeperBackend::OpenAiCompatible => Some(amb.openai_model.clone()),
            GatekeeperBackend::HeuristicsOnly => None,
        };
        gate_rows.push(setting_row(
            "Model unavailable",
            &format!("{} failed. Refresh the list, choose a model and test Gatekeeper.",
                model.filter(|m| !m.is_empty()).unwrap_or_else(|| "The selected model".into())),
            Button::new("Refresh models")
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut UiState| {
                    let cfg = &s.snapshot.config;
                    if cfg.ambient.gate_backend == GatekeeperBackend::OpenAiCompatible {
                        s.send(ControlRequest::FetchGatekeeperModels);
                    } else if let Some(connection_id) = cfg.ambient.opencode_connection_id.clone()
                        .or_else(|| cfg.brain.connection_id.clone()) {
                        s.send(ControlRequest::RefreshInventory { connection_id });
                    }
                })
                .build(k),
            k,
        ));
    }

    let processing = Select::options(
        "transcript-mode",
        [TranscriptMode::Verbatim, TranscriptMode::Cleaned]
            .into_iter()
            .map(|m| SelectOption::new(m.label(), m.label()))
            .collect::<Vec<_>>(),
    )
    .label("Transcript processing")
    .current(Some(amb.transcript_mode.label()))
    .open_state(&state.transcript_mode_dd, |s: &mut UiState| {
        &mut s.transcript_mode_dd
    })
    .on_choose(|s: &mut UiState, id, _| {
        let mut config = s.snapshot.config.clone();
        config.ambient.transcript_mode = if id == TranscriptMode::Cleaned.label() {
            TranscriptMode::Cleaned
        } else {
            TranscriptMode::Verbatim
        };
        s.send(ControlRequest::UpdateConfig { config });
    })
    .build(k, overlays);
    if amb.mode.is_ambient() {
        gate_rows.push(setting_row(
            "Transcript processing",
            if amb.gate_backend == GatekeeperBackend::HeuristicsOnly {
                "Local rules always use verbatim speech. Cleanup requires a Gatekeeper model."
            } else {
                "Keep selected words or clean up filler and repetition. Compare in System → Diagnostics."
            },
            processing, k,
        ));
    }
    match amb.gate_backend {
        GatekeeperBackend::OpenAiCompatible => {
            let endpoint_row = col()
                .w_full()
                .gap(8.0)
                .child(
                    text("OpenAI-Compatible Server URL")
                        .font(k.ty.ui_medium)
                        .color(k.c.text_base),
                )
                .child(
                    text("Point at your local inference server (e.g. http://localhost:8000/v1), Ollama, or any cloud OpenAI-compatible API.")
                        .font(k.ty.caption())
                        .color(k.c.text_muted)
                        .wrap(),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(
                            TextInput::new(&state.gate_base_url)
                                .placeholder("http://127.0.0.1:8000/v1")
                                .on_edit(|s: &mut UiState| &mut s.gate_base_url)
                                .build(k)
                                .grow(1.0),
                        )
                        .child(
                            Button::new("Save")
                                .variant(ButtonVariant::Neutral)
                                .on_press(|s: &mut UiState| {
                                    let url = s.gate_base_url.text.trim().to_string();
                                    let mut next = s.snapshot.config.clone();
                                    next.ambient.openai_base_url = url;
                                    s.send(ControlRequest::UpdateConfig { config: next });
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Fetch Models")
                                .variant(ButtonVariant::Neutral)
                                .on_press(|s: &mut UiState| {
                                    let url = s.gate_base_url.text.trim().to_string();
                                    if url != s.snapshot.config.ambient.openai_base_url {
                                        let mut next = s.snapshot.config.clone();
                                        next.ambient.openai_base_url = url;
                                        s.send(ControlRequest::UpdateConfig { config: next });
                                    }
                                    s.send(ControlRequest::FetchGatekeeperModels);
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Test Gatekeeper")
                                .variant(ButtonVariant::Contrast)
                                .on_press(|s: &mut UiState| {
                                    let url = s.gate_base_url.text.trim().to_string();
                                    let custom = s.gate_model_custom.text.trim().to_string();
                                    let mut next = s.snapshot.config.clone();
                                    let mut dirty = false;
                                    if url != next.ambient.openai_base_url {
                                        next.ambient.openai_base_url = url;
                                        dirty = true;
                                    }
                                    if !custom.is_empty() && custom != next.ambient.openai_model {
                                        next.ambient.openai_model = custom;
                                        dirty = true;
                                    }
                                    if dirty {
                                        s.send(ControlRequest::UpdateConfig { config: next });
                                    }
                                    s.send(ControlRequest::TestGatekeeper);
                                })
                                .build(k),
                        ),
                );
            gate_rows.push(endpoint_row);

            // Searchable Model Combobox populated from `/v1/models`
            let model_opts: Vec<ComboboxOption> = snap
                .gatekeeper_models
                .iter()
                .map(|m| ComboboxOption::new(m, m))
                .collect();
            let current_model = if amb.openai_model.trim().is_empty() {
                None
            } else {
                Some(amb.openai_model.as_str())
            };
            let model_combo = Combobox::new(
                "gate-openai-model",
                &state.gate_openai_model_dd,
                &model_opts,
                |s: &mut UiState| {
                    if !s.gate_openai_model_dd.is_open()
                        && s.snapshot.gatekeeper_models.is_empty()
                        && !s.snapshot.config.ambient.openai_base_url.trim().is_empty()
                    {
                        s.send(ControlRequest::FetchGatekeeperModels);
                    }
                    &mut s.gate_openai_model_dd
                },
            )
            .label("Gatekeeper model")
            .current(current_model)
            .current_label(current_model)
            .placeholder("Select or fetch model…")
            .search_placeholder("Search server models…")
            .width(340.0)
            .menu_min_width(420.0)
            .placement(Placement::BottomEnd)
            .on_choose(|s: &mut UiState, id, _| {
                s.gate_model_custom = TextEdit::new(id);
                let mut next = s.snapshot.config.clone();
                next.ambient.openai_model = id.to_owned();
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k, overlays);

            gate_rows.push(setting_row(
                "Gatekeeper model",
                &format!(
                    "{} models discovered from server. Click Fetch Models or open the dropdown to pick one.",
                    snap.gatekeeper_models.len()
                ),
                model_combo,
                k,
            ));

            // Optional manual model ID + API key row
            let key_badge = Badge::new(if snap.gatekeeper_has_api_key {
                "Key Saved (0600)"
            } else {
                "No Key (Local)"
            })
            .variant(if snap.gatekeeper_has_api_key {
                BadgeVariant::Success
            } else {
                BadgeVariant::Neutral
            })
            .build(k);

            let key_row = col()
                .w_full()
                .gap(8.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(
                            text("API key (optional)")
                                .font(k.ty.ui_medium)
                                .color(k.c.text_base),
                        )
                        .child(key_badge),
                )
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(
                            TextInput::new(&state.gate_api_key)
                                .secure()
                                .placeholder("Leave blank for local vLLM / llama.cpp / Ollama")
                                .on_edit(|s: &mut UiState| &mut s.gate_api_key)
                                .build(k)
                                .grow(1.0),
                        )
                        .child(
                            Button::new("Save")
                                .disabled(state.gate_api_key.text.trim().is_empty())
                                .variant(ButtonVariant::Neutral)
                                .on_press(|s: &mut UiState| {
                                    let k_val = s.gate_api_key.text.to_string();
                                    s.gate_api_key = TextEdit::new("");
                                    s.send(ControlRequest::SetGatekeeperApiKey { api_key: k_val });
                                })
                                .build(k),
                        )
                        .child(
                            Button::new("Clear")
                                .variant(ButtonVariant::Ghost)
                                .on_press(|s: &mut UiState| {
                                    s.gate_api_key = TextEdit::new("");
                                    s.send(ControlRequest::SetGatekeeperApiKey {
                                        api_key: String::new(),
                                    });
                                })
                                .build(k),
                        ),
                );
            gate_rows.push(key_row);
        }
        GatekeeperBackend::OpenCode => {
            let oc_cid = amb.opencode_connection_id.as_deref().or(snap
                .config
                .brain
                .connection_id
                .as_deref());
            let oc_inv =
                oc_cid.and_then(|cid| snap.inventories.iter().find(|i| i.connection_id == cid));
            let oc_models: &[InventoryModel] = oc_inv.map(|i| i.models.as_slice()).unwrap_or(&[]);

            let srv_opts: Vec<SelectOption> = snap
                .config
                .connections
                .iter()
                .map(|c| SelectOption::new(&c.id, &c.name).detail(&c.base_url))
                .collect();
            let oc_srv_select = Select::options("gate-oc-server", srv_opts)
                .label("Gatekeeper OpenCode server")
                .appearance(SelectAppearance::Inline)
                .width(340.0)
                .current(oc_cid)
                .open_state(&state.gate_oc_server_dd, |s: &mut UiState| {
                    &mut s.gate_oc_server_dd
                })
                .on_choose(|s: &mut UiState, id, _| {
                    let mut next = s.snapshot.config.clone();
                    if next
                        .ambient
                        .opencode_connection_id
                        .as_deref()
                        .or(next.brain.connection_id.as_deref())
                        != Some(id)
                    {
                        next.ambient.opencode_model = None;
                    }
                    next.ambient.opencode_connection_id = Some(id.to_owned());
                    s.send(ControlRequest::UpdateConfig { config: next });
                })
                .build(k, overlays);

            let oc_model_combo = model_combobox(
                state,
                "gate-oc-model",
                "Gatekeeper OpenCode model",
                amb.opencode_model.as_ref(),
                oc_models,
                &state.gate_oc_model_dd,
                |s: &mut UiState| {
                    if !s.gate_oc_model_dd.is_open() {
                        let cid = s
                            .snapshot
                            .config
                            .ambient
                            .opencode_connection_id
                            .clone()
                            .or_else(|| s.snapshot.config.brain.connection_id.clone());
                        s.load_missing_models(cid);
                    }
                    &mut s.gate_oc_model_dd
                },
                |s: &mut UiState, id, _| {
                    let mut next = s.snapshot.config.clone();
                    next.ambient.opencode_model = parse_model_choice(id, None);
                    s.send(ControlRequest::UpdateConfig { config: next });
                },
                k,
                overlays,
            );

            gate_rows.push(setting_row(
                "OpenCode server",
                "Gatekeeper checks speech on this server without creating chat sessions.",
                oc_srv_select,
                k,
            ));
            let model_hint = match &amb.opencode_model {
                Some(model) if !oc_models.is_empty() && !oc_models.iter().any(|m| m.key() == model.key()) =>
                    format!("{} isn't listed on this server. Choose an available model and test it.", model.key()),
                Some(_) => "Checks speech independently of the Brain model.".to_string(),
                None => format!("Follows the Brain model: {}.", snap.config.brain.model.as_ref()
                    .map(ModelRef::display).unwrap_or_else(|| "server default".into())),
            };
            gate_rows.push(setting_row(
                "Gatekeeper model",
                &model_hint,
                oc_model_combo,
                k,
            ));
            gate_rows.push(setting_row(
                "Reasoning effort",
                "Only levels reported by this provider are available.",
                effort_select(
                    "gate-effort",
                    "Gatekeeper effort",
                    amb.opencode_model.as_ref(),
                    oc_models,
                    &state.panel.gate_effort,
                    |s| &mut s.panel.gate_effort,
                    |s, id, _| {
                        let mut config = s.snapshot.config.clone();
                        if let Some(m) = &mut config.ambient.opencode_model {
                            m.variant = (id != NONE_ID).then(|| id.into());
                        }
                        s.send(ControlRequest::UpdateConfig { config });
                    },
                    k,
                    overlays,
                ),
                k,
            ));
            gate_rows.push(setting_row(
                "Verify connection",
                "Run a single test classification through OpenCode.",
                Button::new("Test Gatekeeper")
                    .variant(ButtonVariant::Contrast)
                    .on_press(|s: &mut UiState| s.send(ControlRequest::TestGatekeeper))
                    .build(k),
                k,
            ));
        }
        GatekeeperBackend::HeuristicsOnly => {
            gate_rows.push(setting_row(
                "Offline rules",
                "Uses wake-phrase mentions, active conversation follow-ups, and direct question prefixes with 0 ms latency.",
                Button::new("Test Gatekeeper")
                    .variant(ButtonVariant::Neutral)
                    .on_press(|s: &mut UiState| s.send(ControlRequest::TestGatekeeper))
                    .build(k),
                k,
            ));
        }
    }

    gate_rows.push(threshold_row);
    if amb.mode.is_ambient() {
        gate_rows.push(buffer_row);
    }
    page = page.child(section_card("Gatekeeper", gate_rows, k));

    page
}
fn privacy_page(state: &UiState, k: &Kit, mut page: El) -> El {
    let snap = &state.snapshot;
    let amb = &snap.config.ambient;
    let spk_ctx_on = amb.capture_speaker_context;
    let cfg_spk_ctx = snap.config.clone();
    let spk_ctx_row = setting_row(
        "Include system audio",
        "Passively transcribes desktop speaker audio into the rolling buffer as read-only [Speaker] context so Kova can follow Discord/media conversations when you pull it in. Only your mic can trigger Kova.",
        Switch::new(spk_ctx_on)
            .label("Include Speaker Context")
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut next = cfg_spk_ctx.clone();
                next.ambient.capture_speaker_context = !spk_ctx_on;
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k),
        k,
    );

    let screen_on = amb.allow_screen_capture;
    let cfg_screen = snap.config.clone();
    let screen_row = setting_row(
        "Screen access",
        "Allow a screenshot when you explicitly request it or attach the screen in Chat.",
        Switch::new(screen_on)
            .label("Screen Capture")
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut next = cfg_screen.clone();
                next.ambient.allow_screen_capture = !screen_on;
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k),
        k,
    );

    let clip_on = amb.allow_clipboard_context;
    let cfg_clip = snap.config.clone();
    let clip_row = setting_row(
        "Clipboard access",
        "Allow Kova to attach your clipboard text or copied image when you say \"look at my clipboard\" or \"what I copied\".",
        Switch::new(clip_on)
            .label("Clipboard Context")
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut next = cfg_clip.clone();
                next.ambient.allow_clipboard_context = !clip_on;
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k),
        k,
    );

    page = page.child(section_card(
        "Context access",
        vec![screen_row, clip_row, spk_ctx_row],
        k,
    ));
    privacy_storage(state, k, page)
}
fn advanced_page(state: &UiState, k: &Kit, mut page: El) -> El {
    let snap = &state.snapshot;
    let amb = &snap.config.ambient;
    // Card 4: Training Data (ZSTD-compressed daily Parquet dataset)
    let ds_on = amb.dataset_logging_enabled;
    let cfg_ds_toggle = snap.config.clone();
    let ds_toggle_row = setting_row(
        "Record Gatekeeper Dataset",
        "Permanently save ambient utterances, rolling buffers, voiceprint scores, and Gatekeeper decisions to daily ZSTD-compressed Parquet files for future local model training.",
        Switch::new(ds_on)
            .label("Record Gatekeeper Dataset")
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut next = cfg_ds_toggle.clone();
                next.ambient.dataset_logging_enabled = !ds_on;
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k),
        k,
    );

    let cfg_ds_save = snap.config.clone();
    let cfg_ds_reset = snap.config.clone();
    let ds_dir_row = setting_row(
        "Storage Location",
        "Directory where daily gatekeeper-YYYY-MM-DD.parquet files are stored.",
        row()
            .gap(6.0)
            .center_y()
            .child(
                TextInput::new(&state.dataset_dir)
                    .placeholder("~/.local/share/kova/datasets")
                    .on_edit(|s: &mut UiState| &mut s.dataset_dir)
                    .build(k)
                    .w(260.0),
            )
            .child(
                Button::new("Save")
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut UiState| {
                        let raw = s.dataset_dir.text.trim().to_string();
                        if raw.is_empty() {
                            return;
                        }
                        let mut next = cfg_ds_save.clone();
                        next.ambient.dataset_dir = PathBuf::from(raw);
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            )
            .child(
                Button::new("Reset")
                    .variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut UiState| {
                        let def = KovaPaths::resolve().default_dataset_dir();
                        s.dataset_dir = TextEdit::new(def.to_string_lossy());
                        let mut next = cfg_ds_reset.clone();
                        next.ambient.dataset_dir = def;
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
            ),
        k,
    );

    let ds = &snap.dataset_stats;
    let size_label = if ds.total_bytes >= 1_048_576 {
        format!("{:.2} MB", ds.total_bytes as f64 / 1_048_576.0)
    } else if ds.total_bytes >= 1024 {
        format!("{:.1} KB", ds.total_bytes as f64 / 1024.0)
    } else {
        format!("{} B", ds.total_bytes)
    };
    let ds_summary = if ds.buffered_rows > 0 {
        format!(
            "{} parquet file{} · {} saved rows (+{} buffered) · {size_label}",
            ds.files,
            if ds.files == 1 { "" } else { "s" },
            ds.total_rows,
            ds.buffered_rows
        )
    } else {
        format!(
            "{} parquet file{} · {} saved rows · {size_label}",
            ds.files,
            if ds.files == 1 { "" } else { "s" },
            ds.total_rows
        )
    };
    let mut ds_rows = vec![
        ds_toggle_row,
        ds_dir_row,
        setting_row(
            "Stored Dataset",
            &ds_summary,
            Button::new("Save pending data")
                .variant(ButtonVariant::Neutral)
                .disabled(ds.buffered_rows == 0)
                .on_press(|s: &mut UiState| s.send(ControlRequest::FlushDataset))
                .build(k),
            k,
        ),
    ];
    if let Some(ref err) = ds.last_error {
        ds_rows.push(
            text(format!("Dataset write error: {err}"))
                .font(k.ty.caption())
                .color(k.c.danger.fg)
                .wrap(),
        );
    }
    page = page.child(section_card("Training data", ds_rows, k));

    advanced_controls(state, k, page)
}
fn diagnostics_page(state: &UiState, k: &Kit, mut page: El) -> El {
    let snap = &state.snapshot;
    let amb = &snap.config.ambient;
    page = diagnostics(state, k, page);
    let ctx_secs = amb.context_window_secs;
    let ctx_label = if ctx_secs % 60 == 0 {
        format!("{} min", ctx_secs / 60)
    } else {
        format!("{}m {}s", ctx_secs / 60, ctx_secs % 60)
    };

    let buf_status = format!(
        "Rolling buffer: {} segment{} ({ctx_label}) · only mentioned or follow-up turns call the Gatekeeper.",
        snap.ambient_buffer_count,
        if snap.ambient_buffer_count == 1 {
            ""
        } else {
            "s"
        }
    );
    let mut monitor_rows = vec![
        row()
            .w_full()
            .justify_between()
            .center_y()
            .child(text(buf_status).font(k.ty.caption()).color(k.c.text_muted))
            .child(
                Button::new("Clear Log")
                    .variant(ButtonVariant::Ghost)
                    .disabled(snap.ambient_events.is_empty())
                    .on_press(|s: &mut UiState| s.send(ControlRequest::ClearAmbientLog))
                    .build(k),
            ),
    ];

    if snap.ambient_events.is_empty() {
        monitor_rows.push(
            text("No utterances yet. Switch to Assistant Mode and talk normally to see gatekeeper decisions here.")
                .font(k.ty.caption())
                .color(k.c.text_faint)
                .wrap(),
        );
    } else {
        for ev in snap.ambient_events.iter().rev().take(12) {
            let (badge_label, badge_v) = match ev.decision {
                AmbientDecisionKind::Respond if ev.forwarded => {
                    ("Responded", BadgeVariant::Success)
                }
                AmbientDecisionKind::Respond => ("Shadow Hit", BadgeVariant::Accent),
                AmbientDecisionKind::Dismiss => ("Dismiss", BadgeVariant::Subtle),
                AmbientDecisionKind::Wait => ("Waiting", BadgeVariant::Subtle),
                AmbientDecisionKind::Ignore => ("Ignored", BadgeVariant::Neutral),
                AmbientDecisionKind::Filtered => ("Filtered", BadgeVariant::Warning),
            };
            let mut meta = format!(
                "{:.0}% · {} ms · {}",
                ev.confidence * 100.0,
                ev.latency_ms,
                ev.reason
            );
            if let Some(sc) = ev.speaker_score {
                meta.push_str(&format!(" · voice {:.2}", sc));
            }
            let mut body_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
                text(format!("Heard: {}", ev.transcript))
                    .font(k.ty.ui_compact)
                    .color(k.c.text_base)
                    .wrap(),
            );
            if let Some(ref extracted) = ev.extracted_request {
                let mode = match (ev.transcript_mode, ev.cleaned_request.as_ref()) {
                    (TranscriptMode::Cleaned, None) => "Cleaned → Verbatim fallback",
                    (mode, _) => mode.label(),
                };
                meta = format!("{mode} · {meta}");
                if extracted != ev.transcript.trim() && ev.cleaned_request.is_some() {
                    body_col = body_col.child(hint(&format!("Selected: {extracted}"), k));
                }
                let label = if ev.forwarded { "Brain" } else { "Preview" };
                let result = ev.cleaned_request.as_ref().unwrap_or(extracted);
                body_col = body_col.child(
                    text(format!("{label}: {result}"))
                        .font(k.ty.caption())
                        .color(k.c.info.fg)
                        .wrap(),
                );
            }
            body_col = body_col.child(text(meta).font(k.ty.caption()).color(k.c.text_faint).wrap());
            monitor_rows.push(
                row()
                    .w_full()
                    .gap(10.0)
                    .center_y()
                    .child(Badge::new(badge_label).variant(badge_v).build(k))
                    .child(body_col),
            );
        }
    }

    page = page.child(section_card("Listening activity", monitor_rows, k));

    page
}

// ---------------------------------------------------------------------------
// 6. Vocabulary
// ---------------------------------------------------------------------------

fn vocabulary_page(state: &UiState, k: &Kit, mut page: El) -> El {
    let snap = &state.snapshot;
    page = page.child(page_header(
        "Vocabulary",
        "Teach Kova names, projects, and words it mishears (for example: Kova ← covid, cova).",
        k,
    ));

    page = vocabulary_tools(state, k, page);
    let add_form = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            TextInput::new(&state.vocab_term)
                .placeholder("Correct word (e.g. Kova)")
                .on_edit(|s: &mut UiState| &mut s.vocab_term)
                .build(k)
                .w(180.0),
        )
        .child(
            TextInput::new(&state.vocab_sounds_like)
                .placeholder("Sounds like (comma-separated, e.g. covid, cova)")
                .on_edit(|s: &mut UiState| &mut s.vocab_sounds_like)
                .build(k)
                .grow(1.0),
        )
        .child(
            Button::new(if state.panel.library.editing.is_some() {
                "Save"
            } else {
                "Add"
            })
            .variant(ButtonVariant::Contrast)
            .on_press(|s: &mut UiState| {
                let term = s.vocab_term.text.trim().to_string();
                if term.is_empty() {
                    return;
                }
                let sounds_like: Vec<String> = s
                    .vocab_sounds_like
                    .text
                    .split(',')
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect();
                let mut next = s.snapshot.config.clone();
                if let Some(old) = s.panel.library.editing.take() {
                    next.vocabulary.retain(|v| v.term != old);
                }
                library::merge(&mut next.vocabulary, VocabEntry { term, sounds_like }, true);
                s.vocab_term = TextEdit::new("");
                s.vocab_sounds_like = TextEdit::new("");
                s.send(ControlRequest::UpdateConfig { config: next });
            })
            .build(k),
        );

    let mut form = vec![add_form];
    if state.panel.library.editing.is_some() {
        form.push(
            Button::new("Cancel edit")
                .on_press(|s: &mut UiState| {
                    s.panel.library.editing = None;
                    s.vocab_term = TextEdit::new("");
                    s.vocab_sounds_like = TextEdit::new("");
                })
                .build(k),
        );
    }
    page = page.child(section_card(
        if state.panel.library.editing.is_some() {
            "Edit correction"
        } else {
            "Add correction"
        },
        form,
        k,
    ));

    let mut rows = Vec::new();
    if snap.config.vocabulary.is_empty() {
        rows.push(
            text("No vocabulary entries yet.")
                .font(k.ty.caption())
                .color(k.c.text_muted),
        );
    } else {
        for entry in &snap.config.vocabulary {
            if !format!("{} {}", entry.term, entry.sounds_like.join(" "))
                .to_lowercase()
                .contains(&state.panel.library.filter.text.to_lowercase())
            {
                continue;
            }
            let selected = state.panel.library.selected.contains(&entry.term);
            let edit = entry.clone();
            let term = entry.term.clone();
            let sub = if entry.sounds_like.is_empty() {
                "Exact capitalization only".to_string()
            } else {
                format!("Sounds like: {}", entry.sounds_like.join(", "))
            };
            rows.push(setting_row(
                &entry.term,
                &sub,
                row()
                    .gap(6.)
                    .child(
                        Button::new("Edit")
                            .on_press(move |s: &mut UiState, tx: &mut Tx| {
                                s.panel.library.editing = Some(edit.term.clone());
                                s.vocab_term = TextEdit::new(&edit.term);
                                s.vocab_sounds_like = TextEdit::new(edit.sounds_like.join(", "));
                                tx.scroll_to_instant("detail-scroll", 0., 0.);
                            })
                            .build(k),
                    )
                    .child(
                        Button::new(if selected { "Selected" } else { "Select" })
                            .on_press(move |s: &mut UiState| {
                                if !s.panel.library.selected.remove(&term) {
                                    s.panel.library.selected.insert(term.clone());
                                }
                            })
                            .build(k),
                    ),
                k,
            ));
        }
    }
    page = page.child(section_card("Saved terms", rows, k));

    page
}

// ---------------------------------------------------------------------------
// 6. General
// ---------------------------------------------------------------------------

fn preferences_page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, mut page: El) -> El {
    let snap = &state.snapshot;
    let autostart = snap.config.autostart;

    let chat_width = snap.config.chat_width;
    let width_opts = vec![
        SelectOption::new(ChatWidth::Compact.as_str(), ChatWidth::Compact.label()),
        SelectOption::new(ChatWidth::Normal.as_str(), ChatWidth::Normal.label()),
        SelectOption::new(ChatWidth::Wide.as_str(), ChatWidth::Wide.label()),
        SelectOption::new(ChatWidth::Full.as_str(), ChatWidth::Full.label()),
    ];
    let width_select = Select::options("general-chat-width", width_opts)
        .label("Chat width")
        .appearance(SelectAppearance::Inline)
        .width(240.0)
        .menu_min_width(240.0)
        .current(Some(chat_width.as_str()))
        .open_state(&state.general_chat_width_dd, |s: &mut UiState| {
            &mut s.general_chat_width_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(w) = ChatWidth::parse(id) {
                let mut next = s.snapshot.config.clone();
                next.chat_width = w;
                s.send(ControlRequest::UpdateConfig { config: next });
            }
        })
        .build(k, overlays);

    let show_tools = snap.config.show_tool_summary;
    let cfg_tools = snap.config.clone();
    page = page.child(section_card(
        "Chat & appearance",
        vec![
            setting_row(
                "Content width",
                "Set the maximum width of messages in Chat.",
                width_select,
                k,
            ),
            setting_row(
                "Show tool summary",
                "Show a compact text-only badge of tools used (e.g. \"Used 3 · Web Search, Shell\") in Kova Chat reply headers. Never spoken aloud.",
                Switch::new(show_tools)
                    .label("Show tool summary")
                    .hide_label()
                    .on_toggle(move |s: &mut UiState| {
                        let mut next = cfg_tools.clone();
                        next.show_tool_summary = !show_tools;
                        s.send(ControlRequest::UpdateConfig { config: next });
                    })
                    .build(k),
                k,
            ),
        ],
        k,
    ));

    page = page.child(section_card(
        "Background service",
        vec![
            setting_row(
                "Start at login",
                "Launch the Kova background service automatically when your desktop starts.",
                Switch::new(autostart)
                    .label("Start at login")
                    .hide_label()
                    .on_toggle(move |s: &mut UiState| {
                        s.send(ControlRequest::SetAutostart {
                            enabled: !autostart,
                        });
                    })
                    .build(k),
                k,
            ),
            setting_row(
                "Control panel window",
                "Closing this window keeps Kova listening in the background tray.",
                Badge::new("Background")
                    .variant(BadgeVariant::Subtle)
                    .build(k),
                k,
            ),
        ],
        k,
    ));

    general_controls(state, k, page)
}

// ---------------------------------------------------------------------------
// Shared Dropdown & Kit Primitives
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn model_combobox(
    ui: &UiState,
    key: &'static str,
    label: &'static str,
    current: Option<&ModelRef>,
    models: &[InventoryModel],
    state: &ComboboxState,
    access: fn(&mut UiState) -> &mut ComboboxState,
    on_choose: fn(&mut UiState, &str, &mut Tx),
    k: &Kit,
    overlays: &mut Vec<El>,
) -> El {
    let mut opts = Vec::with_capacity(models.len() + 1);
    let default_label = if key == "gate-oc-model" { "Use Brain model" } else { "Server default" };
    opts.push(ComboboxOption::new(NONE_ID, default_label));
    let prefs = &ui.snapshot.config.panel;
    let mut sorted = models.iter().collect::<Vec<_>>();
    sorted.sort_by_cached_key(|m| {
        (
            prefs
                .recent_models
                .iter()
                .position(|id| id == &m.key())
                .unwrap_or(usize::MAX),
            !prefs.favorites.contains(&m.key()),
            m.provider_id.clone(),
            m.name.clone(),
        )
    });
    for m in sorted {
        let mut opt = ComboboxOption::new(m.key(), &m.name);
        let mut parts = vec![m.provider_id.clone()];
        if prefs.recent_models.contains(&m.key()) {
            parts.push("Recent".into());
        }
        if prefs.favorites.contains(&m.key()) {
            parts.push("★".into());
        }
        if let Some(v) = m.effective_input_limit() {
            parts.push(format!("{}k input", v / 1000));
        }
        if !m.variants.is_empty() {
            parts.push(m.variants.join(" / "));
        }
        opt.detail = parts.join(" · ");
        opts.push(opt);
    }
    let current_id = current.map(ModelRef::key).unwrap_or_else(|| NONE_ID.into());
    let current_label = current.map(|m| {
        models
            .iter()
            .find(|im| im.provider_id == m.provider_id && im.model_id == m.model_id)
            .map(|im| im.name.clone())
            .unwrap_or_else(|| m.key())
    });

    let picker = Combobox::new(key, state, &opts, access)
        .label(label)
        .current(Some(&current_id))
        .current_label(current_label.as_deref())
        .placeholder(default_label)
        .search_placeholder("Search all models…")
        .width(340.0)
        .menu_min_width(440.0)
        .placement(Placement::BottomEnd)
        .on_choose(on_choose)
        .build(k, overlays);
    let favorite = prefs.favorites.contains(&current_id);
    row().center_y().gap(4.).child(picker).child(
        Button::new(if favorite { "★" } else { "☆" })
            .variant(ButtonVariant::Ghost)
            .disabled(current.is_none())
            .on_press(move |s: &mut UiState| {
                let mut config = s.snapshot.config.clone();
                config.panel.favorites.retain(|x| x != &current_id);
                if !favorite {
                    config.panel.favorites.push(current_id.clone());
                }
                s.send(ControlRequest::UpdateConfig { config });
            })
            .build(k)
            .help("Toggle favorite model"),
    )
}

#[allow(clippy::too_many_arguments)]
fn effort_select(
    key: &'static str,
    label: &'static str,
    current_model: Option<&ModelRef>,
    models: &[InventoryModel],
    state: &SelectState,
    access: fn(&mut UiState) -> &mut SelectState,
    on_choose: fn(&mut UiState, &str, &mut Tx),
    k: &Kit,
    overlays: &mut Vec<El>,
) -> El {
    let model_variants: Vec<String> = current_model
        .and_then(|cm| {
            models
                .iter()
                .find(|im| im.provider_id == cm.provider_id && im.model_id == cm.model_id)
                .map(|im| im.variants.clone())
        })
        .unwrap_or_default();

    let mut opts = Vec::with_capacity(model_variants.len() + 1);
    opts.push(SelectOption::new(NONE_ID, "Default"));
    for v in &model_variants {
        opts.push(SelectOption::new(v, capitalize(v)));
    }

    let current_effort = current_model
        .and_then(|m| m.variant.as_deref())
        .filter(|v| model_variants.iter().any(|m| m == v))
        .unwrap_or(NONE_ID);

    Select::options(key, opts)
        .label(label)
        .appearance(SelectAppearance::Inline)
        .width(340.0)
        .disabled(model_variants.is_empty())
        .current(Some(current_effort))
        .open_state(state, access)
        .on_choose(on_choose)
        .build(k, overlays)
}

fn parse_model_choice(id: &str, variant: Option<String>) -> Option<ModelRef> {
    if id == NONE_ID {
        return None;
    }
    let (provider_id, model_id) = id.split_once('/')?;
    Some(ModelRef {
        provider_id: provider_id.to_owned(),
        model_id: model_id.to_owned(),
        variant,
    })
}

fn page_header(_title: &str, subtitle: &str, k: &Kit) -> El {
    hint(subtitle, k)
}

// Scope the search decoration to the current detail pane, including nested settings.
thread_local! {static HIGHLIGHT:std::cell::RefCell<Option<String>>=const {std::cell::RefCell::new(None)};}
fn setting_element(node: El, title: &str, k: &Kit) -> El {
    let key = format!("setting-{title}");
    let active = HIGHLIGHT.with_borrow(|current| current.as_ref() == Some(&key));
    let node = node.key(key);
    if active {
        node.radius(k.radius.md)
            .border(2., k.c.icon_accent)
            .fill(k.c.icon_accent.alpha(0.1))
    } else {
        node
    }
}
fn section_card(title: &str, rows: Vec<El>, k: &Kit) -> El {
    let mut card = col()
        .w_full()
        .px(16.)
        .radius(9.)
        .fill(k.c.bg_base)
        .border(1., k.c.border_muted);
    for (i, item) in rows.into_iter().enumerate() {
        if i > 0 {
            card = card.child(Divider::horizontal().build(k));
        }
        card = card.child(col().w_full().py(10.).child(item));
    }
    if title.is_empty() {
        return card;
    }
    setting_element(col(), title, k)
        .w_full()
        .gap(7.)
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_muted))
        .child(card)
}
fn setting_row(title: &str, description: &str, control: El, k: &Kit) -> El {
    let mut labels = col()
        .grow(1.)
        .min_w(0.)
        .gap(2.)
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base).wrap());
    if !description.is_empty() {
        labels = labels.child(hint(description, k));
    }
    let mut result = setting_element(row(), title, k)
        .w_full()
        .min_h(if description.is_empty() { 28. } else { 40. })
        .center_y()
        .gap(12.);
    if let Some(glyph) = setting_icon(title) {
        result = result.child(rune::icon(glyph, 16.).color(k.c.icon_base));
    }
    result.child(labels).child(control)
}

pub(crate) fn live_message_row(draft: &str, k: &Kit) -> El {
    col().key("live-message").w_full().min_w(0.).items_end().gap(3.)
        .child(text("You · Listening").font(k.ty.caption()).color(k.c.text_muted))
        .child(text(draft).font(k.ty.ui).color(k.c.text_base).wrap())
}

pub(crate) fn status_dot(color: rune::Color, size: f32) -> El {
    el().size(size, size).radius(size * 0.5).fill(color)
}

pub(crate) fn phase_hex(phase: VoicePhase) -> &'static str {
    match phase {
        VoicePhase::Idle | VoicePhase::Paused => "#929aa9",
        VoicePhase::Listening | VoicePhase::Capturing => "#37def6",
        VoicePhase::Thinking => "#b28aff",
        VoicePhase::Speaking => "#48df97",
        VoicePhase::Muted => "#bc5866",
        VoicePhase::Error => "#f7b84c",
    }
}
pub(crate) fn phase_color(phase: VoicePhase, k: &Kit) -> rune::Color {
    rune::hex(phase_hex(phase)).unwrap_or(k.c.icon_accent)
}

fn project_name(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 2 {
        path.to_string()
    } else {
        format!("…/{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

fn human_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = MB * 1024.0;
    if bytes as f64 >= GB {
        format!("{:.2} GB", bytes as f64 / GB)
    } else {
        format!("{:.1} MB", bytes as f64 / MB)
    }
}

fn preview_state(page: NavPage) -> UiState {
    use kova_core::{
        ActiveWorker, ConnectionInventory, InventoryAgent, InventoryProject, InventorySession,
        PendingApproval, RecentTurn, ServerConnection, SubsystemHealth,
    };
    let mut s = UiState::default();
    s.page = page;
    s.connected_to_daemon = true;
    s.snapshot.phase = VoicePhase::Listening;
    s.snapshot.listening = true;
    s.snapshot.models_loaded = true;
    s.snapshot.brain_project_ready = true;
    s.snapshot.monitors = vec!["DP-2".into(), "HDMI-A-1".into()];
    s.snapshot.config.overlay.enabled = true;
    s.snapshot.config.overlay.toggle_hotkey = Some("ctrl+alt+k".into());
    s.panel.system.sync(&s.snapshot);
    s.snapshot.health.voice = SubsystemHealth::ready("Voice models ready");
    s.snapshot.health.tts = SubsystemHealth::ready("Orpheus 3B ready");
    s.snapshot.health.brain = SubsystemHealth::ready("Connected to Desktop");
    s.snapshot.health.mcp = SubsystemHealth::ready("http://127.0.0.1:4197/mcp");
    s.snapshot.config.connections = vec![
        ServerConnection {
            id: "desktop".into(),
            name: "Desktop".into(),
            base_url: "http://127.0.0.1:4096".into(),
        },
        ServerConnection {
            id: "homelab".into(),
            name: "Homelab".into(),
            base_url: "http://server.example:4096".into(),
        },
    ];
    s.snapshot.config.brain.connection_id = Some("desktop".into());
    s.snapshot.config.brain.session_id = Some("ses_kova_main".into());
    s.snapshot.config.brain.model = Some(ModelRef {
        provider_id: "anthropic".into(),
        model_id: "claude-sonnet-4".into(),
        variant: Some("high".into()),
    });
    s.snapshot.config.target = ActiveTarget {
        connection_id: Some("desktop".into()),
        project_dir: Some("/example/project".into()),
        session_policy: SessionReusePolicy::NewPerTask,
        session_id: None,
        agent: Some("build".into()),
        model: Some(ModelRef {
            provider_id: "openai".into(),
            model_id: "gpt-5".into(),
            variant: Some("medium".into()),
        }),
    };
    s.snapshot.inventories = vec![
        ConnectionInventory {
            connection_id: "desktop".into(),
            connected: true,
            last_error: None,
            projects: vec![InventoryProject {
                id: "p1".into(),
                path: "/example/project".into(),
            }],
            sessions: vec![InventorySession {
                id: "ses_prev_1".into(),
                title: "Refactor PipeWire playback".into(),
                parent_id: None,
                outcome: Some("succeeded".into()),
            }],
            agents: vec![
                InventoryAgent {
                    name: "build".into(),
                    description: Some("Default coding agent".into()),
                },
                InventoryAgent {
                    name: "plan".into(),
                    description: Some("Read-only architecture planner".into()),
                },
            ],
            models: vec![
                InventoryModel {
                    provider_id: "anthropic".into(),
                    model_id: "claude-sonnet-4".into(),
                    name: "Claude Sonnet 4".into(),
                    variants: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
                    context_limit: Some(200_000),
                    input_limit: Some(180_000),
                },
                InventoryModel {
                    provider_id: "openai".into(),
                    model_id: "gpt-5".into(),
                    name: "GPT-5".into(),
                    variants: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                    context_limit: Some(262_144),
                    input_limit: Some(245_760),
                },
            ],
        },
        ConnectionInventory {
            connection_id: "homelab".into(),
            connected: true,
            last_error: None,
            projects: vec![InventoryProject {
                id: "p2".into(),
                path: "/srv/proxy".into(),
            }],
            sessions: vec![],
            agents: vec![],
            models: vec![],
        },
    ];
    s.snapshot.workers = vec![ActiveWorker {
        connection_id: "desktop".into(),
        session_id: "ses_w1".into(),
        model: "GPT-5".into(),
        elapsed_secs: 12,
        progress: Some("Checking workspace tests".into()),
        project_dir: "/example/project".into(),
        title: "Run workspace build".into(),
        status: WorkerStatus::Running,
        active_children: 0,
    }];
    s.snapshot.approvals = vec![PendingApproval {
        id: "perm_1".into(),
        connection_id: "desktop".into(),
        session_id: "ses_w1".into(),
        kind: kova_core::ApprovalKind::Permission,
        title: "Permission: bash".into(),
        detail: "bash: git push origin main --force".into(),
        destructive_reason: Some("force git push".into()),
        field_keys: vec![],
    }];
    s.snapshot.config.ambient.mode = ListeningMode::AmbientLive;
    s.snapshot.config.ambient.openai_base_url = "http://localhost:8000/v1".into();
    s.snapshot.config.ambient.openai_model = "local-35b".into();
    s.gate_base_url = TextEdit::new(&s.snapshot.config.ambient.openai_base_url);
    s.gate_model_custom = TextEdit::new(&s.snapshot.config.ambient.openai_model);
    s.snapshot.gatekeeper_models = vec!["local-35b".into(), "local-8b".into()];
    s.snapshot.speaker_enrolled = true;
    s.snapshot.speaker_samples = 1;
    s.snapshot.models = kova_core::models::MODEL_CATALOG
        .iter()
        .map(|spec| {
            let installed = matches!(
                spec.id,
                "kws" | "silero_vad" | "parakeet_stt" | "orpheus" | "snac"
            );
            kova_core::ModelAssetStatus {
                id: spec.id.into(),
                label: spec.label.into(),
                description: spec.description.into(),
                category: spec.category,
                path: spec.rel_path.into(),
                installed,
                size_bytes: installed.then_some(spec.expected_bytes),
                expected_bytes: spec.expected_bytes,
            }
        })
        .collect();
    s.snapshot.ambient_events = vec![
        kova_core::AmbientEvent {
            transcript_mode: TranscriptMode::Verbatim,
            cleaned_request: None,
            timestamp_ms: 1,
            transcript: "Wait why is that auth middleware returning 401...".into(),
            extracted_request: None,
            decision: AmbientDecisionKind::Ignore,
            confidence: 0.14,
            latency_ms: 38,
            reason: "Thinking out loud / self-talk".into(),
            speaker_score: Some(0.82),
            forwarded: false,
        },
        kova_core::AmbientEvent {
            timestamp_ms: 2,
            transcript_mode: TranscriptMode::Cleaned,
            transcript: "Hey Kova, um, can you have an agent check why the auth tests are failing?"
                .into(),
            extracted_request: Some(
                "Hey Kova, um, can you have an agent check why the auth tests are failing?".into(),
            ),
            cleaned_request: Some(
                "Can you have an agent check why the auth tests are failing?".into(),
            ),
            decision: AmbientDecisionKind::Respond,
            confidence: 0.94,
            latency_ms: 41,
            reason: "Direct coding task request".into(),
            speaker_score: Some(0.86),
            forwarded: false,
        },
    ];
    s.snapshot.recent_turns = vec![
        RecentTurn {
            timestamp_ms: 1,
            role: TurnRole::User,
            text: "Hey Kova, check on the Kova project tests.".into(),
        },
        RecentTurn {
            timestamp_ms: 2,
            role: TurnRole::Assistant,
            text: "On it — I've launched a worker on Kova and will let you know when it finishes."
                .into(),
        },
    ];
    s.snapshot.chat = vec![
        ChatEntry {
            id: "preview-1".into(),
            timestamp_ms: 1,
            role: TurnRole::User,
            title: None,
            markdown: "Show me how Kova's voice & screen pipeline connects and a quick Rust snippet.".into(),
            attachments: vec![],
            tools_used: vec![],
            spoken: false,
        },
        ChatEntry {
            id: "preview-2".into(),
            timestamp_ms: 2,
            role: TurnRole::Assistant,
            title: Some("Kova Voice + Visual Pipeline".into()),
            markdown: "Here is the current flow and a small config example:\n\n```mermaid\nflowchart LR\n  Mic[PipeWire Mic] --> Gate[Gatekeeper]\n  Screen[Cursor Monitor] --> Brain[OpenCode Brain]\n  Clip[Clipboard] --> Brain\n  Gate --> Brain\n  Brain --> Speak[Orpheus TTS]\n  Brain --> Chat[Kova Chat]\n```\n\n```rust\nlet mode = OutputMode::ChatOnly;\n```\n\n| Capability | Status |\n| --- | --- |\n| Cursor Monitor Capture | Enabled |\n| Clipboard (Text + Image) | Enabled |\n| Native Markdown & Mermaid | Enabled |".into(),
            attachments: vec![],
            tools_used: vec![
                "read".into(),
                "grep".into(),
                "grep".into(),
                "bash".into(),
                "websearch".into(),
            ],
            spoken: false,
        },
    ];
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_never_move_settings_setup_or_chat() {
        for (page, wizard, compact, key) in [
            (NavPage::Dictation, None, false, "dictation-mode-trigger"),
            (NavPage::System, None, false, "audio-mic-trigger"),
            (NavPage::General, Some(0), false, "setup-Next"),
            (NavPage::Chat, None, false, "chat-composer"),
            (NavPage::Chat, None, true, "chat-composer"),
        ] {
            let mut state = preview_state(page);
            state.panel.wizard = wizard;
            state.compact_chat = compact;
            let width = if compact { 440. } else { 890. };
            let mut rt = rune::Runtime::new(state, view, (width, 530.), rune::Env::new(compact, 1.));
            rt.frame(0.);
            rt.frame(0.1);
            let before = rt.find(key).expect(key);
            let diagnostic = "Save failed. ".repeat(200);
            let notices = [Some(("Settings saved", false)), Some((diagnostic.as_str(), true)), None];
            for (i, notice) in notices.into_iter().enumerate() {
                rt.update(move |s, _| s.notice = notice.map(|(msg, err)| (msg.into(), err)));
                rt.frame(i as f64 + 1.);
                rt.frame(i as f64 + 1.6);
                assert_eq!(rt.find(key), Some(before), "{key}");
                assert_eq!(rt.find("app-notice").is_some(), notice.is_some(), "{key}");
                if i == 1 {
                    let (x, y) = rt.find("close").unwrap();
                    assert!(y > 0. && y < 530.);
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    rt.frame(2.7);
                    assert!(rt.state.notice.is_none());
                }
            }
        }
    }

    #[test]
    fn chat_diagrams_fit_the_visible_feed() {
        for (width, compact) in [(440., true), (890., false)] {
            let mut state = preview_state(NavPage::Chat);
            state.compact_chat = compact;
            let mut rt = rune::Runtime::new(state, view, (width, 680.), rune::Env::new(false, 1.));
            rt.frame(0.);
            rt.frame(0.016);
            let elements = rt.elements();
            let rect = |key: &str| {
                elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap()
                    .rect
            };
            let feed = rect("chat-feed");
            let diagram = rect("diagram");
            assert!(diagram[0] >= feed[0] && diagram[0] + diagram[2] <= feed[0] + feed[2] + 1.);
        }
    }

    #[test]
    fn memory_editor_and_history_work_in_both_themes() {
        for dark in [false,true] {
            let mut state=preview_state(NavPage::Memory);
            let (tx,rx)=std_mpsc::channel();
            state.cmd_tx=Some(tx);
            state.memory.receive(Default::default());
            let mut rt=rune::Runtime::new(state,view,(920.,760.),rune::Env::new(dark,1.));
            rt.frame(0.);
            assert!(rt.find("memory-save").is_some());
            let (x,y)=rt.find("memory-history").unwrap();
            rt.pointer_down(x,y);
            rt.pointer_up(x,y);
            rt.frame(0.1);
            assert!(matches!(rx.try_recv(),Ok((ControlRequest::Memory {action:kova_core::memory::MemoryAction::History{..}},_))));
            assert!(rt.find("memory-save").is_none());
        }
    }

    #[test]
    fn model_picker_uses_cached_models_and_accepts_late_inventory_on_first_open() {
        for cached in [true, false] {
            let mut state = preview_state(NavPage::Brain);
            let (tx, rx) = std_mpsc::channel();
            state.cmd_tx = Some(tx);
            let snapshot = state.snapshot.clone();
            let key = snapshot.inventories[0].models[0].key();
            if !cached {
                state.snapshot.inventories[0].models.clear();
            }
            let mut rt = rune::Runtime::new(state, view, (980., 760.), rune::Env::new(true, 1.));
            rt.frame(0.);
            let (x, y) = rt.find("brain-model-value-trigger").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.);
            if !cached {
                assert!(
                    matches!(rx.try_recv(), Ok((ControlRequest::RefreshInventory { connection_id }, _)) if connection_id == "desktop")
                );
                rt.update(|s, tx| s.apply_snapshot_with_tx(snapshot, tx));
                rt.frame(0.1);
            }
            assert!(rx.try_recv().is_err());
            assert!(rt.state.brain_model_dd.is_open());
            rt.frame(0.2);
            assert!(
                rt.find(&format!("brain-model-option-{key}")).is_some(),
                "cached={cached}"
            );
        }
    }

    #[test]
    fn nested_settings_return_to_the_page_that_opened_them() {
        for (from, to) in [
            (NavPage::General, NavPage::Brain),
            (NavPage::OpenCode, NavPage::Brain),
            (NavPage::System, NavPage::Shortcuts),
            (NavPage::General, NavPage::Shortcuts),
            (NavPage::System, NavPage::Models),
            (NavPage::System, NavPage::Updates),
        ] {
            let mut rt = rune::Runtime::new(
                preview_state(from),
                view,
                (980., 760.),
                rune::Env::new(true, 1.),
            );
            rt.frame(0.);
            for (key, expected) in [(format!("open-{to:?}"), to), ("nav-back".into(), from)] {
                let (x, y) = rt.find(&key).expect("settings navigation");
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.);
                assert_eq!(rt.state.page, expected);
            }
        }
    }

    #[test]
    fn setup_separates_device_and_listening_steps() {
        let mut state = preview_state(NavPage::General);
        state.snapshot.config.dictation.mode = kova_core::dictation::Mode::Assistant;
        state.panel.wizard = Some(3);
        let mut rt = rune::Runtime::new(state, view, (890., 530.), rune::Env::new(false, 1.));
        rt.frame(0.);
        assert!(rt.find("setting-Input device").is_some());
        assert!(rt.find("setting-Speaker").is_some());
        assert!(rt.find("setting-Listening mode").is_none());
        let (x, y) = rt.find("setup-Next").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert!(rt.find("setting-Listening mode").is_some());
        assert!(rt.find("setting-Install listening models").is_some());
        assert!(rt.find("setting-Input device").is_none());
    }

    #[test]
    fn chat_only_local_voice_buttons_and_manual_fish_setup() {
        use TtsBackendKind::{FishS2, Kokoro, Orpheus};
        let empty = tempfile::tempdir().unwrap();
        for backend in [Kokoro, Orpheus, FishS2] {
            for dark in [true, false] {
                let mut state = preview_state(NavPage::Voice);
                state.snapshot.config.output_mode = OutputMode::ChatOnly;
                state.snapshot.config.tts.backend = backend;
                state.snapshot.config.tts.models_dir = empty.path().to_owned();
                let (tx, rx) = std_mpsc::channel();
                state.cmd_tx = Some(tx);
                let input = if dark { "" } else { "A custom preview." };
                state.test_speech = TextEdit::new(input);
                let expected = voice_preview::text(&state.snapshot, input);
                let mut rt = rune::Runtime::new(state, view, (960., 4200.), rune::Env::new(dark, 1.0));
                rt.frame(0.);
                for (label, visible) in [
                    ("Manual setup", backend == FishS2),
                    ("Built with Fish Audio", backend == FishS2),
                    ("Built with Llama", backend == Orpheus),
                    ("Model download required", backend != FishS2),
                ] {
                    assert_eq!(rt.find(&format!("setting-{label}")).is_some(), visible, "{label}");
                }
                let (x, y) = rt.find("test-voice").unwrap();
                assert!(rt.find("test-speed").is_some());
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.);
                assert!(matches!(rx.try_recv(), Ok((ControlRequest::SpeakTest { text }, None)) if text == expected));
                assert!(rx.try_recv().is_err());
                assert_eq!(rt.state.snapshot.config.output_mode, OutputMode::ChatOnly);
            }
        }
    }

    #[test]
    fn remote_voice_picker_in_both_themes() {
        for dark in [true, false] {
            let mut state = preview_state(NavPage::Voice);
            let tts = &mut state.snapshot.config.tts;
            tts.backend = TtsBackendKind::RemoteOpenAi;
            tts.remote_voices.insert("voice-2".into(), "Narrator".into());
            let mut rt = rune::Runtime::new(state, view, (960., 660.), rune::Env::new(dark, 1.0));
            rt.frame(0.);
            assert!(rt.find("setting-Remote voice").is_some());
            assert!(rt.find("setting-Add or rename voice").is_some());
        }
    }

    #[test]
    fn headless_nav_and_layout_smoke_dark_and_light() {
        for (dark, size) in [
            (true, (960., 660.)),
            (false, (1120., 760.)),
            (true, (890., 530.)),
        ] {
            let mut rt = rune::Runtime::new(
                preview_state(NavPage::General),
                view,
                size,
                rune::Env::new(dark, 1.0),
            );
            rt.frame(0.0);
            assert!(rt.find("sidebar").is_some());

            for &page in SIDEBAR
                .iter()
                .chain([NavPage::Privacy, NavPage::Chat].iter())
            {
                let (x, y) = rt.find(&page.key()).expect("sidebar destination");
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.);
                assert_eq!(rt.state.page, page);
            }
            // Verify in-place collapse from full Control Panel to Chat-Only and back!
            let (cx, cy) = rt
                .find("sidebar-collapse-to-chat")
                .expect("sidebar collapse button");
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(0.0);
            assert!(rt.state.compact_chat);
            assert!(rt.find("sidebar").is_none());
            assert!(rt.find("chat-composer").is_some());

            let (ex, ey) = rt.find("toggle-sidebar").expect("expand panel button");
            rt.pointer_down(ex, ey);
            rt.pointer_up(ex, ey);
            rt.frame(0.0);
            assert!(!rt.state.compact_chat);
            assert!(rt.find("sidebar").is_some());
            assert_eq!(rt.state.page, NavPage::Chat);
        }
    }

    #[test]
    fn chat_auto_scroll_starts_at_bottom_pauses_on_scroll_up_and_resumes_near_bottom() {
        let mut st = preview_state(NavPage::Chat);
        st.compact_chat = true;
        st.snapshot.chat = (0..18)
            .map(|i| ChatEntry {
                id: format!("m-{i}"),
                timestamp_ms: i as u64,
                role: if i % 2 == 0 {
                    TurnRole::User
                } else {
                    TurnRole::Assistant
                },
                title: None,
                markdown: format!("Message #{i} — testing sticky auto-scroll behavior across many lines.\n\nSecond paragraph for height."),
                attachments: vec![],
                tools_used: vec![],
                spoken: false,
            })
            .collect();

        let mut rt = rune::Runtime::new(st, view, (640.0, 480.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(0.016);
        assert!(rt.state.chat_auto_scroll, "should start pinned at bottom");

        // Scrolling to the top pauses auto-scroll and shows the Jump-to-Latest button.
        rt.update(|_, tx| tx.scroll_to_instant("chat-scroll", 0.0, 0.0));
        rt.frame(0.032);
        rt.frame(0.048);
        assert!(
            !rt.state.chat_auto_scroll,
            "scrolling up away from bottom should disable auto-scroll"
        );
        assert!(rt.find("chat-jump-latest").is_some());

        // Scrolling back to the bottom re-enables auto-scroll automatically.
        rt.update(|_, tx| tx.scroll_to_bottom_instant("chat-scroll"));
        rt.frame(0.064);
        rt.frame(0.080);
        assert!(
            rt.state.chat_auto_scroll,
            "scrolling back to bottom should re-enable auto-scroll"
        );
        assert!(rt.find("chat-jump-latest").is_none());
    }

    #[test]
    fn formats_compact_opencode_style_tool_summary() {
        assert_eq!(
            format_tool_summary(&["kova_speak".into(), "kova_reply".into()]),
            None
        );
        assert_eq!(
            format_tool_summary(&[
                "bash".into(),
                "grep".into(),
                "grep".into(),
                "read".into(),
                "edit".into(),
            ]),
            Some("Used 5 · Shell, Search, Read, Edit".into())
        );
        assert_eq!(
            format_tool_summary(&[
                "websearch".into(),
                "webfetch".into(),
                "bash".into(),
                "read".into(),
                "browser_navigate".into(),
                "kova_capture_screen".into(),
            ]),
            Some("Used 6 · Web Search, Web Fetch, Shell, Read +2".into())
        );
    }
}
