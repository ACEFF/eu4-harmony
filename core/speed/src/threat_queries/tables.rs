//! Pure lock-free tables, direct-mapped atomic caches, bit-exact math helpers,
//! per-worker scratch cache, and checked-comparison reentrancy guard for
//! [`super`].
use crate::campaign_cache::FastMap;
use eu4_harmony_core_native::objects::Unit;
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    LazyLock,
};

pub(super) const DATE_EPOCH_HOURS: i32 = 0x029c_55c0;
pub(super) const DATE_PLUS_100_DAYS_HOURS: i32 = 0x960;

/// Exact IEEE-754 constants loaded by `0x1998f0`, `0x199500`, `0x198c70`, and `0x102140`.
pub(super) const SCALE_Q15: f32 = f32::from_bits(0x3800_0000); // 1.0 / 32768.0
pub(super) const SCALE_001: f32 = f32::from_bits(0x3c23_d70a); // 0.01f
pub(super) const SCALE_020: f32 = f32::from_bits(0x3e4c_cccd); // 0.2f

/// Tight per-worker caps for the remaining thread-local scratch maps.
pub(super) const MAX_WORKER_ALLY_ENTRIES: usize = 1_024;
pub(super) const MAX_WORKER_COUNTRY_ACCESS_ENTRIES: usize = 1_024;
pub(super) const MAX_WORKER_SPECIAL_ARMY_ACCESS_ENTRIES: usize = 512;

/// Precomputed `[factor_idx][shifted][dist]` table (`0 => 0.75`, `1 => 0.5`)
/// generated with the exact `f32` multiplication sequence of `0x1998f0` / `0x199500`.
pub(super) static POW_TABLE: LazyLock<[[[f32; 256]; 2]; 2]> = LazyLock::new(build_pow_table);

pub(super) fn game_pow_weight(factor: f32, dist: u8, shifted: bool) -> f32 {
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

pub(super) fn build_pow_table() -> [[[f32; 256]; 2]; 2] {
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
pub(super) fn hash_u64(x: u64) -> usize {
    (x.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize
}

/// Exact match for `FUN_0xcfd70(date) * 365 + FUN_0xcfe10(date)`:
/// EU4 stores dates as signed hours relative to `0x029c_55c0` (`DATE_EPOCH_HOURS`),
/// and `year * 365 + doy` reduces to floor-division of `raw_hours - epoch` by 24.
#[inline]
pub(super) fn date_to_day(raw_hours: i32) -> i32 {
    (raw_hours.wrapping_sub(DATE_EPOCH_HOURS) as i64).div_euclid(24) as i32
}

/// Priority score for parallel AI task dispatch (non-`-seed` mode only):
/// countries at war on their army-search day (`(day % 3) == (country_index % 3)`)
/// spend multiples of their 30-day EMA in `0x1022b0`, so scheduling them first
/// reduces single-country straggler tail waits.
#[inline]
pub(super) fn schedule_priority(ema: f64, is_search_day: bool, at_war: bool) -> f64 {
    let ema = if ema.is_finite() && ema > 0.0 { ema } else { 0.0 };
    let factor = match (is_search_day, at_war) {
        (true, true) => 3.0,
        (true, false) => 1.5,
        (false, _) => 1.0,
    };
    ema * factor
}

/// Matches MSVC x64 `cvttss2si` (`(int)f`): out-of-range and NaN produce
/// `i32::MIN` (`0x8000_0000`) rather than Rust's saturating `as i32`.
#[inline]
pub(super) fn f32_to_i32_cvtt(v: f32) -> i32 {
    if (-2_147_483_648.0_f32..2_147_483_648.0_f32).contains(&v) {
        v as i32
    } else {
        i32::MIN
    }
}

#[inline]
pub(super) fn round_q15_milli(val: i64) -> i32 {
    let f = (val as f32) * SCALE_Q15;
    let scaled = f * 1000.0_f32 + 0.5_f32;
    let rounded = if f < 0.0_f32 { scaled.floor() } else { scaled };
    f32_to_i32_cvtt(rounded)
}

#[inline]
pub(super) fn round_threat_ratio(enemy_sum: f32, friendly_sum: f32, self_strength: f32) -> i32 {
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
pub(super) fn round_threat_sum(threat_sum: f32) -> i32 {
    let scaled = threat_sum * 1000.0_f32 + 0.5_f32;
    let rounded = if threat_sum < 0.0_f32 { scaled.floor() } else { scaled };
    f32_to_i32_cvtt(rounded)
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
pub(super) struct LiveIdTable {
    slots: Vec<LiveIdSlot>,
    mask: usize,
    len: usize,
}

impl LiveIdTable {
    const EMPTY_IDX: u32 = u32::MAX;

    pub(super) fn reset(&mut self, expected: usize) {
        let cap = expected.saturating_mul(2).max(16).next_power_of_two();
        self.slots.clear();
        self.slots.resize(cap, LiveIdSlot { unit_id: 0, unit_idx: Self::EMPTY_IDX, stamp: 0 });
        self.mask = cap - 1;
        self.len = 0;
    }

    #[inline]
    pub(super) fn insert(&mut self, unit_id: u64, stamp: u8, unit_idx: u32) {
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
    pub(super) fn get(&self, unit_id: u64) -> Option<(u8, u32)> {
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
pub(super) struct PtrIndexTable {
    slots: Vec<PtrSlot>,
    mask: usize,
    len: usize,
}

impl PtrIndexTable {
    pub(super) fn reset(&mut self, expected: usize) {
        let cap = expected.saturating_mul(2).max(16).next_power_of_two();
        self.slots.clear();
        self.slots.resize(cap, PtrSlot { ptr: 0, unit_idx: 0 });
        self.mask = cap - 1;
        self.len = 0;
    }

    #[inline]
    pub(super) fn insert(&mut self, ptr: usize, unit_idx: u32) {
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
    pub(super) fn get(&self, ptr: usize) -> Option<u32> {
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

/// Bit-packing codec for [`DirectMappedAtomicCache`], encoding `(key, value)`
/// into a single non-zero `u64` slot (`0` always means empty).
pub(super) trait CacheCodec {
    type Key: Copy;
    type Value: Copy;

    const TAG_MASK: u64;

    fn hash(key: Self::Key) -> usize;
    fn tag(key: Self::Key) -> u64;
    fn pack(tag: u64, value: Self::Value) -> u64;
    fn unpack(slot: u64) -> Self::Value;
}

/// Packs `< 2^62` integer keys with `bool` values as
/// `(key << 2) | (u64::from(val) << 1) | 1`.
pub(super) struct BoolCodec;

impl CacheCodec for BoolCodec {
    type Key = u64;
    type Value = bool;

    const TAG_MASK: u64 = !2u64;

    #[inline]
    fn hash(key: u64) -> usize {
        hash_u64(key)
    }

    #[inline]
    fn tag(key: u64) -> u64 {
        debug_assert!(key < (1u64 << 62));
        (key << 2) | 1
    }

    #[inline]
    fn pack(tag: u64, value: bool) -> u64 {
        tag | (u64::from(value) << 1)
    }

    #[inline]
    fn unpack(slot: u64) -> bool {
        ((slot >> 1) & 1) != 0
    }
}

/// Packs 31-bit integer keys with `i32` values as
/// `((key31 as u64) << 33) | (1 << 32) | (val as u32 as u64)`.
pub(super) struct I32Codec;

impl CacheCodec for I32Codec {
    type Key = u32;
    type Value = i32;

    const TAG_MASK: u64 = 0xffff_ffff_0000_0000;

    #[inline]
    fn hash(key: u32) -> usize {
        hash_u64(key as u64)
    }

    #[inline]
    fn tag(key: u32) -> u64 {
        debug_assert!(key < (1u32 << 31));
        ((key as u64) << 33) | (1u64 << 32)
    }

    #[inline]
    fn pack(tag: u64, value: i32) -> u64 {
        tag | (value as u32 as u64)
    }

    #[inline]
    fn unpack(slot: u64) -> i32 {
        slot as u32 as i32
    }
}

/// Lock-free fixed-capacity 2-way direct-mapped cache shared across all AI
/// workers on [`super::snapshot::ThreatSnapshot`].
///
/// Each `AtomicU64` slot stores `0` when empty or a non-zero bit-packed
/// `(tag, value)` entry, guaranteeing tear-free reads/writes with zero locks
/// and bounded process-wide memory.
pub(super) struct DirectMappedAtomicCache<C: CacheCodec> {
    slots: Vec<AtomicU64>,
    _codec: PhantomData<C>,
}

impl<C: CacheCodec> Default for DirectMappedAtomicCache<C> {
    fn default() -> Self {
        Self { slots: Vec::new(), _codec: PhantomData }
    }
}

impl<C: CacheCodec> DirectMappedAtomicCache<C> {
    pub(super) fn reset(&mut self, slot_count: usize) {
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
    pub(super) fn get(&self, key: C::Key) -> Option<C::Value> {
        let len = self.slots.len();
        if len == 0 {
            return None;
        }
        let mask = len - 1;
        let expected = C::tag(key);
        let h0 = C::hash(key) & mask;
        let v0 = unsafe { self.slots.get_unchecked(h0) }.load(Ordering::Relaxed);
        if (v0 & C::TAG_MASK) == expected {
            return Some(C::unpack(v0));
        }
        if v0 == 0 {
            return None;
        }
        let h1 = (h0 + 1) & mask;
        let v1 = unsafe { self.slots.get_unchecked(h1) }.load(Ordering::Relaxed);
        if (v1 & C::TAG_MASK) == expected {
            return Some(C::unpack(v1));
        }
        None
    }

    #[inline]
    pub(super) fn insert(&self, key: C::Key, value: C::Value) {
        let len = self.slots.len();
        if len == 0 {
            return;
        }
        let mask = len - 1;
        let expected = C::tag(key);
        let entry = C::pack(expected, value);
        let h0 = C::hash(key) & mask;
        let s0 = unsafe { self.slots.get_unchecked(h0) };
        let cur0 = s0.load(Ordering::Relaxed);
        if cur0 == 0 || (cur0 & C::TAG_MASK) == expected {
            s0.store(entry, Ordering::Relaxed);
            return;
        }
        let s1 = unsafe { self.slots.get_unchecked((h0 + 1) & mask) };
        s1.store(entry, Ordering::Relaxed);
    }
}

pub(super) type SharedBoolCache = DirectMappedAtomicCache<BoolCodec>;
pub(super) type SharedI32Cache = DirectMappedAtomicCache<I32Codec>;

/// Packs `(tag_idx: 13b, prov_idx: 17b, flag: 1b)` into a 31-bit key for
/// [`SharedI32Cache`].
#[inline]
pub(super) fn pack_supply_limit_key(tag_idx: i16, prov_idx: usize, flag: bool) -> Option<u32> {
    if tag_idx < 0 || (tag_idx as u32) >= 8_192 || prov_idx >= 131_072 {
        return None;
    }
    Some(((tag_idx as u32) << 18) | ((prov_idx as u32) << 1) | u32::from(flag))
}

/// Cached bucket `(enemy_sum, friendly_sum)` for one country when no unit was
/// excluded. Valid to reuse for any `query_unit` of the same country not
/// present in `own_units[..own_count]` (with `own_count <= 4`).
#[derive(Clone, Copy)]
pub(super) struct CachedBucketRatio {
    pub(super) enemy_sum: f32,
    pub(super) friendly_sum: f32,
    pub(super) own_units: [Option<Unit>; 4],
    pub(super) own_count: u8,
}

#[derive(Default)]
pub(super) struct WorkerCache {
    pub(super) generation: u64,
    pub(super) world_gen: u64,
    pub(super) active_owner_idx: i16,
    pub(super) active_owner_valid: bool,
    pub(super) enemy_bits: Vec<u64>,
    pub(super) ratio_cache: FastMap<(u32, i32, u8), CachedBucketRatio>,
    pub(super) ally: FastMap<(i16, i16), bool>,
    pub(super) country_access: FastMap<(usize, u64, u8), u8>,
    pub(super) army_access: FastMap<(usize, i32, u8, u64, usize), u8>,
}

impl WorkerCache {
    #[inline]
    pub(super) fn sync_generation(&mut self, generation: u64) {
        if self.generation != generation {
            self.sync_generation_with_world(generation, crate::world_generation());
        }
    }

    #[inline]
    pub(super) fn sync_generation_with_world(&mut self, generation: u64, world_gen: u64) {
        if self.generation != generation {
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
    pub(super) fn insert_bounded<K: Eq + std::hash::Hash, V>(map: &mut FastMap<K, V>, limit: usize, key: K, val: V) {
        if map.len() >= limit {
            map.clear();
        }
        map.insert(key, val);
    }

    #[inline]
    pub(super) unsafe fn sync_owner_enemies(&mut self, generation: u64, owner_idx: i16, enemies_ptr: usize, enemies_count: i32) {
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
    pub(super) fn is_enemy(&self, target_idx: i16) -> bool {
        if target_idx < 0 {
            return false;
        }
        let idx = target_idx as usize;
        let word = idx >> 6;
        word < self.enemy_bits.len() && ((self.enemy_bits[word] >> (idx & 63)) & 1) != 0
    }
}

thread_local! {
    pub(super) static WORKER_CACHE: RefCell<WorkerCache> = RefCell::new(WorkerCache::default());
    /// Nesting counter set while `checked` mode invokes `ORIGINAL_*` so inner
    /// hooks in this module pass through to unhooked vanilla logic instead of
    /// comparing against our own cached answers or triggering verification cascades.
    static IN_CHECKED_COMPARE: Cell<u32> = const { Cell::new(0) };
}

#[inline]
pub(super) fn in_checked_compare() -> bool {
    IN_CHECKED_COMPARE.with(|c| c.get() != 0)
}

pub(super) struct CheckedCompareGuard;

impl CheckedCompareGuard {
    #[inline]
    pub(super) fn enter() -> Self {
        IN_CHECKED_COMPARE.with(|c| c.set(c.get() + 1));
        Self
    }
}

impl Drop for CheckedCompareGuard {
    fn drop(&mut self) {
        IN_CHECKED_COMPARE.with(|c| c.set(c.get().saturating_sub(1)));
    }
}
