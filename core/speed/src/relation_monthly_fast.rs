//! Speeds up the two O(N²) relation-slot loops inside each country's monthly
//! update (`0x28ab40` and `0x2f40e0..0x2f4220` inside `0x2f36c0`,
//! `docs/game/day/monthly-update.md`).
//!
//! Every country's monthly update runs two loops across all ~1,379 relation
//! slots in `country + 0x1510` (99 KB per country):
//!
//! 1. **`0x28ab40` (`CCountryDiplomacy::UpdateDiplomaticActions`, ~12.4 ms/mo
//!    in 1780)**: for each `rel[i]` in `diplo + 0x18..+0x20`, reads `rel[i]`
//!    (99 KB) to extract `diplo` and `target_idx`, then reads the action slot
//!    at `*(diplo + 0x38) + target_idx * 0x18` (33 KB). In vanilla EU4,
//!    `rel[i]` is the identity map `(diplo, i)` for every `i`, and >99% of
//!    action slots have `count == 0`. Verifying the identity map once per
//!    `(world_gen, diplo)` lets us scan only the compact 33 KB action array
//!    and skip touching the 99 KB relation array altogether.
//!
//! 2. **`0x2f40e0..0x2f4220` (relation truce/decay/opinion loop inside
//!    `0x2f36c0`, ~9.2 ms/mo in 1780)**: for every `i` in `0..1379`, calls
//!    `0xa675b0` (truce expiry — a no-op on >99.9% of slots), `0xa67550`
//!    (decay timer — a no-op when `(flags46 & 8) != 0 || timer <= 0`, >99% of
//!    slots), and `0xa70000` (opinion modifier list — empty on >95% of slots).
//!    Scanning the slots in one tight Rust loop and invoking `0xa675b0`,
//!    `0xa67550`, or the game's opinion-modifier loop at `0x2f4143` only when
//!    work is actually needed eliminates ~98% of indirect calls and branch
//!    overhead while preserving every mutation in exact slot order.
//!
//! Checked mode (`speed::checked`) verifies both speed-ups against the game's
//! own logic (full 72-byte relation slot comparison for skipped truce calls,
//! decay timer verification, and full identity-map verification).
use crate::campaign_cache::{tag_idx, verify_or_cache_identity_relations, WorldEpoch};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::campaign::{
    country::{
        DIPLOMACY as COUNTRY_DIPLOMACY, RELATIONS as COUNTRY_RELATIONS, RELATION_OTHER as COUNTRY_RELATION_OTHER, RELATION_SIZE as COUNTRY_RELATION_SIZE,
        TAG as COUNTRY_TAG,
    },
    globals::WORLD,
    world::DATE as WORLD_DATE,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::sync::atomic::{AtomicUsize, Ordering};

const UPDATE_DIPLO_ACTIONS: usize = 0x28ab40;
const RELATION_LOOP_ENTRY: usize = 0x2f40e0;
const OPINION_LOOP_ENTRY: usize = 0x2f4143;
const RELATION_LOOP_DONE: usize = 0x2f4220;
const UPDATE_TRUCE_FN: usize = 0xa675b0;
const CALC_TRUCE_EXPIRY_FN: usize = 0xa6fd50;
const DECAY_TIMER_FN: usize = 0xa67550;
const OPINION_LIST_FN: usize = 0xa70000;
const START_DATE: usize = 0x1fd13c4;

const WORLD_PREV_DATE: usize = WORLD_DATE + 4;

/// `CCountryDiplomacy` offsets (`country + 0x14f8`).
const DIPLO_RELATIONS_BEGIN: usize = 0x18;
const DIPLO_RELATIONS_END: usize = 0x20;
const DIPLO_ACTIONS_ARRAY: usize = 0x38;
const DIPLO_ACTION_ITEM_DATA: usize = 0x08;
const DIPLO_ACTION_ITEM_COUNT: usize = 0x14;
const DIPLO_ACTION_ITEM_SIZE: usize = 0x18;
const DIPLO_ACTION_OBJ_TARGET: usize = 0x18;

const DIPLO_OPINIONS: usize = 0x308;
const DIPLO_OPINIONS_ITEMS: usize = 0x314;
const DIPLO_OPINIONS_SIZE: usize = 0x18;
const DIPLO_OPINIONS_COUNT: usize = 0x14;

/// `CRelation` field offsets (`0x48` bytes per slot).
const REL_DECAY_TIMER: usize = 0x18;
const REL_TRUCE_BONUS: usize = 0x24;
const REL_TRUCE_DATE: usize = 0x34;
const REL_TRUCE_REASON: usize = 0x44;
const REL_FLAGS_45: usize = 0x45;
const REL_FLAGS_46: usize = 0x46;

type UpdateDiploActionsFn = unsafe extern "C" fn(usize);
type CalcTruceExpiryFn = unsafe extern "C" fn(*mut i32, *const i32, i32) -> *mut i32;
static ORIGINAL_UPDATE_DIPLO_ACTIONS: Function<UpdateDiploActionsFn> = Function::new();

static UPDATE_TRUCE_AT: AtomicUsize = AtomicUsize::new(0);
static CALC_TRUCE_EXPIRY_AT: AtomicUsize = AtomicUsize::new(0);
static DECAY_TIMER_AT: AtomicUsize = AtomicUsize::new(0);

#[called_by_game]
unsafe extern "C" fn update_diplo_actions_hook(diplo: usize) {
    if diplo == 0 {
        return unsafe { ORIGINAL_UPDATE_DIPLO_ACTIONS.get()(diplo) };
    }
    let rel_begin = unsafe { *((diplo + DIPLO_RELATIONS_BEGIN) as *const usize) };
    let rel_end = unsafe { *((diplo + DIPLO_RELATIONS_END) as *const usize) };
    let count = rel_end.saturating_sub(rel_begin) / COUNTRY_RELATION_SIZE;
    if rel_begin == 0 || count == 0 {
        return;
    }
    let mut arr = unsafe { *((diplo + DIPLO_ACTIONS_ARRAY) as *const usize) };
    if arr == 0 {
        return unsafe { ORIGINAL_UPDATE_DIPLO_ACTIONS.get()(diplo) };
    }

    let m = eu4_harmony_core_native::hooked_memory();
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    let world_gen = super::world_generation();
    let checked = speed::checked(&SPEED_UP);

    let is_identity = unsafe {
        verify_or_cache_identity_relations(WorldEpoch::new(world_gen, world), diplo, rel_begin, count, checked, |still_ok| {
            speed::compared(&SPEED_UP, still_ok, || format!("relation-monthly-fast (0x28ab40): identity map broken for diplo={diplo:#x}"));
        })
    };

    if !is_identity {
        return unsafe { ORIGINAL_UPDATE_DIPLO_ACTIONS.get()(diplo) };
    }

    type ActionTickFn = unsafe extern "C" fn(usize);
    for i in 0..count {
        let slot = arr + i * DIPLO_ACTION_ITEM_SIZE;
        let n = unsafe { *((slot + DIPLO_ACTION_ITEM_COUNT) as *const i32) };
        if n <= 0 {
            continue;
        }
        let target = i as i16;
        let mut ticked = false;
        let mut k = 0usize;
        while k < (unsafe { *((arr + i * DIPLO_ACTION_ITEM_SIZE + DIPLO_ACTION_ITEM_COUNT) as *const i32) }.max(0) as usize) {
            let data = unsafe { *((arr + i * DIPLO_ACTION_ITEM_SIZE + DIPLO_ACTION_ITEM_DATA) as *const *const usize) };
            if data.is_null() {
                break;
            }
            let obj = unsafe { *data.add(k) };
            k += 1;
            if obj == 0 {
                continue;
            }
            if tag_idx(unsafe { *((obj + DIPLO_ACTION_OBJ_TARGET) as *const u64) }) == target {
                let vtable = unsafe { *(obj as *const usize) };
                let tick: ActionTickFn = unsafe { std::mem::transmute(*((vtable + 0x70) as *const usize)) };
                unsafe { tick(obj) };
                ticked = true;
                // Reload `arr` in case a tick callback reallocated `*(diplo + 0x38)`.
                arr = unsafe { *((diplo + DIPLO_ACTIONS_ARRAY) as *const usize) };
                if arr == 0 {
                    return;
                }
            }
        }
        if ticked {
            arr = unsafe { *((diplo + DIPLO_ACTIONS_ARRAY) as *const usize) };
            if arr == 0 {
                return;
            }
        }
    }
}

/// Scans `country`'s relation slots starting at `start_i`, running `0xa675b0`
/// and `0xa67550` only on slots where they are not no-ops, and stopping at the
/// first slot with a non-empty opinion-modifier list so the game's own loop at
/// `0x2f4143` can process removals.
///
/// Returns `-1` when every slot has been processed, or
/// `((op_count as i64) << 32) | (slot_i as u32 as i64)` when slot `slot_i`
/// has `op_count > 0` opinion modifiers to inspect.
#[derive(Clone, Copy)]
struct TruceDateWindow {
    world_valid: bool,
    truce_date: i32,
    prev_date: i32,
    cur_date: i32,
    start_date: i32,
}

#[inline]
fn truce_needs_update(flags45: u8, win: TruceDateWindow, reason44: impl FnOnce() -> u8, expiry: impl FnOnce() -> i32) -> bool {
    if (flags45 & 1) != 0 || !win.world_valid {
        return true;
    }
    if !(win.truce_date > win.prev_date && win.cur_date >= win.truce_date && win.cur_date != win.start_date) {
        return false;
    }
    if reason44() == 2 && expiry() <= win.cur_date {
        return false;
    }
    true
}

unsafe fn scan_relations_from(country: usize, start_i: i32) -> i64 {
    let m = eu4_harmony_core_native::hooked_memory();
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    let diplo = country + COUNTRY_DIPLOMACY;
    let rel_begin = unsafe { *((country + COUNTRY_RELATIONS) as *const usize) };
    let rel_end = unsafe { *((country + COUNTRY_RELATIONS + 8) as *const usize) };
    let rel_count = rel_end.saturating_sub(rel_begin) / COUNTRY_RELATION_SIZE;
    if rel_begin == 0 || start_i < 0 || (start_i as usize) >= rel_count {
        return -1;
    }

    let cur_date = if world != 0 { unsafe { *((world + WORLD_DATE) as *const i32) } } else { 0 };
    let prev_date = if world != 0 { unsafe { *((world + WORLD_PREV_DATE) as *const i32) } } else { 0 };
    let start_date = unsafe { *(m.at(START_DATE) as *const i32) };

    let mut opinions_base = unsafe { *((diplo + DIPLO_OPINIONS) as *const usize) };
    let mut opinions_items = unsafe { *((diplo + DIPLO_OPINIONS_ITEMS) as *const i32) };

    type RelFn = unsafe extern "C" fn(usize);
    let update_truce: RelFn = unsafe { std::mem::transmute(UPDATE_TRUCE_AT.load(Ordering::Acquire)) };
    let calc_truce_expiry: CalcTruceExpiryFn = unsafe { std::mem::transmute(CALC_TRUCE_EXPIRY_AT.load(Ordering::Acquire)) };
    let decay_timer: RelFn = unsafe { std::mem::transmute(DECAY_TIMER_AT.load(Ordering::Acquire)) };
    let checked = speed::checked(&SPEED_UP);
    // Cache the pure truce-expiry computation (`0xa6fd50`) across the scan.
    // On early-timeline mods (years 1–15 AD), `prev_date` (`cur_date - max_truce`)
    // is negative and falls below the uninitialized default `truce_date` (1.1.1),
    // defeating the `truce_date <= prev_date` guard on every empty relation slot.
    // When `(flags45 & 1) == 0 && reason44 == 2 && expiry <= cur_date`, `0xa675b0`
    // is a guaranteed no-op regardless of war state.
    let mut cached_expiry: Option<(i32, i8, i32)> = None;

    for i in (start_i as usize)..rel_count {
        let rel = rel_begin + i * COUNTRY_RELATION_SIZE;

        // 1. Truce expiry (`0xa675b0`).
        // No-op check: when bit 0 of `+0x45` is clear and either
        // `truce_date <= prev_date`, `cur_date < truce_date`, `cur_date == start_date`,
        // or `reason44 == 2 && calc_truce_expiry(truce_date, truce_bonus) <= cur_date`,
        // `0xa675b0` leaves the entire 0x48-byte relation slot unchanged.
        let flags45 = unsafe { *((rel + REL_FLAGS_45) as *const u8) };
        let truce_date = unsafe { *((rel + REL_TRUCE_DATE) as *const i32) };
        let truce_needs_call = truce_needs_update(
            flags45,
            TruceDateWindow { world_valid: world != 0, truce_date, prev_date, cur_date, start_date },
            || unsafe { *((rel + REL_TRUCE_REASON) as *const u8) },
            || {
                let bonus = unsafe { *((rel + REL_TRUCE_BONUS) as *const i8) };
                match cached_expiry {
                    Some((d, b, e)) if d == truce_date && b == bonus => e,
                    _ => {
                        let mut out = 0i32;
                        unsafe { calc_truce_expiry(&raw mut out, &raw const truce_date, i32::from(bonus)) };
                        cached_expiry = Some((truce_date, bonus, out));
                        out
                    }
                }
            },
        );
        if truce_needs_call {
            unsafe { update_truce(rel) };
            // Reload cached opinion vector header in case truce callback touched it.
            opinions_base = unsafe { *((diplo + DIPLO_OPINIONS) as *const usize) };
            opinions_items = unsafe { *((diplo + DIPLO_OPINIONS_ITEMS) as *const i32) };
        } else if checked {
            let before = unsafe { *(rel as *const [u8; COUNTRY_RELATION_SIZE]) };
            unsafe { update_truce(rel) };
            let after = unsafe { *(rel as *const [u8; COUNTRY_RELATION_SIZE]) };
            speed::compared(&SPEED_UP, before == after, || format!("relation-monthly-fast (0xa675b0 skip): rel={rel:#x} mutated"));
            opinions_base = unsafe { *((diplo + DIPLO_OPINIONS) as *const usize) };
            opinions_items = unsafe { *((diplo + DIPLO_OPINIONS_ITEMS) as *const i32) };
        }

        // 2. Relation decay timer (`0xa67550`).
        let flags46 = unsafe { *((rel + REL_FLAGS_46) as *const u8) };
        let timer = unsafe { *((rel + REL_DECAY_TIMER) as *const i16) };
        if (flags46 & 8) == 0 && timer > 0 {
            unsafe { decay_timer(rel) };
        } else if checked {
            let before = timer;
            unsafe { decay_timer(rel) };
            let after = unsafe { *((rel + REL_DECAY_TIMER) as *const i16) };
            speed::compared(&SPEED_UP, before == after, || format!("relation-monthly-fast (0xa67550 skip): rel={rel:#x} timer {before}->{after}"));
        }

        // 3. Opinion modifiers list (`0xa70000`).
        let rel_diplo = unsafe { *(rel as *const usize) };
        let target_idx = tag_idx(unsafe { *((rel + COUNTRY_RELATION_OTHER) as *const u64) });
        let op_count = if rel_diplo == diplo && opinions_base != 0 && target_idx >= 0 && (target_idx as i32) < opinions_items {
            unsafe { *((opinions_base + (target_idx as usize) * DIPLO_OPINIONS_SIZE + DIPLO_OPINIONS_COUNT) as *const i32) }
        } else if rel_diplo != 0 {
            let other_items = unsafe { *((rel_diplo + DIPLO_OPINIONS_ITEMS) as *const i32) };
            let other_base = unsafe { *((rel_diplo + DIPLO_OPINIONS) as *const usize) };
            if other_base != 0 && target_idx >= 0 && (target_idx as i32) < other_items {
                unsafe { *((other_base + (target_idx as usize) * DIPLO_OPINIONS_SIZE + DIPLO_OPINIONS_COUNT) as *const i32) }
            } else {
                0
            }
        } else {
            0
        };

        if op_count > 0 {
            return ((op_count as i64) << 32) | (i as u32 as i64);
        }
    }

    -1
}

mid_hook! {
    RELATION_LOOP_HOOK(ctx) -> OpinionLoop = OPINION_LOOP_ENTRY, LoopDone = RELATION_LOOP_DONE => {
        // `0x2f40e0` enters with `r12 = country`, `esi = current index`.
        let res = unsafe { scan_relations_from(ctx.r12, ctx.esi() as i32) };
        if (res as i32) < 0 {
            ctx.r14 = 0;
            ctx.r15 = ctx.r12 + COUNTRY_TAG;
            ctx.r13 = unsafe { *(ctx.frame_addr(-0x70) as *const usize) };
            Exit::LoopDone
        } else {
            let slot = res as u32;
            let op_count = ((res as u64) >> 32) as u32;
            ctx.set_r13d(slot);
            ctx.set_esi(slot);
            unsafe { *(ctx.frame_addr(0x278) as *mut u32) = slot };
            ctx.set_r15d(op_count);
            ctx.set_ebx(0);
            ctx.r14 = 0;
            Exit::OpinionLoop
        }
    }
}

/// Checked, every skipped truce/decay call and every identity relation map is
/// verified against the game's own code.
pub const SPEED_UP: SpeedUp = SpeedUp::new("relation-monthly-fast", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            UPDATE_DIPLO_ACTIONS,
            "40 55 41 57 48 83 ec 28 48 8b 41 20 4c 8b f9 48 2b 41 18",
            "country diplomatic actions monthly update",
            update_diplo_actions_hook as UpdateDiploActionsFn,
            &ORIGINAL_UPDATE_DIPLO_ACTIONS,
        )
        .uses(&[DIPLO_RELATIONS_END, DIPLO_RELATIONS_BEGIN]),
        Point::keep(
            0x28ab90,
            "49 8b 77 18 4a 8b 44 36 10 48 c1 e8 20 48 0f bf c0 48 8d 14 40 4a 8b 04 36 48 8b 48 38 48 8b 5c d1 08 48 63 44 d1 14",
            "diplomatic actions relation reload, 0x18 stride, and item bounds",
        )
        .uses(&[DIPLO_RELATIONS_BEGIN, COUNTRY_RELATION_OTHER, DIPLO_ACTIONS_ARRAY, DIPLO_ACTION_ITEM_DATA, DIPLO_ACTION_ITEM_COUNT]),
        Point::keep(0x28abcc, "48 8b 41 18 48 c1 e8 20 66 3b c2 75 06 48 8b 01 ff 50 70", "diplomatic action target tag and tick vslot")
            .uses(&[DIPLO_ACTION_OBJ_TARGET]),
        Point::mid_hook(
            RELATION_LOOP_ENTRY,
            "44 8b ee 8b d6 48 8d 4f 18 e8 d2 5b dd ff 48 85 c0 0f 84 03 01 00 00",
            "country monthly relation loop body",
            &RELATION_LOOP_HOOK,
        )
        .uses(&[DIPLO_RELATIONS_BEGIN]),
        Point::keep(
            OPINION_LOOP_ENTRY,
            "49 8b fe 66 66 0f 1f 84 00 00 00 00 00 49 8d 8c 24 10 15 00 00",
            "country monthly relation opinion modifier inner loop",
        )
        .uses(&[COUNTRY_RELATIONS]),
        Point::keep(0x2f41f4, "8b b5 78 02 00 00 ff c6 89 b5 78 02 00 00", "country monthly relation loop index stack slot"),
        Point::keep(0x2f4217, "4d 8d 7c 24 20 4c 8b 6d 90", "country monthly relation loop epilogue register restores").uses(&[COUNTRY_TAG]),
        Point::keep(RELATION_LOOP_DONE, "49 8d 94 24 68 0e 00 00 48 8d 4d d0", "country monthly update after relation loop"),
        Point::keep(UPDATE_TRUCE_FN, "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57", "relation truce expiry check").recorded(&UPDATE_TRUCE_AT),
        Point::keep(0xa675cf, "44 0f b6 41 45 45 0f b6 f0 41 80 e6 01", "relation truce active flag").uses(&[REL_FLAGS_45]),
        Point::keep(
            0xa67611,
            "8b 46 34 48 8b 1d 5d 88 8d 01 8b bb d0 1d 00 00 3b c7 0f 8f 2b 0f 00 00 3b 3d 95 9d 56 01 0f 84 1f 0f 00 00 3b 83 d4 1d 00 00",
            "relation truce date, world date, start date, and previous date",
        )
        .uses(&[REL_TRUCE_DATE, WORLD, WORLD_DATE, START_DATE, WORLD_PREV_DATE]),
        Point::keep(
            0xa6763d,
            "44 0f be 46 24 48 8d 56 34 48 8d 8d a0 00 00 00 e8 fe 86 00 00 44 0f b6 46 45 39 bd a0 00 00 00 7e 0d 41 80 c8 01 48 8b 1d 0e 88 8d 01 eb 15 c6 46 44 02 41 80 e0 fe",
            "relation truce bonus, expiry call, and expired reason/flag update",
        )
        .uses(&[REL_TRUCE_BONUS, REL_TRUCE_DATE, REL_TRUCE_REASON, REL_FLAGS_45]),
        Point::keep(
            CALC_TRUCE_EXPIRY_FN,
            "40 53 48 83 ec 20 8b 02 48 8b d9 89 01 44 0f af 05 43 df 8c 01",
            "truce expiry date computation",
        )
        .recorded(&CALC_TRUCE_EXPIRY_AT),
        Point::keep(DECAY_TIMER_FN, "f6 41 46 08 4c 8b c1 75 47 44 0f b7 49 18 66 45 85 c9 7e 3c", "relation monthly decay timer")
            .uses(&[REL_FLAGS_46, REL_DECAY_TIMER])
            .recorded(&DECAY_TIMER_AT),
        Point::keep(
            OPINION_LIST_FN,
            "48 8b 41 10 48 8b 11 48 c1 e8 20 48 0f bf c8 85 c9 78 1e 3b 8a 14 03 00 00 7d 16 48 8b 82 08 03 00 00",
            "relation opinion modifier list lookup",
        )
        .uses(&[COUNTRY_RELATION_OTHER, DIPLO_OPINIONS_ITEMS, DIPLO_OPINIONS]),
        Point::keep(0xa70026, "83 7c c8 14 00 48 8d 04 c8", "relation opinion modifier list count").uses(&[DIPLO_OPINIONS_COUNT]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::campaign_cache::verify_identity_relations;
    use eu4_harmony_core_native::objects::campaign::tag;

    #[test]
    fn identity_relation_verifier_accepts_identity_and_rejects_mismatch() {
        let diplo = 0x1000_0000usize;
        let mut buf = vec![0u64; (COUNTRY_RELATION_SIZE * 3) / 8];
        let base = buf.as_mut_ptr() as usize;
        for i in 0..3 {
            let slot = base + i * COUNTRY_RELATION_SIZE;
            unsafe {
                *(slot as *mut usize) = diplo;
                *((slot + COUNTRY_RELATION_OTHER) as *mut u64) = (i as u64) << tag::INDEX;
            }
        }
        assert!(unsafe { verify_identity_relations(diplo, base, 3) });

        unsafe { *((base + COUNTRY_RELATION_SIZE + COUNTRY_RELATION_OTHER) as *mut u64) = 99u64 << tag::INDEX };
        assert!(!unsafe { verify_identity_relations(diplo, base, 3) });
    }

    #[test]
    fn truce_skip_guard_handles_standard_and_early_timeline_boundaries() {
        let start_date = 1444 * 365;
        let cur_date = 1450 * 365;
        let prev_date = cur_date - 15 * 365;
        let std_win = |truce_date| TruceDateWindow { world_valid: true, truce_date, prev_date, cur_date, start_date };

        // Active truce flag or missing world always requires a call.
        assert!(truce_needs_update(1, std_win(0), || 2, || 0));
        assert!(truce_needs_update(0, TruceDateWindow { world_valid: false, ..std_win(0) }, || 2, || 0));

        // Standard date guards skip without consulting reason44 or expiry.
        assert!(!truce_needs_update(0, std_win(prev_date), || panic!("unused"), || panic!("unused")));
        assert!(!truce_needs_update(0, std_win(cur_date + 1), || panic!("unused"), || panic!("unused")));
        assert!(!truce_needs_update(
            0,
            TruceDateWindow { world_valid: true, truce_date: start_date, prev_date, cur_date: start_date, start_date },
            || panic!("unused"),
            || panic!("unused"),
        ));

        // Early-timeline negative prev_date (years 1-15 AD): default truce_date = 0 > prev_date.
        let early_start = 4 * 365;
        let early_cur = 6 * 365;
        let early_prev = early_cur - 15 * 365;
        assert!(early_prev < 0);
        let early_win = TruceDateWindow { world_valid: true, truce_date: 0, prev_date: early_prev, cur_date: early_cur, start_date: early_start };
        // reason44 == 2 and expiry <= cur_date -> guaranteed no-op skip.
        assert!(!truce_needs_update(0, early_win, || 2, || 5 * 365));
        assert!(!truce_needs_update(0, early_win, || 2, || early_cur));
        // expiry > cur_date -> must call.
        assert!(truce_needs_update(0, early_win, || 2, || early_cur + 1));
        // reason44 != 2 -> must call.
        assert!(truce_needs_update(0, early_win, || 1, || 0));
    }
}
