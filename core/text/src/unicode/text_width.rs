//! The width of text, for edit boxes and text widgets: a font's method at
//! 0x159b7c0 (font vtable +0x60), (font, text, byte length, formatting),
//! returning the widest line. It walks the text (base `rbp`, index `rbx`, with
//! `edi` kept equal) and looks each byte up at 0x159b91a: the byte to `edx`,
//! the font's table to `rcx`, the glyph to `r11`.
//!
//! The lookup takes a whole character and moves both indexes over it, leaving
//! the lead byte in `edx` for the kerning call and the newline test after it.
use super::text_loops;
use eu4_harmony_core_native::objects::BitmapFont;
use eu4_harmony_core_native::points::Point;

const GLYPH: usize = 0x159b91a;
const FOUND: usize = 0x159b92c;

mid_hook! {
    /// Replaces `movzx edx, byte [rbx+rbp]; lea rcx, [r15+0x120];
    /// mov r11, [rcx+rdx*8]; test r11, r11`: the text is at the game's `rbp`, the
    /// index in `rbx` and `edi`, which move over the character's other bytes;
    /// the glyph goes to `r11` and the character's first byte to `edx`.
    GLYPH_HOOK(ctx) -> Done = FOUND => {
        let lead = unsafe { *((ctx.rbp + ctx.rbx) as *const u8) };
        let mut len = 0usize;
        let glyph = unsafe { text_loops::char_glyph(ctx.r15, (ctx.rbp + ctx.rbx) as *const u8, &mut len) } as usize;
        ctx.r11 = glyph;
        ctx.set_edx(lead as u32);
        ctx.rbx = ctx.rbx.wrapping_add(len).wrapping_sub(1);
        ctx.set_edi(ctx.edi().wrapping_add(len as u32).wrapping_sub(1));
        ctx.rcx = BitmapFont::from_addr(ctx.r15).map_or(0, |font| font.own_glyphs().addr());
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

pub fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(GLYPH, "0f b6 14 2b 49 8d 8f 20 01 00 00 4c 8b 1c d1 4d 85 db", "text width glyph", &GLYPH_HOOK).uses(&[BitmapFont::OWN_GLYPHS]),
        Point::keep(FOUND, "74 51", "text width null glyph"),
        Point::keep(0x159b999usize, "ff c7 48 ff c3", "text width next byte"),
    ]
}
