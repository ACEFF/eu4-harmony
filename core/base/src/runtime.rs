//! Process-wide runtime primitives shared across the core: error type,
//! panic guard, bootstrap timing, folders, window handle, unattended/hidden
//! flags, and session counter mirror.
use super::threads::thread_id;
use super::{log, notice, report};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering},
    OnceLock,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

pub type Result<T> = std::result::Result<T, String>;

/// Marks a function the game's code calls, which runs under [`guarded`].
pub use eu4_harmony_core_macros::called_by_game;

static GAME_DIR: OnceLock<PathBuf> = OnceLock::new();
static API_VERSION: OnceLock<&'static str> = OnceLock::new();
static PANIC_ON_BROKEN_INVARIANT: AtomicBool = AtomicBool::new(false);
/// When the proxy called the bootstrap, as the game's process began.
static BOOTSTRAP: OnceLock<std::time::Instant> = OnceLock::new();
/// The game's Win32 window handle, once attached.
static GAME_WINDOW: AtomicIsize = AtomicIsize::new(0);
/// Whether the process runs unattended (`-harmony_hidden` or `-harmony_test_game`).
static UNATTENDED: AtomicBool = AtomicBool::new(false);
/// Whether the game's window is currently hidden.
static HIDDEN_NOW: AtomicBool = AtomicBool::new(false);
/// Mirror of the active session number for base-level services such as notices.
static SESSION_NUMBER: AtomicU64 = AtomicU64::new(0);

/// Records the game folder discovered at bootstrap.
pub fn set_game_dir(dir: PathBuf) {
    let _ = GAME_DIR.set(dir);
}

/// The game folder, once the proxy has told it.
pub fn game_dir() -> Option<&'static Path> {
    GAME_DIR.get().map(PathBuf::as_path)
}

/// Records the instant bootstrap began.
pub fn mark_bootstrap() {
    let _ = BOOTSTRAP.set(std::time::Instant::now());
}

/// The time since the framework's bootstrap, which the log's times of the
/// game's loading count from.
pub fn since_bootstrap() -> std::time::Duration {
    BOOTSTRAP.get_or_init(std::time::Instant::now).elapsed()
}

/// Records the game's Win32 window handle once the window procedure attaches.
pub fn set_game_window(window: HWND) {
    GAME_WINDOW.store(window as isize, Ordering::Release);
}

/// The game's Win32 window handle, once attached.
pub fn game_window() -> Option<HWND> {
    let window = GAME_WINDOW.load(Ordering::Acquire);
    (window != 0).then_some(window as HWND)
}

/// Records whether this run is unattended (`-harmony_hidden` or `-harmony_test_game`).
pub fn set_unattended(unattended: bool) {
    UNATTENDED.store(unattended, Ordering::Relaxed);
}

/// Whether this run is unattended (`-harmony_hidden` or `-harmony_test_game`).
pub fn unattended() -> bool {
    UNATTENDED.load(Ordering::Relaxed)
}

/// Records whether the game's window is hidden right now.
pub fn set_hidden(hidden: bool) {
    HIDDEN_NOW.store(hidden, Ordering::Relaxed);
}

/// Atomically updates the hidden flag and returns its previous value.
pub fn swap_hidden(hidden: bool) -> bool {
    HIDDEN_NOW.swap(hidden, Ordering::Relaxed)
}

/// Whether the game's window is hidden right now.
pub fn is_hidden() -> bool {
    HIDDEN_NOW.load(Ordering::Relaxed)
}

/// Updates the session number mirror used by notices and dev diagnostics.
pub fn set_session_number(number: u64) {
    SESSION_NUMBER.store(number, Ordering::Release);
}

/// The current session number (0 before any session starts).
pub fn session_number() -> u64 {
    SESSION_NUMBER.load(Ordering::Acquire)
}

/// Runs framework code. A panic there is a framework bug, not something to
/// carry on from: its thread and backtrace are logged as it happens
/// (`log_panics`), then the player is told and the game ends ([`fatal`];
/// ADR framework-succeeds-or-fails-as-a-whole). Every function the game
/// calls runs under it, so no panic crosses into the game's code.
pub fn guarded<T>(what: &str, f: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(payload) => {
            let text = payload.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| payload.downcast_ref::<String>().cloned());
            fatal(&format!("{what}: {}", text.unwrap_or_else(|| "panic".into())))
        }
    }
}

/// Records the capability catalogue's API version for logs and troubleshooting
/// archives, decoupling `eu4-harmony-core-base` from `eu4-harmony-remote`.
pub fn set_api_version(version: &'static str) {
    let _ = API_VERSION.set(version);
}

/// The capability catalogue's API version recorded at bootstrap.
pub fn api_version() -> &'static str {
    API_VERSION.get().copied().unwrap_or("unknown")
}

/// Configures whether [`broken_invariant`] panics immediately at runtime
/// (enabled by `dev-test-games` / `dev` builds).
pub fn set_panic_on_broken_invariant(enabled: bool) {
    PANIC_ON_BROKEN_INVARIANT.store(enabled, Ordering::Relaxed);
}

/// Ends the game after an unexpected error in framework code
/// (ADR framework-succeeds-or-fails-as-a-whole). In unit tests (`test` or
/// `feature = "testing"`), panics with the detail so a test can observe it.
pub fn fatal(detail: &str) -> ! {
    if cfg!(any(test, feature = "testing")) {
        panic!("fatal: {detail}");
    }
    log!("fatal error, ending the game: {detail}");
    notice::tell_and_wait(notice::Severity::Error, &notice::Message::new("EU4HARMONY_FATAL").arg("DETAIL", detail));
    unsafe { TerminateProcess(GetCurrentProcess(), 3) };
    unreachable!("the process was terminated")
}

/// Records a broken framework invariant that should never happen.
///
/// In unit tests and test-game builds (`dev-test-games` / `dev`), panics
/// immediately so the failure surfaces loudly instead of silently degrading.
/// In player builds, records the failure once in both `core.log` and
/// `report.txt` without terminating the player's game.
pub fn broken_invariant(reported: &AtomicBool, detail: impl std::fmt::Display) {
    if cfg!(any(test, feature = "testing")) || PANIC_ON_BROKEN_INVARIANT.load(Ordering::Relaxed) {
        panic!("broken invariant: {detail}");
    }
    if !reported.swap(true, Ordering::Relaxed) {
        let text = format!("broken invariant: {detail}");
        log!("{text}");
        report::line(text);
        report::write();
    }
}

/// Logs every panic in framework code as it happens, with its thread and
/// backtrace, which only the panic itself still has: the first step of the
/// one way a panic goes. [`guarded`], around every function the game calls
/// (the observer seam and `#[called_by_game]`), then catches it, and
/// [`fatal`] tells the player and ends the game.
pub fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        log::write_within(
            format_args!(
                "panic on thread {} ({}): {info}\n{}",
                thread.name().unwrap_or("of the game's"),
                thread_id(),
                std::backtrace::Backtrace::force_capture()
            ),
            std::time::Duration::from_secs(1),
        );
        default(info);
    }));
}

/// Log file in the game folder, used only when the user directory cannot be
/// determined, so a failure is still written down somewhere.
pub fn open_fallback_log() {
    if !log::is_open() {
        if let Some(dir) = GAME_DIR.get() {
            let _ = log::open(&dir.join("eu4-harmony").join("logs").join("core.log"));
        }
    }
}

/// Opens the log and the report in the user directory's `eu4-harmony\logs`,
/// or the fallback log when the folder cannot be written; returns the folder.
pub fn open_logs(user_dir: &Path) -> PathBuf {
    let user = eu4_harmony_folders::UserFolder::new(user_dir);
    if let Err(e) = log::open(&user.core_log()) {
        open_fallback_log();
        log!("cannot open {}: {e}", user.core_log().display());
    }
    report::open(user.report());
    user.logs()
}

/// Reopens only the framework log after [`log::close`], without rotating
/// `report.txt` again.
pub fn reopen_log(user_dir: Option<&Path>) {
    match user_dir {
        Some(dir) => {
            let user = eu4_harmony_folders::UserFolder::new(dir);
            if let Err(e) = log::open(&user.core_log()) {
                open_fallback_log();
                log!("cannot reopen {}: {e}", user.core_log().display());
            }
        }
        None => open_fallback_log(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "broken invariant: sample mismatch")]
    fn broken_invariant_panics_in_tests() {
        let reported = AtomicBool::new(false);
        broken_invariant(&reported, "sample mismatch");
    }
}
