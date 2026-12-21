//! The game's text loops and the glyphs they draw. The game walks text a
//! byte at a time in many places, each looking the byte up in the font's own
//! 256-entry table. Every such loop is patched (by the module named below) to
//! take a whole character instead: it looks the character up here and moves
//! its index over all of the character's bytes. A loop that is missed shows
//! as wrong glyphs, split characters or Chinese that never wraps, so a new
//! one goes into this list (docs/game/interface/unicode-text.md has the details).
//!
//! | Loop | Function | Module |
//! |---|---|---|
//! | main text, layout and drawing | 0x15988e0 (font vtable +0x50) | `main_text` |
//! | buttons and instant text boxes | 0x1596660 (+0x40) | `buttons` |
//! | text floating up and fading | 0x159c600 (+0x48) | `floating_text` |
//! | text height, text width | 0x159b470 (+0x58), 0x159b7c0 (+0x60) | `text_height`, `text_width` |
//! | text fitted into a box, with "..." | 0x159ec30 (+0x70), 0x159f510 (+0x80) | `fitted_text` |
//! | map names: measure and wrap, mesh, glyph counts, letter spacing, curve | 0x159e510 (+0x78), 0x159da60, 0xfd7200, 0xfd5b70, 0xfd3850 | `map_names` |
//! | multi-line text widget: line fit, by which 0x1537480 breaks lines | 0x1537210 | `edit_box` |
//! | edit boxes: caret, keys, cuts, forbidden characters | 0x15384d0 and others | `edit_box` |
//! | `.fnt` loading | 0x15953c0 | `font_load` |
//! | save names to ASCII, search folding | 0x1705180, 0x1704d70 | `save_names`, `search` |
//!
//! A glyph comes from, in order: the font's own table for a character
//! Windows-1252 has; the glyph table (`glyphs`) by code point, where fonts
//! of older Chinese language mods also keep `“ ” … —`; a system font (`fill`); the
//! font's own `?`. Null only where the font's own table is and nothing else
//! has the character (control characters), as the loops expect.
use super::fill;
use super::glyphs::{self, Glyph};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::objects::BitmapFont;

fn glyph_with(font: usize, c: char, fill_glyph: impl FnOnce(usize, u32) -> *const Glyph) -> *const Glyph {
    let Some(font_obj) = BitmapFont::from_addr(font) else {
        return std::ptr::null();
    };
    let own = |byte: u8| unsafe { font_obj.own_glyphs().get_raw(byte as usize).unwrap_or(0) as *const Glyph };
    if let Some(byte) = game_text::single_byte(c as u32) {
        let glyph = own(byte);
        if !glyph.is_null() || byte < 0x80 {
            return glyph;
        }
    }
    let found = glyphs::get(font, c as u32);
    if !found.is_null() {
        return found;
    }
    match fill_glyph(font, c as u32) {
        filled if !filled.is_null() => filled,
        _ if game_text::single_byte(c as u32).is_some() => std::ptr::null(),
        _ => own(b'?'),
    }
}

/// The glyph `font` draws for `c`.
pub fn glyph(font: usize, c: char) -> *const Glyph {
    glyph_with(font, c, fill::glyph)
}

/// Whether `bytes` starts with a legacy `¿` surname marker immediately
/// followed by a CJK character (as when a tooltip or diplomacy label reads a
/// `CDynasty` name like `"¿朱"` directly). Spanish inverted question marks
/// (`"¿Seguro?"`) are followed by non-CJK text and keep their glyph.
///
/// Limitation: as a render-time fallback, if a single-line ellipsis box
/// (`0x159ec30`) truncates right between `¿` and the following CJK character,
/// the orphaned `¿` precedes `.` and is no longer hidden; primary name paths
/// (`names.rs`) strip `¿` ahead of rendering.
fn hidden_legacy_marker(bytes: &[u8]) -> bool {
    let Some(rest) = game_text::strip_family_first_marker(bytes) else {
        return false;
    };
    let (next, len) = game_text::char_at(rest);
    len > 0 && game_text::is_cjk(next)
}

unsafe fn glyph_at_with(font: usize, text: *const u8, fill_glyph: impl FnOnce(usize, u32) -> *const Glyph) -> (*const Glyph, usize) {
    let bytes = game_text::up_to_nul(text, 6);
    let (c, len) = game_text::char_at(bytes);
    if c == '¿' && hidden_legacy_marker(bytes) {
        return (std::ptr::null(), len.max(1));
    }
    (glyph_with(font, c, fill_glyph), len.max(1))
}

/// The character starting at `text` (read no further than its NUL) and the
/// glyph `font` draws for it, with the character's length.
///
/// # Safety
/// `text` points at NUL-terminated bytes, or at least six readable ones (up to
/// a two-byte UTF-8 `¿` plus a four-byte following character). Every game text
/// loop caller passes a `std::string` buffer, which is NUL-terminated.
pub unsafe fn glyph_at(font: usize, text: *const u8) -> (*const Glyph, usize) {
    unsafe { glyph_at_with(font, text, fill::glyph) }
}

/// Like [`glyph_at`], but allows main-thread inline font-page growth outside
/// an active scene or prepared draw pass (for fitted button/tooltip layout).
///
/// # Safety
/// Same as [`glyph_at`].
pub unsafe fn glyph_at_growing(font: usize, text: *const u8) -> (*const Glyph, usize) {
    unsafe { glyph_at_with(font, text, fill::glyph_growing) }
}

/// [`glyph_at`] for the loops' stubs; the length goes to `*len`.
///
/// # Safety
/// `text` as for [`glyph_at`]; `len` is writable.
#[called_by_game]
pub unsafe extern "C" fn char_glyph(font: usize, text: *const u8, len: *mut usize) -> *const Glyph {
    let (glyph, n) = unsafe { glyph_at(font, text) };
    unsafe { *len = n };
    glyph
}

/// For loops that know where the text ends: the glyph for the character at
/// `text[index]`, `end` bytes long in all; its length goes to `*len`.
///
/// # Safety
/// `text` has `end` readable bytes; `len` is writable.
#[called_by_game]
pub unsafe extern "C" fn glyph_in(font: usize, text: *const u8, index: u32, end: u32, len: *mut usize) -> *const Glyph {
    let all = unsafe { std::slice::from_raw_parts(text, end as usize) };
    let rest = all.get(index as usize..).unwrap_or_default();
    let (c, n) = game_text::char_at(rest);
    unsafe { *len = n.max(1) };
    if c == '¿' && hidden_legacy_marker(rest) {
        return std::ptr::null();
    }
    glyph(font, c)
}

/// For layout passes that copy each byte into a word (`std::string*`) before
/// looking it up: the glyph for the character at `text`, with the rest of its
/// bytes appended to `word`; the length goes to `*len`.
///
/// # Safety
/// `text` as for [`glyph_at`]; `word` is the game's `std::string`; `len` is
/// writable.
#[called_by_game]
pub unsafe extern "C" fn layout_char(font: usize, text: *const u8, word: usize, len: *mut usize) -> *const Glyph {
    unsafe { layout_char_with(font, text, word, len, fill::glyph) }
}

/// Like [`layout_char`], but allows main-thread synchronous font-page growth
/// on overflow before button/tooltip textures (`0x1596660`) are rendered.
///
/// # Safety
/// Same as [`layout_char`].
pub unsafe fn layout_char_growing(font: usize, text: *const u8, word: usize, len: *mut usize) -> *const Glyph {
    unsafe { layout_char_with(font, text, word, len, fill::glyph_growing) }
}

unsafe fn layout_char_with(font: usize, text: *const u8, word: usize, len: *mut usize, fill_glyph: impl FnOnce(usize, u32) -> *const Glyph) -> *const Glyph {
    unsafe {
        let (glyph, n) = glyph_at_with(font, text, fill_glyph);
        if n > 1 {
            eu4_harmony_core_native::game_string::append(word, std::slice::from_raw_parts(text.add(1), n - 1));
        }
        *len = n;
        glyph
    }
}

/// For layout passes that copy each byte into a fixed word buffer (`word`,
/// `capacity` bytes, the character's first byte already at `word_at - 1`):
/// [`glyph_in`], with the rest of the character's bytes copied in after it
/// while they fit.
///
/// # Safety
/// As for [`glyph_in`]; `word` has `capacity` writable bytes.
#[called_by_game]
pub unsafe extern "C" fn layout_char_in(
    font: usize,
    text: *const u8,
    index: u32,
    end: u32,
    word: *mut u8,
    word_at: u32,
    capacity: u32,
    len: *mut usize,
) -> *const Glyph {
    let glyph = glyph_in(font, text, index, end, len);
    let extra = unsafe { *len } - 1;
    if extra > 0 && word_at as usize + extra <= capacity as usize {
        unsafe { std::ptr::copy_nonoverlapping(text.add(index as usize + 1), word.add(word_at as usize), extra) };
    }
    glyph
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(x: u16) -> Glyph {
        Glyph { x, width: 12, height: 14, advance: 12, ..Default::default() }
    }

    #[test]
    fn a_1252_character_the_own_table_lacks_comes_from_its_code_point() {
        // A font object: 256 own glyph pointers; only `a` and `?`.
        let (a, question) = (record(1), record(9));
        let mut font = vec![0usize; BitmapFont::OWN_GLYPHS / 8 + 256];
        font[BitmapFont::OWN_GLYPHS / 8 + b'a' as usize] = &a as *const Glyph as usize;
        font[BitmapFont::OWN_GLYPHS / 8 + b'?' as usize] = &question as *const Glyph as usize;
        let font = font.as_ptr() as usize;
        // The font keeps … (1252 byte 0x85) at U+2026.
        assert!(glyphs::insert(font, 0x2026, record(2)));
        assert_eq!(unsafe { *glyph(font, 'a') }.x, 1);
        assert_eq!(unsafe { *glyph(font, '…') }.x, 2);
        let text = b"\x85\0";
        assert_eq!(unsafe { *glyph_at(font, text.as_ptr()).0 }.x, 2);
        // A character no font has is `?`; control characters stay null, as
        // the game expects.
        assert_eq!(unsafe { *glyph(font, '中') }.x, 9);
        assert!(glyph(font, '\n').is_null());
        assert!(glyph(font, '\u{201c}').is_null());
        glyphs::forget(font);
    }

    #[test]
    fn a_layout_word_gets_the_whole_character() {
        let a = record(1);
        let mut font = vec![0usize; BitmapFont::OWN_GLYPHS / 8 + 256];
        font[BitmapFont::OWN_GLYPHS / 8 + b'?' as usize] = &a as *const Glyph as usize;
        let font = font.as_ptr() as usize;
        let text = "x中".as_bytes();
        let mut word = [0u8; 4];
        word[0] = text[1];
        let mut len = 0;
        unsafe { layout_char_in(font, text.as_ptr(), 1, text.len() as u32, word.as_mut_ptr(), 1, 4, &mut len) };
        assert_eq!((len, &word[..3]), (3, "中".as_bytes()));
        // A word buffer that is full keeps what it has.
        let mut full = [0u8; 2];
        unsafe { layout_char_in(font, text.as_ptr(), 1, text.len() as u32, full.as_mut_ptr(), 1, 2, &mut len) };
        assert_eq!((len, full), (3, [0, 0]));
    }

    #[test]
    fn hides_legacy_inverted_question_mark_only_before_cjk() {
        let (inv_q, s_glyph) = (record(3), record(4));
        let mut font = vec![0usize; BitmapFont::OWN_GLYPHS / 8 + 256];
        font[BitmapFont::OWN_GLYPHS / 8 + 0xbf] = &inv_q as *const Glyph as usize;
        font[BitmapFont::OWN_GLYPHS / 8 + b'S' as usize] = &s_glyph as *const Glyph as usize;
        let font = font.as_ptr() as usize;

        let mut cjk_marked = game_text::from_str("¿朱");
        cjk_marked.push(0);
        assert_eq!(unsafe { glyph_at(font, cjk_marked.as_ptr()) }, (std::ptr::null(), 1));
        let mut len = 0;
        assert!(unsafe { glyph_in(font, cjk_marked.as_ptr(), 0, (cjk_marked.len() - 1) as u32, &mut len) }.is_null());
        assert_eq!(len, 1);

        // Two-byte UTF-8 `¿` before CJK is also hidden and reports length 2.
        let utf8_marked = "¿朱\0";
        assert_eq!(unsafe { glyph_at(font, utf8_marked.as_ptr()) }, (std::ptr::null(), 2));
        assert!(unsafe { glyph_in(font, utf8_marked.as_ptr(), 0, (utf8_marked.len() - 1) as u32, &mut len) }.is_null());
        assert_eq!(len, 2);

        // Color-coded `"§Y¿朱§!"` hides `¿` at its offset.
        let colored = game_text::from_str("§Y¿朱§!");
        assert!(unsafe { glyph_in(font, colored.as_ptr(), 2, colored.len() as u32, &mut len) }.is_null());
        assert_eq!(len, 1);

        // Lone `¿` at end of string and Spanish `"¿Seguro?"` keep their glyph.
        let lone = [0xbfu8, 0];
        let (g_end, n_end) = unsafe { glyph_at(font, lone.as_ptr()) };
        assert_eq!((unsafe { *g_end }.x, n_end), (3, 1));
        let mut spanish = game_text::from_str("¿Seguro?");
        spanish.push(0);
        let (g, n) = unsafe { glyph_at(font, spanish.as_ptr()) };
        assert_eq!((unsafe { *g }.x, n), (3, 1));
        let g_in = unsafe { glyph_in(font, spanish.as_ptr(), 0, (spanish.len() - 1) as u32, &mut len) };
        assert_eq!((unsafe { *g_in }.x, len), (3, 1));
    }
}
