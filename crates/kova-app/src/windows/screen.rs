use super::{
    CaptureTarget, CapturedImage, DynamicImage, MonitorInfo, RgbaImage, encode_normalized_jpeg,
};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::*,
    Storage::Xps::PrintWindow,
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            SetThreadDpiAwarenessContext,
        },
        WindowsAndMessaging::{GetCursorPos, GetForegroundWindow, GetWindowRect},
    },
};

fn info(handle: HMONITOR) -> Option<(String, RECT)> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: monitorInfo is the first field of MONITORINFOEXW.
    if unsafe { GetMonitorInfoW(handle, &raw mut info.monitorInfo) } == 0 {
        return None;
    }
    let name = String::from_utf16_lossy(&info.szDevice);
    Some((
        name.trim_end_matches('\0').into(),
        info.monitorInfo.rcMonitor,
    ))
}

fn monitor_entries() -> Vec<(HMONITOR, String, RECT)> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> i32 {
        if let Some((name, rect)) = info(monitor) {
            // SAFETY: EnumDisplayMonitors calls us synchronously with the list below.
            unsafe { &mut *(data as *mut Vec<(HMONITOR, String, RECT)>) }
                .push((monitor, name, rect));
        }
        1
    }
    let mut entries = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(collect),
            &raw mut entries as LPARAM,
        )
    };
    entries
}

pub fn cursor() -> Option<(String, RECT)> {
    let mut pos = POINT::default();
    // SAFETY: pos is initialized and writable.
    unsafe {
        if GetCursorPos(&mut pos) == 0 {
            return None;
        }
        info(MonitorFromPoint(pos, MONITOR_DEFAULTTONEAREST))
    }
}

pub fn monitor_layout() -> Result<Vec<MonitorInfo>, String> {
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let result = monitor_layout_inner();
    if !previous.is_null() {
        unsafe { SetThreadDpiAwarenessContext(previous) };
    }
    result
}

fn monitor_layout_inner() -> Result<Vec<MonitorInfo>, String> {
    let entries = monitor_entries();
    if entries.is_empty() {
        return Err("No active monitors were found.".into());
    }
    let mut cursor_pos = POINT::default();
    let cursor_monitor = if unsafe { GetCursorPos(&mut cursor_pos) } != 0 {
        Some(unsafe { MonitorFromPoint(cursor_pos, MONITOR_DEFAULTTONEAREST) })
    } else {
        None
    };
    let mut layout = Vec::with_capacity(entries.len());
    for (handle, name, rect) in entries {
        let physical_width = rect.right - rect.left;
        let physical_height = rect.bottom - rect.top;
        if physical_width <= 0 || physical_height <= 0 {
            continue;
        }
        // Per-display scaling of origins would overlap adjacent mixed-DPI displays.
        layout.push(MonitorInfo {
            id: name,
            x: rect.left,
            y: rect.top,
            width: physical_width,
            height: physical_height,
            cursor: cursor_monitor.map(|cursor_handle| cursor_handle == handle),
        });
    }
    if layout.is_empty() {
        Err("No active monitors with valid bounds were found.".into())
    } else {
        Ok(layout)
    }
}

fn monitor_by_name(name: &str) -> Result<(String, RECT), String> {
    monitor_entries()
        .into_iter()
        .find(|(_, monitor_name, _)| monitor_name == name)
        .map(|(_, monitor_name, rect)| (monitor_name, rect))
        .ok_or_else(|| format!("Monitor '{name}' was not found."))
}

pub fn capture(target: CaptureTarget, max_width: u32) -> Result<CapturedImage, String> {
    // Keep coordinate queries and pixel copies in the same physical coordinate system.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let result = pixels(target);
    if !previous.is_null() {
        unsafe { SetThreadDpiAwarenessContext(previous) };
    }
    let (image, label) = result?;
    encode_normalized_jpeg(DynamicImage::ImageRgba8(image), max_width, label)
}

fn pixels(target: CaptureTarget) -> Result<(RgbaImage, String), String> {
    let mut window: HWND = null_mut();
    let (label, rect) = match target {
        CaptureTarget::CursorMonitor => cursor().ok_or("cannot locate cursor monitor")?,
        CaptureTarget::ActiveWindow => {
            let mut rect = RECT::default();
            window = unsafe { GetForegroundWindow() };
            if window.is_null() || unsafe { GetWindowRect(window, &mut rect) } == 0 {
                return Err("no active window".into());
            }
            ("Active window".into(), rect)
        }
        CaptureTarget::Monitor(name) => {
            let (found_name, rect) = monitor_by_name(&name)?;
            (format!("Monitor {found_name}"), rect)
        }
    };
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > 64_000_000 {
        return Err("invalid screenshot dimensions".into());
    }
    let mut bitmap = BITMAPINFO::default();
    bitmap.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let mut bytes = vec![0u8; (w * h * 4) as usize];
    // SAFETY: the top-down 32-bit DIB has exactly w*4 bytes per row. Restore
    // the DC selection before reading and freeing the bitmap on every path.
    let ok = unsafe {
        let desktop = GetDC(null_mut());
        if desktop.is_null() {
            return Err("desktop unavailable".into());
        }
        let dc = CreateCompatibleDC(desktop);
        let image = CreateCompatibleBitmap(desktop, w, h);
        let mut ok = false;
        if !dc.is_null() && !image.is_null() {
            let old = SelectObject(dc, image);
            if !old.is_null() {
                PatBlt(dc, 0, 0, w, h, BLACKNESS);
                let copied = if window.is_null() {
                    BitBlt(
                        dc,
                        0,
                        0,
                        w,
                        h,
                        desktop,
                        rect.left,
                        rect.top,
                        SRCCOPY | CAPTUREBLT,
                    )
                } else {
                    // Never fall back to desktop pixels for an active-window request.
                    PrintWindow(window, dc, 2) // PW_RENDERFULLCONTENT
                };
                SelectObject(dc, old);
                ok = copied != 0
                    && GetDIBits(
                        dc,
                        image,
                        0,
                        h as u32,
                        bytes.as_mut_ptr().cast(),
                        &mut bitmap,
                        DIB_RGB_COLORS,
                    ) == h;
            }
        }
        if !image.is_null() {
            DeleteObject(image);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        ReleaseDC(null_mut(), desktop);
        ok
    };
    if !ok {
        return Err("Windows could not capture this surface".into());
    }
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    let image = RgbaImage::from_raw(w as u32, h as u32, bytes).ok_or("invalid screenshot")?;
    Ok((image, label))
}
