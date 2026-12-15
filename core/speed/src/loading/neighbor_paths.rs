//! Speed up `CalculateNeighborPaths` (`0xa41570`), called on map startup,
//! world resets (`0x74a260`), and save loads whenever canal states differ
//! (`0x78f250`).
//!
//! Vanilla `0xa41570` spends ~179 ms on an 1800/1820 canal transition due to
//! three separate traps:
//! 1. `0xa4191c..0xa419d6` scans the 5632x2048 (~11.5 M pixel) river and
//!    province grids in **column-major** order (`x` outer, `y` inner), striding
//!    5632 bytes per step and missing cache/TLB on nearly every pixel.
//! 2. `0xa41fe5..0xa4200b` resolves each neighbor entry pointer back to its
//!    province index by linearly scanning all ~4,942 static province entries
//!    (`O(E * P)` = ~62M iterations) instead of dividing `(ptr - base) / 0x230`.
//! 3. `0x74a260` and `0x78f250` recompute all ~25,000 neighbor edges across
//!    the whole map even though canal toggles only add or remove 2-6 canal
//!    edges and leave static map pixels and all other edges unchanged.
//!
//! This speed-up fixes all three with exact equivalence:
//! - Replaces `0xa4191c..0xa419d6` with a row-major scan (exact same counts
//!   and `static_entry+0x229 |= 0x10` bit writes).
//! - Replaces `0xa41fe5..0xa4200b` with O(1) pointer-difference division.
//! - Caches the exact 36-byte native output of every computed edge keyed by
//!   static map geometry pointers and `(from_id, to_id, crossing, type_class)`.
//!   When a subsequent call sees unchanged map geometry and every current edge
//!   in the cache (e.g., canal removals on reset or previously seen canal
//!   edges), it restores the cached edge outputs and rebuilds only changed
//!   province neighbor hash tables (`+0x180`) using the exact native formula.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::mid_hook;
use eu4_harmony_core_native::objects::application::functions::VECTOR_U32_DTOR;
use eu4_harmony_core_native::objects::campaign::globals::MAP as MAP_GLOBAL;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::collections::HashMap;
use std::sync::Mutex;

const CALC_NEIGHBOR_PATHS: usize = 0xa41570;

const PIXEL_LOOP_START: usize = 0xa4191c;
const PIXEL_LOOP_DONE: usize = 0xa419d6;

const TARGET_IDX_SCAN_START: usize = 0xa41fe5;
const TARGET_IDX_FOUND: usize = 0xa42010;
const TARGET_IDX_NOT_FOUND: usize = 0xa42023;

const RESIZE_I32_VEC: usize = 0x42d960;

const MAP_PROV_GRID: usize = 0x10;
const MAP_WIDTH: usize = 0x28;
const MAP_HEIGHT: usize = 0x2c;
const MAP_TERRAIN_GRID: usize = 0x278;
const MAP_RIVER_OBJ: usize = 0x2f8;
const RIVER_OBJ_PIXELS: usize = 0x28;
const MAP_STATIC_BEGIN: usize = 0x6c0;
const MAP_STATIC_END: usize = 0x6c8;
const MAP_PROV_GRID2: usize = 0x6d8;

const STATIC_ENTRY_STRIDE: usize = 0x230;
const STATIC_POS_XY: usize = 0x7c;
const STATIC_SHAPES_BEGIN: usize = 0x130;
const STATIC_ID: usize = 0x150;
const STATIC_EDGES_BEGIN: usize = 0x168;
const STATIC_EDGES_END: usize = 0x170;
const STATIC_HASH_VEC: usize = 0x180;
const STATIC_TRADE_WINDS: usize = 0x19c;
const STATIC_FLAGS0: usize = 0x228;
const STATIC_FLAGS1: usize = 0x229;

const EDGE_STRIDE: usize = 0x24;

type CalcNeighborPathsFn = unsafe extern "C" fn();
type ResizeI32VecFn = unsafe extern "C" fn(usize, usize);

static ORIGINAL_CALC: Function<CalcNeighborPathsFn> = Function::new();
static RESIZE_I32_VEC_FN: Function<ResizeI32VecFn> = Function::new();

/// Speeds up `CalculateNeighborPaths` (`0xa41570`) with row-major river pixel
/// scanning, O(1) neighbor target-index lookup, and exact edge-result caching.
pub const SPEED_UP: SpeedUp = SpeedUp::new("neighbor-paths", "loading", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            CALC_NEIGHBOR_PATHS,
            "40 55 53 56 57 41 54 41 55 41 56 41 57 48 81 ec e8 01 00 00 48 8d 6c 24 40",
            "CalculateNeighborPaths entry",
            calc_neighbor_paths as CalcNeighborPathsFn,
            &ORIGINAL_CALC,
        ),
        Point::mid_hook(
            PIXEL_LOOP_START,
            "45 33 c0 45 8b d0 41 8d 48 ff 45 85 ff 7e 7b",
            "row-major river pixel scan in CalculateNeighborPaths",
            &ROW_MAJOR_PIXEL_HOOK,
        ),
        Point::keep(PIXEL_LOOP_DONE, "49 83 fd 01 0f 8e f9 0b 00 00", "after river pixel scan in CalculateNeighborPaths"),
        Point::mid_hook(
            TARGET_IDX_SCAN_START,
            "45 85 c0 7e 26 66 0f 1f 44 00 00",
            "O(1) target province index calculation in CalculateNeighborPaths",
            &TARGET_IDX_O1_HOOK,
        ),
        Point::keep(TARGET_IDX_FOUND, "83 ff ff 74 0e 4d 85 db 74 09", "after target province index lookup"),
        Point::keep(TARGET_IDX_NOT_FOUND, "41 8b da 89 9d 40 01 00 00 ff c7", "target province index not found continuation"),
        Point::keep(RESIZE_I32_VEC, "48 89 74 24 20 57 48 83 ec 20 49 b8 ff ff ff ff ff ff ff 3f", "resize i32 vector").recorded(RESIZE_I32_VEC_FN.slot()),
        Point::keep(0xa41f8cusize, "4d 8d b5 30 01 00 00 49 8b ce e8 b5 e4 ff ff", "province shape spans at static+0x130").uses(&[STATIC_SHAPES_BEGIN]),
        Point::keep(0xa41ad4usize, "4c 8d 60 7c 4c 89 65 60 45 0f bf 3c 24", "province center xy at static+0x7c").uses(&[STATIC_POS_XY]),
        Point::keep(0xa3fab5usize, "41 8b 98 9c 01 00 00 8b cb", "province trade wind angle at static+0x19c").uses(&[STATIC_TRADE_WINDS]),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MapKey {
    map_ptr: usize,
    static_begin: usize,
    prov_count: usize,
    width: i32,
    height: i32,
    prov_grid: usize,
    prov_grid2: usize,
    river_pixels: usize,
    terrain_grid: usize,
    /// FNV-1a fingerprint over every province's position, flags0, trade wind
    /// angle, and province-shape span vector so startup's pre-shape call
    /// (whose `mid_xy` is `0xffffffff`) never collides with post-shape calls.
    geometry_hash: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct EdgeKey {
    from_id: i32,
    to_id: i32,
    crossing: i32,
    /// `0` and `2` are normalized together because `0xa41570` upgrades `0 -> 2`
    /// when a river pixel lies on the segment; other types (1, 3, 4, ...) stay fixed.
    type_class: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct EdgeOutput {
    cost1: i32,
    cost2: i32,
    mid_xy: u32,
    edge_type: i32,
    flag20: u8,
}

struct NeighborCache {
    key: MapKey,
    has_river: Vec<bool>,
    edges: HashMap<EdgeKey, EdgeOutput>,
    /// Last-built hash table signature per province (`(to_id, type_is_3)` list)
    /// so provinces whose edge set did not change skip hash-table teardown/rebuild.
    last_hash_sigs: Vec<Vec<(i32, bool)>>,
}

static CACHE: Mutex<Option<NeighborCache>> = Mutex::new(None);

#[inline]
fn canonical_type_class(edge_type: i32) -> i32 {
    if edge_type == 2 {
        0
    } else {
        edge_type
    }
}

unsafe fn read_map_key(map: usize) -> Option<MapKey> {
    if map == 0 {
        return None;
    }
    let static_begin = unsafe { *((map + MAP_STATIC_BEGIN) as *const usize) };
    let static_end = unsafe { *((map + MAP_STATIC_END) as *const usize) };
    if static_begin == 0 || static_end <= static_begin {
        return None;
    }
    let byte_len = static_end - static_begin;
    if !byte_len.is_multiple_of(STATIC_ENTRY_STRIDE) {
        return None;
    }
    let prov_count = byte_len / STATIC_ENTRY_STRIDE;
    let width = unsafe { *((map + MAP_WIDTH) as *const i32) };
    let height = unsafe { *((map + MAP_HEIGHT) as *const i32) };
    let prov_grid = unsafe { *((map + MAP_PROV_GRID) as *const usize) };
    let prov_grid2 = unsafe { *((map + MAP_PROV_GRID2) as *const usize) };
    let river_obj = unsafe { *((map + MAP_RIVER_OBJ) as *const usize) };
    let river_pixels = if river_obj != 0 { unsafe { *((river_obj + RIVER_OBJ_PIXELS) as *const usize) } } else { 0 };
    let terrain_grid = unsafe { *((map + MAP_TERRAIN_GRID) as *const usize) };
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for idx in 0..prov_count {
        let entry = static_begin + idx * STATIC_ENTRY_STRIDE;
        let pos_xy = unsafe { *((entry + STATIC_POS_XY) as *const u32) } as u64;
        let winds = unsafe { *((entry + STATIC_TRADE_WINDS) as *const u32) } as u64;
        // Mask `flags0` to bits 0x08 | 0x10 | 0x20 read by `0xa41570` / `0xa3fa70`;
        // bit 0x02 is dynamic player discovery (`0xa0b220`) and must not bust the cache.
        let flags0 = (unsafe { *((entry + STATIC_FLAGS0) as *const u8) } & 0x38) as u64;
        let sh_begin = unsafe { *((entry + STATIC_SHAPES_BEGIN) as *const usize) };
        let sh_end = unsafe { *((entry + STATIC_SHAPES_BEGIN + 8) as *const usize) };
        let sh_bytes = sh_end.saturating_sub(sh_begin);
        mix(pos_xy | (winds << 32));
        mix(flags0 | ((sh_bytes as u64) << 8));
        if sh_begin != 0 && sh_bytes > 0 {
            let slice = unsafe { std::slice::from_raw_parts(sh_begin as *const u8, sh_bytes) };
            let mut chunks = slice.chunks_exact(8);
            for chunk in &mut chunks {
                mix(u64::from_le_bytes(chunk.try_into().unwrap()));
            }
            let rem = chunks.remainder();
            if !rem.is_empty() {
                let mut tail = [0u8; 8];
                tail[..rem.len()].copy_from_slice(rem);
                mix(u64::from_le_bytes(tail));
            }
        }
    }
    Some(MapKey { map_ptr: map, static_begin, prov_count, width, height, prov_grid, prov_grid2, river_pixels, terrain_grid, geometry_hash: h })
}

/// Exact native neighbor hash table builder (`0xa42490..0xa425d0`).
fn build_neighbor_hash_table(edges_to_and_type: &[(i32, i32)]) -> Vec<i32> {
    let count = edges_to_and_type.len();
    let table_len = count * 3 + 1;
    let mut table = vec![0i32; table_len];
    let len_i32 = table_len as i32;
    for &(to_id, edge_type) in edges_to_and_type.iter().rev() {
        if edge_type == 3 {
            continue;
        }
        let mut slot = ((to_id.wrapping_mul(2)) as i64 % (len_i32 as i64)) as i32 as usize;
        while table[slot] != 0 {
            slot += 1;
            if slot >= table_len {
                slot = 0;
            }
        }
        table[slot] = to_id;
    }
    table
}

unsafe fn write_neighbor_hash_vec(entry: usize, table: &[i32]) {
    let vec_ptr = entry + STATIC_HASH_VEC;
    let m = eu4_harmony_core_native::hooked_memory();
    let _ = VECTOR_U32_DTOR.call(&m, [vec_ptr]);
    unsafe {
        *(vec_ptr as *mut usize) = 0;
        *((vec_ptr + 8) as *mut usize) = 0;
        *((vec_ptr + 16) as *mut usize) = 0;
    }
    unsafe { RESIZE_I32_VEC_FN.get()(vec_ptr, table.len()) };
    let data = unsafe { *(vec_ptr as *const *mut i32) };
    if !data.is_null() && !table.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(table.as_ptr(), data, table.len()) };
    }
}

unsafe fn try_apply_cache(key: MapKey) -> bool {
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = guard.as_mut() else {
        return false;
    };
    if cache.key != key {
        return false;
    }

    // First pass: verify every current edge across all provinces exists in cache.
    for idx in 1..key.prov_count {
        let entry = key.static_begin + idx * STATIC_ENTRY_STRIDE;
        let from_id = unsafe { *((entry + STATIC_ID) as *const i32) };
        let begin = unsafe { *((entry + STATIC_EDGES_BEGIN) as *const usize) };
        let end = unsafe { *((entry + STATIC_EDGES_END) as *const usize) };
        if end < begin || !(end - begin).is_multiple_of(EDGE_STRIDE) {
            return false;
        }
        let count = (end - begin) / EDGE_STRIDE;
        for e in 0..count {
            let ep = begin + e * EDGE_STRIDE;
            let to_id = unsafe { *(ep as *const i32) };
            let crossing = unsafe { *((ep + 8) as *const i32) };
            let edge_type = unsafe { *((ep + 0x1c) as *const i32) };
            let ek = EdgeKey { from_id, to_id, crossing, type_class: canonical_type_class(edge_type) };
            if !cache.edges.contains_key(&ek) {
                return false;
            }
        }
    }

    // Second pass: apply cached river flags, edge outputs, and rebuild changed hash tables.
    for idx in 0..key.prov_count {
        let entry = key.static_begin + idx * STATIC_ENTRY_STRIDE;
        if cache.has_river[idx] {
            unsafe {
                let p = (entry + STATIC_FLAGS1) as *mut u8;
                *p |= 0x10;
            }
        }
        if idx == 0 {
            continue;
        }
        let from_id = unsafe { *((entry + STATIC_ID) as *const i32) };
        let begin = unsafe { *((entry + STATIC_EDGES_BEGIN) as *const usize) };
        let end = unsafe { *((entry + STATIC_EDGES_END) as *const usize) };
        let count = (end - begin) / EDGE_STRIDE;
        let mut sig = Vec::with_capacity(count);
        let mut edges_for_hash = Vec::with_capacity(count);
        for e in 0..count {
            let ep = begin + e * EDGE_STRIDE;
            let to_id = unsafe { *(ep as *const i32) };
            let crossing = unsafe { *((ep + 8) as *const i32) };
            let edge_type = unsafe { *((ep + 0x1c) as *const i32) };
            let ek = EdgeKey { from_id, to_id, crossing, type_class: canonical_type_class(edge_type) };
            let out = cache.edges[&ek];
            unsafe {
                *((ep + 0x0c) as *mut i32) = out.cost1;
                *((ep + 0x10) as *mut i32) = out.cost2;
                *((ep + 0x14) as *mut u32) = out.mid_xy;
                *((ep + 0x1c) as *mut i32) = out.edge_type;
                *((ep + 0x20) as *mut u8) = out.flag20;
            }
            sig.push((to_id, out.edge_type == 3));
            edges_for_hash.push((to_id, out.edge_type));
        }
        let expected_hash_bytes = (count * 3 + 1) * std::mem::size_of::<i32>();
        let hash_begin = unsafe { *((entry + STATIC_HASH_VEC) as *const usize) };
        let hash_end = unsafe { *((entry + STATIC_HASH_VEC + 8) as *const usize) };
        let hash_intact = hash_begin != 0 && hash_end.checked_sub(hash_begin) == Some(expected_hash_bytes);
        if !hash_intact || cache.last_hash_sigs[idx] != sig {
            let table = build_neighbor_hash_table(&edges_for_hash);
            unsafe { write_neighbor_hash_vec(entry, &table) };
            cache.last_hash_sigs[idx] = sig;
        }
    }
    true
}

unsafe fn record_cache_after_native(key: MapKey) {
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut edges = match guard.take() {
        Some(prev) if prev.key == key => prev.edges,
        _ => HashMap::with_capacity(key.prov_count * 6),
    };
    let mut has_river = vec![false; key.prov_count];
    let mut last_hash_sigs = vec![Vec::new(); key.prov_count];

    for idx in 0..key.prov_count {
        let entry = key.static_begin + idx * STATIC_ENTRY_STRIDE;
        has_river[idx] = (unsafe { *((entry + STATIC_FLAGS1) as *const u8) } & 0x10) != 0;
        if idx == 0 {
            continue;
        }
        let from_id = unsafe { *((entry + STATIC_ID) as *const i32) };
        let begin = unsafe { *((entry + STATIC_EDGES_BEGIN) as *const usize) };
        let end = unsafe { *((entry + STATIC_EDGES_END) as *const usize) };
        if end < begin || !(end - begin).is_multiple_of(EDGE_STRIDE) {
            return;
        }
        let count = (end - begin) / EDGE_STRIDE;
        let mut sig = Vec::with_capacity(count);
        for e in 0..count {
            let ep = begin + e * EDGE_STRIDE;
            let to_id = unsafe { *(ep as *const i32) };
            let crossing = unsafe { *((ep + 8) as *const i32) };
            let cost1 = unsafe { *((ep + 0x0c) as *const i32) };
            let cost2 = unsafe { *((ep + 0x10) as *const i32) };
            let mid_xy = unsafe { *((ep + 0x14) as *const u32) };
            let edge_type = unsafe { *((ep + 0x1c) as *const i32) };
            let flag20 = unsafe { *((ep + 0x20) as *const u8) };
            let ek = EdgeKey { from_id, to_id, crossing, type_class: canonical_type_class(edge_type) };
            edges.insert(ek, EdgeOutput { cost1, cost2, mid_xy, edge_type, flag20 });
            sig.push((to_id, edge_type == 3));
        }
        last_hash_sigs[idx] = sig;
    }

    *guard = Some(NeighborCache { key, has_river, edges, last_hash_sigs });
}

#[derive(PartialEq, Eq)]
struct NeighborSnapshot {
    flags: Vec<u8>,
    edges: Vec<Vec<[u8; EDGE_STRIDE]>>,
    hashes: Vec<Vec<i32>>,
}

unsafe fn snapshot_state(key: MapKey) -> NeighborSnapshot {
    let mut flags = Vec::with_capacity(key.prov_count);
    let mut edges = Vec::with_capacity(key.prov_count);
    let mut hashes = Vec::with_capacity(key.prov_count);
    for idx in 0..key.prov_count {
        let entry = key.static_begin + idx * STATIC_ENTRY_STRIDE;
        flags.push(unsafe { *((entry + STATIC_FLAGS1) as *const u8) });
        let begin = unsafe { *((entry + STATIC_EDGES_BEGIN) as *const usize) };
        let end = unsafe { *((entry + STATIC_EDGES_END) as *const usize) };
        let count = end.saturating_sub(begin) / EDGE_STRIDE;
        let mut es = Vec::with_capacity(count);
        for e in 0..count {
            let mut raw = [0u8; EDGE_STRIDE];
            unsafe { std::ptr::copy_nonoverlapping((begin + e * EDGE_STRIDE) as *const u8, raw.as_mut_ptr(), EDGE_STRIDE) };
            es.push(raw);
        }
        edges.push(es);
        let h_begin = unsafe { *((entry + STATIC_HASH_VEC) as *const usize) };
        let h_end = unsafe { *((entry + STATIC_HASH_VEC + 8) as *const usize) };
        let h_len = h_end.saturating_sub(h_begin) / 4;
        let h_slice = if h_begin != 0 && h_len > 0 { unsafe { std::slice::from_raw_parts(h_begin as *const i32, h_len) }.to_vec() } else { Vec::new() };
        hashes.push(h_slice);
    }
    NeighborSnapshot { flags, edges, hashes }
}

unsafe fn restore_pre_call_state(key: MapKey, pre: &NeighborSnapshot) {
    for idx in 0..key.prov_count {
        let entry = key.static_begin + idx * STATIC_ENTRY_STRIDE;
        unsafe { *((entry + STATIC_FLAGS1) as *mut u8) = pre.flags[idx] };
        let begin = unsafe { *((entry + STATIC_EDGES_BEGIN) as *const usize) };
        let end = unsafe { *((entry + STATIC_EDGES_END) as *const usize) };
        let count = end.saturating_sub(begin) / EDGE_STRIDE;
        for (e, raw) in pre.edges[idx].iter().enumerate().take(count) {
            unsafe { std::ptr::copy_nonoverlapping(raw.as_ptr(), (begin + e * EDGE_STRIDE) as *mut u8, EDGE_STRIDE) };
        }
    }
}

#[called_by_game]
unsafe extern "C" fn calc_neighbor_paths() {
    let m = eu4_harmony_core_native::hooked_memory();
    let map = unsafe { *(m.at(MAP_GLOBAL) as *const usize) };
    let Some(key) = (unsafe { read_map_key(map) }) else {
        unsafe { ORIGINAL_CALC.get()() };
        return;
    };
    let check = speed::checked(&SPEED_UP);
    let pre = if check { Some(unsafe { snapshot_state(key) }) } else { None };
    let hit = eu4_harmony_core_base::guarded("neighbor paths cache", || unsafe { try_apply_cache(key) });
    if hit {
        if let Some(pre) = pre {
            let fast = unsafe { snapshot_state(key) };
            // Restore exact pre-call flags1 and raw edge bytes before calling native
            // `0xa41570`, because native ORs `flags1 |= 0x10`, upgrades `0 -> 2`, and
            // skips writing some fields on wasteland/reversed edges.
            unsafe { restore_pre_call_state(key, &pre) };
            unsafe { ORIGINAL_CALC.get()() };
            let game = unsafe { snapshot_state(key) };
            speed::compared(&SPEED_UP, fast == game, || {
                let mut detail = String::new();
                if fast.edges != game.edges {
                    'outer: for (p, (fe, ge)) in fast.edges.iter().zip(game.edges.iter()).enumerate() {
                        if fe != ge {
                            for (e, (fb, gb)) in fe.iter().zip(ge.iter()).enumerate() {
                                if fb != gb {
                                    let fi = |b: &[u8; EDGE_STRIDE], o: usize| i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
                                    detail = format!(
                                        " first_diff prov={p} edge={e}: to=({},{}) cross=({},{}) c1=({},{}) c2=({},{}) mid=({:#x},{:#x}) off18=({:#x},{:#x}) ty=({},{}) f20=({},{})",
                                        fi(fb, 0), fi(gb, 0), fi(fb, 8), fi(gb, 8), fi(fb, 12), fi(gb, 12),
                                        fi(fb, 16), fi(gb, 16), fi(fb, 20) as u32, fi(gb, 20) as u32,
                                        fi(fb, 24) as u32, fi(gb, 24) as u32, fi(fb, 28), fi(gb, 28), fb[32], gb[32]
                                    );
                                    break 'outer;
                                }
                            }
                        }
                    }
                }
                format!(
                    "neighbor paths cache mismatch: flags_eq={} edges_eq={} hashes_eq={}{detail}",
                    fast.flags == game.flags,
                    fast.edges == game.edges,
                    fast.hashes == game.hashes
                )
            });
            eu4_harmony_core_base::guarded("neighbor paths cache update", || unsafe { record_cache_after_native(key) });
        }
        return;
    }
    unsafe { ORIGINAL_CALC.get()() };
    eu4_harmony_core_base::guarded("neighbor paths cache record", || unsafe { record_cache_after_native(key) });
}

/// Row-major replacement for `0xa4191c..0xa419d6`: counts river pixels
/// (`river_grid[y * width + x] < 0xfe`) per land province (`flags0 & 8 != 0`)
/// and sets `flags1 |= 0x10` when count >= 5.
unsafe fn row_major_river_scan(map: usize, river_grid: *const u8, counts: *mut i32, prov_count: usize) {
    if map == 0 || river_grid.is_null() || counts.is_null() || prov_count == 0 {
        return;
    }
    let static_begin = unsafe { *((map + MAP_STATIC_BEGIN) as *const usize) };
    let prov_grid = unsafe { *((map + MAP_PROV_GRID) as *const *const i16) };
    let width = unsafe { *((map + MAP_WIDTH) as *const i32) };
    let height = unsafe { *((map + MAP_HEIGHT) as *const i32) };
    if static_begin == 0 || prov_grid.is_null() || width <= 0 || height <= 0 {
        return;
    }
    let w = width as usize;
    let h = height as usize;

    // Precompute a compact land-province bitmask so the inner loop never touches
    // the 560-byte static province structs on every river pixel.
    let mut is_land = vec![false; prov_count];
    for (idx, slot) in is_land.iter_mut().enumerate() {
        let flags0 = unsafe { *((static_begin + idx * STATIC_ENTRY_STRIDE + STATIC_FLAGS0) as *const u8) };
        *slot = (flags0 & 8) != 0;
    }

    for y in 0..h {
        let river_row = unsafe { std::slice::from_raw_parts(river_grid.add(y * w), w) };
        let prov_row = unsafe { std::slice::from_raw_parts(prov_grid.add(y * w), w) };
        for x in 0..w {
            if river_row[x] < 0xfe {
                let id = prov_row[x] as i32;
                if id >= 0 {
                    let uid = id as usize;
                    if uid < prov_count && is_land[uid] {
                        unsafe {
                            let c = counts.add(uid);
                            *c += 1;
                        }
                    }
                }
            }
        }
    }

    for idx in 0..prov_count {
        if unsafe { *counts.add(idx) } >= 5 {
            unsafe {
                let p = (static_begin + idx * STATIC_ENTRY_STRIDE + STATIC_FLAGS1) as *mut u8;
                *p |= 0x10;
            }
        }
    }
}

mid_hook! {
    ROW_MAJOR_PIXEL_HOOK(ctx) -> Done = PIXEL_LOOP_DONE => {
        // Registers at `0xa4191c`:
        // rdi = map, r14 = river_grid, r12 = counts, r13 = prov_count.
        unsafe { row_major_river_scan(ctx.rdi, ctx.r14 as *const u8, ctx.r12 as *mut i32, ctx.r13) };
        // `0xa41a64` reads `r8` expecting 0 from the skipped loop.
        ctx.r8 = 0;
        Exit::Done
    }
}

mid_hook! {
    TARGET_IDX_O1_HOOK(ctx) -> Found = TARGET_IDX_FOUND, NotFound = TARGET_IDX_NOT_FOUND => {
        // At `0xa41fe5`: r8d = prov_count, r9 = static_begin, [rbp+0x50] = target_entry_ptr.
        let count = ctx.r8d() as i32;
        if count <= 0 {
            return Exit::Found;
        }
        let target = unsafe { *(ctx.frame_addr(0x50) as *const usize) };
        let Some(diff) = target.checked_sub(ctx.r9) else {
            return Exit::NotFound;
        };
        if !diff.is_multiple_of(STATIC_ENTRY_STRIDE) {
            return Exit::NotFound;
        }
        let idx = diff / STATIC_ENTRY_STRIDE;
        if idx >= count as usize {
            return Exit::NotFound;
        }
        ctx.set_esi(idx as u32);
        Exit::Found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbor_hash_table_matches_native_reverse_linear_probing() {
        // 3 edges (one with type 3 excluded), table len = 3 * 3 + 1 = 10.
        let edges = [(5, 0), (10, 3), (15, 4)];
        let table = build_neighbor_hash_table(&edges);
        assert_eq!(table.len(), 10);
        // Reverse order: (15, 4) -> (15*2)%10 = 0; (10, 3) skipped; (5, 0) -> (5*2)%10 = 0 -> collides -> slot 1.
        assert_eq!(table[0], 15);
        assert_eq!(table[1], 5);
        assert_eq!(table.iter().filter(|&&v| v != 0).count(), 2);
    }
}
