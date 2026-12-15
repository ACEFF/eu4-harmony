//! Exact witness cache for daily merchant trade-range checks (`0x3520d0`,
//! `docs/game/provinces/trade-range-and-naval-supply.md`).
//!
//! `0x3520d0(country, target_province, share_ptr) -> bool` returns true iff
//! `target_province` shares `country`'s capital trade node (`+0xe8`), or the
//! minimum distance from any of `country`'s cored cities (or those of subjects
//! whose relation type has `+0x11f != 0`) to `target_province`, truncated to
//! whole thousands, is at most `(*share_ptr * trade_range(country)) / 1000`.
//! When no province is closer than `0x3526b0`'s sentinel `99,999,000`, the
//! game returns `1` iff `limit >= 99,999,000`.
//!
//! In vanilla, `0x25ad10` runs this check every day for every active merchant,
//! walking `country`'s owned provinces in province-ID order and calling
//! `0x2d2520` on each until one falls inside range — often scanning 100+
//! distant provinces before reaching the nearby port that satisfied the check
//! yesterday.
//!
//! Keeping the last winning province `(witness_country, witness_prov_id)` per
//! `(country_idx, target_prov_id)` (invalidated by [`super::world_generation`],
//! `world` pointer, and `provinces_base`) lets us verify live ownership, city
//! flag, core, subject relation (if any), and the game's own distance
//! (`0x2d2520` + `0x88a390` + trading-city divisor) for that single province
//! first. If it is still valid and within range, `0x3520d0` is guaranteed to
//! return `1` without walking any other provinces. On a miss, we run the exact
//! own-province / subject walk and record the winning witness (falling back to
//! `0x3520d0` if any unexpected null pointer, out-of-bounds index, or
//! non-positive divisor is encountered).
//!
//! Checked mode (`speed::checked`) compares every trade-range answer (witness
//! hits and misses alike) against the game's original `0x3520d0`.
use crate::campaign_cache::{province_has_core, subject_relation_type, tag_idx, tag_valid, FastMap, WorldEpoch, SUBJECT_TYPE_OBJ};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::campaign::{
    country::{
        CAPITAL as COUNTRY_CAPITAL, OWNED as COUNTRY_OWNED_DATA, OWNED_COUNT as COUNTRY_OWNED_COUNT, RELATIONS as COUNTRY_RELATIONS,
        RELATION_SIZE as COUNTRY_RELATION_STRIDE, TAG as COUNTRY_TAG,
    },
    functions::MAP_DISTANCE_SQ as MAP_STRAIGHT_DIST,
    globals::{MAP, WORLD},
    province::{
        CITY_BIT as PROVINCE_IS_CITY, CORES as PROVINCE_CORES_BEGIN, HIDDEN as PROVINCE_FLAGS, ID as PROVINCE_ID, OWNER as PROVINCE_OWNER,
        SIZE as PROVINCE_SIZE, TRADE_NODE as PROVINCE_TRADE_NODE,
    },
    world::PROVINCES as WORLD_PROVINCES,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;

const TRADE_RANGE_CHECK: usize = 0x3520d0;
const COUNTRY_TRADE_RANGE: usize = 0x3503d0;
const PROVINCE_SEA_DIST: usize = eu4_harmony_core_native::objects::campaign::functions::PROVINCE_SEA_DIST.rva();
const TRADING_CITY_CHECK: usize = 0x3f14a0;
const GOV_REFORM_FLAG: usize = 0x7acec0;
const DEFAULT_GOV_1: usize = 0x798dc0;
const DEFAULT_GOV_2: usize = 0x7a73c0;
const TRADING_CITY_RANGE_BOOST: usize = 0x233e0bc;

/// Initial minimum distance sentinel in `0x3526b0` (`0x5f5dd18`).
const SENTINEL_MIN_DIST: i32 = 99_999_000;
/// Cap on per-thread witness entries so map-mode / trigger scans never grow unboundedly.
const MAX_WITNESS_ENTRIES: usize = 32_768;

const WORLD_PROVINCES_END: usize = WORLD_PROVINCES + 8;
const WORLD_COUNTRY_ARRAY: usize = eu4_harmony_core_native::objects::World::ALL_COUNTRIES_BEGIN;
const WORLD_COUNTRY_ARRAY_END: usize = eu4_harmony_core_native::objects::World::ALL_COUNTRIES_END;

const COUNTRY_GOV: usize = 0x1420;
const COUNTRY_RELATIONS_END: usize = COUNTRY_RELATIONS + 8;
const SUBJECT_TYPE_LENDS_TRADE_RANGE: usize = 0x11f;
const GOV_REFORM_FLAG_OFFSET: usize = 0x38;
const DEFAULT_GOV_1_OFFSET: usize = 0x78;
const DEFAULT_GOV_2_OFFSET: usize = 0x58;

const PROVINCE_CORES_END: usize = PROVINCE_CORES_BEGIN + 8;

const MAP_WIDTH: usize = 0x28;
const MAP_HEIGHT: usize = 0x2c;
const MAP_SPHERICAL: usize = 0x31;
const MAP_PROVINCE_DATA: usize = 0x6c0;
const MAP_PROVINCE_DATA_END: usize = MAP_PROVINCE_DATA + 8;
const MAP_PROVINCE_STRIDE: usize = 0x230;
const MAP_PROVINCE_POS: usize = 0x7c;

type TradeRangeCheckFn = unsafe extern "C" fn(usize, usize, *const i32) -> u8;
static ORIGINAL_TRADE_RANGE_CHECK: Function<TradeRangeCheckFn> = Function::new();

#[derive(Clone, Copy)]
struct Witness {
    /// `None` when the witness province belongs to `country` itself;
    /// `Some(subject_rel_idx)` when it belongs to a `+0x11f` subject.
    subject_idx: Option<usize>,
    prov_id: i32,
}

#[derive(Default)]
struct WitnessCache {
    epoch: WorldEpoch,
    provinces_base: usize,
    entries: FastMap<(i16, i32), Witness>,
}

impl WitnessCache {
    #[inline]
    fn sync(&mut self, world_gen: u64, world_ptr: usize, provinces_base: usize) {
        if self.epoch.sync(world_gen, world_ptr) || self.provinces_base != provinces_base {
            self.entries.clear();
            self.provinces_base = provinces_base;
        }
    }
}

thread_local! {
    static WITNESSES: RefCell<WitnessCache> = RefCell::new(WitnessCache::default());
}

/// Checks `PROVINCE_IS_CITY` (`+0x958 & 0x10`) and `CORES` (`+0x490..+0x498`),
/// matching `0x3526b0`'s exact predicate for a province in a country's owned
/// list.
#[inline]
unsafe fn has_city_and_core(prov: usize, owner_idx: i16) -> bool {
    (unsafe { *((prov + PROVINCE_FLAGS) as *const u8) } & PROVINCE_IS_CITY) != 0 && unsafe { province_has_core(prov, owner_idx) }
}

/// Verifies live ownership on `prov + 0x468` (including the tag validity byte
/// so uncolonized `---` provinces never match `owner_idx == 0`).
#[inline]
unsafe fn is_owned_by(prov: usize, owner_idx: i16) -> bool {
    let owner = unsafe { *((prov + PROVINCE_OWNER) as *const u64) };
    tag_valid(owner) && tag_idx(owner) == owner_idx
}

/// Checks whether relation `rel_idx` of `country` lends trade range (`+0x11f != 0`).
unsafe fn relation_lends_range(country: usize, rel_idx: usize) -> bool {
    unsafe { subject_relation_type(country, rel_idx) }.is_some_and(|stype| unsafe { *((stype + SUBJECT_TYPE_LENDS_TRADE_RANGE) as *const u8) } != 0)
}

/// Computes the exact trade-range divisor for `country` (own-country path via
/// `0x3f14a0`) or a subject country (`0x7acec0`), matching `0x3526b0`. Returns
/// `None` if a mod sets a non-positive divisor so the caller falls back to the
/// game's original routine.
unsafe fn range_divisor(m: &eu4_harmony_core_native::memory::Memory, country: usize, is_subject: bool) -> Option<i32> {
    let boosted = if !is_subject {
        type TradingCityFn = unsafe extern "C" fn(usize) -> u8;
        let f: TradingCityFn = unsafe { std::mem::transmute(m.at(TRADING_CITY_CHECK)) };
        unsafe { f(country) != 0 }
    } else {
        let gov = unsafe { *((country + COUNTRY_GOV) as *const usize) };
        let flag_obj = if gov != 0 {
            gov + GOV_REFORM_FLAG_OFFSET
        } else {
            type DefGov1 = unsafe extern "C" fn() -> usize;
            type DefGov2 = unsafe extern "C" fn() -> usize;
            let f1: DefGov1 = unsafe { std::mem::transmute(m.at(DEFAULT_GOV_1)) };
            let g1 = unsafe { f1() };
            if g1 != 0 {
                g1 + DEFAULT_GOV_1_OFFSET
            } else {
                let f2: DefGov2 = unsafe { std::mem::transmute(m.at(DEFAULT_GOV_2)) };
                let g2 = unsafe { f2() };
                if g2 == 0 {
                    return None;
                }
                g2 + DEFAULT_GOV_2_OFFSET
            }
        };
        type GovFlagFn = unsafe extern "C" fn(usize) -> u8;
        let f: GovFlagFn = unsafe { std::mem::transmute(m.at(GOV_REFORM_FLAG)) };
        unsafe { f(flag_obj) != 0 }
    };
    let divisor = if boosted { 1000i32.saturating_add(unsafe { *(m.at(TRADING_CITY_RANGE_BOOST) as *const i32) }) } else { 1000 };
    (divisor > 0).then_some(divisor)
}

/// Exact single-province distance calculation matching `0x3526b0`.
unsafe fn province_trade_distance(
    m: &eu4_harmony_core_native::memory::Memory,
    owner_country: usize,
    from_prov: usize,
    target_prov: usize,
    divisor: i32,
) -> Option<i32> {
    let owner_tag = unsafe { *((owner_country + COUNTRY_TAG) as *const u64) };
    let mut sea_dist = 0i32;
    type SeaDistFn = unsafe extern "C" fn(*mut i32, u64, usize, usize, usize, u32) -> *mut i32;
    let sea_fn: SeaDistFn = unsafe { std::mem::transmute(m.at(PROVINCE_SEA_DIST)) };
    unsafe { sea_fn(&mut sea_dist, owner_tag, from_prov, target_prov, 0, 1) };

    let from_id = unsafe { *((from_prov + PROVINCE_ID) as *const i32) };
    let target_id = unsafe { *((target_prov + PROVINCE_ID) as *const i32) };
    let straight_dist = if from_id == target_id {
        0
    } else {
        let map = unsafe { *(m.at(MAP) as *const usize) };
        if map == 0 {
            return None;
        }
        let spherical = unsafe { *((map + MAP_SPHERICAL) as *const u8) };
        let prov_data = unsafe { *((map + MAP_PROVINCE_DATA) as *const usize) };
        let prov_data_end = unsafe { *((map + MAP_PROVINCE_DATA_END) as *const usize) };
        let map_prov_count = prov_data_end.saturating_sub(prov_data) / MAP_PROVINCE_STRIDE;
        if prov_data == 0 || from_id < 0 || target_id < 0 || (from_id as usize) >= map_prov_count || (target_id as usize) >= map_prov_count {
            return None;
        }
        let width = unsafe { *((map + MAP_WIDTH) as *const u32) };
        let height = unsafe { *((map + MAP_HEIGHT) as *const u32) };
        let target_pos = unsafe { *((prov_data + (target_id as usize) * MAP_PROVINCE_STRIDE + MAP_PROVINCE_POS) as *const u32) };
        let from_pos = unsafe { *((prov_data + (from_id as usize) * MAP_PROVINCE_STRIDE + MAP_PROVINCE_POS) as *const u32) };
        type StraightDistFn = unsafe extern "C" fn(*const u32, *const u32, u32, u32, u8) -> i32;
        let straight_fn: StraightDistFn = unsafe { std::mem::transmute(m.at(MAP_STRAIGHT_DIST.rva())) };
        let raw = unsafe { straight_fn(&target_pos, &from_pos, width, height, spherical) };
        if spherical == 0 {
            let sq = (raw as f64).sqrt() as f32;
            let scaled = sq * 1000.0_f32 + 0.5_f32;
            let rounded = if sq < 0.0_f32 { scaled.floor() } else { scaled };
            rounded as i32
        } else {
            raw.wrapping_mul(1000)
        }
    };

    let min_dist = sea_dist.min(straight_dist);
    Some((((min_dist as i64) * 1000) / (divisor as i64)) as i32)
}

#[inline]
unsafe fn world_provinces_bounds(world: usize) -> Option<(usize, usize)> {
    let base = unsafe { *((world + WORLD_PROVINCES) as *const usize) };
    let end = unsafe { *((world + WORLD_PROVINCES_END) as *const usize) };
    let count = end.saturating_sub(base) / PROVINCE_SIZE;
    (base != 0 && count > 0).then_some((base, count))
}

#[inline]
unsafe fn world_countries_bounds(world: usize) -> Option<(*const usize, usize)> {
    let base = unsafe { *((world + WORLD_COUNTRY_ARRAY) as *const usize) };
    let end = unsafe { *((world + WORLD_COUNTRY_ARRAY_END) as *const usize) };
    let count = end.saturating_sub(base) / 8;
    (base != 0 && count > 0).then_some((base as *const usize, count))
}

#[derive(Clone, Copy)]
struct TradeQuery {
    world: usize,
    provinces_base: usize,
    province_count: usize,
    country: usize,
    country_idx: i16,
    target_prov: usize,
    limit: i32,
}

/// Checks whether a cached witness still proves `q.target_prov` is within `q.limit`.
unsafe fn witness_proves_in_range(m: &eu4_harmony_core_native::memory::Memory, q: &TradeQuery, w: Witness) -> bool {
    if w.prov_id < 0 || (w.prov_id as usize) >= q.province_count {
        return false;
    }
    let (owner_country, owner_idx, is_subject) = match w.subject_idx {
        None => (q.country, q.country_idx, false),
        Some(rel_idx) => {
            if !unsafe { relation_lends_range(q.country, rel_idx) } {
                return false;
            }
            let Some((country_arr, country_count)) = (unsafe { world_countries_bounds(q.world) }) else {
                return false;
            };
            if rel_idx >= country_count {
                return false;
            }
            let subj = unsafe { *country_arr.add(rel_idx) };
            if subj == 0 {
                return false;
            }
            let subj_idx = tag_idx(unsafe { *((subj + COUNTRY_TAG) as *const u64) });
            (subj, subj_idx, true)
        }
    };
    let w_prov = q.provinces_base + (w.prov_id as usize) * PROVINCE_SIZE;
    if !unsafe { is_owned_by(w_prov, owner_idx) } || !unsafe { has_city_and_core(w_prov, owner_idx) } {
        return false;
    }
    let Some(divisor) = (unsafe { range_divisor(m, owner_country, is_subject) }) else {
        return false;
    };
    let Some(dist) = (unsafe { province_trade_distance(m, owner_country, w_prov, q.target_prov, divisor) }) else {
        return false;
    };
    truncate_thousand(dist) <= q.limit
}

#[inline]
fn truncate_thousand(v: i32) -> i32 {
    (v / 1000) * 1000
}

enum WalkOutcome {
    /// Target is in range; carries an optional cacheable witness (only cached
    /// when `prov + 0x468` also confirms live ownership).
    InRange(Option<Witness>),
    /// Exhausted all own and subject cored cities; target is out of range.
    OutOfRange,
    /// Unexpected null pointer, out-of-bounds index, or non-positive divisor:
    /// fall back to the game's original `0x3520d0`.
    Fallback,
}

/// Walks `q.country`'s cored cities and range-lending subjects to check whether
/// `q.target_prov` is within `q.limit`, matching `0x3526b0`.
unsafe fn find_witness(m: &eu4_harmony_core_native::memory::Memory, q: &TradeQuery) -> WalkOutcome {
    // 1. Own cored cities.
    let owned_ptr = unsafe { *((q.country + COUNTRY_OWNED_DATA) as *const *const i32) };
    let owned_count = unsafe { *((q.country + COUNTRY_OWNED_COUNT) as *const i32) };
    if !owned_ptr.is_null() && owned_count > 0 {
        let mut divisor_opt: Option<i32> = None;
        for i in 0..(owned_count as usize) {
            let pid = unsafe { *owned_ptr.add(i) };
            if pid < 0 || (pid as usize) >= q.province_count {
                return WalkOutcome::Fallback;
            }
            let prov = q.provinces_base + (pid as usize) * PROVINCE_SIZE;
            if !unsafe { has_city_and_core(prov, q.country_idx) } {
                continue;
            }
            let divisor = match divisor_opt {
                Some(d) => d,
                None => {
                    let Some(d) = (unsafe { range_divisor(m, q.country, false) }) else {
                        return WalkOutcome::Fallback;
                    };
                    divisor_opt = Some(d);
                    d
                }
            };
            let Some(dist) = (unsafe { province_trade_distance(m, q.country, prov, q.target_prov, divisor) }) else {
                return WalkOutcome::Fallback;
            };
            if truncate_thousand(dist) <= q.limit {
                let cacheable = unsafe { is_owned_by(prov, q.country_idx) }.then_some(Witness { subject_idx: None, prov_id: pid });
                return WalkOutcome::InRange(cacheable);
            }
        }
    }

    // 2. Range-lending subjects (`+0x11f`).
    let rel_begin = unsafe { *((q.country + COUNTRY_RELATIONS) as *const usize) };
    let rel_end = unsafe { *((q.country + COUNTRY_RELATIONS_END) as *const usize) };
    let rel_count = rel_end.saturating_sub(rel_begin) / COUNTRY_RELATION_STRIDE;
    if rel_begin != 0 && rel_count > 0 {
        let Some((country_arr, country_count)) = (unsafe { world_countries_bounds(q.world) }) else {
            return WalkOutcome::Fallback;
        };
        let bounded_rels = rel_count.min(country_count);
        for rel_idx in 0..bounded_rels {
            if !unsafe { relation_lends_range(q.country, rel_idx) } {
                continue;
            }
            let subj = unsafe { *country_arr.add(rel_idx) };
            if subj == 0 {
                continue;
            }
            let subj_idx = tag_idx(unsafe { *((subj + COUNTRY_TAG) as *const u64) });
            let s_owned_ptr = unsafe { *((subj + COUNTRY_OWNED_DATA) as *const *const i32) };
            let s_owned_count = unsafe { *((subj + COUNTRY_OWNED_COUNT) as *const i32) };
            if s_owned_ptr.is_null() || s_owned_count <= 0 {
                continue;
            }
            let mut divisor_opt: Option<i32> = None;
            for i in 0..(s_owned_count as usize) {
                let pid = unsafe { *s_owned_ptr.add(i) };
                if pid < 0 || (pid as usize) >= q.province_count {
                    return WalkOutcome::Fallback;
                }
                let prov = q.provinces_base + (pid as usize) * PROVINCE_SIZE;
                if !unsafe { has_city_and_core(prov, subj_idx) } {
                    continue;
                }
                let divisor = match divisor_opt {
                    Some(d) => d,
                    None => {
                        let Some(d) = (unsafe { range_divisor(m, subj, true) }) else {
                            return WalkOutcome::Fallback;
                        };
                        divisor_opt = Some(d);
                        d
                    }
                };
                let Some(dist) = (unsafe { province_trade_distance(m, subj, prov, q.target_prov, divisor) }) else {
                    return WalkOutcome::Fallback;
                };
                if truncate_thousand(dist) <= q.limit {
                    let cacheable = unsafe { is_owned_by(prov, subj_idx) }.then_some(Witness { subject_idx: Some(rel_idx), prov_id: pid });
                    return WalkOutcome::InRange(cacheable);
                }
            }
        }
    }

    WalkOutcome::OutOfRange
}

#[called_by_game]
unsafe extern "C" fn trade_range_check_hook(country: usize, target_prov: usize, share_ptr: *const i32) -> u8 {
    if country == 0 || target_prov == 0 || share_ptr.is_null() {
        return unsafe { ORIGINAL_TRADE_RANGE_CHECK.get()(country, target_prov, share_ptr) };
    }
    let capital = unsafe { *((country + COUNTRY_CAPITAL) as *const usize) };
    if capital != 0 && unsafe { *((capital + PROVINCE_TRADE_NODE) as *const usize) } == unsafe { *((target_prov + PROVINCE_TRADE_NODE) as *const usize) } {
        return 1;
    }

    let m = eu4_harmony_core_native::hooked_memory();
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    if world == 0 {
        return unsafe { ORIGINAL_TRADE_RANGE_CHECK.get()(country, target_prov, share_ptr) };
    }
    let Some((provinces_base, province_count)) = (unsafe { world_provinces_bounds(world) }) else {
        return unsafe { ORIGINAL_TRADE_RANGE_CHECK.get()(country, target_prov, share_ptr) };
    };

    let mut base_range = 0i32;
    type RangeFn = unsafe extern "C" fn(usize, *mut i32) -> *mut i32;
    let range_fn: RangeFn = unsafe { std::mem::transmute(m.at(COUNTRY_TRADE_RANGE)) };
    unsafe { range_fn(country, &mut base_range) };
    let share = unsafe { *share_ptr };
    let limit = (((share as i64) * (base_range as i64)) / 1000) as i32;

    // `0x3526b0` initializes minimum distance to `SENTINEL_MIN_DIST` (99,999,000),
    // so any `limit >= 99,999,000` is unconditionally in range even with zero
    // cored cities.
    if limit >= SENTINEL_MIN_DIST {
        if speed::checked(&SPEED_UP) {
            let game = unsafe { ORIGINAL_TRADE_RANGE_CHECK.get()(country, target_prov, share_ptr) };
            speed::compared(&SPEED_UP, game != 0, || format!("trade range sentinel limit={limit}: ours=1, game={game}"));
        }
        return 1;
    }

    let country_idx = tag_idx(unsafe { *((country + COUNTRY_TAG) as *const u64) });
    let target_id = unsafe { *((target_prov + PROVINCE_ID) as *const i32) };
    let key = (country_idx, target_id);
    let world_gen = super::world_generation();

    let cached = WITNESSES.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync(world_gen, world, provinces_base);
        cache.entries.get(&key).copied()
    });

    let q = TradeQuery { world, provinces_base, province_count, country, country_idx, target_prov, limit };

    if let Some(w) = cached {
        if unsafe { witness_proves_in_range(&m, &q, w) } {
            if speed::checked(&SPEED_UP) {
                let game = unsafe { ORIGINAL_TRADE_RANGE_CHECK.get()(country, target_prov, share_ptr) };
                speed::compared(&SPEED_UP, game != 0, || {
                    format!("trade range witness hit country={country_idx} target={target_id} (witness prov {}): ours=1, game={game}", w.prov_id)
                });
            }
            return 1;
        }
    }

    match unsafe { find_witness(&m, &q) } {
        WalkOutcome::InRange(witness) => {
            if let Some(w) = witness {
                WITNESSES.with(|cell| {
                    let mut cache = cell.borrow_mut();
                    cache.sync(world_gen, world, provinces_base);
                    if cache.entries.len() >= MAX_WITNESS_ENTRIES {
                        cache.entries.clear();
                    }
                    cache.entries.insert(key, w);
                });
            }
            if speed::checked(&SPEED_UP) {
                let game = unsafe { ORIGINAL_TRADE_RANGE_CHECK.get()(country, target_prov, share_ptr) };
                speed::compared(&SPEED_UP, game != 0, || format!("trade range new witness country={country_idx} target={target_id}: ours=1, game={game}"));
            }
            1
        }
        WalkOutcome::OutOfRange => {
            WITNESSES.with(|cell| {
                cell.borrow_mut().entries.remove(&key);
            });
            if speed::checked(&SPEED_UP) {
                let game = unsafe { ORIGINAL_TRADE_RANGE_CHECK.get()(country, target_prov, share_ptr) };
                speed::compared(&SPEED_UP, game == 0, || {
                    format!("trade range miss country={country_idx} target={target_id} (limit={limit}): ours=0, game={game}")
                });
                return game;
            }
            0
        }
        WalkOutcome::Fallback => unsafe { ORIGINAL_TRADE_RANGE_CHECK.get()(country, target_prov, share_ptr) },
    }
}

/// Checked, every trade-range answer (both witness hits and misses) is compared
/// against the game's original `0x3520d0`.
pub const SPEED_UP: SpeedUp = SpeedUp::new("trade-range", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            TRADE_RANGE_CHECK,
            "48 89 5c 24 18 48 89 74 24 20 57 48 83 ec 30 4c",
            "country trade range check",
            trade_range_check_hook as TradeRangeCheckFn,
            &ORIGINAL_TRADE_RANGE_CHECK,
        ),
        Point::keep(COUNTRY_TRADE_RANGE, "40 53 48 83 ec 20 48 8b da 48 8b 81 40 24 00 00", "country trade range value"),
        Point::keep(TRADING_CITY_CHECK, "40 53 48 83 ec 20 48 8b 99 20 14 00 00 48 85 db", "trading city range boost check").uses(&[COUNTRY_GOV]),
        Point::keep(GOV_REFORM_FLAG, "48 89 5c 24 08 57 48 83 ec 60 48 8b f9 80 3d 68", "government reform trading city check"),
        Point::keep(DEFAULT_GOV_1, "40 53 48 83 ec 40 48 8b 1d bb 70 ba 01 48 85 db", "default government lookup 1"),
        Point::keep(DEFAULT_GOV_2, "48 89 5c 24 20 55 56 57 48 83 ec 20 48 8b 05 ad", "default government lookup 2"),
        Point::keep(0x352758, "f6 83 58 09 00 00 10 0f 84 6d 01 00 00", "trade distance province city flag").uses(&[PROVINCE_FLAGS, PROVINCE_IS_CITY as usize]),
        Point::keep(0x3527bc, "e8 5f fd f7 ff 44 8b 4b 20 41 8b 45 20 44 3b c8", "trade distance own-province call").uses(&[PROVINCE_ID]),
        Point::keep(0x3527d5, "4c 8b 05 fc d6 fe 01 41 0f b6 58 31 49 8b 90 c0 06 00 00 0f bf c8 48 69 c1 30 02 00 00", "trade distance map province data")
            .uses(&[MAP, MAP_SPHERICAL, MAP_PROVINCE_DATA, MAP_PROVINCE_STRIDE]),
        Point::keep(0x87d29d, "48 8b b7 c8 06 00 00 48 8b 9f c0 06 00 00", "map static province data vector bounds")
            .uses(&[MAP_PROVINCE_DATA_END, MAP_PROVINCE_DATA]),
        Point::keep(0x3527f2, "8b 44 10 7c", "trade distance map province position").uses(&[MAP_PROVINCE_POS]),
        Point::keep(0x352817, "45 8b 48 2c 45 8b 40 28", "trade distance map dimensions").uses(&[MAP_HEIGHT, MAP_WIDTH]),
        Point::keep(0x352899, "8b 3d 1d b8 fe 01 81 c7 e8 03 00 00", "trading city trade range boost define").uses(&[TRADING_CITY_RANGE_BOOST]),
        Point::keep(
            0x352962,
            "48 8b 40 40 80 b8 1f 01 00 00 00 0f 84 f2 01 00 00 49 8b 83 e8 1c 00 00",
            "subject trade range lending flag and world country array",
        )
        .uses(&[SUBJECT_TYPE_OBJ, SUBJECT_TYPE_LENDS_TRADE_RANGE, WORLD_COUNTRY_ARRAY]),
        Point::keep(0x3529c2, "4c 8b 83 98 04 00 00 48 8b 8b 90 04 00 00", "trade distance province core vector bounds")
            .uses(&[PROVINCE_CORES_END, PROVINCE_CORES_BEGIN]),
        Point::keep(0x352a17, "e8 04 fb f7 ff 44 8b 4b 20 41 8b 45 20 44 3b c8", "trade distance subject-province call").uses(&[PROVINCE_ID]),
        Point::keep(
            0x352afa,
            "48 8d 4d 38 eb 14 48 85 c0 74 06 48 8d 48 78 eb 09 e8 b0 48 45 00 48 8d 48 58",
            "subject government trading city reform offsets",
        )
        .uses(&[GOV_REFORM_FLAG_OFFSET, DEFAULT_GOV_1_OFFSET, DEFAULT_GOV_2_OFFSET]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_thousand_matches_integer_division_rounding() {
        assert_eq!(truncate_thousand(0), 0);
        assert_eq!(truncate_thousand(999), 0);
        assert_eq!(truncate_thousand(1000), 1000);
        assert_eq!(truncate_thousand(1999), 1000);
        assert_eq!(truncate_thousand(150_999), 150_000);
        assert_eq!(truncate_thousand(-999), 0);
        assert_eq!(truncate_thousand(-1500), -1000);
    }

    #[test]
    fn witness_cache_invalidates_on_world_generation_even_when_world_ptr_reuses() {
        let mut cache = WitnessCache::default();
        cache.sync(1, 0x1000, 0x2000);
        cache.entries.insert((10, 20), Witness { subject_idx: None, prov_id: 5 });
        assert_eq!(cache.entries.len(), 1);
        // Same world_ptr and provinces_base (in-place or heap ABA reuse), but
        // world generation advanced: must clear immediately.
        cache.sync(2, 0x1000, 0x2000);
        assert!(cache.entries.is_empty());
    }
}
