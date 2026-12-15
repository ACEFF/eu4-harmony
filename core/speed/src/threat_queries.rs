//! Read-only AI-stage snapshot for threat-map queries (`0x1998f0` and
//! `0x199500`) and frozen-state army-search helpers (`0x177df0`, `0xd4c060`,
//! `0xa273a0`, `0x40d2b0`, `0x368560`, `0x1a2280`, `0xedd00`, `0xed7f0`,
//! `0x10d600`, `docs/game/ai/ai.md`).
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
        functions::{ARMY_STRENGTH, COUNTRY_MODIFIERS, IS_PRIMITIVE as COUNTRY_PRIMITIVE_FN},
        globals::{COUNTRY_MANAGER, SPECIAL_COUNTRIES, WORLD, ZERO_STRENGTH_CONST},
        list::COUNT as LIST_COUNT,
    },
    Country, CountryManager, Leader, Province, ProvinceGeometry, Unit, World,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;
use std::sync::{
    atomic::{AtomicI64, AtomicU64, AtomicU8, AtomicUsize, Ordering},
    LazyLock, OnceLock,
};

/// Parallel AI stage dispatcher (`0x77d8a0`, called solely from `0x75ba6e` in `0x75b4b0`).
const AI_STAGE: usize = 0x77d8a0;
/// Threat-map query functions: army threat ratio (`0x1998f0`) and recruitment threat sum (`0x199500`).
const THREAT_RATIO_QUERY: usize = 0x1998f0;
const THREAT_SUM_QUERY: usize = 0x199500;
/// Pure province highest-fort ZoC neighbor lookup (`0xa273a0(province) -> province_or_null`), read-only during `0x77d8a0`.
const PROVINCE_FORT_ZOC_FN: usize = 0xa273a0;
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
const THREAT_MAP_INITIALIZED: usize = 0x74;
/// Virtual strength evaluator (`0x177df0`, vtable slot `+8` of `param_5[2]`).
const STRENGTH_EVAL_FN: usize = 0x177df0;
/// Underlying pure naval strength evaluator called by `0x177df0`.
const FLEET_STRENGTH: usize = 0xd462b0;
/// Pure neutral-country friendliness check called when `param_5[1] != 0`.
const POTENTIAL_ALLY_FN: usize = 0x197540;

const UNIT_IS_FLEET_SLOT: usize = 0x88;
const UNIT_LEADER: usize = 0xd8;
const UNIT_PATH_COUNT: usize = Unit::PATH + LIST_COUNT;
const LEADER_FIRE_PIPS: usize = 0x4c;
const LEADER_SHOCK_PIPS: usize = 0x50;
const AI_STAGE_LIST_DATA: usize = 0x08;
const AI_STAGE_LIST_COUNT: usize = 0x14;
const AI_COUNTRY_TAG: usize = 0x20;
const AI_EMA_TIME: usize = 0x88;
const TERRAIN_INLAND_SEA: usize = 0x109;
const WORLD_PROVINCES_END: usize = World::PROVINCES + 8;

const COUNTRY_TAG_INDEX: usize = Country::TAG + 4;
const COUNTRY_RELATION_FRIENDLY: usize = 0x1c;

const BUCKET_STRIDE: usize = 0x18;
const RAW_ENTRY_STRIDE: usize = 0x10;
const MORALE_UNSET: i64 = i64::MIN;
const FORT_ZOC_UNSET: usize = usize::MAX;
const PRIMITIVE_UNSET: u8 = 0;
const MAX_SNAPSHOT_UNITS: usize = 1_000_000;

/// Per-province land-unit presence flags computed once at `0x77d8a0` entry.
const PROV_HAS_STANDING_LAND: u8 = 1 << 0;
const PROV_HAS_INCOMING_LAND: u8 = 1 << 1;

/// Exact IEEE-754 constants loaded by `0x1998f0` and `0x199500`.
const SCALE_Q15: f32 = f32::from_bits(0x3800_0000); // 1.0 / 32768.0
const SCALE_001: f32 = f32::from_bits(0x3c23_d70a); // 0.01f

type AiStageFn = unsafe extern "C" fn(usize, usize);
type ThreatQueryFn = unsafe extern "C" fn(*mut i32, usize, i32, usize, usize) -> *mut i32;
type StrengthEvalFn = unsafe extern "C" fn(usize, *mut i64, usize, *mut i32) -> *mut i64;
type UnitMoraleFn = unsafe extern "C" fn(usize, *mut i32, u8) -> *mut i32;
type ProvinceFortZocFn = unsafe extern "C" fn(usize) -> usize;
type CountryPrimitiveFn = unsafe extern "C" fn(usize) -> u8;
type CountryAccessFn = unsafe extern "C" fn(usize, u64, u8, u8, usize) -> u8;
type ArmyAccessFn = unsafe extern "C" fn(usize, usize, u8, u8, u8, u64, usize, u8, usize) -> u8;
type HostileTagAtFn = unsafe extern "C" fn(*mut u64, usize, u64, usize);
type MinIncomingEnemyDaysFn = unsafe extern "C" fn(usize, usize, i32) -> i32;

static ORIGINAL_AI_STAGE: Function<AiStageFn> = Function::new();
static ORIGINAL_THREAT_RATIO: Function<ThreatQueryFn> = Function::new();
static ORIGINAL_THREAT_SUM: Function<ThreatQueryFn> = Function::new();
static ORIGINAL_STRENGTH_EVAL: Function<StrengthEvalFn> = Function::new();
static ORIGINAL_UNIT_MORALE: Function<UnitMoraleFn> = Function::new();
static ORIGINAL_FORT_ZOC: Function<ProvinceFortZocFn> = Function::new();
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

struct LiveUnit {
    unit_ptr: usize,
    owner_idx: i16,
    owner_is_special: bool,
    owner_can_shift: bool,
    factor_idx: u8,
    strength_and_pips: OnceLock<Option<(i64, i32)>>,
    morale: [AtomicI64; 2],
}

impl LiveUnit {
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
}

#[derive(Clone, Copy)]
struct CompactEntry {
    days: i16,
    dist: u8,
    quarter_flag: u8,
    unit_idx: u32,
}

#[derive(Default)]
struct ThreatSnapshot {
    generation: u64,
    stamp_map_addr: usize,
    strength_fn_addr: usize,
    countries: usize,
    country_count: usize,
    special: [i32; 3],
    provinces_base: usize,
    fort_zoc: Vec<AtomicUsize>,
    country_primitive: Vec<AtomicU8>,
    prov_unit_flags: Vec<u8>,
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
    active_owner_idx: i16,
    active_owner_valid: bool,
    enemy_bits: Vec<u64>,
    ratio_cache: FastMap<(u32, i32, u8), CachedBucketRatio>,
    ally: FastMap<(i16, i16), bool>,
    country_access: FastMap<(usize, u64, u8), u8>,
    army_access: FastMap<(usize, i32, u8, u64), u8>,
}

impl WorkerCache {
    #[inline]
    fn sync_generation(&mut self, generation: u64) {
        if self.generation != generation {
            self.active_owner_valid = false;
            self.ratio_cache.clear();
            self.ally.clear();
            self.country_access.clear();
            self.army_access.clear();
            self.generation = generation;
        }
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
    let get_tag: unsafe extern "C" fn(usize, *mut u64) -> *mut u64 = unsafe { std::mem::transmute(*((vtable + Unit::MILITARY_TAG) as *const usize)) };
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
        let leader = unsafe { *((unit + UNIT_LEADER) as *const usize) };
        if leader != 0 {
            let l_vtable = unsafe { *(leader as *const usize) };
            if l_vtable != 0 {
                let is_real: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((l_vtable + Leader::REAL) as *const usize)) };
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
                    strength_and_pips: OnceLock::new(),
                    morale: [AtomicI64::new(MORALE_UNSET), AtomicI64::new(MORALE_UNSET)],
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

    if snap.country_primitive.len() == country_count {
        for slot in &snap.country_primitive {
            slot.store(PRIMITIVE_UNSET, Ordering::Relaxed);
        }
    } else {
        snap.country_primitive = (0..country_count).map(|_| AtomicU8::new(PRIMITIVE_UNSET)).collect();
    }

    unsafe { build_province_unit_flags(provinces_base, province_count, &mut snap.prov_unit_flags) };

    let generation = SNAPSHOT_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    // Ensure POW_TABLE is initialized before parallel workers start reading it.
    let _ = &*POW_TABLE;

    snap.generation = generation;
    snap.stamp_map_addr = stamp_map;
    snap.strength_fn_addr = m.at(STRENGTH_EVAL_FN);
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

unsafe fn eval_threat_ratio(
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    bucket_key: u32,
    entries: &[CompactEntry],
    max_days: i32,
    ctx: usize,
) -> Option<i32> {
    let self_strength = unsafe { *((ctx + 0x18) as *const f32) };
    if entries.is_empty() {
        return Some(round_threat_ratio(0.0, 0.0, self_strength));
    }
    let query_unit = unsafe { *(ctx as *const usize) };
    if query_unit == 0 {
        return None;
    }
    let include_neutral_quarter = unsafe { *((ctx + 8) as *const u8) } != 0;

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
                        cache.ally.insert((q_owner_idx, u.owner_idx), val);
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
                    cache.ally.insert((q_owner_idx, u.owner_idx), val);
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
    if let Some(pin) = SNAPSHOT.pin() {
        let snap = &pin;
        if stamp_map == snap.stamp_map_addr && unsafe { eval_strength_fn_matches(snap, *((ctx + 0x10) as *const usize)) } {
            if let Some((bucket_key, entries)) = snap.bucket_entries(bucket_ptr) {
                let m = eu4_harmony_core_native::hooked_memory();
                if let Some(ours) = unsafe { eval_threat_ratio(&m, snap, bucket_key, entries, max_days, ctx) } {
                    if speed::checked(&SPEED_UP) {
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
    unsafe { ORIGINAL_THREAT_RATIO.get()(out, bucket_ptr, max_days, stamp_map, ctx) }
}

#[called_by_game]
unsafe extern "C" fn threat_sum_query(out: *mut i32, bucket_ptr: usize, max_days: i32, stamp_map: usize, ctx: usize) -> *mut i32 {
    if let Some(pin) = SNAPSHOT.pin() {
        let snap = &pin;
        if stamp_map == snap.stamp_map_addr && unsafe { eval_strength_fn_matches(snap, *((ctx + 0x10) as *const usize)) } {
            if let Some((_, entries)) = snap.bucket_entries(bucket_ptr) {
                let m = eu4_harmony_core_native::hooked_memory();
                if let Some(ours) = unsafe { eval_threat_sum(&m, snap, entries, max_days, ctx) } {
                    if speed::checked(&SPEED_UP) {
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
    unsafe { ORIGINAL_THREAT_SUM.get()(out, bucket_ptr, max_days, stamp_map, ctx) }
}

#[called_by_game]
unsafe extern "C" fn strength_eval_hook(eval_obj: usize, out_strength: *mut i64, unit: usize, in_out_pips: *mut i32) -> *mut i64 {
    if unit != 0 && !out_strength.is_null() && !in_out_pips.is_null() {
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
    if unit != 0 && !out.is_null() {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = snap.unit_by_ptr.get(unit) {
                let ours = snap.units[idx as usize].morale(flag);
                if speed::checked(&SPEED_UP) {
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
    if let Some(pin) = SNAPSHOT.pin() {
        let snap = &pin;
        if let Some(idx) = unsafe { snap.province_index(province) } {
            let slot = unsafe { snap.fort_zoc.get_unchecked(idx) };
            let cached = slot.load(Ordering::Relaxed);
            let ours = if cached != FORT_ZOC_UNSET {
                cached
            } else {
                let val = unsafe { ORIGINAL_FORT_ZOC.get()(province) };
                slot.store(val, Ordering::Relaxed);
                val
            };
            if speed::checked(&SPEED_UP) {
                let game = unsafe { ORIGINAL_FORT_ZOC.get()(province) };
                speed::compared(&SPEED_UP, ours == game, || format!("province fort ZoC {province:#x} (idx={idx}): snapshot={ours:#x}, game={game:#x}"));
            }
            return ours;
        }
    }
    unsafe { ORIGINAL_FORT_ZOC.get()(province) }
}

#[called_by_game]
unsafe extern "C" fn country_primitive_hook(country: usize) -> u8 {
    if country != 0 {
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
    if tooltip == 0 && country != 0 {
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
                    cache.country_access.insert(key, v);
                });
                (v, false)
            };
            if hit && speed::checked(&SPEED_UP) {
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
    if tooltip == 0 && army != 0 && province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            // Cache only live armies anchored in the stage snapshot; transient
            // stack/heap units can reuse raw addresses within the same stage.
            if snap.unit_by_ptr.get(army).is_some() {
                let prov_id = unsafe { *((province + Province::ID) as *const i32) };
                let flags = u8::from(p3 != 0) | (u8::from(p4 != 0) << 1) | (u8::from(p5 != 0) << 2) | (u8::from(p8 != 0) << 3);
                let norm_p6 = if (p6 >> 56) == 0 { 0 } else { p6 };
                let key = (army, prov_id, flags, norm_p6);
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
                        cache.army_access.insert(key, v);
                    });
                    (v, false)
                };
                if hit && speed::checked(&SPEED_UP) {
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
    if province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = unsafe { snap.province_index(province) } {
                if (snap.prov_unit_flags[idx] & (PROV_HAS_STANDING_LAND | PROV_HAS_INCOMING_LAND)) == 0 {
                    if speed::checked(&SPEED_UP) && !out_tag.is_null() {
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
    if province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = unsafe { snap.province_index(province) } {
                if (snap.prov_unit_flags[idx] & PROV_HAS_INCOMING_LAND) == 0 {
                    if speed::checked(&SPEED_UP) {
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
    if province != 0 {
        if let Some(pin) = SNAPSHOT.pin() {
            let snap = &pin;
            if let Some(idx) = unsafe { snap.province_index(province) } {
                let mut skip = (snap.prov_unit_flags[idx] & PROV_HAS_STANDING_LAND) == 0;
                if !skip {
                    // Fast check for the common case where the only standing unit is `army` itself.
                    let head = unsafe { *((province + Province::UNITS) as *const usize) };
                    if head != 0 && unsafe { *(head as *const usize) } == army && unsafe { *((head + 0x10) as *const usize) } == 0 {
                        skip = true;
                    }
                }
                if skip {
                    if speed::checked(&SPEED_UP) {
                        let mut node = unsafe { *((province + Province::UNITS) as *const usize) };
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

/// Checked, every snapshot query (threat queries, shared unit strength, unit
/// morale, province fort ZoC, primitive-country, military access, and empty-
/// province army-search skips) is compared against the game's original
/// functions.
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
        Point::keep(DATE_YEAR_FN, "44 8b 01 41 b9 01 00 00 00 41 81 e8 c0 55 9c 02", "date year helper"),
        Point::keep(DATE_DAY_OF_YEAR_FN, "48 83 ec 28 44 8b 11 41 81 ea c0 55 9c 02", "date day-of-year helper"),
        Point::keep(FLEET_STRENGTH, "48 89 5c 24 18 44 88 4c 24 20 48 89 54 24 10 48 89 4c 24 08", "fleet strength evaluation"),
        Point::keep(POTENTIAL_ALLY_FN, "48 89 6c 24 18 48 89 74 24 20 57 48 83 ec 20 48 8b 41 20", "threat query potential ally check"),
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
        let got = CountryManager::from_addr(&mgr as *const FakeManager as usize).and_then(|cm| unsafe { cm.list_and_count_raw() });
        assert_eq!(got, Some((0x0000_7ff0_1234_0000, 950)));

        let empty = FakeManager { _pad: [0; 0x118], data: 0x0000_0100_0000_0000, capacity: 16, count: 0 };
        assert_eq!(CountryManager::from_addr(&empty as *const FakeManager as usize).and_then(|cm| unsafe { cm.list_and_count_raw() }), None);
        assert_eq!(CountryManager::from_addr(0).and_then(|cm| unsafe { cm.list_and_count_raw() }), None);
    }
}
