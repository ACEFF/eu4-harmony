//! Speed up naval supply table rebuilds (`0x350b80`) by hoisting the country's
//! supply range (`0x350a20`) and valid supply port list out of the ~4,900-province
//! loop, then evaluating target provinces in parallel across the loading worker
//! pool when multiple candidate ports exist.
//!
//! Vanilla `0x350b80(country)` re-evaluates `0x350a20(country, &range)`,
//! re-scans all owned provinces and their cores, and re-scans every diplomatic
//! relation (`country+0x1510`, ~1,379 entries x 2 linear tables) plus partner
//! provinces for EVERY province of the world. None of those depend on the
//! target province.
//!
//! Hoisting the range and exact-order candidate port list preserves every
//! vanilla invariant: tie-breaking keeps the first port in native traversal
//! order, skipped provinces (map bit 8 or undiscovered) keep their previous
//! cells untouched, and `0x2d2520` is read-only across threads.
use crate::pool::Work;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::{
    campaign::{functions::PROVINCE_SEA_DIST, globals::WORLD},
    Province,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const REBUILD_NAVAL_SUPPLY: usize = 0x350b80;
const NAVAL_SUPPLY_RANGE: usize = 0x350a20;
const RESIZE_I16_VEC: usize = 0x42da40;

const RUNTIME_PROV_STRIDE: usize = Province::SIZE;
const INFINITE_DISTANCE: i32 = 0x5f5dd18;
const PARALLEL_PORT_THRESHOLD: usize = 2;
const CHUNK_SIZE: usize = 128;

type RebuildNavalSupply = unsafe extern "C" fn(usize);
type NavalSupplyRange = unsafe extern "C" fn(usize, *mut i32) -> *mut i32;
type ProvDistance = unsafe extern "C" fn(*mut i32, u64, usize, usize, usize, u32) -> *mut i32;
type ResizeI16Vec = unsafe extern "C" fn(usize, usize, *const i16);

static ORIGINAL_REBUILD: Function<RebuildNavalSupply> = Function::new();
static SUPPLY_RANGE_FN: Function<NavalSupplyRange> = Function::new();
static RESIZE_I16_VEC_FN: Function<ResizeI16Vec> = Function::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("naval-supply", "loading", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            REBUILD_NAVAL_SUPPLY,
            "4c 8b dc 53 55 56 57 41 56 41 57 48 81 ec 98 00 00 00 4c 8b 35 df f2 fe 01",
            "rebuild country naval supply table",
            rebuild_naval_supply as RebuildNavalSupply,
            &ORIGINAL_REBUILD,
        ),
        Point::keep(NAVAL_SUPPLY_RANGE, "40 53 48 83 ec 20 48 8b da 8b 05 99 d6 fe 01 89 02", "country naval supply range").recorded(SUPPLY_RANGE_FN.slot()),
        Point::keep(RESIZE_I16_VEC, "40 56 57 41 56 48 83 ec 20 49 8b f8 48 8b f2 49 b8 ff ff ff ff ff ff ff 7f", "resize naval supply i16 vector")
            .recorded(RESIZE_I16_VEC_FN.slot()),
    ]
}

#[inline]
unsafe fn read_usize(addr: usize) -> usize {
    (addr as *const usize).read()
}

#[inline]
unsafe fn read_u64(addr: usize) -> u64 {
    (addr as *const u64).read()
}

#[inline]
unsafe fn read_i32(addr: usize) -> i32 {
    (addr as *const i32).read()
}

#[inline]
unsafe fn read_i16(addr: usize) -> i16 {
    (addr as *const i16).read()
}

#[inline]
unsafe fn read_u8(addr: usize) -> u8 {
    (addr as *const u8).read()
}

/// Checks if `prov` is a valid controlled cored non-blockaded supply port for
/// `expected_core_tag_idx` (exact match with `0x350b80` lines 868–886 / 942–958).
#[inline]
unsafe fn is_qualifying_port(prov: usize, expected_core_tag_idx: i16, match_owner_as_core: bool) -> bool {
    if (read_u8(prov + 0x958) & 0x10) == 0 {
        return false;
    }
    let owner_tag = read_u64(prov + 0x468);
    if ((owner_tag >> 56) as u8) == 0 {
        return false;
    }
    let owner_idx = (owner_tag >> 32) as i16;
    let ctrl_idx = (read_u64(prov + 0x470) >> 32) as i16;
    if ctrl_idx != owner_idx {
        return false;
    }
    if read_usize(prov + 0x550) == 0 {
        return false;
    }
    let want_core = if match_owner_as_core { owner_idx } else { expected_core_tag_idx };
    let cores_begin = read_usize(prov + 0x490);
    let cores_end = read_usize(prov + 0x498);
    let mut cur = cores_begin;
    while cur < cores_end {
        let core_idx = (read_u64(cur) >> 32) as i16;
        if core_idx == want_core {
            return (read_u8(prov + 0x958) & 0x40) == 0;
        }
        cur += 8;
    }
    false
}

/// Collects all candidate supply ports in exact native traversal order:
/// own qualifying ports first, then qualifying relation partners' ports.
unsafe fn collect_candidate_ports(world: usize, country: usize, prov_base: usize) -> Vec<usize> {
    let mut ports = Vec::new();
    let self_tag = read_u64(country + 0x20);
    let self_idx = (self_tag >> 32) as i16;

    // 1. Own provinces (`country + 0x1338`, count at `+0x1344`).
    let own_ptr = read_usize(country + 0x1338);
    let own_count = read_i32(country + 0x1344);
    if own_ptr != 0 && own_count > 0 {
        let ids = std::slice::from_raw_parts(own_ptr as *const i32, own_count as usize);
        for &pid in ids {
            let prov = prov_base + (pid as isize as usize).wrapping_mul(RUNTIME_PROV_STRIDE);
            if is_qualifying_port(prov, self_idx, false) {
                ports.push(prov);
            }
        }
    }

    // 2. Partner countries via relations (`country + 0x1510..+0x1518`, stride `0x48`).
    let rel_begin = read_usize(country + 0x1510);
    let rel_end = read_usize(country + 0x1518);
    let rel_count = if rel_end > rel_begin { (rel_end - rel_begin) / 0x48 } else { 0 };
    let world_countries = read_usize(world + 0x1ce8);
    for ri in 0..rel_count {
        let rel_entry = rel_begin + ri * 0x48;
        let diplo = read_usize(rel_entry);
        let rel_tag_idx = (read_u64(rel_entry + 0x10) >> 32) as i16;
        let rel_tag_i32 = rel_tag_idx as i32;

        let mut lends_ports = false;
        // First list: `[diplo + 0xe0]`, count `[diplo + 0xec]`, stride 16 bytes.
        let list1_ptr = read_usize(diplo + 0xe0);
        let list1_count = read_i32(diplo + 0xec);
        if list1_ptr != 0 && list1_count > 0 {
            for i in 0..(list1_count as usize) {
                let item = list1_ptr + i * 16;
                if read_i32(item) == rel_tag_i32 {
                    let obj = read_usize(item + 8);
                    if obj != 0 && ((read_u64(obj + 0x18) >> 32) as i16) == rel_tag_idx {
                        lends_ports = true;
                    }
                    break;
                }
            }
        }
        // Second list: `[diplo + 0x128]`, count `[diplo + 0x134]`, stride 16 bytes.
        if !lends_ports {
            let list2_ptr = read_usize(diplo + 0x128);
            let list2_count = read_i32(diplo + 0x134);
            if list2_ptr != 0 && list2_count > 0 {
                for i in 0..(list2_count as usize) {
                    let item = list2_ptr + i * 16;
                    if read_i32(item) == rel_tag_i32 {
                        lends_ports = true;
                        break;
                    }
                }
            }
        }
        if !lends_ports {
            continue;
        }

        let partner = read_usize(world_countries + ri * 8);
        let p_ptr = read_usize(partner + 0x1338);
        let p_count = read_i32(partner + 0x1344);
        if p_ptr != 0 && p_count > 0 {
            let ids = std::slice::from_raw_parts(p_ptr as *const i32, p_count as usize);
            for &pid in ids {
                let prov = prov_base + (pid as isize as usize).wrapping_mul(RUNTIME_PROV_STRIDE);
                if is_qualifying_port(prov, 0, true) {
                    ports.push(prov);
                }
            }
        }
    }

    ports
}

/// Checks whether `0x350b80` skips `prov_idx` (leaving its previous table cell
/// untouched). Exact match with `0x350b80` lines 851–858.
#[inline]
unsafe fn should_skip_province(prov: usize, self_tag: u64, needs_discovery: bool) -> bool {
    let static_prov = read_usize(prov + 0x28);
    if (read_u8(static_prov + 0x228) & 8) != 0 {
        return true;
    }
    if !needs_discovery {
        return false;
    }
    if (read_u8(prov + 0x959) & 0x10) == 0 {
        return false;
    }
    let valid_flag = (self_tag >> 56) as u8;
    let kind = (self_tag >> 48) as u8;
    if valid_flag == 0 || kind == 7 {
        return false;
    }
    let tag_u32 = (self_tag >> 32) as i16 as i32 as u32;
    let bitset = read_usize(prov + 0x5e0);
    let word = *(bitset as *const u32).add((tag_u32 >> 5) as usize);
    ((word >> (tag_u32 & 0x1f)) & 1) == 0
}

#[inline]
unsafe fn compute_cell(prov: usize, self_tag: u64, supply_range: i32, ports: &[usize], dist_fn: ProvDistance) -> i16 {
    let mut best_dist = INFINITE_DISTANCE;
    let mut best_port: usize = 0;
    for &port in ports {
        let mut d: i32 = 0;
        dist_fn(&mut d, self_tag, port, prov, 0, 1);
        if d < best_dist {
            best_dist = d;
            best_port = port;
        }
    }
    if best_port == 0 {
        return 0;
    }
    let port_id = read_i16(best_port + 0x20);
    if supply_range < best_dist {
        -port_id
    } else {
        port_id
    }
}

struct NavalWork {
    prov_base: usize,
    table_ptr: usize,
    num_provs: usize,
    self_tag: u64,
    supply_range: i32,
    needs_discovery: bool,
    ports: Vec<usize>,
    dist_fn: ProvDistance,
    next: AtomicUsize,
    abandoned: AtomicBool,
}

unsafe impl Send for NavalWork {}
unsafe impl Sync for NavalWork {}

impl Work for NavalWork {
    fn work(&self, _on_worker: bool) {
        loop {
            if self.abandoned.load(Ordering::Acquire) {
                return;
            }
            let start = self.next.fetch_add(CHUNK_SIZE, Ordering::Relaxed);
            if start >= self.num_provs {
                return;
            }
            let end = (start + CHUNK_SIZE).min(self.num_provs);
            unsafe {
                let table = self.table_ptr as *mut i16;
                for pid in start..end {
                    let prov = self.prov_base + pid * RUNTIME_PROV_STRIDE;
                    if should_skip_province(prov, self.self_tag, self.needs_discovery) {
                        continue;
                    }
                    *table.add(pid) = compute_cell(prov, self.self_tag, self.supply_range, &self.ports, self.dist_fn);
                }
            }
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Release);
    }
}

/// Computes the naval supply table into `out_table` (which starts as a copy of
/// the country's existing table so skipped cells remain preserved). Returns
/// `false` if the country had no fleets/provinces and was handled trivially.
unsafe fn compute_into(world: usize, country: usize, num_provs: usize, out_table: *mut i16) {
    if read_i32(country + 0x1344) == 0 && read_u8(country + 0x26) != 7 {
        return;
    }
    if read_i32(country + 0x1c78) == 0 {
        std::ptr::write_bytes(out_table, 0, num_provs);
        return;
    }

    // Check `country + 0x1468` linked list for kinds 2 or 3 (`needs_discovery`).
    let mut needs_discovery = true;
    let mut node = read_usize(country + 0x1468);
    while node != 0 {
        let item = read_usize(node);
        let kind = read_i32(item + 0x40);
        if kind == 2 || kind == 3 {
            needs_discovery = false;
            break;
        }
        node = read_usize(node + 16);
    }

    let prov_base = read_usize(world + 0x1ca8);
    let self_tag = read_u64(country + 0x20);
    let mut supply_range: i32 = 0;
    SUPPLY_RANGE_FN.get()(country, &mut supply_range);
    let ports = collect_candidate_ports(world, country, prov_base);

    if num_provs <= 1 {
        return;
    }

    if ports.is_empty() {
        for pid in 1..num_provs {
            let prov = prov_base + pid * RUNTIME_PROV_STRIDE;
            if !should_skip_province(prov, self_tag, needs_discovery) {
                *out_table.add(pid) = 0;
            }
        }
        return;
    }

    let m = eu4_harmony_core_native::hooked_memory();
    let dist_fn: ProvDistance = std::mem::transmute(m.at(PROVINCE_SEA_DIST.rva()));
    if ports.len() >= PARALLEL_PORT_THRESHOLD {
        let work = Arc::new(NavalWork {
            prov_base,
            table_ptr: out_table as usize,
            num_provs,
            self_tag,
            supply_range,
            needs_discovery,
            ports,
            dist_fn,
            next: AtomicUsize::new(1),
            abandoned: AtomicBool::new(false),
        });
        if super::pool().run_draining(work.clone(), Duration::from_secs(30), "naval-supply: worker pool timed out").is_some() {
            return;
        }
        // Pool busy/broken fallback: finish remaining provinces serially.
        let mut pid = work.next.load(Ordering::Acquire).max(1);
        while pid < num_provs {
            let prov = prov_base + pid * RUNTIME_PROV_STRIDE;
            if !should_skip_province(prov, self_tag, needs_discovery) {
                *out_table.add(pid) = compute_cell(prov, self_tag, supply_range, &work.ports, dist_fn);
            }
            pid += 1;
        }
        return;
    }

    for pid in 1..num_provs {
        let prov = prov_base + pid * RUNTIME_PROV_STRIDE;
        if !should_skip_province(prov, self_tag, needs_discovery) {
            *out_table.add(pid) = compute_cell(prov, self_tag, supply_range, &ports, dist_fn);
        }
    }
}

#[called_by_game]
unsafe extern "C" fn rebuild_naval_supply(country: usize) {
    eu4_harmony_core_base::guarded("naval supply", || {
        let m = eu4_harmony_core_native::hooked_memory();
        let world = read_usize(m.at(WORLD));
        if world == 0 || country == 0 {
            ORIGINAL_REBUILD.get()(country);
            return;
        }
        let prov_vec_begin = read_usize(world + 0x1c90);
        let prov_vec_end = read_usize(world + 0x1c98);
        let num_provs = prov_vec_end.saturating_sub(prov_vec_begin) / 8;

        if speed::checked(&SPEED_UP) {
            // Snapshot pre-existing cells (if already allocated) so skipped cells
            // match vanilla, run fast path into our copy, then run native and
            // compare slot by slot.
            let old_begin = read_usize(country + 0x2320);
            let old_end = read_usize(country + 0x2328);
            let mut fast_buf = vec![0i16; num_provs];
            if old_begin != 0 && old_end > old_begin {
                let old_len = ((old_end - old_begin) / 2).min(num_provs);
                let old_slice = std::slice::from_raw_parts(old_begin as *const i16, old_len);
                fast_buf[..old_len].copy_from_slice(old_slice);
            }
            compute_into(world, country, num_provs, fast_buf.as_mut_ptr());
            ORIGINAL_REBUILD.get()(country);
            let got_begin = read_usize(country + 0x2320);
            let got_end = read_usize(country + 0x2328);
            let got_len = got_end.saturating_sub(got_begin) / 2;
            let got_slice = if got_begin != 0 && got_len > 0 { std::slice::from_raw_parts(got_begin as *const i16, got_len) } else { &[] };
            let mismatch = if got_len != num_provs {
                Some((usize::MAX, 0, 0))
            } else {
                fast_buf.iter().zip(got_slice.iter()).enumerate().find(|(_, (&a, &b))| a != b).map(|(i, (&a, &b))| (i, a, b))
            };
            speed::compared(&SPEED_UP, mismatch.is_none(), || {
                let (idx, fast, game) = mismatch.unwrap();
                format!("naval-supply mismatch for country {country:#x} at prov {idx}: fast={fast} game={game} (len {got_len} vs {num_provs})")
            });
            return;
        }

        // Native vector resize when empty (`0x350b80` lines 803–819).
        let vec_begin = read_usize(country + 0x2320);
        let vec_end = read_usize(country + 0x2328);
        if ((vec_end.wrapping_sub(vec_begin)) & !1usize) == 0 && num_provs != 0 {
            let zero: i16 = 0;
            let vec_cap = read_usize(country + 0x2330);
            if (vec_cap.wrapping_sub(vec_begin) / 2) < num_provs {
                RESIZE_I16_VEC_FN.get()(country + 0x2320, num_provs, &zero);
            } else {
                std::ptr::write_bytes(vec_end as *mut u8, 0, num_provs * 2);
                ((country + 0x2328) as *mut usize).write(vec_end + num_provs * 2);
            }
        }
        ((country + 0x2887) as *mut u8).write(0);

        let table_ptr = read_usize(country + 0x2320) as *mut i16;
        if table_ptr.is_null() && num_provs != 0 {
            ORIGINAL_REBUILD.get()(country);
            return;
        }
        compute_into(world, country, num_provs, table_ptr);
    });
}
