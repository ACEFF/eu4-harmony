//! Immutable per-AI-stage snapshot ([`ThreatSnapshot`]), hazard reclamation,
//! unit property/strength extraction, bucket compaction, province land-unit
//! presence flags, and search-day task prioritization.
use super::tables::{
    date_to_day, in_checked_compare, schedule_priority, LiveIdTable, PtrIndexTable, SharedBoolCache, SharedI32Cache, DATE_PLUS_100_DAYS_HOURS, POW_TABLE,
};
use crate::hazard::HazardSnapshot;
use eu4_harmony_core_native::objects::{
    army_rva::FIND_ID,
    campaign::{
        functions::{ARMY_STRENGTH, COUNTRY_MODIFIERS},
        globals::{COUNTRY_MANAGER, SPECIAL_COUNTRIES, WORLD, ZERO_STRENGTH_CONST},
        list::COUNT as LIST_COUNT,
    },
    Country, CountryManager, Leader, Province, ProvinceGeometry, Unit, World,
};
use std::sync::{
    atomic::{AtomicI64, AtomicU64, AtomicU8, AtomicUsize, Ordering},
    OnceLock,
};

/// Global threat map updated by `0x1950e0` immediately before `0x77d8a0`.
pub(super) const THREAT_MAP: usize = 0x242ba00;
pub(super) const THREAT_MAP_LAND: usize = 0x00;
pub(super) const THREAT_MAP_NAVAL: usize = 0x18;
pub(super) const THREAT_MAP_STAMPS: usize = 0x30;
pub(super) const THREAT_MAP_DATE: usize = 0x70;
pub(super) const THREAT_MAP_INITIALIZED: usize = 0x74;
/// Virtual strength evaluator (`0x177df0`, vtable slot `+8` of `param_5[2]`).
pub(super) const STRENGTH_EVAL_FN: usize = 0x177df0;
/// Virtual province garrison threat evaluator (`0x1780e0`, vtable slot `+0x10` of `0x178530()`).
pub(super) const PROV_THREAT_EVAL_FN: usize = 0x1780e0;
/// Underlying pure naval strength evaluator called by `0x177df0`.
pub(super) const FLEET_STRENGTH: usize = 0xd462b0;
/// Date year and day-of-year helpers used by `0xeab50` to pick army-search days (`(day % 3) == (country_index % 3)`).
pub(super) const DATE_YEAR_FN: usize = 0xcfd70;
pub(super) const DATE_DAY_OF_YEAR_FN: usize = 0xcfe10;
/// Pure exiled-unit helper called inside `0xd45250` / `0x1a2280`.
pub(super) const UNIT_IS_EXILED_FN: usize = 0x99ca0;

pub(super) const UNIT_AS_ARMY_SLOT: usize = 0x60;
pub(super) const UNIT_IS_ARMY_SLOT: usize = 0x80;
pub(super) const UNIT_IS_FLEET_SLOT: usize = 0x88;
pub(super) const UNIT_IS_HIRED_SLOT: usize = 0x90;
pub(super) const UNIT_PATH_COUNT: usize = Unit::PATH + LIST_COUNT;
pub(super) const AI_STAGE_LIST_DATA: usize = 0x08;
pub(super) const AI_STAGE_LIST_COUNT: usize = 0x14;
pub(super) const AI_COUNTRY_TAG: usize = 0x20;
pub(super) const AI_EMA_TIME: usize = 0x88;
pub(super) const TERRAIN_INLAND_SEA: usize = 0x109;
pub(super) const WORLD_PROVINCES_END: usize = World::PROVINCES + 8;
pub(super) const PROV_THREAT_VTABLE_SLOT: usize = 0x10;

pub(super) const BUCKET_STRIDE: usize = 0x18;
const RAW_ENTRY_STRIDE: usize = 0x10;
pub(super) const MORALE_UNSET: i64 = i64::MIN;
pub(super) const PROV_THREAT_UNSET: i64 = i64::MIN;
pub(super) const FORT_ZOC_UNSET: usize = usize::MAX;
pub(super) const PRIMITIVE_UNSET: u8 = 0;
const MAX_SNAPSHOT_UNITS: usize = 1_000_000;
/// Fixed process-wide slot counts for lock-free caches on [`ThreatSnapshot`]:
/// 32K * 8B = 256 KB each for bool caches, 16K * 8B = 128 KB for supply limit.
const SHARED_BOOL_CACHE_SLOTS: usize = 32_768;
const SHARED_I32_CACHE_SLOTS: usize = 16_384;

/// Per-province land-unit presence flags computed once at `0x77d8a0` entry.
pub(super) const PROV_HAS_STANDING_LAND: u8 = 1 << 0;
pub(super) const PROV_HAS_INCOMING_LAND: u8 = 1 << 1;

/// Active immutable snapshot for the current `0x77d8a0` AI stage, reclaimed
/// across days via per-thread hazard reader slots ([`HazardSnapshot`]).
pub(super) static SNAPSHOT: HazardSnapshot<ThreatSnapshot> = HazardSnapshot::new();
static SNAPSHOT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Drops the recycled [`ThreatSnapshot`] buffer on world reset so campaign-sized
/// snapshot arrays are released promptly when returning to the menu or loading.
pub fn on_world_reset() {
    drop(SNAPSHOT.take_recycled());
}

/// Runs `f` with the pinned active [`ThreatSnapshot`] unless the current thread
/// is already inside a checked-mode original comparison.
#[inline]
pub(super) fn with_active_snapshot<R>(f: impl FnOnce(&ThreatSnapshot) -> Option<R>) -> Option<R> {
    if in_checked_compare() {
        return None;
    }
    let pin = SNAPSHOT.pin()?;
    f(&pin)
}

/// Classification of a live unit for `0x1a2280` (`army_access_hook`).
///
/// Ordinary land armies (non-fleet, non-exiled, non-hired, unattached, without a
/// conquistador/explorer leader) depend on the specific `army` pointer only for
/// their three exempt retreat/location provinces (`+0xf8`, `+0xf0`, and `+0xe8`
/// when `+0x206 != 0`); for every other land province, access depends only on
/// `(owner_idx, prov_id, flags)` and can be shared across all armies of the
/// same country.
#[derive(Clone, Copy)]
pub(super) enum ArmyAccessClass {
    Plain { owner_idx: i16, return_prov: usize, prev_prov: usize, locked_loc: usize },
    Other,
}

/// Frozen per-unit fort-ZoC metadata for `0xd45250`.
#[derive(Clone, Copy)]
pub(super) enum UnitFortZocMeta {
    /// Unit always passes fort ZoC checks (rebel, ignore-forts modifier,
    /// non-army, or exiled).
    Exempt,
    Active {
        mil_tag: u64,
        init_r12: usize,
        init_r13: usize,
    },
}

pub(super) struct LiveUnit {
    pub(super) unit_ptr: usize,
    pub(super) owner_idx: i16,
    pub(super) owner_is_special: bool,
    pub(super) owner_can_shift: bool,
    pub(super) factor_idx: u8,
    pub(super) is_fleet: OnceLock<Option<bool>>,
    pub(super) strength_and_pips: OnceLock<Option<(i64, i32)>>,
    pub(super) morale: [AtomicI64; 2],
    pub(super) access_class: OnceLock<ArmyAccessClass>,
    pub(super) fort_zoc: OnceLock<Option<UnitFortZocMeta>>,
    /// Cached backward route-history walk `(walked_r12, first_prov, second_prov)`
    /// for `0xd45250(..., check_route_history = 1)`.
    pub(super) route_walk: OnceLock<Option<(usize, usize, usize)>>,
}

impl LiveUnit {
    #[inline]
    pub(super) fn is_fleet(&self) -> Option<bool> {
        *self.is_fleet.get_or_init(|| unsafe { unit_is_fleet(self.unit_ptr) })
    }

    #[inline]
    pub(super) fn strength_and_pips(&self, m: &eu4_harmony_core_native::memory::Memory) -> Option<(i64, i32)> {
        *self.strength_and_pips.get_or_init(|| unsafe { compute_unit_strength_and_pips(m, self.unit_ptr) })
    }

    #[inline]
    pub(super) fn strength(&self, m: &eu4_harmony_core_native::memory::Memory) -> Option<i64> {
        self.strength_and_pips(m).map(|(s, _)| s)
    }

    #[inline]
    pub(super) fn morale_or_compute(&self, flag: u8, compute: impl FnOnce() -> i32) -> i32 {
        let slot = &self.morale[usize::from(flag != 0)];
        let cached = slot.load(Ordering::Relaxed);
        if cached != MORALE_UNSET {
            cached as i32
        } else {
            let out = compute();
            slot.store(out as i64, Ordering::Relaxed);
            out
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct CompactEntry {
    pub(super) days: i16,
    pub(super) dist: u8,
    pub(super) quarter_flag: u8,
    pub(super) unit_idx: u32,
}

#[derive(Default)]
pub(super) struct ThreatSnapshot {
    pub(super) generation: u64,
    pub(super) threat_map_addr: usize,
    pub(super) threat_map_day: i32,
    pub(super) world_date_raw: i32,
    pub(super) world_plus_100_day: i32,
    pub(super) stamp_map_addr: usize,
    pub(super) strength_fn_addr: usize,
    pub(super) prov_threat_fn_addr: usize,
    pub(super) countries: usize,
    pub(super) country_count: usize,
    pub(super) special: [i32; 3],
    pub(super) provinces_base: usize,
    pub(super) fort_zoc: Vec<AtomicUsize>,
    pub(super) prov_threat: Vec<AtomicI64>,
    pub(super) country_primitive: Vec<AtomicU8>,
    pub(super) prov_unit_flags: Vec<u8>,
    pub(super) plain_army_access: SharedBoolCache,
    pub(super) prov_in_enemy_zoc: SharedBoolCache,
    pub(super) supply_limit: SharedI32Cache,
    pub(super) land_begin: usize,
    pub(super) land_end: usize,
    pub(super) land_offsets: Vec<u32>,
    pub(super) land_entries: Vec<CompactEntry>,
    pub(super) naval_begin: usize,
    pub(super) naval_end: usize,
    pub(super) naval_offsets: Vec<u32>,
    pub(super) naval_entries: Vec<CompactEntry>,
    pub(super) units: Vec<LiveUnit>,
    pub(super) live_map: LiveIdTable,
    pub(super) unit_by_ptr: PtrIndexTable,
}

impl ThreatSnapshot {
    #[inline]
    pub(super) fn is_special(&self, country_idx: i32) -> bool {
        country_idx == self.special[0] || country_idx == self.special[1] || country_idx == self.special[2]
    }

    #[inline]
    pub(super) fn fort_zoc_or_compute(&self, idx: usize, compute: impl FnOnce() -> usize) -> usize {
        let slot = unsafe { self.fort_zoc.get_unchecked(idx) };
        let cached = slot.load(Ordering::Relaxed);
        if cached != FORT_ZOC_UNSET {
            cached
        } else {
            let val = compute();
            slot.store(val, Ordering::Relaxed);
            val
        }
    }

    #[inline]
    pub(super) unsafe fn prov_threat_for(&self, idx: usize, province: usize, eval_obj: usize) -> i64 {
        let slot = unsafe { self.prov_threat.get_unchecked(idx) };
        let mut val = 0i64;
        let vtable = unsafe { *(eval_obj as *const usize) };
        let f: unsafe extern "C" fn(usize, *mut i64, usize) -> *mut i64 = unsafe { std::mem::transmute(*((vtable + PROV_THREAT_VTABLE_SLOT) as *const usize)) };
        unsafe { f(eval_obj, &mut val, province) };
        if val != PROV_THREAT_UNSET {
            slot.store(val, Ordering::Relaxed);
        }
        val
    }

    #[inline]
    pub(super) fn land_bucket_entries(&self, prov_id: usize) -> Option<(u32, &[CompactEntry])> {
        if prov_id + 1 < self.land_offsets.len() {
            let start = self.land_offsets[prov_id] as usize;
            let end = self.land_offsets[prov_id + 1] as usize;
            Some((prov_id as u32, &self.land_entries[start..end]))
        } else {
            None
        }
    }

    /// Returns `(bucket_key, entries)` where `bucket_key` uniquely identifies a
    /// land (`bit 31 = 0`) or naval (`bit 31 = 1`) province bucket.
    #[inline]
    pub(super) fn bucket_entries(&self, bucket_ptr: usize) -> Option<(u32, &[CompactEntry])> {
        if bucket_ptr >= self.land_begin && bucket_ptr < self.land_end {
            let off = bucket_ptr - self.land_begin;
            if off.is_multiple_of(BUCKET_STRIDE) {
                let idx = off / BUCKET_STRIDE;
                let start = self.land_offsets[idx] as usize;
                let end = self.land_offsets[idx + 1] as usize;
                return Some((idx as u32, &self.land_entries[start..end]));
            }
        }
        if bucket_ptr >= self.naval_begin && bucket_ptr < self.naval_end {
            let off = bucket_ptr - self.naval_begin;
            if off.is_multiple_of(BUCKET_STRIDE) {
                let idx = off / BUCKET_STRIDE;
                let start = self.naval_offsets[idx] as usize;
                let end = self.naval_offsets[idx + 1] as usize;
                return Some(((idx as u32) | 0x8000_0000, &self.naval_entries[start..end]));
            }
        }
        None
    }

    /// Resolves `province` to its dense province index after checking it lies
    /// in the campaign province array (one L1 load + one multiply vs division).
    #[inline]
    pub(super) unsafe fn province_index(&self, province: usize) -> Option<usize> {
        if self.provinces_base == 0 || province < self.provinces_base {
            return None;
        }
        let id = unsafe { *((province + Province::ID) as *const i32) };
        if id < 0 {
            return None;
        }
        let idx = id as usize;
        if idx < self.prov_unit_flags.len() && self.provinces_base + idx * Province::SIZE == province {
            Some(idx)
        } else {
            None
        }
    }
}

#[inline]
pub(super) unsafe fn is_land_province(province: usize) -> bool {
    let geom = unsafe { *((province + Province::GEOMETRY) as *const usize) };
    geom != 0 && (unsafe { *((geom + ProvinceGeometry::TERRAIN) as *const u8) } & ProvinceGeometry::LAND) != 0
}

#[inline]
pub(super) unsafe fn unit_owner_tag(unit: usize) -> Option<u64> {
    let vtable = unsafe { *(unit as *const usize) };
    if vtable == 0 {
        return None;
    }
    let mut tag = 0u64;
    let get_tag: unsafe extern "C" fn(usize, *mut u64) -> *mut u64 = unsafe { std::mem::transmute(*((vtable + Unit::MILITARY_TAG) as *const usize)) };
    unsafe { get_tag(unit, &mut tag) };
    Some(tag)
}

#[inline]
pub(super) unsafe fn unit_is_fleet(unit: usize) -> Option<bool> {
    let vtable = unsafe { *(unit as *const usize) };
    if vtable == 0 {
        return None;
    }
    let is_fleet: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_IS_FLEET_SLOT) as *const usize)) };
    let val = unsafe { is_fleet(unit) };
    Some(val != 0)
}

#[inline]
pub(super) unsafe fn unit_is_army(unit: usize) -> Option<bool> {
    let vtable = unsafe { *(unit as *const usize) };
    if vtable == 0 {
        return None;
    }
    let f: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_IS_ARMY_SLOT) as *const usize)) };
    Some(unsafe { f(unit) } != 0)
}

#[inline]
pub(super) unsafe fn unit_is_hired(unit: usize) -> Option<bool> {
    let vtable = unsafe { *(unit as *const usize) };
    if vtable == 0 {
        return None;
    }
    let f: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_IS_HIRED_SLOT) as *const usize)) };
    Some(unsafe { f(unit) } != 0)
}

#[inline]
pub(super) unsafe fn unit_is_exiled(m: &eu4_harmony_core_native::memory::Memory, unit: usize) -> bool {
    type IsExiled = unsafe extern "C" fn(usize) -> u8;
    let f: IsExiled = unsafe { std::mem::transmute(m.at(UNIT_IS_EXILED_FN)) };
    unsafe { f(unit) != 0 }
}

/// Pure unit strength and leader-pip computation matching `0x177df0` for both
/// land and naval units. Returns `None` if an unexpected null or negative
/// index is encountered so the caller can fall back to the game's function.
pub(super) unsafe fn compute_unit_strength_and_pips(m: &eu4_harmony_core_native::memory::Memory, unit: usize) -> Option<(i64, i32)> {
    let is_fleet = unsafe { unit_is_fleet(unit) }?;
    if !is_fleet {
        let attached = unsafe { *((unit + Unit::ATTACHED_TO) as *const usize) };
        let loc = unsafe { *((unit + Unit::LOCATION) as *const usize) };
        if attached != 0 && unsafe { *((attached + Unit::LOCATION) as *const usize) } == loc {
            Some((unsafe { *(m.at(ZERO_STRENGTH_CONST) as *const i64) }, 0))
        } else {
            let mut out = 0i64;
            let mut pips = 0i32;
            type ArmyStr = unsafe extern "C" fn(usize, *mut i64, usize, u8, u8, *mut i32) -> *mut i64;
            let f: ArmyStr = unsafe { std::mem::transmute(m.at(ARMY_STRENGTH.rva())) };
            unsafe { f(unit, &mut out, 0, 1, 1, &mut pips) };
            Some((out, pips))
        }
    } else {
        let loc = unsafe { *((unit + Unit::LOCATION) as *const usize) };
        if loc == 0 {
            return None;
        }
        let geom = unsafe { *((loc + Province::GEOMETRY) as *const usize) };
        if geom == 0 {
            return None;
        }
        let terrain_type = unsafe { *((geom + ProvinceGeometry::TERRAIN_TYPE) as *const usize) };
        if terrain_type == 0 {
            return None;
        }
        let flag: u8 = if unsafe { *((terrain_type + TERRAIN_INLAND_SEA) as *const u8) } != 0 {
            2
        } else {
            let b = unsafe { *((geom + ProvinceGeometry::TERRAIN) as *const u8) };
            if (b as i8) < 0 {
                1
            } else if (b & 8) != 0 {
                3
            } else {
                0
            }
        };
        let owner_idx = ((unsafe { *((unit + Unit::OWNER) as *const u64) }) >> 32) as i16;
        if owner_idx < 0 {
            return None;
        }
        let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
        let (countries, country_count) = unsafe { CountryManager::from_addr(country_mgr)?.list_and_count_raw() }?;
        if (owner_idx as usize) >= country_count {
            return None;
        }
        let owner_country = unsafe { *((countries + (owner_idx as usize) * 8) as *const usize) };
        if owner_country == 0 {
            return None;
        }
        type CountryMods = unsafe extern "C" fn(usize) -> usize;
        let get_mods: CountryMods = unsafe { std::mem::transmute(m.at(COUNTRY_MODIFIERS.rva())) };
        let mods = unsafe { get_mods(owner_country + Country::MODIFIERS) };
        let mut out = 0i64;
        let mut dummy = 0i32;
        type FleetStr = unsafe extern "C" fn(usize, *mut i64, usize, u8, u8, u8, *mut i32, u8, i32, usize) -> *mut i64;
        let f: FleetStr = unsafe { std::mem::transmute(m.at(FLEET_STRENGTH)) };
        unsafe { f(unit, &mut out, mods + 8, 1, 0, flag, &mut dummy, 0, 7, 0) };
        let mut pips = 0i32;
        let leader = unsafe { *((unit + Unit::LEADER) as *const usize) };
        if leader != 0 {
            let l_vtable = unsafe { *(leader as *const usize) };
            if l_vtable != 0 {
                let is_real: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((l_vtable + Leader::REAL) as *const usize)) };
                if unsafe { is_real(leader) } != 0 {
                    pips = unsafe { *((leader + Leader::SHOCK) as *const i32) + *((leader + Leader::FIRE) as *const i32) };
                }
            }
        }
        Some((out, pips))
    }
}

/// Compacts one province-bucket vector (`land` or `naval`) into dense live
/// entries, preserving exact per-bucket order and reusing existing vectors.
pub(super) unsafe fn compact_buckets_into(begin: usize, end: usize, live_map: &LiveIdTable, offsets: &mut Vec<u32>, entries: &mut Vec<CompactEntry>) {
    let count = end.saturating_sub(begin) / BUCKET_STRIDE;
    offsets.clear();
    offsets.reserve(count + 1);
    entries.clear();
    offsets.push(0);
    for idx in 0..count {
        let bucket = begin + idx * BUCKET_STRIDE;
        let e_begin = unsafe { *(bucket as *const usize) };
        let e_end = unsafe { *((bucket + 8) as *const usize) };
        let n = e_end.saturating_sub(e_begin) / RAW_ENTRY_STRIDE;
        let mut cur = e_begin;
        for _ in 0..n {
            let unit_id = unsafe { std::ptr::read_unaligned((cur + 4) as *const u64) };
            let stamp = unsafe { *((cur + 3) as *const u8) };
            if let Some((live_stamp, unit_idx)) = live_map.get(unit_id) {
                if stamp == live_stamp {
                    let days = unsafe { *(cur as *const i16) };
                    let dist = unsafe { *((cur + 2) as *const u8) };
                    let quarter_flag = unsafe { *((cur + 0xc) as *const u8) };
                    entries.push(CompactEntry { days, dist, quarter_flag, unit_idx });
                }
            }
            cur += RAW_ENTRY_STRIDE;
        }
        offsets.push(entries.len() as u32);
    }
}

/// Scans every province's unit list (`prov + 0x350`) once to record which
/// provinces have any standing land army or any moving land army heading into
/// them.
unsafe fn build_province_unit_flags(provinces_base: usize, province_count: usize, flags: &mut Vec<u8>) {
    flags.clear();
    flags.resize(province_count, 0);
    if provinces_base == 0 || province_count == 0 {
        return;
    }
    for idx in 0..province_count {
        let prov = provinces_base + idx * Province::SIZE;
        let mut node = unsafe { *((prov + Province::UNITS) as *const usize) };
        while node != 0 {
            let unit = unsafe { *(node as *const usize) };
            node = unsafe { *((node + 0x10) as *const usize) };
            if unit == 0 || unsafe { unit_is_fleet(unit) }.unwrap_or(true) {
                continue;
            }
            flags[idx] |= PROV_HAS_STANDING_LAND;
            let path_count = unsafe { *((unit + UNIT_PATH_COUNT) as *const i32) };
            if path_count > 0 {
                let head = unsafe { *((unit + Unit::PATH) as *const usize) };
                if head != 0 {
                    let next_id = unsafe { *(head as *const i32) };
                    if next_id >= 0 && (next_id as usize) < province_count {
                        flags[next_id as usize] |= PROV_HAS_INCOMING_LAND;
                    }
                }
            }
        }
    }
}

pub(super) unsafe fn build_snapshot(m: &eu4_harmony_core_native::memory::Memory) -> Option<Box<ThreatSnapshot>> {
    let threat_map = m.at(THREAT_MAP);
    if unsafe { *((threat_map + THREAT_MAP_INITIALIZED) as *const u8) } == 0 {
        return None;
    }
    let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
    if country_mgr == 0 {
        log_once!("threat-queries: COUNTRY_MANAGER is null during AI stage; falling back to game");
        return None;
    }
    let Some((countries, country_count)) = CountryManager::from_addr(country_mgr).and_then(|cm| unsafe { cm.list_and_count_raw() }) else {
        static REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        eu4_harmony_core_base::broken_invariant(&REPORTED, "threat-queries: unexpected country table; falling back to game");
        return None;
    };

    let special =
        unsafe { [*(m.at(SPECIAL_COUNTRIES[0]) as *const i32), *(m.at(SPECIAL_COUNTRIES[1]) as *const i32), *(m.at(SPECIAL_COUNTRIES[2]) as *const i32)] };
    let is_special = |idx: i32| idx == special[0] || idx == special[1] || idx == special[2];

    let stamp_map = threat_map + THREAT_MAP_STAMPS;
    let sentinel = unsafe { *((stamp_map + 8) as *const usize) };
    let map_size = unsafe { *((stamp_map + 0x10) as *const usize) };
    if sentinel == 0 || map_size > MAX_SNAPSHOT_UNITS {
        log_once!("threat-queries: invalid threat map stamp sentinel/size (sentinel={sentinel:#x}, map_size={map_size}); falling back to game");
        return None;
    }

    type FindId = unsafe extern "C" fn(*const u64) -> usize;
    let find_id: FindId = unsafe { std::mem::transmute(m.at(FIND_ID.rva())) };

    let mut snap = SNAPSHOT.take_recycled().unwrap_or_default();
    snap.units.clear();
    snap.units.reserve(map_size);
    snap.live_map.reset(map_size);
    snap.unit_by_ptr.reset(map_size);

    let mut node = unsafe { *(sentinel as *const usize) };
    let mut walked = 0usize;
    while node != 0 && node != sentinel {
        if walked >= map_size {
            // Corrupt or inconsistent stamp map: put the recycled box back and
            // fall back to the game's functions for this stage.
            SNAPSHOT.recycle(snap);
            return None;
        }
        walked += 1;
        let unit_id = unsafe { *((node + 0x10) as *const u64) };
        let stamp = unsafe { *((node + 0x18) as *const u8) };
        let found = unsafe { find_id(&unit_id) };
        if found != 0 {
            let unit_ptr = found - 0x10;
            if let Some(tag) = unsafe { unit_owner_tag(unit_ptr) } {
                let raw_owner = ((unsafe { *((unit_ptr + Unit::OWNER) as *const u64) }) >> 32) as i16 as i32;
                let factor_idx = u8::from(is_special(raw_owner));
                let owner_idx = (tag >> 32) as i16;
                let owner_b6 = (tag >> 48) as u8;
                let owner_b7 = (tag >> 56) as u8;
                let owner_is_special = is_special(owner_idx as i32);
                let owner_can_shift = owner_b7 != 0 && owner_b6 != 7 && !owner_is_special;

                let unit_idx = snap.units.len() as u32;
                snap.units.push(LiveUnit {
                    unit_ptr,
                    owner_idx,
                    owner_is_special,
                    owner_can_shift,
                    factor_idx,
                    is_fleet: OnceLock::new(),
                    strength_and_pips: OnceLock::new(),
                    morale: [AtomicI64::new(MORALE_UNSET), AtomicI64::new(MORALE_UNSET)],
                    access_class: OnceLock::new(),
                    fort_zoc: OnceLock::new(),
                    route_walk: OnceLock::new(),
                });
                snap.live_map.insert(unit_id, stamp, unit_idx);
                snap.unit_by_ptr.insert(unit_ptr, unit_idx);
            }
        }
        node = unsafe { *(node as *const usize) };
    }

    let land_begin = unsafe { *((threat_map + THREAT_MAP_LAND) as *const usize) };
    let land_end = unsafe { *((threat_map + THREAT_MAP_LAND + 8) as *const usize) };
    let naval_begin = unsafe { *((threat_map + THREAT_MAP_NAVAL) as *const usize) };
    let naval_end = unsafe { *((threat_map + THREAT_MAP_NAVAL + 8) as *const usize) };

    unsafe {
        compact_buckets_into(land_begin, land_end, &snap.live_map, &mut snap.land_offsets, &mut snap.land_entries);
        compact_buckets_into(naval_begin, naval_end, &snap.live_map, &mut snap.naval_offsets, &mut snap.naval_entries);
    }

    let world = unsafe { *(m.at(WORLD) as *const usize) };
    let (provinces_base, world_province_count) = if world != 0 {
        let base = unsafe { *((world + World::PROVINCES) as *const usize) };
        let end = unsafe { *((world + WORLD_PROVINCES_END) as *const usize) };
        let count = if base != 0 { end.saturating_sub(base) / Province::SIZE } else { 0 };
        (base, count)
    } else {
        (0, 0)
    };
    let province_count = if provinces_base != 0 { snap.land_offsets.len().saturating_sub(1).min(world_province_count) } else { 0 };

    if snap.fort_zoc.len() == province_count {
        for slot in &snap.fort_zoc {
            slot.store(FORT_ZOC_UNSET, Ordering::Relaxed);
        }
    } else {
        snap.fort_zoc = (0..province_count).map(|_| AtomicUsize::new(FORT_ZOC_UNSET)).collect();
    }

    if snap.prov_threat.len() == province_count {
        for slot in &snap.prov_threat {
            slot.store(PROV_THREAT_UNSET, Ordering::Relaxed);
        }
    } else {
        snap.prov_threat = (0..province_count).map(|_| AtomicI64::new(PROV_THREAT_UNSET)).collect();
    }

    if snap.country_primitive.len() == country_count {
        for slot in &snap.country_primitive {
            slot.store(PRIMITIVE_UNSET, Ordering::Relaxed);
        }
    } else {
        snap.country_primitive = (0..country_count).map(|_| AtomicU8::new(PRIMITIVE_UNSET)).collect();
    }

    snap.plain_army_access.reset(SHARED_BOOL_CACHE_SLOTS);
    snap.prov_in_enemy_zoc.reset(SHARED_BOOL_CACHE_SLOTS);
    snap.supply_limit.reset(SHARED_I32_CACHE_SLOTS);

    unsafe { build_province_unit_flags(provinces_base, province_count, &mut snap.prov_unit_flags) };

    let generation = SNAPSHOT_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    // Ensure POW_TABLE is initialized before parallel workers start reading it.
    let _ = &*POW_TABLE;

    let threat_map_date_raw = unsafe { *((threat_map + THREAT_MAP_DATE) as *const i32) };
    let world_date_raw = if world != 0 { unsafe { *((world + World::DATE) as *const i32) } } else { 0 };

    snap.generation = generation;
    snap.threat_map_addr = threat_map;
    snap.threat_map_day = date_to_day(threat_map_date_raw);
    snap.world_date_raw = world_date_raw;
    snap.world_plus_100_day = date_to_day(world_date_raw.wrapping_add(DATE_PLUS_100_DAYS_HOURS));
    snap.stamp_map_addr = stamp_map;
    snap.strength_fn_addr = m.at(STRENGTH_EVAL_FN);
    snap.prov_threat_fn_addr = m.at(PROV_THREAT_EVAL_FN);
    snap.countries = countries;
    snap.country_count = country_count;
    snap.special = special;
    snap.provinces_base = provinces_base;
    snap.land_begin = land_begin;
    snap.land_end = land_end;
    snap.naval_begin = naval_begin;
    snap.naval_end = naval_end;

    Some(snap)
}

pub(super) unsafe fn prioritize_search_day_tasks(m: &eu4_harmony_core_native::memory::Memory, list_obj: usize, countries: usize, country_count: usize) {
    if list_obj == 0 || countries == 0 || country_count == 0 {
        return;
    }
    let count = unsafe { *((list_obj + AI_STAGE_LIST_COUNT) as *const i32) };
    let data = unsafe { *((list_obj + AI_STAGE_LIST_DATA) as *const *mut usize) };
    if count <= 1 || data.is_null() {
        return;
    }
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    if world == 0 {
        return;
    }
    type DatePartFn = unsafe extern "C" fn(usize) -> i32;
    let date_year: DatePartFn = unsafe { std::mem::transmute(m.at(DATE_YEAR_FN)) };
    let date_doy: DatePartFn = unsafe { std::mem::transmute(m.at(DATE_DAY_OF_YEAR_FN)) };
    let date_ptr = world + World::DATE;
    let today_mod3 = (unsafe { date_year(date_ptr) * 365 + date_doy(date_ptr) }).rem_euclid(3);

    let slice = unsafe { std::slice::from_raw_parts_mut(data, count as usize) };
    let mut keyed: Vec<(f64, usize)> = slice
        .iter()
        .map(|&ai| {
            if ai == 0 {
                return (0.0, 0);
            }
            let ema = unsafe { *((ai + AI_EMA_TIME) as *const f64) };
            let country_idx = ((unsafe { *((ai + AI_COUNTRY_TAG) as *const u64) }) >> 32) as i16 as i32;
            let is_search_day = country_idx.rem_euclid(3) == today_mod3;
            let country = if country_idx >= 0 && (country_idx as usize) < country_count {
                unsafe { *((countries + (country_idx as usize) * 8) as *const usize) }
            } else {
                0
            };
            let at_war = country != 0 && unsafe { *((country + Country::HOSTILE_COUNT) as *const i32) } > 0;
            (schedule_priority(ema, is_search_day, at_war), ai)
        })
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (slot, (_, ai)) in slice.iter_mut().zip(keyed) {
        *slot = ai;
    }
}
