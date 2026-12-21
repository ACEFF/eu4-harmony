//! Button labels: a font's method at 0x1596660 (font vtable +0x40) renders a
//! button's text into a texture of its own, in two passes.
//!
//! The measuring pass walks the text (a local `std::string`: inline at
//! `rbp-0x38`, or `r12` when its capacity `r15` is 16 or more; index `r14d`,
//! length `[rbp-0x28]`), appends each byte to a word (`std::string` at
//! `rsp+0x78`, whose data pointer the loop keeps in `rbx`), looks the byte up
//! at 0x1597074 (index in `r9`, table in `rcx`, glyph to `r11`) and ends the
//! word at a glyph with no height (0x15970df). The drawing pass walks the laid
//! out text (inline at `rbp-0x60` or `r13`, capacity `r12`, index `r15d`) and
//! looks the byte up at 0x15983ad (table in `rdx`, glyph to `r8` and
//! `[rbp+0x58]`).
//!
//! Both lookups take a whole character and move the index over it; the
//! measuring pass also appends the rest of its bytes to the word, ends the
//! word after a non-ASCII character a line may break after, and on the OS main
//! thread (outside an active D3D9 scene or prepared/L1 draw pass) grows an
//! overflowed system font page immediately before `SetRenderTarget`,
//! `BeginScene`, and UV reads so buttons and tooltips never bake temporary `?`
//! fallbacks into their cached textures.
//!
//! Between the passes the texture is made, as many pixels across and down as
//! the text takes GUI units, and the window shows it stretched by the
//! interface scale. A font whose glyphs have more pixels than GUI units (at
//! an interface scale above 1, `fill`) gets a texture with as many more, so
//! that its glyphs are drawn into it, and it onto the window, a texel to a
//! pixel: drawn into a smaller one, the game's point filter would drop rows
//! and columns of them. Everything else keeps the size in GUI units: the
//! projection, the layout and the size the game keeps for the texture.
use super::{breaks, text_loops};
use eu4_harmony_core_native::objects::BitmapFont;
use eu4_harmony_core_native::points::Point;

const MEASURE_GLYPH: usize = 0x1597074;
const MEASURE_FOUND: usize = 0x1597080;
const WORD_TEST: usize = 0x15970df;
const WORD_END: usize = 0x15970eb;
const NEXT_BYTE: usize = 0x15974cb;
const DRAW_GLYPH: usize = 0x15983ad;
const DRAW_FOUND: usize = 0x15983bc;
/// Whether the texture the button kept is the size wanted; making one.
const TEXTURE_KEPT: usize = 0x15978bf;
const TEXTURE_MAKE: usize = 0x15978fd;
/// u8: the game makes textures a power of two across and down.
const POWERS_OF_TWO: usize = 0x2453ec9;

/// The pixels a texture of `size` GUI units takes for text drawn from glyphs
/// of `scale` GUI units a pixel: as many pixels a GUI unit as the glyphs
/// have, and powers of two when the game makes them so.
fn texture_pixels(scale: f32, size: [i32; 2], powers_of_two: bool) -> [i32; 2] {
    if !(scale > 0.0 && scale < 1.0) {
        return size;
    }
    size.map(|v| {
        // The scale is 1 / density as an f32: the slack keeps 150.00001
        // pixels at 150.
        let pixels = (v as f64 / scale as f64 - 1e-3).ceil().max(1.0) as i32;
        if powers_of_two {
            (pixels as u32).next_power_of_two() as i32
        } else {
            pixels
        }
    })
}

/// Whether the game makes text textures a power of two across and down.
pub fn powers_of_two() -> bool {
    unsafe { *(eu4_harmony_core_native::hooked_memory().at(POWERS_OF_TWO) as *const u8) != 0 }
}

/// The pixels the texture of `font`'s text of `width` × `height` GUI units
/// takes, as width | height << 32.
fn texture_for(font: BitmapFont, width: i32, height: i32) -> u64 {
    let scale = unsafe { font.scale_raw() };
    let [w, h] = texture_pixels(scale, [width, height], powers_of_two());
    w as u32 as u64 | (h as u32 as u64) << 32
}

/// Whether the texture a button kept, `kept` pixels, is the one `font`'s
/// text of `wanted` GUI units takes.
unsafe fn texture_fits(font: BitmapFont, wanted: *const [i32; 2], kept: *const [i32; 2]) -> bool {
    let ([width, height], kept) = unsafe { (*wanted, *kept) };
    let pixels = texture_for(font, width, height);
    kept == [pixels as u32 as i32, (pixels >> 32) as u32 as i32]
}

mid_hook! {
    /// Replaces `mov eax, [rbp-0x68]; cmp [rsp+0x48], eax; jne REMAKE;
    /// mov eax, [rbp-0x64]; cmp [rsp+0x4c], eax; je REUSE`: the size the texture
    /// kept has (the game's `rsp+0x48`) against the pixels the wanted size
    /// (`rbp-0x68`) takes. The font is in `rdi`.
    KEPT_HOOK(ctx) -> Reuse = 0x159791b, Remake = 0x15978d1 => {
        let Some(font) = BitmapFont::from_addr(ctx.rdi) else {
            return Exit::Remake;
        };
        let wanted = ctx.frame_addr(-0x68) as *const [i32; 2];
        let kept = ctx.stack_addr(0x48) as *const [i32; 2];
        if unsafe { texture_fits(font, wanted, kept) } {
            Exit::Reuse
        } else {
            Exit::Remake
        }
    }
}

mid_hook! {
    /// Replaces `mov r9d, 0xb; mov edx, r10d; mov rcx, r12` before the renderer
    /// makes the texture: its width `r10d` and height `r8d` become the pixels
    /// they take. The font is in `rdi`.
    MAKE_HOOK(ctx) -> Make = 0x1597909 => {
        let packed = BitmapFont::from_addr(ctx.rdi)
            .map(|font| texture_for(font, ctx.r10d() as i32, ctx.r8d() as i32))
            .unwrap_or_else(|| ctx.r10d() as u64 | (ctx.r8d() as u64) << 32);
        let w = packed as u32;
        let h = (packed >> 32) as u32;
        ctx.set_r10d(w);
        ctx.set_r8d(h);
        ctx.set_r9d(0xb);
        ctx.set_edx(w);
        ctx.rcx = ctx.r12;
        Exit::Make
    }
}

mid_hook! {
    /// Replaces `movzx eax, byte [r9+rax]; mov r11, [rcx+rax*8]; test r11, r11`,
    /// keeping `rax` (text) and `rcx` (table): the glyph goes to `r11`, the index
    /// `r14d` moves over the character's other bytes and `r9` gets it. Appending
    /// to the word (at the game's `rsp+0x78`) may move its bytes, whose pointer
    /// the loop keeps in `rbx`.
    MEASURE_HOOK(ctx) -> Done = MEASURE_FOUND => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::layout_char_growing(ctx.rdi, (ctx.rax + ctx.r9) as *const u8, ctx.stack_addr(0x78), &mut len) } as usize;
        ctx.r11 = glyph;
        let next = ctx.r14d().wrapping_add(len as u32).wrapping_sub(1);
        ctx.set_r14d(next);
        ctx.set_r9d(next);
        ctx.rbx = unsafe { *(ctx.stack_addr(0x78) as *const usize) };
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `cmp word [r11+6], 0; jne NEXT_BYTE`: the word also ends after a
    /// character a line may break after. The text is inline at the game's
    /// `rbp-0x38`, or at `r12` when its capacity `r15` is 16 or more; its length
    /// is at the game's `rbp-0x28`; the character ends at `r14 + 1`.
    WORD_HOOK(ctx) -> End = WORD_END, Next = NEXT_BYTE => {
        if unsafe { *((ctx.r11 + 6) as *const u16) } == 0 {
            return Exit::End;
        }
        let text = if ctx.r15 >= 0x10 { ctx.r12 } else { ctx.frame_addr(-0x38) } as *const u8;
        let len = unsafe { *(ctx.frame_addr(-0x28) as *const u32) };
        if unsafe { breaks::after_at(text, len, ctx.r14d().wrapping_add(1)) } {
            Exit::End
        } else {
            Exit::Next
        }
    }
}

mid_hook! {
    /// Replaces `movzx eax, byte [rcx+rax]; mov r8, [rdx+rax*8];
    /// mov [rbp+0x58], r8; test r8, r8`, keeping the text in `rax` and the table
    /// in `rdx`: the glyph goes to `r8`, the index `r15d` moves over the
    /// character's other bytes and `rcx` gets it.
    DRAW_HOOK(ctx) -> Done = DRAW_FOUND => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::char_glyph(ctx.rdx - BitmapFont::OWN_GLYPHS, (ctx.rax + ctx.rcx) as *const u8, &mut len) } as usize;
        ctx.r8 = glyph;
        let next = ctx.r15d().wrapping_add(len as u32).wrapping_sub(1);
        ctx.set_r15d(next);
        ctx.set_ecx(next);
        unsafe { *(ctx.frame_addr(0x58) as *mut usize) = glyph };
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

pub fn points() -> Vec<Point> {
    vec![
        // The measuring pass copies each byte into the word, then reloads the
        // word's data pointer into rbx before the lookup.
        Point::keep(0x1596831usize, "48 8d 45 c8 49 83 ff 10 49 0f 43 c4 41 8b de", "button text measuring loop"),
        Point::keep(0x1597059usize, "48 8b 5c 24 78 48 8d 8f 20 01 00 00 48 8d 45 c8 49 83 ff 10 49 0f 43 c4 45 8b ce", "button text measuring lookup"),
        Point::mid_hook(MEASURE_GLYPH, "41 0f b6 04 01 4c 8b 1c c1 4d 85 db", "button text measuring glyph", &MEASURE_HOOK),
        Point::keep(MEASURE_FOUND, "0f 84 e2 01 00 00", "button text null glyph"),
        Point::mid_hook(WORD_TEST, "66 41 83 7b 06 00 0f 85 e0 03 00 00", "button text word end", &WORD_HOOK),
        Point::keep(NEXT_BYTE, "41 ff c6 44 3b 75 d8 0f 8c 59 f3 ff ff", "button text next byte"),
        Point::keep(0x159838ausize, "48 8d 97 20 01 00 00 48 89 55 60 48 8d 45 a0 49 83 fc 10 49 0f 43 c5 41 8b cf", "button text drawing lookup"),
        Point::mid_hook(DRAW_GLYPH, "0f b6 04 01 4c 8b 04 c2 4c 89 45 58 4d 85 c0", "button text drawing glyph", &DRAW_HOOK),
        Point::keep(DRAW_FOUND, "0f 85 96 00 00 00", "button text glyph found"),
        Point::keep(0x1597e45usize, "41 ff c7 45 3b fe 0f 8c 1f ff ff ff", "button text drawing next byte"),
        // The texture: the font in rdi, as its context is read from it.
        Point::keep(0x1597872usize, "48 8b 47 48", "button text font"),
        Point::keep(0x1597890usize, "80 3d 32 c6 eb 00 00", "button text texture powers of two").uses(&[POWERS_OF_TWO]),
        Point::mid_hook(TEXTURE_KEPT, "8b 45 98 39 44 24 48 75 09 8b 45 9c 39 44 24 4c 74 4a", "button text texture kept", &KEPT_HOOK),
        Point::keep(0x15978d1usize, "49 8b ce ff 15 56 9a a3 00", "button text texture released"),
        Point::keep(0x159791busize, "48 8b 57 48", "button text texture reused"),
        Point::mid_hook(TEXTURE_MAKE, "41 b9 0b 00 00 00 41 8b d2 49 8b cc", "button text texture made", &MAKE_HOOK),
        Point::keep(0x1597909usize, "ff d0 48 89 85 b0 21 00 00", "button text texture making"),
    ]
}

#[cfg(test)]
mod tests {
    use super::texture_pixels;

    #[test]
    fn denser_text_gets_a_texture_as_dense() {
        // Glyphs of 1.5 pixels a GUI unit.
        assert_eq!(texture_pixels(1.0 / 1.5, [100, 21], false), [150, 32]);
        assert_eq!(texture_pixels(1.0 / 1.5, [100, 21], true), [256, 32]);
        assert_eq!(texture_pixels(1.0 / 1.25, [64, 18], false), [80, 23]);
        // A font as it was made, or bigger than its pixels: as it was.
        assert_eq!(texture_pixels(1.0, [100, 21], false), [100, 21]);
        assert_eq!(texture_pixels(2.0, [100, 21], false), [100, 21]);
    }
}
