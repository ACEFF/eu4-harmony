//! Event-based waiting for exhausted parallel work sets (`0x179e90` / `0x17a200`,
//! `docs/game/day/threads.md`).
//!
//! When the thread waiting in `0x179e90` sees `work->exhausted == 1` (all items
//! have been claimed, so the waiter can no longer help), the game loops tightly
//! cloning and releasing the shared work-set control block (`lock inc [rbx+8]` /
//! `lock xadd [rbx+8], -1`) until every in-flight worker finishes. On late-game
//! AI stages this burns an entire fraction of a CPU core in pure cache-line
//! contention while a single straggler country finishes.
//!
//! Replacing the exhausted branch at `0x179f16` with a brief polite spin
//! (`spin_loop` without touching the refcount) followed by a `Condvar` wait
//! woken directly at the two worker completion writes (`0x17a270` when the
//! final item increments `*done_count`, and `0x17a2e6` when an optional
//! completion callback finishes) keeps short work sets free of kernel waits
//! while yielding the CPU cleanly during straggler tails, independent of
//! `drawing-thread`.
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::sync::{
    atomic::{AtomicI32, AtomicU8, AtomicUsize, Ordering},
    Condvar, Mutex,
};
use std::time::Duration;

/// Exhausted-flag check inside `0x179e90` (after taking the local `shared_ptr`
/// reference so the work-set control block stays alive throughout the wait).
const WAIT_EXHAUSTED_SITE: usize = 0x179f16;
/// Resume target when `work->exhausted != 1` (waiter helps claim and run items).
const WAIT_HELP_RESUME: usize = 0x179f30;
/// Resume target when `work->exhausted == 1` (releases local `shared_ptr` ref
/// and loops back to the completion check at `0x179eb3`).
const WAIT_RELEASE_RESUME: usize = 0x17a007;

/// Worker done-count increment inside `0x17a200` (`lock xadd [done_count], 1`).
const WORKER_DONE_SITE: usize = 0x17a270;
const WORKER_DONE_RESUME: usize = 0x17a280;
/// Worker callback-done store inside `0x17a200` (`mov dword ptr [cb_done], 1`).
const WORKER_CB_DONE_SITE: usize = 0x17a2e6;
const WORKER_CB_DONE_RESUME: usize = 0x17a2f4;

/// Offsets inside the `0xc0`-byte parallel work-set implementation allocated by `0x17a070`.
const WORK_CALLBACK: usize = 0x38;
const WORK_DONE_COUNT_PTR: usize = 0x48;
const WORK_EXHAUSTED: usize = 0x50;
const WORK_CALLBACK_DONE_PTR: usize = 0x58;
const WORK_END_IDX: usize = 0xa8;

/// Brief spin count (~5-15 us depending on CPU `PAUSE` latency) before parking
/// on the condition variable, avoiding OS sleep overhead on tiny work sets.
const SPIN_ITERS: u32 = 256;
/// Safety timeout for the condition-variable wait in case an unforeseen path
/// finishes a work set without passing through `0x17a270` / `0x17a2e6`.
const SAFETY_TIMEOUT: Duration = Duration::from_millis(2);
/// Power-of-two stripe count isolating concurrent work sets (e.g. OS main-thread
/// animation/alert sweeps vs simulation-thread AI stages).
const PARK_STRIPES: usize = 8;

struct WaitPark {
    active_waiters: AtomicUsize,
    mutex: Mutex<()>,
    cvar: Condvar,
}

impl WaitPark {
    const fn new() -> Self {
        Self { active_waiters: AtomicUsize::new(0), mutex: Mutex::new(()), cvar: Condvar::new() }
    }

    /// Wakes parked waiters on this stripe.
    ///
    /// Callers must publish completion state with `Ordering::SeqCst` before
    /// calling `notify` so the Dekker protocol with `active_waiters` and
    /// `is_done` (`Ordering::SeqCst`) cannot lose a wakeup.
    #[inline]
    fn notify(&self) {
        if self.active_waiters.load(Ordering::SeqCst) != 0 {
            let _guard = self.mutex.lock().unwrap_or_else(|e| e.into_inner());
            self.cvar.notify_all();
        }
    }

    fn wait_until(&self, is_done: impl FnMut() -> bool) {
        self.wait_until_with_timeout(SAFETY_TIMEOUT, is_done);
    }

    fn wait_until_with_timeout(&self, timeout: Duration, mut is_done: impl FnMut() -> bool) {
        for _ in 0..SPIN_ITERS {
            if is_done() {
                return;
            }
            std::hint::spin_loop();
        }

        struct ActiveGuard<'a>(&'a AtomicUsize);
        impl Drop for ActiveGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        self.active_waiters.fetch_add(1, Ordering::SeqCst);
        let _guard = ActiveGuard(&self.active_waiters);

        let mut lock = self.mutex.lock().unwrap_or_else(|e| e.into_inner());
        while !is_done() {
            let (next, _) = self.cvar.wait_timeout(lock, timeout).unwrap_or_else(|e| e.into_inner());
            lock = next;
        }
    }
}

static WAIT_PARKS: [WaitPark; PARK_STRIPES] = [const { WaitPark::new() }; PARK_STRIPES];

#[inline]
fn park_for(work: usize) -> &'static WaitPark {
    &WAIT_PARKS[(work >> 6) & (PARK_STRIPES - 1)]
}

/// Exact completion predicate from `0x179eb3..0x179ede`:
/// `(work->cb == 0 || *work->cb_done != 0) && (*work->done_count >= work->end_idx)`.
///
/// Uses `Ordering::SeqCst` loads to participate in the Dekker total order with
/// `active_waiters` and the worker completion writes in `0x17a270`/`0x17a2e6`.
#[inline]
unsafe fn is_work_done(work: usize) -> bool {
    let cb = unsafe { *((work + WORK_CALLBACK) as *const usize) };
    if cb != 0 {
        let cb_done_ptr = unsafe { *((work + WORK_CALLBACK_DONE_PTR) as *const *const AtomicI32) };
        if cb_done_ptr.is_null() || unsafe { (*cb_done_ptr).load(Ordering::SeqCst) } == 0 {
            return false;
        }
    }
    let done_ptr = unsafe { *((work + WORK_DONE_COUNT_PTR) as *const *const AtomicI32) };
    let end_idx = unsafe { *((work + WORK_END_IDX) as *const i32) };
    !done_ptr.is_null() && unsafe { (*done_ptr).load(Ordering::SeqCst) } >= end_idx
}

mid_hook! {
    WAIT_EXHAUSTED_HOOK(ctx) -> Help = WAIT_HELP_RESUME, Release = WAIT_RELEASE_RESUME => {
        let work = ctx.rax;
        if work != 0 && unsafe { (*((work + WORK_EXHAUSTED) as *const AtomicU8)).load(Ordering::Acquire) } == 1 {
            park_for(work).wait_until(|| unsafe { is_work_done(work) });
            Exit::Release
        } else {
            Exit::Help
        }
    }
}

mid_hook! {
    WORKER_DONE_HOOK(ctx) -> Done = WORKER_DONE_RESUME => {
        let work = unsafe { *(ctx.rbx as *const usize) };
        if work != 0 {
            let done_ptr = unsafe { *((work + WORK_DONE_COUNT_PTR) as *const *const AtomicI32) };
            if !done_ptr.is_null() {
                let prev = unsafe { (*done_ptr).fetch_add(1, Ordering::SeqCst) };
                let end_idx = unsafe { *((work + WORK_END_IDX) as *const i32) };
                if prev.saturating_add(1) >= end_idx && unsafe { is_work_done(work) } {
                    park_for(work).notify();
                }
            }
        }
        Exit::Done
    }
}

mid_hook! {
    WORKER_CB_DONE_HOOK(ctx) -> Done = WORKER_CB_DONE_RESUME => {
        let work = unsafe { *(ctx.rbx as *const usize) };
        if work != 0 {
            let cb_done_ptr = unsafe { *((work + WORK_CALLBACK_DONE_PTR) as *const *const AtomicI32) };
            if !cb_done_ptr.is_null() {
                unsafe { (*cb_done_ptr).store(1, Ordering::SeqCst) };
                if unsafe { is_work_done(work) } {
                    park_for(work).notify();
                }
            }
        }
        Exit::Done
    }
}

/// Replaces the refcount-bouncing spin loop in `0x179e90` with a brief polite
/// spin and a `Condvar` wait woken when workers complete the final item or
/// completion callback inside `0x17a200`.
pub const SPEED_UP: SpeedUp = SpeedUp::new("parallel-wait", "frames", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(
            WAIT_EXHAUSTED_SITE,
            "0f b6 40 50 3c 01 75 12 e9 e4 00 00 00 0f 1f 40 00",
            "parallel work set wait checks exhausted flag",
            &WAIT_EXHAUSTED_HOOK,
        )
        .uses(&[WORK_EXHAUSTED]),
        Point::keep(WAIT_HELP_RESUME, "48 8b 4c 24 20 b8 01 00 00 00 f0 0f c1 41 44", "parallel work set wait claims next item"),
        Point::keep(WAIT_RELEASE_RESUME, "48 85 db 0f 84 a3 fe ff ff b8 ff ff ff ff f0 0f c1 43 08", "parallel work set wait releases shared_ptr ref"),
        Point::keep(0x179eb7, "48 83 78 38 00", "parallel work set completion callback field").uses(&[WORK_CALLBACK]),
        Point::keep(0x179ebe, "48 8b 40 58", "parallel work set callback-done pointer field").uses(&[WORK_CALLBACK_DONE_PTR]),
        Point::keep(0x179ecd, "48 8b 40 48", "parallel work set done-count pointer field").uses(&[WORK_DONE_COUNT_PTR]),
        Point::keep(0x179ed8, "3b 88 a8 00 00 00", "parallel work set end-index field").uses(&[WORK_END_IDX]),
        Point::mid_hook(
            WORKER_DONE_SITE,
            "48 8b 03 48 8b 48 48 b8 01 00 00 00 f0 0f c1 01",
            "parallel work set worker increments done count",
            &WORKER_DONE_HOOK,
        )
        .uses(&[WORK_DONE_COUNT_PTR]),
        Point::keep(WORKER_DONE_RESUME, "48 8b 03 48 8b 40 60 8b 08 90 85 c9", "parallel work set worker checks cancel after done increment"),
        Point::mid_hook(
            WORKER_CB_DONE_SITE,
            "48 8b 03 48 8b 40 58 90 c7 00 01 00 00 00",
            "parallel work set worker marks completion callback done",
            &WORKER_CB_DONE_HOOK,
        )
        .uses(&[WORK_CALLBACK_DONE_PTR]),
        Point::keep(WORKER_CB_DONE_RESUME, "48 8b 7b 08 48 85 ff 74 2c", "parallel work set worker releases control block"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::Instant;

    #[test]
    fn wait_park_returns_immediately_when_already_done() {
        let park = WaitPark::new();
        let mut checks = 0u32;
        park.wait_until(|| {
            checks += 1;
            true
        });
        assert_eq!(checks, 1);
        assert_eq!(park.active_waiters.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn wait_park_wakes_promptly_from_worker_notification() {
        let park = Arc::new(WaitPark::new());
        let done = Arc::new(AtomicI32::new(0));
        let ready = Arc::new(Barrier::new(2));

        let worker_park = Arc::clone(&park);
        let worker_done = Arc::clone(&done);
        let worker_ready = Arc::clone(&ready);
        let handle = thread::spawn(move || {
            worker_ready.wait();
            thread::sleep(Duration::from_millis(10));
            worker_done.store(1, Ordering::SeqCst);
            worker_park.notify();
        });

        ready.wait();
        let start = Instant::now();
        // Use a 5 s timeout so this test fails if `notify()` did not wake the waiter.
        park.wait_until_with_timeout(Duration::from_secs(5), || done.load(Ordering::SeqCst) != 0);
        assert!(start.elapsed() < Duration::from_millis(500), "waiter took {:?} instead of waking promptly", start.elapsed());
        assert_eq!(done.load(Ordering::SeqCst), 1);
        assert_eq!(park.active_waiters.load(Ordering::SeqCst), 0);
        handle.join().unwrap();
    }

    #[test]
    fn wait_park_handles_concurrent_waiters_without_lost_wakeups() {
        let park = Arc::new(WaitPark::new());
        for _ in 0..32 {
            let d1 = Arc::new(AtomicI32::new(0));
            let d2 = Arc::new(AtomicI32::new(0));

            let p1 = Arc::clone(&park);
            let f1 = Arc::clone(&d1);
            let w1 = thread::spawn(move || p1.wait_until_with_timeout(Duration::from_secs(5), || f1.load(Ordering::SeqCst) != 0));

            let p2 = Arc::clone(&park);
            let f2 = Arc::clone(&d2);
            let w2 = thread::spawn(move || p2.wait_until_with_timeout(Duration::from_secs(5), || f2.load(Ordering::SeqCst) != 0));

            d1.store(1, Ordering::SeqCst);
            park.notify();
            d2.store(1, Ordering::SeqCst);
            park.notify();

            w1.join().unwrap();
            w2.join().unwrap();
        }
        assert_eq!(park.active_waiters.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn is_work_done_checks_both_done_count_and_optional_callback() {
        #[repr(C, align(8))]
        struct FakeWork {
            raw: [u8; 0xc0],
        }
        let mut work = FakeWork { raw: [0; 0xc0] };
        let base = work.raw.as_mut_ptr() as usize;
        let done_count = AtomicI32::new(3);
        let cb_done = AtomicI32::new(0);
        unsafe {
            *((base + WORK_DONE_COUNT_PTR) as *mut *const AtomicI32) = &done_count;
            *((base + WORK_CALLBACK_DONE_PTR) as *mut *const AtomicI32) = &cb_done;
            *((base + WORK_END_IDX) as *mut i32) = 4;
            *((base + WORK_CALLBACK) as *mut usize) = 0;
        }
        assert!(!unsafe { is_work_done(base) });

        done_count.store(4, Ordering::SeqCst);
        assert!(unsafe { is_work_done(base) });

        // With a completion callback installed, `cb_done` must also be non-zero.
        unsafe { *((base + WORK_CALLBACK) as *mut usize) = 0x1234 };
        assert!(!unsafe { is_work_done(base) });

        cb_done.store(1, Ordering::SeqCst);
        assert!(unsafe { is_work_done(base) });
    }
}
