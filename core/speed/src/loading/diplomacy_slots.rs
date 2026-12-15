//! Defer per-relation diplomatic slot recalculation (`0x4e0cb0` -> `0x93e630`)
//! while parsing a save's `gamestate` (`0x14e4240`).
//!
//! While loading `diplomacy={...}`, vanilla `0x4e0f00` -> `0x4e12f0` invokes
//! `0x4e0cb0(relation)` for every active diplomatic relation, which calls
//! `0x93e630(country + 0x28c0)` for both endpoints. `0x93e630` scans every
//! active country in `world+0x1d08` through `0xa752b0` to recompute two cached
//! fields (`+0x7004` / `+0x7008`, i.e., `country+0x98c4` / `+0x98c8`), turning
//! late-game save loading into O(R * C) work (~110-130 ms).
//!
//! No code inside `0x14e4240` reads `country+0x98c4` or `+0x98c8`. Recording
//! the endpoint country indices during `0x14e4240` and flushing `0x93e630`
//! once per unique country before `0x14e4240` returns produces the exact same
//! final values.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::objects::campaign::{countries, globals::COUNTRY_MANAGER};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;

const READ_PERSISTENT_ENTRY: usize = 0x14e4240;
const REFRESH_RELATION_SLOTS: usize = 0x4e0cb0;
const RECALC_DIPLO_SLOTS: usize = 0x93e630;

const RELATION_FIRST_TAG: usize = 0x10;
const RELATION_SECOND_TAG: usize = 0x18;
const COUNTRY_MGR_ARRAY: usize = eu4_harmony_core_native::objects::CountryManager::LIST;
const COUNTRY_DIPLO_OFFSET: usize = eu4_harmony_core_native::objects::Country::MODIFIERS;

type RefreshRelationSlotsFn = unsafe extern "C" fn(usize);
type RecalcDiploSlotsFn = unsafe extern "C" fn(usize);

static ORIG_REFRESH: Function<RefreshRelationSlotsFn> = Function::new();
static RECALC_SLOTS_FN: Function<RecalcDiploSlotsFn> = Function::new();

thread_local! {
    static PARSE_DEPTH: Cell<u32> = const { Cell::new(0) };
    static DIRTY_COUNTRIES: RefCell<BTreeSet<i16>> = const { RefCell::new(BTreeSet::new()) };
}

/// Defers `0x4e0cb0` diplomatic-slot recalculations during `0x14e4240` save
/// parsing and flushes each touched country once before `0x14e4240` returns.
pub const SPEED_UP: SpeedUp = SpeedUp::new("diplomacy-slots", "loading", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::observe(
            READ_PERSISTENT_ENTRY,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 81 ec f0 06 00 00 48 8b fa 48 8b f1 48 8b 01",
            "read persistent save entry (diplomacy slot batch scope)",
            2,
            Some(on_parse_enter),
            Some(on_parse_exit),
        ),
        Point::replace(
            REFRESH_RELATION_SLOTS,
            "40 53 48 83 ec 20 48 8b 41 10 48 8b 59 18 48 c1 e8 20 48 0f bf d0",
            "refresh both countries' diplomatic relation slots",
            refresh_relation_slots as RefreshRelationSlotsFn,
            &ORIG_REFRESH,
        )
        .uses(&[RELATION_FIRST_TAG, RELATION_SECOND_TAG]),
        Point::keep(0x4e0cc6usize, "48 8b 05 03 cc e5 01 48 8b 88 18 01 00 00 48 8b 0c d1 48 81 c1 c0 28 00 00", "country manager array and diplomacy offset")
            .uses(&[COUNTRY_MANAGER, COUNTRY_MGR_ARRAY, COUNTRY_DIPLO_OFFSET]),
        Point::keep(
            RECALC_DIPLO_SLOTS,
            "48 89 5c 24 18 56 57 41 56 48 83 ec 20 48 8b 05 34 18 a0 01 33 ff",
            "recalculate one country's diplomatic relation slot counts",
        )
        .recorded(RECALC_SLOTS_FN.slot()),
    ]
}

fn on_parse_enter(_call: &mut Call) {
    PARSE_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
}

fn on_parse_exit(call: &mut Call) {
    let remaining = PARSE_DEPTH.with(|d| {
        let next = d.get().saturating_sub(1);
        d.set(next);
        next
    });
    if remaining != 0 {
        return;
    }
    let dirty: Vec<i16> = DIRTY_COUNTRIES.with(|s| {
        let mut set = s.borrow_mut();
        if set.is_empty() {
            return Vec::new();
        }
        let out: Vec<i16> = set.iter().copied().collect();
        set.clear();
        out
    });
    if dirty.is_empty() || call.faulted() {
        return;
    }
    let m = call.memory();
    let Ok(mgr) = m.ptr(m.at(COUNTRY_MANAGER)) else { return };
    let Some((arr, count)) = (unsafe { countries::list_and_count(mgr) }) else { return };
    let recalc = RECALC_SLOTS_FN.get();
    for idx in dirty {
        if idx < 0 || (idx as usize) >= count {
            continue;
        }
        let Ok(country) = m.ptr(arr + (idx as usize) * 8) else { continue };
        if country != 0 {
            unsafe { recalc(country + COUNTRY_DIPLO_OFFSET) };
        }
    }
}

#[called_by_game]
unsafe extern "C" fn refresh_relation_slots(relation: usize) {
    let batching = PARSE_DEPTH.with(|d| d.get() > 0);
    if !batching || relation == 0 {
        unsafe { ORIG_REFRESH.get()(relation) };
        return;
    }
    eu4_harmony_core_base::guarded("diplomacy slots defer", || {
        let tag1 = unsafe { *((relation + RELATION_FIRST_TAG) as *const u64) };
        let tag2 = unsafe { *((relation + RELATION_SECOND_TAG) as *const u64) };
        let idx1 = (tag1 >> 32) as u16 as i16;
        let idx2 = (tag2 >> 32) as u16 as i16;
        DIRTY_COUNTRIES.with(|s| {
            let mut set = s.borrow_mut();
            set.insert(idx1);
            set.insert(idx2);
        });
    });
}
