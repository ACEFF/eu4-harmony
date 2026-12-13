//! Text as the game keeps it (GLOSSARY: game text): a character Windows-1252
//! has is its single 1252 byte, as the game always kept it; any other
//! character is its UTF-8 sequence. Formatting codes (`§`, `£`, `¤`) and all
//! European text stay byte for byte what the game's own code expects, while
//! Chinese and every other script fit too.
//!
//! Every part of the module reads game text through here, so the one rule
//! that matters lives in one place: a byte that starts no valid UTF-8
//! sequence is the 1252 character it stands for. Only 1252 bytes that happen
//! to form a UTF-8 sequence (`Ã©` reads as `é`) are misread, which real text
//! hardly contains. Chinese text holds such lone bytes too (`·`, `“`, `…`), so
//! code that hands text to anything expecting UTF-8 converts it first.

/// The 1252 bytes 0x80..=0x9F that are not their own code point, by code point.
const SPECIALS: [(u32, u8); 27] = [
    (0x20ac, 0x80),
    (0x201a, 0x82),
    (0x0192, 0x83),
    (0x201e, 0x84),
    (0x2026, 0x85),
    (0x2020, 0x86),
    (0x2021, 0x87),
    (0x02c6, 0x88),
    (0x2030, 0x89),
    (0x0160, 0x8a),
    (0x2039, 0x8b),
    (0x0152, 0x8c),
    (0x017d, 0x8e),
    (0x2018, 0x91),
    (0x2019, 0x92),
    (0x201c, 0x93),
    (0x201d, 0x94),
    (0x2022, 0x95),
    (0x2013, 0x96),
    (0x2014, 0x97),
    (0x02dc, 0x98),
    (0x2122, 0x99),
    (0x0161, 0x9a),
    (0x203a, 0x9b),
    (0x0153, 0x9c),
    (0x017e, 0x9e),
    (0x0178, 0x9f),
];

/// The UTF-8 sequence starting at `bytes[0]`: (code point, length), or None
/// when the bytes there start no valid one.
fn utf8_at(bytes: &[u8]) -> Option<(u32, usize)> {
    let &lead = bytes.first()?;
    let (len, initial) = match lead {
        0x00..=0x7f => return Some((lead as u32, 1)),
        0xc2..=0xdf => (2, lead as u32 & 0x1f),
        0xe0..=0xef => (3, lead as u32 & 0x0f),
        0xf0..=0xf4 => (4, lead as u32 & 0x07),
        _ => return None,
    };
    let rest = bytes.get(1..len)?;
    let mut scalar = initial;
    for &b in rest {
        if b & 0xc0 != 0x80 {
            return None;
        }
        scalar = scalar << 6 | (b as u32 & 0x3f);
    }
    // Overlong forms, surrogates and values past U+10FFFF are not UTF-8.
    let shortest = match len {
        2 => 0x80,
        3 => 0x800,
        _ => 0x10000,
    };
    (scalar >= shortest && !(0xd800..0xe000).contains(&scalar) && scalar <= 0x10ffff).then_some((scalar, len))
}

/// The character starting at `text[0]` and how many bytes it takes;
/// ('\0', 0) for no text.
pub fn char_at(text: &[u8]) -> (char, usize) {
    match (utf8_at(text), text.first()) {
        (Some((scalar, len)), _) => (char::from_u32(scalar).unwrap_or('\u{fffd}'), len),
        (None, Some(&byte)) => {
            let scalar = SPECIALS.iter().find(|&&(_, b)| b == byte).map_or(byte as u32, |&(c, _)| c);
            (char::from_u32(scalar).unwrap_or('\u{fffd}'), 1)
        }
        (None, None) => ('\0', 0),
    }
}

/// How many bytes the character at `text[at]` takes; 0 at or past the end.
pub fn len_at(text: &[u8], at: usize) -> usize {
    text.get(at..).map_or(0, |rest| char_at(rest).1)
}

/// The characters of `text` and where each lies.
pub fn chars(text: &[u8]) -> impl Iterator<Item = (char, std::ops::Range<usize>)> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let (c, len) = char_at(text.get(at..)?);
        (len > 0).then(|| {
            at += len;
            (c, at - len..at)
        })
    })
}

/// The character that ends at byte `end`, and where it starts, looking back
/// no more than a UTF-8 sequence's length; None at the start or past the end.
/// Unlike [`floor_boundary`] it does not read the text from its start, so a
/// loop can ask at every character.
pub fn char_before(text: &[u8], end: usize) -> Option<(char, usize)> {
    if end == 0 || end > text.len() {
        return None;
    }
    let mut start = end - 1;
    while start > 0 && end - start < 4 && text[start] & 0xc0 == 0x80 {
        start -= 1;
    }
    match char_at(&text[start..end]) {
        (c, len) if start + len == end => Some((c, start)),
        // Continuation bytes on their own: the last is a character itself.
        _ => Some((char_at(&text[end - 1..end]).0, end - 1)),
    }
}

/// The start of the character that byte `at` belongs to, reading `text` from
/// its start; `at` itself when it starts one or lies past the end.
pub fn floor_boundary(text: &[u8], at: usize) -> usize {
    chars(text).map(|(_, r)| r).find(|r| r.end > at).map_or(at, |r| r.start)
}

/// How many bytes the character ending at `at` takes; 0 at the start.
pub fn previous_len(text: &[u8], at: usize) -> usize {
    match at.min(text.len()) {
        0 => 0,
        end => end - floor_boundary(text, end - 1),
    }
}

/// The game's single byte for a code point, if Windows-1252 has it. Code
/// points below 0x100 map to themselves, as the C1 controls come back from
/// bytes 0x81, 0x8D, 0x8F, 0x90 and 0x9D that 1252 leaves undefined.
pub fn single_byte(scalar: u32) -> Option<u8> {
    if scalar < 0x100 {
        return Some(scalar as u8);
    }
    SPECIALS.iter().find(|&&(c, _)| c == scalar).map(|&(_, b)| b)
}

/// `text` as the game keeps it.
pub fn from_str(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        push(&mut out, c);
    }
    out
}

/// Encodes `text` into `out` without allocating; returns the byte count written.
///
/// The game-text encoding of a UTF-8 string is never longer than `text.len()`,
/// so callers must supply `out.len() >= text.len()` (a shorter slice panics).
pub fn from_str_into(text: &str, out: &mut [u8]) -> usize {
    let mut pos = 0;
    for c in text.chars() {
        pos += write_char(c, &mut out[pos..]);
    }
    pos
}

/// Encodes `c` into the start of `out` as its Windows-1252 byte or UTF-8
/// sequence and returns the number of bytes written (1..=4).
#[inline]
pub fn write_char(c: char, out: &mut [u8]) -> usize {
    match single_byte(c as u32) {
        Some(b) => {
            out[0] = b;
            1
        }
        None => c.encode_utf8(out).len(),
    }
}

/// Appends `c` to game text: its Windows-1252 byte when it has one, or its
/// UTF-8.
pub fn push(out: &mut Vec<u8>, c: char) {
    match single_byte(c as u32) {
        Some(b) => out.push(b),
        None => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
    }
}

/// Changes, in place, every byte of `text` that is a character of its own
/// (ASCII or Windows-1252) to what `change` makes of it.
pub fn map_single_bytes(text: &mut [u8], change: impl Fn(u8) -> u8) {
    let mut at = 0;
    while at < text.len() {
        let n = len_at(text, at);
        if n == 1 {
            text[at] = change(text[at]);
        }
        at += n;
    }
}

/// The bytes at `text` up to its NUL, or up to `most` of them.
///
/// # Safety
/// `text` is readable up to its NUL or for `most` bytes.
pub unsafe fn up_to_nul<'a>(text: *const u8, most: usize) -> &'a [u8] {
    let mut len = 0;
    while len < most && *text.add(len) != 0 {
        len += 1;
    }
    std::slice::from_raw_parts(text, len)
}

/// Whether `c` is a Chinese, Japanese or Korean character (ideographs, kana,
/// Hangul, and compatibility / extension blocks).
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2e80..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0x20000..=0x3ffff)
}

/// Strips a leading inverted question mark (`¿`, single byte 0xBF or UTF-8),
/// which older CJK mods put at the start of a surname to request family-first
/// order. Returns the remaining bytes when present.
pub fn strip_family_first_marker(text: &[u8]) -> Option<&[u8]> {
    match char_at(text) {
        ('¿', len) => Some(&text[len..]),
        _ => None,
    }
}

/// Text the game keeps, as UTF-8.
pub fn to_utf8(text: &[u8]) -> String {
    chars(text).map(|(c, _)| c).collect()
}

/// Summary of `§` color codes in a game-text slice, parsed on `game_text`
/// character boundaries so UTF-8 bytes equal to `0xA7` (such as `大` `E5 A4 A7`
/// or `秋` `E7 A7 8B`) are never mistaken for `§`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorState {
    /// Whether the text contains at least one complete `§` color code (`§X` or `§!`).
    pub has_color: bool,
    /// Whether a `§X` color code remains open (not closed by a later `§!`) at
    /// the end of the text.
    pub unclosed: bool,
    /// Byte length of the text excluding any incomplete trailing `§` without a
    /// following code character, so appending `§!` or `\n` cannot have its
    /// first byte consumed as a color code.
    pub complete_len: usize,
}

/// Scans `text` on `game_text` character boundaries and reports whether it
/// contains any `§` color codes, whether one remains unclosed at the end, and
/// the byte length excluding any incomplete trailing `§`.
pub fn color_state(text: &[u8]) -> ColorState {
    let mut has_color = false;
    let mut unclosed = false;
    let mut complete_len = text.len();
    let mut chars = chars(text);
    while let Some((c, range)) = chars.next() {
        if c == '§' {
            if let Some((code, _)) = chars.next() {
                has_color = true;
                unclosed = code != '!';
            } else {
                complete_len = range.start;
            }
        }
    }
    ColorState { has_color, unclosed, complete_len }
}

/// Prepends `full_text` to a tooltip's existing main text without duplicating
/// it, preserving native main and delayed text intact. Plain text without color
/// codes is highlighted with `§Y...§!` when followed by an existing tooltip;
/// text that already contains `§` codes keeps its own colors and closes any
/// unclosed code with `§!` before the newline (or at the end when the existing
/// tooltip is empty, so delayed text cannot inherit an open color). Returns
/// `None` when `full_text` has no visible text or is already present in
/// `existing_main`.
pub fn merge_tooltip(full_text: &[u8], existing_main: &[u8]) -> Option<Vec<u8>> {
    let color = color_state(full_text);
    let body = &full_text[..color.complete_len];
    let plain_full = plain(body);
    let plain_trimmed = plain_full.trim();
    if plain_trimmed.is_empty() {
        return None;
    }
    if existing_main.is_empty() {
        let mut out = Vec::with_capacity(body.len() + if color.unclosed { 2 } else { 0 });
        out.extend_from_slice(body);
        if color.unclosed {
            out.extend_from_slice(b"\xa7!");
        }
        return Some(out);
    }
    let plain_existing = plain(existing_main);
    if plain_existing.contains(plain_trimmed) {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() + existing_main.len() + 6);
    if !color.has_color {
        out.extend_from_slice(b"\xa7Y");
        out.extend_from_slice(body);
        out.extend_from_slice(b"\xa7!\n");
    } else {
        out.extend_from_slice(body);
        if color.unclosed {
            out.extend_from_slice(b"\xa7!");
        }
        out.push(b'\n');
    }
    out.extend_from_slice(existing_main);
    Some(out)
}

/// Text the game keeps, as UTF-8 with its colors left out and its icons
/// written as their names: a color (`§` and one character) is left out, and
/// an icon (`£`, its name, and the character that ends it) becomes its name
/// without an `icon_` in front, since the game's texts use icons as words
/// ("Not enough £icon_manpower£."). An icon's name is what the game reads
/// as one: letters, digits, `_` and `|`. The game's other codes stay as
/// they are: `¤` (money), `$` and `@` with the characters they take
/// (docs/game/interface/unicode-text.md).
pub fn plain(text: &[u8]) -> String {
    let mut out = String::new();
    let mut chars = chars(text).map(|(c, _)| c).peekable();
    while let Some(c) = chars.next() {
        match c {
            '§' => {
                chars.next();
            }
            '£' => {
                let mut name = String::new();
                while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '|')) {
                    name.push(c);
                }
                chars.next();
                out.push_str(name.strip_prefix("icon_").unwrap_or(&name));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_sequences_read_whole() {
        assert_eq!(char_at(b"A"), ('A', 1));
        assert_eq!(char_at("é".as_bytes()), ('é', 2));
        assert_eq!(char_at("中".as_bytes()), ('中', 3));
        assert_eq!(char_at("\u{20bb7}".as_bytes()), ('\u{20bb7}', 4));
        assert_eq!(char_at(b""), ('\0', 0));
    }

    #[test]
    fn other_bytes_are_their_1252_characters() {
        assert_eq!(char_at(b"\xe9t"), ('é', 1));
        assert_eq!(char_at(b"\xa7Y"), ('§', 1));
        assert_eq!(char_at(b"\x93x"), ('\u{201c}', 1));
        assert_eq!(char_at(b"\x85"), ('…', 1));
        // A cut-off sequence, an overlong form and a surrogate.
        assert_eq!(char_at(b"\xe4\xb8"), ('ä', 1));
        assert_eq!(char_at(b"\xc0\xaf"), ('À', 1));
        assert_eq!(char_at(b"\xed\xa0\x80"), ('í', 1));
    }

    #[test]
    fn boundaries_follow_whole_characters() {
        // "a", 中 (3 bytes), Windows-1252 é, then "b".
        let text = b"a\xe4\xb8\xad\xe9b";
        assert_eq!([0, 1, 2, 3, 4, 5, 6, 9].map(|at| floor_boundary(text, at)), [0, 1, 1, 1, 4, 5, 6, 9]);
        assert_eq!([0, 1, 4, 5, 6].map(|at| previous_len(text, at)), [0, 1, 3, 1, 1]);
        assert_eq!([0, 1, 4, 5, 6].map(|at| len_at(text, at)), [1, 3, 1, 1, 0]);
        let ranges: Vec<_> = chars(text).map(|(_, r)| r).collect();
        assert_eq!(ranges, [0..1, 1..4, 4..5, 5..6]);
        assert_eq!([1, 4, 5, 6].map(|end| char_before(text, end)), [Some(('a', 0)), Some(('中', 1)), Some(('é', 4)), Some(('b', 5))]);
        assert_eq!(char_before(text, 0), None);
        assert_eq!(char_before(text, 7), None);
    }

    #[test]
    fn game_text_reads_back_as_utf8() {
        for text in ["§YGröße€ …", "中文£gold£", "plain", "匈雅提·亚诺什“谨慎者”"] {
            assert_eq!(to_utf8(&from_str(text)), text);
        }
    }

    #[test]
    fn plain_text_leaves_colors_out_and_names_icons() {
        // As the Chinese language mod words a missing resource and money.
        assert_eq!(plain(&from_str("没有足够的£icon_manpower£。")), "没有足够的manpower。");
        assert_eq!(plain(&from_str("§R建立需要10¤。§!")), "建立需要10¤。");
        assert_eq!(plain(&from_str("Costs £adm 50 points§")), "Costs adm50 points");
        assert_eq!(plain(&from_str("Île-de-France · 巴黎")), "Île-de-France · 巴黎");
        // The characters the game takes in an icon's name; the codes it
        // does not handle stay.
        assert_eq!(plain(&from_str("£icon_a_b|c9£ @TUR $X")), "a_b|c9 @TUR $X");
    }

    #[test]
    fn european_text_and_codes_are_single_bytes() {
        assert_eq!(from_str("§YGröße€ …"), b"\xa7YGr\xf6\xdfe\x80 \x85");
        assert_eq!(from_str("§Y中文£gold£"), b"\xa7Y\xe4\xb8\xad\xe6\x96\x87\xa3gold\xa3");
    }

    #[test]
    fn strips_single_byte_and_utf8_family_first_markers() {
        assert_eq!(strip_family_first_marker(&from_str("¿朱")), Some("朱".as_bytes()));
        assert_eq!(strip_family_first_marker("¿朱".as_bytes()), Some("朱".as_bytes()));
        assert_eq!(strip_family_first_marker("朱".as_bytes()), None);
        assert_eq!(strip_family_first_marker(b""), None);
        assert!(is_cjk('朱'));
        assert!(is_cjk('の'));
        assert!(is_cjk('한'));
        assert!(!is_cjk('A'));
        assert!(!is_cjk('¿'));
    }

    #[test]
    fn from_str_into_and_write_char_match_from_str() {
        for text in ["", "ASCII", "§YGröße€ …", "中文£gold£", "😀aé中"] {
            let expected = from_str(text);
            let mut buf = vec![0u8; text.len()];
            let n = from_str_into(text, &mut buf);
            assert_eq!(&buf[..n], expected.as_slice(), "text={text:?}");
        }
        let mut ch = [0u8; 4];
        assert_eq!(write_char('A', &mut ch), 1);
        assert_eq!(ch[0], b'A');
        assert_eq!(write_char('€', &mut ch), 1);
        assert_eq!(ch[0], 0x80);
        assert_eq!(write_char('中', &mut ch), 3);
        assert_eq!(&ch[..3], "中".as_bytes());
        assert_eq!(write_char('😀', &mut ch), 4);
        assert_eq!(&ch[..4], "😀".as_bytes());
    }

    #[test]
    fn color_state_ignores_utf8_0xa7_and_tracks_unclosed_colors() {
        assert_eq!(color_state(b""), ColorState { has_color: false, unclosed: false, complete_len: 0 });
        // `大` (`E5 A4 A7`) has `0xA7` as its 3rd byte; `秋` (`E7 A7 8B`) has `0xA7` as its 2nd byte.
        assert!("大".as_bytes().contains(&0xa7));
        assert!("秋".as_bytes().contains(&0xa7));
        let ming = from_str("大明第一军团");
        assert_eq!(color_state(&ming), ColorState { has_color: false, unclosed: false, complete_len: ming.len() });
        let autumn = from_str("秋收佣兵团");
        assert_eq!(color_state(&autumn), ColorState { has_color: false, unclosed: false, complete_len: autumn.len() });

        let green = from_str("§G+10%§!");
        assert_eq!(color_state(&green), ColorState { has_color: true, unclosed: false, complete_len: green.len() });
        let mixed = from_str("士气 §G+10%§!");
        assert_eq!(color_state(&mixed), ColorState { has_color: true, unclosed: false, complete_len: mixed.len() });
        let red = from_str("§R赤字");
        assert_eq!(color_state(&red), ColorState { has_color: true, unclosed: true, complete_len: red.len() });
        let reopened = from_str("§G+10%§! 与 §R-5%");
        assert_eq!(color_state(&reopened), ColorState { has_color: true, unclosed: true, complete_len: reopened.len() });
        let reset = from_str("§!重置");
        assert_eq!(color_state(&reset), ColorState { has_color: true, unclosed: false, complete_len: reset.len() });

        // Consecutive `§`: the first consumes the second as its color code, while
        // an odd trailing `§` (single-byte or UTF-8) is excluded from `complete_len`.
        assert_eq!(color_state(b"\xa7"), ColorState { has_color: false, unclosed: false, complete_len: 0 });
        assert_eq!(color_state("§".as_bytes()), ColorState { has_color: false, unclosed: false, complete_len: 0 });
        assert_eq!(color_state(b"\xa7\xa7"), ColorState { has_color: true, unclosed: true, complete_len: 2 });
        assert_eq!(color_state(b"\xa7\xa7!"), ColorState { has_color: true, unclosed: true, complete_len: 3 });
        assert_eq!(color_state(b"\xa7\xa7\xa7"), ColorState { has_color: true, unclosed: true, complete_len: 2 });
        assert_eq!(color_state(b"abc\xa7"), ColorState { has_color: false, unclosed: false, complete_len: 3 });
        assert_eq!(color_state(b"\xa7Rabc\xa7"), ColorState { has_color: true, unclosed: true, complete_len: 5 });
        assert_eq!(color_state("abc§".as_bytes()), ColorState { has_color: false, unclosed: false, complete_len: 3 });
        // Truncated UTF-8 sequence ending in `0xA7` falls back to 1252 `§` and is trimmed.
        assert_eq!(color_state(b"abc\xe5\xa7"), ColorState { has_color: false, unclosed: false, complete_len: 4 });
    }
}
