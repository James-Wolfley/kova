use std::{
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
};

use kova_core::{RuntimeSnapshot, VoicePhase};
use tokio::sync::watch;
use tracing::debug;
use windows_sys::Win32::{
    Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM},
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Shell::{
            NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
            NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
            DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
            GetSystemMetrics, ICONINFO, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
            MSG, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
            SM_CXSMICON, SM_CYSMICON, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD,
            TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
            WM_DESTROY, WM_NULL, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
        },
    },
};

use super::{
    IconImage, TrayAction, TrayMenuItem, TrayState, activate_action, next_animation_tick,
    render_icon, run_action,
};
use crate::ipc::ControlHandler;

const TRAY_ICON_ID: u32 = 1;
const WM_APP_TRAY: u32 = WM_APP + 1;
const WM_APP_UPDATE: u32 = WM_APP + 2;
const WM_APP_TICK: u32 = WM_APP + 3;
const WM_APP_SHUTDOWN: u32 = WM_APP + 4;
const NIN_KEYSELECT: u32 = 1025;
const MAX_ICON_PX: i32 = 256;
const TIP_UNITS: usize = 128;

pub fn spawn_tray(
    handler: Arc<dyn ControlHandler>,
    mut rx: watch::Receiver<RuntimeSnapshot>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let initial = rx.borrow().clone();
        let runtime = tokio::runtime::Handle::current();
        let pending = Arc::new(Mutex::new(None));
        let (startup_tx, startup_rx) = tokio::sync::oneshot::channel::<Result<isize, String>>();

        let thread_handler = handler.clone();
        let thread_runtime = runtime.clone();
        let thread_pending = pending.clone();
        let thread = std::thread::Builder::new()
            .name("kova-tray".into())
            .spawn(move || {
                if let Err(error) = run_tray_thread(
                    initial,
                    thread_handler,
                    thread_runtime,
                    thread_pending,
                    startup_tx,
                ) {
                    debug!(error = %error, "System tray unavailable; running headless");
                }
            });
        let thread = match thread {
            Ok(thread) => thread,
            Err(error) => {
                debug!(error = %error, "System tray unavailable; running headless");
                return;
            }
        };

        let hwnd = match startup_rx.await {
            Ok(Ok(hwnd)) => hwnd,
            Ok(Err(_)) => {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = thread.join();
                })
                .await;
                return;
            }
            Err(_) => {
                debug!("System tray thread stopped before startup");
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = thread.join();
                })
                .await;
                return;
            }
        };

        // Dropping this guard, including when the async task is cancelled
        // during daemon shutdown, wakes the tray thread to remove the icon and
        // destroy its hidden window on the owning thread.
        struct Shutdown {
            hwnd: isize,
        }
        impl Drop for Shutdown {
            fn drop(&mut self) {
                unsafe {
                    PostMessageW(self.hwnd as HWND, WM_APP_SHUTDOWN, 0, 0);
                }
            }
        }
        let shutdown = Shutdown { hwnd };

        let mut tick = super::animation_timer();
        loop {
            let animate = next_animation_tick(&rx);
            tokio::select! {
                result = rx.changed() => {
                    if result.is_err() {
                        break;
                    }
                    let snapshot = rx.borrow().clone();
                    if !post_update(hwnd, &pending, snapshot) {
                        debug!("System tray window closed; stopping tray updates");
                        break;
                    }
                }
                _ = tick.tick(), if animate => {
                    let posted = unsafe {
                        PostMessageW(hwnd as HWND, WM_APP_TICK, 0, 0)
                    };
                    if posted == 0 {
                        break;
                    }
                }
            }
        }

        drop(shutdown);
        let _ = tokio::task::spawn_blocking(move || {
            let _ = thread.join();
        })
        .await;
    })
}

fn post_update(
    hwnd: isize,
    pending: &Arc<Mutex<Option<RuntimeSnapshot>>>,
    snapshot: RuntimeSnapshot,
) -> bool {
    let Ok(mut slot) = pending.lock() else {
        return false;
    };
    *slot = Some(snapshot);
    drop(slot);
    unsafe { PostMessageW(hwnd as HWND, WM_APP_UPDATE, 0, 0) != 0 }
}

fn run_tray_thread(
    initial: RuntimeSnapshot,
    handler: Arc<dyn ControlHandler>,
    runtime: tokio::runtime::Handle,
    pending: Arc<Mutex<Option<RuntimeSnapshot>>>,
    startup: tokio::sync::oneshot::Sender<Result<isize, String>>,
) -> anyhow::Result<()> {
    let hinstance = unsafe { GetModuleHandleW(null()) };
    if hinstance.is_null() {
        let message = format!(
            "GetModuleHandleW failed: {}",
            std::io::Error::last_os_error()
        );
        let _ = startup.send(Err(message.clone()));
        return Err(anyhow::anyhow!(message));
    }

    let taskbar_created = unsafe { RegisterWindowMessageW(windows_sys::w!("TaskbarCreated")) };

    let class_name = windows_sys::w!("KovaTrayWindow");
    let window_name = windows_sys::w!("Kova");
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name,
        hIconSm: null_mut(),
    };
    let registered = unsafe { RegisterClassExW(&class) };
    if registered == 0 {
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            let message = format!("RegisterClassExW failed with error {error}");
            let _ = startup.send(Err(message.clone()));
            return Err(anyhow::anyhow!(message));
        }
    }

    // Hidden, non-activating top-level tool window. It is never shown and
    // receives TaskbarCreated broadcasts so Explorer restarts restore the icon.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            window_name,
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        let message = format!(
            "CreateWindowExW failed: {}",
            std::io::Error::last_os_error()
        );
        let _ = startup.send(Err(message.clone()));
        return Err(anyhow::anyhow!(message));
    }

    let mut host = TrayHostState::new(
        TrayState::new(initial),
        handler,
        runtime,
        pending,
        taskbar_created,
    );
    if !host.refresh(hwnd, true) {
        host.cleanup(hwnd);
        unsafe {
            DestroyWindow(hwnd);
        }
        let message = "Could not add the notification-area icon".to_string();
        let _ = startup.send(Err(message.clone()));
        return Err(anyhow::anyhow!(message));
    }

    if startup.send(Ok(hwnd as isize)).is_err() {
        // The async task was cancelled before startup completed.
        host.cleanup(hwnd);
        unsafe {
            DestroyWindow(hwnd);
        }
        return Ok(());
    }

    HOST.set(Some(host));
    let mut message = MSG::default();
    loop {
        let result = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    if let Some(mut host) = HOST.take() {
        host.cleanup(hwnd);
        unsafe {
            DestroyWindow(hwnd);
        }
    }
    Ok(())
}

struct TrayHostState {
    state: TrayState,
    handler: Arc<dyn ControlHandler>,
    runtime: tokio::runtime::Handle,
    pending: Arc<Mutex<Option<RuntimeSnapshot>>>,
    taskbar_created: u32,
    icon: Option<windows_sys::Win32::UI::WindowsAndMessaging::HICON>,
    icon_key: Option<(VoicePhase, u8)>,
    icon_size: u32,
    tip: [u16; TIP_UNITS],
    added: bool,
}

impl TrayHostState {
    fn new(
        state: TrayState,
        handler: Arc<dyn ControlHandler>,
        runtime: tokio::runtime::Handle,
        pending: Arc<Mutex<Option<RuntimeSnapshot>>>,
        taskbar_created: u32,
    ) -> Self {
        Self {
            state,
            handler,
            runtime,
            pending,
            taskbar_created,
            icon: None,
            icon_key: None,
            icon_size: system_icon_size(),
            tip: [0; TIP_UNITS],
            added: false,
        }
    }

    fn refresh(&mut self, hwnd: HWND, update_tip: bool) -> bool {
        let phase = self.state.phase();
        let frame = self.state.frame;
        let key = (phase, frame);

        if self.icon_key != Some(key) {
            if let Some(image) = render_icon(phase, frame, self.icon_size) {
                match create_icon(&image) {
                    Some(new_icon) => {
                        if self.added {
                            let data = notify_data(hwnd, NIF_ICON, new_icon, &self.tip);
                            let modified = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0;
                            if modified {
                                if let Some(old_icon) = self.icon.replace(new_icon) {
                                    unsafe {
                                        DestroyIcon(old_icon);
                                    }
                                }
                                self.icon_key = Some(key);
                            } else {
                                unsafe {
                                    DestroyIcon(new_icon);
                                }
                            }
                        } else {
                            if let Some(old_icon) = self.icon.replace(new_icon) {
                                unsafe {
                                    DestroyIcon(old_icon);
                                }
                            }
                            self.icon_key = Some(key);
                        }
                    }
                    None => debug!(size = self.icon_size, "Could not create tray icon bitmap"),
                }
            } else {
                debug!(size = self.icon_size, "Could not render tray icon");
            }
        }

        if update_tip {
            let tip = encode_tip(&self.state.title());
            if tip != self.tip {
                self.tip = tip;
                if self.added {
                    let data = notify_data(hwnd, NIF_TIP, null_mut(), &self.tip);
                    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } == 0 {
                        debug!("Could not update tray tooltip");
                    }
                }
            }
        }

        if !self.added {
            if self.icon.is_none() {
                if let Some(image) = render_icon(phase, frame, self.icon_size) {
                    if let Some(icon) = create_icon(&image) {
                        self.icon = Some(icon);
                        self.icon_key = Some(key);
                    }
                }
            }
            if let Some(icon) = self.icon {
                let data = notify_data(
                    hwnd,
                    NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
                    icon,
                    &self.tip,
                );
                if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0 {
                    self.added = true;
                    set_icon_version(hwnd);
                }
            }
        }

        self.added
    }

    fn cleanup(&mut self, hwnd: HWND) {
        if self.added {
            let data = notify_data(hwnd, 0, null_mut(), &self.tip);
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &data);
            }
            self.added = false;
        }
        if let Some(icon) = self.icon.take() {
            unsafe {
                DestroyIcon(icon);
            }
        }
        self.icon_key = None;
    }
}

thread_local! {
    static HOST: std::cell::RefCell<Option<TrayHostState>> = const { std::cell::RefCell::new(None) };
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(msg, WM_APP_SHUTDOWN | WM_CLOSE) {
        unsafe {
            PostQuitMessage(0);
        }
        return 0;
    }
    if msg == WM_DESTROY {
        unsafe {
            PostQuitMessage(0);
        }
        return 0;
    }
    // TrackPopupMenuEx runs a nested message loop. Release the host borrow
    // before entering it so animation and state updates can continue.
    let handled = HOST.with(|slot| {
        let mut guard = slot.try_borrow_mut().ok()?;
        let host = guard.as_mut()?;
        if msg == WM_APP_UPDATE {
            let snapshot = host
                .pending
                .lock()
                .ok()
                .and_then(|mut pending| pending.take());
            if let Some(snapshot) = snapshot {
                host.state.set_snapshot(snapshot);
                host.refresh(hwnd, true);
            }
        } else if msg == WM_APP_TICK {
            if host.state.animates() {
                host.state.advance_frame();
                host.refresh(hwnd, false);
            }
        } else if msg == WM_APP_TRAY {
            let event = (lparam as u32) & 0xFFFF;
            match event {
                NIN_SELECT | NIN_KEYSELECT => {
                    run_action(
                        host.handler.clone(),
                        host.runtime.clone(),
                        host.state.snapshot.clone(),
                        activate_action(),
                    );
                }
                WM_CONTEXTMENU => {
                    let items = host.state.menu();
                    drop(guard);
                    if let Some(action) = show_menu(&items, hwnd) {
                        let guard = slot.borrow();
                        let host = guard.as_ref()?;
                        run_action(
                            host.handler.clone(),
                            host.runtime.clone(),
                            host.state.snapshot.clone(),
                            action,
                        );
                    }
                }
                _ => {}
            }
        } else if host.taskbar_created != 0 && msg == host.taskbar_created {
            host.added = false;
            host.refresh(hwnd, true);
        } else {
            return None;
        }
        Some(())
    });
    if handled.is_some() {
        return 0;
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn show_menu(items: &[TrayMenuItem], hwnd: HWND) -> Option<TrayAction> {
    let menu = NativeMenu::build(items)?;
    let mut point = POINT { x: 0, y: 0 };
    unsafe {
        GetCursorPos(&mut point);
    }

    // TrackPopupMenu dismisses correctly only when its owner is foreground.
    // This runs solely after the user explicitly opens the tray menu; the
    // hidden host is never shown or activated on startup, state updates,
    // animation, or left-click activation.
    let command = unsafe {
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenuEx(
            menu.handle,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            point.x,
            point.y,
            hwnd,
            null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        command
    };
    action_for_command(&menu.actions, command as u32)
}

fn action_for_command(actions: &[TrayAction], command: u32) -> Option<TrayAction> {
    let index = (command as usize).checked_sub(1)?;
    actions.get(index).copied()
}

struct NativeMenu {
    handle: windows_sys::Win32::UI::WindowsAndMessaging::HMENU,
    actions: Vec<TrayAction>,
}

impl NativeMenu {
    fn build(items: &[TrayMenuItem]) -> Option<Self> {
        let handle = unsafe { CreatePopupMenu() };
        if handle.is_null() {
            return None;
        }
        let mut actions = Vec::new();
        if !append_items(handle, items, &mut actions) {
            unsafe {
                DestroyMenu(handle);
            }
            return None;
        }
        Some(Self { handle, actions })
    }
}

impl Drop for NativeMenu {
    fn drop(&mut self) {
        unsafe {
            DestroyMenu(self.handle);
        }
    }
}

fn append_items(
    menu: windows_sys::Win32::UI::WindowsAndMessaging::HMENU,
    items: &[TrayMenuItem],
    actions: &mut Vec<TrayAction>,
) -> bool {
    for item in items {
        match item {
            TrayMenuItem::Separator => {
                if unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, null()) } == 0 {
                    return false;
                }
            }
            TrayMenuItem::Action {
                label,
                action,
                enabled,
                checked,
            } => {
                let mut flags = MF_STRING;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                if *checked == Some(true) {
                    flags |= MF_CHECKED;
                }
                let id = actions.len() + 1;
                let wide = wide_null(label);
                if unsafe { AppendMenuW(menu, flags, id, wide.as_ptr()) } == 0 {
                    return false;
                }
                actions.push(*action);
            }
            TrayMenuItem::Submenu { label, items } => {
                let submenu = unsafe { CreatePopupMenu() };
                if submenu.is_null() {
                    return false;
                }
                if !append_items(submenu, items, actions) {
                    unsafe {
                        DestroyMenu(submenu);
                    }
                    return false;
                }
                let wide = wide_null(label);
                if unsafe {
                    AppendMenuW(menu, MF_POPUP | MF_STRING, submenu as usize, wide.as_ptr())
                } == 0
                {
                    unsafe {
                        DestroyMenu(submenu);
                    }
                    return false;
                }
            }
        }
    }
    true
}

fn notify_data(
    hwnd: HWND,
    flags: u32,
    icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON,
    tip: &[u16; TIP_UNITS],
) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ICON_ID;
    data.uFlags = flags;
    data.uCallbackMessage = WM_APP_TRAY;
    data.hIcon = icon;
    data.szTip = *tip;
    data
}

fn set_icon_version(hwnd: HWND) {
    let mut data: NOTIFYICONDATAW = unsafe { zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ICON_ID;
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    unsafe {
        Shell_NotifyIconW(NIM_SETVERSION, &data);
    }
}

fn system_icon_size() -> u32 {
    let width = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let height = unsafe { GetSystemMetrics(SM_CYSMICON) };
    if width <= 0 || height <= 0 {
        16
    } else {
        width.min(height).clamp(1, MAX_ICON_PX) as u32
    }
}

fn encode_tip(text: &str) -> [u16; TIP_UNITS] {
    let mut buffer = [0u16; TIP_UNITS];
    let mut length = 0usize;
    for character in text.chars() {
        let mut units = [0u16; 2];
        let units = character.encode_utf16(&mut units);
        if length + units.len() > TIP_UNITS - 1 {
            break;
        }
        buffer[length..length + units.len()].copy_from_slice(units);
        length += units.len();
    }
    buffer
}

fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn bgra_bytes(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = Vec::with_capacity(rgba.len());
    for pixel in rgba.chunks_exact(4) {
        bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
    }
    bgra
}

fn create_icon(image: &IconImage) -> Option<windows_sys::Win32::UI::WindowsAndMessaging::HICON> {
    let width = i32::try_from(image.size).ok()?;
    let height = width;
    let expected = (image.size as usize)
        .checked_mul(image.size as usize)?
        .checked_mul(4)?;
    if width <= 0 || height <= 0 || image.rgba.len() != expected {
        return None;
    }

    let mut info: BITMAPINFO = unsafe { zeroed() };
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        // Negative height selects a top-down DIB matching our row order.
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..Default::default()
    };

    let mut bits: *mut c_void = null_mut();
    let color =
        unsafe { CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    if color.is_null() || bits.is_null() {
        if !color.is_null() {
            unsafe {
                DeleteObject(color);
            }
        }
        return None;
    }

    let pixels = bgra_bytes(&image.rgba);
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
    }

    let mask_stride = ((width as usize + 15) / 16) * 2;
    let mask_bits = vec![0u8; mask_stride * height as usize];
    let mask = unsafe { CreateBitmap(width, height, 1, 1, mask_bits.as_ptr() as *const c_void) };
    if mask.is_null() {
        unsafe {
            DeleteObject(color);
        }
        return None;
    }

    let icon_info = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    let icon = unsafe { CreateIconIndirect(&icon_info) };
    unsafe {
        DeleteObject(mask);
        DeleteObject(color);
    }
    if icon.is_null() { None } else { Some(icon) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_is_bounded_and_nul_terminated() {
        let mut snapshot = RuntimeSnapshot::default();
        snapshot.health.brain.ok = true;
        let title = super::super::title(&snapshot);
        let tip = encode_tip(&title);
        let length = tip.iter().position(|unit| *unit == 0).expect("NUL");
        assert_eq!(String::from_utf16(&tip[..length]).unwrap(), title);
        assert!(tip[length..].iter().all(|unit| *unit == 0));
    }

    #[test]
    fn tooltip_truncation_does_not_split_surrogates() {
        let ascii = encode_tip(&"a".repeat(300));
        assert_eq!(ascii[126], b'a' as u16);
        assert_eq!(ascii[127], 0);
        assert!(ascii.iter().filter(|unit| **unit == 0).count() >= 1);

        let mut mixed = "a".repeat(126);
        mixed.push('😀');
        let tip = encode_tip(&mixed);
        assert_eq!(tip[125], b'a' as u16);
        assert_eq!(tip[126], 0);
        assert_eq!(tip[127], 0);
        let length = tip.iter().position(|unit| *unit == 0).unwrap();
        assert_eq!(String::from_utf16(&tip[..length]).unwrap(), "a".repeat(126));
    }

    #[test]
    fn menu_commands_map_back_to_shared_actions() {
        let actions = [
            TrayAction::OpenChat,
            TrayAction::OpenControlPanel,
            TrayAction::ListenNow,
        ];
        assert_eq!(action_for_command(&actions, 1), Some(TrayAction::OpenChat));
        assert_eq!(action_for_command(&actions, 0), None);
        assert_eq!(action_for_command(&actions, 99), None);
    }

    #[test]
    fn icon_pixels_are_bgra_with_alpha() {
        assert_eq!(
            bgra_bytes(&[1, 2, 3, 4, 250, 240, 230, 220]),
            vec![3, 2, 1, 4, 230, 240, 250, 220]
        );
    }

    #[test]
    fn menu_labels_are_nul_terminated_utf16() {
        let wide = wide_null("Open chat");
        assert_eq!(
            String::from_utf16(&wide[..wide.len() - 1]).unwrap(),
            "Open chat"
        );
        assert_eq!(*wide.last().unwrap(), 0);
    }
}
