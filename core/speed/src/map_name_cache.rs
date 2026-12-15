//! Replaces the hot `std::unordered_map<std::string, T*>` lookups in `CMap`
//! (`0x8843b0` for `map + 0x590` regions and `0x885310` for `map + 0x650`
//! superregions) with a zero-TLS, lock-free immutable open-addressed hash table
//! snapshot built once per table generation.
//!
//! Large mods frequently evaluate `region = <name>` (`0xc55a60`) and
//! `superregion = <name>` (`0xc57ee0`) triggers across thousands of provinces
//! and countries. Without caching, each call has to run byte-by-byte 64-bit
//! FNV-1a and traverse `std::unordered_map` buckets (`0x1fd1a0`) millions of
//! times per session, even though these map tables are built once at startup
//! and only mutated on console reloads (`reloadregions`/`reloadareas`) or
//! Random New World generation/restoration.
//!
//! A lock-free global `AtomicPtr<ImmutableTable>` avoids MSVC dynamic-TLS
//! overhead (`LocalKey::with` on types with `Drop`) while keeping lookups safe
//! across concurrent AI/worker threads. Each snapshot uses 16-byte `Slot`
//! entries (4 per 64-byte cache line) backed by a packed contiguous byte arena
//! with no fixed key-length cap. Every native mutator of `map + 0x590` and
//! `map + 0x650` (`0x882490`, `0x884260`, `0x885720`, `0x8aead0`, `0x883ba0`,
//! `0x891a80`) is observed before and after execution to increment
//! `MAP_TABLE_GEN` and clear the published snapshots, preventing stale pointers
//! after in-place rebuilds where `(sentinel, count, buckets)` remain unchanged.
//!
//! Checked mode (`speed::checked`) compares every cached lookup result against
//! the game's original lookup function.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::sync::atomic::{fence, AtomicPtr, AtomicU64, Ordering};
use std::sync::Mutex;

const LOOKUP_590_FN: usize = 0x8843b0;
const LOOKUP_650_FN: usize = 0x885310;

/// Native mutators of `map + 0x590` (regions) and `map + 0x650` (superregions).
const LOAD_REGIONS_FN: usize = 0x882490;
const RELOAD_REGIONS_FN: usize = 0x884260;
const REGISTER_REGION_FN: usize = 0x885720;
const RNW_BUILD_REGIONS_FN: usize = 0x8aead0;
const LOAD_SUPERREGIONS_FN: usize = 0x883ba0;
const RNW_RESTORE_MAP_FN: usize = 0x891a80;

/// `CMap` offsets to the two `std::unordered_map<std::string, T*>` tables.
const MAP_TABLE_590: usize = 0x590;
const MAP_TABLE_650: usize = 0x650;

/// MSVC `std::unordered_map` header offsets (verified at `0x417116` and `0x1fd1ad`).
const UMAP_SENTINEL: usize = 0x08;
const UMAP_COUNT: usize = 0x10;
const UMAP_BUCKETS: usize = 0x18;

/// MSVC `std::_List_node<pair<const std::string, T*>>` offsets (verified at `0x417116` and `0x884426`).
const NODE_KEY_STR: usize = 0x10;
const NODE_VALUE: usize = 0x30;

const MAX_SNAPSHOT_ENTRIES: usize = 16_384;

type MapLookupFn = unsafe extern "C" fn(usize, usize) -> usize;

static ORIGINAL_LOOKUP_590: Function<MapLookupFn> = Function::new();
static ORIGINAL_LOOKUP_650: Function<MapLookupFn> = Function::new();

static SNAP_590: AtomicPtr<ImmutableTable> = AtomicPtr::new(std::ptr::null_mut());
static SNAP_650: AtomicPtr<ImmutableTable> = AtomicPtr::new(std::ptr::null_mut());

/// Monotonic generation bumped before and after any native mutator of
/// `map + 0x590` or `map + 0x650`.
static MAP_TABLE_GEN: AtomicU64 = AtomicU64::new(0);

/// Retains published snapshots for the process lifetime so lock-free readers
/// never race with deallocation (at most a few small snapshots per session).
#[expect(clippy::vec_box, reason = "each published snapshot needs a stable heap address for lock-free AtomicPtr readers across Vec reallocations")]
static RETAINED_SNAPSHOTS: Mutex<Vec<Box<ImmutableTable>>> = Mutex::new(Vec::new());

/// Compact 16-byte hash slot (4 slots per 64-byte cache line).
/// `hash_tag == 0` marks an empty slot; occupied slots always have `hash_tag != 0`.
#[derive(Clone, Copy)]
struct Slot {
    hash_tag: u16,
    len: u16,
    offset: u32,
    value: usize,
}
const _: () = assert!(std::mem::size_of::<Slot>() == 16);

impl Slot {
    const EMPTY: Self = Self { hash_tag: 0, len: 0, offset: 0, value: 0 };
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TableKey {
    world_gen: u64,
    map_gen: u64,
    table: usize,
    sentinel: usize,
    count: usize,
    buckets: usize,
}

struct ImmutableTable {
    key: TableKey,
    /// When `true`, this table shape could not be snapshotted (e.g. exceeded
    /// entry/size caps) and lookups must fall back to the game directly without
    /// re-entering `build_and_publish`.
    fallback: bool,
    mask: usize,
    arena: Box<[u8]>,
    slots: Box<[Slot]>,
}

impl ImmutableTable {
    fn from_entries(key: TableKey, arena: Vec<u8>, entries: &[(u32, u16, usize)]) -> Self {
        let cap = (entries.len().saturating_mul(4)).next_power_of_two().max(16);
        let mask = cap - 1;
        let mut slots = vec![Slot::EMPTY; cap].into_boxed_slice();
        for &(offset, len, value) in entries {
            let start = offset as usize;
            let k = &arena[start..start + usize::from(len)];
            let h = hash_bytes(k);
            let tag = hash_tag(h);
            let mut idx = (h as usize) & mask;
            loop {
                if slots[idx].hash_tag == 0 {
                    slots[idx] = Slot { hash_tag: tag, len, offset, value };
                    break;
                }
                idx = (idx + 1) & mask;
            }
        }
        Self { key, fallback: false, mask, arena: arena.into_boxed_slice(), slots }
    }

    fn fallback_sentinel(key: TableKey) -> Self {
        Self { key, fallback: true, mask: 0, arena: Box::new([]), slots: Box::new([]) }
    }

    #[inline]
    fn matches(&self, key: TableKey) -> bool {
        self.key == key
    }

    #[inline]
    fn get(&self, key: &[u8]) -> usize {
        let h = hash_bytes(key);
        let tag = hash_tag(h);
        let mut idx = (h as usize) & self.mask;
        loop {
            let slot = unsafe { *self.slots.get_unchecked(idx) };
            if slot.hash_tag == 0 {
                return 0;
            }
            if slot.hash_tag == tag && usize::from(slot.len) == key.len() {
                let start = slot.offset as usize;
                let stored = unsafe { self.arena.get_unchecked(start..start + key.len()) };
                if stored == key {
                    return slot.value;
                }
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

#[inline]
fn hash_tag(hash: u64) -> u16 {
    let t = (hash >> 48) as u16;
    if t == 0 {
        1
    } else {
        t
    }
}

/// Full-key 64-bit hash processing 8-byte chunks plus tail bytes so no byte in
/// the key is skipped.
#[inline]
fn hash_bytes(key: &[u8]) -> u64 {
    const K1: u64 = 0x9e37_79b9_7f4a_7c15;
    const K2: u64 = 0xbf58_476d_1ce4_e5b9;
    let mut h = (key.len() as u64).wrapping_mul(K1) ^ 0x517c_c1b7_2722_0a95;
    let mut rest = key;
    while rest.len() >= 8 {
        let word = u64::from_le_bytes([rest[0], rest[1], rest[2], rest[3], rest[4], rest[5], rest[6], rest[7]]);
        h = (h ^ word).wrapping_mul(K1);
        rest = &rest[8..];
    }
    if rest.len() >= 4 {
        let word = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as u64;
        h = (h ^ word).wrapping_mul(K1);
        rest = &rest[4..];
    }
    for &b in rest {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(K2);
    h ^= h >> 27;
    h
}

/// Reads the byte slice of an MSVC `std::string`.
#[inline]
unsafe fn std_string_bytes<'a>(str_ptr: usize) -> Option<&'a [u8]> {
    let len = unsafe { *((str_ptr + game_string::SIZE) as *const usize) };
    let cap = unsafe { *((str_ptr + game_string::CAPACITY) as *const usize) };
    if cap < len || len > usize::from(u16::MAX) {
        return None;
    }
    let data = if cap <= game_string::INLINE { str_ptr as *const u8 } else { unsafe { *(str_ptr as *const *const u8) } };
    if data.is_null() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(data, len) })
}

fn on_map_mutator(_call: &mut Call) {
    MAP_TABLE_GEN.fetch_add(1, Ordering::SeqCst);
    SNAP_590.store(std::ptr::null_mut(), Ordering::Release);
    SNAP_650.store(std::ptr::null_mut(), Ordering::Release);
}

#[cold]
#[expect(clippy::vec_box, reason = "each published snapshot needs a stable heap address for lock-free AtomicPtr readers across Vec reallocations")]
unsafe fn publish(snap_atomic: &AtomicPtr<ImmutableTable>, retained: &mut Vec<Box<ImmutableTable>>, table: ImmutableTable) -> *const ImmutableTable {
    let boxed = Box::new(table);
    let ptr: *mut ImmutableTable = (&raw const *boxed).cast_mut();
    retained.push(boxed);
    snap_atomic.store(ptr, Ordering::Release);
    ptr
}

#[inline]
unsafe fn read_live_key(table: usize) -> TableKey {
    TableKey {
        world_gen: super::world_generation(),
        map_gen: MAP_TABLE_GEN.load(Ordering::SeqCst),
        table,
        sentinel: unsafe { ((table + UMAP_SENTINEL) as *const usize).read_volatile() },
        count: unsafe { ((table + UMAP_COUNT) as *const usize).read_volatile() },
        buckets: unsafe { ((table + UMAP_BUCKETS) as *const usize).read_volatile() },
    }
}

#[cold]
unsafe fn build_and_publish(snap_atomic: &AtomicPtr<ImmutableTable>, key: TableKey) -> *const ImmutableTable {
    if key.sentinel == 0 || key.count == 0 {
        return std::ptr::null();
    }
    let Ok(mut retained) = RETAINED_SNAPSHOTS.lock() else {
        return std::ptr::null();
    };
    let existing = snap_atomic.load(Ordering::Acquire);
    if !existing.is_null() && unsafe { (&*existing).matches(key) } {
        return existing;
    }

    // Re-read header and generation before walking the list.
    if unsafe { read_live_key(key.table) } != key {
        return std::ptr::null();
    }

    if key.count > MAX_SNAPSHOT_ENTRIES {
        return unsafe { publish(snap_atomic, &mut retained, ImmutableTable::fallback_sentinel(key)) };
    }

    fence(Ordering::SeqCst);
    let mut arena = Vec::with_capacity(key.count.saturating_mul(24));
    let mut entries = Vec::with_capacity(key.count);
    let mut node = unsafe { (key.sentinel as *const usize).read_volatile() };
    let mut visited = 0usize;
    let mut uncacheable = false;
    while node != 0 && node != key.sentinel {
        if visited >= key.count {
            return std::ptr::null();
        }
        let Some(k) = (unsafe { std_string_bytes(node + NODE_KEY_STR) }) else {
            uncacheable = true;
            break;
        };
        let Ok(len) = u16::try_from(k.len()) else {
            uncacheable = true;
            break;
        };
        let Ok(offset) = u32::try_from(arena.len()) else {
            uncacheable = true;
            break;
        };
        let value = unsafe { *((node + NODE_VALUE) as *const usize) };
        arena.extend_from_slice(k);
        entries.push((offset, len, value));
        node = unsafe { (node as *const usize).read_volatile() };
        visited += 1;
    }
    fence(Ordering::SeqCst);

    // Re-check header and generation after traversal so we never publish a torn snapshot.
    if unsafe { read_live_key(key.table) } != key {
        return std::ptr::null();
    }

    if uncacheable {
        return unsafe { publish(snap_atomic, &mut retained, ImmutableTable::fallback_sentinel(key)) };
    }
    if visited != key.count {
        return std::ptr::null();
    }

    let snap = ImmutableTable::from_entries(key, arena, &entries);
    unsafe { publish(snap_atomic, &mut retained, snap) }
}

#[inline]
unsafe fn lookup_cached(map: usize, key_ptr: usize, table_offset: usize, snap_atomic: &AtomicPtr<ImmutableTable>, original: MapLookupFn) -> usize {
    if map == 0 || key_ptr == 0 {
        return unsafe { original(map, key_ptr) };
    }
    let Some(key_bytes) = (unsafe { std_string_bytes(key_ptr) }) else {
        return unsafe { original(map, key_ptr) };
    };
    let table = map + table_offset;
    let key = TableKey {
        world_gen: super::world_generation(),
        map_gen: MAP_TABLE_GEN.load(Ordering::Acquire),
        table,
        sentinel: unsafe { *((table + UMAP_SENTINEL) as *const usize) },
        count: unsafe { *((table + UMAP_COUNT) as *const usize) },
        buckets: unsafe { *((table + UMAP_BUCKETS) as *const usize) },
    };

    let mut snap_ptr = snap_atomic.load(Ordering::Acquire).cast_const();
    if snap_ptr.is_null() || !unsafe { (&*snap_ptr).matches(key) } {
        snap_ptr = unsafe { build_and_publish(snap_atomic, key) };
        if snap_ptr.is_null() {
            return unsafe { original(map, key_ptr) };
        }
    }
    let snap = unsafe { &*snap_ptr };
    if snap.fallback {
        return unsafe { original(map, key_ptr) };
    }

    let cached = snap.get(key_bytes);
    if speed::checked(&SPEED_UP) {
        let expected = unsafe { original(map, key_ptr) };
        speed::compared(&SPEED_UP, cached == expected, || {
            format!("map-name-cache (table +{table_offset:#x}): cached={cached:#x} != expected={expected:#x} for {:?}", String::from_utf8_lossy(key_bytes))
        });
        return expected;
    }
    cached
}

#[called_by_game]
unsafe extern "C" fn lookup_590_hook(map: usize, key_ptr: usize) -> usize {
    unsafe { lookup_cached(map, key_ptr, MAP_TABLE_590, &SNAP_590, ORIGINAL_LOOKUP_590.get()) }
}

#[called_by_game]
unsafe extern "C" fn lookup_650_hook(map: usize, key_ptr: usize) -> usize {
    unsafe { lookup_cached(map, key_ptr, MAP_TABLE_650, &SNAP_650, ORIGINAL_LOOKUP_650.get()) }
}

/// Checked: compares every cached map-name lookup against the game's original
/// `std::unordered_map` lookup.
pub const SPEED_UP: SpeedUp = SpeedUp::new("map-name-cache", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            LOOKUP_590_FN,
            "48 89 5c 24 08 57 48 83 ec 30 48 83 7a 18 10 48 8b d9 4c 8b c2 72 03 4c 8b",
            "map lookup in table +0x590 (regions)",
            lookup_590_hook as MapLookupFn,
            &ORIGINAL_LOOKUP_590,
        ),
        Point::keep(
            0x8843fc,
            "48 81 c1 90 05 00 00 48 8d 54 24 20 e8 93 8d 97 ff 48 8b 40 08 48 85 c0 75 07 48 8b 83 98 05 00 00 48 3b 83 98 05 00 00 74 0f 48 8b 40 30",
            "map +0x590 table find and node value load",
        )
        .uses(&[MAP_TABLE_590, MAP_TABLE_590 + UMAP_SENTINEL, NODE_VALUE]),
        Point::replace(
            LOOKUP_650_FN,
            "48 89 5c 24 08 57 48 83 ec 30 48 83 7a 18 10 48 8b d9 4c 8b c2 72 03 4c 8b",
            "map lookup in table +0x650 (superregions)",
            lookup_650_hook as MapLookupFn,
            &ORIGINAL_LOOKUP_650,
        ),
        Point::keep(
            0x88535c,
            "48 81 c1 50 06 00 00 48 8d 54 24 20 e8 33 7e 97 ff 48 8b 40 08 48 85 c0 75 07 48 8b 83 58 06 00 00 48 3b 83 58 06 00 00 74 0f 48 8b 40 30",
            "map +0x650 table find and node value load",
        )
        .uses(&[MAP_TABLE_650, MAP_TABLE_650 + UMAP_SENTINEL, NODE_VALUE]),
        Point::keep(
            0x1fd1ad,
            "4c 8b 71 30 49 8b f0 48 8b 41 08 4d 23 f1 49 c1 e6 04 48 8b fa 4c 03 71 18",
            "unordered_map header sentinel and buckets layout",
        )
        .uses(&[UMAP_SENTINEL, UMAP_BUCKETS]),
        Point::keep(
            0x417116,
            "48 83 79 10 00 48 8b f1 74 7e 48 8b 51 08 48 89 7c 24 40 48 8b 42 08 48 c7 00 00 00 00 00 48 8b 3a 48 85 ff 74 2b 48 89 5c 24 38 48 8b 1f 48 8d 4f 10 e8 13 e5 c7 ff",
            "unordered_map clear count, sentinel, and list node key offset",
        )
        .uses(&[UMAP_COUNT, UMAP_SENTINEL, NODE_KEY_STR]),
        Point::observe(
            LOAD_REGIONS_FN,
            "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57 48 8d ac 24 90 f3 ff ff",
            "map region table load invalidation",
            1,
            Some(on_map_mutator),
            Some(on_map_mutator),
        ),
        Point::observe(
            RELOAD_REGIONS_FN,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 40 48 8b f9 33",
            "map region reload invalidation",
            1,
            Some(on_map_mutator),
            Some(on_map_mutator),
        ),
        Point::observe(
            REGISTER_REGION_FN,
            "48 89 5c 24 08 48 89 54 24 10 57 48 83 ec 30 48 8b f9 48 8b da 48 81 c1",
            "map region registration invalidation",
            2,
            Some(on_map_mutator),
            Some(on_map_mutator),
        ),
        Point::observe(
            RNW_BUILD_REGIONS_FN,
            "4c 89 44 24 18 48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41 57 48 83",
            "RNW region table generation invalidation",
            3,
            Some(on_map_mutator),
            Some(on_map_mutator),
        ),
        Point::observe(
            LOAD_SUPERREGIONS_FN,
            "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57 48 8d ac 24 b0 f5 ff ff",
            "map superregion table load invalidation",
            1,
            Some(on_map_mutator),
            Some(on_map_mutator),
        ),
        Point::observe(
            RNW_RESTORE_MAP_FN,
            "48 89 5c 24 20 88 54 24 10 55 56 57 41 54 41 55 41 56 41 57 48 8b ec 48",
            "RNW map restore invalidation",
            2,
            Some(on_map_mutator),
            Some(on_map_mutator),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_key(count: usize) -> TableKey {
        TableKey { world_gen: 1, map_gen: 2, table: 0x1000, sentinel: 0x2000, count, buckets: 0x3000 }
    }

    fn build_test_table(pairs: &[(&[u8], usize)]) -> ImmutableTable {
        let mut arena = Vec::new();
        let mut entries = Vec::new();
        for &(k, v) in pairs {
            let off = u32::try_from(arena.len()).unwrap();
            let len = u16::try_from(k.len()).unwrap();
            arena.extend_from_slice(k);
            entries.push((off, len, v));
        }
        ImmutableTable::from_entries(sample_key(pairs.len()), arena, &entries)
    }

    #[test]
    fn immutable_table_handles_empty_short_long_and_missing_keys() {
        let long_key = vec![b'x'; 128];
        let table = build_test_table(&[
            (b"", 0x0101),
            (b"a", 0x0202),
            (b"ab", 0x0303),
            (b"abc", 0x0404),
            (b"north_east_africa_region", 0x1111),
            (b"north_west_africa_region", 0x2222),
            (&long_key, 0x3333),
        ]);
        assert_eq!(table.get(b""), 0x0101);
        assert_eq!(table.get(b"a"), 0x0202);
        assert_eq!(table.get(b"ab"), 0x0303);
        assert_eq!(table.get(b"abc"), 0x0404);
        assert_eq!(table.get(b"north_east_africa_region"), 0x1111);
        assert_eq!(table.get(b"north_west_africa_region"), 0x2222);
        assert_eq!(table.get(&long_key), 0x3333);
        assert_eq!(table.get(b"missing_region"), 0);
        // Full-key hash distinguishes middle-byte differences.
        assert_ne!(hash_bytes(b"north_east_africa_region"), hash_bytes(b"north_west_africa_region"));
    }

    #[test]
    fn immutable_table_matches_checks_every_field() {
        let k = sample_key(1);
        let table = build_test_table(&[(b"france_region", 0x100)]);
        assert!(table.matches(k));
        assert!(!table.matches(TableKey { world_gen: 9, ..k }));
        assert!(!table.matches(TableKey { map_gen: 9, ..k }));
        assert!(!table.matches(TableKey { table: 0x9999, ..k }));
        assert!(!table.matches(TableKey { sentinel: 0x9999, ..k }));
        assert!(!table.matches(TableKey { count: 2, ..k }));
        assert!(!table.matches(TableKey { buckets: 0x9999, ..k }));
    }

    #[test]
    fn fallback_sentinel_matches_without_lookup_table() {
        let k = sample_key(99_999);
        let fb = ImmutableTable::fallback_sentinel(k);
        assert!(fb.fallback);
        assert!(fb.matches(k));
        assert!(!fb.matches(TableKey { map_gen: 3, ..k }));
    }

    #[test]
    fn std_string_bytes_handles_sso_and_heap_boundary() {
        #[repr(C)]
        struct FakeStdString {
            buf: [u8; 16],
            len: usize,
            cap: usize,
        }
        // SSO string (cap == 15 == game_string::INLINE)
        let mut sso = FakeStdString { buf: [0; 16], len: 15, cap: game_string::INLINE };
        sso.buf[..15].copy_from_slice(b"123456789012345");
        let got = unsafe { std_string_bytes((&raw const sso) as usize) };
        assert_eq!(got, Some(&b"123456789012345"[..]));

        // Heap string (cap == 16 > game_string::INLINE)
        let backing = b"sixteen_byte_key";
        let mut heap = FakeStdString { buf: [0; 16], len: backing.len(), cap: game_string::INLINE + 1 };
        let ptr_bytes = (backing.as_ptr() as usize).to_le_bytes();
        heap.buf[..8].copy_from_slice(&ptr_bytes);
        let got = unsafe { std_string_bytes((&raw const heap) as usize) };
        assert_eq!(got, Some(&backing[..]));

        // Corrupted cap < len returns None.
        let bad = FakeStdString { buf: [0; 16], len: 20, cap: 15 };
        assert_eq!(unsafe { std_string_bytes((&raw const bad) as usize) }, None);
    }
}
