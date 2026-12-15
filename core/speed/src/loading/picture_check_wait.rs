//! Eliminates the busy-spin polling loop in the startup modifier-picture
//! verification worker (`0x8d80d0`).
//!
//! During database loading (`0x208620`), EU4 spawns a worker task (`0x8effc0`
//! -> `0x8d80d0`) that pops modifier definitions from a mutex-protected queue
//! (`[0x23580a0]`, count at `[0x23580bc]`, done flag at `[0x2358148]`) and
//! checks that each referenced picture exists. Whenever the queue is empty and
//! `done == 0`, vanilla `0x8d80d0` unlocks the mutex and immediately jumps
//! back (`0x8d8155: je 0x8d8100`) to re-acquire it in a tight loop, burning an
//! entire CPU core across the entire database phase (5–22 s on large mods) and
//! hammering `AcquireSRWLockExclusive`.
//!
//! There is only one producer (`0x8f0270`) and one finisher (`0x8f0350`). This
//! speed-up parks the worker on a `Condvar` with a short bounded timeout
//! whenever `0x8d80d0` observes an empty queue, and wakes it immediately when
//! `0x8f0270` pushes an item or `0x8f0350` starts shutting the worker down.
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Inside `0x8d80d0`: top of the mutex-acquire loop.
const POLL_LOOP: usize = 0x8d8100;
/// Inside `0x8d80d0`: `test rsi, rsi; mov rax, [rbp+0x67]; je 0x8d8100` (9 bytes).
const EMPTY_CHECK: usize = 0x8d814e;
/// Inside `0x8d80d0`: first instruction when `rsi != 0` (item popped).
const PROCESS_ITEM: usize = 0x8d8157;
/// Only producer pushing modifier records onto `[0x23580a0]`'s queue.
const PUSH_ITEM: usize = 0x8f0270;
/// Only finisher setting `[0x2358148] = 1` and waiting for `0x8d80d0`.
const FINISH_QUEUE: usize = 0x8f0350;

const QUEUE_COUNT: usize = 0x23580bc;
const QUEUE_DONE: usize = 0x2358148;

const WAIT_TIMEOUT: Duration = Duration::from_millis(2);

struct WaitState {
    seq: u64,
    finishing: bool,
}

static WAIT_LOCK: Mutex<WaitState> = Mutex::new(WaitState { seq: 0, finishing: false });
static WAIT_CV: Condvar = Condvar::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("picture-check-wait", "loading", points, false);

fn wake() {
    let mut state = WAIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    state.seq = state.seq.wrapping_add(1);
    WAIT_CV.notify_all();
}

fn on_push_end(_: &mut Call) {
    wake();
}

fn on_finish_begin(_: &mut Call) {
    let mut state = WAIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    state.finishing = true;
    state.seq = state.seq.wrapping_add(1);
    WAIT_CV.notify_all();
}

fn on_finish_end(_: &mut Call) {
    let mut state = WAIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    state.finishing = false;
}

unsafe fn wait_for_work() {
    let m = eu4_harmony_core_native::hooked_memory();
    let count = AtomicI32::from_ptr(m.at(QUEUE_COUNT) as *mut i32);
    let done = AtomicU8::from_ptr(m.at(QUEUE_DONE) as *mut u8);
    let guard = WAIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if guard.finishing || count.load(Ordering::Acquire) != 0 || done.load(Ordering::Acquire) != 0 {
        return;
    }
    let _ = WAIT_CV.wait_timeout(guard, WAIT_TIMEOUT).unwrap_or_else(|e| e.into_inner());
}

mid_hook! {
    EMPTY_CHECK_HOOK(ctx) -> Poll = POLL_LOOP, Work = PROCESS_ITEM => {
        let empty = ctx.rsi == 0;
        if empty {
            unsafe { wait_for_work() };
        }
        ctx.rax = unsafe { *(ctx.frame_addr(0x67) as *const usize) };
        if empty { Exit::Poll } else { Exit::Work }
    }
}

fn points() -> Vec<Point> {
    vec![
        Point::keep(POLL_LOOP, "48 8b 18 40 32 ff 48 8b 0b e8 be b8 13 01", "picture-check worker poll loop"),
        Point::mid_hook(EMPTY_CHECK, "48 85 f6 48 8b 45 67 74 a9", "picture-check worker empty-queue branch", &EMPTY_CHECK_HOOK),
        Point::keep(PROCESS_ITEM, "33 ff 44 8b ef 48 8b 86 e8 00 00 00", "picture-check worker processes popped item"),
        Point::observe(PUSH_ITEM, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 30 48 8b f1", "picture-check queue push", 1, None, Some(on_push_end)),
        Point::keep(0x8f02acusize, "8b 05 0a 7e a6 01", "picture-check queue push reads count").uses(&[QUEUE_COUNT]),
        Point::observe(
            FINISH_QUEUE,
            "48 8b c4 48 89 58 10 48 89 78 18 55 48 8d 68 a8 48 81 ec 50 01 00",
            "picture-check queue finish",
            0,
            Some(on_finish_begin),
            Some(on_finish_end),
        ),
        Point::keep(0x8f038dusize, "c6 05 b4 7d a6 01 01", "picture-check queue finish sets done").uses(&[QUEUE_DONE]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_increments_sequence_without_blocking() {
        let before = WAIT_LOCK.lock().unwrap().seq;
        wake();
        let after = WAIT_LOCK.lock().unwrap().seq;
        assert_eq!(after, before.wrapping_add(1));
    }
}
