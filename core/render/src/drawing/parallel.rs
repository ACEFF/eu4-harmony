//! Game hooks that report EU4's fork-join `"Short Task"` parallel work sets
//! (`0x1798a0` -> `0x17a070` / `0x17a200` / `0x179e90`) to
//! [`eu4_harmony_core_base::threads`].
//!
//! Both the OS main thread (`0xe0fe50`, `0x10a74c0`, `0x169bd80`) and the
//! simulation thread (`0x77e9e0` -> `0x2f2f20`, etc.) dispatch parallel stages
//! through these exact entry points. Recording the owning [`WorkSetDomain`] at
//! allocation (`0x17a070`), entering the worker guard in `0x17a200`, and
//! unregistering on join (`0x179e90`) lets every crate classify `"Short Task"`
//! pool workers into [`ThreadRole::MainParallelWorker`] or
//! [`ThreadRole::SimParallelWorker`] while excluding unrelated asynchronous
//! background threads (`AudioUpdateThread`, SDL audio, search, `"Long Task"`).
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_base::threads::{current_thread_role, enter_work_set_worker, register_work_set, unregister_work_set, WorkSetDomain};
use eu4_harmony_core_native::points::{Function, Point};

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
    if !out.is_null() {
        if let Some(domain) = WorkSetDomain::of_role(current_thread_role()) {
            let impl_ptr = unsafe { *out };
            register_work_set(impl_ptr, domain);
        }
    }
    ret
}

#[called_by_game]
unsafe extern "C" fn work_set_wait_hook(work_set: usize) {
    let tracked = if work_set != 0 {
        WorkSetDomain::of_role(current_thread_role()).and_then(|domain| {
            let impl_ptr = eu4_harmony_core_native::hooked_memory().ptr(work_set + WORK_SET_IMPL_OFF).unwrap_or(0);
            (impl_ptr != 0).then_some((impl_ptr, domain))
        })
    } else {
        None
    };
    struct Unregister(Option<(usize, WorkSetDomain)>);
    impl Drop for Unregister {
        fn drop(&mut self) {
            if let Some((impl_ptr, domain)) = self.0 {
                unregister_work_set(impl_ptr, domain);
            }
        }
    }
    let _guard = Unregister(tracked);
    unsafe { ORIGINAL_WORK_SET_WAIT.get()(work_set) };
}

#[called_by_game]
unsafe extern "C" fn work_set_worker_hook(arg: *const usize) {
    let impl_ptr = if arg.is_null() { 0 } else { unsafe { *arg } };
    let _guard = enter_work_set_worker(impl_ptr);
    unsafe { ORIGINAL_WORK_SET_WORKER.get()(arg) };
}
