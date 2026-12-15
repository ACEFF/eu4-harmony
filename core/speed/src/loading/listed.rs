//! Every folder of PhysFS's search path answered from its listing, kept up to
//! date (docs/game/program/loading.md, L5).
//!
//! A lookup of a file checks the search path's entries in turn, and for a
//! folder PhysFS asks Windows about the path and about each folder on its
//! way, about 20 times a lookup at 29 µs each: 77% of a lookup's time
//! (docs/game/program/loading.md, "The databases with L4"). L2 answers only a path
//! missing from the game folder or the workshop's.
//!
//! Where PhysFS asks a folder and reads no more of the answer than whether
//! the path is there and whether it is a file, a folder or a link (the path's
//! check, and the lookup under `PHYSFS_exists` and `PHYSFS_getRealDir`), the
//! framework answers ASCII paths from the folder's listings: a file or a
//! folder, or PhysFS's "not found". A link, a non-ASCII path, a name Windows
//! would read otherwise than as written, and every other stat are left to the
//! game; non-ASCII entries in a listed folder are skipped, since Windows's
//! ordinal case folding maps none of them to ASCII.
//!
//! A listing is kept only while it holds. Each folder of the search path is
//! watched from before its first listing (`ReadDirectoryChangesW`) for names
//! made, removed or renamed below it, and the listings of the folders that
//! changed are let go of; when Windows cannot tell what changed, all the
//! folder's are. A file or folder the game makes or removes through PhysFS
//! lets go of its ancestor folders' listings before the call returns.
use super::folder::{lowered_relative, DirectoryCache, Kind};
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, LazyLock, Mutex, OnceLock, RwLock};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

/// The folder archive's table of functions; its stat (`root, path, &stat ->
/// found`), at `+0x68`.
const FOLDER_ARCHIVE: usize = 0x1c1d7a0;
const ARCHIVE_STAT: usize = 0x68;
const FOLDER_STAT: usize = 0x1a07080;
/// The path's check (`0x19fb700`) asks the entry (`r15`: its root at `+0`,
/// its archive at `+0x18`) about the path so far (`rsi`), into its stat at
/// `[rsp + 0x20]`, of which it reads the type (`+0x20`, 2 a link) and, when
/// not found, whether PhysFS's error is "not found".
const CHECK_ASKS: usize = 0x19fb7e5;
const CHECK_ASKED: usize = 0x19fb7f8;
/// The lookup (`0x19fad70`) asks the entry (`rbx`) about the path (`[rbp]`),
/// into its stat at `[rbp + 8]`, of which it reads nothing.
const FIND_ASKS: usize = 0x19fae6e;
const FIND_ASKED: usize = 0x19fae80;
const STAT_TYPE: usize = 0x20;
const TYPE_FILE: u32 = 0;
const TYPE_FOLDER: u32 = 1;
/// The game's writes through PhysFS: an open to write or append (`path,
/// appending`), a folder made and a file removed (`path`), each relative to
/// the write folder.
const OPEN_WRITE: usize = 0x19fa240;

/// Answered by the game's own stat as well, the answer is checked: whether
/// the path is there and, if it is, whether a file or a folder; the game's is
/// kept.
pub const SPEED_UP: SpeedUp = SpeedUp::new("listed-folders", "loading", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::method(FOLDER_ARCHIVE, ARCHIVE_STAT, FOLDER_STAT, "the folder archive's stat"),
        Point::keep(FOLDER_STAT, "40 55 41 56 41 57 48 83 ec 40 48 8d 6c 24 30 48", "the folder archive's stat").recorded(GAME_STAT.slot()),
        Point::mid_hook(CHECK_ASKS, "4d 8b 4f 18 4c 8d 44 24 20 49 8b 0f 48 8b d6 41 ff 51 68", "PhysFS's path check asks an entry", &CHECK_ASKS_HOOK)
            .uses(&[ARCHIVE_STAT]),
        Point::keep(CHECK_ASKED, "8b e8 85 c0 74 1c 83 7c 24 40 02", "PhysFS's path check reads the type").uses(&[2]),
        Point::mid_hook(FIND_ASKS, "48 8b 43 18 4c 8d 45 08 48 8b 55 00 48 8b 0b ff 50 68", "PhysFS's lookup asks an entry", &FIND_ASKS_HOOK)
            .uses(&[ARCHIVE_STAT]),
        Point::keep(FIND_ASKED, "85 c0 75 06", "PhysFS's lookup reads whether found"),
        Point::observe(OPEN_WRITE, "40 55 41 56 41 57 48 83 ec 30 48 8d 6c 24 20 48", "PhysFS opens to write", 2, None, Some(written)),
        Point::observe(c"PHYSFS_mkdir", "40 55 41 54 41 55 41 56 41 57 48 83 ec 60 48 8d", "PhysFS makes a folder", 1, None, Some(written)),
        Point::observe(c"PHYSFS_delete", "40 55 48 83 ec 30 48 8d 6c 24 20 48 89 5d 20 48", "PhysFS removes a file", 1, None, Some(written)),
        Point::observe(
            eu4_harmony_core_native::objects::campaign::functions::MOVE_FILE,
            eu4_harmony_core_native::objects::campaign::functions::MOVE_FILE_BYTES,
            "listed-folders: file move",
            2,
            None,
            Some(moved),
        ),
        Point::keep(c"PHYSFS_getWriteDir", "40 53 48 83 ec 20 48 8b 0d db 1a 94 00 33 db e8", "PhysFS's write folder").recorded(WRITE_DIR.slot()),
    ]
}

type Stat = extern "C" fn(*const c_char, *const c_char, *mut u8) -> i32;
static GAME_STAT: Function<Stat> = Function::new();
type WriteDir = extern "C" fn() -> *const c_char;
static WRITE_DIR: Function<WriteDir> = Function::new();

/// Not the listings' to answer: the game's stat answers.
const LEFT: i32 = -1;

/// Cap on simultaneous permanent directory watcher threads; any additional
/// search-path folders fall back cleanly to the game's `stat`.
const MAX_WATCHED_ROOTS: usize = 64;

/// Watched roots keyed by normalized path so remounts reuse existing watches
/// instead of spawning duplicate threads, plus a pointer fast-path storing the
/// path string alongside the result so address reuse cannot poison new roots.
#[derive(Default)]
struct RootTable {
    by_ptr: HashMap<usize, (String, Option<Arc<DirectoryCache>>)>,
    by_path: HashMap<String, Option<Arc<DirectoryCache>>>,
}

/// Lifecycle handle given to a [`DirWatcher`] for one root. Dropping an
/// armed handle automatically invokes [`Self::lost`] (so even a panicking
/// watcher thread never leaves a stale root in [`WatchedRoots`]) and releases
/// its watcher slot. Call [`Self::abort_before_publish`] when arming fails
/// before `start()` returns `false` so the slot is freed without locking
/// `RootTable`.
struct WatchHandle {
    root: Arc<DirectoryCache>,
    dead: Arc<AtomicBool>,
    watched: Arc<AtomicUsize>,
    table: Option<Arc<RwLock<RootTable>>>,
}

impl WatchHandle {
    fn root(&self) -> &Arc<DirectoryCache> {
        &self.root
    }

    fn lost(&mut self) {
        self.root.invalidate_all();
        self.dead.store(true, Ordering::Release);
        if let Some(table) = self.table.take() {
            forget_in(&table, &self.root);
        }
    }

    /// Marks the handle dead without touching `RootTable` and drops it to
    /// release its watcher slot before returning `false` from `start()`.
    fn abort_before_publish(mut self) {
        self.dead.store(true, Ordering::Release);
        self.table = None;
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        if self.table.is_some() {
            self.lost();
        }
        self.watched.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Internal seam for arming and running directory change notifications on a
/// root: [`Win32DirWatcher`] in production, deterministic in-process adapters
/// in unit tests.
trait DirWatcher: Send + Sync + 'static {
    /// Arms watching for `handle.root()` before returning `true`, or returns
    /// `false` if watching could not start (dropping `handle` releases its slot).
    fn start(&self, handle: WatchHandle) -> bool;
}

/// Owns all watched search-path roots, watcher slot accounting, lock ordering,
/// pre-publish failure handoff, and synchronous write-hook invalidation behind
/// one testable interface.
struct WatchedRoots<W: DirWatcher> {
    watcher: W,
    max_roots: usize,
    table: Arc<RwLock<RootTable>>,
    /// Serializes first-time watcher setup outside `table.write()` so a watcher
    /// failing and invoking `WatchHandle::lost()` can never AB-BA deadlock
    /// against a caller waiting for a new watcher to arm.
    init: Mutex<()>,
    watched: Arc<AtomicUsize>,
}

impl<W: DirWatcher> WatchedRoots<W> {
    fn new(watcher: W, max_roots: usize) -> Self {
        Self { watcher, max_roots, table: Arc::new(RwLock::new(RootTable::default())), init: Mutex::new(()), watched: Arc::new(AtomicUsize::new(0)) }
    }

    /// Resolves `path` (associated with PhysFS root pointer `ptr`) to its
    /// watched [`DirectoryCache`], starting a watcher at most once per
    /// normalized path and falling back to `None` when unwatched or lost.
    fn resolve(&self, ptr: usize, path: &str) -> Option<Arc<DirectoryCache>> {
        if let Some((cached_path, found)) = self.table.read().unwrap_or_else(|e| e.into_inner()).by_ptr.get(&ptr) {
            if cached_path == path {
                return found.clone();
            }
        }
        let key = path.to_ascii_lowercase();
        let _init_guard = self.init.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut table = self.table.write().unwrap_or_else(|e| e.into_inner());
            if let Some((cached_path, found)) = table.by_ptr.get(&ptr) {
                if cached_path == path {
                    return found.clone();
                }
            }
            if let Some(existing) = table.by_path.get(&key).cloned() {
                table.by_ptr.insert(ptr, (path.to_owned(), existing.clone()));
                return existing;
            }
        }
        // Start the watcher without holding `table.write()` so an existing or
        // newly failing watcher calling `WatchHandle::lost()` cannot AB-BA
        // deadlock against the arming wait. The shared `dead` flag closes the
        // publication TOCTOU window where `lost()` runs before insertion below.
        let dead = Arc::new(AtomicBool::new(false));
        let made = if path.ends_with('\\') && path.is_ascii() {
            if self.watched.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < self.max_roots).then_some(n + 1)).is_ok() {
                let root = Arc::new(DirectoryCache::new(path));
                let handle =
                    WatchHandle { root: Arc::clone(&root), dead: Arc::clone(&dead), watched: Arc::clone(&self.watched), table: Some(Arc::clone(&self.table)) };
                self.watcher.start(handle).then_some(root)
            } else {
                log_once!("listed-folders: reached watcher limit ({}); remaining roots left to the game's stat", self.max_roots);
                None
            }
        } else {
            None
        };
        let mut table = self.table.write().unwrap_or_else(|e| e.into_inner());
        let made = made.filter(|_| !dead.load(Ordering::Acquire));
        if made.is_none() {
            log!("listed-folders: {path:?} left to the game's stat");
        }
        table.by_path.insert(key, made.clone());
        table.by_ptr.insert(ptr, (path.to_owned(), made.clone()));
        made
    }

    fn invalidate_written(&self, write_dir: &str, relative_path: &str) {
        let caches: Vec<Arc<DirectoryCache>> = {
            let table = self.table.read().unwrap_or_else(|e| e.into_inner());
            table.by_path.values().flatten().cloned().collect()
        };
        DirectoryCache::invalidate_written(caches.iter().map(Arc::as_ref), write_dir, relative_path);
    }

    #[cfg(test)]
    fn active_watchers(&self) -> usize {
        self.watched.load(Ordering::Acquire)
    }
}

fn forget_in(table: &RwLock<RootTable>, root: &Arc<DirectoryCache>) {
    let mut table = table.write().unwrap_or_else(|e| e.into_inner());
    for (_, slot) in table.by_ptr.values_mut() {
        if slot.as_ref().is_some_and(|r| Arc::ptr_eq(r, root)) {
            *slot = None;
        }
    }
    for slot in table.by_path.values_mut() {
        if slot.as_ref().is_some_and(|r| Arc::ptr_eq(r, root)) {
            *slot = None;
        }
    }
}

static ROOTS: LazyLock<WatchedRoots<Win32DirWatcher>> = LazyLock::new(|| WatchedRoots::new(Win32DirWatcher::new(), MAX_WATCHED_ROOTS));

/// Signals every active `harmony-dir-watch` thread to cancel its pending
/// overlapped `ReadDirectoryChangesW`, joins them, and clears cached root
/// tables. Returns how many watcher threads were stopped.
pub fn stop() -> usize {
    ROOTS.stop()
}

impl WatchedRoots<Win32DirWatcher> {
    fn stop(&self) -> usize {
        let stopped = self.watcher.stop();
        let mut table = self.table.write().unwrap_or_else(|e| e.into_inner());
        table.by_path.clear();
        table.by_ptr.clear();
        stopped
    }
}

fn root(name: *const c_char) -> Option<Arc<DirectoryCache>> {
    let cstr = unsafe { CStr::from_ptr(name) };
    let path = match cstr.to_str() {
        Ok(s) => s,
        Err(_) => {
            log_once!("listed-folders: non-UTF-8 root {:?} left to the game's stat", cstr.to_string_lossy());
            return None;
        }
    };
    ROOTS.resolve(name as usize, path)
}

/// The path in lower case into `out`, if the listings can answer for it:
/// ASCII, `/`-separated names Windows reads as they are written.
fn lowered<'a>(path: &[u8], out: &'a mut [u8; 512]) -> Option<&'a str> {
    lowered_relative(path, false, out)
}

/// Coordinates manual-reset stop signaling and handle tracking for active
/// `harmony-dir-watch` threads so `stop()` cancels every pending
/// `ReadDirectoryChangesW` and joins every watcher cleanly before
/// `ExitProcess`.
struct WatchCoordinator {
    stopping: AtomicBool,
    stop_event: OnceLock<isize>,
    handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl WatchCoordinator {
    fn new() -> Self {
        Self { stopping: AtomicBool::new(false), stop_event: OnceLock::new(), handles: Mutex::new(Vec::new()) }
    }

    fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn stop_event_handle(&self) -> isize {
        *self.stop_event.get_or_init(|| unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) } as isize)
    }

    fn stop(&self) -> usize {
        // Flip `stopping` and signal `stop_event` while holding `handles` so
        // `Win32DirWatcher::start()` cannot observe `stopping == false` after
        // `stop()` has already inspected `stop_event` and drained `handles`.
        let handles = {
            let mut list = self.handles.lock().unwrap_or_else(|e| e.into_inner());
            self.stopping.store(true, Ordering::Release);
            if let Some(&event) = self.stop_event.get() {
                if event != 0 {
                    unsafe { SetEvent(event as HANDLE) };
                }
            }
            std::mem::take(&mut *list)
        };
        let count = handles.len();
        for handle in handles {
            let _ = handle.join();
        }
        count
    }
}

impl Drop for WatchCoordinator {
    fn drop(&mut self) {
        if let Some(&event) = self.stop_event.get() {
            if event != 0 {
                unsafe { CloseHandle(event as HANDLE) };
            }
        }
    }
}

/// Production [`DirWatcher`] backed by Windows `ReadDirectoryChangesW`.
///
/// The watcher thread itself arms the first `ReadDirectoryChangesW` so pending
/// overlapped I/O belongs to that long-lived thread (never canceled when a
/// short-lived pool or loading thread exits) and never leaks a pending kernel
/// buffer if thread creation fails.
struct Win32DirWatcher {
    coord: Arc<WatchCoordinator>,
}

impl Win32DirWatcher {
    fn new() -> Self {
        Self { coord: Arc::new(WatchCoordinator::new()) }
    }

    fn stop(&self) -> usize {
        self.coord.stop()
    }
}

impl DirWatcher for Win32DirWatcher {
    fn start(&self, mut handle: WatchHandle) -> bool {
        if self.coord.is_stopping() {
            handle.abort_before_publish();
            return false;
        }
        let stop_event = self.coord.stop_event_handle();
        if stop_event == 0 {
            handle.abort_before_publish();
            return false;
        }
        let wide: Vec<u16> = handle.root().path().encode_utf16().chain([0]).collect();
        let folder = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if folder == INVALID_HANDLE_VALUE {
            handle.abort_before_publish();
            return false;
        }
        let mut watch = Box::new(Watch { folder, overlapped: unsafe { std::mem::zeroed() }, pending: false, buffer: [0; 2048] });
        // Manual-reset event (`bManualReset = 1`) as required by Win32 OVERLAPPED
        // / GetOverlappedResult.
        watch.overlapped.hEvent = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if watch.overlapped.hEvent.is_null() {
            handle.abort_before_publish();
            return false;
        }
        let watch = SendWatch(watch);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        let worker_coord = Arc::clone(&self.coord);
        let spawned = std::thread::Builder::new().name("harmony-dir-watch".into()).spawn(move || {
            let mut w = watch.into_inner();
            let ask = |w: &mut Watch| {
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        w.folder,
                        w.buffer.as_mut_ptr() as *mut c_void,
                        std::mem::size_of_val(&w.buffer) as u32,
                        1,
                        FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                        std::ptr::null_mut(),
                        &mut w.overlapped,
                        None,
                    ) != 0
                };
                w.pending = ok;
                ok
            };
            if !ask(&mut w) {
                drop(w);
                handle.abort_before_publish();
                let _ = ready_tx.send(false);
                return;
            }
            let _ = ready_tx.send(true);
            loop {
                if worker_coord.is_stopping() {
                    handle.lost();
                    return;
                }
                let handles = [w.overlapped.hEvent, stop_event as HANDLE];
                let wait = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, INFINITE) };
                if wait == WAIT_OBJECT_0 + 1 {
                    handle.lost();
                    return;
                }
                let mut bytes = 0;
                if wait != WAIT_OBJECT_0 || unsafe { GetOverlappedResult(w.folder, &w.overlapped, &mut bytes, 0) } == 0 {
                    log!("listed-folders: watching {:?} failed; left to the game's stat from now", handle.root().path());
                    handle.lost();
                    return;
                }
                w.pending = false;
                if bytes == 0 {
                    handle.root().invalidate_all();
                } else if let Some(paths) = changes(&w.buffer, bytes as usize) {
                    for path in paths {
                        match lowered_relative(path.as_bytes(), true, &mut [0; 512]) {
                            Some(lower) => handle.root().invalidate_path(lower),
                            None => handle.root().invalidate_all(),
                        }
                    }
                } else {
                    handle.root().invalidate_all();
                }
                if worker_coord.is_stopping() {
                    handle.lost();
                    return;
                }
                if !ask(&mut w) {
                    log!(
                        "listed-folders: re-arming watch on {:?} failed ({}); left to the game's stat from now",
                        handle.root().path(),
                        std::io::Error::last_os_error()
                    );
                    handle.lost();
                    return;
                }
            }
        });
        match spawned {
            Ok(thread) => {
                let armed = ready_rx.recv().unwrap_or(false);
                if armed {
                    let mut finished = Vec::new();
                    let mut list = self.coord.handles.lock().unwrap_or_else(|e| e.into_inner());
                    let mut i = 0;
                    while i < list.len() {
                        if list[i].is_finished() {
                            finished.push(list.swap_remove(i));
                        } else {
                            i += 1;
                        }
                    }
                    if self.coord.is_stopping() {
                        drop(list);
                        for done in finished {
                            let _ = done.join();
                        }
                        unsafe { SetEvent(stop_event as HANDLE) };
                        let _ = thread.join();
                        return false;
                    }
                    list.push(thread);
                    drop(list);
                    for done in finished {
                        let _ = done.join();
                    }
                } else {
                    let _ = thread.join();
                }
                armed
            }
            Err(e) => {
                log!("listed-folders: cannot spawn watcher thread: {e}; left to the game's stat");
                false
            }
        }
    }
}

struct Watch {
    folder: HANDLE,
    overlapped: OVERLAPPED,
    pending: bool,
    /// 8 KiB buffer; overflow returns `bytes == 0` and safely invalidates
    /// all cached listings for this root.
    buffer: [u32; 2048],
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.pending && !self.folder.is_null() && self.folder != INVALID_HANDLE_VALUE {
            unsafe {
                CancelIoEx(self.folder, &self.overlapped);
                let mut bytes = 0;
                let _ = GetOverlappedResult(self.folder, &self.overlapped, &mut bytes, 1);
            }
            self.pending = false;
        }
        if !self.folder.is_null() && self.folder != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.folder) };
        }
        if !self.overlapped.hEvent.is_null() {
            unsafe { CloseHandle(self.overlapped.hEvent) };
        }
    }
}

struct SendWatch(Box<Watch>);
// The watch's handles and buffer are its thread's alone once it starts.
unsafe impl Send for SendWatch {}

impl SendWatch {
    /// Taken whole, so that a closure moves the watch and not its box alone.
    fn into_inner(self) -> Box<Watch> {
        self.0
    }
}

/// The paths a buffer of `FILE_NOTIFY_INFORMATION` names, from the folder;
/// `None` when a record is truncated or malformed so callers invalidate the
/// whole root instead of reading out of bounds.
///
/// Uses `offset_of!(FILE_NOTIFY_INFORMATION, FileName)` (12 bytes) rather than
/// `size_of::<FILE_NOTIFY_INFORMATION>()` (16 bytes) so a valid 1-character
/// trailing filename (`12 + 2 = 14` bytes) is accepted without false rejection.
fn changes(buffer: &[u32], bytes: usize) -> Option<Vec<String>> {
    if bytes > std::mem::size_of_val(buffer) {
        return None;
    }
    const HEADER: usize = std::mem::offset_of!(FILE_NOTIFY_INFORMATION, FileName);
    const _: () = assert!(HEADER == 12);
    let mut paths = Vec::new();
    let mut at = 0usize;
    while at < bytes {
        if !at.is_multiple_of(4) || at.checked_add(HEADER).is_none_or(|end| end > bytes) {
            return None;
        }
        let word = at / 4;
        let next = buffer[word] as usize;
        let name_bytes = buffer[word + 2] as usize;
        if !name_bytes.is_multiple_of(2) {
            return None;
        }
        let entry_end = at.checked_add(HEADER)?.checked_add(name_bytes)?;
        if entry_end > bytes {
            return None;
        }
        let name_ptr = unsafe { buffer.as_ptr().add(word + HEADER / 4).cast::<u16>() };
        let name = unsafe { std::slice::from_raw_parts(name_ptr, name_bytes / 2) };
        paths.push(String::from_utf16_lossy(name));
        if next == 0 {
            break;
        }
        if !next.is_multiple_of(4) || next < HEADER.checked_add(name_bytes)? {
            return None;
        }
        at = at.checked_add(next)?;
        if at >= bytes {
            return None;
        }
    }
    Some(paths)
}

fn invalidate_relative(path: *const c_char) {
    if WRITE_DIR.address() == 0 {
        return;
    }
    let dir = WRITE_DIR.get()();
    if path.is_null() || dir.is_null() {
        return;
    }
    let dir = unsafe { CStr::from_ptr(dir) }.to_string_lossy();
    let path = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    ROOTS.invalidate_written(&dir, &path);
}

/// After the game made or removed something through PhysFS: the listings of
/// the path's ancestor folders are let go of.
fn written(call: &mut Call) {
    invalidate_relative(call.arg(0) as *const c_char);
}

/// Called after the game's file move (`0x1715bb0`) renames `from` to `to`
/// inside the write folder via `_wrename` (bypassing PhysFS's own write hooks),
/// closing the race window before `ReadDirectoryChangesW` fires.
fn moved(call: &mut Call) {
    if call.result_as::<u8>().unwrap_or(0) != 0 {
        invalidate_relative(call.arg(0) as *const c_char);
        invalidate_relative(call.arg(1) as *const c_char);
    }
}

/// Answers PhysFS's question to an entry of the search path, if it is a
/// folder and its listings can: 1 found, its type in `stat`; 0 not, with
/// PhysFS's "not found"; [`LEFT`] for the game's stat to answer.
fn ask(archive: usize, name: *const c_char, path: *const c_char, stat: *mut u8) -> i32 {
    let m = eu4_harmony_core_native::hooked_memory();
    if archive != m.base + FOLDER_ARCHIVE || name.is_null() || path.is_null() {
        return LEFT;
    }
    let Some(root) = root(name) else { return LEFT };
    let mut buffer = [0; 512];
    let Some(lower) = lowered(unsafe { CStr::from_ptr(path) }.to_bytes(), &mut buffer) else { return LEFT };
    let kind = match root.kind(lower) {
        Ok(Some(Kind::Other)) | Err(()) => return LEFT,
        Ok(kind) => kind,
    };
    if speed::checked(&SPEED_UP) {
        let game = GAME_STAT.get()(name, path, stat);
        let game_kind = (game != 0).then(|| unsafe { (stat.add(STAT_TYPE) as *const u32).read_unaligned() });
        let ours = kind.map(|k| if k == Kind::Folder { TYPE_FOLDER } else { TYPE_FILE });
        speed::compared(&SPEED_UP, game_kind == ours, || {
            format!("{}{} is {game_kind:?} to the game's stat, {ours:?} to the listings", root.path(), unsafe { CStr::from_ptr(path) }.to_string_lossy())
        });
        return game;
    }
    match kind {
        Some(kind) => {
            unsafe { (stat.add(STAT_TYPE) as *mut u32).write_unaligned(if kind == Kind::Folder { TYPE_FOLDER } else { TYPE_FILE }) };
            1
        }
        None => {
            eu4_harmony_core_native::physfs::set_not_found(&m);
            0
        }
    }
}

mid_hook! {
    /// Replaces the path check's question: answered from the listings, or by the
    /// entry's archive as before.
    CHECK_ASKS_HOOK(ctx) -> Asked = CHECK_ASKED => {
        let archive = unsafe { *((ctx.r15 + 0x18) as *const usize) };
        let stat = ctx.stack_addr(0x20) as *mut u8;
        let root = unsafe { *(ctx.r15 as *const *const c_char) };
        let path = ctx.rsi as *const c_char;
        let mut res = ask(archive, root, path, stat);
        if res == LEFT {
            let stat_fn: Stat = unsafe { std::mem::transmute(*((archive + ARCHIVE_STAT) as *const usize)) };
            res = stat_fn(root, path, stat);
        }
        ctx.r9 = archive;
        ctx.r8 = stat as usize;
        ctx.rcx = root as usize;
        ctx.rdx = path as usize;
        ctx.set_eax(res as u32);
        Exit::Asked
    }
}

mid_hook! {
    /// Replaces the lookup's question the same way.
    FIND_ASKS_HOOK(ctx) -> Asked = FIND_ASKED => {
        let archive = unsafe { *((ctx.rbx + 0x18) as *const usize) };
        let stat = ctx.frame_addr(8) as *mut u8;
        let path = unsafe { *(ctx.frame_addr(0) as *const *const c_char) };
        let root = unsafe { *(ctx.rbx as *const *const c_char) };
        let mut res = ask(archive, root, path, stat);
        if res == LEFT {
            let stat_fn: Stat = unsafe { std::mem::transmute(*((archive + ARCHIVE_STAT) as *const usize)) };
            res = stat_fn(root, path, stat);
        }
        ctx.r8 = stat as usize;
        ctx.rdx = path as usize;
        ctx.rcx = root as usize;
        ctx.set_eax(res as u32);
        Exit::Asked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_at(dir: &std::path::Path) -> DirectoryCache {
        DirectoryCache::new(&dir.to_string_lossy())
    }

    #[test]
    fn a_path_is_answered_from_the_listings_of_its_folders() {
        let dir = std::env::temp_dir().join(format!("eu4-harmony-listed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("gfx").join("Interface")).unwrap();
        std::fs::write(dir.join("gfx").join("Interface").join("Icon.dds"), b"x").unwrap();
        std::fs::write(dir.join("1.310\u{66f4}\u{65b0}\u{5185}\u{5bb9}.txt"), b"x").unwrap();
        std::fs::create_dir_all(dir.join("\u{7d20}\u{6750}")).unwrap();
        let root = root_at(&dir);
        let mut buffer = [0; 512];
        let mut ask = |path: &str| root.kind(lowered(path.as_bytes(), &mut buffer).unwrap());
        assert_eq!(ask("gfx/interface/icon.dds"), Ok(Some(Kind::File)));
        assert_eq!(ask("GFX/Interface/ICON.DDS"), Ok(Some(Kind::File)));
        assert_eq!(ask("gfx"), Ok(Some(Kind::Folder)));
        assert_eq!(ask("gfx/interface"), Ok(Some(Kind::Folder)));
        assert_eq!(ask("gfx/interface/other.dds"), Ok(None));
        assert_eq!(ask("gfx/missing/icon.dds"), Ok(None));
        assert_eq!(ask("missing/icon.dds"), Ok(None));
        // A file where a folder would be.
        assert_eq!(ask("gfx/interface/icon.dds/more"), Ok(None));
        // Non-ASCII paths stay with the game's stat.
        assert_eq!(lowered("1.310\u{66f4}\u{65b0}\u{5185}\u{5bb9}.txt".as_bytes(), &mut buffer), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_change_lets_go_of_its_folder_and_what_was_below_it() {
        let dir = std::env::temp_dir().join(format!("eu4-harmony-listed-change-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        let root = root_at(&dir);
        assert_eq!(root.kind("a/b/c.txt"), Ok(None));
        std::fs::write(dir.join("a").join("b").join("c.txt"), b"x").unwrap();
        // Kept until told.
        assert_eq!(root.kind("a/b/c.txt"), Ok(None));
        root.invalidate_path("a/b/c.txt");
        assert_eq!(root.kind("a/b/c.txt"), Ok(Some(Kind::File)));
        std::fs::remove_dir_all(dir.join("a").join("b")).unwrap();
        root.invalidate_path("a/b");
        assert_eq!(root.kind("a/b/c.txt"), Ok(None));
        assert_eq!(root.kind("a/b"), Ok(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nested_mkdir_invalidates_cached_ancestor_listings() {
        let dir = std::env::temp_dir().join(format!("eu4-harmony-listed-mkdir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = root_at(&dir);
        // Populate the root listing before the nested directory exists, as
        // `PHYSFS_mkdir`'s own path check does on a fresh user folder.
        assert_eq!(root.kind("shadercache/dx9/vs_3_0/test.scache"), Ok(None));

        std::fs::create_dir_all(dir.join("shadercache").join("dx9").join("vs_3_0")).unwrap();
        let write_dir = dir.to_string_lossy();
        DirectoryCache::invalidate_written([&root], &write_dir, "shadercache/dx9/vs_3_0");
        assert_eq!(root.kind("shadercache"), Ok(Some(Kind::Folder)));
        assert_eq!(root.kind("shadercache/dx9"), Ok(Some(Kind::Folder)));
        assert_eq!(root.kind("shadercache/dx9/vs_3_0"), Ok(Some(Kind::Folder)));

        // Repeated separators normalize to the same ancestor chain.
        assert_eq!(root.kind("nested/sub/leaf"), Ok(None));
        std::fs::create_dir_all(dir.join("nested").join("sub").join("leaf")).unwrap();
        DirectoryCache::invalidate_written([&root], &write_dir, "nested//sub/leaf");
        assert_eq!(root.kind("nested"), Ok(Some(Kind::Folder)));
        assert_eq!(root.kind("nested/sub/leaf"), Ok(Some(Kind::Folder)));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_windows_reads_otherwise_are_not_the_listings_to_answer() {
        let mut buffer = [0; 512];
        for path in ["gfx/../gfx/x", "gfx//x", "gfx/ICON~1.DDS", "gfx/x.", "gfx/x ", "c:/x", "gfx\\x", "gfx/\u{e9}"] {
            assert_eq!(lowered(path.as_bytes(), &mut buffer), None, "{path}");
        }
        assert_eq!(lowered(b"Gfx/Interface/X.dds", &mut buffer), Some("gfx/interface/x.dds"));
    }

    #[test]
    fn a_folder_watched_tells_of_a_file_made_in_it() {
        let dir = std::env::temp_dir().join(format!("eu4-harmony-listed-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        let path = format!("{}\\", dir.to_string_lossy());
        let roots = WatchedRoots::new(Win32DirWatcher::new(), 4);
        let root = roots.resolve(0x1000, &path).expect("real Win32 watcher armed");
        assert_eq!(roots.active_watchers(), 1);
        assert_eq!(root.kind("logs/game.log"), Ok(None));
        std::fs::write(dir.join("logs").join("game.log"), b"x").unwrap();
        let start = std::time::Instant::now();
        while root.kind("logs/game.log") != Ok(Some(Kind::File)) {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "never told");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(roots.stop(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Clone, Copy)]
    enum FakeMode {
        Keep,
        FailStart,
        LoseBeforePublish,
    }

    struct FakeWatcher {
        mode: Mutex<FakeMode>,
        started: AtomicUsize,
        handles: Mutex<Vec<WatchHandle>>,
    }

    impl FakeWatcher {
        fn new(mode: FakeMode) -> Self {
            Self { mode: Mutex::new(mode), started: AtomicUsize::new(0), handles: Mutex::new(Vec::new()) }
        }

        fn set_mode(&self, mode: FakeMode) {
            *self.mode.lock().unwrap() = mode;
        }

        fn lose_all(&self) {
            let mut handles = std::mem::take(&mut *self.handles.lock().unwrap());
            for handle in &mut handles {
                handle.lost();
            }
        }

        fn drop_all_without_calling_lost(&self) {
            self.handles.lock().unwrap().clear();
        }
    }

    impl DirWatcher for FakeWatcher {
        fn start(&self, mut handle: WatchHandle) -> bool {
            self.started.fetch_add(1, Ordering::Relaxed);
            match *self.mode.lock().unwrap() {
                FakeMode::Keep => {
                    self.handles.lock().unwrap().push(handle);
                    true
                }
                FakeMode::FailStart => {
                    handle.abort_before_publish();
                    false
                }
                FakeMode::LoseBeforePublish => {
                    // Simulates a watcher failing and calling `lost()` before
                    // `resolve()` re-acquires `table.write()` to publish.
                    handle.lost();
                    true
                }
            }
        }
    }

    #[test]
    fn watched_roots_deduplicates_remounts_and_handles_pointer_reuse() {
        let roots = WatchedRoots::new(FakeWatcher::new(FakeMode::Keep), 4);
        let first = roots.resolve(0x100, "C:\\Game\\").unwrap();
        // Same path with different case and a different PhysFS pointer reuses the watcher.
        let remounted = roots.resolve(0x200, "c:\\game\\").unwrap();
        assert!(Arc::ptr_eq(&first, &remounted));
        assert_eq!(roots.watcher.started.load(Ordering::Relaxed), 1);
        assert_eq!(roots.active_watchers(), 1);

        // Reusing an old pointer address for a different path must not return the old cache.
        let other = roots.resolve(0x100, "C:\\Mod\\").unwrap();
        assert!(!Arc::ptr_eq(&first, &other));
        assert_eq!(roots.watcher.started.load(Ordering::Relaxed), 2);
        assert_eq!(roots.active_watchers(), 2);

        // Non-trailing-backslash or non-ASCII paths fall back to the game's stat without starting a watcher.
        assert!(roots.resolve(0x300, "C:\\NoSlash").is_none());
        assert!(roots.resolve(0x400, "C:\\中文\\").is_none());
        assert_eq!(roots.watcher.started.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn watched_roots_closes_pre_publish_race_and_forgets_lost_watchers() {
        // Pre-publish failure TOCTOU: `lost()` runs before `resolve()` publishes,
        // must not deadlock and must publish `None` while releasing the watcher slot.
        let roots = WatchedRoots::new(FakeWatcher::new(FakeMode::LoseBeforePublish), 2);
        assert!(roots.resolve(0x100, "C:\\Race\\").is_none());
        assert_eq!(roots.active_watchers(), 0);
        // Subsequent lookups hit the cached `None` without restarting.
        assert!(roots.resolve(0x200, "c:\\race\\").is_none());
        assert_eq!(roots.watcher.started.load(Ordering::Relaxed), 1);

        // Post-publish loss: clears both pointer and path slots and releases watcher slot.
        roots.watcher.set_mode(FakeMode::Keep);
        assert!(roots.resolve(0x300, "C:\\Live\\").is_some());
        assert_eq!(roots.active_watchers(), 1);
        roots.watcher.lose_all();
        assert_eq!(roots.active_watchers(), 0);
        assert!(roots.resolve(0x300, "C:\\Live\\").is_none());
        assert!(roots.resolve(0x400, "c:\\live\\").is_none());

        // Unexpected WatchHandle drop (e.g. unwinding watcher thread) also forgets the root.
        assert!(roots.resolve(0x500, "C:\\Panic\\").is_some());
        assert_eq!(roots.active_watchers(), 1);
        roots.watcher.drop_all_without_calling_lost();
        assert_eq!(roots.active_watchers(), 0);
        assert!(roots.resolve(0x500, "C:\\Panic\\").is_none());
    }

    #[test]
    fn watched_roots_enforces_watcher_cap_and_propagates_written_invalidations() {
        let dir = std::env::temp_dir().join(format!("eu4-harmony-listed-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = format!("{}\\", dir.to_string_lossy());

        let roots = WatchedRoots::new(FakeWatcher::new(FakeMode::Keep), 1);
        let watched = roots.resolve(0x100, &path).unwrap();
        assert_eq!(roots.active_watchers(), 1);
        // Second root exceeds cap=1 and falls back cleanly without starting a watcher.
        assert!(roots.resolve(0x200, "C:\\OverCap\\").is_none());
        assert_eq!(roots.watcher.started.load(Ordering::Relaxed), 1);

        // Failed start releases its reserved slot immediately.
        let fail_roots = WatchedRoots::new(FakeWatcher::new(FakeMode::FailStart), 1);
        assert!(fail_roots.resolve(0x100, "C:\\Fail\\").is_none());
        assert_eq!(fail_roots.active_watchers(), 0);

        // Write invalidation reaches watched roots synchronously.
        assert_eq!(watched.kind("save/new.eu4"), Ok(None));
        std::fs::create_dir_all(dir.join("save")).unwrap();
        std::fs::write(dir.join("save").join("new.eu4"), b"x").unwrap();
        roots.invalidate_written(&dir.to_string_lossy(), "save/new.eu4");
        assert_eq!(watched.kind("save/new.eu4"), Ok(Some(Kind::File)));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn changes_parses_single_char_and_multi_entries_and_rejects_malformed_records() {
        let write_entry = |buf: &mut [u32], at: usize, next: u32, name: &str| {
            let utf16: Vec<u16> = name.encode_utf16().collect();
            let raw = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(buf)) };
            raw[at..at + 4].copy_from_slice(&next.to_le_bytes());
            raw[at + 4..at + 8].copy_from_slice(&1u32.to_le_bytes());
            raw[at + 8..at + 12].copy_from_slice(&((utf16.len() * 2) as u32).to_le_bytes());
            for (i, ch) in utf16.iter().enumerate() {
                raw[at + 12 + i * 2..at + 14 + i * 2].copy_from_slice(&ch.to_le_bytes());
            }
        };

        // Single-character trailing filename is 12 + 2 = 14 bytes (< 16-byte struct size).
        let mut single = [0u32; 8];
        write_entry(&mut single, 0, 0, "a");
        assert_eq!(changes(&single, 14), Some(vec!["a".to_string()]));

        // Multi-entry buffer.
        let mut buf = [0u32; 32];
        write_entry(&mut buf, 0, 24, "a.txt");
        write_entry(&mut buf, 24, 0, "b/c.txt");
        assert_eq!(changes(&buf, 24 + 12 + 14), Some(vec!["a.txt".to_string(), "b/c.txt".to_string()]));

        // Bytes exceeding buffer size or truncating FileNameLength are rejected.
        assert_eq!(changes(&buf, std::mem::size_of_val(&buf) + 4), None);
        assert_eq!(changes(&buf, 16), None);

        // Odd FileNameLength is rejected.
        let mut odd = [0u32; 16];
        write_entry(&mut odd, 0, 0, "ab");
        odd[2] = 3;
        assert_eq!(changes(&odd, 24), None);

        // NextEntryOffset smaller than entry length or past `bytes` is rejected.
        let mut bad_next = [0u32; 16];
        write_entry(&mut bad_next, 0, 12, "ab");
        assert_eq!(changes(&bad_next, 32), None);
        write_entry(&mut bad_next, 0, 64, "a");
        assert_eq!(changes(&bad_next, 32), None);
    }

    #[test]
    fn stop_cancels_armed_watch_and_joins_worker_thread() {
        let dir = std::env::temp_dir().join(format!("eu4-harmony-listed-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = format!("{}\\", dir.display());
        let roots = WatchedRoots::new(Win32DirWatcher::new(), 4);

        assert!(roots.resolve(0x100, &path).is_some());
        assert_eq!(roots.active_watchers(), 1);

        assert_eq!(roots.stop(), 1);
        assert_eq!(roots.active_watchers(), 0);
        assert!(roots.resolve(0x200, &path).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
