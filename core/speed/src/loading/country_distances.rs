//! Speed up country distance table rebuilds (`0x2d0b30`) by precomputing
//! per-province capital separation (`0x9fabe0`), detecting adjacent/same-province
//! zero distances in O(|T| * deg) instead of O(|S| * |T|), and pruning planar
//! Euclidean searches with x-sorted wrapped squared distance
//! (docs/game/program/saves.md, "Country distance scratch space" and
//! "Distance inputs, arithmetic and shared writes").
//!
//! Vanilla `0x2d0b30(country, arg2)` re-evaluates `0x9fabe0(src_prov, src_cap, 1)`
//! inside the target-country loop (repeating it for every target country),
//! re-evaluates `0x9fabe0(dst_prov, dst_cap, 1)` inside the source-province loop
//! (repeating it for every source province), probes the target's adjacency hash
//! table for every `(src, dst)` pair, and calls `0x88a1a0` (square root + float
//! scaling) for every non-adjacent pair.
//!
//! For planar maps (`map+0x31 == 0`) with valid province IDs, this replacement:
//! 1. Assembles and deduplicates the source province list once, classifies each
//!    source province against the source capital once, marks source IDs in a
//!    generation-stamped scratch table, and sorts `src_near` / `src_far` by x.
//! 2. For each qualifying target country, deduplicates target provinces,
//!    classifies each target province against the target capital once, checks
//!    same-province / direct-adjacency zero hits by scanning each target
//!    province's own adjacency table once, and then finds the minimum wrapped
//!    squared distance via x-sorted two-sided pruning before running the exact
//!    `0x88a230` square-root rounding formula once per table.
//! 3. Writes both `(country, target)` and `(target, country)` through native
//!    `0x2d2120` in the original order.
//!
//! Spherical maps (`map+0x31 != 0`) and out-of-range province IDs fall back to
//! the game's original code so diagnostic logs and spherical math stay intact.
//! In `checked` mode the fast result for every target is compared against the
//! game's original rebuild table slot by slot.
use crate::pool::Work;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::{
    campaign::{
        functions::{IS_SEPARATED, SUBJECT_TYPE},
        globals::MAP,
    },
    Country, CountryManager, Map, Province, World,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const REBUILD: usize = 0x2d0b30;
const PRE_REBUILD: usize = 0x2d0a00;
const STORE_BOTH: usize = 0x2d2120;
const RESIZE_U16_VEC: usize = 0x4167d0;
const RECALC_PREP_COUNTRY: usize = 0x329230;
const RECALC_LOOP_START: usize = 0x776200;
const RECALC_LOOP_END: usize = 0x776228;
const DAILY_BEFORE_LOOP_CALL: usize = 0x75b1db;
const DAILY_BEFORE_LOOP_NEXT: usize = 0x75b1e0;
const DAILY_BEFORE_LOOP_TARGET: usize = 0xdb2370;
const DAILY_BATCH_THRESHOLD: usize = 16;

const STATIC_PROV_STRIDE: usize = 0x230;
const DEFAULT_DISTANCE: u16 = 64000;

type Rebuild = unsafe extern "C" fn(usize, u8);
type PreRebuild = unsafe extern "C" fn(usize);
type StoreBoth = unsafe extern "C" fn(usize, u64, u16, u16);
type IsSeparated = unsafe extern "C" fn(usize, usize, u8) -> u8;
type ResizeU16Vec = unsafe extern "C" fn(usize, usize);
type SubjectType = unsafe extern "C" fn(usize) -> usize;
type WorldCountryCount = unsafe extern "C" fn(usize) -> i32;
type RecalcPrepCountry = unsafe extern "C" fn(usize);
type DailyBeforeLoopFn = unsafe extern "C" fn(usize);

static ORIGINAL_REBUILD: Function<Rebuild> = Function::new();
static PRE_REBUILD_FN: Function<PreRebuild> = Function::new();
static STORE_BOTH_FN: Function<StoreBoth> = Function::new();
static RESIZE_U16_VEC_FN: Function<ResizeU16Vec> = Function::new();
static RECALC_PREP_FN: Function<RecalcPrepCountry> = Function::new();
static DAILY_BEFORE_LOOP_FN: Function<DailyBeforeLoopFn> = Function::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("country-distances", "loading", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            REBUILD,
            "88 54 24 10 48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41 57",
            "rebuild country distance tables",
            rebuild_distances as Rebuild,
            &ORIGINAL_REBUILD,
        ),
        Point::mid_hook(
            RECALC_LOOP_START,
            "48 8b 87 e8 1c 00 00 48 8b 0c d8 e8 20 30 bb ff",
            "batch country distance rebuild loop in Recalculating cached data",
            &RECALC_DISTANCES_LOOP_HOOK,
        ),
        Point::keep(RECALC_LOOP_END, "48 8d 8f d0 15 00 00 e8 6c f3 f8 ff", "Recalculating cached data continues after country distances"),
        Point::keep(RECALC_PREP_COUNTRY, "48 89 5c 24 08 57 b8 a0 70 00 00 e8 b0 a5 70 01 48 2b e0", "country pre-distance recalc helper")
            .recorded(RECALC_PREP_FN.slot()),
        Point::mid_hook(DAILY_BEFORE_LOOP_CALL, "e8 90 71 65 00", "batch dirty country distances before daily countries loop", &DAILY_BATCH_DISTANCES_HOOK),
        Point::keep(DAILY_BEFORE_LOOP_NEXT, "90 ba 01 00 00 00 48 8b 8c 24 a0 00 00 00", "daily countries phase continues before loop"),
        Point::keep(DAILY_BEFORE_LOOP_TARGET, "40 53 48 83 ec 20 83 79 28 00 48 8b d9 0f 8e 82 00 00 00", "daily countries pre-loop helper")
            .recorded(DAILY_BEFORE_LOOP_FN.slot()),
        Point::keep(PRE_REBUILD, "40 53 56 57 41 56 41 57 48 83 ec 20 48 8b 81 38 23 00 00", "country distance pre-rebuild").recorded(PRE_REBUILD_FN.slot()),
        Point::keep(STORE_BOTH, "48 89 5c 24 08 48 89 6c 24 18 48 89 74 24 20 48 89 54 24 10", "store both country distance minima")
            .recorded(STORE_BOTH_FN.slot()),
        Point::keep(RESIZE_U16_VEC, "40 53 48 83 ec 20 4c 8b 51 08 48 8b d9 4c 8b 01", "resize u16 distance table").recorded(RESIZE_U16_VEC_FN.slot()),
        Point::keep(0x2d0d22usize, "48 8b 41 08 48 85 c0 0f 84 19 04 00 00 48 8b 40 40", "country distance subject type check"),
    ]
}

#[derive(Clone, Copy, Debug)]
struct ProvCoord {
    x: i16,
    y: i16,
}

#[derive(Default)]
struct Scratch {
    gen: u32,
    /// Per-province generation marker for source membership:
    /// `src_mark[id] == gen` -> source province, `src_near_mark[id] == gen` -> near source province.
    src_mark: Vec<u32>,
    src_near_mark: Vec<u32>,
    /// Per-province generation marker for target deduplication.
    dst_gen: u32,
    dst_mark: Vec<u32>,
    src_ids: Vec<i32>,
    src_near: Vec<ProvCoord>,
    src_far: Vec<ProvCoord>,
    dst_near: Vec<ProvCoord>,
    dst_far: Vec<ProvCoord>,
    checked_results: Vec<(usize, u16, u16)>,
}

impl Scratch {
    fn ensure_provinces(&mut self, count: usize) {
        if self.src_mark.len() < count {
            self.src_mark.resize(count, 0);
            self.src_near_mark.resize(count, 0);
            self.dst_mark.resize(count, 0);
        }
    }

    fn next_src_gen(&mut self) -> u32 {
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.src_mark.fill(0);
            self.src_near_mark.fill(0);
            self.gen = 1;
        }
        self.gen
    }

    fn next_dst_gen(&mut self) -> u32 {
        self.dst_gen = self.dst_gen.wrapping_add(1);
        if self.dst_gen == 0 {
            self.dst_mark.fill(0);
            self.dst_gen = 1;
        }
        self.dst_gen
    }
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

#[inline]
unsafe fn read_usize(addr: usize) -> usize {
    (addr as *const usize).read()
}

#[inline]
unsafe fn read_i32(addr: usize) -> i32 {
    (addr as *const i32).read()
}

#[inline]
unsafe fn read_i16(addr: usize) -> i16 {
    (addr as *const i16).read()
}

#[inline]
unsafe fn read_u8(addr: usize) -> u8 {
    (addr as *const u8).read()
}

#[inline]
fn wrapped_dx(x1: i16, x2: i16, map_w: i32, half_w: i32) -> i32 {
    let raw = x1.wrapping_sub(x2);
    let abs = raw.wrapping_abs();
    if (abs as i32) > half_w {
        (map_w as i16).wrapping_sub(abs) as i32
    } else {
        raw as i32
    }
}

#[cfg(test)]
#[inline]
fn wrapped_sq_dist(a: ProvCoord, b: ProvCoord, map_w: i32, half_w: i32) -> i32 {
    let dx = wrapped_dx(a.x, b.x, map_w, half_w);
    let dy = a.y.wrapping_sub(b.y) as i32;
    dx * dx + dy * dy
}

/// Exact match of `0x88a230` (planar mode 0) followed by `/ 1000` and narrowing
/// to `u16` in `0x2d0b30`.
#[inline]
fn sq_dist_to_u16(sq: i32) -> u16 {
    let d = (sq as f64).sqrt();
    let scaled = ((d as f32) * 1000.0_f32 + 0.5_f32) as i32;
    (scaled / 1000) as u16
}

/// Updates `best_sq` against all coordinates in `sorted_src` (sorted ascending
/// by `x`) using wrapped two-sided x-pruning around `target.x`.
#[inline]
fn min_sq_against_sorted(target: ProvCoord, sorted_src: &[ProvCoord], map_w: i32, half_w: i32, best_sq: &mut i32) {
    let n = sorted_src.len();
    if n == 0 || *best_sq == 0 {
        return;
    }
    let split = sorted_src.partition_point(|p| p.x < target.x);
    let mut visited = 0usize;

    // Walk right from `split`, wrapping around `n -> 0`.
    let mut r = split;
    while visited < n {
        if r == n {
            r = 0;
        }
        let p = sorted_src[r];
        let dx = wrapped_dx(p.x, target.x, map_w, half_w);
        let dx2 = dx * dx;
        if dx2 >= *best_sq {
            break;
        }
        let dy = p.y.wrapping_sub(target.y) as i32;
        let sq = dx2 + dy * dy;
        if sq < *best_sq {
            *best_sq = sq;
            if sq == 0 {
                return;
            }
        }
        r += 1;
        visited += 1;
    }

    // Walk left from `split - 1`, wrapping around `0 -> n - 1`.
    let mut l = split;
    while visited < n {
        l = if l == 0 { n - 1 } else { l - 1 };
        let p = sorted_src[l];
        let dx = wrapped_dx(p.x, target.x, map_w, half_w);
        let dx2 = dx * dx;
        if dx2 >= *best_sq {
            break;
        }
        let dy = p.y.wrapping_sub(target.y) as i32;
        let sq = dx2 + dy * dy;
        if sq < *best_sq {
            *best_sq = sq;
            if sq == 0 {
                return;
            }
        }
        visited += 1;
    }
}

/// Pushes valid province IDs from a `std::vector<i32>` at `vec_addr`.
/// Returns `false` if any ID is out of range `[0, num_provs)`.
#[inline]
unsafe fn collect_std_vec_i32(vec_addr: usize, num_provs: usize, mark: &mut [u32], gen: u32, out: &mut Vec<i32>) -> bool {
    let begin = read_usize(vec_addr);
    let end = read_usize(vec_addr + 8);
    if begin == end {
        return true;
    }
    let slice = std::slice::from_raw_parts(begin as *const i32, (end - begin) / 4);
    for &id in slice {
        let idx = id as u32 as usize;
        if idx >= num_provs {
            return false;
        }
        if mark[idx] != gen {
            mark[idx] = gen;
            out.push(id);
        }
    }
    true
}

/// Pushes valid province IDs from a Paradox array `(ptr at +0x00, count at +0x0c)`.
#[inline]
unsafe fn collect_pdx_array_i32(ptr: usize, count: i32, num_provs: usize, mark: &mut [u32], gen: u32, out: &mut Vec<i32>) -> bool {
    if count <= 0 || ptr == 0 {
        return true;
    }
    let slice = std::slice::from_raw_parts(ptr as *const i32, count as usize);
    for &id in slice {
        let idx = id as u32 as usize;
        if idx >= num_provs {
            return false;
        }
        if mark[idx] != gen {
            mark[idx] = gen;
            out.push(id);
        }
    }
    true
}

/// Checks if province `q` (runtime object `runtime_q`) is the same as or
/// directly adjacent to any marked source province (`src_mark` / `src_near_mark`).
/// Returns `(adj_near, adj_any)`.
#[inline]
unsafe fn check_target_adjacency(q_id: i32, runtime_q: usize, src_mark: &[u32], src_near_mark: &[u32], src_gen: u32) -> (bool, bool) {
    let q_idx = q_id as u32 as usize;
    let mut adj_near = src_near_mark[q_idx] == src_gen;
    let mut adj_any = src_mark[q_idx] == src_gen;
    if adj_near {
        return (true, true);
    }
    let Some(static_q) = Province::from_addr(runtime_q).and_then(|p| p.geometry_raw()) else {
        return (adj_near, adj_any);
    };
    let adj_begin = read_usize(static_q.addr() + 0x180);
    let adj_end = read_usize(static_q.addr() + 0x188);
    if adj_begin != 0 && adj_end > adj_begin {
        let table = std::slice::from_raw_parts(adj_begin as *const i32, (adj_end - adj_begin) / 4);
        for &nbr in table {
            if nbr == 0 {
                continue;
            }
            let n_idx = nbr as u32 as usize;
            if n_idx < src_mark.len() && src_mark[n_idx] == src_gen {
                adj_any = true;
                if src_near_mark[n_idx] == src_gen {
                    adj_near = true;
                    break;
                }
            }
        }
    }
    (adj_near, adj_any)
}

#[inline]
unsafe fn static_prov_coord(static_provs: usize, id: i32) -> ProvCoord {
    let entry = static_provs + (id as i16 as i32 as u32 as usize) * STATIC_PROV_STRIDE;
    ProvCoord { x: read_i16(entry + 0x7c), y: read_i16(entry + 0x7e) }
}

/// Computes `(min_near, min_any)` for every target country in `1..country_count`
/// (skipping `country`). Returns `false` if we must fall back to native code
/// (spherical map or out-of-range province ID).
///
/// When `record_only` is `true`, results are pushed into `scratch.checked_results`
/// without mutating game tables; when `false`, results are written directly via
/// native `0x2d2120`.
unsafe fn compute_distances(country_addr: usize, record_only: bool, scratch: &mut Scratch) -> bool {
    let m = eu4_harmony_core_native::hooked_memory();
    let is_separated: IsSeparated = unsafe { std::mem::transmute(m.at(IS_SEPARATED.rva())) };
    let Some(world) = World::current_raw(&m) else {
        return false;
    };
    let Some(map) = Map::from_addr(read_usize(m.at(MAP))) else {
        return false;
    };
    let Some(country_db) = CountryManager::current_raw(&m) else {
        return false;
    };
    let Some(country) = Country::from_addr(country_addr) else {
        return false;
    };
    let subject_type_fn: SubjectType = std::mem::transmute(m.at(SUBJECT_TYPE.rva()));
    if read_u8(map.addr() + 0x31) != 0 {
        return false;
    }

    let map_w = map.grid_width_raw();
    let half_w = map_w / 2;
    let static_provs = read_usize(map.addr() + 0x6c0);
    let Some((runtime_begin, num_provs)) = map.provinces().raw_bounds() else {
        return false;
    };
    if static_provs == 0 || num_provs == 0 {
        return false;
    }

    let Some((countries_by_tag, countries_by_tag_len)) = country_db.list_and_count_raw() else {
        static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        eu4_harmony_core_base::broken_invariant(&REPORTED, "country-distances: unexpected country table; falling back to game");
        return false;
    };
    let country_by_idx = |idx: i16| -> Option<Country> {
        if idx < 0 {
            return None;
        }
        let u = idx as usize;
        if u >= countries_by_tag_len {
            return None;
        }
        Country::from_addr(read_usize(countries_by_tag + u * 8))
    };
    let self_tag = country.tag_raw();
    let self_idx = self_tag.index();
    let Some(self_entry) = country_by_idx(self_idx) else {
        return false;
    };
    let self_capital = self_entry.capital_raw().map_or(0, |p| p.addr());

    scratch.ensure_provinces(num_provs);
    scratch.src_ids.clear();
    scratch.src_near.clear();
    scratch.src_far.clear();
    if record_only {
        scratch.checked_results.clear();
    }

    // 1. Assemble and deduplicate source province IDs.
    let src_gen = scratch.next_src_gen();
    if !collect_std_vec_i32(country_addr + 0x2338, num_provs, &mut scratch.src_mark, src_gen, &mut scratch.src_ids) {
        return false;
    }
    let self_extra = read_usize(country_addr + 0x9a78);
    if self_extra != 0
        && !collect_pdx_array_i32(read_usize(self_extra + 0x30), read_i32(self_extra + 0x3c), num_provs, &mut scratch.src_mark, src_gen, &mut scratch.src_ids)
    {
        return false;
    }
    let subj_begin = read_usize(country_addr + 0x1a18);
    let subj_end = read_usize(country_addr + 0x1a20);
    if subj_begin != 0 && subj_end > subj_begin {
        let subjects = std::slice::from_raw_parts(subj_begin as *const u64, (subj_end - subj_begin) / 8);
        for &tag in subjects {
            let sub_idx = (tag >> 32) as i16;
            let Some(sub) = country_by_idx(sub_idx) else {
                return false;
            };
            let st = subject_type_fn(sub.addr());
            if st != 0 && read_u8(st + 0x151) != 0 {
                if !collect_pdx_array_i32(sub.owned_raw(), sub.owned_count_raw(), num_provs, &mut scratch.src_mark, src_gen, &mut scratch.src_ids) {
                    return false;
                }
                let sub_extra = read_usize(sub.addr() + 0x9a78);
                if sub_extra != 0
                    && !collect_pdx_array_i32(
                        read_usize(sub_extra + 0x30),
                        read_i32(sub_extra + 0x3c),
                        num_provs,
                        &mut scratch.src_mark,
                        src_gen,
                        &mut scratch.src_ids,
                    )
                {
                    return false;
                }
            }
        }
    }

    // 2. Classify each source province once and build x-sorted coordinate arrays.
    for &p_id in &scratch.src_ids {
        let p_idx = p_id as u32 as usize;
        let runtime_p = runtime_begin + p_idx * Province::SIZE;
        let separated = self_capital != 0 && is_separated(runtime_p, self_capital, 1) != 0;
        let coord = static_prov_coord(static_provs, p_id);
        if !separated {
            scratch.src_near_mark[p_idx] = src_gen;
            scratch.src_near.push(coord);
        } else {
            scratch.src_far.push(coord);
        }
    }
    scratch.src_near.sort_unstable_by_key(|p| p.x);
    scratch.src_far.sort_unstable_by_key(|p| p.x);

    // 3. Walk world countries from index 1.
    let world_countries_begin = world.all_countries_begin_raw();
    let world_countries_end = world.all_countries_end_raw();
    let total_countries = (world_countries_end.saturating_sub(world_countries_begin)) / 8;

    let mut dst_ids_buf: Vec<i32> = Vec::new();
    for ci in 1..total_countries {
        let Some(target) = Country::from_addr(read_usize(world_countries_begin + ci * 8)) else {
            return false;
        };
        let target_tag = target.tag_raw();
        let target_idx = target_tag.index();
        if target_idx == self_idx {
            continue;
        }

        let (mut min_near, mut min_any) = (DEFAULT_DISTANCE, DEFAULT_DISTANCE);
        let Some(target_entry) = country_by_idx(target_idx) else {
            return false;
        };
        let qualifies = !scratch.src_ids.is_empty() && (target_entry.owned_count_raw() != 0 || target_entry.tag_raw().kind() == 7);

        if qualifies {
            dst_ids_buf.clear();
            let dst_gen = scratch.next_dst_gen();
            if !collect_std_vec_i32(target_entry.addr() + 0x2338, num_provs, &mut scratch.dst_mark, dst_gen, &mut dst_ids_buf) {
                return false;
            }
            let target_extra = read_usize(target_entry.addr() + 0x9a78);
            if target_extra != 0
                && !collect_pdx_array_i32(
                    read_usize(target_extra + 0x30),
                    read_i32(target_extra + 0x3c),
                    num_provs,
                    &mut scratch.dst_mark,
                    dst_gen,
                    &mut dst_ids_buf,
                )
            {
                return false;
            }
            let t_subj_begin = read_usize(target_entry.addr() + 0x1a18);
            let t_subj_end = read_usize(target_entry.addr() + 0x1a20);
            if t_subj_begin != 0 && t_subj_begin < t_subj_end {
                let t_subjects = std::slice::from_raw_parts(t_subj_begin as *const u64, (t_subj_end - t_subj_begin) / 8);
                for &tag in t_subjects {
                    let sub_idx = (tag >> 32) as i16;
                    let Some(sub) = country_by_idx(sub_idx) else {
                        return false;
                    };
                    let st = subject_type_fn(sub.addr());
                    if st != 0
                        && read_u8(st + 0x151) != 0
                        && !collect_pdx_array_i32(sub.owned_raw(), sub.owned_count_raw(), num_provs, &mut scratch.dst_mark, dst_gen, &mut dst_ids_buf)
                    {
                        return false;
                    }
                }
            }

            if !dst_ids_buf.is_empty() {
                let target_capital = target_entry.capital_raw().map_or(0, |p| p.addr());
                scratch.dst_near.clear();
                scratch.dst_far.clear();

                let mut best_near_sq = i32::MAX;
                let mut best_any_sq = i32::MAX;

                for &q_id in &dst_ids_buf {
                    let q_idx = q_id as u32 as usize;
                    let runtime_q = runtime_begin + q_idx * Province::SIZE;
                    let sep_q = target_capital != 0 && is_separated(runtime_q, target_capital, 1) != 0;

                    let (adj_near, adj_any) = check_target_adjacency(q_id, runtime_q, &scratch.src_mark, &scratch.src_near_mark, src_gen);
                    if adj_any {
                        best_any_sq = 0;
                    }
                    if !sep_q && adj_near {
                        best_near_sq = 0;
                        best_any_sq = 0;
                        break;
                    }

                    let coord = static_prov_coord(static_provs, q_id);
                    if !sep_q {
                        scratch.dst_near.push(coord);
                    } else {
                        scratch.dst_far.push(coord);
                    }
                }

                if best_near_sq != 0 && !scratch.src_near.is_empty() && !scratch.dst_near.is_empty() {
                    for &q in &scratch.dst_near {
                        min_sq_against_sorted(q, &scratch.src_near, map_w, half_w, &mut best_near_sq);
                        if best_near_sq == 0 {
                            break;
                        }
                    }
                    if best_near_sq < best_any_sq {
                        best_any_sq = best_near_sq;
                    }
                }

                if best_any_sq != 0 {
                    if !scratch.src_far.is_empty() {
                        for &q in &scratch.dst_near {
                            min_sq_against_sorted(q, &scratch.src_far, map_w, half_w, &mut best_any_sq);
                            if best_any_sq == 0 {
                                break;
                            }
                        }
                    }
                    if best_any_sq != 0 && !scratch.dst_far.is_empty() {
                        if !scratch.src_near.is_empty() {
                            for &q in &scratch.dst_far {
                                min_sq_against_sorted(q, &scratch.src_near, map_w, half_w, &mut best_any_sq);
                                if best_any_sq == 0 {
                                    break;
                                }
                            }
                        }
                        if best_any_sq != 0 && !scratch.src_far.is_empty() {
                            for &q in &scratch.dst_far {
                                min_sq_against_sorted(q, &scratch.src_far, map_w, half_w, &mut best_any_sq);
                                if best_any_sq == 0 {
                                    break;
                                }
                            }
                        }
                    }
                }

                if best_near_sq != i32::MAX {
                    min_near = sq_dist_to_u16(best_near_sq).min(DEFAULT_DISTANCE);
                }
                if best_any_sq != i32::MAX {
                    min_any = sq_dist_to_u16(best_any_sq).min(DEFAULT_DISTANCE);
                }
                if min_near < min_any {
                    min_any = min_near;
                }
            }
        }

        if record_only {
            scratch.checked_results.push((target_idx as u16 as usize, min_near, min_any));
        } else {
            STORE_BOTH_FN.get()(country_addr, target_tag.0, min_near, min_any);
            STORE_BOTH_FN.get()(target.addr(), self_tag.0, min_near, min_any);
        }
    }

    true
}

#[called_by_game]
unsafe extern "C" fn rebuild_distances(country: usize, arg2: u8) {
    let m = eu4_harmony_core_native::hooked_memory();
    let Some(world) = World::current_raw(&m) else {
        return;
    };
    if world.clearing_raw() {
        return;
    }

    if speed::checked(&SPEED_UP) {
        // Run the game's original rebuild first so `PRE_REBUILD_FN` (`0x2d0a00`)
        // refreshes `country + 0x2338` before our fast path reads it, then
        // compare every target country's two distance slots against the result.
        ORIGINAL_REBUILD.get()(country, arg2);
        SCRATCH.with(|cell| {
            let Ok(mut s) = cell.try_borrow_mut() else {
                return;
            };
            if !compute_distances(country, true, &mut s) {
                return;
            }
            let near_buf = read_usize(country + 0x2398) as *const u16;
            let any_buf = read_usize(country + 0x23b0) as *const u16;
            let mut mismatch: Option<(usize, u16, u16, u16, u16)> = None;
            for &(t_idx, exp_near, exp_any) in &s.checked_results {
                let got_near = *near_buf.add(t_idx);
                let got_any = *any_buf.add(t_idx);
                if got_near != exp_near || got_any != exp_any {
                    mismatch = Some((t_idx, exp_near, got_near, exp_any, got_any));
                    break;
                }
            }
            speed::compared(&SPEED_UP, mismatch.is_none(), || {
                let (t_idx, en, gn, ea, ga) = mismatch.unwrap();
                format!("country {country:#x} vs target {t_idx}: fast=({en},{ea}) game=({gn},{ga})")
            });
        });
        return;
    }

    if country == 0 {
        ORIGINAL_REBUILD.get()(country, arg2);
        return;
    }
    // Native pre-checks (`0x2d0b98..0x2d0c35`).
    if read_usize(world.addr() + 0x74c8) == 0 && read_u8(world.addr() + 0x2521) == 0 {
        PRE_REBUILD_FN.get()(country);
    }
    *(country as *mut u8).add(0x2888) = 0;

    let world_vtable = read_usize(world.addr());
    let get_country_count: WorldCountryCount = std::mem::transmute(read_usize(world_vtable + 0x40));
    if read_usize(country + 0x23a0).saturating_sub(read_usize(country + 0x2398)) < 2 {
        let count = get_country_count(world.addr()) as usize;
        RESIZE_U16_VEC_FN.get()(country + 0x2398, count);
    }
    if read_usize(country + 0x23b8).saturating_sub(read_usize(country + 0x23b0)) < 2 {
        let count = get_country_count(world.addr()) as usize;
        RESIZE_U16_VEC_FN.get()(country + 0x23b0, count);
    }

    let ok = SCRATCH.with(|cell| {
        let Ok(mut s) = cell.try_borrow_mut() else {
            log_once!("country-distances: reentrant SCRATCH borrow in rebuild_distances; falling back to game");
            return false;
        };
        compute_distances(country, false, &mut s)
    });
    if !ok {
        log_once!("country-distances: fast rebuild declined for country {country:#x}; falling back to game");
        ORIGINAL_REBUILD.get()(country, arg2);
    }
}

/// Pre-extracted, immutable per-country geometry for whole-world batch
/// distance rebuilds. Built once on the main thread so worker threads never
/// touch game memory or invoke native functions.
struct BatchCountry {
    ptr: usize,
    tag_idx: i16,
    dst_qualifies: bool,
    src_all_ids: Vec<u32>,
    src_near_ids: Vec<u32>,
    src_near: Vec<ProvCoord>,
    src_far: Vec<ProvCoord>,
    dst_near: Vec<ProvCoord>,
    dst_far: Vec<ProvCoord>,
    /// Deduplicated `{q} U neighbors(q)` for target provinces `q` with `!sep_q`.
    dst_near_touch: Vec<u32>,
    /// Deduplicated `{q} U neighbors(q)` for target provinces `q` with `sep_q`.
    dst_far_touch: Vec<u32>,
}

/// Computes `(min_near, min_any)` between pre-extracted `src` and `dst`, using
/// `src_mark`/`src_near_mark` stamped with `gen` for `src`.
#[inline]
fn pair_distance(src: &BatchCountry, dst: &BatchCountry, src_mark: &[u32], src_near_mark: &[u32], gen: u32, map_w: i32, half_w: i32) -> (u16, u16) {
    if src.src_all_ids.is_empty() || !dst.dst_qualifies || (dst.dst_near.is_empty() && dst.dst_far.is_empty()) {
        return (DEFAULT_DISTANCE, DEFAULT_DISTANCE);
    }

    let mut best_near_sq = i32::MAX;
    let mut best_any_sq = i32::MAX;

    for &p in &dst.dst_near_touch {
        let idx = p as usize;
        if src_near_mark[idx] == gen {
            return (0, 0);
        }
        if src_mark[idx] == gen {
            best_any_sq = 0;
        }
    }
    if best_any_sq != 0 {
        for &p in &dst.dst_far_touch {
            if src_mark[p as usize] == gen {
                best_any_sq = 0;
                break;
            }
        }
    }

    if !src.src_near.is_empty() && !dst.dst_near.is_empty() {
        for &q in &dst.dst_near {
            min_sq_against_sorted(q, &src.src_near, map_w, half_w, &mut best_near_sq);
            if best_near_sq == 0 {
                break;
            }
        }
        if best_near_sq < best_any_sq {
            best_any_sq = best_near_sq;
        }
    }

    if best_any_sq != 0 {
        if !src.src_far.is_empty() {
            for &q in &dst.dst_near {
                min_sq_against_sorted(q, &src.src_far, map_w, half_w, &mut best_any_sq);
                if best_any_sq == 0 {
                    break;
                }
            }
        }
        if best_any_sq != 0 && !dst.dst_far.is_empty() {
            if !src.src_near.is_empty() {
                for &q in &dst.dst_far {
                    min_sq_against_sorted(q, &src.src_near, map_w, half_w, &mut best_any_sq);
                    if best_any_sq == 0 {
                        break;
                    }
                }
            }
            if best_any_sq != 0 && !src.src_far.is_empty() {
                for &q in &dst.dst_far {
                    min_sq_against_sorted(q, &src.src_far, map_w, half_w, &mut best_any_sq);
                    if best_any_sq == 0 {
                        break;
                    }
                }
            }
        }
    }

    let mut min_near = if best_near_sq != i32::MAX { sq_dist_to_u16(best_near_sq).min(DEFAULT_DISTANCE) } else { DEFAULT_DISTANCE };
    let mut min_any = if best_any_sq != i32::MAX { sq_dist_to_u16(best_any_sq).min(DEFAULT_DISTANCE) } else { DEFAULT_DISTANCE };
    if min_near < min_any {
        min_any = min_near;
    }
    // Keep `min_near` capped consistently even if `best_near_sq == i32::MAX`.
    if min_near > DEFAULT_DISTANCE {
        min_near = DEFAULT_DISTANCE;
    }
    (min_near, min_any)
}

unsafe fn push_touch_with_neighbors(q_id: i32, runtime_q: usize, num_provs: usize, touch_mark: &mut [u32], touch_gen: u32, out: &mut Vec<u32>) {
    let q_idx = q_id as u32 as usize;
    if q_idx < num_provs && touch_mark[q_idx] != touch_gen {
        touch_mark[q_idx] = touch_gen;
        out.push(q_idx as u32);
    }
    let Some(static_q) = Province::from_addr(runtime_q).and_then(|p| p.geometry_raw()) else {
        return;
    };
    let adj_begin = read_usize(static_q.addr() + 0x180);
    let adj_end = read_usize(static_q.addr() + 0x188);
    if adj_begin != 0 && adj_end > adj_begin {
        let table = std::slice::from_raw_parts(adj_begin as *const i32, (adj_end - adj_begin) / 4);
        for &nbr in table {
            if nbr == 0 {
                continue;
            }
            let n_idx = nbr as u32 as usize;
            if n_idx < num_provs && touch_mark[n_idx] != touch_gen {
                touch_mark[n_idx] = touch_gen;
                out.push(n_idx as u32);
            }
        }
    }
}

struct BatchWork {
    countries: Vec<BatchCountry>,
    /// Ordered list of world country indices being rebuilt (`k = 0..active_order.len()`).
    active_order: Vec<usize>,
    /// `last_rank[ci] = Some(k)` where `k` is the last position of `ci` in `active_order`.
    last_rank: Vec<Option<usize>>,
    num_provs: usize,
    map_w: i32,
    half_w: i32,
    next: AtomicUsize,
    abandoned: AtomicBool,
    /// Disjoint per-task output: `results[k]` holds `(dst_ci, min_near, min_any)`
    /// for all `dst_ci` whose final writer is `active_order[k]`.
    results: Vec<std::sync::Mutex<Vec<(usize, u16, u16)>>>,
}

impl BatchWork {
    fn work_inner(&self, respect_abandoned: bool) {
        let mut src_mark = vec![0u32; self.num_provs];
        let mut src_near_mark = vec![0u32; self.num_provs];
        let mut gen: u32 = 0;

        loop {
            if respect_abandoned && self.abandoned.load(Ordering::Acquire) {
                return;
            }
            let k = self.next.fetch_add(1, Ordering::Relaxed);
            if k >= self.active_order.len() {
                return;
            }
            let src_ci = self.active_order[k];
            // Only the last occurrence of `src_ci` in `active_order` is authoritative.
            if self.last_rank[src_ci] != Some(k) {
                continue;
            }
            let src = &self.countries[src_ci];

            gen = gen.wrapping_add(1);
            if gen == 0 {
                src_mark.fill(0);
                src_near_mark.fill(0);
                gen = 1;
            }
            for &id in &src.src_all_ids {
                src_mark[id as usize] = gen;
            }
            for &id in &src.src_near_ids {
                src_near_mark[id as usize] = gen;
            }

            let mut row = Vec::new();
            for dst_ci in 1..self.countries.len() {
                let dst = &self.countries[dst_ci];
                if dst.tag_idx == src.tag_idx {
                    continue;
                }
                // `src_ci == 0` is never visited as a target (`dst_ci` starts at 1), so
                // `(0, dst_ci)` is never overwritten by later `dst_ci`. For `src_ci >= 1`,
                // `src_ci` is the final writer iff `dst_ci` is not rebuilt after `k`.
                if src_ci != 0 {
                    if let Some(dst_rank) = self.last_rank[dst_ci] {
                        if dst_rank > k {
                            continue;
                        }
                    }
                }
                let (min_near, min_any) = pair_distance(src, dst, &src_mark, &src_near_mark, gen, self.map_w, self.half_w);
                row.push((dst_ci, min_near, min_any));
            }
            *self.results[k].lock().unwrap_or_else(|e| e.into_inner()) = row;
        }
    }
}

impl Work for BatchWork {
    fn work(&self, _on_worker: bool) {
        self.work_inner(true);
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Release);
    }
}

/// Pre-extracts geometry for all world countries and runs the exact final-writer
/// distance rebuild for `active_order` across the loading worker pool.
/// When `apply_writes` is `true`, resizes tables and writes both symmetric slots;
/// when `false`, returns the computed pairs for `checked` verification.
unsafe fn run_batch_rebuild(world_addr: usize, active_order: &[usize], run_pre_rebuild: bool, apply_writes: bool) -> Option<Vec<(usize, usize, u16, u16)>> {
    let m = eu4_harmony_core_native::hooked_memory();
    let is_separated: IsSeparated = std::mem::transmute(m.at(IS_SEPARATED.rva()));
    let world = World::from_addr(world_addr)?;
    let map = Map::from_addr(read_usize(m.at(MAP)))?;
    let country_db = CountryManager::current_raw(&m)?;
    let subject_type_fn: SubjectType = std::mem::transmute(m.at(SUBJECT_TYPE.rva()));
    if world.clearing_raw() || read_u8(map.addr() + 0x31) != 0 {
        return None;
    }

    let map_w = map.grid_width_raw();
    let half_w = map_w / 2;
    let static_provs = read_usize(map.addr() + 0x6c0);
    let (runtime_begin, num_provs) = map.provinces().raw_bounds()?;
    if static_provs == 0 || num_provs == 0 {
        return None;
    }

    let (countries_by_tag, countries_by_tag_len) = country_db.list_and_count_raw()?;
    let country_by_idx = |idx: i16| -> Option<Country> {
        if idx < 0 {
            return None;
        }
        let u = idx as usize;
        if u >= countries_by_tag_len {
            return None;
        }
        Country::from_addr(read_usize(countries_by_tag + u * 8))
    };

    let world_countries_begin = world.all_countries_begin_raw();
    let world_countries_end = world.all_countries_end_raw();
    let total_countries = world_countries_end.saturating_sub(world_countries_begin) / 8;
    if total_countries == 0 {
        return Some(Vec::new());
    }

    // Run native pre-rebuild (`0x2d0a00`) for active countries before reading
    // any `+0x2338` border-province vectors. Dirty flags (`+0x2888`) are cleared
    // only after extraction succeeds and distance tables are written so any
    // early bailout leaves them intact for native fallback.
    if apply_writes && run_pre_rebuild && read_usize(world.addr() + 0x74c8) == 0 && read_u8(world.addr() + 0x2521) == 0 {
        for &ci in active_order {
            let c = read_usize(world_countries_begin + ci * 8);
            if c == 0 {
                return None;
            }
            PRE_REBUILD_FN.get()(c);
        }
    }

    // Pre-extract every country once on the main thread.
    let mut batch_countries = Vec::with_capacity(total_countries);
    let mut mark = vec![0u32; num_provs];
    let mut touch_mark = vec![0u32; num_provs];
    let mut gen: u32 = 0;
    let mut touch_gen: u32 = 0;
    let mut tmp_ids: Vec<i32> = Vec::new();
    let mut tmp_dst_ids: Vec<i32> = Vec::new();

    for ci in 0..total_countries {
        let c = Country::from_addr(read_usize(world_countries_begin + ci * 8))?;
        let ptr = c.addr();
        let tag_idx = c.tag_raw().index();
        let entry = country_by_idx(tag_idx)?;
        let capital = entry.capital_raw().map_or(0, |p| p.addr());
        let dst_qualifies = entry.owned_count_raw() != 0 || entry.tag_raw().kind() == 7;

        // Collect source IDs (`entry+0x2338`, `entry+0x9a78`, subjects' `+0x1338` and `+0x9a78`)
        // and simultaneously track whether any subject contributed `+0x9a78` (extra) provinces.
        tmp_ids.clear();
        gen = gen.wrapping_add(1);
        if gen == 0 {
            mark.fill(0);
            gen = 1;
        }
        if !collect_std_vec_i32(entry.addr() + 0x2338, num_provs, &mut mark, gen, &mut tmp_ids) {
            return None;
        }
        let self_extra = read_usize(entry.addr() + 0x9a78);
        if self_extra != 0 && !collect_pdx_array_i32(read_usize(self_extra + 0x30), read_i32(self_extra + 0x3c), num_provs, &mut mark, gen, &mut tmp_ids) {
            return None;
        }
        let mut has_sub_extra = false;
        let subj_begin = read_usize(entry.addr() + 0x1a18);
        let subj_end = read_usize(entry.addr() + 0x1a20);
        if subj_begin != 0 && subj_end > subj_begin {
            let subjects = std::slice::from_raw_parts(subj_begin as *const u64, (subj_end - subj_begin) / 8);
            for &stag in subjects {
                let sub_idx = (stag >> 32) as i16;
                let sub = country_by_idx(sub_idx)?;
                let st = subject_type_fn(sub.addr());
                if st != 0 && read_u8(st + 0x151) != 0 {
                    if !collect_pdx_array_i32(sub.owned_raw(), sub.owned_count_raw(), num_provs, &mut mark, gen, &mut tmp_ids) {
                        return None;
                    }
                    let sub_extra = read_usize(sub.addr() + 0x9a78);
                    if sub_extra != 0 && read_i32(sub_extra + 0x3c) > 0 {
                        let before = tmp_ids.len();
                        if !collect_pdx_array_i32(read_usize(sub_extra + 0x30), read_i32(sub_extra + 0x3c), num_provs, &mut mark, gen, &mut tmp_ids) {
                            return None;
                        }
                        if tmp_ids.len() != before {
                            has_sub_extra = true;
                        }
                    }
                }
            }
        }

        let mut src_all_ids = Vec::with_capacity(tmp_ids.len());
        let mut src_near_ids = Vec::new();
        let mut src_near = Vec::new();
        let mut src_far = Vec::new();

        // When no subject contributed `+0x9a78` provinces (nearly every country),
        // `dst_ids` is identical to `src_ids` so we classify `is_separated` once.
        let mut dst_near = Vec::new();
        let mut dst_far = Vec::new();
        let mut dst_near_touch = Vec::new();
        let mut dst_far_touch = Vec::new();

        if !has_sub_extra {
            touch_gen = touch_gen.wrapping_add(1);
            if touch_gen == 0 {
                touch_mark.fill(0);
                touch_gen = 1;
            }
            let near_touch_gen = touch_gen;
            touch_gen = touch_gen.wrapping_add(1);
            if touch_gen == 0 {
                touch_mark.fill(0);
                touch_gen = 1;
            }
            let far_touch_gen = touch_gen;

            for &p_id in &tmp_ids {
                let p_idx = p_id as u32 as usize;
                let runtime_p = runtime_begin + p_idx * Province::SIZE;
                let separated = capital != 0 && is_separated(runtime_p, capital, 1) != 0;
                let coord = static_prov_coord(static_provs, p_id);
                src_all_ids.push(p_idx as u32);
                if !separated {
                    src_near_ids.push(p_idx as u32);
                    src_near.push(coord);
                    if dst_qualifies {
                        dst_near.push(coord);
                        push_touch_with_neighbors(p_id, runtime_p, num_provs, &mut touch_mark, near_touch_gen, &mut dst_near_touch);
                    }
                } else {
                    src_far.push(coord);
                    if dst_qualifies {
                        dst_far.push(coord);
                        push_touch_with_neighbors(p_id, runtime_p, num_provs, &mut touch_mark, far_touch_gen, &mut dst_far_touch);
                    }
                }
            }
        } else {
            for &p_id in &tmp_ids {
                let p_idx = p_id as u32 as usize;
                let runtime_p = runtime_begin + p_idx * Province::SIZE;
                let separated = capital != 0 && is_separated(runtime_p, capital, 1) != 0;
                let coord = static_prov_coord(static_provs, p_id);
                src_all_ids.push(p_idx as u32);
                if !separated {
                    src_near_ids.push(p_idx as u32);
                    src_near.push(coord);
                } else {
                    src_far.push(coord);
                }
            }
            if dst_qualifies {
                tmp_dst_ids.clear();
                gen = gen.wrapping_add(1);
                if gen == 0 {
                    mark.fill(0);
                    gen = 1;
                }
                if !collect_std_vec_i32(entry.addr() + 0x2338, num_provs, &mut mark, gen, &mut tmp_dst_ids) {
                    return None;
                }
                if self_extra != 0
                    && !collect_pdx_array_i32(read_usize(self_extra + 0x30), read_i32(self_extra + 0x3c), num_provs, &mut mark, gen, &mut tmp_dst_ids)
                {
                    return None;
                }
                if subj_begin != 0 && subj_end > subj_begin {
                    let subjects = std::slice::from_raw_parts(subj_begin as *const u64, (subj_end - subj_begin) / 8);
                    for &stag in subjects {
                        let sub_idx = (stag >> 32) as i16;
                        let sub = country_by_idx(sub_idx)?;
                        let st = subject_type_fn(sub.addr());
                        if st != 0
                            && read_u8(st + 0x151) != 0
                            && !collect_pdx_array_i32(sub.owned_raw(), sub.owned_count_raw(), num_provs, &mut mark, gen, &mut tmp_dst_ids)
                        {
                            return None;
                        }
                    }
                }
                touch_gen = touch_gen.wrapping_add(1);
                if touch_gen == 0 {
                    touch_mark.fill(0);
                    touch_gen = 1;
                }
                let near_touch_gen = touch_gen;
                touch_gen = touch_gen.wrapping_add(1);
                if touch_gen == 0 {
                    touch_mark.fill(0);
                    touch_gen = 1;
                }
                let far_touch_gen = touch_gen;
                for &q_id in &tmp_dst_ids {
                    let q_idx = q_id as u32 as usize;
                    let runtime_q = runtime_begin + q_idx * Province::SIZE;
                    let sep_q = capital != 0 && is_separated(runtime_q, capital, 1) != 0;
                    let coord = static_prov_coord(static_provs, q_id);
                    if !sep_q {
                        dst_near.push(coord);
                        push_touch_with_neighbors(q_id, runtime_q, num_provs, &mut touch_mark, near_touch_gen, &mut dst_near_touch);
                    } else {
                        dst_far.push(coord);
                        push_touch_with_neighbors(q_id, runtime_q, num_provs, &mut touch_mark, far_touch_gen, &mut dst_far_touch);
                    }
                }
            }
        }

        src_near.sort_unstable_by_key(|p| p.x);
        src_far.sort_unstable_by_key(|p| p.x);

        batch_countries.push(BatchCountry {
            ptr,
            tag_idx,
            dst_qualifies,
            src_all_ids,
            src_near_ids,
            src_near,
            src_far,
            dst_near,
            dst_far,
            dst_near_touch,
            dst_far_touch,
        });
    }

    let mut last_rank = vec![None; total_countries];
    for (k, &ci) in active_order.iter().enumerate() {
        last_rank[ci] = Some(k);
    }

    let results = (0..active_order.len()).map(|_| std::sync::Mutex::new(Vec::new())).collect();
    let work = Arc::new(BatchWork {
        countries: batch_countries,
        active_order: active_order.to_vec(),
        last_rank,
        num_provs,
        map_w,
        half_w,
        next: AtomicUsize::new(0),
        abandoned: AtomicBool::new(false),
        results,
    });

    if super::pool().run_draining(work.clone(), Duration::from_secs(30), "country-distances: batch worker pool timed out").is_none() {
        // Pool busy/broken fallback: finish remaining rows on the calling thread
        // without clearing `abandoned` so any late worker still exits promptly.
        work.work_inner(false);
    }

    if !apply_writes {
        let mut flat = Vec::new();
        for (k, &src_ci) in work.active_order.iter().enumerate() {
            let row = work.results[k].lock().unwrap_or_else(|e| e.into_inner());
            for &(dst_ci, mn, ma) in row.iter() {
                flat.push((src_ci, dst_ci, mn, ma));
            }
        }
        return Some(flat);
    }

    // Ensure every country's two distance vectors are allocated before writing.
    let world_vtable = read_usize(world.addr());
    let get_country_count: WorldCountryCount = std::mem::transmute(read_usize(world_vtable + 0x40));
    let mut cached_count: Option<usize> = None;
    for c in &work.countries {
        let ptr = c.ptr;
        if read_usize(ptr + 0x23a0).saturating_sub(read_usize(ptr + 0x2398)) < 2 {
            let count = *cached_count.get_or_insert_with(|| get_country_count(world.addr()) as usize);
            RESIZE_U16_VEC_FN.get()(ptr + 0x2398, count);
        }
        if read_usize(ptr + 0x23b8).saturating_sub(read_usize(ptr + 0x23b0)) < 2 {
            let count = *cached_count.get_or_insert_with(|| get_country_count(world.addr()) as usize);
            RESIZE_U16_VEC_FN.get()(ptr + 0x23b0, count);
        }
    }

    // Write every final-writer pair into both symmetric country tables.
    for (k, &src_ci) in work.active_order.iter().enumerate() {
        let src = &work.countries[src_ci];
        let src_near_buf = read_usize(src.ptr + 0x2398) as *mut u16;
        let src_any_buf = read_usize(src.ptr + 0x23b0) as *mut u16;
        let src_slot = src.tag_idx as u16 as usize;
        let row = work.results[k].lock().unwrap_or_else(|e| e.into_inner());
        for &(dst_ci, min_near, min_any) in row.iter() {
            let dst = &work.countries[dst_ci];
            let dst_slot = dst.tag_idx as u16 as usize;
            *src_near_buf.add(dst_slot) = min_near;
            *src_any_buf.add(dst_slot) = min_any;
            let dst_near_buf = read_usize(dst.ptr + 0x2398) as *mut u16;
            let dst_any_buf = read_usize(dst.ptr + 0x23b0) as *mut u16;
            *dst_near_buf.add(src_slot) = min_near;
            *dst_any_buf.add(src_slot) = min_any;
        }
    }

    // Clear dirty flags only once every country's distances have been written.
    for &ci in active_order {
        let c = work.countries[ci].ptr;
        ((c + 0x2888) as *mut u8).write(0);
    }

    Some(Vec::new())
}

/// Replaces `0x776200..0x776228` in `0x7760b0`: runs `0x329230` for every
/// country and then executes a single parallel batch distance rebuild instead
/// of calling `0x2d0b30` serially per country.
unsafe fn batch_recalc_distances_loop(world_addr: usize, count: usize) {
    let Some(world) = World::from_addr(world_addr) else {
        return;
    };
    let begin = world.all_countries_begin_raw();
    for i in 0..count {
        let c = read_usize(begin + i * 8);
        RECALC_PREP_FN.get()(c);
    }
    let active: Vec<usize> = (0..count).collect();
    if speed::checked(&SPEED_UP) {
        for i in 0..count {
            let c = read_usize(begin + i * 8);
            ORIGINAL_REBUILD.get()(c, 0);
        }
        if let Some(expected) = run_batch_rebuild(world_addr, &active, false, false) {
            let mut mismatch: Option<(usize, usize, u16, u16, u16, u16)> = None;
            for (src_ci, dst_ci, exp_near, exp_any) in expected {
                let src = read_usize(begin + src_ci * 8);
                let Some(dst) = Country::from_addr(read_usize(begin + dst_ci * 8)) else {
                    continue;
                };
                let dst_slot = dst.tag_raw().index() as u16 as usize;
                let got_near = *(read_usize(src + 0x2398) as *const u16).add(dst_slot);
                let got_any = *(read_usize(src + 0x23b0) as *const u16).add(dst_slot);
                if got_near != exp_near || got_any != exp_any {
                    mismatch = Some((src_ci, dst_ci, exp_near, got_near, exp_any, got_any));
                    break;
                }
            }
            speed::compared(&SPEED_UP, mismatch.is_none(), || {
                let (s, d, en, gn, ea, ga) = mismatch.unwrap();
                format!("batch country-distances ({s}->{d}): fast=({en},{ea}) game=({gn},{ga})")
            });
        }
        return;
    }
    if run_batch_rebuild(world_addr, &active, true, true).is_none() {
        for i in 0..count {
            let c = read_usize(begin + i * 8);
            ORIGINAL_REBUILD.get()(c, 0);
        }
    }
}

/// Runs right before `0x75b0d0`'s daily country loop (`0x2ee280`). On normal
/// days at most a couple of countries have dirty distance flags (`+0x2888`), so
/// this is a quick scan; during new-game initialization (`0x773b20 -> 0x75bbe0`),
/// all ~679 active countries are dirty and get rebuilt in one parallel batch.
unsafe fn batch_dirty_daily_countries(world_addr: usize) {
    if speed::checked(&SPEED_UP) {
        return;
    }
    let Some(world) = World::from_addr(world_addr) else {
        return;
    };
    if world.clearing_raw() {
        return;
    }
    let active_ptr = world.countries_raw();
    let active_count = world.countries_count_raw();
    if active_ptr == 0 || active_count < DAILY_BATCH_THRESHOLD as i32 {
        return;
    }
    let world_begin = world.all_countries_begin_raw();
    let world_end = world.all_countries_end_raw();
    let total = world_end.saturating_sub(world_begin) / 8;
    if total == 0 {
        return;
    }
    let active_slice = std::slice::from_raw_parts(active_ptr as *const usize, active_count as usize);
    let mut dirty_ptrs: Vec<usize> = Vec::new();
    for &c in active_slice {
        if c != 0 && read_u8(c + 0x2888) != 0 {
            dirty_ptrs.push(c);
        }
    }
    if dirty_ptrs.len() < DAILY_BATCH_THRESHOLD {
        return;
    }
    // Map each dirty country pointer to its index in `world+0x1ce8`.
    let world_slice = std::slice::from_raw_parts(world_begin as *const usize, total);
    let mut ptr_to_ci = std::collections::HashMap::with_capacity(total);
    for (ci, &p) in world_slice.iter().enumerate() {
        ptr_to_ci.insert(p, ci);
    }
    let mut active_order = Vec::with_capacity(dirty_ptrs.len());
    for p in dirty_ptrs {
        if let Some(&ci) = ptr_to_ci.get(&p) {
            active_order.push(ci);
        } else {
            return;
        }
    }
    let _ = run_batch_rebuild(world_addr, &active_order, true, true);
}

mid_hook! {
    DAILY_BATCH_DISTANCES_HOOK(ctx) -> Next = DAILY_BEFORE_LOOP_NEXT => {
        unsafe {
            DAILY_BEFORE_LOOP_FN.get()(ctx.rcx);
            batch_dirty_daily_countries(ctx.rdi);
        }
        Exit::Next
    }
}

mid_hook! {
    RECALC_DISTANCES_LOOP_HOOK(ctx) -> Next = RECALC_LOOP_END => {
        unsafe { batch_recalc_distances_loop(ctx.rdi, ctx.rsi) };
        Exit::Next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_x_pruning_matches_brute_force_across_seam() {
        let map_w = 5632;
        let half_w = map_w / 2;
        let mut src = vec![
            ProvCoord { x: 10, y: 100 },
            ProvCoord { x: 5620, y: 105 },
            ProvCoord { x: 2800, y: 500 },
            ProvCoord { x: 1200, y: 300 },
            ProvCoord { x: 4000, y: 900 },
            ProvCoord { x: 5630, y: 102 },
        ];
        src.sort_unstable_by_key(|p| p.x);

        let targets = [
            ProvCoord { x: 2, y: 101 },
            ProvCoord { x: 5629, y: 100 },
            ProvCoord { x: 2816, y: 499 },
            ProvCoord { x: 1200, y: 300 },
            ProvCoord { x: 3000, y: 1000 },
        ];

        for &t in &targets {
            let brute = src.iter().map(|&p| wrapped_sq_dist(p, t, map_w, half_w)).min().unwrap();
            let mut fast = i32::MAX;
            min_sq_against_sorted(t, &src, map_w, half_w, &mut fast);
            assert_eq!(fast, brute, "mismatch for target {t:?}");
        }
    }

    #[test]
    fn sq_dist_to_u16_matches_native_rounding() {
        assert_eq!(sq_dist_to_u16(0), 0);
        assert_eq!(sq_dist_to_u16(100), 10);
        // sqrt(2) = 1.4142135 -> *1000 + 0.5 = 1414.7135 -> /1000 = 1
        assert_eq!(sq_dist_to_u16(2), 1);
        // sqrt(999999) = 999.9995 -> *1000 + 0.5 = 1000000.0 -> /1000 = 1000
        assert_eq!(sq_dist_to_u16(999_999), 1000);
    }
}
