//! Hidden-window presentation control and unattended-run window hooks
//! (GLOSSARY, docs/game/program/headless.md).
//!
//! Command-line switch parsing lives in [`eu4_harmony_core_base::switches`];
//! this module owns the game-window visibility state, DWM cloaking, and the
//! native hooks that keep a hidden or unattended game off the desktop:
//!
//! - when `-harmony_hidden` is given, the window is made with
//!   `SDL_WINDOW_HIDDEN`, without which SDL shows it, and the application's
//!   Init shows it cloaked, as a tool window, without the focus: DWM draws
//!   nothing of a cloaked window and lets no click reach it, a tool window has
//!   no taskbar button and is not in Alt+Tab, and for the rest of Windows it
//!   is shown. A window not shown at all makes NVIDIA's Direct3D 9 driver keep
//!   3 KB of the game's heap at most of its frames, 20 MB a minute and more
//!   (docs/game/program/headless.md); hiding it again conceals it so, and
//!   showing it ends that;
//! - in an unattended run, the game's own error messages are left out, as
//!   `-suppresserrormessages` leaves them out, and after a crash the crash
//!   reporter is not started;
//! - while the window is hidden, the input device moves remote control's held
//!   cursor instead of Windows' cursor, and after a crash the window is not
//!   minimized, which would put it on the taskbar.
use eu4_harmony_core_base::{called_by_game, switches};
use eu4_harmony_core_native::points::{Function, Point};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Whether the game created its window in exclusive fullscreen mode.
static FULLSCREEN: AtomicBool = AtomicBool::new(false);

/// Early startup callback run from `main` step 3 (`suppress`), wired by `app`
/// for Workshop proxy synchronization before the game window is created.
static EARLY_SYNC: OnceLock<fn()> = OnceLock::new();

pub(crate) fn set_early_sync(f: fn()) {
    let _ = EARLY_SYNC.set(f);
}

pub(crate) fn is_wired() -> bool {
    EARLY_SYNC.get().is_some()
}

/// Whether the game's window is hidden now.
pub fn hidden() -> bool {
    eu4_harmony_core_base::is_hidden()
}

/// What [`show`] and [`hide`] refuse.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The game was neither started hidden nor started as a test game.
    NotControllable,
    /// The game's window is exclusive fullscreen and cannot be hidden safely.
    Fullscreen,
    /// The game has no window yet.
    NoWindow,
}

/// Shows the game's window, without taking the focus; from then on the
/// player's mouse and keyboard reach it as usual.
pub fn show() -> Result<(), Refused> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE};
    let window = window()?;
    if eu4_harmony_core_base::swap_hidden(false) {
        conceal(window, false);
        // Shown already, unless Init has not shown it yet.
        unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
        log!("hidden start: the window is shown");
    }
    Ok(())
}

/// Hides the game's window again, cloaked, holding the cursor as at a
/// hidden start.
pub fn hide() -> Result<(), Refused> {
    let window = window()?;
    if !eu4_harmony_core_base::swap_hidden(true) {
        super::input::hold(None);
        conceal(window, true);
        log!("hidden start: the window is hidden again");
    }
    Ok(())
}

/// Conceals the window, or ends that: cloaked, a window is shown to
/// Windows and drawn by nobody, and as a tool window it has no taskbar
/// button. The taskbar looks at the style only as a window is shown, so a
/// window shown already is hidden and shown again, for a moment.
fn conceal(window: windows_sys::Win32::Foundation::HWND, on: bool) {
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, IsWindowVisible, SetWindowLongPtrW, ShowWindow, GWL_EXSTYLE, SW_HIDE, SW_SHOWNOACTIVATE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };
    let value = i32::from(on);
    let result = unsafe { DwmSetWindowAttribute(window, DWMWA_CLOAK as u32, (&value as *const i32).cast(), 4) };
    if result != 0 {
        log!("hidden start: the window's cloak could not be {}: {result:#x}", if on { "put on" } else { "taken off" });
    }
    let style = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
    let wanted = if on { style & !WS_EX_APPWINDOW | WS_EX_TOOLWINDOW } else { style & !WS_EX_TOOLWINDOW };
    if wanted != style {
        unsafe { SetWindowLongPtrW(window, GWL_EXSTYLE, wanted as isize) };
        if unsafe { IsWindowVisible(window) } != 0 {
            unsafe {
                ShowWindow(window, SW_HIDE);
                ShowWindow(window, SW_SHOWNOACTIVATE);
            }
        }
    }
}

fn window() -> Result<windows_sys::Win32::Foundation::HWND, Refused> {
    if !switches::unattended() {
        return Err(Refused::NotControllable);
    }
    if FULLSCREEN.load(Ordering::Relaxed) {
        return Err(Refused::Fullscreen);
    }
    eu4_harmony_core_base::game_window().ok_or(Refused::NoWindow)
}

const SDL_WINDOW_FULLSCREEN: u32 = 0x1;
const SDL_WINDOW_SHOWN: u32 = 0x4;
/// SDL shows every window made without it, whatever `SDL_WINDOW_SHOWN` says.
const SDL_WINDOW_HIDDEN: u32 = 0x8;

/// Where the window is made: the flags it is made with are at `[rsp+0x28]`,
/// and this instruction (`mov edx, SDL_WINDOWPOS_CENTERED`) is the last
/// before the arguments are moved into place.
const WINDOW_MADE: usize = 0x14c40af;
const WINDOW_MADE_NEXT: usize = 0x14c40b4;
/// The application's Init: `ShowWindow(window, SW_SHOWDEFAULT)`.
const INIT_SHOWS: usize = 0x14c02ca;
const INIT_SHOWS_NEXT: usize = 0x14c02d0;
/// `ShowWindow`'s import slot.
const SHOW_WINDOW_IMPORT: usize = 0x1b66c38;
/// `main` stores whether `-suppresserrormessages` is on the command line.
const SUPPRESS_STORED: usize = 0x876b37;
const SUPPRESS_STORED_NEXT: usize = 0x876b3d;
/// The flag the game's error messages look at.
const SUPPRESS_ERROR_MESSAGES: usize = 0x2357b33;
/// The input device's slot `+0x40` (vtable `0x1da3530`): moves Windows'
/// cursor to a position in the window, through `SDL_WarpMouseInWindow`.
const WARP_CURSOR: usize = 0x162e4d0;
/// The pointer to SDL's window the warp reads.
const SDL_WINDOW_HOLDER: usize = 0x23495a8;
/// After a crash: `SDL_MinimizeWindow(window)`, before the window is
/// destroyed and the crash reporter started.
const CRASH_MINIMIZES: usize = 0x1654696;
const CRASH_MINIMIZES_NEXT: usize = 0x165469b;
/// `SDL_MinimizeWindow`'s jump into SDL.
const MINIMIZE_WINDOW: usize = 0x1735340;
/// Starts `CrashReporter.exe` and waits for it.
const START_CRASH_REPORTER: usize = 0x164f950;

type WarpCursor = unsafe extern "C" fn(usize, *const [i32; 2]);
type MinimizeWindow = unsafe extern "C" fn(usize);
type StartCrashReporter = unsafe extern "C" fn(usize, usize) -> usize;

static ORIGINAL_WARP: Function<WarpCursor> = Function::new();
static MINIMIZE: Function<MinimizeWindow> = Function::new();
static ORIGINAL_REPORTER: Function<StartCrashReporter> = Function::new();

pub fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(WINDOW_MADE, "ba 00 00 ff 2f", "window flags", &WINDOW_MADE_HOOK),
        Point::mid_hook(INIT_SHOWS, "ff 15 68 69 6a 00", "init shows the window", &INIT_SHOWS_HOOK).uses(&[SHOW_WINDOW_IMPORT]),
        Point::mid_hook(SUPPRESS_STORED, "88 05 f6 0f ae 01", "suppress error messages", &SUPPRESS_HOOK).uses(&[SUPPRESS_ERROR_MESSAGES]),
        Point::replace(WARP_CURSOR, "40 53 48 83 ec 20 48 8b 05 cb b0 d1 00", "warp cursor", warp as WarpCursor, &ORIGINAL_WARP).uses(&[SDL_WINDOW_HOLDER]),
        Point::mid_hook(CRASH_MINIMIZES, "e8 a5 0c 0e 00", "crash minimizes the window", &CRASH_MINIMIZES_HOOK),
        Point::keep(MINIMIZE_WINDOW, "48 ff 25 41 bc 87 00", "SDL minimize window").recorded(MINIMIZE.slot()),
        Point::replace(
            START_CRASH_REPORTER,
            "48 89 5c 24 18 48 89 4c 24 08 55 56 57 41 54",
            "start crash reporter",
            start_crash_reporter as StartCrashReporter,
            &ORIGINAL_REPORTER,
        ),
    ]
}

/// The flags the window is made with: `SDL_WINDOW_HIDDEN` in place of
/// `SDL_WINDOW_SHOWN` when starting hidden. A full screen device needs the
/// focus, which a hidden game never has, so a hidden start in full screen ends
/// the game.
fn window_flags(flags: u32) -> u32 {
    let is_fullscreen = flags & SDL_WINDOW_FULLSCREEN != 0;
    FULLSCREEN.store(is_fullscreen, Ordering::Relaxed);
    if !hidden() {
        return flags;
    }
    if is_fullscreen {
        eu4_harmony_core_base::fatal("a hidden start needs a windowed or borderless game, and the settings have it full screen");
    }
    flags & !SDL_WINDOW_SHOWN | SDL_WINDOW_HIDDEN
}

mid_hook! {
    /// Applies [`window_flags`] to the flags at `[rsp + 0x28]` and replays
    /// `mov edx, SDL_WINDOWPOS_CENTERED`.
    WINDOW_MADE_HOOK(ctx) -> Done = WINDOW_MADE_NEXT => {
        let slot = ctx.stack_addr(0x28) as *mut u32;
        unsafe { *slot = window_flags(*slot) };
        ctx.set_edx(0x2fff_0000);
        Exit::Done
    }
}

/// Init's `ShowWindow`: while the game is hidden, cloaked first and without
/// the focus.
fn init_shows(window: usize, command: i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE};
    if hidden() {
        conceal(window as _, true);
        unsafe { ShowWindow(window as _, SW_SHOWNOACTIVATE) };
        log!("hidden start: the window is shown cloaked");
    } else {
        unsafe { ShowWindow(window as _, command) };
    }
}

mid_hook! {
    INIT_SHOWS_HOOK(ctx) -> Done = INIT_SHOWS_NEXT => {
        init_shows(ctx.rcx, ctx.edx() as i32);
        Exit::Done
    }
}

/// Stores whether the game's error messages are left out: as the command
/// line asks, and always in an unattended run. Also runs Harmony's early proxy
/// sync here (step 3 of `main`, outside the loader lock and before Steam,
/// worker pools or the game window are created).
fn suppress(asked: u8) {
    let on = asked != 0 || switches::unattended();
    unsafe { *(eu4_harmony_core_native::hooked_memory().at(SUPPRESS_ERROR_MESSAGES) as *mut u8) = on as u8 };
    eu4_harmony_core_base::guarded("proxy sync", || {
        if let Some(on_early_sync) = EARLY_SYNC.get() {
            on_early_sync();
        }
    });
}

mid_hook! {
    SUPPRESS_HOOK(ctx) -> Done = SUPPRESS_STORED_NEXT => {
        suppress((ctx.rax & 0xff) as u8);
        Exit::Done
    }
}

/// The input device moves Windows' cursor; while the game is hidden, it
/// moves remote control's held cursor instead, and Windows' stays where the
/// player has it.
#[called_by_game]
unsafe extern "C" fn warp(device: usize, at: *const [i32; 2]) {
    if hidden() {
        let at = super::input::ClientCursor::from_raw(*at);
        eu4_harmony_core_base::guarded("warp cursor", || {
            super::input::hold(Some(at));
        });
    } else {
        ORIGINAL_WARP.get()(device, at);
    }
}

/// After a crash, the window is minimized only when it is shown: minimizing a
/// hidden window puts it on the taskbar.
fn crash_minimizes(window: usize) {
    if !hidden() {
        unsafe { MINIMIZE.get()(window) };
    }
}

mid_hook! {
    CRASH_MINIMIZES_HOOK(ctx) -> Done = CRASH_MINIMIZES_NEXT => {
        crash_minimizes(ctx.rcx);
        Exit::Done
    }
}

/// The crash reporter is a program with a window: an unattended run does not
/// start it. The crash's files are written before, either way. Runs inside
/// the game's crash handling, so it takes no lock.
#[called_by_game]
unsafe extern "C" fn start_crash_reporter(handler: usize, folder: usize) -> usize {
    if switches::unattended() {
        0
    } else {
        ORIGINAL_REPORTER.get()(handler, folder)
    }
}
