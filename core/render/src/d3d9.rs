//! Direct3D 9 device primitives owned by the `render` node: viewport query,
//! explicit `Present`, and the last presented device handle.
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D9::{IDirect3DDevice9, D3DPRESENT_INTERVAL_IMMEDIATE, D3DPRESENT_PARAMETERS, D3DVIEWPORT9};

/// The device the game presented its last frame with.
static DEVICE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
/// Cached Direct3D 9 VSync state queried once per live device (`0` = unqueried,
/// `1` = off / immediate, `2` = on, `3` = unavailable so failures do not retry
/// on every `Present`).
static VSYNC_STATE: AtomicU8 = AtomicU8::new(0);
const VSYNC_UNQUERIED: u8 = 0;
const VSYNC_OFF: u8 = 1;
const VSYNC_ON: u8 = 2;
const VSYNC_UNAVAILABLE: u8 = 3;

/// Records the live `IDirect3DDevice9*` observed during a frame present and
/// caches its presentation interval (VSync) once per live device.
///
/// # Safety
/// `device` is null or a live `IDirect3DDevice9*`.
pub(crate) unsafe fn record_device(device: *mut c_void) {
    if !device.is_null() {
        let prev = DEVICE.swap(device, Ordering::Relaxed);
        if prev != device || VSYNC_STATE.load(Ordering::Relaxed) == VSYNC_UNQUERIED {
            let state = unsafe { query_vsync(device) };
            VSYNC_STATE.store(state, Ordering::Relaxed);
        }
    }
}

/// Clears the cached device pointer before a device reset.
pub fn clear_device() {
    DEVICE.store(std::ptr::null_mut(), Ordering::Relaxed);
    VSYNC_STATE.store(VSYNC_UNQUERIED, Ordering::Relaxed);
}

/// Cached Direct3D 9 VSync state (`Some(true)` = on, `Some(false)` = off,
/// `None` = not yet queried or unavailable).
pub fn vsync_enabled() -> Option<bool> {
    match VSYNC_STATE.load(Ordering::Relaxed) {
        VSYNC_OFF => Some(false),
        VSYNC_ON => Some(true),
        _ => None,
    }
}

unsafe fn query_vsync(device: *mut c_void) -> u8 {
    let Some(device) = IDirect3DDevice9::from_raw_borrowed(&device) else {
        return VSYNC_UNAVAILABLE;
    };
    let Ok(swap_chain) = device.GetSwapChain(0) else {
        return VSYNC_UNAVAILABLE;
    };
    let mut pp = D3DPRESENT_PARAMETERS::default();
    if swap_chain.GetPresentParameters(&mut pp).is_err() {
        return VSYNC_UNAVAILABLE;
    }
    if pp.PresentationInterval == D3DPRESENT_INTERVAL_IMMEDIATE as u32 {
        VSYNC_OFF
    } else {
        VSYNC_ON
    }
}

/// The last device the game presented with, or null before the first frame or
/// after a device reset.
pub(crate) fn last_device() -> *mut c_void {
    DEVICE.load(Ordering::Relaxed)
}

/// The device's viewport size in pixels.
///
/// # Safety
/// `device` is null or a live `IDirect3DDevice9*`.
pub unsafe fn screen(device: *mut c_void) -> (f32, f32) {
    let Some(device) = IDirect3DDevice9::from_raw_borrowed(&device) else { return (0.0, 0.0) };
    let mut viewport = D3DVIEWPORT9::default();
    if let Err(e) = device.GetViewport(&mut viewport) {
        log_once!("render: IDirect3DDevice9::GetViewport failed: {e}");
        return (0.0, 0.0);
    }
    (viewport.Width as f32, viewport.Height as f32)
}

/// Calls `IDirect3DDevice9::Present` directly so unattended / hidden-start
/// runs can handle `S_PRESENT_OCCLUDED` without stalling.
///
/// # Safety
/// `device` is null or the game's live `IDirect3DDevice9*`.
pub(crate) unsafe fn present(device: *mut c_void) -> windows::core::Result<()> {
    let Some(device) = IDirect3DDevice9::from_raw_borrowed(&device) else { return Ok(()) };
    device.Present(std::ptr::null(), std::ptr::null(), windows::Win32::Foundation::HWND::default(), std::ptr::null())
}

/// Simulates a third-party `Present` overlay executing `BeginScene..EndScene`
/// on the live Direct3D 9 device (developer-build probe for verifying that the
/// presentation lock remains held through `Present`).
///
/// # Safety
/// `device` is null or the game's live `IDirect3DDevice9*`, called on the OS
/// main thread right before `Present` outside any active scene.
#[cfg(feature = "dev")]
pub unsafe fn overlay_scene_probe(device: *mut c_void) -> windows::core::Result<()> {
    let Some(device) = IDirect3DDevice9::from_raw_borrowed(&device) else { return Ok(()) };
    device.BeginScene()?;
    std::thread::sleep(std::time::Duration::from_millis(2));
    device.EndScene()
}

/// The refresh rate of the display showing the game's window, or the primary
/// display's before the window exists; 60 when Windows does not say.
pub fn display_refresh_rate() -> u32 {
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow, DEVMODEW, ENUM_CURRENT_SETTINGS, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
    };
    let rate_of = |device: *const u16| -> Option<u32> {
        let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        let ok = unsafe { EnumDisplaySettingsW(device, ENUM_CURRENT_SETTINGS, &mut mode) } != 0;
        (ok && eu4_harmony_core_base::settings::FRAME_RATE_BOUNDS.contains(&mode.dmDisplayFrequency)).then_some(mode.dmDisplayFrequency)
    };
    if let Some(window) = eu4_harmony_core_base::game_window() {
        let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
        if !monitor.is_null() {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } != 0 {
                if let Some(rate) = rate_of(info.szDevice.as_ptr()) {
                    return rate;
                }
            }
        }
    }
    rate_of(std::ptr::null()).unwrap_or(60)
}
