//! Trim redundant work during a single-player save-to-save switch on the setup
//! screen (`0x11305a0 -> 0x112aba0 -> 0x210000`).
//!
//! When a save is already loaded on the setup screen (`world+0x7480 != 0`) and
//! the player clicks another compatible single-player save, vanilla `0x11305a0`
//! synchronously dispatches `0x112aba0(setup, without_history = 0)` *before*
//! checking whether the click targeted a save or a folder. That runs a full
//! `0x210000(app, 0)` reset — re-reading every `history/` file (~281 ms),
//! refreshing diplomatic caches `0x93fe30` three separate times (~470 ms across
//! `0x210000` and two `0x75f110` calls), rebuilding country/province modifiers
//! (~100 ms), and rebuilding map names (`0x10a9be0`) — all of which is wiped
//! 100 ms later when `0x1130bb0 -> 0x110d760 -> 0x5cf740` clears the world and
//! loads the clicked save.
//!
//! When clicking a compatible single-player save (so `0x1130bb0` will proceed
//! directly to `0x1130f40` without showing the old-version Cancel dialog), this
//! speed-up:
//! 1. Forwards `without_history = 0` unchanged to `0x112aba0` so its
//!    `0x112abe7..0x112ac92` save/restore of `world+0xa50` (local human player
//!    slots) still runs, and skips the `history/` reload (`0x7ea2c0` /
//!    `0x7e8470`) at `0x210485` inside `0x210000` instead.
//! 2. Inside that revert only, skips the immediately-overwritten `0x93fe30` /
//!    `0x327dc0` / `0x9f9500` / `0x10a9be0` passes while keeping `0xa40700`
//!    (province display-name reset) and `0x75f110`'s active-country vector clear
//!    intact.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::{
    application::functions::RESET_GAME_HISTORY_CHECK,
    campaign::{
        functions::{MAKE_NAMES, REBUILD_PROVINCE_MODIFIERS},
        globals::WORLD,
        world::MULTIPLAYER as WORLD_MULTIPLAYER,
    },
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::cell::Cell;

const ON_SAVE_CLICK: usize = 0x11305a0;
const REVERT_SAVE: usize = 0x112aba0;
const IS_SAVE_COMPATIBLE: usize = 0xb29ca0;
const SAVE_ENTRY_VTABLE: usize = 0x1d65e28;
const SETUP_APPLY_LOADED_SAVE: usize = 0x110d760;
const SETUP_ENQUEUE_LOAD_CMD: usize = 0x1133815;
const SETUP_ENQUEUE_LOAD_NEXT: usize = 0x113381c;
const SAVE_ENTRY_IS_DIR: usize = 0xa0;
const SAVE_ENTRY_META: usize = 0xa8;
const SAVE_ENTRY_IS_CLOUD: usize = 0x1a8;
const SAVE_ENTRY_PATH: usize = 0x280;
const SAVE_ENTRY_PATH_LEN: usize = SAVE_ENTRY_PATH + 0x10;

const RESET_HISTORY_LOAD: usize = 0x21048e;
const RESET_HISTORY_SKIP: usize = 0x21052d;

const RESET_COUNTRY_LOOP_CHECK: usize = 0x2105eb;
const RESET_COUNTRY_LOOP_BODY: usize = 0x2105f0;
const RESET_COUNTRY_LOOP_DONE: usize = 0x210629;

const RESET_PROV_MOD_CALL: usize = 0x210661;
const RESET_PROV_MOD_NEXT: usize = 0x210666;

const ACTIVE_REFRESH_LOOP_BODY: usize = 0x75f150;
const ACTIVE_REFRESH_LOOP_CONT: usize = 0x75f159;
const ACTIVE_REFRESH_LOOP_DONE: usize = 0x75f180;

const REVERT_MAP_NAMES_CALL: usize = 0x112ae94;
const REVERT_MAP_NAMES_NEXT: usize = 0x112ae99;

type OnSaveClick = unsafe extern "C" fn(usize, usize, u8);
type RevertSave = unsafe extern "C" fn(usize, u8);
type IsSaveCompatible = unsafe extern "C" fn(usize) -> u8;
type SetupApplyLoadedSave = unsafe extern "C" fn(usize, usize, usize, u8);

static ORIGINAL_ON_SAVE_CLICK: Function<OnSaveClick> = Function::new();
static ORIGINAL_REVERT_SAVE: Function<RevertSave> = Function::new();
static IS_SAVE_COMPATIBLE_FN: Function<IsSaveCompatible> = Function::new();
static ORIGINAL_APPLY_LOADED_SAVE: Function<SetupApplyLoadedSave> = Function::new();

thread_local! {
    static SWITCHING_TO_COMPATIBLE_SAVE: Cell<bool> = const { Cell::new(false) };
    static SKIPPING_REVERT_REFRESH: Cell<bool> = const { Cell::new(false) };
    static LOAD_ENQUEUED_IN_CLICK: Cell<bool> = const { Cell::new(false) };
    /// `setup` pointer passed to `0x112aba0` when we skipped its history and
    /// modifier rebuilds. Cleared once a save finishes loading or a full revert
    /// runs; used to restore a clean world if the clicked save fails to enqueue
    /// or fails inside `0x110d760 -> 0xd84b80`.
    static PENDING_RECOVER_SETUP: Cell<usize> = const { Cell::new(0) };
}

pub const SPEED_UP: SpeedUp = SpeedUp::new("save-switch-reset", "loading", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            ON_SAVE_CLICK,
            "48 89 5c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 d9 48 81 ec 00 01 00 00",
            "setup screen save entry click handler",
            on_save_click as OnSaveClick,
            &ORIGINAL_ON_SAVE_CLICK,
        ),
        Point::replace(
            REVERT_SAVE,
            "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c 89 74 24 20 55 48 8d 6c 24 b0",
            "setup screen revert save",
            revert_save as RevertSave,
            &ORIGINAL_REVERT_SAVE,
        ),
        Point::keep(IS_SAVE_COMPATIBLE, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 41 56 41 57 48 83 ec 60 48 8b e9", "save meta compatibility check")
            .recorded(IS_SAVE_COMPATIBLE_FN.slot()),
        Point::keep(0x11bfa05usize, "48 8d 05 1c 64 ba 00 48 89 06", "save entry vtable reference").uses(&[SAVE_ENTRY_VTABLE]),
        Point::keep(0x1130915usize, "80 b9 a0 00 00 00 00 74 61", "save entry directory flag read").uses(&[SAVE_ENTRY_IS_DIR]),
        Point::keep(0x1130b3ausize, "49 8d 8d a8 00 00 00 e8 5a 91 9f ff", "save entry meta compatibility call").uses(&[SAVE_ENTRY_META]),
        Point::keep(0x1130b46usize, "49 8d 95 80 02 00 00", "save entry path string address").uses(&[SAVE_ENTRY_PATH]),
        Point::keep(0x1130b60usize, "45 0f b6 85 a8 01 00 00", "save entry cloud flag read").uses(&[SAVE_ENTRY_IS_CLOUD]),
        Point::replace(
            SETUP_APPLY_LOADED_SAVE,
            "48 89 5c 24 10 48 89 74 24 18 55 57 41 56 48 8d 6c 24 b0 48 81 ec 50 01 00 00",
            "setup screen apply loaded save",
            setup_apply_loaded_save as SetupApplyLoadedSave,
            &ORIGINAL_APPLY_LOADED_SAVE,
        ),
        Point::mid_hook(SETUP_ENQUEUE_LOAD_CMD, "c7 40 44 bd 37 00 00", "setup screen enqueues save load command", &ENQUEUE_LOAD_HOOK),
        Point::keep(SETUP_ENQUEUE_LOAD_NEXT, "48 c7 40 48 ff ff 00 00 48 8d 0d 5d b3 b1 00", "setup screen continues enqueueing save load command"),
        Point::mid_hook(
            RESET_GAME_HISTORY_CHECK,
            "45 84 ed 0f 85 9f 00 00 00",
            "skip history reload in game reset during save-switch revert",
            &RESET_HISTORY_HOOK,
        ),
        Point::keep(RESET_HISTORY_LOAD, "48 8b 1d 0b fa 12 02 48 85 db 75 21", "game reset loads history"),
        Point::keep(RESET_HISTORY_SKIP, "45 33 ed 4c 89 6d 38 4c 89 6d 48", "game reset continues after history"),
        Point::mid_hook(
            RESET_COUNTRY_LOOP_CHECK,
            "85 c0 7e 3a 90",
            "skip country diplomatic/modifier refresh during save-switch reset",
            &RESET_COUNTRY_LOOP_HOOK,
        ),
        Point::keep(RESET_COUNTRY_LOOP_BODY, "48 8b 8e e8 1c 00 00 48 8d 15 5a 7c a3 01", "reset country loop body"),
        Point::keep(RESET_COUNTRY_LOOP_DONE, "41 8b fd 48 8b 86 98 1c 00 00", "reset country loop done"),
        Point::mid_hook(RESET_PROV_MOD_CALL, "e8 9a 8e 7e 00", "skip province modifier rebuild during save-switch reset", &RESET_PROV_MOD_HOOK),
        Point::keep(RESET_PROV_MOD_NEXT, "48 8b 8e a8 1c 00 00 48 8b 4c 0b 28", "reset province loop continues to name reset"),
        Point::mid_hook(
            ACTIVE_REFRESH_LOOP_BODY,
            "8b cb 48 8b 85 e8 1c 00 00",
            "skip diplomatic cache refresh in BuildActiveCountries during save-switch reset",
            &ACTIVE_REFRESH_LOOP_HOOK,
        ),
        Point::keep(ACTIVE_REFRESH_LOOP_CONT, "48 8b d6 48 8b 0c c8 e8 cb 0c 1e 00", "BuildActiveCountries refresh loop continues"),
        Point::keep(ACTIVE_REFRESH_LOOP_DONE, "89 bd 14 1d 00 00 89 bd 2c 1d 00 00", "BuildActiveCountries after refresh loop"),
        Point::mid_hook(REVERT_MAP_NAMES_CALL, "e8 47 ed f7 ff", "skip map-name rebuild during save-switch revert", &REVERT_MAP_NAMES_HOOK),
        Point::keep(REVERT_MAP_NAMES_NEXT, "49 8b 7e f8 48 8b 87 30 03 00 00", "revert save continues after map names"),
    ]
}

struct FlagGuard(&'static std::thread::LocalKey<Cell<bool>>, bool);

impl FlagGuard {
    fn set(key: &'static std::thread::LocalKey<Cell<bool>>, value: bool) -> Self {
        let prev = key.try_with(|c| c.replace(value)).unwrap_or(false);
        Self(key, prev)
    }
}

impl Drop for FlagGuard {
    fn drop(&mut self) {
        let _ = self.0.try_with(|c| c.set(self.1));
    }
}

/// Checks whether `clicked_button` belongs to a local, non-directory,
/// compatible save entry (`0x112efa0` stores `CSaveGameEntry*` at
/// `clicked_button + 0x10`).
unsafe fn is_compatible_local_save_click(clicked_button: usize) -> bool {
    let m = eu4_harmony_core_native::hooked_memory();
    let world = (m.at(WORLD) as *const usize).read();
    if world == 0 || clicked_button == 0 {
        return false;
    }
    // Single-player only (`world+0x747c == 0`) with a save currently loaded (`world+0x7480 != 0`).
    if ((world + WORLD_MULTIPLAYER) as *const i32).read() != 0 || ((world + 0x7480) as *const u8).read() == 0 {
        return false;
    }
    let entry = ((clicked_button + 0x10) as *const usize).read();
    if entry == 0 {
        return false;
    }
    if (entry as *const usize).read() != m.at(SAVE_ENTRY_VTABLE) {
        return false;
    }
    // `*(entry + 0xa0) == 0` -> save file (not a directory entry).
    if ((entry + SAVE_ENTRY_IS_DIR) as *const u8).read() != 0 {
        return false;
    }
    // `*(entry + 0x1a8) == 0` -> local save (cloud saves may fail remote reads).
    if ((entry + SAVE_ENTRY_IS_CLOUD) as *const u8).read() != 0 {
        return false;
    }
    // Non-empty path `std::string` at `entry + 0x280` (length at `+0x10`).
    if ((entry + SAVE_ENTRY_PATH_LEN) as *const usize).read() == 0 {
        return false;
    }
    // `0xb29ca0(entry + 0xa8) != 0` -> compatible version, so `0x1130bb0` will
    // load directly without presenting a Cancel confirmation dialog.
    IS_SAVE_COMPATIBLE_FN.get()(entry + SAVE_ENTRY_META) != 0
}

unsafe fn recover_skipped_revert(setup: usize) {
    let _switch_guard = FlagGuard::set(&SWITCHING_TO_COMPATIBLE_SAVE, false);
    let _skip_guard = FlagGuard::set(&SKIPPING_REVERT_REFRESH, false);
    ORIGINAL_REVERT_SAVE.get()(setup, 0);
}

#[called_by_game]
unsafe extern "C" fn on_save_click(setup: usize, clicked_button: usize, is_deferred: u8) {
    eu4_harmony_core_base::guarded("save switch click", || {
        let fast = is_deferred == 0 && is_compatible_local_save_click(clicked_button);
        let _switch_guard = FlagGuard::set(&SWITCHING_TO_COMPATIBLE_SAVE, fast);
        let _enqueue_guard = FlagGuard::set(&LOAD_ENQUEUED_IN_CLICK, false);
        ORIGINAL_ON_SAVE_CLICK.get()(setup, clicked_button, is_deferred);
        // If we skipped the revert refresh on this click yet no `0x37bd` load
        // command was enqueued (e.g. file vanished after list scan), run a full
        // revert immediately so the setup screen never stays half-reset.
        let enqueued = LOAD_ENQUEUED_IN_CLICK.try_with(Cell::get).unwrap_or(false);
        if fast && !enqueued {
            let recover = PENDING_RECOVER_SETUP.try_with(|c| c.replace(0)).unwrap_or(0);
            if recover != 0 {
                recover_skipped_revert(recover);
            }
        }
    });
}

#[called_by_game]
unsafe extern "C" fn revert_save(setup: usize, without_history: u8) {
    eu4_harmony_core_base::guarded("save switch revert", || {
        let switching = SWITCHING_TO_COMPATIBLE_SAVE.try_with(Cell::get).unwrap_or(false);
        let _guard = switching.then(|| FlagGuard::set(&SKIPPING_REVERT_REFRESH, true));
        let _ = PENDING_RECOVER_SETUP.try_with(|c| c.set(if switching { setup } else { 0 }));
        // Keep `without_history` intact so `0x112aba0` preserves `world+0xa50`
        // (local human player slots); history loading inside `0x210000` is
        // skipped at `0x210485` instead.
        ORIGINAL_REVERT_SAVE.get()(setup, without_history);
    });
}

#[called_by_game]
unsafe extern "C" fn setup_apply_loaded_save(setup_offset: usize, a2: usize, a3: usize, a4: u8) {
    eu4_harmony_core_base::guarded("save switch apply loaded save", || {
        ORIGINAL_APPLY_LOADED_SAVE.get()(setup_offset, a2, a3, a4);
        let recover = PENDING_RECOVER_SETUP.try_with(|c| c.replace(0)).unwrap_or(0);
        if recover != 0 {
            let m = eu4_harmony_core_native::hooked_memory();
            let world = (m.at(WORLD) as *const usize).read();
            let loaded = world != 0 && ((world + 0x7480) as *const u8).read() != 0;
            if !loaded {
                recover_skipped_revert(recover);
            }
        }
    });
}

fn mark_load_enqueued() {
    let _ = LOAD_ENQUEUED_IN_CLICK.try_with(|c| c.set(true));
}

fn should_skip_refresh() -> bool {
    SKIPPING_REVERT_REFRESH.try_with(Cell::get).unwrap_or(false)
}

fn maybe_rebuild_prov_mods(prov: usize) {
    if !should_skip_refresh() {
        let m = eu4_harmony_core_native::hooked_memory();
        let _ = REBUILD_PROVINCE_MODIFIERS.call(&m, [prov]);
    }
}

fn maybe_build_map_names(map_gfx: usize, level: u32, force: u8) {
    if !should_skip_refresh() {
        let m = eu4_harmony_core_native::hooked_memory();
        let _ = MAKE_NAMES.call(&m, [map_gfx, level as usize, force as usize]);
    }
}

mid_hook! {
    /// Replaces `test r13b, r13b; jne 0x21052d` at `0x210485`.
    RESET_HISTORY_HOOK(ctx) -> Load = RESET_HISTORY_LOAD, Skip = RESET_HISTORY_SKIP => {
        if (ctx.r13 & 0xff) != 0 || should_skip_refresh() {
            Exit::Skip
        } else {
            Exit::Load
        }
    }
}

mid_hook! {
    /// Replaces `test eax, eax; jle 0x210629; nop` at `0x2105eb`.
    RESET_COUNTRY_LOOP_HOOK(ctx) -> Body = RESET_COUNTRY_LOOP_BODY, Done = RESET_COUNTRY_LOOP_DONE => {
        if (ctx.eax() as i32) <= 0 || should_skip_refresh() {
            Exit::Done
        } else {
            Exit::Body
        }
    }
}

mid_hook! {
    /// Replaces `call 0x9f9500` at `0x210661`.
    RESET_PROV_MOD_HOOK(ctx) -> Next = RESET_PROV_MOD_NEXT => {
        maybe_rebuild_prov_mods(ctx.rcx);
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `mov ecx, ebx; mov rax, [rbp+0x1ce8]` at `0x75f150`.
    ACTIVE_REFRESH_LOOP_HOOK(ctx) -> Cont = ACTIVE_REFRESH_LOOP_CONT, Done = ACTIVE_REFRESH_LOOP_DONE => {
        if should_skip_refresh() {
            ctx.rcx = unsafe { *(ctx.frame_addr(0x1ce8) as *const usize) };
            Exit::Done
        } else {
            ctx.set_ecx(ctx.ebx());
            ctx.rax = unsafe { *(ctx.frame_addr(0x1ce8) as *const usize) };
            Exit::Cont
        }
    }
}

mid_hook! {
    /// Replaces `call 0x10a9be0` at `0x112ae94`.
    REVERT_MAP_NAMES_HOOK(ctx) -> Next = REVERT_MAP_NAMES_NEXT => {
        maybe_build_map_names(ctx.rcx, ctx.edx(), (ctx.r8 & 0xff) as u8);
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `mov dword ptr [rax+0x44], 0x37bd` at `0x1133815`.
    ENQUEUE_LOAD_HOOK(ctx) -> Next = SETUP_ENQUEUE_LOAD_NEXT => {
        unsafe { *((ctx.rax + 0x44) as *mut u32) = 0x37bd };
        mark_load_enqueued();
        Exit::Next
    }
}
