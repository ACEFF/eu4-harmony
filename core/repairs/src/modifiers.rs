//! What a country's modifiers leak as they go or are made again, in play
//! too: the sets of modifiers they copy, which they alone own. Those they
//! are copied over from their own set still lists, and go with them.
use super::teardown::InFlight;
use super::LettingGo;
use eu4_harmony_core_native::{
    hooks::Call,
    layout::NativeObject,
    memory::Memory,
    objects::{
        campaign::{classes, functions::MODIFIERS_DESTRUCTOR},
        CountryModifiers, ModifierSet,
    },
    points::Point,
};
use std::sync::atomic::{AtomicUsize, Ordering};

/// `(modifiers, other)`: a country's modifiers copy from another's.
const MODIFIERS_COPY: usize = 0x3296b0;
/// `(set, flags)`: a set of modifiers' deleting destructor, its first slot.
const MODIFIER_SET_DELETE: usize = 0x1b2290;

/// The repair as the world reset sees it ([`super::REPAIRS`]).
pub(super) const REPAIR: super::Repair = super::Repair { points, since_reset: Some(since_reset), ..super::Repair::NONE };

/// Tracks copied modifier sets across in-flight destructors and copy
/// assignments, plus counters for the world-reset summary log.
struct Tracker {
    /// Sets to delete once a country's modifiers finish destructing, or to
    /// queue into `waiting` once a copy finishes, keyed by the modifiers object.
    left: InFlight<Vec<ModifierSet>>,
    /// Sets a country's modifiers held before being copied over, still listed
    /// by their own set until those modifiers are destroyed.
    waiting: InFlight<Vec<ModifierSet>>,
    deleted: AtomicUsize,
    waiting_count: AtomicUsize,
    waited: AtomicUsize,
}

impl Tracker {
    const fn new() -> Self {
        Self { left: InFlight::new(), waiting: InFlight::new(), deleted: AtomicUsize::new(0), waiting_count: AtomicUsize::new(0), waited: AtomicUsize::new(0) }
    }

    fn since_reset(&self) -> String {
        format!(
            "{} sets of modifiers were deleted with what owned them, {} of them once the modifiers that listed them went, and {} wait for the modifiers that list them",
            self.deleted.swap(0, Ordering::Relaxed),
            self.waited.swap(0, Ordering::Relaxed),
            self.waiting_count.load(Ordering::Relaxed)
        )
    }

    fn keep_left(&self, modifiers: CountryModifiers, sets: eu4_harmony_core_base::Result<Vec<ModifierSet>>) {
        match sets {
            Ok(sets) if sets.is_empty() => {}
            Ok(sets) => self.left.push(modifiers.addr(), sets),
            Err(e) => log!("repair: a country's sets of modifiers were not read: {e}"),
        }
    }

    fn on_going(&self, m: &Memory, modifiers: CountryModifiers) {
        let waiting = self.waiting.take_or_default(modifiers.addr());
        if !waiting.is_empty() {
            CountryModifiers::clear_waiting(modifiers.addr());
        }
        self.waiting_count.fetch_sub(waiting.len(), Ordering::Relaxed);
        self.waited.fetch_add(waiting.len(), Ordering::Relaxed);
        let sets = modifier_copies(m, modifiers).map(|mut sets| {
            for set in waiting {
                if !sets.contains(&set) {
                    sets.push(set);
                }
            }
            sets
        });
        self.keep_left(modifiers, sets);
    }

    fn on_gone(&self, m: &Memory, modifiers: CountryModifiers) {
        let sets = self.left.take_or_default(modifiers.addr());
        for set in sets {
            let deleted = (|| {
                if !set.is_class(m, classes::MODIFIER_SET)? {
                    return Err(format!("{:#x} is not a set of modifiers", set.addr()));
                }
                let _letting_go = LettingGo::new("set of modifiers");
                m.call(set.vslot(m, 0)?, &[set.addr(), 1])
            })();
            match deleted {
                Ok(_) => {
                    self.deleted.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => log!("repair: a set of modifiers was not deleted: {e}"),
            }
        }
    }

    fn on_copying(&self, m: &Memory, modifiers: CountryModifiers, other: CountryModifiers) {
        let lost = (|| {
            let kept = modifier_copies(m, other)?;
            Ok(modifier_copies(m, modifiers)?.into_iter().filter(|s| !kept.contains(s)).collect())
        })();
        self.keep_left(modifiers, lost);
    }

    fn on_copied(&self, m: &Memory, modifiers: CountryModifiers, other: CountryModifiers) {
        let lost = self.left.take_or_default(modifiers.addr());
        if !lost.is_empty() {
            if super::config().check_repairs {
                check_listed(m, modifiers, &lost);
            }
            self.waiting_count.fetch_add(lost.len(), Ordering::Relaxed);
            CountryModifiers::mark_waiting(modifiers.addr());
            self.waiting.extend(modifiers.addr(), lost);
        }
        let copies = other.copies();
        let moved = copies.begin(m).and_then(|begin| copies.set_end(m, begin));
        if let Err(e) = moved {
            log!("repair: the sets of modifiers copied were not moved: {e}");
        }
    }
}

static TRACKER: Tracker = Tracker::new();

/// What the repair let go since the last world reset, for the log; its
/// counts start again.
fn since_reset() -> String {
    TRACKER.since_reset()
}

/// The sets a country's modifiers copied, which nothing else points to.
fn modifier_copies(m: &Memory, modifiers: CountryModifiers) -> eu4_harmony_core_base::Result<Vec<ModifierSet>> {
    let (begin, end) = modifiers.copies().bounds(m)?;
    let mut sets = Vec::new();
    if end > begin {
        for at in (begin..end).step_by(8) {
            if let Some(set) = ModifierSet::from_addr(m.ptr(at)?) {
                if !sets.contains(&set) {
                    sets.push(set);
                }
            }
        }
    }
    Ok(sets)
}

/// A country's modifiers go, or are made again in place: the sets they
/// copied, which their destructor leaves, and those they had before they
/// were copied over, which their own set listed until now, are kept to be
/// deleted once they are gone ([`modifiers_gone`]) with what of them points
/// to the sets.
fn modifiers_going(call: &mut Call) {
    if let Some(modifiers) = CountryModifiers::from_addr(call.arg(0)) {
        TRACKER.on_going(&call.memory(), modifiers);
    }
}

fn modifiers_gone(call: &mut Call) {
    if let Some(modifiers) = CountryModifiers::from_addr(call.arg(0)) {
        TRACKER.on_gone(&call.memory(), modifiers);
    }
}

/// A country's modifiers are copied over from other modifiers: the sets
/// they copied that the others do not hold would be lost, and wait for them
/// to go once the copy is made ([`modifiers_copied`]).
fn modifiers_copying(call: &mut Call) {
    if let (Some(modifiers), Some(other)) = (CountryModifiers::from_addr(call.arg(0)), CountryModifiers::from_addr(call.arg(1))) {
        TRACKER.on_copying(&call.memory(), modifiers, other);
    }
}

/// The copy is made: their own set still lists the lost sets, as a set's
/// copy leaves the list it has, so the lost sets wait for the modifiers to
/// go; and the other modifiers no longer point to the sets they now share,
/// so that the sets go with these alone: the copy moves them.
fn modifiers_copied(call: &mut Call) {
    if let (Some(modifiers), Some(other)) = (CountryModifiers::from_addr(call.arg(0)), CountryModifiers::from_addr(call.arg(1))) {
        TRACKER.on_copied(&call.memory(), modifiers, other);
    }
}

/// Logs the lost sets the modifiers' own set does not list: a check, when the
/// heap census is enabled, of what the repair takes the game to do.
fn check_listed(m: &Memory, modifiers: CountryModifiers, lost: &[ModifierSet]) {
    let listed = (|| {
        let (begin, end) = modifiers.own().added().bounds(m)?;
        let mut sets = Vec::new();
        if end > begin {
            for at in (begin..end).step_by(8) {
                if let Some(set) = ModifierSet::from_addr(m.ptr(at)?) {
                    sets.push(set);
                }
            }
        }
        eu4_harmony_core_base::Result::Ok(sets)
    })();
    match listed {
        Ok(listed) => {
            let unlisted = lost.iter().filter(|s| !listed.contains(s)).count();
            if unlisted > 0 {
                log!("repair: {unlisted} of {} sets of modifiers copied over are not listed by the modifiers' own set", lost.len());
            }
        }
        Err(e) => log!("repair: the modifiers' own set's list was not read: {e}"),
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        // A country's modifiers' destructor and copy, which leave the sets
        // they copied; a set goes by its first slot.
        Point::observe(
            MODIFIERS_DESTRUCTOR.rva(),
            "40 53 48 83 ec 20 48 8b d9 48 81 c1 78 6c 00 00 e8 8b 96 75 ff",
            "modifiers destructor",
            1,
            Some(modifiers_going),
            Some(modifiers_gone),
        ),
        Point::observe(
            MODIFIERS_COPY,
            "48 89 5c 24 10 48 89 6c 24 18 56 57 41 56 48 83 ec 20 8b 02 48 8b f2 89 01",
            "modifiers copy",
            2,
            Some(modifiers_copying),
            Some(modifiers_copied),
        ),
        Point::method(classes::MODIFIER_SET, 0, MODIFIER_SET_DELETE, "modifier set deleting destructor"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::test_image::{Image, Object};
    use std::cell::RefCell;

    thread_local! {
        static DELETED: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
    }

    extern "C" fn delete_set(set: usize, flags: usize) -> usize {
        DELETED.with(|d| d.borrow_mut().push((set, flags)));
        set
    }

    #[test]
    fn copy_moves_source_sets_queues_overwritten_sets_and_destructor_deletes_only_valid_modifier_sets() {
        DELETED.with(|d| d.borrow_mut().clear());
        let image = Image::new();
        let m = image.memory();
        image.u64(classes::MODIFIER_SET, delete_set as *const () as u64);

        let lost_set = Object::new(0x40).u64(0, m.at(classes::MODIFIER_SET) as u64);
        let shared_set = Object::new(0x40).u64(0, m.at(classes::MODIFIER_SET) as u64);
        let new_set = Object::new(0x40).u64(0, m.at(classes::MODIFIER_SET) as u64);
        let wrong_class = Object::new(0x40).u64(0, 0xdead_beef);

        let dst = Object::new(CountryModifiers::COPIES + 0x20).vector(CountryModifiers::COPIES, &[lost_set.at() as u64, shared_set.at() as u64]);
        let src = Object::new(CountryModifiers::COPIES + 0x20)
            .vector(CountryModifiers::COPIES, &[shared_set.at() as u64, new_set.at() as u64, wrong_class.at() as u64]);

        let tracker = Tracker::new();
        let dst_handle = CountryModifiers::from_addr(dst.at()).unwrap();
        let src_handle = CountryModifiers::from_addr(src.at()).unwrap();
        tracker.on_copying(m, dst_handle, src_handle);
        // Simulate native copy assigning src's COPIES into dst.
        let src_begin = m.ptr(src.at() + CountryModifiers::COPIES).unwrap();
        let src_end = m.ptr(src.at() + CountryModifiers::COPIES + 8).unwrap();
        dst.set(CountryModifiers::COPIES, &src_begin.to_le_bytes());
        dst.set(CountryModifiers::COPIES + 8, &src_end.to_le_bytes());
        tracker.on_copied(m, dst_handle, src_handle);

        // Ownership moved out of `src`: its COPIES vector is now empty, while `lost_set` waits for `dst`.
        assert_eq!(m.ptr(src.at() + CountryModifiers::COPIES + 8).unwrap(), src_begin);
        assert_eq!(tracker.waiting_count.load(Ordering::Relaxed), 1);

        // Destroying `src` deletes nothing because its sets were moved to `dst`.
        tracker.on_going(m, src_handle);
        tracker.on_gone(m, src_handle);
        assert!(DELETED.with(|d| d.borrow().is_empty()));

        // Destroying `dst` deletes `shared_set`, `new_set`, and `lost_set` once each, skipping `wrong_class`.
        tracker.on_going(m, dst_handle);
        tracker.on_gone(m, dst_handle);
        assert_eq!(DELETED.with(|d| d.borrow().clone()), vec![(shared_set.at(), 1), (new_set.at(), 1), (lost_set.at(), 1)]);
        assert_eq!(tracker.waiting_count.load(Ordering::Relaxed), 0);
        assert_eq!(tracker.waited.load(Ordering::Relaxed), 1);
        assert_eq!(tracker.deleted.load(Ordering::Relaxed), 3);
    }
}
