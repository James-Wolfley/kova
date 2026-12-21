use super::*;
use rune::{El, ScrollSpec, TextStyle, col, el, row, text};

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    #[default]
    Closed,
    Choose,
    Review,
}

#[derive(Default)]
pub(super) struct State {
    stage: Stage,
    wipe: bool,
    plan: Option<crate::uninstall::Plan>,
    error: Option<String>,
    show_paths: bool,
    ack: bool,
}

impl State {
    pub(super) fn is_open(&self) -> bool {
        self.stage != Stage::Closed
    }

    fn open(&mut self) {
        *self = Self {
            stage: Stage::Choose,
            ..Self::default()
        };
    }

    fn cancel(&mut self) {
        *self = Self::default();
    }

    fn select(&mut self, wipe: bool) {
        self.wipe = wipe;
        self.error = None;
    }

    fn back(&mut self) {
        self.stage = Stage::Choose;
        self.plan = None;
        self.error = None;
        self.show_paths = false;
        self.ack = false;
    }

    fn review(&mut self) {
        let result = crate::uninstall::preview(self.wipe);
        self.apply_review(result);
    }

    fn apply_review(&mut self, result: anyhow::Result<crate::uninstall::Plan>) {
        match result {
            Ok(plan) => {
                self.stage = Stage::Review;
                self.plan = Some(plan);
                self.error = None;
                self.show_paths = false;
                self.ack = false;
            }
            Err(error) => {
                self.error = Some(error.to_string());
            }
        }
    }

    fn launch(&mut self) {
        if self.stage != Stage::Review || (self.wipe && !self.ack) {
            return;
        }
        let Some(plan) = self.plan.clone() else {
            return;
        };
        match crate::uninstall::launch(&plan) {
            Ok(()) => std::process::exit(0),
            Err(error) => self.error = Some(error.to_string()),
        }
    }
}

fn heading_font(k: &Kit) -> TextStyle {
    TextStyle {
        size: k.text_size(24.0),
        weight: 600.0,
        tracking: k.text_size(-0.4),
        ..k.ty.ui_medium
    }
    .lh(k.text_size(30.0))
}

fn body_font(k: &Kit) -> TextStyle {
    TextStyle {
        size: k.text_size(15.0),
        ..k.ty.ui
    }
    .lh(k.text_size(22.0))
}

fn option_title_font(k: &Kit) -> TextStyle {
    TextStyle {
        size: k.text_size(15.0),
        weight: 600.0,
        ..k.ty.ui
    }
    .lh(k.text_size(21.0))
}

fn option_desc_font(k: &Kit) -> TextStyle {
    TextStyle {
        size: k.text_size(14.0),
        ..k.ty.ui
    }
    .lh(k.text_size(20.0))
}

fn small_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let fmt = |value: f64, unit: &str| {
        let number = format!("{value:.1}");
        let number = number.strip_suffix(".0").unwrap_or(&number);
        format!("{number} {unit}")
    };
    if bytes as f64 >= GB {
        fmt(bytes as f64 / GB, "GB")
    } else if bytes as f64 >= MB {
        fmt(bytes as f64 / MB, "MB")
    } else if bytes as f64 >= KB {
        fmt(bytes as f64 / KB, "KB")
    } else {
        format!("{bytes} B")
    }
}

fn choice_card(label: &str, description: &str, selected: bool, wipe: bool, k: &Kit) -> El {
    let key = if wipe {
        "uninstall-choice-wipe"
    } else {
        "uninstall-choice-keep"
    };
    let border = if selected {
        k.c.icon_accent
    } else {
        k.c.border_base
    };
    let fill = if selected {
        k.c.icon_accent.alpha(0.12)
    } else {
        k.c.bg_base
    };
    let hover = if selected {
        k.c.icon_accent.alpha(0.16)
    } else {
        k.c.hover
    };
    let mut marker = el()
        .size(18.0, 18.0)
        .radius(9.0)
        .border(
            1.5,
            if selected {
                k.c.icon_accent
            } else {
                k.c.border_strong
            },
        )
        .center()
        .mt(2.0);
    if selected {
        marker = marker.child(el().size(8.0, 8.0).radius(4.0).fill(k.c.icon_accent));
    }
    row()
        .key(key)
        .role("radio")
        .label(label.to_string())
        .focusable(true)
        .focus_ring(2.0, 2.0, k.c.border_focus)
        .w_full()
        .gap(14.0)
        .items_start()
        .px(17.0)
        .py(15.0)
        .radius(11.0)
        .fill(fill)
        .border(1.5, border)
        .hover_fill(hover)
        .on_press(move |s: &mut UiState| s.panel.uninstall.select(wipe))
        .child(marker)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(label)
                        .font(option_title_font(k))
                        .color(k.c.text_base)
                        .wrap(),
                )
                .child(
                    text(description)
                        .font(option_desc_font(k))
                        .color(k.c.text_muted)
                        .wrap(),
                ),
        )
}

fn summary_row(category: &str, bytes: u64, k: &Kit) -> El {
    row()
        .w_full()
        .min_h(49.0)
        .center_y()
        .justify_between()
        .gap(12.0)
        .child(
            text(category)
                .font(body_font(k))
                .color(k.c.text_base)
                .wrap()
                .grow(1.0),
        )
        .child(
            text(small_size(bytes))
                .font(body_font(k))
                .color(k.c.text_muted),
        )
}

fn paths_view(groups: &[(String, u64, Vec<String>)], k: &Kit) -> El {
    let mut content = col().w_full().gap(12.0);
    if groups.is_empty() {
        content = content.child(hint("No files or folders were found for this plan.", k));
    }
    for (category, bytes, paths) in groups {
        let mut group = col()
            .w_full()
            .gap(4.0)
            .child(summary_row(category, *bytes, k));
        if paths.is_empty() {
            group = group.child(hint("No paths listed for this item.", k));
        }
        for path in paths {
            group = group.child(
                text(display_path(path))
                    .w_full()
                    .font(k.ty.mono)
                    .color(k.c.text_muted)
                    .wrap(),
            );
        }
        content = content.child(group);
    }
    col()
        .key("uninstall-paths-scroll")
        .w_full()
        .max_h(220.0)
        .pr(6.0)
        .scroll(ScrollSpec::default())
        .child(content)
}

// Rune may clip long unbroken Windows paths. Prefer a directory boundary.
fn display_path(mut path: &str) -> String {
    let mut out = String::new();
    while let Some((limit, _)) = path.char_indices().nth(54) {
        let cut = path[..limit]
            .rfind(['/', '\\'])
            .map(|i| i + 1)
            .filter(|i| *i > 12)
            .unwrap_or(limit);
        out.push_str(&path[..cut]);
        out.push('\n');
        path = &path[cut..];
    }
    out.push_str(path);
    out
}

fn choice_dialog(sys: &State, k: &Kit, overlays: &mut Vec<El>) {
    let mut body = col()
        .w_full()
        .px(30.0)
        .pt(27.0)
        .pb(26.0)
        .gap(8.0)
        .child(
            text("Uninstall Kova")
                .font(heading_font(k))
                .color(k.c.text_base)
                .wrap(),
        )
        .child(
            text("Kova will close, stop its background processes and remove the app, shortcuts and login startup.")
                .font(body_font(k))
                .color(k.c.text_muted)
                .wrap(),
        )
        .child(
            col()
                .w_full()
                .gap(12.0)
                .mt(10.0)
                .child(choice_card(
                    "Keep my data",
                    "Reinstall later with your settings, history, saved connections and downloaded models.",
                    !sys.wipe,
                    false,
                    k,
                ))
                .child(choice_card(
                    "Delete my Kova data",
                    "Also erase settings, chats, dictations, credentials, models, managed OpenCode state and its installed runtime. Assistant workspaces and personal skills stay intact.",
                    sys.wipe,
                    true,
                    k,
                )),
        )
        .child(
            row()
                .w_full()
                .gap(9.0)
                .items_start()
                .mt(10.0)
                .child(
                    el()
                        .size(18.0, 18.0)
                        .radius(9.0)
                        .border(1.0, k.c.icon_muted)
                        .center()
                        .child(
                            text("i")
                                .font(k.ty.small_medium)
                                .color(k.c.text_muted),
                        ),
                )
                .child(
                    text("External projects, accounts and exported backups stay intact.")
                        .font(body_font(k))
                        .color(k.c.text_muted)
                        .wrap()
                        .grow(1.0),
                ),
        );
    if let Some(error) = &sys.error {
        body = body.child(
            text(error)
                .font(body_font(k))
                .color(k.c.danger.fg)
                .wrap()
                .key("uninstall-error"),
        );
    }
    let footer = row()
        .w_full()
        .grow(1.0)
        .center_y()
        .gap(8.0)
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .on_press(|s: &mut UiState| s.panel.uninstall.cancel())
                .build(k)
                .key("uninstall-cancel"),
        )
        .child(
            Button::new("Review")
                .variant(ButtonVariant::Contrast)
                .on_press(|s: &mut UiState| s.panel.uninstall.review())
                .build(k)
                .key("uninstall-review"),
        );
    dialog("Uninstall Kova", body, footer, k, overlays);
}

fn review_dialog(sys: &State, k: &Kit, overlays: &mut Vec<El>) {
    let Some(plan) = &sys.plan else {
        return;
    };
    let wipe = sys.wipe;
    let title = if wipe {
        "Uninstall Kova and delete its data?"
    } else {
        "Uninstall Kova and keep your data?"
    };
    let description = if wipe {
        "This permanently removes the following items from this computer. You can’t undo this."
    } else {
        "Kova will stop and remove the app. Reinstall it later to use your saved settings, history and models."
    };
    let mut summary = col()
        .key("uninstall-summary")
        .w_full()
        .mt(10.0)
        .radius(10.0)
        .border(1.0, k.c.border_base)
        .px(16.0)
        .py(2.0);
    for (i, (category, bytes, _)) in plan.groups.iter().enumerate() {
        if i > 0 {
            summary = summary.child(Divider::horizontal().build(k));
        }
        summary = summary.child(summary_row(category, *bytes, k));
    }
    if plan.groups.is_empty() {
        summary = summary.child(
            row()
                .w_full()
                .min_h(49.0)
                .center_y()
                .child(hint("No files or folders were found for this plan.", k)),
        );
    }
    let disclosure = row()
        .key("uninstall-disclosure")
        .role("button")
        .label(
            if sys.show_paths {
                "Hide files and folders"
            } else {
                "Show files and folders"
            }
            .to_string(),
        )
        .focusable(true)
        .focus_ring(2.0, -2.0, k.c.border_focus)
        .radius(5.0)
        .hover_fill(k.c.hover)
        .gap(6.0)
        .mt(8.0)
        .on_press(|s: &mut UiState| s.panel.uninstall.show_paths ^= true)
        .child(
            text(if sys.show_paths {
                "Hide files and folders"
            } else {
                "Show files and folders"
            })
            .font(option_title_font(k))
            .color(k.c.text_accent),
        )
        .child(
            text(if sys.show_paths { "⌄" } else { "›" })
                .font(option_title_font(k))
                .color(k.c.text_accent),
        );
    let mut body = col()
        .w_full()
        .px(30.0)
        .pt(27.0)
        .pb(26.0)
        .gap(8.0)
        .child(
            text(title)
                .font(heading_font(k))
                .color(k.c.text_base)
                .wrap(),
        )
        .child(
            text(description)
                .font(body_font(k))
                .color(k.c.text_muted)
                .wrap(),
        )
        .child(summary)
        .child(disclosure);
    if sys.show_paths {
        body = body.child(paths_view(&plan.groups, k));
    }
    if wipe {
        body = body.child(
            rune_kit::Checkbox::new(sys.ack)
                .label("I understand my local Kova data will be permanently deleted.")
                .on_toggle(|s: &mut UiState| s.panel.uninstall.ack ^= true)
                .build(k)
                .key("uninstall-ack"),
        );
    }
    if let Some(error) = &sys.error {
        body = body.child(
            text(error)
                .font(body_font(k))
                .color(k.c.danger.fg)
                .wrap()
                .key("uninstall-error"),
        );
    }
    let can_launch = !wipe || sys.ack;
    let footer = row()
        .w_full()
        .grow(1.0)
        .center_y()
        .gap(8.0)
        .child(
            Button::new("Back")
                .on_press(|s: &mut UiState| s.panel.uninstall.back())
                .build(k)
                .key("uninstall-back"),
        )
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .on_press(|s: &mut UiState| s.panel.uninstall.cancel())
                .build(k)
                .key("uninstall-cancel"),
        )
        .child(
            Button::new(if wipe {
                "Uninstall and delete data"
            } else {
                "Uninstall Kova"
            })
            .variant(if wipe {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Contrast
            })
            .disabled(!can_launch)
            .on_press(|s: &mut UiState| s.panel.uninstall.launch())
            .build(k)
            .key("uninstall-launch"),
        );
    dialog(title, body, footer, k, overlays);
}

fn dialog(title: &str, body: El, footer: El, k: &Kit, overlays: &mut Vec<El>) {
    rune_kit::Dialog::new("uninstall-dialog", title)
        .open(true)
        .header(false)
        .close_button(false)
        .click_outside(false)
        .width(620.0)
        .fit()
        .layer_margin(24.0)
        .body_scrollable(true)
        .footer(footer)
        .footer_fill(k.c.bg_base)
        .on_close(|s: &mut UiState| s.panel.uninstall.cancel())
        .child(body)
        .build(k, overlays);
}

pub(super) fn controls(state: &UiState, k: &Kit, overlays: &mut Vec<El>, page: El) -> El {
    let sys = &state.panel.uninstall;
    let page = page.child(section_card(
        "Uninstall",
        vec![setting_row(
            "Remove Kova from this computer",
            "Choose whether to keep your local data.",
            Button::new("Uninstall Kova…")
                .variant(ButtonVariant::Danger)
                .on_press(|s: &mut UiState| s.panel.uninstall.open())
                .build(k)
                .key("uninstall-open"),
            k,
        )],
        k,
    ));
    match sys.stage {
        Stage::Closed => {}
        Stage::Choose => choice_dialog(sys, k, overlays),
        Stage::Review => review_dialog(sys, k, overlays),
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups() -> Vec<(String, u64, Vec<String>)> {
        vec![
            (
                "Kova app and startup entries".into(),
                151 * 1024 * 1024,
                vec![
                    "/usr/share/kova".into(),
                    "~/.config/autostart/kova.desktop".into(),
                ],
            ),
            (
                "Settings, saved credentials and logs".into(),
                2 * 1024 * 1024,
                vec!["~/.config/kova/config.toml".into()],
            ),
        ]
    }

    fn rendered_text(rt: &rune::Runtime<UiState>) -> String {
        rt.elements()
            .iter()
            .filter_map(|element| element.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn is_disabled(rt: &rune::Runtime<UiState>, key: &str) -> bool {
        rt.elements()
            .iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .disabled
    }

    #[test]
    fn uninstall_preferences_reviews_both_branches_without_launching() {
        for dark in [false, true] {
            let mut rt = rune::Runtime::new(
                preview_state(NavPage::Preferences),
                view,
                (980., 1400.),
                rune::Env::new(dark, 1.),
            );
            rt.frame(0.);
            assert!(rt.find("uninstall-open").is_some());
            assert!(rendered_text(&rt).contains("Remove Kova from this computer"));

            rt.click("uninstall-open");
            rt.frame(0.);
            assert_eq!(rt.state.panel.uninstall.stage, Stage::Choose);
            assert!(!rt.state.panel.uninstall.wipe);
            assert!(rt.find("uninstall-dialog-dialog").is_some());
            let text = rendered_text(&rt);
            assert!(text.contains("Uninstall Kova"));
            assert!(text.contains("Keep my data"));
            assert!(text.contains("Delete my Kova data"));
            assert!(text.contains("External projects, accounts and exported backups stay intact."));

            rt.click("uninstall-cancel");
            rt.frame(0.);
            assert_eq!(rt.state.panel.uninstall.stage, Stage::Closed);
            assert!(rt.find("uninstall-dialog-dialog").is_none());

            rt.click("uninstall-open");
            rt.frame(0.);
            rt.click("uninstall-choice-wipe");
            rt.frame(0.);
            assert!(rt.state.panel.uninstall.wipe);
            rt.click("uninstall-choice-keep");
            rt.frame(0.);
            assert!(!rt.state.panel.uninstall.wipe);

            // Keep-local-data branch.
            rt.update(|s, _| {
                s.panel
                    .uninstall
                    .apply_review(Ok(crate::uninstall::Plan::sample(groups())))
            });
            rt.frame(0.);
            assert_eq!(rt.state.panel.uninstall.stage, Stage::Review);
            let text = rendered_text(&rt);
            assert!(text.contains("Uninstall Kova and keep your data?"));
            assert!(text.contains("Kova app and startup entries"));
            assert!(text.contains("151 MB"), "{text}");
            assert!(!text.contains("/usr/share/kova"));
            assert!(rt.find("uninstall-ack").is_none());
            assert!(!is_disabled(&rt, "uninstall-launch"));

            rt.click("uninstall-disclosure");
            rt.frame(0.);
            let text = rendered_text(&rt);
            assert!(text.contains("/usr/share/kova"));
            assert!(text.contains("~/.config/kova/config.toml"));
            assert!(rt.find("uninstall-paths-scroll").is_some());

            rt.click("uninstall-back");
            rt.frame(0.);
            assert_eq!(rt.state.panel.uninstall.stage, Stage::Choose);
            assert!(rt.state.panel.uninstall.plan.is_none());

            // Wipe-data branch.
            rt.click("uninstall-choice-wipe");
            rt.frame(0.);
            rt.update(|s, _| {
                s.panel
                    .uninstall
                    .apply_review(Ok(crate::uninstall::Plan::sample(groups())))
            });
            rt.frame(0.);
            assert_eq!(rt.state.panel.uninstall.stage, Stage::Review);
            let text = rendered_text(&rt);
            assert!(text.contains("Uninstall Kova and delete its data?"));
            assert!(text.contains("This permanently removes the following items"));
            assert!(rt.find("uninstall-ack").is_some());
            assert!(is_disabled(&rt, "uninstall-launch"));
            rt.click("uninstall-ack");
            rt.frame(0.);
            assert!(rt.state.panel.uninstall.ack);
            assert!(!is_disabled(&rt, "uninstall-launch"));

            rt.click("uninstall-disclosure");
            rt.frame(0.);
            assert!(rendered_text(&rt).contains("~/.config/autostart/kova.desktop"));

            // Preview failure stays on the choice step and shows the error.
            rt.click("uninstall-back");
            rt.frame(0.);
            rt.update(|s, _| {
                s.panel
                    .uninstall
                    .apply_review(Err(anyhow::anyhow!("Cannot scan Kova files")));
            });
            rt.frame(0.);
            assert_eq!(rt.state.panel.uninstall.stage, Stage::Choose);
            assert!(rendered_text(&rt).contains("Cannot scan Kova files"));
            assert!(rt.find("uninstall-error").is_some());

            rt.click("uninstall-cancel");
            rt.frame(0.);
            assert_eq!(rt.state.panel.uninstall.stage, Stage::Closed);
        }
    }

    #[test]
    fn uninstall_dialog_renders_in_compact_window() {
        for dark in [false, true] {
            let mut state = preview_state(NavPage::Preferences);
            state.panel.uninstall.open();
            let mut rt = rune::Runtime::new(state, view, (890., 530.), rune::Env::new(dark, 1.));
            rt.frame(0.);
            assert!(rt.find("uninstall-dialog-dialog").is_some());
            assert!(rendered_text(&rt).contains("Keep my data"));
            assert!(rt.find("uninstall-review").is_some());
        }
    }
}
