//! Eliminates the daily O(N_tags) scan of every living country's relation array
//! in `CCountry::UpdateTradeRoutes` (`0x2ee070`, called once per living country
//! from `0x2ee280`).
//!
//! `0x2ee070(country)` walks every 72-byte `CRelation` slot in
//! `country + 0x1510..+0x1518` (1,380 slots = 99 KB in vanilla, up to 3,755
//! slots = 270 KB in large timeline mods) solely to test bit 2 (`0x04`) of
//! `rel + 0x46` (clearing it when `[world + 0x74c8] == 0`, and otherwise
//! clearing fleet trade routes if any slot had bit 2 set).
//!
//! Exhaustive disassembly of `eu4.exe` establishes two invariants:
//!
//! 1. Every single one of the 37 sites that executes `or byte ptr [rel+0x46], 4`
//!    (plus `0xa6ae80` `CRelation::Transfer` via `0x28ad30`) immediately sets
//!    `country + 0x2884 = 1` (the `diplomatic_listbox` dirty flag) on both
//!    endpoint countries. `CRelation::ReadMember` (`0xa65920`) only runs during
//!    save loading (`0x74b8a0`), which increments `world_generation()`.
//! 2. The only code in `eu4.exe` that reads or clears `country + 0x2884` is
//!    `CDiplomacyView::UpdateDiplomaticListbox` (`0xf01dc0`), which tests
//!    `cmp byte ptr [country + 0x2884], 0` (nonzero = dirty) and then stores `0`.
//!
//! Under Harmony's `WorldGate`, `CInGameIdler::Update` (`0xf01dc0`) is mutually
//! exclusive with `CSession::Update` (`0x2ee280` -> `0x2ee070`, single-threaded),
//! so `0x2ee070`, `0xf01dc0`, and native diplomacy writers never execute
//! concurrently.
//!
//! We therefore turn `country + 0x2884` into a 3-state marker:
//! - `1`: written by any native diplomacy mutation (dirty for both UI and `0x2ee070`).
//! - `2`: `0x2ee070` has cleared all `rel + 0x46` bit-2 flags, while the UI still
//!   sees `2 != 0` and refreshes `diplomatic_listbox` identically when opened.
//! - `0`: cleared by `0xf01dc0` (UI refreshed). If `0xf01dc0` observes `1` before
//!   clearing to `0`, it sets a per-country bit in `UI_CLEARED_DIRTY` so `0x2ee070`
//!   still runs once on the next daily update.
//!
//! Whenever a country has been initialized for the current `world_generation`,
//! `[world + 0x74c8] == 0`, `country + 0x2884 != 1`, and `UI_CLEARED_DIRTY[idx]`
//! is clear, no writer can have set `rel + 0x46` bit 2 since the previous scan,
//! so `0x2ee070` is a guaranteed O(1) no-op.
//!
//! Checked mode (`speed::checked`) verifies on every skipped call that zero
//! slots in `country + 0x1510..+0x1518` actually have `(flags46 & 4) != 0`.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::campaign::{
    countries,
    country::{RELATIONS as COUNTRY_RELATIONS, RELATION_SIZE as COUNTRY_RELATION_SIZE, TAG as COUNTRY_TAG},
    globals::{COUNTRY_MANAGER, WORLD},
    tag,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

const UPDATE_TRADE_ROUTES_FN: usize = 0x2ee070;
const UPDATE_DIPLO_LISTBOX_FN: usize = 0xf01dc0;

/// `CWorld + 0x74c8`: active `CSaveGame*` loader pointer during save loading
/// (null during normal gameplay).
const WORLD_SAVE_LOADER_PTR: usize = 0x74c8;
/// `CCountry + 0x2884`: diplomacy dirty flag set to `1` by every `rel+0x46 |= 4` site.
const COUNTRY_DIPLO_DIRTY: usize = 0x2884;
/// `CRelation + 0x46`: relation flags byte (bit 2 = `0x04`).
const REL_FLAGS_46: usize = 0x46;
/// `CDiplomacyView + 0x138`: currently viewed country tag.
const VIEW_TAG: usize = 0x138;

/// Maximum positive `i16` tag index supported by the bitsets (`32,768` tags).
const BITSET_WORDS: usize = 512;
const MAX_TAG_IDX: usize = BITSET_WORDS * 64;

type UpdateTradeRoutesFn = unsafe extern "C" fn(usize);
type UpdateDiploListboxFn = unsafe extern "C" fn(usize);

static ORIGINAL_UPDATE_TRADE_ROUTES: Function<UpdateTradeRoutesFn> = Function::new();
static ORIGINAL_UPDATE_DIPLO_LISTBOX: Function<UpdateDiploListboxFn> = Function::new();

static TRACKED_WORLD_GEN: AtomicU64 = AtomicU64::new(0);
static INITIALIZED: [AtomicU64; BITSET_WORDS] = [const { AtomicU64::new(0) }; BITSET_WORDS];
static UI_CLEARED_DIRTY: [AtomicU64; BITSET_WORDS] = [const { AtomicU64::new(0) }; BITSET_WORDS];

/// Resets per-session tracking when `world_generation()` changes.
/// Called sequentially under `WorldGate` from `0x2ee070` (`0x2ee280` daily loop).
#[inline]
fn sync_world_gen(world_gen: u64) {
    if TRACKED_WORLD_GEN.load(Ordering::Acquire) != world_gen {
        for word in &INITIALIZED {
            word.store(0, Ordering::Relaxed);
        }
        for word in &UI_CLEARED_DIRTY {
            word.store(0, Ordering::Relaxed);
        }
        TRACKED_WORLD_GEN.store(world_gen, Ordering::Release);
    }
}

#[inline]
fn test_bit(bits: &[AtomicU64; BITSET_WORDS], idx: usize) -> bool {
    (bits[idx >> 6].load(Ordering::Acquire) & (1u64 << (idx & 63))) != 0
}

#[inline]
fn set_bit(bits: &[AtomicU64; BITSET_WORDS], idx: usize) {
    bits[idx >> 6].fetch_or(1u64 << (idx & 63), Ordering::Release);
}

#[inline]
fn take_bit(bits: &[AtomicU64; BITSET_WORDS], idx: usize) -> bool {
    let mask = 1u64 << (idx & 63);
    let word = &bits[idx >> 6];
    if (word.load(Ordering::Acquire) & mask) == 0 {
        return false;
    }
    (word.fetch_and(!mask, Ordering::AcqRel) & mask) != 0
}

#[inline]
fn needs_trade_route_scan(was_init: bool, flag: u8, ui_dirty: bool) -> bool {
    !was_init || flag == 1 || ui_dirty
}

#[called_by_game]
unsafe extern "C" fn update_diplo_listbox_hook(view: usize) {
    if view != 0 {
        let m = eu4_harmony_core_native::hooked_memory();
        let raw_tag = unsafe { *((view + VIEW_TAG) as *const u64) };
        let idx = (raw_tag >> tag::INDEX) as i16;
        if idx >= 0 && (idx as usize) < MAX_TAG_IDX {
            let mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
            if let Some((items, count)) = unsafe { countries::list_and_count(mgr) } {
                if (idx as usize) < count {
                    let country = unsafe { *((items as *const usize).add(idx as usize)) };
                    if country != 0 {
                        let flag = unsafe { AtomicU8::from_ptr((country + COUNTRY_DIPLO_DIRTY) as *mut u8) };
                        if flag.load(Ordering::Acquire) == 1 {
                            set_bit(&UI_CLEARED_DIRTY, idx as usize);
                        }
                    }
                }
            }
        }
    }
    unsafe { ORIGINAL_UPDATE_DIPLO_LISTBOX.get()(view) };
}

#[called_by_game]
unsafe extern "C" fn update_trade_routes_hook(country: usize) {
    if country == 0 {
        return unsafe { ORIGINAL_UPDATE_TRADE_ROUTES.get()(country) };
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    if world == 0 || unsafe { *((world + WORLD_SAVE_LOADER_PTR) as *const usize) } != 0 {
        return unsafe { ORIGINAL_UPDATE_TRADE_ROUTES.get()(country) };
    }

    let raw_tag = unsafe { *((country + COUNTRY_TAG) as *const u64) };
    let idx = (raw_tag >> tag::INDEX) as i16;
    if idx < 0 || (idx as usize) >= MAX_TAG_IDX {
        return unsafe { ORIGINAL_UPDATE_TRADE_ROUTES.get()(country) };
    }
    let idx = idx as usize;

    sync_world_gen(super::world_generation());

    let was_init = test_bit(&INITIALIZED, idx);
    // Load `flag` before consuming `UI_CLEARED_DIRTY` so a Release store to
    // `UI_CLEARED_DIRTY` preceding a `1 -> 0` clear in `0xf01dc0` is always seen.
    let flag_ptr = unsafe { AtomicU8::from_ptr((country + COUNTRY_DIPLO_DIRTY) as *mut u8) };
    let flag = flag_ptr.load(Ordering::Acquire);
    let ui_dirty = take_bit(&UI_CLEARED_DIRTY, idx);

    if needs_trade_route_scan(was_init, flag, ui_dirty) {
        unsafe { ORIGINAL_UPDATE_TRADE_ROUTES.get()(country) };
        if flag == 1 {
            // Transition `1 -> 2` so `0xf01dc0` still sees a nonzero UI dirty
            // flag while future daily updates know `rel+0x46` bit 2 is clean.
            let _ = flag_ptr.compare_exchange(1, 2, Ordering::AcqRel, Ordering::Acquire);
        }
        if !was_init {
            set_bit(&INITIALIZED, idx);
        }
        return;
    }

    if speed::checked(&SPEED_UP) {
        let rel_begin = unsafe { *((country + COUNTRY_RELATIONS) as *const usize) };
        let rel_end = unsafe { *((country + COUNTRY_RELATIONS + 8) as *const usize) };
        let mut dirty_slot = None;
        if rel_begin != 0 {
            let rel_count = rel_end.saturating_sub(rel_begin) / COUNTRY_RELATION_SIZE;
            for i in 0..rel_count {
                let flags46 = unsafe { *((rel_begin + i * COUNTRY_RELATION_SIZE + REL_FLAGS_46) as *const u8) };
                if (flags46 & 4) != 0 {
                    dirty_slot = Some(i);
                    break;
                }
            }
        }
        speed::compared(&SPEED_UP, dirty_slot.is_none(), || {
            format!("trade-dirty (0x2ee070 skip): country_idx={idx} flag={flag} had rel+0x46 bit 2 set at slot {dirty_slot:?}")
        });
        if dirty_slot.is_some() {
            unsafe { ORIGINAL_UPDATE_TRADE_ROUTES.get()(country) };
        }
    }
}

/// Checked: verifies on every skipped `0x2ee070` call that no relation slot has
/// bit 2 of `+0x46` set.
pub const SPEED_UP: SpeedUp = SpeedUp::new("trade-dirty", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            UPDATE_TRADE_ROUTES_FN,
            "48 89 5c 24 18 48 89 6c 24 20 56 57 41 56 48 83 ec 30 48 8b e9 4c 8b 0d ec 1d 05 02 45 32 d2",
            "country daily trade-route dirty-flag scan",
            update_trade_routes_hook as UpdateTradeRoutesFn,
            &ORIGINAL_UPDATE_TRADE_ROUTES,
        )
        .uses(&[WORLD]),
        Point::keep(
            0x2ee0c0,
            "48 8b 95 10 15 00 00 0f b6 44 0a 46 a8 04 74 13 49 83 b9 c8 74 00 00 00 75 06 24 fb 88 44 0a 46",
            "country daily relation+0x46 bit-2 check and clear",
        )
        .uses(&[COUNTRY_RELATIONS, REL_FLAGS_46, WORLD_SAVE_LOADER_PTR]),
        Point::replace(
            UPDATE_DIPLO_LISTBOX_FN,
            "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 40 48 8b f1 48 8b 91 38 01 00 00 48 8b 05 f0 ba 43 01 48 c1 ea 20 48 0f bf d2",
            "diplomacy view listbox refresh",
            update_diplo_listbox_hook as UpdateDiploListboxFn,
            &ORIGINAL_UPDATE_DIPLO_LISTBOX,
        )
        .uses(&[VIEW_TAG, COUNTRY_MANAGER]),
        Point::keep(
            0xf01df3,
            "80 b9 84 28 00 00 00 75 0d 80 be e8 0d 00 00 00 0f 84 88 01 00 00 c6 81 84 28 00 00 00",
            "diplomacy view country+0x2884 nonzero check and zero clear",
        )
        .uses(&[COUNTRY_DIPLO_DIRTY]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitset_set_test_and_take_round_trip() {
        let bits = [const { AtomicU64::new(0) }; BITSET_WORDS];
        assert!(!test_bit(&bits, 0));
        assert!(!test_bit(&bits, 3754));
        set_bit(&bits, 3754);
        assert!(test_bit(&bits, 3754));
        assert!(!test_bit(&bits, 3753));
        assert!(take_bit(&bits, 3754));
        assert!(!test_bit(&bits, 3754));
        assert!(!take_bit(&bits, 3754));
    }

    #[test]
    fn three_state_scan_decisions_cover_all_transitions() {
        // First visit after session start/load always scans regardless of flag.
        assert!(needs_trade_route_scan(false, 0, false));
        assert!(needs_trade_route_scan(false, 1, false));
        assert!(needs_trade_route_scan(false, 2, false));

        // Initialized and clean (flag == 0 or 2, ui_dirty == false) skips.
        assert!(!needs_trade_route_scan(true, 0, false));
        assert!(!needs_trade_route_scan(true, 2, false));

        // Native diplomacy mutation (flag == 1) always scans.
        assert!(needs_trade_route_scan(true, 1, false));
        assert!(needs_trade_route_scan(true, 1, true));

        // UI cleared 1 -> 0 after setting UI_CLEARED_DIRTY still triggers one scan.
        assert!(needs_trade_route_scan(true, 0, true));
    }
}
