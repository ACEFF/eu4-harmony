//! Shared `CTextLexer` (`0x170e700`) and `CMemoryStream` token-reading model
//! used across `core/text` (`unicode::ingest`) and `core/speed`
//! (`loading::fast_lexer`, `loading::save_parse`).
//!
//! Keeps one authoritative definition of:
//! - `CTextLexer` field layout (`STREAM`, `LAST_RESULT`, `TOK_TYPE`,
//!   `TOK_TEXT`, `TOK_QUOTED`, `PEEKED`);
//! - `CMemoryStream` cursor state (`StreamState`) and single-segment slice
//!   extraction (`contiguous_memory_stream`);
//! - the shared protocol invariants between the ASCII fast path and Unicode
//!   ingestion: BOM probing at offset 0 (`stream_needs_bom_probe`), byte
//!   fallback classification (`needs_unicode_fallback` /
//!   `needs_token_normalization`), peeked-token reuse (`take_peeked` /
//!   `ensure_peeked`), and token writeback (`commit_token`).
use crate::objects::stream;
use std::sync::atomic::{AtomicPtr, Ordering};

/// `CTextLexer` field offsets: `STREAM` and `PEEKED` are verified by
/// `unicode::ingest`, `TOK_TYPE` and `TOK_QUOTED` by `loading::fast_lexer`,
/// and `LAST_RESULT`/`TOK_TEXT` sit contiguously inside the embedded `CToken`.
pub const STREAM: usize = 0x08;
pub const LAST_RESULT: usize = 0x10;
pub const TOK_TYPE: usize = 0x14;
pub const TOK_TEXT: usize = 0x18;
pub const TOK_TEXT_SIZE: usize = 0x200;
pub const TOK_QUOTED: usize = 0x218;
pub const PEEKED: usize = 0x21c;

/// Size of the embedded `CToken` struct starting at `TOK_TYPE` (`4*128 + 8`).
pub const TOKEN_SIZE: usize = 520;
/// Token kind written at `TOK_TYPE` when `lexer_next` returns 0 (EOF).
pub const TOK_EOF: i32 = 0x13;

pub type NativeNextToken = unsafe extern "C" fn(usize) -> i32;
pub type FastTextTokenHook = unsafe fn(usize, NativeNextToken) -> i32;

/// Mutable cursor fields of `CMemoryStream` / `CFile`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamState {
    pub line: i32,
    pub last_char: u8,
    pub putback: u8,
    pub at: i32,
}

/// Token payload written into `CTextLexer::TOK_TEXT` on fast-path commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenPayload<'a> {
    Single(u8),
    Slice(&'a [u8]),
}

/// Whether `state` is at the untouched start of a stream where `unicode::ingest`
/// must run its once-per-stream UTF-8 BOM probe before any fast ASCII scan.
#[inline(always)]
pub const fn stream_needs_bom_probe(state: StreamState) -> bool {
    state.at == 0 && state.last_char == 0 && state.putback == 0
}

/// Whether a raw byte requires falling back from the pure-ASCII fast path to
/// `unicode::ingest` (NUL, legacy three-byte escape lead `0x10..=0x13`, or any
/// non-ASCII byte `0x80..=0xff`).
#[inline(always)]
pub const fn needs_unicode_fallback(b: u8) -> bool {
    matches!(b, 0 | 0x10..=0x13 | 0x80..=0xff)
}

/// Whether a scanned token byte can require in-place legacy-escape decoding
/// (`0x10..=0x13`) or UTF-8 formatting-sigil narrowing (`0xC2`, lead byte of
/// `§`/`£`/`¤`). Always a strict subset of [`needs_unicode_fallback`].
#[inline(always)]
pub const fn needs_token_normalization(b: u8) -> bool {
    b == 0xc2 || matches!(b, 0x10..=0x13)
}

/// Returns the contiguous backing slice of a single-segment `CMemoryStream`, or
/// `None` if `stream_ptr` is not a `CMemoryStream`, has its `full` flag set, or
/// spans both fixed and growing storage.
///
/// # Safety
/// `stream_ptr` must be `0` or point to a valid native stream object.
#[inline]
pub unsafe fn contiguous_memory_stream<'a>(stream_ptr: usize, mem_vtable: usize) -> Option<&'a [u8]> {
    if stream_ptr == 0 || *(stream_ptr as *const usize) != mem_vtable {
        return None;
    }
    if *((stream_ptr + stream::FULL) as *const u8) != 0 {
        return None;
    }
    let growing = *((stream_ptr + stream::GROWING) as *const usize);
    let kept = *((stream_ptr + stream::KEPT) as *const i32);
    let cap = *((stream_ptr + stream::CAPACITY) as *const i32);
    if growing == 0 {
        if kept <= 0 || kept > cap {
            return None;
        }
        let buf = *((stream_ptr + stream::BUFFER) as *const usize);
        if buf == 0 {
            return None;
        }
        return Some(std::slice::from_raw_parts(buf as *const u8, kept as usize));
    }
    if kept == 0 && cap == 0 {
        let begin = *(growing as *const usize);
        let end = *((growing + 8) as *const usize);
        if begin == 0 || end <= begin {
            return None;
        }
        let len = end - begin;
        if len > i32::MAX as usize {
            return None;
        }
        return Some(std::slice::from_raw_parts(begin as *const u8, len));
    }
    None
}

/// Reads the cursor fields of `CMemoryStream`.
///
/// # Safety
/// `stream_ptr` must point to a valid native stream object.
#[inline]
pub unsafe fn read_stream_state(stream_ptr: usize) -> StreamState {
    StreamState {
        line: *((stream_ptr + stream::LINE) as *const i32),
        last_char: *((stream_ptr + stream::LAST_CHAR) as *const u8),
        putback: *((stream_ptr + stream::PUTBACK) as *const u8),
        at: *((stream_ptr + stream::AT) as *const i32),
    }
}

/// Writes the cursor fields of `CMemoryStream`.
///
/// # Safety
/// `stream_ptr` must point to a valid writable native stream object.
#[inline]
pub unsafe fn write_stream_state(stream_ptr: usize, state: StreamState) {
    *((stream_ptr + stream::LINE) as *mut i32) = state.line;
    *((stream_ptr + stream::LAST_CHAR) as *mut u8) = state.last_char;
    *((stream_ptr + stream::PUTBACK) as *mut u8) = state.putback;
    *((stream_ptr + stream::AT) as *mut i32) = state.at;
}

/// Consumes an already-peeked token if `PEEKED == 1`, returning `LAST_RESULT`.
///
/// # Safety
/// `lexer` must point to a valid native `CTextLexer`.
#[inline]
pub unsafe fn take_peeked(lexer: usize) -> Option<i32> {
    if *((lexer + PEEKED) as *const u8) == 1 {
        *((lexer + PEEKED) as *mut u8) = 0;
        return Some(*((lexer + LAST_RESULT) as *const i32));
    }
    None
}

/// Fills one lookahead token if `PEEKED == 0` using `next_token`, mirroring
/// vanilla `CTextLexer::PeekToken`.
///
/// # Safety
/// `lexer` must point to a valid native `CTextLexer`.
#[inline]
pub unsafe fn ensure_peeked(lexer: usize, next_token: impl FnOnce(usize) -> i32) {
    if *((lexer + PEEKED) as *const u8) == 0 {
        let kind = next_token(lexer);
        *((lexer + LAST_RESULT) as *mut i32) = kind;
        if kind == 0 {
            *((lexer + TOK_TYPE) as *mut i32) = TOK_EOF;
        }
        *((lexer + PEEKED) as *mut u8) = 1;
    }
}

/// Reads the current token kind (`TOK_TYPE`) from `lexer`.
///
/// # Safety
/// `lexer` must point to a valid native `CTextLexer`.
#[inline]
pub unsafe fn token_type(lexer: usize) -> i32 {
    *((lexer + TOK_TYPE) as *const i32)
}

/// Returns a pointer to the current token's NUL-terminated text (`TOK_TEXT`).
#[inline]
pub const fn token_text_ptr(lexer: usize) -> *const u8 {
    (lexer + TOK_TEXT) as *const u8
}

/// Returns a mutable pointer to the embedded `CToken` struct (`TOK_TYPE`).
#[inline]
pub const fn token_struct_ptr(lexer: usize) -> *mut u8 {
    (lexer + TOK_TYPE) as *mut u8
}

/// Commits a fast-scanned token into `lexer` and advances `stream_ptr`.
///
/// # Safety
/// `lexer` and `stream_ptr` must point to valid writable native objects, and
/// any `TokenPayload::Slice` must be shorter than `TOK_TEXT_SIZE`.
#[inline]
pub unsafe fn commit_token(lexer: usize, stream_ptr: usize, tok_type: u32, quoted: u8, payload: TokenPayload<'_>, state: StreamState) {
    *((lexer + TOK_TYPE) as *mut u32) = tok_type;
    *((lexer + TOK_QUOTED) as *mut u8) = quoted;
    let dst = (lexer + TOK_TEXT) as *mut u8;
    match payload {
        TokenPayload::Single(b) => {
            *dst = b;
            *dst.add(1) = 0;
        }
        TokenPayload::Slice(slice) => {
            debug_assert!(slice.len() < TOK_TEXT_SIZE, "token slice exceeds CToken buffer");
            if !slice.is_empty() {
                std::ptr::copy_nonoverlapping(slice.as_ptr(), dst, slice.len());
            }
            *dst.add(slice.len()) = 0;
        }
    }
    write_stream_state(stream_ptr, state);
}

/// Reads up to `TOK_TEXT_SIZE` bytes of a NUL-terminated token text buffer.
///
/// # Safety
/// `ptr` must point to at least `TOK_TEXT_SIZE` readable bytes.
pub unsafe fn read_cstr_bounded(ptr: *const u8) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..TOK_TEXT_SIZE {
        let b = *ptr.add(i);
        if b == 0 {
            break;
        }
        out.push(b);
    }
    out
}

static FAST_HOOK: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());

/// Installs (or clears when `None`) the fast text-token handler.
pub fn register_fast_text_token(hook: Option<FastTextTokenHook>) {
    let ptr = match hook {
        Some(f) => f as *mut (),
        None => std::ptr::null_mut(),
    };
    FAST_HOOK.store(ptr, Ordering::Release);
}

/// Runs one `CTextLexer::NextToken` step with an explicit `fast_hook`:
/// 1. Returns immediately when a token is already peeked (`PEEKED == 1`).
/// 2. Tries `fast_hook` when present; any return `>= 0` completes the step.
/// 3. Falls back to `fallback` (BOM probe + native `0x170e700` + Unicode
///    normalization).
///
/// # Safety
/// `lexer` must point to a valid native `CTextLexer`, and `original` must be
/// the genuine trampoline for `0x170e700`.
#[inline]
pub unsafe fn run_text_token_with(
    lexer: usize,
    original: NativeNextToken,
    fast_hook: Option<FastTextTokenHook>,
    fallback: impl FnOnce(usize, NativeNextToken) -> i32,
) -> i32 {
    if let Some(peeked) = take_peeked(lexer) {
        return peeked;
    }
    if let Some(hook) = fast_hook {
        let res = hook(lexer, original);
        if res >= 0 {
            return res;
        }
    }
    fallback(lexer, original)
}

/// Runs one `CTextLexer::NextToken` step using the registered fast-path hook
/// (if any) and `fallback` for BOM / non-ASCII / legacy-escape / EOF cases.
///
/// # Safety
/// `lexer` must point to a valid native `CTextLexer`, and `original` must be
/// the genuine trampoline for `0x170e700`.
#[inline]
pub unsafe fn run_text_token(lexer: usize, original: NativeNextToken, fallback: impl FnOnce(usize, NativeNextToken) -> i32) -> i32 {
    let ptr = FAST_HOOK.load(Ordering::Acquire);
    let hook = (!ptr.is_null()).then(|| std::mem::transmute::<*mut (), FastTextTokenHook>(ptr));
    run_text_token_with(lexer, original, hook, fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::Object;

    unsafe extern "C" fn dummy_native(_lexer: usize) -> i32 {
        0
    }

    #[test]
    fn normalization_bytes_are_always_caught_by_unicode_fallback() {
        for b in 0..=255u8 {
            if needs_token_normalization(b) {
                assert!(needs_unicode_fallback(b), "byte {b:#x} needs normalization but was not routed to unicode fallback");
            }
        }
        assert!(needs_unicode_fallback(0));
        assert!(needs_unicode_fallback(0x10));
        assert!(needs_unicode_fallback(0xc2));
        assert!(!needs_unicode_fallback(b'A'));
    }

    #[test]
    fn text_token_lifecycle_covers_bom_fast_fallback_peek_and_eof() {
        const FAKE_VTABLE: usize = 0x1122_3344;
        let payload = *b"\xef\xbb\xbfowner=\xc2\xa7R";

        let stream_obj = Object::new(stream::SIZE)
            .u64(0, FAKE_VTABLE as u64)
            .i32(stream::LINE, 1)
            .u64(stream::BUFFER, payload.as_ptr() as u64)
            .i32(stream::KEPT, payload.len() as i32)
            .i32(stream::CAPACITY, payload.len() as i32);

        let lexer_obj = Object::new(0x230).points_to(STREAM, stream_obj);

        unsafe fn fake_fast(lexer: usize, _orig: NativeNextToken) -> i32 {
            let stream_ptr = *((lexer + STREAM) as *const usize);
            let Some(buf) = contiguous_memory_stream(stream_ptr, FAKE_VTABLE) else {
                return -1;
            };
            let state = read_stream_state(stream_ptr);
            if stream_needs_bom_probe(state) {
                return -1;
            }
            let idx = state.at as usize;
            if idx >= buf.len() || needs_unicode_fallback(buf[idx]) {
                return -1;
            }
            if buf[idx] == b'=' {
                let next = StreamState { line: state.line, last_char: b'=', putback: 0, at: (idx + 1) as i32 };
                commit_token(lexer, stream_ptr, 1, 0, TokenPayload::Single(b'='), next);
                return 1;
            }
            -1
        }

        let lexer = lexer_obj.at();
        let mut fallback_calls = 0usize;

        // 1. Offset 0 triggers BOM probe fallback (`stream_needs_bom_probe`).
        let res1 = unsafe {
            run_text_token_with(lexer, dummy_native, Some(fake_fast), |l, _| {
                fallback_calls += 1;
                let s = *((l + STREAM) as *const usize);
                // Consume BOM + "owner" and leave stream positioned at '='.
                let next = StreamState { line: 1, last_char: b'r', putback: 0, at: 8 };
                commit_token(l, s, 0xf, 0, TokenPayload::Slice(b"owner"), next);
                1
            })
        };
        assert_eq!(res1, 1);
        assert_eq!(fallback_calls, 1);
        assert_eq!(unsafe { read_cstr_bounded(token_text_ptr(lexer)) }, b"owner");

        // 2. Pure ASCII '=' is handled directly by fast hook without calling fallback.
        let res2 = unsafe {
            run_text_token_with(lexer, dummy_native, Some(fake_fast), |_, _| {
                fallback_calls += 1;
                0
            })
        };
        assert_eq!(res2, 1);
        assert_eq!(fallback_calls, 1);
        assert_eq!(unsafe { token_type(lexer) }, 1);
        assert_eq!(unsafe { read_cstr_bounded(token_text_ptr(lexer)) }, b"=");

        // 3. Lookahead (`ensure_peeked`) encounters UTF-8 sigil byte 0xC2 -> falls back,
        //    caches token as PEEKED == 1, and next `run_text_token_with` returns it without
        //    re-invoking fast or fallback.
        unsafe {
            ensure_peeked(lexer, |l| {
                run_text_token_with(l, dummy_native, Some(fake_fast), |l, _| {
                    fallback_calls += 1;
                    let s = *((l + STREAM) as *const usize);
                    let next = StreamState { line: 1, last_char: b'R', putback: 0, at: payload.len() as i32 };
                    commit_token(l, s, 0xf, 0, TokenPayload::Slice(&[0xa7, b'R']), next);
                    1
                })
            });
        }
        assert_eq!(fallback_calls, 2);
        assert_eq!(unsafe { *((lexer + PEEKED) as *const u8) }, 1);
        let res3 = unsafe {
            run_text_token_with(lexer, dummy_native, Some(fake_fast), |_, _| {
                fallback_calls += 1;
                0
            })
        };
        assert_eq!(res3, 1);
        assert_eq!(fallback_calls, 2);
        assert_eq!(unsafe { *((lexer + PEEKED) as *const u8) }, 0);
        assert_eq!(unsafe { read_cstr_bounded(token_text_ptr(lexer)) }, [0xa7, b'R']);

        // 4. EOF lookahead writes TOK_EOF (0x13) and caches PEEKED == 1.
        unsafe { ensure_peeked(lexer, |_| 0) };
        assert_eq!(unsafe { token_type(lexer) }, TOK_EOF);
        assert_eq!(unsafe { take_peeked(lexer) }, Some(0));
    }
}
