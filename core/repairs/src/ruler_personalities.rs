//! Null ruler-personality pointers in `CMonarch`'s personality vector
//! (`+0x80..+0x88`): `CMonarch::AddPersonality` (`0xa4f890`) intentionally
//! pushes `nullptr` ("null/random personality") for unselected random
//! personality slots in the Nation Designer (and when `GetRandomPersonality`
//! `0xa4f9f0` finds no eligible trait). The Nation Designer's own icon,
//! tooltip, and validator (`0x1279d90`, `0x127a550`, `0xa502e0`) check for
//! null entries, but the monarch tooltip builder `0xa4c2f0` (called from the
//! lobby country panel `0x1123b50` when hovering over a custom nation's ruler,
//! and from court/diplomacy views) dereferences them unconditionally: at
//! `0xa4d499` it loads `rsi = [r13]` and immediately reads `[rsi]` at
//! `0xa4d49d`, crashing with an access violation reading `0x0`.
//!
//! Skipping null entries to `0xa4d5d8` advances the personality loop cleanly.
//! In-game court readers (`0xed26c0`, `0xed0400`, `0xecfd20`) and save writing
//! (`0xa4a750`) only run after Nation Designer finalization (`0x4684f0`)
//! resolves random slots; they are documented in docs/game/countries/names.md.
use eu4_harmony_core_native::mid_hook::MidContext;
use eu4_harmony_core_native::points::Point;

/// Monarch tooltip (`0xa4c2f0`): loads `rsi = [r13]`, then dereferences `[rsi]`.
const TOOLTIP_LOAD: usize = 0xa4d499;
/// Monarch tooltip: `call qword ptr [rax + 0x40]` after loading vtable and `rcx`.
const TOOLTIP_NAME_CALL: usize = 0xa4d4a3;
/// Monarch tooltip: loop increment (`add r13, 8; mov rax, [rbp+0x310]; jmp 0xa4d490`).
const TOOLTIP_NEXT: usize = 0xa4d5d8;

/// The repair as the world reset sees it ([`super::REPAIRS`]): it counts
/// nothing.
pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

/// Replaces `0xa4d499..0xa4d4a3` in `0xa4c2f0`:
/// `mov rsi, [r13]; mov rax, [rsi]; mov rcx, rsi`.
///
/// Returns `true` when `*r13` is non-null (populating `rsi`, `rax`, and `rcx`
/// for [`TOOLTIP_NAME_CALL`]), or `false` when `*r13 == 0` so execution skips
/// to [`TOOLTIP_NEXT`] (`0xa4d5d8`), where `rax`, `rcx`, and `rsi` are dead
/// and `r13` advances to the next entry.
unsafe fn guard_tooltip_personality(ctx: &mut MidContext) -> bool {
    let personality = unsafe { *(ctx.r13 as *const usize) };
    if personality == 0 {
        return false;
    }
    ctx.rsi = personality;
    ctx.rax = unsafe { *(personality as *const usize) };
    ctx.rcx = personality;
    true
}

mid_hook! {
    TOOLTIP_GUARD(ctx) -> Present = TOOLTIP_NAME_CALL, Skip = TOOLTIP_NEXT => {
        if unsafe { guard_tooltip_personality(ctx) } {
            Exit::Present
        } else {
            Exit::Skip
        }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(
            0xa4d47busize,
            "4c 8b ab 80 00 00 00 48 8b 83 88 00 00 00 48 89 85 10 03 00 00 4c 3b e8 0f 84 4f 01 00 00",
            "monarch tooltip personality loop header",
        ),
        Point::mid_hook(TOOLTIP_LOAD, "49 8b 75 00 48 8b 06 48 8b ce", "monarch tooltip loads personality pointer", &TOOLTIP_GUARD),
        Point::keep(TOOLTIP_NAME_CALL, "ff 50 40 48 8b d8", "monarch tooltip reads personality name"),
        Point::keep(TOOLTIP_NEXT, "49 83 c5 08 48 8b 85 10 03 00 00 e9 a8 fe ff ff", "monarch tooltip advances personality loop"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_skips_null_personalities_and_forwards_present_ones() {
        let fake_vtable = 0x1234_5678usize;
        let fake_personality = &raw const fake_vtable as usize;
        let entries = [0usize, fake_personality];

        let mut ctx: MidContext = unsafe { std::mem::zeroed() };
        ctx.r13 = entries.as_ptr() as usize;
        assert!(!unsafe { guard_tooltip_personality(&mut ctx) });

        ctx.r13 = unsafe { entries.as_ptr().add(1) } as usize;
        assert!(unsafe { guard_tooltip_personality(&mut ctx) });
        assert_eq!(ctx.rsi, fake_personality);
        assert_eq!(ctx.rcx, fake_personality);
        assert_eq!(ctx.rax, fake_vtable);
    }
}
