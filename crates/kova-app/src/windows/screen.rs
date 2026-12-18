use super::{CaptureTarget, CapturedImage, DynamicImage, RgbaImage, encode_normalized_jpeg};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::*,
    Storage::Xps::PrintWindow,
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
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

pub fn monitors() -> Vec<String> {
    unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        if let Some((name, _)) = info(m) {
            // SAFETY: EnumDisplayMonitors calls us synchronously with the list below.
            unsafe { &mut *(data as *mut Vec<String>) }.push(name);
        }
        1
    }
    let mut names = Vec::new();
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(collect), &raw mut names as LPARAM) };
    names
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
