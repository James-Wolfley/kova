//! Stroke icons for the control panel, on a common 24-point grid.
use rune::Icon;
macro_rules! glyph {
    ($name:ident, $path:literal) => {
        pub static $name: Icon = Icon {
            name: concat!("kova-", stringify!($name)),
            view: 24.,
            body: concat!(r#"<path fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" d=""#, $path, r#""/>"#),
        };
    };
}
glyph!(
    GENERAL,
    "M3 6h4m4 0h10M3 17h10m4 0h4M7 3v6h4V3ZM13 14v6h4v-6Z"
);
glyph!(CHAT, "M5 4h14q2 0 2 2v10q0 2-2 2H9l-6 4V6q0-2 2-2Z");
glyph!(
    TASKS,
    "M9 5H6Q4 5 4 7v13h16V7q0-2-2-2h-3M9 3h6v4H9ZM8 14l3 3 5-6"
);
glyph!(
    LISTENING,
    "M9 5a3 3 0 0 1 6 0v6a3 3 0 0 1-6 0ZM5 10v1a7 7 0 0 0 14 0v-1M12 18v4"
);
glyph!(VOICE, "M2 10v4m4-8v12m4-15v18m4-14v10m4-12v14m4-9v4");
glyph!(OPENCODE, "M3 4h18v16H3ZM7 9l3 3-3 3m6 0h4");
glyph!(SYSTEM, "M3 4h18v13H3ZM8 21h8m-4-4v4");
glyph!(
    KEYBOARD,
    "M2 5h20v14H2ZM6 9h.1M10 9h.1m4 0h.1m4 0h.1M6 12h.1m4 0h.1m4 0h.1m4 0h.1M8 15h8"
);
glyph!(
    OUTPUT,
    "M4 13v-2a8 8 0 0 1 16 0v2M4 12h4v8H6q-2 0-2-2ZM20 12h-4v8h2q2 0 2-2Z"
);
glyph!(OVERLAY, "M3 4h18v16H3Zm9 8h6v5h-6Z");
glyph!(POWER, "M12 2v9M6 5a9 9 0 1 0 12 0");
glyph!(ARROW, "M9 6l6 6-6 6");
glyph!(
    SKILLS,
    "M4 4h6a3 3 0 1 1 5 0h5v6a3 3 0 1 0 0 5v5h-6a3 3 0 1 0-5 0H4v-6a3 3 0 1 1 0-5Z"
);
glyph!(VOCAB, "M4 5H2v14h2M20 5h2v14h-2M7 17l5-11 5 11M9 14h6");
glyph!(PRIVACY, "M12 2l8 3v6q0 7-8 11-8-4-8-11V5ZM9 12l2 2 4-5");
glyph!(BACK, "M15 6l-6 6 6 6");
glyph!(SEARCH, "M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0ZM15 15l6 6");
glyph!(FOLDER, "M3 5h7l2 3h9v12H3Z");
glyph!(STORAGE, "M3 15l3-10h12l3 10v5H3ZM3 15h18M7 17.5h1");
glyph!(
    APPEARANCE,
    "M12 2a10 10 0 1 0 0 20 10 10 0 1 0 0-20ZM12 2v20"
);
glyph!(DIAGNOSTICS, "M2 12h5l3-9 4 18 3-9h5");
glyph!(
    CONNECTION,
    "M9 15l6-6M10 6l2-2a6 6 0 0 1 8 8l-2 2M6 10l-2 2a6 6 0 0 0 8 8l2-2"
);
glyph!(
    MODE,
    "M4 12a8 8 0 1 0 16 0 8 8 0 1 0-16 0M8 12a4 4 0 1 0 8 0 4 4 0 1 0-8 0"
);
