//! Native Windows window icons.
//!
//! `build.rs` embeds `assets/kova.ico` as resource id 1, which Explorer uses for
//! the executable and pins. Rune's `App::on_window` calls [`apply`] on the UI
//! thread whenever a native window is created, so the same resource is loaded at
//! the window's DPI and installed in both icon slots with `WM_SETICON` for the
//! title bar, taskbar and Alt+Tab.

use rune::raw_window_handle::RawWindowHandle;
use windows_sys::Win32::{
    Foundation::{HINSTANCE, HWND},
    UI::{
        HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi},
        WindowsAndMessaging::{
            GWLP_HINSTANCE, GetSystemMetrics, GetWindowLongPtrW, HICON, ICON_BIG, ICON_SMALL,
            IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON,
            SM_CYSMICON, SYSTEM_METRICS_INDEX, SendMessageW, WM_SETICON,
        },
    },
};

/// Resource id of the `ICON` statement in `assets/kova.rc`.
const ICON_RESOURCE: u16 = 1;
/// Largest image stored in `assets/kova.ico`.
const MAX_ICON_PX: i32 = 256;

/// Install the executable's Kova icon on a newly created native window.
///
/// Pass this directly to `rune::App::on_window`; Rune runs it on the UI thread.
pub fn apply(window: &rune::WindowHandle) {
    let result = window.with_raw_handle(|raw| {
        let RawWindowHandle::Win32(handle) = raw.as_raw() else {
            return;
        };
        let hwnd = handle.hwnd.get() as HWND;
        let hinstance = handle
            .hinstance
            .map(|instance| instance.get() as HINSTANCE)
            .unwrap_or_else(|| unsafe { GetWindowLongPtrW(hwnd, GWLP_HINSTANCE) as HINSTANCE });
        set_icons(hwnd, hinstance);
    });
    if let Err(error) = result {
        tracing::warn!("could not set the Kova window icon: {error}");
    }
}

fn set_icons(hwnd: HWND, hinstance: HINSTANCE) {
    // GetDpiForWindow returns 0 when the window has no DPI yet; metric() then
    // falls back to the system metrics.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let small = load_icon(hinstance, dpi, SM_CXSMICON, SM_CYSMICON, "small");
    let big = load_icon(hinstance, dpi, SM_CXICON, SM_CYICON, "big");

    for (slot, icon) in [(ICON_SMALL, small), (ICON_BIG, big)] {
        if let Some(icon) = icon {
            // SAFETY: hwnd is the live window from with_raw_handle, and the
            // LR_SHARED handle remains valid for the process lifetime.
            unsafe {
                SendMessageW(hwnd, WM_SETICON, slot as usize, icon as isize);
            }
        }
    }
}

fn load_icon(
    hinstance: HINSTANCE,
    dpi: u32,
    width_metric: SYSTEM_METRICS_INDEX,
    height_metric: SYSTEM_METRICS_INDEX,
    label: &str,
) -> Option<HICON> {
    let width = metric(dpi, width_metric);
    let height = metric(dpi, height_metric);
    // SAFETY: numeric resource ids are passed as MAKEINTRESOURCE pointers;
    // ICON_RESOURCE is compiled into the executable and hinstance is this
    // window's module.
    let icon = unsafe {
        LoadImageW(
            hinstance,
            ICON_RESOURCE as usize as *const u16,
            IMAGE_ICON,
            width,
            height,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
    };
    if icon.is_null() {
        let error = std::io::Error::last_os_error();
        tracing::warn!("could not load the {label} Kova icon ({width}x{height}): {error}");
        None
    } else {
        Some(icon)
    }
}

fn metric(dpi: u32, index: SYSTEM_METRICS_INDEX) -> i32 {
    // SAFETY: index is one of the SM_CX*/SM_CY* constants above.
    let value = if dpi != 0 {
        unsafe { GetSystemMetricsForDpi(index, dpi) }
    } else {
        unsafe { GetSystemMetrics(index) }
    };
    value.clamp(1, MAX_ICON_PX)
}
