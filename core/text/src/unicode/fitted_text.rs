//! Text fitted into a box: a font's methods at 0x159ec30 (font vtable +0x70)
//! and 0x159f510 (+0x80) measure text against a width and a height and cut
//! what does not fit, ending it with "..."; the second can also break it into
//! lines. Both walk the text (`std::string*`) a byte at a time, look the byte
//! up in the font's own table, and cut at the offset of a byte they visited.
//!
//! Here each lookup takes the whole character at the offset, so it measures
//! right, and the loop's step moves past the character's other bytes. The
//! offset stays on the character's first byte in between, so every cut falls
//! between characters.
//!
//! - 0x159ec30: index `edi` (and `rdx` at the lookup), text `rbx`, table
//!   `r14`; the glyph goes to `r15`; the step at 0x159f1db.
//! - 0x159f510: index `ebx` (`esi`, and `rdx` at the lookup), text `rdi`,
//!   table `r8`; the glyph goes to `r12`; the step at 0x159fde5.
//!
//! When 0x159f510 breaks text into lines (the country history window, for
//! one), it breaks at the last space, skipping it, or, with no space on the
//! line, at the character that overflowed, so Latin names in Chinese text
//! were split. It keeps the last space's offset in `r15d` and `r14d` and the
//! width after it in `xmm8` (0x159f85b). A place where a line may break after
//! a non-ASCII character (`breaks`) now counts as such a place too, and a line
//! broken there skips nothing (0x159fba1).
use super::glyphs::Glyph;
use super::{breaks, text_loops};
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::objects::BitmapFont;
use eu4_harmony_core_native::points::Point;
use std::cell::Cell;

const FIT_GLYPH: usize = 0x159ef51;
const FIT_FOUND: usize = 0x159ef59;
const FIT_STEP: usize = 0x159f1db;
const FIT_NEXT: usize = 0x159f1e3;
const WRAP_GLYPH: usize = 0x159f88a;
const WRAP_FOUND: usize = 0x159f892;
const WRAP_STEP: usize = 0x159fde5;
const WRAP_NEXT: usize = 0x159fdec;
const WRAP_BREAK_TEST: usize = 0x159f85b;
const WRAP_BREAK_TESTED: usize = 0x159f871;
const WRAP_LINE_START: usize = 0x159fba1;
const WRAP_LINE_STARTED: usize = 0x159fbac;

/// What a loop's lookup saw, for its step: between the two the loop's index
/// stays on the character's first byte, where the game's own code cuts and
/// breaks lines, and the step then moves past the rest of it. The step only
/// skips what was looked up at that very place: the loops also step over
/// formatting codes they read themselves, a byte at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct LookedUp {
    text: usize,
    index: usize,
    rest: usize,
}

impl LookedUp {
    /// The bytes a step at `index` of `text` skips besides its own.
    fn rest_at(self, text: usize, index: usize) -> usize {
        if self.text == text && self.index == index {
            self.rest
        } else {
            0
        }
    }
}

thread_local! {
    static LOOKED_UP: Cell<LookedUp> = const { Cell::new(LookedUp { text: 0, index: 0, rest: 0 }) };
}

/// The glyph for the character at `text[index]`, from the font whose own
/// table is at `table`.
fn glyph(table: usize, text: *const u8, index: usize, growing: bool) -> *const Glyph {
    let font = table - BitmapFont::OWN_GLYPHS;
    let (glyph, len) = unsafe {
        if growing {
            text_loops::glyph_at_growing(font, text.add(index))
        } else {
            text_loops::glyph_at(font, text.add(index))
        }
    };
    LOOKED_UP.set(LookedUp { text: text as usize, index, rest: len - 1 });
    glyph
}

/// How many bytes the step at `index` of `string` (a `std::string*`) skips
/// besides its own.
fn rest(string: *const u8, index: u32) -> u32 {
    let text = unsafe { game_string::text(string) }.as_ptr() as usize;
    LOOKED_UP.replace(LookedUp::default()).rest_at(text, index as usize) as u32
}

mid_hook! {
    /// Replaces `movzx eax, byte [rdx+rax]; mov r15, [r14+rax*8]`.
    /// `0x1550e90` calls `0x159ec30` immediately before `0x1596660`, so
    /// growing inline on overflow avoids under-measuring CJK truncation width
    /// with `?` fallbacks before baking the button texture.
    FIT_GLYPH_HOOK(ctx) -> Found = FIT_FOUND => {
        ctx.r15 = glyph(ctx.r14, ctx.rax as *const u8, ctx.rdx, true) as usize;
        Exit::Found
    }
}

mid_hook! {
    /// Replaces `inc edi; mov edx, edi; mov r10d, [rbx+0x10]`.
    FIT_STEP_HOOK(ctx) -> Next = FIT_NEXT => {
        let next = ctx.edi().wrapping_add(rest(ctx.rbx as *const u8, ctx.edi())).wrapping_add(1);
        ctx.set_edi(next);
        ctx.set_edx(next);
        ctx.set_r10d(unsafe { *((ctx.rbx + 0x10) as *const u32) });
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `movzx eax, byte [rax+rdx]; mov r12, [r8+rax*8]`.
    WRAP_GLYPH_HOOK(ctx) -> Found = WRAP_FOUND => {
        ctx.r12 = glyph(ctx.r8, ctx.rax as *const u8, ctx.rdx, false) as usize;
        Exit::Found
    }
}

mid_hook! {
    /// Replaces `inc ebx; mov esi, ebx; mov ecx, [rdi+0x10]`.
    WRAP_STEP_HOOK(ctx) -> Next = WRAP_NEXT => {
        let next = ctx.ebx().wrapping_add(rest(ctx.rdi as *const u8, ctx.ebx())).wrapping_add(1);
        ctx.set_ebx(next);
        ctx.set_esi(next);
        ctx.set_ecx(unsafe { *((ctx.rdi + 0x10) as *const u32) });
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `cmp byte [rax+rdx], ' '; jne; xorps xmm8, xmm8; mov eax, esi;
    /// cmovne eax, r14d; mov r14d, eax; mov r15d, eax`: the text is at `rax`
    /// (`std::string*` in `rdi`), the character at `esi`. Keeps `rcx` and `rdx`.
    WRAP_BREAK_HOOK(ctx) -> Tested = WRAP_BREAK_TESTED => {
        let is_space = unsafe { *((ctx.rax + ctx.rdx) as *const u8) } == b' ';
        if is_space || unsafe { breaks::after_in(ctx.rdi as *const u8, ctx.esi()) } {
            ctx.xmm[8] = [0; 16];
            ctx.set_r14d(ctx.esi());
        }
        ctx.set_r15d(ctx.r14d());
        Exit::Tested
    }
}

/// Where the next line starts when the text of the `std::string` at `string`
/// breaks at `at`: past a space there, or at the character there.
fn next_line_start(string: *const u8, at: u32) -> u32 {
    at + (unsafe { game_string::text(string) }.get(at as usize) == Some(&b' ')) as u32
}

mid_hook! {
    /// Replaces `lea r12d, [r15+1]; mov [rbp+0x128], r12d`, where a line broken
    /// at offset `r15d` starts the next line past the space there; a line broken
    /// before a character keeps it.
    WRAP_LINE_HOOK(ctx) -> Started = WRAP_LINE_STARTED => {
        let start = next_line_start(ctx.rdi as *const u8, ctx.r15d());
        ctx.set_r12d(start);
        unsafe { *(ctx.frame_addr(0x128) as *mut u32) = start };
        Exit::Started
    }
}

pub fn points() -> Vec<Point> {
    vec![
        // 0x159ec30: the text's data pointer is in rax and the offset in rdx
        // at the lookup; the font's table in r14.
        Point::keep(0x159ef48usize, "f3 41 0f 10 b6 48 08 00 00", "fitted text glyph scale").uses(&[BitmapFont::SCALE_FROM_GLYPHS]),
        Point::mid_hook(FIT_GLYPH, "0f b6 04 02 4d 8b 3c c6", "fitted text glyph", &FIT_GLYPH_HOOK),
        Point::keep(FIT_FOUND, "4d 85 ff", "fitted text glyph found"),
        Point::mid_hook(FIT_STEP, "ff c7 8b d7 44 8b 53 10", "fitted text next byte", &FIT_STEP_HOOK),
        Point::keep(FIT_NEXT, "41 3b fa", "fitted text end test"),
        // 0x159f510: the same with the table in r8.
        Point::keep(0x159f87dusize, "4c 8b 45 b8 f3 41 0f 10 b0 48 08 00 00", "wrapped text glyph scale").uses(&[BitmapFont::SCALE_FROM_GLYPHS]),
        Point::mid_hook(WRAP_GLYPH, "0f b6 04 10 4d 8b 24 c0", "wrapped text glyph", &WRAP_GLYPH_HOOK),
        Point::keep(WRAP_FOUND, "4d 85 e4", "wrapped text glyph found"),
        Point::mid_hook(WRAP_STEP, "ff c3 8b f3 8b 4f 10", "wrapped text next byte", &WRAP_STEP_HOOK),
        Point::keep(WRAP_NEXT, "44 0f b6 8d 48 01 00 00", "wrapped text flags"),
        // Where it remembers the last place a line may break, and where a
        // line broken there starts the next.
        Point::keep(0x159f849usize, "48 8b c7 48 8b 4f 18 48 83 f9 10 72 03 48 8b 07 8b d6", "wrapped text break test source"),
        Point::mid_hook(WRAP_BREAK_TEST, "80 3c 10 20 75 04 45 0f 57 c0 8b c6 41 0f 45 c6 44 8b f0 44 8b f8", "wrapped text break test", &WRAP_BREAK_HOOK),
        Point::keep(WRAP_BREAK_TESTED, "48 8b c7", "wrapped text break tested"),
        Point::keep(0x159fae4usize, "45 8b cf e8 04 50 16 00", "wrapped text line up to the break"),
        Point::mid_hook(WRAP_LINE_START, "45 8d 67 01 44 89 a5 28 01 00 00", "wrapped text next line start", &WRAP_LINE_HOOK),
        Point::keep(WRAP_LINE_STARTED, "45 8b f7", "wrapped text line started"),
    ]
}

#[cfg(test)]
mod tests {
    use super::LookedUp;

    #[test]
    fn a_step_skips_only_what_was_looked_up_there() {
        let seen = LookedUp { text: 0x1000, index: 4, rest: 2 };
        assert_eq!(seen.rest_at(0x1000, 4), 2);
        // A formatting code the loop read itself, or another text.
        assert_eq!(seen.rest_at(0x1000, 5), 0);
        assert_eq!(seen.rest_at(0x2000, 4), 0);
        assert_eq!(LookedUp::default().rest_at(0, 0), 0);
    }
}
