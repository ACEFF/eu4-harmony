//! Heterogeneous background pre-reading of in-game UI textures (`0x16c2980`).
//!
//! When starting a new game (`0x803270` -> `0x81ab20`) or loading a save, the
//! main thread spends ~1.5–2.3 s running pure-CPU world initialization while
//! disk I/O sits idle, and immediately afterwards `0x81af10` (in-game UI build)
//! plus the first rendered frame spend ~400 ms inside
//! `CTextureHandler::LoadTexture` (`0x16c2980`), of which ~200 ms is serial
//! synchronous file resolution and disk I/O (`0x16c24d0`, `PHYSFS_exists`,
//! `0x1718300` / `CreateFileW`, `ReadFile`, `CloseHandle`).
//!
//! At entry to `0x81ab20(idler)`, the graphic database (`[idler + 0x11c0]`)
//! already holds every registered `CSpriteType` (including DLC and mod
//! overrides). We scan its unloaded non-menu `CSpriteType` entries once (<0.5
//! ms on the main thread), hand their `gfx/interface/` paths to two lightweight
//! background I/O threads while `0x81ab20` runs its CPU-bound world setup, and
//! read the raw file bytes through PhysFS (respecting mod search-path order and
//! `opens.rs` concurrent read safety).
//!
//! When `0x16c2980` subsequently loads a preloaded texture, it skips
//! `0x16c24d0`, `PHYSFS_exists`, `0x1718300`, `PHYSFS_fileLength`,
//! `PHYSFS_read`, and `PHYSFS_close`, handing the cached bytes directly to the
//! game's own decoder (`0x16cc6e0`), D3D9 upload, transparency mask builder,
//! and cleanup code. Consumed entries are freed immediately, and any unconsumed
//! entries expire automatically after 20 seconds of inactivity.
use crate::loading_times::SAVE_READ as SAVE_READ_5CF740;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::mid_hook;
use eu4_harmony_core_native::objects::application::{globals::APP as APP_GLOBAL, MAIN_MENU_ARGS};
use eu4_harmony_core_native::objects::gui::{functions::SPRITE_TYPE_UNLOAD, sprite_type};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, CString};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

const WORLD_INIT_81AB20: usize = 0x81ab20;
const APP_GRAPHICS: usize = MAIN_MENU_ARGS.0;

const LOAD_TEXTURE_CHECK: usize = 0x16c29f6;
const LOAD_TEXTURE_MISS_DONE: usize = 0x16c2a05;
const LOAD_TEXTURE_HIT_TARGET: usize = 0x16c2c48;
const LOAD_TEXTURE_READ: usize = 0x16c2cd5;
const LOAD_TEXTURE_READ_DONE: usize = 0x16c2ced;

const RESOLVE_TEXTURE_PATH: usize = 0x16c24d0;
const PHYSFS_EXISTS: usize = 0x19f6ea0;
const PHYSFS_FILE_LENGTH: usize = 0x19f6ec0;
const PHYSFS_OPEN_READ: usize = 0x19f7f60;
const PHYSFS_READ: usize = 0x19f8150;
const PHYSFS_CLOSE: usize = 0x19f66c0;

const IDLER_GRAPHIC_DB: usize = 0x11c0;
const GRAPHIC_DB_BUCKET_COUNT: usize = 0xec;
const GRAPHIC_DB_BUCKETS: usize = 0xf0;
const GRAPHIC_OBJ_GROUP: usize = 0x40;
const GRAPHIC_MAIN_MENU_GROUP: i32 = 1;

const SPRITE_PRIMARY_TEX: usize = 0x70;
const SPRITE_MASK_TEX: usize = 0x1e8;
const SPRITE_ENTRIES_BEGIN: usize = 0x150;
const SPRITE_ENTRIES_END: usize = 0x158;
const SPRITE_ENTRY_STRIDE: usize = 0x98;
const SPRITE_ENTRY_TEX1: usize = 0x10;
const SPRITE_ENTRY_TEX2: usize = 0x30;
const SPRITE_ENTRY_TEX1_PTR: usize = 0x80;
const SPRITE_ENTRY_TEX2_PTR: usize = 0x88;

const MAX_TEXTURE_FILE_BYTES: usize = 0x1000000; // 16 MiB (matches 0x16c2cb7)
const MAX_CACHE_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(20);
const PRELOAD_WORKERS: usize = 2;

type WorldInitFn = unsafe extern "C" fn(usize);
type ResolveTexturePathFn = unsafe extern "C" fn(usize);
type PhysfsExistsFn = unsafe extern "C" fn(*const c_char) -> i32;
type PhysfsOpenReadFn = unsafe extern "C" fn(*const c_char) -> usize;
type PhysfsFileLengthFn = unsafe extern "C" fn(usize) -> i64;
type PhysfsReadFn = unsafe extern "C" fn(usize, *mut u8, u32, u32) -> i64;
type PhysfsCloseFn = unsafe extern "C" fn(usize) -> i32;

static ORIG_WORLD_INIT: Function<WorldInitFn> = Function::new();
static RESOLVE_TEXTURE_PATH_FN: Function<ResolveTexturePathFn> = Function::new();
static PHYSFS_EXISTS_FN: Function<PhysfsExistsFn> = Function::new();
static PHYSFS_OPEN_READ_FN: Function<PhysfsOpenReadFn> = Function::new();
static PHYSFS_FILE_LENGTH_FN: Function<PhysfsFileLengthFn> = Function::new();
static PHYSFS_READ_FN: Function<PhysfsReadFn> = Function::new();
static PHYSFS_CLOSE_FN: Function<PhysfsCloseFn> = Function::new();

struct PreloadedTexture {
    resolved_path: String,
    bytes: Vec<u8>,
}

struct PreloadState {
    entries: HashMap<String, PreloadedTexture>,
    total_bytes: usize,
    touched_at: Option<Instant>,
    consumed_any: bool,
    active_save_reads: usize,
    cancel: Option<Arc<AtomicBool>>,
}

impl PreloadState {
    fn new() -> Self {
        Self { entries: HashMap::new(), total_bytes: 0, touched_at: None, consumed_any: false, active_save_reads: 0, cancel: None }
    }
}

struct PreloadStore {
    state: Mutex<PreloadState>,
    wake: Condvar,
    non_empty: AtomicBool,
    active: AtomicBool,
}

impl PreloadStore {
    fn new() -> Self {
        Self { state: Mutex::new(PreloadState::new()), wake: Condvar::new(), non_empty: AtomicBool::new(false), active: AtomicBool::new(false) }
    }

    fn reap_after_ttl(&self, cancel: &AtomicBool, active_readers: &AtomicUsize, gate: &eu4_harmony_core_base::ShutdownGate, ttl: Duration) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.load(Ordering::Acquire) || gate.is_shutting_down() {
                return;
            }
            if active_readers.load(Ordering::Acquire) > 0 || st.active_save_reads > 0 {
                st = self.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            if st.entries.is_empty() {
                if !st.consumed_any {
                    st.touched_at = None;
                }
                self.active.store(false, Ordering::Release);
                return;
            }
            let Some(touched) = st.touched_at else {
                self.active.store(false, Ordering::Release);
                return;
            };
            let Some(wait) = ttl.checked_sub(touched.elapsed()).filter(|w| !w.is_zero()) else {
                if let Some(c) = st.cancel.take() {
                    c.store(true, Ordering::Release);
                }
                st.entries.clear();
                st.entries.shrink_to_fit();
                st.total_bytes = 0;
                st.touched_at = None;
                st.consumed_any = false;
                self.non_empty.store(false, Ordering::Release);
                self.active.store(false, Ordering::Release);
                return;
            };
            let (guard, _) = self.wake.wait_timeout(st, wait).unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }

    fn clear(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = st.cancel.take() {
            old.store(true, Ordering::Release);
        }
        st.entries.clear();
        st.entries.shrink_to_fit();
        st.total_bytes = 0;
        st.touched_at = None;
        st.consumed_any = false;
        self.non_empty.store(false, Ordering::Release);
        self.active.store(false, Ordering::Release);
        self.wake.notify_all();
    }

    fn finish_save_read(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.active_save_reads = st.active_save_reads.saturating_sub(1);
        if st.touched_at.is_some() {
            st.touched_at = Some(Instant::now());
        }
        self.wake.notify_all();
    }
}

static PRELOAD: LazyLock<PreloadStore> = LazyLock::new(PreloadStore::new);

/// Gates preload worker threads against `PHYSFS_deinit` so no background
/// thread calls `PHYSFS_*` during or after shutdown teardown.
static WORKERS: eu4_harmony_core_base::ShutdownGate = eu4_harmony_core_base::ShutdownGate::new();

/// Cancels any in-flight UI texture preload and prevents new workers from
/// starting while the game is shutting down.
pub fn begin_shutdown() {
    WORKERS.begin_shutdown();
    clear_preload();
}

/// Cancels active UI texture preload workers and waits up to `limit` for them
/// to exit before `PHYSFS_deinit`. Returns `true` when no worker remains active.
pub fn shutdown(limit: Duration) -> bool {
    WORKERS.begin_shutdown();
    clear_preload();
    WORKERS.shutdown_and_wait(limit)
}

thread_local! {
    static PENDING_BYTES: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

/// Pre-reads in-game UI texture files on background I/O threads while world
/// setup runs on the main thread.
pub const SPEED_UP: SpeedUp = SpeedUp::new("ui-texture-preload", "loading", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            WORLD_INIT_81AB20,
            "48 8b c4 48 89 58 08 48 89 68 18 56 57 41 55 41 56 41 57",
            "in-game world initialization entry",
            world_init_with_preload as WorldInitFn,
            &ORIG_WORLD_INIT,
        ),
        Point::observe(
            SAVE_READ_5CF740,
            "48 89 4c 24 08 53 56 57 41 54 41 55 41 56 41 57",
            "save read entry for early UI texture preload",
            1,
            Some(on_save_read_start),
            Some(on_save_read_end),
        ),
        Point::mid_hook(
            LOAD_TEXTURE_CHECK,
            "48 8d 4c 24 40 e8 d0 fa ff ff 48 89 74 24 78",
            "CTextureHandler::LoadTexture preload cache lookup",
            &PRELOAD_CHECK,
        ),
        Point::keep(LOAD_TEXTURE_MISS_DONE, "48 8d 4c 24 40 48 83 7c 24 58 10 72 0e 48 8b", "LoadTexture cache miss continuation"),
        Point::keep(LOAD_TEXTURE_HIT_TARGET, "32 db 88 5c 24 30 ff 15 04 e6 90 00 84 c0 74 0d b3 01", "LoadTexture preloaded buffer lock entry"),
        Point::mid_hook(
            LOAD_TEXTURE_READ,
            "45 8b ce 41 b8 01 00 00 00 49 8b d5 48 8b 4d c0 48 8b 09 e8 63 54 33 00",
            "CTextureHandler::LoadTexture preloaded bytes copy",
            &PRELOAD_READ,
        ),
        Point::keep(LOAD_TEXTURE_READ_DONE, "48 89 75 88 48 c7 45 90 01 00 00 00 89 75 98 c6", "LoadTexture after buffer fill"),
        Point::keep(RESOLVE_TEXTURE_PATH, "48 89 5c 24 08 48 89 7c 24 10 4c 89 74 24 18 55", "resolve texture path (.dds/.tga)")
            .recorded(RESOLVE_TEXTURE_PATH_FN.slot()),
        Point::keep(SPRITE_TYPE_UNLOAD, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57", "CSpriteType::Unload vtable identity"),
        Point::keep(PHYSFS_EXISTS, "48 83 ec 28 e8 c7 3e 00 00 33 c9 48 85 c0 0f 95", "PHYSFS_exists").recorded(PHYSFS_EXISTS_FN.slot()),
        Point::keep(PHYSFS_FILE_LENGTH, "48 8b 01 48 8b c8 48 ff 60 30 cc cc cc cc cc cc", "PHYSFS_fileLength").recorded(PHYSFS_FILE_LENGTH_FN.slot()),
        Point::keep(PHYSFS_OPEN_READ, "40 55 48 83 ec 30 48 8d 6c 24 20 48 89 5d 20 48", "PHYSFS_openRead").recorded(PHYSFS_OPEN_READ_FN.slot()),
        Point::keep(PHYSFS_READ, "40 53 48 83 ec 20 41 8b d8 45 8b c1 4c 0f af c3", "PHYSFS_read").recorded(PHYSFS_READ_FN.slot()),
        Point::keep(PHYSFS_CLOSE, "48 89 5c 24 08 57 48 83 ec 20 48 8b f9 48 8b 0d", "PHYSFS_close").recorded(PHYSFS_CLOSE_FN.slot()),
        Point::keep(0x14dc2a0usize, "39 69 40 75 13 80 79 44 00 74 0d 48", "graphic database object group and loaded offsets")
            .uses(&[GRAPHIC_OBJ_GROUP, sprite_type::LOADED]),
        Point::keep(0x156e115usize, "49 8d 56 70 e8 92 54 15 00 41", "CSpriteType primary texturefile string offset").uses(&[SPRITE_PRIMARY_TEX]),
        Point::keep(0x156d440usize, "48 8d 96 e8 01 00 00 c6 44 24", "CSpriteType mask texturefile string offset").uses(&[SPRITE_MASK_TEX]),
    ]
}

fn collapse_slashes(raw: &str, lowercase: bool) -> String {
    let mut s = String::with_capacity(raw.len());
    let mut prev_slash = false;
    for ch in raw.chars() {
        let ch = if ch == '\\' {
            '/'
        } else if lowercase {
            ch.to_ascii_lowercase()
        } else {
            ch
        };
        if ch == '/' {
            if !prev_slash && !s.is_empty() {
                s.push('/');
            }
            prev_slash = true;
        } else {
            s.push(ch);
            prev_slash = false;
        }
    }
    s
}

fn normalize_key(raw: &str) -> String {
    collapse_slashes(raw, true)
}

fn stem_without_file_extension(slash_norm: &str) -> Option<&str> {
    let file_start = slash_norm.rfind('/').map_or(0, |i| i + 1);
    slash_norm[file_start..].rfind('.').map(|dot| &slash_norm[..file_start + dot])
}

/// Resolves a texture path following `0x16c24d0` (slash normalization, `.dds`
/// preferred, then `.tga`, then the original path) using `PHYSFS_exists`.
unsafe fn resolve_via_physfs(raw: &str) -> Option<String> {
    let slash_norm = collapse_slashes(raw, false);
    if slash_norm.is_empty() {
        return None;
    }
    if let Some(stem) = stem_without_file_extension(&slash_norm) {
        for ext in [".dds", ".tga"] {
            let cand = format!("{stem}{ext}");
            if let Ok(cstr) = CString::new(cand.as_str()) {
                if unsafe { PHYSFS_EXISTS_FN.get()(cstr.as_ptr()) } != 0 {
                    return Some(cand);
                }
            }
        }
    }
    if let Ok(cstr) = CString::new(slash_norm.as_str()) {
        if unsafe { PHYSFS_EXISTS_FN.get()(cstr.as_ptr()) } != 0 {
            return Some(slash_norm);
        }
    }
    None
}

unsafe fn read_physfs_file(resolved: &str) -> Option<Vec<u8>> {
    let cstr = CString::new(resolved).ok()?;
    let handle = unsafe { PHYSFS_OPEN_READ_FN.get()(cstr.as_ptr()) };
    if handle == 0 {
        return None;
    }
    let len = unsafe { PHYSFS_FILE_LENGTH_FN.get()(handle) };
    let out = if len > 0 && (len as usize) < MAX_TEXTURE_FILE_BYTES {
        let mut buf = vec![0u8; len as usize];
        let got = unsafe { PHYSFS_READ_FN.get()(handle, buf.as_mut_ptr(), 1, len as u32) };
        if got == len {
            Some(buf)
        } else {
            None
        }
    } else {
        None
    };
    unsafe { PHYSFS_CLOSE_FN.get()(handle) };
    out
}

unsafe fn push_if_interface(str_ptr: usize, top_level_only: bool, seen: &mut HashSet<String>, dst: &mut Vec<(String, String)>) {
    let raw_bytes = unsafe { game_string::text(str_ptr as *const u8) };
    if raw_bytes.is_empty() {
        return;
    }
    if let Ok(raw_str) = std::str::from_utf8(raw_bytes) {
        let key = normalize_key(raw_str);
        if let Some(rest) = key.strip_prefix("gfx/interface/") {
            if top_level_only && rest.contains('/') {
                return;
            }
            if seen.insert(key.clone()) {
                dst.push((key, raw_str.to_owned()));
            }
        }
    }
}

unsafe fn collect_unloaded_ui_textures(idler: usize) -> Vec<(String, String)> {
    let db = unsafe { *((idler + IDLER_GRAPHIC_DB) as *const usize) };
    unsafe { collect_unloaded_ui_textures_from_db(db) }
}

unsafe fn collect_unloaded_ui_textures_from_db(db: usize) -> Vec<(String, String)> {
    let mut eager = Vec::new();
    let mut lazy = Vec::new();
    if db == 0 {
        return eager;
    }
    let bucket_count = unsafe { *((db + GRAPHIC_DB_BUCKET_COUNT) as *const u32) } as usize;
    let buckets = unsafe { *((db + GRAPHIC_DB_BUCKETS) as *const *const usize) };
    if buckets.is_null() || bucket_count == 0 {
        return eager;
    }

    let m = eu4_harmony_core_native::hooked_memory();
    let sprite_unload_addr = m.at(SPRITE_TYPE_UNLOAD);
    let mut seen = HashSet::new();

    for b in 0..bucket_count {
        let mut node = unsafe { *buckets.add(b) };
        while node != 0 {
            let obj = unsafe { *(node as *const usize) };
            node = unsafe { *((node + 8) as *const usize) };
            if obj == 0 {
                continue;
            }
            let vtable = unsafe { *(obj as *const usize) };
            if vtable == 0 || unsafe { *((vtable + 0x48) as *const usize) } != sprite_unload_addr {
                continue;
            }
            if unsafe { *((obj + GRAPHIC_OBJ_GROUP) as *const i32) } == GRAPHIC_MAIN_MENU_GROUP {
                continue;
            }
            let loaded = unsafe { *((obj + sprite_type::LOADED) as *const u8) } != 0;
            let is_lazy = unsafe { *((obj + sprite_type::LAZY) as *const u8) } != 0;
            // Group-0 lazy sprites already have `LOADED == 1` after startup while
            // their texture ID stays `-1` until first UI draw; preload their
            // top-level `gfx/interface/` files while skipping deep rarely-shown
            // asset folders (`missions/`, `ideas_EU4/`, `great_projects/`, ...).
            if loaded && !is_lazy {
                continue;
            }
            let top_level_only = loaded && is_lazy;
            let dst = if is_lazy { &mut lazy } else { &mut eager };

            // Primary texturefile (`+0x70`), loaded when `TEXTURE == -1`.
            if unsafe { *((obj + sprite_type::TEXTURE) as *const i32) } < 0 {
                unsafe { push_if_interface(obj + SPRITE_PRIMARY_TEX, top_level_only, &mut seen, dst) };
            }
            // Optional masking texture (`+0x1e8`).
            if !loaded {
                unsafe { push_if_interface(obj + SPRITE_MASK_TEX, false, &mut seen, dst) };
            }

            // Optional animation/overlay layer textures (`+0x150..+0x158`).
            let begin = unsafe { *((obj + SPRITE_ENTRIES_BEGIN) as *const usize) };
            let end = unsafe { *((obj + SPRITE_ENTRIES_END) as *const usize) };
            if begin != 0 && end > begin && (end - begin).is_multiple_of(SPRITE_ENTRY_STRIDE) {
                let mut cur = begin;
                while cur < end {
                    for (str_off, ptr_off) in [(SPRITE_ENTRY_TEX1, SPRITE_ENTRY_TEX1_PTR), (SPRITE_ENTRY_TEX2, SPRITE_ENTRY_TEX2_PTR)] {
                        if unsafe { *((cur + ptr_off) as *const usize) } == 0 {
                            unsafe { push_if_interface(cur + str_off, top_level_only, &mut seen, dst) };
                        }
                    }
                    cur += SPRITE_ENTRY_STRIDE;
                }
            }
        }
    }
    eager.extend(lazy);
    eager
}

struct ReaderGuard {
    active_readers: Arc<AtomicUsize>,
}

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        if self.active_readers.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Take the state mutex before notifying so the reaper cannot miss
            // the `active_readers == 0` transition, and refresh the idle clock
            // so the TTL window starts once background reading finishes.
            let mut st = PRELOAD.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.touched_at.is_some() {
                st.touched_at = Some(Instant::now());
            }
            PRELOAD.wake.notify_all();
        }
    }
}

fn start_background_preload(paths: Vec<(String, String)>) {
    if paths.is_empty() {
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let stop_reading = Arc::new(AtomicBool::new(false));
    {
        let mut st = PRELOAD.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = st.cancel.take() {
            old.store(true, Ordering::Release);
        }
        st.entries.clear();
        st.total_bytes = 0;
        st.touched_at = Some(Instant::now());
        st.consumed_any = false;
        st.cancel = Some(cancel.clone());
        PRELOAD.non_empty.store(false, Ordering::Release);
        PRELOAD.active.store(true, Ordering::Release);
        PRELOAD.wake.notify_all();
    }

    let paths = Arc::new(paths);
    let next = Arc::new(AtomicUsize::new(0));
    // Hold one sentinel reader count across the spawn loop so an early-finishing
    // worker 0 cannot observe `active_readers == 0` before worker 1 is spawned.
    let active_readers = Arc::new(AtomicUsize::new(1));
    let spawn_guard = ReaderGuard { active_readers: active_readers.clone() };
    let worker_count = PRELOAD_WORKERS.min(paths.len());
    let mut reaper_assigned = false;

    for i in 0..worker_count {
        let Some(lease) = WORKERS.try_enter() else {
            break;
        };
        let is_reaper = !reaper_assigned;
        let paths = paths.clone();
        let next = next.clone();
        let cancel = cancel.clone();
        let stop_reading = stop_reading.clone();
        let worker_readers = active_readers.clone();
        active_readers.fetch_add(1, Ordering::AcqRel);
        let spawned = std::thread::Builder::new().name(format!("eu4-harmony ui-tex {i}")).spawn(move || {
            let _lease = lease;
            {
                let _reader_guard = ReaderGuard { active_readers: worker_readers.clone() };
                eu4_harmony_core_base::guarded("ui texture preload worker", || loop {
                    if cancel.load(Ordering::Acquire) || stop_reading.load(Ordering::Acquire) || WORKERS.is_shutting_down() {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    if idx >= paths.len() {
                        break;
                    }
                    let (key, raw) = &paths[idx];
                    let Some(resolved) = (unsafe { resolve_via_physfs(raw) }) else {
                        continue;
                    };
                    if cancel.load(Ordering::Acquire) || stop_reading.load(Ordering::Acquire) || WORKERS.is_shutting_down() {
                        break;
                    }
                    let Some(bytes) = (unsafe { read_physfs_file(&resolved) }) else {
                        continue;
                    };
                    let size = bytes.len();
                    let mut st = PRELOAD.state.lock().unwrap_or_else(|e| e.into_inner());
                    if cancel.load(Ordering::Acquire) || stop_reading.load(Ordering::Acquire) || WORKERS.is_shutting_down() {
                        break;
                    }
                    if st.total_bytes.saturating_add(size) > MAX_CACHE_TOTAL_BYTES {
                        stop_reading.store(true, Ordering::Release);
                        break;
                    }
                    st.total_bytes += size;
                    st.entries.insert(key.clone(), PreloadedTexture { resolved_path: resolved, bytes });
                    PRELOAD.non_empty.store(true, Ordering::Release);
                });
            }
            if is_reaper {
                eu4_harmony_core_base::guarded("ui texture preload reaper", || {
                    PRELOAD.reap_after_ttl(&cancel, &worker_readers, &WORKERS, CACHE_TTL);
                });
            }
        });
        if spawned.is_ok() {
            if is_reaper {
                reaper_assigned = true;
            }
        } else if active_readers.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _st = PRELOAD.state.lock().unwrap_or_else(|e| e.into_inner());
            PRELOAD.wake.notify_all();
        }
    }

    drop(spawn_guard);

    if !reaper_assigned {
        // No worker thread started; drop the empty batch's timestamp so later
        // preload triggers do not treat it as an active preload.
        let mut st = PRELOAD.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.cancel.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
            st.cancel = None;
            st.touched_at = None;
            PRELOAD.active.store(false, Ordering::Release);
        }
    }
}

/// Cancels any active preload workers and releases buffered texture bytes on
/// world reset so returning to the main menu or switching saves never retains
/// stale preload memory.
pub(crate) fn clear_preload() {
    PRELOAD.clear();
    let _ = PENDING_BYTES.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
}

/// Fast-path release invoked after a ready in-game frame completes so any
/// unconsumed preloaded texture bytes (including in observe mode) are freed
/// immediately without locking on steady-state frames.
#[inline]
pub(crate) fn clear_preload_if_active() {
    if PRELOAD.active.load(Ordering::Acquire) {
        clear_preload();
    }
}

fn reuse_recent_preload(refresh_ttl: bool) -> bool {
    let mut st = PRELOAD.state.lock().unwrap_or_else(|e| e.into_inner());
    let recent = st.touched_at.is_some_and(|t| t.elapsed() < CACHE_TTL);
    if recent && refresh_ttl {
        st.touched_at = Some(Instant::now());
        PRELOAD.wake.notify_all();
    }
    recent
}

fn on_save_read_start(call: &mut Call) {
    let reuse = {
        let mut st = PRELOAD.state.lock().unwrap_or_else(|e| e.into_inner());
        st.active_save_reads = st.active_save_reads.saturating_add(1);
        st.touched_at.is_some_and(|t| t.elapsed() < CACHE_TTL)
    };
    if reuse {
        return;
    }
    let m = call.memory();
    let Ok(app) = m.ptr(m.at(APP_GLOBAL)) else { return };
    if app == 0 {
        return;
    }
    let Ok(db) = m.ptr(app + APP_GRAPHICS) else { return };
    if db != 0 {
        let paths = unsafe { collect_unloaded_ui_textures_from_db(db) };
        start_background_preload(paths);
    }
}

fn on_save_read_end(_call: &mut Call) {
    // Slow-disk / overhaul-mod save parsing in `0x5cf740` can exceed `CACHE_TTL`;
    // `active_save_reads` pauses TTL reaping during `0x5cf740`, and finishing
    // refreshes the idle clock for the upcoming UI build (`0x81af10` / `0x81ab20`).
    PRELOAD.finish_save_read();
}

#[called_by_game]
unsafe extern "C" fn world_init_with_preload(idler: usize) {
    eu4_harmony_core_base::guarded("ui texture preload start", || {
        if idler != 0 && !reuse_recent_preload(true) {
            let paths = unsafe { collect_unloaded_ui_textures(idler) };
            start_background_preload(paths);
        }
    });
    unsafe { ORIG_WORLD_INIT.get()(idler) };
}

unsafe fn try_preload_hit(path_str_ptr: usize, ret_slot: usize, file_slot: usize, tmp_str: usize) -> usize {
    if !PRELOAD.non_empty.load(Ordering::Acquire) {
        return 0;
    }
    let raw_bytes = unsafe { game_string::text(path_str_ptr as *const u8) };
    let Ok(raw_str) = std::str::from_utf8(raw_bytes) else {
        return 0;
    };
    let key = normalize_key(raw_str);

    let entry = {
        let mut st = PRELOAD.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.active_save_reads == 0 {
            if let Some(touched) = st.touched_at {
                if touched.elapsed() > CACHE_TTL {
                    if let Some(c) = st.cancel.take() {
                        c.store(true, Ordering::Release);
                    }
                    st.entries.clear();
                    st.entries.shrink_to_fit();
                    st.total_bytes = 0;
                    st.touched_at = None;
                    st.consumed_any = false;
                    PRELOAD.non_empty.store(false, Ordering::Release);
                    PRELOAD.active.store(false, Ordering::Release);
                    PRELOAD.wake.notify_all();
                    return 0;
                }
            }
        }
        let taken = st.entries.remove(&key);
        if let Some(ref t) = taken {
            st.total_bytes = st.total_bytes.saturating_sub(t.bytes.len());
            st.touched_at = Some(Instant::now());
            st.consumed_any = true;
            if st.entries.is_empty() {
                PRELOAD.non_empty.store(false, Ordering::Release);
                PRELOAD.wake.notify_all();
            }
        }
        taken
    };

    let Some(pre) = entry else {
        return 0;
    };
    let pre_len = pre.bytes.len();
    if pre_len == 0 || pre_len >= MAX_TEXTURE_FILE_BYTES {
        return 0;
    }

    let stored = PENDING_BYTES
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                *slot = Some(pre.bytes);
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if !stored {
        return 0;
    }
    // Write resolved path into `local_208` (`[rsp + 0x40]`) so `0x16cc6e0`
    // sees the exact `.dds`/`.tga` extension.
    unsafe {
        game_string::ASSIGN.get()(path_str_ptr, pre.resolved_path.as_ptr(), pre.resolved_path.len());
        // Clear return value slot (`[rsp + 0x78]`) and file handle (`[rbp - 0x40]`)
        // so `0x16c2dc6` skips `PHYSFS_close`.
        *(ret_slot as *mut usize) = 0;
        *(file_slot as *mut usize) = 0;
        // Initialize `local_180` (`[rbp - 0x38]`) as an empty SSO `std::string`
        // so `0x16c2df7` skips `operator delete`.
        *(tmp_str as *mut usize) = 0;
        *((tmp_str + 0x10) as *mut usize) = 0;
        *((tmp_str + 0x18) as *mut usize) = 0xf;
    }
    pre_len
}

fn consume_preloaded_bytes(dst: usize, len: u32) {
    let _ = PENDING_BYTES.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            if let Some(bytes) = slot.take() {
                let n = (len as usize).min(bytes.len());
                if dst != 0 && n > 0 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst as *mut u8, n);
                    }
                }
            }
        }
    });
}

mid_hook! {
    PRELOAD_CHECK(ctx) -> Hit = LOAD_TEXTURE_HIT_TARGET, Miss = LOAD_TEXTURE_MISS_DONE => {
        let path_str = ctx.stack_addr(0x40);
        let ret_slot = ctx.stack_addr(0x78);
        let file_slot = ctx.frame_addr(-0x40);
        let tmp_str = ctx.frame_addr(-0x38);
        let hit_len = unsafe { try_preload_hit(path_str, ret_slot, file_slot, tmp_str) };
        if hit_len != 0 {
            ctx.rax = hit_len;
            ctx.r14 = hit_len;
            Exit::Hit
        } else {
            // `0x16c24d0` is void and `LOAD_TEXTURE_MISS_DONE` reloads `rcx`.
            unsafe {
                RESOLVE_TEXTURE_PATH_FN.get()(path_str);
                *(ret_slot as *mut usize) = ctx.rsi;
            }
            Exit::Miss
        }
    }
}

mid_hook! {
    PRELOAD_READ(ctx) -> Done = LOAD_TEXTURE_READ_DONE => {
        let file_wrapper = unsafe { *(ctx.frame_addr(-0x40) as *const usize) };
        if file_wrapper != 0 {
            let physfs_file = unsafe { *(file_wrapper as *const usize) };
            let read = unsafe { PHYSFS_READ_FN.get()(physfs_file, ctx.r13 as *mut u8, 1, ctx.r14d()) };
            ctx.rax = read as usize;
        } else {
            consume_preloaded_bytes(ctx.r13, ctx.r14d());
        }
        Exit::Done
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_slashes_preserves_utf8_and_stem_ignores_directory_dots() {
        assert_eq!(collapse_slashes(r"gfx\\接口//图标_é.DDS", false), "gfx/接口/图标_é.DDS");
        assert_eq!(normalize_key(r"/gfx\\接口//图标_é.DDS"), "gfx/接口/图标_é.dds");
        assert_eq!(stem_without_file_extension("gfx/interface/v1.37/icon"), None);
        assert_eq!(stem_without_file_extension("gfx/interface/v1.37/icon.png"), Some("gfx/interface/v1.37/icon"));
    }
    #[test]
    fn reap_after_ttl_pauses_during_save_read_frees_idle_and_wakes_on_clear() {
        let store = PreloadStore::new();
        let gate = eu4_harmony_core_base::ShutdownGate::new();
        let readers = AtomicUsize::new(0);

        // 1. Active save read pauses TTL expiration until `finish_save_read` runs.
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut st = store.state.lock().unwrap();
            st.entries.insert("gfx/interface/test.dds".into(), PreloadedTexture { resolved_path: "gfx/interface/test.dds".into(), bytes: vec![1, 2, 3, 4] });
            st.total_bytes = 4;
            st.touched_at = Some(Instant::now());
            st.active_save_reads = 1;
            st.cancel = Some(cancel.clone());
            store.non_empty.store(true, Ordering::Release);
        }
        std::thread::scope(|s| {
            let store_ref = &store;
            let cancel_ref = &cancel;
            let readers_ref = &readers;
            let gate_ref = &gate;
            let reaper = s.spawn(move || store_ref.reap_after_ttl(cancel_ref, readers_ref, gate_ref, Duration::from_millis(30)));
            std::thread::sleep(Duration::from_millis(60));
            // Still retained because the save read has not finished yet.
            assert!(!store.state.lock().unwrap().entries.is_empty());
            store.finish_save_read();
            reaper.join().unwrap();
        });
        {
            let st = store.state.lock().unwrap();
            assert!(st.entries.is_empty());
            assert_eq!(st.total_bytes, 0);
            assert!(st.touched_at.is_none());
            assert!(!store.non_empty.load(Ordering::Acquire));
        }

        // 2. Clearing preload wakes a waiting reaper immediately rather than blocking for the full TTL.
        let cancel2 = Arc::new(AtomicBool::new(false));
        {
            let mut st = store.state.lock().unwrap();
            st.entries.insert("gfx/interface/test2.dds".into(), PreloadedTexture { resolved_path: "gfx/interface/test2.dds".into(), bytes: vec![5; 8] });
            st.total_bytes = 8;
            st.touched_at = Some(Instant::now());
            st.cancel = Some(cancel2.clone());
            store.non_empty.store(true, Ordering::Release);
        }
        let started = Instant::now();
        std::thread::scope(|s| {
            let store_ref = &store;
            let cancel_ref = &cancel2;
            let readers_ref = &readers;
            let gate_ref = &gate;
            let reaper = s.spawn(move || store_ref.reap_after_ttl(cancel_ref, readers_ref, gate_ref, Duration::from_secs(10)));
            std::thread::sleep(Duration::from_millis(20));
            store.clear();
            reaper.join().unwrap();
        });
        assert!(started.elapsed() < Duration::from_secs(2), "clear should wake reaper promptly");

        // 3. Empty batch with no consumed textures clears its stale timestamp.
        let cancel3 = Arc::new(AtomicBool::new(false));
        {
            let mut st = store.state.lock().unwrap();
            st.touched_at = Some(Instant::now());
            st.consumed_any = false;
            st.cancel = Some(cancel3.clone());
        }
        store.reap_after_ttl(&cancel3, &readers, &gate, Duration::from_secs(10));
        assert!(store.state.lock().unwrap().touched_at.is_none());
    }
}
