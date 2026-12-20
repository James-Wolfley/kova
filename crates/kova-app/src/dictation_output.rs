//! Local dictation delivery. Only window identifiers cross the recording boundary.

const COPIED: &str = "Copied to clipboard.";
const MANUAL: &str = "Copied to clipboard. Paste manually in your app.";

/// Capture the foreground window without retaining titles or application names.
pub fn target() -> Option<String> {
    platform::target()
}

pub fn deliver(
    text: &str,
    paste: bool,
    original: Option<&str>,
    keep: bool,
    submit: bool,
    signature_break: Option<usize>,
) -> Result<&'static str, String> {
    if text.trim().is_empty() || text.contains('\0') {
        return Err("No usable dictation to copy.".into());
    }

    // X11 serves clipboard requests from the owning process. Keep the handle
    // alive between deliveries. On Windows dropping it releases OpenClipboard.
    #[cfg(target_os = "linux")]
    static OWNER: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);
    let copy_error = |_| "Couldn't copy dictation to the clipboard.".to_string();
    let mut clipboard = arboard::Clipboard::new().map_err(copy_error)?;
    let prior = if paste && !keep {
        clipboard.get_text().ok()
    } else {
        None
    };
    clipboard.set_text(text).map_err(copy_error)?;
    #[cfg(target_os = "linux")]
    {
        *OWNER.lock().unwrap_or_else(|e| e.into_inner()) = Some(clipboard);
    }
    #[cfg(not(target_os = "linux"))]
    drop(clipboard);

    let unchanged = || {
        arboard::Clipboard::new()
            .and_then(|mut c| c.get_text())
            .as_deref()
            .ok()
            == Some(text)
    };
    let mut sent = false;
    let status = after_copy(text, signature_break, paste, original, |id| {
        // Don't send a paste shortcut if another app has replaced our text.
        sent = unchanged() && platform::shortcut(id, false);
        sent
    });
    if !sent {
        return Ok(status);
    }
    std::thread::sleep(std::time::Duration::from_millis(220));
    let entered = submit && unchanged() && original.is_some_and(|id| platform::shortcut(id, true));
    if let Some(old) = prior
        && unchanged()
    {
        arboard::Clipboard::new()
            .and_then(|mut c| c.set_text(old))
            .map_err(|_| "Paste requested. Couldn't restore clipboard text.".to_string())?;
    }
    Ok(if entered {
        "Sent paste and Enter."
    } else if submit {
        "Paste requested. Skipped Enter."
    } else {
        "Sent the paste shortcut."
    })
}

fn after_copy(
    text: &str,
    signature_break: Option<usize>,
    paste: bool,
    original: Option<&str>,
    send: impl FnOnce(&str) -> bool,
) -> &'static str {
    if !paste {
        return COPIED;
    }
    // Only Kova's own separator may pass. Never infer it from a matching suffix.
    if text
        .char_indices()
        .any(|(i, c)| {
            (c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
                && !(c == '\n' && Some(i) == signature_break && i > 0 && i + 1 < text.len())
        })
    {
        return MANUAL;
    }
    if original.filter(|id| !id.is_empty()).is_some_and(send) {
        "Copied to clipboard and sent the paste shortcut."
    } else {
        MANUAL
    }
}

fn eligible(class: &str) -> bool {
    let class = class.trim().to_ascii_lowercase();
    !class.is_empty()
        && ![
            "term",
            "console",
            "cascadia_hosting_window_class",
            "konsole",
            "kitty",
            "alacritty",
            "ghostty",
            "foot",
            "tilix",
            "guake",
            "yakuake",
            "putty",
            "mintty",
            "powershell",
            "warp",
            "tabby",
            "hyper.exe",
            "rio.exe",
        ]
        .iter()
        .any(|name| class.contains(name))
        && !matches!(
            class.as_str(),
            "st" | "st-256color" | "rio" | "hyper" | "cmd"
        )
}

#[cfg(target_os = "linux")]
mod platform {
    use super::eligible;
    use std::{env, process::Command};

    fn run(program: &str, args: &[&str]) -> Option<String> {
        let output = Command::new(program).args(args).output().ok()?;
        output.status.success().then_some(())?;
        Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
    }

    fn hypr_id(json: &str) -> Option<String> {
        let window: serde_json::Value = serde_json::from_str(json).ok()?;
        let address = window["address"].as_str()?.strip_prefix("0x")?;
        let id = usize::from_str_radix(address, 16).ok()?;
        (id != 0 && eligible(window["class"].as_str()?)).then(|| format!("hypr:0x{id:x}"))
    }

    pub(super) fn target() -> Option<String> {
        if env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            return hypr_id(&run("hyprctl", &["-j", "activewindow"])?);
        }
        // XWayland can report a stale X11 focus while a native client is active.
        if env::var_os("WAYLAND_DISPLAY").is_some()
            || env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")
            || env::var_os("DISPLAY").is_none()
        {
            return None;
        }
        let window = run("xdotool", &["getwindowfocus"])?;
        let id = window.parse::<u32>().ok()?;
        let classes = run("xprop", &["-id", &window, "WM_CLASS"])?;
        let (_, values) = classes.split_once(" = ")?;
        let safe = values
            .split(',')
            .all(|v| eligible(v.trim().trim_matches('"')));
        (id > 1 && safe).then(|| format!("x11:{id}"))
    }

    pub(super) fn shortcut(original: &str, enter: bool) -> bool {
        let (mods, key) = if enter { ("", "Return") } else { ("CTRL", "v") };
        let Some(current) = target().filter(|id| id == original) else {
            return false;
        };
        if let Some(address) = current.strip_prefix("hypr:") {
            // Check focus inside the compositor as well. Only the canonical
            // numeric address from hypr_id is interpolated, never dictation.
            let script = format!(
                r#"local w = hl.get_active_window()
assert(w and w.address == "{address}", "focus changed")
local result = hl.dispatch(hl.dsp.send_shortcut({{mods="{mods}", key="{key}", window=w}}))
assert(result ~= false and (type(result) ~= "table" or result.ok), "shortcut failed")"#
            );
            match run("hyprctl", &["eval", &script]).as_deref() {
                Some("ok") => true,
                // Legacy Hyprland has no Lua evaluator. Never retry a shortcut
                // after an ambiguous response from an existing evaluator.
                Some("unknown request" | "eval is only supported with the lua config manager")
                    if target().as_deref() == Some(original) =>
                {
                    let args = format!("{mods},{key},address:{address}");
                    run("hyprctl", &["dispatch", "sendshortcut", &args]).as_deref() == Some("ok")
                }
                _ => false,
            }
        } else if let Some(window) = current.strip_prefix("x11:") {
            run("xdotool", &["getwindowfocus"]).as_deref() == Some(window)
                && run(
                    "xdotool",
                    &[
                        "key",
                        "--window",
                        window,
                        if enter { "Return" } else { "ctrl+v" },
                    ],
                )
                .is_some()
        } else {
            false
        }
    }

    #[test]
    fn hyprland_keeps_only_a_valid_address() {
        assert_eq!(
            hypr_id(r#"{"address":"0x12ab","class":"editor","title":"private"}"#).as_deref(),
            Some("hypr:0x12ab")
        );
        for json in [
            "{}",
            r#"{"address":"0x0","class":"editor"}"#,
            r#"{"address":"0x1,extra","class":"editor"}"#,
            r#"{"address":"0x12ab","class":"kitty"}"#,
        ] {
            assert_eq!(hypr_id(json), None);
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::eligible;
    use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

    pub(super) fn target() -> Option<String> {
        // SAFETY: handles are borrowed and all output buffers live through each call.
        unsafe {
            let window = GetForegroundWindow();
            if window.is_null() {
                return None;
            }
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(window, &mut pid);
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            if thread == 0
                || GetGUIThreadInfo(thread, &mut info) == 0
                || info.hwndActive != window
                || info.hwndFocus.is_null()
            {
                return None;
            }
            for handle in [window, info.hwndFocus] {
                let mut class = [0u16; 256];
                let len = GetClassNameW(handle, class.as_mut_ptr(), class.len() as i32);
                if !eligible(&String::from_utf16_lossy(&class[..len as usize])) {
                    return None;
                }
            }
            Some(format!("{pid}:{window:p}:{:p}", info.hwndFocus))
        }
    }

    pub(super) fn shortcut(original: &str, enter: bool) -> bool {
        fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                        ..Default::default()
                    },
                },
            }
        }
        let keys = [
            key(VK_CONTROL, false),
            key(VK_V, false),
            key(VK_V, true),
            key(VK_CONTROL, true),
        ];
        let submit = [key(VK_RETURN, false), key(VK_RETURN, true)];
        let keys: &[INPUT] = if enter { &submit } else { &keys };
        // SAFETY: SendInput gets one contiguous array of initialized INPUT records.
        unsafe {
            if [
                VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_V, VK_RETURN,
            ]
            .into_iter()
            .any(|vk| GetAsyncKeyState(vk.into()) < 0)
                || target().as_deref() != Some(original)
            {
                return false;
            }
            let sent = SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32);
            if sent > 0 && sent < keys.len() as u32 {
                let up = &keys[keys.len() / 2..];
                SendInput(up.len() as u32, up.as_ptr(), size_of::<INPUT>() as i32);
            }
            sent == keys.len() as u32
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    pub(super) fn target() -> Option<String> {
        None
    }

    pub(super) fn shortcut(_: &str, _: bool) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_only_or_unsafe_text_never_sends_keys() {
        let never = |_: &str| -> bool { panic!("unexpected paste") };
        assert_eq!(after_copy("hello", None, false, Some("1"), never), COPIED);
        assert_eq!(after_copy("hello", None, true, None, never), MANUAL);
        for text in [
            "cmd\n",
            "cmd\r",
            "a\tb",
            "\x1b[200~",
            "a\u{2028}b",
            "\u{2029}",
        ] {
            assert_eq!(after_copy(text, None, true, Some("1"), never), MANUAL);
        }
        for text in ["a\nb\nc", "a\rb", "a\n", "a\nb\t", "a\nb\u{2029}"] {
            assert_eq!(after_copy(text, Some(1), true, Some("1"), never), MANUAL);
        }
    }

    #[test]
    fn signed_messages_are_eligible_in_desktop_editors() {
        for class in ["ai.opencode.desktop", "firefox", "brave-browser", "discord", "org.gnome.TextEditor"] {
            assert!(eligible(class));
            let target = "hypr:0x123";
            let paste = |id: &str| id == target;
            let signed = "Hello.\nDictated with Kova";
            assert_eq!(after_copy(signed, None, true, Some(target), paste), MANUAL);
            assert!(after_copy(signed, Some(6), true, Some(target), paste).contains("sent"));
            assert!(after_copy("Hello. Dictated with Kova", None, true, Some(target), paste).contains("sent"));
        }
    }

    #[test]
    fn paste_requires_the_original_window() {
        let send = |id: &str| id == "2";
        assert_eq!(after_copy("hello", None, true, Some("1"), send), MANUAL);
        assert!(after_copy("café", None, true, Some("2"), send).contains("sent"));
    }

    #[test]
    fn unknown_and_terminal_classes_are_clipboard_only() {
        for class in [
            "",
            "ConsoleWindowClass",
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "org.gnome.Terminal",
            "com.mitchellh.ghostty",
            "Alacritty",
            "kitty",
        ] {
            assert!(!eligible(class));
        }
        assert!(eligible("Notepad"));
    }
}
