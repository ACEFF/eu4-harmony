//! Read-only AI-stage snapshot for threat-map queries (`0x1998f0`, `0x199500`,
//! `0x198c70`, `0x102140`) and frozen-state army-search helpers (`0x177df0`,
//! `0xd4c060`, `0xa273a0`, `0x40d2b0`, `0x368560`, `0x1a2280`, `0xd45250`,
//! `0x9fbce0`, `0xedd00`, `0xed7f0`, `0x10d600`, `docs/game/ai/ai.md`).
//!
//! Right before `0x77d8a0` dispatches parallel AI workers in `0x75b4b0`,
//! `0x1950e0` finishes updating the global threat map at `0x242ba00`. Throughout
//! `0x77d8a0`, the threat map's land/naval province buckets (`+0x00`, `+0x18`),
//! its unit-stamp hash map (`+0x30`), all live units, their positions and
//! routes, their strengths (`0x177df0` -> `0xd46800` / `0xd462b0`), country
//! enemy lists (`+0x1548`), diplomatic relations (`+0x1510`), military access,
//! and province unit lists (`+0x350`) remain read-only.
//!
//! Building one immutable [`snapshot::ThreatSnapshot`] on the main thread at
//! `0x77d8a0` entry (reusing backing allocations across days via a recycled
//! snapshot box guarded by per-thread hazard reader slots):
//! - strips stale/dead entries from every bucket once into compact slices
//!   (preserving exact bucket order so IEEE-754 summation matches bit for bit),
//! - resolves each live unit's pointer and owner tag once into flat open-
//!   addressed tables,
//! - records per-province land-unit presence flags (standing land army /
//!   incoming land army) so `0xedd00`, `0xed7f0`, and `0x10d600` return
//!   immediately on empty provinces without walking neighbor lists or computing
//!   travel times,
//! - shares lazy `OnceLock<Option<(i64, i32)>>` strength, `AtomicI64` morale,
//!   `AtomicUsize` highest-fort ZoC, and `AtomicU8` primitive-country flags
//!   across all AI workers,
//! - replaces the float power loop with a bit-exact lookup table,
//! - and caches per-worker enemy bitsets, per-country threat-ratio bucket sums
//!   (reused whenever `query_unit` is absent from the bucket), `0x197540`
//!   neutral-threat checks, `0x368560` country access checks, and `0x1a2280`
//!   live-army access queries.
//!
//! Checked mode (`speed::checked`) compares every query result against the
//! game's original functions.
mod access_zoc;
mod buckets;
mod snapshot;
mod tables;

pub use snapshot::on_world_reset;

use access_zoc::{
    eval_fort_zoc_blocked, unit_access_class, ProvRef, GEOM_ZOC_BYPASS, PROVINCE_HAS_HOSTILE_FORT_FN, PROV_HAS_ACTIVE_FORT, PROV_ZOC_FORTS_BEGIN,
    PROV_ZOC_FORTS_END, UNIT_HIRED_TAG_FN, UNIT_LOCKED_EXEMPT, UNIT_PREV_PROV, UNIT_RETURN_PROV,
};
use buckets::{
    eval_both_fns_match, eval_prov_threat_contrib, eval_strength_fn_matches, eval_threat_ratio, eval_threat_ratio_parts, eval_threat_sum, RatioQuery,
    COUNTRY_RELATION_FRIENDLY, POTENTIAL_ALLY_FN, PROV_THREAT_DENOM_BIAS, PROV_THREAT_SHIFT, THREAD_EVAL_OBJ_FN,
};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::{
    army_rva::{CAN_ENTER, MORALE as UNIT_MORALE_FN},
    campaign::functions::{IS_PRIMITIVE as COUNTRY_PRIMITIVE_FN, SUPPLY_LIMIT as SUPPLY_LIMIT_FN},
    Country, Leader, Province, Unit,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use snapshot::{
    build_snapshot, is_land_province, prioritize_search_day_tasks, unit_is_fleet, with_active_snapshot, ArmyAccessClass, ThreatSnapshot, AI_COUNTRY_TAG,
    AI_EMA_TIME, AI_STAGE_LIST_COUNT, AI_STAGE_LIST_DATA, BUCKET_STRIDE, DATE_DAY_OF_YEAR_FN, DATE_YEAR_FN, FLEET_STRENGTH, PRIMITIVE_UNSET,
    PROV_HAS_INCOMING_LAND, PROV_HAS_STANDING_LAND, PROV_THREAT_EVAL_FN, PROV_THREAT_VTABLE_SLOT, SNAPSHOT, STRENGTH_EVAL_FN, TERRAIN_INLAND_SEA, THREAT_MAP,
    THREAT_MAP_DATE, THREAT_MAP_INITIALIZED, THREAT_MAP_NAVAL, THREAT_MAP_STAMPS, UNIT_AS_ARMY_SLOT, UNIT_IS_ARMY_SLOT, UNIT_IS_EXILED_FN, UNIT_IS_FLEET_SLOT,
    UNIT_IS_HIRED_SLOT,
};
use std::sync::atomic::Ordering;
use tables::{
    date_to_day, f32_to_i32_cvtt, pack_supply_limit_key, CheckedCompareGuard, WorkerCache, DATE_EPOCH_HOURS, DATE_PLUS_100_DAYS_HOURS,
    MAX_WORKER_COUNTRY_ACCESS_ENTRIES, MAX_WORKER_SPECIAL_ARMY_ACCESS_ENTRIES, SCALE_020, SCALE_Q15, WORKER_CACHE,
};

/// Parallel AI stage dispatcher (`0x77d8a0`, called solely from `0x75ba6e` in `0x75b4b0`).
const AI_STAGE: usize = 0x77d8a0;
/// Threat-map query functions: army threat ratio (`0x1998f0`), recruitment threat sum (`0x199500`),
/// army threat ratio with province garrison (`0x198c70`), and army-search threat helper (`0x102140`).
const THREAT_RATIO_QUERY: usize = 0x1998f0;
const THREAT_SUM_QUERY: usize = 0x199500;
const THREAT_QUERY_WITH_FORT_FN: usize = 0x198c70;
const ARMY_THREAT_AT_PROV_FN: usize = 0x102140;
/// Pure province highest-fort ZoC neighbor lookup (`0xa273a0(province) -> province_or_null`), read-only during `0x77d8a0`.
const PROVINCE_FORT_ZOC_FN: usize = 0xa273a0;
/// Fort ZoC edge block check (`0xd45250(unit, to_prov, from_prov, check_route_history) -> u8`), read-only during `0x77d8a0`.
const FORT_ZOC_BLOCKED_FN: usize = 0xd45250;
/// Pure country military-access check (`0x368560(country, target_tag, p3, p4, tooltip_out) -> u8`).
const COUNTRY_ACCESS_FN: usize = 0x368560;
/// Read-only hostile-army tag probe at a province and incoming neighbors (`0xedd00`).
const HOSTILE_TAG_AT_FN: usize = 0xedd00;
/// Read-only minimum arrival days of incoming hostile armies (`0xed7f0`).
const MIN_INCOMING_ENEMY_DAYS_FN: usize = 0xed7f0;
/// Read-only standing land-unit aggregator at a province (`0x10d600`, 23 args, no-op when no other land unit stands there).
const PROV_UNITS_SCAN_FN: usize = 0x10d600;

type AiStageFn = unsafe extern "C" fn(usize, usize);
type ThreatQueryFn = unsafe extern "C" fn(*mut i32, usize, i32, usize, usize) -> *mut i32;
type ThreatQueryWithFortFn = unsafe extern "C" fn(usize, *mut i32, usize, u32, *const i32, usize, u32, usize, usize) -> *mut i32;
type ArmyThreatAtProvFn = unsafe extern "C" fn(usize, usize, usize, u8, u8) -> f32;
type StrengthEvalFn = unsafe extern "C" fn(usize, *mut i64, usize, *mut i32) -> *mut i64;
type UnitMoraleFn = unsafe extern "C" fn(usize, *mut i32, u8) -> *mut i32;
type ProvinceFortZocFn = unsafe extern "C" fn(usize) -> usize;
type FortZocBlockedFn = unsafe extern "C" fn(usize, usize, usize, u8) -> u8;
type SupplyLimitFn = unsafe extern "C" fn(usize, *mut i32, u64, usize, u8) -> *mut i32;
type CountryPrimitiveFn = unsafe extern "C" fn(usize) -> u8;
type CountryAccessFn = unsafe extern "C" fn(usize, u64, u8, u8, usize) -> u8;
type ArmyAccessFn = unsafe extern "C" fn(usize, usize, u8, u8, u8, u64, usize, u8, usize) -> u8;
type HostileTagAtFn = unsafe extern "C" fn(*mut u64, usize, u64, usize);
type MinIncomingEnemyDaysFn = unsafe extern "C" fn(usize, usize, i32) -> i32;

static ORIGINAL_AI_STAGE: Function<AiStageFn> = Function::new();
static ORIGINAL_THREAT_RATIO: Function<ThreatQueryFn> = Function::new();
static ORIGINAL_THREAT_SUM: Function<ThreatQueryFn> = Function::new();
static ORIGINAL_THREAT_QUERY_WITH_FORT: Function<ThreatQueryWithFortFn> = Function::new();
static ORIGINAL_ARMY_THREAT_AT_PROV: Function<ArmyThreatAtProvFn> = Function::new();
static ORIGINAL_STRENGTH_EVAL: Function<StrengthEvalFn> = Function::new();
static ORIGINAL_UNIT_MORALE: Function<UnitMoraleFn> = Function::new();
static ORIGINAL_FORT_ZOC: Function<ProvinceFortZocFn> = Function::new();
static ORIGINAL_FORT_ZOC_BLOCKED: Function<FortZocBlockedFn> = Function::new();
static ORIGINAL_SUPPLY_LIMIT: Function<SupplyLimitFn> = Function::new();
static ORIGINAL_COUNTRY_PRIMITIVE: Function<CountryPrimitiveFn> = Function::new();
static ORIGINAL_COUNTRY_ACCESS: Function<CountryAccessFn> = Function::new();
static ORIGINAL_ARMY_ACCESS: Function<ArmyAccessFn> = Function::new();
static ORIGINAL_HOSTILE_TAG_AT: Function<HostileTagAtFn> = Function::new();
static ORIGINAL_MIN_INCOMING_ENEMY_DAYS: Function<MinIncomingEnemyDaysFn> = Function::new();

/// Compares a fast-path answer against the unhooked original when checked mode
/// is active, automatically guarding nested hooks from re-entering cached paths.
#[inline]
fn check_with_original<T>(call_game: impl FnOnce() -> T, matches: impl FnOnce(&T) -> bool, describe: impl FnOnce(&T) -> String) {
    if speed::checked(&SPEED_UP) {
        let _cmp = CheckedCompareGuard::enter();
        let game = call_game();
        speed::compared(&SPEED_UP, matches(&game), || describe(&game));
    }
}

#[inline]
fn fort_zoc_for(snap: &ThreatSnapshot, idx: usize, province: Province) -> usize {
    snap.fort_zoc_or_compute(idx, || unsafe { ORIGINAL_FORT_ZOC.get()(province.addr()) })
}

#[called_by_game]
unsafe extern "C" fn ai_stage_hook(a0: usize, a1: usize) {
    let has_tasks = a0 != 0 && unsafe { *((a0 + AI_STAGE_LIST_COUNT) as *const i32) } > 0;
    let _guard = if !has_tasks {
        None
    } else if SNAPSHOT.is_active() {
        log_once!("threat-queries: reentrant ai_stage_hook while snapshot is already active");
        None
    } else {
        let m = eu4_harmony_core_native::hooked_memory();
        match unsafe { build_snapshot(&m) } {
            Some(snap) => {
                unsafe { prioritize_search_day_tasks(&m, a0, snap.countries, snap.country_count) };
                match SNAPSHOT.publish(snap) {
                    Ok(guard) => Some(guard),
                    Err(snap) => {
                        log_once!("threat-queries: reentrant ai_stage_hook while snapshot is already active");
                        SNAPSHOT.recycle(snap);
                        None
                    }
                }
            }
            None => None,
        }
    };
    unsafe { ORIGINAL_AI_STAGE.get()(a0, a1) };
}

#[called_by_game]
unsafe extern "C" fn threat_ratio_query(out: *mut i32, bucket_ptr: usize, max_days: i32, stamp_map: usize, ctx: usize) -> *mut i32 {
    if let Some(ours) = with_active_snapshot(|snap| {
        if stamp_map != snap.stamp_map_addr || !unsafe { eval_strength_fn_matches(snap, *((ctx + 0x10) as *const usize)) } {
            return None;
        }
        let (bucket_key, entries) = snap.bucket_entries(bucket_ptr)?;
        let m = eu4_harmony_core_native::hooked_memory();
        unsafe { eval_threat_ratio(&m, snap, bucket_key, entries, max_days, ctx) }
    }) {
        check_with_original(
            || {
                let mut game = 0i32;
                unsafe { ORIGINAL_THREAT_RATIO.get()(&mut game, bucket_ptr, max_days, stamp_map, ctx) };
                game
            },
            |&game| ours == game,
            |&game| format!("threat ratio bucket {bucket_ptr:#x} (max_days={max_days}): snapshot={ours}, game={game}"),
        );
        unsafe { *out = ours };
        return out;
    }
    unsafe { ORIGINAL_THREAT_RATIO.get()(out, bucket_ptr, max_days, stamp_map, ctx) }
}

#[called_by_game]
unsafe extern "C" fn threat_sum_query(out: *mut i32, bucket_ptr: usize, max_days: i32, stamp_map: usize, ctx: usize) -> *mut i32 {
    if let Some(ours) = with_active_snapshot(|snap| {
        if stamp_map != snap.stamp_map_addr || !unsafe { eval_strength_fn_matches(snap, *((ctx + 0x10) as *const usize)) } {
            return None;
        }
        let (_, entries) = snap.bucket_entries(bucket_ptr)?;
        let m = eu4_harmony_core_native::hooked_memory();
        unsafe { eval_threat_sum(&m, snap, entries, max_days, ctx) }
    }) {
        check_with_original(
            || {
                let mut game = 0i32;
                unsafe { ORIGINAL_THREAT_SUM.get()(&mut game, bucket_ptr, max_days, stamp_map, ctx) };
                game
            },
            |&game| ours == game,
            |&game| format!("threat sum bucket {bucket_ptr:#x} (max_days={max_days}): snapshot={ours}, game={game}"),
        );
        unsafe { *out = ours };
        return out;
    }
    unsafe { ORIGINAL_THREAT_SUM.get()(out, bucket_ptr, max_days, stamp_map, ctx) }
}

#[called_by_game]
unsafe extern "C" fn threat_query_with_fort_hook(
    threat_map: usize,
    out: *mut i32,
    buckets_ptr: usize,
    prov_id: u32,
    target_date: *const i32,
    unit: usize,
    scratch_pips: u32,
    eval_obj: usize,
    ratio_ctx: usize,
) -> *mut i32 {
    if !out.is_null() && buckets_ptr != 0 && !target_date.is_null() && eval_obj != 0 && ratio_ctx != 0 {
        if let Some((ours, max_days)) = with_active_snapshot(|snap| {
            if threat_map != snap.threat_map_addr
                || !unsafe { eval_both_fns_match(snap, eval_obj) }
                || !unsafe { eval_strength_fn_matches(snap, *((ratio_ctx + 0x10) as *const usize)) }
            {
                return None;
            }
            let buckets_begin = unsafe { *(buckets_ptr as *const usize) };
            let bucket_ptr = buckets_begin.wrapping_add((prov_id as usize).wrapping_mul(BUCKET_STRIDE));
            let (bucket_key, entries) = snap.bucket_entries(bucket_ptr)?;
            let target_raw = unsafe { *target_date };
            let max_days = if target_raw == snap.world_date_raw.wrapping_add(DATE_PLUS_100_DAYS_HOURS) {
                snap.world_plus_100_day - snap.threat_map_day
            } else {
                date_to_day(target_raw) - snap.threat_map_day
            };
            let m = eu4_harmony_core_native::hooked_memory();
            let ratio = unsafe { eval_threat_ratio(&m, snap, bucket_key, entries, max_days, ratio_ctx) }?;
            let prov_contrib = unsafe { eval_prov_threat_contrib(&m, snap, prov_id as usize, Unit::from_addr(unit), Some(eval_obj)) }?;
            Some((ratio.wrapping_add(prov_contrib), max_days))
        }) {
            check_with_original(
                || {
                    let mut game = 0i32;
                    unsafe {
                        ORIGINAL_THREAT_QUERY_WITH_FORT.get()(
                            threat_map,
                            &mut game,
                            buckets_ptr,
                            prov_id,
                            target_date,
                            unit,
                            scratch_pips,
                            eval_obj,
                            ratio_ctx,
                        );
                    }
                    game
                },
                |&game| ours == game,
                |&game| format!("threat query with fort prov {prov_id} (unit={unit:#x}, max_days={max_days}): snapshot={ours}, game={game}"),
            );
            unsafe { *out = ours };
            return out;
        }
    }
    unsafe { ORIGINAL_THREAT_QUERY_WITH_FORT.get()(threat_map, out, buckets_ptr, prov_id, target_date, unit, scratch_pips, eval_obj, ratio_ctx) }
}

#[called_by_game]
unsafe extern "C" fn army_threat_at_prov_hook(ai_agent: usize, unit: usize, province: usize, quarter_flag: u8, include_neutral_quarter: u8) -> f32 {
    if let (Some(unit_handle), Some(prov_handle)) = (Unit::from_addr(unit), Province::from_addr(province)) {
        if let Some((ours, prov_idx)) = with_active_snapshot(|snap| {
            let unit_idx = snap.unit_by_ptr.get(unit)?;
            let prov_idx = unsafe { snap.province_index(prov_handle) }?;
            let (bucket_key, entries) = snap.land_bucket_entries(prov_idx)?;
            let m = eu4_harmony_core_native::hooked_memory();
            let unit_str = snap.units[unit_idx as usize].strength(&m)?;
            let mut f = (unit_str as f32) * SCALE_Q15;
            if quarter_flag != 0 {
                f *= SCALE_020;
            }
            let scaled = f * 1000.0_f32 + 0.5_f32;
            let rounded = if f < 0.0_f32 { scaled.floor() } else { scaled };
            let self_strength = (f32_to_i32_cvtt(rounded) as f32) / 1000.0_f32;
            let max_days = snap.world_plus_100_day - snap.threat_map_day;
            let query = RatioQuery { query_unit: Some(unit_handle), include_neutral_quarter: include_neutral_quarter != 0, self_strength };
            let ratio = unsafe { eval_threat_ratio_parts(&m, snap, bucket_key, entries, max_days, query) }?;
            let prov_contrib = unsafe { eval_prov_threat_contrib(&m, snap, prov_idx, Some(unit_handle), None) }?;
            Some(((ratio.wrapping_add(prov_contrib) as f32) / 1000.0_f32, prov_idx))
        }) {
            check_with_original(
                || unsafe { ORIGINAL_ARMY_THREAT_AT_PROV.get()(ai_agent, unit, province, quarter_flag, include_neutral_quarter) },
                |&game| ours.to_bits() == game.to_bits(),
                |&game| format!("army threat at prov {prov_idx} (unit={unit:#x}, q={quarter_flag}, n={include_neutral_quarter}): snapshot={ours}, game={game}"),
            );
            return ours;
        }
    }
    unsafe { ORIGINAL_ARMY_THREAT_AT_PROV.get()(ai_agent, unit, province, quarter_flag, include_neutral_quarter) }
}

#[called_by_game]
unsafe extern "C" fn strength_eval_hook(eval_obj: usize, out_strength: *mut i64, unit: usize, in_out_pips: *mut i32) -> *mut i64 {
    if unit != 0 && !out_strength.is_null() && !in_out_pips.is_null() {
        if let Some((strength, pips)) = with_active_snapshot(|snap| {
            // Cache only live units anchored in the stage snapshot; transient
            // stack/heap units constructed during AI planning can reuse raw
            // addresses across evaluations within the same stage.
            let idx = snap.unit_by_ptr.get(unit)?;
            let m = eu4_harmony_core_native::hooked_memory();
            snap.units[idx as usize].strength_and_pips(&m)
        }) {
            let orig_pips = unsafe { *in_out_pips };
            let new_pips = orig_pips.max(pips);
            check_with_original(
                || {
                    let mut game_str = 0i64;
                    let mut game_pips = orig_pips;
                    unsafe { ORIGINAL_STRENGTH_EVAL.get()(eval_obj, &mut game_str, unit, &mut game_pips) };
                    (game_str, game_pips)
                },
                |&(game_str, game_pips)| strength == game_str && new_pips == game_pips,
                |&(game_str, game_pips)| format!("strength eval unit {unit:#x}: snapshot=({strength}, {new_pips}), game=({game_str}, {game_pips})"),
            );
            unsafe {
                *in_out_pips = new_pips;
                *out_strength = strength;
            }
            return out_strength;
        }
    }
    unsafe { ORIGINAL_STRENGTH_EVAL.get()(eval_obj, out_strength, unit, in_out_pips) }
}

#[called_by_game]
unsafe extern "C" fn unit_morale_hook(unit: usize, out: *mut i32, flag: u8) -> *mut i32 {
    if unit != 0 && !out.is_null() {
        if let Some(ours) = with_active_snapshot(|snap| {
            let idx = snap.unit_by_ptr.get(unit)?;
            Some(snap.units[idx as usize].morale_or_compute(flag, || {
                let mut val = 0i32;
                unsafe { ORIGINAL_UNIT_MORALE.get()(unit, &mut val, flag) };
                val
            }))
        }) {
            check_with_original(
                || {
                    let mut game = 0i32;
                    unsafe { ORIGINAL_UNIT_MORALE.get()(unit, &mut game, flag) };
                    game
                },
                |&game| ours == game,
                |&game| format!("unit morale unit {unit:#x} (flag={flag}): snapshot={ours}, game={game}"),
            );
            unsafe { *out = ours };
            return out;
        }
    }
    unsafe { ORIGINAL_UNIT_MORALE.get()(unit, out, flag) }
}

#[called_by_game]
unsafe extern "C" fn province_fort_zoc_hook(province: usize) -> usize {
    if let Some(prov) = Province::from_addr(province) {
        if let Some((ours, idx)) = with_active_snapshot(|snap| {
            let idx = unsafe { snap.province_index(prov) }?;
            Some((fort_zoc_for(snap, idx, prov), idx))
        }) {
            check_with_original(
                || unsafe { ORIGINAL_FORT_ZOC.get()(province) },
                |&game| ours == game,
                |&game| format!("province fort ZoC {province:#x} (idx={idx}): snapshot={ours:#x}, game={game:#x}"),
            );
            return ours;
        }
    }
    unsafe { ORIGINAL_FORT_ZOC.get()(province) }
}

#[called_by_game]
unsafe extern "C" fn fort_zoc_blocked_hook(unit: usize, to_prov: usize, from_prov: usize, check_route_history: u8) -> u8 {
    if unit != 0 {
        if let (Some(to_p), Some(from_p)) = (Province::from_addr(to_prov), Province::from_addr(from_prov)) {
            if let Some((ours, to_idx, from_idx)) = with_active_snapshot(|snap| {
                let unit_idx = snap.unit_by_ptr.get(unit)?;
                let to_idx = unsafe { snap.province_index(to_p) }?;
                let from_idx = unsafe { snap.province_index(from_p) }?;
                let m = eu4_harmony_core_native::hooked_memory();
                let to = ProvRef { idx: to_idx, prov: to_p };
                let from = ProvRef { idx: from_idx, prov: from_p };
                let ours = unsafe { eval_fort_zoc_blocked(&m, snap, unit_idx as usize, to, from, check_route_history, |i, p| fort_zoc_for(snap, i, p)) }?;
                Some((ours, to_idx, from_idx))
            }) {
                check_with_original(
                    || u8::from(unsafe { ORIGINAL_FORT_ZOC_BLOCKED.get()(unit, to_prov, from_prov, check_route_history) } != 0),
                    |&game| ours == game,
                    |&game| format!("fort ZoC blocked unit {unit:#x} ({from_idx}->{to_idx}, hist={check_route_history}): snapshot={ours}, game={game}"),
                );
                return ours;
            }
        }
    }
    unsafe { ORIGINAL_FORT_ZOC_BLOCKED.get()(unit, to_prov, from_prov, check_route_history) }
}

#[called_by_game]
unsafe extern "C" fn supply_limit_hook(province: usize, out: *mut i32, country_tag: u64, tooltip: usize, flag: u8) -> *mut i32 {
    if tooltip == 0 && !out.is_null() {
        if let Some(prov) = Province::from_addr(province) {
            if let Some((ours, hit, prov_idx, tag_idx)) = with_active_snapshot(|snap| {
                let prov_idx = unsafe { snap.province_index(prov) }?;
                let tag_idx = (country_tag >> 32) as i16;
                let key31 = pack_supply_limit_key(tag_idx, prov_idx, flag != 0)?;
                let (ours, hit) = if let Some(v) = snap.supply_limit.get(key31) {
                    (v, true)
                } else {
                    let mut v = 0i32;
                    unsafe { ORIGINAL_SUPPLY_LIMIT.get()(province, &mut v, country_tag, 0, flag) };
                    snap.supply_limit.insert(key31, v);
                    (v, false)
                };
                Some((ours, hit, prov_idx, tag_idx))
            }) {
                if hit {
                    check_with_original(
                        || {
                            let mut game = 0i32;
                            unsafe { ORIGINAL_SUPPLY_LIMIT.get()(province, &mut game, country_tag, 0, flag) };
                            game
                        },
                        |&game| ours == game,
                        |&game| format!("supply limit prov {prov_idx} (tag={tag_idx}, flag={flag}): cached={ours}, game={game}"),
                    );
                }
                unsafe { *out = ours };
                return out;
            }
        }
    }
    unsafe { ORIGINAL_SUPPLY_LIMIT.get()(province, out, country_tag, tooltip, flag) }
}

#[called_by_game]
unsafe extern "C" fn country_primitive_hook(country: usize) -> u8 {
    if let Some(c) = Country::from_addr(country) {
        if let Some((ours, idx)) = with_active_snapshot(|snap| {
            let idx = unsafe { c.tag_raw() }.index();
            let matches_table = idx >= 0 && (idx as usize) < snap.country_primitive.len() && unsafe { snap.country_at(idx) } == Some(c);
            if !matches_table {
                return None;
            }
            let slot = unsafe { snap.country_primitive.get_unchecked(idx as usize) };
            let cached = slot.load(Ordering::Relaxed);
            let ours = if cached != PRIMITIVE_UNSET {
                cached - 1
            } else {
                let val = u8::from(unsafe { ORIGINAL_COUNTRY_PRIMITIVE.get()(country) } != 0);
                slot.store(val + 1, Ordering::Relaxed);
                val
            };
            Some((ours, idx))
        }) {
            check_with_original(
                || u8::from(unsafe { ORIGINAL_COUNTRY_PRIMITIVE.get()(country) } != 0),
                |&game| ours == game,
                |&game| format!("country primitive {country:#x} (idx={idx}): snapshot={ours}, game={game}"),
            );
            return ours;
        }
    }
    unsafe { ORIGINAL_COUNTRY_PRIMITIVE.get()(country) }
}

#[called_by_game]
unsafe extern "C" fn country_access_hook(country: usize, target_tag: u64, p3: u8, p4: u8, tooltip: usize) -> u8 {
    if tooltip == 0 && country != 0 {
        if let Some((ours, hit, flags)) = with_active_snapshot(|snap| {
            let flags = u8::from(p3 != 0) | (u8::from(p4 != 0) << 1);
            let key = (country, target_tag, flags);
            let cached = WORKER_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                cache.sync_generation(snap.generation);
                cache.country_access.get(&key).copied()
            });
            let (ours, hit) = if let Some(v) = cached {
                (v, true)
            } else {
                let v = u8::from(unsafe { ORIGINAL_COUNTRY_ACCESS.get()(country, target_tag, p3, p4, 0) } != 0);
                WORKER_CACHE.with(|cell| {
                    let mut cache = cell.borrow_mut();
                    cache.sync_generation(snap.generation);
                    WorkerCache::insert_bounded(&mut cache.country_access, MAX_WORKER_COUNTRY_ACCESS_ENTRIES, key, v);
                });
                (v, false)
            };
            Some((ours, hit, flags))
        }) {
            if hit {
                check_with_original(
                    || u8::from(unsafe { ORIGINAL_COUNTRY_ACCESS.get()(country, target_tag, p3, p4, 0) } != 0),
                    |&game| ours == game,
                    |&game| format!("country access {country:#x} -> {target_tag:#x} (flags={flags}): cached={ours}, game={game}"),
                );
            }
            return ours;
        }
    }
    unsafe { ORIGINAL_COUNTRY_ACCESS.get()(country, target_tag, p3, p4, tooltip) }
}

#[called_by_game]
unsafe extern "C" fn army_access_hook(army: usize, province: usize, p3: u8, p4: u8, p5: u8, p6: u64, tooltip: usize, p8: u8, access_map: usize) -> u8 {
    if tooltip == 0 && army != 0 {
        if let Some(prov) = Province::from_addr(province) {
            enum AccessLookup {
                Plain { ours: u8, hit: bool, owner_idx: i16, prov_id: i32, flags: u8 },
                Special { ours: u8, hit: bool, prov_id: i32, flags: u8 },
            }
            if let Some(result) = with_active_snapshot(|snap| {
                // Cache only live armies anchored in the stage snapshot; transient
                // stack/heap units can reuse raw addresses within the same stage.
                let unit_idx = snap.unit_by_ptr.get(army)?;
                let prov_id = unsafe { prov.id_raw() };
                let norm_p6 = if (p6 >> 56) == 0 { 0 } else { p6 };
                let m = eu4_harmony_core_native::hooked_memory();
                // Fast process-wide shared path for plain land armies entering a
                // land province outside their own exempt retreat/location provinces.
                if norm_p6 == 0 && access_map == 0 && unsafe { is_land_province(prov) } {
                    if let ArmyAccessClass::Plain { owner_idx, return_prov, prev_prov, locked_loc } = unit_access_class(&snap.units[unit_idx as usize], &m) {
                        if p5 != 0 || (province != return_prov && province != prev_prov && Some(prov) != locked_loc) {
                            let plain_flags = u8::from(p3 != 0) | (u8::from(p8 != 0) << 1);
                            let key = ((owner_idx as u16 as u64) << 40) | ((prov_id as u32 as u64) << 8) | (plain_flags as u64);
                            let (ours, hit) = if let Some(v) = snap.plain_army_access.get(key) {
                                (u8::from(v), true)
                            } else {
                                let v = unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, 0, p8, 0) } != 0;
                                snap.plain_army_access.insert(key, v);
                                (u8::from(v), false)
                            };
                            return Some(AccessLookup::Plain { ours, hit, owner_idx, prov_id, flags: plain_flags });
                        }
                    }
                }
                let flags = u8::from(p3 != 0) | (u8::from(p4 != 0) << 1) | (u8::from(p5 != 0) << 2) | (u8::from(p8 != 0) << 3);
                let key = (army, prov_id, flags, norm_p6, access_map);
                let cached = WORKER_CACHE.with(|cell| {
                    let mut cache = cell.borrow_mut();
                    cache.sync_generation(snap.generation);
                    cache.army_access.get(&key).copied()
                });
                let (ours, hit) = if let Some(v) = cached {
                    (v, true)
                } else {
                    let v = u8::from(unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, 0, p8, access_map) } != 0);
                    WORKER_CACHE.with(|cell| {
                        let mut cache = cell.borrow_mut();
                        cache.sync_generation(snap.generation);
                        WorkerCache::insert_bounded(&mut cache.army_access, MAX_WORKER_SPECIAL_ARMY_ACCESS_ENTRIES, key, v);
                    });
                    (v, false)
                };
                Some(AccessLookup::Special { ours, hit, prov_id, flags })
            }) {
                match result {
                    AccessLookup::Plain { ours, hit, owner_idx, prov_id, flags } => {
                        if hit {
                            check_with_original(
                                || u8::from(unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, 0, p8, 0) } != 0),
                                |&game| ours == game,
                                |&game| {
                                    format!("plain army access owner {owner_idx} ({army:#x}) -> prov {prov_id} (flags={flags}): cached={ours}, game={game}")
                                },
                            );
                        }
                        return ours;
                    }
                    AccessLookup::Special { ours, hit, prov_id, flags } => {
                        if hit {
                            check_with_original(
                                || u8::from(unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, 0, p8, access_map) } != 0),
                                |&game| ours == game,
                                |&game| format!("army access {army:#x} -> prov {prov_id} (flags={flags}): cached={ours}, game={game}"),
                            );
                        }
                        return ours;
                    }
                }
            }
        }
    }
    unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, tooltip, p8, access_map) }
}

#[called_by_game]
unsafe extern "C" fn hostile_tag_at_hook(out_tag: *mut u64, army: usize, country_tag: u64, province: usize) {
    if let Some(prov) = Province::from_addr(province) {
        if let Some(idx) = with_active_snapshot(|snap| {
            let idx = unsafe { snap.province_index(prov) }?;
            ((snap.prov_unit_flags[idx] & (PROV_HAS_STANDING_LAND | PROV_HAS_INCOMING_LAND)) == 0).then_some(idx)
        }) {
            if !out_tag.is_null() {
                check_with_original(
                    || {
                        let orig = unsafe { *out_tag };
                        let mut game = orig;
                        unsafe { ORIGINAL_HOSTILE_TAG_AT.get()(&mut game, army, country_tag, province) };
                        (orig, game)
                    },
                    |&(orig, game)| game == orig,
                    |&(orig, game)| format!("hostile tag at prov {idx}: snapshot skipped ({orig:#x}), game wrote {game:#x}"),
                );
            }
            return;
        }
    }
    unsafe { ORIGINAL_HOSTILE_TAG_AT.get()(out_tag, army, country_tag, province) }
}

#[called_by_game]
unsafe extern "C" fn min_incoming_enemy_days_hook(army: usize, province: usize, min_regs: i32) -> i32 {
    if let Some(prov) = Province::from_addr(province) {
        if let Some(idx) = with_active_snapshot(|snap| {
            let idx = unsafe { snap.province_index(prov) }?;
            ((snap.prov_unit_flags[idx] & PROV_HAS_INCOMING_LAND) == 0).then_some(idx)
        }) {
            check_with_original(
                || unsafe { ORIGINAL_MIN_INCOMING_ENEMY_DAYS.get()(army, province, min_regs) },
                |&game| game == 10000,
                |&game| format!("min incoming enemy days prov {idx}: snapshot=10000, game={game}"),
            );
            return 10000;
        }
    }
    unsafe { ORIGINAL_MIN_INCOMING_ENEMY_DAYS.get()(army, province, min_regs) }
}

/// Returns `true` when `0x10d600` is guaranteed to do nothing (no other land
/// army stands in `province`), allowing `PROV_UNITS_SCAN_HOOK` to return early.
fn should_skip_prov_units_scan(province: usize, army: usize) -> bool {
    let Some(prov) = Province::from_addr(province) else {
        return false;
    };
    let units_addr = prov.units().addr();
    if let Some(idx) = with_active_snapshot(|snap| {
        let idx = unsafe { snap.province_index(prov) }?;
        let mut skip = (snap.prov_unit_flags[idx] & PROV_HAS_STANDING_LAND) == 0;
        if !skip {
            // Fast check for the common case where the only standing unit is `army` itself.
            let head = unsafe { *(units_addr as *const usize) };
            if head != 0 && unsafe { *(head as *const usize) } == army && unsafe { *((head + 0x10) as *const usize) } == 0 {
                skip = true;
            }
        }
        skip.then_some(idx)
    }) {
        check_with_original(
            || {
                let mut node = unsafe { *(units_addr as *const usize) };
                while node != 0 {
                    let u = unsafe { *(node as *const usize) };
                    node = unsafe { *((node + 0x10) as *const usize) };
                    if let Some(unit) = Unit::from_addr(u) {
                        if u != army && !unsafe { unit_is_fleet(unit) }.unwrap_or(true) {
                            return true;
                        }
                    }
                }
                false
            },
            |&has_other_land| !has_other_land,
            |_| format!("prov units scan prov {idx}: snapshot skipped but live land unit exists"),
        );
        return true;
    }
    false
}

replace_hook! {
    /// Passthrough wrapper for `0x10d600` (23 arguments) that returns early when
    /// no other land unit stands in `rcx` (`province`), and otherwise tail-jumps
    /// to the original with all register and stack arguments untouched.
    PROV_UNITS_SCAN_HOOK(ctx) => {
        if should_skip_prov_units_scan(ctx.rcx, ctx.rdx) {
            Replace::Return
        } else {
            Replace::Original
        }
    }
}

/// Checked, every snapshot query (threat queries, garrison-inclusive threat
/// queries, shared unit strength, unit morale, province fort ZoC, fort-ZoC edge
/// blocking, province supply limit, primitive-country, military access, and
/// empty-province army-search skips) is compared end-to-end against unhooked
/// vanilla game functions.
pub const SPEED_UP: SpeedUp = SpeedUp::new("threat-queries", "ai", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(AI_STAGE, "48 89 5c 24 10 48 89 74 24 20 55 57 41 54 41 56 41 57", "parallel AI stage", ai_stage_hook as AiStageFn, &ORIGINAL_AI_STAGE),
        Point::replace(
            THREAT_RATIO_QUERY,
            "48 8b c4 4c 89 48 20 44 89 40 18 48 89 50 10 48 89 48 08",
            "threat map army threat ratio query",
            threat_ratio_query as ThreatQueryFn,
            &ORIGINAL_THREAT_RATIO,
        ),
        Point::replace(
            THREAT_SUM_QUERY,
            "4c 8b dc 49 89 4b 08 53 48 81 ec 00 01 00 00",
            "threat map recruitment threat sum query",
            threat_sum_query as ThreatQueryFn,
            &ORIGINAL_THREAT_SUM,
        ),
        Point::replace(
            THREAT_QUERY_WITH_FORT_FN,
            "48 89 6c 24 20 56 41 56 41 57 48 83 ec 60 80 79 74 00",
            "threat map army threat query with province garrison",
            threat_query_with_fort_hook as ThreatQueryWithFortFn,
            &ORIGINAL_THREAT_QUERY_WITH_FORT,
        ),
        Point::replace(
            ARMY_THREAT_AT_PROV_FN,
            "48 89 5c 24 10 48 89 4c 24 08 55 56 57 48 81 ec 90 00 00 00",
            "army search province threat query",
            army_threat_at_prov_hook as ArmyThreatAtProvFn,
            &ORIGINAL_ARMY_THREAT_AT_PROV,
        ),
        Point::replace(
            FORT_ZOC_BLOCKED_FN,
            "48 89 5c 24 18 48 89 54 24 10 55 56 57 41 54 41 55 41 56 41 57",
            "army fort ZoC edge block check",
            fort_zoc_blocked_hook as FortZocBlockedFn,
            &ORIGINAL_FORT_ZOC_BLOCKED,
        ),
        Point::replace(
            SUPPLY_LIMIT_FN.rva(),
            "48 89 5c 24 18 48 89 54 24 10 48 89 4c 24 08 55 56 57",
            "province supply limit query",
            supply_limit_hook as SupplyLimitFn,
            &ORIGINAL_SUPPLY_LIMIT,
        ),
        Point::replace(
            STRENGTH_EVAL_FN,
            "48 89 5c 24 10 48 89 6c 24 20 4c 89 44 24 18 56 57 41 56",
            "AI cached unit strength evaluator",
            strength_eval_hook as StrengthEvalFn,
            &ORIGINAL_STRENGTH_EVAL,
        ),
        Point::replace(
            UNIT_MORALE_FN.rva(),
            "48 89 5c 24 18 55 56 57 48 83 ec 20 48 8b 41 38",
            "unit morale calculation",
            unit_morale_hook as UnitMoraleFn,
            &ORIGINAL_UNIT_MORALE,
        ),
        Point::replace(
            PROVINCE_FORT_ZOC_FN,
            "40 53 4c 8b 91 b8 00 00 00 33 db 48 8b 81 c0 00 00 00",
            "province highest-fort ZoC lookup",
            province_fort_zoc_hook as ProvinceFortZocFn,
            &ORIGINAL_FORT_ZOC,
        ),
        Point::replace(
            COUNTRY_PRIMITIVE_FN,
            "40 53 48 83 ec 20 48 8b d9 48 8d 05 60 78 bc 01",
            "country primitive check",
            country_primitive_hook as CountryPrimitiveFn,
            &ORIGINAL_COUNTRY_PRIMITIVE,
        ),
        Point::replace(
            COUNTRY_ACCESS_FN,
            "48 89 5c 24 18 48 89 54 24 10 55 56 57 41 54 41 55",
            "country military access check",
            country_access_hook as CountryAccessFn,
            &ORIGINAL_COUNTRY_ACCESS,
        ),
        Point::replace(
            CAN_ENTER.rva(),
            "48 89 5c 24 08 48 89 6c 24 10 56 57 41 56 48 83 ec 70",
            "army province access query",
            army_access_hook as ArmyAccessFn,
            &ORIGINAL_ARMY_ACCESS,
        ),
        Point::replace(
            HOSTILE_TAG_AT_FN,
            "48 89 54 24 10 48 89 4c 24 08 53 55 56 57 41 54",
            "AI hostile army tag probe at province",
            hostile_tag_at_hook as HostileTagAtFn,
            &ORIGINAL_HOSTILE_TAG_AT,
        ),
        Point::replace(
            MIN_INCOMING_ENEMY_DAYS_FN,
            "44 89 44 24 18 55 56 41 54 41 55 41 57 48 83 ec 50",
            "AI incoming enemy arrival days probe",
            min_incoming_enemy_days_hook as MinIncomingEnemyDaysFn,
            &ORIGINAL_MIN_INCOMING_ENEMY_DAYS,
        ),
        Point::replace_hook(
            PROV_UNITS_SCAN_FN,
            "48 89 5c 24 18 4c 89 4c 24 20 48 89 4c 24 08 55 56 57",
            "AI province standing land-unit aggregator",
            &PROV_UNITS_SCAN_HOOK,
        ),
        Point::keep(0x75b543, "48 8d 0d b6 04 cd 01 e8 91 9b a3 ff", "AI phase updates global threat map").uses(&[THREAT_MAP]),
        Point::keep(0x77d8c4, "83 79 14 00 0f 84 6a 02 00 00", "AI stage task list count").uses(&[AI_STAGE_LIST_COUNT]),
        Point::keep(0x78616f, "48 8b 40 08 48 8b 3c c8", "AI stage task list data").uses(&[AI_STAGE_LIST_DATA]),
        Point::keep(0x1950e6, "80 79 74 00 48 8b e9 0f 84 fc 02 00 00", "threat map initialized flag").uses(&[THREAT_MAP_INITIALIZED]),
        Point::keep(0x1952ab, "4c 8d 75 18 44 0f b7 c6 49 8b d6 e8 45 01 00 00", "threat map naval buckets offset").uses(&[THREAT_MAP_NAVAL]),
        Point::keep(0x195325, "48 8b 7d 38 48 8b 1f 48 3b df 0f 84", "threat map stamps head offset").uses(&[THREAT_MAP_STAMPS + 8]),
        Point::keep(0x177f07, "ff 90 88 00 00 00 33 ff 84 c0", "unit is-fleet vtable slot").uses(&[UNIT_IS_FLEET_SLOT]),
        Point::keep(0x177f32, "40 38 b8 09 01 00 00 74 04", "terrain inland sea flag").uses(&[TERRAIN_INLAND_SEA]),
        Point::keep(0x199d79, "66 42 83 7c c0 1c 00 75 51", "country relation friendly count").uses(&[COUNTRY_RELATION_FRIENDLY]),
        Point::keep(0x177ff1, "48 8b 88 d8 00 00 00 8b 79 50 03 79 4c", "fleet strength leader fire and shock pips").uses(&[
            Unit::LEADER,
            Leader::FIRE,
            Leader::SHOCK,
        ]),
        Point::keep(0x75b791, "49 8b 46 20 48 c1 e8 20 48 0f bf c8", "AI country tag index in AI phase").uses(&[AI_COUNTRY_TAG]),
        Point::keep(0x784449, "f2 0f 10 87 88 00 00 00 66 0f 2f 80 88 00 00 00", "AI task EMA time sort comparator").uses(&[AI_EMA_TIME]),
        Point::keep(DATE_YEAR_FN, "44 8b 01 41 b9 01 00 00 00 41 81 e8 c0 55 9c 02", "date year helper").uses(&[DATE_EPOCH_HOURS as usize]),
        Point::keep(DATE_DAY_OF_YEAR_FN, "48 83 ec 28 44 8b 11 41 81 ea c0 55 9c 02", "date day-of-year helper").uses(&[DATE_EPOCH_HOURS as usize]),
        Point::keep(0x1021a5, "f3 0f 59 15 93 f3 cb 01", "army threat quarter-flag 0.2x scale"),
        Point::keep(0x1021d0, "81 c1 60 09 00 00", "army threat +100-day horizon offset").uses(&[DATE_PLUS_100_DAYS_HOURS as usize]),
        Point::keep(0x198d7b, "41 ff 51 10", "threat query province garrison vtable slot").uses(&[PROV_THREAT_VTABLE_SLOT]),
        Point::keep(0x198db5, "48 c1 e1 0f 4c 8b 00 48 8b c1 48 99 49 81 c0 47 01 00 00 49 f7 f8", "threat query garrison ratio shift and denominator bias")
            .uses(&[PROV_THREAT_SHIFT, PROV_THREAT_DENOM_BIAS]),
        Point::keep(FLEET_STRENGTH, "48 89 5c 24 18 44 88 4c 24 20 48 89 54 24 10 48 89 4c 24 08", "fleet strength evaluation"),
        Point::keep(POTENTIAL_ALLY_FN, "48 89 6c 24 18 48 89 74 24 20 57 48 83 ec 20 48 8b 41 20", "threat query potential ally check"),
        Point::keep(PROV_THREAT_EVAL_FN, "48 89 5c 24 10 4c 89 44 24 18 57 48 83 ec 30 48 8b f9", "AI cached province garrison threat evaluator"),
        Point::keep(THREAD_EVAL_OBJ_FN, "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20 57 48 83 ec 30", "per-thread AI threat evaluator accessor"),
        Point::keep(UNIT_IS_EXILED_FN, "40 53 48 83 ec 20 48 8b 01 48 8b d9 ff 90 80 00 00 00", "unit exiled check"),
        Point::keep(UNIT_HIRED_TAG_FN, "48 89 5c 24 18 56 48 83 ec 20 80 3d bb 73 19 02 00", "hired army military tag getter"),
        Point::keep(PROVINCE_HAS_HOSTILE_FORT_FN, "48 8b 91 b0 03 00 00 48 8b 81 b8 03 00 00 48 2b c2", "province hostile fort check"),
        Point::keep(0x198cc9, "48 8d 4d 70", "threat map last-update date field").uses(&[THREAT_MAP_DATE]),
        Point::keep(0xd452cb, "ff 90 80 00 00 00 84 c0", "unit is-army vtable slot").uses(&[UNIT_IS_ARMY_SLOT]),
        Point::keep(0xd452ef, "ff 90 90 00 00 00 84 c0 74 1b 48 8b 03 48 8b cb ff 50 60", "unit is-hired and as-army vtable slots")
            .uses(&[UNIT_IS_HIRED_SLOT, UNIT_AS_ARMY_SLOT]),
        Point::keep(0xd45320, "4c 8b a3 f8 00 00 00 4c 8b ab f0 00 00 00", "unit return and previous province fields")
            .uses(&[UNIT_RETURN_PROV, UNIT_PREV_PROV]),
        Point::keep(0xd45486, "0f b6 88 2a 02 00 00 80 e1 01", "province geometry ZoC bypass flag").uses(&[GEOM_ZOC_BYPASS]),
        Point::keep(0xd45756, "80 bd d8 2d 00 00 00", "province active fort flag").uses(&[PROV_HAS_ACTIVE_FORT]),
        Point::keep(0xd45808, "4c 8b a5 b8 00 00 00 48 8b 9d c0 00 00 00", "province ZoC fort list fields").uses(&[PROV_ZOC_FORTS_BEGIN, PROV_ZOC_FORTS_END]),
        Point::keep(0x1a2363, "48 8b 8f d8 00 00 00 8b 51 40", "army leader type field").uses(&[Unit::LEADER, Leader::KIND]),
        Point::keep(0x1a245a, "80 bf 06 02 00 00 00", "army locked-location exemption flag").uses(&[UNIT_LOCKED_EXEMPT]),
    ]
}

#[cfg(test)]
mod tests {
    use super::access_zoc::{resolve_route_r13, summarize_route_walk};
    use super::snapshot::{compact_buckets_into, CompactEntry, LiveUnit, FORT_ZOC_UNSET, MORALE_UNSET};
    use super::tables::{
        build_pow_table, game_pow_weight, hash_u64, in_checked_compare, round_threat_ratio, round_threat_sum, schedule_priority, CachedBucketRatio,
        LiveIdTable, PtrIndexTable, SharedBoolCache, SharedI32Cache,
    };
    use super::*;
    use eu4_harmony_core_native::objects::CountryManager;
    use std::sync::{
        atomic::{AtomicI64, AtomicUsize},
        OnceLock,
    };

    #[test]
    fn pow_table_matches_game_unrolled_loop_bit_for_bit() {
        let table = build_pow_table();
        for (fi, &factor) in [0.75_f32, 0.5_f32].iter().enumerate() {
            for (si, &shifted) in [false, true].iter().enumerate() {
                for (d, &actual) in table[fi][si].iter().enumerate() {
                    let expected = game_pow_weight(factor, d as u8, shifted);
                    assert_eq!(actual.to_bits(), expected.to_bits(), "factor={factor} shifted={shifted} d={d}");
                }
            }
        }
        assert_eq!(table[0][1][0], 1.0_f32);
        assert_eq!(table[1][1][0], 1.0_f32);
        assert_eq!(table[0][1][1], 0.875_f32);
        assert_eq!(table[1][1][1], 0.75_f32);
    }

    #[test]
    fn rounding_matches_game_positive_negative_overflow_and_nan_cases() {
        assert_eq!(round_threat_ratio(10.0, 5.0, 0.0), 1_000_000_000);
        assert_eq!(round_threat_ratio(10.0, 5.0, -1.0), 1_000_000_000);
        assert_eq!(round_threat_ratio(0.0, 0.0, 10.0), 0);
        assert_eq!(round_threat_ratio(5.0, 5.0, 5.0), 500);
        assert_eq!(round_threat_ratio(-1.0, 0.0, 2.0), -500);
        assert_eq!(round_threat_ratio(1.0e12, 0.0, 1.0), i32::MIN);
        assert_eq!(round_threat_ratio(f32::NAN, 0.0, 1.0), i32::MIN);
        assert_eq!(round_threat_sum(0.0), 0);
        assert_eq!(round_threat_sum(1.2346), 1235);
        assert_eq!(round_threat_sum(-1.2346), -1235);
        assert_eq!(round_threat_sum(1.0e12), i32::MIN);
        assert_eq!(round_threat_sum(f32::NAN), i32::MIN);
    }

    #[test]
    fn flat_tables_insert_lookup_and_reset_cleanly() {
        let mut live = LiveIdTable::default();
        live.reset(4);
        live.insert(1, 7, 10);
        live.insert(2, 2, 20);
        assert_eq!(live.get(1), Some((7, 10)));
        assert_eq!(live.get(2), Some((2, 20)));
        assert_eq!(live.get(99), None);

        live.reset(4);
        assert_eq!(live.get(1), None);

        let mut ptrs = PtrIndexTable::default();
        ptrs.reset(4);
        ptrs.insert(0x1000, 3);
        ptrs.insert(0x2000, 4);
        assert_eq!(ptrs.get(0x1000), Some(3));
        assert_eq!(ptrs.get(0x2000), Some(4));
        assert_eq!(ptrs.get(0x3000), None);
        assert_eq!(ptrs.get(0), None);
    }

    #[test]
    fn compact_buckets_strips_stale_entries_and_preserves_order() {
        #[repr(C)]
        struct RawEntry {
            days: i16,
            dist: u8,
            stamp: u8,
            id_lo: u32,
            id_hi: u32,
            quarter: u8,
            pad: [u8; 3],
        }
        #[repr(C)]
        struct RawBucket {
            begin: usize,
            end: usize,
            cap: usize,
        }
        let b0_entries = [
            RawEntry { days: 5, dist: 2, stamp: 7, id_lo: 1, id_hi: 0, quarter: 0, pad: [0; 3] },
            RawEntry { days: 3, dist: 1, stamp: 6, id_lo: 1, id_hi: 0, quarter: 1, pad: [0; 3] }, // stale stamp
            RawEntry { days: 9, dist: 4, stamp: 2, id_lo: 2, id_hi: 0, quarter: 1, pad: [0; 3] },
            RawEntry { days: 1, dist: 0, stamp: 1, id_lo: 99, id_hi: 0, quarter: 0, pad: [0; 3] }, // missing unit
        ];
        let buckets = [
            RawBucket { begin: b0_entries.as_ptr() as usize, end: unsafe { b0_entries.as_ptr().add(b0_entries.len()) } as usize, cap: 0 },
            RawBucket { begin: 0, end: 0, cap: 0 },
        ];
        let mut live = LiveIdTable::default();
        live.reset(4);
        live.insert(1u64, 7u8, 10u32);
        live.insert(2u64, 2u8, 20u32);

        let begin = buckets.as_ptr() as usize;
        let end = unsafe { buckets.as_ptr().add(buckets.len()) } as usize;
        let mut offsets = Vec::new();
        let mut compact = Vec::new();
        unsafe { compact_buckets_into(begin, end, &live, &mut offsets, &mut compact) };
        assert_eq!(offsets, vec![0, 2, 2]);
        assert_eq!(compact.len(), 2);
        assert_eq!((compact[0].days, compact[0].dist, compact[0].quarter_flag, compact[0].unit_idx), (5, 2, 0, 10));
        assert_eq!((compact[1].days, compact[1].dist, compact[1].quarter_flag, compact[1].unit_idx), (9, 4, 1, 20));
    }

    #[test]
    fn schedule_priority_boosts_search_day_war_countries_above_off_day_peers() {
        let war_search = schedule_priority(4.0, true, true);
        let peace_search = schedule_priority(4.0, true, false);
        let war_off = schedule_priority(8.0, false, true);
        assert!(war_search > war_off, "4ms EMA on search day at war ({war_search}) outranks 8ms off-day ({war_off})");
        assert!(peace_search > schedule_priority(4.0, false, false));
        assert_eq!(schedule_priority(f64::NAN, true, true), 0.0);
        assert_eq!(schedule_priority(-1.0, true, true), 0.0);
    }

    #[test]
    fn country_carray_list_and_count_reads_i32_count_regardless_of_high_heap_address() {
        #[repr(C, align(8))]
        struct FakeManager {
            _pad: [u8; 0x118],
            data: usize,
            capacity: i32,
            count: i32,
        }
        let mgr = FakeManager { _pad: [0; 0x118], data: 0x0000_7ff0_1234_0000, capacity: 1024, count: 950 };
        let got = CountryManager::from_addr(&mgr as *const FakeManager as usize).and_then(|cm| unsafe { cm.list_and_count_raw() });
        assert_eq!(got, Some((0x0000_7ff0_1234_0000, 950)));

        let empty = FakeManager { _pad: [0; 0x118], data: 0x0000_0100_0000_0000, capacity: 16, count: 0 };
        assert_eq!(CountryManager::from_addr(&empty as *const FakeManager as usize).and_then(|cm| unsafe { cm.list_and_count_raw() }), None);
        assert_eq!(CountryManager::from_addr(0).and_then(|cm| unsafe { cm.list_and_count_raw() }), None);
    }

    #[test]
    fn date_to_day_matches_game_year_plus_doy_formula() {
        fn game_formula(raw: i32) -> i32 {
            let r10 = raw.wrapping_sub(DATE_EPOCH_HOURS);
            let adj = i32::from(r10 < 0 && (r10.wrapping_neg() % 24) != 0);
            (r10 / 24) - adj
        }
        let samples = [
            DATE_EPOCH_HOURS,
            DATE_EPOCH_HOURS + 1,
            DATE_EPOCH_HOURS + 23,
            DATE_EPOCH_HOURS + 24,
            DATE_EPOCH_HOURS - 1,
            DATE_EPOCH_HOURS - 23,
            DATE_EPOCH_HOURS - 24,
            DATE_EPOCH_HOURS - 25,
            DATE_EPOCH_HOURS + 1444 * 365 * 24 + 314 * 24,
            DATE_EPOCH_HOURS + 1780 * 365 * 24 + 181 * 24,
            DATE_EPOCH_HOURS + 1780 * 365 * 24 + 181 * 24 + DATE_PLUS_100_DAYS_HOURS,
        ];
        for &raw in &samples {
            assert_eq!(date_to_day(raw), game_formula(raw), "raw={raw:#x}");
        }
        let d0 = DATE_EPOCH_HOURS + 1780 * 365 * 24;
        assert_eq!(date_to_day(d0 + DATE_PLUS_100_DAYS_HOURS) - date_to_day(d0), 100);
    }

    #[test]
    fn route_walk_summary_matches_exact_per_from_prov_resolution() {
        let nodes = [(10i32, 0usize), (20, 1), (30, 2), (30, 3)];
        let (r12, first, second) = summarize_route_walk(4, Some(5), 0xaaa, |idx| nodes[idx - 1], |id| Some(((id as usize) * 1000, id == 20))).unwrap();
        assert_eq!(r12, 20_000);
        assert_eq!(first, 30_000);
        assert_eq!(second, 20_000);
        assert_eq!(resolve_route_r13(first, second, 30_000, 0xbbb), 20_000);
        assert_eq!(resolve_route_r13(first, second, 20_000, 0xbbb), 30_000);
        assert_eq!(resolve_route_r13(first, second, 99_000, 0xbbb), 30_000);

        let (r12, first, second) = summarize_route_walk(0, Some(7), 0xaaa, |idx| nodes[idx - 1], |id| Some(((id as usize) * 1000, true))).unwrap();
        assert_eq!(r12, 7_000);
        assert_eq!(resolve_route_r13(first, second, 7_000, 0xbbb), 0xbbb);
        assert_eq!(resolve_route_r13(first, second, 9_000, 0xbbb), 7_000);

        assert_eq!(summarize_route_walk(1, None, 0xaaa, |_| (10, 1), |id| Some(((id as usize) * 1000, false))), None);
    }

    #[test]
    fn shared_lockfree_caches_store_lookup_handle_collisions_and_reset() {
        let mut bools = SharedBoolCache::default();
        bools.reset(16);
        assert_eq!(bools.get(0), None);
        assert_eq!(bools.get(0x1234), None);
        // Key 0 must round-trip both false and true without colliding with the empty slot sentinel (0).
        bools.insert(0, false);
        assert_eq!(bools.get(0), Some(false));
        bools.insert(0, true);
        assert_eq!(bools.get(0), Some(true));
        bools.insert(0x1234, true);
        bools.insert(0x5678, false);
        assert_eq!(bools.get(0x1234), Some(true));
        assert_eq!(bools.get(0x5678), Some(false));
        assert_eq!(bools.get(0x9abc), None);
        // Two distinct keys sharing primary bucket `h0` must both fit in the 2-way probe pair.
        let h0 = hash_u64(1) & 15;
        let colliding = (2u64..).find(|&k| (hash_u64(k) & 15) == h0).unwrap();
        bools.reset(16);
        bools.insert(1, true);
        bools.insert(colliding, false);
        assert_eq!(bools.get(1), Some(true));
        assert_eq!(bools.get(colliding), Some(false));
        bools.reset(16);
        assert_eq!(bools.get(0x1234), None);
        assert_eq!(bools.get(1), None);

        let mut ints = SharedI32Cache::default();
        ints.reset(16);
        // Key 0 with 0, -1, and i32::MIN must not alias the empty slot sentinel (0).
        assert_eq!(ints.get(0), None);
        ints.insert(0, 0);
        assert_eq!(ints.get(0), Some(0));
        ints.insert(0, -1);
        assert_eq!(ints.get(0), Some(-1));
        ints.insert(0, i32::MIN);
        assert_eq!(ints.get(0), Some(i32::MIN));
        let k1 = pack_supply_limit_key(12, 151, false).unwrap();
        let k2 = pack_supply_limit_key(12, 151, true).unwrap();
        assert_ne!(k1, k2);
        assert_eq!(pack_supply_limit_key(-1, 151, false), None);
        assert_eq!(pack_supply_limit_key(8_192, 151, false), None);
        assert_eq!(pack_supply_limit_key(1, 131_072, false), None);
        ints.insert(k1, 42_500);
        ints.insert(k2, -1_250);
        assert_eq!(ints.get(k1), Some(42_500));
        assert_eq!(ints.get(k2), Some(-1_250));
        // Guaranteed 2-way collision on a 2-slot cache.
        let h0_int = hash_u64(7) & 1;
        let colliding_int = (8u32..).find(|&k| (hash_u64(k as u64) & 1) == h0_int).unwrap();
        ints.reset(2);
        ints.insert(7, 111);
        ints.insert(colliding_int, -222);
        assert_eq!(ints.get(7), Some(111));
        assert_eq!(ints.get(colliding_int), Some(-222));
        ints.reset(16);
        assert_eq!(ints.get(k1), None);
    }

    #[test]
    fn worker_cache_switches_owners_evicts_bounded_maps_and_releases_on_world_change() {
        #[repr(C)]
        struct EnemyEntry {
            id: i32,
            _pad: [u32; 3],
        }
        let enemies_a = [EnemyEntry { id: 3, _pad: [0; 3] }, EnemyEntry { id: 70, _pad: [0; 3] }];
        let enemies_b = [EnemyEntry { id: 5, _pad: [0; 3] }];

        let mut cache = WorkerCache::default();
        unsafe { cache.sync_owner_enemies(1, 10, enemies_a.as_ptr() as usize, enemies_a.len() as i32) };
        assert!(cache.is_enemy(3));
        assert!(cache.is_enemy(70));
        assert!(!cache.is_enemy(5));
        assert!(!cache.is_enemy(-1));

        cache.ratio_cache.insert((1, 100, 0), CachedBucketRatio { enemy_sum: 1.0, friendly_sum: 2.0, own_units: [None; 4], own_count: 0 });
        // Same owner & generation preserves ratio_cache and bitset.
        unsafe { cache.sync_owner_enemies(1, 10, enemies_b.as_ptr() as usize, enemies_b.len() as i32) };
        assert_eq!(cache.ratio_cache.len(), 1);
        assert!(cache.is_enemy(70));

        // Switching owner clears ratio_cache and rebuilds enemy_bits cleanly.
        unsafe { cache.sync_owner_enemies(1, 11, enemies_b.as_ptr() as usize, enemies_b.len() as i32) };
        assert!(cache.ratio_cache.is_empty());
        assert!(!cache.is_enemy(3));
        assert!(!cache.is_enemy(70));
        assert!(cache.is_enemy(5));

        // Bounded insert clears at cap instead of growing without bound.
        for i in 0..4i16 {
            WorkerCache::insert_bounded(&mut cache.ally, 2, (10, i), true);
        }
        assert!(cache.ally.len() <= 2);

        // Changing world generation releases backing heap buffers completely.
        let next_world = cache.world_gen.wrapping_add(1);
        cache.sync_generation_with_world(2, next_world);
        assert!(!cache.active_owner_valid);
        assert_eq!(cache.enemy_bits.capacity(), 0);
        assert_eq!(cache.ratio_cache.capacity(), 0);
        assert_eq!(cache.ally.capacity(), 0);
    }

    #[test]
    fn snapshot_bucket_lookup_lazy_atomics_and_checked_compare_guard_work_in_process() {
        let snap = ThreatSnapshot {
            land_begin: 0x1000,
            land_end: 0x1000 + 2 * BUCKET_STRIDE,
            land_offsets: vec![0, 1, 1],
            land_entries: vec![CompactEntry { days: 4, dist: 1, quarter_flag: 0, unit_idx: 0 }],
            naval_begin: 0x2000,
            naval_end: 0x2000 + BUCKET_STRIDE,
            naval_offsets: vec![0, 1],
            naval_entries: vec![CompactEntry { days: 2, dist: 0, quarter_flag: 1, unit_idx: 0 }],
            fort_zoc: vec![AtomicUsize::new(FORT_ZOC_UNSET)],
            units: vec![LiveUnit {
                unit: Unit::from_addr(0x5000).unwrap(),
                owner_idx: 1,
                owner_is_special: false,
                owner_can_shift: true,
                factor_idx: 0,
                is_fleet: OnceLock::new(),
                strength_and_pips: OnceLock::new(),
                morale: [AtomicI64::new(MORALE_UNSET), AtomicI64::new(MORALE_UNSET)],
                access_class: OnceLock::new(),
                fort_zoc: OnceLock::new(),
                route_walk: OnceLock::new(),
            }],
            ..ThreatSnapshot::default()
        };

        let (land_key, land_entries) = snap.bucket_entries(0x1000).unwrap();
        assert_eq!(land_key, 0);
        assert_eq!(land_entries.len(), 1);
        assert!(snap.bucket_entries(0x1001).is_none());

        let (naval_key, naval_entries) = snap.bucket_entries(0x2000).unwrap();
        assert_eq!(naval_key, 0x8000_0000);
        assert_eq!(naval_entries.len(), 1);

        let mut fort_calls = 0usize;
        assert_eq!(
            snap.fort_zoc_or_compute(0, || {
                fort_calls += 1;
                0xdead_beef
            }),
            0xdead_beef
        );
        assert_eq!(
            snap.fort_zoc_or_compute(0, || {
                fort_calls += 1;
                0
            }),
            0xdead_beef
        );
        assert_eq!(fort_calls, 1);

        let mut morale_calls = 0usize;
        assert_eq!(
            snap.units[0].morale_or_compute(0, || {
                morale_calls += 1;
                3500
            }),
            3500
        );
        assert_eq!(
            snap.units[0].morale_or_compute(0, || {
                morale_calls += 1;
                0
            }),
            3500
        );
        assert_eq!(
            snap.units[0].morale_or_compute(1, || {
                morale_calls += 1;
                4100
            }),
            4100
        );
        assert_eq!(morale_calls, 2);

        // CheckedCompareGuard nests cleanly and suppresses nested snapshot reads.
        assert!(!in_checked_compare());
        {
            let _outer = CheckedCompareGuard::enter();
            assert!(in_checked_compare());
            {
                let _inner = CheckedCompareGuard::enter();
                assert!(in_checked_compare());
            }
            assert!(in_checked_compare());
        }
        assert!(!in_checked_compare());
    }
}
