//! Parallel whole-map province modifier rebuilds (`0x9f9500`) across five
//! batch call sites in new-game setup and save loading:
//!
//! 1. `0x7760b0` pass 1 (`0x776454..0x77649e`, `RebuildCachedData` — runs once
//!    in new-game init and twice in save loads).
//! 2. `0x7760b0` pass 2 (`0x7767bc..0x776800`, second whole-map pass inside the
//!    same `RebuildCachedData`).
//! 3. `0x773a30` (`0x773adf..0x773b09`, end of new-game setup).
//! 4. `0x773b20` L527 (`0x7743a5..0x7743ba`, hoisted out of the discovery/winter
//!    province loop into one whole-map parallel batch at loop exit).
//! 5. `0x773370` (`0x7739cd..0x773a07`, hoisted out of the savegame-fix province
//!    loop into one whole-map parallel batch at loop exit).
//!
//! Audit of `0x9f9500` (`0x95c560` + `0x9f95d0` + `0x960330` and all 36
//! contributors in `0x1cd0430..0x1cd0550`):
//! - Each call uses a 9 KB stack-local temporary and writes only to its own
//!   province (`province + 0x988..`).
//! - Contributors `0x95d630`, `0x95f050`, and `0xa07320` call `0x93d750`
//!   (country modifiers), which is a read-only getter using a per-thread
//!   lock-free table (`0xdf320`) for re-entrancy detection.
//! - Contributor `0x95dff0` (`add great project modifiers to a province`) calls
//!   `0x7d0f80(great_project)` (`refresh great project modifiers`) for every
//!   province matching a great project's province, area, or region. `0x7d0f80`
//!   destroys and rebuilds four `CModifierSet`s in place on the shared
//!   `CGreatProject` object, so concurrent worker calls on provinces in the
//!   same area or region corrupt the heap (`0xc0000374`). Before dispatching
//!   workers, the main thread refreshes every active great project once via
//!   `0x7d0f80`, and `refresh_great_project_hook` turns `0x7d0f80` into a no-op
//!   for the duration of the parallel batch.
//! - Contributor `0x95f750` and `0x9f9500` toggle `RANDOM_FORBIDDEN` (`0x1fd10c4`)
//!   only when OOS sync logging is enabled (`*(0x14d4c80() + 0x38) & 1 != 0`).
//!   We fall back to serial when OOS logging is on, and hold `RANDOM_FORBIDDEN`
//!   at `1` across the parallel batch.
use crate::pool::Work;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::mid_hook;
use eu4_harmony_core_native::objects::{
    campaign::{
        functions::{REBUILD_PROVINCE_MODIFIERS, STATIC_LOGGER_INIT},
        globals::RANDOM_FORBIDDEN,
        province::SIZE as PROVINCE_SIZE,
        world::{
            GREAT_PROJECTS as WORLD_GREAT_PROJECTS, GREAT_PROJECTS_COUNT, GREAT_PROJECTS_DATA, PROVINCES as WORLD_PROVINCES,
            PROVINCE_PTRS as WORLD_PROVINCE_PTRS,
        },
    },
    GreatProject,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const CACHED_DATA_PASS1_START: usize = 0x776454;
const CACHED_DATA_PASS1_DONE: usize = 0x77649e;

const CACHED_DATA_PASS2_START: usize = 0x7767bc;
const CACHED_DATA_PASS2_DONE: usize = 0x776800;

const SETUP_773A30_START: usize = 0x773adf;
const SETUP_773A30_DONE: usize = 0x773b09;

const SETUP_L527_CALL: usize = 0x7743a5;
const SETUP_L527_EXIT: usize = 0x7743ba;
const SETUP_L527_LOOP_HEAD: usize = 0x7740c0;

const SAVE_FIX_773370_CALL: usize = 0x7739cd;
const SAVE_FIX_773370_NEXT: usize = 0x7739d5;
const SAVE_FIX_773370_EXIT: usize = 0x773a07;
const SAVE_FIX_773370_DONE: usize = 0x773a10;
use eu4_harmony_core_native::objects::application::functions::VECTOR_U32_DTOR;

const WORLD_PROVINCE_SLOTS_BEGIN: usize = eu4_harmony_core_native::objects::World::PROVINCE_SLOTS_BEGIN;
const WORLD_PROVINCE_SLOTS_END: usize = eu4_harmony_core_native::objects::World::PROVINCE_SLOTS_END;
const WORLD_PROVINCE_PTRS_COUNT: usize = eu4_harmony_core_native::objects::World::PROVINCE_PTRS_COUNT;

const REFRESH_GREAT_PROJECT_MODIFIERS: usize = 0x7d0f80;
const GREAT_PROJECT_IS_ACTIVE_CALL: usize = 0x95e036;
const GREAT_PROJECT_IS_ACTIVE_VTABLE_OFFSET: usize = 0x58;

const CHUNK_SIZE: usize = 64;
const PARALLEL_THRESHOLD: usize = 128;
const TIMEOUT: Duration = Duration::from_secs(60);

type RefreshGreatProjectFn = unsafe extern "C" fn(usize);

static ORIG_REFRESH_GREAT_PROJECT: Function<RefreshGreatProjectFn> = Function::new();
static IN_PROV_MOD_BATCH: AtomicBool = AtomicBool::new(false);

/// Parallelizes whole-map `0x9f9500` province modifier rebuild loops in new-game
/// setup and `RebuildCachedData` (`0x7760b0`).
pub const SPEED_UP: SpeedUp = SpeedUp::new("province-modifiers", "loading", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            REFRESH_GREAT_PROJECT_MODIFIERS,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 20",
            "refresh great project modifiers (pre-warmed before parallel province modifier batch)",
            refresh_great_project_hook as RefreshGreatProjectFn,
            &ORIG_REFRESH_GREAT_PROJECT,
        ),
        Point::keep(GREAT_PROJECT_IS_ACTIVE_CALL, "48 8b 03 48 8b cb ff 50 58 84 c0 0f", "CGreatProject::IsActive vtable slot")
            .uses(&[GREAT_PROJECT_IS_ACTIVE_VTABLE_OFFSET]),
        Point::mid_hook(
            CACHED_DATA_PASS1_START,
            "41 8b df 48 8b 87 98 1c 00 00 48 2b 87 90 1c 00 00 48 c1 f8 03 3b c3 7e 31",
            "RebuildCachedData pass 1 province modifier loop",
            &CACHED_DATA_PASS1,
        ),
        Point::keep(CACHED_DATA_PASS1_DONE, "48 8b 9f e8 1c 00 00 48 8b b7 f0 1c 00 00", "after RebuildCachedData pass 1"),
        Point::mid_hook(
            CACHED_DATA_PASS2_START,
            "49 2b d0 48 c1 fa 03 83 fa 01 7e 38 0f 1f 84 00 00 00 00 00",
            "RebuildCachedData pass 2 province modifier loop",
            &CACHED_DATA_PASS2,
        ),
        Point::keep(CACHED_DATA_PASS2_DONE, "48 8b 87 f0 1c 00 00 48 2b 87 e8 1c 00 00", "after RebuildCachedData pass 2"),
        Point::mid_hook(
            SETUP_773A30_START,
            "48 8b 9d d8 1c 00 00 8b 95 e4 1c 00 00 48 63 c2 48 8d 3c c3 48 3b df 74 11",
            "0x773a30 province modifier loop",
            &SETUP_773A30,
        ),
        Point::keep(SETUP_773A30_DONE, "48 8b 5c 24 58 48 8b 6c 24 60 48 83 c4 30", "after 0x773a30 province modifier loop"),
        Point::mid_hook(
            SETUP_L527_CALL,
            "49 8b ce e8 53 51 28 00 49 83 c4 08 4d 3b e5 0f 85 06 fd ff ff",
            "new-game L527 province modifier call hoisted to batch",
            &SETUP_L527,
        ),
        Point::keep(SETUP_L527_EXIT, "33 ff b2 01 4c 8b ad 20 02 00 00 49 8b cd", "after new-game L527 province loop"),
        Point::keep(SETUP_L527_LOOP_HEAD, "4d 8b 34 24 49 8d be f8 08 00 00", "new-game L527 province loop head"),
        Point::write(SAVE_FIX_773370_CALL, "48 8b cf e8 2b 5b 28 00", "0x773370 province modifier call hoisted to batch", "90 90 90 90 90 90 90 90"),
        Point::keep(SAVE_FIX_773370_NEXT, "48 8b cf e8 43 78 29 00", "0x773370 continues to 0xa0b220"),
        Point::mid_hook(
            SAVE_FIX_773370_EXIT,
            "48 8d 4d ef e8 d0 09 92 ff",
            "0x773370 parallel province modifier batch at loop exit",
            &SAVE_FIX_773370_EXIT_HOOK,
        ),
        Point::keep(SAVE_FIX_773370_DONE, "48 81 c4 a8 00 00 00 41 5f 41 5e 41 5d 41 5c 5f 5e 5b", "0x773370 epilogue after custom nation vector dtor"),
    ]
}

#[inline]
unsafe fn oos_logging_enabled() -> bool {
    let m = eu4_harmony_core_native::hooked_memory();
    let logger = STATIC_LOGGER_INIT.call(&m, []).unwrap_or(0);
    logger != 0 && (unsafe { *((logger + 0x38) as *const u8) } & 1) != 0
}

#[called_by_game]
unsafe extern "C" fn refresh_great_project_hook(gp: usize) {
    if IN_PROV_MOD_BATCH.load(Ordering::Acquire) {
        return;
    }
    unsafe { (ORIG_REFRESH_GREAT_PROJECT.get())(gp) };
}

/// Refreshes every active `CGreatProject`'s four `CModifierSet`s once on the
/// main thread so workers running `0x95dff0` only read them without racing on
/// in-place heap teardown/rebuilds inside `0x7d0f80`.
unsafe fn prewarm_great_projects(world: usize) {
    let mgr = unsafe { *((world + WORLD_GREAT_PROJECTS) as *const usize) };
    if mgr == 0 {
        return;
    }
    let data = unsafe { *((mgr + GREAT_PROJECTS_DATA) as *const usize) };
    let count = unsafe { *((mgr + GREAT_PROJECTS_COUNT) as *const i32) };
    if data == 0 || count <= 0 {
        return;
    }
    let refresh = ORIG_REFRESH_GREAT_PROJECT.get();
    for i in 0..count as usize {
        let gp = data + i * GreatProject::SIZE;
        let vtable = unsafe { *(gp as *const usize) };
        if vtable == 0 {
            continue;
        }
        let is_active: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + GREAT_PROJECT_IS_ACTIVE_VTABLE_OFFSET) as *const usize)) };
        if unsafe { is_active(gp) } != 0 {
            unsafe { refresh(gp) };
        }
    }
}

struct BatchGuard {
    forbidden: *mut u8,
    prev_forbidden: u8,
}

impl BatchGuard {
    unsafe fn enter(forbidden: *mut u8) -> Self {
        let prev_forbidden = unsafe { *forbidden };
        unsafe { *forbidden = 1 };
        IN_PROV_MOD_BATCH.store(true, Ordering::Release);
        Self { forbidden, prev_forbidden }
    }
}

impl Drop for BatchGuard {
    fn drop(&mut self) {
        IN_PROV_MOD_BATCH.store(false, Ordering::Release);
        unsafe { *self.forbidden = self.prev_forbidden };
    }
}

struct RangeWork {
    base: usize,
    start_idx: usize,
    total: usize,
    next: AtomicUsize,
    abandoned: AtomicBool,
}

impl Work for RangeWork {
    fn work(&self, _on_worker: bool) {
        let m = eu4_harmony_core_native::hooked_memory();
        loop {
            if self.abandoned.load(Ordering::Relaxed) {
                return;
            }
            let offset = self.next.fetch_add(CHUNK_SIZE, Ordering::Relaxed);
            if offset >= self.total {
                return;
            }
            let end = (offset + CHUNK_SIZE).min(self.total);
            for k in offset..end {
                let prov = self.base + (self.start_idx + k) * PROVINCE_SIZE;
                let _ = REBUILD_PROVINCE_MODIFIERS.call(&m, [prov]);
            }
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

struct PtrListWork {
    ptrs: usize,
    count: usize,
    next: AtomicUsize,
    abandoned: AtomicBool,
}

impl Work for PtrListWork {
    fn work(&self, _on_worker: bool) {
        let ptrs = self.ptrs as *const usize;
        let m = eu4_harmony_core_native::hooked_memory();
        loop {
            if self.abandoned.load(Ordering::Relaxed) {
                return;
            }
            let start = self.next.fetch_add(CHUNK_SIZE, Ordering::Relaxed);
            if start >= self.count {
                return;
            }
            let end = (start + CHUNK_SIZE).min(self.count);
            for i in start..end {
                let prov = unsafe { *ptrs.add(i) };
                if prov != 0 {
                    let _ = REBUILD_PROVINCE_MODIFIERS.call(&m, [prov]);
                }
            }
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

unsafe fn rebuild_range_by_id(world: usize, start_idx: usize) {
    if world == 0 {
        return;
    }
    let slots_begin = unsafe { *((world + WORLD_PROVINCE_SLOTS_BEGIN) as *const usize) };
    let slots_end = unsafe { *((world + WORLD_PROVINCE_SLOTS_END) as *const usize) };
    if slots_end <= slots_begin {
        return;
    }
    let prov_count = (slots_end - slots_begin) / std::mem::size_of::<usize>();
    if prov_count <= start_idx {
        return;
    }
    let base = unsafe { *((world + WORLD_PROVINCES) as *const usize) };
    if base == 0 {
        return;
    }
    let total = prov_count - start_idx;
    let pool = crate::loading::pool();
    let m = eu4_harmony_core_native::hooked_memory();

    if total < PARALLEL_THRESHOLD || pool.is_broken() || unsafe { oos_logging_enabled() } {
        for idx in start_idx..prov_count {
            let _ = REBUILD_PROVINCE_MODIFIERS.call(&m, [base + idx * PROVINCE_SIZE]);
        }
        return;
    }

    unsafe { prewarm_great_projects(world) };
    let guard = unsafe { BatchGuard::enter(m.at(RANDOM_FORBIDDEN) as *mut u8) };

    let work = Arc::new(RangeWork { base, start_idx, total, next: AtomicUsize::new(0), abandoned: AtomicBool::new(false) });
    let ran = pool.run_draining(work, TIMEOUT, "province-modifiers: range pool timed out").is_some();
    drop(guard);

    if !ran {
        for idx in start_idx..prov_count {
            let _ = REBUILD_PROVINCE_MODIFIERS.call(&m, [base + idx * PROVINCE_SIZE]);
        }
    }
}

unsafe fn rebuild_ptr_list(world: usize) {
    if world == 0 {
        return;
    }
    let ptrs = unsafe { *((world + WORLD_PROVINCE_PTRS) as *const usize) };
    let count = unsafe { *((world + WORLD_PROVINCE_PTRS_COUNT) as *const i32) };
    if ptrs == 0 || count <= 0 {
        return;
    }
    let count = count as usize;
    let pool = crate::loading::pool();
    let m = eu4_harmony_core_native::hooked_memory();

    if count < PARALLEL_THRESHOLD || pool.is_broken() || unsafe { oos_logging_enabled() } {
        let slice = ptrs as *const usize;
        for i in 0..count {
            let p = unsafe { *slice.add(i) };
            if p != 0 {
                let _ = REBUILD_PROVINCE_MODIFIERS.call(&m, [p]);
            }
        }
        return;
    }

    unsafe { prewarm_great_projects(world) };
    let guard = unsafe { BatchGuard::enter(m.at(RANDOM_FORBIDDEN) as *mut u8) };

    let work = Arc::new(PtrListWork { ptrs, count, next: AtomicUsize::new(0), abandoned: AtomicBool::new(false) });
    let ran = pool.run_draining(work, TIMEOUT, "province-modifiers: ptr list pool timed out").is_some();
    drop(guard);

    if !ran {
        let slice = ptrs as *const usize;
        for i in 0..count {
            let p = unsafe { *slice.add(i) };
            if p != 0 {
                let _ = REBUILD_PROVINCE_MODIFIERS.call(&m, [p]);
            }
        }
    }
}

mid_hook! {
    CACHED_DATA_PASS1(ctx) -> Done = CACHED_DATA_PASS1_DONE => {
        unsafe { rebuild_range_by_id(ctx.rdi, ctx.r15d() as usize) };
        Exit::Done
    }
}

mid_hook! {
    CACHED_DATA_PASS2(ctx) -> Done = CACHED_DATA_PASS2_DONE => {
        unsafe { rebuild_range_by_id(ctx.rdi, 1) };
        Exit::Done
    }
}

mid_hook! {
    SETUP_773A30(ctx) -> Done = SETUP_773A30_DONE => {
        unsafe { rebuild_ptr_list(ctx.rbp) };
        Exit::Done
    }
}

mid_hook! {
    SETUP_L527(ctx) -> ExitLoop = SETUP_L527_EXIT, Next = SETUP_L527_LOOP_HEAD => {
        ctx.r12 = ctx.r12.wrapping_add(8);
        if ctx.r12 != ctx.r13 {
            Exit::Next
        } else {
            let world = unsafe { *(ctx.frame_addr(0x220) as *const usize) };
            unsafe { rebuild_ptr_list(world) };
            Exit::ExitLoop
        }
    }
}

mid_hook! {
    SAVE_FIX_773370_EXIT_HOOK(ctx) -> Done = SAVE_FIX_773370_DONE => {
        eu4_harmony_core_base::guarded("0x773370 province modifiers", || {
            unsafe { rebuild_range_by_id(ctx.r13, 1) };
        });
        eu4_harmony_core_base::guarded("0x773370 custom nation vector dtor", || {
            let m = eu4_harmony_core_native::hooked_memory();
            if let Err(e) = VECTOR_U32_DTOR.call(&m, [ctx.frame_addr(-0x11)]) {
                log_once!("province-modifiers: 0x773370 custom nation vector dtor failed: {e}");
            }
        });
        Exit::Done
    }
}
