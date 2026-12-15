//! Store `CTriggerSwitchEffect` (`0x69edf0`, `vtable 0x1ca1288`) case tokens
//! in a compact byte arena instead of `std::vector<CToken>` (`0x208` B each).
//!
//! Each `trigger_switch = { on_trigger = <trigger> <case_1> = { ... } ... }`
//! effect stores its case keys as full 520-byte `CToken` objects (4-byte token
//! ID + 512-byte fixed `char[512]` text buffer), consuming ~55 MB of permanent
//! heap memory across ~4,000 switch effects even though each case key is
//! typically 8-20 bytes.
//!
//! The `CToken` vector at `this + 0x40..0x58` is touched only by four methods
//! of `vtable 0x1ca1288`:
//! - `0x69edf0` (`Read`, `+0x20`): appends each case token and child effect.
//! - `0x69ef60` (`Execute`, `+0x78`): feeds each token to `trigger->ReadToken`
//!   (`+0x38`), calls `trigger->PostLoad` (`+0x68`), evaluates `+0x30`, and
//!   executes the first matching child effect (`+0x78`).
//! - `0x69f020` (`Tooltip`, `+0x58`): feeds each token to `trigger->ReadToken`
//!   (`+0x38`), evaluates `+0x30`, and formats the first matching child effect.
//! - `0x69ed20` (`dtor`, `+0x00`): destroys the trigger, child effects, and
//!   case vector.
//!
//! Leaving `this + 0x40..0x58` empty and packing `(token_id, trimmed_cstr,
//! is_quoted)` into a per-effect compact buffer reduces memory from ~55 MB to
//! ~2 MB while reconstructing an identical 520-byte stack `CToken` on every
//! evaluation.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use super::{TOKEN_QUOTED_OFFSET, TOKEN_TEXT_CAP, TOKEN_TEXT_OFFSET};

/// Size of `CToken` in bytes (4-byte token ID + `char[512]` + `u8 is_quoted` + 3 B pad).
const TOKEN_SIZE: usize = 0x208;

/// Offsets inside `CTriggerSwitchEffect` (`0x70` B).
const TRIGGER_PTR_OFFSET: usize = 0x38;
const EFFECTS_BEGIN_OFFSET: usize = 0x58;
const EFFECTS_END_OFFSET: usize = 0x60;

/// Inside `CTriggerSwitchEffect::Read` (`0x69edf0`): replaces the 141-byte
/// `std::vector<CToken>::push_back` sequence.
const READ_PUSH_CASE: usize = 0x69ee12;
const READ_AFTER_PUSH: usize = 0x69ee9f;

/// `CTriggerSwitchEffect::Execute` (`vtable + 0x78`).
const EXECUTE: usize = 0x69ef60;

/// Inside `CTriggerSwitchEffect::Tooltip` (`0x69f020`): replaces the case
/// matching loop while keeping native tooltip string formatting intact.
const TOOLTIP_MATCH_LOOP: usize = 0x69f069;
const TOOLTIP_MATCH_HIT: usize = 0x69f0c7;
const TOOLTIP_MATCH_MISS: usize = 0x69f1b9;

/// `CTriggerSwitchEffect::dtor` (`vtable + 0x00`).
const DTOR: usize = 0x69ed20;

type ExecuteFn = unsafe extern "C" fn(usize, usize, u32);
static ORIGINAL_EXECUTE: Function<ExecuteFn> = Function::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("trigger-switch", "memory", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(
            READ_PUSH_CASE,
            "48 8b 51 48 48 3b 51 50 74 76 48 8d 47 30 b9 04 00 00 00",
            "trigger_switch stores case token compactly",
            &READ_PUSH_HOOK,
        ),
        Point::keep(READ_AFTER_PUSH, "48 8b 4b 38 48 8b 01 48 8d 57 30 ff 50 38", "trigger_switch continues reading child effect"),
        Point::replace(
            EXECUTE,
            "48 89 5c 24 10 48 89 74 24 18 57 41 56 41 57 48 83 ec 20",
            "trigger_switch executes from compact case tokens",
            execute_switch as ExecuteFn,
            &ORIGINAL_EXECUTE,
        ),
        Point::mid_hook(
            TOOLTIP_MATCH_LOOP,
            "48 8b 71 48 48 2b 71 40 48 c1 fe 03 48 b8 c1 0f fc c0 0f fc",
            "trigger_switch tooltip matches from compact case tokens",
            &TOOLTIP_MATCH_HOOK,
        ),
        Point::keep(TOOLTIP_MATCH_HIT, "48 8b 45 58 4a 8b 1c f0 48 8b 03 48 8b 70 58", "trigger_switch formats matching child tooltip"),
        Point::keep(TOOLTIP_MATCH_MISS, "49 8b cf e8 9f 64 9f ff 48 8b c7", "trigger_switch finishes empty tooltip"),
        Point::observe(
            DTOR,
            "40 57 48 83 ec 20 48 89 5c 24 30 48 8d 05 56 25 60 01",
            "trigger_switch destructor frees compact case storage",
            2,
            Some(before_dtor),
            None,
        ),
    ]
}

/// Compact representation of all case tokens belonging to one
/// `CTriggerSwitchEffect` instance.
#[derive(Default)]
struct CompactCases {
    token_ids: Vec<u32>,
    /// `CToken::is_quoted` (`+0x204`) for each case.
    quoted: Vec<u8>,
    /// Start byte offset of each case's text in `text_bytes`; length is
    /// `token_ids.len() + 1` (initialized with `[0]` on first push).
    offsets: Vec<u32>,
    text_bytes: Vec<u8>,
}

impl CompactCases {
    fn push_raw(&mut self, token: &[u8; TOKEN_SIZE]) {
        if self.offsets.is_empty() {
            self.offsets.push(0);
        }
        let token_id = u32::from_ne_bytes([token[0], token[1], token[2], token[3]]);
        let text = &token[TOKEN_TEXT_OFFSET..TOKEN_TEXT_OFFSET + TOKEN_TEXT_CAP];
        let len = text.iter().position(|&b| b == 0).unwrap_or(TOKEN_TEXT_CAP - 1);
        self.token_ids.push(token_id);
        self.quoted.push(token[TOKEN_QUOTED_OFFSET]);
        self.text_bytes.extend_from_slice(&text[..len]);
        self.offsets.push(self.text_bytes.len() as u32);
    }

    fn len(&self) -> usize {
        self.token_ids.len()
    }

    fn unpack_into(&self, idx: usize, out: &mut [u8; TOKEN_SIZE]) {
        out.fill(0);
        out[0..4].copy_from_slice(&self.token_ids[idx].to_ne_bytes());
        let start = self.offsets[idx] as usize;
        let end = self.offsets[idx + 1] as usize;
        let slice = &self.text_bytes[start..end];
        let copy_len = slice.len().min(TOKEN_TEXT_CAP - 1);
        out[TOKEN_TEXT_OFFSET..TOKEN_TEXT_OFFSET + copy_len].copy_from_slice(&slice[..copy_len]);
        out[TOKEN_QUOTED_OFFSET] = self.quoted[idx];
    }
}

static CASES: LazyLock<RwLock<HashMap<usize, CompactCases>>> = LazyLock::new(|| RwLock::new(HashMap::new()));

unsafe fn push_case(effect: usize, token_ptr: usize) {
    let raw = std::slice::from_raw_parts(token_ptr as *const u8, TOKEN_SIZE);
    let mut token = [0u8; TOKEN_SIZE];
    token.copy_from_slice(raw);
    let mut map = CASES.write().unwrap_or_else(|e| e.into_inner());
    map.entry(effect).or_default().push_raw(&token);
}

fn before_dtor(call: &mut Call) {
    let effect = call.arg(0);
    if effect != 0 {
        let mut map = CASES.write().unwrap_or_else(|e| e.into_inner());
        map.remove(&effect);
    }
}

/// Evaluates `trigger_switch` cases in order and returns the index of the first
/// matching case, or `-1` if none match. When `post_load` is true, invokes
/// `trigger->vtable+0x68()` after `ReadToken` (`+0x38`), matching `0x69ef60`.
unsafe fn find_matching_case(effect: usize, scope: usize, post_load: bool) -> isize {
    let trigger = ((effect + TRIGGER_PTR_OFFSET) as *const usize).read();
    if trigger == 0 {
        return -1;
    }
    let vtable = (trigger as *const usize).read();
    let read_token: unsafe extern "C" fn(usize, *const u8) = std::mem::transmute(((vtable + 0x38) as *const usize).read());
    let post_load_fn: unsafe extern "C" fn(usize) = std::mem::transmute(((vtable + 0x68) as *const usize).read());
    let evaluate: unsafe extern "C" fn(usize, usize) -> u8 = std::mem::transmute(((vtable + 0x30) as *const usize).read());

    let effects_begin = ((effect + EFFECTS_BEGIN_OFFSET) as *const usize).read();
    let effects_end = ((effect + EFFECTS_END_OFFSET) as *const usize).read();
    if effects_begin == 0 || effects_end <= effects_begin {
        return -1;
    }
    let effects_len = (effects_end - effects_begin) / std::mem::size_of::<usize>();

    let count = {
        let map = CASES.read().unwrap_or_else(|e| e.into_inner());
        match map.get(&effect) {
            Some(cases) => cases.len().min(effects_len),
            None => return -1,
        }
    };
    let mut stack_token = [0u8; TOKEN_SIZE];
    for i in 0..count {
        {
            let map = CASES.read().unwrap_or_else(|e| e.into_inner());
            let Some(cases) = map.get(&effect) else {
                return -1;
            };
            if i >= cases.len() {
                return -1;
            }
            cases.unpack_into(i, &mut stack_token);
        }
        read_token(trigger, stack_token.as_ptr());
        if post_load {
            post_load_fn(trigger);
        }
        if evaluate(trigger, scope) != 0 {
            return i as isize;
        }
    }
    -1
}

#[called_by_game]
unsafe extern "C" fn execute_switch(effect: usize, scope: usize, flags: u32) {
    let idx = find_matching_case(effect, scope, true);
    if idx < 0 {
        return;
    }
    let effects_begin = ((effect + EFFECTS_BEGIN_OFFSET) as *const usize).read();
    let child = ((effects_begin + (idx as usize) * 8) as *const usize).read();
    if child == 0 {
        return;
    }
    let child_vtable = (child as *const usize).read();
    let child_exec: unsafe extern "C" fn(usize, usize, u32) = std::mem::transmute(((child_vtable + 0x78) as *const usize).read());
    child_exec(child, scope, flags);
}

mid_hook! {
    /// Replaces `0x69ee12..0x69ee9f` in `CTriggerSwitchEffect::Read`: pushes the
    /// case token at `rdi + 0x30` into the compact arena and resumes at `0x69ee9f`.
    READ_PUSH_HOOK(ctx) -> Next = READ_AFTER_PUSH => {
        unsafe { push_case(ctx.rbx, ctx.rdi + 0x30) };
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `0x69f069..0x69f0c7` in `CTriggerSwitchEffect::Tooltip`: mirrors
    /// `0x69f083` (`mov r15, [rsp+0xf0]` before jumping to hit/miss), passes `rbp`
    /// (`this`) and `r12` (`scope`), stores the first matching case index in `r14`,
    /// and branches to `0x69f0c7` or `0x69f1b9`.
    TOOLTIP_MATCH_HOOK(ctx) -> Hit = TOOLTIP_MATCH_HIT, Miss = TOOLTIP_MATCH_MISS => {
        ctx.r15 = unsafe { *(ctx.stack_addr(0xf0) as *const usize) };
        let idx = unsafe { find_matching_case(ctx.rbp, ctx.r12, false) };
        ctx.r14 = idx as usize;
        if idx < 0 {
            Exit::Miss
        } else {
            Exit::Hit
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_token(id: u32, text: &[u8], quoted: u8, dirt: u8) -> [u8; TOKEN_SIZE] {
        let mut t = [dirt; TOKEN_SIZE];
        t[0..4].copy_from_slice(&id.to_ne_bytes());
        t[TOKEN_TEXT_OFFSET..TOKEN_TEXT_OFFSET + text.len()].copy_from_slice(text);
        t[TOKEN_TEXT_OFFSET + text.len()] = 0;
        t[TOKEN_QUOTED_OFFSET] = quoted;
        t
    }

    #[test]
    fn compact_cases_roundtrip_multiple_tokens_quoted_flag_and_empty_text() {
        let mut cases = CompactCases::default();
        cases.push_raw(&make_token(0x1234, b"farmlands", 1, 0xaa));
        cases.push_raw(&make_token(0x5678, b"", 0, 0xbb));
        cases.push_raw(&make_token(0x9abc, b"grain", 1, 0xcc));
        assert_eq!(cases.len(), 3);

        let mut out = [0xffu8; TOKEN_SIZE];
        cases.unpack_into(0, &mut out);
        assert_eq!(u32::from_ne_bytes([out[0], out[1], out[2], out[3]]), 0x1234);
        assert_eq!(&out[4..14], b"farmlands\0");
        assert!(out[14..TOKEN_QUOTED_OFFSET].iter().all(|&b| b == 0));
        assert_eq!(out[TOKEN_QUOTED_OFFSET], 1);
        assert!(out[TOKEN_QUOTED_OFFSET + 1..].iter().all(|&b| b == 0));

        cases.unpack_into(1, &mut out);
        assert_eq!(u32::from_ne_bytes([out[0], out[1], out[2], out[3]]), 0x5678);
        assert!(out[4..].iter().all(|&b| b == 0));

        cases.unpack_into(2, &mut out);
        assert_eq!(u32::from_ne_bytes([out[0], out[1], out[2], out[3]]), 0x9abc);
        assert_eq!(&out[4..10], b"grain\0");
        assert!(out[10..TOKEN_QUOTED_OFFSET].iter().all(|&b| b == 0));
        assert_eq!(out[TOKEN_QUOTED_OFFSET], 1);
        assert!(out[TOKEN_QUOTED_OFFSET + 1..].iter().all(|&b| b == 0));
    }

    #[test]
    fn compact_cases_truncates_unterminated_512_byte_text_and_preserves_quoted() {
        let mut raw = [b'x'; TOKEN_SIZE];
        raw[0..4].copy_from_slice(&42u32.to_ne_bytes());
        raw[TOKEN_QUOTED_OFFSET] = 1;
        let mut cases = CompactCases::default();
        cases.push_raw(&raw);

        let mut out = [0u8; TOKEN_SIZE];
        cases.unpack_into(0, &mut out);
        assert_eq!(u32::from_ne_bytes([out[0], out[1], out[2], out[3]]), 42);
        assert_eq!(out[TOKEN_QUOTED_OFFSET - 1], 0);
        assert!(out[TOKEN_TEXT_OFFSET..TOKEN_QUOTED_OFFSET - 1].iter().all(|&b| b == b'x'));
        assert_eq!(out[TOKEN_QUOTED_OFFSET], 1);
        assert!(out[TOKEN_QUOTED_OFFSET + 1..].iter().all(|&b| b == 0));
    }
}
