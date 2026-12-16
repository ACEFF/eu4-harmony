//! Adding or subtracting one set of modifiers from another (`0x8ea420` /
//! `0x8ea730`, `docs/game/countries/modifiers.md`).
//!
//! Replaces `0x8ea420` and `0x8ea730` whole-function through
//! [`super::modifier_set::sum_live`], keeping the `by_modifier` decoding,
//! per-thread `FastIndex`, SSE2 empty-slot skipping, and native
//! allocator/source-vector logic in one shared module.
use super::modifier_set::{self, ADDED_CAP, CAP, PAIRS_OWNER};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::ModifierSet;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};

/// The two functions, `(set, added) -> set`.
const ADD: usize = 0x8ea420;
const TAKE_AWAY: usize = 0x8ea730;

type Sum = unsafe extern "C" fn(usize, usize) -> usize;

static ORIGINAL_ADD: Function<Sum> = Function::new();
static ORIGINAL_TAKE_AWAY: Function<Sum> = Function::new();

#[called_by_game]
unsafe extern "C" fn add(set: usize, added: usize) -> usize {
    let checked = speed::checked(&SPEED_UP);
    unsafe {
        modifier_set::sum_live(set, added, false, checked, |modifier, found, game| {
            speed::compared(&SPEED_UP, found == game, || format!("modifier {modifier}: the index found pair {found:?}, the game's search {game:?}"));
        })
    }
}

#[called_by_game]
unsafe extern "C" fn take_away(set: usize, added: usize) -> usize {
    let checked = speed::checked(&SPEED_UP);
    unsafe {
        modifier_set::sum_live(set, added, true, checked, |modifier, found, game| {
            speed::compared(&SPEED_UP, found == game, || format!("modifier {modifier}: the index found pair {found:?}, the game's search {game:?}"));
        })
    }
}

/// Checked, every search made through the index is made as the game's too.
pub const SPEED_UP: SpeedUp = SpeedUp::new("modifier-sums", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(ADD, "40 55 41 55 48 83 ec 48 4c 63 4a 64 45 33 c0 4c", "modifiers added to a set", add as Sum, &ORIGINAL_ADD)
            .uses(&[ModifierSet::COUNT]),
        Point::replace(TAKE_AWAY, "40 55 41 55 48 83 ec 48 4c 63 4a 64 45 33 c0 4c", "modifiers taken from a set", take_away as Sum, &ORIGINAL_TAKE_AWAY)
            .uses(&[ModifierSet::COUNT]),
        Point::keep(0x8ea4a6, "80 7d 10 00 74 24", "set kept by modifier, added to").uses(&[ModifierSet::BY_MODIFIER]),
        Point::keep(0x8ea4f4, "8b 45 64 8b 4d 60 ff c0 3b c1", "set's pair capacity check").uses(&[ModifierSet::COUNT, CAP]),
        Point::keep(0x8ea558, "48 8b 45 50 48 8d 4d 50 ff 50 10", "set's old pairs released").uses(&[PAIRS_OWNER]),
        Point::keep(0x8ea5de, "48 3b 55 48", "set's source vector capacity").uses(&[ADDED_CAP]),
        Point::keep(0x8ea7b8, "80 7d 10 00 74 24", "set kept by modifier, taken from").uses(&[ModifierSet::BY_MODIFIER]),
        Point::keep(0x8ea57e, "48 8b 45 58 01 5c c8 04", "set's pair found, added to").uses(&[ModifierSet::PAIRS]),
    ]
}
