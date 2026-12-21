use super::*;
use kova_core::KovaConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavPage {
    #[default]
    General,
    Assistant,
    System,
    Chat,
    Tasks,
    Dictation,
    Ambient,
    Vocabulary,
    Skills,
    Overlay,
    About,
    Privacy,
    Connections,
    Brain,
    Memory,
    Targets,
    Preferences,
    Updates,
    Appearance,
    Models,
    Shortcuts,
    Diagnostics,
    Advanced,
}
use NavPage::*;
pub const SIDEBAR: &[NavPage] = &[General, Chat, Tasks, Dictation, Ambient, Assistant, System];
impl NavPage {
    pub fn label(self) -> &'static str {
        match self {
            Assistant => "Assistant",
            System => "System",
            Preferences => "Preferences",
            Updates => "Updates",
            Chat => "Chat",
            Tasks => "Tasks",
            Dictation => "Dictation",
            Ambient => "Listening",
            Vocabulary => "Vocabulary",
            Skills => "Skills",
            Overlay => "Overlay",
            About => "About Kova",
            Privacy => "Privacy",
            Connections => "Connections",
            Brain => "Brain",
            Memory => "Working memory",
            Targets => "Project defaults",
            General => "General",
            Appearance => "Appearance",
            Models => "Models & storage",
            Shortcuts => "Shortcuts",
            Diagnostics => "Diagnostics",
            Advanced => "Advanced",
        }
    }
    pub fn key(self) -> String {
        format!("nav-{self:?}")
    }
    fn parent(self) -> Option<Self> {
        match self {
            Connections | Brain | Memory | Targets => Some(Assistant),
            Preferences | Appearance | Models | Diagnostics | Advanced | Updates => Some(System),
            Vocabulary | Skills | Overlay | Shortcuts => Some(General),
            _ => None,
        }
    }
    fn icon(self) -> &'static rune::Icon {
        match self {
            General | Advanced | Preferences => &icons::GENERAL,
            Chat => &icons::CHAT,
            Tasks => &icons::TASKS,
            Dictation => &icons::KEYBOARD,
            Ambient => &icons::LISTENING,
            Assistant => &icons::OPENCODE,
            Brain => &icons::OPENCODE,
            System | Updates => &icons::SYSTEM,
            Privacy => &icons::PRIVACY,
            About => &icons::GENERAL,
            Connections => &icons::CONNECTION,
            Targets => &icons::FOLDER,
            Appearance => &icons::APPEARANCE,
            Models | Memory => &icons::STORAGE,
            Diagnostics => &icons::DIAGNOSTICS,
            Vocabulary => &icons::VOCAB,
            Skills => &icons::SKILLS,
            Overlay => &icons::OVERLAY,
            Shortcuts => &icons::KEYBOARD,
        }
    }
}

#[derive(Default)]
pub(super) struct Panel {
    pub started_compact: bool,
    pub search: TextEdit,
    pub highlight: Option<(String, Instant)>,
    pub back: Option<NavPage>,
    pub library: Library,
    pub system: SystemState,
    pub uninstall: uninstall::State,
    #[cfg(any(target_os = "linux", windows))]
    pub updates: update_page::State,
    pub notice_due: Option<f64>,
    pub menu: bool,
    pub clear_chat: bool,
    pub sending: bool,
    pub handoff: Option<TextEdit>,
    pub details: bool,
    pub gate_effort: SelectState,
    pub expanded: std::collections::HashSet<String>,
    pub slider: Option<(&'static str, f32)>,
    pub wizard: Option<usize>,
    pub stop_phrase: TextEdit,
    pub start_phrases: TextEdit,
    pub cancel_phrases: TextEdit,
    pub delete_phrases: TextEdit,
    pub dictation_mode: SelectState,
    pub destination: SelectState,
    pub send_mode: SelectState,
    pub retention: SelectState,
    pub clear_dictations: bool,
    pub history_limit: usize,
    pub worker_refresh: Option<Instant>,
}
impl Panel {
    pub fn sync(&mut self, snap: &RuntimeSnapshot, initial: bool) {
        if initial && snap.config.panel.setup_pending {
            self.wizard = Some(0);
        }
        self.system.sync(snap);
    }
}

pub(super) fn navigate(s: &mut UiState, tx: &mut Tx, page: NavPage) {
    s.panel.back = None;
    s.panel.system.clear_confirmation();
    s.panel.clear_dictations = false;
    s.panel.history_limit = 10;
    #[cfg(any(target_os = "linux", windows))]
    {
        s.panel.updates.confirm = None;
        if page == Updates && s.ui_handle.is_some() {
            s.load_updates(None);
        }
    }
    s.setup.confirm = None;
    if page == Brain {
        s.refresh_managed();
    }
    s.page = page;
    s.peaks = (0., 0.);
    s.panel.search = TextEdit::new("");
    s.panel.highlight = None;
    s.notice = None;
    if page == Chat {
        s.chat_auto_scroll = true;
        tx.scroll_to_bottom_instant("chat-scroll");
    } else {
        tx.scroll_to_instant("detail-scroll", 0., 0.);
    }
    if page == Overlay {
        s.send(ControlRequest::RefreshMonitors);
    }
    if matches!(page, Skills | General) {
        s.panel.library.refresh(&s.snapshot.config);
    }
    if page == Diagnostics {
        s.check_system(true);
    }
    if page == Memory {
        s.load_memory(None);
    }
    if page == Dictation {
        s.refresh_dictations();
    }
    if page == Tasks {
        s.refresh_attachments();
    }
}

fn pressable(node: El, label: &str, k: &Kit) -> El {
    node.role("button")
        .label(label.to_string())
        .focusable(true)
        .focus_ring(2., -2., k.c.border_focus)
        .radius(5.)
        .hover_fill(k.c.hover)
}
pub(super) fn navigation(state: &UiState, k: &Kit) -> El {
    let selected = state
        .panel
        .back
        .or(state.page.parent())
        .unwrap_or(state.page);
    let item = |page: NavPage| {
        let active = selected == page;
        let mut entry = pressable(
            row().w_full().min_h(28.).px(7.).py(4.).center_y().gap(8.),
            page.label(),
            k,
        )
        .key(page.key())
        .on_press(move |s: &mut UiState, tx: &mut Tx| navigate(s, tx, page))
        .child(rune::icon(page.icon(), 16.).color(if active {
            k.c.icon_base
        } else {
            k.c.icon_muted
        }))
        .child(
            text(page.label())
                .font(k.ty.ui)
                .color(if active {
                    k.c.text_base
                } else {
                    k.c.text_muted
                })
                .grow(1.),
        );
        if active {
            entry = entry.fill(k.c.text_base.alpha(if k.dark { 0.15 } else { 0.09 }));
        }
        if page == Tasks && !state.snapshot.approvals.is_empty() {
            entry = entry.child(
                Badge::new(state.snapshot.approvals.len().to_string())
                    .variant(BadgeVariant::Accent)
                    .build(k),
            );
        }
        entry
    };
    let mut list = col()
        .grow(1.)
        .min_h(0.)
        .gap(4.)
        .scroll(ScrollSpec::default());
    for &page in SIDEBAR {
        list = list.child(item(page));
    }
    col()
        .key("sidebar")
        .w(SIDEBAR_WIDTH)
        .h_full()
        .px(9.)
        .pt(12.)
        .gap(4.)
        .child(list)
        .child(item(About))
        .child(item(Privacy))
        .child(
            row()
                .px(6.)
                .center_y()
                .justify_between()
                .child(hint(concat!("Kova v", env!("CARGO_PKG_VERSION")), k))
                .child(
                    pressable(
                        row().px(4.).py(6.).child(hint("Quit Kova", k)),
                        "Quit Kova",
                        k,
                    )
                    .on_press(|s: &mut UiState| s.send(ControlRequest::UserQuit)),
                ),
        )
}
fn header(state: &UiState, k: &Kit) -> El {
    let mut bar = row().w_full().min_h(53.).px(16.).gap(8.).center_y();
    if let Some(parent) = state.panel.back.or(state.page.parent()) {
        bar = bar.child(
            pressable(
                row()
                    .size(26., 26.)
                    .center()
                    .child(rune::icon(&icons::BACK, 16.).color(k.c.icon_base)),
                "Back",
                k,
            )
            .key("nav-back")
            .help(format!("Back to {}", parent.label()))
            .on_press(move |s: &mut UiState, tx: &mut Tx| navigate(s, tx, parent)),
        );
    }
    bar = bar.child(
        text(state.page.label())
            .font(k.ty.body_medium)
            .color(k.c.text_base)
            .grow(1.),
    );
    if state.page == Ambient {
        bar = bar.child(
            Button::new("Listen now")
                .disabled(state.snapshot.muted || !state.snapshot.listening)
                .on_press(|s: &mut UiState| s.send(ControlRequest::ListenNow))
                .build(k),
        );
    }
    if matches!(state.page, System | Assistant) {
        bar = bar.child(
            TextInput::new(&state.panel.search)
                .leading_icon(&icons::SEARCH)
                .placeholder("Search settings")
                .on_edit(|s: &mut UiState| &mut s.panel.search)
                .build(k)
                .w(220.),
        );
    }
    bar
}
// Targets use the same names as the visible setting or section. Include common search aliases.
const SEARCH: &[(NavPage, &str, &str)] = &[
    (General, "Reply mode", "output mode chat only voice both text spoken"),
    (General, "Launch at login", "autostart startup background service"),
    (General, "Status", "listen now mute microphone pause"),
    (Dictation, "Kova mode", "assistant both dictation only local setup dictate test raw"),
    (Dictation, "Destination", "clipboard paste scratchpad keep in kova yolo enter send phrase"),
    (Dictation, "Signature", "attribution sent by same line"),
    (Dictation, "Recording", "continuous pause start dictation by voice stop cancel discard delete last sentence shortcut phrases wake word"),
    (Dictation, "Keep recording through pauses", "continuous"),
    (Dictation, "Mute speakers for dictation", "other audio"),
    (Dictation, "Pause media for dictation", "music video"),
    (Dictation, "Keep dictations", "history retention"),
    (Dictation, "Add signature", "signature text same line"),
    (Dictation, "Format text", "punctuation"),
    (Dictation, "Spoken symbols", "formatting"),
    (Dictation, "Remove filler words", "formatting"),
    (Diagnostics, "Preview diagnostics", "dictation revisions live text"),
    (Diagnostics, "Wake replay", "audio failed wake recordings microphone diagnostic zip export"),
    (Dictation, "Formatting", "punctuation symbols fillers"),
    (Dictation, "History", "transcripts retention clear delete copy"),
    (Ambient, "Live text", "dictation assistant brain chat preview pill"),
    (System, "Input device", "microphone mic audio devices"),
    (System, "Microphone level", "input gain volume mic wake word meter voice.microphone_level"),
    (System, "Assistant volume", "output level speaker voice audio meter voice.speech_volume"),
    (Ambient, "Listen in the background", "pause resume listening"),
    (Ambient, "Echo cancellation", "aec noise"),
    (Ambient, "Listening mode", "wake word ambient always-on assistant"),
    #[cfg(all(target_os = "linux", feature = "native-voice"))]
    (Ambient, "Input model", "speech recognition parakeet unified nemotron sherpa processor vulkan cpu"),
    #[cfg(feature = "windows-voice")]
    (Ambient, "Input model", "speech recognition parakeet sherpa cpu"),
    (Diagnostics, "Record diagnostics", "listening logging recording"),
    (Diagnostics, "Detailed logging", "technical events timing export zip"),
    (Diagnostics, "Gatekeeper dataset", "training data transcripts"),
    (Ambient, "Activation", "wake word sensitivity cue phrases model names onnx"),
    (Ambient, "Wake word engine", "sherpa kws openwakeword"),
    (Ambient, "Listening cue", "beep tone sound volume"),
    (Ambient, "Conversation", "end silence follow up replies stop finish phrases pause timing recording maximum command turn duration wake grace seconds"),
    (
        Ambient,
        "Gatekeeper",
        "ambient response threshold model buffer transcript processing cleaned verbatim",
    ),
    (Ambient, "Speaker recognition", "voiceprint samples match my voice threshold"),
    (System, "Speaker", "audio playback output headphones"),
    (Assistant, "OpenCode", "connections paired servers brain model targets project defaults working memory working notes revision limits sessions provider"),
    (Assistant, "Speech engine", "tts speaking speed voice model kokoro orpheus remote server url response format expressive speech"),
    (Assistant, "Output mode", "reply chat only voice both text spoken output_mode"),
    (Assistant, "Mute speakers for assistant", "other audio"),
    (Assistant, "Pause media for assistant", "music video"),
    (Assistant, "Personality", "custom persona expressive speech"),
    (Assistant, "Voice preview", "test"),
    (Assistant, "Voice speed test", "performance benchmark silent"),
    (Vocabulary, "Saved terms", "add edit sounds like corrections csv"),
    (Skills, "Personal", "import skills"),
    (Skills, "Bundled", "included skills"),
    (Overlay, "Visibility", "pin preview"),
    (Overlay, "Placement", "monitor display corner"),
    (Overlay, "Behavior", "fade delay follow up"),
    (Overlay, "Appearance", "opacity width exchanges history"),
    (
        Privacy,
        "Context access",
        "screen clipboard capture system audio",
    ),
    (Privacy, "Local data", "chat history recording training data dataset delete"),
    (Privacy, "Screen access", "screenshot capture monitor permissions allow_screen_capture"),
    (Privacy, "Clipboard access", "copied text image permissions allow_clipboard_context"),
    (Privacy, "Include system audio", "desktop sound speaker context"),
    (Connections, "Paired servers", "manage disconnect"),
    (Connections, "Pair OpenCode server", "pair link token connect"),
    (Brain, "OpenCode setup", "managed install download resume assistant folder"),
    (Brain, "Kova Brain", "ai reasoning context model project"),
    (Brain, "Providers and accounts", "provider sign in login credentials api key"),
    (Brain, "Allow project tasks", "project routing dispatch"),
    (Brain, "Brain model", "ai"),
    (Brain, "Context limit", "tokens window"),
    (Brain, "Reasoning effort", "thinking"),
    (Memory, "Enable memory", "automatic housekeeping review schedule before compaction"),
    (Memory, "Current notes", "working memory history revisions restore"),
    (Memory, "Limits", "working memory characters entries retention"),
    (Targets, "Project & session", "default server reuse"),
    (Targets, "Default project", "folder"),
    (Targets, "Conversation reuse", "session policy"),
    (Targets, "Default session", "pin conversation"),
    (Targets, "OpenCode server", "default target connection"),
    (Targets, "Agent, model & effort", "reasoning"),
    (Targets, "Default model", "target"),
    (Targets, "Default agent", "target"),
    (Targets, "Effort level", "reasoning"),
    (Preferences, "Chat & appearance", "content width show tool summary"),
    (Preferences, "Background service", "start at login startup control panel window"),
    (Preferences, "Restore defaults", "reset preferences"),
    #[cfg(any(target_os = "linux", windows))]
    (Preferences, "Uninstall", "remove kova from this computer"),
    (
        Updates,
        "Kova updates",
        "version release channel rollback automatic daily checks installs latest previous",
    ),
    (
        Preferences,
        "Backup and restore",
        "settings import export setup conversations clear chat",
    ),
    (About, "Kova", "version author project"),
    (
        About,
        "Licenses and credits",
        "terms speech models attribution",
    ),
    (Appearance, "Theme", "colors dark light accent"),
    (Appearance, "Accessibility", "reduce motion contrast text size scale"),
    #[cfg(feature = "labs")]
    (Appearance, "Labs", "experimental compact tasks attached chats"),
    (
        Models,
        "Models & storage",
        "download install disk memory gpu folder voice commands alternative wake word speaker recognition kokoro orpheus",
    ),
    (
        Shortcuts,
        "Global shortcuts",
        "hotkey mute listen stop new chat overlay dictate dictation raw cancel copy last",
    ),
    (Diagnostics, "System health", "performance latency"),
    (Diagnostics, "Logs", "export report"),
    (Diagnostics, "Listening activity", "ambient monitor"),
    (Advanced, "Training data", "dataset parquet"),
    (Advanced, "Developer options", "mcp endpoint server address testing"),
];

fn settings_path(page: NavPage, label: &str) -> Vec<&'static str> {
    let mut path = Vec::new();
    if let Some(parent) = page.parent() {
        path.push(parent.label());
        match parent {
            Assistant => path.push("OpenCode"),
            General => path.push("Application"),
            _ => {}
        }
    }
    path.push(page.label());
    let section = match (page, label) {
        (General, "Launch at login") => "Application",
        (System, "Input device" | "Microphone level" | "Speaker" | "Assistant volume") => "Audio devices",
        (Privacy, "Screen access" | "Clipboard access" | "Include system audio") => "Context access",
        (Assistant, "Personality") => "Replies",
        (Assistant, "Output mode" | "Mute speakers for assistant" | "Pause media for assistant") => "Output",
        (Assistant, "Speech engine") => "Voice",
        (Assistant, "Voice speed test") => "Voice preview",
        (Ambient, "Live text" | "Listening cue" | "Wake word engine") => "Activation",
        (Ambient, "Echo cancellation" | "Listen in the background") => "Background listening",
        (Ambient, "Input model") => "Speech recognition",
        (Dictation, "Kova mode" | "Destination") => "Mode and destination",
        (Dictation, "Keep recording through pauses" | "Mute speakers for dictation" | "Pause media for dictation") => "Recording",
        (Dictation, "Keep dictations") => "History",
        (Dictation, "Add signature") => "Signature",
        (Dictation, "Format text" | "Spoken symbols" | "Remove filler words") => "Formatting",
        (Brain, "Brain model" | "Context limit" | "Reasoning effort") => "Kova Brain",
        (Targets, "Default project" | "Conversation reuse" | "Default session" | "OpenCode server") => "Project & session",
        (Targets, "Default model" | "Default agent" | "Effort level") => "Agent, model & effort",
        _ => return path,
    };
    path.push(section);
    path
}

fn needs_gatekeeper(label: &str) -> bool {
    matches!(label, "Gatekeeper" | "Gatekeeper dataset" | "Listening activity" | "Training data")
}

fn settings_matches(query: &str) -> impl Iterator<Item = (NavPage, &'static str, Vec<&'static str>)> + '_ {
    let query = query.to_lowercase().replace(['.', '/', '→', '_'], " ");
    SEARCH.iter().filter_map(move |&(page, label, aliases)| {
        let path = settings_path(page, label);
        let haystack = format!("{} {label} {aliases}", path.join(" ")).to_lowercase();
        query.split_whitespace().all(|q| haystack.contains(q)).then_some((page, label, path))
    })
}

/// The Brain sees only UI labels from this build, not the user's settings or devices.
pub(crate) fn setting_directions(query: &str) -> Vec<serde_json::Value> {
    let words = query.to_lowercase().replace(['.', '/', '→', '_'], " ");
    let mut matches = settings_matches(query).map(|(_, label, mut path)| {
        if path.last().copied() != Some(label) {
            path.push(label);
        }
        let mut result = serde_json::json!({"path": path.join(" → ")});
        if needs_gatekeeper(label) {
            result["requires"] = serde_json::json!(format!("{} with dictation-only mode off", ListeningMode::AmbientLive.label()));
        } else if label == "Voice speed test" {
            result["requires"] = serde_json::json!("A local speech engine");
        }
        let visible = path.join(" ").to_lowercase();
        let rank = if label.eq_ignore_ascii_case(query) { 0 }
            else if words.split_whitespace().all(|word| visible.contains(word)) { 1 }
            else { 2 };
        (rank, result)
    }).collect::<Vec<_>>();
    matches.sort_by_key(|(rank, _)| *rank);
    matches.into_iter().take(8).map(|(_, result)| result).collect()
}

pub(super) fn panel_body(state: &UiState, k: &Kit, overlays: &mut Vec<El>, width: f32, _height: f32) -> El {
    let mut body = col().grow(1.).min_w(0.).h_full();
    if let Some(step) = state.panel.wizard {
        return body.child(onboarding::wizard(state, step, k, overlays, _height));
    }
    if state.page != Chat {
        body = body
            .child(header(state, k))
            .child(Divider::horizontal().build(k));
    }
    let query = state.panel.search.text.trim().to_lowercase();
    if !query.is_empty() {
        let mut results = col()
            .grow(1.)
            .min_h(0.)
            .w_full()
            .px(24.)
            .py(20.)
            .gap(10.)
            .scroll(ScrollSpec::default());
        let mut count = 0;
        for (page, label, path) in settings_matches(&query) {
            if needs_gatekeeper(label) && !state.snapshot.config.gatekeeper_active() {
                continue;
            }
            count += 1;
            results = results.child(setting_row(
                label,
                &path.join(" / "),
                Button::new("Show")
                    .on_press(move |s: &mut UiState, tx: &mut Tx| {
                        navigate(s, tx, page);
                        let key = format!("setting-{label}");
                        s.panel.highlight = Some((key.clone(), Instant::now()));
                        tx.scroll_center_in_instant("detail-scroll", key);
                    })
                    .build(k),
                k,
            ));
        }
        if count == 0 {
            results = results.child(hint("No matching settings.", k));
        }
        return body.child(results);
    }
    body.child(detail_pane(state, k, overlays, width))
}

pub(super) fn hint(message: &str, k: &Kit) -> El {
    text(message)
        .font(k.ty.caption())
        .color(k.c.text_muted)
        .wrap()
}
pub(super) fn toggle(
    title: &str,
    desc: &str,
    on: bool,
    change: fn(&mut KovaConfig, bool),
    k: &Kit,
) -> El {
    setting_row(
        title,
        desc,
        Switch::new(on)
            .label(title)
            .hide_label()
            .on_toggle(move |s: &mut UiState| {
                let mut config = s.snapshot.config.clone();
                change(&mut config, !on);
                s.send(ControlRequest::UpdateConfig { config });
            })
            .build(k),
        k,
    )
}
pub(super) fn slider(
    state: &UiState,
    key: &'static str,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    change: fn(&mut KovaConfig, f32),
    k: &Kit,
) -> El {
    let value = state
        .panel
        .slider
        .filter(|(id, _)| *id == key)
        .map_or(value, |(_, v)| v);
    row()
        .center_y()
        .gap(10.)
        .child(
            text(format!("{value:.2}"))
                .font(k.ty.ui)
                .color(k.c.text_base),
        )
        .child(
            rune_kit::Slider::new(key, value)
                .label(key)
                .hide_label()
                .range(min..=max)
                .step(step)
                .width(180.)
                .on_change(move |s: &mut UiState, v, done| {
                    s.panel.slider = (!done).then_some((key, v));
                    if done {
                        let mut config = s.snapshot.config.clone();
                        change(&mut config, v);
                        s.send(ControlRequest::UpdateConfig { config });
                    }
                })
                .on_cancel(|s: &mut UiState| s.panel.slider = None)
                .build(k),
        )
}
pub(super) fn worker_url(snap: &RuntimeSnapshot, w: &kova_core::ActiveWorker) -> Option<String> {
    let base = snap
        .config
        .connection(&w.connection_id)?
        .base_url
        .trim_end_matches('/');
    let project = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&w.project_dir);
    Some(format!("{base}/{project}/session/{}", w.session_id))
}

#[test]
fn settings_links_match_their_destinations() {
    for page in [General, System, Dictation, Preferences] {
        let mut state = preview_state(page);
        state.snapshot.config.panel.foreground_only = false;
        let mut rt = rune::Runtime::new(state, view, (1100., 1600.), rune::Env::new(false, 1.));
        rt.frame(0.);
        let contains = |label: &str| rt.elements().iter()
            .any(|e| e.text.as_deref().is_some_and(|text| text.contains(label)));
        match page {
            General | System => assert!(contains(&shortcut_count()), "{page:?}"),
            Preferences => assert!(contains("keeps running in the background")),
            Dictation if cfg!(any(feature = "windows-voice", feature = "native-voice")) => {
                let (x, y) = rt.find("open-Ambient").unwrap();
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.1);
                assert_eq!(rt.state.page, Ambient);
                assert!(rt.find("setting-Input model").is_some());
            }
            _ => {}
        }
    }
}

#[test]
fn search_targets_reach_rendered_settings() {
    for &(page, label, _) in SEARCH {
        let mut state = preview_state(page);
        let key = format!("setting-{label}");
        state.panel.highlight = Some((key.clone(), Instant::now()));
        let mut rt = rune::Runtime::new(state, view, (960., 660.), rune::Env::new(false, 1.));
        rt.frame(0.);
        assert!(rt.find(&key).is_some(), "Missing {label} on {page:?}");
        let path = settings_path(page, label);
        if path.last().copied() != Some(page.label()) {
            let section = path.last().unwrap();
            assert!(rt.find(&format!("setting-{section}")).is_some(), "Missing {section} on {page:?}");
        }
    }
}

#[test]
fn nested_directions_start_at_a_visible_link() {
    for parent in [General, Assistant, System] {
        let mut rt = rune::Runtime::new(preview_state(parent), view, (1050., 2400.), rune::Env::new(false, 1.));
        rt.frame(0.);
        for &(page, label, _) in SEARCH {
            if page.parent() != Some(parent) { continue; }
            let path = settings_path(page, label);
            assert_eq!(path[0], parent.label());
            assert!(rt.find(&format!("open-{page:?}")).is_some(), "Missing {page:?} under {parent:?}");
            if path[1] != page.label() {
                assert!(rt.find(&format!("setting-{}", path[1])).is_some(), "Missing {}", path[1]);
            }
        }
    }
}

pub(super) fn setting_icon(title: &str) -> Option<&'static rune::Icon> {
    Some(match title {
        "Listening mode" | "Mode" | "Listen in the background" => &icons::MODE,
        "Input device" | "Microphone" | "Wake word engine" => &icons::LISTENING,
        "Listening cue" | "Expressive speech" | "Orpheus voice" | "Kokoro voice" => &icons::VOICE,
        "Echo cancellation" | "Include system audio" => &icons::OUTPUT,
        "Follow-up replies" | "Personality" => &icons::CHAT,
        "Brain server" | "OpenCode server" | "Gatekeeper server" => &icons::CONNECTION,
        "Default project" => &icons::FOLDER,
        "Default model" | "Default agent" | "Effort level" | "Context limit" => &icons::OPENCODE,
        "Screen access" => &icons::SYSTEM,
        "Clipboard access" => &icons::TASKS,
        "Toggle overlay" | "Mute or unmute" | "Listen now" | "Stop responding"
        | "New conversation" => &icons::KEYBOARD,
        "Reply mode" | "Output mode" | "Speaker" => &icons::OUTPUT,
        "Speech engine" | "Speaking voice" | "Speaking speed" | "Voice match threshold" => {
            &icons::VOICE
        }
        "Brain model" | "Gatekeeper model" | "Reasoning effort" => &icons::OPENCODE,
        "Launch at login" | "Start at login" => &icons::POWER,
        "Screen corner" | "Display" | "Overlay width" => &icons::OVERLAY,
        "Opacity" | "Accent" | "Text scale" => &icons::APPEARANCE,
        "Model storage folder" | "Assistant project folder" => &icons::FOLDER,
        "Chat history" | "Show tool summary" => &icons::CHAT,
        "Record training data" | "Training data" => &icons::PRIVACY,
        _ => return None,
    })
}
pub(super) fn link(from: NavPage, to: NavPage, title: &str, value: &str, description: &str, k: &Kit) -> El {
    let mut labels = col()
        .grow(1.)
        .min_w(0.)
        .gap(2.)
        .child(text(title).font(k.ty.ui_medium).color(k.c.text_base).wrap());
    if !description.is_empty() {
        labels = labels.child(hint(description, k));
    }
    pressable(
        row()
            .w_full()
            .min_h(if description.is_empty() { 28. } else { 40. })
            .center_y()
            .gap(12.),
        title,
        k,
    )
    .key(format!("open-{to:?}"))
    .child(rune::icon(to.icon(), 16.).color(k.c.icon_base))
    .child(labels)
    .child(
        row()
            .max_w(310.)
            .gap(6.)
            .center_y()
            .child(
                text(value)
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base)
                    .truncate(),
            )
            .child(rune::icon(&icons::ARROW, 12.).color(k.c.icon_muted)),
    )
    .on_press(move |s: &mut UiState, tx: &mut Tx| {
        navigate(s, tx, to);
        if to.parent().is_some() {
            s.panel.back = Some(from);
        }
    })
}
fn brain_name(snap: &RuntimeSnapshot) -> String {
    let Some(model) = &snap.config.brain.model else {
        return "Server default".into();
    };
    snap.inventories
        .iter()
        .find(|i| Some(&i.connection_id) == snap.config.brain.connection_id.as_ref())
        .and_then(|i| i.models.iter().find(|m| m.key() == model.key()))
        .map(|m| m.name.clone())
        .unwrap_or_else(|| model.model_id.clone())
}
fn voice_name(snap: &RuntimeSnapshot) -> String {
    let t = &snap.config.tts;
    let name = match t.backend {
        TtsBackendKind::Orpheus => capitalize(&t.voice),
        TtsBackendKind::Kokoro => t.kokoro_voice.clone(),
        TtsBackendKind::RemoteOpenAi => t
            .remote_voices
            .get(&t.remote_voice)
            .unwrap_or(&t.remote_voice)
            .clone(),
    };
    let engine = t.backend.short_label().trim_end_matches(" 3B");
    if name.is_empty() {
        engine.into()
    } else {
        format!("{engine} · {name}")
    }
}
pub(super) fn home_page(state: &UiState, k: &Kit, overlays: &mut Vec<El>, mut page: El) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config;
    let active = matches!(snap.status_phase(), VoicePhase::Speaking | VoicePhase::Thinking);
    let (title, detail, color) = if !state.connected_to_daemon {
        (
            "Connecting",
            "Waiting for the Kova service",
            k.c.warning.icon,
        )
    } else if snap.muted {
        ("Muted", "The microphone is off", k.c.text_muted)
    } else if !snap.listening {
        ("Paused", "Background listening is off", k.c.text_muted)
    } else if !snap.health.voice.ok {
        (
            "Check voice input",
            snap.health.voice.detail.as_str(),
            k.c.warning.icon,
        )
    } else if cfg.dictation.mode == kova_core::dictation::Mode::Dictation {
        ("Dictation only", snap.dictation.status.as_str(), k.c.icon_accent)
    } else if !snap.health.brain.ok {
        (
            "Check OpenCode",
            snap.health.brain.detail.as_str(),
            k.c.warning.icon,
        )
    } else {
        (
            snap.status_label(),
            match snap.status_phase() {
                VoicePhase::Listening if !cfg.ambient.mode.is_ambient() => "Say your wake phrase, then ask a question",
                VoicePhase::Speaking => "Playing a reply",
                VoicePhase::Thinking => "Working on your request",
                VoicePhase::Capturing => "Hearing you now",
                _ => "Ready to respond when you speak to Kova",
            },
            rune::hex("#63cf87").unwrap(),
        )
    };
    let mut actions = row().center_y().gap(8.);
    if state.connected_to_daemon && snap.listening && !snap.muted && snap.health.voice.ok
        && snap.status_phase() == VoicePhase::Listening && !snap.dictation.active
        && cfg.dictation.mode != kova_core::dictation::Mode::Dictation
    {
        actions = actions.child(Button::new("Listen now")
            .on_press(|s: &mut UiState| s.send(ControlRequest::ListenNow))
            .build(k).key("general-listen"));
    }
    if active {
        actions = actions.child(
            Button::new("Stop")
                .on_press(|s: &mut UiState| s.send(ControlRequest::StopSpeaking))
                .build(k),
        );
    }
    actions = actions.child(
        Button::new(if snap.muted {
            "Unmute"
        } else if snap.listening {
            "Mute"
        } else {
            "Resume"
        })
        .disabled(!state.connected_to_daemon)
        .on_press(|s: &mut UiState| {
            s.send(if !s.snapshot.muted && !s.snapshot.listening {
                ControlRequest::SetListening { enabled: true }
            } else {
                ControlRequest::SetMuted {
                    muted: !s.snapshot.muted,
                }
            });
        })
        .build(k),
    );
    let status = row()
        .w_full()
        .center_y()
        .min_h(40.)
        .gap(12.)
        .child(status_dot(color, 8.))
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(text(title).font(k.ty.ui_medium).color(k.c.text_base))
                .child(hint(detail, k)),
        )
        .child(actions);
    page = page.child(section_card("Status", vec![status], k));
    let mode = Select::options(
        "overview-listening-mode",
        listening_mode_options(),
    )
    .label("Listening mode")
    .menu_min_width(360.)
    .current(Some(cfg.ambient.mode.as_str()))
    .open_state(&state.overview_mode_dd, |s: &mut UiState| {
        &mut s.overview_mode_dd
    })
    .on_choose(|s: &mut UiState, id, _| {
        if let Some(mode) = ListeningMode::parse(id) {
            s.send(ControlRequest::SetListeningMode { mode })
        }
    })
    .build(k, overlays);
    let output = Select::options("overview-output-mode", output_mode_options())
        .label("Reply mode")
        .current(Some(cfg.output_mode.as_str()))
        .open_state(&state.overview_output_dd, |s: &mut UiState| {
            &mut s.overview_output_dd
        })
        .on_choose(|s: &mut UiState, id, _| {
            if let Some(mode) = OutputMode::parse(id) {
                s.send(ControlRequest::SetOutputMode { mode })
            }
        })
        .build(k, overlays);
    let detail = match cfg.ambient.mode {
        ListeningMode::WakeWord => "Say a wake phrase before each request",
        ListeningMode::WakeWordFollowUp => "Reply without repeating the wake phrase",
        ListeningMode::AmbientLive => "Kova decides when you’re speaking to it",
    };
    page = page.child(section_card(
        "",
        vec![
            setting_row("Listening mode", detail, mode, k),
            setting_row("Reply mode", "", output, k),
            link(General, Assistant, "Speaking voice", &voice_name(snap), "", k),
            link(General, Brain, "Brain", &brain_name(snap), "", k),
        ],
        k,
    ));
    let count = cfg.vocabulary.len();
    let visibility = if !cfg.overlay.enabled {
        "Off"
    } else if cfg.overlay.always_on {
        "Always visible"
    } else {
        "During activity"
    };
    page.child(section_card(
        "Application",
        vec![
            link(
                General,
                Vocabulary,
                "Vocabulary",
                &format!("{count} {}", if count == 1 { "term" } else { "terms" }),
                "",
                k,
            ),
            link(
                General,
                Skills,
                "Skills",
                &format!("{} enabled", state.panel.library.enabled_count()),
                "",
                k,
            ),
            link(General, Overlay, "Overlay", visibility, "", k),
            link(
                General,
                Shortcuts,
                "Shortcuts",
                &shortcut_count(),
                "Mute, listen now, stop responding and more",
                k,
            ),
            setting_row(
                "Launch at login",
                if state.snapshot.lifetime_restart_pending {
                    "Restart Kova to finish switching to Window only. Select Quit Kova, then open Kova again."
                } else if KovaPaths::resolve().is_portable() {
                    "Portable mode runs only while this window is open."
                } else {
                    ""
                },
                Switch::new(cfg.autostart)
                    .disabled(KovaPaths::resolve().is_portable())
                    .label("Launch at login")
                    .hide_label()
                    .on_toggle(|s: &mut UiState| {
                        s.send(ControlRequest::SetAutostart {
                            enabled: !s.snapshot.config.autostart,
                        })
                    })
                    .build(k),
                k,
            ),
        ],
        k,
    ))
}
pub(super) fn opencode_links(state: &UiState, k: &Kit, from: NavPage) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config;
    let entry = |to: NavPage, value: &str, desc: &str| link(from, to, to.label(), value, desc, k);
    let project = cfg
        .target
        .project_dir
        .as_deref()
        .map(project_name)
        .unwrap_or_else(|| "Choose project".into());
    section_card(
        "OpenCode",
        vec![
            entry(
                Connections,
                &format!("{} paired", cfg.connections.len()),
                "Pair or manage servers",
            ),
            entry(
                Brain,
                &brain_name(snap),
                "Model, reasoning and assistant folder",
            ),
            entry(Targets, &project, "Choose where Kova starts tasks"),
            entry(Memory, "", "Working notes, revision history and limits"),
        ],
        k,
    )
}
pub(super) fn settings_index(state: &UiState, k: &Kit, overlays: &mut Vec<El>, page: El) -> El {
    let snap = &state.snapshot;
    let cfg = &snap.config;
    let entry =
        |to: NavPage, value: &str, desc: &str| link(state.page, to, to.label(), value, desc, k);
    let health = &snap.health;
    let ready = health.voice.ok && health.tts.ok && health.brain.ok && health.mcp.ok;
    page.child(audio_devices(state, k, overlays)).child(section_card(
        "",
        vec![
            entry(Preferences, "", "Chat, startup, setup and backups"),
            entry(
                Updates,
                env!("CARGO_PKG_VERSION"),
                if cfg!(any(target_os = "linux", windows)) {
                    "Check for releases or roll back"
                } else {
                    "Automatic updates are available on Linux and Windows"
                },
            ),
            entry(
                Appearance,
                &cfg.panel.color_mode,
                "Theme, text size and motion",
            ),
            entry(
                Models,
                &human_bytes(snap.models.iter().filter_map(|m| m.size_bytes).sum()),
                "Download models and manage memory",
            ),
            entry(Shortcuts, &shortcut_count(), ""),
            entry(
                Diagnostics,
                if ready { "Ready" } else { "Check status" },
                "Service health, listening activity and logs",
            ),
            entry(Advanced, "", "Developer options and training data"),
        ],
        k,
    ))
}
