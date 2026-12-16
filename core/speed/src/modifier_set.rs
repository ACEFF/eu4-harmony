//! Shared `CModifier` set decoding, fingerprinting, and set-merge algebra for
//! speed-ups (`modifier_sums`, `regiment_upkeep`, `daily_strength`).
//!
//! A `CModifier` keeps its values either indexed by modifier (`+0x10 != 0`, for
//! built-in modifiers below `0x286`) or as a packed array of 8-byte
//! `(modifier: i32, value: i32)` pairs (`+0x58`, capacity `+0x60`, count
//! `+0x64`). Keeping every `by_modifier` slot-indirection check, bounds guard,
//! `FastIndex` lookup, and filtered/complement merge in this module ensures all
//! callers share one invariant and can be tested in-process through
//! [`ModifierStorage`].
use eu4_harmony_core_native::game_heap;
use eu4_harmony_core_native::objects::ModifierSet;
use std::cell::RefCell;

/// `std::vector<CModifier*>::_Emplace_reallocate(vec, end, &added)` for `set + 0x38`.
pub const ADDED_VEC_PUSH: usize = game_heap::PTR_VEC_EMPLACE_REALLOC.rva();

pub const ADDED_VEC: usize = 0x38;
pub const ADDED_END: usize = 0x40;
pub const ADDED_CAP: usize = 0x48;
pub const PAIRS_OWNER: usize = 0x50;
pub const CAP: usize = 0x60;

/// Sentinel stored in empty slots of a by-modifier set, skipped during merges.
pub const EMPTY_MODIFIER: i32 = ModifierSet::NONE;
/// Number of built-in modifier indices (`0..0x287`).
const BUILTIN_MODIFIERS: usize = (EMPTY_MODIFIER as usize) + 1;
/// Minimum destination pair count and incoming count before indexing pays off.
const PAIRS_FOR_INDEX: usize = 16;
const ADDED_FOR_INDEX: usize = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub modifier: i32,
    pub value: i32,
}

type VecPush = unsafe extern "C" fn(usize, usize, *const usize);
type FreePairs = unsafe extern "C" fn(usize);

/// Read-only view of a `CModifier` set's pair storage.
#[derive(Clone, Copy)]
pub struct ModifierSetView {
    source_id: usize,
    by_modifier_raw: u8,
    pairs: *const Pair,
    count: usize,
}

impl ModifierSetView {
    /// Reads a `CModifier` header from game memory.
    ///
    /// # Safety
    /// `addr` must point to a readable `CModifier` object whose pair buffer
    /// remains valid for the duration of the view's use.
    #[inline]
    pub unsafe fn from_native(addr: usize) -> Self {
        let by_modifier_raw = unsafe { *((addr + ModifierSet::BY_MODIFIER) as *const u8) };
        let count = unsafe { *((addr + ModifierSet::COUNT) as *const i32) }.max(0) as usize;
        let pairs = unsafe { *((addr + ModifierSet::PAIRS) as *const *const Pair) };
        Self { source_id: addr, by_modifier_raw, pairs, count }
    }

    #[inline]
    pub fn by_modifier(&self) -> bool {
        self.by_modifier_raw != 0
    }

    #[inline]
    pub fn count(&self) -> usize {
        self.count
    }

    #[inline]
    pub fn has_pairs(&self) -> bool {
        !self.pairs.is_null()
    }

    /// Reads the `(modifier_id, value)` pair at `index`.
    ///
    /// # Safety
    /// `self.has_pairs()` must be true and `index < self.count()`.
    #[inline]
    pub unsafe fn pair(&self, index: usize) -> (i32, i32) {
        let p = unsafe { *self.pairs.add(index) };
        (p.modifier, p.value)
    }

    /// Mixes the set's mode flag, count, and raw 64-bit pair words into `hash`,
    /// unrolling 4 independent lanes to break the serial multiply chain on large
    /// `by_modifier` tables.
    ///
    /// # Safety
    /// If `self.count > 0` and `!self.pairs.is_null()`, `self.pairs` must point
    /// to at least `self.count` readable `Pair` values.
    #[inline]
    pub unsafe fn fingerprint_into(&self, mut hash: u64, mix: impl Fn(u64, u64) -> u64) -> u64 {
        #[inline]
        fn pair_word(pair: Pair) -> u64 {
            (pair.modifier as u32 as u64) | ((pair.value as u32 as u64) << 32)
        }

        hash = mix(hash, ((self.by_modifier_raw as u64) << 32) | (self.count as u64));
        if !self.pairs.is_null() && self.count > 0 {
            let mut i = 0;
            if self.count >= 4 {
                let mut h0 = 0x9e37_79b9_7f4a_7c15u64;
                let mut h1 = 0xbf58_476d_1ce4_e5b9u64;
                let mut h2 = 0x94d0_49bb_1331_11ebu64;
                let mut h3 = 0x517c_c1b7_2722_0a95u64;
                while i + 4 <= self.count {
                    let p = unsafe { self.pairs.add(i) };
                    h0 = mix(h0, pair_word(unsafe { *p }));
                    h1 = mix(h1, pair_word(unsafe { *p.add(1) }));
                    h2 = mix(h2, pair_word(unsafe { *p.add(2) }));
                    h3 = mix(h3, pair_word(unsafe { *p.add(3) }));
                    i += 4;
                }
                hash = mix(hash, h0);
                hash = mix(hash, h1);
                hash = mix(hash, h2);
                hash = mix(hash, h3);
            }
            while i < self.count {
                hash = mix(hash, pair_word(unsafe { *self.pairs.add(i) }));
                i += 1;
            }
        }
        hash
    }
}

/// Source of a merge operation: either another set or the destination itself.
#[derive(Clone, Copy)]
pub enum MergeSource {
    Aliased,
    Other(ModifierSetView),
}

/// Storage seam for mutating a `CModifier` set: production game memory in
/// [`LiveModifierSet`], in-memory vectors in unit tests.
pub trait ModifierStorage {
    fn source_id(&self) -> usize;
    fn by_modifier(&self) -> bool;
    fn pairs_ptr(&self) -> *const Pair;
    fn pairs_mut_ptr(&mut self) -> *mut Pair;
    fn count(&self) -> usize;
    fn cap(&self) -> i32;
    fn grow_pairs(&mut self, needed: i32);
    fn push_within_cap(&mut self, pair: Pair) -> usize;
    fn push_added_source(&mut self, added: usize);

    #[inline]
    fn append_pair(&mut self, modifier: i32, value: i32) -> usize {
        let needed = (self.count() as i32).wrapping_add(1);
        if needed > self.cap() {
            self.grow_pairs(needed);
        }
        self.push_within_cap(Pair { modifier, value })
    }
}

/// Production adapter mutating a live in-game `CModifier` through the game's
/// allocator (`game_heap::NEW`), vtable pair release (`+0x50`), and source
/// vector (`+0x38`).
pub struct LiveModifierSet {
    addr: usize,
    by_modifier: bool,
    pairs: *mut Pair,
    count: usize,
    cap: i32,
}

impl LiveModifierSet {
    /// Opens a live game `CModifier` for mutation.
    ///
    /// # Safety
    /// `addr` must point to a valid, exclusively-accessible `CModifier` object.
    #[inline]
    pub unsafe fn from_native(addr: usize) -> Self {
        let by_modifier = unsafe { *((addr + ModifierSet::BY_MODIFIER) as *const u8) } != 0;
        let pairs = unsafe { *((addr + ModifierSet::PAIRS) as *const *mut Pair) };
        let count = unsafe { *((addr + ModifierSet::COUNT) as *const i32) }.max(0) as usize;
        let cap = unsafe { *((addr + CAP) as *const i32) };
        Self { addr, by_modifier, pairs, count, cap }
    }
}

impl ModifierStorage for LiveModifierSet {
    #[inline]
    fn source_id(&self) -> usize {
        self.addr
    }

    #[inline]
    fn by_modifier(&self) -> bool {
        self.by_modifier
    }

    #[inline]
    fn pairs_ptr(&self) -> *const Pair {
        self.pairs.cast_const()
    }

    #[inline]
    fn pairs_mut_ptr(&mut self) -> *mut Pair {
        self.pairs
    }

    #[inline]
    fn count(&self) -> usize {
        self.count
    }

    #[inline]
    fn cap(&self) -> i32 {
        self.cap
    }

    /// Grows the pair array using the game's allocator (`0x1a332d4`) and
    /// releases the old storage through `(set + 0x50)`'s vtable slot `+0x10`,
    /// matching `0x8ea504..0x8ea57c` identically.
    #[cold]
    #[inline(never)]
    fn grow_pairs(&mut self, needed: i32) {
        let cap = unsafe { *((self.addr + CAP) as *const i32) };
        let mut new_cap = cap.wrapping_mul(2);
        if new_cap < needed {
            new_cap = needed;
        }
        let bytes = (new_cap as u32 as usize).saturating_mul(std::mem::size_of::<Pair>());
        let m = eu4_harmony_core_native::hooked_memory();
        let op_new: unsafe extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(m.at(game_heap::NEW.rva())) };
        let new_ptr = unsafe { op_new(bytes) } as *mut Pair;
        let count = unsafe { *((self.addr + ModifierSet::COUNT) as *const i32) };
        if count > 0 {
            let old_ptr = unsafe { *((self.addr + ModifierSet::PAIRS) as *const *const Pair) };
            unsafe { std::ptr::copy_nonoverlapping(old_ptr, new_ptr, count as usize) };
        }
        let owner = self.addr + PAIRS_OWNER;
        let vtable = unsafe { *(owner as *const usize) };
        let free_fn: FreePairs = unsafe { std::mem::transmute(*((vtable + 0x10) as *const usize)) };
        unsafe { free_fn(owner) };
        unsafe {
            *((self.addr + ModifierSet::PAIRS) as *mut usize) = new_ptr as usize;
            *((self.addr + CAP) as *mut i32) = new_cap;
        }
        self.pairs = new_ptr;
        self.cap = new_cap;
    }

    #[inline]
    fn push_within_cap(&mut self, pair: Pair) -> usize {
        let place = self.count;
        let next = (place as i32).wrapping_add(1);
        unsafe {
            *self.pairs.add(place) = pair;
            *((self.addr + ModifierSet::COUNT) as *mut i32) = next;
        }
        self.count = place + 1;
        place
    }

    #[inline]
    fn push_added_source(&mut self, added: usize) {
        let end = unsafe { *((self.addr + ADDED_END) as *const usize) };
        let cap = unsafe { *((self.addr + ADDED_CAP) as *const usize) };
        if end != cap {
            unsafe {
                *(end as *mut usize) = added;
                *((self.addr + ADDED_END) as *mut usize) = end + 8;
            }
        } else {
            let m = eu4_harmony_core_native::hooked_memory();
            let push: VecPush = unsafe { std::mem::transmute(m.at(ADDED_VEC_PUSH)) };
            unsafe { push(self.addr + ADDED_VEC, end, &added) };
        }
    }
}

/// Linear search matching the game's loop: first pair holding `modifier`.
#[inline]
unsafe fn linear_search(pairs: *const Pair, count: usize, modifier: i32) -> Option<usize> {
    if pairs.is_null() {
        return None;
    }
    let mut i = 0;
    while i < count {
        if unsafe { (*pairs.add(i)).modifier } == modifier {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Resolves a slot's effective value inside a `by_modifier` source array,
/// following in-bounds slot indirection when `entry.modifier != idx`.
#[inline]
unsafe fn resolve_by_modifier_value(added_pairs: *const Pair, added_count: usize, idx: usize, entry: Pair) -> i32 {
    let modifier = entry.modifier;
    if modifier == idx as i32 {
        entry.value
    } else if (modifier as usize) < (EMPTY_MODIFIER as usize).min(added_count) {
        unsafe { (*added_pairs.offset(modifier as isize)).value }
    } else {
        entry.value
    }
}

/// Adds `val` for `modifier` into a pair-mode destination (or the overflow tail
/// of a `by_modifier` destination) via linear search and append.
#[inline]
unsafe fn add_to_pairs_linear<S: ModifierStorage>(set: &mut S, modifier: i32, val: i32) {
    if let Some(place) = unsafe { linear_search(set.pairs_ptr(), set.count(), modifier) } {
        let dst = unsafe { &mut (*set.pairs_mut_ptr().add(place)).value };
        *dst = dst.wrapping_add(val);
    } else {
        set.append_pair(modifier, val);
    }
}

/// Adds `val` for `modifier` into a `by_modifier` destination, bounds-checking
/// direct slot indexing against `set.count()` and falling back to linear
/// search/append for out-of-range IDs.
#[inline]
unsafe fn add_to_by_modifier_slot<S: ModifierStorage>(set: &mut S, modifier: i32, val: i32) {
    let limit = (EMPTY_MODIFIER as usize).min(set.count());
    if (modifier as usize) < limit && !set.pairs_ptr().is_null() {
        let slot = unsafe { &mut *set.pairs_mut_ptr().offset(modifier as isize) };
        slot.modifier = modifier;
        slot.value = slot.value.wrapping_add(val);
    } else {
        unsafe { add_to_pairs_linear(set, modifier, val) };
    }
}

/// Fast per-thread index for pair-mode modifier sets: O(1) direct-mapped
/// stamped array for built-in modifiers (`0..0x287`), plus a small
/// open-addressing fallback table for any modifier outside that range.
struct FastIndex {
    /// `(stamp, place)` for `0 <= modifier < BUILTIN_MODIFIERS`.
    direct: Box<[(u32, u32); BUILTIN_MODIFIERS]>,
    /// `(stamp, modifier, place)` for modifiers outside `0..BUILTIN_MODIFIERS`.
    overflow: Vec<(u32, i32, u32)>,
    overflow_used: usize,
    stamp: u32,
}

impl Default for FastIndex {
    fn default() -> Self {
        Self { direct: Box::new([(0, 0); BUILTIN_MODIFIERS]), overflow: Vec::new(), overflow_used: 0, stamp: 0 }
    }
}

impl FastIndex {
    #[inline]
    fn clear(&mut self) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.direct.fill((0, 0));
            for slot in &mut self.overflow {
                slot.0 = 0;
            }
            self.stamp = 1;
        }
        self.overflow_used = 0;
    }

    #[inline]
    fn overflow_slot(len: usize, modifier: i32) -> usize {
        (modifier as u32).wrapping_mul(0x9e37_79b9) as usize & (len - 1)
    }

    fn grow_overflow(&mut self, min_entries: usize) {
        let wanted = (min_entries * 2).next_power_of_two().max(32);
        let old = std::mem::replace(&mut self.overflow, vec![(0, 0, 0); wanted]);
        let stamp = self.stamp;
        for (s, modifier, place) in old {
            if s != stamp {
                continue;
            }
            let mut at = Self::overflow_slot(wanted, modifier);
            while self.overflow[at].0 == stamp {
                at = (at + 1) & (wanted - 1);
            }
            self.overflow[at] = (stamp, modifier, place);
        }
    }

    #[inline]
    fn insert_if_absent(&mut self, modifier: i32, place: usize) {
        let stamp = self.stamp;
        if (0..BUILTIN_MODIFIERS as i32).contains(&modifier) {
            let slot = &mut self.direct[modifier as usize];
            if slot.0 != stamp {
                *slot = (stamp, place as u32);
            }
            return;
        }
        if (self.overflow_used + 1) * 2 > self.overflow.len() {
            self.grow_overflow(self.overflow_used + 1);
        }
        let len = self.overflow.len();
        let mut at = Self::overflow_slot(len, modifier);
        loop {
            let (s, held, _) = self.overflow[at];
            if s != stamp {
                self.overflow[at] = (stamp, modifier, place as u32);
                self.overflow_used += 1;
                return;
            }
            if held == modifier {
                return;
            }
            at = (at + 1) & (len - 1);
        }
    }

    #[inline]
    fn populate(&mut self, pairs: *const Pair, count: usize) {
        self.clear();
        if pairs.is_null() {
            return;
        }
        let mut i = 0;
        while i < count {
            let modifier = unsafe { (*pairs.add(i)).modifier };
            self.insert_if_absent(modifier, i);
            i += 1;
        }
    }

    #[inline]
    fn get(&self, modifier: i32) -> Option<usize> {
        let stamp = self.stamp;
        if (0..BUILTIN_MODIFIERS as i32).contains(&modifier) {
            let (s, place) = self.direct[modifier as usize];
            return (s == stamp).then_some(place as usize);
        }
        if self.overflow_used == 0 {
            return None;
        }
        let len = self.overflow.len();
        let mut at = Self::overflow_slot(len, modifier);
        loop {
            let (s, held, place) = self.overflow[at];
            if s != stamp {
                return None;
            }
            if held == modifier {
                return Some(place as usize);
            }
            at = (at + 1) & (len - 1);
        }
    }
}

thread_local! {
    static INDEX: RefCell<FastIndex> = RefCell::new(FastIndex::default());
}

/// Returns a 4-bit mask where bit `k` is set iff `(pairs + k)->modifier != EMPTY_MODIFIER`.
///
/// Uses SSE2 (baseline on x86_64) to pack all four `i32` modifier IDs out of
/// two 16-byte loads (`[m0, v0, m1, v1]` and `[m2, v2, m3, v3]`), compare
/// against `EMPTY_MODIFIER`, and turn non-empty lanes into a bitmask so empty
/// runs skip 4-8 slots per step without inspecting individual values.
#[inline]
unsafe fn non_empty_mask_4(pairs: *const Pair) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_mm_castps_si128, _mm_castsi128_ps, _mm_cmpeq_epi32, _mm_loadu_si128, _mm_movemask_ps, _mm_set1_epi32, _mm_shuffle_ps};
        let v0 = unsafe { _mm_loadu_si128(pairs.cast()) };
        let v1 = unsafe { _mm_loadu_si128(pairs.add(2).cast()) };
        // Shuffle lanes (0, 2) from v0 and (0, 2) from v1 => [m0, m1, m2, m3].
        let mods = _mm_castps_si128(_mm_shuffle_ps(_mm_castsi128_ps(v0), _mm_castsi128_ps(v1), 0x88));
        let empty = _mm_set1_epi32(EMPTY_MODIFIER);
        let eq = _mm_cmpeq_epi32(mods, empty);
        let eq_mask = _mm_movemask_ps(_mm_castsi128_ps(eq)) as u32;
        (!eq_mask) & 0x0f
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let mut mask = 0u32;
        for k in 0..4 {
            if unsafe { (*pairs.add(k)).modifier } != EMPTY_MODIFIER {
                mask |= 1u32 << k;
            }
        }
        mask
    }
}

/// Returns an 8-bit mask (one full 64-byte cache line of 8 `Pair`s) where bit
/// `k` is set iff `(pairs + k)->modifier != EMPTY_MODIFIER`.
#[inline]
unsafe fn non_empty_mask_8(pairs: *const Pair) -> u32 {
    unsafe { non_empty_mask_4(pairs) | (non_empty_mask_4(pairs.add(4)) << 4) }
}

/// Fast path for merging a non-aliased `by_modifier` source into a `by_modifier`
/// destination (`0x286` slots, ~85-90% empty): hoists `subtract` and skips
/// empty slots a cache line (8 pairs) at a time using SSE2 bitmasks.
#[inline]
unsafe fn merge_by_modifier_into_by_modifier<const SUBTRACT: bool, S: ModifierStorage>(set: &mut S, added_pairs: *const Pair, added_count: usize) {
    let mut i = 0;
    while i + 8 <= added_count {
        let mut mask = unsafe { non_empty_mask_8(added_pairs.add(i)) };
        while mask != 0 {
            let k = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let idx = i + k;
            let entry = unsafe { *added_pairs.add(idx) };
            let modifier = entry.modifier;
            let raw = unsafe { resolve_by_modifier_value(added_pairs, added_count, idx, entry) };
            let val = if SUBTRACT { raw.wrapping_neg() } else { raw };
            unsafe { add_to_by_modifier_slot(set, modifier, val) };
        }
        i += 8;
    }
    while i < added_count {
        let entry = unsafe { *added_pairs.add(i) };
        let modifier = entry.modifier;
        if modifier != EMPTY_MODIFIER {
            let raw = unsafe { resolve_by_modifier_value(added_pairs, added_count, i, entry) };
            let val = if SUBTRACT { raw.wrapping_neg() } else { raw };
            unsafe { add_to_by_modifier_slot(set, modifier, val) };
        }
        i += 1;
    }
}

/// Fast path for merging a non-aliased pair-mode source into a `by_modifier`
/// destination with `subtract` hoisted out of the loop.
#[inline]
unsafe fn merge_pairs_into_by_modifier<const SUBTRACT: bool, S: ModifierStorage>(set: &mut S, added_pairs: *const Pair, added_count: usize) {
    for i in 0..added_count {
        let entry = unsafe { *added_pairs.add(i) };
        let modifier = entry.modifier;
        if modifier == EMPTY_MODIFIER {
            continue;
        }
        let val = if SUBTRACT { entry.value.wrapping_neg() } else { entry.value };
        unsafe { add_to_by_modifier_slot(set, modifier, val) };
    }
}

/// Fast path for merging a non-aliased `by_modifier` source into a small
/// pair-mode destination, skipping empty slots a cache line (8 pairs) at a time
/// using SSE2 bitmasks.
#[inline]
unsafe fn merge_by_modifier_into_pairs<const SUBTRACT: bool, S: ModifierStorage>(set: &mut S, added_pairs: *const Pair, added_count: usize) {
    let mut i = 0;
    while i + 8 <= added_count {
        let mut mask = unsafe { non_empty_mask_8(added_pairs.add(i)) };
        while mask != 0 {
            let k = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let idx = i + k;
            let entry = unsafe { *added_pairs.add(idx) };
            let modifier = entry.modifier;
            let raw = unsafe { resolve_by_modifier_value(added_pairs, added_count, idx, entry) };
            let val = if SUBTRACT { raw.wrapping_neg() } else { raw };
            unsafe { add_to_pairs_linear(set, modifier, val) };
        }
        i += 8;
    }
    while i < added_count {
        let entry = unsafe { *added_pairs.add(i) };
        let modifier = entry.modifier;
        if modifier != EMPTY_MODIFIER {
            let raw = unsafe { resolve_by_modifier_value(added_pairs, added_count, i, entry) };
            let val = if SUBTRACT { raw.wrapping_neg() } else { raw };
            unsafe { add_to_pairs_linear(set, modifier, val) };
        }
        i += 1;
    }
}

/// Merges `source` into `set` (adding or subtracting) and appends `source`'s
/// identity to `set`'s added-source vector, matching `0x8ea420` / `0x8ea730`.
///
/// When `checked` is true on the indexed pair-mode fast path, `on_check` is
/// called with `(modifier, indexed_place, linear_place)` for every merged entry.
///
/// # Safety
/// Every pair pointer exposed by `set` and `source` must be valid for its
/// reported count.
pub unsafe fn merge_into<S: ModifierStorage>(
    set: &mut S,
    source: MergeSource,
    subtract: bool,
    checked: bool,
    mut on_check: impl FnMut(i32, Option<usize>, Option<usize>),
) {
    let (aliased, added_id, added_by_mod, added_count, other_pairs) = match source {
        MergeSource::Aliased => (true, set.source_id(), set.by_modifier(), set.count(), std::ptr::null()),
        MergeSource::Other(view) => (false, view.source_id, view.by_modifier(), view.count, view.pairs),
    };

    if added_count > 0 && (aliased || !other_pairs.is_null()) {
        let set_by_mod = set.by_modifier();
        if !aliased && set_by_mod {
            match (added_by_mod, subtract) {
                (true, false) => unsafe { merge_by_modifier_into_by_modifier::<false, _>(set, other_pairs, added_count) },
                (true, true) => unsafe { merge_by_modifier_into_by_modifier::<true, _>(set, other_pairs, added_count) },
                (false, false) => unsafe { merge_pairs_into_by_modifier::<false, _>(set, other_pairs, added_count) },
                (false, true) => unsafe { merge_pairs_into_by_modifier::<true, _>(set, other_pairs, added_count) },
            }
        } else if !set_by_mod && set.count() >= PAIRS_FOR_INDEX && added_count >= ADDED_FOR_INDEX {
            INDEX.with(|cell| {
                let mut index = cell.borrow_mut();
                index.populate(set.pairs_ptr(), set.count());
                let mut i = 0;
                while i < added_count {
                    let added_pairs = if aliased { set.pairs_ptr() } else { other_pairs };
                    if added_pairs.is_null() {
                        break;
                    }
                    if added_by_mod && !aliased && i + 8 <= added_count {
                        let mask = unsafe { non_empty_mask_8(added_pairs.add(i)) };
                        if mask == 0 {
                            i += 8;
                            continue;
                        }
                        i += mask.trailing_zeros() as usize;
                    }
                    let entry = unsafe { *added_pairs.add(i) };
                    let modifier = entry.modifier;
                    if modifier == EMPTY_MODIFIER {
                        i += 1;
                        continue;
                    }
                    let raw = if added_by_mod { unsafe { resolve_by_modifier_value(added_pairs, added_count, i, entry) } } else { entry.value };
                    let val = if subtract { raw.wrapping_neg() } else { raw };
                    let found = index.get(modifier);
                    if checked {
                        let game = unsafe { linear_search(set.pairs_ptr(), set.count(), modifier) };
                        on_check(modifier, found, game);
                    }
                    if let Some(place) = found {
                        let dst = unsafe { &mut (*set.pairs_mut_ptr().add(place)).value };
                        *dst = dst.wrapping_add(val);
                    } else {
                        let place = set.append_pair(modifier, val);
                        index.insert_if_absent(modifier, place);
                    }
                    i += 1;
                }
            });
        } else if !aliased && !set_by_mod && added_by_mod {
            if subtract {
                unsafe { merge_by_modifier_into_pairs::<true, _>(set, other_pairs, added_count) };
            } else {
                unsafe { merge_by_modifier_into_pairs::<false, _>(set, other_pairs, added_count) };
            }
        } else {
            for i in 0..added_count {
                let added_pairs = if aliased { set.pairs_ptr() } else { other_pairs };
                if added_pairs.is_null() {
                    break;
                }
                let entry = unsafe { *added_pairs.add(i) };
                let modifier = entry.modifier;
                if modifier == EMPTY_MODIFIER {
                    continue;
                }
                let raw = if added_by_mod { unsafe { resolve_by_modifier_value(added_pairs, added_count, i, entry) } } else { entry.value };
                let val = if subtract { raw.wrapping_neg() } else { raw };
                if set_by_mod {
                    unsafe { add_to_by_modifier_slot(set, modifier, val) };
                } else {
                    unsafe { add_to_pairs_linear(set, modifier, val) };
                }
            }
        }
    }
    set.push_added_source(added_id);
}

/// Merges a live game `CModifier` into another live game `CModifier`.
///
/// # Safety
/// Both `set` and `added` must point to valid `CModifier` objects in game memory.
pub unsafe fn sum_live(set: usize, added: usize, subtract: bool, checked: bool, on_check: impl FnMut(i32, Option<usize>, Option<usize>)) -> usize {
    let mut dst = unsafe { LiveModifierSet::from_native(set) };
    let source = if set == added { MergeSource::Aliased } else { MergeSource::Other(unsafe { ModifierSetView::from_native(added) }) };
    unsafe { merge_into(&mut dst, source, subtract, checked, on_check) };
    set
}

/// Merges only the specified `ids` from a `by_modifier` source into a pair-mode
/// destination, skipping zero-valued entries and without pushing to `+0x38`.
///
/// # Safety
/// `source` must be a readable `by_modifier` view whose count covers every ID
/// in `ids` (out-of-bounds IDs are ignored defensively).
pub unsafe fn merge_selected_by_modifier<S: ModifierStorage>(set: &mut S, source: ModifierSetView, ids: &[i32]) {
    debug_assert!(!set.by_modifier());
    if !source.has_pairs() {
        return;
    }
    for &id in ids {
        if id < 0 || (id as usize) >= source.count {
            continue;
        }
        let entry = unsafe { *source.pairs.add(id as usize) };
        if entry.modifier == EMPTY_MODIFIER {
            continue;
        }
        let val = unsafe { resolve_by_modifier_value(source.pairs, source.count, id as usize, entry) };
        if val == 0 {
            continue;
        }
        unsafe { add_to_pairs_linear(set, entry.modifier, val) };
    }
}

/// Merges every slot of a `by_modifier` source whose slot index is not in
/// `excluded` into a pair-mode destination, without pushing to `+0x38`.
///
/// Used by checked mode to verify that a filtered merge plus its complement
/// matches a full merge.
///
/// # Safety
/// `source` must be a readable `by_modifier` view.
pub unsafe fn merge_excluding_by_modifier<S: ModifierStorage>(set: &mut S, source: ModifierSetView, excluded: &[i32]) {
    debug_assert!(!set.by_modifier());
    if !source.has_pairs() {
        return;
    }
    for i in 0..source.count {
        if excluded.contains(&(i as i32)) {
            continue;
        }
        let entry = unsafe { *source.pairs.add(i) };
        let modifier = entry.modifier;
        if modifier == EMPTY_MODIFIER {
            continue;
        }
        let val = unsafe { resolve_by_modifier_value(source.pairs, source.count, i, entry) };
        unsafe { add_to_pairs_linear(set, modifier, val) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestModifierSet {
        id: usize,
        by_modifier: bool,
        pairs: Vec<Pair>,
        sources: Vec<usize>,
        grows: usize,
    }

    impl TestModifierSet {
        fn pair_mode(id: usize, pairs: Vec<Pair>) -> Self {
            Self { id, by_modifier: false, pairs, sources: Vec::new(), grows: 0 }
        }

        fn by_modifier_mode(id: usize, len: usize) -> Self {
            Self { id, by_modifier: true, pairs: vec![Pair { modifier: EMPTY_MODIFIER, value: 0 }; len], sources: Vec::new(), grows: 0 }
        }

        fn set_slot(&mut self, slot: usize, modifier: i32, value: i32) {
            self.pairs[slot] = Pair { modifier, value };
        }

        fn view(&self) -> ModifierSetView {
            ModifierSetView { source_id: self.id, by_modifier_raw: u8::from(self.by_modifier), pairs: self.pairs.as_ptr(), count: self.pairs.len() }
        }

        fn value_of(&self, modifier: i32) -> Option<i32> {
            self.pairs.iter().find(|p| p.modifier == modifier).map(|p| p.value)
        }
    }

    impl ModifierStorage for TestModifierSet {
        fn source_id(&self) -> usize {
            self.id
        }

        fn by_modifier(&self) -> bool {
            self.by_modifier
        }

        fn pairs_ptr(&self) -> *const Pair {
            self.pairs.as_ptr()
        }

        fn pairs_mut_ptr(&mut self) -> *mut Pair {
            self.pairs.as_mut_ptr()
        }

        fn count(&self) -> usize {
            self.pairs.len()
        }

        fn cap(&self) -> i32 {
            self.pairs.capacity() as i32
        }

        fn grow_pairs(&mut self, needed: i32) {
            self.grows += 1;
            // Force a fresh backing allocation so any stale pointer use fails under Miri/tests.
            let mut next = Vec::with_capacity((needed as usize).max(self.pairs.capacity() * 2).max(4));
            next.extend_from_slice(&self.pairs);
            self.pairs = next;
        }

        fn push_within_cap(&mut self, pair: Pair) -> usize {
            let place = self.pairs.len();
            self.pairs.push(pair);
            place
        }

        fn push_added_source(&mut self, added: usize) {
            self.sources.push(added);
        }
    }

    /// Reference implementation matching vanilla `0x8ea420` / `0x8ea730`
    /// semantics with bounds-safe slot indirection.
    fn reference_merge(dst: &mut TestModifierSet, src: &TestModifierSet, subtract: bool) {
        let snapshot = src.pairs.clone();
        for (i, &entry) in snapshot.iter().enumerate() {
            let modifier = entry.modifier;
            if modifier == EMPTY_MODIFIER {
                continue;
            }
            let raw = if src.by_modifier && modifier != i as i32 && (0..EMPTY_MODIFIER).contains(&modifier) && (modifier as usize) < snapshot.len() {
                snapshot[modifier as usize].value
            } else {
                entry.value
            };
            let val = if subtract { raw.wrapping_neg() } else { raw };
            if dst.by_modifier && (0..EMPTY_MODIFIER).contains(&modifier) && (modifier as usize) < dst.pairs.len() {
                dst.pairs[modifier as usize].modifier = modifier;
                dst.pairs[modifier as usize].value = dst.pairs[modifier as usize].value.wrapping_add(val);
            } else if let Some(slot) = dst.pairs.iter_mut().find(|p| p.modifier == modifier) {
                slot.value = slot.value.wrapping_add(val);
            } else {
                dst.pairs.push(Pair { modifier, value: val });
            }
        }
        dst.sources.push(src.id);
    }

    #[test]
    fn merge_into_covers_all_four_mode_combinations_and_records_source() {
        // 1. by_modifier -> by_modifier (add + subtract + out-of-range tail + negative ID)
        let mut dst = TestModifierSet::by_modifier_mode(1, BUILTIN_MODIFIERS);
        dst.set_slot(3, 3, 100);
        dst.set_slot(19, 19, -50);
        dst.pairs.push(Pair { modifier: -5, value: 7 });

        let mut src = TestModifierSet::by_modifier_mode(2, BUILTIN_MODIFIERS);
        src.set_slot(3, 3, 25);
        src.set_slot(7, 7, 400);
        src.set_slot(19, 19, 50);
        src.set_slot(EMPTY_MODIFIER as usize - 1, EMPTY_MODIFIER - 1, 12);
        src.pairs.push(Pair { modifier: -5, value: 4 });
        src.pairs.push(Pair { modifier: 900, value: 33 });

        let mut expected = TestModifierSet { id: dst.id, by_modifier: dst.by_modifier, pairs: dst.pairs.clone(), sources: Vec::new(), grows: 0 };
        reference_merge(&mut expected, &src, false);
        unsafe { merge_into(&mut dst, MergeSource::Other(src.view()), false, false, |_, _, _| {}) };
        assert_eq!(dst.pairs, expected.pairs);
        assert_eq!(dst.sources, vec![2]);

        reference_merge(&mut expected, &src, true);
        unsafe { merge_into(&mut dst, MergeSource::Other(src.view()), true, false, |_, _, _| {}) };
        assert_eq!(dst.pairs, expected.pairs);
        assert_eq!(dst.sources, vec![2, 2]);

        // 2. pairs -> by_modifier
        let extra = TestModifierSet::pair_mode(
            3,
            vec![
                Pair { modifier: 3, value: 10 },
                Pair { modifier: EMPTY_MODIFIER, value: 999 },
                Pair { modifier: 12, value: -5 },
                Pair { modifier: -5, value: 9 },
            ],
        );
        reference_merge(&mut expected, &extra, false);
        unsafe { merge_into(&mut dst, MergeSource::Other(extra.view()), false, false, |_, _, _| {}) };
        assert_eq!(dst.pairs, expected.pairs);

        // 3. by_modifier -> small pairs
        let mut small_pairs = TestModifierSet::pair_mode(4, vec![Pair { modifier: 3, value: 1 }, Pair { modifier: 7, value: 2 }]);
        let mut exp_small = TestModifierSet::pair_mode(4, small_pairs.pairs.clone());
        reference_merge(&mut exp_small, &src, false);
        unsafe { merge_into(&mut small_pairs, MergeSource::Other(src.view()), false, false, |_, _, _| {}) };
        assert_eq!(small_pairs.pairs, exp_small.pairs);

        // 4. large pairs -> large pairs (exercises FastIndex + overflow + checked callback)
        let mut large_dst = TestModifierSet::pair_mode(5, (0..20).map(|i| Pair { modifier: i * 3, value: i }).collect());
        large_dst.pairs.push(Pair { modifier: 900, value: 10 });
        large_dst.pairs.push(Pair { modifier: 3, value: 999 }); // duplicate: first place must win
        large_dst.pairs.push(Pair { modifier: -11, value: 5 });
        let mut exp_large = TestModifierSet::pair_mode(5, large_dst.pairs.clone());

        let large_src = TestModifierSet::pair_mode(
            6,
            vec![
                Pair { modifier: 3, value: 7 },
                Pair { modifier: 900, value: 5 },
                Pair { modifier: 901, value: 8 },
                Pair { modifier: -11, value: 2 },
                Pair { modifier: 400, value: 13 },
                Pair { modifier: 901, value: 4 },
            ],
        );
        let mut comparisons = 0usize;
        reference_merge(&mut exp_large, &large_src, false);
        unsafe {
            merge_into(&mut large_dst, MergeSource::Other(large_src.view()), false, true, |m, found, game| {
                assert_eq!(found, game, "FastIndex disagreed with linear search for modifier {m}");
                comparisons += 1;
            });
        }
        assert_eq!(comparisons, 6);
        assert_eq!(large_dst.pairs, exp_large.pairs);
    }

    #[test]
    fn aliased_merge_survives_pair_buffer_reallocation_and_empty_merge_still_records_source() {
        // Aliased merge on a large pair-mode set (exercises FastIndex + aliased path).
        let mut large = TestModifierSet::pair_mode(10, (0..18).map(|i| Pair { modifier: i, value: i + 1 }).collect());
        let snap = TestModifierSet::pair_mode(10, large.pairs.clone());
        let mut expected = TestModifierSet::pair_mode(10, large.pairs.clone());
        reference_merge(&mut expected, &snap, false);
        unsafe { merge_into(&mut large, MergeSource::Aliased, false, true, |m, a, b| assert_eq!(a, b, "modifier {m}")) };
        assert_eq!(large.pairs, expected.pairs);
        assert_eq!(large.sources, vec![10]);

        // Aliased merge on a short by_modifier set with an out-of-range slot ID doubles both slots safely.
        let mut short_by_mod = TestModifierSet::by_modifier_mode(11, 8);
        short_by_mod.set_slot(2, 2, 15);
        short_by_mod.set_slot(5, 40, 20);
        unsafe { merge_into(&mut short_by_mod, MergeSource::Aliased, false, false, |_, _, _| {}) };
        assert_eq!(short_by_mod.pairs[2].value, 30);
        assert_eq!(short_by_mod.value_of(40), Some(40));

        // Non-aliased merge into a full-capacity buffer triggers grow_pairs reallocation mid-loop.
        let mut growing = TestModifierSet::pair_mode(12, (0..18).map(|i| Pair { modifier: i, value: 1 }).collect());
        growing.pairs.shrink_to_fit();
        let incoming = TestModifierSet::pair_mode(13, (100..112).map(|i| Pair { modifier: i, value: 2 }).collect());
        unsafe { merge_into(&mut growing, MergeSource::Other(incoming.view()), false, true, |m, a, b| assert_eq!(a, b, "modifier {m}")) };
        assert!(growing.grows >= 1, "expected grow_pairs reallocation during indexed merge");
        assert_eq!(growing.count(), 30);
        assert_eq!(growing.value_of(111), Some(2));

        // Empty incoming set still appends its source ID.
        let empty = TestModifierSet::pair_mode(99, Vec::new());
        unsafe { merge_into(&mut short_by_mod, MergeSource::Other(empty.view()), false, false, |_, _, _| {}) };
        assert_eq!(short_by_mod.sources, vec![11, 99]);
    }

    #[test]
    fn out_of_bounds_by_modifier_indirection_falls_back_safely_without_oob_reads_or_writes() {
        // Short by_modifier source (len 10) where slot 2 carries modifier ID 50 (>= 10, < EMPTY_MODIFIER).
        let mut src = TestModifierSet::by_modifier_mode(20, 10);
        src.set_slot(2, 50, 77);
        // Also slot 3 redirects in-bounds to slot 1 (value 123).
        src.set_slot(1, 1, 123);
        src.set_slot(3, 1, 999);

        // Short by_modifier destination (len 10): modifier 50 must append to tail rather than write OOB.
        let mut dst = TestModifierSet::by_modifier_mode(21, 10);
        dst.pairs.shrink_to_fit();
        unsafe { merge_into(&mut dst, MergeSource::Other(src.view()), false, false, |_, _, _| {}) };
        assert_eq!(dst.pairs[1].value, 246, "in-bounds indirection reads slot 1 value twice");
        assert_eq!(dst.pairs.last(), Some(&Pair { modifier: 50, value: 77 }), "out-of-bounds target modifier appends instead of writing OOB");

        // Same source merged into a pair-mode destination (small path).
        let mut pair_dst = TestModifierSet::pair_mode(22, Vec::new());
        unsafe { merge_into(&mut pair_dst, MergeSource::Other(src.view()), false, false, |_, _, _| {}) };
        assert_eq!(pair_dst.value_of(1), Some(246));
        assert_eq!(pair_dst.value_of(50), Some(77));
    }

    #[test]
    fn filtered_merge_plus_complement_matches_full_merge() {
        const SELECTED: [i32; 3] = [2, 5, 9];
        let mut src = TestModifierSet::by_modifier_mode(30, 16);
        src.set_slot(1, 1, 10);
        src.set_slot(2, 2, -150);
        src.set_slot(4, 4, 40);
        src.set_slot(5, 5, 0); // zero skipped by filtered merge
        src.set_slot(9, 9, 500);
        src.set_slot(12, 12, 77);

        let initial = vec![Pair { modifier: 2, value: 50 }, Pair { modifier: 99, value: 12 }];

        let mut split = TestModifierSet::pair_mode(31, initial.clone());
        unsafe { merge_selected_by_modifier(&mut split, src.view(), &SELECTED) };
        assert_eq!(split.pairs, vec![Pair { modifier: 2, value: -100 }, Pair { modifier: 99, value: 12 }, Pair { modifier: 9, value: 500 }]);

        unsafe { merge_excluding_by_modifier(&mut split, src.view(), &SELECTED) };

        let mut full = TestModifierSet::pair_mode(32, initial);
        unsafe { merge_into(&mut full, MergeSource::Other(src.view()), false, false, |_, _, _| {}) };

        // Every non-zero modifier value matches between split (filtered + complement) and full merge.
        for id in [1, 2, 4, 9, 12, 99] {
            assert_eq!(split.value_of(id), full.value_of(id), "modifier {id}");
        }
        assert_eq!(split.value_of(5), None, "zero-valued filtered modifier was skipped");
        assert!(split.sources.is_empty(), "filtered/complement merges do not push to +0x38");
    }

    #[test]
    fn fingerprint_hashes_mode_count_and_raw_pair_words() {
        let mix = |h: u64, w: u64| (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        let mut a = TestModifierSet::pair_mode(1, vec![Pair { modifier: 3, value: 10 }, Pair { modifier: 7, value: -2 }]);
        let b = TestModifierSet::pair_mode(2, vec![Pair { modifier: 3, value: 10 }, Pair { modifier: 7, value: -2 }]);
        let ha = unsafe { a.view().fingerprint_into(0, mix) };
        let hb = unsafe { b.view().fingerprint_into(0, mix) };
        assert_eq!(ha, hb);

        a.pairs[1].value = -3;
        let ha2 = unsafe { a.view().fingerprint_into(0, mix) };
        assert_ne!(ha, ha2);
    }

    #[test]
    fn fingerprint_preserves_incoming_hash_across_all_lengths() {
        let mix = |h: u64, w: u64| (h ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        for len in 0..=9 {
            let pairs = (0..len).map(|i| Pair { modifier: i, value: i * 10 }).collect();
            let set = TestModifierSet::pair_mode(1, pairs);
            let h_a = unsafe { set.view().fingerprint_into(0x1111_2222_3333_4444, mix) };
            let h_b = unsafe { set.view().fingerprint_into(0x9999_aaaa_bbbb_cccc, mix) };
            assert_ne!(h_a, h_b, "incoming hash must not cancel for len={len}");
        }
    }

    #[test]
    fn simd_empty_mask_ignores_value_equal_to_empty_sentinel() {
        let mut arr = [Pair { modifier: EMPTY_MODIFIER, value: EMPTY_MODIFIER }; 11];
        arr[0] = Pair { modifier: 0, value: EMPTY_MODIFIER };
        arr[3] = Pair { modifier: 3, value: 0 };
        arr[7] = Pair { modifier: 7, value: -EMPTY_MODIFIER };
        arr[8] = Pair { modifier: 8, value: 42 };
        assert_eq!(unsafe { non_empty_mask_4(arr.as_ptr()) }, 0b1001);
        assert_eq!(unsafe { non_empty_mask_8(arr.as_ptr()) }, 0b1000_1001);

        let all_empty = [Pair { modifier: EMPTY_MODIFIER, value: EMPTY_MODIFIER }; 8];
        assert_eq!(unsafe { non_empty_mask_8(all_empty.as_ptr()) }, 0);
    }
}
