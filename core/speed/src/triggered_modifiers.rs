//! Eliminates redundant Pass-2 re-evaluation of active triggered modifiers in
//! `CCountry::UpdateTriggeredModifiers` (`0x2ec1d0`,
//! `docs/game/day/monthly-update.md`).
//!
//! Each monthly update, `0x2ec1d0(country, notify)` executes two loops:
//!
//! 1. **Pass 1 (`0x2ec221..0x2ec9fb`)**: iterates every triggered modifier in
//!    the global database (`0xd2fc40`) and calls `0xd2f6b0(mod_ptr, tag)`.
//!    Any modifier that evaluates true and is not already in the country's
//!    active list (`country + 0x220`, count at `+0x230`) is appended.
//! 2. **Pass 2 (`0x2eca01..0x2ece7d`)**: iterates every modifier in
//!    `country + 0x220` and calls `0xd2f6b0(mod_ptr, tag)` a **second time**
//!    to remove any modifier that no longer holds.
//!
//! When a country already has active triggered modifiers (`initial_count > 0`,
//! deferred-delete flag at `country + 0x234 == 0`) and Pass 1 neither added any
//! modifier nor did Pass 2 remove one yet (`cur_count == initial_count` with
//! no prior divergence), no state has mutated since Pass 1 evaluated those
//! exact `(mod_ptr, tag)` pairs. Recording Pass 1's verdicts for the initially
//! active modifiers lets Pass 2 reuse them directly without invoking `0xd2f6b0`
//! a second time.
//!
//! Any mutation latches a sticky `poisoned` flag on the active scan — when
//! `cur_count != initial_count`, when Pass 2 is about to remove a modifier
//! (`verdict == 0`), or on nested `0x2ec1d0` re-entry — preventing count-ABA
//! bugs (e.g. Pass 1 adds 1 modifier, Pass 2 removes 1 modifier returning the
//! count to `initial_count`) and preserving inter-modifier dependencies
//! (`has_country_modifier`) identically.
//!
//! Checked mode (`speed::checked`) verifies every reused Pass-2 verdict against
//! a live call to `0xd2f6b0`.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::campaign::{country::TAG as COUNTRY_TAG, Tag};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};

const UPDATE_TRIGGERED_MODIFIERS_FN: usize = 0x2ec1d0;
const EVAL_TRIGGERED_MODIFIER_FN: usize = 0xd2f6b0;

/// `CCountry + 0x220`: doubly-linked list head of active `CTriggeredModifier*`.
const COUNTRY_TRIGMOD_HEAD: usize = 0x220;
/// `CCountry + 0x228`: doubly-linked list tail (validated at `0x2ec9b4` alongside count).
const COUNTRY_TRIGMOD_TAIL: usize = 0x228;
/// `CCountry + 0x230`: `i32` count of active triggered modifiers.
const COUNTRY_TRIGMOD_COUNT: usize = 0x230;
/// `CLinkedList + 0x14` (`CCountry + 0x234`): nonzero when removal is deferred
/// without decrementing `+0x10` count (`0x190afa`).
const LIST_DEFERRED_DELETE: usize = 0x14;
const COUNTRY_TRIGMOD_DEFERRED: usize = COUNTRY_TRIGMOD_HEAD + LIST_DEFERRED_DELETE;
/// Doubly-linked list node `+0x10`: `next` pointer (`*node` is `mod_ptr`).
const LIST_NODE_NEXT: usize = 0x10;

const UNSET: u8 = 0xff;

type UpdateTriggeredModifiersFn = unsafe extern "C" fn(usize, u8);
type EvalTriggeredModifierFn = unsafe extern "C" fn(usize, u64) -> u8;

static ORIGINAL_UPDATE_TRIGMODS: Function<UpdateTriggeredModifiersFn> = Function::new();
static ORIGINAL_EVAL_TRIGMOD: Function<EvalTriggeredModifierFn> = Function::new();

/// Fast global gate so `0xd2f6b0` calls outside armed `0x2ec1d0` scans skip
/// thread-local `RefCell` access completely.
static ACTIVE_SCANS: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, PartialEq, Eq)]
enum ProbeResult {
    /// Not tracking this call or scan has been poisoned; evaluate live.
    Bypass,
    /// First visit to a tracked modifier (Pass 1); evaluate live and record.
    RecordPass1,
    /// Cached Pass-1 verdict for Pass 2.
    Hit(u8),
}

#[derive(Default)]
struct ActiveScan {
    depth: u32,
    poisoned: bool,
    country: usize,
    tag: u64,
    initial_count: i32,
    /// `(mod_ptr, pass1_verdict)` for modifiers present in `country + 0x220`
    /// at entry to `0x2ec1d0`. `UNSET` before Pass 1 visits `mod_ptr`, then
    /// `0` or `1`.
    tracked: Vec<(usize, u8)>,
}

impl ActiveScan {
    #[inline]
    fn begin(&mut self, country: usize, tag: u64, initial_count: i32) {
        self.poisoned = false;
        self.country = country;
        self.tag = tag;
        self.initial_count = initial_count;
        self.tracked.clear();
    }

    #[inline]
    fn poison(&mut self) {
        self.poisoned = true;
        self.tracked.clear();
    }

    #[inline]
    fn probe(&mut self, tag: u64, cur_count: i32, mod_ptr: usize) -> ProbeResult {
        if self.depth != 1 || self.poisoned || self.country == 0 || self.tag != tag {
            return ProbeResult::Bypass;
        }
        if cur_count != self.initial_count {
            self.poison();
            return ProbeResult::Bypass;
        }
        for &(ptr, verdict) in &self.tracked {
            if ptr == mod_ptr {
                if verdict == UNSET {
                    return ProbeResult::RecordPass1;
                }
                if verdict == 0 {
                    // Pass 2 is about to remove this modifier; any later
                    // modifier in Pass 2 must evaluate against the mutated list.
                    self.poison();
                }
                return ProbeResult::Hit(verdict);
            }
        }
        ProbeResult::Bypass
    }

    #[inline]
    fn record_pass1(&mut self, tag: u64, mod_ptr: usize, verdict: u8) {
        if self.depth != 1 || self.poisoned || self.tag != tag {
            return;
        }
        for (ptr, slot) in &mut self.tracked {
            if *ptr == mod_ptr {
                *slot = verdict;
                return;
            }
        }
    }

    #[inline]
    fn clear(&mut self) {
        self.poisoned = false;
        self.country = 0;
        self.tag = 0;
        self.initial_count = 0;
        self.tracked.clear();
    }
}

thread_local! {
    static SCAN: RefCell<ActiveScan> = RefCell::new(ActiveScan::default());
}

struct ScanGuard;

impl Drop for ScanGuard {
    fn drop(&mut self) {
        ACTIVE_SCANS.fetch_sub(1, Ordering::Relaxed);
        SCAN.with(|cell| {
            let mut s = cell.borrow_mut();
            s.depth = s.depth.saturating_sub(1);
            if s.depth == 0 {
                s.clear();
            }
        });
    }
}

#[called_by_game]
unsafe extern "C" fn update_triggered_modifiers_hook(country: usize, notify: u8) {
    if country == 0 {
        return unsafe { ORIGINAL_UPDATE_TRIGMODS.get()(country, notify) };
    }
    let tag = unsafe { *((country + COUNTRY_TAG) as *const u64) };
    if !Tag(tag).valid() {
        return unsafe { ORIGINAL_UPDATE_TRIGMODS.get()(country, notify) };
    }
    let initial_count = unsafe { *((country + COUNTRY_TRIGMOD_COUNT) as *const i32) };
    let deferred = unsafe { *((country + COUNTRY_TRIGMOD_DEFERRED) as *const u8) };
    if initial_count <= 0 || deferred != 0 {
        // Empty active list (nothing for Pass 2 to reuse) or deferred-deletion
        // mode (where `0x190ad0` removes nodes without decrementing count).
        return unsafe { ORIGINAL_UPDATE_TRIGMODS.get()(country, notify) };
    }

    ACTIVE_SCANS.fetch_add(1, Ordering::Relaxed);
    let _guard = ScanGuard;
    SCAN.with(|cell| {
        let mut s = cell.borrow_mut();
        s.depth += 1;
        if s.depth != 1 {
            // Re-entrant call may mutate state; permanently disarm the outer scan.
            s.poison();
            return;
        }
        s.begin(country, tag, initial_count);
        let mut node = unsafe { *((country + COUNTRY_TRIGMOD_HEAD) as *const usize) };
        let mut steps = 0i32;
        while node != 0 && steps < initial_count {
            let mod_ptr = unsafe { *(node as *const usize) };
            s.tracked.push((mod_ptr, UNSET));
            node = unsafe { *((node + LIST_NODE_NEXT) as *const usize) };
            steps += 1;
        }
    });

    unsafe { ORIGINAL_UPDATE_TRIGMODS.get()(country, notify) };
}

#[called_by_game]
unsafe extern "C" fn eval_triggered_modifier_hook(mod_ptr: usize, tag: u64) -> u8 {
    if ACTIVE_SCANS.load(Ordering::Relaxed) == 0 {
        return unsafe { ORIGINAL_EVAL_TRIGMOD.get()(mod_ptr, tag) };
    }

    let action = SCAN.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.depth != 1 || s.poisoned || s.country == 0 || s.tag != tag {
            return ProbeResult::Bypass;
        }
        let cur_count = unsafe { *((s.country + COUNTRY_TRIGMOD_COUNT) as *const i32) };
        s.probe(tag, cur_count, mod_ptr)
    });

    match action {
        ProbeResult::Hit(v) => {
            if speed::checked(&SPEED_UP) {
                let expected = unsafe { ORIGINAL_EVAL_TRIGMOD.get()(mod_ptr, tag) };
                speed::compared(&SPEED_UP, expected == v, || {
                    format!("triggered-modifiers (0x2ec1d0 pass-2): cached={v} != expected={expected} for mod={mod_ptr:#x} tag={tag:#x}")
                });
                return expected;
            }
            v
        }
        ProbeResult::RecordPass1 => {
            let result = unsafe { ORIGINAL_EVAL_TRIGMOD.get()(mod_ptr, tag) };
            SCAN.with(|cell| {
                cell.borrow_mut().record_pass1(tag, mod_ptr, result);
            });
            result
        }
        ProbeResult::Bypass => unsafe { ORIGINAL_EVAL_TRIGMOD.get()(mod_ptr, tag) },
    }
}

/// Checked: verifies every skipped Pass-2 triggered-modifier re-evaluation
/// against a live call to `0xd2f6b0`.
pub const SPEED_UP: SpeedUp = SpeedUp::new("triggered-modifiers", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            UPDATE_TRIGGERED_MODIFIERS_FN,
            "88 54 24 10 55 53 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 98",
            "country monthly triggered modifiers update",
            update_triggered_modifiers_hook as UpdateTriggeredModifiersFn,
            &ORIGINAL_UPDATE_TRIGMODS,
        ),
        Point::keep(
            0x2ec9b4,
            "49 89 85 28 02 00 00 41 8b 95 30 02 00 00 8d 4a 01 41 89 8d 30 02 00 00",
            "country triggered-modifier list tail and count increment",
        )
        .uses(&[COUNTRY_TRIGMOD_TAIL, COUNTRY_TRIGMOD_COUNT]),
        Point::keep(
            0x2eca01,
            "49 8b bd 20 02 00 00 48 85 ff 0f 84 6c 04 00 00 48 8b 37 48 8b 7f 10 48 89 75 98 49 8b 55 20 48 8b ce e8 88 2c a4 00",
            "country triggered-modifier Pass-2 active-list walk and 0xd2f6b0 call",
        )
        .uses(&[COUNTRY_TRIGMOD_HEAD, LIST_NODE_NEXT, COUNTRY_TAG]),
        Point::keep(0x190afa, "80 7b 14 00 74 0c c6 41 18 01 b0 01 48 83 c4 20 5b c3", "triggered-modifier list deferred-deletion flag check")
            .uses(&[LIST_DEFERRED_DELETE]),
        Point::replace(
            EVAL_TRIGGERED_MODIFIER_FN,
            "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c 89 74 24 20",
            "triggered modifier potential/trigger evaluation",
            eval_triggered_modifier_hook as EvalTriggeredModifierFn,
            &ORIGINAL_EVAL_TRIGMOD,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed_scan(mods: &[usize]) -> ActiveScan {
        let mut s = ActiveScan { depth: 1, ..ActiveScan::default() };
        s.begin(0x1000, 0x1234, mods.len() as i32);
        for &m in mods {
            s.tracked.push((m, UNSET));
        }
        s
    }

    #[test]
    fn pass1_records_and_pass2_reuses_when_unchanged() {
        let mut s = armed_scan(&[0xaaa, 0xbbb]);
        assert_eq!(s.probe(0x1234, 2, 0xaaa), ProbeResult::RecordPass1);
        s.record_pass1(0x1234, 0xaaa, 1);
        assert_eq!(s.probe(0x1234, 2, 0xbbb), ProbeResult::RecordPass1);
        s.record_pass1(0x1234, 0xbbb, 1);
        // Untracked modifier in Pass 1 bypasses without poisoning while count stays 2.
        assert_eq!(s.probe(0x1234, 2, 0xccc), ProbeResult::Bypass);
        // Pass 2 reuses both verdicts.
        assert_eq!(s.probe(0x1234, 2, 0xaaa), ProbeResult::Hit(1));
        assert_eq!(s.probe(0x1234, 2, 0xbbb), ProbeResult::Hit(1));
        assert!(!s.poisoned);
    }

    #[test]
    fn count_aba_does_not_rearm_stale_verdicts() {
        // Enter with [M1, M2] (count = 2). Pass 1 caches M1=0, M2=1, then adds M3 (count = 3).
        let mut s = armed_scan(&[0x101, 0x102]);
        assert_eq!(s.probe(0x1234, 2, 0x101), ProbeResult::RecordPass1);
        s.record_pass1(0x1234, 0x101, 0);
        assert_eq!(s.probe(0x1234, 2, 0x102), ProbeResult::RecordPass1);
        s.record_pass1(0x1234, 0x102, 1);
        // Pass 2 reaches M1 with count = 3 (M3 was added): bypasses and latches poisoned.
        assert_eq!(s.probe(0x1234, 3, 0x101), ProbeResult::Bypass);
        assert!(s.poisoned);
        // M1 is removed, dropping count back to 2 == initial_count (ABA): M2 must still bypass.
        assert_eq!(s.probe(0x1234, 2, 0x102), ProbeResult::Bypass);
    }

    #[test]
    fn pass2_removal_verdict_poisons_subsequent_modifiers() {
        let mut s = armed_scan(&[0x101, 0x102]);
        assert_eq!(s.probe(0x1234, 2, 0x101), ProbeResult::RecordPass1);
        s.record_pass1(0x1234, 0x101, 0);
        assert_eq!(s.probe(0x1234, 2, 0x102), ProbeResult::RecordPass1);
        s.record_pass1(0x1234, 0x102, 1);
        // Pass 2 reuses M1's false verdict once, then poisons so M2 evaluates live.
        assert_eq!(s.probe(0x1234, 2, 0x101), ProbeResult::Hit(0));
        assert!(s.poisoned);
        assert_eq!(s.probe(0x1234, 2, 0x102), ProbeResult::Bypass);
    }

    #[test]
    fn tag_mismatch_and_reentrancy_poison_are_handled() {
        let mut s = armed_scan(&[0x101]);
        assert_eq!(s.probe(0x9999, 1, 0x101), ProbeResult::Bypass);
        assert!(!s.poisoned);
        s.record_pass1(0x1234, 0x101, 1);
        // Simulate nested re-entry poisoning outer scan.
        s.depth += 1;
        s.poison();
        s.depth -= 1;
        assert_eq!(s.probe(0x1234, 1, 0x101), ProbeResult::Bypass);
    }
}
