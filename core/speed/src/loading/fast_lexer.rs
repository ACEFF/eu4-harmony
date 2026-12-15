//! Fast single-pass ASCII text lexer for `CMemoryStream`-backed script and save
//! streams (`0x170e700`, docs/game/program/saves.md).
//!
//! Vanilla `0x170e700` reads every byte through two virtual calls on
//! `CMemoryStream` (`vtable+0x08` `GetChar` and `vtable+0x58` `IsNotEof`),
//! calls CRT `isspace` (`0x1a5b23c`) per character, executes `Tell` + `Seek` +
//! `Read` + `Seek` for every quoted string (`0x170df00`), calls `0x6e4880`
//! across a hook boundary for every non-numeric word, and then `text::unicode`
//! rescans the resulting buffer for non-ASCII or legacy-escape bytes.
//!
//! For contiguous single-segment `CMemoryStream` inputs (which cover every
//! unzipped save buffer and buffered text save from `save_input`), this module
//! scans pure-ASCII tokens directly from the stream's backing slice in one
//! pass, updates the exact stream state (`line`, `last_char`, `putback`, `at`),
//! and queries `token_lookup::lookup_ascii_slice` inline. Any non-ASCII byte,
//! legacy escape (`0x10..=0x13`), quoted backslash escape, stream start
//! (`at == 0` for UTF-8 BOM probing), EOF, or multi-segment buffer falls back
//! cleanly to `text::unicode::ingest`'s normal path and native `0x170e700`.
use crate::loading::token_lookup;
use eu4_harmony_core_native::objects::stream::{
    AT as STREAM_AT, BUFFER as STREAM_BUFFER, CAPACITY as STREAM_CAPACITY, FULL as STREAM_FULL, GROWING as STREAM_GROWING, KEPT as STREAM_KEPT,
    LAST_CHAR as STREAM_LAST_CHAR, VTABLE as MEMORY_STREAM_VTABLE,
};
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use eu4_harmony_core_native::text_lexer::{
    self, NativeNextToken, StreamState, TokenPayload, STREAM as LEXER_STREAM, TOK_QUOTED, TOK_TEXT, TOK_TEXT_SIZE, TOK_TYPE,
};
use std::sync::OnceLock;

const MAX_QUOTED_LEN: usize = 0x1fe;
const MAX_WORD_LEN: usize = TOK_TEXT_SIZE - 1;

pub const SPEED_UP: SpeedUp = SpeedUp::new("fast-lexer", "loading", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::keep(0x170e7a0usize, "48 8d 77 18 83 c0 df 40 88 2e c6 47 19 00", "text lexer token text buffer at +0x18").uses(&[TOK_TEXT]),
        Point::keep(
            0x170e7dc,
            "44 89 7f 14 b8 01 00 00 00 c6 87 18 02 00 00 00",
            "text lexer writes token type at +0x14 and quoted flag at +0x218",
        )
        .uses(&[TOK_TYPE, TOK_QUOTED]),
        Point::keep(
            0x171ee3d,
            "4c 63 4a 4c 03 4a 48 44 3b c9 7c 0d b0 ff 41 8d 49 01 89 4a 4c 88 42 0c c3 44 3b 4a 50 7c 13 49 8b 08 41 0f b6 04 09 41 8d 49 01 89 4a 4c 88 42 0c c3 48 8b 4a 40",
            "CMemoryStream::GetChar buffer/kept/at/capacity layout",
        )
        .uses(&[STREAM_AT, STREAM_KEPT, STREAM_LAST_CHAR, STREAM_CAPACITY, STREAM_BUFFER]),
        Point::keep(
            0x153d4b0,
            "48 8b 41 38 48 85 c0 74 07 8b 50 08 2b 10 eb 02 33 d2 80 79 54 00",
            "CMemoryStream::IsNotEof full flag at +0x54",
        )
        .uses(&[STREAM_GROWING, STREAM_FULL]),
    ]
}

/// Registers or clears the fast text-lexer hook according to the active
/// `speed_up` configuration. Called once during startup after dependency points
/// are installed.
pub fn sync_registration() {
    if speed::game_path(&SPEED_UP) {
        text_lexer::register_fast_text_token(None);
    } else {
        text_lexer::register_fast_text_token(Some(fast_text_token));
    }
}

#[inline]
fn memory_stream_vtable() -> usize {
    static VTABLE: OnceLock<usize> = OnceLock::new();
    *VTABLE.get_or_init(|| eu4_harmony_core_native::hooked_memory().at(MEMORY_STREAM_VTABLE))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FastToken<'a> {
    tok_type: u32,
    quoted: u8,
    payload: TokenPayload<'a>,
    state: StreamState,
}

/// Lookup table classifying bytes `0..256` for the ASCII fast path:
/// - `1`: ASCII whitespace (`0x09..=0x0d`, `0x20`)
/// - `2`: one of the 12 single-char / comment / quote delimiters in `0x170e700`
/// - `3`: fallback byte (`text_lexer::needs_unicode_fallback`)
/// - `0`: ordinary ASCII word byte
const CHAR_CLASS: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        t[i] = if text_lexer::needs_unicode_fallback(b) {
            3
        } else if matches!(b, 0x09..=0x0d | 0x20) {
            1
        } else if matches!(b, b'!' | b'"' | b'#' | b'(' | b')' | b',' | b';' | b'<' | b'=' | b'>' | b'{' | b'}') {
            2
        } else {
            0
        };
        i += 1;
    }
    t
};

#[inline(always)]
fn next_byte(state: &mut StreamState, buf: &[u8]) -> Option<(u8, bool)> {
    if state.last_char == b'\n' {
        state.line = state.line.wrapping_add(1);
    }
    if state.putback != 0 {
        state.putback = 0;
        return Some((state.last_char, true));
    }
    let idx = state.at as usize;
    if idx >= buf.len() {
        return None;
    }
    let b = unsafe { *buf.get_unchecked(idx) };
    state.at += 1;
    state.last_char = b;
    Some((b, false))
}

/// Scans one pure-ASCII token from `buf` starting at `initial`. Returns `None`
/// for any edge case (EOF, non-ASCII, legacy escape, quoted backslash, overlong
/// token, BOM probe at offset 0, or `lookup` requesting native fallback) without
/// side effects so the caller can fall back directly to native `0x170e700`.
#[inline]
fn scan_fast_token<'a, F>(buf: &'a [u8], initial: StreamState, mut lookup: F) -> Option<FastToken<'a>>
where
    F: FnMut(&[u8]) -> Option<Option<u32>>,
{
    if initial.at < 0 || (initial.at as usize) > buf.len() {
        return None;
    }
    // Let `ingest.rs` perform its once-per-stream UTF-8 BOM probe at offset 0.
    if text_lexer::stream_needs_bom_probe(initial) {
        return None;
    }

    let mut state = initial;
    loop {
        let (mut ch, mut from_putback) = next_byte(&mut state, buf)?;
        while CHAR_CLASS[ch as usize] == 1 {
            let next = next_byte(&mut state, buf)?;
            ch = next.0;
            from_putback = next.1;
        }
        if CHAR_CLASS[ch as usize] == 3 {
            return None;
        }

        match ch {
            b'=' => return Some(FastToken { tok_type: 1, quoted: 0, payload: TokenPayload::Single(ch), state }),
            b'{' => return Some(FastToken { tok_type: 3, quoted: 0, payload: TokenPayload::Single(ch), state }),
            b'}' => return Some(FastToken { tok_type: 4, quoted: 0, payload: TokenPayload::Single(ch), state }),
            b'(' => return Some(FastToken { tok_type: 5, quoted: 0, payload: TokenPayload::Single(ch), state }),
            b')' => return Some(FastToken { tok_type: 6, quoted: 0, payload: TokenPayload::Single(ch), state }),
            b',' => return Some(FastToken { tok_type: 8, quoted: 0, payload: TokenPayload::Single(ch), state }),
            b'<' => return Some(FastToken { tok_type: 0x1d4, quoted: 0, payload: TokenPayload::Single(ch), state }),
            b'>' => return Some(FastToken { tok_type: 0x1d3, quoted: 0, payload: TokenPayload::Single(ch), state }),
            b'!' | b'#' | b';' => {
                // Skip through the terminating '\n'. Comments can contain any
                // non-newline byte without touching token text or `isspace`.
                let start = state.at as usize;
                let rest = buf.get(start..)?;
                let rel = rest.iter().position(|&b| b == b'\n')?;
                state.at = (start + rel + 1) as i32;
                state.last_char = b'\n';
                state.putback = 0;
            }
            b'"' => {
                let start = state.at as usize;
                let mut pos = start;
                let mut newlines = 0i32;
                let limit = buf.len().min(start.saturating_add(MAX_QUOTED_LEN + 1));
                while pos < limit {
                    let b = unsafe { *buf.get_unchecked(pos) };
                    if b == b'"' {
                        let slice = &buf[start..pos];
                        state.at = (pos + 1) as i32;
                        state.last_char = b'"';
                        state.putback = 0;
                        state.line = state.line.wrapping_add(newlines);
                        return Some(FastToken { tok_type: 0xf, quoted: 1, payload: TokenPayload::Slice(slice), state });
                    }
                    if b == b'\\' || CHAR_CLASS[b as usize] == 3 {
                        return None;
                    }
                    if b == b'\n' {
                        newlines = newlines.wrapping_add(1);
                    }
                    pos += 1;
                }
                return None;
            }
            _ => {
                if from_putback {
                    return None;
                }
                let start = (state.at as usize) - 1;
                let mut pos = state.at as usize;
                let limit = buf.len().min(start.saturating_add(MAX_WORD_LEN + 1));
                while pos < limit {
                    let b = unsafe { *buf.get_unchecked(pos) };
                    match CHAR_CLASS[b as usize] {
                        0 => {
                            pos += 1;
                        }
                        1 => {
                            let word = &buf[start..pos];
                            if word.len() > MAX_WORD_LEN {
                                return None;
                            }
                            let tok_type = classify_word(word, &mut lookup)?;
                            state.at = (pos + 1) as i32;
                            state.last_char = b;
                            state.putback = 0;
                            return Some(FastToken { tok_type, quoted: 0, payload: TokenPayload::Slice(word), state });
                        }
                        2 => {
                            let word = &buf[start..pos];
                            if word.len() > MAX_WORD_LEN {
                                return None;
                            }
                            let tok_type = classify_word(word, &mut lookup)?;
                            state.at = (pos + 1) as i32;
                            state.last_char = b;
                            state.putback = 1;
                            return Some(FastToken { tok_type, quoted: 0, payload: TokenPayload::Slice(word), state });
                        }
                        _ => return None,
                    }
                }
                return None;
            }
        }
    }
}

#[inline]
fn classify_word<F>(word: &[u8], lookup: &mut F) -> Option<u32>
where
    F: FnMut(&[u8]) -> Option<Option<u32>>,
{
    let first = word[0];
    if first.is_ascii_digit() || first == b'-' {
        return Some(0xc);
    }
    match lookup(word)? {
        Some(id) => Some(id),
        None => {
            if word.iter().all(|&b| b.is_ascii_digit() || b == b'-' || b == b'.') {
                Some(0xc)
            } else {
                Some(0xf)
            }
        }
    }
}

/// Fast-path callback invoked by `eu4_harmony_core_text::unicode::ingest` for
/// `0x170e700`. Returns `>= 0` when handled, or `-1` to fall back.
unsafe fn fast_text_token(lexer: usize, original: NativeNextToken) -> i32 {
    let stream = *((lexer + LEXER_STREAM) as *const usize);
    let Some(buf) = text_lexer::contiguous_memory_stream(stream, memory_stream_vtable()) else {
        return -1;
    };
    let initial = text_lexer::read_stream_state(stream);
    let check = speed::checked(&SPEED_UP);
    let Some(tok) = scan_fast_token(buf, initial, |word| token_lookup::lookup_ascii_slice(word, check)) else {
        return -1;
    };

    if check {
        let fast_text: Vec<u8> = match tok.payload {
            TokenPayload::Single(b) => vec![b],
            TokenPayload::Slice(s) => s.to_vec(),
        };
        let game_ret = original(lexer);
        let game_type = text_lexer::token_type(lexer) as u32;
        let game_quoted = *((lexer + TOK_QUOTED) as *const u8);
        let game_text = text_lexer::read_cstr_bounded(text_lexer::token_text_ptr(lexer));
        let game_state = text_lexer::read_stream_state(stream);
        let same = game_ret == 1 && game_type == tok.tok_type && game_quoted == tok.quoted && game_text == fast_text && game_state == tok.state;
        speed::compared(&SPEED_UP, same, || {
            format!(
                "fast-lexer diff at offset {}: fast=(ret=1 type={:#x} quoted={} text={:?} state={:?}) game=(ret={} type={:#x} quoted={} text={:?} state={:?})",
                initial.at,
                tok.tok_type,
                tok.quoted,
                String::from_utf8_lossy(&fast_text),
                tok.state,
                game_ret,
                game_type,
                game_quoted,
                String::from_utf8_lossy(&game_text),
                game_state,
            )
        });
        return game_ret;
    }

    text_lexer::commit_token(lexer, stream, tok.tok_type, tok.quoted, tok.payload, tok.state);
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_lookup(word: &[u8]) -> Option<Option<u32>> {
        if word.eq_ignore_ascii_case(b"owner") {
            Some(Some(0x42))
        } else if word.eq_ignore_ascii_case(b"yes") {
            Some(Some(0x99))
        } else {
            Some(None)
        }
    }

    fn payload_bytes<'a>(tok: &FastToken<'a>, scratch: &'a mut [u8; 1]) -> &'a [u8] {
        match tok.payload {
            TokenPayload::Single(b) => {
                scratch[0] = b;
                &scratch[..]
            }
            TokenPayload::Slice(s) => s,
        }
    }

    #[test]
    fn scans_save_snippet_with_putback_comments_quotes_and_deferred_newlines() {
        let input = b" owner=\"FRA\"\n# comment \xc3\xa9\n\tdate=1820.7.1\n\tval=-12.5\n\tflag=yes\n\tother={ 1, 2 } ";
        // Start at offset 1 (past initial BOM probe at offset 0).
        let mut state = StreamState { line: 1, last_char: b' ', putback: 0, at: 1 };
        let mut tokens = Vec::new();
        while let Some(tok) = scan_fast_token(input, state, test_lookup) {
            let mut single = [0u8; 1];
            let text = String::from_utf8(payload_bytes(&tok, &mut single).to_vec()).unwrap();
            tokens.push((tok.tok_type, tok.quoted, text, tok.state.line));
            state = tok.state;
        }
        assert_eq!(
            tokens,
            vec![
                (0x42, 0, "owner".into(), 1),
                (1, 0, "=".into(), 1),
                (0xf, 1, "FRA".into(), 1),
                // '\n' after "FRA" is read while skipping whitespace, incrementing line on '#'.
                // Comment ends on '\n', incrementing line on '\t' before "date".
                (0xf, 0, "date".into(), 3),
                (1, 0, "=".into(), 3),
                (0xc, 0, "1820.7.1".into(), 3),
                (0xf, 0, "val".into(), 4),
                (1, 0, "=".into(), 4),
                (0xc, 0, "-12.5".into(), 4),
                (0xf, 0, "flag".into(), 5),
                (1, 0, "=".into(), 5),
                (0x99, 0, "yes".into(), 5),
                (0xf, 0, "other".into(), 6),
                (1, 0, "=".into(), 6),
                (3, 0, "{".into(), 6),
                (0xc, 0, "1".into(), 6),
                (8, 0, ",".into(), 6),
                (0xc, 0, "2".into(), 6),
                (4, 0, "}".into(), 6),
            ]
        );
    }

    #[test]
    fn handles_empty_and_multiline_quoted_strings_and_falls_back_on_escapes_or_non_ascii() {
        let input = b" \"\" \"a\nb\n\" \"esc\\\"q\" \"caf\xc3\xa9\" ";
        let state = StreamState { line: 1, last_char: b' ', putback: 0, at: 1 };

        let t1 = scan_fast_token(input, state, test_lookup).unwrap();
        assert_eq!((t1.tok_type, t1.quoted, t1.payload, t1.state.line), (0xf, 1, TokenPayload::Slice(b""), 1));

        let t2 = scan_fast_token(input, t1.state, test_lookup).unwrap();
        assert_eq!((t2.tok_type, t2.quoted, t2.payload, t2.state.line), (0xf, 1, TokenPayload::Slice(b"a\nb\n"), 3));

        // Backslash inside quotes must fall back to native 0x170df00.
        assert!(scan_fast_token(input, t2.state, test_lookup).is_none());

        // Non-ASCII inside quotes must fall back so ingest.rs normalizes UTF-8.
        let non_ascii_pos = input.windows(4).position(|w| w == b"\"caf").unwrap() as i32;
        let non_ascii_state = StreamState { line: 3, last_char: b' ', putback: 0, at: non_ascii_pos };
        assert!(scan_fast_token(input, non_ascii_state, test_lookup).is_none());
    }

    #[test]
    fn falls_back_at_offset_zero_and_on_eof_word_or_legacy_escape() {
        assert!(scan_fast_token(b"owner=FRA ", StreamState { line: 1, last_char: 0, putback: 0, at: 0 }, test_lookup).is_none());
        // Word ending at EOF falls back to native.
        assert!(scan_fast_token(b" owner", StreamState { line: 1, last_char: b' ', putback: 0, at: 1 }, test_lookup).is_none());
        // Legacy escape marker 0x11 falls back to native.
        assert!(scan_fast_token(b" a\x11bc ", StreamState { line: 1, last_char: b' ', putback: 0, at: 1 }, test_lookup).is_none());
        // Dot-prefixed number classifies as 0xc when lookup misses.
        let dot = scan_fast_token(b" .5 ", StreamState { line: 1, last_char: b' ', putback: 0, at: 1 }, test_lookup).unwrap();
        assert_eq!((dot.tok_type, dot.payload), (0xc, TokenPayload::Slice(b".5")));
    }
}
