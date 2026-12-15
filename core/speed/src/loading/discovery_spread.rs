//! Fast map discovery spread during new-game setup (`0x773b20` L413-L423).
//!
//! For every province in `[world + 0x1cd8]`, setup runs four back-to-back
//! passes of `0x9d56a0(prov + 0x8f8)` (collect countries that now discover the
//! province through tech-group or religion spread) followed by
//! `0xa0b2c0(prov, prov + 0x8f8, 1)` (apply discoveries without touching UI
//! notification lists).
//!
//! In vanilla, every pass walks every active country (`~4,900 × 4 × 380 ≈ 7.4M`
//! iterations) and calls `0x40d2b0(country)` (`is_primitive`, scanning 25 DLC
//! slots plus religion and reforms) on every iteration, and still runs all four
//! passes even after a pass finds zero new discoveries.
//!
//! None of the country properties (`tag`, `tech_group` index, `religion` index,
//! `is_primitive`), the active-country tag list, the current date, or the spread
//! delay defines change across that province loop. Snapshotting the country
//! table once at the start of the loop and breaking out of the four-pass loop
//! as soon as a pass produces zero pending entries preserves the exact pending
//! records and delegates every mutation to the game's own `0xa0b2c0`.
//!
//! Checked mode (`speed::checked`) compares every pass's 10-byte pending array
//! byte for byte against the game's original `0x9d56a0`.
use eu4_harmony_core_native::game_heap;
use eu4_harmony_core_native::objects::campaign::{
    countries,
    functions::IS_PRIMITIVE as COUNTRY_IS_PRIMITIVE,
    globals::{COUNTRY_MANAGER, SPECIAL_COUNTRIES, WORLD},
    tag,
    world::{self, PROVINCE_PTRS as WORLD_PROVINCE_PTRS},
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;

const LOOP_CALLS_START: usize = 0x7740cb;
const LOOP_CALLS_DONE: usize = 0x774123;

const DISCOVERY_COLLECT: usize = 0x9d56a0;
const DISCOVERY_APPLY: usize = 0xa0b2c0;
const PENDING_GROW: usize = 0xa32660;

const WORLD_ACTIVE_TAGS: usize = 0x1d20;
const WORLD_ACTIVE_TAGS_COUNT: usize = 0x1d2c;

const TECH_SPREAD_YEARS: usize = 0x233f5c4;
const REL_SPREAD_YEARS: usize = 0x233f5c8;
const HOURS_PER_YEAR: i32 = 0x2238;

const COUNTRY_TECH_GROUP: usize = 0x2448;
const TECH_GROUP_INDEX: usize = 0x34;
const COUNTRY_RELIGION: usize = 0xf30;
const RELIGION_INDEX: usize = 0x70;

const PROV_TECH_DATES: usize = 0x5a8;
const PROV_REL_DATES: usize = 0x5c0;
const PROV_DISCOVERED_BY: usize = 0x5e0;

const PENDING_DATA: usize = 0x10;
const PENDING_CAP: usize = 0x18;
const PENDING_COUNT: usize = 0x1c;
const PENDING_RECORD_SIZE: usize = 10;

type CollectFn = unsafe extern "C" fn(usize);
type ApplyFn = unsafe extern "C" fn(usize, usize, u8);
type IsPrimitiveFn = unsafe extern "C" fn(usize) -> u8;
type PendingGrowFn = unsafe extern "C" fn(usize, usize, i32);

static COLLECT_FN: Function<CollectFn> = Function::new();
static APPLY_FN: Function<ApplyFn> = Function::new();
static IS_PRIMITIVE_FN: Function<IsPrimitiveFn> = Function::new();
static PENDING_GROW_FN: Function<PendingGrowFn> = Function::new();

#[derive(Clone, Copy)]
struct CountryEntry {
    tag: u64,
    word_idx: usize,
    bit_mask: u32,
    tech_idx: Option<usize>,
    rel_idx: Option<usize>,
    is_primitive: bool,
}

#[derive(Default)]
struct DiscoveryCache {
    active: bool,
    cur_date: i32,
    tech_delay: i32,
    rel_delay: i32,
    entries: Vec<CountryEntry>,
    scratch: Vec<[u8; PENDING_RECORD_SIZE]>,
}

thread_local! {
    static CACHE: RefCell<DiscoveryCache> = RefCell::new(DiscoveryCache::default());
}

/// Checked, every pass's pending discovery entries are compared byte for byte
/// against the game's `0x9d56a0`.
pub const SPEED_UP: SpeedUp = SpeedUp::new("discovery-spread", "loading", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(
            LOOP_CALLS_START,
            "48 8b cf e8 cd 15 26 00 41 b0 01 48 8b d7 49 8b ce e8 df 71 29 00",
            "new-game discovery spread four-pass province loop",
            &DISCOVERY_SPREAD_HOOK,
        ),
        Point::keep(LOOP_CALLS_DONE, "4d 8b 46 28 41 8b 88 a4 01 00 00", "after new-game discovery spread"),
        Point::keep(DISCOVERY_COLLECT, "41 54 41 56 41 57 48 83 ec 40 4c 8b 15 c7 a7 96 01", "collect countries discovering a province")
            .recorded(COLLECT_FN.slot()),
        Point::keep(DISCOVERY_APPLY, "48 89 5c 24 08 44 88 44 24 18 55 56 57 41 54 41", "apply pending province discoveries").recorded(APPLY_FN.slot()),
        Point::keep(COUNTRY_IS_PRIMITIVE, "40 53 48 83 ec 20 48 8b d9 48 8d 05 60 78 bc 01", "country is primitive check").recorded(IS_PRIMITIVE_FN.slot()),
        Point::keep(PENDING_GROW, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 4c", "grow pending discovery buffer").recorded(PENDING_GROW_FN.slot()),
        Point::keep(0x9d570e, "3b 05 90 81 96 01 0f 84 49 01 00 00 3b 05 b8 81 96 01 0f 84 3d 01 00 00", "discovery spread special country filter")
            .uses(&[SPECIAL_COUNTRIES[0], SPECIAL_COUNTRIES[1]]),
        Point::keep(0x9d5732, "4c 8b 81 e0 05 00 00 8b d0 44", "province discovered_by bitset offset").uses(&[PROV_DISCOVERED_BY]),
        Point::keep(0x9d575c, "69 35 5e 9e 96 01 38 22 00 00", "tech-group discovery spread delay define").uses(&[TECH_SPREAD_YEARS]),
        Point::keep(0x9d577b, "48 8b 81 48 24 00 00 8b 50 34 49 8b 85 a8 05 00 00", "country tech group and province tech discovery dates").uses(&[
            COUNTRY_TECH_GROUP,
            TECH_GROUP_INDEX,
            PROV_TECH_DATES,
        ]),
        Point::keep(
            0x9d57b7,
            "48 8b 44 24 70 8b 48 70 49 8b 85 c0 05 00 00 48 8d 14 88 69 05 f4 9d 96 01 38 22 00 00",
            "religion index and province religion discovery dates",
        )
        .uses(&[RELIGION_INDEX, PROV_REL_DATES, REL_SPREAD_YEARS]),
    ]
}

unsafe fn rebuild_cache(m: &eu4_harmony_core_native::memory::Memory, world_ptr: usize, cache: &mut DiscoveryCache) {
    cache.entries.clear();
    cache.cur_date = unsafe { *((world_ptr + world::DATE) as *const i32) };
    cache.tech_delay = unsafe { *(m.at(TECH_SPREAD_YEARS) as *const i32) }.wrapping_mul(HOURS_PER_YEAR);
    cache.rel_delay = unsafe { *(m.at(REL_SPREAD_YEARS) as *const i32) }.wrapping_mul(HOURS_PER_YEAR);

    let sp0 = unsafe { *(m.at(SPECIAL_COUNTRIES[0]) as *const i32) };
    let sp1 = unsafe { *(m.at(SPECIAL_COUNTRIES[1]) as *const i32) };
    let sp2 = unsafe { *(m.at(SPECIAL_COUNTRIES[2]) as *const i32) };

    let tags_ptr = unsafe { *((world_ptr + WORLD_ACTIVE_TAGS) as *const *const u64) };
    let tags_count = unsafe { *((world_ptr + WORLD_ACTIVE_TAGS_COUNT) as *const i32) };
    let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
    let Some((countries_data, countries_count)) = (unsafe { countries::list_and_count(country_mgr) }) else {
        cache.active = true;
        return;
    };
    let countries_data = countries_data as *const usize;

    if !tags_ptr.is_null() && tags_count > 0 {
        cache.entries.reserve(tags_count as usize);
        let is_prim_fn = IS_PRIMITIVE_FN.get();
        for i in 0..(tags_count as usize) {
            let t = unsafe { *tags_ptr.add(i) };
            let idx_i32 = ((t >> tag::INDEX) as i16) as i32;
            if idx_i32 == sp0 || idx_i32 == sp1 || idx_i32 == sp2 || idx_i32 < 0 || (idx_i32 as usize) >= countries_count {
                continue;
            }
            let country = unsafe { *countries_data.add(idx_i32 as usize) };
            if country == 0 {
                continue;
            }
            let tech_group = unsafe { *((country + COUNTRY_TECH_GROUP) as *const usize) };
            let religion = unsafe { *((country + COUNTRY_RELIGION) as *const usize) };
            let tech_idx = if tech_group != 0 {
                let raw = unsafe { *((tech_group + TECH_GROUP_INDEX) as *const i32) };
                usize::try_from(raw).ok()
            } else {
                None
            };
            let rel_idx = if religion != 0 {
                let raw = unsafe { *((religion + RELIGION_INDEX) as *const i32) };
                usize::try_from(raw).ok()
            } else {
                None
            };
            if tech_idx.is_none() && rel_idx.is_none() {
                continue;
            }
            let is_primitive = unsafe { is_prim_fn(country) } != 0;
            let idx_u32 = idx_i32 as u32;
            cache.entries.push(CountryEntry { tag: t, word_idx: (idx_u32 >> 5) as usize, bit_mask: 1u32 << (idx_u32 & 31), tech_idx, rel_idx, is_primitive });
        }
    }
    cache.active = true;
}

unsafe fn write_pending(pending: usize, records: &[[u8; PENDING_RECORD_SIZE]]) -> bool {
    let Ok(needed) = i32::try_from(records.len()) else {
        return false;
    };
    let cap = unsafe { *((pending + PENDING_CAP) as *const i32) };
    if needed > cap {
        let new_cap = (cap.saturating_mul(2)).max(needed);
        let bytes = (new_cap as usize).saturating_mul(PENDING_RECORD_SIZE);
        let m = eu4_harmony_core_native::hooked_memory();
        let Ok(new_buf) = game_heap::new(&m, bytes) else { return false };
        if new_buf == 0 {
            return false;
        }
        unsafe { PENDING_GROW_FN.get()(pending + 8, new_buf, new_cap) };
    }
    if needed > 0 {
        let data = unsafe { *((pending + PENDING_DATA) as *const *mut u8) };
        if data.is_null() {
            return false;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(records.as_ptr() as *const u8, data, records.len() * PENDING_RECORD_SIZE);
        }
    }
    unsafe { *((pending + PENDING_COUNT) as *mut i32) = needed };
    true
}

unsafe fn run_province_spread(iter_ptr: usize, end_ptr: usize, prov: usize, pending: usize) {
    let m = eu4_harmony_core_native::hooked_memory();
    let world_ptr = unsafe { *(m.at(WORLD) as *const usize) };
    if world_ptr == 0 || prov == 0 || pending == 0 {
        for _ in 0..4 {
            unsafe {
                COLLECT_FN.get()(pending);
                APPLY_FN.get()(prov, pending, 1);
            }
        }
        return;
    }

    let first_ptr = unsafe { *((world_ptr + WORLD_PROVINCE_PTRS) as *const usize) };
    let checked = speed::checked(&SPEED_UP);

    let fallback_native = || {
        for _ in 0..4 {
            unsafe {
                COLLECT_FN.get()(pending);
                APPLY_FN.get()(prov, pending, 1);
            }
        }
    };

    let ran = CACHE
        .try_with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else {
                return false;
            };
            if !cache.active || iter_ptr == first_ptr {
                unsafe { rebuild_cache(&m, world_ptr, &mut cache) };
            }

            let DiscoveryCache { cur_date, tech_delay, rel_delay, entries, scratch, .. } = &mut *cache;
            let cur_date = *cur_date;
            let tech_delay = *tech_delay;
            let rel_delay = *rel_delay;

            for round in 0..4 {
                scratch.clear();
                let discovered = unsafe { *((prov + PROV_DISCOVERED_BY) as *const *const u32) };
                let tech_dates = unsafe { *((prov + PROV_TECH_DATES) as *const *const i32) };
                let rel_dates = unsafe { *((prov + PROV_REL_DATES) as *const *const i32) };
                if discovered.is_null() {
                    return false;
                }

                for c in entries.iter() {
                    if (unsafe { *discovered.add(c.word_idx) } & c.bit_mask) != 0 {
                        continue;
                    }
                    let by_tech = c.tech_idx.is_some_and(|i| !tech_dates.is_null() && cur_date >= tech_delay.wrapping_add(unsafe { *tech_dates.add(i) }));
                    let by_rel =
                        !c.is_primitive && c.rel_idx.is_some_and(|i| !rel_dates.is_null() && cur_date >= rel_delay.wrapping_add(unsafe { *rel_dates.add(i) }));
                    if by_tech || by_rel {
                        let mut rec = [0u8; PENDING_RECORD_SIZE];
                        rec[..8].copy_from_slice(&c.tag.to_le_bytes());
                        rec[8] = u8::from(by_tech);
                        rec[9] = u8::from(by_rel);
                        scratch.push(rec);
                    }
                }

                if checked {
                    unsafe { COLLECT_FN.get()(pending) };
                    let orig_count = unsafe { *((pending + PENDING_COUNT) as *const i32) }.max(0) as usize;
                    let orig_data = unsafe { *((pending + PENDING_DATA) as *const *const u8) };
                    let same = orig_count == scratch.len()
                        && (orig_count == 0
                            || unsafe { std::slice::from_raw_parts(orig_data, orig_count * PENDING_RECORD_SIZE) }
                                == unsafe { std::slice::from_raw_parts(scratch.as_ptr() as *const u8, scratch.len() * PENDING_RECORD_SIZE) });
                    speed::compared(&SPEED_UP, same, || {
                        let prov_id = unsafe { *((prov + 0x20) as *const i32) };
                        format!("discovery spread prov={prov_id} round={round}: fast={} game={orig_count}", scratch.len())
                    });
                    if orig_count == 0 {
                        break;
                    }
                    unsafe { APPLY_FN.get()(prov, pending, 1) };
                } else {
                    unsafe { *((pending + PENDING_COUNT) as *mut i32) = 0 };
                    if scratch.is_empty() {
                        break;
                    }
                    if !unsafe { write_pending(pending, scratch) } {
                        unsafe { COLLECT_FN.get()(pending) };
                    }
                    unsafe { APPLY_FN.get()(prov, pending, 1) };
                }
            }

            if iter_ptr.wrapping_add(8) == end_ptr {
                cache.entries.clear();
                cache.scratch.clear();
                cache.active = false;
            }
            true
        })
        .unwrap_or(false);
    if !ran {
        fallback_native();
    }
}

mid_hook! {
    DISCOVERY_SPREAD_HOOK(ctx) -> Done = LOOP_CALLS_DONE => {
        unsafe { run_province_spread(ctx.r12, ctx.r13, ctx.r14, ctx.rdi) };
        Exit::Done
    }
}
