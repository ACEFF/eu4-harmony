//! Intern immutable `CScopeName` (`0x218` B) instances constructed by
//! `CScopeEffect` (`0xdd2c90`) and `CScopeTrigger` (`0xb89f60`).
//!
//! Every parsed scope-change effect and scope-change trigger heap-allocates its
//! own 536-byte `CScopeName` containing a 520-byte `CToken` (4-byte token ID +
//! 512-byte fixed `char[512]` raw string) plus 16 bytes of pre-resolved scope
//! metadata (province ID at `+0x208`, `CCountryTag` at `+0x20c`, `event_target`
//! flag ID at `+0x214`, and `is_event_target` at `+0x216`). Across all game
//! scripts there are ~200,000 live instances (~102 MB + heap overhead), even
//! though the set of distinct resolved scope names is only a few thousand
//! (~2-3 MB).
//!
//! All methods of `CScopeEffect` (`vtable 0x1d23b38`), `CScopeTrigger`
//! (`vtable 0x1d076f0`), and `0x6f7060` -> `0x6fde10` treat `CScopeName` as
//! strictly read-only after `0x6fda10` returns. Keying the intern pool on the
//! full post-`0x6fda10` resolved content `(token_id, trimmed_cstr, is_quoted,
//! tail_16)` ensures that even if a tag or flag ID changes across reloads or
//! mods, each distinct resolved value maps to its own stable, process-lifetime
//! slab slot.
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use super::{TOKEN_QUOTED_OFFSET, TOKEN_TEXT_CAP, TOKEN_TEXT_OFFSET};

/// Size of `CScopeName` in bytes (`CToken` 0x208 + 16 B resolved tail).
const SCOPE_NAME_SIZE: usize = 0x218;
/// Offset of the 16-byte resolved metadata tail inside `CScopeName`.
const RESOLVED_TAIL_OFFSET: usize = 0x208;
/// Offset of `CScopeName*` inside `CScopeEffect`.
const EFFECT_SCOPE_NAME_OFFSET: usize = 0x38;
/// Offset of `CScopeName*` inside `CScopeTrigger`.
const TRIGGER_SCOPE_NAME_OFFSET: usize = 0x68;

/// `CScopeName::CScopeName(CScopeName*, const CToken*)`.
const SCOPE_NAME_CTOR: usize = 0x6fda10;

/// Inside `CScopeEffect::ctor` (`0xdd2c90`): replaces `operator new(0x218)` +
/// `0x6fda10` + `mov [rdi+0x38], rax`.
const EFFECT_CTOR_ALLOC: usize = 0xdd2cb5;
const EFFECT_CTOR_AFTER: usize = 0xdd2cd4;

/// Inside `CScopeEffect::dtor` (`0xdd2cf0`): guards `operator delete([rcx+0x38], 0x218)`.
const EFFECT_DTOR_DELETE: usize = 0xdd2d09;
const EFFECT_DTOR_AFTER: usize = 0xdd2d17;

/// Inside `CTrigger` parser (`0xb89f60`): replaces `CScopeTrigger`'s
/// `operator new(0x218)` + `0x6fda10` + `mov [rsi+0x68], rax`.
const TRIGGER_CTOR_ALLOC: usize = 0xb8a976;
const TRIGGER_CTOR_AFTER: usize = 0xb8a997;

/// `CScopeTrigger::dtor` (`0xb98da0`): natively skips `operator delete` when
/// `[rcx+0x68] == 0`.
const TRIGGER_DTOR: usize = 0xb98da0;

type ScopeNameCtor = unsafe extern "C" fn(*mut u8, usize) -> *mut u8;

static SCOPE_NAME_CTOR_FN: Function<ScopeNameCtor> = Function::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("scope-names", "memory", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::keep(SCOPE_NAME_CTOR, "48 89 5c 24 10 48 89 74 24 18 55 57 41 56 48 8b", "CScopeName constructor").recorded(SCOPE_NAME_CTOR_FN.slot()),
        Point::mid_hook(
            EFFECT_CTOR_ALLOC,
            "b9 18 02 00 00 e8 15 06 c6 00 48 89 44 24 40 48 8b d3 48 8b c8 e8 41 ad 92 ff 90 48 89 47 38",
            "CScopeEffect interns its CScopeName",
            &EFFECT_CTOR_HOOK,
        ),
        Point::keep(EFFECT_CTOR_AFTER, "48 8b c7 48 8b 5c 24 38 48 83 c4 20 5f c3", "CScopeEffect constructor finishes"),
        Point::mid_hook(
            EFFECT_DTOR_DELETE,
            "48 8b 49 38 ba 18 02 00 00 e8 d9 67 96 00",
            "CScopeEffect destructor skips deleting interned CScopeName",
            &EFFECT_DTOR_HOOK,
        ),
        Point::keep(EFFECT_DTOR_AFTER, "48 8b cf e8 b1 bb 80 ff f6 c3", "CScopeEffect destructor continues"),
        Point::mid_hook(
            TRIGGER_CTOR_ALLOC,
            "b9 18 02 00 00 e8 54 89 ea 00 48 89 44 24 28 48 8d 54 24 70 48 8b c8 e8 7e 30 b7 ff 90 48 89 46 68",
            "CScopeTrigger interns its CScopeName",
            &TRIGGER_CTOR_HOOK,
        ),
        Point::keep(TRIGGER_CTOR_AFTER, "48 8b 4c 24 20 48 89 74 24 20", "CScopeTrigger parser continues"),
        Point::observe(
            TRIGGER_DTOR,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b d9 8b fa 48 8b 49 68",
            "CScopeTrigger destructor clears interned CScopeName pointer",
            2,
            Some(before_trigger_dtor),
            None,
        ),
    ]
}

/// Number of `CScopeName` entries stored in each fixed-address heap slab
/// (`128 * 0x218 = 68,608` B).
const SLAB_SLOTS: usize = 128;

#[derive(Clone)]
#[repr(C, align(8))]
struct ScopeNameEntry([u8; SCOPE_NAME_SIZE]);

#[derive(Clone, PartialEq, Eq, Hash)]
struct ScopeKey {
    token_id: u32,
    text: Box<[u8]>,
    quoted: u8,
    tail: [u8; 16],
}

impl ScopeKey {
    /// Extracts the canonical key and zeroes any uninitialized tail bytes
    /// after the NUL terminator in `buf`'s `char[512]` text field and the
    /// 3-byte padding after `CToken::is_quoted` (`+0x204`).
    fn from_and_normalize(buf: &mut [u8; SCOPE_NAME_SIZE]) -> Self {
        let token_id = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let text_field = &mut buf[TOKEN_TEXT_OFFSET..TOKEN_TEXT_OFFSET + TOKEN_TEXT_CAP];
        let nul = text_field.iter().position(|&b| b == 0).unwrap_or(TOKEN_TEXT_CAP - 1);
        text_field[nul..].fill(0);
        let text = text_field[..nul].to_vec().into_boxed_slice();
        let quoted = buf[TOKEN_QUOTED_OFFSET];
        buf[TOKEN_QUOTED_OFFSET + 1..RESOLVED_TAIL_OFFSET].fill(0);
        let mut tail = [0u8; 16];
        tail.copy_from_slice(&buf[RESOLVED_TAIL_OFFSET..SCOPE_NAME_SIZE]);
        Self { token_id, text, quoted, tail }
    }
}

/// Append-only intern pool backed by fixed-address boxed slabs so pointers
/// returned to game code stay valid for the lifetime of the process.
struct ScopePool {
    map: HashMap<ScopeKey, usize>,
    /// Owned fixed-address slabs (never reallocated in place).
    slabs: Vec<Box<[ScopeNameEntry]>>,
    /// Sorted `(start, end)` address ranges of allocated slabs for fast
    /// `is_interned` membership tests during destruction.
    ranges: Vec<(usize, usize)>,
    next_slot: usize,
}

impl ScopePool {
    fn new() -> Self {
        Self { map: HashMap::new(), slabs: Vec::new(), ranges: Vec::new(), next_slot: SLAB_SLOTS }
    }

    fn intern(&mut self, mut raw: [u8; SCOPE_NAME_SIZE]) -> usize {
        let key = ScopeKey::from_and_normalize(&mut raw);
        if let Some(&ptr) = self.map.get(&key) {
            return ptr;
        }
        if self.next_slot >= SLAB_SLOTS {
            let slab = vec![ScopeNameEntry([0u8; SCOPE_NAME_SIZE]); SLAB_SLOTS].into_boxed_slice();
            let start = slab.as_ptr() as usize;
            let end = start + SLAB_SLOTS * SCOPE_NAME_SIZE;
            let pos = self.ranges.partition_point(|&(s, _)| s < start);
            self.ranges.insert(pos, (start, end));
            self.slabs.push(slab);
            self.next_slot = 0;
        }
        let slab = self.slabs.last_mut().expect("slab allocated above");
        let slot = &mut slab[self.next_slot];
        self.next_slot += 1;
        slot.0 = raw;
        let ptr = slot.0.as_ptr() as usize;
        self.map.insert(key, ptr);
        ptr
    }

    fn contains(&self, ptr: usize) -> bool {
        if ptr == 0 {
            return false;
        }
        let idx = self.ranges.partition_point(|&(start, _)| start <= ptr);
        idx > 0 && ptr < self.ranges[idx - 1].1
    }
}

static POOL: LazyLock<Mutex<ScopePool>> = LazyLock::new(|| Mutex::new(ScopePool::new()));

unsafe fn intern_scope_name(token_ptr: usize) -> usize {
    let mut tmp = [0u8; SCOPE_NAME_SIZE];
    SCOPE_NAME_CTOR_FN.get()(tmp.as_mut_ptr(), token_ptr);
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    pool.intern(tmp)
}

unsafe fn release_effect_scope_name(effect: usize) {
    let slot = (effect + EFFECT_SCOPE_NAME_OFFSET) as *mut usize;
    let ptr = slot.read();
    if ptr == 0 {
        return;
    }
    let interned = POOL.lock().unwrap_or_else(|e| e.into_inner()).contains(ptr);
    if interned {
        slot.write(0);
    } else {
        let _ = eu4_harmony_core_native::game_heap::delete(&eu4_harmony_core_native::hooked_memory(), ptr, SCOPE_NAME_SIZE);
    }
}

fn before_trigger_dtor(call: &mut Call) {
    let trigger = call.arg(0);
    if trigger == 0 {
        return;
    }
    unsafe {
        let slot = (trigger + TRIGGER_SCOPE_NAME_OFFSET) as *mut usize;
        let ptr = slot.read();
        if ptr != 0 && POOL.lock().unwrap_or_else(|e| e.into_inner()).contains(ptr) {
            slot.write(0);
        }
    }
}

mid_hook! {
    /// Replaces `0xdd2cb5..0xdd2cd4` in `CScopeEffect::ctor`: interns `CScopeName`
    /// from `rbx` (`CToken*`), stores it in `[rdi + 0x38]`, and resumes at `0xdd2cd4`.
    EFFECT_CTOR_HOOK(ctx) -> Next = EFFECT_CTOR_AFTER => {
        let ptr = unsafe { intern_scope_name(ctx.rbx) };
        ctx.rax = ptr;
        unsafe { *((ctx.rdi + EFFECT_SCOPE_NAME_OFFSET) as *mut usize) = ptr };
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `0xdd2d09..0xdd2d17` in `CScopeEffect::dtor`: skips `operator delete`
    /// when `[rdi + 0x38]` belongs to the intern pool, and resumes at `0xdd2d17`.
    EFFECT_DTOR_HOOK(ctx) -> Next = EFFECT_DTOR_AFTER => {
        unsafe { release_effect_scope_name(ctx.rdi) };
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `0xb8a976..0xb8a997` in `0xb89f60`: interns `CScopeName` from
    /// `[rsp + 0x70]`, stores it in `[rsi + 0x68]`, and resumes at `0xb8a997`.
    TRIGGER_CTOR_HOOK(ctx) -> Next = TRIGGER_CTOR_AFTER => {
        let ptr = unsafe { intern_scope_name(ctx.stack_addr(0x70)) };
        ctx.rax = ptr;
        unsafe { *((ctx.rsi + TRIGGER_SCOPE_NAME_OFFSET) as *mut usize) = ptr };
        Exit::Next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_raw(token_id: u32, text: &[u8], quoted: u8, garbage_after_nul: u8, tail: [u8; 16]) -> [u8; SCOPE_NAME_SIZE] {
        let mut buf = [garbage_after_nul; SCOPE_NAME_SIZE];
        buf[0..4].copy_from_slice(&token_id.to_ne_bytes());
        buf[TOKEN_TEXT_OFFSET..TOKEN_TEXT_OFFSET + text.len()].copy_from_slice(text);
        buf[TOKEN_TEXT_OFFSET + text.len()] = 0;
        buf[TOKEN_QUOTED_OFFSET] = quoted;
        buf[RESOLVED_TAIL_OFFSET..SCOPE_NAME_SIZE].copy_from_slice(&tail);
        buf
    }

    #[test]
    fn identical_resolved_scope_names_share_one_stable_slot() {
        let mut pool = ScopePool::new();
        let a = pool.intern(make_raw(0x2841, b"owner", 1, 0xaa, [1; 16]));
        let b = pool.intern(make_raw(0x2841, b"owner", 1, 0x55, [1; 16]));
        let unquoted = pool.intern(make_raw(0x2841, b"owner", 0, 0xaa, [1; 16]));
        assert_eq!(a, b);
        assert_ne!(a, unquoted);
        assert!(pool.contains(a));
        assert!(!pool.contains(0));
        assert!(!pool.contains(a - 8));
        // Exclusive upper bound of the slab must not be treated as interned.
        let slab_end = a + SLAB_SLOTS * SCOPE_NAME_SIZE;
        assert!(!pool.contains(slab_end));

        // Normalized slot must preserve is_quoted (+0x204) and zero text tail + padding.
        let stored = unsafe { std::slice::from_raw_parts(a as *const u8, SCOPE_NAME_SIZE) };
        assert_eq!(&stored[TOKEN_TEXT_OFFSET..TOKEN_TEXT_OFFSET + 6], b"owner\0");
        assert!(stored[TOKEN_TEXT_OFFSET + 6..TOKEN_QUOTED_OFFSET].iter().all(|&x| x == 0));
        assert_eq!(stored[TOKEN_QUOTED_OFFSET], 1);
        assert!(stored[TOKEN_QUOTED_OFFSET + 1..RESOLVED_TAIL_OFFSET].iter().all(|&x| x == 0));
    }

    #[test]
    fn different_resolved_tail_or_text_gets_distinct_slot_across_slabs() {
        let mut pool = ScopePool::new();
        let mut ptrs = Vec::new();
        for i in 0u32..(SLAB_SLOTS as u32 + 25) {
            let mut tail = [0u8; 16];
            tail[0..4].copy_from_slice(&i.to_ne_bytes());
            let name = format!("PROV_{i}");
            let ptr = pool.intern(make_raw(0x0c, name.as_bytes(), 0, 0xcc, tail));
            ptrs.push(ptr);
        }
        // Same text and token_id, different resolved tail -> distinct entry.
        let diff_tail = pool.intern(make_raw(0x0c, b"PROV_0", 0, 0x00, [0xff; 16]));
        assert_ne!(diff_tail, ptrs[0]);
        assert!(pool.contains(diff_tail));
        assert_eq!(pool.slabs.len(), 2);
        for &p in &ptrs {
            assert!(pool.contains(p));
        }
        for &(start, end) in &pool.ranges {
            assert!(pool.contains(start));
            assert!(pool.contains(end - 1));
            assert!(!pool.contains(end));
        }
    }
}
