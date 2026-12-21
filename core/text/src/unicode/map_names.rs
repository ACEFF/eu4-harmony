//! Names on the map. A name's mesh is built by the font method at 0x159da60
//! (a layout pass and a drawing pass, both a byte at a time), measured by the
//! font method at 0x159e510 (font vtable +0x78), and placed by 0xfd7200
//! (straight names) or 0xfd5b70 (country names along a curve). Before building,
//! both count the visible glyphs to size the mesh; country names also get
//! spaces between letters until they fill the territory (0xfd6671), and each
//! glyph is then bent along the curve at a position given by its index over
//! the name's length (0xfd3850).
//!
//! The measuring method also wraps a name that is too wide for its space, at
//! spaces only; a Chinese character a line may break after ends a word too.
//!
//! Every one of those loops must take a Chinese character as one character,
//! or the counts disagree with the mesh and the bytes of one character are
//! spread apart: each lookup takes a whole character and moves its index over
//! it, the spacing loop appends whole characters, and the curve's length is
//! counted in characters.
//!
//! A name of one character stands upright. The curve turns each glyph to its
//! direction at the glyph's place along it (`t`, 0 to 1), and a single glyph
//! takes `t` = 1, the curve's end, where the curve may hook back: 明 (Ming)
//! lay upside down. The game's own
//! rule for one- and two-letter names (0xfd3ef5, `ebx` = 1000) blends in
//! another direction instead, but reads it from a vector of doubles as floats
//! (0xfd45d4, 0xfd464b), so whatever it gives is arbitrary.
use super::{breaks, text_loops};
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::objects::BitmapFont;
use eu4_harmony_core_native::points::Point;
use std::sync::atomic::{AtomicU32, Ordering};

/// User-configured multiplier applied to map name mesh scale in `0xfd5b70`
/// (country names and horizontal province names) and `0xfd7200` (rotated
/// province and sea names), stored as IEEE-754 `f32` bits. Kept at `1.0` until
/// `fill.rs` commits a system font page for `tahoma_60`.
static MAP_NAME_SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

/// Sets the map name scale multiplier applied when map name meshes are built.
pub fn set_scale(scale: f32) {
    if scale.is_finite() && scale > 0.0 {
        MAP_NAME_SCALE.store(scale.to_bits(), Ordering::Relaxed);
    }
}

fn characters(text: &[u8]) -> Vec<&[u8]> {
    game_text::chars(text).map(|(_, r)| &text[r]).collect()
}

/// The spacing loop: `dst` gets each character of `src` with `spacer` after
/// every one but the last.
fn space_letters(dst: usize, src: *const u8, spacer: *const u8) {
    unsafe {
        let spacer = game_string::text(spacer);
        let chars = characters(game_string::text(src));
        for (i, c) in chars.iter().enumerate() {
            eu4_harmony_core_native::game_string::append(dst, c);
            if i + 1 < chars.len() && !spacer.is_empty() {
                eu4_harmony_core_native::game_string::append(dst, spacer);
            }
        }
    }
}

/// Writes how many characters the `std::string` at `string` holds to `count`.
fn store_character_count(string: *const u8, count: *mut usize) {
    unsafe { *count = characters(game_string::text(string)).len() }
}

mid_hook! {
    /// Layout pass (0x159da60): `movzx eax, byte [r15+rax]; mov r11,
    /// [r9+rax*8+0x120]; test r11, r11`, index `r14d` (copy in `r15`), the word
    /// at the pass's rsp + 0x28.
    LAYOUT_HOOK(ctx) -> Done = 0x159dc13 => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::layout_char(ctx.r9, (ctx.rax + ctx.r15) as *const u8, ctx.stack_addr(0x28), &mut len) } as usize;
        ctx.r11 = glyph;
        let next = ctx.r14d().wrapping_add(len as u32).wrapping_sub(1);
        ctx.set_r14d(next);
        ctx.set_r15d(next);
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

mid_hook! {
    /// Drawing pass: `movzx eax, byte [r9+rax]; mov rdx, [r15+rax*8];
    /// test rdx, rdx`, index `r11d` (copy in `r9`), font in `r8`.
    DRAW_HOOK(ctx) -> Done = 0x159df9a => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::char_glyph(ctx.r8, (ctx.rax + ctx.r9) as *const u8, &mut len) } as usize;
        ctx.rdx = glyph;
        let next = ctx.r11d().wrapping_add(len as u32).wrapping_sub(1);
        ctx.set_r11d(next);
        ctx.set_r9d(next);
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

mid_hook! {
    /// Measuring (0x159e510): `movzx eax, byte [rax+rdx]; mov r11,
    /// [r13+rax*8+0x120]; movss xmm1, [r13+0x968]; test r11, r11`, index `edi`
    /// (copy in `edx`), font in `r13`.
    MEASURE_HOOK(ctx) -> Done = 0x159e775 => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::char_glyph(ctx.r13, (ctx.rax + ctx.rdx) as *const u8, &mut len) } as usize;
        ctx.r11 = glyph;
        let next = ctx.edi().wrapping_add(len as u32).wrapping_sub(1);
        ctx.set_edi(next);
        ctx.set_edx(next);
        ctx.xmm[1] = [0; 16];
        let scale = BitmapFont::from_addr(ctx.r13).map_or(1.0, |font| unsafe { font.scale_raw() });
        ctx.set_xmm_f32(1, scale);
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

mid_hook! {
    /// Measuring's wrap test (0x159e7d8): `movsx eax, word [r11+6]; ...;
    /// ucomiss xmm0, xmm8; jp/jne`, where a glyph with no height (a space) ends a
    /// word, after which the line may wrap. A non-ASCII character a line may
    /// break after ends one too. The text is the `std::string` at `rbx`; the
    /// character ends at `edi + 1`.
    WRAP_HOOK(ctx) -> WordEnd = 0x159e7f0, InWord = 0x159e841 => {
        let height = unsafe { *((ctx.r11 + 6) as *const i16) };
        ctx.set_eax(height as i32 as u32);
        if height == 0 || unsafe { breaks::after_in(ctx.rbx as *const u8, ctx.edi().wrapping_add(1)) } {
            Exit::WordEnd
        } else {
            Exit::InWord
        }
    }
}

mid_hook! {
    /// Straight names' glyph count: `movzx eax, byte [rcx+rax]; mov rdx,
    /// [r12+rax*8+0x120]; test rdx, rdx`, index `rcx`, font in `r12`.
    STRAIGHT_COUNT_HOOK(ctx) -> Done = 0xfd734d => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::char_glyph(ctx.r12, (ctx.rax + ctx.rcx) as *const u8, &mut len) } as usize;
        ctx.rdx = glyph;
        ctx.rcx = ctx.rcx.wrapping_add(len).wrapping_sub(1);
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

mid_hook! {
    /// Country names' glyph count: `movzx eax, byte [rax+rcx]; mov rdx,
    /// [r14+rax*8]; test rdx, rdx`, index `rcx`, the font's table in `r14`.
    CURVED_COUNT_HOOK(ctx) -> Done = 0xfd6bda => {
        let mut len = 0usize;
        let glyph = unsafe { text_loops::char_glyph(ctx.r14 - BitmapFont::OWN_GLYPHS, (ctx.rax + ctx.rcx) as *const u8, &mut len) } as usize;
        ctx.rdx = glyph;
        ctx.rcx = ctx.rcx.wrapping_add(len).wrapping_sub(1);
        ctx.set_zf(glyph == 0);
        Exit::Done
    }
}

mid_hook! {
    /// Replaces the spacing loop: the spaced text goes to the game frame's
    /// `[rbp+0x30]`, from the unspaced `[rbp+0x90]` and the spacer `[rbp+0x70]`;
    /// `rbx` ends as the loop left it (the last index, `r12`) and `rdi` holds the
    /// spacer's capacity.
    SPACING_HOOK(ctx) -> Done = 0xfd6727 => {
        space_letters(ctx.frame_addr(0x30), ctx.frame_addr(0x90) as *const u8, ctx.frame_addr(0x70) as *const u8);
        ctx.rbx = if (ctx.r12 as isize) > 0 { ctx.r12 } else { 0 };
        ctx.rdi = unsafe { *(ctx.frame_addr(0x88) as *const usize) };
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `mov rcx, [rdi+0x10]; mov [rbp+0x168], rcx`: the curve's length
    /// in characters goes to the game frame's `[rbp+0x168]`; `rcx` keeps the byte
    /// length, which still ends the loop.
    LENGTH_HOOK(ctx) -> Done = 0xfd3ef5 => {
        store_character_count(ctx.rdi as *const u8, ctx.frame_addr(0x168) as *mut usize);
        ctx.rcx = unsafe { *((ctx.rdi + 0x10) as *const usize) };
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `cmp dword [rdi+0x10], 1; jle`: positions along the curve need
    /// two characters or more.
    GUARD_HOOK(ctx) -> Short = 0xfd415f, Long = 0xfd4144 => {
        if unsafe { *(ctx.frame_addr(0x168) as *const isize) } <= 1 {
            Exit::Short
        } else {
            Exit::Long
        }
    }
}

mid_hook! {
    /// Bending: `movzx eax, byte [rcx+rax]; mov [rbp+0x808], al;
    /// movss xmm12, [rdx+0x848]; mov r14, [rdx+rax*8]`, index `rcx` (kept at
    /// `[rbp+0x118]`), the font's table in `rdx`, so 0x848 is the font's scale.
    BEND_HOOK(ctx) -> Done = 0xfd3f57 => {
        let lead = unsafe { *((ctx.rax + ctx.rcx) as *const u8) };
        let mut len = 0usize;
        let font_addr = ctx.rdx - BitmapFont::OWN_GLYPHS;
        let glyph = unsafe { text_loops::char_glyph(font_addr, (ctx.rax + ctx.rcx) as *const u8, &mut len) } as usize;
        ctx.r14 = glyph;
        ctx.set_eax(lead as u32);
        let next = ctx.rcx.wrapping_add(len).wrapping_sub(1);
        ctx.rcx = next;
        unsafe {
            *(ctx.frame_addr(0x118) as *mut usize) = next;
            *(ctx.frame_addr(0x808) as *mut u8) = lead;
        }
        ctx.xmm[12] = [0; 16];
        let scale = BitmapFont::from_addr(font_addr).map_or(1.0, |font| unsafe { font.scale_raw() });
        ctx.set_xmm_f32(12, scale);
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `lea rdx, [rbp]; lea rcx, [rbp+0x320]` after the glyph's
    /// direction, two floats at the game frame's `[rbp]`, is normalized (by
    /// 0x8b3080): a name of one character (`[rbp+0x168]`, see [`LENGTH_HOOK`])
    /// gets (1, 0), so its glyph stands upright.
    UPRIGHT_HOOK(ctx) -> Done = 0xfd468e => {
        if unsafe { *(ctx.frame_addr(0x168) as *const usize) } == 1 {
            unsafe {
                *(ctx.frame_addr(0) as *mut f32) = 1.0;
                *(ctx.frame_addr(4) as *mut f32) = 0.0;
            }
        }
        ctx.rdx = ctx.frame_addr(0);
        ctx.rcx = ctx.frame_addr(0x320);
        Exit::Done
    }
}

mid_hook! {
    /// Scales finalized curved/horizontal map name scale (`xmm12` in `0xfd5b70`)
    /// right after the zero check and discrete bucket quantization, before both
    /// vertical centering (`0xfd6b5a`) and mesh generation (`0xfd6c3f` -> `0x159da60`).
    CURVED_SCALE_HOOK(ctx) -> Done = 0xfd6a72 => {
        let scale = f32::from_bits(MAP_NAME_SCALE.load(Ordering::Relaxed));
        ctx.set_xmm_f32(12, ctx.xmm_f32(12) * scale);
        let val = unsafe { *((ctx.r12 + 0x30) as *const usize) };
        ctx.rax = val;
        unsafe { *(ctx.rdi as *mut usize) = val };
        Exit::Done
    }
}

mid_hook! {
    /// Scales rotated province/sea map name scale (`xmm2` from `[rax+0x6b0]` in
    /// `0xfd7200`) before passing it as `param_7` to `0x159da60`.
    STRAIGHT_SCALE_HOOK(ctx) -> Done = 0xfd745f => {
        let scale = f32::from_bits(MAP_NAME_SCALE.load(Ordering::Relaxed));
        let raw = unsafe { *((ctx.rax + 0x6b0) as *const f32) };
        ctx.xmm[2] = [0; 16];
        ctx.set_xmm_f32(2, raw * scale);
        Exit::Done
    }
}

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(0x159db79usize, "45 0f b6 04 07", "map text copies a byte"),
        Point::mid_hook(0x159dc03usize, "41 0f b6 04 07 4d 8b 9c c1 20 01 00 00 4d 85 db", "map text layout glyph", &LAYOUT_HOOK),
        Point::keep(0x159dc13usize, "0f 84 c9 01 00 00", "map text null glyph"),
        Point::keep(0x159deadusize, "41 ff c6 44 3b 73 10 0f 8c 9b fc ff ff", "map text layout next byte"),
        Point::mid_hook(0x159df8eusize, "41 0f b6 04 01 49 8b 14 c7 48 85 d2", "map text draw glyph", &DRAW_HOOK),
        Point::keep(0x159df9ausize, "75 73", "map text glyph found"),
        Point::keep(0x159e489usize, "41 ff c3 45 3b dc 0f 8c db fa ff ff", "map text draw next byte"),
        Point::keep(0x159e61dusize, "8b d7", "wrapped text measuring copies the index"),
        Point::mid_hook(
            0x159e75dusize,
            "0f b6 04 10 4d 8b 9c c5 20 01 00 00 f3 41 0f 10 8d 68 09 00 00 4d 85 db",
            "wrapped text measuring glyph",
            &MEASURE_HOOK,
        )
        .uses(&[BitmapFont::OWN_GLYPHS, BitmapFont::SCALE]),
        Point::keep(0x159e775usize, "0f 84 19 01 00 00", "wrapped text measuring null glyph"),
        Point::mid_hook(
            0x159e7d8usize,
            "41 0f bf 43 06 66 0f 6e c0 0f 5b c0 f3 0f 59 c1 41 0f 2e c0 7a 53 75 51",
            "wrapped text measuring word end",
            &WRAP_HOOK,
        ),
        Point::keep(0x159e7f0usize, "66 0f 6e 85 78 10 00 00", "wrapped text measuring wraps at a word end"),
        Point::keep(0x159e841usize, "48 8b 85 90 10 00 00", "wrapped text measuring inside a word"),
        // The index ends the loop as the hooks left it: the next character.
        Point::keep(0x159e8f1usize, "ff c7 44 8b 4b 10 41 3b f9", "wrapped text measuring next byte"),
        Point::mid_hook(0xfd733eusize, "0f b6 04 01 49 8b 94 c4 20 01 00 00 48 85 d2", "straight map name glyph count", &STRAIGHT_COUNT_HOOK),
        Point::keep(0xfd734dusize, "74 09", "straight map name count skip"),
        Point::keep(0xfd7358usize, "48 ff c1 49 3b c8 7c d0", "straight map name count next byte"),
        Point::mid_hook(0xfd7457usize, "f3 0f 10 90 b0 06 00 00", "straight map name scale", &STRAIGHT_SCALE_HOOK),
        Point::keep(0xfd745fusize, "4c 8d 4d 50", "straight map name scale next"),
        Point::mid_hook(0xfd6a6ausize, "49 8b 44 24 30 48 89 07", "curved map name scale", &CURVED_SCALE_HOOK),
        Point::keep(0xfd6a72usize, "f3 44 0f 10 55 5c", "curved map name scale next"),
        Point::mid_hook(0xfd6bcfusize, "0f b6 04 08 49 8b 14 c6 48 85 d2", "country name glyph count", &CURVED_COUNT_HOOK),
        Point::keep(0xfd6bdausize, "74 0a", "country name count skip"),
        Point::keep(0xfd6be6usize, "48 ff c1 49 3b c8 7c d2", "country name count next byte"),
        Point::keep(
            0xfd664fusize,
            "48 8b bd 88 00 00 00 c6 45 01 00 4c 89 7d 30 4c 89 7d 40 48 c7 45 48 0f 00 00 00 c6 45 30 00 49 8b df",
            "country name spacing setup",
        ),
        Point::mid_hook(0xfd6671usize, "4d 85 e4 7e 6e", "country name letter spacing", &SPACING_HOOK),
        Point::keep(0xfd6727usize, "48 8b 85 40 02 00 00", "country name spacing done"),
        Point::mid_hook(0xfd3eeausize, "48 8b 4f 10 48 89 8d 68 01 00 00", "map name curve length", &LENGTH_HOOK),
        Point::keep(0xfd3ef5usize, "8d 41 fe", "map name curve short names"),
        Point::mid_hook(0xfd3f40usize, "0f b6 04 01 88 85 08 08 00 00 f3 44 0f 10 a2 48 08 00 00 4c 8b 34 c2", "map name curve glyph", &BEND_HOOK)
            .uses(&[BitmapFont::SCALE_FROM_GLYPHS]),
        Point::keep(0xfd3f57usize, "4d 85 f6 0f 84 64 14 00 00", "map name curve glyph found"),
        Point::mid_hook(0xfd413eusize, "83 7f 10 01 7e 1b", "map name curve position guard", &GUARD_HOOK),
        Point::keep(0xfd4144usize, "66 0f 6e f6 0f 5b f6 48 8b 85 68 01 00 00", "map name curve position"),
        Point::keep(0xfd415fusize, "f2 0f 10 85 30 01 00 00", "map name curve after position"),
        Point::keep(0xfd467eusize, "e8 fd e9 8d ff", "map name curve normalizes the glyph direction"),
        Point::mid_hook(0xfd4683usize, "48 8d 55 00 48 8d 8d 20 03 00 00", "map name curve upright single character", &UPRIGHT_HOOK),
        Point::keep(0xfd468eusize, "e8 bd 5b 0f ff", "map name curve glyph normal"),
        Point::keep(0xfd53a9usize, "48 8b 8d 18 01 00 00", "map name curve reloads its index"),
        Point::keep(0xfd53c4usize, "ff c6 89 b5 e8 07 00 00 48 ff c1 48 89 8d 18 01 00 00", "map name curve next glyph"),
    ]
}

#[cfg(test)]
mod tests {
    use super::characters;

    #[test]
    fn characters_keep_utf8_sequences_and_single_bytes_whole() {
        let text = "明 \u{20bb7}".as_bytes().iter().copied().chain([0xe9]).collect::<Vec<u8>>();
        let chars: Vec<&[u8]> = characters(&text);
        assert_eq!(chars.len(), 4);
        assert_eq!(chars[0], "明".as_bytes());
        assert_eq!(chars[2].len(), 4);
        assert_eq!(chars[3], [0xe9]);
    }
}
