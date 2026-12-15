//! Replace the text lexer's ternary search tree token lookup (`0x6e4880` ->
//! `0x6e4800`) with a lock-free flat open-addressed hash table for the global
//! token table at `0x2326720` (docs/game/program/saves.md, "The tokenizer").
//!
//! Vanilla `0x170e700` calls `0x6e4880(&0x2326720, text)` for every non-numeric
//! word in a text save or script file. `0x6e4880` + `0x6e4800` chase pointers
//! across a ternary search tree and call CRT `tolower((int)*p)` on every byte.
//! In a 70 MB late-game text save this alone takes ~200-240 ms.
//!
//! `0x6e4880` has only two callers in `eu4.exe`: `0x170e700` (text tokenizer)
//! and `0x170d410` (dynamic token creation), both targeting `0x2326720`.
//! Once `0x170d250` finishes populating `0x2326720` (`[0x2357b30] != 0`), this
//! module traverses the native ternary tree once to build a compact
//! case-insensitive ASCII open-addressed hash table mapping each lowercased
//! keyword to the exact native `*mut u32` token-id pointer stored in the tree.
//! Because `0x2326720` is append-only while `[0x2357b30] != 0` (existing keys
//! and their value pointers are never deleted or overwritten until teardown in
//! `0x170d910`, which clears `root` and `TOKENS_READY`), a hit in the active
//! snapshot is always valid even while startup database loading is appending
//! thousands of dynamic tokens to `[0x242b8a0..0x242b8a8]`. On a miss while
//! `dyn_end` differs from the snapshot, lookup falls back to native `0x6e4880`
//! and waits for `dyn_end` to stay unchanged across a burst of lookups before
//! publishing one fresh snapshot atomically through [`crate::hazard::HazardCell`],
//! reclaiming retired snapshots once concurrent readers finish.
//! Non-ASCII inputs fall back to `0x6e4880` to preserve CRT locale semantics.
use crate::hazard::HazardCell;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::objects::commands_rva::TOKENS_READY;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;
use std::ffi::c_char;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const LOOKUP: usize = 0x6e4880;
const DESTROY_TOKENS: usize = 0x170d910;
const TOKEN_TREE: usize = 0x2326720;
const TOKEN_TREE_ROOT: usize = 0x2326728;
const DYNAMIC_TOKENS_BEGIN: usize = 0x242b8a0;
const DYNAMIC_TOKENS_END: usize = 0x242b8a8;
const MAX_TST_VISITS: usize = 4_000_000;

type Lookup = unsafe extern "C" fn(usize, *const c_char) -> usize;

static ORIGINAL_LOOKUP: Function<Lookup> = Function::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("token-lookup", "loading", points, true);

fn on_destroy_tokens(_: &mut Call) {
    let _guard = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    TABLE_EPOCH.store(0, Ordering::Release);
    TABLE.clear();
}

fn points() -> Vec<Point> {
    vec![
        Point::replace(LOOKUP, "40 57 48 83 ec 20 48 83 79 08 00 48 8b fa 75 08", "ternary tree lookup", lookup_token as Lookup, &ORIGINAL_LOOKUP),
        Point::observe(DESTROY_TOKENS, "48 89 5c 24 10 57 48 83 ec 20 48 8b 1d 7f df d1 00", "token table teardown", 0, Some(on_destroy_tokens), None),
        Point::keep(0x170ea0busize, "48 8d 0d 0e 7d c1 00 e8 69 5e fd fe", "text lexer looks up token in global table").uses(&[TOKEN_TREE]),
        Point::keep(0x170d48fusize, "48 8b 0d 12 e4 d1 00 48 2b 0d 03 e4 d1 00", "dynamic token vector bounds")
            .uses(&[DYNAMIC_TOKENS_BEGIN, DYNAMIC_TOKENS_END]),
        Point::keep(0x170d285usize, "80 3d a4 a8 c4 00 00", "token table initialized flag").uses(&[TOKENS_READY]),
        Point::keep(0x170d34ausize, "48 8d 15 d7 93 c1 00", "token table root pointer").uses(&[TOKEN_TREE_ROOT]),
    ]
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn ascii_lower(b: u8) -> u8 {
    if b.is_ascii_uppercase() {
        b | 0x20
    } else {
        b
    }
}

/// Computes the lowercase ASCII FNV-1a hash and length of a NUL-terminated C
/// string. Returns `None` if any byte is non-ASCII (`>= 0x80`) or length is 0.
#[inline]
unsafe fn hash_cstr_ascii_lower(mut p: *const u8) -> Option<(u64, usize)> {
    let mut h = FNV_OFFSET;
    let mut len = 0usize;
    loop {
        let b = *p;
        if b == 0 {
            return if len == 0 { None } else { Some((h, len)) };
        }
        if b >= 0x80 {
            return None;
        }
        h ^= ascii_lower(b) as u64;
        h = h.wrapping_mul(FNV_PRIME);
        p = p.add(1);
        len += 1;
    }
}

/// Computes the lowercase ASCII FNV-1a hash of a known-length slice.
/// Returns `None` if empty or any byte is non-ASCII (`>= 0x80`).
#[inline]
fn hash_slice_ascii_lower(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut h = FNV_OFFSET;
    for &b in bytes {
        if b >= 0x80 {
            return None;
        }
        h ^= ascii_lower(b) as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    Some(h)
}

#[derive(Clone, Copy)]
struct TokenAddrs {
    tree: usize,
    ready: usize,
    root: usize,
    dyn_begin: usize,
    dyn_end: usize,
}

static ADDRS: OnceLock<TokenAddrs> = OnceLock::new();

#[inline]
fn token_addrs() -> TokenAddrs {
    *ADDRS.get_or_init(|| {
        let m = eu4_harmony_core_native::hooked_memory();
        TokenAddrs {
            tree: m.at(TOKEN_TREE),
            ready: m.at(TOKENS_READY),
            root: m.at(TOKEN_TREE_ROOT),
            dyn_begin: m.at(DYNAMIC_TOKENS_BEGIN),
            dyn_end: m.at(DYNAMIC_TOKENS_END),
        }
    })
}

const HOT_SLOTS: usize = 512;
const HOT_MASK: usize = HOT_SLOTS - 1;
const HOT_MAX_KEY: usize = 15;

#[derive(Clone, Copy)]
struct HotSlot {
    /// Non-zero (`hash | 1`) when occupied; `0` means empty.
    tag_hash: u64,
    /// Native `*mut u32` token-id pointer, or `0` for a confirmed miss.
    value: usize,
    len: u8,
    bytes: [u8; HOT_MAX_KEY],
}

const _: () = assert!(std::mem::size_of::<HotSlot>() == 32);

impl HotSlot {
    const EMPTY: Self = Self { tag_hash: 0, value: 0, len: 0, bytes: [0; HOT_MAX_KEY] };
}

struct HotCache {
    epoch: u64,
    root: usize,
    dyn_begin: usize,
    dyn_end: usize,
    slots: Box<[HotSlot; HOT_SLOTS]>,
}

impl HotCache {
    fn new() -> Self {
        Self { epoch: 0, root: 0, dyn_begin: 0, dyn_end: 0, slots: Box::new([HotSlot::EMPTY; HOT_SLOTS]) }
    }

    #[inline]
    fn matches(&self, epoch: u64, root: usize, dyn_begin: usize, dyn_end: usize) -> bool {
        self.epoch == epoch && self.root == root && self.dyn_begin == dyn_begin && self.dyn_end == dyn_end
    }

    #[inline]
    fn ensure_epoch(&mut self, epoch: u64, root: usize, dyn_begin: usize, dyn_end: usize) {
        if !self.matches(epoch, root, dyn_begin, dyn_end) {
            self.slots.fill(HotSlot::EMPTY);
            self.epoch = epoch;
            self.root = root;
            self.dyn_begin = dyn_begin;
            self.dyn_end = dyn_end;
        }
    }

    #[inline]
    unsafe fn get(&self, text: *const u8, hash: u64, len: usize) -> Option<usize> {
        let tag_hash = hash | 1;
        let slot = self.slots.get_unchecked((hash as usize) & HOT_MASK);
        if slot.tag_hash == tag_hash && slot.len as usize == len {
            for i in 0..len {
                if *slot.bytes.get_unchecked(i) != ascii_lower(*text.add(i)) {
                    return None;
                }
            }
            return Some(slot.value);
        }
        None
    }

    #[inline]
    unsafe fn put(&mut self, text: *const u8, hash: u64, len: usize, value: usize) {
        let slot = self.slots.get_unchecked_mut((hash as usize) & HOT_MASK);
        slot.tag_hash = hash | 1;
        slot.value = value;
        slot.len = len as u8;
        for i in 0..len {
            *slot.bytes.get_unchecked_mut(i) = ascii_lower(*text.add(i));
        }
    }
}

thread_local! {
    static HOT_CACHE: RefCell<HotCache> = RefCell::new(HotCache::new());
}

#[inline]
fn hash_lower_bytes(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

#[derive(Clone, Copy)]
struct Slot {
    hash_tag: u16,
    len: u16,
    offset: u32,
    value: usize,
}
const _: () = assert!(std::mem::size_of::<Slot>() == 16);

impl Slot {
    const EMPTY: Self = Self { hash_tag: 0, len: 0, offset: 0, value: 0 };
}

#[inline]
fn hash_tag(hash: u64) -> u16 {
    (hash >> 48) as u16
}

struct FlatTokenTable {
    epoch: u64,
    root: usize,
    dyn_begin: usize,
    dyn_end: usize,
    mask: usize,
    /// All lowercased keys packed contiguously so probe hits stay cache-hot.
    arena: Box<[u8]>,
    slots: Box<[Slot]>,
}

impl FlatTokenTable {
    fn from_arena(epoch: u64, root: usize, dyn_begin: usize, dyn_end: usize, arena: Vec<u8>, entries: &[(u32, u16, usize)]) -> Self {
        // Keep load factor ~0.70 (vs 0.50 with *2) so 16-byte linear-probing
        // slots stay cache-line local without doubling size right past a power of two.
        let cap = (entries.len().max(16).saturating_mul(10) / 7).next_power_of_two();
        let mask = cap - 1;
        let mut slots = vec![Slot::EMPTY; cap];

        for &(offset, len, value) in entries {
            if len == 0 || value == 0 {
                continue;
            }
            let start = offset as usize;
            let key = &arena[start..start + len as usize];
            let h = hash_lower_bytes(key);
            let tag = hash_tag(h);
            let mut idx = (h as usize) & mask;
            loop {
                let s = slots[idx];
                if s.value == 0 {
                    slots[idx] = Slot { hash_tag: tag, len, offset, value };
                    break;
                }
                if s.hash_tag == tag && s.len == len {
                    let existing = &arena[s.offset as usize..s.offset as usize + s.len as usize];
                    if existing == key {
                        slots[idx].value = value;
                        break;
                    }
                }
                idx = (idx + 1) & mask;
            }
        }

        Self { epoch, root, dyn_begin, dyn_end, mask, arena: arena.into_boxed_slice(), slots: slots.into_boxed_slice() }
    }

    #[inline]
    fn matches_dyn_bounds(&self, dyn_begin: usize, dyn_end: usize) -> bool {
        self.dyn_begin == dyn_begin && self.dyn_end == dyn_end
    }

    #[inline]
    unsafe fn get(&self, text: *const u8, hash: u64, len: usize) -> usize {
        let tag = hash_tag(hash);
        let mut idx = (hash as usize) & self.mask;
        loop {
            let s = *self.slots.get_unchecked(idx);
            if s.value == 0 {
                return 0;
            }
            if s.hash_tag == tag && s.len as usize == len {
                let stored = self.arena.as_ptr().add(s.offset as usize);
                let mut eq = true;
                for i in 0..len {
                    if *stored.add(i) != ascii_lower(*text.add(i)) {
                        eq = false;
                        break;
                    }
                }
                if eq {
                    return s.value;
                }
            }
            idx = (idx + 1) & self.mask;
        }
    }
}

/// Active immutable snapshot for lock-free lookups, with hazard-pointer
/// reclamation of retired tables on rebuild or teardown.
static TABLE: HazardCell<FlatTokenTable> = HazardCell::new();
/// Monotonic epoch of the currently active snapshot (`0` when empty/destroyed),
/// used as an ABA-free validation key for thread-local `HOT_CACHE`.
static TABLE_EPOCH: AtomicU64 = AtomicU64::new(0);
static NEXT_TABLE_EPOCH: AtomicU64 = AtomicU64::new(1);
/// Last observed `(dyn_begin, dyn_end)` and consecutive lookups where both
/// stayed unchanged, plus whether a stale miss actually occurred since the last
/// snapshot. Coalesces startup's 48 dynamic-token registration sites into only
/// a couple of rebuilds while preventing `dyn_end` pointer ABA on reallocation.
static LAST_SEEN_DYN_BEGIN: AtomicUsize = AtomicUsize::new(0);
static LAST_SEEN_DYN_END: AtomicUsize = AtomicUsize::new(0);
static STABLE_LOOKUPS: AtomicUsize = AtomicUsize::new(0);
static SAW_STALE_MISS: AtomicBool = AtomicBool::new(false);
const REBUILD_AFTER_STABLE_LOOKUPS: usize = 32_768;
/// Serializes snapshot rebuilds and teardown against `TABLE.replace` / `clear`.
static BUILD_LOCK: Mutex<()> = Mutex::new(());

/// Iterative traversal of the game's ternary search tree rooted at `root`,
/// writing all lowercased keys into a single contiguous `arena` and recording
/// `(offset, len, value)` tuples. Returns `false` if traversal exceeds the node
/// cap or arena offset bounds.
unsafe fn collect_tst(root: usize, arena: &mut Vec<u8>, out: &mut Vec<(u32, u16, usize)>) -> bool {
    enum Step {
        Visit(usize),
        PushAndMid { ch: u8, value: usize, mid: usize },
        PopChar,
    }
    let mut stack = Vec::with_capacity(256);
    let mut prefix: Vec<u8> = Vec::with_capacity(64);
    let mut visited = 0usize;
    stack.push(Step::Visit(root));

    while let Some(step) = stack.pop() {
        match step {
            Step::PopChar => {
                prefix.pop();
            }
            Step::PushAndMid { ch, value, mid } => {
                prefix.push(ch);
                if value != 0 && !prefix.is_empty() {
                    let Ok(len) = u16::try_from(prefix.len()) else {
                        return false;
                    };
                    let Ok(offset) = u32::try_from(arena.len()) else {
                        return false;
                    };
                    arena.extend_from_slice(&prefix);
                    out.push((offset, len, value));
                }
                if mid != 0 {
                    stack.push(Step::PopChar);
                    stack.push(Step::Visit(mid));
                } else {
                    prefix.pop();
                }
            }
            Step::Visit(node) => {
                if node == 0 {
                    continue;
                }
                visited += 1;
                if visited > MAX_TST_VISITS {
                    log_once!("token-lookup: TST exceeded {MAX_TST_VISITS} nodes; falling back to game");
                    return false;
                }
                let value = (node as *const usize).read();
                let ch = ((node + 0x08) as *const u8).read();
                let left = ((node + 0x10) as *const usize).read();
                let right = ((node + 0x18) as *const usize).read();
                let mid = ((node + 0x20) as *const usize).read();

                // Push in reverse order so traversal is left -> current/mid -> right.
                if right != 0 {
                    stack.push(Step::Visit(right));
                }
                if ch < 0x80 {
                    stack.push(Step::PushAndMid { ch: ascii_lower(ch), value, mid });
                }
                if left != 0 {
                    stack.push(Step::Visit(left));
                }
            }
        }
    }
    true
}

unsafe fn rebuild_table(a: TokenAddrs, root: usize, dyn_begin: usize, dyn_end: usize) -> bool {
    let prev = {
        let _guard = BUILD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = TABLE.pin() {
            if cur.root == root && cur.matches_dyn_bounds(dyn_begin, dyn_end) {
                return true;
            }
        }
        let root_before = (a.root as *const usize).read_volatile();
        let dyn_begin_before = (a.dyn_begin as *const usize).read_volatile();
        let dyn_end_before = (a.dyn_end as *const usize).read_volatile();
        if root_before != root || dyn_begin_before != dyn_begin || dyn_end_before != dyn_end {
            return false;
        }
        std::sync::atomic::fence(Ordering::SeqCst);
        let mut arena = Vec::with_capacity(256 * 1024);
        let mut entries = Vec::with_capacity(16_384);
        if !collect_tst(root, &mut arena, &mut entries) {
            return false;
        }
        std::sync::atomic::fence(Ordering::SeqCst);
        let root_after = (a.root as *const usize).read_volatile();
        let dyn_begin_after = (a.dyn_begin as *const usize).read_volatile();
        let dyn_end_after = (a.dyn_end as *const usize).read_volatile();
        if root_after != root || dyn_begin_after != dyn_begin || dyn_end_after != dyn_end {
            return false;
        }
        let epoch = NEXT_TABLE_EPOCH.fetch_add(1, Ordering::Relaxed);
        let built = Box::new(FlatTokenTable::from_arena(epoch, root, dyn_begin, dyn_end, arena, &entries));
        // Reset stale-miss tracking under `BUILD_LOCK` before publishing `TABLE`
        // so only the thread that actually built a fresh table clears it, and any
        // newer dynamic-token miss observed after publication is never clobbered.
        LAST_SEEN_DYN_BEGIN.store(dyn_begin, Ordering::Relaxed);
        LAST_SEEN_DYN_END.store(dyn_end, Ordering::Relaxed);
        STABLE_LOOKUPS.store(0, Ordering::Relaxed);
        SAW_STALE_MISS.store(false, Ordering::Relaxed);
        let prev = TABLE.replace(Some(built));
        TABLE_EPOCH.store(epoch, Ordering::Release);
        prev
    };
    drop(prev);
    true
}

/// Fast core lookup shared by `lookup_token` and `fast_lexer`.
/// Returns `Some(val_ptr)` (`0` when definitely absent) or `None` when the
/// caller must fall back to native `0x6e4880`.
#[inline]
unsafe fn lookup_core(a: TokenAddrs, text: *const u8, hash: u64, len: usize) -> Option<usize> {
    if (a.ready as *const u8).read_volatile() == 0 {
        return None;
    }
    let root = (a.root as *const usize).read_volatile();
    if root == 0 {
        return Some(0);
    }

    let dyn_begin = (a.dyn_begin as *const usize).read_volatile();
    let dyn_end = (a.dyn_end as *const usize).read_volatile();

    let active_epoch = TABLE_EPOCH.load(Ordering::Acquire);
    if active_epoch != 0 && len <= HOT_MAX_KEY {
        let hit = HOT_CACHE.with(|c| {
            let cache = c.borrow();
            if cache.matches(active_epoch, root, dyn_begin, dyn_end) {
                cache.get(text, hash, len)
            } else {
                None
            }
        });
        if let Some(val) = hit {
            return Some(val);
        }
    }

    let mut probed = None;
    if let Some(tbl) = TABLE.pin() {
        if tbl.root == root {
            probed = Some((tbl.epoch, tbl.matches_dyn_bounds(dyn_begin, dyn_end), tbl.get(text, hash, len)));
        }
    }

    let (tbl_epoch, exact_epoch, mut fast) = match probed {
        Some(hit) => hit,
        None => {
            if !rebuild_table(a, root, dyn_begin, dyn_end) {
                return None;
            }
            let tbl = TABLE.pin()?;
            if tbl.root != root {
                return None;
            }
            (tbl.epoch, tbl.matches_dyn_bounds(dyn_begin, dyn_end), tbl.get(text, hash, len))
        }
    };

    if exact_epoch {
        if len <= HOT_MAX_KEY && TABLE_EPOCH.load(Ordering::Acquire) == tbl_epoch {
            HOT_CACHE.with(|c| {
                let mut cache = c.borrow_mut();
                cache.ensure_epoch(tbl_epoch, root, dyn_begin, dyn_end);
                cache.put(text, hash, len, fast);
            });
        }
        return Some(fast);
    }

    if fast == 0 {
        SAW_STALE_MISS.store(true, Ordering::Relaxed);
    }
    // Dynamic tokens were appended or reallocated since `tbl` was built.
    // Wait until `(dyn_begin, dyn_end)` stays unchanged across a large
    // burst of lookups *and* at least one stale miss actually occurred so
    // startup's 48 dynamic-token loaders coalesce into a handful of tables.
    let ready_to_rebuild = if LAST_SEEN_DYN_BEGIN.load(Ordering::Relaxed) == dyn_begin && LAST_SEEN_DYN_END.load(Ordering::Relaxed) == dyn_end {
        SAW_STALE_MISS.load(Ordering::Relaxed) && STABLE_LOOKUPS.fetch_add(1, Ordering::Relaxed) + 1 >= REBUILD_AFTER_STABLE_LOOKUPS
    } else {
        LAST_SEEN_DYN_BEGIN.store(dyn_begin, Ordering::Relaxed);
        LAST_SEEN_DYN_END.store(dyn_end, Ordering::Relaxed);
        STABLE_LOOKUPS.store(0, Ordering::Relaxed);
        false
    };

    if ready_to_rebuild {
        STABLE_LOOKUPS.store(0, Ordering::Relaxed);
        if rebuild_table(a, root, dyn_begin, dyn_end) {
            if fast == 0 {
                let tbl = TABLE.pin()?;
                if tbl.root != root {
                    return None;
                }
                fast = tbl.get(text, hash, len);
            }
        } else if fast == 0 {
            return None;
        }
    } else if fast == 0 {
        // Snapshot hit is always valid (tree is append-only); only a miss
        // on a stale snapshot needs the native tree while insertions are in flight.
        return None;
    }

    Some(fast)
}

/// Inline ASCII-slice token lookup for `fast_lexer`, bypassing the second
/// `#[called_by_game]` / `guarded` boundary and avoiding a second NUL scan.
/// Returns `None` when fallback to native `0x6e4880` is required, `Some(None)`
/// when definitely absent (`ptr == 0`), or `Some(Some(token_id))` when found.
///
/// When `allow_when_checked` is `true` (used by `fast-lexer`'s own `checked`
/// path, which still calls native `0x170e700` -> `0x6e4880` afterwards), this
/// returns the fast answer even while `token-lookup` is also in `checked` mode
/// so grouped `checked = ["loading"]` / `["all"]` verifies both speed-ups.
#[inline]
pub(crate) unsafe fn lookup_ascii_slice(bytes: &[u8], allow_when_checked: bool) -> Option<Option<u32>> {
    if speed::game_path(&SPEED_UP) || (!allow_when_checked && speed::checked(&SPEED_UP)) {
        return None;
    }
    let hash = hash_slice_ascii_lower(bytes)?;
    let a = token_addrs();
    let ptr = lookup_core(a, bytes.as_ptr(), hash, bytes.len())?;
    if ptr == 0 {
        Some(None)
    } else {
        Some(Some(*(ptr as *const u32)))
    }
}

#[called_by_game]
unsafe extern "C" fn lookup_token(tree: usize, text: *const c_char) -> usize {
    if text.is_null() {
        return ORIGINAL_LOOKUP.get()(tree, text);
    }
    let a = token_addrs();
    if tree != a.tree {
        return ORIGINAL_LOOKUP.get()(tree, text);
    }
    let Some((hash, len)) = hash_cstr_ascii_lower(text as *const u8) else {
        return ORIGINAL_LOOKUP.get()(tree, text);
    };
    let Some(fast) = lookup_core(a, text as *const u8, hash, len) else {
        return ORIGINAL_LOOKUP.get()(tree, text);
    };

    if speed::checked(&SPEED_UP) {
        let game = ORIGINAL_LOOKUP.get()(tree, text);
        speed::compared(&SPEED_UP, fast == game, || {
            let s = std::ffi::CStr::from_ptr(text).to_string_lossy();
            format!("token lookup {s:?}: fast={fast:#x} game={game:#x}")
        });
        return game;
    }
    fast
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn flat_table_matches_case_insensitive_ascii_keys() {
        let raw: &[(&[u8], usize)] = &[(b"owner", 0x1001), (b"controller", 0x1002), (b"add_core", 0x1003), (b"history", 0x1004), (b"a", 0x1005)];
        let mut arena = Vec::new();
        let mut entries = Vec::new();
        for &(k, v) in raw {
            let offset = arena.len() as u32;
            arena.extend_from_slice(k);
            entries.push((offset, k.len() as u16, v));
        }
        let table = FlatTokenTable::from_arena(1, 1, 0x100, 0x200, arena, &entries);
        assert!(table.matches_dyn_bounds(0x100, 0x200));
        // Reallocation that lands on the same `dyn_end` with a new `dyn_begin` (ABA) must miss.
        assert!(!table.matches_dyn_bounds(0x080, 0x200));
        assert!(!table.matches_dyn_bounds(0x100, 0x208));

        let query = |s: &str| {
            let c = CString::new(s).unwrap();
            unsafe {
                let (h, len) = hash_cstr_ascii_lower(c.as_ptr() as *const u8).unwrap();
                table.get(c.as_ptr() as *const u8, h, len)
            }
        };

        assert_eq!(query("owner"), 0x1001);
        assert_eq!(query("OWNER"), 0x1001);
        assert_eq!(query("Add_Core"), 0x1003);
        assert_eq!(query("A"), 0x1005);
        assert_eq!(query("missing_token"), 0);
        assert_eq!(query("own"), 0);
    }

    #[test]
    fn non_ascii_or_empty_falls_back_to_native() {
        let empty = CString::new("").unwrap();
        assert!(unsafe { hash_cstr_ascii_lower(empty.as_ptr() as *const u8) }.is_none());
        let non_ascii = CString::new("caf\u{00e9}").unwrap();
        assert!(unsafe { hash_cstr_ascii_lower(non_ascii.as_ptr() as *const u8) }.is_none());
    }

    #[test]
    fn collect_tst_handles_left_mid_right_branches() {
        #[repr(C)]
        struct TstNode {
            value: usize,
            ch: u8,
            _pad: [u8; 7],
            left: usize,
            right: usize,
            mid: usize,
        }

        // Build a TST containing "be", "ba", "do", "ca" where 'c' has both left ('b'), mid ('a'), and right ('d').
        let n_e = TstNode { value: 1, ch: b'e', _pad: [0; 7], left: 0, right: 0, mid: 0 };
        let n_ba = TstNode { value: 2, ch: b'a', _pad: [0; 7], left: 0, right: &n_e as *const _ as usize, mid: 0 };
        let n_b = TstNode { value: 0, ch: b'b', _pad: [0; 7], left: 0, right: 0, mid: &n_ba as *const _ as usize };
        let n_o = TstNode { value: 3, ch: b'o', _pad: [0; 7], left: 0, right: 0, mid: 0 };
        let n_d = TstNode { value: 0, ch: b'd', _pad: [0; 7], left: 0, right: 0, mid: &n_o as *const _ as usize };
        let n_ca = TstNode { value: 4, ch: b'a', _pad: [0; 7], left: 0, right: 0, mid: 0 };
        let root =
            TstNode { value: 0, ch: b'c', _pad: [0; 7], left: &n_b as *const _ as usize, right: &n_d as *const _ as usize, mid: &n_ca as *const _ as usize };

        let mut arena = Vec::new();
        let mut out = Vec::new();
        assert!(unsafe { collect_tst(&root as *const _ as usize, &mut arena, &mut out) });
        let mut pairs: Vec<(String, usize)> =
            out.into_iter().map(|(off, len, v)| (String::from_utf8(arena[off as usize..off as usize + len as usize].to_vec()).unwrap(), v)).collect();
        pairs.sort();
        assert_eq!(pairs, vec![("ba".into(), 2), ("be".into(), 1), ("ca".into(), 4), ("do".into(), 3)]);
    }
}
