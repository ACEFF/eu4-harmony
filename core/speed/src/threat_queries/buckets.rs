//! Threat-map bucket ratio, threat-sum, and province-garrison contribution
//! evaluators reading from an immutable [`super::snapshot::ThreatSnapshot`].
use super::snapshot::{unit_is_fleet, unit_owner_tag, CompactEntry, ThreatSnapshot, PROV_THREAT_UNSET, PROV_THREAT_VTABLE_SLOT};
use super::tables::{
    round_q15_milli, round_threat_ratio, round_threat_sum, CachedBucketRatio, WorkerCache, MAX_WORKER_ALLY_ENTRIES, POW_TABLE, SCALE_001, SCALE_Q15,
    WORKER_CACHE,
};
use eu4_harmony_core_native::objects::{Country, Province};
use std::sync::atomic::Ordering;

/// Per-thread AI threat evaluator accessor (`0x178530`).
pub(super) const THREAD_EVAL_OBJ_FN: usize = 0x178530;
/// Pure neutral-country friendliness check called when `param_5[1] != 0`.
pub(super) const POTENTIAL_ALLY_FN: usize = 0x197540;

pub(super) const PROV_THREAT_SHIFT: usize = 0xf;
pub(super) const PROV_THREAT_DENOM_BIAS: usize = 0x147;
pub(super) const COUNTRY_TAG_INDEX: usize = Country::TAG + 4;
pub(super) const COUNTRY_RELATION_FRIENDLY: usize = 0x1c;

type StrengthEvalFn = unsafe extern "C" fn(usize, *mut i64, usize, *mut i32) -> *mut i64;

#[derive(Clone, Copy)]
pub(super) struct RatioQuery {
    pub(super) query_unit: usize,
    pub(super) include_neutral_quarter: bool,
    pub(super) self_strength: f32,
}

#[inline]
unsafe fn call_potential_ally(
    m: &eu4_harmony_core_native::memory::Memory,
    q_country: usize,
    target_idx: i16,
    countries: usize,
    country_count: usize,
) -> Option<bool> {
    if target_idx < 0 || (target_idx as usize) >= country_count || countries == 0 {
        return None;
    }
    let target_country = unsafe { *((countries + (target_idx as usize) * 8) as *const usize) };
    if target_country == 0 {
        return None;
    }
    type PotentialAlly = unsafe extern "C" fn(usize, usize) -> u8;
    let f: PotentialAlly = unsafe { std::mem::transmute(m.at(POTENTIAL_ALLY_FN)) };
    let val = unsafe { f(q_country, target_country) };
    Some(val != 0)
}

#[inline]
pub(super) unsafe fn eval_strength_fn_matches(snap: &ThreatSnapshot, eval_obj: usize) -> bool {
    if eval_obj == 0 {
        return false;
    }
    let vtable = unsafe { *(eval_obj as *const usize) };
    vtable != 0 && unsafe { *((vtable + 8) as *const usize) } == snap.strength_fn_addr
}

#[inline]
pub(super) unsafe fn eval_both_fns_match(snap: &ThreatSnapshot, eval_obj: usize) -> bool {
    if eval_obj == 0 {
        return false;
    }
    let vtable = unsafe { *(eval_obj as *const usize) };
    vtable != 0
        && unsafe { *((vtable + 8) as *const usize) } == snap.strength_fn_addr
        && unsafe { *((vtable + PROV_THREAT_VTABLE_SLOT) as *const usize) } == snap.prov_threat_fn_addr
}

pub(super) unsafe fn eval_prov_threat_contrib(
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    prov_idx: usize,
    unit: usize,
    eval_obj_opt: Option<usize>,
) -> Option<i32> {
    if snap.provinces_base == 0 || prov_idx >= snap.prov_threat.len() {
        return None;
    }
    let live_unit = if unit != 0 { snap.unit_by_ptr.get(unit).map(|idx| &snap.units[idx as usize]) } else { None };
    if unit != 0 {
        let is_fleet = match live_unit {
            Some(u) => u.is_fleet()?,
            None => unsafe { unit_is_fleet(unit) }?,
        };
        if is_fleet {
            return Some(0);
        }
    }

    let prov = snap.provinces_base + prov_idx * Province::SIZE;
    let slot = unsafe { snap.prov_threat.get_unchecked(prov_idx) };
    let cached = slot.load(Ordering::Relaxed);
    let mut prov_val = if cached != PROV_THREAT_UNSET {
        cached
    } else {
        let eval_obj = match eval_obj_opt {
            Some(obj) => obj,
            None => {
                type GetEvalObj = unsafe extern "C" fn() -> usize;
                let f: GetEvalObj = unsafe { std::mem::transmute(m.at(THREAD_EVAL_OBJ_FN)) };
                let obj = unsafe { f() };
                if !unsafe { eval_both_fns_match(snap, obj) } {
                    return None;
                }
                obj
            }
        };
        unsafe { snap.prov_threat_for(prov_idx, prov, eval_obj) }
    };

    if unit != 0 && prov_val != 0 {
        let unit_str = match live_unit {
            Some(u) => u.strength(m)?,
            None => {
                let eval_obj = eval_obj_opt?;
                let mut out = 0i64;
                let mut pips = 0i32;
                let vtable = unsafe { *(eval_obj as *const usize) };
                let f: StrengthEvalFn = unsafe { std::mem::transmute(*((vtable + 8) as *const usize)) };
                unsafe { *f(eval_obj, &mut out, unit, &mut pips) }
            }
        };
        let shifted = prov_val.wrapping_shl(PROV_THREAT_SHIFT as u32);
        let denom = unit_str.wrapping_add(PROV_THREAT_DENOM_BIAS as i64);
        if denom == 0 || (shifted == i64::MIN && denom == -1) {
            return None;
        }
        prov_val = shifted / denom;
    }

    Some(round_q15_milli(prov_val))
}

pub(super) unsafe fn eval_threat_ratio_parts(
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    bucket_key: u32,
    entries: &[CompactEntry],
    max_days: i32,
    query: RatioQuery,
) -> Option<i32> {
    let RatioQuery { query_unit, include_neutral_quarter, self_strength } = query;
    if entries.is_empty() {
        return Some(round_threat_ratio(0.0, 0.0, self_strength));
    }
    if query_unit == 0 {
        return None;
    }

    let q_owner_idx = if let Some(idx) = snap.unit_by_ptr.get(query_unit) {
        snap.units[idx as usize].owner_idx
    } else {
        (unsafe { unit_owner_tag(query_unit) }? >> 32) as i16
    };
    if q_owner_idx < 0 || (q_owner_idx as usize) >= snap.country_count {
        return None;
    }
    let q_country = unsafe { *((snap.countries + (q_owner_idx as usize) * 8) as *const usize) };
    if q_country == 0 {
        return None;
    }
    let q_country_tag_idx = (unsafe { *((q_country + Country::TAG) as *const u64) } >> 32) as i16;
    let q_country_24 = unsafe { *((q_country + COUNTRY_TAG_INDEX) as *const i16) };
    let q_is_special = snap.is_special(q_country_24 as i32);
    let relations_ptr = unsafe { *((q_country + Country::RELATIONS) as *const usize) };
    let enemies_count = unsafe { *((q_country + Country::HOSTILE_COUNT) as *const i32) };
    let enemies_ptr = if enemies_count > 0 { unsafe { *((q_country + Country::HOSTILE) as *const usize) } } else { 0 };

    let cache_key = (bucket_key, max_days, u8::from(include_neutral_quarter));

    WORKER_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        unsafe { cache.sync_owner_enemies(snap.generation, q_owner_idx, enemies_ptr, enemies_count) };

        if let Some(cached) = cache.ratio_cache.get(&cache_key) {
            let n = cached.own_count as usize;
            if n <= 4 && !cached.own_units[..n].contains(&query_unit) {
                return Some(round_threat_ratio(cached.enemy_sum, cached.friendly_sum, self_strength));
            }
        }

        let pow = &*POW_TABLE;
        let mut enemy_sum = 0.0_f32;
        let mut friendly_sum = 0.0_f32;
        let mut last_owner = i16::MIN;
        let mut last_enemy = false;
        let mut excluded_query = false;
        let mut own_units = [0usize; 4];
        let mut own_count = 0u8;

        for entry in entries {
            if (entry.days as i32) > max_days {
                continue;
            }
            let u = &snap.units[entry.unit_idx as usize];
            if u.unit_ptr == query_unit {
                excluded_query = true;
                continue;
            }
            if u.owner_idx == q_owner_idx {
                if (own_count as usize) < 4 {
                    own_units[own_count as usize] = u.unit_ptr;
                    own_count += 1;
                } else {
                    own_count = 5;
                }
            }
            let enemy_or_special = if u.owner_idx == last_owner {
                last_enemy
            } else {
                let v = u.owner_idx != q_country_tag_idx && (u.owner_is_special || q_is_special || cache.is_enemy(u.owner_idx));
                last_owner = u.owner_idx;
                last_enemy = v;
                v
            };
            let shifted = u.owner_can_shift && enemy_or_special;
            let mut weight = pow[u.factor_idx as usize][usize::from(shifted)][entry.dist as usize];
            if entry.quarter_flag != 0 {
                weight *= 0.25_f32;
            }
            let strength = if let Some(opt) = u.strength_and_pips.get() {
                (*opt)?.0
            } else {
                drop(cache);
                let s = u.strength(m);
                cache = cell.borrow_mut();
                unsafe { cache.sync_owner_enemies(snap.generation, q_owner_idx, enemies_ptr, enemies_count) };
                s?
            };
            let contrib = ((strength as f32) * SCALE_Q15) * weight;

            if enemy_or_special {
                enemy_sum += contrib;
            } else {
                let is_friendly = if q_owner_idx == u.owner_idx {
                    true
                } else {
                    if u.owner_idx < 0 || (u.owner_idx as usize) >= snap.country_count || relations_ptr == 0 {
                        return None;
                    }
                    unsafe { *((relations_ptr + COUNTRY_RELATION_FRIENDLY + (u.owner_idx as usize) * Country::RELATION_SIZE) as *const i16) != 0 }
                };
                if is_friendly {
                    friendly_sum += contrib;
                } else if include_neutral_quarter {
                    let is_ally = if let Some(&val) = cache.ally.get(&(q_owner_idx, u.owner_idx)) {
                        val
                    } else {
                        drop(cache);
                        let val = unsafe { call_potential_ally(m, q_country, u.owner_idx, snap.countries, snap.country_count) };
                        cache = cell.borrow_mut();
                        unsafe { cache.sync_owner_enemies(snap.generation, q_owner_idx, enemies_ptr, enemies_count) };
                        let val = val?;
                        WorkerCache::insert_bounded(&mut cache.ally, MAX_WORKER_ALLY_ENTRIES, (q_owner_idx, u.owner_idx), val);
                        val
                    };
                    if !is_ally {
                        enemy_sum += contrib * 0.25_f32;
                    }
                }
            }
        }

        if !excluded_query && own_count <= 4 {
            cache.ratio_cache.insert(cache_key, CachedBucketRatio { enemy_sum, friendly_sum, own_units, own_count });
        }

        Some(round_threat_ratio(enemy_sum, friendly_sum, self_strength))
    })
}

#[inline]
pub(super) unsafe fn eval_threat_ratio(
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    bucket_key: u32,
    entries: &[CompactEntry],
    max_days: i32,
    ctx: usize,
) -> Option<i32> {
    let query = RatioQuery {
        query_unit: unsafe { *(ctx as *const usize) },
        include_neutral_quarter: unsafe { *((ctx + 8) as *const u8) } != 0,
        self_strength: unsafe { *((ctx + 0x18) as *const f32) },
    };
    unsafe { eval_threat_ratio_parts(m, snap, bucket_key, entries, max_days, query) }
}

pub(super) unsafe fn eval_threat_sum(
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    entries: &[CompactEntry],
    max_days: i32,
    ctx: usize,
) -> Option<i32> {
    if entries.is_empty() {
        return Some(0);
    }
    let q_owner_idx = (unsafe { *(ctx as *const u64) } >> 32) as i16;
    if q_owner_idx < 0 || (q_owner_idx as usize) >= snap.country_count {
        return None;
    }
    let include_neutral_quarter = unsafe { *((ctx + 8) as *const u8) } != 0;
    let q_country = unsafe { *((snap.countries + (q_owner_idx as usize) * 8) as *const usize) };
    if q_country == 0 {
        return None;
    }
    let q_country_tag_idx = (unsafe { *((q_country + Country::TAG) as *const u64) } >> 32) as i16;
    let q_country_24 = unsafe { *((q_country + COUNTRY_TAG_INDEX) as *const i16) };
    let q_is_special = snap.is_special(q_country_24 as i32);
    let enemies_count = unsafe { *((q_country + Country::HOSTILE_COUNT) as *const i32) };
    let enemies_ptr = if enemies_count > 0 { unsafe { *((q_country + Country::HOSTILE) as *const usize) } } else { 0 };

    WORKER_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        unsafe { cache.sync_owner_enemies(snap.generation, q_owner_idx, enemies_ptr, enemies_count) };

        let pow = &*POW_TABLE;
        let mut threat_sum = 0.0_f32;
        let mut last_owner = i16::MIN;
        let mut last_hostile = false;

        for entry in entries {
            if (entry.days as i32) > max_days {
                continue;
            }
            let u = &snap.units[entry.unit_idx as usize];
            let mut weight = pow[u.factor_idx as usize][0][entry.dist as usize];
            if entry.quarter_flag != 0 {
                weight *= 0.25_f32;
            }
            let strength = if let Some(opt) = u.strength_and_pips.get() {
                (*opt)?.0
            } else {
                drop(cache);
                let s = u.strength(m);
                cache = cell.borrow_mut();
                unsafe { cache.sync_owner_enemies(snap.generation, q_owner_idx, enemies_ptr, enemies_count) };
                s?
            };
            let contrib = (((strength as f32) * SCALE_Q15) * SCALE_001) * weight;

            let is_hostile = if u.owner_idx == last_owner {
                last_hostile
            } else {
                let v = u.owner_idx != q_country_tag_idx && (u.owner_is_special || q_is_special || cache.is_enemy(u.owner_idx));
                last_owner = u.owner_idx;
                last_hostile = v;
                v
            };
            if is_hostile {
                threat_sum += contrib;
            } else if include_neutral_quarter {
                let is_ally = if let Some(&val) = cache.ally.get(&(q_owner_idx, u.owner_idx)) {
                    val
                } else {
                    drop(cache);
                    let val = unsafe { call_potential_ally(m, q_country, u.owner_idx, snap.countries, snap.country_count) };
                    cache = cell.borrow_mut();
                    unsafe { cache.sync_owner_enemies(snap.generation, q_owner_idx, enemies_ptr, enemies_count) };
                    let val = val?;
                    WorkerCache::insert_bounded(&mut cache.ally, MAX_WORKER_ALLY_ENTRIES, (q_owner_idx, u.owner_idx), val);
                    val
                };
                if !is_ally {
                    threat_sum += contrib * 0.25_f32;
                }
            }
        }

        Some(round_threat_sum(threat_sum))
    })
}
