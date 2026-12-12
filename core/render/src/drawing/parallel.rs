//! Fork-join parallel work-set tracking for the simulation thread.
//!
//! EU4's daily and monthly updates execute parallel stages through the engine's
//! `"Short Task"` worker pool (`0x1798a0` -> `0x17a070` allocates a work-set
//! implementation stored at `work_set+0x10`, enqueues `0x17a200(&impl)` tasks
//! onto the pool, and `0x179e90(work_set)` joins until every item finishes).
//! The OS main thread also dispatches its own parallel work sets through the
//! exact same functions (e.g. `0x10a74c0`, `0x169bd80`, `0xe0fe50`), and the
//! process runs unrelated asynchronous background threads (`AudioUpdateThread`,
//! SDL audio mixer, `CGotoBoxSearchList::Search`, `"Long Task"`, network).
//!
//! To prevent unrelated background threads or main-thread parallel workers from
//! taking simulation presentation crossings (which would AB-BA deadlock
//! `LOCK_ORDER` against `PresentationLock` or release tickets out from under
//! an unjoined thread), this module tracks only the work-set implementation
//! pointers allocated on the simulation side (`0x17a070`) and marks `"Short
//! Task"` workers in thread-local state only while they run `0x17a200` for one
//! of those active simulation work sets.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::points::{Function, Point};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Allocates a parallel work-set implementation (`0x17a070`), called solely
/// from `0x1798a0` before any tasks are pushed to the `"Short Task"` pool.
const WORK_SET_ALLOC: usize = 0x17a070;
type WorkSetAlloc = unsafe extern "C" fn(*mut usize, i32, *mut i32, i32, i32) -> *mut usize;
static ORIGINAL_WORK_SET_ALLOC: Function<WorkSetAlloc> = Function::new();

/// Waits for (and helps execute) all items in a parallel work set (`0x179e90`).
const WORK_SET_WAIT: usize = 0x179e90;
type WorkSetWait = unsafe extern "C" fn(usize);
static ORIGINAL_WORK_SET_WAIT: Function<WorkSetWait> = Function::new();

/// Offset of the work-set implementation pointer inside the work-set header
/// passed to `0x1798a0` and `0x179e90` (`0x179eb3: mov rax, [rdi+0x10]`).
const WORK_SET_IMPL_OFF: usize = 0x10;

/// Pool worker task entry point (`0x17a200`), referenced solely by `0x1798a0`.
/// Receives a pointer whose first qword is the work-set implementation pointer.
const WORK_SET_WORKER: usize = 0x17a200;
type WorkSetWorker = unsafe extern "C" fn(*const usize);
static ORIGINAL_WORK_SET_WORKER: Function<WorkSetWorker> = Function::new();

const CAPACITY: usize = 8;
const MAX_NESTING: usize = 8;

struct SimWorkSets<const N: usize> {
    /// Upper-bound count of active entries. Incremented before claiming a slot
    /// and decremented after clearing a slot, so `active == 0` guarantees no
    /// slot holds an active entry.
    active: AtomicUsize,
    slots: [AtomicUsize; N],
    overflow_logged: AtomicBool,
}

impl<const N: usize> SimWorkSets<N> {
    const fn new() -> Self {
        Self { active: AtomicUsize::new(0), slots: [const { AtomicUsize::new(0) }; N], overflow_logged: AtomicBool::new(false) }
    }

    /// Registers an active simulation work-set implementation pointer.
    /// Returns `false` if `impl_ptr == 0` or the fixed table is full.
    fn register(&self, impl_ptr: usize) -> bool {
        if impl_ptr == 0 {
            return false;
        }
        self.active.fetch_add(1, Ordering::AcqRel);
        for slot in &self.slots {
            if slot.load(Ordering::Acquire) == impl_ptr {
                self.active.fetch_sub(1, Ordering::Release);
                return true;
            }
        }
        for slot in &self.slots {
            if slot.compare_exchange(0, impl_ptr, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                return true;
            }
        }
        self.active.fetch_sub(1, Ordering::Release);
        false
    }

    /// Unregisters a finished simulation work-set implementation pointer.
    fn unregister(&self, impl_ptr: usize) {
        if impl_ptr == 0 {
            return;
        }
        for slot in &self.slots {
            if slot.compare_exchange(impl_ptr, 0, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                self.active.fetch_sub(1, Ordering::Release);
                return;
            }
        }
    }

    /// Lock-free membership check for a worker entering or executing `0x17a200`.
    fn contains(&self, impl_ptr: usize) -> bool {
        if impl_ptr == 0 || self.active.load(Ordering::Acquire) == 0 {
            return false;
        }
        self.slots.iter().any(|slot| slot.load(Ordering::Acquire) == impl_ptr)
    }

    /// Clears all registered work sets (safety belt at day end / shutdown).
    fn clear(&self) {
        for slot in &self.slots {
            if slot.swap(0, Ordering::AcqRel) != 0 {
                self.active.fetch_sub(1, Ordering::Release);
            }
        }
    }
}

static SIM_WORK_SETS: SimWorkSets<CAPACITY> = SimWorkSets::new();

struct WorkerStack {
    depth: Cell<usize>,
    sets: [Cell<usize>; MAX_NESTING],
}

impl WorkerStack {
    const fn new() -> Self {
        Self { depth: Cell::new(0), sets: [const { Cell::new(0) }; MAX_NESTING] }
    }

    fn push(&self, impl_ptr: usize) {
        let d = self.depth.get();
        if d < MAX_NESTING {
            self.sets[d].set(impl_ptr);
        }
        self.depth.set(d + 1);
    }

    fn pop(&self) {
        let d = self.depth.get().saturating_sub(1);
        self.depth.set(d);
        if d < MAX_NESTING {
            self.sets[d].set(0);
        }
    }

    fn top(&self) -> usize {
        let d = self.depth.get();
        if d == 0 {
            return 0;
        }
        self.sets[(d - 1).min(MAX_NESTING - 1)].get()
    }
}

thread_local! {
    static WORKER_STACK: WorkerStack = const { WorkerStack::new() };
}

struct WorkerGuard;

impl WorkerGuard {
    fn enter(impl_ptr: usize) -> Self {
        WORKER_STACK.with(|s| s.push(impl_ptr));
        Self
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        WORKER_STACK.with(WorkerStack::pop);
    }
}

/// Whether the current thread is executing a `"Short Task"` worker item
/// (`0x17a200`) belonging to an active fork-join parallel stage dispatched by
/// the simulation side.
///
/// Fast path on the OS main thread and all unrelated background threads is a
/// single thread-local read returning `0`.
pub(super) fn is_current_sim_worker() -> bool {
    let impl_ptr = WORKER_STACK.with(WorkerStack::top);
    impl_ptr != 0 && SIM_WORK_SETS.contains(impl_ptr)
}

/// Clears any tracked simulation work sets at a job boundary or shutdown.
pub(super) fn clear() {
    SIM_WORK_SETS.clear();
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::replace(
            WORK_SET_ALLOC,
            "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20 57 41 54 41 55 41 56",
            "parallel work-set implementation allocator",
            work_set_alloc_hook as WorkSetAlloc,
            &ORIGINAL_WORK_SET_ALLOC,
        ),
        Point::replace(
            WORK_SET_WAIT,
            "48 89 5c 24 20 57 48 83 ec 40 48 8b f9 48 83 c1 08 48 89 4c 24 30",
            "parallel work-set wait and join",
            work_set_wait_hook as WorkSetWait,
            &ORIGINAL_WORK_SET_WAIT,
        ),
        Point::keep(0x179eb3, "48 8b 47 10", "parallel work-set implementation pointer").uses(&[WORK_SET_IMPL_OFF]),
        Point::replace(
            WORK_SET_WORKER,
            "48 89 5c 24 20 48 89 4c 24 08 57 48 83 ec 20 48 8b d9 48 8b 01",
            "parallel work-set worker task entry",
            work_set_worker_hook as WorkSetWorker,
            &ORIGINAL_WORK_SET_WORKER,
        ),
    ]
}

#[called_by_game]
unsafe extern "C" fn work_set_alloc_hook(out: *mut usize, mode: i32, num_tasks: *mut i32, start: i32, count: i32) -> *mut usize {
    let ret = unsafe { ORIGINAL_WORK_SET_ALLOC.get()(out, mode, num_tasks, start, count) };
    if !out.is_null() && super::on_sim_work() {
        let impl_ptr = unsafe { *out };
        if !SIM_WORK_SETS.register(impl_ptr) && !SIM_WORK_SETS.overflow_logged.swap(true, Ordering::Relaxed) {
            log!("drawing: more than {CAPACITY} concurrent simulation parallel work sets active; excess workers are not tracked");
        }
    }
    ret
}

#[called_by_game]
unsafe extern "C" fn work_set_wait_hook(work_set: usize) {
    let impl_ptr =
        if work_set != 0 && super::on_sim_work() { eu4_harmony_core_native::hooked_memory().ptr(work_set + WORK_SET_IMPL_OFF).unwrap_or(0) } else { 0 };
    struct Unregister(usize);
    impl Drop for Unregister {
        fn drop(&mut self) {
            if self.0 != 0 {
                SIM_WORK_SETS.unregister(self.0);
            }
        }
    }
    let _guard = Unregister(impl_ptr);
    unsafe { ORIGINAL_WORK_SET_WAIT.get()(work_set) };
}

#[called_by_game]
unsafe extern "C" fn work_set_worker_hook(arg: *const usize) {
    let impl_ptr = if arg.is_null() { 0 } else { unsafe { *arg } };
    if impl_ptr != 0 && SIM_WORK_SETS.contains(impl_ptr) {
        let _guard = WorkerGuard::enter(impl_ptr);
        unsafe { ORIGINAL_WORK_SET_WORKER.get()(arg) };
        return;
    }
    unsafe { ORIGINAL_WORK_SET_WORKER.get()(arg) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_work_sets_register_contains_unregister_and_clear() {
        let sets: SimWorkSets<2> = SimWorkSets::new();
        assert!(!sets.contains(0));
        assert!(!sets.contains(0x1000));
        assert!(!sets.register(0));

        assert!(sets.register(0x1000));
        assert!(sets.register(0x1000), "duplicate register is idempotent");
        assert!(sets.contains(0x1000));
        assert!(!sets.contains(0x2000));

        assert!(sets.register(0x2000));
        assert!(sets.contains(0x2000));
        assert!(!sets.register(0x3000), "table full rejects third distinct set");

        sets.unregister(0x1000);
        assert!(!sets.contains(0x1000));
        assert!(sets.contains(0x2000));
        assert!(sets.register(0x3000), "freed slot is reusable");
        assert!(sets.contains(0x3000));

        sets.clear();
        assert!(!sets.contains(0x2000));
        assert!(!sets.contains(0x3000));
        assert_eq!(sets.active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn worker_guard_tracks_active_sim_work_set_and_disarms_after_unregister() {
        SIM_WORK_SETS.clear();
        let sim_set = 0xfeed_faceusize;
        let main_set = 0xdead_beefusize;

        assert!(!is_current_sim_worker());
        assert!(SIM_WORK_SETS.register(sim_set));

        // Unrelated thread (never entered WorkerGuard) stays false.
        let unrelated = std::thread::spawn(is_current_sim_worker).join().unwrap();
        assert!(!unrelated, "unrelated background thread must never match");

        // Worker running a main-thread work set stays false.
        let main_worker = std::thread::spawn(move || {
            assert!(!SIM_WORK_SETS.contains(main_set));
            is_current_sim_worker()
        })
        .join()
        .unwrap();
        assert!(!main_worker);

        // Worker running a registered simulation work set matches while active,
        // supports nesting, and disarms immediately once unregistered (even if
        // still inside the worker epilogue).
        let nested_set = 0xcafe_babeusize;
        assert!(SIM_WORK_SETS.register(nested_set));
        {
            let _outer = WorkerGuard::enter(sim_set);
            assert!(is_current_sim_worker());
            {
                let _inner = WorkerGuard::enter(nested_set);
                assert!(is_current_sim_worker());
                SIM_WORK_SETS.unregister(nested_set);
                assert!(!is_current_sim_worker(), "unregistered top work set disarms epilogue immediately");
            }
            assert!(is_current_sim_worker(), "outer work set still active after inner pops");
            SIM_WORK_SETS.unregister(sim_set);
            assert!(!is_current_sim_worker());
        }
        assert!(!is_current_sim_worker());
    }
}
