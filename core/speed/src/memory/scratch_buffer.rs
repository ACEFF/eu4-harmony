//! Reserve `CApplication`'s 140 MiB scratch buffer (`0x14c02b0`: 50 MiB at `+0x330`
//! and 90 MiB at `+0x338`) with `VirtualAlloc(MEM_RESERVE)` instead of committing
//! and zero-filling 140 MiB permanently at startup, and commit/decommit the
//! contiguous 140 MiB block on demand around its scoped callers.
//!
//! In vanilla, `CApplication::Init` (`0x14c02b0`) allocates a single contiguous
//! `0x8c00000`-byte (140 MiB) block via `operator new`, zeroes it with `memset`,
//! stores the base in `[app+0x340]`, and exposes two nominal sub-buffers:
//! - `[app+0x330]` (offset `0`, nominally 50 MiB, `0x3200000`): handed to
//!   `CTextureHandler+0x68` in `CGraphics::Init` (`0x14d9a20`) and borrowed
//!   inside 15 scoped functions. `CTextureHandler::LoadTexture` (`0x16c2980`)
//!   already falls back cleanly to exact-sized `new`/`delete` when `+0x68 == 0`,
//!   so skipping the assignment at `0x14daaf9` decouples texture loading from
//!   `+0x330`. `CTextureHandler::ReloadTexture` (`0x16c4220`) reads `[rdi+0x68]`
//!   without a null check and may retain zero-copy pointers into that buffer
//!   through D3D9 texture upload (`0x16c45d4`), so `0x16c4220` is observed in
//!   `SMALL_CALLERS` for its full duration and `0x16c43bb` supplies the
//!   committed base into `r14`.
//! - `[app+0x338]` (offset `50 MiB`, 90 MiB, `0x5a00000`): borrowed by 3
//!   functions (`0x5cd120`, `0x5ce5f0`, `0x812b10`).
//!
//! Large-map mods can write past the nominal 50 MiB split into the contiguous
//! trailing 90 MiB (for example `0x12eebf0` writes `width * height * 4` bytes
//! from `[app+0x330]`, which is 62.5 MiB on a `6400 x 2560` map), which succeeds
//! in vanilla because the entire 140 MiB allocation is committed together.
//! Therefore a single reference-counted commit guard covers all 140 MiB
//! (`0 -> 1` calls `VirtualAlloc(MEM_COMMIT, PAGE_READWRITE)` over `TOTAL_SIZE`,
//! `1 -> 0` calls `VirtualFree(MEM_DECOMMIT)` over `TOTAL_SIZE`), preserving
//! vanilla's contiguous-buffer semantics while still saving the full 140 MiB
//! whenever no scratch caller is active. `~CApplication` (`0x14c0010`) releases
//! the reserved region with `VirtualFree(MEM_RELEASE)` and zeroes `[app+0x340]`
//! so the native destructor never passes it to `operator delete`.
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE};

const SMALL_SIZE: usize = 0x320_0000; // 50 MiB (`+0x330`)
const LARGE_SIZE: usize = 0x5a0_0000; // 90 MiB (`+0x338`)
const TOTAL_SIZE: usize = SMALL_SIZE + LARGE_SIZE; // 140 MiB (`+0x340`)

const APP_SMALL_OFFSET: usize = 0x330;
const APP_LARGE_OFFSET: usize = 0x338;
const APP_BASE_OFFSET: usize = 0x340;

/// Inside `CApplication::Init` (`0x14c02b0`): replaces `operator new(0x8c00000)`
/// + `memset(0, 0x8c00000)` with `VirtualAlloc(MEM_RESERVE)`.
const APP_INIT_ALLOC: usize = 0x14c02e3;
const APP_INIT_AFTER: usize = 0x14c0300;
/// `CApplication::~CApplication` (`0x14c0010`): releases reserved region before
/// `[rbx+0x340]` reaches `operator delete`.
const APP_DTOR: usize = 0x14c0010;
/// Inside `CGraphics::Init` (`0x14d9a20`): `je 0x14dab14` (`74 19`) rewritten
/// to `jmp 0x14dab14` (`eb 19`) so `CTextureHandler+0x68` stays null.
const GRAPHICS_TEXBUF_JE: usize = 0x14daaf9;

/// Inside `CTextureHandler::ReloadTexture` (`0x16c4220`, whose full lifetime is
/// guarded via `SMALL_CALLERS` because decoded images may keep zero-copy
/// pointers into the buffer through D3D9 upload at `0x16c45d4`): loads the
/// committed scratch base into `r14` right before `PHYSFS_read`, bailing out to
/// `0x16c44b1` if the commit failed on this thread.
const RELOAD_TEXTURE_CHECK: usize = 0x16c43ab;
const RELOAD_TEXTURE_BUF: usize = 0x16c43bb;
const RELOAD_TEXTURE_AFTER_BUF: usize = 0x16c43c7;
const RELOAD_TEXTURE_BAILOUT: usize = 0x16c44b1;

/// Inside `0x10b6c50` (minimap redraw, whose entry is jump-hooked by
/// `render::drawing::deferred`): acquires the 140 MiB scratch region at `+0x330`
/// load and releases right after both texture-upload paths converge (`0x10b7ea7`,
/// immediately after `deferred.rs`'s `0x10b7ea0` resume target).
const MINIMAP_ACQUIRE: usize = 0x10b6fa6;
const MINIMAP_AFTER_ACQUIRE: usize = 0x10b6fb4;
const MINIMAP_RELEASE: usize = 0x10b7ea7;
const MINIMAP_AFTER_RELEASE: usize = 0x10b7eae;

/// Inside `0xd7aad0` (file transfer add, whose entry is replaced by
/// `speed::loading::transfer`): acquires the 140 MiB scratch region at `+0x330`
/// load and releases right after the temporary zip builder finishes.
const TRANSFER_ACQUIRE: usize = 0xd7ad6a;
const TRANSFER_AFTER_ACQUIRE: usize = 0xd7ad78;
const TRANSFER_RELEASE: usize = 0xd7afbf;
const TRANSFER_AFTER_RELEASE: usize = 0xd7afce;

struct ObservedCaller {
    rva: usize,
    bytes: &'static str,
    argc: u32,
    what: &'static str,
}

/// Callers of `[app + 0x338]` (90 MiB) that always use the buffer directly.
/// `0x5cd120` is handled separately below so `zip-extract`'s fast path (which
/// never touches `[app + 0x338]`) avoids committing and decommitting 140 MiB
/// per compressed save when scanning save lists.
#[rustfmt::skip]
const LARGE_CALLERS: [ObservedCaller; 2] = [
    ObservedCaller { rva: 0x5ce5f0, bytes: "48 89 4c 24 08 53 56 57 41 54 41 55 41 56 41 57", argc: 1, what: "write compressed save uses 90 MiB scratch" },
    ObservedCaller { rva: 0x812b10, bytes: "48 89 5c 24 08 55 56 57 41 56 41 57 48 8d 6c 24 b0", argc: 3, what: "F10 map screenshot uses 90 MiB scratch" },
];

const ZIP_READ_CALLER: ObservedCaller =
    ObservedCaller { rva: 0x5cd120, bytes: "48 89 5c 24 08 48 89 74 24 10 55 57 41 54 41 56 41 57", argc: 5, what: "read compressed save uses 90 MiB scratch" };

/// Cloud save-list population (`0x112f5f0`) constructs one `0x11c0930` entry
/// per cloud save; holding the scratch region across the outer loop avoids
/// per-entry 140 MiB commit/decommit churn.
const CLOUD_LIST_CALLER: ObservedCaller = ObservedCaller {
    rva: 0x112f5f0,
    bytes: "48 89 54 24 10 48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41 57",
    argc: 2,
    what: "cloud save list holds 50 MiB scratch across entries",
};

/// The 14 entry-observed callers of `[app + 0x330]` (50 MiB), including
/// `CTextureHandler::ReloadTexture` (`0x16c4220`); the remaining two
/// (`0x10b6c50` and `0xd7aad0`) use interior jump guards above to avoid entry
/// collisions with `deferred.rs` and `transfer.rs`.
#[rustfmt::skip]
const SMALL_CALLERS: [ObservedCaller; 14] = [
    ObservedCaller { rva: 0x5c58c0, bytes: "48 89 5c 24 10 55 56 57 41 54 41 55 41 56 41 57", argc: 2, what: "cloud save upload uses 50 MiB scratch" },
    ObservedCaller { rva: 0x87b9e0, bytes: "48 8b c4 88 50 10 48 89 48 08 55 53 56 57 41 54", argc: 2, what: "INIT_MAP_LOGIC uses 50 MiB scratch" },
    ObservedCaller { rva: 0x89ed90, bytes: "48 8b c4 44 89 48 20 44 89 40 18 48 89 50 10 48 89 48 08", argc: 8, what: "map terrain generation uses 50 MiB scratch" },
    ObservedCaller { rva: 0x8a0a70, bytes: "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 48 89 4c 24 08", argc: 5, what: "map generator pass uses 50 MiB scratch" },
    ObservedCaller { rva: 0xd81c50, bytes: "40 53 41 56 48 83 ec 28 48 83 7a 18 10 4c 8b f1", argc: 2, what: "file copy helper uses 50 MiB scratch" },
    ObservedCaller { rva: 0xd84b80, bytes: "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c 89 4c 24 20", argc: 5, what: "save load decompression uses 50 MiB scratch" },
    ObservedCaller { rva: 0x10b2b70, bytes: "48 89 5c 24 10 55 56 57 41 54 41 55 41 56 41 57", argc: 2, what: "flag atlas load uses 50 MiB scratch" },
    ObservedCaller { rva: 0x10d9aa0, bytes: "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57", argc: 1, what: "frontend F10 screenshot uses 50 MiB scratch" },
    ObservedCaller { rva: 0x1115350, bytes: "48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41 57", argc: 1, what: "gamesetup transfer receive uses 50 MiB scratch" },
    ObservedCaller { rva: 0x11c0930, bytes: "48 89 5c 24 20 44 88 44 24 18 48 89 4c 24 08 55 56 57", argc: 4, what: "save description parser uses 50 MiB scratch" },
    ObservedCaller { rva: 0x12eebf0, bytes: "48 89 54 24 10 48 89 4c 24 08 55 53 56 57 41 54", argc: 2, what: "map terrain texture build uses application scratch" },
    ObservedCaller { rva: 0x1301190, bytes: "48 89 5c 24 20 48 89 4c 24 08 55 56 57 41 54 41 55", argc: 3, what: "map texture builder 2 uses 50 MiB scratch" },
    ObservedCaller { rva: 0x1301330, bytes: "48 89 54 24 10 48 89 4c 24 08 55 53 56 57 41 54", argc: 3, what: "map texture builder 3 uses 50 MiB scratch" },
    ObservedCaller { rva: 0x16c4220, bytes: "48 89 5c 24 08 48 89 74 24 10 44 88 4c 24 20 55 57", argc: 6, what: "CTextureHandler::ReloadTexture uses 50 MiB scratch" },
];

pub const SPEED_UP: SpeedUp = SpeedUp::new("scratch-buffer", "memory", points, false);

fn points() -> Vec<Point> {
    let mut out = vec![
        Point::mid_hook(
            APP_INIT_ALLOC,
            "b9 00 00 c0 08 e8 23 30 57 00 48 8b f0 33 d2 41 b8 00 00 c0 08 48 8b c8 e8 00 5b 57 00",
            "CApplication::Init reserves 140 MiB scratch buffer lazily",
            &APP_INIT_ALLOC_HOOK,
        ),
        Point::keep(APP_INIT_AFTER, "48 8d bb 40 03 00 00 48 8d 44 24 70 48 3b", "CApplication::Init stores reserved scratch base"),
        Point::observe(
            APP_DTOR,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 40",
            "CApplication destructor frees reserved 140 MiB scratch buffer",
            1,
            Some(before_app_dtor),
            None,
        ),
        Point::keep(0x14daaefusize, "48 8b 05 5a 14 f5 00 48 85 c0", "CGraphics::Init checks application before sharing 50 MiB scratch with texture handler"),
        Point::write(GRAPHICS_TEXBUF_JE, "74 19", "CGraphics::Init skips sharing 50 MiB scratch with CTextureHandler", "eb 19"),
        Point::keep(
            0x14daafbusize,
            "48 8b 80 30 03 00 00 48 8b 8f 80 04 00 00 48 89 41 68 c7 41 70 00 00 20 03",
            "CGraphics::Init texture handler scratch assignment bypassed",
        ),
        Point::keep(
            RELOAD_TEXTURE_CHECK,
            "4c 8b 77 68 81 fb 00 00 00 01 0f 8d f6 00 00 00",
            "CTextureHandler::ReloadTexture loads scratch pointer before 16 MiB bound check",
        ),
        Point::mid_hook(
            RELOAD_TEXTURE_BUF,
            "44 8b cb 41 b8 01 00 00 00 49 8b d6",
            "CTextureHandler::ReloadTexture supplies committed scratch base into r14",
            &RELOAD_TEXTURE_BUF_HOOK,
        ),
        Point::keep(RELOAD_TEXTURE_AFTER_BUF, "48 8b 4d 98 48 8b 09 e8 7d 3d 33 00", "CTextureHandler::ReloadTexture calls PHYSFS_read with committed scratch"),
        Point::keep(RELOAD_TEXTURE_BAILOUT, "48 8b 5d 98 48 85 db 74 2c", "CTextureHandler::ReloadTexture cleans up cleanly when scratch commit fails"),
        Point::mid_hook(
            MINIMAP_ACQUIRE,
            "48 8b 05 a3 4f 37 01 4c 8b b8 30 03 00 00",
            "minimap redraw commits 140 MiB scratch before writing pixels",
            &MINIMAP_ACQUIRE_HOOK,
        ),
        Point::keep(MINIMAP_AFTER_ACQUIRE, "4c 89 7c 24 70 49 81 c4 20 02 00 00", "minimap redraw continues after scratch commit"),
        Point::mid_hook(MINIMAP_RELEASE, "48 8b 8f e8 01 00 00", "minimap redraw decommits 140 MiB scratch after texture upload", &MINIMAP_RELEASE_HOOK),
        Point::keep(MINIMAP_AFTER_RELEASE, "e8 cd 76 42 00 48 85 c0 74 15", "minimap redraw continues after scratch decommit"),
        Point::mid_hook(
            TRANSFER_ACQUIRE,
            "48 8b 05 df 11 6b 01 48 8b 90 30 03 00 00",
            "file transfer add commits 140 MiB scratch before zip build",
            &TRANSFER_ACQUIRE_HOOK,
        ),
        Point::keep(TRANSFER_AFTER_ACQUIRE, "48 8d 45 50 48 89 45 90 48 8b 85 88", "file transfer add continues after scratch commit"),
        Point::mid_hook(
            TRANSFER_RELEASE,
            "80 7d d9 00 74 09 48 8b 4d e0 e8 22 e5 9b 00",
            "file transfer add decommits 140 MiB scratch after zip build",
            &TRANSFER_RELEASE_HOOK,
        ),
        Point::keep(TRANSFER_AFTER_RELEASE, "48 8b 4d d0 e8 19 e5 9b 00", "file transfer add continues after scratch decommit"),
    ];

    for c in LARGE_CALLERS.into_iter().chain(SMALL_CALLERS).chain([CLOUD_LIST_CALLER]) {
        out.push(Point::observe(c.rva, c.bytes, c.what, c.argc, Some(before_caller), Some(after_caller)));
    }
    out.push(Point::observe(ZIP_READ_CALLER.rva, ZIP_READ_CALLER.bytes, ZIP_READ_CALLER.what, ZIP_READ_CALLER.argc, Some(before_zip_read), Some(after_caller)));
    out
}

#[derive(Default)]
struct RegionState {
    base: usize,
    size: usize,
    active: usize,
}

impl RegionState {
    fn acquire(&mut self) -> usize {
        if self.base == 0 || self.size == 0 {
            return 0;
        }
        if self.active == 0 {
            let committed = unsafe { VirtualAlloc(self.base as *const c_void, self.size, MEM_COMMIT, PAGE_READWRITE) };
            if committed.is_null() {
                log_once!("scratch-buffer: VirtualAlloc(MEM_COMMIT, {} bytes) failed: {}", self.size, std::io::Error::last_os_error());
                return 0;
            }
        }
        self.active += 1;
        self.base
    }

    fn release(&mut self) {
        if self.base == 0 || self.active == 0 {
            return;
        }
        self.active -= 1;
        if self.active == 0 {
            let ok = unsafe { VirtualFree(self.base as *mut c_void, self.size, MEM_DECOMMIT) };
            if ok == 0 {
                log_once!("scratch-buffer: VirtualFree(MEM_DECOMMIT, {} bytes) failed: {}", self.size, std::io::Error::last_os_error());
            }
        }
    }
}

static SCRATCH_REGION: Mutex<RegionState> = Mutex::new(RegionState { base: 0, size: 0, active: 0 });
/// Lock-free copy of `SCRATCH_REGION.base` so `with_scratch_for_ptr` can skip
/// mutex acquisition when `ptr` does not point into the reserved 140 MiB block.
static RESERVED_BASE: AtomicUsize = AtomicUsize::new(0);

struct ScopedScratchHold(bool);

impl Drop for ScopedScratchHold {
    fn drop(&mut self) {
        if self.0 {
            HELD_ON_THREAD.with(|n| n.set(n.get().saturating_sub(1)));
            let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
            region.release();
        }
    }
}

/// Ensures the reserved 140 MiB scratch region is committed for the duration of
/// `f` if (and only if) `ptr` points inside it. Used by `zip-extract`'s native
/// fallback path so `0x5cd120` only commits when native `0x153bce0` actually runs.
pub(crate) fn with_scratch_for_ptr<R>(ptr: usize, f: impl FnOnce() -> R) -> R {
    let base = RESERVED_BASE.load(Ordering::Acquire);
    let _hold = if base != 0 && ptr >= base && ptr < base.saturating_add(TOTAL_SIZE) {
        let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
        if region.base != 0 && ptr >= region.base && ptr < region.base.saturating_add(region.size) && region.acquire() != 0 {
            HELD_ON_THREAD.with(|n| n.set(n.get() + 1));
            ScopedScratchHold(true)
        } else {
            ScopedScratchHold(false)
        }
    } else {
        ScopedScratchHold(false)
    };
    f()
}

thread_local! {
    /// Number of active observer-held scratch references on the current thread.
    /// Checked by `scratch_region_base` so `CTextureHandler::ReloadTexture`
    /// never borrows a commit owned exclusively by another thread after a local
    /// `MEM_COMMIT` failure.
    static HELD_ON_THREAD: Cell<usize> = const { Cell::new(0) };
}

unsafe fn reserve_scratch_buffer(app: usize) -> usize {
    // Guard against re-initialization: if we already reserved a block and it
    // is still stored on `app + 0x340`, release it before overwriting.
    let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
    let base_slot = (app + APP_BASE_OFFSET) as *mut usize;
    if region.base != 0 && base_slot.read() == region.base {
        release_reserved_locked(&mut region, app);
    }

    let ptr = VirtualAlloc(std::ptr::null(), TOTAL_SIZE, MEM_RESERVE, PAGE_NOACCESS) as usize;
    assert!(ptr != 0, "scratch-buffer: VirtualAlloc(MEM_RESERVE, {TOTAL_SIZE} bytes) failed: {}", std::io::Error::last_os_error());
    region.base = ptr;
    region.size = TOTAL_SIZE;
    region.active = 0;
    RESERVED_BASE.store(ptr, Ordering::Release);
    ptr
}

unsafe fn release_reserved_locked(region: &mut RegionState, app: usize) {
    let base = region.base;
    if base == 0 {
        return;
    }
    if region.active > 0 {
        log_once!("scratch-buffer: releasing reserved block while {} caller(s) remain active", region.active);
    }
    region.base = 0;
    region.size = 0;
    region.active = 0;
    RESERVED_BASE.store(0, Ordering::Release);
    if app != 0 {
        let base_slot = (app + APP_BASE_OFFSET) as *mut usize;
        if base_slot.read() == base {
            base_slot.write(0);
            ((app + APP_SMALL_OFFSET) as *mut usize).write(0);
            ((app + APP_LARGE_OFFSET) as *mut usize).write(0);
        }
    }
    let ok = VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
    if ok == 0 {
        log_once!("scratch-buffer: VirtualFree(MEM_RELEASE) failed: {}", std::io::Error::last_os_error());
    }
}

fn before_app_dtor(call: &mut Call) {
    let app = call.arg(0);
    let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { release_reserved_locked(&mut region, app) };
}

fn before_caller(call: &mut Call) {
    let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
    if region.acquire() != 0 {
        HELD_ON_THREAD.with(|n| n.set(n.get() + 1));
        call.set_state(1);
    }
}

/// `0x5cd120` only stores `[app+0x338]` in `zip_reader+0x50` for `0x153bce0`.
/// When `zip-extract` is enabled, its method 0/8 fast path never touches that
/// buffer and its native fallback calls `with_scratch_for_ptr` on demand.
fn before_zip_read(call: &mut Call) {
    if crate::loading::zip_extract_active() {
        return;
    }
    before_caller(call);
}

fn after_caller(call: &mut Call) {
    if call.state() != 0 {
        HELD_ON_THREAD.with(|n| n.set(n.get().saturating_sub(1)));
        let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
        region.release();
    }
}

fn acquire_scratch_ptr() -> usize {
    let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
    region.acquire()
}

fn scratch_region_base() -> usize {
    if HELD_ON_THREAD.with(Cell::get) == 0 {
        return 0;
    }
    let region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
    if region.active > 0 {
        region.base
    } else {
        0
    }
}

fn release_scratch() {
    let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
    region.release();
}

fn release_transfer_scratch(owned_heap: u8, buf: usize) {
    if owned_heap != 0 {
        if buf != 0 {
            let _ = eu4_harmony_core_native::game_heap::delete(&eu4_harmony_core_native::hooked_memory(), buf, 50_000_000);
        }
    } else {
        release_scratch();
    }
}

mid_hook! {
    /// Replaces `0x14c02e3..0x14c0300` in `CApplication::Init`: reserves 140 MiB
    /// via `VirtualAlloc(MEM_RESERVE)`, places base in `rsi`, and resumes at `0x14c0300`.
    APP_INIT_ALLOC_HOOK(ctx) -> Next = APP_INIT_AFTER => {
        ctx.rsi = unsafe { reserve_scratch_buffer(ctx.rbx) };
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `0x16c43bb..0x16c43c7` in `CTextureHandler::ReloadTexture`: loads
    /// the scratch region base (already committed by `0x16c4220`'s entry observer)
    /// into `r14`. If the commit failed (`r14 == 0`), jumps to the function's
    /// native bailout at `0x16c44b1`; otherwise replays `mov r9d, ebx; mov r8d, 1;
    /// mov rdx, r14` and resumes at `0x16c43c7`.
    RELOAD_TEXTURE_BUF_HOOK(ctx) -> Next = RELOAD_TEXTURE_AFTER_BUF, Bailout = RELOAD_TEXTURE_BAILOUT => {
        let base = scratch_region_base();
        ctx.r14 = base;
        if base == 0 {
            Exit::Bailout
        } else {
            ctx.set_r9d(ctx.ebx());
            ctx.set_r8d(1);
            ctx.rdx = base;
            Exit::Next
        }
    }
}

mid_hook! {
    /// Replaces `0x10b6fa6..0x10b6fb4` in `0x10b6c50` (minimap redraw): commits
    /// the 140 MiB scratch region, places its base in `r15`, and resumes at `0x10b6fb4`.
    MINIMAP_ACQUIRE_HOOK(ctx) -> Next = MINIMAP_AFTER_ACQUIRE => {
        ctx.r15 = acquire_scratch_ptr();
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `0x10b7ea7..0x10b7eae` in `0x10b6c50` (minimap redraw): decommits
    /// the 140 MiB scratch region, replays `mov rcx, [rdi + 0x1e8]`, and resumes at `0x10b7eae`.
    MINIMAP_RELEASE_HOOK(ctx) -> Next = MINIMAP_AFTER_RELEASE => {
        release_scratch();
        ctx.rcx = unsafe { *((ctx.rdi + 0x1e8) as *const usize) };
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `0xd7ad6a..0xd7ad78` in `0xd7aad0` (file transfer add): commits
    /// the 140 MiB scratch region, places its base in `rdx`, and resumes at `0xd7ad78`.
    TRANSFER_ACQUIRE_HOOK(ctx) -> Next = TRANSFER_AFTER_ACQUIRE => {
        ctx.rdx = acquire_scratch_ptr();
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `0xd7afbf..0xd7afce` in `0xd7aad0` (file transfer add): releases
    /// either the fallback heap buffer (`[rbp - 0x27] != 0`) or our committed
    /// 140 MiB scratch region, then resumes at `0xd7afce`.
    TRANSFER_RELEASE_HOOK(ctx) -> Next = TRANSFER_AFTER_RELEASE => {
        let owned = unsafe { *(ctx.frame_addr(-0x27) as *const u8) };
        let buf = unsafe { *(ctx.frame_addr(-0x20) as *const usize) };
        release_transfer_scratch(owned, buf);
        Exit::Next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_state_commits_writes_and_decommits_with_refcount() {
        let size = 64 * 1024;
        let ptr = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(ptr, 0);

        let mut region = RegionState { base: ptr, size, active: 0 };
        assert_eq!(region.acquire(), ptr);
        assert_eq!(region.active, 1);
        // Nested acquire keeps the region committed.
        assert_eq!(region.acquire(), ptr);
        assert_eq!(region.active, 2);

        // Verify committed pages are readable and writable.
        unsafe {
            let slice = std::slice::from_raw_parts_mut(ptr as *mut u8, 4096);
            assert!(slice.iter().all(|&b| b == 0));
            slice[0] = 0x5a;
            slice[4095] = 0xa5;
        }

        // First release decrements refcount but keeps pages committed and intact.
        region.release();
        assert_eq!(region.active, 1);
        unsafe {
            assert_eq!(*(ptr as *const u8), 0x5a);
            assert_eq!(*((ptr + 4095) as *const u8), 0xa5);
        }

        // Final release decommits; a subsequent acquire yields freshly zeroed pages.
        region.release();
        assert_eq!(region.active, 0);
        assert_eq!(region.acquire(), ptr);
        unsafe {
            assert_eq!(*(ptr as *const u8), 0);
            assert_eq!(*((ptr + 4095) as *const u8), 0);
        }
        region.release();

        let freed = unsafe { VirtualFree(ptr as *mut c_void, 0, MEM_RELEASE) };
        assert_ne!(freed, 0);
    }

    #[test]
    fn region_state_edge_cases_when_uninitialized_or_inactive() {
        let mut empty = RegionState::default();
        assert_eq!(empty.acquire(), 0);
        assert_eq!(empty.active, 0);
        empty.release();
        assert_eq!(empty.active, 0);

        // Releasing when active == 0 is a no-op even with a non-zero base.
        let size = 64 * 1024;
        let ptr = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(ptr, 0);
        let mut idle = RegionState { base: ptr, size, active: 0 };
        idle.release();
        assert_eq!(idle.active, 0);

        // Oversized commit fails cleanly without incrementing refcount.
        let mut oversized = RegionState { base: ptr, size: usize::MAX / 2, active: 0 };
        assert_eq!(oversized.acquire(), 0);
        assert_eq!(oversized.active, 0);

        let freed = unsafe { VirtualFree(ptr as *mut c_void, 0, MEM_RELEASE) };
        assert_ne!(freed, 0);
    }

    #[test]
    fn unified_commit_allows_writes_and_decommits_across_the_50_mib_split() {
        let ptr = unsafe { VirtualAlloc(std::ptr::null(), TOTAL_SIZE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(ptr, 0);

        let probes = [SMALL_SIZE - 1, SMALL_SIZE, 62 * 1024 * 1024, TOTAL_SIZE - 1];
        let mut region = RegionState { base: ptr, size: TOTAL_SIZE, active: 0 };
        assert_eq!(region.acquire(), ptr);
        assert_eq!(region.acquire(), ptr);
        unsafe {
            // Write across the nominal 50 MiB boundary (as `0x12eebf0` does for
            // maps larger than 50 MiB, e.g. 6400x2560x4 = 62.5 MiB) and near
            // the end of the 140 MiB block.
            for (i, &off) in probes.iter().enumerate() {
                *((ptr + off) as *mut u8) = (i as u8 + 1) * 0x11;
            }
        }

        // First release keeps the whole 140 MiB block committed and intact.
        region.release();
        assert_eq!(region.active, 1);
        unsafe {
            for (i, &off) in probes.iter().enumerate() {
                assert_eq!(*((ptr + off) as *const u8), (i as u8 + 1) * 0x11);
            }
        }

        // Final release decommits all 140 MiB, including pages past 50 MiB.
        region.release();
        assert_eq!(region.active, 0);
        assert_eq!(region.acquire(), ptr);
        unsafe {
            for &off in &probes {
                assert_eq!(*((ptr + off) as *const u8), 0);
            }
        }
        region.release();

        let freed = unsafe { VirtualFree(ptr as *mut c_void, 0, MEM_RELEASE) };
        assert_ne!(freed, 0);
    }

    #[test]
    fn scratch_region_base_requires_current_thread_hold() {
        // Even if another thread holds `SCRATCH_REGION.active > 0`, a thread
        // whose own commit failed (`HELD_ON_THREAD == 0`) must receive 0.
        let ptr = unsafe { VirtualAlloc(std::ptr::null(), 64 * 1024, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(ptr, 0);
        {
            let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
            region.base = ptr;
            region.size = 64 * 1024;
            region.active = 1;
        }
        HELD_ON_THREAD.with(|n| n.set(0));
        assert_eq!(scratch_region_base(), 0);
        HELD_ON_THREAD.with(|n| n.set(1));
        assert_eq!(scratch_region_base(), ptr);
        HELD_ON_THREAD.with(|n| n.set(0));
        {
            let mut region = SCRATCH_REGION.lock().unwrap_or_else(|e| e.into_inner());
            region.base = 0;
            region.size = 0;
            region.active = 0;
        }
        let freed = unsafe { VirtualFree(ptr as *mut c_void, 0, MEM_RELEASE) };
        assert_ne!(freed, 0);
    }

    #[test]
    fn release_reserved_clears_app_slots_only_when_base_matches() {
        let mut fake_app = [0usize; 0x350 / std::mem::size_of::<usize>()];
        let app = fake_app.as_mut_ptr() as usize;
        let ptr = unsafe { VirtualAlloc(std::ptr::null(), 64 * 1024, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(ptr, 0);

        // Matching base: clears +0x330, +0x338, and +0x340.
        unsafe {
            *((app + APP_SMALL_OFFSET) as *mut usize) = ptr;
            *((app + APP_LARGE_OFFSET) as *mut usize) = ptr + 32 * 1024;
            *((app + APP_BASE_OFFSET) as *mut usize) = ptr;
            let mut region = RegionState { base: ptr, size: 64 * 1024, active: 0 };
            release_reserved_locked(&mut region, app);
            assert_eq!(region.base, 0);
            assert_eq!(*((app + APP_SMALL_OFFSET) as *const usize), 0);
            assert_eq!(*((app + APP_LARGE_OFFSET) as *const usize), 0);
            assert_eq!(*((app + APP_BASE_OFFSET) as *const usize), 0);
        }

        // Non-matching base: leaves app slots untouched.
        let ptr2 = unsafe { VirtualAlloc(std::ptr::null(), 64 * 1024, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(ptr2, 0);
        unsafe {
            *((app + APP_SMALL_OFFSET) as *mut usize) = 0x1111;
            *((app + APP_LARGE_OFFSET) as *mut usize) = 0x2222;
            *((app + APP_BASE_OFFSET) as *mut usize) = 0x3333;
            let mut region = RegionState { base: ptr2, size: 64 * 1024, active: 0 };
            release_reserved_locked(&mut region, app);
            assert_eq!(region.base, 0);
            assert_eq!(*((app + APP_SMALL_OFFSET) as *const usize), 0x1111);
            assert_eq!(*((app + APP_LARGE_OFFSET) as *const usize), 0x2222);
            assert_eq!(*((app + APP_BASE_OFFSET) as *const usize), 0x3333);
        }
    }
}
