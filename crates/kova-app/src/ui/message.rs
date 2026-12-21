//! One layout for chat, compact chat, and the floating conversation.
use super::*;

pub(crate) struct Message {
    role: TurnRole,
    width: f32,
}

impl Message {
    pub(crate) fn new(role: TurnRole, available: f32) -> Self {
        Self {
            role,
            width: available.max(1.),
        }
    }

    pub(crate) fn label(&self, k: &Kit) -> El {
        let (label, color) = match self.role {
            TurnRole::User => ("You", k.c.text_base),
            TurnRole::Assistant => ("Kova", k.c.text_accent),
            TurnRole::System => ("System", k.c.text_muted),
        };
        text(label).font(k.ty.ui_medium).color(color)
    }

    pub(crate) fn row(&self, key: String, contents: El) -> El {
        col().key(key).w_full().min_w(0.).py(6.).child(contents)
    }

    // Right-align the block, not its lines. Rune gives short text its intrinsic
    // width and shrinks longer text to the row, where it wraps from the left.
    pub(crate) fn body(&self, source: &str, body: El) -> El {
        if source.trim().contains('\n') {
            return body.w_full();
        }
        let line = row().w_full().min_w(0.);
        let line = if self.role == TurnRole::User { line.justify_end() } else { line };
        line.child(col().min_w(0.).max_w(self.width).child(body))
    }

    pub(crate) fn markdown(
        &self,
        source: &str,
        key: String,
        images: &Arc<ImageCache>,
        loaded: &Arc<Mutex<HashMap<String, Image>>>,
        k: &Kit,
        overlay_alpha: Option<f32>,
    ) -> El {
        let width = self.width;
        let style = kova_markdown_style(k, width, overlay_alpha.unwrap_or(1.));
        let cache = Arc::clone(images);
        let store = Arc::clone(loaded);
        let mut md = Markdown::new(source)
            .images(move |src| resolve_chat_image(&cache, &store, src))
            .image_frame(move |_el, frame| {
                let (w, h) = if let Some([iw, ih]) = frame.image.size() {
                    let iw = iw.max(1) as f32;
                    let scale = (width / iw).min(1.);
                    (iw * scale, ih.max(1) as f32 * scale)
                } else {
                    (width, width * 0.5625)
                };
                el().role("image")
                    .label(if frame.alt.is_empty() {
                        "Image preview"
                    } else {
                        frame.alt
                    })
                    .w(w)
                    .h(h)
                    .pixels_fit(frame.image.pixels(), SurfaceFit::Fit)
                    .radius(6.)
            });
        if overlay_alpha.is_none() {
            md = md.on_link(|_s: &mut UiState, url| open_external_url(url));
        } else if self.role == TurnRole::Assistant {
            md = md.reveal(0.18);
        }
        self.body(source, md.render(&style).key(key).min_w(0.).max_w(width))
    }
}
