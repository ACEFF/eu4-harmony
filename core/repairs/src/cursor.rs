//! What the game's cursor updates pass to SDL and Windows, in vanilla too:
//! both `CMouse::SetCursor` (`0x162e410`, vtable `0x1da3530` slot `+0x20`) and
//! the main loop in `CApplication::Run` (`0x14c2dd9..0x14c2e0e`) write the
//! address of the `HCURSOR` slot (`&mouse->cursors[idx]`) into
//! `SDL_Cursor->driverdata` (`[cur + 8]`) instead of the `HCURSOR` handle
//! itself, then call `SetCursor(*slot)` followed immediately by
//! `SDL_SetCursor(cur)`. `WIN_ShowCursor` (`0x1767930`) copies that invalid
//! heap pointer into `SDL_cursor` (`0x2336140`) and passes it to `SetCursor`,
//! which fails with `ERROR_INVALID_CURSOR_HANDLE (1402)`. Every subsequent
//! `WM_SETCURSOR` in `WIN_WindowProc` (`0x173b0d5`) fails for the same reason,
//! so the game tried to mask the bug by reapplying the cursor on every
//! `CApplication::Run` iteration and skipping index deduplication whenever
//! `idx == 0` (`normal.cur`).
//!
//! This repair stores the real `HCURSOR` in `SDL_Cursor->driverdata`, lets
//! `SDL_SetCursor` / `WIN_ShowCursor` and `WM_SETCURSOR` apply it cleanly,
//! deduplicates unchanged cursor indices (including `0`) on the OS main
//! thread, replaces the per-iteration `CApplication::Run` cursor stomp with an
//! inline check that drains deferred background-thread requests, and suppresses
//! cursor mutations from the framework's simulation thread (such as offloaded
//! local autosaves calling `0x4708d0`).
use eu4_harmony_core_base::{called_by_game, current_thread_role, main_thread, ThreadRole};
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::points::{Function, Point};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

/// `CMouse` vtable (`0x1da3530`), its `SetCursor(int)` slot (`+0x20`), and the
/// method itself (`0x162e410`).
const MOUSE_VTABLE: usize = 0x1da3530;
const MOUSE_SET_CURSOR_SLOT: usize = 0x20;
const MOUSE_SET_CURSOR: usize = 0x162e410;
/// `CMouse` fields: current cursor index (`+0xf0`) and table of `CURSOR_COUNT`
/// loaded `HCURSOR` handles (`+0x150`, `0xe0` bytes zeroed in `0x162e540`).
const MOUSE_CURSOR_INDEX: usize = 0xf0;
const MOUSE_CURSORS: usize = 0x150;
const CURSOR_COUNT: usize = 28;
const CURSOR_TABLE_BYTES: usize = CURSOR_COUNT * 8;

/// `CInput` global (`0x23494e8`) and its `CMouse*` field (`+0x8`), read by
/// `0x470860` and `0x4708d0`.
const INPUT_GLOBAL: usize = 0x23494e8;
const INPUT_MOUSE: usize = 0x8;

/// Global pointer to the last applied `HCURSOR` slot (`&mouse->cursors[idx]`),
/// read and written only by `0x14c2dd9`, `0x14c2e07`, and `0x162e467`.
const LAST_CURSOR_SLOT: usize = 0x23494e0;

/// Per-iteration cursor reapplication block in `CApplication::Run`
/// (`0x14c2dd9..0x14c2e0e`).
const APP_RUN_CURSOR: usize = 0x14c2dd9;
const APP_RUN_CURSOR_BODY: usize = 0x14c2de0;
const APP_RUN_CURSOR_DONE: usize = 0x14c2e0e;

/// SDL cursor functions and Windows backend state.
const SDL_GET_CURSOR: usize = 0x17344f0;
const SDL_SET_CURSOR: usize = 0x17357e0;
const SDL_CURSOR_DRIVERDATA: usize = 0x8;
const SDL_WIN_SHOW_CURSOR: usize = 0x1767930;
const SDL_WIN_WM_SETCURSOR: usize = 0x173b0cb;
const SDL_WIN_CURSOR: usize = 0x2336140;

type SdlGetCursor = unsafe extern "C" fn() -> usize;
type SdlSetCursor = unsafe extern "C" fn(usize);

static ORIGINAL_SET_CURSOR: AtomicUsize = AtomicUsize::new(0);
static SDL_GET_CURSOR_FN: Function<SdlGetCursor> = Function::new();
static SDL_SET_CURSOR_FN: Function<SdlSetCursor> = Function::new();

/// Cursor index requested by a non-main game thread (such as a loading
/// thread), drained on the next `CApplication::Run` iteration on the OS main
/// thread. Negative means no pending request.
static PENDING_CURSOR_INDEX: AtomicI32 = AtomicI32::new(-1);

/// Top-level dispatch decision in [`set_cursor_hook`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookDispatch {
    /// Invalid mouse/index or suppressed simulation-domain call.
    Ignore,
    /// Defer `idx` to the OS main thread's next `CApplication::Run` turn.
    DeferToMain(i32),
    /// Apply `idx` on the OS main thread immediately.
    ApplyOnMain,
}

fn is_valid_cursor_index(idx: i32) -> bool {
    usize::try_from(idx).is_ok_and(|i| i < CURSOR_COUNT)
}

fn decide_hook_dispatch(role: ThreadRole, mouse: usize, idx: i32) -> HookDispatch {
    if mouse == 0 || !is_valid_cursor_index(idx) {
        return HookDispatch::Ignore;
    }
    match role {
        ThreadRole::Main => HookDispatch::ApplyOnMain,
        ThreadRole::Simulation | ThreadRole::SimParallelWorker => HookDispatch::Ignore,
        ThreadRole::MainParallelWorker | ThreadRole::Background => HookDispatch::DeferToMain(idx),
    }
}

fn should_apply_on_main(idx: i32, current_idx: i32, hcursor: usize, sdl_cursor_driverdata: Option<usize>) -> bool {
    if !is_valid_cursor_index(idx) || hcursor == 0 {
        return false;
    }
    !(current_idx == idx && sdl_cursor_driverdata == Some(hcursor))
}

/// Applies `idx` on the OS main thread if it differs from the currently active
/// cursor index or `SDL_Cursor->driverdata`.
fn apply_cursor_on_main(m: &Memory, mouse: usize, idx: i32) {
    if mouse == 0 || !is_valid_cursor_index(idx) {
        return;
    }
    let slot_addr = mouse + MOUSE_CURSORS + (idx as usize) * 8;
    let Ok(hcursor) = m.ptr(slot_addr) else {
        return;
    };
    let Ok(current_idx) = m.i32(mouse + MOUSE_CURSOR_INDEX) else {
        return;
    };
    let sdl_cur = if SDL_GET_CURSOR_FN.address() != 0 { unsafe { SDL_GET_CURSOR_FN.get()() } } else { 0 };
    let driverdata = if sdl_cur != 0 { m.ptr(sdl_cur + SDL_CURSOR_DRIVERDATA).ok() } else { None };
    if !should_apply_on_main(idx, current_idx, hcursor, driverdata) {
        return;
    }
    let _ = m.write(mouse + MOUSE_CURSOR_INDEX, &idx.to_le_bytes());
    let _ = m.write(m.at(LAST_CURSOR_SLOT), &(slot_addr as u64).to_le_bytes());
    if sdl_cur != 0 && m.write(sdl_cur + SDL_CURSOR_DRIVERDATA, &(hcursor as u64).to_le_bytes()).is_ok() && SDL_SET_CURSOR_FN.address() != 0 {
        unsafe { SDL_SET_CURSOR_FN.get()(sdl_cur) };
    }
}

/// Replacement for `CMouse::SetCursor(int)` (`0x162e410`, vtable `0x1da3530`
/// slot `+0x20`).
#[called_by_game]
unsafe extern "C" fn set_cursor_hook(mouse: usize, idx: i32) {
    // Before bootstrap records `MAIN_THREAD`, treat early calls as main-thread.
    let role = if main_thread() == 0 { ThreadRole::Main } else { current_thread_role() };
    match decide_hook_dispatch(role, mouse, idx) {
        HookDispatch::Ignore => {}
        HookDispatch::DeferToMain(pending_idx) => {
            PENDING_CURSOR_INDEX.store(pending_idx, Ordering::Release);
        }
        HookDispatch::ApplyOnMain => {
            // A direct main-thread cursor update supersedes any earlier
            // background-thread request.
            PENDING_CURSOR_INDEX.store(-1, Ordering::Release);
            let m = eu4_harmony_core_native::hooked_memory();
            apply_cursor_on_main(&m, mouse, idx);
        }
    }
}

/// Drains a pending background-thread cursor request on the OS main thread at
/// the top of `CApplication::Run`.
fn drain_pending_cursor() {
    let idx = PENDING_CURSOR_INDEX.swap(-1, Ordering::AcqRel);
    if idx < 0 {
        return;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let Ok(input) = m.ptr(m.at(INPUT_GLOBAL)) else {
        return;
    };
    if input == 0 {
        return;
    }
    let Ok(mouse) = m.ptr(input + INPUT_MOUSE) else {
        return;
    };
    apply_cursor_on_main(&m, mouse, idx);
}

mid_hook! {
    /// Replaces the per-iteration cursor stomp in `CApplication::Run`
    /// (`0x14c2dd9..0x14c2e0e`): skips directly to `0x14c2e0e` on the common path
    /// when no non-main background thread queued a cursor change.
    APP_RUN_CURSOR_HOOK(_ctx) -> Done = APP_RUN_CURSOR_DONE => {
        if PENDING_CURSOR_INDEX.load(Ordering::Relaxed) >= 0 {
            drain_pending_cursor();
        }
        Exit::Done
    }
}

/// The repair as the world reset sees it ([`super::REPAIRS`]): it counts
/// nothing.
pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

/// Cursor manager `set_busy` (`0x4708d0`, reached from `0x5cbde0` during
/// `DO_AUTOSAVE`): safe on the simulation thread because `set_cursor_hook`
/// suppresses `ThreadRole::Simulation` and `ThreadRole::SimParallelWorker`
/// calls to `CMouse::SetCursor` and offloaded autosaves reject tablet mode
/// (`OTHER_CAMERA != 0`).
const CURSOR_MANAGER_SET_BUSY: usize = 0x4708d0;

/// Function RVAs whose simulation-thread cursor mutations are suppressed by this repair.
pub fn simulation_suppressed_rvas() -> &'static [u32] {
    &[MOUSE_SET_CURSOR as u32, CURSOR_MANAGER_SET_BUSY as u32]
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::method(MOUSE_VTABLE, MOUSE_SET_CURSOR_SLOT, MOUSE_SET_CURSOR, "mouse set cursor method")
            .redirected(set_cursor_hook as *const () as usize, &ORIGINAL_SET_CURSOR),
        Point::keep(
            MOUSE_SET_CURSOR,
            "48 83 ec 28 8b 81 f0 00 00 00 3b c2 75 04 85 c0 75 51 89 91 f0 00 00 00 48 81 c1 50 01 00 00",
            "mouse set cursor index check and table offset",
        )
        .uses(&[MOUSE_CURSOR_INDEX, MOUSE_CURSORS]),
        Point::keep(
            0x162e440usize,
            "e8 ab 60 10 00 48 8b f8 48 85 c0 74 0d 48 89 58 08 48 8b 0b ff 15 ce 89 53 00 48 8b cf e8 7e 73 10 00 48 8b 7c 24 20 48 89 1d 72 b0 d1 00",
            "mouse set cursor SDL driverdata and global slot write",
        )
        .uses(&[SDL_CURSOR_DRIVERDATA, LAST_CURSOR_SLOT]),
        Point::keep(0x162e574usize, "48 8d b1 50 01 00 00 33 d2 41 b8 e0 00 00 00", "mouse cursor table size").uses(&[MOUSE_CURSORS, CURSOR_TABLE_BYTES]),
        Point::keep(0x47089dusize, "48 8b 05 44 8c ed 01 48 8b 48 08 48 85 c9 74 09 48 8b 01 8b d7 ff 50 20", "cursor manager mouse lookup").uses(&[
            INPUT_GLOBAL,
            INPUT_MOUSE,
            MOUSE_SET_CURSOR_SLOT,
        ]),
        Point::keep(CURSOR_MANAGER_SET_BUSY, "40 53 48 83 ec 30 48 8d 59 08 48 89 5c 24 20 c6 44 24 28 00 48 8b 0b 84 d2", "cursor manager set busy"),
        Point::mid_hook(APP_RUN_CURSOR, "48 8b 1d 00 67 e8 00", "application loop cursor reapply", &APP_RUN_CURSOR_HOOK).uses(&[LAST_CURSOR_SLOT]),
        Point::keep(
            APP_RUN_CURSOR_BODY,
            "48 85 db 74 29 e8 06 17 27 00 48 8b f8 48 85 c0 74 0d 48 89 58 08 48 8b 0b ff 15 29 40 6a 00 48 8b cf e8 d9 29 27 00 48 89 1d d2 66 e8 00",
            "application loop cursor reapply body",
        )
        .uses(&[SDL_CURSOR_DRIVERDATA, LAST_CURSOR_SLOT]),
        Point::keep(APP_RUN_CURSOR_DONE, "b2 01 48 8b ce e8 88 f7 ff ff", "application loop frame call after cursor"),
        Point::keep(SDL_GET_CURSOR, "48 ff 25 d9 c1 87 00", "SDL_GetCursor jump").recorded(SDL_GET_CURSOR_FN.slot()),
        Point::keep(SDL_SET_CURSOR, "48 ff 25 e1 ae 87 00", "SDL_SetCursor jump").recorded(SDL_SET_CURSOR_FN.slot()),
        Point::keep(SDL_WIN_SHOW_CURSOR, "48 83 ec 28 48 85 c9 74 06 48 8b 41 08 eb 02 33 c0 48 89 05 f8 e7 bc 00", "SDL WIN_ShowCursor driverdata load")
            .uses(&[SDL_CURSOR_DRIVERDATA, SDL_WIN_CURSOR]),
        Point::keep(SDL_WIN_WM_SETCURSOR, "66 44 39 b5 f8 00 00 00 75 15 48 8b 0d 64 b0 bf 00 ff 15 46 bd 42 00", "SDL WIN_WindowProc WM_SETCURSOR")
            .uses(&[SDL_WIN_CURSOR]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_cursor_is_applied_first_time_and_deduplicated_thereafter() {
        let normal_handle = 0x1001_0000usize;
        let idc_arrow = 0x0001_0003usize;

        // Even when mouse+0xf0 starts at 0, the initial driverdata is IDC_ARROW,
        // so the first SetCursor(0) must apply normal.cur.
        assert!(should_apply_on_main(0, 0, normal_handle, Some(idc_arrow)));

        // Once mouse+0xf0 == 0 and driverdata == normal_handle, repeat calls are no-ops.
        assert!(!should_apply_on_main(0, 0, normal_handle, Some(normal_handle)));

        // Fallback IDC_ARROW handle matching initial driverdata is also deduplicated.
        assert!(!should_apply_on_main(0, 0, idc_arrow, Some(idc_arrow)));

        // Missing SDL cursor still allows updating mouse+0xf0 and LAST_CURSOR_SLOT.
        assert!(should_apply_on_main(0, 0, normal_handle, None));

        // Switching to busy.ani (1) applies; repeating busy.ani is a no-op.
        let busy_handle = 0x1002_0000usize;
        assert!(should_apply_on_main(1, 0, busy_handle, Some(normal_handle)));
        assert!(!should_apply_on_main(1, 1, busy_handle, Some(busy_handle)));
    }

    #[test]
    fn hook_dispatch_handles_every_thread_role_and_guards_mouse_and_bounds() {
        let mouse = 0x2000_0000usize;
        assert_eq!(decide_hook_dispatch(ThreadRole::Main, mouse, 0), HookDispatch::ApplyOnMain);
        assert_eq!(decide_hook_dispatch(ThreadRole::Simulation, mouse, 1), HookDispatch::Ignore);
        assert_eq!(decide_hook_dispatch(ThreadRole::SimParallelWorker, mouse, 1), HookDispatch::Ignore);
        assert_eq!(decide_hook_dispatch(ThreadRole::MainParallelWorker, mouse, 1), HookDispatch::DeferToMain(1));
        assert_eq!(decide_hook_dispatch(ThreadRole::Background, mouse, 1), HookDispatch::DeferToMain(1));
        assert_eq!(decide_hook_dispatch(ThreadRole::Main, 0, 0), HookDispatch::Ignore);
        assert_eq!(decide_hook_dispatch(ThreadRole::Main, mouse, -1), HookDispatch::Ignore);
        assert_eq!(decide_hook_dispatch(ThreadRole::Main, mouse, CURSOR_COUNT as i32), HookDispatch::Ignore);
        assert_eq!(decide_hook_dispatch(ThreadRole::Background, mouse, -1), HookDispatch::Ignore);
        assert_eq!(decide_hook_dispatch(ThreadRole::Background, mouse, CURSOR_COUNT as i32), HookDispatch::Ignore);
    }

    #[test]
    fn main_apply_ignores_out_of_range_indices_and_null_handles() {
        assert!(!should_apply_on_main(-1, 0, 0x1001, Some(0x2002)));
        assert!(!should_apply_on_main(CURSOR_COUNT as i32, 0, 0x1001, Some(0x2002)));
        assert!(!should_apply_on_main(0, 1, 0, Some(0x2002)));
    }
}
