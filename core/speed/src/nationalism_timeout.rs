//! Exact per-province cache for nationalism timeout date (`0xa08c10`,
//! `docs/game/day/monthly-update.md`).
//!
//! `0x95f750` (`CalcNationalismModifier`) calls `0xa09080` → `0xa08c10`
//! (`CProvince::GetNationalismTimeOut`) for every province on every monthly
//! province-modifier rebuild (~3,925 calls/month plus on-demand rebuilds).
//!
//! Each call to `0xa08c10` reverse-scans the province's owner-change history
//! vector (`prov + 0x88..+0x90`), reverse-scans its core-change history vector
//! (`prov + 0xa0..+0xa8` via `0x9fa1a0`), and walks the owner country's history
//! linked list (`owner + 0x11c8`). By late game (1780), these linear history
//! scans account for ~17.6% (~10.3 ms/month) of the entire province monthly
//! update — even for provinces whose ownership and history have not changed for
//! decades.
//!
//! Caching the exact output date per `province_id` keyed by a self-contained
//! fingerprint of every field read by `0xa08c10` and `0xa08700` (invalidated
//! automatically by [`super::world_generation`], history vector bounds/tail
//! entry, country history list head/tail/count and tail child list,
//! owner/overlord/core/modifier values, and — whenever `extra_nat > 0 &&
//! param_4 != 0` — the current date) avoids all repeated history scans with
//! zero write-site hooks and 100% vanilla-identical answers.
//!
//! Checked mode (`speed::checked`) compares every cache hit against the game's
//! original `0xa08c10`.
use super::modifier_set::ModifierSetView;
use crate::campaign_cache::{
    modifier_transforms_absent, province_has_core, read_hist_tree_sig, read_hist_vec_sig, tag_idx, tag_valid, HistTreeSig, HistVecSig,
};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::campaign::{
    countries,
    country::{CAPITAL as COUNTRY_CAPITAL, MODIFIERS as COUNTRY_MODIFIERS, OVERLORD as COUNTRY_OVERLORD},
    functions::{STATIC_LOGGER_INIT, SUBJECT_TYPE},
    globals::{COUNTRY_MANAGER, WORLD},
    modifier_type::{SIZE as MODIFIER_TYPE_SIZE, TYPES as MODIFIER_TYPES},
    modifiers::{OWN as MODIFIERS_OWN, STATE as MODIFIERS_STATE},
    province::{
        CITY_BIT as PROVINCE_IS_CITY, COLONIAL_REGION as PROVINCE_COLONIAL_REGION, COLONY_SIZE as PROVINCE_COLONY_POP,
        CORE_HISTORY as PROVINCE_CORE_HIST_BEGIN, HIDDEN as PROVINCE_FLAGS, ID as PROVINCE_ID, OWNER as PROVINCE_OWNER,
        OWNER_HISTORY as PROVINCE_OWNER_HIST_BEGIN, SEPARATISM as PROVINCE_SEPARATISM,
    },
    world::DATE as WORLD_DATE,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::sync::atomic::{fence, AtomicU64, Ordering};
use std::sync::OnceLock;

const GET_NATIONALISM_TIMEOUT: usize = 0xa08c10;
const DEFINE_NATIONALISM_YEARS: usize = 0x233f504;

/// Modifier ID `0xc2` (`years_of_nationalism`) read from country modifiers in `0xa08700`.
const MOD_YEARS_OF_NATIONALISM: i32 = 0xc2;
const MOD_C2_TRANSFORM_BYTE_OFFSET: usize = (MOD_YEARS_OF_NATIONALISM as usize) * MODIFIER_TYPE_SIZE + crate::campaign_cache::MODIFIER_TRANSFORM_OFFSET;

const LOGGER_ACTIVE_FLAG: usize = 0x38;
const PROVINCE_PREV_OWNER_FIELD: usize = 0x460;
const PROVINCE_OWNER_HIST_END: usize = PROVINCE_OWNER_HIST_BEGIN + 8;
const PROVINCE_CORE_HIST_END: usize = PROVINCE_CORE_HIST_BEGIN + 8;
const PROVINCE_PREV_OWNER_1_INIT: usize = 0x2dfa;
const PROVINCE_PREV_OWNER_1_TAG: usize = 0x2dfc;
const PROVINCE_PREV_OWNER_2_INIT: usize = 0x2e04;
const PROVINCE_PREV_OWNER_2_TAG: usize = 0x2e06;

const COUNTRY_HIST_HEAD: usize = 0x11c8;
const COUNTRY_HIST_TAIL: usize = 0x11d0;
const COUNTRY_HIST_COUNT: usize = 0x11d8;
const COUNTRY_TYPE_OBJ: usize = 0x2448;
const COUNTRY_TYPE_PRIMITIVE_FLAG: usize = 0x178;
const SUBJECT_TYPE_NO_NAT_SAME_CONT: usize = 0x144;
const MODS_INNER_OFFSET: usize = 8;

const MAX_PROVINCE_ID: usize = 16_384;
const CHUNK_SHIFT: usize = 10; // 1,024 provinces per chunk (64 KiB)
const CHUNK_SIZE: usize = 1 << CHUNK_SHIFT;
const NUM_CHUNKS: usize = MAX_PROVINCE_ID >> CHUNK_SHIFT;
const _: () = assert!(NUM_CHUNKS * CHUNK_SIZE == MAX_PROVINCE_ID);

type GetNationalismTimeoutFn = unsafe extern "C" fn(usize, *mut i32, *const i32, u8, u8) -> *mut i32;
static ORIGINAL_GET_NATIONALISM_TIMEOUT: Function<GetNationalismTimeoutFn> = Function::new();

/// Hours per game year (`365 * 24`), used by `0xa08c10` to scale `extra_nat`.
const HOURS_PER_YEAR: i32 = 0x2238;
/// Sentinel "no nationalism" minimum date returned by `0xa08c10`.
const SENTINEL_MIN_DATE: i32 = 0x29c77f8;

#[derive(Clone, Copy, PartialEq, Eq)]
struct NatFingerprint {
    owner_tag: u64,
    prev_field: u64,
    colony_pop: i32,
    is_city: u8,
    extra_nat: i32,
    param_3_val: i32,
    param_4: u8,
    define_nat: i32,
    owner_hist: HistVecSig,
    core_hist: HistVecSig,
    prev1_tag: u64,
    prev2_init: u8,
    prev2_tag: u64,
    has_owner_core: bool,
    overlord_tag: u64,
    owner_hist_tree: HistTreeSig,
    owner_mod_state: u32,
    owner_mod_c2: i32,
    subject_no_nat: u8,
    same_colonial_region: bool,
    owner_type_flag: u8,
    s11_type_flag: u8,
    s11_is_owner: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Fp128 {
    lo: u64,
    hi: u64,
}

impl Fp128 {
    #[inline]
    const fn new() -> Self {
        Self { lo: 0xcbf2_9ce4_8422_2325, hi: 0x8422_2325_cbf2_9ce4 }
    }

    #[inline]
    fn mix(&mut self, v: u64) {
        self.lo = (self.lo.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
        self.hi = (self.hi.rotate_left(7) ^ v.wrapping_mul(0x9e37_79b9_7f4a_7c15)).wrapping_mul(0x94d0_49bb_1331_11eb);
    }

    #[inline]
    fn mix_hist(&mut self, h: HistVecSig) {
        let HistVecSig { begin, end, last_ptr, last_date, last_tag } = h;
        self.mix(begin as u64);
        self.mix(end as u64);
        self.mix(last_ptr as u64);
        self.mix(last_date as u32 as u64);
        self.mix(last_tag);
    }

    #[inline]
    fn mix_hist_tree(&mut self, t: HistTreeSig) {
        let HistTreeSig { head, tail, count, tail_child_head, tail_child_tail, tail_child_count } = t;
        self.mix(head as u64);
        self.mix(tail as u64);
        self.mix(tail_child_head as u64);
        self.mix(tail_child_tail as u64);
        self.mix((count as u64) | ((tail_child_count as u64) << 32));
    }
}

impl NatFingerprint {
    #[inline]
    fn hash128(&self) -> Fp128 {
        // Exhaustive destructuring guarantees any newly added field must be mixed in.
        let Self {
            owner_tag,
            prev_field,
            colony_pop,
            is_city,
            extra_nat,
            param_3_val,
            param_4,
            define_nat,
            owner_hist,
            core_hist,
            prev1_tag,
            prev2_init,
            prev2_tag,
            has_owner_core,
            overlord_tag,
            owner_hist_tree,
            owner_mod_state,
            owner_mod_c2,
            subject_no_nat,
            same_colonial_region,
            owner_type_flag,
            s11_type_flag,
            s11_is_owner,
        } = *self;
        let mut fp = Fp128::new();
        fp.mix(owner_tag);
        fp.mix(prev_field);
        fp.mix((colony_pop as u32 as u64) | ((extra_nat as u32 as u64) << 32));
        fp.mix((param_3_val as u32 as u64) | ((define_nat as u32 as u64) << 32));
        fp.mix_hist(owner_hist);
        fp.mix_hist(core_hist);
        fp.mix(prev1_tag);
        fp.mix(prev2_tag);
        fp.mix(overlord_tag);
        fp.mix_hist_tree(owner_hist_tree);
        fp.mix((owner_mod_state as u64) | ((owner_mod_c2 as u32 as u64) << 32));
        let flags = (is_city as u64)
            | ((param_4 as u64) << 8)
            | ((prev2_init as u64) << 16)
            | ((has_owner_core as u64) << 24)
            | ((subject_no_nat as u64) << 32)
            | ((same_colonial_region as u64) << 40)
            | ((owner_type_flag as u64) << 48)
            | ((s11_type_flag as u64) << 56);
        fp.mix(flags);
        fp.mix(s11_is_owner as u64);
        fp
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CachedDate {
    /// Fixed date (`SENTINEL_MIN_DATE` or an early-return / non-sliding date).
    Fixed(i32),
    /// Relative to current date (`cur_date + delta`), when `s11 == owner` with
    /// `param_4 != 0` and non-sentinel owner history, or once `iVar7 < cur_date`
    /// with `extra_nat > 0 && param_4 != 0`.
    FromNow(i32),
    /// Fixed `date` while `cur_date <= date`, switching to `cur_date + then_delta`
    /// once `date < cur_date`.
    FixedUntil { date: i32, then_delta: i32 },
    /// Observed `computed == cur_date + then_delta` on `recorded_at`, which can
    /// coincide with either a fixed date equal to `cur_date + then_delta` or the
    /// sliding `FromNow(then_delta)` branch. Serves hits only while
    /// `cur_date == recorded_at`, then misses once on a later day to resolve
    /// unambiguously into `FixedUntil`, `Fixed`, or `FromNow`.
    Ambiguous { date: i32, recorded_at: i32, then_delta: i32 },
}

impl CachedDate {
    #[inline]
    fn from_computed(fp: &NatFingerprint, cur_date: i32, computed: i32, prev: Option<Self>) -> Self {
        let delta = fp.extra_nat.wrapping_mul(HOURS_PER_YEAR);
        let now_plus = cur_date.wrapping_add(delta);

        if let Some(Self::Ambiguous { date: old_date, recorded_at, then_delta }) = prev {
            if cur_date != recorded_at {
                if computed == old_date {
                    if (fp.s11_is_owner && fp.param_4 != 0) || old_date == SENTINEL_MIN_DATE || old_date < cur_date {
                        return Self::Fixed(old_date);
                    }
                    return Self::FixedUntil { date: old_date, then_delta };
                }
                if computed == cur_date.wrapping_add(then_delta) {
                    return Self::FromNow(then_delta);
                }
                return Self::Fixed(computed);
            }
        }

        if fp.s11_is_owner && fp.param_4 != 0 {
            if computed == now_plus {
                if now_plus == SENTINEL_MIN_DATE {
                    Self::Ambiguous { date: computed, recorded_at: cur_date, then_delta: delta }
                } else {
                    Self::FromNow(delta)
                }
            } else {
                Self::Fixed(computed)
            }
        } else if fp.extra_nat > 0 && fp.param_4 != 0 {
            if computed == now_plus {
                Self::Ambiguous { date: computed, recorded_at: cur_date, then_delta: delta }
            } else if computed == SENTINEL_MIN_DATE || computed < cur_date {
                Self::Fixed(computed)
            } else {
                Self::FixedUntil { date: computed, then_delta: delta }
            }
        } else {
            Self::Fixed(computed)
        }
    }

    #[inline]
    fn eval(self, cur_date: i32) -> Option<i32> {
        match self {
            Self::Fixed(d) => Some(d),
            Self::FromNow(delta) => Some(cur_date.wrapping_add(delta)),
            Self::FixedUntil { date, then_delta } => Some(if date < cur_date { cur_date.wrapping_add(then_delta) } else { date }),
            Self::Ambiguous { date, recorded_at, .. } => (cur_date == recorded_at).then_some(date),
        }
    }

    #[inline]
    fn encode(self) -> (u64, u64) {
        match self {
            Self::Fixed(d) => (1u64 | ((d as u32 as u64) << 32), 0),
            Self::FromNow(delta) => (2u64 | ((delta as u32 as u64) << 32), 0),
            Self::FixedUntil { date, then_delta } => (3u64 | ((date as u32 as u64) << 32), then_delta as u32 as u64),
            Self::Ambiguous { date, recorded_at, then_delta } => {
                (4u64 | ((date as u32 as u64) << 32), (recorded_at as u32 as u64) | ((then_delta as u32 as u64) << 32))
            }
        }
    }

    #[inline]
    fn decode(v0: u64, v1: u64) -> Option<Self> {
        let a = (v0 >> 32) as u32 as i32;
        match v0 as u32 {
            1 => Some(Self::Fixed(a)),
            2 => Some(Self::FromNow(a)),
            3 => Some(Self::FixedUntil { date: a, then_delta: v1 as u32 as i32 }),
            4 => Some(Self::Ambiguous { date: a, recorded_at: v1 as u32 as i32, then_delta: (v1 >> 32) as u32 as i32 }),
            _ => None,
        }
    }
}

/// Lock-free, data-race-free 64-byte seqlock cache slot (1 cache line per
/// province) shared across the main thread and TBB worker threads.
#[repr(align(64))]
struct CacheSlot {
    seq: AtomicU64,
    world_gen: AtomicU64,
    world_ptr: AtomicU64,
    fp_lo: AtomicU64,
    fp_hi: AtomicU64,
    val0: AtomicU64,
    val1: AtomicU64,
    _pad: u64,
}
const _: () = assert!(std::mem::size_of::<CacheSlot>() == 64);

impl CacheSlot {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            world_gen: AtomicU64::new(0),
            world_ptr: AtomicU64::new(0),
            fp_lo: AtomicU64::new(0),
            fp_hi: AtomicU64::new(0),
            val0: AtomicU64::new(0),
            val1: AtomicU64::new(0),
            _pad: 0,
        }
    }

    #[inline]
    fn load(&self, world_gen: u64, world_ptr: usize, fp: Fp128) -> Option<CachedDate> {
        let s1 = self.seq.load(Ordering::Acquire);
        if (s1 & 1) != 0 || s1 == 0 {
            return None;
        }
        let wg = self.world_gen.load(Ordering::Relaxed);
        let wp = self.world_ptr.load(Ordering::Relaxed);
        let lo = self.fp_lo.load(Ordering::Relaxed);
        let hi = self.fp_hi.load(Ordering::Relaxed);
        let v0 = self.val0.load(Ordering::Relaxed);
        let v1 = self.val1.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != s1 {
            return None;
        }
        if wg == world_gen && wp == (world_ptr as u64) && lo == fp.lo && hi == fp.hi {
            CachedDate::decode(v0, v1)
        } else {
            None
        }
    }

    #[inline]
    fn store(&self, world_gen: u64, world_ptr: usize, fp: Fp128, timeout: CachedDate) {
        let s = self.seq.load(Ordering::Relaxed);
        if (s & 1) != 0 {
            return;
        }
        if self.seq.compare_exchange(s, s.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed).is_err() {
            return;
        }
        fence(Ordering::Release);
        let (v0, v1) = timeout.encode();
        self.world_gen.store(world_gen, Ordering::Relaxed);
        self.world_ptr.store(world_ptr as u64, Ordering::Relaxed);
        self.fp_lo.store(fp.lo, Ordering::Relaxed);
        self.fp_hi.store(fp.hi, Ordering::Relaxed);
        self.val0.store(v0, Ordering::Relaxed);
        self.val1.store(v1, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }
}

/// Two-level chunked shared table: vanilla (~4,942 provinces) allocates only 5
/// chunks (320 KiB total across all threads) instead of per-thread megabyte tables.
static SHARED_CACHE: [OnceLock<Box<[CacheSlot]>>; NUM_CHUNKS] = [const { OnceLock::new() }; NUM_CHUNKS];

#[inline]
fn cache_slot(pid: usize) -> &'static CacheSlot {
    let chunk = SHARED_CACHE[pid >> CHUNK_SHIFT].get_or_init(|| (0..CHUNK_SIZE).map(|_| CacheSlot::new()).collect::<Vec<_>>().into_boxed_slice());
    &chunk[pid & (CHUNK_SIZE - 1)]
}

#[inline]
unsafe fn modifier_c2_transform_absent(m: &eu4_harmony_core_native::memory::Memory) -> bool {
    unsafe { modifier_transforms_absent(m, &[MOD_YEARS_OF_NATIONALISM]) }
}

/// Reads `(state, value)` for country modifier `0xc2` directly from
/// `country + 0x28c8`, matching `0x93d750` (which returns `country + 0x28c8`
/// for both `state == 0` and `state == 2`, and falls back to the empty
/// singleton only when `state == 1`). Returns `None` if `state == 1`.
#[inline]
unsafe fn read_country_mod_c2(country: usize) -> Option<(u32, i32)> {
    let mods = country + COUNTRY_MODIFIERS + MODS_INNER_OFFSET;
    let state = unsafe { *((mods + MODIFIERS_STATE) as *const u32) };
    if state == 1 {
        return None;
    }
    let set_addr = mods + MODIFIERS_OWN;
    let view = unsafe { ModifierSetView::from_native(set_addr) };
    let val = if view.by_modifier() {
        let idx = MOD_YEARS_OF_NATIONALISM as usize;
        if view.has_pairs() && idx < view.count() {
            unsafe { view.pair(idx).1 }
        } else {
            return None;
        }
    } else if view.has_pairs() {
        let mut found = 0i32;
        for i in 0..view.count() {
            let (id, v) = unsafe { view.pair(i) };
            if id == MOD_YEARS_OF_NATIONALISM {
                found = v;
                break;
            }
        }
        found
    } else if view.count() == 0 {
        0
    } else {
        return None;
    };
    Some((state, val))
}

#[inline]
unsafe fn country_at(list: usize, count: usize, idx: i16) -> Option<usize> {
    if idx < 0 || (idx as usize) >= count {
        return None;
    }
    let ptr = unsafe { *((list + (idx as usize) * 8) as *const usize) };
    (ptr != 0).then_some(ptr)
}

#[inline]
unsafe fn country_type_flag(country: usize) -> Option<u8> {
    let obj = unsafe { *((country + COUNTRY_TYPE_OBJ) as *const usize) };
    if obj == 0 {
        return None;
    }
    Some(unsafe { *((obj + COUNTRY_TYPE_PRIMITIVE_FLAG) as *const u8) })
}

/// Builds a complete fingerprint of every input read by `0xa08c10` / `0xa08700`.
/// Returns `None` if lazy province caches (`+0x2dfa` / `+0x2e04`) are not yet
/// initialized or any pointer is null/out-of-bounds, forcing the original
/// function to run and populate them first.
unsafe fn build_fingerprint(
    m: &eu4_harmony_core_native::memory::Memory,
    list: usize,
    country_count: usize,
    prov: usize,
    param_3_val: i32,
    param_4: u8,
) -> Option<NatFingerprint> {
    let owner_tag = unsafe { *((prov + PROVINCE_OWNER) as *const u64) };
    let owner_idx = tag_idx(owner_tag);
    let owner = unsafe { country_at(list, country_count, owner_idx) }?;

    let prev1_init = unsafe { *((prov + PROVINCE_PREV_OWNER_1_INIT) as *const u8) };
    if prev1_init == 0 {
        // Must let `0x9fa5b0` populate `+0x2dfa` / `+0x2dfc` at least once.
        return None;
    }
    let prev1_tag = unsafe { std::ptr::read_unaligned((prov + PROVINCE_PREV_OWNER_1_TAG) as *const u64) };
    let prev1_idx = tag_idx(prev1_tag);

    let overlord_tag = unsafe { *((owner + COUNTRY_OVERLORD) as *const u64) };
    let overlord_idx = tag_idx(overlord_tag);

    let prev2_init = unsafe { *((prov + PROVINCE_PREV_OWNER_2_INIT) as *const u8) };
    let prev2_tag = unsafe { std::ptr::read_unaligned((prov + PROVINCE_PREV_OWNER_2_TAG) as *const u64) };
    let s11_idx = if overlord_idx == prev1_idx {
        if prev2_init == 0 {
            // Must let `0xa08c10` populate `+0x2e04` / `+0x2e06` at least once.
            return None;
        }
        tag_idx(prev2_tag)
    } else {
        prev1_idx
    };

    let owner_type_flag = unsafe { country_type_flag(owner) }?;
    let s11_type_flag = if s11_idx == owner_idx {
        owner_type_flag
    } else {
        let s11_country = unsafe { country_at(list, country_count, s11_idx) }?;
        unsafe { country_type_flag(s11_country) }?
    };

    let (owner_mod_state, owner_mod_c2) = unsafe { read_country_mod_c2(owner) }?;

    let prev_field = unsafe { *((prov + PROVINCE_PREV_OWNER_FIELD) as *const u64) };
    let colony_pop = unsafe { *((prov + PROVINCE_COLONY_POP) as *const i32) };
    let is_city = unsafe { *((prov + PROVINCE_FLAGS) as *const u8) } & PROVINCE_IS_CITY;
    let extra_nat = unsafe { *((prov + PROVINCE_SEPARATISM) as *const i32) };
    let define_nat = unsafe { *(m.at(DEFINE_NATIONALISM_YEARS) as *const i32) };

    let subject_no_nat = if tag_valid(overlord_tag) {
        type SubjectTypeFn = unsafe extern "C" fn(usize) -> usize;
        let st_fn: SubjectTypeFn = unsafe { std::mem::transmute(m.at(SUBJECT_TYPE.rva())) };
        let st = unsafe { st_fn(owner) };
        if st != 0 {
            unsafe { *((st + SUBJECT_TYPE_NO_NAT_SAME_CONT) as *const u8) }
        } else {
            0
        }
    } else {
        0
    };

    let capital = unsafe { *((owner + COUNTRY_CAPITAL) as *const usize) };
    let same_colonial_region =
        capital != 0 && unsafe { *((prov + PROVINCE_COLONIAL_REGION) as *const usize) } == unsafe { *((capital + PROVINCE_COLONIAL_REGION) as *const usize) };

    let owner_hist = unsafe { read_hist_vec_sig(prov + PROVINCE_OWNER_HIST_BEGIN, prov + PROVINCE_OWNER_HIST_END) };
    let core_hist = unsafe { read_hist_vec_sig(prov + PROVINCE_CORE_HIST_BEGIN, prov + PROVINCE_CORE_HIST_END) };
    let has_owner_core = unsafe { province_has_core(prov, owner_idx) };

    let owner_hist_tree = unsafe { read_hist_tree_sig(owner + COUNTRY_HIST_HEAD) };

    Some(NatFingerprint {
        owner_tag,
        prev_field,
        colony_pop,
        is_city,
        extra_nat,
        param_3_val,
        param_4,
        define_nat,
        owner_hist,
        core_hist,
        prev1_tag,
        prev2_init,
        prev2_tag,
        has_owner_core,
        overlord_tag,
        owner_hist_tree,
        owner_mod_state,
        owner_mod_c2,
        subject_no_nat,
        same_colonial_region,
        owner_type_flag,
        s11_type_flag,
        s11_is_owner: s11_idx == owner_idx,
    })
}

#[called_by_game]
unsafe extern "C" fn nationalism_timeout_hook(prov: usize, out_date: *mut i32, mod_c3_ptr: *const i32, param_4: u8, param_5: u8) -> *mut i32 {
    if prov == 0 || out_date.is_null() || mod_c3_ptr.is_null() {
        return unsafe { ORIGINAL_GET_NATIONALISM_TIMEOUT.get()(prov, out_date, mod_c3_ptr, param_4, param_5) };
    }

    let m = eu4_harmony_core_native::hooked_memory();
    if param_5 != 0 {
        let Ok(logger) = STATIC_LOGGER_INIT.call(&m, []) else {
            return unsafe { ORIGINAL_GET_NATIONALISM_TIMEOUT.get()(prov, out_date, mod_c3_ptr, param_4, param_5) };
        };
        if logger != 0 && (unsafe { *((logger + LOGGER_ACTIVE_FLAG) as *const u8) } & 1) != 0 {
            return unsafe { ORIGINAL_GET_NATIONALISM_TIMEOUT.get()(prov, out_date, mod_c3_ptr, param_4, param_5) };
        }
    }

    let prov_id = unsafe { *((prov + PROVINCE_ID) as *const i32) };
    if prov_id < 0 || (prov_id as usize) >= MAX_PROVINCE_ID {
        return unsafe { ORIGINAL_GET_NATIONALISM_TIMEOUT.get()(prov, out_date, mod_c3_ptr, param_4, param_5) };
    }
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
    let Some((list, country_count)) = (unsafe { countries::list_and_count(country_mgr) }) else {
        return unsafe { ORIGINAL_GET_NATIONALISM_TIMEOUT.get()(prov, out_date, mod_c3_ptr, param_4, param_5) };
    };
    if world == 0 || !unsafe { modifier_c2_transform_absent(&m) } {
        return unsafe { ORIGINAL_GET_NATIONALISM_TIMEOUT.get()(prov, out_date, mod_c3_ptr, param_4, param_5) };
    }

    let param_3_val = unsafe { *mod_c3_ptr };
    let cur_date = unsafe { *((world + WORLD_DATE) as *const i32) };
    let world_gen = super::world_generation();
    let pid = prov_id as usize;

    let slot = cache_slot(pid);
    let pre_fp = unsafe { build_fingerprint(&m, list, country_count, prov, param_3_val, param_4) };
    let mut prev_timeout = None;
    if let Some(fp) = pre_fp {
        let fp_hash = fp.hash128();
        if let Some(cached) = slot.load(world_gen, world, fp_hash) {
            prev_timeout = Some(cached);
            if let Some(cached_date) = cached.eval(cur_date) {
                if speed::checked(&SPEED_UP) {
                    let mut game_date = 0i32;
                    unsafe { ORIGINAL_GET_NATIONALISM_TIMEOUT.get()(prov, &mut game_date, mod_c3_ptr, param_4, param_5) };
                    speed::compared(&SPEED_UP, cached_date == game_date, || {
                        format!("nationalism-timeout prov={prov_id}: cached={cached_date}, game={game_date}")
                    });
                    unsafe { *out_date = game_date };
                    return out_date;
                }
                unsafe { *out_date = cached_date };
                return out_date;
            }
        }
    }

    let ret = unsafe { ORIGINAL_GET_NATIONALISM_TIMEOUT.get()(prov, out_date, mod_c3_ptr, param_4, param_5) };
    let computed_date = unsafe { *out_date };
    // Reuse `pre_fp` when already built; rebuild after the original call only
    // when lazy `+0x2dfa` / `+0x2e04` caches were uninitialized beforehand.
    let store_fp = pre_fp.or_else(|| unsafe { build_fingerprint(&m, list, country_count, prov, param_3_val, param_4) });
    if let Some(fp) = store_fp {
        let timeout = CachedDate::from_computed(&fp, cur_date, computed_date, prev_timeout);
        slot.store(world_gen, world, fp.hash128(), timeout);
    }
    ret
}

/// Checked, every nationalism-timeout cache hit is compared against the game's
/// original `0xa08c10`.
pub const SPEED_UP: SpeedUp = SpeedUp::new("nationalism-timeout", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            GET_NATIONALISM_TIMEOUT,
            "4c 8b dc 45 88 4b 20 4d 89 43 18 53 55 56 57 41 54",
            "province nationalism timeout date",
            nationalism_timeout_hook as GetNationalismTimeoutFn,
            &ORIGINAL_GET_NATIONALISM_TIMEOUT,
        ),
        Point::keep(0xa08779, "83 bf f8 03 00 00 00 7e 0d f6 87 58 09 00 00 10", "nationalism colony population and city bit").uses(&[
            PROVINCE_COLONY_POP,
            PROVINCE_FLAGS,
            PROVINCE_IS_CITY as usize,
        ]),
        Point::keep(0xa087b3, "48 8b 87 60 04 00 00 4c 8b c8 49 c1 e9 38", "nationalism previous owner field").uses(&[PROVINCE_PREV_OWNER_FIELD]),
        Point::keep(
            0xa087e0,
            "80 b8 44 01 00 00 00 74 20 45 84 c9 74 1b 49 8b 85 b0 14 00 00 48 8b 88 a0 08 00 00 48 39 8f a0 08 00 00",
            "nationalism subject flag and province colonial region",
        )
        .uses(&[SUBJECT_TYPE_NO_NAT_SAME_CONT, COUNTRY_CAPITAL, PROVINCE_COLONIAL_REGION]),
        Point::keep(0xa08840, "81 38 c2 00 00 00 0f 84 db 00 00 00", "nationalism years modifier id").uses(&[MOD_YEARS_OF_NATIONALISM as usize]),
        Point::keep(0xa08861, "48 8b 05 18 f8 94 01 4c 8b 90 00 49 00 00", "nationalism years modifier transform slot")
            .uses(&[MODIFIER_TYPES, MOD_C2_TRANSFORM_BYTE_OFFSET]),
        Point::keep(0xa088b5, "03 1d 49 6c 93 01 89 5c 24 48", "nationalism base years define").uses(&[DEFINE_NATIONALISM_YEARS]),
        Point::keep(0xa08c5f, "4d 8b 8f 68 04 00 00 bf f8 77 9c 02 49 8b 8f 90 00 00 00 49 8b 97 88 00 00 00", "nationalism province owner history vector")
            .uses(&[PROVINCE_OWNER, SENTINEL_MIN_DATE as usize, PROVINCE_OWNER_HIST_END, PROVINCE_OWNER_HIST_BEGIN]),
        Point::keep(0xa08d14, "49 8b 85 f0 18 00 00 48 c1 e8 20", "nationalism owner overlord tag").uses(&[COUNTRY_OVERLORD]),
        Point::keep(0xa08ddc, "49 89 87 06 2e 00 00 0f b6 b4 24 b8 00 00 00 41 80 bf 04 2e 00 00 00", "nationalism cached second previous owner")
            .uses(&[PROVINCE_PREV_OWNER_2_TAG, PROVINCE_PREV_OWNER_2_INIT]),
        Point::keep(0xa08e25, "49 8b 85 48 24 00 00 0f b6 90 78 01 00 00 49 8b 80 48 24 00 00", "nationalism country type primitive flag")
            .uses(&[COUNTRY_TYPE_OBJ, COUNTRY_TYPE_PRIMITIVE_FLAG]),
        Point::keep(0xa08f8f, "69 c0 38 22 00 00 03 c2 41 89 04 24", "nationalism extra years scaling").uses(&[HOURS_PER_YEAR as usize]),
        Point::keep(0x2ca365, "4d 89 be c8 11 00 00 4d 89 be d0 11 00 00 45 89 be d8 11 00 00", "country history list head, tail, and count").uses(&[
            COUNTRY_HIST_HEAD,
            COUNTRY_HIST_TAIL,
            COUNTRY_HIST_COUNT,
        ]),
        Point::keep(0x9fa5b8, "80 b9 fa 2d 00 00 00 4c 8b fa 48 8b e9", "province cached previous owner flag").uses(&[PROVINCE_PREV_OWNER_1_INIT]),
        Point::keep(0x9fa6c2, "48 8b 85 fc 2d 00 00 49 89 07", "province cached previous owner tag").uses(&[PROVINCE_PREV_OWNER_1_TAG]),
        Point::keep(0xa08fff, "f6 40 38 01", "nationalism logger active flag").uses(&[LOGGER_ACTIVE_FLAG]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_fp() -> NatFingerprint {
        NatFingerprint {
            owner_tag: 1,
            prev_field: 0,
            colony_pop: 0,
            is_city: 0x10,
            extra_nat: 10,
            param_3_val: 0,
            param_4: 1,
            define_nat: 30,
            owner_hist: HistVecSig { begin: 1, end: 9, last_ptr: 2, last_date: 100, last_tag: 1 },
            core_hist: HistVecSig { begin: 0, end: 0, last_ptr: 0, last_date: 0, last_tag: 0 },
            prev1_tag: 0,
            prev2_init: 0,
            prev2_tag: 0,
            has_owner_core: true,
            overlord_tag: 0,
            owner_hist_tree: HistTreeSig { head: 0, tail: 0, count: 0, tail_child_head: 0, tail_child_tail: 0, tail_child_count: 0 },
            owner_mod_state: 2,
            owner_mod_c2: 0,
            subject_no_nat: 0,
            same_colonial_region: true,
            owner_type_flag: 0,
            s11_type_flag: 0,
            s11_is_owner: false,
        }
    }

    #[test]
    fn cache_slot_round_trips_all_variants_and_invalidates_on_world_or_fp() {
        let slot = CacheSlot::new();
        let fp = sample_fp();
        let fp_hash = fp.hash128();
        let variants = [
            CachedDate::Fixed(56_457_024),
            CachedDate::Fixed(i32::MIN),
            CachedDate::FromNow(-87_600),
            CachedDate::FixedUntil { date: 56_500_000, then_delta: 87_600 },
            CachedDate::Ambiguous { date: 56_587_600, recorded_at: 56_500_000, then_delta: 87_600 },
        ];
        for v in variants {
            slot.store(1, 0x1000, fp_hash, v);
            assert_eq!(slot.load(1, 0x1000, fp_hash), Some(v));
        }
        // World generation, world pointer, or fingerprint changes must miss.
        assert_eq!(slot.load(2, 0x1000, fp_hash), None);
        assert_eq!(slot.load(1, 0x2000, fp_hash), None);
        let mut other = fp;
        other.extra_nat += 1;
        assert_ne!(other.hash128(), fp_hash);
        assert_eq!(slot.load(1, 0x1000, other.hash128()), None);
    }

    #[test]
    fn ambiguous_timeout_resolves_without_aliasing_fixed_date_to_from_now() {
        let fp = sample_fp();
        let cur = 56_000_000;
        let delta = fp.extra_nat * HOURS_PER_YEAR;
        let coincided = cur + delta;

        // First observation where fixed timeout happens to equal cur + delta: must be Ambiguous.
        let c1 = CachedDate::from_computed(&fp, cur, coincided, None);
        assert_eq!(c1, CachedDate::Ambiguous { date: coincided, recorded_at: cur, then_delta: delta });
        assert_eq!(c1.eval(cur), Some(coincided));
        assert_eq!(c1.eval(cur + 24), None);

        // Next day: if vanilla still returns `coincided`, resolve to FixedUntil (not FromNow!).
        let resolved_fixed = CachedDate::from_computed(&fp, cur + 24, coincided, Some(c1));
        assert_eq!(resolved_fixed, CachedDate::FixedUntil { date: coincided, then_delta: delta });
        assert_eq!(resolved_fixed.eval(coincided), Some(coincided));
        assert_eq!(resolved_fixed.eval(coincided + 24), Some(coincided + 24 + delta));

        // Next day: if vanilla advances to `cur + 24 + delta`, resolve to FromNow.
        let resolved_sliding = CachedDate::from_computed(&fp, cur + 24, cur + 24 + delta, Some(c1));
        assert_eq!(resolved_sliding, CachedDate::FromNow(delta));
        assert_eq!(resolved_sliding.eval(cur + 48), Some(cur + 48 + delta));
    }

    #[test]
    fn past_early_return_date_stays_fixed_even_with_extra_nat() {
        let fp = sample_fp();
        let cur = 56_000_000;
        let earlier = cur - 10_000;
        let c = CachedDate::from_computed(&fp, cur, earlier, None);
        assert_eq!(c, CachedDate::Fixed(earlier));
        assert_eq!(c.eval(cur + 24), Some(earlier));
    }
}
