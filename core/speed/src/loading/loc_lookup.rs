//! O(1) flat hash index for localisation lookups (`0x16fb030`) and direct
//! string construction in `0x14b34a0`, avoiding 64 KiB stack probing on plain
//! or missing entries.
//!
//! Vanilla `0x16fb030(collection, hash)` binary-searches the sorted
//! `collection + 0x20` vector of 16-byte `(u64 hash, u32 arena_offset)`
//! entries (270k–300k entries on large mods). During database loading,
//! `common/countries` (`0x283d20` -> `0xda9aa0`) invokes `0x14b34a0` on every
//! monarch name (~2.74 s on 2000 AD), and `0x14b34a0` also executes a 64 KiB
//! `__chkstk` probe (`0x10010` bytes) on every hit even when the resolved
//! string contains no `$VAR$` substitution markers.
//!
//! Once localisation loading finishes (`0x14b3bf0` and `0x14b4320` return with
//! depth 0), this speed-up builds a lock-free open-addressed hash table for
//! the active language collection mirroring the first-match (`lower_bound`)
//! semantics of `0x16fb030`, invalidated whenever `0x16fb7c0`, `0x14b3bf0`, or
//! `0x14b4320` clears or reloads localisation. Secondary language collections
//! fall back to native `0x16fb030` without displacing the active index. In
//! `0x14b34a0`, misses and `$`-free hits construct the returned `std::string`
//! directly via `0x95110`, forwarding `$`-bearing hits to native `0x14b34a0`.
use crate::hazard::HazardCell;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string::{self, CLEAR_STORE, FIND_TEXT, LOCALISATION, LOCALIZE_AT};
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::ffi::c_char;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

/// `0x14b4320(folder, load_all)`: loads `localisation` and `localisation/replace`.
const LOAD_FOLDER: usize = 0x14b4320;
/// `0x14b3bf0(lang_file, ...)`: clears/recreates `[0x2357b20]`.
const INIT_STORE: usize = 0x14b3bf0;

const STORE_ARENA: usize = 0x20;
const COL_ENTRIES_BEGIN: usize = 0x20;
const COL_ENTRIES_END: usize = 0x28;
const ENTRY_SIZE: usize = 16;

const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;
const EMPTY_OFFSET: u32 = u32::MAX;
const MIN_ENTRIES_TO_INDEX: usize = 64;

type FindTextFn = unsafe extern "C" fn(usize, u64) -> usize;
type LookupStringFn = unsafe extern "C" fn(usize, *const c_char, usize, u32) -> usize;

static ORIGINAL_LOOKUP_STRING: Function<LookupStringFn> = Function::new();

static LOAD_DEPTH: AtomicU32 = AtomicU32::new(0);
static LOAD_GEN: AtomicU64 = AtomicU64::new(1);
static ACTIVE_INDEX: HazardCell<FlatLocIndex> = HazardCell::new();
static BUILD_LOCK: Mutex<()> = Mutex::new(());

pub const SPEED_UP: SpeedUp = SpeedUp::new("loc-lookup", "loading", points, true);

fn on_load_begin(_: &mut Call) {
    LOAD_DEPTH.fetch_add(1, Ordering::AcqRel);
    LOAD_GEN.fetch_add(1, Ordering::Release);
    let _guard = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ACTIVE_INDEX.clear();
}

fn on_load_end(_: &mut Call) {
    LOAD_DEPTH.fetch_sub(1, Ordering::AcqRel);
}

fn on_store_cleared(_: &mut Call) {
    LOAD_GEN.fetch_add(1, Ordering::Release);
    let _guard = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ACTIVE_INDEX.clear();
}

fn points() -> Vec<Point> {
    vec![
        Point::replace_hook(
            FIND_TEXT,
            "4c 8b 41 20 4c 8b d2 48 8b 41 28 49 2b c0 48 c1 f8 04 48 85 c0 75",
            "localisation binary search lookup",
            &FIND_TEXT_HOOK,
        )
        .uses(&[COL_ENTRIES_BEGIN, COL_ENTRIES_END]),
        Point::keep(0x16fb09busize, "48 8b 05 7e ca c5 00 41 8b 48 08 48 03 48 20 48 8b c1 c3", "localisation lookup resolves arena offset")
            .uses(&[LOCALISATION, STORE_ARENA]),
        Point::replace(
            LOCALIZE_AT,
            "44 89 4c 24 20 4c 89 44 24 18 55 56 57 41 54 41 55 41 56 41 57 48",
            "localisation string lookup",
            lookup_string as LookupStringFn,
            &ORIGINAL_LOOKUP_STRING,
        ),
        Point::keep(0x14b34d2usize, "41 ba c5 9d 1c 81 48 8b 08 0f b6 02 84 c0 74 19 45 69 d2 93 01 00 01 4d", "localisation string lookup signed FNV-1 hash")
            .uses(&[FNV_OFFSET as usize, FNV_PRIME as usize]),
        Point::keep(0x14b351cusize, "ba 24 00 00 00 48 8b cb 4c 8d 7c 24 30 41 c7 07", "localisation string lookup scans for dollar").uses(&[b'$' as usize]),
        Point::observe(
            LOAD_FOLDER,
            "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c 89 64 24 20 55 41",
            "localisation folder load",
            2,
            Some(on_load_begin),
            Some(on_load_end),
        ),
        Point::observe(
            INIT_STORE,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48 89 7c 24 20 41 56",
            "localisation store reset",
            2,
            Some(on_load_begin),
            Some(on_load_end),
        ),
        Point::observe(
            CLEAR_STORE,
            "40 55 48 83 ec 20 48 8b 2d 53 c3 c5 00 48 85 ed",
            "localisation store clear invalidates flat index",
            0,
            Some(on_store_cleared),
            None,
        )
        .uses(&[LOCALISATION]),
    ]
}

/// Exact match for `0x14b34d2..0x14b34f9`: signed-char FNV-1 (`h = h * prime ^ sx(b)`).
#[inline]
unsafe fn hash_key_cstr(mut p: *const u8) -> (u32, usize) {
    let mut h = FNV_OFFSET;
    let mut len = 0usize;
    loop {
        let b = *p;
        if b == 0 {
            return (h, len);
        }
        let signed = (b as i8) as i32 as u32;
        h = h.wrapping_mul(FNV_PRIME) ^ signed;
        p = p.add(1);
        len += 1;
    }
}

#[inline]
fn mix32(mut x: u32) -> usize {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x as usize
}

#[derive(Clone, Copy)]
struct Slot {
    hash: u32,
    offset: u32,
}

impl Slot {
    const EMPTY: Self = Self { hash: 0, offset: EMPTY_OFFSET };
}

struct FlatLocIndex {
    gen: u64,
    collection: usize,
    entries_begin: usize,
    entries_end: usize,
    mask: usize,
    slots: Box<[Slot]>,
}

impl FlatLocIndex {
    fn build(gen: u64, collection: usize, entries_begin: usize, entries_end: usize, pairs: &[(u64, u32)]) -> Option<Self> {
        let cap = (pairs.len().saturating_mul(10) / 7).next_power_of_two().max(128);
        let mask = cap - 1;
        let mut slots = vec![Slot::EMPTY; cap].into_boxed_slice();
        for &(raw_hash, offset) in pairs {
            if raw_hash > u64::from(u32::MAX) || offset == EMPTY_OFFSET {
                return None;
            }
            let h = raw_hash as u32;
            let mut idx = mix32(h) & mask;
            loop {
                let s = slots[idx];
                if s.offset == EMPTY_OFFSET {
                    slots[idx] = Slot { hash: h, offset };
                    break;
                }
                if s.hash == h {
                    // Match `lower_bound` first-entry semantics: keep the first
                    // offset in the sorted vector and ignore later duplicates.
                    break;
                }
                idx = (idx + 1) & mask;
            }
        }
        Some(Self { gen, collection, entries_begin, entries_end, mask, slots })
    }

    #[inline]
    fn get(&self, hash: u32) -> Option<u32> {
        let mut idx = mix32(hash) & self.mask;
        loop {
            let s = self.slots[idx];
            if s.offset == EMPTY_OFFSET {
                return None;
            }
            if s.hash == hash {
                return Some(s.offset);
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

unsafe fn rebuild_index(gen: u64, collection: usize, begin: usize, end: usize, hash: u32) -> Option<Option<u32>> {
    let (answer, prev) = {
        let _guard = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if LOAD_DEPTH.load(Ordering::Acquire) != 0 || LOAD_GEN.load(Ordering::Acquire) != gen {
            return None;
        }
        if let Some(e) = ACTIVE_INDEX.pin() {
            if e.gen == gen && e.collection == collection && e.entries_begin == begin && e.entries_end == end {
                return Some(e.get(hash));
            }
        }
        let cur_begin = *(collection.wrapping_add(COL_ENTRIES_BEGIN) as *const usize);
        let cur_end = *(collection.wrapping_add(COL_ENTRIES_END) as *const usize);
        if cur_begin != begin || cur_end != end || cur_begin == 0 || cur_end <= cur_begin {
            return None;
        }
        let count = (cur_end - cur_begin) / ENTRY_SIZE;
        if count < MIN_ENTRIES_TO_INDEX {
            return None;
        }
        let mut pairs = Vec::with_capacity(count);
        for i in 0..count {
            let entry = cur_begin + i * ENTRY_SIZE;
            let h = *(entry as *const u64);
            let off = *((entry + 8) as *const u32);
            pairs.push((h, off));
        }
        if LOAD_DEPTH.load(Ordering::Acquire) != 0 || LOAD_GEN.load(Ordering::Acquire) != gen {
            return None;
        }
        let built = Box::new(FlatLocIndex::build(gen, collection, cur_begin, cur_end, &pairs)?);
        let answer = built.get(hash);
        let prev = ACTIVE_INDEX.replace(Some(built));
        (answer, prev)
    };
    drop(prev);
    Some(answer)
}

#[inline]
unsafe fn fast_find(collection: usize, hash: u64) -> Option<usize> {
    if collection == 0 || hash > u64::from(u32::MAX) || LOAD_DEPTH.load(Ordering::Acquire) != 0 {
        return None;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let store = *(m.at(LOCALISATION) as *const usize);
    if store == 0 || *(store as *const usize) != collection {
        return None;
    }
    let begin = *(collection.wrapping_add(COL_ENTRIES_BEGIN) as *const usize);
    let end = *(collection.wrapping_add(COL_ENTRIES_END) as *const usize);
    if begin == 0 || end <= begin {
        return Some(0);
    }
    if (end - begin) / ENTRY_SIZE < MIN_ENTRIES_TO_INDEX {
        return None;
    }
    let gen = LOAD_GEN.load(Ordering::Acquire);
    let hash32 = hash as u32;
    let found = if let Some(idx) = ACTIVE_INDEX.pin() {
        if idx.gen == gen && idx.collection == collection && idx.entries_begin == begin && idx.entries_end == end {
            Some(idx.get(hash32))
        } else {
            None
        }
    } else {
        None
    };
    let offset = match found {
        Some(o) => o,
        None => rebuild_index(gen, collection, begin, end, hash32)?,
    };
    match offset {
        Some(offset) => {
            let arena = *(store.wrapping_add(STORE_ARENA) as *const usize);
            Some(arena.wrapping_add(offset as usize))
        }
        None => Some(0),
    }
}

replace_hook! {
    /// Preserves all volatile registers except `rax` across `0x16fb030`: vanilla
    /// `0x16fb030` is a leaf function that never touches `r9` or `xmm0..xmm5`, and
    /// MSVC LTCG keeps `r9d` (`file_idx`) live across `0x16fa927: call 0x16fb030`
    /// before tail-jumping to `0x16faae0` at `0x16fa944`.
    FIND_TEXT_HOOK(ctx) => {
        let collection = ctx.rcx;
        let hash = ctx.rdx as u64;
        let Some(fast) = (unsafe { fast_find(collection, hash) }) else {
            return Replace::Original;
        };
        if speed::checked(&SPEED_UP) {
            let game = unsafe { FIND_TEXT_HOOK.original::<FindTextFn>()(collection, hash) };
            speed::compared(&SPEED_UP, fast == game, || {
                format!("loc-lookup find_text col={collection:#x} hash={hash:#x}: fast={fast:#x} game={game:#x}")
            });
            ctx.rax = game;
            return Replace::Return;
        }
        ctx.rax = fast;
        Replace::Return
    }
}

/// Initializes a fresh MSVC `std::string` at `out` and copies `src[..len]`.
#[inline]
unsafe fn init_game_string(out: usize, src: *const u8, len: usize) -> usize {
    *(out as *mut usize) = 0;
    *(out as *mut u8) = 0;
    *(out.wrapping_add(0x10) as *mut usize) = 0;
    *(out.wrapping_add(0x18) as *mut usize) = 0xf;
    game_string::ASSIGN.get()(out, src, len);
    out
}

/// Scans `cstr` for its NUL terminator and whether it contains `'$'`.
#[inline]
unsafe fn scan_cstr_for_dollar(mut p: *const u8) -> (usize, bool) {
    let mut len = 0usize;
    let mut has_dollar = false;
    loop {
        let b = *p;
        if b == 0 {
            return (len, has_dollar);
        }
        if b == b'$' {
            has_dollar = true;
        }
        p = p.add(1);
        len += 1;
    }
}

#[called_by_game]
unsafe extern "C" fn lookup_string(out: usize, key: *const c_char, p3: usize, p4: u32) -> usize {
    if out == 0 || key.is_null() {
        return ORIGINAL_LOOKUP_STRING.get()(out, key, p3, p4);
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let store = *(m.at(LOCALISATION) as *const usize);
    if store == 0 {
        return ORIGINAL_LOOKUP_STRING.get()(out, key, p3, p4);
    }
    let collection = *(store as *const usize);
    let (hash, key_len) = hash_key_cstr(key as *const u8);
    let Some(found_ptr) = fast_find(collection, u64::from(hash)) else {
        return ORIGINAL_LOOKUP_STRING.get()(out, key, p3, p4);
    };
    let (src_ptr, src_len) = if found_ptr == 0 {
        (key as *const u8, key_len)
    } else {
        let (val_len, has_dollar) = scan_cstr_for_dollar(found_ptr as *const u8);
        if has_dollar {
            // Preserve native `$VAR$` substitution and 64 KiB truncation.
            return ORIGINAL_LOOKUP_STRING.get()(out, key, p3, p4);
        }
        (found_ptr as *const u8, val_len)
    };
    if speed::checked(&SPEED_UP) {
        let ret = ORIGINAL_LOOKUP_STRING.get()(out, key, p3, p4);
        let expected = std::slice::from_raw_parts(src_ptr, src_len);
        let actual = game_string::text(out as *const u8);
        speed::compared(&SPEED_UP, actual == expected, || {
            format!(
                "loc-lookup string key={:?}: fast={:?} game={:?}",
                String::from_utf8_lossy(std::slice::from_raw_parts(key as *const u8, key_len)),
                String::from_utf8_lossy(expected),
                String::from_utf8_lossy(actual),
            )
        });
        return ret;
    }
    init_game_string(out, src_ptr, src_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1_signed_matches_native_loop() {
        // ASCII and signed high-byte (`0xe9` => `-23i32 as u32 = 0xffff_ffe9`).
        let s = b"AB\xe9\0";
        let (h, len) = unsafe { hash_key_cstr(s.as_ptr()) };
        assert_eq!(len, 3);
        let mut exp = FNV_OFFSET;
        exp = exp.wrapping_mul(FNV_PRIME) ^ (b'A' as u32);
        exp = exp.wrapping_mul(FNV_PRIME) ^ (b'B' as u32);
        exp = exp.wrapping_mul(FNV_PRIME) ^ ((0xe9u8 as i8) as i32 as u32);
        assert_eq!(h, exp);
    }

    #[test]
    fn flat_index_keeps_first_entry_on_duplicate_hash_and_supports_hash_zero() {
        let pairs = [(0u64, 10u32), (0u64, 99u32), (42u64, 200u32), (42u64, 300u32), (0xffff_ffffu64, 0u32)];
        let idx = FlatLocIndex::build(1, 0x1000, 0x2000, 0x2050, &pairs).expect("index built");
        assert_eq!(idx.get(0), Some(10));
        assert_eq!(idx.get(42), Some(200));
        assert_eq!(idx.get(0xffff_ffff), Some(0));
        assert_eq!(idx.get(12345), None);
    }

    #[test]
    fn hash_key_and_dollar_scan_handle_empty_and_markers() {
        let (h, len) = unsafe { hash_key_cstr(c"".as_ptr().cast::<u8>()) };
        assert_eq!((h, len), (FNV_OFFSET, 0));

        assert_eq!(unsafe { scan_cstr_for_dollar(c"".as_ptr().cast::<u8>()) }, (0, false));
        assert_eq!(unsafe { scan_cstr_for_dollar(c"plain text".as_ptr().cast::<u8>()) }, (10, false));
        assert_eq!(unsafe { scan_cstr_for_dollar(c"cost $".as_ptr().cast::<u8>()) }, (6, true));
        assert_eq!(unsafe { scan_cstr_for_dollar(c"$WHO$ wins".as_ptr().cast::<u8>()) }, (10, true));
    }

    #[test]
    fn flat_index_rejects_out_of_range_hash_or_sentinel_offset_and_wraps_probes() {
        assert!(FlatLocIndex::build(1, 0x1000, 0x2000, 0x2010, &[(1u64 << 32, 0)]).is_none());
        assert!(FlatLocIndex::build(1, 0x1000, 0x2000, 0x2010, &[(42, EMPTY_OFFSET)]).is_none());

        // Fill 100 distinct hashes into the 128-slot minimum table to exercise
        // linear-probing collisions and wraparound across the mask boundary.
        let pairs: Vec<(u64, u32)> = (0..100u32).map(|i| (u64::from(i.wrapping_mul(0x9e37_79b1)), i * 7)).collect();
        let idx = FlatLocIndex::build(1, 0x1000, 0x2000, 0x2640, &pairs).expect("index built");
        for &(h, off) in &pairs {
            assert_eq!(idx.get(h as u32), Some(off));
        }
        assert_eq!(idx.get(0xdead_beef), None);
    }
}
