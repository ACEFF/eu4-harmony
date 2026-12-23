//! Underflowing previous-sample index in unit map-model spline interpolation
//! (`0x1447cf0`, called from `0x1326fd0` during map marker updates).
//!
//! When a unit's movement spline is rebuilt (`0x1448880`, via `0x1449210` and
//! `0x15aafa0`), `0x1448d90..0x1448e09` scans `spline[0..n_samples]` for the
//! first sample within squared distance `0.001` of the next province's unit or
//! port position and stores its index at `[unit_place + 0x4c]`. If two
//! adjacent provinces share coincident (or `< 0.0316`-pixel-apart) unit or port
//! positions — common in map-overhaul mods' `map/positions.txt` — `spline[0]`
//! matches immediately and `[unit_place + 0x4c]` becomes `0`.
//!
//! Back in `0x1447cf0`, the segment-lookup loop (`0x144812e..0x1448150`) starts
//! at `ebx = 0` and exits immediately whenever `[rdi + 0x4c] <= 0` (or when
//! `[rdi + 0x30]` is `< spline[0].dist` or NaN). At `0x14484e8`, vanilla then
//! computes `lea eax, [rbx-1]; lea rbx, [rax+rax*4]` without checking
//! `ebx == 0`: `0 - 1` zero-extends to `0x0000_0000_ffff_ffff`, `rbx` becomes
//! `0x4_ffff_fffb`, and `movss xmm2, [rsi + rbx*4 + 0x10]` at `0x14484ef`
//! faults with `EXCEPTION_ACCESS_VIOLATION` (`C0000005`).
//!
//! Clamping `prev = (ebx as u32).saturating_sub(1)` keeps both `0x14484ef` and
//! the heading delta reads (`0x14485a3`, `0x14485af`) on `spline[0]`. That
//! makes `xmm1 - xmm2 == 0.0 <= 0.0001`, taking the existing degenerate-segment
//! path at `0x144857d` (snapping position to `spline[0]` and skipping the
//! heading update at `0x14485d1`).
use eu4_harmony_core_native::{memory::Memory, mid_hook::MidContext, points::Point};
use std::sync::atomic::{AtomicBool, Ordering};

/// `CUnitPlace` cached route province vector (`std::vector<int>` begin / end).
const PROVINCE_LIST_BEGIN: usize = 0x58;
const PROVINCE_LIST_END: usize = 0x60;

/// Inside `0x1447cf0`: checks cached route province list length (`[rdi+0x60] - [rdi+0x58]`).
const PROVINCE_LIST_CHECK: usize = 0x1447f11;
/// Inside `0x1447cf0`: spline segment lookup loop (`ebx` starts at `0`, breaks if
/// `progress < spline[0].dist` or `ebx >= [rdi+0x4c]`).
const SEGMENT_SEARCH: usize = 0x144812e;
/// Inside `0x1447cf0`: loads `rsi = [rdi+8]`, `r15 = 5 * ebx`, `xmm1 = spline[ebx].dist`.
const CURRENT_SAMPLE_LOAD: usize = 0x14484d7;
/// Inside `0x1447cf0`: `lea eax, [rbx-1]; lea rbx, [rax+rax*4]` (7 bytes).
const PREV_SAMPLE_INDEX: usize = 0x14484e8;
/// Inside `0x1447cf0`: `movss xmm2, [rsi+rbx*4+0x10]; subss xmm1, xmm2`.
const PREV_SAMPLE_READ: usize = 0x14484ef;
/// Inside `0x1447cf0`: degenerate-segment fallback (`xmm1 - xmm2 <= 0.0001`),
/// snapping unit `(x, y, z)` to `spline[ebx]`.
const DEGENERATE_FALLBACK: usize = 0x144857d;
/// Inside `0x1447cf0`: heading delta reads `spline[ebx]` and `spline[prev]`
/// via `[rax+r15*4]` and `[rax+rbx*4]`.
const HEADING_DELTA: usize = 0x1448598;

static CLAMPED_LOGGED: AtomicBool = AtomicBool::new(false);

pub(super) const REPAIR: super::Repair = super::Repair { points, world_reset: Some(on_world_reset), ..super::Repair::NONE };

fn on_world_reset(_m: &Memory, _world: usize) {
    CLAMPED_LOGGED.store(false, Ordering::Relaxed);
}

/// Computes `(rax, rbx)` for `0x14484e8..0x14484ef`, clamping `0 - 1` to `0`
/// so `[rsi + rbx*4 + 0x10]` and the heading delta reads stay on `spline[0]`.
#[inline]
fn prev_sample_registers(current_index: u32) -> (usize, usize) {
    let prev = current_index.saturating_sub(1) as usize;
    (prev, prev * 5)
}

fn read_route_start(m: &Memory, place: usize) -> Option<(i32, i32)> {
    if place == 0 {
        return None;
    }
    let begin = m.ptr(place.checked_add(PROVINCE_LIST_BEGIN)?).ok()?;
    let end = m.ptr(place.checked_add(PROVINCE_LIST_END)?).ok()?;
    if begin == 0 || end.checked_sub(begin)? < 8 {
        return None;
    }
    Some((m.i32(begin).ok()?, m.i32(begin.checked_add(4)?).ok()?))
}

fn log_clamped_once(place: usize) {
    if CLAMPED_LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    match read_route_start(&m, place) {
        Some((from, to)) => log!(
            "repair: clamped underflowing unit movement spline index (0 -> 0) between provinces {from} and {to} (coincident unit/port positions or degenerate spline)"
        ),
        None => log!("repair: clamped underflowing unit movement spline index (0 -> 0) (coincident unit/port positions or degenerate spline)"),
    }
}

/// Applies the `0x14484e8..0x14484ef` register update to `ctx`, returning
/// `true` when `ebx == 0` was clamped.
#[inline]
fn apply_prev_sample_guard(ctx: &mut MidContext) -> bool {
    let current = ctx.ebx();
    let (prev, stride_words) = prev_sample_registers(current);
    ctx.rax = prev;
    ctx.rbx = stride_words;
    current == 0
}

mid_hook! {
    PREV_SAMPLE_GUARD(ctx) -> Done = PREV_SAMPLE_READ => {
        if apply_prev_sample_guard(ctx) {
            log_clamped_once(ctx.rdi);
        }
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(PROVINCE_LIST_CHECK, "48 8b 47 60 48 2b 47 58", "unit movement spline checks cached route province list")
            .uses(&[PROVINCE_LIST_BEGIN, PROVINCE_LIST_END]),
        Point::keep(
            SEGMENT_SEARCH,
            "f3 0f 10 47 30 41 8b de 41 0f 2f 40 10 72 15 8b 57 4c 3b da 7d 0e ff c3 48 8d 0c 9b 41 0f 2f 44 88 10 73 ee",
            "unit movement spline segment lookup loop",
        ),
        Point::keep(CURRENT_SAMPLE_LOAD, "48 8b 77 08 8b c3 4c 8d 3c 80 f3 42 0f 10 4c be 10", "unit movement spline loads current sample distance"),
        Point::mid_hook(PREV_SAMPLE_INDEX, "8d 43 ff 48 8d 1c 80", "unit movement spline computes previous sample offset", &PREV_SAMPLE_GUARD),
        Point::keep(PREV_SAMPLE_READ, "f3 0f 10 54 9e 10 f3 0f 5c ca", "unit movement spline reads previous sample distance"),
        Point::keep(
            DEGENERATE_FALLBACK,
            "42 8b 04 be 89 47 3c 42 8b 44 be 04 89 47 40 f3 42 0f 10 4c be 08",
            "unit movement spline degenerate-segment fallback",
        ),
        Point::keep(
            HEADING_DELTA,
            "48 8b 47 08 f3 42 0f 10 4c b8 08 f3 0f 5c 4c 98 08 f3 42 0f 10 04 b8 f3 0f 5c 04 98",
            "unit movement spline heading delta reads",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_zero_index_and_matches_vanilla_for_positive_indices() {
        assert_eq!(prev_sample_registers(0), (0, 0));
        assert_eq!(prev_sample_registers(1), (0, 0));
        assert_eq!(prev_sample_registers(2), (1, 5));
        assert_eq!(prev_sample_registers(20), (19, 95));
        assert_eq!(prev_sample_registers(100), (99, 495));
        assert_eq!(prev_sample_registers(u32::MAX), (0xffff_fffe, 0x4_ffff_fff6));
    }

    #[test]
    fn guard_updates_context_registers_and_reports_clamping() {
        let mut ctx: MidContext = unsafe { std::mem::zeroed() };
        // Clamped zero index (reproducing the eu4.exe+0x14484ef crash state).
        ctx.rbx = 0;
        ctx.rax = 0xdead_beef;
        assert!(apply_prev_sample_guard(&mut ctx));
        assert_eq!(ctx.rax, 0);
        assert_eq!(ctx.rbx, 0);

        // Positive index with garbage upper 32 bits matches 32-bit `lea eax, [rbx-1]`.
        ctx.rbx = 0x1234_0000_0000_0014;
        assert!(!apply_prev_sample_guard(&mut ctx));
        assert_eq!(ctx.rax, 19);
        assert_eq!(ctx.rbx, 95);
    }

    #[test]
    fn reads_route_province_pair_and_rejects_short_or_null_vectors() {
        let m = Memory { base: 0 };
        let provinces = [183i32, 184i32];
        let mut place = [0usize; 14];
        place[PROVINCE_LIST_BEGIN / 8] = provinces.as_ptr() as usize;
        place[PROVINCE_LIST_END / 8] = unsafe { provinces.as_ptr().add(2) } as usize;
        assert_eq!(read_route_start(&m, place.as_ptr() as usize), Some((183, 184)));

        // Fewer than two provinces or inverted range: returns None rather than reading past end.
        place[PROVINCE_LIST_END / 8] = unsafe { provinces.as_ptr().add(1) } as usize;
        assert_eq!(read_route_start(&m, place.as_ptr() as usize), None);
        place[PROVINCE_LIST_END / 8] = (provinces.as_ptr() as usize).saturating_sub(4);
        assert_eq!(read_route_start(&m, place.as_ptr() as usize), None);

        // Unreadable pointers: safely caught by SEH without faulting.
        place[PROVINCE_LIST_BEGIN / 8] = 0xffff_8000_0000_0000;
        place[PROVINCE_LIST_END / 8] = 0xffff_8000_0000_0010;
        assert_eq!(read_route_start(&m, place.as_ptr() as usize), None);
        assert_eq!(read_route_start(&m, 0xffff_8000_0000_0000), None);

        // Null vector / null place: returns None.
        place[PROVINCE_LIST_BEGIN / 8] = 0;
        place[PROVINCE_LIST_END / 8] = 0;
        assert_eq!(read_route_start(&m, place.as_ptr() as usize), None);
        assert_eq!(read_route_start(&m, 0), None);
    }
}
