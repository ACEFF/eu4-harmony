//! Text that floats up and fades, drawn by a font's method at 0x159c600 (font
//! vtable +0x48). A trace never saw single player call it (docs/game/interface/unicode-text.md).
//!
//! The layout pass walks the text (`std::string*` in `rsi`, index `edi`),
//! appends each byte to a word (`std::string` at `rbp+0x128`), looks the byte
//! up at 0x159c833 (glyph to `r12`), and ends the word at a glyph with no
//! height (0x159c8a6), where a word that would overflow the width moves to a
//! new line. The drawing pass walks the result (base `rax` rebuilt from `r8`
//! and `r9`, index `esi`) and looks the byte up at 0x159cec5 (glyph to `r13`).
//!
//! Both lookups take a whole character and move the index over it (the layout
//! pass also appends the rest of its bytes to the word); the word also ends
//! after a non-ASCII character a line may break after.
use super::{breaks, text_loops};
use eu4_harmony_core_native::points::Point;

const LAYOUT_GLYPH: usize = 0x159c833;
const LAYOUT_FOUND: usize = 0x159c842;
const WORD_TEST: usize = 0x159c8a6;
const WORD_END: usize = 0x159c8b3;
const NEXT_BYTE: usize = 0x159c9a1;
const DRAW_GLYPH: usize = 0x159cec5;
const DRAW_FOUND: usize = 0x159ced4;

mid_hook! {
    /// Replaces `movzx eax, byte [rdi+rax]; mov r12, [r15+rax*8+0x120];
    /// test r12, r12`: the text is at `rax`, the index in `edi`, which moves over
    /// the character's other bytes; the word is at the game's `rbp+0x128`; the
    /// glyph goes to `r12`.
    LAYOUT_HOOK(ctx) -> Done = LAYOUT_FOUND => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::layout_char(ctx.r15, (ctx.rax + ctx.rdi) as *const u8, ctx.frame_addr(0x128), &mut len) } as usize;
        ctx.r12 = glyph;
        ctx.set_edi(ctx.edi().wrapping_add(len as u32).wrapping_sub(1));
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `cmp word [r12+6], 0; jne NEXT_BYTE`: the word also ends after a
    /// character a line may break after. The text is the `std::string` at `rsi`;
    /// the character ends at `rdi + 1`.
    WORD_HOOK(ctx) -> End = WORD_END, Next = NEXT_BYTE => {
        if unsafe { *((ctx.r12 + 6) as *const u16) } == 0 || unsafe { breaks::after_in(ctx.rsi as *const u8, ctx.edi().wrapping_add(1)) } {
            Exit::End
        } else {
            Exit::Next
        }
    }
}

mid_hook! {
    /// Replaces `movzx eax, byte [rsi+rax]; mov r13, [r15+rax*8+0x120];
    /// test r13, r13`: the text is at `rax`, the index in `esi`, which moves over
    /// the character's other bytes; the glyph goes to `r13`.
    DRAW_HOOK(ctx) -> Done = DRAW_FOUND => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::char_glyph(ctx.r15, (ctx.rax + ctx.rsi) as *const u8, &mut len) } as usize;
        ctx.r13 = glyph;
        ctx.set_esi(ctx.esi().wrapping_add(len as u32).wrapping_sub(1));
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

pub fn points() -> Vec<Point> {
    vec![
        // The layout pass appends each byte to its word, then tests the byte.
        Point::keep(0x159c6d8usize, "0f b6 1c 07", "floating text reads a byte"),
        Point::mid_hook(LAYOUT_GLYPH, "0f b6 04 07 4d 8b a4 c7 20 01 00 00 4d 85 e4", "floating text layout glyph", &LAYOUT_HOOK),
        Point::keep(LAYOUT_FOUND, "0f 84 f0 00 00 00", "floating text null glyph"),
        Point::mid_hook(WORD_TEST, "66 41 83 7c 24 06 00 0f 85 ee 00 00 00", "floating text word end", &WORD_HOOK),
        Point::keep(WORD_END, "44 8b a5 98 03 00 00", "floating text word ends"),
        Point::keep(NEXT_BYTE, "ff c7 3b 7e 10 0f 8c 24 fd ff ff", "floating text next byte"),
        Point::mid_hook(DRAW_GLYPH, "0f b6 04 06 4d 8b ac c7 20 01 00 00 4d 85 ed", "floating text draw glyph", &DRAW_HOOK),
        Point::keep(DRAW_FOUND, "75 54", "floating text glyph found"),
        Point::keep(0x159cc76usize, "ff c6 3b 74 24 70 0f 8c 31 ff ff ff", "floating text draw next byte"),
    ]
}
