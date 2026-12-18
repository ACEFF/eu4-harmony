//! Text ingestion into the Unicode module's UTF-8 game text:
//!
//! 1. **Legacy escapes**: three-byte escapes (`0x10..=0x13` + low/high UTF-16
//!    bytes) used by older CJK language mods and saves are decoded to UTF-8.
//! 2. **Localisation YAML parser & import** (`0x16fc3d0`, `0x16fd650` ->
//!    `0x16fa8d0`): wraps BOM-less valid UTF-8 `.yml` buffers with a leading
//!    UTF-8 BOM so the game parses them, then intercepts UTF-8 entries before
//!    the game narrows them to Windows-1252, decoding legacy escapes when
//!    present.
//! 3. **Script & binary lexers** (`0x170e700`, `0x170ebf0`): skips a leading
//!    UTF-8 BOM on text script streams, decodes legacy escapes, and normalizes
//!    UTF-8 formatting sigils (`§`, `£`, `¤`) to single-byte game text in place
//!    while preserving other UTF-8 characters (including non-ASCII file paths
//!    passed to PhysFS).
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::objects::MemoryStream;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::text_lexer::{self, LAST_RESULT, PEEKED, STREAM as LEXER_STREAM, TOK_TEXT as TEXT, TOK_TEXT_SIZE as TEXT_SIZE};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

const UTF8_BOM: [u8; 3] = [0xef, 0xbb, 0xbf];

// ---------- legacy escapes ----------

/// Decodes the legacy escapes in `text` into `out` without heap allocation,
/// returning the written byte count when at least one escape was decoded.
/// Each 3-byte escape decodes to a BMP scalar (1..=3 bytes in game text), so
/// `out.len() >= text.len()` is always sufficient.
///
/// The tools that write legacy escapes shifted `U+0101..=U+09FF` (Latin
/// Extended, Greek, Cyrillic, etc.) up by `0xE000` into `U+E101..=U+E9FF`
/// before escaping; those code points are shifted back on decode so saves and
/// language mods do not keep private-use characters.
pub(super) fn decode_legacy_into(text: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut pos = 0;
    let mut found = false;
    let mut i = 0;
    while i < text.len() {
        let marker = text[i];
        if (0x10..=0x13).contains(&marker) && i + 2 < text.len() {
            let mut low = text[i + 1];
            let mut high = text[i + 2];
            if marker & 1 != 0 {
                low = low.wrapping_sub(0x0e);
            }
            if marker & 2 != 0 {
                high = high.wrapping_add(0x09);
            }
            let mut code = u32::from(high) << 8 | u32::from(low);
            if (0xe101..=0xe9ff).contains(&code) {
                code -= 0xe000;
            }
            if let Some(c) = char::from_u32(code) {
                pos += game_text::write_char(c, &mut out[pos..]);
                found = true;
                i += 3;
                continue;
            }
        }
        out[pos] = marker;
        pos += 1;
        i += 1;
    }
    found.then_some(pos)
}

/// Decodes the legacy escapes in game text, turning each into the
/// character's UTF-8. None when the text has none. A marker without the two
/// bytes after it, or one that makes no character, is left as it is.
pub(super) fn decode_legacy(text: &[u8]) -> Option<Vec<u8>> {
    if !text.iter().any(|b| (0x10..=0x13).contains(b)) {
        return None;
    }
    let mut out = vec![0u8; text.len()];
    let len = decode_legacy_into(text, &mut out)?;
    out.truncate(len);
    Some(out)
}

// ---------- localisation YAML parser & import ----------

const PARSE_LOCALISATION: usize = 0x16fc3d0;
const IMPORT: usize = 0x16fd650;
const REGISTER: usize = 0x16fa8d0;

static PARSE_LOCALISATION_ORIGINAL: Function<ParseLocalisation> = Function::new();
static IMPORT_ORIGINAL: Function<Import> = Function::new();
static REGISTER_AT: Function<Register> = Function::new();
static KEPT: AtomicU64 = AtomicU64::new(0);
/// Entries that are not UTF-8, left to the game's own conversion.
static LEFT: AtomicU64 = AtomicU64::new(0);
static LEGACY: AtomicU64 = AtomicU64::new(0);
static BOMLESS_LOCALISATION: AtomicU64 = AtomicU64::new(0);

type ParseLocalisation = unsafe extern "C" fn(usize, *const [usize; 3], *const u8, usize, usize, usize);

/// Prepends a UTF-8 BOM to a non-empty BOM-less valid UTF-8 localisation
/// buffer so `0x16fc3d0` parses it instead of rejecting it.
fn wrap_bomless_utf8(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.is_empty() || bytes.starts_with(&UTF8_BOM) || std::str::from_utf8(bytes).is_err() {
        return None;
    }
    let mut out = Vec::with_capacity(UTF8_BOM.len() + bytes.len());
    out.extend_from_slice(&UTF8_BOM);
    out.extend_from_slice(bytes);
    Some(out)
}

#[called_by_game]
unsafe extern "C" fn parse_localisation(out_doc: usize, bytes_vec: *const [usize; 3], filename: *const u8, on_lang: usize, on_entry: usize, context: usize) {
    let original = PARSE_LOCALISATION_ORIGINAL.get();
    let wrapped = eu4_harmony_core_base::guarded("localisation BOM wrapper", || {
        if bytes_vec.is_null() {
            return None;
        }
        let [begin, end, _] = *bytes_vec;
        if begin == 0 || end <= begin {
            return None;
        }
        wrap_bomless_utf8(std::slice::from_raw_parts(begin as *const u8, end - begin))
    });
    if let Some(with_bom) = wrapped {
        BOMLESS_LOCALISATION.fetch_add(1, Ordering::Relaxed);
        let ptr = with_bom.as_ptr() as usize;
        let fake = [ptr, ptr + with_bom.len(), ptr + with_bom.capacity()];
        original(out_doc, &raw const fake, filename, on_lang, on_entry, context);
    } else {
        original(out_doc, bytes_vec, filename, on_lang, on_entry, context);
    }
}

#[repr(C)]
struct Context {
    line: i32,
    replace: u8,
    _pad: [u8; 11],
    collection: usize,
}

type Import = unsafe extern "C" fn(*const u8, *const u8, u32, usize, *const Context);
type Register = unsafe extern "C" fn(usize, *const u8, *const u8, i32, u32, u8);

/// `string` as NUL-terminated game text, when it is UTF-8. An older Chinese
/// language mod carries legacy escapes as the 1252 characters of their
/// bytes; they become plain characters here.
unsafe fn converted(string: *const u8) -> Option<Vec<u8>> {
    let mut text = game_text::from_str(std::str::from_utf8(game_string::text(string)).ok()?);
    if let Some(decoded) = decode_legacy(&text) {
        LEGACY.fetch_add(1, Ordering::Relaxed);
        text = decoded;
    }
    text.push(0);
    Some(text)
}

#[called_by_game]
unsafe extern "C" fn import(key: *const u8, value: *const u8, version: u32, unused: usize, context: *const Context) {
    // The registration copies both strings.
    let texts = eu4_harmony_core_base::guarded("localisation import", || converted(key).zip(converted(value)));
    if let Some((key, value)) = texts {
        KEPT.fetch_add(1, Ordering::Relaxed);
        let register = REGISTER_AT.get();
        let c = &*context;
        register(c.collection, key.as_ptr(), value.as_ptr(), c.line, version, c.replace);
    } else {
        LEFT.fetch_add(1, Ordering::Relaxed);
        let original = IMPORT_ORIGINAL.get();
        original(key, value, version, unused, context);
    }
}

/// Entries converted here, of them those with legacy escapes, entries left to
/// the game's conversion, and BOM-less UTF-8 localisation files wrapped.
pub(super) fn localisation_counts() -> (u64, u64, u64, u64) {
    (KEPT.load(Ordering::Relaxed), LEGACY.load(Ordering::Relaxed), LEFT.load(Ordering::Relaxed), BOMLESS_LOCALISATION.load(Ordering::Relaxed))
}

// ---------- script & binary lexers ----------

const TEXT_TOKEN: usize = 0x170e700;
/// Comment branch (`!`, `#`, `;`) recursive vtable call in `0x170e700`:
/// `mov rax, [rdi]; mov rcx, rdi; call [rax+8]; jmp 0x170ea71`.
const TEXT_COMMENT_TAIL: usize = 0x170e8bf;
/// Epilogue of `0x170e700` restoring `r13, rsi, r15, rbx, rbp`, releasing
/// `0x40` stack bytes, and popping `rdi`.
const TEXT_EPILOGUE: usize = 0x170ea71;
const BINARY_TOKEN: usize = 0x170ebf0;

static TEXT_ORIGINAL: Function<NextToken> = Function::new();
static BINARY_ORIGINAL: Function<NextToken> = Function::new();
static DECODED: AtomicU64 = AtomicU64::new(0);
static NORMALIZED: AtomicU64 = AtomicU64::new(0);
static BOM_SKIPPED: AtomicU64 = AtomicU64::new(0);

resume!(COMMENT_TAIL_RESUME: TEXT_TOKEN_AT = TEXT_TOKEN);

/// Unwinds `0x170e700`'s stack frame at the comment-line recursive call
/// (`0x170e8bf`) and tail-jumps directly to `TEXT_ORIGINAL` when the vtable
/// slot still points to `0x170e700`.
///
/// Vanilla `0x170e700` skips each `!`/`#`/`;` comment line by recursing through
/// `vtable + 8` (80 bytes per frame). With `text_token` hooked via
/// `#[called_by_game]` + `guarded`, every recursive comment line otherwise adds
/// a full Rust `catch_unwind` frame (~448–480 bytes per line), exhausting the
/// 4 MiB thread stack on script files containing thousands of consecutive
/// comment lines. Unwinding `0x170e700`'s frame and tail-jumping to
/// `TEXT_ORIGINAL` makes consecutive comment lines O(1) stack and avoids
/// re-entering `text_token` until the final token or EOF returns.
#[unsafe(naked)]
extern "C" fn comment_tail_stub() {
    std::arch::naked_asm!(
        "mov rcx, rdi",
        "mov rax, [rcx]",
        "mov rax, [rax + 8]",
        "mov r13, [rsp + 0x30]",
        "mov rsi, [rsp + 0x60]",
        "mov r15, [rsp + 0x20]",
        "mov rbx, [rsp + 0x50]",
        "mov rbp, [rsp + 0x58]",
        "add rsp, 0x40",
        "pop rdi",
        "cmp rax, qword ptr [rip + {text_token}]",
        "jne 2f",
        "mov rax, qword ptr [rip + {text_original}]",
        "2:",
        "jmp rax",
        text_token = sym TEXT_TOKEN_AT,
        text_original = sym TEXT_ORIGINAL,
    );
}

type NextToken = unsafe extern "C" fn(usize) -> i32;
type StreamReadBytes = unsafe extern "C" fn(usize, *mut u8, i32) -> u8;
type StreamSeek = unsafe extern "C" fn(usize, i32) -> u8;
type StreamPosition = unsafe extern "C" fn(usize) -> i64;

thread_local! {
    /// Recursion depth in `next_token`: `comment_tail_stub` eliminates the
    /// normal `0x170e700` comment-line recursion in O(1) stack, while this
    /// counter remains as a re-entrancy guard if any indirect or subclass
    /// vtable path re-enters `next_token_with` (preventing non-idempotent
    /// double normalization or duplicate BOM skips).
    static NEXT_TOKEN_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Advances past a leading UTF-8 BOM at offset 0 of a `CMemoryStream` or
/// `CFile` without disturbing line counts, putback state or EOF flags.
/// Alternate `CMemoryStream` vtable `0x1d92200` is used only for Steam Cloud
/// saves written by the game itself (no BOM) and is intentionally skipped.
unsafe fn skip_utf8_bom(stream: MemoryStream, mem_vtable: usize, file_vtable: usize) -> bool {
    if stream.last_char_raw() != 0 || stream.putback_raw() != 0 {
        return false;
    }
    let vtable = stream.vtable_raw();
    if vtable == 0 || (vtable != mem_vtable && vtable != file_vtable) {
        return false;
    }
    let addr = stream.addr();
    let Some(get_pos_ptr) = stream.vslot_raw(MemoryStream::POSITION_SLOT) else {
        return false;
    };
    let get_pos: StreamPosition = std::mem::transmute(get_pos_ptr);
    if get_pos(addr) != 0 {
        return false;
    }
    let Some(read_bytes_ptr) = stream.vslot_raw(MemoryStream::READ_BYTES_SLOT) else {
        return false;
    };
    let read_bytes: StreamReadBytes = std::mem::transmute(read_bytes_ptr);
    let mut buf = [0u8; 3];
    if read_bytes(addr, buf.as_mut_ptr(), 3) != 0 && buf == UTF8_BOM {
        return true;
    }
    let Some(seek_ptr) = stream.vslot_raw(MemoryStream::SEEK_SLOT) else {
        return false;
    };
    let seek: StreamSeek = std::mem::transmute(seek_ptr);
    if seek(addr, 0) == 0 {
        log_once!("unicode: stream seek(0) failed after non-BOM probe on stream {addr:#x}");
    }
    false
}

/// Single-byte formatting sigil checked byte-by-byte by vanilla `eu4.exe`
/// (`§` color, `£` icon, `¤` currency). Other valid UTF-8 characters (`ö`,
/// `é`, `·`, `—`, `…`, etc.) stay intact UTF-8 in script tokens because
/// `CTextLexer` also reads file paths handed to PhysFS (`PHYSFS_openRead` ->
/// `PHYSFS_utf8ToUtf16`) and zip lookups, where lone Windows-1252 bytes fail
/// to open files, while every Harmony text loop decodes UTF-8 characters via
/// `game_text::char_at`.
fn formatting_sigil(c: char) -> Option<u8> {
    match c {
        '§' => Some(0xa7),
        '£' => Some(0xa3),
        '¤' => Some(0xa4),
        _ => None,
    }
}

/// Whether valid UTF-8 `s` contains any formatting sigil (`§`, `£`, `¤`) that
/// needs narrowing to its single-byte game-text form.
fn has_utf8_formatting_sigil(s: &str) -> bool {
    s.chars().any(|c| formatting_sigil(c).is_some())
}

/// Replaces UTF-8 formatting sigils (`§`, `£`, `¤`) in valid UTF-8 `s` with
/// their single-byte game-text forms into `out` without heap allocation,
/// leaving every other UTF-8 sequence untouched.
fn normalize_sigils_into(s: &str, out: &mut [u8]) -> usize {
    let mut pos = 0;
    for c in s.chars() {
        match formatting_sigil(c) {
            Some(b) => {
                out[pos] = b;
                pos += 1;
            }
            None => {
                pos += c.encode_utf8(&mut out[pos..]).len();
            }
        }
    }
    pos
}

/// Normalizes a token's raw bytes into `out` without heap allocation,
/// returning `(written_len, was_legacy)` when the token changed: decodes
/// legacy three-byte escapes when present (narrowing UTF-8 payload bytes first
/// when needed) and narrows UTF-8 formatting sigils (`§`, `£`, `¤`) to their
/// single-byte forms while keeping other valid UTF-8 characters (such as
/// non-ASCII file paths like `countries/Grönhörn.txt`) intact.
fn normalize_token_into(bytes: &[u8], has_legacy: bool, has_sigil_lead: bool, out: &mut [u8], scratch: &mut [u8]) -> Option<(usize, bool)> {
    // Direct path: pure ASCII + legacy three-byte escapes (no >= 0x80 bytes).
    // `decode_legacy_into` emits single-byte Windows-1252 or UTF-8 directly via
    // `game_text::write_char`, so no UTF-8 validation or narrowing pass is needed.
    if has_legacy && !bytes.iter().any(|&b| b >= 0x80) {
        return decode_legacy_into(bytes, out).map(|len| (len, true));
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        if has_legacy {
            let narrowed_len = game_text::from_str_into(s, scratch);
            if let Some(decoded_len) = decode_legacy_into(&scratch[..narrowed_len], out) {
                return Some((decoded_len, true));
            }
        }
        if has_sigil_lead && has_utf8_formatting_sigil(s) {
            return Some((normalize_sigils_into(s, out), false));
        }
        return None;
    }
    if !has_legacy {
        return None;
    }
    let decoded_len = decode_legacy_into(bytes, scratch)?;
    if let Ok(s) = std::str::from_utf8(&scratch[..decoded_len]) {
        if has_utf8_formatting_sigil(s) {
            return Some((normalize_sigils_into(s, out), true));
        }
    }
    out[..decoded_len].copy_from_slice(&scratch[..decoded_len]);
    Some((decoded_len, true))
}

#[cfg(test)]
fn normalize_token(bytes: &[u8]) -> Option<(Vec<u8>, bool)> {
    let has_legacy = bytes.iter().any(|b| (0x10..=0x13).contains(b));
    let has_sigil_lead = bytes.contains(&0xc2);
    let mut out = vec![0u8; bytes.len()];
    let mut scratch = vec![0u8; bytes.len()];
    let (len, was_legacy) = normalize_token_into(bytes, has_legacy, has_sigil_lead, &mut out, &mut scratch)?;
    out.truncate(len);
    Some((out, was_legacy))
}

/// Scans a NUL-terminated token buffer in a single pass, returning its byte
/// length and whether it contains legacy escape markers (`0x10..=0x13`) or the
/// UTF-8 formatting-sigil lead byte (`0xC2`, lead byte of `§`/`£`/`¤`).
#[inline]
unsafe fn scan_token(text: *const u8) -> (usize, bool, bool) {
    let mut i = 0;
    let mut has_legacy = false;
    let mut has_sigil_lead = false;
    while i < TEXT_SIZE - 1 {
        let b = *text.add(i);
        if b == 0 {
            break;
        }
        if b == 0xc2 {
            has_sigil_lead = true;
        } else if (0x10..=0x13).contains(&b) {
            has_legacy = true;
        }
        i += 1;
    }
    (i, has_legacy, has_sigil_lead)
}

/// Decodes legacy escapes or normalizes UTF-8 formatting sigils in a finished
/// token's text, in place using stack buffers; the result is never longer than
/// the input.
#[inline(never)]
unsafe fn decode_token_slice(text: *mut u8, len: usize, has_legacy: bool, has_sigil_lead: bool) {
    let bytes = std::slice::from_raw_parts(text, len);
    let mut out = [0u8; TEXT_SIZE];
    let mut scratch = [0u8; TEXT_SIZE];
    if let Some((written, was_legacy)) = normalize_token_into(bytes, has_legacy, has_sigil_lead, &mut out[..len], &mut scratch[..len]) {
        if written <= len {
            std::ptr::copy_nonoverlapping(out.as_ptr(), text, written);
            *text.add(written) = 0;
            if was_legacy {
                DECODED.fetch_add(1, Ordering::Relaxed);
            } else {
                NORMALIZED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

unsafe fn next_token_with(lexer: usize, original: NextToken, skip_bom: bool) -> i32 {
    // A peeked token was decoded when it was read.
    let peeked = *((lexer + PEEKED) as *const u8) != 0;
    let outer = NEXT_TOKEN_DEPTH.with(|d| {
        let cur = d.get();
        d.set(cur + 1);
        cur == 0
    });
    struct DepthGuard;
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            NEXT_TOKEN_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
    let _guard = DepthGuard;

    // Outer `text_token` / `binary_token` already run under `#[called_by_game]`
    // (`guarded`), so inner helpers avoid redundant catch_unwind frames on every token.
    if outer && skip_bom && !peeked {
        let stream = *((lexer + LEXER_STREAM) as *const usize);
        if let Some(stream) = MemoryStream::from_addr(stream) {
            if stream.last_char_raw() == 0 && stream.putback_raw() == 0 {
                let m = eu4_harmony_core_native::hooked_memory();
                if skip_utf8_bom(stream, m.at(MemoryStream::VTABLE), m.at(MemoryStream::FILE_VTABLE)) {
                    BOM_SKIPPED.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    let result = original(lexer);
    if outer && result != 0 && !peeked {
        let text = (lexer + TEXT) as *mut u8;
        let (len, has_legacy, has_high) = scan_token(text);
        if has_legacy || has_high {
            decode_token_slice(text, len, has_legacy, has_high);
        }
    }
    result
}

#[called_by_game]
unsafe extern "C" fn text_token(lexer: usize) -> i32 {
    text_lexer::run_text_token(lexer, TEXT_ORIGINAL.get(), |l, orig| next_token_with(l, orig, true))
}

#[called_by_game]
unsafe extern "C" fn binary_token(lexer: usize) -> i32 {
    next_token_with(lexer, BINARY_ORIGINAL.get(), false)
}

/// Counts for the startup log: tokens with legacy escapes, tokens with UTF-8
/// formatting sigils normalized, and script streams whose leading UTF-8 BOM was
/// skipped.
pub(super) fn token_counts() -> (u64, u64, u64) {
    (DECODED.load(Ordering::Relaxed), NORMALIZED.load(Ordering::Relaxed), BOM_SKIPPED.load(Ordering::Relaxed))
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::replace(
            PARSE_LOCALISATION,
            "4c 89 4c 24 20 4c 89 44 24 18 48 89 54 24 10 48",
            "localisation YAML parser",
            parse_localisation as ParseLocalisation,
            &PARSE_LOCALISATION_ORIGINAL,
        ),
        Point::keep(
            0x16fc40fusize,
            "48 8b 02 80 38 ef 0f 85 d9 0f 00 00 80 78 01 bb 0f 85 cf 0f 00 00 80 78 02 bf 0f 85 c5 0f 00 00",
            "localisation YAML BOM check",
        ),
        Point::keep(0x16fc4d5usize, "49 8b 45 08 49 2b 45 00", "localisation YAML buffer length"),
        Point::replace(IMPORT, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "localisation entry import", import as Import, &IMPORT_ORIGINAL),
        Point::keep(REGISTER, "44 89 4c 24 20 4c 89 44 24 18 53 57 41 55 41 56", "localisation entry registration").recorded(REGISTER_AT.slot()),
        // How the import reads its context and calls the registration.
        Point::keep(0x16fd720usize, "48 8b 84 24 a0 00 00 00 48 8b 48 10 44 8b 08 0f b6 50 04 eb 2d", "localisation import context"),
        Point::replace(
            TEXT_TOKEN,
            "40 57 48 83 ec 40 80 b9 1c 02 00 00 01 48 8b f9 75 10 8b 41 10 c6 81 1c 02 00 00 00 48 83 c4 40 5f c3",
            "script lexer next token",
            text_token as NextToken,
            &TEXT_ORIGINAL,
        )
        .uses(&[PEEKED, LAST_RESULT]),
        Point::keep(0x170e722usize, "48 89 5c 24 50 48 8b 59 08 48 8b cb 48 89 6c 24 58 48 8b 03 ff 50 08", "script lexer prologue spills and stream read")
            .uses(&[LEXER_STREAM]),
        Point::keep(0x170e77cusize, "48 89 74 24 60 4c 89 6c 24 30 4c 89 7c 24 20", "script lexer callee-saved spills"),
        Point::jump(
            TEXT_COMMENT_TAIL,
            "48 8b 07 48 8b cf ff 50 08 e9 a4 01 00 00",
            "script lexer comment tail call",
            comment_tail_stub as *const () as usize,
            &COMMENT_TAIL_RESUME,
        ),
        Point::keep(TEXT_EPILOGUE, "4c 8b 6c 24 30 48 8b 74 24 60 4c 8b 7c 24 20 48 8b 5c 24 50 48 8b 6c 24 58 48 83 c4 40 5f c3", "script lexer epilogue"),
        Point::keep(0x171ee10usize, "0f b6 41 0c 48 8b d1 3c 0a 75 03 ff 41 08 80 79 0d 00", "memory stream last char and putback").uses(&[
            MemoryStream::LINE,
            MemoryStream::LAST_CHAR,
            MemoryStream::PUTBACK,
        ]),
        Point::keep(0x1710680usize, "40 53 48 83 ec 20 0f b6 41 0c 48 8b d9 3c 0a 75 03 ff 41 08 80 79 0d 00", "file stream last char and putback").uses(&[
            MemoryStream::LINE,
            MemoryStream::LAST_CHAR,
            MemoryStream::PUTBACK,
        ]),
        Point::method(MemoryStream::VTABLE, MemoryStream::READ_BYTES_SLOT, 0x171eed0, "memory stream ReadBytes"),
        Point::method(MemoryStream::VTABLE, MemoryStream::SEEK_SLOT, 0x171efb0, "memory stream Seek"),
        Point::method(MemoryStream::VTABLE, MemoryStream::POSITION_SLOT, 0x153d4a0, "memory stream GetPosition"),
        Point::method(MemoryStream::FILE_VTABLE, MemoryStream::READ_BYTES_SLOT, 0x17106f0, "file stream ReadBytes"),
        Point::method(MemoryStream::FILE_VTABLE, MemoryStream::SEEK_SLOT, 0x1710b00, "file stream Seek"),
        Point::replace(
            BINARY_TOKEN,
            "48 89 5c 24 20 55 56 57 48 8b ec 48 83 ec 40 48",
            "binary save lexer next token",
            binary_token as NextToken,
            &BINARY_ORIGINAL,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_escapes_with_and_without_shifted_bytes() {
        // 半 (U+534A): neither byte shifted.
        assert_eq!(decode_legacy(b"\x10\x4a\x53").unwrap(), "半".as_bytes());
        // A high byte 0x5B ('[') was lowered by 9, a low byte 0x20 raised by 0x0E.
        assert_eq!(decode_legacy(b"\x12\x00\x52").unwrap(), "\u{5b00}".as_bytes());
        assert_eq!(decode_legacy(b"\x11\x2e\x4e").unwrap(), "\u{4e20}".as_bytes());
        assert_eq!(decode_legacy(b"x\x10\x4a\x53y").unwrap(), "x半y".as_bytes());
    }

    #[test]
    fn decodes_legacy_pua_shifted_range_back_to_unicode() {
        // U+0101..=U+09FF was shifted up by 0xE000 into U+E101..=U+E9FF.
        // 0xE101 -> U+0101 ('ā'), 0xE141 -> U+0141 ('Ł'), 0xE9FF -> U+09FF.
        assert_eq!(decode_legacy(b"\x10\x01\xe1").unwrap(), "ā".as_bytes());
        assert_eq!(decode_legacy(b"\x10\x41\xe1").unwrap(), "Ł".as_bytes());
        assert_eq!(decode_legacy(b"\x10\xff\xe9").unwrap(), "\u{09ff}".as_bytes());
        // U+0160 ('Š') is in Windows-1252 (0x8A), so game_text stores its single byte.
        assert_eq!(decode_legacy(b"\x10\x60\xe1").unwrap(), game_text::from_str("Š"));
        // Shifted low byte (marker bit 0): U+0122 ('Ģ') -> 0xE122 -> low byte 0x22 + 0x0E = 0x30.
        assert_eq!(decode_legacy(b"\x11\x30\xe1").unwrap(), "Ģ".as_bytes());
        // Legacy escape with UTF-8-encoded Win-1252 payload bytes (as in .yml): U+0141 ('Ł') -> 0xE141 -> \x10 'A' 'á'.
        assert_eq!(normalize_token("\x10Aá".as_bytes()), Some(("Ł".as_bytes().to_vec(), true)));
        // Boundaries outside 0xE101..=0xE9FF remain untouched.
        assert_eq!(decode_legacy(b"\x10\x00\xe1").unwrap(), "\u{e100}".as_bytes());
        assert_eq!(decode_legacy(b"\x10\x00\xea").unwrap(), "\u{ea00}".as_bytes());
        // Plain UTF-8 PUA characters (no legacy escape marker) are untouched.
        assert_eq!(normalize_token("\u{e141}".as_bytes()), None);
    }

    #[test]
    fn text_without_escapes_or_with_a_cut_one_is_left() {
        assert_eq!(decode_legacy(b"plain"), None);
        assert_eq!(decode_legacy(b"cut\x10\x4a"), None);
    }

    #[test]
    fn a_token_is_decoded_in_place() {
        let mut lexer = vec![0u8; 0x220];
        let escaped = b"\x10\x4a\x53\x10\x4a\x53 x";
        lexer[TEXT..TEXT + escaped.len()].copy_from_slice(escaped);
        let text = unsafe { lexer.as_mut_ptr().add(TEXT) };
        let (len, has_legacy, has_high) = unsafe { scan_token(text) };
        assert!(has_legacy);
        assert!(!has_high);
        assert_eq!(len, escaped.len());
        unsafe { decode_token_slice(text, len, has_legacy, has_high) };
        let end = lexer[TEXT..].iter().position(|&b| b == 0).unwrap();
        assert_eq!(&lexer[TEXT..TEXT + end], "半半 x".as_bytes());
    }

    #[test]
    fn utf8_tokens_normalize_formatting_sigils_only_and_preserve_utf8_paths() {
        // UTF-8 formatting sigils (§, £, ¤) narrow to single bytes while
        // non-sigil UTF-8 characters (·, é, —, …, ö) remain valid UTF-8 so
        // PhysFS file paths stay openable and text loops decode them whole.
        let mut lexer = vec![0u8; 0x220];
        let utf8 = "路易·菲利普 §Yé—… £gold£ 10¤§!".as_bytes();
        lexer[TEXT..TEXT + utf8.len()].copy_from_slice(utf8);
        let text = unsafe { lexer.as_mut_ptr().add(TEXT) };
        let (len, has_legacy, has_high) = unsafe { scan_token(text) };
        assert!(!has_legacy);
        assert!(has_high);
        unsafe { decode_token_slice(text, len, has_legacy, has_high) };
        let end = lexer[TEXT..].iter().position(|&b| b == 0).unwrap();
        let expected = ["路易·菲利普 ".as_bytes(), b"\xa7Y", "é—… ".as_bytes(), b"\xa3gold\xa3 10\xa4\xa7!"].concat();
        assert_eq!(&lexer[TEXT..TEXT + end], expected.as_slice());
        assert_eq!(game_text::to_utf8(&lexer[TEXT..TEXT + end]), "路易·菲利普 §Yé—… £gold£ 10¤§!");

        // UTF-8 file paths with Latin-1 characters (e.g. `countries/Grönhörn.txt`)
        // must not be rewritten to Windows-1252 or PhysFS cannot open them.
        let mut path_lexer = vec![0u8; 0x220];
        let path = "countries/Grönhörn.txt".as_bytes();
        path_lexer[TEXT..TEXT + path.len()].copy_from_slice(path);
        let (plen, pleg, psig) = unsafe { scan_token(path_lexer.as_ptr().add(TEXT)) };
        assert_eq!((plen, pleg, psig), (path.len(), false, false));
        assert_eq!(normalize_token(path), None);

        // Non-sigil UTF-8 Win-1252 punctuation (·, —, …) stays valid UTF-8 too.
        assert_eq!(normalize_token("路易·菲利普—…".as_bytes()), None);

        // Pure ASCII needs no work in the hot-path scanner.
        let mut ascii = vec![0u8; 0x220];
        ascii[TEXT..TEXT + 10].copy_from_slice(b"government");
        let (alen, aleg, ahigh) = unsafe { scan_token(ascii.as_ptr().add(TEXT)) };
        assert_eq!((alen, aleg, ahigh), (10, false, false));

        // Pure CJK UTF-8 needs no work in the hot-path scanner.
        let mut cjk = vec![0u8; 0x220];
        let cjk_bytes = "朱祁镇".as_bytes();
        cjk[TEXT..TEXT + cjk_bytes.len()].copy_from_slice(cjk_bytes);
        let (clen, cleg, csig) = unsafe { scan_token(cjk.as_ptr().add(TEXT)) };
        assert_eq!((clen, cleg, csig), (cjk_bytes.len(), false, false));
        assert_eq!(normalize_token(cjk_bytes), None);
        // Supplementary-plane CJK (e.g. U+241FC) stays intact UTF-8.
        assert_eq!(normalize_token("陈𤇼".as_bytes()), None);
        // Raw Windows-1252 (invalid UTF-8) is left untouched.
        assert_eq!(normalize_token(b"J\xe1nos \xb7 \xa7Y"), None);
        // Cut legacy escape alongside UTF-8 accented letters does not narrow them.
        assert_eq!(normalize_token("Grönhörn\x10\x4a".as_bytes()), None);
    }

    #[test]
    fn mixed_legacy_escapes_and_utf8_win1252_both_convert() {
        // UTF-8 color code §Y + legacy escape 半.
        let mixed_color = b"\xc2\xa7Y\x10\x4a\x53";
        assert_eq!(normalize_token(mixed_color), Some((game_text::from_str("§Y半"), true)));
        // Legacy escape 半 + UTF-8 middle dot ·.
        let mixed_dot = b"\x10\x4a\x53\xc2\xb7";
        assert_eq!(normalize_token(mixed_dot), Some((game_text::from_str("半·"), true)));
        // Legacy escape whose payload bytes are UTF-8 of Win-1252 (as in .yml): U+5380 -> \x10 \x80 \x53.
        let utf8_escaped = "\x10\u{20ac}S".as_bytes();
        assert_eq!(normalize_token(utf8_escaped), Some(("\u{5380}".as_bytes().to_vec(), true)));
        // Invalid-UTF-8 raw legacy escape (`\x10\x80\x53` -> U+5380) combined with UTF-8 sigil or non-sigil.
        assert_eq!(normalize_token(b"\x10\x80\x53\xc2\xa7Y"), Some((["\u{5380}".as_bytes(), b"\xa7Y"].concat(), true)));
        assert_eq!(normalize_token(b"\x10\x80\x53\xc2\xb7"), Some(("\u{5380}·".as_bytes().to_vec(), true)));
    }

    #[test]
    fn recursive_comment_next_token_normalizes_only_once() {
        // Simulate 0x170e700 tail-recursing on comment lines: inner call writes
        // a genuinely non-idempotent payload — `\x12\x10\xf7` decodes once to
        // `\x10` (high = 0xf7 + 9 = 0, low = 0x10), forming `\x10JS` (`\x10\x4a\x53`)
        // alongside UTF-8 `§YGrönhörn`. A second pass would decode `\x10JS` into "半".
        unsafe extern "C" fn fake_comment_lexer(lexer: usize) -> i32 {
            let depth = NEXT_TOKEN_DEPTH.with(Cell::get);
            if depth < 3 {
                return next_token_with(lexer, fake_comment_lexer, false);
            }
            let raw = [b"\x12\x10\xf7JS".as_slice(), "§YGrönhörn".as_bytes()].concat();
            let text = (lexer + TEXT) as *mut u8;
            std::ptr::copy_nonoverlapping(raw.as_ptr(), text, raw.len());
            *text.add(raw.len()) = 0;
            1
        }
        let mut lexer = vec![0u8; 0x220];
        let res = unsafe { next_token_with(lexer.as_mut_ptr() as usize, fake_comment_lexer, false) };
        assert_eq!(res, 1);
        assert_eq!(NEXT_TOKEN_DEPTH.with(Cell::get), 0);
        let end = lexer[TEXT..].iter().position(|&b| b == 0).unwrap();
        assert_eq!(&lexer[TEXT..TEXT + end], [b"\x10JS\xa7Y".as_slice(), "Grönhörn".as_bytes()].concat().as_slice());
    }

    #[test]
    fn wraps_bomless_valid_utf8_localisation_only() {
        let plain = "l_english:\n KEY:0 \"值\"\n".as_bytes();
        let wrapped = wrap_bomless_utf8(plain).unwrap();
        assert!(wrapped.starts_with(&UTF8_BOM));
        assert_eq!(&wrapped[3..], plain);

        // Short (<3 byte) valid UTF-8 is wrapped too (avoiding OOB BOM read).
        assert_eq!(wrap_bomless_utf8(b"a"), Some(b"\xef\xbb\xbfa".to_vec()));

        let with_bom = [&UTF8_BOM[..], plain].concat();
        assert_eq!(wrap_bomless_utf8(&with_bom), None);
        assert_eq!(wrap_bomless_utf8(b""), None);
        assert_eq!(wrap_bomless_utf8(b"\xff"), None);
        assert_eq!(wrap_bomless_utf8(b"l_english:\n K:0 \"J\xe1nos\"\n"), None);
    }

    #[repr(C)]
    struct FakeStream {
        vtable: *const [usize; 17],
        line: i32,
        last_char: u8,
        putback: u8,
        _pad: u16,
        data: *const u8,
        len: usize,
        pos: usize,
    }

    unsafe extern "C" fn fake_read(stream: usize, dst: *mut u8, count: i32) -> u8 {
        let s = &mut *(stream as *mut FakeStream);
        let n = count.max(0) as usize;
        if s.pos + n > s.len {
            // Simulate CFile advancing partially on short reads.
            let avail = s.len.saturating_sub(s.pos);
            std::ptr::copy_nonoverlapping(s.data.add(s.pos), dst, avail);
            s.pos += avail;
            return 0;
        }
        std::ptr::copy_nonoverlapping(s.data.add(s.pos), dst, n);
        s.pos += n;
        1
    }

    unsafe extern "C" fn fake_seek(stream: usize, pos: i32) -> u8 {
        let s = &mut *(stream as *mut FakeStream);
        s.pos = pos.max(0) as usize;
        1
    }

    unsafe extern "C" fn fake_pos(stream: usize) -> i64 {
        let s = &*(stream as *const FakeStream);
        s.pos as i64
    }

    #[test]
    fn skips_leading_utf8_bom_and_rewinds_otherwise() {
        let mut vtable = [0usize; 17];
        vtable[MemoryStream::READ_BYTES_SLOT / 8] = fake_read as *const () as usize;
        vtable[MemoryStream::SEEK_SLOT / 8] = fake_seek as *const () as usize;
        vtable[MemoryStream::POSITION_SLOT / 8] = fake_pos as *const () as usize;
        let vt_addr = &raw const vtable as usize;

        let make =
            |bytes: &[u8]| FakeStream { vtable: &raw const vtable, line: 1, last_char: 0, putback: 0, _pad: 0, data: bytes.as_ptr(), len: bytes.len(), pos: 0 };

        let handle = |s: &mut FakeStream| MemoryStream::from_addr(&raw mut *s as usize).unwrap();

        // Stream with UTF-8 BOM advances to byte 3.
        let mut with_bom = make(b"\xef\xbb\xbfgovernment = monarchy");
        assert!(unsafe { skip_utf8_bom(handle(&mut with_bom), vt_addr, 0) });
        assert_eq!(with_bom.pos, 3);
        // Second call sees pos != 0 and does not touch the stream.
        assert!(!unsafe { skip_utf8_bom(handle(&mut with_bom), vt_addr, 0) });
        assert_eq!(with_bom.pos, 3);

        // Stream without BOM rewinds cleanly to 0.
        let mut no_bom = make(b"government = monarchy");
        assert!(!unsafe { skip_utf8_bom(handle(&mut no_bom), vt_addr, 0) });
        assert_eq!(no_bom.pos, 0);

        // Short (<3 byte) and empty streams rewind cleanly to 0 even after a partial read.
        let mut short = make(b"\xef\xbb");
        assert!(!unsafe { skip_utf8_bom(handle(&mut short), vt_addr, 0) });
        assert_eq!(short.pos, 0);

        let mut empty = make(b"");
        assert!(!unsafe { skip_utf8_bom(handle(&mut empty), vt_addr, 0) });
        assert_eq!(empty.pos, 0);

        // Exact 3-byte BOM-only stream advances to 3.
        let mut bom_only = make(b"\xef\xbb\xbf");
        assert!(unsafe { skip_utf8_bom(handle(&mut bom_only), vt_addr, 0) });
        assert_eq!(bom_only.pos, 3);

        // Non-zero last_char or putback short-circuits without touching stream.
        let mut already_read = make(b"\xef\xbb\xbfabc");
        already_read.last_char = b'x';
        assert!(!unsafe { skip_utf8_bom(handle(&mut already_read), vt_addr, 0) });
        assert_eq!(already_read.pos, 0);

        let mut putback = make(b"\xef\xbb\xbfabc");
        putback.putback = 1;
        assert!(!unsafe { skip_utf8_bom(handle(&mut putback), vt_addr, 0) });
        assert_eq!(putback.pos, 0);

        // Unrecognized vtable is ignored without touching position.
        let mut unknown = make(b"\xef\xbb\xbfabc");
        assert!(!unsafe { skip_utf8_bom(handle(&mut unknown), vt_addr + 8, vt_addr + 16) });
        assert_eq!(unknown.pos, 0);
    }

    #[test]
    fn text_original_is_pointer_sized_for_comment_tail_stub() {
        use std::sync::atomic::AtomicUsize;
        assert_eq!(std::mem::size_of::<Function<NextToken>>(), std::mem::size_of::<AtomicUsize>());
        assert_eq!(std::mem::align_of::<Function<NextToken>>(), std::mem::align_of::<AtomicUsize>());
        assert!(points().iter().any(|p| p.what == "script lexer comment tail call"));
    }

    #[cfg(not(miri))]
    #[test]
    fn comment_tail_stub_runs_in_constant_stack_preserves_registers_and_supports_fallback() {
        #[repr(C)]
        struct FakeLexer {
            vtable: *const [usize; 2],
            remaining: u32,
            fallback_hit: u32,
            fallback_rsp_mod16: u32,
        }

        // Mirrors 0x170e700's exact prologue, callee-saved register spills, and
        // jump into `comment_tail_stub` while clobbering every spilled register
        // to prove `comment_tail_stub` restores them all.
        #[unsafe(naked)]
        unsafe extern "C" fn fake_original_lexer(_lexer: usize) -> i32 {
            std::arch::naked_asm!(
                "push rdi",
                "sub rsp, 0x40",
                "mov rdi, rcx",
                "mov [rsp + 0x50], rbx",
                "mov [rsp + 0x58], rbp",
                "mov [rsp + 0x60], rsi",
                "mov [rsp + 0x30], r13",
                "mov [rsp + 0x20], r15",
                "mov ebx, 0x11111111",
                "mov ebp, 0x22222222",
                "mov esi, 0x33333333",
                "mov r13d, 0x44444444",
                "mov r15d, 0x55555555",
                "mov eax, dword ptr [rdi + 8]",
                "test eax, eax",
                "jz 2f",
                "dec eax",
                "mov dword ptr [rdi + 8], eax",
                "jmp {stub}",
                "2:",
                "mov r13, [rsp + 0x30]",
                "mov rsi, [rsp + 0x60]",
                "mov r15, [rsp + 0x20]",
                "mov rbx, [rsp + 0x50]",
                "mov rbp, [rsp + 0x58]",
                "add rsp, 0x40",
                "pop rdi",
                "mov eax, 7",
                "ret",
                stub = sym comment_tail_stub,
            );
        }

        // Alternate vtable +8 target verifying fallback dispatch (`jne 2f`) and
        // Windows x64 entry stack alignment (`rsp % 16 == 8`).
        #[unsafe(naked)]
        unsafe extern "C" fn fake_fallback_next(_lexer: usize) -> i32 {
            std::arch::naked_asm!("mov dword ptr [rcx + 12], 1", "mov rax, rsp", "and eax, 0xf", "mov dword ptr [rcx + 16], eax", "mov eax, 42", "ret",);
        }

        struct RestoreSlots {
            token_at: usize,
            original: usize,
        }
        impl Drop for RestoreSlots {
            fn drop(&mut self) {
                TEXT_TOKEN_AT.store(self.token_at, Ordering::Release);
                TEXT_ORIGINAL.slot().store(self.original, Ordering::Release);
            }
        }

        let _restore = RestoreSlots { token_at: TEXT_TOKEN_AT.load(Ordering::Acquire), original: TEXT_ORIGINAL.address() };
        const FAKE_HOOKED_ENTRY: usize = 0x1234_5678;
        TEXT_TOKEN_AT.store(FAKE_HOOKED_ENTRY, Ordering::Release);
        TEXT_ORIGINAL.slot().store(fake_original_lexer as *const () as usize, Ordering::Release);

        // Matched vtable +8 path: 25,000 consecutive comment iterations would
        // overflow the default 1 MiB Rust test-thread stack if not tail-jumped.
        let matched_vt = [0usize, FAKE_HOOKED_ENTRY];
        let mut matched_lexer = FakeLexer { vtable: &raw const matched_vt, remaining: 25_000, fallback_hit: 0, fallback_rsp_mod16: 0 };
        let res = unsafe { fake_original_lexer(&raw mut matched_lexer as usize) };
        assert_eq!(res, 7);
        assert_eq!(matched_lexer.remaining, 0);
        assert_eq!(matched_lexer.fallback_hit, 0);

        // Fallback vtable +8 path (`jne 2f`): jumps directly to alternate target
        // with proper x64 entry alignment (`rsp % 16 == 8`).
        let fallback_vt = [0usize, fake_fallback_next as *const () as usize];
        let mut fallback_lexer = FakeLexer { vtable: &raw const fallback_vt, remaining: 1, fallback_hit: 0, fallback_rsp_mod16: 0 };
        let fallback_res = unsafe { fake_original_lexer(&raw mut fallback_lexer as usize) };
        assert_eq!(fallback_res, 42);
        assert_eq!(fallback_lexer.remaining, 0);
        assert_eq!(fallback_lexer.fallback_hit, 1);
        assert_eq!(fallback_lexer.fallback_rsp_mod16, 8);
    }

    #[test]
    fn scan_and_normalize_handle_empty_max_len_and_mixed_invalid_escapes() {
        // Empty token and max-length token (TEXT_SIZE - 1 = 511 bytes without NUL).
        let empty = [0u8; TEXT_SIZE];
        assert_eq!(unsafe { scan_token(empty.as_ptr()) }, (0, false, false));

        let full = [b'a'; TEXT_SIZE];
        assert_eq!(unsafe { scan_token(full.as_ptr()) }, (TEXT_SIZE - 1, false, false));

        // Truncated legacy escape (0x10 at end) mixed with UTF-8 formatting
        // sigil ("§" = C2 A7): `decode_legacy_into` produces no escapes, so
        // `normalize_token_into` falls through to sigil normalization (`was_legacy == false`).
        let mut out = [0u8; 32];
        let mut scratch = [0u8; 32];
        let cut_legacy_utf8 = b"\xc2\xa7\x10";
        let res = normalize_token_into(cut_legacy_utf8, true, true, &mut out[..cut_legacy_utf8.len()], &mut scratch[..cut_legacy_utf8.len()]);
        assert_eq!(res, Some((2, false)));
        assert_eq!(&out[..2], b"\xa7\x10");

        // Invalid UTF-8 byte (0xFF) + valid legacy escape (`\x10\x4a\x53` = '半'):
        // after legacy decoding the buffer still contains invalid UTF-8 (0xFF),
        // so it returns the decoded bytes directly with `was_legacy == true`.
        let mixed_bad_utf8 = b"\xff\x10\x4a\x53";
        let res2 = normalize_token_into(mixed_bad_utf8, true, true, &mut out[..mixed_bad_utf8.len()], &mut scratch[..mixed_bad_utf8.len()]);
        assert_eq!(res2, Some((4, true)));
        let mut expected = vec![0xff];
        expected.extend_from_slice("半".as_bytes());
        assert_eq!(&out[..4], expected.as_slice());
    }
}
