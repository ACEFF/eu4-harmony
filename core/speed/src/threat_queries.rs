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
//! Building one immutable [`ThreatSnapshot`] on the main thread at `0x77d8a0`
//! entry (reusing backing allocations across days via a recycled snapshot box
//! guarded by per-thread hazard reader slots):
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
use crate::campaign_cache::FastMap;
use crate::hazard::HazardSnapshot;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::{
    army_rva::{CAN_ENTER, FIND_ID, MORALE as UNIT_MORALE_FN},
    campaign::{
        countries,
        country::{
            HOSTILE as COUNTRY_ENEMIES_PTR, HOSTILE_COUNT as COUNTRY_ENEMIES_COUNT, MODIFIERS as COUNTRY_CACHED_DATA, RELATIONS as COUNTRY_RELATIONS,
            RELATION_SIZE as COUNTRY_RELATION_STRIDE, TAG as COUNTRY_TAG,
        },
        functions::{
            ARMY_STRENGTH, COUNTRY_MODIFIERS, IS_PRIMITIVE as COUNTRY_PRIMITIVE_FN, PROVINCE_FORT_ZOC as PROVINCE_ENEMY_ZOC_FN,
            SUPPLY_LIMIT as SUPPLY_LIMIT_FN, UNIT_HAS_MODIFIER as UNIT_HAS_MODIFIER_FN,
        },
        geometry::{LAND, TERRAIN as GEOM_FLAGS, TERRAIN_TYPE as GEOM_TERRAIN_TYPE},
        globals::{COUNTRY_MANAGER, SPECIAL_COUNTRIES, WORLD, ZERO_STRENGTH_CONST},
        leader::REAL as LEADER_REAL_SLOT,
        list::COUNT as LIST_COUNT,
        province::{
            CONTROLLER as PROV_CONTROLLER, FORT_LEVEL as PROV_FORT_LEVEL, FORT_LEVEL_MOTHBALLED as PROV_FORT_LEVEL_ALT, GEOMETRY as PROVINCE_GEOM,
            ID as PROVINCE_ID, MOTHBALL as PROV_FORT_TYPE_FLAG, MOTHBALLED as PROV_FORT_MOTHBALLED, OWNER as PROV_OWNER, SIZE as PROVINCE_SIZE,
            UNITS as PROVINCE_UNITS,
        },
        unit::{ATTACHED_TO, LOCATION, LOCKED_IN_MOVE_SLOT as UNIT_LOCKED_IN_MOVE_SLOT, MILITARY_TAG as UNIT_OWNER_TAG_SLOT, OWNER, PATH},
        world::{DATE as WORLD_DATE, PROVINCES as WORLD_PROVINCES},
    },
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::{Cell, RefCell};
use std::sync::{
    atomic::{AtomicI64, AtomicU64, AtomicU8, AtomicUsize, Ordering},
    LazyLock, OnceLock,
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
/// Date year and day-of-year helpers used by `0xeab50` to pick army-search days (`(day % 3) == (country_index % 3)`).
const DATE_YEAR_FN: usize = 0xcfd70;
const DATE_DAY_OF_YEAR_FN: usize = 0xcfe10;
/// Global threat map updated by `0x1950e0` immediately before `0x77d8a0`.
const THREAT_MAP: usize = 0x242ba00;
const THREAT_MAP_LAND: usize = 0x00;
const THREAT_MAP_NAVAL: usize = 0x18;
const THREAT_MAP_STAMPS: usize = 0x30;
const THREAT_MAP_DATE: usize = 0x70;
const THREAT_MAP_INITIALIZED: usize = 0x74;
/// Virtual strength evaluator (`0x177df0`, vtable slot `+8` of `param_5[2]`).
const STRENGTH_EVAL_FN: usize = 0x177df0;
/// Virtual province garrison threat evaluator (`0x1780e0`, vtable slot `+0x10` of `0x178530()`).
const PROV_THREAT_EVAL_FN: usize = 0x1780e0;
/// Per-thread AI threat evaluator accessor (`0x178530`).
const THREAD_EVAL_OBJ_FN: usize = 0x178530;
/// Underlying pure naval strength evaluator called by `0x177df0`.
const FLEET_STRENGTH: usize = 0xd462b0;
/// Pure neutral-country friendliness check called when `param_5[1] != 0`.
const POTENTIAL_ALLY_FN: usize = 0x197540;
/// Pure helpers called inside `0xd45250` / `0x1a2280`.
const UNIT_IS_EXILED_FN: usize = 0x99ca0;
const UNIT_HIRED_TAG_FN: usize = 0x1a8b70;
const PROVINCE_HAS_HOSTILE_FORT_FN: usize = 0xa103c0;

const UNIT_AS_ARMY_SLOT: usize = 0x60;
const UNIT_IS_ARMY_SLOT: usize = 0x80;
const UNIT_IS_FLEET_SLOT: usize = 0x88;
const UNIT_IS_HIRED_SLOT: usize = 0x90;
const UNIT_LEADER: usize = 0xd8;
const UNIT_PREV_PROV: usize = 0xf0;
const UNIT_RETURN_PROV: usize = 0xf8;
const UNIT_PATH_COUNT: usize = PATH + LIST_COUNT;
const UNIT_LOCKED_EXEMPT: usize = 0x206;
const LEADER_TYPE: usize = 0x40;
const LEADER_FIRE_PIPS: usize = 0x4c;
const LEADER_SHOCK_PIPS: usize = 0x50;
const AI_STAGE_LIST_DATA: usize = 0x08;
const AI_STAGE_LIST_COUNT: usize = 0x14;
const AI_COUNTRY_TAG: usize = 0x20;
const AI_EMA_TIME: usize = 0x88;
const TERRAIN_INLAND_SEA: usize = 0x109;
const GEOM_ZOC_BYPASS: usize = 0x22a;
const WORLD_PROVINCES_END: usize = WORLD_PROVINCES + 8;

const PROV_ZOC_FORTS_BEGIN: usize = 0xb8;
const PROV_ZOC_FORTS_END: usize = 0xc0;
const PROV_HAS_ACTIVE_FORT: usize = 0x2dd8;

const MODIFIER_IGNORE_FORTS: u32 = 0xe0;
const DATE_EPOCH_HOURS: i32 = 0x029c_55c0;
const DATE_PLUS_100_DAYS_HOURS: i32 = 0x960;
const PROV_THREAT_VTABLE_SLOT: usize = 0x10;
const PROV_THREAT_SHIFT: usize = 0xf;
const PROV_THREAT_DENOM_BIAS: usize = 0x147;

const COUNTRY_TAG_INDEX: usize = COUNTRY_TAG + 4;
const COUNTRY_RELATION_FRIENDLY: usize = 0x1c;

const BUCKET_STRIDE: usize = 0x18;
const RAW_ENTRY_STRIDE: usize = 0x10;
const MORALE_UNSET: i64 = i64::MIN;
const PROV_THREAT_UNSET: i64 = i64::MIN;
const FORT_ZOC_UNSET: usize = usize::MAX;
const PRIMITIVE_UNSET: u8 = 0;
const MAX_SNAPSHOT_UNITS: usize = 1_000_000;
const MAX_ROUTE_WALK_STEPS: usize = 4_096;
/// Fixed process-wide slot counts for lock-free caches on [`ThreatSnapshot`]:
/// 32K * 8B = 256 KB each for bool caches, 16K * 8B = 128 KB for supply limit.
const SHARED_BOOL_CACHE_SLOTS: usize = 32_768;
const SHARED_I32_CACHE_SLOTS: usize = 16_384;
/// Tight per-worker caps for the remaining thread-local scratch maps.
const MAX_WORKER_ALLY_ENTRIES: usize = 1_024;
const MAX_WORKER_COUNTRY_ACCESS_ENTRIES: usize = 1_024;
const MAX_WORKER_SPECIAL_ARMY_ACCESS_ENTRIES: usize = 512;

/// Per-province land-unit presence flags computed once at `0x77d8a0` entry.
const PROV_HAS_STANDING_LAND: u8 = 1 << 0;
const PROV_HAS_INCOMING_LAND: u8 = 1 << 1;

/// Exact IEEE-754 constants loaded by `0x1998f0`, `0x199500`, `0x198c70`, and `0x102140`.
const SCALE_Q15: f32 = f32::from_bits(0x3800_0000); // 1.0 / 32768.0
const SCALE_001: f32 = f32::from_bits(0x3c23_d70a); // 0.01f
const SCALE_020: f32 = f32::from_bits(0x3e4c_cccd); // 0.2f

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

/// Active immutable snapshot for the current `0x77d8a0` AI stage, reclaimed
/// across days via per-thread hazard reader slots ([`HazardSnapshot`]).
static SNAPSHOT: HazardSnapshot<ThreatSnapshot> = HazardSnapshot::new();
static SNAPSHOT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Precomputed `[factor_idx][shifted][dist]` table (`0 => 0.75`, `1 => 0.5`)
/// generated with the exact `f32` multiplication sequence of `0x1998f0` / `0x199500`.
static POW_TABLE: LazyLock<[[[f32; 256]; 2]; 2]> = LazyLock::new(build_pow_table);

fn game_pow_weight(factor: f32, dist: u8, shifted: bool) -> f32 {
    let mut val = 1.0_f32;
    let mut count = dist as i32;
    if shifted {
        count -= 1;
        if count >= 0 {
            val = factor * 0.5_f32 + 0.5_f32;
        }
    }
    let mut i = 0i32;
    if count > 7 {
        let chunks = (((count as u32) - 8) >> 3) + 1;
        i = (chunks * 8) as i32;
        for _ in 0..chunks {
            val *= factor;
            val *= factor;
            val *= factor;
            val *= factor;
            val *= factor;
            val *= factor;
            val *= factor;
            val *= factor;
        }
    }
    while i < count {
        val *= factor;
        i += 1;
    }
    val
}

fn build_pow_table() -> [[[f32; 256]; 2]; 2] {
    let mut table = [[[0.0_f32; 256]; 2]; 2];
    for (fi, &factor) in [0.75_f32, 0.5_f32].iter().enumerate() {
        for (si, &shifted) in [false, true].iter().enumerate() {
            for (d, slot) in table[fi][si].iter_mut().enumerate() {
                *slot = game_pow_weight(factor, d as u8, shifted);
            }
        }
    }
    table
}

#[inline]
fn hash_u64(x: u64) -> usize {
    (x.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize
}

/// Flat open-addressed table mapping `unit_id: u64 -> (stamp: u8, unit_idx: u32)`.
/// Empty slots carry `unit_idx == u32::MAX`. Reused across days.
#[derive(Clone, Copy)]
struct LiveIdSlot {
    unit_id: u64,
    unit_idx: u32,
    stamp: u8,
}

#[derive(Default)]
struct LiveIdTable {
    slots: Vec<LiveIdSlot>,
    mask: usize,
    len: usize,
}

impl LiveIdTable {
    const EMPTY_IDX: u32 = u32::MAX;

    fn reset(&mut self, expected: usize) {
        let cap = expected.saturating_mul(2).max(16).next_power_of_two();
        self.slots.clear();
        self.slots.resize(cap, LiveIdSlot { unit_id: 0, unit_idx: Self::EMPTY_IDX, stamp: 0 });
        self.mask = cap - 1;
        self.len = 0;
    }

    #[inline]
    fn insert(&mut self, unit_id: u64, stamp: u8, unit_idx: u32) {
        if self.slots.is_empty() || self.len * 2 >= self.slots.len() {
            return;
        }
        let mut idx = hash_u64(unit_id) & self.mask;
        for _ in 0..self.slots.len() {
            let slot = unsafe { self.slots.get_unchecked_mut(idx) };
            if slot.unit_idx == Self::EMPTY_IDX {
                *slot = LiveIdSlot { unit_id, unit_idx, stamp };
                self.len += 1;
                return;
            }
            if slot.unit_id == unit_id {
                *slot = LiveIdSlot { unit_id, unit_idx, stamp };
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn get(&self, unit_id: u64) -> Option<(u8, u32)> {
        if self.slots.is_empty() {
            return None;
        }
        let mut idx = hash_u64(unit_id) & self.mask;
        for _ in 0..self.slots.len() {
            let slot = unsafe { self.slots.get_unchecked(idx) };
            if slot.unit_idx == Self::EMPTY_IDX {
                return None;
            }
            if slot.unit_id == unit_id {
                return Some((slot.stamp, slot.unit_idx));
            }
            idx = (idx + 1) & self.mask;
        }
        None
    }
}

/// Flat open-addressed table mapping live `unit_ptr: usize -> unit_idx: u32`.
/// Empty slots carry `ptr == 0`. Reused across days.
#[derive(Clone, Copy)]
struct PtrSlot {
    ptr: usize,
    unit_idx: u32,
}

#[derive(Default)]
struct PtrIndexTable {
    slots: Vec<PtrSlot>,
    mask: usize,
    len: usize,
}

impl PtrIndexTable {
    fn reset(&mut self, expected: usize) {
        let cap = expected.saturating_mul(2).max(16).next_power_of_two();
        self.slots.clear();
        self.slots.resize(cap, PtrSlot { ptr: 0, unit_idx: 0 });
        self.mask = cap - 1;
        self.len = 0;
    }

    #[inline]
    fn insert(&mut self, ptr: usize, unit_idx: u32) {
        if ptr == 0 || self.slots.is_empty() || self.len * 2 >= self.slots.len() {
            return;
        }
        let mut idx = hash_u64((ptr as u64) >> 4) & self.mask;
        for _ in 0..self.slots.len() {
            let slot = unsafe { self.slots.get_unchecked_mut(idx) };
            if slot.ptr == 0 {
                *slot = PtrSlot { ptr, unit_idx };
                self.len += 1;
                return;
            }
            if slot.ptr == ptr {
                slot.unit_idx = unit_idx;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn get(&self, ptr: usize) -> Option<u32> {
        if ptr == 0 || self.slots.is_empty() {
            return None;
        }
        let mut idx = hash_u64((ptr as u64) >> 4) & self.mask;
        for _ in 0..self.slots.len() {
            let slot = unsafe { self.slots.get_unchecked(idx) };
            if slot.ptr == 0 {
                return None;
            }
            if slot.ptr == ptr {
                return Some(slot.unit_idx);
            }
            idx = (idx + 1) & self.mask;
        }
        None
    }
}

/// Exact match for `FUN_0xcfd70(date) * 365 + FUN_0xcfe10(date)`:
/// EU4 stores dates as signed hours relative to `0x029c_55c0` (`DATE_EPOCH_HOURS`),
/// and `year * 365 + doy` reduces to floor-division of `raw_hours - epoch` by 24.
#[inline]
fn date_to_day(raw_hours: i32) -> i32 {
    (raw_hours.wrapping_sub(DATE_EPOCH_HOURS) as i64).div_euclid(24) as i32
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
enum ArmyAccessClass {
    Plain { owner_idx: i16, return_prov: usize, prev_prov: usize, locked_loc: usize },
    Other,
}

/// Frozen per-unit fort-ZoC metadata for `0xd45250`.
#[derive(Clone, Copy)]
enum UnitFortZocMeta {
    /// Unit always passes fort ZoC checks (rebel, ignore-forts modifier,
    /// non-army, or exiled).
    Exempt,
    Active {
        mil_tag: u64,
        init_r12: usize,
        init_r13: usize,
    },
}

struct LiveUnit {
    unit_ptr: usize,
    owner_idx: i16,
    owner_is_special: bool,
    owner_can_shift: bool,
    factor_idx: u8,
    is_fleet: OnceLock<Option<bool>>,
    strength_and_pips: OnceLock<Option<(i64, i32)>>,
    morale: [AtomicI64; 2],
    access_class: OnceLock<ArmyAccessClass>,
    fort_zoc: OnceLock<Option<UnitFortZocMeta>>,
    /// Cached backward route-history walk `(walked_r12, first_prov, second_prov)`
    /// for `0xd45250(..., check_route_history = 1)`.
    route_walk: OnceLock<Option<(usize, usize, usize)>>,
}

impl LiveUnit {
    #[inline]
    fn is_fleet(&self) -> Option<bool> {
        *self.is_fleet.get_or_init(|| unsafe { unit_is_fleet(self.unit_ptr) })
    }

    #[inline]
    fn strength_and_pips(&self, m: &eu4_harmony_core_native::memory::Memory) -> Option<(i64, i32)> {
        *self.strength_and_pips.get_or_init(|| unsafe { compute_unit_strength_and_pips(m, self.unit_ptr) })
    }

    #[inline]
    fn strength(&self, m: &eu4_harmony_core_native::memory::Memory) -> Option<i64> {
        self.strength_and_pips(m).map(|(s, _)| s)
    }

    #[inline]
    fn morale(&self, flag: u8) -> i32 {
        let slot = &self.morale[usize::from(flag != 0)];
        let cached = slot.load(Ordering::Relaxed);
        if cached != MORALE_UNSET {
            cached as i32
        } else {
            let mut out = 0i32;
            unsafe { ORIGINAL_UNIT_MORALE.get()(self.unit_ptr, &mut out, flag) };
            slot.store(out as i64, Ordering::Relaxed);
            out
        }
    }

    #[inline]
    fn access_class(&self, m: &eu4_harmony_core_native::memory::Memory) -> ArmyAccessClass {
        *self.access_class.get_or_init(|| unsafe { classify_army_access(m, self.unit_ptr) })
    }

    #[inline]
    fn fort_zoc_meta(&self, m: &eu4_harmony_core_native::memory::Memory, snap: &ThreatSnapshot) -> Option<UnitFortZocMeta> {
        *self.fort_zoc.get_or_init(|| unsafe { compute_unit_fort_zoc_meta(m, snap, self.unit_ptr) })
    }

    #[inline]
    fn route_walk_summary(
        &self,
        m: &eu4_harmony_core_native::memory::Memory,
        snap: &ThreatSnapshot,
        mil_tag: u64,
        init_r12: usize,
    ) -> Option<(usize, usize, usize)> {
        *self.route_walk.get_or_init(|| unsafe { compute_unit_route_walk(m, snap, self.unit_ptr, mil_tag, init_r12) })
    }
}

#[derive(Clone, Copy)]
struct CompactEntry {
    days: i16,
    dist: u8,
    quarter_flag: u8,
    unit_idx: u32,
}

/// Lock-free fixed-capacity 2-way direct-mapped cache for boolean answers
/// keyed by a non-zero `< 2^62` integer, shared across all AI workers on
/// [`ThreatSnapshot`].
///
/// Each `AtomicU64` slot stores `0` when empty, or
/// `(key << 2) | (u64::from(val) << 1) | 1` when occupied, guaranteeing atomic
/// tear-free reads/writes with zero locks and bounded process-wide memory.
#[derive(Default)]
struct SharedBoolCache {
    slots: Vec<AtomicU64>,
}

impl SharedBoolCache {
    fn reset(&mut self, slot_count: usize) {
        debug_assert!(slot_count.is_power_of_two());
        if self.slots.len() == slot_count {
            for slot in &self.slots {
                slot.store(0, Ordering::Relaxed);
            }
        } else {
            self.slots = (0..slot_count).map(|_| AtomicU64::new(0)).collect();
        }
    }

    #[inline]
    fn get(&self, key: u64) -> Option<bool> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        let mask = len - 1;
        let expected = (key << 2) | 1;
        let h0 = hash_u64(key) & mask;
        let v0 = unsafe { self.slots.get_unchecked(h0) }.load(Ordering::Relaxed);
        if (v0 & !2u64) == expected {
            return Some(((v0 >> 1) & 1) != 0);
        }
        if v0 == 0 {
            return None;
        }
        let h1 = (h0 + 1) & mask;
        let v1 = unsafe { self.slots.get_unchecked(h1) }.load(Ordering::Relaxed);
        if (v1 & !2u64) == expected {
            return Some(((v1 >> 1) & 1) != 0);
        }
        None
    }

    #[inline]
    fn insert(&self, key: u64, val: bool) {
        let len = self.slots.len();
        if len == 0 {
            return;
        }
        let mask = len - 1;
        let expected = (key << 2) | 1;
        let entry = expected | (u64::from(val) << 1);
        let h0 = hash_u64(key) & mask;
        let s0 = unsafe { self.slots.get_unchecked(h0) };
        let cur0 = s0.load(Ordering::Relaxed);
        if cur0 == 0 || (cur0 & !2u64) == expected {
            s0.store(entry, Ordering::Relaxed);
            return;
        }
        let s1 = unsafe { self.slots.get_unchecked((h0 + 1) & mask) };
        s1.store(entry, Ordering::Relaxed);
    }
}

/// Lock-free fixed-capacity 2-way direct-mapped cache for `i32` answers keyed
/// by a 31-bit integer (`tag_idx: 13b | prov_idx: 17b | flag: 1b`), shared
/// across all AI workers on [`ThreatSnapshot`].
///
/// Each `AtomicU64` slot stores `0` when empty, or
/// `((key31 as u64) << 33) | (1 << 32) | (val as u32 as u64)` when occupied.
#[derive(Default)]
struct SharedI32Cache {
    slots: Vec<AtomicU64>,
}

impl SharedI32Cache {
    fn reset(&mut self, slot_count: usize) {
        debug_assert!(slot_count.is_power_of_two());
        if self.slots.len() == slot_count {
            for slot in &self.slots {
                slot.store(0, Ordering::Relaxed);
            }
        } else {
            self.slots = (0..slot_count).map(|_| AtomicU64::new(0)).collect();
        }
    }

    #[inline]
    fn pack_key(tag_idx: i16, prov_idx: usize, flag: bool) -> Option<u32> {
        if tag_idx < 0 || (tag_idx as u32) >= 8_192 || prov_idx >= 131_072 {
            return None;
        }
        Some(((tag_idx as u32) << 18) | ((prov_idx as u32) << 1) | u32::from(flag))
    }

    #[inline]
    fn get(&self, key31: u32) -> Option<i32> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        let mask = len - 1;
        let expected_hi = ((key31 as u64) << 33) | (1u64 << 32);
        let h0 = hash_u64(key31 as u64) & mask;
        let v0 = unsafe { self.slots.get_unchecked(h0) }.load(Ordering::Relaxed);
        if (v0 & 0xffff_ffff_0000_0000) == expected_hi {
            return Some(v0 as u32 as i32);
        }
        if v0 == 0 {
            return None;
        }
        let h1 = (h0 + 1) & mask;
        let v1 = unsafe { self.slots.get_unchecked(h1) }.load(Ordering::Relaxed);
        if (v1 & 0xffff_ffff_0000_0000) == expected_hi {
            return Some(v1 as u32 as i32);
        }
        None
    }

    #[inline]
    fn insert(&self, key31: u32, val: i32) {
        let len = self.slots.len();
        if len == 0 {
            return;
        }
        let mask = len - 1;
        let expected_hi = ((key31 as u64) << 33) | (1u64 << 32);
        let entry = expected_hi | (val as u32 as u64);
        let h0 = hash_u64(key31 as u64) & mask;
        let s0 = unsafe { self.slots.get_unchecked(h0) };
        let cur0 = s0.load(Ordering::Relaxed);
        if cur0 == 0 || (cur0 & 0xffff_ffff_0000_0000) == expected_hi {
            s0.store(entry, Ordering::Relaxed);
            return;
        }
        let s1 = unsafe { self.slots.get_unchecked((h0 + 1) & mask) };
        s1.store(entry, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct ThreatSnapshot {
    generation: u64,
    threat_map_addr: usize,
    threat_map_day: i32,
    world_date_raw: i32,
    world_plus_100_day: i32,
    stamp_map_addr: usize,
    strength_fn_addr: usize,
    prov_threat_fn_addr: usize,
    countries: usize,
    country_count: usize,
    special: [i32; 3],
    provinces_base: usize,
    fort_zoc: Vec<AtomicUsize>,
    prov_threat: Vec<AtomicI64>,
    country_primitive: Vec<AtomicU8>,
    prov_unit_flags: Vec<u8>,
    plain_army_access: SharedBoolCache,
    prov_in_enemy_zoc: SharedBoolCache,
    supply_limit: SharedI32Cache,
    land_begin: usize,
    land_end: usize,
    land_offsets: Vec<u32>,
    land_entries: Vec<CompactEntry>,
    naval_begin: usize,
    naval_end: usize,
    naval_offsets: Vec<u32>,
    naval_entries: Vec<CompactEntry>,
    units: Vec<LiveUnit>,
    live_map: LiveIdTable,
    unit_by_ptr: PtrIndexTable,
}

impl ThreatSnapshot {
    #[inline]
    fn is_special(&self, country_idx: i32) -> bool {
        country_idx == self.special[0] || country_idx == self.special[1] || country_idx == self.special[2]
    }

    #[inline]
    fn fort_zoc_for(&self, idx: usize, province: usize) -> usize {
        let slot = unsafe { self.fort_zoc.get_unchecked(idx) };
        let cached = slot.load(Ordering::Relaxed);
        if cached != FORT_ZOC_UNSET {
            cached
        } else {
            let val = unsafe { ORIGINAL_FORT_ZOC.get()(province) };
            slot.store(val, Ordering::Relaxed);
            val
        }
    }

    #[inline]
    unsafe fn prov_threat_for(&self, idx: usize, province: usize, eval_obj: usize) -> i64 {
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
    fn land_bucket_entries(&self, prov_id: usize) -> Option<(u32, &[CompactEntry])> {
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
    fn bucket_entries(&self, bucket_ptr: usize) -> Option<(u32, &[CompactEntry])> {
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
    unsafe fn province_index(&self, province: usize) -> Option<usize> {
        if self.provinces_base == 0 || province < self.provinces_base {
            return None;
        }
        let id = unsafe { *((province + PROVINCE_ID) as *const i32) };
        if id < 0 {
            return None;
        }
        let idx = id as usize;
        if idx < self.prov_unit_flags.len() && self.provinces_base + idx * PROVINCE_SIZE == province {
            Some(idx)
        } else {
            None
        }
    }
}

/// Cached bucket `(enemy_sum, friendly_sum)` for one country when no unit was
/// excluded. Valid to reuse for any `query_unit` of the same country not
/// present in `own_units[..own_count]` (with `own_count <= 4`).
#[derive(Clone, Copy)]
struct CachedBucketRatio {
    enemy_sum: f32,
    friendly_sum: f32,
    own_units: [usize; 4],
    own_count: u8,
}

#[derive(Default)]
struct WorkerCache {
    generation: u64,
    world_gen: u64,
    active_owner_idx: i16,
    active_owner_valid: bool,
    enemy_bits: Vec<u64>,
    ratio_cache: FastMap<(u32, i32, u8), CachedBucketRatio>,
    ally: FastMap<(i16, i16), bool>,
    country_access: FastMap<(usize, u64, u8), u8>,
    army_access: FastMap<(usize, i32, u8, u64, usize), u8>,
}

impl WorkerCache {
    #[inline]
    fn sync_generation(&mut self, generation: u64) {
        if self.generation != generation {
            let world_gen = crate::world_generation();
            self.active_owner_valid = false;
            if self.world_gen != world_gen {
                // Campaign/world changed: release backing heap buffers promptly.
                self.enemy_bits = Vec::new();
                self.ratio_cache = FastMap::default();
                self.ally = FastMap::default();
                self.country_access = FastMap::default();
                self.army_access = FastMap::default();
                self.world_gen = world_gen;
            } else {
                self.ratio_cache.clear();
                self.ally.clear();
                self.country_access.clear();
                self.army_access.clear();
                if self.ratio_cache.capacity() > MAX_WORKER_COUNTRY_ACCESS_ENTRIES {
                    self.ratio_cache = FastMap::default();
                }
            }
            self.generation = generation;
        }
    }

    #[inline]
    fn insert_bounded<K: Eq + std::hash::Hash, V>(map: &mut FastMap<K, V>, limit: usize, key: K, val: V) {
        if map.len() >= limit {
            map.clear();
        }
        map.insert(key, val);
    }

    #[inline]
    unsafe fn sync_owner_enemies(&mut self, generation: u64, owner_idx: i16, enemies_ptr: usize, enemies_count: i32) {
        self.sync_generation(generation);
        if self.active_owner_valid && self.active_owner_idx == owner_idx {
            return;
        }
        self.active_owner_idx = owner_idx;
        self.active_owner_valid = true;
        self.ratio_cache.clear();
        self.enemy_bits.fill(0);
        if enemies_count > 0 && enemies_ptr != 0 {
            let mut cur = enemies_ptr;
            let end = enemies_ptr + (enemies_count as usize) * 16;
            while cur != end {
                let id = unsafe { *(cur as *const i32) };
                if id >= 0 {
                    let word = (id as usize) >> 6;
                    if word >= self.enemy_bits.len() {
                        self.enemy_bits.resize(word + 1, 0);
                    }
                    self.enemy_bits[word] |= 1u64 << ((id as usize) & 63);
                }
                cur += 16;
            }
        }
    }

    #[inline]
    fn is_enemy(&self, target_idx: i16) -> bool {
        if target_idx < 0 {
            return false;
        }
        let idx = target_idx as usize;
        let word = idx >> 6;
        word < self.enemy_bits.len() && ((self.enemy_bits[word] >> (idx & 63)) & 1) != 0
    }
}

thread_local! {
    static WORKER_CACHE: RefCell<WorkerCache> = RefCell::new(WorkerCache::default());
    /// Nesting counter set while `checked` mode invokes `ORIGINAL_*` so inner
    /// hooks in this module pass through to unhooked vanilla logic instead of
    /// comparing against our own cached answers or triggering verification cascades.
    static IN_CHECKED_COMPARE: Cell<u32> = const { Cell::new(0) };
}

#[inline]
fn in_checked_compare() -> bool {
    IN_CHECKED_COMPARE.with(|c| c.get() != 0)
}

struct CheckedCompareGuard;

impl CheckedCompareGuard {
    #[inline]
    fn enter() -> Self {
        IN_CHECKED_COMPARE.with(|c| c.set(c.get() + 1));
        Self
    }
}

impl Drop for CheckedCompareGuard {
    fn drop(&mut self) {
        IN_CHECKED_COMPARE.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Drops the recycled [`ThreatSnapshot`] buffer on world reset so campaign-sized
/// snapshot arrays are released promptly when returning to the menu or loading.
pub fn on_world_reset() {
    drop(SNAPSHOT.take_recycled());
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
unsafe fn unit_owner_tag(unit: usize) -> Option<u64> {
    let vtable = unsafe { *(unit as *const usize) };
    if vtable == 0 {
        return None;
    }
    let mut tag = 0u64;
    let get_tag: unsafe extern "C" fn(usize, *mut u64) -> *mut u64 = unsafe { std::mem::transmute(*((vtable + UNIT_OWNER_TAG_SLOT) as *const usize)) };
    unsafe { get_tag(unit, &mut tag) };
    Some(tag)
}

#[inline]
unsafe fn unit_is_fleet(unit: usize) -> Option<bool> {
    let vtable = unsafe { *(unit as *const usize) };
    if vtable == 0 {
        return None;
    }
    let is_fleet: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_IS_FLEET_SLOT) as *const usize)) };
    let val = unsafe { is_fleet(unit) };
    Some(val != 0)
}

/// Pure unit strength and leader-pip computation matching `0x177df0` for both
/// land and naval units. Returns `None` if an unexpected null or negative
/// index is encountered so the caller can fall back to the game's function.
unsafe fn compute_unit_strength_and_pips(m: &eu4_harmony_core_native::memory::Memory, unit: usize) -> Option<(i64, i32)> {
    let is_fleet = unsafe { unit_is_fleet(unit) }?;
    if !is_fleet {
        let attached = unsafe { *((unit + ATTACHED_TO) as *const usize) };
        let loc = unsafe { *((unit + LOCATION) as *const usize) };
        if attached != 0 && unsafe { *((attached + LOCATION) as *const usize) } == loc {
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
        let loc = unsafe { *((unit + LOCATION) as *const usize) };
        if loc == 0 {
            return None;
        }
        let geom = unsafe { *((loc + PROVINCE_GEOM) as *const usize) };
        if geom == 0 {
            return None;
        }
        let terrain_type = unsafe { *((geom + GEOM_TERRAIN_TYPE) as *const usize) };
        if terrain_type == 0 {
            return None;
        }
        let flag: u8 = if unsafe { *((terrain_type + TERRAIN_INLAND_SEA) as *const u8) } != 0 {
            2
        } else {
            let b = unsafe { *((geom + GEOM_FLAGS) as *const u8) };
            if (b as i8) < 0 {
                1
            } else if (b & 8) != 0 {
                3
            } else {
                0
            }
        };
        let owner_idx = ((unsafe { *((unit + OWNER) as *const u64) }) >> 32) as i16;
        if owner_idx < 0 {
            return None;
        }
        let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
        let (countries, country_count) = unsafe { countries::list_and_count(country_mgr) }?;
        if (owner_idx as usize) >= country_count {
            return None;
        }
        let owner_country = unsafe { *((countries + (owner_idx as usize) * 8) as *const usize) };
        if owner_country == 0 {
            return None;
        }
        type CountryMods = unsafe extern "C" fn(usize) -> usize;
        let get_mods: CountryMods = unsafe { std::mem::transmute(m.at(COUNTRY_MODIFIERS.rva())) };
        let mods = unsafe { get_mods(owner_country + COUNTRY_CACHED_DATA) };
        let mut out = 0i64;
        let mut dummy = 0i32;
        type FleetStr = unsafe extern "C" fn(usize, *mut i64, usize, u8, u8, u8, *mut i32, u8, i32, usize) -> *mut i64;
        let f: FleetStr = unsafe { std::mem::transmute(m.at(FLEET_STRENGTH)) };
        unsafe { f(unit, &mut out, mods + 8, 1, 0, flag, &mut dummy, 0, 7, 0) };
        let mut pips = 0i32;
        let leader = unsafe { *((unit + UNIT_LEADER) as *const usize) };
        if leader != 0 {
            let l_vtable = unsafe { *(leader as *const usize) };
            if l_vtable != 0 {
                let is_real: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((l_vtable + LEADER_REAL_SLOT) as *const usize)) };
                if unsafe { is_real(leader) } != 0 {
                    pips = unsafe { *((leader + LEADER_SHOCK_PIPS) as *const i32) + *((leader + LEADER_FIRE_PIPS) as *const i32) };
                }
            }
        }
        Some((out, pips))
    }
}

/// Compacts one province-bucket vector (`land` or `naval`) into dense live
/// entries, preserving exact per-bucket order and reusing existing vectors.
unsafe fn compact_buckets_into(begin: usize, end: usize, live_map: &LiveIdTable, offsets: &mut Vec<u32>, entries: &mut Vec<CompactEntry>) {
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
        let prov = provinces_base + idx * PROVINCE_SIZE;
        let mut node = unsafe { *((prov + PROVINCE_UNITS) as *const usize) };
        while node != 0 {
            let unit = unsafe { *(node as *const usize) };
            node = unsafe { *((node + 0x10) as *const usize) };
            if unit == 0 || unsafe { unit_is_fleet(unit) }.unwrap_or(true) {
                continue;
            }
            flags[idx] |= PROV_HAS_STANDING_LAND;
            let path_count = unsafe { *((unit + UNIT_PATH_COUNT) as *const i32) };
            if path_count > 0 {
                let head = unsafe { *((unit + PATH) as *const usize) };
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

unsafe fn build_snapshot(m: &eu4_harmony_core_native::memory::Memory) -> Option<Box<ThreatSnapshot>> {
    let threat_map = m.at(THREAT_MAP);
    if unsafe { *((threat_map + THREAT_MAP_INITIALIZED) as *const u8) } == 0 {
        return None;
    }
    let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
    if country_mgr == 0 {
        log_once!("threat-queries: COUNTRY_MANAGER is null during AI stage; falling back to game");
        return None;
    }
    let Some((countries, country_count)) = (unsafe { countries::list_and_count(country_mgr) }) else {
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
                let raw_owner = ((unsafe { *((unit_ptr + OWNER) as *const u64) }) >> 32) as i16 as i32;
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
        let base = unsafe { *((world + WORLD_PROVINCES) as *const usize) };
        let end = unsafe { *((world + WORLD_PROVINCES_END) as *const usize) };
        let count = if base != 0 { end.saturating_sub(base) / PROVINCE_SIZE } else { 0 };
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
    let world_date_raw = if world != 0 { unsafe { *((world + WORLD_DATE) as *const i32) } } else { 0 };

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

/// Priority score for parallel AI task dispatch (non-`-seed` mode only):
/// countries at war on their army-search day (`(day % 3) == (country_index % 3)`)
/// spend multiples of their 30-day EMA in `0x1022b0`, so scheduling them first
/// reduces single-country straggler tail waits.
#[inline]
fn schedule_priority(ema: f64, is_search_day: bool, at_war: bool) -> f64 {
    let ema = if ema.is_finite() && ema > 0.0 { ema } else { 0.0 };
    let factor = match (is_search_day, at_war) {
        (true, true) => 3.0,
        (true, false) => 1.5,
        (false, _) => 1.0,
    };
    ema * factor
}

unsafe fn prioritize_search_day_tasks(m: &eu4_harmony_core_native::memory::Memory, list_obj: usize, countries: usize, country_count: usize) {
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
    let date_ptr = world + WORLD_DATE;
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
            let at_war = country != 0 && unsafe { *((country + COUNTRY_ENEMIES_COUNT) as *const i32) } > 0;
            (schedule_priority(ema, is_search_day, at_war), ai)
        })
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (slot, (_, ai)) in slice.iter_mut().zip(keyed) {
        *slot = ai;
    }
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

#[inline]
unsafe fn is_land_province(province: usize) -> bool {
    let geom = unsafe { *((province + PROVINCE_GEOM) as *const usize) };
    geom != 0 && (unsafe { *((geom + GEOM_FLAGS) as *const u8) } & LAND) != 0
}

#[inline]
unsafe fn unit_is_army(unit: usize) -> Option<bool> {
    let vtable = unsafe { *(unit as *const usize) };
    if vtable == 0 {
        return None;
    }
    let f: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_IS_ARMY_SLOT) as *const usize)) };
    Some(unsafe { f(unit) } != 0)
}

#[inline]
unsafe fn unit_is_hired(unit: usize) -> Option<bool> {
    let vtable = unsafe { *(unit as *const usize) };
    if vtable == 0 {
        return None;
    }
    let f: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_IS_HIRED_SLOT) as *const usize)) };
    Some(unsafe { f(unit) } != 0)
}

#[inline]
unsafe fn unit_is_exiled(m: &eu4_harmony_core_native::memory::Memory, unit: usize) -> bool {
    type IsExiled = unsafe extern "C" fn(usize) -> u8;
    let f: IsExiled = unsafe { std::mem::transmute(m.at(UNIT_IS_EXILED_FN)) };
    unsafe { f(unit) != 0 }
}

unsafe fn classify_army_access(m: &eu4_harmony_core_native::memory::Memory, unit: usize) -> ArmyAccessClass {
    if unsafe { unit_is_fleet(unit) }.unwrap_or(true) {
        return ArmyAccessClass::Other;
    }
    if unsafe { *((unit + ATTACHED_TO) as *const usize) } != 0 {
        return ArmyAccessClass::Other;
    }
    if unsafe { unit_is_hired(unit) }.unwrap_or(true) {
        return ArmyAccessClass::Other;
    }
    let leader = unsafe { *((unit + UNIT_LEADER) as *const usize) };
    if leader == 0 {
        return ArmyAccessClass::Other;
    }
    let ltype = unsafe { *((leader + LEADER_TYPE) as *const i32) };
    if ltype == 2 || ltype == 3 {
        return ArmyAccessClass::Other;
    }
    if unsafe { unit_is_exiled(m, unit) } {
        return ArmyAccessClass::Other;
    }
    let owner_idx = (unsafe { *((unit + OWNER) as *const u64) } >> 32) as i16;
    let return_prov = unsafe { *((unit + UNIT_RETURN_PROV) as *const usize) };
    let prev_prov = unsafe { *((unit + UNIT_PREV_PROV) as *const usize) };
    let locked_loc = if unsafe { *((unit + UNIT_LOCKED_EXEMPT) as *const u8) } != 0 { unsafe { *((unit + LOCATION) as *const usize) } } else { 0 };
    ArmyAccessClass::Plain { owner_idx, return_prov, prev_prov, locked_loc }
}

unsafe fn compute_unit_fort_zoc_meta(m: &eu4_harmony_core_native::memory::Memory, snap: &ThreatSnapshot, unit: usize) -> Option<UnitFortZocMeta> {
    let raw_owner = (unsafe { *((unit + OWNER) as *const u64) } >> 32) as i16;
    if raw_owner as i32 == snap.special[0] {
        return Some(UnitFortZocMeta::Exempt);
    }
    type HasMod = unsafe extern "C" fn(usize, u32, u8) -> u8;
    let has_mod: HasMod = unsafe { std::mem::transmute(m.at(UNIT_HAS_MODIFIER_FN.rva())) };
    if unsafe { has_mod(unit, MODIFIER_IGNORE_FORTS, 0) } != 0 {
        return Some(UnitFortZocMeta::Exempt);
    }
    if !unsafe { unit_is_army(unit) }? {
        return Some(UnitFortZocMeta::Exempt);
    }
    if unsafe { unit_is_exiled(m, unit) } {
        return Some(UnitFortZocMeta::Exempt);
    }
    let mil_tag = if unsafe { unit_is_hired(unit) }? {
        let vtable = unsafe { *(unit as *const usize) };
        let as_army: unsafe extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*((vtable + UNIT_AS_ARMY_SLOT) as *const usize)) };
        let army_obj = unsafe { as_army(unit) };
        if army_obj == 0 {
            return None;
        }
        type HiredTag = unsafe extern "C" fn(usize, *mut u64) -> *mut u64;
        let get_tag: HiredTag = unsafe { std::mem::transmute(m.at(UNIT_HIRED_TAG_FN)) };
        let mut out = 0u64;
        unsafe { *get_tag(army_obj, &mut out) }
    } else {
        unsafe { *((unit + OWNER) as *const u64) }
    };
    let init_r12 = unsafe { *((unit + UNIT_RETURN_PROV) as *const usize) };
    let init_r13 = unsafe { *((unit + UNIT_PREV_PROV) as *const usize) };
    Some(UnitFortZocMeta::Active { mil_tag, init_r12, init_r13 })
}

/// Summarizes the backward route walk (`0xd4533a..0xd45482`) for a frozen army
/// into `(walked_r12, first_prov, second_prov)` independent of `from_prov`:
/// for any `from_prov`, `r13` equals `first_prov` if `first_prov != 0 &&
/// first_prov != from_prov`, else `second_prov` if `second_prov != 0`, else
/// `init_r13`.
fn summarize_route_walk(
    mut tail: usize,
    prepend_id: Option<i32>,
    init_r12: usize,
    read_node: impl Fn(usize) -> (i32, usize),
    mut visit_province: impl FnMut(i32) -> Option<(usize, bool)>,
) -> Option<(usize, usize, usize)> {
    let mut r12 = init_r12;
    let mut first_prov = 0usize;
    let mut second_prov = 0usize;
    let mut step = |prov_id: i32| -> Option<bool> {
        let (prov, clears_zoc) = visit_province(prov_id)?;
        if first_prov == 0 {
            first_prov = prov;
        } else if second_prov == 0 && prov != first_prov {
            second_prov = prov;
        }
        if clears_zoc {
            r12 = prov;
            return Some(true);
        }
        Some(false)
    };
    let mut steps = 0usize;
    while tail != 0 {
        if steps >= MAX_ROUTE_WALK_STEPS {
            return None;
        }
        steps += 1;
        let (prov_id, prev) = read_node(tail);
        if step(prov_id)? {
            return Some((r12, first_prov, second_prov));
        }
        tail = prev;
    }
    if let Some(prov_id) = prepend_id {
        let _ = step(prov_id)?;
    }
    Some((r12, first_prov, second_prov))
}

#[inline]
fn resolve_route_r13(first_prov: usize, second_prov: usize, from_prov: usize, init_r13: usize) -> usize {
    if first_prov != 0 && first_prov != from_prov {
        first_prov
    } else if second_prov != 0 && second_prov != from_prov {
        second_prov
    } else {
        init_r13
    }
}

unsafe fn compute_unit_route_walk(
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    unit: usize,
    mil_tag: u64,
    init_r12: usize,
) -> Option<(usize, usize, usize)> {
    if snap.provinces_base == 0 {
        return None;
    }
    let head = unsafe { *((unit + PATH) as *const usize) };
    let tail = unsafe { *((unit + PATH + 8) as *const usize) };
    let count = unsafe { *((unit + UNIT_PATH_COUNT) as *const i32) };
    let loc = unsafe { *((unit + LOCATION) as *const usize) };
    let prepend_id = if loc != 0 {
        let vtable = unsafe { *(unit as *const usize) };
        if vtable == 0 {
            return None;
        }
        let locked_fn: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_LOCKED_IN_MOVE_SLOT) as *const usize)) };
        if unsafe { locked_fn(unit) } != 0 {
            let loc_id = unsafe { *((loc + PROVINCE_ID) as *const i32) };
            if count == 0 || head == 0 || unsafe { *(head as *const i32) } != loc_id {
                Some(loc_id)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let provinces = snap.provinces_base;
    let prov_count = snap.prov_unit_flags.len();
    summarize_route_walk(
        tail,
        prepend_id,
        init_r12,
        |node| unsafe { (*(node as *const i32), *((node + 8) as *const usize)) },
        |prov_id| {
            if prov_id < 0 || (prov_id as usize) >= prov_count {
                return None;
            }
            let prov = provinces + (prov_id as usize) * PROVINCE_SIZE;
            let clears_zoc = unsafe { is_land_province(prov) } && !unsafe { cached_prov_in_enemy_zoc(m, snap, prov_id, prov, mil_tag) };
            Some((prov, clears_zoc))
        },
    )
}

#[inline]
unsafe fn cached_prov_in_enemy_zoc(m: &eu4_harmony_core_native::memory::Memory, snap: &ThreatSnapshot, prov_id: i32, province: usize, mil_tag: u64) -> bool {
    let tag_idx = (mil_tag >> 32) as i16;
    let key = ((tag_idx as u16 as u64) << 32) | (prov_id as u32 as u64);
    if let Some(v) = snap.prov_in_enemy_zoc.get(key) {
        return v;
    }
    type EnemyZocFn = unsafe extern "C" fn(usize, u64) -> usize;
    let f: EnemyZocFn = unsafe { std::mem::transmute(m.at(PROVINCE_ENEMY_ZOC_FN.rva())) };
    let v = unsafe { f(province, mil_tag) != 0 };
    snap.prov_in_enemy_zoc.insert(key, v);
    v
}

/// Exact match for `0x374a70(countries[country_idx], mil_tag, "---")` where the
/// third argument's valid byte (`param_3 >> 56`) is 0.
#[inline]
unsafe fn is_friendly_or_same(snap: &ThreatSnapshot, country_idx: i16, mil_tag_idx: i16) -> Option<bool> {
    if country_idx < 0 || (country_idx as usize) >= snap.country_count || mil_tag_idx < 0 || (mil_tag_idx as usize) >= snap.country_count {
        return None;
    }
    let country = unsafe { *((snap.countries + (country_idx as usize) * 8) as *const usize) };
    if country == 0 {
        return None;
    }
    let c_tag_idx = (unsafe { *((country + COUNTRY_TAG) as *const u64) } >> 32) as i16;
    if c_tag_idx == mil_tag_idx {
        return Some(true);
    }
    let relations_ptr = unsafe { *((country + COUNTRY_RELATIONS) as *const usize) };
    if relations_ptr == 0 {
        return None;
    }
    let friendly = unsafe { *((relations_ptr + COUNTRY_RELATION_FRIENDLY + (mil_tag_idx as usize) * COUNTRY_RELATION_STRIDE) as *const i16) != 0 };
    Some(friendly)
}

/// Exact match for the inline country hostility check in `0xd45756..0xd45802`
/// and `0xd45850..0xd458db`: returns whether `countries[country_idx]` is hostile
/// to `other_idx`.
#[inline]
unsafe fn country_is_hostile_to(snap: &ThreatSnapshot, country_idx: i16, other_idx: i16) -> Option<bool> {
    if country_idx < 0 || (country_idx as usize) >= snap.country_count {
        return None;
    }
    let country = unsafe { *((snap.countries + (country_idx as usize) * 8) as *const usize) };
    if country == 0 {
        return None;
    }
    let c_tag_idx = (unsafe { *((country + COUNTRY_TAG) as *const u64) } >> 32) as i16;
    if other_idx == c_tag_idx {
        return Some(false);
    }
    let c_24 = unsafe { *((country + COUNTRY_TAG_INDEX) as *const i16) };
    if snap.is_special(other_idx as i32) || snap.is_special(c_24 as i32) {
        return Some(true);
    }
    let enemies_count = unsafe { *((country + COUNTRY_ENEMIES_COUNT) as *const i32) };
    if enemies_count <= 0 {
        return Some(false);
    }
    let enemies_ptr = unsafe { *((country + COUNTRY_ENEMIES_PTR) as *const usize) };
    if enemies_ptr == 0 {
        return Some(false);
    }
    // Fast path when the worker's active enemy bitset already matches `country_idx`.
    let bitset_hit = WORKER_CACHE.with(|cell| {
        let cache = cell.borrow();
        if cache.generation == snap.generation && cache.active_owner_valid && cache.active_owner_idx == country_idx {
            Some(cache.is_enemy(other_idx))
        } else {
            None
        }
    });
    if let Some(v) = bitset_hit {
        return Some(v);
    }
    let target = other_idx as i32;
    let mut cur = enemies_ptr;
    let end = enemies_ptr + (enemies_count as usize) * 16;
    while cur != end {
        if unsafe { *(cur as *const i32) } == target {
            return Some(true);
        }
        cur += 16;
    }
    Some(false)
}

#[derive(Clone, Copy)]
struct ProvRef {
    idx: usize,
    ptr: usize,
}

#[derive(Clone, Copy)]
struct RatioQuery {
    query_unit: usize,
    include_neutral_quarter: bool,
    self_strength: f32,
}

unsafe fn eval_fort_zoc_blocked(
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    unit_idx: usize,
    to: ProvRef,
    from: ProvRef,
    check_route_history: u8,
) -> Option<u8> {
    let (to_idx, to_prov) = (to.idx, to.ptr);
    let (from_idx, from_prov) = (from.idx, from.ptr);
    if !unsafe { is_land_province(to_prov) } || !unsafe { is_land_province(from_prov) } {
        return Some(0);
    }
    let u = &snap.units[unit_idx];
    let UnitFortZocMeta::Active { mil_tag, init_r12, init_r13 } = u.fort_zoc_meta(m, snap)? else {
        return Some(0);
    };

    let (r12, r13) = if check_route_history != 0 {
        let (walked_r12, first, second) = u.route_walk_summary(m, snap, mil_tag, init_r12)?;
        (walked_r12, resolve_route_r13(first, second, from_prov, init_r13))
    } else {
        (init_r12, init_r13)
    };

    let to_geom = unsafe { *((to_prov + PROVINCE_GEOM) as *const usize) };
    if to_geom == 0 || (unsafe { *((to_geom + GEOM_ZOC_BYPASS) as *const u8) } & 1) != 0 {
        return Some(0);
    }
    // `to_prov` is already verified non-zero and land above, so equality with
    // `r13` or `r12` implies that target is also non-zero and land.
    if to_prov == r13 || to_prov == r12 {
        return Some(0);
    }

    let mil_tag_idx = (mil_tag >> 32) as i16;
    let to_owner = (unsafe { *((to_prov + PROV_OWNER) as *const u64) } >> 32) as i16;
    let to_ctrl = (unsafe { *((to_prov + PROV_CONTROLLER) as *const u64) } >> 32) as i16;

    let to_has_fort_or_zoc = snap.fort_zoc_for(to_idx, to_prov) != 0 || {
        let fort_level = if unsafe { *((to_prov + PROV_FORT_TYPE_FLAG) as *const u8) } == PROV_FORT_MOTHBALLED {
            unsafe { *((to_prov + PROV_FORT_LEVEL_ALT) as *const i32) }
        } else {
            unsafe { *((to_prov + PROV_FORT_LEVEL) as *const i32) }
        };
        fort_level > 0
    };
    if to_has_fort_or_zoc && unsafe { is_friendly_or_same(snap, to_owner, mil_tag_idx) }? && to_owner == to_ctrl {
        return Some(0);
    }

    let from_owner = (unsafe { *((from_prov + PROV_OWNER) as *const u64) } >> 32) as i16;
    let from_ctrl = (unsafe { *((from_prov + PROV_CONTROLLER) as *const u64) } >> 32) as i16;
    if snap.fort_zoc_for(from_idx, from_prov) != 0 && unsafe { is_friendly_or_same(snap, from_owner, mil_tag_idx) }? && from_owner == from_ctrl {
        return Some(0);
    }
    if r12 == 0 && unsafe { is_friendly_or_same(snap, to_owner, mil_tag_idx) }? && to_owner == to_ctrl {
        return Some(0);
    }

    let from_id = from_idx as i32;
    if !unsafe { cached_prov_in_enemy_zoc(m, snap, from_id, from_prov, mil_tag) } {
        return Some(0);
    }

    let mut blocked = 1u8;
    type HasHostileFortFn = unsafe extern "C" fn(usize) -> u8;
    let has_hostile_fort: HasHostileFortFn = unsafe { std::mem::transmute(m.at(PROVINCE_HAS_HOSTILE_FORT_FN)) };
    if unsafe { has_hostile_fort(from_prov) } == 0 || unsafe { is_friendly_or_same(snap, from_ctrl, mil_tag_idx) }? {
        blocked = u8::from(!unsafe { is_friendly_or_same(snap, to_ctrl, mil_tag_idx) }?);
    }

    if unsafe { *((from_prov + PROV_HAS_ACTIVE_FORT) as *const u8) } != 0 && unsafe { country_is_hostile_to(snap, mil_tag_idx, from_ctrl) }? {
        return Some(blocked);
    }

    let zoc_begin = unsafe { *((from_prov + PROV_ZOC_FORTS_BEGIN) as *const usize) };
    let zoc_end = unsafe { *((from_prov + PROV_ZOC_FORTS_END) as *const usize) };
    let zoc_count = (zoc_end.wrapping_sub(zoc_begin) as isize >> 2) as i32;
    if zoc_count > 0 && zoc_begin != 0 {
        let to_id = to_idx as i32;
        for i in 0..(zoc_count as usize) {
            let fort_id = unsafe { *((zoc_begin + i * 4) as *const i32) };
            // Check province ID first; only the matching province can trigger `goto LAB_0xd458f5`.
            if fort_id == to_id && unsafe { country_is_hostile_to(snap, to_ctrl, mil_tag_idx) }? {
                return Some(0);
            }
        }
    }

    Some(blocked)
}

#[inline]
unsafe fn eval_both_fns_match(snap: &ThreatSnapshot, eval_obj: usize) -> bool {
    if eval_obj == 0 {
        return false;
    }
    let vtable = unsafe { *(eval_obj as *const usize) };
    vtable != 0
        && unsafe { *((vtable + 8) as *const usize) } == snap.strength_fn_addr
        && unsafe { *((vtable + PROV_THREAT_VTABLE_SLOT) as *const usize) } == snap.prov_threat_fn_addr
}

#[inline]
fn round_q15_milli(val: i64) -> i32 {
    let f = (val as f32) * SCALE_Q15;
    let scaled = f * 1000.0_f32 + 0.5_f32;
    let rounded = if f < 0.0_f32 { scaled.floor() } else { scaled };
    f32_to_i32_cvtt(rounded)
}

unsafe fn eval_prov_threat_contrib(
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

    let prov = snap.provinces_base + prov_idx * PROVINCE_SIZE;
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

#[inline]
unsafe fn eval_strength_fn_matches(snap: &ThreatSnapshot, eval_obj: usize) -> bool {
    if eval_obj == 0 {
        return false;
    }
    let vtable = unsafe { *(eval_obj as *const usize) };
    vtable != 0 && unsafe { *((vtable + 8) as *const usize) } == snap.strength_fn_addr
}

/// Matches MSVC x64 `cvttss2si` (`(int)f`): out-of-range and NaN produce
/// `i32::MIN` (`0x8000_0000`) rather than Rust's saturating `as i32`.
#[inline]
fn f32_to_i32_cvtt(v: f32) -> i32 {
    if (-2_147_483_648.0_f32..2_147_483_648.0_f32).contains(&v) {
        v as i32
    } else {
        i32::MIN
    }
}

#[inline]
fn round_threat_ratio(enemy_sum: f32, friendly_sum: f32, self_strength: f32) -> i32 {
    if self_strength <= 0.0_f32 {
        1_000_000_000
    } else {
        let ratio = enemy_sum / (friendly_sum + self_strength);
        let scaled = ratio * 1000.0_f32 + 0.5_f32;
        let rounded = if ratio < 0.0_f32 { scaled.floor() } else { scaled };
        f32_to_i32_cvtt(rounded)
    }
}

#[inline]
fn round_threat_sum(threat_sum: f32) -> i32 {
    let scaled = threat_sum * 1000.0_f32 + 0.5_f32;
    let rounded = if threat_sum < 0.0_f32 { scaled.floor() } else { scaled };
    f32_to_i32_cvtt(rounded)
}

unsafe fn eval_threat_ratio_parts(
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
    let q_country_tag_idx = (unsafe { *((q_country + COUNTRY_TAG) as *const u64) } >> 32) as i16;
    let q_country_24 = unsafe { *((q_country + COUNTRY_TAG_INDEX) as *const i16) };
    let q_is_special = snap.is_special(q_country_24 as i32);
    let relations_ptr = unsafe { *((q_country + COUNTRY_RELATIONS) as *const usize) };
    let enemies_count = unsafe { *((q_country + COUNTRY_ENEMIES_COUNT) as *const i32) };
    let enemies_ptr = if enemies_count > 0 { unsafe { *((q_country + COUNTRY_ENEMIES_PTR) as *const usize) } } else { 0 };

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
                    unsafe { *((relations_ptr + COUNTRY_RELATION_FRIENDLY + (u.owner_idx as usize) * COUNTRY_RELATION_STRIDE) as *const i16) != 0 }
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
unsafe fn eval_threat_ratio(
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

unsafe fn eval_threat_sum(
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
    let q_country_tag_idx = (unsafe { *((q_country + COUNTRY_TAG) as *const u64) } >> 32) as i16;
    let q_country_24 = unsafe { *((q_country + COUNTRY_TAG_INDEX) as *const i16) };
    let q_is_special = snap.is_special(q_country_24 as i32);
    let enemies_count = unsafe { *((q_country + COUNTRY_ENEMIES_COUNT) as *const i32) };
    let enemies_ptr = if enemies_count > 0 { unsafe { *((q_country + COUNTRY_ENEMIES_PTR) as *const usize) } } else { 0 };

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

#[called_by_game]
unsafe extern "C" fn threat_ratio_query(out: *mut i32, bucket_ptr: usize, max_days: i32, stamp_map: usize, ctx: usize) -> *mut i32 {
    if !in_checked_compare() {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if stamp_map == snap.stamp_map_addr && unsafe { eval_strength_fn_matches(snap, *((ctx + 0x10) as *const usize)) } {
                if let Some((bucket_key, entries)) = snap.bucket_entries(bucket_ptr) {
                    let m = eu4_harmony_core_native::hooked_memory();
                    if let Some(ours) = unsafe { eval_threat_ratio(&m, snap, bucket_key, entries, max_days, ctx) } {
                        if speed::checked(&SPEED_UP) {
                            let _cmp = CheckedCompareGuard::enter();
                            let mut game = 0i32;
                            unsafe { ORIGINAL_THREAT_RATIO.get()(&mut game, bucket_ptr, max_days, stamp_map, ctx) };
                            speed::compared(&SPEED_UP, ours == game, || {
                                format!("threat ratio bucket {bucket_ptr:#x} (max_days={max_days}): snapshot={ours}, game={game}")
                            });
                        }
                        unsafe { *out = ours };
                        return out;
                    }
                }
            }
        }
    }
    unsafe { ORIGINAL_THREAT_RATIO.get()(out, bucket_ptr, max_days, stamp_map, ctx) }
}

#[called_by_game]
unsafe extern "C" fn threat_sum_query(out: *mut i32, bucket_ptr: usize, max_days: i32, stamp_map: usize, ctx: usize) -> *mut i32 {
    if !in_checked_compare() {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if stamp_map == snap.stamp_map_addr && unsafe { eval_strength_fn_matches(snap, *((ctx + 0x10) as *const usize)) } {
                if let Some((_, entries)) = snap.bucket_entries(bucket_ptr) {
                    let m = eu4_harmony_core_native::hooked_memory();
                    if let Some(ours) = unsafe { eval_threat_sum(&m, snap, entries, max_days, ctx) } {
                        if speed::checked(&SPEED_UP) {
                            let _cmp = CheckedCompareGuard::enter();
                            let mut game = 0i32;
                            unsafe { ORIGINAL_THREAT_SUM.get()(&mut game, bucket_ptr, max_days, stamp_map, ctx) };
                            speed::compared(&SPEED_UP, ours == game, || {
                                format!("threat sum bucket {bucket_ptr:#x} (max_days={max_days}): snapshot={ours}, game={game}")
                            });
                        }
                        unsafe { *out = ours };
                        return out;
                    }
                }
            }
        }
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
    if !in_checked_compare() && !out.is_null() && buckets_ptr != 0 && !target_date.is_null() && eval_obj != 0 && ratio_ctx != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if threat_map == snap.threat_map_addr
                && unsafe { eval_both_fns_match(snap, eval_obj) }
                && unsafe { eval_strength_fn_matches(snap, *((ratio_ctx + 0x10) as *const usize)) }
            {
                let buckets_begin = unsafe { *(buckets_ptr as *const usize) };
                let bucket_ptr = buckets_begin.wrapping_add((prov_id as usize).wrapping_mul(BUCKET_STRIDE));
                if let Some((bucket_key, entries)) = snap.bucket_entries(bucket_ptr) {
                    let target_raw = unsafe { *target_date };
                    let max_days = if target_raw == snap.world_date_raw.wrapping_add(DATE_PLUS_100_DAYS_HOURS) {
                        snap.world_plus_100_day - snap.threat_map_day
                    } else {
                        date_to_day(target_raw) - snap.threat_map_day
                    };
                    let m = eu4_harmony_core_native::hooked_memory();
                    if let (Some(ratio), Some(prov_contrib)) = (unsafe { eval_threat_ratio(&m, snap, bucket_key, entries, max_days, ratio_ctx) }, unsafe {
                        eval_prov_threat_contrib(&m, snap, prov_id as usize, unit, Some(eval_obj))
                    }) {
                        let ours = ratio.wrapping_add(prov_contrib);
                        if speed::checked(&SPEED_UP) {
                            let _cmp = CheckedCompareGuard::enter();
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
                            speed::compared(&SPEED_UP, ours == game, || {
                                format!("threat query with fort prov {prov_id} (unit={unit:#x}, max_days={max_days}): snapshot={ours}, game={game}")
                            });
                        }
                        unsafe { *out = ours };
                        return out;
                    }
                }
            }
        }
    }
    unsafe { ORIGINAL_THREAT_QUERY_WITH_FORT.get()(threat_map, out, buckets_ptr, prov_id, target_date, unit, scratch_pips, eval_obj, ratio_ctx) }
}

#[called_by_game]
unsafe extern "C" fn army_threat_at_prov_hook(ai_agent: usize, unit: usize, province: usize, quarter_flag: u8, include_neutral_quarter: u8) -> f32 {
    if !in_checked_compare() && unit != 0 && province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let (Some(unit_idx), Some(prov_idx)) = (snap.unit_by_ptr.get(unit), unsafe { snap.province_index(province) }) {
                if let Some((bucket_key, entries)) = snap.land_bucket_entries(prov_idx) {
                    let m = eu4_harmony_core_native::hooked_memory();
                    if let Some(unit_str) = snap.units[unit_idx as usize].strength(&m) {
                        let mut f = (unit_str as f32) * SCALE_Q15;
                        if quarter_flag != 0 {
                            f *= SCALE_020;
                        }
                        let scaled = f * 1000.0_f32 + 0.5_f32;
                        let rounded = if f < 0.0_f32 { scaled.floor() } else { scaled };
                        let self_strength = (f32_to_i32_cvtt(rounded) as f32) / 1000.0_f32;
                        let max_days = snap.world_plus_100_day - snap.threat_map_day;
                        let query = RatioQuery { query_unit: unit, include_neutral_quarter: include_neutral_quarter != 0, self_strength };
                        if let (Some(ratio), Some(prov_contrib)) =
                            (unsafe { eval_threat_ratio_parts(&m, snap, bucket_key, entries, max_days, query) }, unsafe {
                                eval_prov_threat_contrib(&m, snap, prov_idx, unit, None)
                            })
                        {
                            let ours = (ratio.wrapping_add(prov_contrib) as f32) / 1000.0_f32;
                            if speed::checked(&SPEED_UP) {
                                let _cmp = CheckedCompareGuard::enter();
                                let game = unsafe { ORIGINAL_ARMY_THREAT_AT_PROV.get()(ai_agent, unit, province, quarter_flag, include_neutral_quarter) };
                                speed::compared(&SPEED_UP, ours.to_bits() == game.to_bits(), || {
                                    format!(
                                        "army threat at prov {prov_idx} (unit={unit:#x}, q={quarter_flag}, n={include_neutral_quarter}): snapshot={ours}, game={game}"
                                    )
                                });
                            }
                            return ours;
                        }
                    }
                }
            }
        }
    }
    unsafe { ORIGINAL_ARMY_THREAT_AT_PROV.get()(ai_agent, unit, province, quarter_flag, include_neutral_quarter) }
}

#[called_by_game]
unsafe extern "C" fn strength_eval_hook(eval_obj: usize, out_strength: *mut i64, unit: usize, in_out_pips: *mut i32) -> *mut i64 {
    if !in_checked_compare() && unit != 0 && !out_strength.is_null() && !in_out_pips.is_null() {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            // Cache only live units anchored in the stage snapshot; transient
            // stack/heap units constructed during AI planning can reuse raw
            // addresses across evaluations within the same stage.
            if let Some(idx) = snap.unit_by_ptr.get(unit) {
                let m = eu4_harmony_core_native::hooked_memory();
                if let Some((strength, pips)) = snap.units[idx as usize].strength_and_pips(&m) {
                    let orig_pips = unsafe { *in_out_pips };
                    let new_pips = orig_pips.max(pips);
                    if speed::checked(&SPEED_UP) {
                        let _cmp = CheckedCompareGuard::enter();
                        let mut game_str = 0i64;
                        let mut game_pips = orig_pips;
                        unsafe { ORIGINAL_STRENGTH_EVAL.get()(eval_obj, &mut game_str, unit, &mut game_pips) };
                        speed::compared(&SPEED_UP, strength == game_str && new_pips == game_pips, || {
                            format!("strength eval unit {unit:#x}: snapshot=({strength}, {new_pips}), game=({game_str}, {game_pips})")
                        });
                    }
                    unsafe {
                        *in_out_pips = new_pips;
                        *out_strength = strength;
                    }
                    return out_strength;
                }
            }
        }
    }
    unsafe { ORIGINAL_STRENGTH_EVAL.get()(eval_obj, out_strength, unit, in_out_pips) }
}

#[called_by_game]
unsafe extern "C" fn unit_morale_hook(unit: usize, out: *mut i32, flag: u8) -> *mut i32 {
    if !in_checked_compare() && unit != 0 && !out.is_null() {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = snap.unit_by_ptr.get(unit) {
                let ours = snap.units[idx as usize].morale(flag);
                if speed::checked(&SPEED_UP) {
                    let _cmp = CheckedCompareGuard::enter();
                    let mut game = 0i32;
                    unsafe { ORIGINAL_UNIT_MORALE.get()(unit, &mut game, flag) };
                    speed::compared(&SPEED_UP, ours == game, || format!("unit morale unit {unit:#x} (flag={flag}): snapshot={ours}, game={game}"));
                }
                unsafe { *out = ours };
                return out;
            }
        }
    }
    unsafe { ORIGINAL_UNIT_MORALE.get()(unit, out, flag) }
}

#[called_by_game]
unsafe extern "C" fn province_fort_zoc_hook(province: usize) -> usize {
    if !in_checked_compare() {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = unsafe { snap.province_index(province) } {
                let ours = snap.fort_zoc_for(idx, province);
                if speed::checked(&SPEED_UP) {
                    let _cmp = CheckedCompareGuard::enter();
                    let game = unsafe { ORIGINAL_FORT_ZOC.get()(province) };
                    speed::compared(&SPEED_UP, ours == game, || format!("province fort ZoC {province:#x} (idx={idx}): snapshot={ours:#x}, game={game:#x}"));
                }
                return ours;
            }
        }
    }
    unsafe { ORIGINAL_FORT_ZOC.get()(province) }
}

#[called_by_game]
unsafe extern "C" fn fort_zoc_blocked_hook(unit: usize, to_prov: usize, from_prov: usize, check_route_history: u8) -> u8 {
    if !in_checked_compare() && unit != 0 && to_prov != 0 && from_prov != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let (Some(unit_idx), Some(to_idx), Some(from_idx)) =
                (snap.unit_by_ptr.get(unit), unsafe { snap.province_index(to_prov) }, unsafe { snap.province_index(from_prov) })
            {
                let m = eu4_harmony_core_native::hooked_memory();
                let to = ProvRef { idx: to_idx, ptr: to_prov };
                let from = ProvRef { idx: from_idx, ptr: from_prov };
                if let Some(ours) = unsafe { eval_fort_zoc_blocked(&m, snap, unit_idx as usize, to, from, check_route_history) } {
                    if speed::checked(&SPEED_UP) {
                        let _cmp = CheckedCompareGuard::enter();
                        let game = u8::from(unsafe { ORIGINAL_FORT_ZOC_BLOCKED.get()(unit, to_prov, from_prov, check_route_history) } != 0);
                        speed::compared(&SPEED_UP, ours == game, || {
                            format!("fort ZoC blocked unit {unit:#x} ({from_idx}->{to_idx}, hist={check_route_history}): snapshot={ours}, game={game}")
                        });
                    }
                    return ours;
                }
            }
        }
    }
    unsafe { ORIGINAL_FORT_ZOC_BLOCKED.get()(unit, to_prov, from_prov, check_route_history) }
}

#[called_by_game]
unsafe extern "C" fn supply_limit_hook(province: usize, out: *mut i32, country_tag: u64, tooltip: usize, flag: u8) -> *mut i32 {
    if !in_checked_compare() && tooltip == 0 && province != 0 && !out.is_null() {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(prov_idx) = unsafe { snap.province_index(province) } {
                let tag_idx = (country_tag >> 32) as i16;
                if let Some(key31) = SharedI32Cache::pack_key(tag_idx, prov_idx, flag != 0) {
                    let (ours, hit) = if let Some(v) = snap.supply_limit.get(key31) {
                        (v, true)
                    } else {
                        let mut v = 0i32;
                        unsafe { ORIGINAL_SUPPLY_LIMIT.get()(province, &mut v, country_tag, 0, flag) };
                        snap.supply_limit.insert(key31, v);
                        (v, false)
                    };
                    if hit && speed::checked(&SPEED_UP) {
                        let _cmp = CheckedCompareGuard::enter();
                        let mut game = 0i32;
                        unsafe { ORIGINAL_SUPPLY_LIMIT.get()(province, &mut game, country_tag, 0, flag) };
                        speed::compared(&SPEED_UP, ours == game, || {
                            format!("supply limit prov {prov_idx} (tag={tag_idx}, flag={flag}): cached={ours}, game={game}")
                        });
                    }
                    unsafe { *out = ours };
                    return out;
                }
            }
        }
    }
    unsafe { ORIGINAL_SUPPLY_LIMIT.get()(province, out, country_tag, tooltip, flag) }
}

#[called_by_game]
unsafe extern "C" fn country_primitive_hook(country: usize) -> u8 {
    if !in_checked_compare() && country != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            let idx = unsafe { *((country + COUNTRY_TAG_INDEX) as *const i16) };
            let matches_table = idx >= 0
                && (idx as usize) < snap.country_primitive.len()
                && (idx as usize) < snap.country_count
                && snap.countries != 0
                && unsafe { *((snap.countries + (idx as usize) * 8) as *const usize) } == country;
            if matches_table {
                let slot = unsafe { snap.country_primitive.get_unchecked(idx as usize) };
                let cached = slot.load(Ordering::Relaxed);
                let ours = if cached != PRIMITIVE_UNSET {
                    cached - 1
                } else {
                    let val = u8::from(unsafe { ORIGINAL_COUNTRY_PRIMITIVE.get()(country) } != 0);
                    slot.store(val + 1, Ordering::Relaxed);
                    val
                };
                if speed::checked(&SPEED_UP) {
                    let _cmp = CheckedCompareGuard::enter();
                    let game = u8::from(unsafe { ORIGINAL_COUNTRY_PRIMITIVE.get()(country) } != 0);
                    speed::compared(&SPEED_UP, ours == game, || format!("country primitive {country:#x} (idx={idx}): snapshot={ours}, game={game}"));
                }
                return ours;
            }
        }
    }
    unsafe { ORIGINAL_COUNTRY_PRIMITIVE.get()(country) }
}

#[called_by_game]
unsafe extern "C" fn country_access_hook(country: usize, target_tag: u64, p3: u8, p4: u8, tooltip: usize) -> u8 {
    if !in_checked_compare() && tooltip == 0 && country != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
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
            if hit && speed::checked(&SPEED_UP) {
                let _cmp = CheckedCompareGuard::enter();
                let game = u8::from(unsafe { ORIGINAL_COUNTRY_ACCESS.get()(country, target_tag, p3, p4, 0) } != 0);
                speed::compared(&SPEED_UP, ours == game, || {
                    format!("country access {country:#x} -> {target_tag:#x} (flags={flags}): cached={ours}, game={game}")
                });
            }
            return ours;
        }
    }
    unsafe { ORIGINAL_COUNTRY_ACCESS.get()(country, target_tag, p3, p4, tooltip) }
}

#[called_by_game]
unsafe extern "C" fn army_access_hook(army: usize, province: usize, p3: u8, p4: u8, p5: u8, p6: u64, tooltip: usize, p8: u8, access_map: usize) -> u8 {
    if !in_checked_compare() && tooltip == 0 && army != 0 && province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            // Cache only live armies anchored in the stage snapshot; transient
            // stack/heap units can reuse raw addresses within the same stage.
            if let Some(unit_idx) = snap.unit_by_ptr.get(army) {
                let prov_id = unsafe { *((province + PROVINCE_ID) as *const i32) };
                let norm_p6 = if (p6 >> 56) == 0 { 0 } else { p6 };
                let m = eu4_harmony_core_native::hooked_memory();
                // Fast process-wide shared path for plain land armies entering a
                // land province outside their own exempt retreat/location provinces.
                if norm_p6 == 0 && access_map == 0 && unsafe { is_land_province(province) } {
                    if let ArmyAccessClass::Plain { owner_idx, return_prov, prev_prov, locked_loc } = snap.units[unit_idx as usize].access_class(&m) {
                        if p5 != 0 || (province != return_prov && province != prev_prov && province != locked_loc) {
                            let plain_flags = u8::from(p3 != 0) | (u8::from(p8 != 0) << 1);
                            let key = ((owner_idx as u16 as u64) << 40) | ((prov_id as u32 as u64) << 8) | (plain_flags as u64);
                            let (ours, hit) = if let Some(v) = snap.plain_army_access.get(key) {
                                (u8::from(v), true)
                            } else {
                                let v = unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, 0, p8, 0) } != 0;
                                snap.plain_army_access.insert(key, v);
                                (u8::from(v), false)
                            };
                            if hit && speed::checked(&SPEED_UP) {
                                let _cmp = CheckedCompareGuard::enter();
                                let game = u8::from(unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, 0, p8, 0) } != 0);
                                speed::compared(&SPEED_UP, ours == game, || {
                                    format!(
                                        "plain army access owner {owner_idx} ({army:#x}) -> prov {prov_id} (flags={plain_flags}): cached={ours}, game={game}"
                                    )
                                });
                            }
                            return ours;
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
                if hit && speed::checked(&SPEED_UP) {
                    let _cmp = CheckedCompareGuard::enter();
                    let game = u8::from(unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, 0, p8, access_map) } != 0);
                    speed::compared(&SPEED_UP, ours == game, || format!("army access {army:#x} -> prov {prov_id} (flags={flags}): cached={ours}, game={game}"));
                }
                return ours;
            }
        }
    }
    unsafe { ORIGINAL_ARMY_ACCESS.get()(army, province, p3, p4, p5, p6, tooltip, p8, access_map) }
}

#[called_by_game]
unsafe extern "C" fn hostile_tag_at_hook(out_tag: *mut u64, army: usize, country_tag: u64, province: usize) {
    if !in_checked_compare() && province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = unsafe { snap.province_index(province) } {
                if (snap.prov_unit_flags[idx] & (PROV_HAS_STANDING_LAND | PROV_HAS_INCOMING_LAND)) == 0 {
                    if speed::checked(&SPEED_UP) && !out_tag.is_null() {
                        let _cmp = CheckedCompareGuard::enter();
                        let orig = unsafe { *out_tag };
                        let mut game = orig;
                        unsafe { ORIGINAL_HOSTILE_TAG_AT.get()(&mut game, army, country_tag, province) };
                        speed::compared(&SPEED_UP, game == orig, || format!("hostile tag at prov {idx}: snapshot skipped ({orig:#x}), game wrote {game:#x}"));
                    }
                    return;
                }
            }
        }
    }
    unsafe { ORIGINAL_HOSTILE_TAG_AT.get()(out_tag, army, country_tag, province) }
}

#[called_by_game]
unsafe extern "C" fn min_incoming_enemy_days_hook(army: usize, province: usize, min_regs: i32) -> i32 {
    if !in_checked_compare() && province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = unsafe { snap.province_index(province) } {
                if (snap.prov_unit_flags[idx] & PROV_HAS_INCOMING_LAND) == 0 {
                    if speed::checked(&SPEED_UP) {
                        let _cmp = CheckedCompareGuard::enter();
                        let game = unsafe { ORIGINAL_MIN_INCOMING_ENEMY_DAYS.get()(army, province, min_regs) };
                        speed::compared(&SPEED_UP, game == 10000, || format!("min incoming enemy days prov {idx}: snapshot=10000, game={game}"));
                    }
                    return 10000;
                }
            }
        }
    }
    unsafe { ORIGINAL_MIN_INCOMING_ENEMY_DAYS.get()(army, province, min_regs) }
}

/// Returns `true` when `0x10d600` is guaranteed to do nothing (no other land
/// army stands in `province`), allowing `PROV_UNITS_SCAN_HOOK` to return early.
fn should_skip_prov_units_scan(province: usize, army: usize) -> bool {
    if !in_checked_compare() && province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = unsafe { snap.province_index(province) } {
                let mut skip = (snap.prov_unit_flags[idx] & PROV_HAS_STANDING_LAND) == 0;
                if !skip {
                    // Fast check for the common case where the only standing unit is `army` itself.
                    let head = unsafe { *((province + PROVINCE_UNITS) as *const usize) };
                    if head != 0 && unsafe { *(head as *const usize) } == army && unsafe { *((head + 0x10) as *const usize) } == 0 {
                        skip = true;
                    }
                }
                if skip {
                    if speed::checked(&SPEED_UP) {
                        let _cmp = CheckedCompareGuard::enter();
                        let mut node = unsafe { *((province + PROVINCE_UNITS) as *const usize) };
                        let mut has_other_land = false;
                        while node != 0 {
                            let u = unsafe { *(node as *const usize) };
                            node = unsafe { *((node + 0x10) as *const usize) };
                            if u != 0 && u != army && !unsafe { unit_is_fleet(u) }.unwrap_or(true) {
                                has_other_land = true;
                                break;
                            }
                        }
                        speed::compared(&SPEED_UP, !has_other_land, || format!("prov units scan prov {idx}: snapshot skipped but live land unit exists"));
                    }
                    return true;
                }
            }
        }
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
            UNIT_LEADER,
            LEADER_FIRE_PIPS,
            LEADER_SHOCK_PIPS,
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
        Point::keep(0x1a2363, "48 8b 8f d8 00 00 00 8b 51 40", "army leader type field").uses(&[UNIT_LEADER, LEADER_TYPE]),
        Point::keep(0x1a245a, "80 bf 06 02 00 00 00", "army locked-location exemption flag").uses(&[UNIT_LOCKED_EXEMPT]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // CArray<CCountry*> at COUNTRY_MANAGER + 0x110:
        // +0x118 data ptr, +0x120 capacity (i32), +0x124 count (i32).
        // Under 64-bit high-entropy ASLR, data_ptr >> 32 frequently exceeds count;
        // reading +0x120 as an end pointer would compute count == 0 or ~10^10.
        #[repr(C, align(8))]
        struct FakeManager {
            _pad: [u8; 0x118],
            data: usize,
            capacity: i32,
            count: i32,
        }
        let mgr = FakeManager { _pad: [0; 0x118], data: 0x0000_7ff0_1234_0000, capacity: 1024, count: 950 };
        let got = unsafe { countries::list_and_count(&mgr as *const FakeManager as usize) };
        assert_eq!(got, Some((0x0000_7ff0_1234_0000, 950)));

        let empty = FakeManager { _pad: [0; 0x118], data: 0x0000_0100_0000_0000, capacity: 16, count: 0 };
        assert_eq!(unsafe { countries::list_and_count(&empty as *const FakeManager as usize) }, None);
        assert_eq!(unsafe { countries::list_and_count(0) }, None);
    }

    #[test]
    fn date_to_day_matches_game_year_plus_doy_formula() {
        // Reproduces `0xcfe10`'s `(r10d / 24) - (r10d < 0 && (-r10d) % 24 != 0)` across
        // positive, zero, negative, and typical EU4 campaign dates.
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
        // Nodes: [10] <-> [20] <-> [30] <-> [30] (tail is 4).
        // Province pointer is id * 1000. 20 clears ZoC.
        let nodes = [(10i32, 0usize), (20, 1), (30, 2), (30, 3)];
        let (r12, first, second) = summarize_route_walk(4, Some(5), 0xaaa, |idx| nodes[idx - 1], |id| Some(((id as usize) * 1000, id == 20))).unwrap();
        assert_eq!(r12, 20_000);
        assert_eq!(first, 30_000);
        assert_eq!(second, 20_000);
        assert_eq!(resolve_route_r13(first, second, 30_000, 0xbbb), 20_000);
        assert_eq!(resolve_route_r13(first, second, 20_000, 0xbbb), 30_000);
        assert_eq!(resolve_route_r13(first, second, 99_000, 0xbbb), 30_000);

        // Single-province route matching `from_prov` falls back to `init_r13`.
        let (r12, first, second) = summarize_route_walk(0, Some(7), 0xaaa, |idx| nodes[idx - 1], |id| Some(((id as usize) * 1000, true))).unwrap();
        assert_eq!(r12, 7_000);
        assert_eq!(resolve_route_r13(first, second, 7_000, 0xbbb), 0xbbb);
        assert_eq!(resolve_route_r13(first, second, 9_000, 0xbbb), 7_000);

        // Cyclic route aborts safely instead of looping forever.
        assert_eq!(summarize_route_walk(1, None, 0xaaa, |_| (10, 1), |id| Some(((id as usize) * 1000, false))), None);
    }

    #[test]
    fn shared_lockfree_caches_store_lookup_handle_collisions_and_reset() {
        let mut bools = SharedBoolCache::default();
        bools.reset(16);
        assert_eq!(bools.get(0x1234), None);
        bools.insert(0x1234, true);
        bools.insert(0x5678, false);
        assert_eq!(bools.get(0x1234), Some(true));
        assert_eq!(bools.get(0x5678), Some(false));
        assert_eq!(bools.get(0x9abc), None);
        bools.reset(16);
        assert_eq!(bools.get(0x1234), None);

        let mut ints = SharedI32Cache::default();
        ints.reset(16);
        let k1 = SharedI32Cache::pack_key(12, 151, false).unwrap();
        let k2 = SharedI32Cache::pack_key(12, 151, true).unwrap();
        assert_ne!(k1, k2);
        assert_eq!(SharedI32Cache::pack_key(-1, 151, false), None);
        assert_eq!(SharedI32Cache::pack_key(8_192, 151, false), None);
        assert_eq!(SharedI32Cache::pack_key(1, 131_072, false), None);
        ints.insert(k1, 42_500);
        ints.insert(k2, -1_250);
        assert_eq!(ints.get(k1), Some(42_500));
        assert_eq!(ints.get(k2), Some(-1_250));
        ints.reset(16);
        assert_eq!(ints.get(k1), None);
    }
}
