//! Persistent disk cache for integrated music loudness (BS.1770 LUFS).
//!
//! Stores measured LUFS values in `<user_dir>/eu4-harmony/music-loudness.txt`,
//! keyed by `(real_dir, path)` and validated against the backing file's size +
//! mtime (loose files) or zip central-directory CRC-32 + sizes (DLC archives),
//! matching `speed::loading::music`'s `music.txt` convention.
//!
//! All disk and PhysFS work runs on the background `"eu4-harmony music"` worker
//! thread—never on SDL's real-time audio callback thread.
use std::collections::HashMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

/// Cache file name inside `<user_dir>/eu4-harmony/`.
const CACHE_FILE: &str = "music-loudness.txt";
/// Upper bound on zip central-directory size read when fingerprinting archives.
const MOST_DIRECTORY: usize = 64 << 20;

static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Fingerprint identifying one version of a music file (loose or inside a zip).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Print {
    Entry { crc: u32, packed: u64, unpacked: u64 },
    File { size: u64, time: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Kept {
    print: Print,
    loudness: Option<f64>,
}

static KEPT: Mutex<Option<HashMap<(String, String), Kept>>> = Mutex::new(None);
static SAVE_LOCK: Mutex<()> = Mutex::new(());
static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
type Directory = Arc<HashMap<Vec<u8>, Print>>;
static DIRECTORIES: Mutex<Option<HashMap<String, Option<Directory>>>> = Mutex::new(None);

/// Configures `<user_dir>/eu4-harmony/` for loudness caching and eagerly loads
/// any existing cache file so the first track plays without waiting on disk.
pub(super) fn set_folder(user_dir: &Path) {
    let dir = user_dir.join("eu4-harmony");
    let _ = FOLDER.set(dir);
    let mut all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let disk = load();
    match all.as_mut() {
        Some(existing) => {
            for (k, v) in disk {
                existing.entry(k).or_insert(v);
            }
        }
        None => *all = Some(disk),
    }
}

/// Releases cached zip central directories at shutdown.
pub(super) fn clear_directories() {
    DIRECTORIES.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// Normalizes a virtual PhysFS track path to a forward-slash relative path so
/// Windows `Path::join` and zip central-directory lookups match consistently.
fn normalize_rel_path(path: &str) -> String {
    path.trim_start_matches(['/', '\\']).replace('\\', "/")
}

/// Resolves the PhysFS backing location and file fingerprint for `path`.
/// Must be called on a worker thread while holding `PHYSFS_READS`.
pub(super) fn fingerprint(path: &str) -> Option<(String, Print)> {
    let c_path = CString::new(path).ok()?;
    let place = eu4_harmony_core_native::physfs::real_dir(&c_path)?;
    let rel = normalize_rel_path(path);
    let place_path = Path::new(&place);
    let print = if place_path.is_dir() {
        let meta = std::fs::metadata(place_path.join(&rel)).ok()?;
        let time = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos() as u64;
        Print::File { size: meta.len(), time }
    } else {
        entry_print(directory(&place)?.as_ref(), rel.as_bytes())?
    };
    Some((place, print))
}

/// Returns `Some(cached_loudness)` when `(place, path)` matches `print`, or
/// `None` on cache miss / fingerprint mismatch.
pub(super) fn get(place: &str, path: &str, print: Print) -> Option<Option<f64>> {
    FOLDER.get()?;
    let mut all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let kept = all.get_or_insert_with(load);
    let rel = normalize_rel_path(path);
    kept.get(&(place.to_string(), rel)).or_else(|| kept.get(&(place.to_string(), path.to_string()))).filter(|k| k.print == print).map(|k| k.loudness)
}

/// Records `loudness` for `(place, path, print)` and persists the cache file
/// without holding `KEPT` across disk I/O.
pub(super) fn put(place: String, path: String, print: Print, loudness: Option<f64>) {
    if loudness.is_some_and(|v| !v.is_finite()) || FOLDER.get().is_none() {
        return;
    }
    let rel = normalize_rel_path(&path);
    {
        let mut all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        let kept = all.get_or_insert_with(load);
        kept.insert((place, rel), Kept { print, loudness });
    }
    save_current();
}

fn entry_print(entries: &HashMap<Vec<u8>, Print>, name: &[u8]) -> Option<Print> {
    entries.get(name).or_else(|| entries.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, p)| p)).copied()
}

fn is_audio_entry(name: &[u8]) -> bool {
    name.len() >= 4 && (name[name.len() - 4..].eq_ignore_ascii_case(b".ogg") || name[name.len() - 4..].eq_ignore_ascii_case(b".wav"))
}

fn directory(zip: &str) -> Option<Directory> {
    if let Some(cached) = DIRECTORIES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(zip)).cloned() {
        return cached;
    }
    let read = std::fs::File::open(zip).map_err(|e| e.to_string()).and_then(|mut f| eu4_harmony_core_base::zip::directory(&mut f, MOST_DIRECTORY));
    let parsed = match read {
        Ok(entries) => Some(Arc::new(
            entries
                .into_iter()
                .filter(|e| is_audio_entry(&e.name))
                .map(|e| (e.name, Print::Entry { crc: e.crc, packed: e.packed as u64, unpacked: e.unpacked as u64 }))
                .collect(),
        )),
        Err(e) => {
            log!("music: the directory of {zip} cannot be read for loudness cache: {e}");
            None
        }
    };
    let mut all = DIRECTORIES.lock().unwrap_or_else(|e| e.into_inner());
    all.get_or_insert_with(HashMap::new).entry(zip.to_string()).or_insert_with(|| parsed.clone()).clone()
}

fn file() -> Option<PathBuf> {
    FOLDER.get().map(|f| f.join(CACHE_FILE))
}

fn load() -> HashMap<(String, String), Kept> {
    let Some(path) = file() else { return HashMap::new() };
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(e) => {
            log!("music: {} cannot be read, rebuilding loudness cache: {e}", path.display());
            HashMap::new()
        }
    }
}

fn save_current() {
    let Some(path) = file() else { return };
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let content = {
        let all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        let Some(kept) = all.as_ref() else { return };
        render(kept)
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!("music-loudness.{}.{seq}.tmp", std::process::id()));
    let staged = std::fs::write(&tmp, &content).and_then(|()| std::fs::rename(&tmp, &path));
    if staged.is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    if let Err(e) = std::fs::write(&path, content) {
        log!("music: {} cannot be written: {e}", path.display());
    }
}

fn render(kept: &HashMap<(String, String), Kept>) -> String {
    let mut lines: Vec<String> = kept
        .iter()
        .filter(|((place, name), _)| !place.contains(['\t', '\r', '\n']) && !name.contains(['\t', '\r', '\n']))
        .map(|((place, name), k)| {
            let print = match k.print {
                Print::Entry { crc, packed, unpacked } => format!("entry\t{crc:08x}\t{packed}\t{unpacked}"),
                Print::File { size, time } => format!("file\t{size}\t{time}\t-"),
            };
            let value = match k.loudness {
                Some(lufs) => format!("{lufs:.6}"),
                None => "silent".to_string(),
            };
            format!("{print}\t{value}\t{place}\t{name}")
        })
        .collect();
    lines.sort();
    if lines.is_empty() {
        String::new()
    } else {
        lines.join("\n") + "\n"
    }
}

fn parse(text: &str) -> HashMap<(String, String), Kept> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            let [kind, a, b, c, value, place, name] = f[..] else { return None };
            let print = match kind {
                "entry" => Print::Entry { crc: u32::from_str_radix(a, 16).ok()?, packed: b.parse().ok()?, unpacked: c.parse().ok()? },
                "file" => Print::File { size: a.parse().ok()?, time: b.parse().ok()? },
                _ => return None,
            };
            let loudness = if value == "silent" {
                None
            } else {
                let parsed: f64 = value.parse().ok()?;
                Some(parsed.is_finite().then_some(parsed)?)
            };
            Some(((place.to_string(), name.to_string()), Kept { print, loudness }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loudness_cache_roundtrips_entries_files_and_silence_while_skipping_corrupt_lines() {
        let mut kept = HashMap::new();
        kept.insert(
            (r"E:\games\eu4\dlc\dlc125.zip".to_string(), "music/japan.ogg".to_string()),
            Kept { print: Print::Entry { crc: 0x0badcafe, packed: 1234, unpacked: 5678 }, loudness: Some(-10.875) },
        );
        kept.insert(
            (r"E:\games\eu4".to_string(), "music/maintheme.ogg".to_string()),
            Kept { print: Print::File { size: 9_876_543, time: 1_700_000_000_000_000_000 }, loudness: Some(-10.912345) },
        );
        kept.insert((r"E:\games\eu4".to_string(), "music/quiet.ogg".to_string()), Kept { print: Print::File { size: 42, time: 99 }, loudness: None });

        let text = render(&kept);
        let parsed = parse(&format!("corrupt\tline\nfile\t1\t2\t-\tNaN\tp\tn\n{text}"));
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[&(r"E:\games\eu4\dlc\dlc125.zip".to_string(), "music/japan.ogg".to_string())].loudness, Some(-10.875));
        assert_eq!(parsed[&(r"E:\games\eu4".to_string(), "music/maintheme.ogg".to_string())].loudness, Some(-10.912345));
        assert_eq!(parsed[&(r"E:\games\eu4".to_string(), "music/quiet.ogg".to_string())].loudness, None);
    }

    #[test]
    fn entry_lookup_matches_case_insensitively() {
        let mut entries = HashMap::new();
        let p = Print::Entry { crc: 7, packed: 10, unpacked: 20 };
        entries.insert(b"music/MainTheme.ogg".to_vec(), p);
        assert_eq!(entry_print(&entries, b"music/MainTheme.ogg"), Some(p));
        assert_eq!(entry_print(&entries, b"music/maintheme.ogg"), Some(p));
        assert_eq!(entry_print(&entries, b"music/other.ogg"), None);
        assert_eq!(normalize_rel_path(r"/music\foo.ogg"), "music/foo.ogg");
        assert!(is_audio_entry(b"music/song.OGG"));
        assert!(!is_audio_entry(b"gfx/flags/FRA.tga"));
    }
}
