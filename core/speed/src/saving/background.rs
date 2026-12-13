//! Saves compressed in the background .
//!
//! The game compresses a save's entries into its zip on the main thread, at
//! zlib's level 3: about 40% of an ironman autosave's time late in a game
//! (docs/game/day/frame-scheduling.md). While one of the local saves runs (the
//! save `0x5c6500` and the ironman save `0x5c7ac0`), the framework has the
//! game deflate them at level 0, which copies the data into stored blocks
//! without compressing it, so the game writes, checks and moves its file as it
//! always does, only sooner. (Not the zip's method 0, "stored": the game's
//! code for it reads its data from where the stream stands, after the end,
//! and wrote a save of zeros when it was tried;
//! docs/research/performance-evidence.md.)
//! Each file the save moved into place is then handed to a thread of the
//! framework's, which deflates its uncompressed entries again at a real level,
//! reads the result back, and puts it in the file's place, unless the file
//! changed in the meantime. It first checks every entry: its CRC, and that a
//! save's own entries begin as the game begins them, with `EU4`. A save the
//! thread cannot compress stays as the game wrote it, uncompressed and whole.
//!
//! The next local save, a load and a restart wait for the thread first, so it
//! never puts an older file over one the game wrote since. Shutdown also waits
//! briefly (`wait_within`) so an ironman exit save finishes compressing cleanly
//! before the process exits; if that bound expires, the file stays as the game
//! wrote it and any leftover temporary file is removed at the next start. Cloud
//! saves take another path (`0x5c8ba0`) and keep the game's compression.
//!
//! The game's deflate at level 0 is the framework's copy (`super::stored`).
use eu4_harmony_core_base::zip::{self, DEFLATED, STORED};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::objects::campaign::functions::{IRONMAN_SAVE, IRONMAN_SAVE_BYTES, LOCAL_SAVE, LOCAL_SAVE_BYTES, MOVE_FILE, MOVE_FILE_BYTES};
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::SpeedUp;
use eu4_harmony_folders::SAVE_GAMES;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// `(zip, name, data, method, level)`: adds an entry to a zip being written.
const ADD_ENTRY: usize = 0x153b9a0;

/// The level the save asks for, and the one it gets during a local save,
/// which the game's deflate copies at (`super::stored`).
const GAME_LEVEL: usize = 3;
pub(super) const COPY_LEVEL: usize = 0;

/// How hard the thread compresses: zlib's default, a smaller file than the
/// game's level 3 in a little more time, which the main thread does not wait
/// for.
const LEVEL: u8 = 6;

/// The entries a save's zip holds that the game writes with its header, and
/// the header they begin with.
const SAVE_ENTRIES: [&[u8]; 3] = [b"meta", b"gamestate", b"ai"];
const HEADER: &[u8] = b"EU4";

/// What the thread adds to a save's name for the file it writes before
/// moving it into the save's place.
const TMP_SUFFIX: &str = ".eu4harmony-tmp";

/// Left to the game, a local save's entries are deflated at the game's level
/// on the main thread, as before.
pub const SPEED_UP: SpeedUp = SpeedUp::new("background-compression", "saving", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::observe(ADD_ENTRY, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18", "zip entry", 5, Some(entry_before), None),
        Point::observe(LOCAL_SAVE, LOCAL_SAVE_BYTES, "local save", 1, Some(save_before), Some(save_after)),
        Point::observe(IRONMAN_SAVE, IRONMAN_SAVE_BYTES, "local ironman save", 1, Some(save_before), Some(save_after)),
        Point::observe(MOVE_FILE, MOVE_FILE_BYTES, "background save file move", 2, None, Some(moved)),
    ]
}

/// Windows `ERROR_SHARING_VIOLATION` (32), returned when another reader (the
/// game's save list, antivirus, OneDrive, or Steam Cloud) holds the file open
/// without `FILE_SHARE_DELETE`. Rust maps this to `Uncategorized`, not
/// `ErrorKind::PermissionDenied`.
const ERROR_SHARING_VIOLATION: i32 = 32;

fn is_transient_rename_lock(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

/// Removes the temporary files in `dir` the thread was writing when the
/// process ended (the save beside each stays as the game wrote it); how many.
fn remove_leftovers(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(TMP_SUFFIX)).filter(|e| std::fs::remove_file(e.path()).is_ok()).count()
}

/// Where the game writes its files, once the user folder is known; removes any
/// temporary files left by a compression cut short by the process ending.
pub fn set_folder(user_dir: &Path) {
    let removed = COMPACTOR.set_folder(user_dir);
    if removed > 0 {
        log!("saves: removed {removed} temporary file(s) left by a compression the process's end cut short");
    }
}

fn save_before(_call: &mut Call) {
    COMPACTOR.save_begins(eu4_harmony_core_base::current_thread_role().is_sequential_world());
}

fn save_after(_call: &mut Call) {
    COMPACTOR.save_ends();
}

fn entry_before(call: &mut Call) {
    if let Some(level) = COMPACTOR.copy_level(eu4_harmony_core_base::current_thread_role().is_sequential_world(), call.arg(3) as u32, call.arg(4) as u32) {
        call.set_arg(4, level);
    }
}

fn moved(call: &mut Call) {
    if call.result_as::<u8>().unwrap_or(0) == 0 || call.arg(1) == 0 {
        return;
    }
    let to = unsafe { std::ffi::CStr::from_ptr(call.arg(1) as *const std::ffi::c_char) };
    COMPACTOR.file_moved(to.to_str().ok().map(str::to_string));
}

/// How often and how far apart the thread tries to put its file in the
/// save's place while another program holds the save open, as a program
/// that copies each save it sees may: two seconds in all.
const MOVE_TRIES: u32 = 10;
const MOVE_AGAIN: Duration = Duration::from_millis(200);

struct SaveState {
    saving: bool,
    began: Option<Instant>,
    moved: Vec<String>,
    folder: Option<PathBuf>,
}

struct SharedWorker {
    pending: Mutex<usize>,
    done: Condvar,
    /// Set while the game waits for the thread: a file another program holds is
    /// not retried again.
    waited_for: AtomicBool,
}

struct WorkerHandle {
    shared: Arc<SharedWorker>,
    sender: Option<Sender<PathBuf>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct Waited<'a>(&'a AtomicBool);

impl Drop for Waited<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Coordinates local-save copy mode, moved-file collection, leftover cleanup,
/// and background zip compaction on a dedicated worker thread.
struct BackgroundCompactor {
    save: Mutex<SaveState>,
    worker: Mutex<Option<WorkerHandle>>,
    retry_delay: Duration,
}

impl BackgroundCompactor {
    const fn new() -> Self {
        Self::with_retry_delay(MOVE_AGAIN)
    }

    const fn with_retry_delay(retry_delay: Duration) -> Self {
        Self { save: Mutex::new(SaveState { saving: false, began: None, moved: Vec::new(), folder: None }), worker: Mutex::new(None), retry_delay }
    }

    fn set_folder(&self, user_dir: &Path) -> usize {
        self.save.lock().unwrap_or_else(|e| e.into_inner()).folder = Some(user_dir.to_path_buf());
        remove_leftovers(&user_dir.join(SAVE_GAMES))
    }

    fn save_begins(&self, on_main_thread: bool) {
        self.wait();
        let mut save = self.save.lock().unwrap_or_else(|e| e.into_inner());
        save.moved.clear();
        save.saving = on_main_thread;
        save.began = Some(Instant::now());
    }

    fn copy_level(&self, on_main_thread: bool, method: u32, level: u32) -> Option<usize> {
        let saving = self.save.lock().unwrap_or_else(|e| e.into_inner()).saving;
        (saving && on_main_thread && method == DEFLATED as u32 && level == GAME_LEVEL as u32).then_some(COPY_LEVEL)
    }

    fn file_moved(&self, to: Option<String>) {
        let mut save = self.save.lock().unwrap_or_else(|e| e.into_inner());
        if !save.saving {
            return;
        }
        match to {
            Some(to) => save.moved.push(to),
            None => log!("saves: a file moved to a path that is not UTF-8 stays uncompressed"),
        }
    }

    fn save_ends(&self) {
        let (began, paths) = {
            let mut save = self.save.lock().unwrap_or_else(|e| e.into_inner());
            if !std::mem::take(&mut save.saving) {
                return;
            }
            let began = save.began.take();
            let moved = std::mem::take(&mut save.moved);
            let paths = match save.folder.as_ref() {
                Some(folder) => moved.into_iter().map(|p| folder.join(p)).collect::<Vec<_>>(),
                None => {
                    if !moved.is_empty() {
                        log!("saves: {} saved file(s) stay uncompressed: save folder is unknown", moved.len());
                    }
                    Vec::new()
                }
            };
            (began, paths)
        };
        if let Some(began) = began {
            log!("saves: a local save stopped the game for {:.0} ms", began.elapsed().as_secs_f64() * 1000.0);
        }
        for path in paths {
            self.hand_over(path);
        }
    }

    fn hand_over(&self, path: PathBuf) {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        let handle = guard.get_or_insert_with(|| {
            let shared = Arc::new(SharedWorker { pending: Mutex::new(0), done: Condvar::new(), waited_for: AtomicBool::new(false) });
            let (send, receive) = mpsc::channel::<PathBuf>();
            let worker_shared = shared.clone();
            let retry_delay = self.retry_delay;
            let thread = match std::thread::Builder::new().name("eu4-harmony saves".into()).spawn(move || {
                struct PendingGuard<'a>(&'a SharedWorker);
                impl Drop for PendingGuard<'_> {
                    fn drop(&mut self) {
                        let mut count = self.0.pending.lock().unwrap_or_else(|e| e.into_inner());
                        *count = count.saturating_sub(1);
                        self.0.done.notify_all();
                    }
                }
                for path in receive {
                    let _pending = PendingGuard(&worker_shared);
                    let start = Instant::now();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compact_file_with(&path, &worker_shared.waited_for, retry_delay)));
                    match result {
                        Ok(Ok(Some((before, after)))) => {
                            log!("saves: {} compressed in the background, {before} to {after} bytes, in {:.1?}", path.display(), start.elapsed())
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(e)) => log!("saves: {} stays uncompressed, as the game wrote it: {e}", path.display()),
                        Err(_) => log!("saves: {} stays uncompressed: background compression panicked", path.display()),
                    }
                }
            }) {
                Ok(handle) => Some(handle),
                Err(e) => {
                    log!("saves: no thread to compress saves in: {e}");
                    None
                }
            };
            WorkerHandle { shared, sender: thread.is_some().then_some(send), thread }
        });
        let Some(sender) = handle.sender.as_ref() else { return };
        *handle.shared.pending.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        if let Err(mpsc::SendError(path)) = sender.send(path) {
            log!("saves: {} stays uncompressed: background compression worker disconnected", path.display());
            let mut count = handle.shared.pending.lock().unwrap_or_else(|e| e.into_inner());
            *count -= 1;
        }
    }

    fn wait(&self) {
        let _ = self.wait_within(Duration::from_secs(60));
    }

    fn wait_within(&self, limit: Duration) -> bool {
        let shared = {
            let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            let Some(handle) = guard.as_ref() else { return true };
            handle.shared.clone()
        };
        let start = Instant::now();
        let mut count = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
        if *count == 0 {
            return true;
        }
        shared.waited_for.store(true, Ordering::SeqCst);
        let _waited = Waited(&shared.waited_for);
        let deadline = start + limit;
        while *count > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                log!("saves: still compressing after {:.1?}; going on without it", start.elapsed());
                return false;
            }
            let (next, timeout) = shared.done.wait_timeout(count, remaining).unwrap_or_else(|e| e.into_inner());
            count = next;
            if timeout.timed_out() && *count > 0 {
                log!("saves: still compressing after {:.1?}; going on without it", start.elapsed());
                return false;
            }
        }
        log!("saves: waited {:.1?} for the background compression", start.elapsed());
        true
    }
}

static COMPACTOR: BackgroundCompactor = BackgroundCompactor::new();

/// Returns once every file handed to the thread is done with: before a local
/// save, a load and a restart.
pub fn wait() {
    COMPACTOR.wait();
}

/// Waits up to `limit` for any in-flight background save compression to finish
/// (used at shutdown so exit saves finish compressing without blocking exit
/// indefinitely). Returns `true` when no compression remains pending.
pub fn wait_within(limit: Duration) -> bool {
    COMPACTOR.wait_within(limit)
}

/// Compresses the uncompressed entries of the zip at `path` and puts the
/// result in its place; None when it has none, or is no zip (a plain save).
#[cfg(test)]
fn compact_file(path: &Path) -> Result<Option<(usize, usize)>> {
    let waited = AtomicBool::new(false);
    compact_file_with(path, &waited, MOVE_AGAIN)
}

fn compact_file_with(path: &Path, waited_for: &AtomicBool, retry_delay: Duration) -> Result<Option<(usize, usize)>> {
    let error = |e: std::io::Error| e.to_string();
    let before = std::fs::metadata(path).map_err(error)?;
    let bytes = std::fs::read(path).map_err(error)?;
    let Some(packed) = compact(&bytes)? else { return Ok(None) };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(TMP_SUFFIX);
    let tmp = PathBuf::from(tmp);
    let written = (|| {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp).map_err(error)?;
        file.write_all(&packed).map_err(error)?;
        file.sync_all().map_err(error)?;
        drop(file);
        for tried in 1.. {
            let now = std::fs::metadata(path).map_err(error)?;
            if now.len() != before.len() || now.modified().ok() != before.modified().ok() {
                return Err("the file changed while it was compressed".to_string());
            }
            match std::fs::rename(&tmp, path) {
                Err(e) if is_transient_rename_lock(&e) && tried < MOVE_TRIES && !waited_for.load(Ordering::SeqCst) => std::thread::sleep(retry_delay),
                done => return done.map_err(error),
            }
        }
        unreachable!()
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| Some((bytes.len(), packed.len())))
}

/// An entry of a zip file and its data as the file holds it: stored, or
/// deflated.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    entry: zip::Entry,
    data: Vec<u8>,
}

/// The entries of a zip file, through its central directory; None when the
/// bytes are no zip file.
fn entries(bytes: &[u8]) -> Result<Option<Vec<Entry>>> {
    if !bytes.starts_with(zip::LOCAL) {
        return Ok(None);
    }
    let mut file = std::io::Cursor::new(bytes);
    let entries = zip::directory(&mut file, bytes.len())?;
    let read = entries.into_iter().map(|entry| Ok(Entry { data: zip::packed(&mut file, &entry)?, entry }));
    read.collect::<Result<_>>().map(Some)
}

/// A zip file of `entries`, in their order.
fn write(entries: &[Entry]) -> Vec<u8> {
    zip::write(entries.iter().map(|e| (&e.entry, e.data.as_slice())))
}

/// Whether an entry's data is not compressed: stored, or deflated at level 0,
/// whose first block (like all its blocks) copies the data: block type 0,
/// in bits 1 and 2 of its first byte.
fn uncompressed(e: &Entry) -> bool {
    e.entry.method == STORED || (e.entry.method == DEFLATED && e.data.first().is_some_and(|b| (b >> 1) & 3 == 0))
}

/// What an entry holds, checked against its CRC and, for a save's own
/// entries, against the header the game begins them with.
fn contents(e: &Entry) -> Result<Vec<u8>> {
    let data = zip::unpack(&e.entry, &e.data, usize::MAX)?;
    if SAVE_ENTRIES.contains(&e.entry.name.as_slice()) && !data.starts_with(HEADER) {
        return Err(format!("{} does not begin as a save does", String::from_utf8_lossy(&e.entry.name)));
    }
    Ok(data)
}

/// The zip file `bytes` with its uncompressed entries deflated, checked by
/// reading every entry back; None when it is no zip file or has nothing
/// uncompressed.
pub fn compact(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some(mut entries) = entries(bytes)? else { return Ok(None) };
    if !entries.iter().any(uncompressed) {
        return Ok(None);
    }
    for e in &entries {
        contents(e)?;
    }
    for e in entries.iter_mut().filter(|e| uncompressed(e)) {
        e.data = miniz_oxide::deflate::compress_to_vec(&contents(e)?, LEVEL);
        e.entry.method = DEFLATED;
        e.entry.packed = e.data.len();
    }
    let packed = write(&entries);
    // Every entry read back, as the game will read it.
    let read = self::entries(&packed)?.ok_or("the zip written is no zip")?;
    if read.len() != entries.len() {
        return Err("the zip written lost an entry".into());
    }
    for e in &read {
        contents(e).map_err(|e| format!("read back: {e}"))?;
    }
    Ok(Some(packed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saving::stored::{stored_blocks, STORED_BLOCK};

    fn stored(name: &str, data: &[u8]) -> Entry {
        let entry = zip::Entry { time: 0x6a2b, date: 0x5b64, attributes: 0x20, ..zip::Entry::stored(name.as_bytes(), data) };
        Entry { entry, data: data.to_vec() }
    }

    fn texts() -> Vec<(&'static str, Vec<u8>)> {
        let gamestate: Vec<u8> = (0..2000).flat_map(|i| format!("province={i}\n{{\n\towner=\"FRA\"\n}}\n").into_bytes()).collect();
        let gamestate = [b"EU4txt\n".to_vec(), gamestate].concat();
        vec![("meta", b"EU4txt\ndate=1444.11.11\n".to_vec()), ("gamestate", gamestate), ("ai", b"EU4txt\nai={ }\n".to_vec())]
    }

    #[test]
    fn a_stored_save_is_deflated_and_reads_back_whole() {
        let entries: Vec<Entry> = texts().iter().map(|(n, d)| stored(n, d)).collect();
        let packed = compact(&write(&entries)).unwrap().unwrap();
        assert!(packed.len() < write(&entries).len() / 4);
        let read = super::entries(&packed).unwrap().unwrap();
        assert_eq!(read.len(), 3);
        for ((name, data), e) in texts().iter().zip(&read) {
            let z = &e.entry;
            assert_eq!((z.name.as_slice(), z.method, z.time, z.date, z.attributes), (name.as_bytes(), DEFLATED, 0x6a2b, 0x5b64, 0x20));
            assert_eq!(&zip::inflate(&e.data, data.len()).unwrap(), data);
        }
    }

    /// An entry deflated at level 0, as the game writes it during a local save.
    fn copied(name: &str, data: &[u8]) -> Entry {
        let packed = miniz_oxide::deflate::compress_to_vec(data, 0);
        let entry = zip::Entry { method: DEFLATED, packed: packed.len(), ..stored(name, data).entry };
        Entry { entry, data: packed }
    }

    #[test]
    fn entries_deflated_at_level_0_are_deflated_again() {
        let entries: Vec<Entry> = texts().iter().map(|(n, d)| copied(n, d)).collect();
        assert!(entries.iter().all(uncompressed));
        let packed = compact(&write(&entries)).unwrap().unwrap();
        let read = super::entries(&packed).unwrap().unwrap();
        assert!(!read.iter().any(uncompressed));
        for ((_, data), e) in texts().iter().zip(&read) {
            assert_eq!(&contents(e).unwrap(), data);
        }
    }

    #[test]
    fn stored_blocks_read_back_as_the_data_and_count_as_uncompressed() {
        let data: Vec<u8> = (0u32..200_000).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        for len in [0, 1, STORED_BLOCK, STORED_BLOCK + 1, 200_000] {
            let mut out = Vec::new();
            // In two batches, as the framework writes an entry.
            let (a, b) = data[..len].split_at(len / 2);
            stored_blocks(a, false, &mut out);
            stored_blocks(b, true, &mut out);
            assert_eq!(zip::inflate(&out, len).unwrap(), &data[..len], "{len} bytes");
            let entry = Entry { entry: zip::Entry { method: DEFLATED, ..stored("gamestate", &data[..len]).entry }, data: out };
            assert!(uncompressed(&entry));
        }
    }

    #[test]
    fn a_save_of_zeros_is_refused_though_its_crc_matches() {
        // What the game's stored method wrote when it was tried.
        let zeros = vec![0u8; 50_000];
        let entries = [copied("meta", &zeros), copied("gamestate", &zeros), copied("ai", &zeros)];
        assert!(compact(&write(&entries)).unwrap_err().contains("does not begin as a save does"));
    }

    #[test]
    fn a_compressed_zip_and_a_plain_save_are_left_as_they_are() {
        let mut deflated = stored("meta", b"EU4txt\n");
        deflated.data = miniz_oxide::deflate::compress_to_vec(&deflated.data, 3);
        deflated.entry.method = DEFLATED;
        assert_eq!(compact(&write(&[deflated])).unwrap(), None);
        assert_eq!(compact(b"EU4txt\ndate=1444.11.11\n").unwrap(), None);
    }

    #[test]
    fn a_damaged_entry_is_refused() {
        let mut e = copied("gamestate", b"EU4txt\nprovinces={ }\n");
        e.entry.crc ^= 1;
        assert!(compact(&write(&[e])).is_err());
        let mut cut = write(&[stored("meta", b"EU4txt\n")]);
        cut.truncate(cut.len() - 10);
        assert!(compact(&cut).is_err());
    }

    #[test]
    fn a_file_is_compressed_in_place() {
        let dir = std::env::temp_dir().join(format!("eu4harmony-compact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("autosave.eu4");
        let entries: Vec<Entry> = texts().iter().map(|(n, d)| stored(n, d)).collect();
        std::fs::write(&path, write(&entries)).unwrap();
        let (before, after) = compact_file(&path).unwrap().unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len() as usize, after);
        assert!(after < before);
        // Compressed already: left alone.
        assert_eq!(compact_file(&path).unwrap(), None);
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(left, ["autosave.eu4"]);
    }

    #[test]
    fn only_the_threads_temporary_files_are_removed_at_startup() {
        let dir = std::env::temp_dir().join(format!("eu4harmony-leftovers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["Austria.eu4", "Austria.eu4.eu4harmony-tmp", "Castilla.tmp", "autosave.eu4.eu4harmony-tmp"] {
            std::fs::write(dir.join(name), b"PK").unwrap();
        }
        let removed = remove_leftovers(&dir);
        let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(removed, 2);
        assert_eq!(left, ["Austria.eu4", "Castilla.tmp"]);
        assert_eq!(remove_leftovers(&dir), 0);
    }

    #[test]
    fn compactor_cleans_leftovers_and_compresses_moved_saves_in_background() {
        let dir = std::env::temp_dir().join(format!("eu4harmony-compactor-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let save_dir = dir.join(SAVE_GAMES);
        std::fs::create_dir_all(&save_dir).unwrap();
        std::fs::write(save_dir.join("stale.eu4.eu4harmony-tmp"), b"PK").unwrap();

        let compactor = BackgroundCompactor::with_retry_delay(Duration::from_millis(5));
        assert_eq!(compactor.set_folder(&dir), 1);
        assert!(!save_dir.join("stale.eu4.eu4harmony-tmp").exists());

        // Write two uncompressed saves (stored + level-0 deflate).
        let raw_a = write(&texts().iter().map(|(n, d)| stored(n, d)).collect::<Vec<_>>());
        let raw_b = write(&texts().iter().map(|(n, d)| copied(n, d)).collect::<Vec<_>>());
        let path_a = save_dir.join("autosave.eu4");
        let path_b = save_dir.join("Austria.eu4");
        std::fs::write(&path_a, &raw_a).unwrap();
        std::fs::write(&path_b, &raw_b).unwrap();

        // Stray file moved before a save starts is ignored.
        compactor.file_moved(Some("save games/autosave.eu4".into()));

        compactor.save_begins(true);
        assert_eq!(compactor.copy_level(true, DEFLATED as u32, GAME_LEVEL as u32), Some(COPY_LEVEL));
        assert_eq!(compactor.copy_level(false, DEFLATED as u32, GAME_LEVEL as u32), None);
        assert_eq!(compactor.copy_level(true, STORED as u32, GAME_LEVEL as u32), None);
        assert_eq!(compactor.copy_level(true, DEFLATED as u32, 6), None);

        compactor.file_moved(Some(format!("{SAVE_GAMES}/autosave.eu4")));
        compactor.file_moved(None); // non-UTF-8 path stays uncompressed
        compactor.file_moved(Some(format!("{SAVE_GAMES}/Austria.eu4")));
        compactor.save_ends();
        // Ending again without a begin is a no-op.
        compactor.save_ends();

        // Wait for background compaction and verify both files shrank and read back whole.
        compactor.wait();
        for (path, raw) in [(&path_a, &raw_a), (&path_b, &raw_b)] {
            let after = std::fs::read(path).unwrap();
            assert!(after.len() < raw.len() / 4, "{} did not shrink", path.display());
            let read = super::entries(&after).unwrap().unwrap();
            assert!(!read.iter().any(uncompressed));
            for ((_, expected), entry) in texts().iter().zip(&read) {
                assert_eq!(&contents(entry).unwrap(), expected);
            }
        }

        // Off-main saves neither force copy level nor hand files over.
        let path_off = save_dir.join("off_main.eu4");
        std::fs::write(&path_off, &raw_a).unwrap();
        compactor.save_begins(false);
        assert_eq!(compactor.copy_level(true, DEFLATED as u32, GAME_LEVEL as u32), None);
        compactor.file_moved(Some(format!("{SAVE_GAMES}/off_main.eu4")));
        compactor.save_ends();
        compactor.wait();
        assert_eq!(std::fs::read(&path_off).unwrap().len(), raw_a.len());

        // Drop shuts down the worker thread cleanly before removing temp dir.
        drop(compactor);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compact_retries_across_windows_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let dir = std::env::temp_dir().join(format!("eu4harmony-sharing-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ironman.eu4");
        let raw = write(&texts().iter().map(|(n, d)| copied(n, d)).collect::<Vec<_>>());
        std::fs::write(&path, &raw).unwrap();

        // Hold a read handle WITHOUT FILE_SHARE_DELETE (matching PhysFS / AV /
        // Steam Cloud) so rename fails with OS error 32 (ERROR_SHARING_VIOLATION).
        let lock_holder = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&path).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            drop(lock_holder);
        });

        let waited = AtomicBool::new(false);
        let result = compact_file_with(&path, &waited, Duration::from_millis(20)).unwrap();
        release.join().unwrap();
        let (before, after) = result.expect("save should compress once reader releases handle");
        assert!(after < before / 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wait_within_returns_immediately_when_idle_and_completes_pending_work() {
        let dir = std::env::temp_dir().join(format!("eu4harmony-wait-within-{}", std::process::id()));
        let save_dir = dir.join(SAVE_GAMES);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&save_dir).unwrap();

        let compactor = BackgroundCompactor::with_retry_delay(Duration::from_millis(10));
        assert!(compactor.wait_within(Duration::from_millis(50)));
        compactor.set_folder(&dir);

        let raw = write(&texts().iter().map(|(n, d)| copied(n, d)).collect::<Vec<_>>());
        let path = save_dir.join("exit_ironman.eu4");
        std::fs::write(&path, &raw).unwrap();

        compactor.save_begins(true);
        compactor.file_moved(Some(format!("{SAVE_GAMES}/exit_ironman.eu4")));
        compactor.save_ends();
        assert!(compactor.wait_within(Duration::from_secs(5)));
        assert!(std::fs::read(&path).unwrap().len() < raw.len() / 4);

        // When work stays busy past the deadline, `wait_within` returns false
        // instead of blocking shutdown indefinitely.
        let shared = compactor.worker.lock().unwrap().as_ref().unwrap().shared.clone();
        *shared.pending.lock().unwrap() = 1;
        assert!(!compactor.wait_within(Duration::from_millis(15)));
        *shared.pending.lock().unwrap() = 0;
        shared.done.notify_all();
        assert!(compactor.wait_within(Duration::from_millis(50)));

        drop(compactor);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
