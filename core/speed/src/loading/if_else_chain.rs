//! O(1) tail-cached append for `if / else_if / else` effect chains (`0xdd6bd0`).
//!
//! When the effect parser (`0x5dec50`) encounters an `else_if` or `else` block,
//! its sole call site (`0x5e2a05`) invokes `0xdd6bd0(if_head, new_node)`.
//! Vanilla `0xdd6bd0` walks the singly linked `next_branch` chain at `+0xf0`
//! from `if_head` to the end on every append, making a virtual `GetType()`
//! call (`vtable + 0x40`, `0x43ebd0`) at each node to reject anything after an
//! `else` (`0x3638`). Mods with long `if / else_if` chains (e.g. thousands of
//! branches inside expanded scripted effects) therefore suffer O(N^2) parsing
//! time during startup.
//!
//! Only `0x5ecc00` (`CIfEffect` ctor, zeroing `+0xf0`) and `0xdd6bd0` ever
//! write `+0xf0`, and `0x5ed370` is `CIfEffect`'s deleting destructor. A small
//! thread-local `(head -> (tail, has_else))` cache invalidated whenever
//! `0x5ed370` runs or the world resets turns each append into O(1) while
//! verifying the live link state (`*(tail + 0xf0) == 0` and `GetType(tail)`).
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

/// `0xdd6bd0(head: *mut CIfEffect, new_node: *mut CIfEffect) -> bool`.
const APPEND: usize = 0xdd6bd0;
/// Sole call site of `0xdd6bd0`, inside `0x5dec50`.
const CALL_SITE: usize = 0x5e2a05;
/// `CIfEffect::GetType()` (`vtable + 0x40`): `mov eax, [rcx+0x28]; ret`.
const GET_TYPE: usize = 0x43ebd0;
/// `CIfEffect` deleting destructor (`vtable + 0x00`).
const IF_DTOR: usize = 0x5ed370;

const NEXT_OFFSET: usize = 0xf0;
const VTABLE_GET_TYPE: usize = 0x40;
const TYPE_ELSE: i32 = 0x3638;

/// Fixed-size direct-mapped cache slots per thread. Active `if` chains are
/// built while their enclosing block is parsed, so nesting depth is small.
const CACHE_SLOTS: usize = 64;
const CACHE_MASK: usize = CACHE_SLOTS - 1;

type AppendFn = unsafe extern "C" fn(usize, usize) -> u8;
type GetTypeFn = unsafe extern "C" fn(usize) -> i32;

static ORIGINAL_APPEND: Function<AppendFn> = Function::new();
static INVALIDATION_GEN: AtomicU64 = AtomicU64::new(1);

pub const SPEED_UP: SpeedUp = SpeedUp::new("if-else-chain", "loading", points, true);

pub fn invalidate() {
    INVALIDATION_GEN.fetch_add(1, Ordering::Release);
}

fn on_dtor(_: &mut Call) {
    invalidate();
}

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            APPEND,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b 01 48 8b fa 48 8b d9 ff 50 40",
            "if/else_if chain append",
            append as AppendFn,
            &ORIGINAL_APPEND,
        )
        .uses(&[VTABLE_GET_TYPE]),
        Point::keep(0xdd6be6usize, "3d 38 36 00 00 74 22 0f 1f 00 48 8d 83 f0 00 00 00", "if/else_if chain checks else type and next link")
            .uses(&[TYPE_ELSE as usize, NEXT_OFFSET]),
        Point::keep(CALL_SITE, "e8 c6 41 7f 00 84 c0 74 0a", "effect parser appends else_if/else to if chain"),
        Point::keep(GET_TYPE, "8b 41 28 c3", "effect node GetType"),
        Point::observe(IF_DTOR, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48 8b d9 8b f2", "CIfEffect destructor", 2, Some(on_dtor), None),
    ]
}

#[derive(Clone, Copy, Default)]
struct CacheEntry {
    head: usize,
    tail: usize,
    has_else: bool,
}

struct ChainCache {
    gen: u64,
    slots: [CacheEntry; CACHE_SLOTS],
}

impl ChainCache {
    const fn new() -> Self {
        Self { gen: 0, slots: [CacheEntry { head: 0, tail: 0, has_else: false }; CACHE_SLOTS] }
    }

    #[inline]
    fn slot_index(head: usize) -> usize {
        // Shift out 16-byte heap alignment and mix upper bits.
        ((head >> 4) ^ (head >> 12)) & CACHE_MASK
    }

    #[inline]
    fn sync_gen(&mut self, gen: u64) {
        if self.gen != gen {
            self.slots.fill(CacheEntry::default());
            self.gen = gen;
        }
    }

    #[inline]
    fn get(&mut self, gen: u64, head: usize) -> Option<(usize, bool)> {
        self.sync_gen(gen);
        let entry = self.slots[Self::slot_index(head)];
        (entry.head == head && entry.tail != 0).then_some((entry.tail, entry.has_else))
    }

    #[inline]
    fn put(&mut self, gen: u64, head: usize, tail: usize, has_else: bool) {
        self.sync_gen(gen);
        self.slots[Self::slot_index(head)] = CacheEntry { head, tail, has_else };
    }
}

thread_local! {
    static CACHE: RefCell<ChainCache> = const { RefCell::new(ChainCache::new()) };
}

#[inline]
unsafe fn node_type(node: usize) -> i32 {
    let vtable = *(node as *const usize);
    let get_type: GetTypeFn = std::mem::transmute(*((vtable + VTABLE_GET_TYPE) as *const usize));
    get_type(node)
}

#[inline]
unsafe fn next_ptr(node: usize) -> *mut usize {
    (node + NEXT_OFFSET) as *mut usize
}

/// Pure-Rust walk equivalent to `0xdd6bd0` returning `(tail_node, has_else)`
/// without mutating the chain.
unsafe fn scan_chain(head: usize) -> (usize, bool) {
    let mut cur = head;
    loop {
        if node_type(cur) == TYPE_ELSE {
            return (cur, true);
        }
        let next = *next_ptr(cur);
        if next == 0 {
            return (cur, false);
        }
        cur = next;
    }
}

/// Resolves the tail and whether an `else` already terminates `head`, using
/// `cache` when valid and falling back to a linear scan on miss or mismatch.
unsafe fn resolve_tail(cache: &mut ChainCache, gen: u64, head: usize) -> (usize, bool) {
    let first_next = *next_ptr(head);
    if first_next == 0 {
        return (head, node_type(head) == TYPE_ELSE);
    }
    if let Some((tail, has_else)) = cache.get(gen, head) {
        if has_else {
            if node_type(tail) == TYPE_ELSE {
                return (tail, true);
            }
        } else if *next_ptr(tail) == 0 && node_type(tail) != TYPE_ELSE {
            return (tail, false);
        }
    }
    scan_chain(head)
}

unsafe fn append_with(cache: &mut ChainCache, gen: u64, head: usize, new_node: usize) -> u8 {
    let (tail, has_else) = resolve_tail(cache, gen, head);
    if has_else {
        cache.put(gen, head, tail, true);
        return 0;
    }
    *next_ptr(tail) = new_node;
    let new_has_else = new_node != 0 && node_type(new_node) == TYPE_ELSE;
    cache.put(gen, head, new_node, new_has_else);
    1
}

#[called_by_game]
unsafe extern "C" fn append(head: usize, new_node: usize) -> u8 {
    if head == 0 {
        return ORIGINAL_APPEND.get()(head, new_node);
    }
    let gen = INVALIDATION_GEN.load(Ordering::Acquire);
    if speed::checked(&SPEED_UP) {
        let (pred_tail, pred_has_else) = CACHE.with(|c| resolve_tail(&mut c.borrow_mut(), gen, head));
        let pred_ok = u8::from(!pred_has_else);
        let game_ok = ORIGINAL_APPEND.get()(head, new_node);
        let agreed = if game_ok != 0 {
            pred_ok != 0 && if new_node == 0 { scan_chain(head).0 == pred_tail } else { *next_ptr(pred_tail) == new_node }
        } else {
            pred_ok == 0
        };
        speed::compared(&SPEED_UP, agreed, || {
            format!("if-else-chain head={head:#x} new={new_node:#x}: pred_ok={pred_ok} pred_tail={pred_tail:#x} game_ok={game_ok}")
        });
        CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            if game_ok != 0 {
                let new_has_else = new_node != 0 && node_type(new_node) == TYPE_ELSE;
                cache.put(gen, head, new_node, new_has_else);
            } else {
                cache.put(gen, head, pred_tail, true);
            }
        });
        return game_ok;
    }
    CACHE.with(|c| append_with(&mut c.borrow_mut(), gen, head, new_node))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct FakeNode {
        vtable: *const [Option<GetTypeFn>; 10],
        _pad1: [u8; 0x20],
        node_type: i32,
        _pad2: [u8; 0xc4],
        next: usize,
    }

    const _: () = {
        assert!(std::mem::offset_of!(FakeNode, node_type) == 0x28);
        assert!(std::mem::offset_of!(FakeNode, next) == NEXT_OFFSET);
    };

    unsafe extern "C" fn fake_get_type(node: usize) -> i32 {
        (*(node as *const FakeNode)).node_type
    }

    static FAKE_VTABLE: [Option<GetTypeFn>; 10] = [None, None, None, None, None, None, None, None, Some(fake_get_type), None];

    fn make_node(ty: i32) -> Box<FakeNode> {
        Box::new(FakeNode { vtable: &FAKE_VTABLE, _pad1: [0; 0x20], node_type: ty, _pad2: [0; 0xc4], next: 0 })
    }

    #[test]
    fn appends_long_chain_and_stops_after_else() {
        let mut cache = ChainCache::new();
        let head = make_node(0x27c3);
        let head_addr = (&*head as *const FakeNode) as usize;
        let mut nodes: Vec<Box<FakeNode>> = (0..500).map(|_| make_node(0x27c4)).collect();
        let else_node = make_node(TYPE_ELSE);
        let trailing = make_node(0x27c4);

        unsafe {
            for n in &nodes {
                assert_eq!(append_with(&mut cache, 1, head_addr, (&**n as *const FakeNode) as usize), 1);
            }
            assert_eq!(append_with(&mut cache, 1, head_addr, (&*else_node as *const FakeNode) as usize), 1);
            // Any branch after `else` must be rejected and leave `else_node.next == 0`.
            assert_eq!(append_with(&mut cache, 1, head_addr, (&*trailing as *const FakeNode) as usize), 0);
            assert_eq!(else_node.next, 0);

            // Verify every pointer in the linked list matches insertion order.
            let mut cur = head.next;
            for n in &nodes {
                let expected = (&**n as *const FakeNode) as usize;
                assert_eq!(cur, expected);
                cur = n.next;
            }
            assert_eq!(cur, (&*else_node as *const FakeNode) as usize);
        }
        // Keep allocations alive through assertions.
        nodes.push(else_node);
        nodes.push(trailing);
    }

    #[test]
    fn invalidation_resets_cache_for_reused_head_address() {
        let mut cache = ChainCache::new();
        let mut head = make_node(0x27c3);
        let head_addr = (&*head as *const FakeNode) as usize;
        let else_node = make_node(TYPE_ELSE);
        let second = make_node(0x27c4);

        unsafe {
            assert_eq!(append_with(&mut cache, 1, head_addr, (&*else_node as *const FakeNode) as usize), 1);
            assert_eq!(append_with(&mut cache, 1, head_addr, (&*second as *const FakeNode) as usize), 0);
            // Simulate destruction + reallocation at the same address.
            head.next = 0;
            assert_eq!(append_with(&mut cache, 2, head_addr, (&*second as *const FakeNode) as usize), 1);
            assert_eq!(head.next, (&*second as *const FakeNode) as usize);
        }
    }

    #[test]
    fn nested_if_chains_do_not_corrupt_outer_chain() {
        let mut cache = ChainCache::new();
        let outer = make_node(0x27c3);
        let inner = make_node(0x27c3);
        let o1 = make_node(0x27c4);
        let i1 = make_node(0x27c4);
        let o2 = make_node(TYPE_ELSE);
        let i2 = make_node(TYPE_ELSE);

        unsafe {
            let oa = (&*outer as *const FakeNode) as usize;
            let ia = (&*inner as *const FakeNode) as usize;
            assert_eq!(append_with(&mut cache, 1, oa, (&*o1 as *const FakeNode) as usize), 1);
            assert_eq!(append_with(&mut cache, 1, ia, (&*i1 as *const FakeNode) as usize), 1);
            assert_eq!(append_with(&mut cache, 1, ia, (&*i2 as *const FakeNode) as usize), 1);
            assert_eq!(append_with(&mut cache, 1, oa, (&*o2 as *const FakeNode) as usize), 1);
            assert_eq!(o1.next, (&*o2 as *const FakeNode) as usize);
            assert_eq!(i1.next, (&*i2 as *const FakeNode) as usize);
        }
    }

    #[test]
    fn rejects_else_head_handles_null_and_prelinked_node_and_evicts_slots() {
        let mut cache = ChainCache::new();
        // Head itself having TYPE_ELSE must immediately reject appends.
        let else_head = make_node(TYPE_ELSE);
        let extra = make_node(0x27c4);
        unsafe {
            assert_eq!(append_with(&mut cache, 1, (&*else_head as *const FakeNode) as usize, (&*extra as *const FakeNode) as usize), 0);
            assert_eq!(else_head.next, 0);
        }

        // Pre-linked `new_node` (whose `.next` is already non-null) and `new_node == 0`.
        let head = make_node(0x27c3);
        let mut pre = make_node(0x27c4);
        let pre_child = make_node(0x27c4);
        pre.next = (&*pre_child as *const FakeNode) as usize;
        let tail = make_node(0x27c4);
        unsafe {
            let ha = (&*head as *const FakeNode) as usize;
            assert_eq!(append_with(&mut cache, 1, ha, 0), 1);
            assert_eq!(append_with(&mut cache, 1, ha, (&*pre as *const FakeNode) as usize), 1);
            assert_eq!(append_with(&mut cache, 1, ha, (&*tail as *const FakeNode) as usize), 1);
            assert_eq!(pre_child.next, (&*tail as *const FakeNode) as usize);
        }

        // More than CACHE_SLOTS (64) active chains force direct-mapped evictions;
        // every chain must still append cleanly by re-scanning on miss.
        let heads: Vec<Box<FakeNode>> = (0..80).map(|_| make_node(0x27c3)).collect();
        let firsts: Vec<Box<FakeNode>> = (0..80).map(|_| make_node(0x27c4)).collect();
        let seconds: Vec<Box<FakeNode>> = (0..80).map(|_| make_node(0x27c4)).collect();
        unsafe {
            for i in 0..80 {
                let ha = (&*heads[i] as *const FakeNode) as usize;
                assert_eq!(append_with(&mut cache, 1, ha, (&*firsts[i] as *const FakeNode) as usize), 1);
            }
            for i in 0..80 {
                let ha = (&*heads[i] as *const FakeNode) as usize;
                assert_eq!(append_with(&mut cache, 1, ha, (&*seconds[i] as *const FakeNode) as usize), 1);
                assert_eq!(firsts[i].next, (&*seconds[i] as *const FakeNode) as usize);
            }
        }
    }
}
