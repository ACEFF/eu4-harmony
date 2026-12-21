//! Rebases `has_construction = <great_project>` trigger pointers cached while
//! `CGreatProjectDatabase` (`0x242bc90`) is still growing during startup.
//!
//! `0x7daaa0` -> `0x7db120` loads `common/great_projects/*.txt` into a
//! `CArray` at `db + 0x48` (count at `+0x54`, stride `0x1d38`) whose initial
//! capacity is `0`. For each entry it appends the element—doubling the array
//! through `0x7db530`, which moves existing elements with `0x7db5d0` and frees
//! the old buffer—and then immediately parses that entry's body, including its
//! `build_trigger`, `can_use_modifiers_trigger`, `can_upgrade_trigger`, and
//! `keep_trigger`.
//!
//! Unlike the other great-project triggers (which store the key string and
//! look it up at evaluation time), `CHasConstructionTrigger`'s parser
//! (`0xcc6e40`) resolves a specific great-project name immediately via
//! `0x7db3a0` and caches the raw element pointer `*(db + 0x48) + index * 0x1d38`
//! at `trigger + 0x78` (with kind `8` at `trigger + 0x68`). Any later
//! reallocation of `db + 0x48` leaves that cached pointer dangling; when AI or
//! UI later evaluates the trigger (`0xcc7550` at `0xcc7862`, or its tooltip
//! `0xcc79e0`), reading `[rcx + 0x1d36]` faults with an access violation.
//!
//! Moving a `CGreatProject` (`0x7db5d0` -> `0xb89820` / `0x5debe0`) moves
//! child trigger pointer arrays in place without reallocating individual
//! `CHasConstructionTrigger` objects. Observing `0x7daaa0`, `0xcc6e40`, and
//! `0xcc6e00` only while `0x7daaa0` is running lets us record each trigger's
//! resolved array index before any subsequent reallocation, drop any trigger
//! destroyed during loading, and rewrite `trigger + 0x78` against the final
//! `*(db + 0x48)` once `0x7daaa0` returns—leaving zero heap allocated after
//! startup.
use eu4_harmony_core_native::{hooks::Call, memory::Memory, points::Point};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// `CGreatProjectDatabase::Load(db, folder_path)`: loads `common/great_projects/*.txt`
/// once during startup (`0x20afd1` in `0x208620`).
const LOAD_GREAT_PROJECTS: usize = 0x7daaa0;
/// `CHasConstructionTrigger::Parse(trigger, token)` (`vtable 0x1d17230 + 0x38`).
const HAS_CONSTRUCTION_PARSE: usize = 0xcc6e40;
/// `CHasConstructionTrigger::~CHasConstructionTrigger(trigger, flags)` (`vtable 0x1d17230 + 0x00`).
const HAS_CONSTRUCTION_DTOR: usize = 0xcc6e00;

/// `CGreatProjectDatabase` fields (`0x7db307` / `0x7db40c`).
const DB_ARRAY: usize = 0x48;
const DB_COUNT: usize = 0x54;
/// Size of one `CGreatProject` definition element inside `*(db + DB_ARRAY)`.
const GREAT_PROJECT_STRIDE: usize = 0x1d38;
/// `CGreatProject` kind byte (1 = canal, 2 = monument), read at `0xcc7862`.
const PROJECT_KIND: usize = 0x1d36;

/// `CHasConstructionTrigger` fields (`0xcc74de` / `0xcc7859`).
const TRIGGER_KIND: usize = 0x68;
const TRIGGER_PROJECT: usize = 0x78;
/// Construction kind byte for great projects (generic or specific).
const KIND_GREAT_PROJECT: usize = 8;

/// Nonzero only while `LOAD_GREAT_PROJECTS` is actively executing, holding its
/// `CGreatProjectDatabase*` so post-startup calls take a single acquire load
/// with no locking.
static ACTIVE_DB: AtomicUsize = AtomicUsize::new(0);
static TRACKER: Mutex<Option<LoadTracker>> = Mutex::new(None);

/// Summary of one post-load pointer rebase pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RebaseStats {
    rebased: usize,
    unchanged: usize,
    skipped: usize,
    errors: usize,
}

/// Resolves `ptr` back to its element index inside `[base, base + count * GREAT_PROJECT_STRIDE)`.
fn element_index(base: usize, count: i32, ptr: usize) -> Option<usize> {
    if base == 0 || count <= 0 || ptr < base {
        return None;
    }
    let offset = ptr - base;
    if !offset.is_multiple_of(GREAT_PROJECT_STRIDE) {
        return None;
    }
    let index = offset / GREAT_PROJECT_STRIDE;
    (index < count as usize).then_some(index)
}

/// Computes the element address `base + index * GREAT_PROJECT_STRIDE`.
fn element_addr(base: usize, index: usize) -> Option<usize> {
    if base == 0 {
        return None;
    }
    index.checked_mul(GREAT_PROJECT_STRIDE).and_then(|offset| base.checked_add(offset))
}

/// Tracks `CHasConstructionTrigger` instances that cached a specific
/// `CGreatProject*` while `CGreatProjectDatabase::Load` was running.
struct LoadTracker {
    db: usize,
    /// Maps live trigger address -> resolved element index in `*(db + DB_ARRAY)`.
    pending: HashMap<usize, usize>,
}

impl LoadTracker {
    fn new(db: usize) -> Self {
        Self { db, pending: HashMap::new() }
    }

    /// Inspects `trigger` right after `HAS_CONSTRUCTION_PARSE` returns; if it
    /// cached a pointer into the database's current array, records its index,
    /// otherwise removes any stale entry for `trigger`.
    fn record(&mut self, m: &Memory, trigger: usize) {
        let index = (|| {
            let kind = m.u8(trigger + TRIGGER_KIND).ok()?;
            if usize::from(kind) != KIND_GREAT_PROJECT {
                return None;
            }
            let ptr = m.ptr(trigger + TRIGGER_PROJECT).ok()?;
            if ptr == 0 {
                return None;
            }
            let base = m.ptr(self.db + DB_ARRAY).ok()?;
            let count = m.i32(self.db + DB_COUNT).ok()?;
            element_index(base, count, ptr)
        })();
        match index {
            Some(index) => {
                self.pending.insert(trigger, index);
            }
            None => {
                self.pending.remove(&trigger);
            }
        }
    }

    /// Drops `trigger` if it is destroyed before `LOAD_GREAT_PROJECTS` finishes.
    fn remove(&mut self, trigger: usize) {
        self.pending.remove(&trigger);
    }

    /// Rewrites every tracked trigger's cached `CGreatProject*` against the
    /// final `*(db + DB_ARRAY)` buffer after `LOAD_GREAT_PROJECTS` completes.
    fn rebase_all(&self, m: &Memory) -> RebaseStats {
        let mut stats = RebaseStats::default();
        if self.pending.is_empty() {
            return stats;
        }
        let (Ok(base), Ok(count)) = (m.ptr(self.db + DB_ARRAY), m.i32(self.db + DB_COUNT)) else {
            stats.errors = self.pending.len();
            return stats;
        };
        if base == 0 || count <= 0 {
            stats.skipped = self.pending.len();
            return stats;
        }
        let count = count as usize;
        for (&trigger, &index) in &self.pending {
            if index >= count {
                stats.skipped += 1;
                continue;
            }
            let (Ok(kind), Ok(old_ptr)) = (m.u8(trigger + TRIGGER_KIND), m.ptr(trigger + TRIGGER_PROJECT)) else {
                stats.errors += 1;
                continue;
            };
            if usize::from(kind) != KIND_GREAT_PROJECT || old_ptr == 0 {
                stats.skipped += 1;
                continue;
            }
            let Some(new_ptr) = element_addr(base, index) else {
                stats.errors += 1;
                continue;
            };
            if old_ptr == new_ptr {
                stats.unchanged += 1;
                continue;
            }
            match m.write(trigger + TRIGGER_PROJECT, &new_ptr.to_le_bytes()) {
                Ok(()) => stats.rebased += 1,
                Err(_) => stats.errors += 1,
            }
        }
        stats
    }
}

fn before_load(call: &mut Call) {
    let db = call.arg(0);
    if db == 0 {
        return;
    }
    let mut guard = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return;
    }
    *guard = Some(LoadTracker::new(db));
    ACTIVE_DB.store(db, Ordering::Release);
    call.set_state(1);
}

fn after_load(call: &mut Call) {
    if call.state() == 0 {
        return;
    }
    let tracker = {
        let mut guard = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
        ACTIVE_DB.store(0, Ordering::Release);
        guard.take()
    };
    if call.faulted() {
        return;
    }
    if let Some(tracker) = tracker {
        let stats = tracker.rebase_all(&call.memory());
        if stats.rebased > 0 || stats.errors > 0 {
            log!(
                "repair: rebased {} great-project has_construction trigger pointer(s) after database growth ({} unchanged, {} skipped, {} errors)",
                stats.rebased,
                stats.unchanged,
                stats.skipped,
                stats.errors
            );
        }
    }
}

fn after_parse(call: &mut Call) {
    let db = ACTIVE_DB.load(Ordering::Acquire);
    if db == 0 || call.faulted() {
        return;
    }
    let trigger = call.arg(0);
    if trigger == 0 {
        return;
    }
    let mut guard = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tracker) = guard.as_mut().filter(|t| t.db == db) {
        tracker.record(&call.memory(), trigger);
    }
}

fn before_dtor(call: &mut Call) {
    if ACTIVE_DB.load(Ordering::Acquire) == 0 {
        return;
    }
    let trigger = call.arg(0);
    if trigger == 0 {
        return;
    }
    let mut guard = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tracker) = guard.as_mut() {
        tracker.remove(trigger);
    }
}

pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::observe(
            LOAD_GREAT_PROJECTS,
            "48 89 5c 24 20 55 56 57 41 54 41 55 41 56 41 57",
            "great project database load",
            2,
            Some(before_load),
            Some(after_load),
        ),
        Point::observe(HAS_CONSTRUCTION_PARSE, "48 89 5c 24 08 48 89 74 24 18 48 89 7c 24 20 55", "has_construction trigger parse", 2, None, Some(after_parse)),
        Point::observe(
            HAS_CONSTRUCTION_DTOR,
            "48 89 5c 24 08 57 48 83 ec 20 8b da 48 8b f9 e8",
            "has_construction trigger destructor",
            2,
            Some(before_dtor),
            None,
        ),
        Point::keep(0x7db307usize, "41 8b 56 54 48 63 c2 48 69 c8 38 1d 00 00 49 03 4e 48", "great project database array, count, and stride").uses(&[
            DB_ARRAY,
            DB_COUNT,
            GREAT_PROJECT_STRIDE,
        ]),
        Point::keep(0xcc74deusize, "48 89 47 78 48 8b 5d c0 48 8b 75 d8 c6 47 68 08", "has_construction caches raw great project pointer").uses(&[
            TRIGGER_PROJECT,
            TRIGGER_KIND,
            KIND_GREAT_PROJECT,
        ]),
        Point::keep(0xcc7859usize, "48 8b 49 78 48 85 c9 74 29 0f b6 89 36 1d 00 00", "has_construction evaluates cached great project pointer")
            .uses(&[TRIGGER_PROJECT, PROJECT_KIND]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB_SIZE: usize = 0x60;
    const TRIGGER_SIZE: usize = 0x88;

    fn write_usize(buf: &mut [u8], offset: usize, value: usize) {
        buf[offset..offset + std::mem::size_of::<usize>()].copy_from_slice(&value.to_le_bytes());
    }

    fn write_i32(buf: &mut [u8], offset: usize, value: i32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn read_usize(buf: &[u8], offset: usize) -> usize {
        usize::from_le_bytes(buf[offset..offset + std::mem::size_of::<usize>()].try_into().unwrap())
    }

    #[test]
    fn element_index_and_addr_validate_alignment_bounds_and_overflow() {
        let base = 0x10_0000usize;
        assert_eq!(element_index(base, 4, base), Some(0));
        assert_eq!(element_index(base, 4, base + 3 * GREAT_PROJECT_STRIDE), Some(3));
        // Out of range, misaligned, null base, or non-positive count.
        assert_eq!(element_index(base, 4, base + 4 * GREAT_PROJECT_STRIDE), None);
        assert_eq!(element_index(base, 4, base - GREAT_PROJECT_STRIDE), None);
        assert_eq!(element_index(base, 4, base + 8), None);
        assert_eq!(element_index(0, 4, 0), None);
        assert_eq!(element_index(base, 0, base), None);
        assert_eq!(element_index(base, -1, base), None);

        assert_eq!(element_addr(base, 0), Some(base));
        assert_eq!(element_addr(base, 3), Some(base + 3 * GREAT_PROJECT_STRIDE));
        assert_eq!(element_addr(0, 0), None);
        assert_eq!(element_addr(base, usize::MAX), None);
        assert_eq!(element_addr(usize::MAX - 8, 1), None);
    }

    #[test]
    fn rebases_cached_pointers_across_database_reallocations_and_ignores_destroyed_triggers() {
        let m = Memory { base: 0 };
        let mut db = vec![0u8; DB_SIZE];
        let db_addr = db.as_mut_ptr() as usize;

        // First buffer: capacity 2, count 2.
        let old_buf_a = vec![0u8; 2 * GREAT_PROJECT_STRIDE];
        let old_base_a = old_buf_a.as_ptr() as usize;
        write_usize(&mut db, DB_ARRAY, old_base_a);
        write_i32(&mut db, DB_COUNT, 2);

        let mut tracker = LoadTracker::new(db_addr);

        // Trigger 0: references great project index 0 in buffer A.
        let mut trig0 = vec![0u8; TRIGGER_SIZE];
        trig0[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig0, TRIGGER_PROJECT, old_base_a);
        tracker.record(&m, trig0.as_ptr() as usize);

        // Trigger destroyed before load completes: must be removed and never touched.
        let mut trig_destroyed = vec![0u8; TRIGGER_SIZE];
        trig_destroyed[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig_destroyed, TRIGGER_PROJECT, old_base_a + GREAT_PROJECT_STRIDE);
        tracker.record(&m, trig_destroyed.as_ptr() as usize);
        tracker.remove(trig_destroyed.as_ptr() as usize);

        // Generic `has_construction = canal` (kind 8, null project pointer): ignored.
        let mut trig_generic = vec![0u8; TRIGGER_SIZE];
        trig_generic[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig_generic, TRIGGER_PROJECT, 0);
        tracker.record(&m, trig_generic.as_ptr() as usize);

        // Non-great-project `has_construction = building` (kind 4): ignored.
        let mut trig_building = vec![0u8; TRIGGER_SIZE];
        trig_building[TRIGGER_KIND] = 4;
        write_usize(&mut trig_building, TRIGGER_PROJECT, old_base_a);
        tracker.record(&m, trig_building.as_ptr() as usize);

        // First reallocation: capacity 4, count 4 (buffer B).
        let old_buf_b = vec![0u8; 4 * GREAT_PROJECT_STRIDE];
        let old_base_b = old_buf_b.as_ptr() as usize;
        write_usize(&mut db, DB_ARRAY, old_base_b);
        write_i32(&mut db, DB_COUNT, 4);

        // Trigger 1: references great project index 2 in buffer B.
        let mut trig1 = vec![0u8; TRIGGER_SIZE];
        trig1[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig1, TRIGGER_PROJECT, old_base_b + 2 * GREAT_PROJECT_STRIDE);
        tracker.record(&m, trig1.as_ptr() as usize);

        // Final reallocation: capacity 8, count 6 (final buffer C).
        let final_buf = vec![0u8; 8 * GREAT_PROJECT_STRIDE];
        let final_base = final_buf.as_ptr() as usize;
        write_usize(&mut db, DB_ARRAY, final_base);
        write_i32(&mut db, DB_COUNT, 6);

        // Trigger 2: parsed after the last reallocation (already points into final buffer C).
        let mut trig2 = vec![0u8; TRIGGER_SIZE];
        trig2[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig2, TRIGGER_PROJECT, final_base + 5 * GREAT_PROJECT_STRIDE);
        tracker.record(&m, trig2.as_ptr() as usize);

        // Drop earlier buffers before rebasing to prove rebase never reads old buffers.
        drop(old_buf_a);
        drop(old_buf_b);

        let stats = tracker.rebase_all(&m);
        assert_eq!(stats, RebaseStats { rebased: 2, unchanged: 1, skipped: 0, errors: 0 });
        assert_eq!(read_usize(&trig0, TRIGGER_PROJECT), final_base);
        assert_eq!(read_usize(&trig1, TRIGGER_PROJECT), final_base + 2 * GREAT_PROJECT_STRIDE);
        assert_eq!(read_usize(&trig2, TRIGGER_PROJECT), final_base + 5 * GREAT_PROJECT_STRIDE);
        // Destroyed trigger was not rewritten.
        assert_eq!(read_usize(&trig_destroyed, TRIGGER_PROJECT), old_base_a + GREAT_PROJECT_STRIDE);
        // Generic and non-great-project triggers stayed untouched.
        assert_eq!(read_usize(&trig_generic, TRIGGER_PROJECT), 0);
        assert_eq!(read_usize(&trig_building, TRIGGER_PROJECT), old_base_a);
    }

    #[test]
    fn rebase_skips_when_final_database_shrunk_or_empty() {
        let m = Memory { base: 0 };
        let mut db = vec![0u8; DB_SIZE];
        let db_addr = db.as_mut_ptr() as usize;

        let buf = vec![0u8; 4 * GREAT_PROJECT_STRIDE];
        let base = buf.as_ptr() as usize;
        write_usize(&mut db, DB_ARRAY, base);
        write_i32(&mut db, DB_COUNT, 4);

        let mut tracker = LoadTracker::new(db_addr);
        let mut trig = vec![0u8; TRIGGER_SIZE];
        trig[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig, TRIGGER_PROJECT, base + 3 * GREAT_PROJECT_STRIDE);
        tracker.record(&m, trig.as_ptr() as usize);

        // Final database has fewer entries than recorded index -> skipped safely.
        write_i32(&mut db, DB_COUNT, 2);
        let stats = tracker.rebase_all(&m);
        assert_eq!(stats, RebaseStats { rebased: 0, unchanged: 0, skipped: 1, errors: 0 });
        assert_eq!(read_usize(&trig, TRIGGER_PROJECT), base + 3 * GREAT_PROJECT_STRIDE);

        // Empty database -> skipped safely.
        write_i32(&mut db, DB_COUNT, 0);
        let stats = tracker.rebase_all(&m);
        assert_eq!(stats, RebaseStats { rebased: 0, unchanged: 0, skipped: 1, errors: 0 });
    }

    #[test]
    fn record_rejects_sentinel_and_clears_stale_entry_on_reparse() {
        let m = Memory { base: 0 };
        let mut db = vec![0u8; DB_SIZE];
        let buf = vec![0u8; 2 * GREAT_PROJECT_STRIDE];
        let base = buf.as_ptr() as usize;
        write_usize(&mut db, DB_ARRAY, base);
        write_i32(&mut db, DB_COUNT, 2);

        let sentinel = vec![0u8; GREAT_PROJECT_STRIDE];
        let mut tracker = LoadTracker::new(db.as_mut_ptr() as usize);

        // Pointer outside the database array (e.g. invalid sentinel `DAT_0x2458dd8`) is rejected.
        let mut trig = vec![0u8; TRIGGER_SIZE];
        trig[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig, TRIGGER_PROJECT, sentinel.as_ptr() as usize);
        tracker.record(&m, trig.as_ptr() as usize);
        assert!(tracker.pending.is_empty());

        // Recording a valid entry then re-parsing as generic clears the stale entry.
        write_usize(&mut trig, TRIGGER_PROJECT, base + GREAT_PROJECT_STRIDE);
        tracker.record(&m, trig.as_ptr() as usize);
        assert_eq!(tracker.pending.get(&(trig.as_ptr() as usize)), Some(&1));

        write_usize(&mut trig, TRIGGER_PROJECT, 0);
        tracker.record(&m, trig.as_ptr() as usize);
        assert!(tracker.pending.is_empty());
    }

    #[test]
    fn observer_hooks_rebase_handle_faults_and_release_tracker() {
        use eu4_harmony_core_native::hooks::HookFrame;

        let m = Memory { base: 0 };
        let mut db = vec![0u8; DB_SIZE];
        let db_addr = db.as_mut_ptr() as usize;

        // 1. Inactive fast path (`ACTIVE_DB == 0`) ignores parse/dtor calls.
        assert_eq!(ACTIVE_DB.load(Ordering::Acquire), 0);
        let mut trig_idle = [0u8; TRIGGER_SIZE];
        trig_idle[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        let mut frame = HookFrame::new(&[trig_idle.as_ptr() as usize, 0]);
        after_parse(&mut Call::new(&mut frame, m));
        before_dtor(&mut Call::new(&mut frame, m));
        assert!(TRACKER.lock().unwrap().is_none());

        // 2. Null db in `before_load` does not activate tracking.
        let mut null_load = HookFrame::new(&[0, 0]);
        before_load(&mut Call::new(&mut null_load, m));
        assert_eq!(Call::new(&mut null_load, m).state(), 0);
        assert_eq!(ACTIVE_DB.load(Ordering::Acquire), 0);

        // 3. Full load -> parse -> dtor -> re-entrant load ignored -> reallocation -> after_load.
        let old_buf = vec![0u8; 2 * GREAT_PROJECT_STRIDE];
        let old_base = old_buf.as_ptr() as usize;
        write_usize(&mut db, DB_ARRAY, old_base);
        write_i32(&mut db, DB_COUNT, 2);

        let mut load_frame = HookFrame::new(&[db_addr, 0]);
        before_load(&mut Call::new(&mut load_frame, m));
        assert_eq!(Call::new(&mut load_frame, m).state(), 1);
        assert_eq!(ACTIVE_DB.load(Ordering::Acquire), db_addr);

        // Re-entrant load leaves state 0 and does not disturb active tracking.
        let mut nested_load = HookFrame::new(&[db_addr, 0]);
        before_load(&mut Call::new(&mut nested_load, m));
        assert_eq!(Call::new(&mut nested_load, m).state(), 0);
        after_load(&mut Call::new(&mut nested_load, m));
        assert_eq!(ACTIVE_DB.load(Ordering::Acquire), db_addr);

        let mut trig_live = vec![0u8; TRIGGER_SIZE];
        trig_live[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig_live, TRIGGER_PROJECT, old_base + GREAT_PROJECT_STRIDE);
        let mut parse_live = HookFrame::new(&[trig_live.as_ptr() as usize, 0]);
        after_parse(&mut Call::new(&mut parse_live, m));

        let mut trig_gone = vec![0u8; TRIGGER_SIZE];
        trig_gone[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut trig_gone, TRIGGER_PROJECT, old_base);
        let mut parse_gone = HookFrame::new(&[trig_gone.as_ptr() as usize, 0]);
        after_parse(&mut Call::new(&mut parse_gone, m));
        let mut dtor_gone = HookFrame::new(&[trig_gone.as_ptr() as usize, 1]);
        before_dtor(&mut Call::new(&mut dtor_gone, m));

        let final_buf = vec![0u8; 4 * GREAT_PROJECT_STRIDE];
        let final_base = final_buf.as_ptr() as usize;
        write_usize(&mut db, DB_ARRAY, final_base);
        write_i32(&mut db, DB_COUNT, 4);
        drop(old_buf);

        after_load(&mut Call::new(&mut load_frame, m));
        assert_eq!(ACTIVE_DB.load(Ordering::Acquire), 0);
        assert!(TRACKER.lock().unwrap().is_none());
        assert_eq!(read_usize(&trig_live, TRIGGER_PROJECT), final_base + GREAT_PROJECT_STRIDE);
        assert_eq!(read_usize(&trig_gone, TRIGGER_PROJECT), old_base);

        // 4. Faulted load clears `ACTIVE_DB` and drops `TRACKER` without rebasing.
        let mut fault_trig = vec![0u8; TRIGGER_SIZE];
        fault_trig[TRIGGER_KIND] = KIND_GREAT_PROJECT as u8;
        write_usize(&mut fault_trig, TRIGGER_PROJECT, final_base);
        let mut fault_load = HookFrame::new(&[db_addr, 0]);
        before_load(&mut Call::new(&mut fault_load, m));
        let mut parse_fault = HookFrame::new(&[fault_trig.as_ptr() as usize, 0]);
        after_parse(&mut Call::new(&mut parse_fault, m));

        let other_buf = vec![0u8; 4 * GREAT_PROJECT_STRIDE];
        write_usize(&mut db, DB_ARRAY, other_buf.as_ptr() as usize);
        let mut fault_load = fault_load.faulted();
        after_load(&mut Call::new(&mut fault_load, m));
        assert_eq!(ACTIVE_DB.load(Ordering::Acquire), 0);
        assert!(TRACKER.lock().unwrap().is_none());
        assert_eq!(read_usize(&fault_trig, TRIGGER_PROJECT), final_base);
    }
}
