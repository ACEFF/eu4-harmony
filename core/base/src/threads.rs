//! Process-wide thread roles and fork-join parallel work-set tracking.
//!
//! EU4 + Harmony runs five distinct thread roles in one process:
//! - [`ThreadRole::Main`]: the OS main thread (window, input, UI, D3D9 presentation).
//! - [`ThreadRole::MainParallelWorker`]: an engine `"Short Task"` worker executing
//!   a fork-join parallel work set (`0x1798a0` -> `0x17a200` -> `0x179e90`)
//!   dispatched from the main-thread domain (e.g. `0xe0fe50`, `0x10a74c0`, `0x169bd80`).
//! - [`ThreadRole::Simulation`]: Harmony's dedicated single-player simulation thread.
//! - [`ThreadRole::SimParallelWorker`]: an engine `"Short Task"` worker executing
//!   a fork-join parallel work set dispatched from the simulation domain (e.g.
//!   `0x77e9e0` -> `0x2f2f20`).
//! - [`ThreadRole::Background`]: any unrelated asynchronous thread (audio, search,
//!   `"Long Task"`, network, startup loading, framework worker pools, etc.).
//!
//! `core/base` owns the role state and lock-free work-set registries; the
//! game-facing hooks that register and enter engine work sets live in
//! `core/render` (`drawing::parallel`).
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

/// Thread ID of the OS main thread that started the process, 0 before bootstrap.
pub static MAIN_THREAD: AtomicU32 = AtomicU32::new(0);
/// Thread ID of the framework's simulation thread, 0 while none is running.
pub static SIM_THREAD: AtomicU32 = AtomicU32::new(0);

/// Exhaustive classification of threads in the EU4 + Harmony process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadRole {
    /// OS main thread (Win32 window, input, UI, Direct3D 9 presentation).
    Main,
    /// Engine `"Short Task"` worker executing a fork-join parallel work set
    /// dispatched from the OS main-thread domain.
    MainParallelWorker,
    /// Framework's dedicated single-player simulation thread.
    Simulation,
    /// Engine `"Short Task"` worker executing a fork-join parallel work set
    /// dispatched from the simulation domain.
    SimParallelWorker,
    /// Unrelated asynchronous background thread (audio, search, `"Long Task"`,
    /// network, startup loading, framework worker pools, etc.).
    Background,
}

impl ThreadRole {
    /// Whether this is the OS main thread itself.
    #[inline]
    pub const fn is_main(self) -> bool {
        matches!(self, Self::Main)
    }

    /// Whether this thread belongs to the OS main-thread execution domain
    /// (the main thread itself or a fork-join parallel worker it is waiting on).
    #[inline]
    pub const fn in_main_domain(self) -> bool {
        matches!(self, Self::Main | Self::MainParallelWorker)
    }

    /// Whether this is the dedicated simulation thread itself.
    #[inline]
    pub const fn is_simulation(self) -> bool {
        matches!(self, Self::Simulation)
    }

    /// Whether this thread belongs to the off-main simulation execution domain
    /// (the simulation thread itself or a fork-join parallel worker it is waiting on).
    #[inline]
    pub const fn in_simulation_domain(self) -> bool {
        matches!(self, Self::Simulation | Self::SimParallelWorker)
    }

    /// Whether this thread is allowed to execute sequential world logic
    /// (either the OS main thread or the dedicated simulation thread).
    #[inline]
    pub const fn is_sequential_world(self) -> bool {
        matches!(self, Self::Main | Self::Simulation)
    }

    /// Short log/diagnostic label for this thread role.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::MainParallelWorker => "main-worker",
            Self::Simulation => "sim",
            Self::SimParallelWorker => "sim-worker",
            Self::Background => "background",
        }
    }
}

/// Execution domain that owns a fork-join parallel work set (`0x1798a0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkSetDomain {
    /// Dispatched from [`ThreadRole::Main`] or a nested [`ThreadRole::MainParallelWorker`].
    Main,
    /// Dispatched from [`ThreadRole::Simulation`] or a nested [`ThreadRole::SimParallelWorker`].
    Simulation,
}

impl WorkSetDomain {
    const fn worker_role(self) -> ThreadRole {
        match self {
            Self::Main => ThreadRole::MainParallelWorker,
            Self::Simulation => ThreadRole::SimParallelWorker,
        }
    }

    const fn other(self) -> Self {
        match self {
            Self::Main => Self::Simulation,
            Self::Simulation => Self::Main,
        }
    }

    /// Maps a caller's [`ThreadRole`] to the work-set domain it dispatches into,
    /// or `None` for unrelated [`ThreadRole::Background`] threads.
    #[inline]
    pub const fn of_role(role: ThreadRole) -> Option<Self> {
        match role {
            ThreadRole::Main | ThreadRole::MainParallelWorker => Some(Self::Main),
            ThreadRole::Simulation | ThreadRole::SimParallelWorker => Some(Self::Simulation),
            ThreadRole::Background => None,
        }
    }
}

/// Returns the current Win32 OS thread ID.
#[inline]
pub fn thread_id() -> u32 {
    unsafe { GetCurrentThreadId() }
}

/// The thread that started the process, which runs the game's window, input,
/// interface and drawing.
#[inline]
pub fn main_thread() -> u32 {
    MAIN_THREAD.load(Ordering::Relaxed)
}

/// Whether the current thread is the OS main thread.
#[inline]
pub fn is_main_thread() -> bool {
    let main = MAIN_THREAD.load(Ordering::Relaxed);
    main != 0 && thread_id() == main
}

/// Records the active simulation thread's OS thread ID (0 when stopped).
pub fn set_sim_thread(id: u32) {
    SIM_THREAD.store(id, Ordering::Release);
}

/// The active simulation thread's OS thread ID (0 when stopped).
#[inline]
pub fn sim_thread() -> u32 {
    SIM_THREAD.load(Ordering::Acquire)
}

/// Whether the current thread is the framework's simulation thread.
#[inline]
pub fn is_sim_thread() -> bool {
    let id = SIM_THREAD.load(Ordering::Acquire);
    id != 0 && thread_id() == id
}

const CAPACITY: usize = 8;
const MAX_NESTING: usize = 8;

/// Lock-free fixed-capacity set of active work-set implementation pointers for
/// one [`WorkSetDomain`]. Keeping `Main` and `Simulation` in separate tables
/// ensures single-atomic-word linearizability and prevents clearing one domain
/// from ever disturbing the other.
struct SlotTable<const N: usize> {
    /// Upper-bound count of active entries. Incremented before claiming a slot
    /// and decremented after clearing a slot, so `active == 0` guarantees no
    /// slot holds an active entry.
    active: AtomicUsize,
    slots: [AtomicUsize; N],
    overflow_logged: AtomicBool,
}

impl<const N: usize> SlotTable<N> {
    const fn new() -> Self {
        Self { active: AtomicUsize::new(0), slots: [const { AtomicUsize::new(0) }; N], overflow_logged: AtomicBool::new(false) }
    }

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

    fn unregister(&self, impl_ptr: usize) {
        if impl_ptr == 0 || self.active.load(Ordering::Acquire) == 0 {
            return;
        }
        // Scan every slot (using a cheap relaxed pre-check before RMW) so even
        // a concurrent duplicate insertion is completely removed.
        for slot in &self.slots {
            if slot.load(Ordering::Relaxed) == impl_ptr && slot.compare_exchange(impl_ptr, 0, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                self.active.fetch_sub(1, Ordering::Release);
            }
        }
    }

    fn contains(&self, impl_ptr: usize) -> bool {
        if impl_ptr == 0 || self.active.load(Ordering::Acquire) == 0 {
            return false;
        }
        self.slots.iter().any(|slot| slot.load(Ordering::Acquire) == impl_ptr)
    }

    fn clear(&self) {
        if self.active.load(Ordering::Acquire) == 0 {
            return;
        }
        for slot in &self.slots {
            if slot.load(Ordering::Relaxed) != 0 && slot.swap(0, Ordering::AcqRel) != 0 {
                self.active.fetch_sub(1, Ordering::Release);
            }
        }
    }
}

struct WorkSetRegistry<const N: usize> {
    main: SlotTable<N>,
    sim: SlotTable<N>,
}

impl<const N: usize> WorkSetRegistry<N> {
    const fn new() -> Self {
        Self { main: SlotTable::new(), sim: SlotTable::new() }
    }

    fn table(&self, domain: WorkSetDomain) -> &SlotTable<N> {
        match domain {
            WorkSetDomain::Main => &self.main,
            WorkSetDomain::Simulation => &self.sim,
        }
    }

    fn register(&self, impl_ptr: usize, domain: WorkSetDomain) -> bool {
        if impl_ptr == 0 {
            return false;
        }
        // A fresh allocation from `0x17a070` proves any lingering entry for
        // `impl_ptr` in the opposite domain is stale; evict it first so an
        // allocator-reused address can never live in both domain tables at once.
        self.table(domain.other()).unregister(impl_ptr);
        self.table(domain).register(impl_ptr)
    }

    fn unregister(&self, impl_ptr: usize, domain: WorkSetDomain) {
        self.table(domain).unregister(impl_ptr);
    }

    fn unregister_any(&self, impl_ptr: usize) {
        self.sim.unregister(impl_ptr);
        self.main.unregister(impl_ptr);
    }

    fn contains_in(&self, impl_ptr: usize, domain: WorkSetDomain) -> bool {
        self.table(domain).contains(impl_ptr)
    }

    fn domain_of(&self, impl_ptr: usize) -> Option<WorkSetDomain> {
        if impl_ptr == 0 {
            return None;
        }
        if self.sim.contains(impl_ptr) {
            Some(WorkSetDomain::Simulation)
        } else if self.main.contains(impl_ptr) {
            Some(WorkSetDomain::Main)
        } else {
            None
        }
    }

    fn clear_domain(&self, domain: WorkSetDomain) {
        self.table(domain).clear();
    }

    fn clear_all(&self) {
        self.main.clear();
        self.sim.clear();
    }
}

static WORK_SETS: WorkSetRegistry<CAPACITY> = WorkSetRegistry::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WorkerEntry {
    impl_ptr: usize,
    domain: WorkSetDomain,
}

struct WorkerStack {
    depth: Cell<usize>,
    entries: [Cell<Option<WorkerEntry>>; MAX_NESTING],
}

impl WorkerStack {
    const fn new() -> Self {
        Self { depth: Cell::new(0), entries: [const { Cell::new(None) }; MAX_NESTING] }
    }

    fn push(&self, entry: WorkerEntry) {
        let d = self.depth.get();
        if d < MAX_NESTING {
            self.entries[d].set(Some(entry));
        }
        self.depth.set(d + 1);
    }

    fn pop(&self) {
        let d = self.depth.get().saturating_sub(1);
        self.depth.set(d);
        if d < MAX_NESTING {
            self.entries[d].set(None);
        }
    }

    fn top(&self) -> Option<WorkerEntry> {
        let d = self.depth.get();
        if d == 0 {
            return None;
        }
        self.entries[(d - 1).min(MAX_NESTING - 1)].get()
    }
}

thread_local! {
    static WORKER_STACK: WorkerStack = const { WorkerStack::new() };
}

/// RAII guard marking the current pool worker thread as executing a fork-join
/// work set for a specific [`WorkSetDomain`] until dropped.
pub struct WorkSetWorkerGuard {
    _private: (),
}

impl Drop for WorkSetWorkerGuard {
    fn drop(&mut self) {
        WORKER_STACK.with(WorkerStack::pop);
    }
}

/// Registers an active fork-join work-set implementation pointer for `domain`.
/// Logs once per domain if the fixed table is full.
pub fn register_work_set(impl_ptr: usize, domain: WorkSetDomain) -> bool {
    let ok = WORK_SETS.register(impl_ptr, domain);
    if !ok && impl_ptr != 0 && !WORK_SETS.table(domain).overflow_logged.swap(true, Ordering::Relaxed) {
        let label = match domain {
            WorkSetDomain::Main => "main-thread",
            WorkSetDomain::Simulation => "simulation",
        };
        crate::log!("threads: more than {CAPACITY} concurrent {label} parallel work sets active; excess workers are not tracked");
    }
    ok
}

/// Unregisters a finished fork-join work-set implementation pointer from `domain`.
pub fn unregister_work_set(impl_ptr: usize, domain: WorkSetDomain) {
    WORK_SETS.unregister(impl_ptr, domain);
}

/// Unregisters a finished fork-join work-set implementation pointer regardless
/// of which domain allocated it (both tables short-circuit when `active == 0`).
pub fn unregister_work_set_any(impl_ptr: usize) {
    WORK_SETS.unregister_any(impl_ptr);
}

/// Clears all tracked work sets belonging to `domain` without disturbing the
/// other domain (safety belt at simulation job end).
pub fn clear_work_sets(domain: WorkSetDomain) {
    WORK_SETS.clear_domain(domain);
}

/// Clears all tracked work sets across both domains (shutdown).
pub fn clear_all_work_sets() {
    WORK_SETS.clear_all();
}

/// Enters a `"Short Task"` worker invocation (`0x17a200`) for `impl_ptr`.
/// Returns a [`WorkSetWorkerGuard`] if `impl_ptr` belongs to an active
/// [`WorkSetDomain::Main`] or [`WorkSetDomain::Simulation`] work set.
pub fn enter_work_set_worker(impl_ptr: usize) -> Option<WorkSetWorkerGuard> {
    let domain = WORK_SETS.domain_of(impl_ptr)?;
    WORKER_STACK.with(|s| s.push(WorkerEntry { impl_ptr, domain }));
    Some(WorkSetWorkerGuard { _private: () })
}

fn classify_role(tid: u32, main_tid: u32, sim_tid: u32, worker_domain: Option<WorkSetDomain>) -> ThreadRole {
    if main_tid != 0 && tid == main_tid {
        ThreadRole::Main
    } else if sim_tid != 0 && tid == sim_tid {
        ThreadRole::Simulation
    } else if let Some(domain) = worker_domain {
        domain.worker_role()
    } else {
        ThreadRole::Background
    }
}

/// Classifies the calling thread into its [`ThreadRole`].
///
/// Fast path:
/// - OS main thread: one `GetCurrentThreadId` + one relaxed atomic load.
/// - Unrelated background threads: + one thread-local read returning `None`
///   (zero shared-table atomic loads).
/// - Active parallel workers: verifies the thread-local work set is still
///   registered in its domain table, so workers lingering in the `0x17a200`
///   epilogue after `0x179e90` returns immediately revert to `Background`.
#[inline]
pub fn current_thread_role() -> ThreadRole {
    let tid = thread_id();
    let main_tid = MAIN_THREAD.load(Ordering::Relaxed);
    if main_tid != 0 && tid == main_tid {
        return ThreadRole::Main;
    }
    let sim_tid = SIM_THREAD.load(Ordering::Acquire);
    if sim_tid != 0 && tid == sim_tid {
        return ThreadRole::Simulation;
    }
    let worker_domain = WORKER_STACK.with(WorkerStack::top).and_then(|entry| WORK_SETS.contains_in(entry.impl_ptr, entry.domain).then_some(entry.domain));
    classify_role(tid, main_tid, sim_tid, worker_domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_role_covers_all_five_roles_priority_and_zero_main_in_tests() {
        assert_eq!(classify_role(10, 10, 20, None), ThreadRole::Main);
        assert_eq!(classify_role(20, 10, 20, None), ThreadRole::Simulation);
        // Primary roles always take precedence even if a worker guard is active.
        assert_eq!(classify_role(10, 10, 20, Some(WorkSetDomain::Simulation)), ThreadRole::Main);
        assert_eq!(classify_role(20, 10, 20, Some(WorkSetDomain::Main)), ThreadRole::Simulation);
        assert_eq!(classify_role(30, 10, 20, Some(WorkSetDomain::Main)), ThreadRole::MainParallelWorker);
        assert_eq!(classify_role(31, 10, 20, Some(WorkSetDomain::Simulation)), ThreadRole::SimParallelWorker);
        assert_eq!(classify_role(40, 10, 20, None), ThreadRole::Background);
        // When MAIN_THREAD is 0 (before bootstrap / in unit tests), arbitrary
        // threads are never misclassified as Main.
        assert_eq!(classify_role(40, 0, 0, None), ThreadRole::Background);
        assert_eq!(classify_role(40, 0, 0, Some(WorkSetDomain::Simulation)), ThreadRole::SimParallelWorker);
    }

    #[test]
    fn role_predicates_and_labels_are_mutually_consistent() {
        let cases = [
            (ThreadRole::Main, true, true, false, false, true, "main"),
            (ThreadRole::MainParallelWorker, false, true, false, false, false, "main-worker"),
            (ThreadRole::Simulation, false, false, true, true, true, "sim"),
            (ThreadRole::SimParallelWorker, false, false, false, true, false, "sim-worker"),
            (ThreadRole::Background, false, false, false, false, false, "background"),
        ];
        for (role, is_main, in_main, is_sim, in_sim, is_seq, label) in cases {
            assert_eq!(role.is_main(), is_main, "{role:?}");
            assert_eq!(role.in_main_domain(), in_main, "{role:?}");
            assert_eq!(role.is_simulation(), is_sim, "{role:?}");
            assert_eq!(role.in_simulation_domain(), in_sim, "{role:?}");
            assert_eq!(role.is_sequential_world(), is_seq, "{role:?}");
            assert_eq!(role.label(), label, "{role:?}");
        }
        assert_eq!(WorkSetDomain::of_role(ThreadRole::Main), Some(WorkSetDomain::Main));
        assert_eq!(WorkSetDomain::of_role(ThreadRole::MainParallelWorker), Some(WorkSetDomain::Main));
        assert_eq!(WorkSetDomain::of_role(ThreadRole::Simulation), Some(WorkSetDomain::Simulation));
        assert_eq!(WorkSetDomain::of_role(ThreadRole::SimParallelWorker), Some(WorkSetDomain::Simulation));
        assert_eq!(WorkSetDomain::of_role(ThreadRole::Background), None);
    }

    #[test]
    fn registry_isolates_main_and_simulation_domains_and_handles_capacity() {
        let reg: WorkSetRegistry<2> = WorkSetRegistry::new();
        assert_eq!(reg.domain_of(0), None);
        assert!(!reg.register(0, WorkSetDomain::Simulation));

        assert!(reg.register(0x1000, WorkSetDomain::Main));
        assert!(reg.register(0x1000, WorkSetDomain::Main), "duplicate register is idempotent");
        assert!(reg.register(0x2000, WorkSetDomain::Simulation));
        assert!(reg.register(0x3000, WorkSetDomain::Simulation));
        assert!(!reg.register(0x4000, WorkSetDomain::Simulation), "simulation table full");
        // Main table still has room independently of Simulation table.
        assert!(reg.register(0x5000, WorkSetDomain::Main));

        assert_eq!(reg.domain_of(0x1000), Some(WorkSetDomain::Main));
        assert_eq!(reg.domain_of(0x2000), Some(WorkSetDomain::Simulation));

        // Clearing Simulation leaves Main untouched.
        reg.clear_domain(WorkSetDomain::Simulation);
        assert_eq!(reg.domain_of(0x2000), None);
        assert_eq!(reg.domain_of(0x3000), None);
        assert_eq!(reg.domain_of(0x1000), Some(WorkSetDomain::Main));
        assert_eq!(reg.domain_of(0x5000), Some(WorkSetDomain::Main));
        assert_eq!(reg.sim.active.load(Ordering::Acquire), 0);

        // Cross-domain register evicts any stale entry for a reused heap block
        // from the opposite domain so it can never live in both tables at once.
        assert!(reg.register(0x1000, WorkSetDomain::Simulation));
        assert_eq!(reg.domain_of(0x1000), Some(WorkSetDomain::Simulation));
        assert!(!reg.main.contains(0x1000));
        assert!(reg.register(0x1000, WorkSetDomain::Main));
        assert_eq!(reg.domain_of(0x1000), Some(WorkSetDomain::Main));
        assert!(!reg.sim.contains(0x1000));

        reg.unregister_any(0x1000);
        assert_eq!(reg.domain_of(0x1000), None);
        assert_eq!(reg.domain_of(0x5000), Some(WorkSetDomain::Main));

        reg.clear_all();
        assert_eq!(reg.main.active.load(Ordering::Acquire), 0);
        assert_eq!(reg.sim.active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn worker_stack_preserves_push_pop_symmetry_past_max_nesting() {
        let stack = WorkerStack::new();
        assert_eq!(stack.top(), None);
        for i in 1..=(MAX_NESTING + 3) {
            stack.push(WorkerEntry { impl_ptr: i * 0x100, domain: WorkSetDomain::Simulation });
            let expected = i.min(MAX_NESTING) * 0x100;
            assert_eq!(stack.top().map(|e| e.impl_ptr), Some(expected));
        }
        // Popping overflowed levels preserves the MAX_NESTING-th entry until
        // depth drops back into range.
        for _ in 0..3 {
            stack.pop();
            assert_eq!(stack.top().map(|e| e.impl_ptr), Some(MAX_NESTING * 0x100));
        }
        for remaining in (1..MAX_NESTING).rev() {
            stack.pop();
            assert_eq!(stack.top().map(|e| e.impl_ptr), Some(remaining * 0x100));
        }
        stack.pop();
        assert_eq!(stack.top(), None);
    }

    #[test]
    fn worker_guard_tracks_both_domains_nesting_and_epilogue_disarm() {
        static GLOBAL_WORK_SETS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        struct ClearOnDrop;
        impl Drop for ClearOnDrop {
            fn drop(&mut self) {
                clear_all_work_sets();
            }
        }
        let _lock = GLOBAL_WORK_SETS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _cleanup = ClearOnDrop;
        clear_all_work_sets();
        let main_set = 0xaaaa_1000usize;
        let sim_set = 0xbbbb_2000usize;
        let nested_sim_set = 0xbbbb_3000usize;
        let unknown_set = 0xcccc_4000usize;

        assert!(register_work_set(main_set, WorkSetDomain::Main));
        assert!(register_work_set(sim_set, WorkSetDomain::Simulation));
        assert!(register_work_set(nested_sim_set, WorkSetDomain::Simulation));

        // Unrelated background thread never matches.
        let bg = std::thread::spawn(current_thread_role).join().unwrap();
        assert_eq!(bg, ThreadRole::Background);

        // Unregistered work set returns None and keeps Background role.
        let unreg = std::thread::spawn(move || {
            assert!(enter_work_set_worker(unknown_set).is_none());
            current_thread_role()
        })
        .join()
        .unwrap();
        assert_eq!(unreg, ThreadRole::Background);

        // Main-domain parallel worker sees MainParallelWorker and is unaffected
        // when Simulation domain is cleared.
        let main_worker = std::thread::spawn(move || {
            let _g = enter_work_set_worker(main_set).expect("main work set registered");
            let before_sim_clear = current_thread_role();
            clear_work_sets(WorkSetDomain::Simulation);
            let after_sim_clear = current_thread_role();
            (before_sim_clear, after_sim_clear)
        })
        .join()
        .unwrap();
        assert_eq!(main_worker, (ThreadRole::MainParallelWorker, ThreadRole::MainParallelWorker));

        // Re-register simulation sets and verify nested guard + epilogue disarm.
        assert!(register_work_set(sim_set, WorkSetDomain::Simulation));
        assert!(register_work_set(nested_sim_set, WorkSetDomain::Simulation));
        let sim_worker = std::thread::spawn(move || {
            let _outer = enter_work_set_worker(sim_set).expect("outer sim set");
            assert_eq!(current_thread_role(), ThreadRole::SimParallelWorker);
            {
                let _inner = enter_work_set_worker(nested_sim_set).expect("inner sim set");
                assert_eq!(current_thread_role(), ThreadRole::SimParallelWorker);
                unregister_work_set(nested_sim_set, WorkSetDomain::Simulation);
                assert_eq!(current_thread_role(), ThreadRole::Background, "unregistered top work set disarms epilogue immediately");
            }
            assert_eq!(current_thread_role(), ThreadRole::SimParallelWorker, "outer sim work set resumes after inner pops");
            unregister_work_set(sim_set, WorkSetDomain::Simulation);
            assert_eq!(current_thread_role(), ThreadRole::Background);
            current_thread_role()
        })
        .join()
        .unwrap();
        assert_eq!(sim_worker, ThreadRole::Background);

        clear_all_work_sets();
    }
}
