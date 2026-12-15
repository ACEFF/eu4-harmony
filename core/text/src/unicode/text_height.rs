//! The height of wrapped text, for scrollable text boxes: a font's method at
//! 0x159b470 (font vtable +0x58). It walks the text (`std::string*` in `rbx`,
//! index `edi`, length `r10d`, capacity `r11`), looks each byte up at
//! 0x159b687 (glyph to `rcx`), adds its advance to the line width (`xmm7`) and
//! the width since the last space (`xmm6`), and on overflow starts a new line
//! with what came after the last space. At 0x159b73d it notes a space.
//!
//! The lookup takes a whole character and moves the index over it; after a
//! non-ASCII character a line may break after, the width since the last
//! "space" starts over too, so Chinese wraps between characters.
use super::{breaks, text_loops};
use eu4_harmony_core_native::points::Point;

const GLYPH: usize = 0x159b687;
const FOUND: usize = 0x159b696;
const SPACE_TEST: usize = 0x159b73d;
const NEXT_BYTE: usize = 0x159b752;

mid_hook! {
    /// Replaces `movzx eax, byte [rdi+rax]; mov rcx, [r14+rax*8+0x120];
    /// test rcx, rcx`: the text is at `rax`, the index in `edi`, which moves over
    /// the character's other bytes; the glyph goes to `rcx`.
    GLYPH_HOOK(ctx) -> Done = FOUND => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::char_glyph(ctx.r14, (ctx.rax + ctx.rdi) as *const u8, &mut len) } as usize;
        ctx.rcx = glyph;
        ctx.set_edi(ctx.edi().wrapping_add(len as u32).wrapping_sub(1));
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `mov rax, rbx; cmp r11, 0x10; jb +3; mov rax, [rbx];
    /// cmp byte [rdi+rax], 0x20; jne +3; xorps xmm6, xmm6`: a line may also
    /// break after the character ending at `rdi + 1`.
    SPACE_HOOK(ctx) -> Next = NEXT_BYTE => {
        let text = if ctx.r11 < 0x10 { ctx.rbx } else { unsafe { *(ctx.rbx as *const usize) } };
        ctx.rax = text;
        let is_space = unsafe { *((text + ctx.rdi) as *const u8) } == b' ';
        let total = unsafe { *((ctx.rbx + 0x10) as *const u32) };
        if is_space || unsafe { breaks::after_at(text as *const u8, total, ctx.edi().wrapping_add(1)) } {
            ctx.xmm[6] = [0; 16];
        }
        Exit::Next
    }
}

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(0x159b677usize, "4c 8b 5b 18 48 8b c3 49 83 fb 10 72 03 48 8b 03", "text height lookup"),
        Point::mid_hook(GLYPH, "0f b6 04 07 49 8b 8c c6 20 01 00 00 48 85 c9", "text height glyph", &GLYPH_HOOK),
        Point::keep(FOUND, "74 72", "text height null glyph"),
        Point::mid_hook(SPACE_TEST, "48 8b c3 49 83 fb 10 72 03 48 8b 03 80 3c 07 20 75 03 0f 57 f6", "text height space", &SPACE_HOOK),
        Point::keep(NEXT_BYTE, "44 8b 53 10 ff c7 41 3b fa 0f 8c cf fd ff ff", "text height next byte"),
    ]
}
