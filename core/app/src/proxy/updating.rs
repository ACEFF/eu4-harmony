//! Graceful-shutdown guard during the `version.dll` file swap and the brief
//! "Harmony has been updated. Restarting…" notice shown right before
//! relaunching `eu4.exe` (ADR auto-update-workshop-proxy).
//!
//! Proxy updates run before `eu4.exe` creates its window or Direct3D device,
//! so there is no game window to guard and no D3D9 backend yet. This module
//! renders the notice through [`eu4_harmony_core_framework_ui::software::render_notice`]
//! into a per-pixel-alpha Win32 layered window so it shares the exact in-game
//! Harmony UI style, falling back to GDI with the same Scheme A palette if
//! layered rendering is unavailable.
use eu4_harmony_core_base::{called_by_game, lang, loc, settings::Settings};
use eu4_harmony_core_framework_ui::{
    software::{self, Bitmap},
    widgets::{self, Color},
    NOTICE_WIDTH,
};
use std::{
    sync::{Condvar, LazyLock, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows_sys::{
    core::BOOL,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect,
            GetDC, GetDeviceCaps, ReleaseDC, SelectObject, SetBkMode, SetTextColor, UpdateWindow, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
            BI_RGB, BLENDFUNCTION, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_LEFT, DT_SINGLELINE, DT_VCENTER,
            DT_WORDBREAK, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HFONT, LOGPIXELSY, OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
        },
        System::{
            Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT},
            LibraryLoader::GetModuleHandleW,
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, GetSystemMetrics, PostMessageW, PostQuitMessage,
            RegisterClassExW, ShowWindow, TranslateMessage, UpdateLayeredWindow, CS_NOCLOSE, MSG, SC_CLOSE, SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNA, ULW_ALPHA,
            WM_APP, WM_CLOSE, WM_CREATE, WM_ERASEBKGND, WM_PAINT, WM_QUERYENDSESSION, WM_SYSCOMMAND, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        },
    },
};

/// How long the console control handler waits for the `version.dll` swap to
/// finish before yielding back to Windows.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// How long the "Harmony has been updated. Restarting…" notice stays on screen
/// before launching the replacement `eu4.exe`.
const NOTICE_DURATION: Duration = Duration::from_millis(1000);

const WM_APP_CLOSE: u32 = WM_APP + 1;
const WINDOW_CLASS: &str = "HarmonyProxyRestartingWindow";

/// Blends an ARGB `framework_ui::widgets::Color` over opaque `bg` into a Win32
/// `0x00BBGGRR` COLORREF, keeping the GDI fallback bound to the same palette.
const fn colorref_over(fg: Color, bg: Color) -> u32 {
    let a = (fg >> 24) & 0xff;
    let inv = 255 - a;
    let r = (((fg >> 16) & 0xff) * a + ((bg >> 16) & 0xff) * inv + 127) / 255;
    let g = (((fg >> 8) & 0xff) * a + ((bg >> 8) & 0xff) * inv + 127) / 255;
    let b = ((fg & 0xff) * a + (bg & 0xff) * inv + 127) / 255;
    (b << 16) | (g << 8) | r
}

const COLOR_BG: u32 = colorref_over(widgets::BACKGROUND | 0xff00_0000, widgets::BACKGROUND);
const COLOR_ACCENT: u32 = colorref_over(widgets::BORDER, widgets::BACKGROUND);
const COLOR_DIVIDER: u32 = colorref_over(widgets::BORDER_SUBTLE, widgets::BACKGROUND);
const COLOR_BORDER: u32 = colorref_over(widgets::BORDER_WINDOW, widgets::BACKGROUND);
const COLOR_TITLE_TEXT: u32 = colorref_over(widgets::TITLE_TEXT, widgets::BACKGROUND);
const COLOR_TEXT: u32 = colorref_over(widgets::TEXT, widgets::BACKGROUND);

struct ShutdownGate {
    state: Mutex<GateState>,
    changed: Condvar,
}

struct GateState {
    active: bool,
    requested: bool,
    waiters: usize,
}

impl ShutdownGate {
    const fn new() -> Self {
        Self { state: Mutex::new(GateState { active: false, requested: false, waiters: 0 }), changed: Condvar::new() }
    }

    fn begin(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active = true;
        state.requested = false;
    }

    fn is_active(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).active
    }

    fn mark_requested(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.requested = true;
        self.changed.notify_all();
    }

    fn finish(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active = false;
        let requested = state.requested;
        self.changed.notify_all();
        requested
    }

    fn request_and_wait(&self, timeout: Duration) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.requested = true;
        self.changed.notify_all();
        let deadline = Instant::now() + timeout;
        while state.active {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            state.waiters += 1;
            self.changed.notify_all();
            let (next, _) = self.changed.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner());
            state = next;
            state.waiters -= 1;
        }
        true
    }

    fn wait_unless_requested(&self, duration: Duration) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + duration;
        while !state.requested {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            state.waiters += 1;
            self.changed.notify_all();
            let (next, _) = self.changed.wait_timeout(state, remaining).unwrap_or_else(|e| e.into_inner());
            state = next;
            state.waiters -= 1;
        }
        state.requested
    }

    #[cfg(test)]
    fn wait_until_waiting(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.waiters == 0 {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

static GATE: LazyLock<ShutdownGate> = LazyLock::new(ShutdownGate::new);
static FALLBACK_COPY: LazyLock<Mutex<(String, String)>> = LazyLock::new(|| Mutex::new((String::new(), String::new())));

#[called_by_game]
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> BOOL {
    if matches!(ctrl_type, CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT) {
        if GATE.is_active() {
            let _ = GATE.request_and_wait(SHUTDOWN_GRACE);
            return 1;
        }
        GATE.mark_requested();
    }
    0
}

struct ConsoleRegistration(bool);

impl ConsoleRegistration {
    fn install() -> Self {
        Self(unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 1) } != 0)
    }
}

impl Drop for ConsoleRegistration {
    fn drop(&mut self) {
        let _ = GATE.finish();
        if self.0 {
            unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 0) };
        }
    }
}

/// Runs `swap` while holding off graceful console/OS shutdown signals so the
/// `version.dll` replacement can finish cleanly. Returns `(result, shutdown_requested)`.
pub(super) fn guard_swap<T>(swap: impl FnOnce() -> T) -> (T, bool) {
    GATE.begin();
    let _handler = ConsoleRegistration::install();
    let result = swap();
    let shutdown_requested = GATE.finish();
    (result, shutdown_requested)
}

struct NoticePayload {
    title: String,
    message: String,
    settings: Settings,
}

/// Shows the localized "Harmony has been updated. Restarting…" notice (unless
/// this run is unattended), waits briefly so the player sees it, and runs
/// `after_notice` while the notice remains visible before closing it cleanly.
/// Returns `None` without calling `after_notice` if a shutdown signal arrived
/// during the wait.
pub(super) fn with_restart_notice<T>(settings: Option<&Settings>, after_notice: impl FnOnce() -> T) -> Option<T> {
    if eu4_harmony_core_base::switches::unattended() {
        return Some(after_notice());
    }
    let _handler = ConsoleRegistration::install();
    let language = lang::ui();
    let title = loc::framework(language, "EU4HARMONY_NOTICE_TITLE", &[]);
    let message = loc::framework(language, "EU4HARMONY_PROXY_RESTARTING", &[]);
    let ui_settings = Settings { language: Some(language), ..settings.cloned().unwrap_or_default() };
    *FALLBACK_COPY.lock().unwrap_or_else(|e| e.into_inner()) = (title.clone(), message.clone());

    let _window = NoticeWindow::spawn(NoticePayload { title, message, settings: ui_settings });
    if GATE.wait_unless_requested(NOTICE_DURATION) {
        return None;
    }
    Some(after_notice())
}

#[derive(Default)]
struct NoticeState {
    hwnd: Option<isize>,
    closing: bool,
}

struct NoticeWindow {
    state: std::sync::Arc<(Mutex<NoticeState>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl NoticeWindow {
    fn spawn(payload: NoticePayload) -> Option<Self> {
        let state = std::sync::Arc::new((Mutex::new(NoticeState::default()), Condvar::new()));
        let state_worker = state.clone();
        let thread = std::thread::Builder::new().name("harmony-proxy-restarting".into()).spawn(move || run_notice_window(state_worker, payload)).ok()?;

        let (lock, cvar) = &*state;
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while guard.hwnd.is_none() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (next, _) = cvar.wait_timeout(guard, remaining).unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
        drop(guard);
        Some(Self { state, thread: Some(thread) })
    }
}

impl Drop for NoticeWindow {
    fn drop(&mut self) {
        let hwnd = {
            let mut guard = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.closing = true;
            guard.hwnd.unwrap_or(0)
        };
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, WM_APP_CLOSE, 0, 0) };
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn dpi_scale() -> f32 {
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(dc, LOGPIXELSY as i32);
        ReleaseDC(std::ptr::null_mut(), dc);
        if dpi > 0 {
            (dpi as f32 / 96.0).clamp(1.0, 3.0)
        } else {
            1.0
        }
    }
}

fn centered_origin(width: i32, height: i32) -> (i32, i32) {
    unsafe {
        let x = ((GetSystemMetrics(SM_CXSCREEN) - width) / 2).max(0);
        let y = ((GetSystemMetrics(SM_CYSCREEN) - height) / 2).max(0);
        (x, y)
    }
}

unsafe fn present_layered(hwnd: HWND, x: i32, y: i32, bitmap: &Bitmap) -> bool {
    let screen_dc = GetDC(std::ptr::null_mut());
    if screen_dc.is_null() {
        return false;
    }
    let mem_dc = CreateCompatibleDC(screen_dc);
    if mem_dc.is_null() {
        ReleaseDC(std::ptr::null_mut(), screen_dc);
        return false;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bitmap.width as i32,
            biHeight: -(bitmap.height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        },
        bmiColors: [std::mem::zeroed()],
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let dib = CreateDIBSection(screen_dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
    if dib.is_null() || bits.is_null() {
        if !dib.is_null() {
            DeleteObject(dib);
        }
        DeleteDC(mem_dc);
        ReleaseDC(std::ptr::null_mut(), screen_dc);
        return false;
    }
    std::ptr::copy_nonoverlapping(bitmap.bgra_premul.as_ptr(), bits as *mut u8, bitmap.bgra_premul.len());
    let old = SelectObject(mem_dc, dib);
    let dst_pt = POINT { x, y };
    let size = SIZE { cx: bitmap.width as i32, cy: bitmap.height as i32 };
    let src_pt = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    let ok = UpdateLayeredWindow(hwnd, screen_dc, &dst_pt, &size, mem_dc, &src_pt, 0, &blend, ULW_ALPHA) != 0;
    SelectObject(mem_dc, old);
    DeleteObject(dib);
    DeleteDC(mem_dc);
    ReleaseDC(std::ptr::null_mut(), screen_dc);
    ok
}

fn run_notice_window(state: std::sync::Arc<(Mutex<NoticeState>, Condvar)>, payload: NoticePayload) {
    let abort_before_window = || {
        let mut guard = state.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.hwnd = Some(0);
        state.1.notify_all();
    };
    if state.0.lock().unwrap_or_else(|e| e.into_inner()).closing {
        abort_before_window();
        return;
    }

    let scale = dpi_scale();
    let rendered = match software::render_notice(&payload.title, &payload.message, &payload.settings, scale) {
        Ok(bitmap) => Some(bitmap),
        Err(e) => {
            log!("proxy: falling back to GDI for restart notice: {e}");
            None
        }
    };
    if state.0.lock().unwrap_or_else(|e| e.into_inner()).closing {
        abort_before_window();
        return;
    }

    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let class_name = wide(WINDOW_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_NOCLOSE,
            lpfnWndProc: Some(notice_window_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&wc);

        let title = wide(&payload.title);
        let mut layered_hwnd: HWND = std::ptr::null_mut();
        if let Some(bitmap) = rendered.as_ref() {
            let (x, y) = centered_origin(bitmap.width as i32, bitmap.height as i32);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                x,
                y,
                bitmap.width as i32,
                bitmap.height as i32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if !hwnd.is_null() {
                if present_layered(hwnd, x, y, bitmap) {
                    layered_hwnd = hwnd;
                } else {
                    DestroyWindow(hwnd);
                }
            }
        }

        let is_layered = !layered_hwnd.is_null();
        let hwnd = if is_layered {
            layered_hwnd
        } else {
            let width = (NOTICE_WIDTH * scale).round() as i32;
            let height = (116.0 * scale).round() as i32;
            let (x, y) = centered_origin(width, height);
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP | WS_VISIBLE,
                x,
                y,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            )
        };

        let already_closing = {
            let (lock, cvar) = &*state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.hwnd = Some(hwnd as isize);
            let closing = guard.closing;
            cvar.notify_all();
            closing
        };
        if hwnd.is_null() {
            return;
        }
        if already_closing {
            DestroyWindow(hwnd);
            return;
        }
        ShowWindow(hwnd, SW_SHOWNA);
        if !is_layered {
            UpdateWindow(hwnd);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[called_by_game]
unsafe extern "system" fn notice_window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => 0,
        WM_ERASEBKGND => 1,
        WM_CLOSE => 0,
        WM_SYSCOMMAND if (wparam & 0xfff0) == SC_CLOSE as usize => 0,
        WM_QUERYENDSESSION => {
            GATE.mark_requested();
            1
        }
        WM_APP_CLOSE => {
            DestroyWindow(hwnd);
            PostQuitMessage(0);
            0
        }
        WM_PAINT => {
            paint_notice_window(hwnd);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// GDI fallback matching the Scheme A integrated title bar layout when layered
/// software rendering is unavailable.
unsafe fn paint_notice_window(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    if hdc.is_null() {
        return;
    }
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    let scale = dpi_scale();
    let title_h = (42.0 * scale).round() as i32;
    let pad_x = (24.0 * scale).round() as i32;
    let pad_y = (16.0 * scale).round() as i32;

    let bg_brush = CreateSolidBrush(COLOR_BG);
    let accent_brush = CreateSolidBrush(COLOR_ACCENT);
    let divider_brush = CreateSolidBrush(COLOR_DIVIDER);
    let border_brush = CreateSolidBrush(COLOR_BORDER);

    FillRect(hdc, &client, bg_brush);
    let divider_y = (client.top + title_h - 1).min(client.bottom);
    let divider_rect =
        RECT { left: client.left + 1, top: divider_y, right: (client.right - 1).max(client.left + 1), bottom: (divider_y + 1).min(client.bottom) };
    FillRect(hdc, &divider_rect, divider_brush);
    let mark_x = client.left + (18.0 * scale).round() as i32;
    let mark_w = (3.0 * scale).round().max(2.0) as i32;
    let mark_h = (14.0 * scale).round().max(10.0) as i32;
    let mark_y = client.top + (title_h - mark_h) / 2;
    let mark_rect = RECT { left: mark_x, top: mark_y, right: mark_x + mark_w, bottom: mark_y + mark_h };
    FillRect(hdc, &mark_rect, accent_brush);
    FrameRect(hdc, &client, border_brush);

    SetBkMode(hdc, TRANSPARENT as i32);

    let font_face = wide("Segoe UI");
    let make_font = |height: f32, weight: u32| -> HFONT {
        CreateFontW(
            -((height * scale).round() as i32),
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_DEFAULT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(CLEARTYPE_QUALITY),
            u32::from(DEFAULT_PITCH | FF_DONTCARE),
            font_face.as_ptr(),
        )
    };
    let title_font = make_font(16.0, FW_SEMIBOLD);
    let body_font = make_font(16.0, FW_NORMAL);

    let (title_str, message_str) = FALLBACK_COPY.lock().unwrap_or_else(|e| e.into_inner()).clone();

    let old_font = SelectObject(hdc, title_font);
    SetTextColor(hdc, COLOR_TITLE_TEXT);
    let title_left = client.left + (28.0 * scale).round() as i32;
    let mut title_text_rect = RECT { left: title_left, top: client.top, right: client.right - pad_x, bottom: (client.top + title_h).min(client.bottom) };
    let title_text = wide(&title_str);
    DrawTextW(hdc, title_text.as_ptr(), (title_text.len() - 1) as i32, &mut title_text_rect, DT_LEFT | DT_VCENTER | DT_SINGLELINE);

    SelectObject(hdc, body_font);
    SetTextColor(hdc, COLOR_TEXT);
    let body_text = wide(&message_str);
    let mut body_rect = RECT { left: client.left + pad_x, top: client.top + title_h + pad_y, right: client.right - pad_x, bottom: client.bottom - pad_y };
    DrawTextW(hdc, body_text.as_ptr(), (body_text.len() - 1) as i32, &mut body_rect, DT_LEFT | DT_WORDBREAK);

    SelectObject(hdc, old_font);
    DeleteObject(title_font);
    DeleteObject(body_font);
    DeleteObject(bg_brush);
    DeleteObject(accent_brush);
    DeleteObject(divider_brush);
    DeleteObject(border_brush);
    EndPaint(hwnd, &ps);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A graceful shutdown arriving during the file swap waits until `finish`
    /// completes, and `finish` reports that shutdown was requested.
    #[test]
    fn shutdown_gate_waits_for_active_swap_and_reports_request() {
        let gate = Arc::new(ShutdownGate::new());
        gate.begin();
        let waiter_gate = gate.clone();
        let waiter = std::thread::spawn(move || waiter_gate.request_and_wait(Duration::from_secs(10)));
        gate.wait_until_waiting();
        assert!(gate.is_active());
        assert!(gate.finish(), "finish reports the shutdown request");
        assert!(waiter.join().unwrap(), "shutdown handler observes graceful completion");
    }

    /// When a shutdown arrives during the restart notice wait, it wakes early.
    #[test]
    fn notice_wait_wakes_early_on_shutdown_request() {
        let gate = Arc::new(ShutdownGate::new());
        gate.begin();
        assert!(!gate.finish());

        let sleeper = gate.clone();
        let handle = std::thread::spawn(move || sleeper.wait_unless_requested(Duration::from_secs(30)));
        gate.wait_until_waiting();
        gate.mark_requested();
        assert!(handle.join().unwrap(), "notice wait wakes on shutdown request");
    }

    /// A shutdown waiter times out cleanly if a swap never finishes.
    #[test]
    fn shutdown_gate_timeout_returns_false_when_still_active() {
        let gate = ShutdownGate::new();
        gate.begin();
        assert!(!gate.request_and_wait(Duration::from_millis(20)));
        assert!(gate.finish());
    }

    /// Dropping a `NoticeWindow` before the worker creates its window must not
    /// deadlock when the worker subsequently initializes.
    #[test]
    fn notice_window_drop_before_worker_ready_does_not_deadlock() {
        let state = Arc::new((Mutex::new(NoticeState::default()), Condvar::new()));
        let worker_state = state.clone();
        let payload = NoticePayload { title: "Harmony".into(), message: "Restarting…".into(), settings: Settings::default() };
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            run_notice_window(worker_state, payload);
        });
        let window = NoticeWindow { state, thread: Some(thread) };
        drop(window);
    }

    /// Fallback COLORREF constants stay derived from the active `framework_ui`
    /// Scheme A palette (deep navy background, warm gold title/accent/border).
    #[test]
    fn fallback_palette_derives_from_framework_ui() {
        let rgb = |colorref: u32| (colorref & 0xff, (colorref >> 8) & 0xff, (colorref >> 16) & 0xff);
        let (bg_r, _, bg_b) = rgb(COLOR_BG);
        assert!(bg_b > bg_r, "background should be deep navy: {COLOR_BG:#08x}");
        let (title_r, _, title_b) = rgb(COLOR_TITLE_TEXT);
        assert!(title_r > title_b, "title should be warm gold: {COLOR_TITLE_TEXT:#08x}");
        let (border_r, _, border_b) = rgb(COLOR_BORDER);
        assert!(border_r > border_b, "border should be warm gold: {COLOR_BORDER:#08x}");
    }
}
