//! L1 UI window slide animations (`CWindow::Update`, `0x1546ac0`).
//!
//! Sliding panels in EU4 register on the idler's per-frame window list at
//! `idler + 0x90` (`0x6ecbd0`), which `0x6ea380` walks once per full/L2 frame
//! using `min(0.1, [idler + 0x310])`. Under Speed 5, full frames arrive only
//! once per game day (~20 fps), leaving panel open/close slides choppy even
//! while L1 draws the map at 144 fps.
//!
//! On each L1 frame, [`advance_l1`] walks `idler + 0x90` under
//! `PresentationLock` and advances every active `CWindow` slide strictly on
//! its pure easing path (`elapsed + step <= duration`), which only computes
//! easing math and moves the window's scene node via `0x15472e0` without
//! reading world state, running completion callbacks, or hiding the window.
//! [`DtOverrideGuard`] overrides `0x6ea380`'s `dt` on full and L2 frames with the
//! matching wall-clock delta since the last L1/L2/full step so slides progress
//! at uniform wall-clock speed and complete cleanly under `WorldGate`.
use super::staged::{DtOverrideGuard, WallClockDt};
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::gui::functions::SET_POSITION as WINDOW_SET_POSITION;
use eu4_harmony_core_native::objects::{GuiWindow, InGameIdler};
use eu4_harmony_core_native::points::Point;
use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

/// Inside `0x6ea380`, right after `movss xmm6, [0x1dc1528]` (`0.1f`):
/// `minss xmm6, [r12 + 0x310]`, feeding the `dt` passed to every window on
/// `idler + 0x90` (`0x6ea491: movaps xmm1, xmm6; call [rax + 0x238]`).
const SLIDE_LENGTH: usize = 0x6ea41f;
const SLIDE_LENGTH_TAKEN: usize = 0x6ea429;

/// `CInGameIdler` frame-time (`f32`) read by `0x6ea380` at `0x6ea41f`.
const IDLER_SLIDE_TIME: usize = 0x310;
/// Head pointer of the idler's doubly-linked list of animated `CWindow` roots.
const IDLER_SLIDE_WINDOWS: usize = 0x90;
/// `next` pointer in a `0x20`-byte node of `idler + 0x90`.
const SLIDE_NODE_NEXT: usize = 0x10;
/// `CWindow` embedded `CGuiObject::dead` flag (`+0x30 + 0xc4 = +0xf4`).
const WINDOW_DEAD: usize = 0xf4;
/// `CWindow` vtable slot for `SetPosition` (`0x15472e0`).
const WINDOW_SET_POSITION_SLOT: usize = 0x30;
/// `CWindow` vtable slot for per-frame slide update (`0x1546ac0`).
const WINDOW_UPDATE_SLOT: usize = 0x238;
/// `CWindow::Update` (`0x1546ac0`).
const WINDOW_SLIDE_UPDATE: usize = 0x1546ac0;
/// `CWindow` slide state fields read/written by `0x1546ac0`.
const WINDOW_SLIDE_DONE: usize = 0x528;
const WINDOW_SLIDE_DURATION: usize = 0x554;
const WINDOW_SLIDE_ELAPSED: usize = 0x558;
/// `CWindow` packed `(x, y)` position updated by `0x15472e0`.
const WINDOW_PLACE: usize = 0x598;

/// Upper bound on nodes walked per L1 frame to guard against corrupted links.
const MAX_SLIDE_NODES: usize = 2048;

/// Minimum `dt` fed to `0x6ea380` on full/L2 frames so a window whose L1 step
/// was clamped to `elapsed == duration` is guaranteed to pass `elapsed + dt >
/// duration` and finish cleanly under `WorldGate`.
const FULL_FRAME_MIN_DT: f32 = 1e-4;
const MAX_SLIDE_DT: f32 = 0.1;

/// Non-zero while [`DtOverrideGuard`] is overriding `0x6ea41f`'s `dt`.
static SLIDE_LENGTH_OVERRIDE: AtomicU32 = AtomicU32::new(0);
/// `f32::to_bits` of the wall-clock `dt` fed to `0x6ea41f` when overriding.
static SLIDE_LENGTH_VALUE: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static SLIDE_CLOCK: RefCell<WallClockDt> = const { RefCell::new(WallClockDt::new(FULL_FRAME_MIN_DT, MAX_SLIDE_DT)) };
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(SLIDE_LENGTH, "f3 41 0f 5d b4 24 10 03 00 00", "the window slide update's frame length", &SLIDE_LENGTH_HOOK).uses(&[IDLER_SLIDE_TIME]),
        Point::keep(SLIDE_LENGTH_TAKEN, "0f 57 c0 f3 0f 7f 45 d7", "after the window slide update's frame length"),
        Point::keep(0x6ea438, "49 8b 9c 24 90 00 00 00", "the idler's sliding windows list").uses(&[IDLER_SLIDE_WINDOWS]),
        Point::keep(0x6ea45c, "80 b9 f4 00 00 00 00 74 29", "a sliding window's dead flag").uses(&[WINDOW_DEAD]),
        Point::keep(0x6ea48e, "48 8b 01 0f 28 ce ff 90 38 02 00 00", "a sliding window's update slot").uses(&[WINDOW_UPDATE_SLOT]),
        Point::keep(0x6ea49a, "48 8b 43 10", "the next node in the sliding windows list").uses(&[SLIDE_NODE_NEXT]),
        Point::keep(WINDOW_SLIDE_UPDATE, "48 89 6c 24 20 57 48 83 ec 40 80 b9 28 05 00 00 00", "window slide update").uses(&[WINDOW_SLIDE_DONE]),
        Point::keep(0x1546add, "f3 0f 58 81 58 05 00 00 f3 0f 10 89 54 05 00 00", "window slide elapsed and duration")
            .uses(&[WINDOW_SLIDE_ELAPSED, WINDOW_SLIDE_DURATION]),
        Point::keep(0x1546cc5, "48 8b 07 48 8b d3 48 8b cf ff 50 30", "window slide position slot").uses(&[WINDOW_SET_POSITION_SLOT]),
        Point::keep(0x15472ee, "48 89 91 98 05 00 00", "window slide position field").uses(&[WINDOW_PLACE]),
    ]
}

mid_hook! {
    SLIDE_LENGTH_HOOK(ctx) -> Done = SLIDE_LENGTH_TAKEN => {
        let rhs_bits = if SLIDE_LENGTH_OVERRIDE.load(Ordering::Relaxed) != 0 {
            SLIDE_LENGTH_VALUE.load(Ordering::Relaxed)
        } else {
            unsafe { *((ctx.r12 + IDLER_SLIDE_TIME) as *const u32) }
        };
        let lhs = ctx.xmm_f32(6);
        let rhs = f32::from_bits(rhs_bits);
        ctx.set_xmm_f32(6, if lhs < rhs { lhs } else { rhs });
        Exit::Done
    }
}

/// Resets wall-clock slide timing on quiesce, idler switch, or shutdown.
pub(super) fn reset() {
    SLIDE_CLOCK.with(|c| c.borrow_mut().reset());
}

/// Scopes `SLIDE_LENGTH_OVERRIDE` around `CInGameIdler::Update` (`0x8137c0`)
/// so `0x6ea380` advances `idler + 0x90` slides by the exact wall-clock delta
/// since the previous L1/L2/full step rather than double-counting a full day.
pub(super) fn enter_dt_guard(now: Instant) -> DtOverrideGuard {
    let dt = SLIDE_CLOCK.with(|c| c.borrow_mut().take_full(now));
    DtOverrideGuard::enter(&SLIDE_LENGTH_OVERRIDE, &SLIDE_LENGTH_VALUE, dt)
}

/// Returns a positive `dt` step for `CWindow::Update` (`0x1546ac0`) guaranteed
/// to satisfy `elapsed + step <= duration` in IEEE-754 `f32`, keeping the L1
/// call strictly on the pure easing + `SetPosition` path without setting
/// `done = 1`, draining completion delegates, or calling `Hide`.
fn safe_l1_slide_step(elapsed: f32, duration: f32, dt: f32) -> Option<f32> {
    if !elapsed.is_finite() || !duration.is_finite() || !dt.is_finite() {
        return None;
    }
    if duration <= 0.0 || dt <= 0.0 || elapsed >= duration {
        return None;
    }
    let mut step = if elapsed + dt <= duration { dt } else { (duration - elapsed).max(0.0) };
    while step > 0.0 && elapsed + step > duration {
        step = f32::from_bits(step.to_bits() - 1);
    }
    (step > 0.0).then_some(step)
}

/// Advances in-flight `CWindow` slide animations on `idler + 0x90` during an
/// L1 frame (under `PresentationLock`). Returns `true` if any window changed
/// its packed `(x, y)` position so the caller marks the GUI scene dirty.
pub(super) fn advance_l1(m: &Memory, idler: usize) -> eu4_harmony_core_base::Result<bool> {
    let Some(dt) = SLIDE_CLOCK.with(|c| c.borrow_mut().take_l1(Instant::now())) else {
        return Ok(false);
    };
    if dt <= 0.0 {
        return Ok(false);
    }
    let update_addr = m.at(WINDOW_SLIDE_UPDATE);
    let set_pos_addr = m.at(WINDOW_SET_POSITION.rva());
    let update_fn: unsafe extern "C" fn(usize, f32) = unsafe { std::mem::transmute(update_addr) };

    let Some(idler_obj) = InGameIdler::from_addr(idler) else {
        return Ok(false);
    };
    let mut node = idler_obj.windows().head(m)?;
    let mut visited = 0usize;
    let mut any_moved = false;
    while node != 0 && visited < MAX_SLIDE_NODES {
        visited += 1;
        let raw_root = m.ptr(node)?;
        node = m.ptr(node + SLIDE_NODE_NEXT)?;
        let Some(root) = GuiWindow::from_addr(raw_root) else {
            continue;
        };
        if root.dead(m)? {
            continue;
        }
        if root.vtable(m)? == 0 || root.vslot(m, WINDOW_UPDATE_SLOT)? != update_addr || root.vslot(m, GuiWindow::SET_POSITION)? != set_pos_addr {
            continue;
        }
        if m.u8(root.addr() + WINDOW_SLIDE_DONE)? != 0 {
            continue;
        }
        let duration = f32::from_bits(m.u32(root.addr() + WINDOW_SLIDE_DURATION)?);
        let elapsed = f32::from_bits(m.u32(root.addr() + WINDOW_SLIDE_ELAPSED)?);
        let Some(step) = safe_l1_slide_step(elapsed, duration, dt) else {
            continue;
        };
        let before = root.position().read_array(m)?;
        unsafe { update_fn(root.addr(), step) };
        let after = root.position().read_array(m)?;
        if after != before {
            any_moved = true;
        }
    }
    Ok(any_moved)
}

#[cfg(test)]
mod tests {
    use super::safe_l1_slide_step;

    #[test]
    fn safe_l1_slide_step_keeps_elapsed_within_duration() {
        assert_eq!(safe_l1_slide_step(0.0, 0.25, 0.007), Some(0.007));

        // Overshooting step is clamped so `elapsed + step <= duration`.
        let step = safe_l1_slide_step(0.245, 0.25, 0.01).expect("clamped step");
        assert!(step > 0.0);
        assert!(0.245_f32 + step <= 0.25_f32);
        assert!((0.245_f32 + step - 0.25_f32).abs() < 1e-6);

        // Rounding-tricky pair where `duration - elapsed` can round up.
        for &(elapsed, duration) in &[(0.1_f32, 0.3_f32), (0.01, 0.35), (0.29999995, 0.3), (1e-6, 0.2)] {
            let s = safe_l1_slide_step(elapsed, duration, 0.5).expect("clamped step");
            assert!(s > 0.0);
            assert!(elapsed + s <= duration, "elapsed={elapsed} duration={duration} step={s}");
        }

        // Already at/past duration or invalid inputs do not advance.
        assert_eq!(safe_l1_slide_step(0.25, 0.25, 0.007), None);
        assert_eq!(safe_l1_slide_step(0.3, 0.25, 0.007), None);
        assert_eq!(safe_l1_slide_step(0.0, 0.0, 0.007), None);
        assert_eq!(safe_l1_slide_step(0.0, -0.2, 0.007), None);
        assert_eq!(safe_l1_slide_step(0.0, 0.25, 0.0), None);
        assert_eq!(safe_l1_slide_step(f32::NAN, 0.25, 0.007), None);
        assert_eq!(safe_l1_slide_step(0.0, f32::INFINITY, 0.007), None);
    }
}
