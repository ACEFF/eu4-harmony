//! Bitmap fonts with code points above 0xFF. The game's `.fnt` loader parses
//! each `char` line and drops any id above 0xFF; a jump at that check stores
//! those glyphs in the glyph table instead, so that a mod's font that carries
//! Chinese still draws it when the framework cannot give the font system
//! glyphs (`fill`), which otherwise replace them
//! (ADR game-text-in-system-fonts).
//!
//! In the `.fnt` parser (`0x1595570`, called by `0x15953c0`), a `char` line's
//! fields are parsed into: id `edi`, x `r14d`, y `r15d`, width `r12d`, height
//! `esi`, x offset `r13d`, y offset `[rbp+0x1148]`, advance `[rsp+0x40]`; the
//! font is at `[rbp+0x1130]`, its own table at font + 0x120. Then `cmp edi, 0xff; ja`
//! skips large ids. What happens to the glyphs as the font loads and goes is
//! `fonts`'s.
//!
//! A font's page is a texture like any other (docs/game/interface/font-textures.md).
//! The game's texture loader (0x16c2980) silently skips a file of 16 MiB or
//! more (`cmp r14d, 0x1000000` at 0x16c2cb7), leaving the texture empty. A
//! font with every Chinese character needs a large page: the Chinese language
//! mod's map font page is a 49 MB DXT5 file, so every name on the map drew
//! with a texture of size 0 and vanished, with or without the framework. The
//! limit is raised to 256 MiB.
use super::glyphs::{self, Glyph};
use eu4_harmony_core_native::{mid_hook, points::Point};
use std::sync::atomic::{AtomicU64, Ordering};

const ID_CHECK: usize = 0x1595c86;
/// Continues with an id of 0xFF or less, as the game does.
const SMALL_ID: usize = 0x1595c92;
/// Where the game goes after storing a glyph: back to the next line.
const STORED: usize = 0x1595cfa;
/// The game's path for an id it rejects.
const BAD_ID: usize = 0x1595f01;
const TEXTURE_FILE_LIMIT: usize = 0x16c2cb7;

static LOADED: AtomicU64 = AtomicU64::new(0);
static DUPLICATES: AtomicU64 = AtomicU64::new(0);

/// Stores one parsed glyph with an id above 0xFF.
#[expect(clippy::too_many_arguments, reason = "mirrors the nine parsed .fnt char fields")]
fn store(font: usize, id: u32, x: i32, y: i32, width: i32, height: i32, x_offset: i32, y_offset: i32, advance: i32) {
    let glyph = Glyph {
        x: x as u16,
        y: y as u16,
        width: width as u16,
        height: height as u16,
        x_offset: x_offset as i16,
        y_offset: y_offset as i16,
        advance: advance as i16,
        kerned: 0,
        page: 0,
    };
    let counter = if glyphs::insert(font, id, glyph) { &LOADED } else { &DUPLICATES };
    counter.fetch_add(1, Ordering::Relaxed);
}

mid_hook! {
    /// Replaces `cmp edi, 0xff; ja BAD_ID`: an id above 0xFF goes to the glyph
    /// table with the fields the loader has parsed (x `r14d`, y `r15d`, width
    /// `r12d`, height `esi`, x offset `r13d`, y offset the game frame's
    /// `[rbp+0x1148]`, advance the game's `[rsp+0x40]`; the font at
    /// `[rbp+0x1130]`). Restores `r15` to the font pointer before resuming at
    /// `STORED`, matching `0x1595ceb` / `0x15960f5` so subsequent `kerning` or
    /// `common` lines in the `.fnt` file do not dereference the glyph's `y`.
    ID_CHECK_HOOK(ctx) -> Small = SMALL_ID, Done = STORED, Bad = BAD_ID => {
        let id = ctx.edi();
        if id <= 0xff {
            Exit::Small
        } else if id > 0x10_ffff {
            Exit::Bad
        } else {
            let font = unsafe { *(ctx.frame_addr(0x1130) as *const usize) };
            let y_offset = unsafe { *(ctx.frame_addr(0x1148) as *const i32) };
            let advance = unsafe { *(ctx.stack_addr(0x40) as *const i32) };
            store(font, id, ctx.r14d() as i32, ctx.r15d() as i32, ctx.r12d() as i32, ctx.esi() as i32, ctx.r13d() as i32, y_offset, advance);
            ctx.r15 = font;
            Exit::Done
        }
    }
}

/// How many glyphs above 0xFF the fonts brought, for the report.
pub fn loaded() -> (u64, u64) {
    (LOADED.load(Ordering::Relaxed), DUPLICATES.load(Ordering::Relaxed))
}

/// Records above-0xFF glyph counts loaded through the fast `.fnt` parser so
/// the startup summary stays consistent with the native loader hook.
pub fn record_loaded(loaded: u64, duplicates: u64) {
    if loaded != 0 {
        LOADED.fetch_add(loaded, Ordering::Relaxed);
    }
    if duplicates != 0 {
        DUPLICATES.fetch_add(duplicates, Ordering::Relaxed);
    }
}

pub fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(ID_CHECK, "81 ff ff 00 00 00 0f 87 6f 02 00 00", "font char id check", &ID_CHECK_HOOK),
        // The parsing the jump relies on: which register holds which field.
        Point::keep(
            0x1595bb0usize,
            "48 63 f8 48 8d 8d e0 01 00 00 e8 e1 51 17 00 48 8d 8d 24 06 00 00 e8 0d 34 4b 00 44 8b f0 48 8d 8d e0 01 00 00 e8 c6 51 17 00 \
             48 8d 8d 24 06 00 00 e8 f2 33 4b 00 44 8b f8 48 8d 8d e0 01 00 00 e8 ab 51 17 00 48 8d 8d 24 06 00 00 e8 d7 33 4b 00 44 8b e0 \
             48 8d 8d e0 01 00 00 e8 90 51 17 00 48 8d 8d 24 06 00 00 e8 bc 33 4b 00 8b f0 83 ff 20 41 0f 44 f5 48 8d 8d e0 01 00 00 e8 6f \
             51 17 00 48 8d 8d 24 06 00 00 e8 9b 33 4b 00 44 8b e8 48 8d 8d e0 01 00 00 e8 54 51 17 00 48 8d 8d 24 06 00 00 e8 80 33 4b 00 \
             89 85 48 11 00 00 48 8d 8d e0 01 00 00 e8 36 51 17 00 48 8d 8d 24 06 00 00 e8 62 33 4b 00 89 44 24 40 48 8d 8d e0 01 00 00 \
             e8 1a 51 17 00",
            "font char line parsing",
        ),
        Point::keep(SMALL_ID, "83 ff 0a 0f 84 66 02 00 00", "font char id newline check"),
        Point::keep(0x1595cebusize, "4c 8b bd 30 11 00 00", "font pointer restore after char line"),
        Point::keep(STORED, "4c 8b 74 24 38 45 33 ed e9 00 fb ff ff", "font char line done"),
        Point::keep(BAD_ID, "e8 3a be 17 00", "font char id rejected"),
        Point::write(TEXTURE_FILE_LIMIT, "41 81 fe 00 00 00 01", "texture file size limit", "41 81 fe 00 00 00 10"),
    ]
}
