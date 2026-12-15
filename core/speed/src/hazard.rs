//! Asymmetric-barrier hazard-pointer reclamation for immutable snapshots.
//!
//! Two safe wrappers share the same reader-slot reclamation core so stage-scoped
//! RAII publication and live replacement cannot be mixed:
//!
//! - [`HazardSnapshot<T>`]: stage-scoped `publish` returning a [`PublishGuard`]
//!   that unpublishes on drop and recycles the backing `Box<T>` for reuse.
//! - [`HazardCell<T>`]: live replaceable snapshot with `replace` and `clear`
//!   that reclaims retired boxes once concurrent readers leave.
//!
//! Readers pin the active snapshot into a cache-line-isolated per-thread slot
//! using only a release store plus `compiler_fence(SeqCst)` (zero hardware
//! fences on the hot reader path). Reclamation calls
//! `FlushProcessWriteBuffers()` to drain every CPU core's store buffer, prunes
//! exited threads' slots, waits for active pins to drain, and returns the
//! reclaimed `Box<T>` (or intentionally leaks it if a parked reader never
//! releases its pin within the spin bound).
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::ops::Deref;
use std::sync::atomic::{compiler_fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

unsafe extern "system" {
    fn FlushProcessWriteBuffers();
}

const DEFAULT_MAX_RECLAIM_SPINS: u32 = 10_000;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Cache-line-isolated per-thread hazard slot recording the snapshot address
/// currently borrowed by that thread (`0` when idle) and its owning-thread
/// nesting depth.
#[repr(align(64))]
struct ReaderSlot {
    pinned_ptr: AtomicUsize,
    /// Owning-thread-only nesting count so out-of-order drops of nested
    /// [`Pin`]s keep `pinned_ptr` intact until the last pin on this thread drops.
    depth: AtomicUsize,
}

impl ReaderSlot {
    fn new() -> Self {
        Self { pinned_ptr: AtomicUsize::new(0), depth: AtomicUsize::new(0) }
    }
}

struct OwnedSlot {
    id: u64,
    alive: Arc<AtomicBool>,
    slot: Arc<ReaderSlot>,
}

struct LocalCache {
    last_id: Cell<u64>,
    last_slot: Cell<*const ReaderSlot>,
    owned: RefCell<Vec<OwnedSlot>>,
}

impl LocalCache {
    fn new() -> Self {
        Self { last_id: Cell::new(0), last_slot: Cell::new(std::ptr::null()), owned: RefCell::new(Vec::new()) }
    }

    #[cold]
    fn slot_for_slow(
        &self,
        id: u64,
        alive_flag: impl FnOnce() -> Option<Arc<AtomicBool>>,
        registry: &Mutex<Vec<Arc<ReaderSlot>>>,
    ) -> Option<*const ReaderSlot> {
        let mut owned = self.owned.borrow_mut();
        // Prune entries belonging to dropped `HazardSnapshot` instances that no
        // longer have any active pin on this thread.
        let prev_last = self.last_id.get();
        owned.retain(|entry| entry.alive.load(Ordering::Relaxed) || entry.slot.depth.load(Ordering::Relaxed) != 0);
        if prev_last != 0 && !owned.iter().any(|entry| entry.id == prev_last) {
            self.last_id.set(0);
            self.last_slot.set(std::ptr::null());
        }
        let ptr = if let Some(entry) = owned.iter().find(|entry| entry.id == id) {
            Arc::as_ptr(&entry.slot)
        } else {
            let alive = alive_flag()?;
            let mut list = registry.lock().ok()?;
            let slot = Arc::new(ReaderSlot::new());
            list.push(Arc::clone(&slot));
            drop(list);
            let ptr = Arc::as_ptr(&slot);
            owned.push(OwnedSlot { id, alive, slot });
            ptr
        };
        self.last_id.set(id);
        self.last_slot.set(ptr);
        Some(ptr)
    }
}

thread_local! {
    static LOCAL_CACHE: LocalCache = LocalCache::new();
}

/// Shared hazard-pointer storage and reader-slot reclamation core.
struct HazardCore<T: Send + Sync + 'static> {
    id: AtomicU64,
    active: AtomicUsize,
    slots: Mutex<Vec<Arc<ReaderSlot>>>,
    /// Tracks whether this instance is still alive so threads prune retired
    /// entries from `LOCAL_CACHE`. Lazily initialized on first slow-path pin
    /// so constructors remain `const`.
    alive: Mutex<Option<Arc<AtomicBool>>>,
    max_reclaim_spins: u32,
    _marker: PhantomData<T>,
}

impl<T: Send + Sync + 'static> Drop for HazardCore<T> {
    fn drop(&mut self) {
        let active = self.active.swap(0, Ordering::AcqRel);
        if active != 0 {
            // `&mut self` guarantees no live `Pin<'_, T>` or `PublishGuard<'_, T>` exists.
            drop(unsafe { Box::from_raw(active as *mut T) });
        }
        if let Ok(guard) = self.alive.lock() {
            if let Some(alive) = guard.as_ref() {
                alive.store(false, Ordering::Relaxed);
            }
        }
    }
}

impl<T: Send + Sync + 'static> HazardCore<T> {
    const fn with_max_reclaim_spins(max_reclaim_spins: u32) -> Self {
        Self {
            id: AtomicU64::new(0),
            active: AtomicUsize::new(0),
            slots: Mutex::new(Vec::new()),
            alive: Mutex::new(None),
            max_reclaim_spins,
            _marker: PhantomData,
        }
    }

    #[inline]
    fn id(&self) -> u64 {
        let id = self.id.load(Ordering::Relaxed);
        if id != 0 {
            return id;
        }
        let fresh = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        match self.id.compare_exchange(0, fresh, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => fresh,
            Err(existing) => existing,
        }
    }

    #[cold]
    fn alive_flag(&self) -> Option<Arc<AtomicBool>> {
        let mut guard = self.alive.lock().ok()?;
        Some(Arc::clone(guard.get_or_insert_with(|| Arc::new(AtomicBool::new(true)))))
    }

    #[inline]
    fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire) != 0
    }

    #[cfg(debug_assertions)]
    fn assert_not_self_pinned(&self, raw: usize) {
        let id = self.id.load(Ordering::Relaxed);
        if id == 0 {
            return;
        }
        let _ = LOCAL_CACHE.try_with(|cache| {
            if let Ok(owned) = cache.owned.try_borrow() {
                if let Some(entry) = owned.iter().find(|e| e.id == id) {
                    debug_assert_ne!(
                        entry.slot.pinned_ptr.load(Ordering::Relaxed),
                        raw,
                        "reclaiming a hazard snapshot while the current thread still holds a Pin to it"
                    );
                }
            }
        });
    }

    /// Waits for all readers currently pinning `raw` (already unpublished from
    /// `self.active`) to drop their pins, then reconstructs `Box<T>`. Returns
    /// `None` (intentionally leaking `raw`) if a parked reader exceeds the spin
    /// bound.
    fn reclaim_raw(&self, raw: usize) -> Option<Box<T>> {
        #[cfg(debug_assertions)]
        self.assert_not_self_pinned(raw);
        // Force every CPU core to drain its store buffer so any reader that
        // missed the `active` update has already published `raw` to its slot.
        unsafe { FlushProcessWriteBuffers() };
        // Prune exited threads' slots and collect only slots currently pinning
        // `raw` while holding the mutex, then drop the mutex before spinning so
        // new threads entering `LOCAL_CACHE` are never blocked behind a parked
        // reader.
        let pending: Vec<Arc<ReaderSlot>> = self.slots.lock().ok().map(|mut slots| {
            slots.retain(|s| Arc::strong_count(s) > 1 || s.pinned_ptr.load(Ordering::Acquire) != 0);
            slots.iter().filter(|s| s.pinned_ptr.load(Ordering::Acquire) == raw).cloned().collect()
        })?;
        let mut spins = 0u32;
        loop {
            let busy = pending.iter().any(|s| s.pinned_ptr.load(Ordering::Acquire) == raw);
            if !busy {
                return Some(unsafe { Box::from_raw(raw as *mut T) });
            }
            spins += 1;
            if spins > self.max_reclaim_spins {
                // A thread stayed parked while holding a pin: leak this box
                // rather than risking a use-after-free.
                return None;
            }
            std::thread::yield_now();
        }
    }

    #[inline]
    fn pin(&self) -> Option<Pin<'_, T>> {
        let mut ptr = self.active.load(Ordering::Acquire);
        if ptr == 0 {
            return None;
        }
        let id = self.id();
        LOCAL_CACHE
            .try_with(|cache| {
                let slot_ptr = if cache.last_id.get() == id { cache.last_slot.get() } else { cache.slot_for_slow(id, || self.alive_flag(), &self.slots)? };
                let slot = unsafe { &*slot_ptr };
                let depth = slot.depth.load(Ordering::Relaxed);
                if depth > 0 {
                    // Already pinning a snapshot on this thread: only re-enter
                    // if the active pointer matches the pinned snapshot; never
                    // overwrite an active outer pin with a newer snapshot.
                    if slot.pinned_ptr.load(Ordering::Relaxed) == ptr {
                        slot.depth.store(depth + 1, Ordering::Relaxed);
                        return Some(Pin { slot: slot_ptr, snap: ptr as *const T, _host: PhantomData });
                    }
                    return None;
                }
                loop {
                    // Use `Release` (same plain `mov` on x86-64) so publishing
                    // a new pin on the same thread never breaks the release
                    // sequence of an immediately preceding `Pin::drop` storing 0
                    // when another publisher is spinning on `pinned_ptr`.
                    slot.pinned_ptr.store(ptr, Ordering::Release);
                    // Asymmetric barrier paired with `FlushProcessWriteBuffers()`
                    // in `reclaim_raw`: zero CPU fence instructions on the hot
                    // reader path while guaranteeing either we see the updated
                    // `active` or the reclaimer sees `pinned_ptr == ptr`.
                    compiler_fence(Ordering::SeqCst);
                    let confirm = self.active.load(Ordering::Acquire);
                    if confirm == ptr {
                        slot.depth.store(1, Ordering::Relaxed);
                        return Some(Pin { slot: slot_ptr, snap: ptr as *const T, _host: PhantomData });
                    }
                    if confirm == 0 {
                        slot.pinned_ptr.store(0, Ordering::Release);
                        return None;
                    }
                    ptr = confirm;
                }
            })
            .ok()
            .flatten()
    }
}

/// Publishes at most one immutable `Box<T>` snapshot at a time to concurrent
/// readers and reclaims it into a recycled slot when the [`PublishGuard`] drops.
///
/// Requires `T: Send + Sync + 'static` because readers on arbitrary threads
/// concurrently obtain shared `&T` references via [`Self::pin`].
pub struct HazardSnapshot<T: Send + Sync + 'static> {
    core: HazardCore<T>,
    recycled: Mutex<Option<Box<T>>>,
}

impl<T: Send + Sync + 'static> HazardSnapshot<T> {
    pub const fn new() -> Self {
        Self::with_max_reclaim_spins(DEFAULT_MAX_RECLAIM_SPINS)
    }

    const fn with_max_reclaim_spins(max_reclaim_spins: u32) -> Self {
        Self { core: HazardCore::with_max_reclaim_spins(max_reclaim_spins), recycled: Mutex::new(None) }
    }

    /// Whether a snapshot is currently published.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.core.is_active()
    }

    /// Takes the recycled backing box from the previous stage, if available.
    pub fn take_recycled(&self) -> Option<Box<T>> {
        self.recycled.lock().ok().and_then(|mut g| g.take())
    }

    /// Returns an unused box to the recycle slot.
    pub fn recycle(&self, value: Box<T>) {
        let old = self.recycled.lock().ok().and_then(|mut g| g.replace(value));
        drop(old);
    }

    /// Publishes `value` as the active snapshot. Returns `Err(value)` if
    /// another snapshot is already active.
    pub fn publish(&self, value: Box<T>) -> Result<PublishGuard<'_, T>, Box<T>> {
        let raw = Box::into_raw(value) as usize;
        if self.core.active.compare_exchange(0, raw, Ordering::Release, Ordering::Relaxed).is_ok() {
            Ok(PublishGuard { host: self, raw })
        } else {
            Err(unsafe { Box::from_raw(raw as *mut T) })
        }
    }

    /// Pins the currently active snapshot on the calling thread.
    ///
    /// Supports nested acquisitions of the same snapshot on the same thread
    /// (even if dropped out of order) via per-slot depth counting. If this
    /// thread still pins an older snapshot while a newer one has been
    /// published, returns `None` rather than overwriting the active pin.
    #[inline]
    pub fn pin(&self) -> Option<Pin<'_, T>> {
        self.core.pin()
    }

    #[cfg(test)]
    fn registered_slots(&self) -> usize {
        self.core.slots.lock().unwrap().len()
    }
}

/// Live replaceable lock-free snapshot cell with hazard-pointer reclamation.
///
/// Separate from [`HazardSnapshot`] so stage-scoped [`PublishGuard`] lifetimes
/// and live `replace` / `clear` swaps can never be mixed on the same instance.
pub struct HazardCell<T: Send + Sync + 'static> {
    core: HazardCore<T>,
}

impl<T: Send + Sync + 'static> HazardCell<T> {
    pub const fn new() -> Self {
        Self { core: HazardCore::with_max_reclaim_spins(DEFAULT_MAX_RECLAIM_SPINS) }
    }

    /// Whether a snapshot is currently stored.
    #[cfg(test)]
    #[inline]
    pub fn is_active(&self) -> bool {
        self.core.is_active()
    }

    /// Pins the currently active snapshot on the calling thread.
    #[inline]
    pub fn pin(&self) -> Option<Pin<'_, T>> {
        self.core.pin()
    }

    /// Atomically replaces the active snapshot with `next` (or clears it when
    /// `None`), waits for every reader pinning the previous snapshot to leave
    /// via an asymmetric memory barrier, and returns the reclaimed previous box
    /// (if any, and if no reader stayed parked past the spin bound).
    ///
    /// Callers must drop any [`Pin`] held on the calling thread before calling
    /// `replace`, and should serialize concurrent writers with a mutex so two
    /// replacements do not race to overwrite each other.
    pub fn replace(&self, next: Option<Box<T>>) -> Option<Box<T>> {
        let new_raw = next.map_or(0, |b| Box::into_raw(b) as usize);
        let old_raw = self.core.active.swap(new_raw, Ordering::AcqRel);
        if old_raw == 0 {
            return None;
        }
        self.core.reclaim_raw(old_raw)
    }

    /// Clears the active snapshot and reclaims the previous box once no reader
    /// pins it. Fast no-op when no snapshot is active.
    pub fn clear(&self) {
        if self.core.active.load(Ordering::Acquire) != 0 {
            drop(self.replace(None));
        }
    }
}

/// RAII guard owning one published snapshot; dropping it unpublishes, waits
/// for all pinned readers via an asymmetric memory barrier, and recycles the box.
pub struct PublishGuard<'a, T: Send + Sync + 'static> {
    host: &'a HazardSnapshot<T>,
    raw: usize,
}

impl<T: Send + Sync + 'static> Drop for PublishGuard<'_, T> {
    fn drop(&mut self) {
        self.host.core.active.store(0, Ordering::Release);
        if let Some(snap) = self.host.core.reclaim_raw(self.raw) {
            self.host.recycle(snap);
        }
    }
}

/// RAII hazard pin borrowing the currently active snapshot on this thread.
/// Intentionally `!Send` and `!Sync` via raw pointer fields.
pub struct Pin<'a, T: Send + Sync + 'static> {
    slot: *const ReaderSlot,
    snap: *const T,
    _host: PhantomData<&'a T>,
}

impl<T: Send + Sync + 'static> Deref for Pin<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        unsafe { &*self.snap }
    }
}

impl<T: Send + Sync + 'static> Drop for Pin<'_, T> {
    #[inline]
    fn drop(&mut self) {
        let slot = unsafe { &*self.slot };
        let prev = slot.depth.load(Ordering::Relaxed);
        debug_assert!(prev > 0);
        let next = prev.saturating_sub(1);
        slot.depth.store(next, Ordering::Relaxed);
        if next == 0 {
            slot.pinned_ptr.store(0, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HazardCell, HazardSnapshot};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};

    #[test]
    fn publish_pin_recycle_and_reject_reentrant_publish() {
        let host = HazardSnapshot::<Vec<u64>>::new();
        assert!(!host.is_active());
        assert!(host.pin().is_none());

        let guard = host.publish(Box::new(vec![10, 20, 30])).unwrap();
        assert!(host.is_active());
        // Reentrant publish fails and returns the unused box intact.
        let rejected = host.publish(Box::new(vec![99])).err().expect("reentrant publish must fail");
        assert_eq!(*rejected, vec![99]);

        {
            let outer = host.pin().unwrap();
            assert_eq!(&*outer, &[10, 20, 30]);
            let inner = host.pin().unwrap();
            assert_eq!(&*inner, &[10, 20, 30]);
            // Dropping outer BEFORE inner must keep the snapshot pinned until inner also drops.
            drop(outer);
            assert_eq!(&*inner, &[10, 20, 30]);
        }

        drop(guard);
        assert!(!host.is_active());
        assert!(host.pin().is_none());
        let recycled = host.take_recycled().expect("reclaimed box must be recycled");
        assert_eq!(*recycled, vec![10, 20, 30]);
    }

    #[test]
    fn out_of_order_nested_pin_drop_blocks_reclamation_until_all_pins_drop() {
        let host = Arc::new(HazardSnapshot::<Vec<u64>>::with_max_reclaim_spins(50));
        let outer_dropped = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));

        let guard = host.publish(Box::new(vec![55; 16])).unwrap();
        let h = Arc::clone(&host);
        let b1 = Arc::clone(&outer_dropped);
        let b2 = Arc::clone(&checked);
        let reader = std::thread::spawn(move || {
            let outer = h.pin().unwrap();
            let inner = h.pin().unwrap();
            drop(outer);
            b1.wait();
            b2.wait();
            assert!(inner.iter().all(|&v| v == 55), "inner pin must stay valid after outer dropped");
        });

        outer_dropped.wait();
        drop(guard);
        assert!(host.take_recycled().is_none(), "snapshot must stay pinned while inner pin is still live");
        checked.wait();
        reader.join().unwrap();
    }

    #[test]
    fn nested_pin_refuses_to_overwrite_active_outer_pin_with_newer_snapshot() {
        let host = Arc::new(HazardSnapshot::<Vec<u64>>::with_max_reclaim_spins(50));
        let pinned_old = Arc::new(Barrier::new(2));
        let published_new = Arc::new(Barrier::new(2));
        let done = Arc::new(Barrier::new(2));

        let guard1 = host.publish(Box::new(vec![11; 16])).unwrap();
        let h = Arc::clone(&host);
        let b1 = Arc::clone(&pinned_old);
        let b2 = Arc::clone(&published_new);
        let b3 = Arc::clone(&done);
        let reader = std::thread::spawn(move || {
            let outer = h.pin().unwrap();
            assert!(outer.iter().all(|&v| v == 11));
            b1.wait();
            b2.wait();
            // A newer snapshot is now active while `outer` still pins the old one:
            // nested `pin()` must return `None` instead of overwriting the outer slot.
            assert!(h.pin().is_none());
            assert!(outer.iter().all(|&v| v == 11));
            b3.wait();
        });

        pinned_old.wait();
        drop(guard1);
        assert!(host.take_recycled().is_none());
        let _guard2 = host.publish(Box::new(vec![22; 16])).unwrap();
        published_new.wait();
        done.wait();
        reader.join().unwrap();
    }

    #[test]
    fn exited_reader_threads_have_their_slots_pruned_on_reclaim() {
        let host = Arc::new(HazardSnapshot::<u64>::new());
        {
            let _guard = host.publish(Box::new(42)).unwrap();
            for _ in 0..4 {
                let h = Arc::clone(&host);
                std::thread::spawn(move || {
                    let pin = h.pin().unwrap();
                    assert_eq!(*pin, 42);
                })
                .join()
                .unwrap();
            }
            assert_eq!(host.registered_slots(), 4);
        }
        // All 4 worker threads exited before `_guard` dropped, so their slots were pruned.
        assert_eq!(host.registered_slots(), 0);
        assert_eq!(host.take_recycled().map(|b| *b), Some(42));
    }

    #[test]
    fn parked_reader_prevents_use_after_free_by_leaking_instead_of_recycling() {
        let host = Arc::new(HazardSnapshot::<Vec<u64>>::with_max_reclaim_spins(50));
        let pinned = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let guard = host.publish(Box::new(vec![7; 64])).unwrap();
        let h = Arc::clone(&host);
        let p = Arc::clone(&pinned);
        let r = Arc::clone(&release);
        let reader = std::thread::spawn(move || {
            let pin = h.pin().unwrap();
            assert_eq!(pin.len(), 64);
            p.wait();
            // Stay parked while publisher drops its guard and times out.
            r.wait();
            assert!(pin.iter().all(|&v| v == 7), "parked reader must still observe intact snapshot");
        });

        pinned.wait();
        drop(guard);
        assert!(host.take_recycled().is_none(), "timed-out snapshot must not be recycled while pinned");
        release.wait();
        reader.join().unwrap();
    }

    #[test]
    fn concurrent_publish_and_pin_stress_preserves_invariants() {
        let host = Arc::new(HazardSnapshot::<[u64; 16]>::new());
        let done = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(Barrier::new(5));
        let mut readers = Vec::new();
        for _ in 0..4 {
            let h = Arc::clone(&host);
            let d = Arc::clone(&done);
            let r = Arc::clone(&ready);
            readers.push(std::thread::spawn(move || {
                r.wait();
                let mut seen = 0usize;
                while !d.load(Ordering::Relaxed) {
                    if let Some(pin) = h.pin() {
                        let first = pin[0];
                        assert!(pin.iter().all(|&v| v == first), "torn snapshot read");
                        seen += 1;
                    }
                }
                seen
            }));
        }

        ready.wait();
        for gen in 1..=300u64 {
            let mut snap = host.take_recycled().unwrap_or_else(|| Box::new([0; 16]));
            snap.fill(gen);
            let guard = host.publish(snap).unwrap();
            std::thread::yield_now();
            drop(guard);
        }
        done.store(true, Ordering::Relaxed);
        let total_seen: usize = readers.into_iter().map(|reader| reader.join().unwrap()).sum();
        assert!(total_seen > 0, "reader threads must observe published snapshots during stress loop");
        assert!(host.take_recycled().is_some());
    }

    #[test]
    fn concurrent_replace_and_clear_reclaims_every_retired_snapshot() {
        use std::sync::atomic::AtomicUsize;

        struct Tracked {
            gen: u64,
            payload: [u64; 8],
            drops: Arc<AtomicUsize>,
        }
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(AtomicUsize::new(0));
        let host = Arc::new(HazardCell::<Tracked>::new());
        let done = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(Barrier::new(5));
        let mut readers = Vec::new();
        for _ in 0..4 {
            let h = Arc::clone(&host);
            let d = Arc::clone(&done);
            let r = Arc::clone(&ready);
            let o = Arc::clone(&observed);
            readers.push(std::thread::spawn(move || {
                r.wait();
                let mut seen = 0usize;
                while !d.load(Ordering::Relaxed) {
                    if let Some(pin) = h.pin() {
                        assert!(pin.payload.iter().all(|&v| v == pin.gen), "torn replaced snapshot read");
                        seen += 1;
                        o.fetch_add(1, Ordering::Relaxed);
                    }
                }
                seen
            }));
        }

        const GENERATIONS: u64 = 200;
        ready.wait();
        for gen in 1..=GENERATIONS {
            let prev = host.replace(Some(Box::new(Tracked { gen, payload: [gen; 8], drops: Arc::clone(&drops) })));
            if gen % 16 == 0 {
                std::thread::yield_now();
            }
            drop(prev);
        }
        // Guarantee at least one reader pins the active snapshot before clear()
        // so loaded CI runners cannot starve all readers until done is set.
        while observed.load(Ordering::Relaxed) == 0 {
            std::thread::yield_now();
        }
        host.clear();
        done.store(true, Ordering::Relaxed);
        let total_seen: usize = readers.into_iter().map(|reader| reader.join().unwrap()).sum();
        assert!(total_seen > 0, "readers must observe snapshots during replace stress loop");
        assert!(!host.is_active());
        assert_eq!(drops.load(Ordering::Relaxed), GENERATIONS as usize, "every replaced snapshot must be reclaimed and dropped");
    }
}
