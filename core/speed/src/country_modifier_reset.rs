//! Skips redundant teardown and re-initialization of `CCountryModifiers`
//! (`0x93ae10` + `0x939ef0`) during monthly updates (`0x327dc0` and `0x93d130`,
//! `docs/game/day/monthly-update.md`).
//!
//! In vanilla, `CCountry::CalculateModifier` (`0x327dc0`) unconditionally calls
//! `0x93ae10` (destroying all ~90 embedded modifier sets and freeing their heap
//! buffers) followed by `0x939ef0` (re-initializing and allocating fresh
//! buffers) **before** checking whether the country even exists. For the ~1,260
//! dead countries in late-game sessions, `0x327dc0` resets an already-empty
//! `CCountryModifiers` (`state == 0`) and immediately returns. Worse still, for
//! every living country that passes the early checks, `0x327dc0` calls
//! `0x93d130` (`CCountryCachedData::RecalculateModifiers`), whose very first
//! action is to call `0x93ae10` + `0x939ef0` a **second time** on the
//! freshly initialized empty object (~2,600 redundant destructor/initializer
//! pairs per month, including the `core/repairs/src/modifiers.rs` observer on
//! `0x93ae10`).
//!
//! Skipping `0x93ae10` + `0x939ef0` whenever `CCountryModifiers` is already in
//! its fresh-empty post-`0x939ef0` state (`state == 0`, matching owner pointer
//! at `+0x6df0`, `by_modifier == 1`, empty `COPIES` and `OWN + ADDED` vectors,
//! and no deferred sets waiting in the modifier-leak repair) eliminates both
//! redundant resets while preserving every repair invariant.
//!
//! Checked mode (`speed::checked`) verifies that skipped modifier sets are
//! already zero-valued and remain fresh-empty after running the original
//! `0x93ae10` + `0x939ef0` pair, and lets `0x327dc0` continue through its own
//! early-return checks.
use super::modifier_set::ModifierSetView;
use eu4_harmony_core_native::objects::campaign::{
    country::MODIFIERS as COUNTRY_MODIFIERS, functions::MODIFIERS_DESTRUCTOR, modifier_set, modifiers as native_modifiers,
};
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::sync::atomic::{AtomicUsize, Ordering};

/// `0x327f7f..0x327f9b` (28 bytes) inside `0x327dc0`:
/// `lea r15, [rsi+0x28c0]; lea rcx, [r15+8]; call 0x93ae10; mov rdx, [r15]; lea rcx, [r15+8]; call 0x939ef0`.
const CALC_MOD_RESET_SITE: usize = 0x327f7f;
const CALC_MOD_AFTER_RESET: usize = 0x327f9b;

/// `0x93d146..0x93d160` (26 bytes) inside `0x93d130`:
/// `lea r15, [rcx+8]; mov rsi, rcx; mov rcx, r15; call 0x93ae10; mov rdx, [rsi]; mov rcx, r15; call 0x939ef0`.
const REBUILD_RESET_SITE: usize = 0x93d146;
const REBUILD_AFTER_RESET: usize = 0x93d160;

/// `CCountryModifiers` initializer (`(mods, owner)`).
const MODIFIERS_INIT: usize = 0x939ef0;

/// Offset of `CCountryModifiers` inside `CCountryCachedData` (`country + 0x28c0`).
const CACHED_DATA_MODS: usize = 8;
/// Fields inside `CCountryModifiers` (`country + 0x28c8`).
const MODS_STATE: usize = native_modifiers::STATE;
const MODS_MAIN_BY_MODIFIER: usize = native_modifiers::OWN + modifier_set::BY_MODIFIER;
const MODS_MAIN_ADDED: usize = native_modifiers::OWN + modifier_set::ADDED;
const MODS_OWNER: usize = 0x6df0;

static MODIFIERS_INIT_AT: AtomicUsize = AtomicUsize::new(0);

#[inline]
unsafe fn vec_is_empty(vec_addr: usize) -> bool {
    let begin = unsafe { *(vec_addr as *const usize) };
    let end = unsafe { *((vec_addr + 8) as *const usize) };
    begin == end
}

/// Returns `true` when `mods` (`CCountryModifiers*`) is already in the exact
/// clean post-`0x939ef0` state (`state == 0`, owner matches `*cached_data`,
/// `by_modifier == 1`, no owned `COPIES`, no `OWN.ADDED` references, and no
/// deferred sets waiting in the modifier-leak repair).
#[inline]
unsafe fn is_fresh_empty(mods: usize, owner: usize) -> bool {
    if mods == 0 {
        return false;
    }
    let state = unsafe { *((mods + MODS_STATE) as *const u32) };
    let cur_owner = unsafe { *((mods + MODS_OWNER) as *const usize) };
    let by_mod = unsafe { *((mods + MODS_MAIN_BY_MODIFIER) as *const u8) };
    state == 0
        && cur_owner == owner
        && by_mod == 1
        && unsafe { vec_is_empty(mods + native_modifiers::COPIES) }
        && unsafe { vec_is_empty(mods + MODS_MAIN_ADDED) }
        && !native_modifiers::has_waiting(mods)
}

#[inline]
unsafe fn call_dtor_and_init(mods: usize, owner: usize) {
    type DtorFn = unsafe extern "C" fn(usize);
    type InitFn = unsafe extern "C" fn(usize, usize);
    let m = eu4_harmony_core_native::hooked_memory();
    let dtor: DtorFn = unsafe { std::mem::transmute(m.at(MODIFIERS_DESTRUCTOR.rva())) };
    let init: InitFn = unsafe { std::mem::transmute(MODIFIERS_INIT_AT.load(Ordering::Acquire)) };
    unsafe {
        dtor(mods);
        init(mods, owner);
    }
}

/// Checks whether the main `CModifierSet` and legitimacy sub-sets in a freshly
/// initialized `CCountryModifiers` contain only zero values / empty entries.
unsafe fn main_modifier_values_all_zero(mods: usize) -> bool {
    let view = unsafe { ModifierSetView::from_native(mods + native_modifiers::OWN) };
    if !view.by_modifier() {
        return view.count() == 0;
    }
    if !view.has_pairs() {
        return false;
    }
    for i in 0..view.count() {
        if unsafe { view.pair(i).1 } != 0 {
            return false;
        }
    }
    let leg1 = unsafe { ModifierSetView::from_native(mods + native_modifiers::LEGITIMACY_EFFECTS) };
    let leg2 = unsafe { ModifierSetView::from_native(mods + native_modifiers::LEGITIMACY_EFFECTS_SECOND) };
    leg1.count() == 0 && leg2.count() == 0
}

/// Called from `0x327f7f` inside `0x327dc0`. Skips the teardown/init pair when
/// `CCountryModifiers` is already fresh-empty, then returns to `0x327f9b` so
/// the game's own early-return checks execute unmodified.
unsafe fn on_calc_mod_reset(country: usize) {
    let cached_data = country + COUNTRY_MODIFIERS;
    let mods = cached_data + CACHED_DATA_MODS;
    let owner = unsafe { *(cached_data as *const usize) };
    if unsafe { is_fresh_empty(mods, owner) } {
        if speed::checked(&SPEED_UP) {
            let zero_before = unsafe { main_modifier_values_all_zero(mods) };
            unsafe { call_dtor_and_init(mods, owner) };
            let still_fresh = unsafe { is_fresh_empty(mods, owner) && main_modifier_values_all_zero(mods) };
            speed::compared(&SPEED_UP, zero_before && still_fresh, || {
                format!("country-modifier-reset (0x327dc0 skip): country={country:#x} zero_before={zero_before} still_fresh={still_fresh}")
            });
        }
        return;
    }
    unsafe { call_dtor_and_init(mods, owner) };
}

/// Called from `0x93d146` inside `0x93d130`. Skips the duplicate teardown when
/// `0x327dc0` already reset `mods` to fresh-empty state.
unsafe fn on_rebuild_reset(cached_data: usize) {
    let mods = cached_data + CACHED_DATA_MODS;
    let owner = unsafe { *(cached_data as *const usize) };
    if unsafe { is_fresh_empty(mods, owner) } {
        if speed::checked(&SPEED_UP) {
            let zero_before = unsafe { main_modifier_values_all_zero(mods) };
            unsafe { call_dtor_and_init(mods, owner) };
            let still_fresh = unsafe { is_fresh_empty(mods, owner) && main_modifier_values_all_zero(mods) };
            speed::compared(&SPEED_UP, zero_before && still_fresh, || {
                format!("country-modifier-reset (0x93d130 dedup): cached={cached_data:#x} zero_before={zero_before} still_fresh={still_fresh}")
            });
        }
        return;
    }
    unsafe { call_dtor_and_init(mods, owner) };
}

mid_hook! {
    CALC_MOD_RESET_HOOK(ctx) -> Done = CALC_MOD_AFTER_RESET => {
        // `0x327f9b` and later instructions expect `r15 = rsi + 0x28c0`.
        ctx.r15 = ctx.rsi + COUNTRY_MODIFIERS;
        unsafe { on_calc_mod_reset(ctx.rsi) };
        Exit::Done
    }
}

mid_hook! {
    REBUILD_RESET_HOOK(ctx) -> Done = REBUILD_AFTER_RESET => {
        // `0x93d160` and later instructions expect `r15 = rcx + 8` and `rsi = rcx`.
        ctx.r15 = ctx.rcx + CACHED_DATA_MODS;
        ctx.rsi = ctx.rcx;
        unsafe { on_rebuild_reset(ctx.rcx) };
        Exit::Done
    }
}

/// Checked, every skipped reset verifies that the modifier set is already
/// fresh-empty before and after running the original destructor and initializer.
pub const SPEED_UP: SpeedUp = SpeedUp::new("country-modifier-reset", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(
            CALC_MOD_RESET_SITE,
            "4c 8d be c0 28 00 00 49 8d 4f 08 e8 81 2e 61 00 49 8b 17 49 8d 4f 08 e8 55 1f 61 00",
            "country CalculateModifier destroys and re-initializes modifiers",
            &CALC_MOD_RESET_HOOK,
        )
        .uses(&[COUNTRY_MODIFIERS, CACHED_DATA_MODS]),
        Point::keep(CALC_MOD_AFTER_RESET, "4c 8b 2d d6 7e 01 02 4d 85 ed 0f 84 f7 03 00 00", "country CalculateModifier after modifier reset"),
        Point::mid_hook(
            REBUILD_RESET_SITE,
            "4c 8d 79 08 48 8b f1 49 8b cf e8 bb dc ff ff 48 8b 16 49 8b cf e8 90 cd ff ff",
            "RecalculateModifiers destroys and re-initializes modifiers",
            &REBUILD_RESET_HOOK,
        )
        .uses(&[CACHED_DATA_MODS]),
        Point::keep(REBUILD_AFTER_RESET, "44 8b 8e 2c 6e 00 00 33 ff 48 8b 05 08 2d a0 01", "RecalculateModifiers after reset"),
        Point::keep(MODIFIERS_INIT, "48 89 5c 24 10 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57", "country modifiers initializer")
            .recorded(&MODIFIERS_INIT_AT),
        Point::keep(0x93acf9, "4c 89 bf f0 6d 00 00 c6 47 18 01", "country modifiers owner pointer and by_modifier flag")
            .uses(&[MODS_OWNER, MODS_MAIN_BY_MODIFIER]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_empty_checks_state_owner_flags_vectors_and_waiting_repair() {
        assert!(!unsafe { is_fresh_empty(0, 0x1234) });

        let mut buf = vec![0u64; 0x6e00 / 8];
        let base = buf.as_mut_ptr() as usize;
        unsafe {
            *((base + MODS_OWNER) as *mut usize) = 0x1234;
            *((base + MODS_MAIN_BY_MODIFIER) as *mut u8) = 1;
            assert!(is_fresh_empty(base, 0x1234));
            assert!(!is_fresh_empty(base, 0x5678));

            // Non-empty COPIES rejects.
            *((base + native_modifiers::COPIES + 8) as *mut usize) = 8;
            assert!(!is_fresh_empty(base, 0x1234));
            *((base + native_modifiers::COPIES + 8) as *mut usize) = 0;

            // Non-empty OWN.ADDED rejects.
            *((base + MODS_MAIN_ADDED + 8) as *mut usize) = 8;
            assert!(!is_fresh_empty(base, 0x1234));
            *((base + MODS_MAIN_ADDED + 8) as *mut usize) = 0;

            // by_modifier != 1 rejects.
            *((base + MODS_MAIN_BY_MODIFIER) as *mut u8) = 0;
            assert!(!is_fresh_empty(base, 0x1234));
            *((base + MODS_MAIN_BY_MODIFIER) as *mut u8) = 1;

            // Waiting sets in modifier-leak repair reject until cleared.
            native_modifiers::mark_waiting(base);
            assert!(!is_fresh_empty(base, 0x1234));
            native_modifiers::clear_waiting(base);
            assert!(is_fresh_empty(base, 0x1234));

            // Non-zero state rejects.
            *((base + MODS_STATE) as *mut u32) = 2;
            assert!(!is_fresh_empty(base, 0x1234));
        }
    }
}
