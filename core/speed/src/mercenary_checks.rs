//! Reorders duplicate-company filtering ahead of trigger evaluation in
//! `CCountry::UpdateAvailableMercenaries` (`0x4109f0`,
//! `docs/game/day/monthly-update.md`).
//!
//! Inside `0x4109f0`, the candidate loop (`0x4112d0..0x411bb5`) runs for every
//! mercenary company definition in the database (~60–80 companies × every
//! living country each month). In vanilla, it evaluates the full scripted
//! trigger `0x8fcc00(def, tag, 0)` first, and only *after* `0x8fcc00` returns
//! true does it scan `country + 0x23f0` (`count` at `+0x23fc`) to check
//! whether `def` is already in the country's available mercenary list — and
//! if so, skips straight to the next candidate (`0x411ba7`).
//!
//! Checking membership in `country + 0x23f0` *before* calling `0x8fcc00`
//! avoids re-evaluating `0x8fcc00` for every already-available company on every
//! monthly tick (~14–25 companies per country). The game's own code only uses
//! `0x8fcc00`'s boolean return value here; companies already in `country + 0x23f0`
//! never allocate or mutate state when `0x8fcc00` returns either true or false.
//!
//! Checked mode (`speed::checked`, via `SpeedUp::with_compare`) records the
//! country's available-mercenary count before letting the game's original
//! `0x8fcc00` + duplicate-check path run, and verifies at `0x411ba7` that the
//! available list count did not change.
use eu4_harmony_core_native::objects::Country;
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::SpeedUp;

/// Start of the candidate-check loop body inside `0x4109f0` (`0x4112d0..0x4112e2`, 18 bytes).
const MERC_LOOP_CHECK: usize = 0x4112d0;
/// `call 0x8fcc00` immediately following the 18-byte setup at `0x4112d0`.
const MERC_CALL_TRIGGER: usize = 0x4112e2;
/// Next-iteration target (`0x411ba7`: `add r13, 8; cmp r13, [rbp+0x28]; jne 0x4112d0`).
const MERC_LOOP_NEXT: usize = 0x411ba7;
/// First instruction after the candidate loop (`0x411bb5`).
#[cfg(feature = "dev")]
const MERC_LOOP_DONE: usize = 0x411bb5;

/// `country + 0x23f0`: data pointer to `CMercenaryCompany*` array of available companies.
const COUNTRY_AVAILABLE_MERCS: usize = 0x23f0;
/// `country + 0x23fc`: `i32` count of entries in `country + 0x23f0`.
const COUNTRY_AVAILABLE_MERCS_COUNT: usize = 0x23fc;
/// `company + 0x28`: pointer to `CMercenaryCompanyDefinition`.
const MERC_COMPANY_DEF: usize = 0x28;

/// Returns `true` if `def` is already present in `country`'s available
/// mercenary company list (`country + 0x23f0`, count at `+0x23fc`).
#[inline]
unsafe fn is_company_available(country: usize, def: usize) -> bool {
    let count = unsafe { *((country + COUNTRY_AVAILABLE_MERCS_COUNT) as *const i32) };
    if count <= 0 {
        return false;
    }
    let data = unsafe { *((country + COUNTRY_AVAILABLE_MERCS) as *const *const usize) };
    if data.is_null() {
        return false;
    }
    for i in 0..(count as usize) {
        let entry = unsafe { *data.add(i) };
        if entry != 0 && unsafe { *((entry + MERC_COMPANY_DEF) as *const usize) } == def {
            return true;
        }
    }
    false
}

mid_hook! {
    /// Replaces `0x4112d0..0x4112e2`: checks `country + 0x23f0` before invoking
    /// `0x8fcc00`, skipping already-available candidates straight to `0x411ba7`.
    MERC_CHECK_HOOK(ctx) -> CallTrigger = MERC_CALL_TRIGGER, LoopNext = MERC_LOOP_NEXT => {
        let def = unsafe { *(ctx.r13 as *const usize) };
        let country = Country::from_addr(unsafe { *(ctx.r12 as *const usize) });
        ctx.r15 = def;
        if let Some(c) = country {
            if unsafe { is_company_available(c.addr(), def) } {
                return Exit::LoopNext;
            }
            ctx.rdx = unsafe { c.tag_raw() }.0 as usize;
        }
        ctx.r8 = 0;
        ctx.rcx = def;
        Exit::CallTrigger
    }
}

#[cfg(feature = "dev")]
mod compare {
    use super::*;
    use eu4_harmony_core_native::speed_up as speed;
    use std::cell::Cell;

    thread_local! {
        static PENDING_SKIP: Cell<Option<(usize, i32)>> = const { Cell::new(None) };
    }

    unsafe fn on_candidate_start(country: usize, def: usize) {
        if country != 0 && unsafe { is_company_available(country, def) } {
            let count = unsafe { *((country + COUNTRY_AVAILABLE_MERCS_COUNT) as *const i32) };
            PENDING_SKIP.set(Some((country, count)));
        } else {
            PENDING_SKIP.set(None);
        }
    }

    unsafe fn on_candidate_next() {
        if let Some((country, before)) = PENDING_SKIP.take() {
            let after = unsafe { *((country + COUNTRY_AVAILABLE_MERCS_COUNT) as *const i32) };
            speed::compared(&SPEED_UP, after == before, || format!("mercenary-checks: available count changed on duplicate candidate ({before} -> {after})"));
        }
    }

    mid_hook! {
        COMPARE_CHECK_HOOK(ctx) -> CallTrigger = MERC_CALL_TRIGGER => {
            let def = unsafe { *(ctx.r13 as *const usize) };
            let country = Country::from_addr(unsafe { *(ctx.r12 as *const usize) });
            ctx.r15 = def;
            if let Some(c) = country {
                unsafe { on_candidate_start(c.addr(), def) };
                ctx.rdx = unsafe { c.tag_raw() }.0 as usize;
            } else {
                PENDING_SKIP.set(None);
            }
            ctx.r8 = 0;
            ctx.rcx = def;
            Exit::CallTrigger
        }
    }

    mid_hook! {
        COMPARE_NEXT_HOOK(ctx) -> LoopDone = MERC_LOOP_DONE, LoopTop = MERC_LOOP_CHECK => {
            unsafe { on_candidate_next() };
            ctx.r13 = ctx.r13.wrapping_add(8);
            let end = unsafe { *(ctx.frame_addr(0x28) as *const usize) };
            if ctx.r13 != end {
                Exit::LoopTop
            } else {
                Exit::LoopDone
            }
        }
    }

    pub(super) fn replace_compare_points(points: &mut Vec<Point>) {
        points.retain(|p| !matches!(p.place, eu4_harmony_core_native::points::Place::Rva(MERC_LOOP_CHECK | MERC_LOOP_NEXT)));
        points.push(
            Point::mid_hook(
                MERC_LOOP_CHECK,
                "4d 8b 7d 00 49 8b 14 24 45 33 c0 48 8b 52 20 49 8b cf",
                "mercenary availability loop prepares 0x8fcc00 call (checked)",
                &COMPARE_CHECK_HOOK,
            )
            .uses(&[Country::TAG]),
        );
        points.push(Point::mid_hook(
            MERC_LOOP_NEXT,
            "49 83 c5 08 4c 3b 6d 28 0f 85 1b f7 ff ff",
            "mercenary availability loop increment (checked)",
            &COMPARE_NEXT_HOOK,
        ));
        points.push(Point::keep(MERC_LOOP_DONE, "48 8b 9c 24 b0 01 00 00 48 81 c4 70 01 00 00", "mercenary availability loop epilogue"));
    }
}

/// Checked, every duplicate candidate runs the game's original `0x8fcc00` +
/// duplicate-check path and verifies at `0x411ba7` that the available list
/// count is unchanged.
#[cfg(feature = "dev")]
pub const SPEED_UP: SpeedUp = SpeedUp::new("mercenary-checks", "frames", points, true).with_compare(compare::replace_compare_points);
#[cfg(not(feature = "dev"))]
pub const SPEED_UP: SpeedUp = SpeedUp::new("mercenary-checks", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(
            MERC_LOOP_CHECK,
            "4d 8b 7d 00 49 8b 14 24 45 33 c0 48 8b 52 20 49 8b cf",
            "mercenary availability loop prepares 0x8fcc00 call",
            &MERC_CHECK_HOOK,
        )
        .uses(&[Country::TAG]),
        Point::keep(MERC_CALL_TRIGGER, "e8 19 b9 4e 00 84 c0 0f 84 b8 08 00 00", "mercenary availability trigger call"),
        Point::keep(MERC_LOOP_NEXT, "49 83 c5 08 4c 3b 6d 28 0f 85 1b f7 ff ff", "mercenary availability loop increment"),
        Point::keep(0x4112f3, "48 8b 81 f0 23 00 00 48 63 89 fc 23 00 00", "mercenary availability country list bounds")
            .uses(&[COUNTRY_AVAILABLE_MERCS, COUNTRY_AVAILABLE_MERCS_COUNT]),
        Point::keep(0x411310, "48 8b 08 4c 39 79 28 0f 84 8a 08 00 00", "mercenary company definition pointer").uses(&[MERC_COMPANY_DEF]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn available_list_finds_matching_definition() {
        let mut comp_a = [0usize; 8];
        let mut comp_b = [0usize; 8];
        comp_a[MERC_COMPANY_DEF / 8] = 0x1111;
        comp_b[MERC_COMPANY_DEF / 8] = 0x2222;
        let entries = [comp_a.as_ptr() as usize, comp_b.as_ptr() as usize];
        let mut country = vec![0u64; 0x2410 / 8];
        let base = country.as_mut_ptr() as usize;
        unsafe {
            *((base + COUNTRY_AVAILABLE_MERCS) as *mut usize) = entries.as_ptr() as usize;
            *((base + COUNTRY_AVAILABLE_MERCS_COUNT) as *mut i32) = 2;
            assert!(is_company_available(base, 0x2222));
            assert!(!is_company_available(base, 0x3333));
        }
    }
}
