//! Shared in-process campaign queries, world-epoch invalidation, and diplomatic
//! identity-layout caching used across monthly and AI speed-ups.
//!
//! Sibling to [`super::modifier_set`]: keeps one verified implementation of:
//! - [`FastHash`] / [`FastMap`] for hot per-thread integer/pointer tables;
//! - [`WorldEpoch`] for monotonic `(world_gen, world_ptr)` cache invalidation;
//! - [`verify_or_cache_identity_relations`] so `relation-monthly-fast` and
//!   `trade-node-presence` verify each country's 99 KB relation array at most
//!   once per world reset instead of twice;
//! - [`tag_idx`] / [`tag_valid`], [`subject_relation_type`],
//!   [`province_has_core`], [`read_hist_vec_sig`], [`read_hist_tree_sig`], and
//!   [`modifier_transforms_absent`].
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::campaign::{
    country::{RELATIONS as COUNTRY_RELATIONS, RELATION_OTHER as COUNTRY_RELATION_OTHER, RELATION_SIZE as COUNTRY_RELATION_SIZE},
    country_diplomacy::{SUBJECTS as DIPLO_SUBJECTS, SUBJECT_COUNT as DIPLO_SUBJECT_COUNT},
    modifier_type::{SIZE as MODIFIER_TYPE_SIZE, TYPES as MODIFIER_TYPES},
    province::{CORES as PROVINCE_CORES, HISTORY_ENTRY_DATE, HISTORY_ENTRY_TAG},
    tag,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

pub(crate) const SUBJECT_TYPE_OBJ: usize = 0x40;
pub(crate) const MODIFIER_TRANSFORM_OFFSET: usize = 0x40;
pub(crate) const HIST_NODE_CHILD_HEAD: usize = 0x20;
const HIST_NODE_CHILD_TAIL: usize = 0x28;
const HIST_NODE_CHILD_COUNT: usize = 0x30;

/// Fast non-cryptographic hasher for internal integer and pointer cache keys.
#[derive(Default)]
pub(crate) struct FastHash(u64);

impl Hasher for FastHash {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i as u32)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_i16(&mut self, i: i16) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i as u16)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

pub(crate) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHash>>;

/// Monotonic campaign cache epoch keyed by `(world_generation, world_ptr)`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct WorldEpoch {
    world_gen: u64,
    world_ptr: usize,
}

impl WorldEpoch {
    #[inline]
    pub(crate) const fn new(world_gen: u64, world_ptr: usize) -> Self {
        Self { world_gen, world_ptr }
    }

    /// Updates the epoch and returns `true` when the world changed (caller
    /// must clear its cached entries).
    #[inline]
    pub(crate) fn sync(&mut self, world_gen: u64, world_ptr: usize) -> bool {
        if self.world_gen != world_gen || self.world_ptr != world_ptr {
            self.world_gen = world_gen;
            self.world_ptr = world_ptr;
            true
        } else {
            false
        }
    }
}

#[inline]
pub(crate) fn tag_idx(t: u64) -> i16 {
    (t >> tag::INDEX) as i16
}

#[inline]
pub(crate) fn tag_valid(t: u64) -> bool {
    ((t >> tag::VALID) as u8) != 0
}

#[derive(Default)]
struct RelationIdentityCache {
    epoch: WorldEpoch,
    verified: FastMap<usize, (usize, usize)>,
}

impl RelationIdentityCache {
    #[inline]
    unsafe fn verify_or_cache(
        &mut self,
        epoch: WorldEpoch,
        diplo: usize,
        rel_begin: usize,
        count: usize,
        checked: bool,
        on_checked: impl FnOnce(bool),
    ) -> bool {
        if self.epoch.sync(epoch.world_gen, epoch.world_ptr) {
            self.verified.clear();
        }
        let layout = (rel_begin, count);
        if self.verified.get(&diplo).copied() == Some(layout) {
            if checked {
                let still_ok = unsafe { verify_identity_relations(diplo, rel_begin, count) };
                if !still_ok {
                    self.verified.remove(&diplo);
                }
                on_checked(still_ok);
                return still_ok;
            }
            return true;
        }
        if unsafe { verify_identity_relations(diplo, rel_begin, count) } {
            self.verified.insert(diplo, layout);
            true
        } else {
            self.verified.remove(&diplo);
            false
        }
    }
}

thread_local! {
    static RELATION_IDENTITY: RefCell<RelationIdentityCache> = RefCell::new(RelationIdentityCache::default());
}

/// Checks whether every slot `i` in `rel_begin..rel_begin + count * 0x48`
/// points back to `diplo` and carries target tag index `i`.
#[inline]
pub(crate) unsafe fn verify_identity_relations(diplo: usize, rel_begin: usize, count: usize) -> bool {
    if count > (i16::MAX as usize) + 1 {
        return false;
    }
    for i in 0..count {
        let slot = rel_begin + i * COUNTRY_RELATION_SIZE;
        if unsafe { *(slot as *const usize) } != diplo {
            return false;
        }
        if tag_idx(unsafe { *((slot + COUNTRY_RELATION_OTHER) as *const u64) }) != i as i16 {
            return false;
        }
    }
    true
}

/// Shared per-thread verification cache for `(world_gen, world_ptr, diplo)`
/// identity relation arrays, reused by both `relation-monthly-fast` and
/// `trade-node-presence`.
#[inline]
pub(crate) unsafe fn verify_or_cache_identity_relations(
    epoch: WorldEpoch,
    diplo: usize,
    rel_begin: usize,
    count: usize,
    checked: bool,
    on_checked: impl FnOnce(bool),
) -> bool {
    RELATION_IDENTITY.with(|cell| unsafe { cell.borrow_mut().verify_or_cache(epoch, diplo, rel_begin, count, checked, on_checked) })
}

/// Resolves the `CSubjectType*` (`obj + 0x40`) for `country`'s diplomatic
/// relation slot `rel_idx` (`country + 0x1510 -> diplo_obj -> DIPLO_SUBJECTS`),
/// returning `None` if `country` has no subject relation with that slot.
#[inline]
pub(crate) unsafe fn subject_relation_type(country: usize, rel_idx: usize) -> Option<usize> {
    let rel_begin = unsafe { *((country + COUNTRY_RELATIONS) as *const usize) };
    let rel_end = unsafe { *((country + COUNTRY_RELATIONS + 8) as *const usize) };
    let rel_count = rel_end.saturating_sub(rel_begin) / COUNTRY_RELATION_SIZE;
    if rel_begin == 0 || rel_idx >= rel_count {
        return None;
    }
    let rel = rel_begin + rel_idx * COUNTRY_RELATION_SIZE;
    let diplo_obj = unsafe { *(rel as *const usize) };
    if diplo_obj == 0 {
        return None;
    }
    let target_kind = tag_idx(unsafe { *((rel + COUNTRY_RELATION_OTHER) as *const u64) }) as i32;
    let pairs_ptr = unsafe { *((diplo_obj + DIPLO_SUBJECTS) as *const *const i32) };
    let pairs_count = unsafe { *((diplo_obj + DIPLO_SUBJECT_COUNT) as *const i32) };
    if pairs_ptr.is_null() || pairs_count <= 0 {
        return None;
    }
    for i in 0..(pairs_count as usize) {
        let entry = unsafe { pairs_ptr.add(i * 4) };
        if unsafe { *entry } == target_kind {
            let obj = unsafe { *((entry as usize + 8) as *const usize) };
            if obj == 0 {
                return None;
            }
            let stype = unsafe { *((obj + SUBJECT_TYPE_OBJ) as *const usize) };
            return (stype != 0).then_some(stype);
        }
    }
    None
}

/// Checks whether `prov`'s core vector (`prov + 0x490..+0x498`) contains
/// `country_idx`, guarding against null or empty ranges.
#[inline]
pub(crate) unsafe fn province_has_core(prov: usize, country_idx: i16) -> bool {
    let mut cur = unsafe { *((prov + PROVINCE_CORES) as *const *const u64) };
    let end = unsafe { *((prov + PROVINCE_CORES + 8) as *const *const u64) };
    if cur.is_null() {
        return false;
    }
    while cur < end {
        if tag_idx(unsafe { *cur }) == country_idx {
            return true;
        }
        cur = unsafe { cur.add(1) };
    }
    false
}

/// Tail fingerprint of a `std::vector<CHistoryEntry*>` (`owner_hist` / `core_hist`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct HistVecSig {
    pub(crate) begin: usize,
    pub(crate) end: usize,
    pub(crate) last_ptr: usize,
    pub(crate) last_date: i32,
    pub(crate) last_tag: u64,
}

#[inline]
pub(crate) unsafe fn read_hist_vec_sig(begin_addr: usize, end_addr: usize) -> HistVecSig {
    let begin = unsafe { *(begin_addr as *const usize) };
    let end = unsafe { *(end_addr as *const usize) };
    if begin != 0 && end.saturating_sub(begin) >= 8 {
        let last_ptr = unsafe { *((end - 8) as *const usize) };
        let (last_date, last_tag) = if last_ptr != 0 {
            (unsafe { *((last_ptr + HISTORY_ENTRY_DATE) as *const i32) }, unsafe { *((last_ptr + HISTORY_ENTRY_TAG) as *const u64) })
        } else {
            (0, 0)
        };
        HistVecSig { begin, end, last_ptr, last_date, last_tag }
    } else {
        HistVecSig { begin, end, last_ptr: 0, last_date: 0, last_tag: 0 }
    }
}

/// Head/tail/count fingerprint of an embedded `CHistory` child list and its
/// tail node's child list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct HistTreeSig {
    pub(crate) head: usize,
    pub(crate) tail: usize,
    pub(crate) count: u32,
    pub(crate) tail_child_head: usize,
    pub(crate) tail_child_tail: usize,
    pub(crate) tail_child_count: u32,
}

/// Reads the `CHistory` list signature given the address of its `head` field
/// (`tail` at `+8`, `count` at `+0x10`; tail node children at `+0x20/+0x28/+0x30`).
#[inline]
pub(crate) unsafe fn read_hist_tree_sig(list_head_addr: usize) -> HistTreeSig {
    let head = unsafe { *(list_head_addr as *const usize) };
    let tail = unsafe { *((list_head_addr + 8) as *const usize) };
    let count = unsafe { *((list_head_addr + 0x10) as *const u32) };
    let (tail_child_head, tail_child_tail, tail_child_count) = if tail != 0 {
        let node = unsafe { *(tail as *const usize) };
        if node != 0 {
            (unsafe { *((node + HIST_NODE_CHILD_HEAD) as *const usize) }, unsafe { *((node + HIST_NODE_CHILD_TAIL) as *const usize) }, unsafe {
                *((node + HIST_NODE_CHILD_COUNT) as *const u32)
            })
        } else {
            (0, 0, 0)
        }
    } else {
        (0, 0, 0)
    };
    HistTreeSig { head, tail, count, tail_child_head, tail_child_tail, tail_child_count }
}

/// Returns `true` when none of the given modifier IDs in `MODIFIER_TYPES`
/// carries a custom transform callback (`+0x40 == 0`).
#[inline]
pub(crate) unsafe fn modifier_transforms_absent(m: &Memory, ids: &[i32]) -> bool {
    let base = unsafe { *(m.at(MODIFIER_TYPES) as *const usize) };
    if base == 0 {
        return false;
    }
    for &id in ids {
        if id < 0 {
            return false;
        }
        let transform = unsafe { *((base + (id as usize) * MODIFIER_TYPE_SIZE + MODIFIER_TRANSFORM_OFFSET) as *const usize) };
        if transform != 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::test_image::Object;

    fn make_tag(idx: i16, valid: bool) -> u64 {
        let idx_bits = (idx as u16 as u64) << tag::INDEX;
        let valid_bit = u64::from(valid) << tag::VALID;
        idx_bits | valid_bit
    }

    #[test]
    fn relation_identity_cache_verifies_caches_and_invalidates_on_epoch_change() {
        let diplo = 0x5000usize;
        let rels = Object::new(3 * COUNTRY_RELATION_SIZE);
        for i in 0..3usize {
            let slot = i * COUNTRY_RELATION_SIZE;
            rels.set(slot, &diplo.to_le_bytes());
            rels.set(slot + COUNTRY_RELATION_OTHER, &make_tag(i as i16, true).to_le_bytes());
        }

        let mut cache = RelationIdentityCache::default();
        assert!(unsafe { cache.verify_or_cache(WorldEpoch::new(1, 0x100), diplo, rels.at(), 3, false, |_| unreachable!()) });

        // Corrupting a slot while cached stays cached in non-checked mode, is
        // caught in checked mode, and is re-scanned after epoch change.
        rels.set(COUNTRY_RELATION_SIZE + COUNTRY_RELATION_OTHER, &make_tag(9, true).to_le_bytes());
        assert!(unsafe { cache.verify_or_cache(WorldEpoch::new(1, 0x100), diplo, rels.at(), 3, false, |_| unreachable!()) });

        let mut checked_result = None;
        assert!(!unsafe { cache.verify_or_cache(WorldEpoch::new(1, 0x100), diplo, rels.at(), 3, true, |ok| checked_result = Some(ok)) });
        assert_eq!(checked_result, Some(false));

        assert!(!unsafe { cache.verify_or_cache(WorldEpoch::new(2, 0x100), diplo, rels.at(), 3, false, |_| unreachable!()) });
    }

    #[test]
    fn subject_relation_type_and_province_has_core_read_native_layouts_safely() {
        let stype = Object::new(0x140).u8(0x11f, 1);
        let subj_obj = Object::new(0x50).u64(SUBJECT_TYPE_OBJ, stype.at() as u64);
        // 16-byte pair entry: [i32 target_kind=2, pad, usize subj_obj]
        let pairs = Object::new(16).i32(0, 2).u64(8, subj_obj.at() as u64);
        let diplo = Object::new(DIPLO_SUBJECT_COUNT + 8).u64(DIPLO_SUBJECTS, pairs.at() as u64).i32(DIPLO_SUBJECT_COUNT, 1);

        let rels = Object::new(3 * COUNTRY_RELATION_SIZE);
        let slot2 = 2 * COUNTRY_RELATION_SIZE;
        rels.set(slot2, &(diplo.at() as u64).to_le_bytes());
        rels.set(slot2 + COUNTRY_RELATION_OTHER, &make_tag(2, true).to_le_bytes());

        let country = Object::new(COUNTRY_RELATIONS + 16)
            .u64(COUNTRY_RELATIONS, rels.at() as u64)
            .u64(COUNTRY_RELATIONS + 8, (rels.at() + 3 * COUNTRY_RELATION_SIZE) as u64);

        assert_eq!(unsafe { subject_relation_type(country.at(), 2) }, Some(stype.at()));
        assert_eq!(unsafe { subject_relation_type(country.at(), 1) }, None);
        assert_eq!(unsafe { subject_relation_type(country.at(), 99) }, None);

        // Null core pointer returns false safely; populated core vector matches exact index.
        let empty_prov = Object::new(PROVINCE_CORES + 16);
        assert!(!unsafe { province_has_core(empty_prov.at(), 0) });

        let prov = Object::new(PROVINCE_CORES + 16).vector(PROVINCE_CORES, &[make_tag(4, true), make_tag(7, true)]);
        assert!(unsafe { province_has_core(prov.at(), 7) });
        assert!(!unsafe { province_has_core(prov.at(), 5) });
    }

    #[test]
    fn history_signatures_capture_vec_tail_and_tree_tail_children() {
        let entry = Object::new(HISTORY_ENTRY_TAG + 8).i32(HISTORY_ENTRY_DATE, 12345).u64(HISTORY_ENTRY_TAG, make_tag(3, true));
        let holder = Object::new(0x20).vector(0, &[entry.at() as u64]);
        let vec_sig = unsafe { read_hist_vec_sig(holder.at(), holder.at() + 8) };
        assert_eq!(vec_sig.last_ptr, entry.at());
        assert_eq!(vec_sig.last_date, 12345);
        assert_eq!(tag_idx(vec_sig.last_tag), 3);

        let tail_node = Object::new(0x40).u64(HIST_NODE_CHILD_HEAD, 0xaa).u64(HIST_NODE_CHILD_TAIL, 0xbb).u32(HIST_NODE_CHILD_COUNT, 4);
        let tail_slot = Object::new(8).u64(0, tail_node.at() as u64);
        let tree = Object::new(0x20).u64(0, 0x11).u64(8, tail_slot.at() as u64).u32(0x10, 2);
        let tree_sig = unsafe { read_hist_tree_sig(tree.at()) };
        assert_eq!(tree_sig, HistTreeSig { head: 0x11, tail: tail_slot.at(), count: 2, tail_child_head: 0xaa, tail_child_tail: 0xbb, tail_child_count: 4 });
    }
}
