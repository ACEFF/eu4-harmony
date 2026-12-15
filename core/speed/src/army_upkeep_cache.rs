//! Self-validating per-country cache for army upkeep calculation (`0x34af20`,
//! `docs/game/day/monthly-update.md`).
//!
//! `0x34af20(country, out5)` walks every army in `country + 0xd18` and every
//! regiment in each army, invoking `0x34ac60` → `0x3c6970` + `0xae7230` (which
//! builds and destroys two stack `CModifier` sets per regiment).
//!
//! During each monthly update, `0x2f36c0` calls `0x93e760` → `0x34af20` once
//! to populate the game's own cache at `country + 0x98f8..+0x990c`, and then
//! immediately calls `0x18f040` → `0x122790` (AI monthly budget) which calls
//! `0x36a540` ~3 times per living country — and `0x36a540` hardcodes
//! `param_5 = 0` on `0x34a7f0`, deliberately bypassing `country + 0x990c` and
//! re-running `0x34af20` from scratch (~9.93 ms/month in 1780, 61% of AI
//! monthly budget). `0x36a540` is also called ~137 times/sec while paused by
//! top-bar alert refresh (`0xdf5860`).
//!
//! Caching `0x34af20`'s 5-`i32` output in a shared lock-free seqlock table
//! indexed by `country_idx` — keyed by a 128-bit live fingerprint of only the
//! fields and ~16 modifier slots actually read by `0x34af20` and its callees —
//! lets both the main thread and TBB AI worker threads share hits immediately
//! after `0x93e760` populates an entry, with zero write-site hooks.
//!
//! Checked mode (`speed::checked`) compares every cache hit (and zero-unit
//! return) against the game's original `0x34af20`.
use super::campaign_cache::{self, tag_idx};
use super::modifier_set::ModifierSetView;
use eu4_harmony_core_base::called_by_game;
#[cfg(test)]
use eu4_harmony_core_native::objects::campaign::tag;
use eu4_harmony_core_native::objects::campaign::{
    classes::ARMY as ARMY_VTABLE,
    countries, country,
    globals::{COUNTRY_MANAGER, WORLD},
    modifiers::{OWN as MODIFIERS_OWN, STATE as MODIFIERS_STATE},
    regiment,
    technology::MIL as MIL_TECH_INDEX,
    unit,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::sync::atomic::{fence, AtomicU64, Ordering};
use std::sync::OnceLock;

const ARMY_BASE_UPKEEP: usize = 0x34af20;
const MAX_COUNTRIES: usize = 4096;

const MODS_INNER_OFFSET: usize = 8;
const UNIT_VTABLE_LOCATION: usize = 0x60;
const UNIT_VTABLE_IS_ARMY: usize = 0x80;
const UNIT_VTABLE_IS_CONDOTTIERI: usize = 0x90;
const UNIT_TASK: usize = 0x1f8;
const TASK_VTABLE_KIND: usize = 0x50;
const TASK_KIND_DRILLING: i32 = 0xf;
const LOC_HIRED_MERC: usize = 0x48;
const HIRED_MERC_DEF_WRAP: usize = 0x28;
const HIRED_MERC_UPKEEP_MULT: usize = 0x60;

const REG_DRILL_OFFSET: usize = 0x30;
const REG_UNIT_PTR: usize = 0x40;
const REG_ORIGIN_TAG: usize = 0x50;
const REG_DRILL_CATEGORY: usize = 0x60;
const REG_CATEGORY: usize = 0x64;
const SPECIAL_MOD_CATEGORY: usize = 0x154;
const UNIT_MERC_OBJ: usize = 0x48;
const UNIT_LEADER_OBJ: usize = 0xd8;
const MERC_OBJ_DEF: usize = 0x28;
const MERC_DEF_MODIFIERS: usize = 0x88;
const LEADER_MODS_PTR: usize = 0x68;
const UNIT_TYPE_KIND: usize = 0x10;

const TECH_LEVELS_BEGIN: usize = 0x128;
const TECH_LEVELS_END: usize = 0x130;

/// Country modifier IDs consulted by `0x34ac60`, `0x3c6970`, `0x348330`,
/// `0x3c6650`, and `0xadcb50` for land armies (`0x1c571b0` / `0x1c571d0`
/// land entries plus maintenance, mercenary, special-unit, and drill gates).
const UPKEEP_COUNTRY_MODS: [i32; 9] = [0x3a, 0x3c, 0x3f, 0x40, 0x41, 0x83, 0x198, 0x21f, 0x247];
const MOD_ALLOW_MERC_DRILL: i32 = 0x21f;

#[inline]
unsafe fn upkeep_transforms_absent(m: &eu4_harmony_core_native::memory::Memory) -> bool {
    unsafe { campaign_cache::modifier_transforms_absent(m, &UPKEEP_COUNTRY_MODS) }
}

type ArmyBaseUpkeepFn = unsafe extern "C" fn(usize, *mut [i32; 5]) -> *mut [i32; 5];
static ORIGINAL_ARMY_BASE_UPKEEP: Function<ArmyBaseUpkeepFn> = Function::new();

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
    unsafe fn mix_modifier_set(&mut self, view: ModifierSetView) {
        let h_lo = unsafe { view.fingerprint_into(self.lo, |h, w| (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95)) };
        let h_hi = unsafe { view.fingerprint_into(self.hi, |h, w| (h.rotate_left(7) ^ w).wrapping_mul(0x94d0_49bb_1331_11eb)) };
        self.lo = h_lo;
        self.hi = h_hi;
    }

    /// Reads only the upkeep-relevant modifier IDs in O(1) when `view` is in
    /// dense `by_modifier` layout and none of those modifier definitions carries
    /// a custom `+0x40` transform callback, falling back to a full scan otherwise.
    #[inline]
    unsafe fn mix_upkeep_country_mods(&mut self, m: &eu4_harmony_core_native::memory::Memory, view: ModifierSetView) {
        if view.by_modifier() && view.has_pairs() && view.count() > 0x247 && unsafe { upkeep_transforms_absent(m) } {
            self.mix(1);
            for &id in &UPKEEP_COUNTRY_MODS {
                let (m_id, val) = unsafe { view.pair(id as usize) };
                self.mix(((m_id as u32 as u64) << 32) | (val as u32 as u64));
            }
        } else {
            self.mix(0);
            unsafe { self.mix_modifier_set(view) };
        }
    }
}

/// Lock-free, data-race-free 64-byte seqlock cache slot (1 cache line per
/// country) shared across the main thread and TBB AI worker threads.
#[repr(align(64))]
struct CacheSlot {
    seq: AtomicU64,
    world_gen: AtomicU64,
    world_ptr: AtomicU64,
    fp_lo: AtomicU64,
    fp_hi: AtomicU64,
    v01: AtomicU64,
    v23: AtomicU64,
    v4: AtomicU64,
}

impl CacheSlot {
    const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            world_gen: AtomicU64::new(0),
            world_ptr: AtomicU64::new(0),
            fp_lo: AtomicU64::new(0),
            fp_hi: AtomicU64::new(0),
            v01: AtomicU64::new(0),
            v23: AtomicU64::new(0),
            v4: AtomicU64::new(0),
        }
    }

    #[inline]
    fn load(&self, world_gen: u64, world_ptr: usize, fp: Fp128) -> Option<[i32; 5]> {
        let s1 = self.seq.load(Ordering::Acquire);
        if (s1 & 1) != 0 || s1 == 0 {
            return None;
        }
        let wg = self.world_gen.load(Ordering::Relaxed);
        let wp = self.world_ptr.load(Ordering::Relaxed);
        let lo = self.fp_lo.load(Ordering::Relaxed);
        let hi = self.fp_hi.load(Ordering::Relaxed);
        let v01 = self.v01.load(Ordering::Relaxed);
        let v23 = self.v23.load(Ordering::Relaxed);
        let v4 = self.v4.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if self.seq.load(Ordering::Relaxed) != s1 {
            return None;
        }
        if wg == world_gen && wp == (world_ptr as u64) && lo == fp.lo && hi == fp.hi {
            Some([v01 as u32 as i32, (v01 >> 32) as u32 as i32, v23 as u32 as i32, (v23 >> 32) as u32 as i32, v4 as u32 as i32])
        } else {
            None
        }
    }

    #[inline]
    fn store(&self, world_gen: u64, world_ptr: usize, fp: Fp128, values: [i32; 5]) {
        let s = self.seq.load(Ordering::Relaxed);
        if (s & 1) != 0 {
            return;
        }
        if self.seq.compare_exchange(s, s.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed).is_err() {
            return;
        }
        fence(Ordering::Release);
        self.world_gen.store(world_gen, Ordering::Relaxed);
        self.world_ptr.store(world_ptr as u64, Ordering::Relaxed);
        self.fp_lo.store(fp.lo, Ordering::Relaxed);
        self.fp_hi.store(fp.hi, Ordering::Relaxed);
        let v01 = (values[0] as u32 as u64) | ((values[1] as u32 as u64) << 32);
        let v23 = (values[2] as u32 as u64) | ((values[3] as u32 as u64) << 32);
        self.v01.store(v01, Ordering::Relaxed);
        self.v23.store(v23, Ordering::Relaxed);
        self.v4.store(values[4] as u32 as u64, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }
}

static SHARED_CACHE: OnceLock<Box<[CacheSlot]>> = OnceLock::new();

#[inline]
fn shared_cache() -> &'static [CacheSlot] {
    SHARED_CACHE.get_or_init(|| (0..MAX_COUNTRIES).map(|_| CacheSlot::new()).collect::<Vec<_>>().into_boxed_slice())
}

#[inline]
unsafe fn fingerprint_special_mods(country: usize, fp: &mut Fp128) {
    let special_count = unsafe { *((country + country::SPECIAL_MODS_COUNT) as *const i32) }.max(0) as usize;
    let special_ptr = unsafe { *((country + country::SPECIAL_MODS) as *const *const usize) };
    fp.mix(special_count as u64);
    if !special_ptr.is_null() && special_count > 0 {
        for i in 0..special_count {
            let entry = unsafe { *special_ptr.add(i) };
            fp.mix(entry as u64);
            if entry != 0 {
                let set = unsafe { *((entry + 0x30) as *const usize) };
                fp.mix(set as u64);
                if set != 0 {
                    let cat = unsafe { *((set + SPECIAL_MOD_CATEGORY) as *const i32) } as u32 as u64;
                    fp.mix(cat);
                    unsafe { fp.mix_modifier_set(ModifierSetView::from_native(set)) };
                }
            }
        }
    }
}

#[inline]
unsafe fn lookup_country(country_mgr: usize, idx: i16) -> Option<usize> {
    if idx < 0 {
        return None;
    }
    let (list, count) = unsafe { countries::list_and_count(country_mgr) }?;
    let i = idx as usize;
    if i >= count {
        return None;
    }
    let ptr = unsafe { *((list + i * 8) as *const usize) };
    (ptr != 0).then_some(ptr)
}

#[inline]
unsafe fn read_allow_merc_drill(country: usize) -> Option<(u32, i32)> {
    let mods = country + country::MODIFIERS + MODS_INNER_OFFSET;
    let state = unsafe { *((mods + MODIFIERS_STATE) as *const u32) };
    if state == 1 {
        return None;
    }
    let view = unsafe { ModifierSetView::from_native(mods + MODIFIERS_OWN) };
    let val = if view.by_modifier() && view.has_pairs() && (MOD_ALLOW_MERC_DRILL as usize) < view.count() {
        unsafe { view.pair(MOD_ALLOW_MERC_DRILL as usize).1 }
    } else if view.has_pairs() {
        let mut found = 0i32;
        for i in 0..view.count() {
            let (id, v) = unsafe { view.pair(i) };
            if id == MOD_ALLOW_MERC_DRILL {
                found = v;
                break;
            }
        }
        found
    } else {
        0
    };
    Some((state, val))
}

/// Computes a 128-bit live fingerprint covering every field read by `0x34af20`
/// and its callees (`0x34ac60`, `0x3c6970`, `0x348330`, `0x3c64e0`, `0x3c6650`,
/// `0xae7230`, `0xae7600`, `0xadcb50`, `0xd4ca70`). Returns `None` if modifiers
/// are mid-calculation (`state == 1`), a regiment has an unexpected unit type
/// (`ut_kind >= 3`), or a pointer is unexpectedly null.
unsafe fn fingerprint_army_upkeep(m: &eu4_harmony_core_native::memory::Memory, country: usize, country_idx: i16) -> Option<Fp128> {
    let mods = country + country::MODIFIERS + MODS_INNER_OFFSET;
    let mod_state = unsafe { *((mods + MODIFIERS_STATE) as *const u32) };
    if mod_state == 1 {
        return None;
    }
    let army_vtable = m.at(ARMY_VTABLE);
    let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
    let mut fp = Fp128::new();
    fp.mix(mod_state as u64);

    // 1. Upkeep-relevant country modifiers (`0x3c6650`, `0x348330`, `0xadcb50`).
    unsafe { fp.mix_upkeep_country_mods(m, ModifierSetView::from_native(mods + MODIFIERS_OWN)) };

    // 2. Technology military level (`0x3c64e0`).
    let tech = unsafe { *((country + country::TECHNOLOGY) as *const usize) };
    fp.mix(tech as u64);
    if tech != 0 {
        let t_begin = unsafe { *((tech + TECH_LEVELS_BEGIN) as *const usize) };
        let t_end = unsafe { *((tech + TECH_LEVELS_END) as *const usize) };
        let mil_idx = unsafe { *(m.at(MIL_TECH_INDEX) as *const u32) } as usize;
        let t_len = t_end.saturating_sub(t_begin) / 4;
        let mil_lvl = if t_begin != 0 && mil_idx < t_len { unsafe { *((t_begin + mil_idx * 4) as *const i32) } } else { 0 };
        fp.mix(mil_lvl as u32 as u64);
    }

    // 3. Special-unit modifier entries (`0xaedf20` via `0xae7600`).
    unsafe { fingerprint_special_mods(country, &mut fp) };

    // 4. Armies & regiments (`country + 0xd18`).
    let mut node = unsafe { *((country + country::UNITS) as *const usize) };
    let mut army_count = 0u64;
    let mut last_origin_idx: i16 = country_idx;
    while node != 0 {
        let u = unsafe { *(node as *const usize) };
        node = unsafe { *((node + 0x10) as *const usize) };
        if u == 0 {
            continue;
        }
        let vtable = unsafe { *(u as *const usize) };
        if vtable == 0 {
            return None;
        }
        let is_army = if vtable == army_vtable {
            true
        } else {
            let f: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_VTABLE_IS_ARMY) as *const usize)) };
            unsafe { f(u) != 0 }
        };
        if !is_army {
            continue;
        }
        army_count += 1;

        let cond_fn: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + UNIT_VTABLE_IS_CONDOTTIERI) as *const usize)) };
        let is_cond = unsafe { cond_fn(u) };

        let task = unsafe { *((u + UNIT_TASK) as *const usize) };
        let is_drilling = if task != 0 {
            let tvt = unsafe { *(task as *const usize) };
            let kind_fn: unsafe extern "C" fn(usize) -> i32 = unsafe { std::mem::transmute(*((tvt + TASK_VTABLE_KIND) as *const usize)) };
            u8::from(unsafe { kind_fn(task) } == TASK_KIND_DRILLING)
        } else {
            0
        };

        let loc_fn: unsafe extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(*((vtable + UNIT_VTABLE_LOCATION) as *const usize)) };
        let loc_obj = unsafe { loc_fn(u) };
        let hired_merc = if loc_obj != 0 { unsafe { *((loc_obj + LOC_HIRED_MERC) as *const usize) } } else { 0 };
        let merc_mult = if hired_merc != 0 {
            let wrap = unsafe { *((hired_merc + HIRED_MERC_DEF_WRAP) as *const usize) };
            if wrap != 0 {
                unsafe { *((wrap + HIRED_MERC_UPKEEP_MULT) as *const i32) }
            } else {
                1000
            }
        } else {
            0
        };

        fp.mix(((is_cond as u64) << 40) | ((is_drilling as u64) << 32) | (merc_mult as u32 as u64));
        fp.mix(hired_merc as u64);

        let reg_begin = unsafe { *((u + unit::REGIMENTS) as *const usize) };
        let reg_end = unsafe { *((u + unit::REGIMENTS + 8) as *const usize) };
        let reg_count = reg_end.saturating_sub(reg_begin) / 8;
        fp.mix(reg_count as u64);
        let regs = reg_begin as *const usize;
        let mut last_unit_ptr = 0usize;
        let mut drill_owner_hashed = false;
        for i in 0..reg_count {
            let r = unsafe { *regs.add(i) };
            if r == 0 {
                continue;
            }
            let r_vt = unsafe { *(r as *const usize) };
            let ut = unsafe { *((r + regiment::TYPE) as *const usize) };
            let ut_kind = if ut != 0 { unsafe { *((ut + UNIT_TYPE_KIND) as *const i32) } } else { -1 };
            // Bail out if a non-land unit type appears (naval build-cost uses extra unit-count tables).
            if !(0..3).contains(&ut_kind) {
                return None;
            }
            let strength = unsafe { *((r + regiment::STRENGTH) as *const i32) } as u32 as u64;
            let drill = unsafe { *((r + REG_DRILL_OFFSET) as *const i32) } as u32 as u64;
            let drill_cat = unsafe { *((r + REG_DRILL_CATEGORY) as *const i32) };
            let cat = unsafe { *((r + REG_CATEGORY) as *const i32) };
            let origin = unsafe { *((r + REG_ORIGIN_TAG) as *const u64) };
            let unit_ptr = unsafe { *((r + REG_UNIT_PTR) as *const usize) };

            fp.mix(r_vt as u64);
            fp.mix(ut as u64);
            fp.mix((strength << 32) | drill);
            fp.mix(((cat as u32 as u64) << 32) | (ut_kind as u32 as u64));
            fp.mix(drill_cat as u32 as u64);
            fp.mix(origin);

            if cat != 0 {
                let origin_idx = tag_idx(origin);
                if origin_idx != last_origin_idx {
                    last_origin_idx = origin_idx;
                    if let Some(orig_c) = unsafe { lookup_country(country_mgr, origin_idx) } {
                        unsafe { fingerprint_special_mods(orig_c, &mut fp) };
                    }
                }
            }
            if unit_ptr != last_unit_ptr {
                last_unit_ptr = unit_ptr;
                drill_owner_hashed = false;
                fp.mix(unit_ptr as u64);
                if unit_ptr != 0 {
                    if unit_ptr != u {
                        return None;
                    }
                    let merc = unsafe { *((unit_ptr + UNIT_MERC_OBJ) as *const usize) };
                    fp.mix(merc as u64);
                    if merc != 0 {
                        let def = unsafe { *((merc + MERC_OBJ_DEF) as *const usize) };
                        fp.mix(def as u64);
                        if def != 0 {
                            unsafe { fp.mix_modifier_set(ModifierSetView::from_native(def + MERC_DEF_MODIFIERS)) };
                        }
                    }
                    let leader = unsafe { *((unit_ptr + UNIT_LEADER_OBJ) as *const usize) };
                    fp.mix(leader as u64);
                    if leader != 0 {
                        let lmods = unsafe { *((leader + LEADER_MODS_PTR) as *const usize) };
                        fp.mix(lmods as u64);
                        if lmods != 0 {
                            unsafe { fp.mix_modifier_set(ModifierSetView::from_native(lmods)) };
                        }
                    }
                }
            }
            if drill_cat == 1 && !drill_owner_hashed && unit_ptr != 0 {
                drill_owner_hashed = true;
                let owner = unsafe { *((unit_ptr + unit::OWNER) as *const u64) };
                let owner_idx = tag_idx(owner);
                fp.mix(owner);
                if owner_idx != country_idx {
                    if let Some(oc) = unsafe { lookup_country(country_mgr, owner_idx) } {
                        let (ostate, allow_drill) = unsafe { read_allow_merc_drill(oc) }?;
                        fp.mix(((ostate as u64) << 32) | (allow_drill as u32 as u64));
                    }
                }
            }
        }
    }
    fp.mix(army_count);
    Some(fp)
}

#[called_by_game]
unsafe extern "C" fn army_base_upkeep_hook(country: usize, out: *mut [i32; 5]) -> *mut [i32; 5] {
    if country == 0 || out.is_null() {
        return unsafe { ORIGINAL_ARMY_BASE_UPKEEP.get()(country, out) };
    }
    // Zero-unit return (all dead/empty countries and countries without armies).
    if unsafe { *((country + country::UNITS) as *const usize) } == 0 {
        if speed::checked(&SPEED_UP) {
            let mut game = [0i32; 5];
            unsafe { ORIGINAL_ARMY_BASE_UPKEEP.get()(country, &mut game) };
            speed::compared(&SPEED_UP, game == [0; 5], || format!("army-upkeep-cache zero-units: game={game:?}"));
            unsafe { *out = game };
            return out;
        }
        unsafe { *out = [0; 5] };
        return out;
    }

    let m = eu4_harmony_core_native::hooked_memory();
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    let idx = tag_idx(unsafe { *((country + country::TAG) as *const u64) });
    if world == 0 || idx < 0 || (idx as usize) >= MAX_COUNTRIES {
        return unsafe { ORIGINAL_ARMY_BASE_UPKEEP.get()(country, out) };
    }

    let Some(fp) = (unsafe { fingerprint_army_upkeep(&m, country, idx) }) else {
        return unsafe { ORIGINAL_ARMY_BASE_UPKEEP.get()(country, out) };
    };

    let world_gen = super::world_generation();
    let slot = &shared_cache()[idx as usize];
    if let Some(cached) = slot.load(world_gen, world, fp) {
        if speed::checked(&SPEED_UP) {
            let mut game = [0i32; 5];
            unsafe { ORIGINAL_ARMY_BASE_UPKEEP.get()(country, &mut game) };
            speed::compared(&SPEED_UP, cached == game, || format!("army-upkeep-cache country={idx}: cached={cached:?}, game={game:?}"));
            unsafe { *out = game };
            return out;
        }
        unsafe { *out = cached };
        return out;
    }

    let ret = unsafe { ORIGINAL_ARMY_BASE_UPKEEP.get()(country, out) };
    let values = unsafe { *out };
    slot.store(world_gen, world, fp, values);
    ret
}

/// Checked, every army-upkeep cache hit and zero-unit shortcut is compared
/// against the game's original `0x34af20`.
pub const SPEED_UP: SpeedUp = SpeedUp::new("army-upkeep-cache", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            ARMY_BASE_UPKEEP,
            "4c 8b dc 49 89 53 10 49 89 4b 08 53 56 41 54 41 55",
            "country base army upkeep calculation",
            army_base_upkeep_hook as ArmyBaseUpkeepFn,
            &ORIGINAL_ARMY_BASE_UPKEEP,
        ),
        Point::keep(
            0x34af80,
            "48 8b 3b 48 85 ff 0f 84 8d 00 00 00 48 8b 07 48 8b cf ff 90 80 00 00 00 84 c0 74 6e 48 8b 07 48 8b cf ff 90 90 00 00 00 48 8b 8f f8 01 00 00",
            "army upkeep unit vtable slots and task pointer",
        )
        .uses(&[UNIT_VTABLE_IS_ARMY, UNIT_VTABLE_IS_CONDOTTIERI, UNIT_TASK]),
        Point::keep(0x34afb8, "48 8b 11 ff 52 50 8b e8", "army upkeep task kind vtable slot").uses(&[TASK_VTABLE_KIND]),
        Point::keep(
            0x34afc4,
            "48 8b 07 48 8b cf ff 50 60 83 fd 0f 4c 8d 47 30 45 0f b6 cf 48 8d 54 24 34 48 8b 48 48",
            "army upkeep unit location, drilling task kind, and hired merc",
        )
        .uses(&[UNIT_VTABLE_LOCATION, TASK_KIND_DRILLING as usize, unit::REGIMENTS, LOC_HIRED_MERC]),
        Point::keep(
            0x34acb1,
            "48 63 5e 28 4d 85 ed 75 0e 44 8b 4e 64 41 83 f9 01 74 04 32 c9 eb 06 b1 01 44 8b 4e 64 48 8b 46",
            "regiment upkeep strength and category",
        )
        .uses(&[regiment::STRENGTH, REG_CATEGORY]),
        Point::keep(0x34acd0, "46 20 48 c7 44 24 28 00 00 00 00 88 4c 24 20 44 8b 40 10", "regiment unit type kind").uses(&[regiment::TYPE, UNIT_TYPE_KIND]),
        Point::keep(0xae72e0, "c0 0f 84 e5 02 00 00 44 39 7f 30", "regiment drill offset").uses(&[REG_DRILL_OFFSET]),
        Point::keep(0x34ad34, "48 8b 56 50 8b 4e 64 e8 c0 c8 79 00 48 8b 46 40 48 85 c0 74 47 48 8b 48 48", "regiment upkeep origin tag and unit merc pointer")
            .uses(&[REG_ORIGIN_TAG, REG_UNIT_PTR, UNIT_MERC_OBJ]),
        Point::keep(0x34ad64, "48 8b 46 40 48 85 c0 74 23 48 8b 88 d8 00 00 00", "regiment upkeep unit leader pointer").uses(&[REG_UNIT_PTR, UNIT_LEADER_OBJ]),
        Point::keep(0x86694c, "48 8b 47 68 48 83 c4 20 5f c3", "leader modifier set pointer").uses(&[LEADER_MODS_PTR]),
        Point::keep(0x900095, "48 8b 43 28 48 85 c0 74 0c 48 05 88 00 00 00", "mercenary company definition modifiers")
            .uses(&[MERC_OBJ_DEF, MERC_DEF_MODIFIERS]),
        Point::keep(0x34ae32, "49 8b 45 28 48 85 c0 74 05 8b 40 60", "hired merc company upkeep multiplier")
            .uses(&[HIRED_MERC_DEF_WRAP, HIRED_MERC_UPKEEP_MULT]),
        Point::keep(0x3c650a, "48 8b 81 40 24 00 00 48 8b 90 28 01 00 00 48 8b 88 30 01 00 00", "army upkeep tech levels vector").uses(&[
            country::TECHNOLOGY,
            TECH_LEVELS_BEGIN,
            TECH_LEVELS_END,
        ]),
        Point::keep(0x3486c6, "48 8d 80 b0 71 c5 01 48 03 c1", "regiment global cost modifier table"),
        Point::keep(0x34867f, "42 8b 9c b9 d0 71 c5 01 48 8b c8", "regiment kind cost modifier table"),
        Point::keep(0x43ed50, "48 83 ec 28 83 b9 54 01 00 00 02 75 17", "special unit modifier category check").uses(&[SPECIAL_MOD_CATEGORY]),
        Point::keep(0xadcbbc, "83 7b 60 01 0f 85 db 02 00 00", "regiment drill eligibility category check").uses(&[REG_DRILL_CATEGORY]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seqlock_slot_round_trips_and_invalidates_on_world_gen_and_fp() {
        let slot = CacheSlot::new();
        let mut fp = Fp128::new();
        fp.mix(42);
        assert_eq!(slot.load(1, 0x1000, fp), None);
        slot.store(1, 0x1000, fp, [10, 20, -30, 40, 50]);
        assert_eq!(slot.load(1, 0x1000, fp), Some([10, 20, -30, 40, 50]));
        assert_eq!(slot.load(2, 0x1000, fp), None);
        assert_eq!(slot.load(1, 0x2000, fp), None);
        let mut other_fp = Fp128::new();
        other_fp.mix(43);
        assert_eq!(slot.load(1, 0x1000, other_fp), None);
    }

    #[test]
    fn fp128_distinguishes_drill_category_and_origin_tag_index() {
        let mut a = Fp128::new();
        a.mix(0);
        a.mix(5u64 << tag::INDEX);

        let mut b = Fp128::new();
        b.mix(1);
        b.mix(4u64 << tag::INDEX);

        assert_ne!(a, b);
    }

    #[test]
    fn cache_slot_fits_in_one_cache_line() {
        assert_eq!(std::mem::size_of::<CacheSlot>(), 64);
    }
}
