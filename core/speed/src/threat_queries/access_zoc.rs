//! Army military-access classification and fort-ZoC edge-blocking evaluation
//! (`0x1a2280` and `0xd45250`) backed by [`super::snapshot::ThreatSnapshot`].
use super::buckets::{COUNTRY_RELATION_FRIENDLY, COUNTRY_TAG_INDEX};
use super::snapshot::{
    is_land_province, unit_is_army, unit_is_exiled, unit_is_fleet, unit_is_hired, ArmyAccessClass, LiveUnit, ThreatSnapshot, UnitFortZocMeta,
    UNIT_AS_ARMY_SLOT, UNIT_PATH_COUNT,
};
use super::tables::WORKER_CACHE;
use eu4_harmony_core_native::objects::{
    campaign::functions::{PROVINCE_FORT_ZOC as PROVINCE_ENEMY_ZOC_FN, UNIT_HAS_MODIFIER as UNIT_HAS_MODIFIER_FN},
    Country, Leader, Province, Unit,
};

pub(super) const UNIT_HIRED_TAG_FN: usize = 0x1a8b70;
pub(super) const PROVINCE_HAS_HOSTILE_FORT_FN: usize = 0xa103c0;

pub(super) const UNIT_PREV_PROV: usize = 0xf0;
pub(super) const UNIT_RETURN_PROV: usize = 0xf8;
pub(super) const UNIT_LOCKED_EXEMPT: usize = 0x206;
pub(super) const GEOM_ZOC_BYPASS: usize = 0x22a;
pub(super) const PROV_ZOC_FORTS_BEGIN: usize = 0xb8;
pub(super) const PROV_ZOC_FORTS_END: usize = 0xc0;
pub(super) const PROV_HAS_ACTIVE_FORT: usize = 0x2dd8;

const MODIFIER_IGNORE_FORTS: u32 = 0xe0;
const MAX_ROUTE_WALK_STEPS: usize = 4_096;

#[derive(Clone, Copy)]
pub(super) struct ProvRef {
    pub(super) idx: usize,
    pub(super) ptr: usize,
}

#[inline]
pub(super) fn unit_access_class(u: &LiveUnit, m: &eu4_harmony_core_native::memory::Memory) -> ArmyAccessClass {
    *u.access_class.get_or_init(|| unsafe { classify_army_access(m, u.unit_ptr) })
}

#[inline]
fn unit_fort_zoc_meta(u: &LiveUnit, m: &eu4_harmony_core_native::memory::Memory, snap: &ThreatSnapshot) -> Option<UnitFortZocMeta> {
    *u.fort_zoc.get_or_init(|| unsafe { compute_unit_fort_zoc_meta(m, snap, u.unit_ptr) })
}

#[inline]
fn unit_route_walk_summary(
    u: &LiveUnit,
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    mil_tag: u64,
    init_r12: usize,
) -> Option<(usize, usize, usize)> {
    *u.route_walk.get_or_init(|| unsafe { compute_unit_route_walk(m, snap, u.unit_ptr, mil_tag, init_r12) })
}

unsafe fn classify_army_access(m: &eu4_harmony_core_native::memory::Memory, unit: usize) -> ArmyAccessClass {
    if unsafe { unit_is_fleet(unit) }.unwrap_or(true) {
        return ArmyAccessClass::Other;
    }
    if unsafe { *((unit + Unit::ATTACHED_TO) as *const usize) } != 0 {
        return ArmyAccessClass::Other;
    }
    if unsafe { unit_is_hired(unit) }.unwrap_or(true) {
        return ArmyAccessClass::Other;
    }
    let leader = unsafe { *((unit + Unit::LEADER) as *const usize) };
    if leader == 0 {
        return ArmyAccessClass::Other;
    }
    let ltype = unsafe { *((leader + Leader::KIND) as *const i32) };
    if ltype == 2 || ltype == 3 {
        return ArmyAccessClass::Other;
    }
    if unsafe { unit_is_exiled(m, unit) } {
        return ArmyAccessClass::Other;
    }
    let owner_idx = (unsafe { *((unit + Unit::OWNER) as *const u64) } >> 32) as i16;
    let return_prov = unsafe { *((unit + UNIT_RETURN_PROV) as *const usize) };
    let prev_prov = unsafe { *((unit + UNIT_PREV_PROV) as *const usize) };
    let locked_loc = if unsafe { *((unit + UNIT_LOCKED_EXEMPT) as *const u8) } != 0 { unsafe { *((unit + Unit::LOCATION) as *const usize) } } else { 0 };
    ArmyAccessClass::Plain { owner_idx, return_prov, prev_prov, locked_loc }
}

unsafe fn compute_unit_fort_zoc_meta(m: &eu4_harmony_core_native::memory::Memory, snap: &ThreatSnapshot, unit: usize) -> Option<UnitFortZocMeta> {
    let raw_owner = (unsafe { *((unit + Unit::OWNER) as *const u64) } >> 32) as i16;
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
        unsafe { *((unit + Unit::OWNER) as *const u64) }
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
pub(super) fn summarize_route_walk(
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
pub(super) fn resolve_route_r13(first_prov: usize, second_prov: usize, from_prov: usize, init_r13: usize) -> usize {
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
    let head = unsafe { *((unit + Unit::PATH) as *const usize) };
    let tail = unsafe { *((unit + Unit::PATH + 8) as *const usize) };
    let count = unsafe { *((unit + UNIT_PATH_COUNT) as *const i32) };
    let loc = unsafe { *((unit + Unit::LOCATION) as *const usize) };
    let prepend_id = if loc != 0 {
        let vtable = unsafe { *(unit as *const usize) };
        if vtable == 0 {
            return None;
        }
        let locked_fn: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(*((vtable + Unit::LOCKED_IN_MOVE_SLOT) as *const usize)) };
        if unsafe { locked_fn(unit) } != 0 {
            let loc_id = unsafe { *((loc + Province::ID) as *const i32) };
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
            let prov = provinces + (prov_id as usize) * Province::SIZE;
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
    let c_tag_idx = (unsafe { *((country + Country::TAG) as *const u64) } >> 32) as i16;
    if c_tag_idx == mil_tag_idx {
        return Some(true);
    }
    let relations_ptr = unsafe { *((country + Country::RELATIONS) as *const usize) };
    if relations_ptr == 0 {
        return None;
    }
    let friendly = unsafe { *((relations_ptr + COUNTRY_RELATION_FRIENDLY + (mil_tag_idx as usize) * Country::RELATION_SIZE) as *const i16) != 0 };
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
    let c_tag_idx = (unsafe { *((country + Country::TAG) as *const u64) } >> 32) as i16;
    if other_idx == c_tag_idx {
        return Some(false);
    }
    let c_24 = unsafe { *((country + COUNTRY_TAG_INDEX) as *const i16) };
    if snap.is_special(other_idx as i32) || snap.is_special(c_24 as i32) {
        return Some(true);
    }
    let enemies_count = unsafe { *((country + Country::HOSTILE_COUNT) as *const i32) };
    if enemies_count <= 0 {
        return Some(false);
    }
    let enemies_ptr = unsafe { *((country + Country::HOSTILE) as *const usize) };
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

pub(super) unsafe fn eval_fort_zoc_blocked(
    m: &eu4_harmony_core_native::memory::Memory,
    snap: &ThreatSnapshot,
    unit_idx: usize,
    to: ProvRef,
    from: ProvRef,
    check_route_history: u8,
    mut fort_zoc_for: impl FnMut(usize, usize) -> usize,
) -> Option<u8> {
    let (to_idx, to_prov) = (to.idx, to.ptr);
    let (from_idx, from_prov) = (from.idx, from.ptr);
    if !unsafe { is_land_province(to_prov) } || !unsafe { is_land_province(from_prov) } {
        return Some(0);
    }
    let u = &snap.units[unit_idx];
    let UnitFortZocMeta::Active { mil_tag, init_r12, init_r13 } = unit_fort_zoc_meta(u, m, snap)? else {
        return Some(0);
    };

    let (r12, r13) = if check_route_history != 0 {
        let (walked_r12, first, second) = unit_route_walk_summary(u, m, snap, mil_tag, init_r12)?;
        (walked_r12, resolve_route_r13(first, second, from_prov, init_r13))
    } else {
        (init_r12, init_r13)
    };

    let to_geom = unsafe { *((to_prov + Province::GEOMETRY) as *const usize) };
    if to_geom == 0 || (unsafe { *((to_geom + GEOM_ZOC_BYPASS) as *const u8) } & 1) != 0 {
        return Some(0);
    }
    // `to_prov` is already verified non-zero and land above, so equality with
    // `r13` or `r12` implies that target is also non-zero and land.
    if to_prov == r13 || to_prov == r12 {
        return Some(0);
    }

    let mil_tag_idx = (mil_tag >> 32) as i16;
    let to_owner = (unsafe { *((to_prov + Province::OWNER) as *const u64) } >> 32) as i16;
    let to_ctrl = (unsafe { *((to_prov + Province::CONTROLLER) as *const u64) } >> 32) as i16;

    let to_has_fort_or_zoc = fort_zoc_for(to_idx, to_prov) != 0 || {
        let fort_level = if unsafe { *((to_prov + Province::MOTHBALL) as *const u8) } == Province::MOTHBALLED {
            unsafe { *((to_prov + Province::FORT_LEVEL_MOTHBALLED) as *const i32) }
        } else {
            unsafe { *((to_prov + Province::FORT_LEVEL) as *const i32) }
        };
        fort_level > 0
    };
    if to_has_fort_or_zoc && unsafe { is_friendly_or_same(snap, to_owner, mil_tag_idx) }? && to_owner == to_ctrl {
        return Some(0);
    }

    let from_owner = (unsafe { *((from_prov + Province::OWNER) as *const u64) } >> 32) as i16;
    let from_ctrl = (unsafe { *((from_prov + Province::CONTROLLER) as *const u64) } >> 32) as i16;
    if fort_zoc_for(from_idx, from_prov) != 0 && unsafe { is_friendly_or_same(snap, from_owner, mil_tag_idx) }? && from_owner == from_ctrl {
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
