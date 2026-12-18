//! Exact cache for the three province-history scans inside `CORELOSS`
//! (`0x302ee0`, `docs/game/day/monthly-update.md`).
//!
//! For every core in `country + 0x1378` owned by another country (neither a
//! subject nor at war), `0x302ee0` runs three history scans (`0x302ff2..0x303114`):
//! 1. Reverse scan of `prov + 0x88..+0x90` (owner history) for `last_owned_date`.
//! 2. Recursive walk of the province history tree `prov + 0x30` via `0x9fa230`
//!    for `last_lost_date` (stored at `[rbp - 0x7c]`).
//! 3. Reverse scan of `prov + 0xa0..+0xa8` (core history) for `last_core_date`
//!    (stored in `ebx`).
//!
//! By 1780, dead countries accumulate hundreds of unowned historical cores and
//! province history trees grow large, causing `0x302ee0` to spend ~8.60 ms/mo
//! on dead countries plus ~2.15 ms/mo on living countries (~10.75 ms/mo total)
//! re-computing the exact same `(last_lost_date, last_core_date)` pair every
//! month for decades before any core can expire.
//!
//! Because `0x302ff2..0x303114` depends solely on `(country_tag, prov)` and the
//! province's history containers (`+0x88..+0x90`, `+0xa0..+0xa8`, and the
//! `CHistory` list at `prov + 0x30` — whose live gameplay additions append to
//! the current date's tail node via `0x7e7cd0`, see `docs/game/program/loading.md`),
//! caching `(last_lost_date, last_core_date)` per `(country_idx, prov_id)` skips
//! all three history scans whenever the province's history has not changed —
//! while leaving all culture, modifier, truce, expiry-date, prestige,
//! notification, and core-removal logic at `0x303114+` untouched.
//!
//! Checked mode (`speed::checked`) runs the original history scans on cache
//! hits and verifies both `(last_lost_date, last_core_date)` outputs match
//! bit-for-bit.
use crate::campaign_cache::{read_hist_tree_sig, read_hist_vec_sig, FastMap, HistTreeSig, HistVecSig, WorldEpoch};
use eu4_harmony_core_native::objects::{campaign::globals::COUNTRY_MANAGER, Country, CountryManager, CountryTable, Province, World};
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;

/// Start of the three history scans inside `0x302ee0` (24 bytes).
const HIST_SCAN_START: usize = 0x302ff2;
/// `cmp rcx, rdx; je 0x303071` immediately after `0x302ff2..0x30300a`.
const HIST_SCAN_FALLBACK: usize = 0x30300a;
/// End of the three history scans inside `0x302ee0` (14 bytes).
const HIST_SCAN_END: usize = 0x303114;
/// Immediately after `mov rax, [COUNTRY_MANAGER]; mov rdx, [rax+0x118]`.
const HIST_SCAN_AFTER_END: usize = 0x303122;

const MAX_CACHE_ENTRIES: usize = 65_536;

/// Offsets of province history containers (`CProvince`).
const PROV_OWNER_HIST_E: usize = Province::OWNER_HISTORY + 8;
const PROV_CORE_HIST_E: usize = Province::CORE_HISTORY + 8;
/// Embedded `CHistory` at `prov + 0x30`: list head `+0x20`, tail `+0x28`, count `+0x30`.
const PROV_TREE: usize = 0x30;
use crate::campaign_cache::HIST_NODE_CHILD_HEAD as TREE_NODE_CHILDREN_HEAD;
const PROV_TREE_HEAD: usize = PROV_TREE + TREE_NODE_CHILDREN_HEAD;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ProvHistSig {
    owner_hist: HistVecSig,
    core_hist: HistVecSig,
    tree: HistTreeSig,
}

#[derive(Clone, Copy)]
struct CachedDates {
    sig: ProvHistSig,
    last_lost_date: i32,
    last_core_date: i32,
}

#[derive(Clone, Copy)]
struct PendingStore {
    key: (i16, i32),
    sig: ProvHistSig,
    world_gen: u64,
    world_ptr: usize,
    /// When `checked` mode observed a cache hit, holds the cached values to
    /// compare against the game's scan results at `0x303114`.
    checked_expected: Option<(i32, i32)>,
}

#[derive(Default)]
struct CoreHistCache {
    epoch: WorldEpoch,
    entries: FastMap<(i16, i32), CachedDates>,
    pending: Option<PendingStore>,
}

impl CoreHistCache {
    #[inline]
    fn sync(&mut self, world_gen: u64, world_ptr: usize) {
        if self.epoch.sync(world_gen, world_ptr) {
            self.entries.clear();
            self.pending = None;
        }
    }
}

thread_local! {
    static CACHE: RefCell<CoreHistCache> = RefCell::new(CoreHistCache::default());
}

#[inline]
unsafe fn read_prov_hist_sig(prov: Province) -> ProvHistSig {
    ProvHistSig {
        owner_hist: unsafe { read_hist_vec_sig(prov.owner_history()) },
        core_hist: unsafe { read_hist_vec_sig(prov.core_history()) },
        tree: unsafe { read_hist_tree_sig(prov.addr() + PROV_TREE_HEAD) },
    }
}

/// Called at `0x302ff2` before the three history scans.
/// Returns `(1 << 32) | (last_core_date as u32)` on an unchecked cache hit
/// (writing `last_lost_date` into `*out_lost`), or `0` to let the game run its
/// own scans and record the result at `0x303114`.
unsafe fn lookup_core_history(country: Country, prov: Province, out_lost: *mut i32) -> u64 {
    let m = eu4_harmony_core_native::hooked_memory();
    let Some(world) = (unsafe { World::current_raw(&m) }) else {
        CACHE.with(|c| c.borrow_mut().pending = None);
        return 0;
    };
    let cidx = unsafe { country.tag_raw() }.index();
    let prov_id = unsafe { prov.id_raw() };
    let key = (cidx, prov_id);
    let sig = unsafe { read_prov_hist_sig(prov) };
    let world_gen = super::world_generation();
    let checked = speed::checked(&SPEED_UP);

    CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.sync(world_gen, world.addr());
        if let Some(hit) = cache.entries.get(&key).copied().filter(|e| e.sig == sig) {
            if !checked {
                cache.pending = None;
                unsafe {
                    *out_lost = hit.last_lost_date;
                }
                return (1u64 << 32) | (hit.last_core_date as u32 as u64);
            }
            cache.pending =
                Some(PendingStore { key, sig, world_gen, world_ptr: world.addr(), checked_expected: Some((hit.last_lost_date, hit.last_core_date)) });
            return 0;
        }
        cache.pending = Some(PendingStore { key, sig, world_gen, world_ptr: world.addr(), checked_expected: None });
        0
    })
}

/// Called at `0x303114` after the game finishes the three history scans.
unsafe fn record_core_history(last_lost_date: i32, last_core_date: i32) {
    CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let Some(p) = cache.pending.take() else {
            return;
        };
        if let Some((exp_lost, exp_core)) = p.checked_expected {
            speed::compared(&SPEED_UP, exp_lost == last_lost_date && exp_core == last_core_date, || {
                format!("core-loss-history country={} prov={}: cached=({exp_lost}, {exp_core}), game=({last_lost_date}, {last_core_date})", p.key.0, p.key.1)
            });
        }
        cache.sync(p.world_gen, p.world_ptr);
        if cache.entries.len() >= MAX_CACHE_ENTRIES {
            cache.entries.clear();
        }
        cache.entries.insert(p.key, CachedDates { sig: p.sig, last_lost_date, last_core_date });
    });
}

mid_hook! {
    HIST_SCAN_START_HOOK(ctx) -> Fallback = HIST_SCAN_FALLBACK, AfterEnd = HIST_SCAN_AFTER_END => {
        // Game state at `0x302ff2`: `r12 = country`, `r13 = prov`.
        // On cache hit, `lookup_core_history` writes `last_lost_date` to `[rbp - 0x7c]`
        // and returns `(1 << 32) | (last_core_date as u32)` (`0` on miss).
        let country = Country::from_addr(ctx.r12);
        let prov = Province::from_addr(ctx.r13);
        let out_lost = ctx.frame_addr(-0x7c) as *mut i32;
        let res = match (country, prov) {
            (Some(country), Some(prov)) => unsafe { lookup_core_history(country, prov, out_lost) },
            _ => {
                CACHE.with(|c| c.borrow_mut().pending = None);
                0
            }
        };
        ctx.r10 = country.map_or(0, |c| unsafe { c.tag_raw() }.0 as usize);
        if res != 0 {
            ctx.set_ebx(res as u32);
            let m = eu4_harmony_core_native::hooked_memory();
            let mgr = unsafe { CountryManager::current_raw(&m) };
            ctx.rax = mgr.map_or(0, CountryManager::addr);
            ctx.rdx = mgr.and_then(|cm| unsafe { cm.list_raw() }).map_or(0, CountryTable::addr);
            Exit::AfterEnd
        } else {
            unsafe { *(ctx.frame_addr(0x1a0) as *mut u32) = 0x29c77f8 };
            if let Some(prov) = prov {
                let oh = prov.owner_history().addr();
                ctx.rcx = unsafe { *((oh + 8) as *const usize) };
                ctx.rdx = unsafe { *(oh as *const usize) };
            }
            Exit::Fallback
        }
    }
}

mid_hook! {
    HIST_SCAN_END_HOOK(ctx) -> Done = HIST_SCAN_AFTER_END => {
        let last_lost_date = unsafe { *(ctx.frame_addr(-0x7c) as *const i32) };
        unsafe { record_core_history(last_lost_date, ctx.ebx() as i32) };
        ctx.r10 = Country::from_addr(ctx.r12).map_or(0, |c| unsafe { c.tag_raw() }.0 as usize);
        let m = eu4_harmony_core_native::hooked_memory();
        let mgr = unsafe { CountryManager::current_raw(&m) };
        ctx.rax = mgr.map_or(0, CountryManager::addr);
        ctx.rdx = mgr.and_then(|cm| unsafe { cm.list_raw() }).map_or(0, CountryTable::addr);
        Exit::Done
    }
}

/// Checked, every core-loss history cache hit still executes the game's three
/// history scans and verifies both output dates match bit-for-bit.
pub const SPEED_UP: SpeedUp = SpeedUp::new("core-loss-history", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(
            HIST_SCAN_START,
            "c7 85 a0 01 00 00 f8 77 9c 02 49 8b 8d 90 00 00 00 49 8b 95 88 00 00 00",
            "core loss province owner history scan start",
            &HIST_SCAN_START_HOOK,
        )
        .uses(&[PROV_OWNER_HIST_E, Province::OWNER_HISTORY]),
        Point::keep(HIST_SCAN_FALLBACK, "48 3b ca 74 62 4d 8b c2 49 c1 e8 20", "core loss owner history loop compare"),
        Point::keep(
            0x303090,
            "4d 8d 45 30 48 8d 55 84 49 8b cd e8 90 71 6f 00 bb f8 77 9c 02",
            "core loss province history tree offset, last_lost_date stack slot, and ebx init",
        )
        .uses(&[PROV_TREE]),
        Point::keep(0x3030aa, "49 8b 8d a8 00 00 00 49 8b 95 a0 00 00 00", "core loss core history vector bounds")
            .uses(&[PROV_CORE_HIST_E, Province::CORE_HISTORY]),
        Point::keep(0x9fa27b, "48 89 5c 24 68 49 8b 58 20", "province history tree child list head").uses(&[TREE_NODE_CHILDREN_HEAD]),
        Point::mid_hook(HIST_SCAN_END, "48 8b 05 b5 a7 03 02 48 8b 90 18 01 00 00", "core loss after history scans loads country manager", &HIST_SCAN_END_HOOK)
            .uses(&[COUNTRY_MANAGER, CountryManager::LIST]),
        Point::keep(HIST_SCAN_AFTER_END, "49 8b 85 68 04 00 00 48 c1 e8 20 48 0f bf c0", "core loss owner lookup after history scans"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_hist_cache_invalidates_on_world_generation() {
        let mut cache = CoreHistCache::default();
        let sig = ProvHistSig {
            owner_hist: HistVecSig { begin: 1, end: 9, last_ptr: 2, last_date: 100, last_tag: 3 },
            core_hist: HistVecSig { begin: 0, end: 0, last_ptr: 0, last_date: 0, last_tag: 0 },
            tree: HistTreeSig { head: 10, tail: 20, count: 2, tail_child_head: 30, tail_child_tail: 40, tail_child_count: 1 },
        };
        cache.sync(1, 0x1000);
        cache.entries.insert((5, 183), CachedDates { sig, last_lost_date: 50_000_000, last_core_date: 49_000_000 });
        assert_eq!(cache.entries.len(), 1);
        cache.sync(2, 0x1000);
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn read_prov_hist_sig_detects_tail_entry_and_child_list_changes() {
        let mut entry = [0u64; 16];
        let entry_base = entry.as_mut_ptr() as usize;
        unsafe {
            *((entry_base + Province::HISTORY_ENTRY_DATE) as *mut i32) = 50_000_000;
            *((entry_base + Province::HISTORY_ENTRY_TAG) as *mut u64) = 0x0100_0005_4652_4100;
        }
        let owner_vec = [entry_base];
        let mut tail_node = [0u64; 8];
        let tail_node_base = tail_node.as_mut_ptr() as usize;
        unsafe {
            *((tail_node_base + TREE_NODE_CHILDREN_HEAD) as *mut usize) = 0xaaa0;
            *((tail_node_base + TREE_NODE_CHILDREN_HEAD + 8) as *mut usize) = 0xbbb0;
            *((tail_node_base + TREE_NODE_CHILDREN_HEAD + 0x10) as *mut u32) = 2;
        }
        let tail_list_link = [tail_node_base];

        let mut prov = [0u64; 32];
        let prov_base = prov.as_mut_ptr() as usize;
        unsafe {
            *((prov_base + Province::OWNER_HISTORY) as *mut usize) = owner_vec.as_ptr() as usize;
            *((prov_base + PROV_OWNER_HIST_E) as *mut usize) = owner_vec.as_ptr().add(1) as usize;
            *((prov_base + PROV_TREE_HEAD) as *mut usize) = tail_list_link.as_ptr() as usize;
            *((prov_base + PROV_TREE_HEAD + 8) as *mut usize) = tail_list_link.as_ptr() as usize;
            *((prov_base + PROV_TREE_HEAD + 0x10) as *mut u32) = 1;
        }

        let prov_handle = Province::from_addr(prov_base).unwrap();
        let s1 = unsafe { read_prov_hist_sig(prov_handle) };
        assert_eq!(s1.owner_hist.last_date, 50_000_000);
        assert_eq!(s1.tree.tail_child_count, 2);

        unsafe { *((tail_node_base + TREE_NODE_CHILDREN_HEAD + 0x10) as *mut u32) = 3 };
        let s2 = unsafe { read_prov_hist_sig(prov_handle) };
        assert_ne!(s1, s2);
    }
}
