//! Standalone Rune progress and result window shared by removal flows.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::Result;
use rune::{Align, App, AppSpec, Color, ColorScheme, Cx, El, Pixels, TextStyle, Tx, col, el, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Progress, ProgressMetrics};

const WIDTH: f32 = 494.;
const HEIGHT: f32 = 300.;
const BG: &str = "#1b1b1c";
const TEXT: &str = "#f4f4f4";
const MUTED: &str = "#c5c5ca";
const TRACK: &str = "#3d4047";
const FILL: &str = "#aac3ff";
const PRIMARY: &str = "#a6bfff";
const PRIMARY_INK: &str = "#131e32";

fn color(hex: &str) -> Color {
    rune::hex(hex).expect("valid removal window color")
}

struct State {
    wipe: bool,
    logo: Pixels,
    updates: Arc<Mutex<Receiver<(u8, String)>>>,
    completion: Arc<Mutex<Option<std::result::Result<(), String>>>>,
    progress: u8,
    message: String,
    outcome: Option<std::result::Result<(), String>>,
}

fn poll(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    {
        let rx = state.updates.lock().unwrap_or_else(|e| e.into_inner());
        while let Ok((progress, message)) = rx.try_recv() {
            state.progress = progress.min(100);
            state.message = message;
            changed = true;
        }
    }
    if state.outcome.is_none() {
        let outcome = state
            .completion
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(outcome) = outcome {
            state.outcome = Some(outcome);
            changed = true;
        } else {
            tx.wake_at(now + 0.05);
        }
    }
    changed
}

fn kit() -> Kit {
    let mut k = rune_theme_opencode::kit(true).with_text_scale(1.0);
    let c = &mut k.c;
    c.bg_base = color(BG);
    c.bg_deep = color(BG);
    c.surface_base = color(TRACK);
    c.border_active = color(FILL);
    c.bg_contrast = color(PRIMARY);
    c.text_contrast = color(PRIMARY_INK);
    c.border_focus = color(PRIMARY);
    k.metrics.progress = Some(ProgressMetrics {
        height: 5.,
        border_width: 0.,
        track_radius: 5.,
        fill_radius: 5.,
    });
    k.ty.ui_medium = TextStyle::new(15., 600.).lh(20.);
    k
}

fn view(state: &State, _cx: &mut Cx<State>) -> El {
    let k = kit();
    let heading = TextStyle::new(24., 600.).lh(32.);
    let body = TextStyle::new(16., 400.).lh(24.);

    let mut content = col()
        .key("content")
        .w_full()
        .items_center()
        .child(el().key("logo").size(48., 48.).mb(14.).pixels(&state.logo));

    match &state.outcome {
        None => {
            content = content
                .child(
                    text("Uninstalling Kova…")
                        .key("heading")
                        .font(heading)
                        .color(color(TEXT))
                        .align(Align::Center),
                )
                .child(
                    text(state.message.clone())
                        .key("status")
                        .w_full()
                        .font(body)
                        .color(color(MUTED))
                        .align(Align::Center)
                        .wrap()
                        .mt(8.),
                )
                .child(
                    Progress::new(Some(state.progress as f32 / 100.))
                        .build(&k)
                        .key("progress")
                        .mt(26.),
                );
        }
        Some(Ok(())) => {
            let detail = if state.wipe {
                "The app and its local data were removed.\nYour external projects and backups are safe."
            } else {
                "The app was removed. Your settings and data were kept.\nYour external projects and backups are safe."
            };
            content = content
                .child(
                    text("Kova has been uninstalled")
                        .key("heading")
                        .font(heading)
                        .color(color(TEXT))
                        .align(Align::Center),
                )
                .child(
                    text(detail)
                        .key("detail")
                        .w_full()
                        .font(body)
                        .color(color(MUTED))
                        .align(Align::Center)
                        .wrap()
                        .mt(8.),
                )
                .child(close_button(&k));
        }
        Some(Err(message)) => {
            content = content
                .child(
                    text("Couldn’t uninstall Kova")
                        .key("heading")
                        .font(heading)
                        .color(color(TEXT))
                        .align(Align::Center),
                )
                .child(
                    text(message.clone())
                        .key("detail")
                        .w_full()
                        .font(body)
                        .color(color(MUTED))
                        .align(Align::Center)
                        .wrap()
                        .mt(8.),
                )
                .child(close_button(&k));
        }
    }

    col()
        .key("root")
        .w_full()
        .h_full()
        .fill(color(BG))
        .center()
        .px(33.)
        .py(34.)
        .child(content)
}

fn close_button(k: &Kit) -> El {
    Button::new("Close")
        .variant(ButtonVariant::Contrast)
        .control_size(ControlSize::Large)
        .on_press(|_: &mut State, tx: &mut Tx| tx.quit())
        .build(k)
        .key("close")
        .min_w(126.)
        .mt(24.)
}

fn logo_pixels() -> Pixels {
    let svg = include_str!("../assets/kova.svg");
    let Ok(tree) = resvg::usvg::Tree::from_str(svg, &Default::default()) else {
        return Pixels::new();
    };
    let size = 96u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size).expect("logo pixmap");
    let scale = size as f32 / 64.;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let mut data = pixmap.take();
    for pixel in data.chunks_exact_mut(4) {
        let alpha = pixel[3] as u32;
        if alpha == 0 || alpha == 255 {
            continue;
        }
        for channel in &mut pixel[..3] {
            *channel = ((*channel as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
    Pixels::from_rgba(size, size, data)
}

pub fn run(
    wipe: bool,
    work: impl FnOnce(Sender<(u8, String)>) -> Result<()> + Send + 'static,
) -> Result<()> {
    let (start_tx, start_rx) = mpsc::channel::<()>();
    let (update_tx, update_rx) = mpsc::channel::<(u8, String)>();
    let updates = Arc::new(Mutex::new(update_rx));
    let completion = Arc::new(Mutex::new(None));

    let worker: JoinHandle<Result<()>> = {
        let completion = completion.clone();
        std::thread::Builder::new()
            .name("kova-removal".into())
            .spawn(move || -> Result<()> {
                if start_rx.recv().is_err() {
                    return Err(anyhow::anyhow!("The removal window could not open."));
                }
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || work(update_tx)))
                        .unwrap_or_else(|_| {
                            Err(anyhow::anyhow!("The removal process stopped unexpectedly."))
                        });
                let outcome = result
                    .as_ref()
                    .map(|_| ())
                    .map_err(|err| format!("{err:#}"));
                *completion.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
                result
            })?
    };

    let mut spec = AppSpec::without_init("Kova", (WIDTH, HEIGHT), view);
    spec.min_size = Some((WIDTH, HEIGHT));
    spec.fonts = rune_theme_opencode::FONTS;
    spec.families = rune_theme_opencode::FAMILIES;
    spec.poll = Some(poll);

    rune::set_app_id("dev.kova.removal");
    let logo = logo_pixels();
    let updates_state = updates.clone();
    let completion_state = completion.clone();
    let app = App::new(spec)
        .args(Vec::<String>::new())
        .init(move || State {
            wipe,
            logo,
            updates: updates_state,
            completion: completion_state,
            progress: 0,
            message: "Stopping background processes…".into(),
            outcome: None,
        })
        .on_ready(move |_| {
            let _ = start_tx.send(());
        })
        .color_scheme(ColorScheme::Dark);
    #[cfg(windows)]
    let app = app.on_window(|window| {
        crate::icon::apply(window);
        window.focus();
    });

    let window_result = app.try_run();
    let work_result = match worker.join() {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!("The removal process stopped unexpectedly.")),
    };
    drop(updates);
    window_result.map_err(anyhow::Error::msg)?;
    work_result
}
