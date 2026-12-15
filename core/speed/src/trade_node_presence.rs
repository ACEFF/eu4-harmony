//! Replaces `CCountry::UpdateTradeNodes` (`0x38b070`,
//! `docs/game/day/monthly-update.md`) with a cache-friendly scan that inspects
//! the country's own trade-power transfer map once instead of randomly
//! indexing its 99 KB diplomatic relation array (`country + 0x1510`) for every
//! country present in every trade node.
//!
//! Vanilla `0x38b070` clears `country + 0x2368..+0x2370` and loops over all
//! ~80 trade nodes in `[0x233fe78] + 0x21b0` (stride `0x138`, index 0 from
//! `0xb60b80`). For each member country `tag` in `node + 0x40..+0x48` (stride
//! `0xc`), if `tag != country.tag`, it indexes `rel = *(country + 0x1510) +
//! idx * 0x48` (99 KB), dereferences `*rel` (`&country.diplomacy`), and
//! linearly scans `diplo + 0xe0` (`count` at `+0xec`) for an active
//! trade-power transfer to `idx` — repeating the same scan ~3,000 times per
//! country per month.
//!
//! Because `rel` for every valid index points to `country + 0x14f8` (verified
//! once per `(world_gen, diplo)` across all relation slots, falling back to
//! vanilla if any slot deviates), we collect the tiny set of active trade-power
//! transfer partner indices from `country + 0x14f8 + 0xe0` **once** per call
//! into a stack buffer (0 entries for most countries, 1–5 for transfer
//! partners), then scan all trade nodes in tight sequential memory order and
//! write matching `CTradeNode*` pointers directly into `country + 0x2368` when
//! capacity suffices (falling back to vanilla if vector growth is needed).
//!
//! Checked mode (`speed::checked`) runs vanilla `0x38b070` on the country and
//! compares the resulting `CTradeNode*` vector element-for-element against our
//! computed list.
use crate::campaign_cache::{tag_idx, verify_or_cache_identity_relations, WorldEpoch};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::campaign::{
    country::{
        DIPLOMACY as COUNTRY_DIPLOMACY, RELATIONS as COUNTRY_RELATIONS, RELATION_OTHER as COUNTRY_RELATION_OTHER, RELATION_SIZE as COUNTRY_RELATION_SIZE,
        TAG as COUNTRY_TAG,
    },
    globals::WORLD,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};

const UPDATE_TRADE_NODES: usize = 0x38b070;
const DUMMY_TRADE_NODE: usize = 0xb60b80;

/// `CWorld` trade-nodes `CArray<CTradeNode>`: data pointer `+0x21b0`, count `+0x21bc`, element stride `0x138`.
const WORLD_TRADE_NODES: usize = 0x21b0;
const WORLD_TRADE_NODES_COUNT: usize = 0x21bc;
const TRADE_NODE_STRIDE: usize = 0x138;

/// `CTradeNode` member array (`begin` `+0x40`, `end` `+0x48`, 12-byte stride, `CTag` at `+0`).
const TRADE_NODE_MEMBERS_BEGIN: usize = 0x40;
const TRADE_NODE_MEMBERS_END: usize = 0x48;
const TRADE_NODE_MEMBER_STRIDE: usize = 0xc;

/// `CCountryDiplomacy` trade-power transfer map (`+0xe0` data, `+0xec` count; 16-byte entries:
/// `i32 key` at `+0`, `usize obj` at `+8`, `CTag receiver` at `obj + 0x18`).
const DIPLO_TRADE_TRANSFERS: usize = 0xe0;
const DIPLO_TRADE_TRANSFERS_COUNT: usize = 0xec;
const DIPLO_TRANSFER_ENTRY_STRIDE: usize = 0x10;
const DIPLO_TRANSFER_ENTRY_OBJ: usize = 0x08;
const TRADE_TRANSFER_RECEIVER_TAG: usize = 0x18;

/// `CCountry` active trade-nodes vector (`std::vector<CTradeNode*>`).
const COUNTRY_TRADE_NODES_BEGIN: usize = 0x2368;
const COUNTRY_TRADE_NODES_END: usize = 0x2370;
const COUNTRY_TRADE_NODES_CAP: usize = 0x2378;

type UpdateTradeNodesFn = unsafe extern "C" fn(usize);
static ORIGINAL_UPDATE_TRADE_NODES: Function<UpdateTradeNodesFn> = Function::new();

/// Small stack-backed list of active partner indices, avoiding per-call heap
/// allocation for the common case of `<= 16` transfer partners.
struct SmallPartners {
    inline: [i16; 16],
    len: usize,
    overflow: Option<Vec<i16>>,
}

impl SmallPartners {
    #[inline]
    fn new() -> Self {
        Self { inline: [0; 16], len: 0, overflow: None }
    }

    #[inline]
    fn push(&mut self, idx: i16) {
        if let Some(vec) = &mut self.overflow {
            vec.push(idx);
        } else if self.len < self.inline.len() {
            self.inline[self.len] = idx;
            self.len += 1;
        } else {
            let mut vec = Vec::with_capacity(32);
            vec.extend_from_slice(&self.inline);
            vec.push(idx);
            self.overflow = Some(vec);
        }
    }

    #[inline]
    fn as_slice(&self) -> &[i16] {
        match &self.overflow {
            Some(vec) => vec.as_slice(),
            None => &self.inline[..self.len],
        }
    }
}

/// Collects active trade-power transfer partner indices from `diplo + 0xe0`,
/// matching vanilla `0x38b160..0x38b184` first-matching-key semantics (the
/// first entry with `*entry == key` decides whether `key` is a valid partner,
/// even if duplicate keys appear later).
#[inline]
unsafe fn collect_transfer_partners(diplo: usize, rel_count: usize, partners: &mut SmallPartners) -> bool {
    let count = unsafe { *((diplo + DIPLO_TRADE_TRANSFERS_COUNT) as *const i32) };
    if count <= 0 {
        return true;
    }
    let data = unsafe { *((diplo + DIPLO_TRADE_TRANSFERS) as *const usize) };
    if data == 0 {
        return false;
    }
    let count = count as usize;
    let mut seen = SmallPartners::new();
    for i in 0..count {
        let entry = data + i * DIPLO_TRANSFER_ENTRY_STRIDE;
        let key = unsafe { *(entry as *const i32) };
        if key < 0 || (key as usize) >= rel_count {
            continue;
        }
        let key_i16 = key as i16;
        // Vanilla `0x38b160` stops at the first entry with `*entry == key`.
        if seen.as_slice().contains(&key_i16) {
            continue;
        }
        seen.push(key_i16);
        let obj = unsafe { *((entry + DIPLO_TRANSFER_ENTRY_OBJ) as *const usize) };
        if obj == 0 {
            continue;
        }
        let recv_idx = tag_idx(unsafe { *((obj + TRADE_TRANSFER_RECEIVER_TAG) as *const u64) });
        if recv_idx == key_i16 {
            partners.push(key_i16);
        }
    }
    true
}

#[inline]
unsafe fn node_matches(node: usize, self_idx: i16, partners: &[i16]) -> bool {
    let begin = unsafe { *((node + TRADE_NODE_MEMBERS_BEGIN) as *const usize) };
    let end = unsafe { *((node + TRADE_NODE_MEMBERS_END) as *const usize) };
    if begin == 0 || end <= begin {
        return false;
    }
    let n = (end - begin) / TRADE_NODE_MEMBER_STRIDE;
    for k in 0..n {
        let member_tag = unsafe { std::ptr::read_unaligned((begin + k * TRADE_NODE_MEMBER_STRIDE) as *const u64) };
        let idx = tag_idx(member_tag);
        if idx == self_idx || partners.contains(&idx) {
            return true;
        }
    }
    false
}

#[called_by_game]
unsafe extern "C" fn update_trade_nodes_hook(country: usize) {
    if country == 0 {
        return unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    if world == 0 {
        return unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
    }

    let node_count = unsafe { *((world + WORLD_TRADE_NODES_COUNT) as *const i32) };
    let node_base = unsafe { *((world + WORLD_TRADE_NODES) as *const usize) };
    if node_count <= 0 {
        if speed::checked(&SPEED_UP) {
            unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
            let out_begin = unsafe { *((country + COUNTRY_TRADE_NODES_BEGIN) as *const usize) };
            let out_end = unsafe { *((country + COUNTRY_TRADE_NODES_END) as *const usize) };
            speed::compared(&SPEED_UP, out_begin == out_end, || {
                format!("trade-node-presence country={country:#x}: non-empty vector with node_count={node_count}")
            });
            return;
        }
        let begin = unsafe { *((country + COUNTRY_TRADE_NODES_BEGIN) as *const usize) };
        unsafe { *((country + COUNTRY_TRADE_NODES_END) as *mut usize) = begin };
        return;
    }
    if node_count > 1 && node_base == 0 {
        return unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
    }

    let diplo = country + COUNTRY_DIPLOMACY;
    let rel_begin = unsafe { *((country + COUNTRY_RELATIONS) as *const usize) };
    let rel_end = unsafe { *((country + COUNTRY_RELATIONS + 8) as *const usize) };
    let rel_count = rel_end.saturating_sub(rel_begin) / COUNTRY_RELATION_SIZE;
    if rel_begin == 0 || rel_count == 0 {
        return unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
    }

    let world_gen = super::world_generation();
    let checked = speed::checked(&SPEED_UP);
    let is_identity = unsafe {
        verify_or_cache_identity_relations(WorldEpoch::new(world_gen, world), diplo, rel_begin, rel_count, checked, |still_ok| {
            speed::compared(&SPEED_UP, still_ok, || format!("trade-node-presence: identity map broken for diplo={diplo:#x}"));
        })
    };
    if !is_identity {
        return unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
    }

    let mut partners = SmallPartners::new();
    if !unsafe { collect_transfer_partners(diplo, rel_count, &mut partners) } {
        return unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
    }

    type DummyNodeFn = unsafe extern "C" fn() -> usize;
    let dummy_fn: DummyNodeFn = unsafe { std::mem::transmute(m.at(DUMMY_TRADE_NODE)) };
    let dummy = unsafe { dummy_fn() };
    let self_idx = tag_idx(unsafe { *((country + COUNTRY_TAG) as *const u64) });
    let partner_slice = partners.as_slice();

    // Stack buffer covers all ~80 vanilla trade nodes without heap allocation.
    let mut found_stack = [0usize; 128];
    let mut found_len = 0usize;
    let mut found_heap: Option<Vec<usize>> = None;

    for i in 0..(node_count as usize) {
        let node = if i == 0 { dummy } else { node_base + i * TRADE_NODE_STRIDE };
        if node == 0 {
            continue;
        }
        if unsafe { node_matches(node, self_idx, partner_slice) } {
            if let Some(vec) = &mut found_heap {
                vec.push(node);
            } else if found_len < found_stack.len() {
                found_stack[found_len] = node;
                found_len += 1;
            } else {
                let mut vec = Vec::with_capacity(256);
                vec.extend_from_slice(&found_stack);
                vec.push(node);
                found_heap = Some(vec);
            }
        }
    }

    let slice: &[usize] = match &found_heap {
        Some(vec) => vec.as_slice(),
        None => &found_stack[..found_len],
    };

    if checked {
        unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
        let out_begin = unsafe { *((country + COUNTRY_TRADE_NODES_BEGIN) as *const usize) };
        let out_end = unsafe { *((country + COUNTRY_TRADE_NODES_END) as *const usize) };
        let game_len = out_end.saturating_sub(out_begin) / 8;
        let game_slice: &[usize] =
            if out_begin != 0 && game_len > 0 { unsafe { std::slice::from_raw_parts(out_begin as *const usize, game_len) } } else { &[] };
        speed::compared(&SPEED_UP, slice == game_slice, || {
            format!("trade-node-presence country={self_idx}: mine={:?} (len={}), game={:?} (len={})", slice, slice.len(), game_slice, game_slice.len())
        });
        return;
    }

    let out_begin = unsafe { *((country + COUNTRY_TRADE_NODES_BEGIN) as *const usize) };
    let out_cap = unsafe { *((country + COUNTRY_TRADE_NODES_CAP) as *const usize) };
    let cap_items = out_cap.saturating_sub(out_begin) / 8;
    if slice.len() > cap_items || (!slice.is_empty() && out_begin == 0) {
        // Need vector reallocation: let vanilla grow `std::vector<CTradeNode*>`.
        return unsafe { ORIGINAL_UPDATE_TRADE_NODES.get()(country) };
    }
    if !slice.is_empty() {
        unsafe { std::ptr::copy_nonoverlapping(slice.as_ptr(), out_begin as *mut usize, slice.len()) };
    }
    unsafe { *((country + COUNTRY_TRADE_NODES_END) as *mut usize) = out_begin + slice.len() * 8 };
}

/// Checked, every `UpdateTradeNodes` call runs the game's original function and
/// compares the resulting active trade-node vector element-for-element.
pub const SPEED_UP: SpeedUp = SpeedUp::new("trade-node-presence", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            UPDATE_TRADE_NODES,
            "40 55 56 57 41 55 48 83 ec 28 4c 8b 2d f7 4d fb 01 48 8d b1 68 23 00 00",
            "country UpdateTradeNodes",
            update_trade_nodes_hook as UpdateTradeNodesFn,
            &ORIGINAL_UPDATE_TRADE_NODES,
        )
        .uses(&[WORLD, COUNTRY_TRADE_NODES_BEGIN]),
        Point::keep(0x38b094, "41 8b 85 bc 21 00 00 85 c0 0f 8e 39 01 00 00", "world trade nodes count").uses(&[WORLD_TRADE_NODES_COUNT]),
        Point::keep(0x38b0cc, "48 69 d8 38 01 00 00 49 03 9d b0 21 00 00", "world trade nodes array and stride").uses(&[TRADE_NODE_STRIDE, WORLD_TRADE_NODES]),
        Point::keep(0x38b0e4, "4c 8b 7b 40 45 33 c9 4c 8b 53 48 4d 2b d7", "trade node members vector")
            .uses(&[TRADE_NODE_MEMBERS_BEGIN, TRADE_NODE_MEMBERS_END]),
        Point::keep(0x38b110, "4b 8d 0c 49 49 8b 04 8f 48 c1 e8 20", "trade node member 12-byte stride"),
        Point::keep(
            0x38b127,
            "48 8b 87 10 15 00 00 4c 8b 04 d0 4c 8b 5c d0 10 49 c1 eb 20 41 0f bf c3 49 8b 88 e0 00 00 00 49 63 90 ec 00 00 00",
            "trade node relation and transfer map lookup",
        )
        .uses(&[COUNTRY_RELATIONS, COUNTRY_RELATION_OTHER, DIPLO_TRADE_TRANSFERS, DIPLO_TRADE_TRANSFERS_COUNT]),
        Point::keep(
            0x38b160,
            "39 01 74 0b 48 83 c1 10 48 3b ca 75 f3 eb 17 48 8b 41 08 48 85 c0 74 0e",
            "trade transfer map 16-byte entry scan and object pointer",
        )
        .uses(&[DIPLO_TRANSFER_ENTRY_STRIDE, DIPLO_TRANSFER_ENTRY_OBJ]),
        Point::keep(0x38b178, "48 8b 40 18 48 c1 e8 20 66 44 3b d8", "trade transfer receiver tag").uses(&[TRADE_TRANSFER_RECEIVER_TAG]),
        Point::keep(0x38b190, "48 8b 97 70 23 00 00 48 3b 97 78 23 00 00", "country trade nodes vector end and capacity")
            .uses(&[COUNTRY_TRADE_NODES_END, COUNTRY_TRADE_NODES_CAP]),
        Point::keep(DUMMY_TRADE_NODE, "40 53 48 83 ec 20 ba 08 00 00 00 65 48 8b 04 25 58 00 00 00", "dummy trade node singleton"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::objects::campaign::tag;

    #[test]
    fn node_matches_checks_self_and_partners() {
        let mut entries = [0u8; TRADE_NODE_MEMBER_STRIDE * 3];
        let tag_a: u64 = (10u64 << tag::INDEX) | (1u64 << tag::VALID);
        let tag_b: u64 = (42u64 << tag::INDEX) | (1u64 << tag::VALID);
        let tag_c: u64 = (99u64 << tag::INDEX) | (1u64 << tag::VALID);
        entries[0..8].copy_from_slice(&tag_a.to_le_bytes());
        entries[TRADE_NODE_MEMBER_STRIDE..TRADE_NODE_MEMBER_STRIDE + 8].copy_from_slice(&tag_b.to_le_bytes());
        entries[TRADE_NODE_MEMBER_STRIDE * 2..TRADE_NODE_MEMBER_STRIDE * 2 + 8].copy_from_slice(&tag_c.to_le_bytes());

        let mut node = vec![0u64; 0x60 / 8];
        let base = node.as_mut_ptr() as usize;
        let begin = entries.as_ptr() as usize;
        let end = begin + entries.len();
        unsafe {
            *((base + TRADE_NODE_MEMBERS_BEGIN) as *mut usize) = begin;
            *((base + TRADE_NODE_MEMBERS_END) as *mut usize) = end;
            assert!(node_matches(base, 42, &[]));
            assert!(!node_matches(base, 7, &[]));
            assert!(node_matches(base, 7, &[99]));
            assert!(!node_matches(base, 7, &[12, 13]));
        }
    }

    #[test]
    fn collect_transfer_partners_honors_first_key_match_semantics() {
        let mut valid_obj = [0u64; 8];
        let valid_obj_base = valid_obj.as_mut_ptr() as usize;
        unsafe { *((valid_obj_base + TRADE_TRANSFER_RECEIVER_TAG) as *mut u64) = 5u64 << tag::INDEX };

        let mut other_obj = [0u64; 8];
        let other_obj_base = other_obj.as_mut_ptr() as usize;
        unsafe { *((other_obj_base + TRADE_TRANSFER_RECEIVER_TAG) as *mut u64) = 7u64 << tag::INDEX };

        // 3 entries:
        // 0: key=5, obj=0 (first match for 5 is null -> must NOT accept later entry 1!)
        // 1: key=5, obj=valid_obj (duplicate key 5)
        // 2: key=7, obj=other_obj (valid match for 7)
        let mut map_buf = [0u64; 6];
        let map_base = map_buf.as_mut_ptr() as usize;
        unsafe {
            *(map_base as *mut i32) = 5;
            *((map_base + 8) as *mut usize) = 0;
            *((map_base + 16) as *mut i32) = 5;
            *((map_base + 24) as *mut usize) = valid_obj_base;
            *((map_base + 32) as *mut i32) = 7;
            *((map_base + 40) as *mut usize) = other_obj_base;
        }

        let mut diplo = [0u64; 0x100 / 8];
        let diplo_base = diplo.as_mut_ptr() as usize;
        unsafe {
            *((diplo_base + DIPLO_TRADE_TRANSFERS) as *mut usize) = map_base;
            *((diplo_base + DIPLO_TRADE_TRANSFERS_COUNT) as *mut i32) = 3;
        }

        let mut partners = SmallPartners::new();
        assert!(unsafe { collect_transfer_partners(diplo_base, 20, &mut partners) });
        assert_eq!(partners.as_slice(), &[7]);
    }
}
