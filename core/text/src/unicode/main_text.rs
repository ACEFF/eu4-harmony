//! The game's main text drawing, function 0x15988e0 (font, `std::string*`,
//! …): most text boxes go through it. It runs twice over the text.
//!
//! The layout pass walks the text byte by byte (index `edi`, text at
//! `[rbp-8]`, length `[rsp+0x78]`), copying each byte into a 256-byte word
//! buffer (index `esi`, base `r11`), and looks the byte up in the font's own
//! table. A glyph with no height ends the word; a word that does not fit
//! moves to a new line. The result, with the line breaks it chose, goes to a
//! static buffer at 0x242bf90.
//!
//! The drawing pass walks that buffer (index `r15d`, base `r9`, length
//! `[rsp+0x40]`) and emits six vertices per glyph.
//!
//! Three jumps make both passes read characters: each looks the glyph up by
//! character and moves the index over the character's whole sequence, and
//! the layout pass ends a word after a non-ASCII character that a line may
//! break after (`breaks`), as it does after a space.
use super::{breaks, text_loops};
use eu4_harmony_core_native::points::Point;

const LAYOUT_GLYPH: usize = 0x1599728;
const LAYOUT_GLYPH_DONE: usize = 0x1599734;
const LAYOUT_WORD_END: usize = 0x15997a9;
/// The path after a space: the word ends.
const LAYOUT_SPACE: usize = 0x15997b4;
/// The path after a visible glyph: the word goes on unless the line is full.
const LAYOUT_VISIBLE: usize = 0x15998c7;
const DRAW_GLYPH: usize = 0x159a796;
const DRAW_GLYPH_DONE: usize = 0x159a7ac;

mid_hook! {
    /// Replaces `movzx eax, byte [r9]; mov rcx, [r14+rax*8+0x120]`: the text is
    /// at the game's `[rbp-8]`, its length at the game's `[rsp+0x78]`, the index
    /// in `edi`, the 256-byte word buffer at `r11` with its index in `esi`. Both
    /// indexes move over the character's other bytes; the glyph goes to `rcx`.
    LAYOUT_HOOK(ctx) -> Done = LAYOUT_GLYPH_DONE => {
        let text = unsafe { *(ctx.frame_addr(-8) as *const *const u8) };
        let end = unsafe { *(ctx.stack_addr(0x78) as *const u32) };
        let mut char_len = 0usize;
        let glyph = unsafe {
            text_loops::layout_char_in(ctx.r14, text, ctx.edi(), end, ctx.r11 as *mut u8, ctx.esi(), 0x100, &raw mut char_len)
        };
        ctx.rcx = glyph as usize;
        let delta = (char_len as u32).wrapping_sub(1);
        ctx.set_edi(ctx.edi().wrapping_add(delta));
        ctx.set_esi(ctx.esi().wrapping_add(delta));
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `cmp word [rcx+6], 0; jne LAYOUT_VISIBLE`: the word also ends
    /// after a character a line may break after, which ends at `edi + 1`.
    WORD_END_HOOK(ctx) -> Space = LAYOUT_SPACE, Visible = LAYOUT_VISIBLE => {
        if unsafe { *((ctx.rcx + 6) as *const u16) } == 0 {
            return Exit::Space;
        }
        let text = unsafe { *(ctx.frame_addr(-8) as *const *const u8) };
        let len = unsafe { *(ctx.stack_addr(0x78) as *const u32) };
        if unsafe { breaks::after_at(text, len, ctx.edi().wrapping_add(1)) } {
            Exit::Space
        } else {
            Exit::Visible
        }
    }
}

mid_hook! {
    /// Replaces `movzx r8d, byte [rcx+r9]; movss xmm3, [r14+0x968];
    /// mov rdx, [r14+r8*8+0x120]`: the laid-out text is at `r9`, its length at
    /// the game's `[rsp+0x40]`, the index in `rcx` and `r15d`, which moves over
    /// the character's other bytes.
    DRAW_HOOK(ctx) -> Done = DRAW_GLYPH_DONE => {
        let text = ctx.r9 as *const u8;
        let end = unsafe { *(ctx.stack_addr(0x40) as *const u32) };
        let mut char_len = 0usize;
        let glyph = unsafe { text_loops::glyph_in(ctx.r14, text, ctx.ecx(), end, &raw mut char_len) };
        ctx.rdx = glyph as usize;
        ctx.set_r15d(ctx.r15d().wrapping_add((char_len as u32).wrapping_sub(1)));
        ctx.set_r8d(u32::from(unsafe { *(ctx.rcx.wrapping_add(ctx.r9) as *const u8) }));
        ctx.set_xmm_f32(3, unsafe { *((ctx.r14 + eu4_harmony_core_native::objects::text::font::SCALE) as *const f32) });
        Exit::Done
    }
}

pub fn points() -> Vec<Point> {
    vec![
        // Where the layout pass keeps its text, length and indexes.
        Point::keep(
            0x15989c4usize,
            "4c 89 65 f8 49 83 7c 24 18 10 72 08 49 8b 3c 24 48 89 7d f8 b8 00 7d 00 00 44 3b f8 44 0f 4d f8 4c 89 7c 24",
            "text layout source and length",
        ),
        Point::keep(0x159959cusize, "4c 8b 44 24 78 45 85 c0", "text layout length"),
        Point::keep(
            0x15995b0usize,
            "4c 63 cf 48 8b 55 f8 4c 03 ca 48 63 ce 41 0f b6 01 4c 8d 1d 08 a7 e9 00 42 88 04 19 ff c6",
            "text layout copies a byte to the word",
        ),
        Point::keep(0x1599a3dusize, "ff c7 3b 7c 24 78 4c 8b 44 24 78 0f 8c 62 fb ff ff", "text layout next byte"),
        Point::mid_hook(LAYOUT_GLYPH, "41 0f b6 01 49 8b 8c c6 20 01 00 00", "text layout glyph", &LAYOUT_HOOK),
        Point::keep(LAYOUT_GLYPH_DONE, "48 89 4d 00 48 85 c9 0f 84 3b 02 00 00", "text layout glyph found"),
        Point::mid_hook(LAYOUT_WORD_END, "66 83 79 06 00 0f 85 13 01 00 00", "text layout word end", &WORD_END_HOOK),
        Point::keep(LAYOUT_SPACE, "8d 04 1b", "text layout after a space"),
        Point::keep(LAYOUT_VISIBLE, "80 3d c2 26 e9 00 00", "text layout after a glyph"),
        // Where the drawing pass keeps its length and index.
        Point::keep(0x159a200usize, "48 ff c0 41 80 3c 01 00 75 f6 48 89 44 24 40 44 8b fb", "text drawing length"),
        Point::keep(0x159a230usize, "49 63 cf 80 bd a0 23 00 00 00 0f 84 56 05 00 00", "text drawing index"),
        Point::keep(0x159b085usize, "4c 8d 0d 04 0f e9 00 48 8b 44 24 40 41 ff c7 44 3b f8 0f 8c 93 f1 ff ff", "text drawing next byte"),
        Point::mid_hook(DRAW_GLYPH, "46 0f b6 04 09 f3 41 0f 10 9e 68 09 00 00 4b 8b 94 c6 20 01 00 00", "text drawing glyph", &DRAW_HOOK)
            .uses(&[eu4_harmony_core_native::objects::text::font::SCALE, eu4_harmony_core_native::objects::text::font::OWN_GLYPHS]),
        Point::keep(DRAW_GLYPH_DONE, "48 89 55 38", "text drawing glyph found"),
    ]
}
