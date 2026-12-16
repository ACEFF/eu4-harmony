//! Direct BMFont `.fnt` parser with cross-font caching (`0x1595570`).
//!
//! Large CJK mods map ~46 logical fonts (`standard_font`, `vic_18*`, `vic_22*`,
//! `vic_29*`, `vic_36*`, ...) onto a handful (~6) of `.fnt` files containing
//! ~21,000 `char` lines each (~950k–995k glyph definitions per startup).
//! Vanilla `0x1595570` re-opens and tokenizes each `.fnt` file through the
//! general script lexer (`0x170ada0` / `0x170e700`) and keyword table on every
//! font load (~1.45 s on Guixu, ~2.75 s on 2000 AD).
//!
//! `0x1595570` has a single caller (`0x15954fb` inside `0x15953c0`) and writes
//! only four things to `font`:
//! - `font + 0x960` (`lineHeight: i32`) and `font + 0x964` (`base: i32`);
//! - `font + 0x120[0..256]` (`*mut FontGlyph` allocated via `0x1a332d4(16)`);
//! - `font + 0x920` (kerning `unordered_map<u32, Kerning>` via `0x15a0890` and
//!   setting `glyph[first].kerned = 1`);
//! - above-0xFF glyphs handed to the Unicode module's shared glyph table.
//!
//! This speed-up parses each distinct `.fnt` path once with a direct byte
//! scanner, caches the immutable [`ParsedFnt`] by normalized virtual path, and
//! materializes subsequent fonts sharing that `.fnt` in microseconds. The
//! cache is cleared on world reset so post-startup reloads re-read disk and
//! parsed buffers are not retained after startup. Any missing file, `@` macro,
//! comment, multi-directive line, or duplicate/invalid character ID falls back
//! to native `0x1595570` so native diagnostic logs are preserved verbatim.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_heap;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::objects::{
    text::{FontGlyph, HighGlyph},
    BitmapFont, GraphicsContext,
};
use eu4_harmony_core_native::physfs;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

/// `0x1595570(font: *mut CBitmapFont)`: parses the font's `.fnt` file.
const LOAD_FNT: usize = 0x1595570;
/// Sole call site of `0x1595570`, inside `0x15953c0`.
const CALL_SITE: usize = 0x15954fb;
/// `unordered_map<u32, Kerning>::emplace(&map, &out_pair, &key_u32)`.
const KERNING_EMPLACE: usize = 0x15a0890;

/// Offset of the packed `(first, second, amount)` value inside an MSVC
/// `std::unordered_map<u32, Kerning>` node (`+0x10` is the `u32` key).
const KERNING_NODE_VAL: usize = 0x14;
const KERNING_NODE_KEY: usize = 0x10;
const KERNING_MAP_HEAD: usize = 0x08;
const KERNING_MAP_SIZE: usize = 0x10;

type LoadFntFn = unsafe extern "C" fn(usize);
type KerningEmplaceFn = unsafe extern "C" fn(usize, *mut [usize; 2], *const u32) -> *mut [usize; 2];

static ORIGINAL_LOAD_FNT: Function<LoadFntFn> = Function::new();
static KERNING_EMPLACE_FN: Function<KerningEmplaceFn> = Function::new();

pub type InstallHighGlyphs = fn(font: usize, path: &str, entries: &[HighGlyph], duplicates: u64);
pub type VerifyHighGlyphs = fn(font: usize, entries: &[HighGlyph]) -> bool;

static HIGH_GLYPH_HOOKS: OnceLock<(InstallHighGlyphs, VerifyHighGlyphs)> = OnceLock::new();

/// Registers the Unicode module's callbacks for installing and checking
/// pre-parsed above-0xFF glyphs without coupling `speed` to `text`.
pub fn set_high_glyph_hooks(install: InstallHighGlyphs, verify: VerifyHighGlyphs) {
    let _ = HIGH_GLYPH_HOOKS.set((install, verify));
}

/// Releases cached `.fnt` parse tables once startup completes or resets.
pub fn clear_cache() {
    FNT_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

pub const SPEED_UP: SpeedUp = SpeedUp::new("font-parse", "loading", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            LOAD_FNT,
            "48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41 57 48 8d ac 24 18",
            "bitmap font .fnt loader",
            load_fnt as LoadFntFn,
            &ORIGINAL_LOAD_FNT,
        ),
        Point::keep(CALL_SITE, "e8 70 00 00 00 83 3d d9 40 db 00 00", "font load calls .fnt loader"),
        Point::keep(
            0x15955d1usize,
            "48 8b 41 48 f3 0f 10 80 00 26 03 00 0f 2f 05 38 c0 82 00 72 0e 4c 39 a9 10 01 00 00 b8 00 01 00 00 75 05 b8 e0 00 00 00",
            "font .fnt loader selects base or HiDPI name",
        )
        .uses(&[BitmapFont::CONTEXT, GraphicsContext::INTERFACE_SCALE, BitmapFont::HIDPI_LEN, BitmapFont::HIDPI_NAME, BitmapFont::BASE_NAME]),
        Point::keep(
            0x1595b3ausize,
            "49 8d 8f 20 09 00 00 4c 8d 85 48 11 00 00 48 8d 55 88 e8 3f ad 00 00 48 8b 08 8b 85 40 11 00 00 89 41 14 49 8b 84 df 20 01 00 00 c6 40 0e 01",
            "font .fnt loader inserts kerning entry and marks glyph kerned",
        )
        .uses(&[BitmapFont::KERNING_MAP, KERNING_NODE_VAL, BitmapFont::OWN_GLYPHS]),
        Point::keep(0x159618cusize, "41 89 bf 60 09 00 00 41 89 9f 64 09 00 00", "font .fnt loader stores lineHeight and base")
            .uses(&[BitmapFont::LINE_HEIGHT, BitmapFont::BASE]),
        Point::keep(KERNING_EMPLACE, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48 89 7c 24 20 41 54", "font kerning map emplace")
            .recorded(KERNING_EMPLACE_FN.slot()),
    ]
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedFnt {
    line_height: Option<i32>,
    base: Option<i32>,
    low_glyphs: Box<[Option<FontGlyph>; 256]>,
    high_glyphs: Vec<HighGlyph>,
    high_duplicates: u64,
    kernings: Vec<(u8, u8, i16)>,
}

static FNT_CACHE: LazyLock<Mutex<HashMap<String, Option<Arc<ParsedFnt>>>>> = LazyLock::new(Default::default);

/// Parses a leading signed decimal integer matching C `atol` on plain decimal
/// literals; returns `None` on unexpected syntax so callers fall back safely.
#[inline]
fn parse_i32_strict(s: &[u8]) -> Option<i32> {
    if s.is_empty() {
        return None;
    }
    let (neg, digits) = match s[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() {
        return None;
    }
    let mut val: i64 = 0;
    for &b in digits {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
    }
    let signed = if neg { -val } else { val };
    i32::try_from(signed).ok()
}

/// Reads the next whitespace-delimited `key=value` field from `line`, advancing
/// `cursor`, and parses `value` as `i32`.
#[inline]
fn next_kv_i32(line: &[u8], cursor: &mut usize) -> Option<i32> {
    let n = line.len();
    while *cursor < n && line[*cursor].is_ascii_whitespace() {
        *cursor += 1;
    }
    if *cursor >= n {
        return None;
    }
    let start = *cursor;
    while *cursor < n && !line[*cursor].is_ascii_whitespace() {
        *cursor += 1;
    }
    let token = &line[start..*cursor];
    let eq = token.iter().position(|&b| b == b'=')?;
    let val = &token[eq + 1..];
    if val.is_empty() {
        // Tolerate `key= value` spacing (`key = value` returns `None` above so
        // native `0x1595570` handles it).
        while *cursor < n && line[*cursor].is_ascii_whitespace() {
            *cursor += 1;
        }
        let vstart = *cursor;
        while *cursor < n && !line[*cursor].is_ascii_whitespace() {
            *cursor += 1;
        }
        return parse_i32_strict(&line[vstart..*cursor]);
    }
    parse_i32_strict(val)
}

#[inline]
fn is_directive_token(tok: &[u8]) -> bool {
    matches!(tok, b"char" | b"common" | b"kerning") || tok.starts_with(b"char=") || tok.starts_with(b"common=") || tok.starts_with(b"kerning=")
}

/// Checks whether the unconsumed remainder of a `char`/`common`/`kerning` line
/// begins with another recognized directive (which native `0x1595570` would
/// parse on the same line because it only skips to `\n` after an unknown token).
#[inline]
fn remainder_starts_directive(rest: &[u8]) -> bool {
    let mut i = 0;
    while i < rest.len() && rest[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= rest.len() {
        return false;
    }
    let start = i;
    while i < rest.len() && !rest[i].is_ascii_whitespace() {
        i += 1;
    }
    is_directive_token(&rest[start..i])
}

/// Parses BMFont `.fnt` bytes into a [`ParsedFnt`], returning `None` if the
/// file contains macros (`@`), comments (`#`, `!`, `;`), duplicate/invalid low
/// IDs, multiple directives on one line, or any syntax outside the direct
/// parser so native `0x1595570` handles it.
fn parse_fnt_bytes(mut bytes: &[u8]) -> Option<ParsedFnt> {
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        bytes = &bytes[3..];
    }
    let mut line_height = None;
    let mut base = None;
    let mut low_glyphs = Box::new([None; 256]);
    let mut high_glyphs = Vec::new();
    let mut high_seen = HashSet::new();
    let mut high_duplicates = 0u64;
    let mut kernings = Vec::new();

    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let mut cursor = 0;
        while cursor < line.len() && line[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= line.len() {
            continue;
        }
        if matches!(line[cursor], b'@' | b'#' | b'!' | b';') {
            return None;
        }
        let kw_start = cursor;
        while cursor < line.len() && !line[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let kw = &line[kw_start..cursor];
        // Bail out conservatively if a `@` macro, comment (`#`, `!`, `;`), or
        // quote appears on a parsed line, or if a keyword is glued to `=`.
        match kw {
            b"char" => {
                if line[cursor..].iter().any(|&b| matches!(b, b'@' | b'#' | b'!' | b';' | b'"')) {
                    return None;
                }
                let id = next_kv_i32(line, &mut cursor)?;
                let x = next_kv_i32(line, &mut cursor)?;
                let y = next_kv_i32(line, &mut cursor)?;
                let width = next_kv_i32(line, &mut cursor)?;
                let mut height = next_kv_i32(line, &mut cursor)?;
                let x_offset = next_kv_i32(line, &mut cursor)?;
                let y_offset = next_kv_i32(line, &mut cursor)?;
                let advance = next_kv_i32(line, &mut cursor)?;
                let _page = next_kv_i32(line, &mut cursor)?;
                if remainder_starts_directive(&line[cursor..]) {
                    return None;
                }
                if id == 0x20 {
                    height = 0;
                }
                if id < 0 || id == 10 || id > 0x10_ffff {
                    return None;
                }
                let glyph = FontGlyph {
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
                let id_u32 = id as u32;
                if id_u32 < 0x100 {
                    let slot = &mut low_glyphs[id_u32 as usize];
                    if slot.is_some() {
                        // Let native code emit its "Duplicate character ID" log.
                        return None;
                    }
                    *slot = Some(glyph);
                } else if high_seen.insert(id_u32) {
                    high_glyphs.push(HighGlyph { scalar: id_u32, glyph });
                } else {
                    high_duplicates += 1;
                }
            }
            b"common" => {
                if line[cursor..].iter().any(|&b| matches!(b, b'@' | b'#' | b'!' | b';' | b'"')) {
                    return None;
                }
                let lh = next_kv_i32(line, &mut cursor)?;
                let b = next_kv_i32(line, &mut cursor)?;
                let _scale_w = next_kv_i32(line, &mut cursor)?;
                let _scale_h = next_kv_i32(line, &mut cursor)?;
                let _pages = next_kv_i32(line, &mut cursor)?;
                if remainder_starts_directive(&line[cursor..]) {
                    return None;
                }
                line_height = Some(lh);
                base = Some(b);
            }
            b"kerning" => {
                if line[cursor..].iter().any(|&b| matches!(b, b'@' | b'#' | b'!' | b';' | b'"')) {
                    return None;
                }
                let first = next_kv_i32(line, &mut cursor)?;
                let second = next_kv_i32(line, &mut cursor)?;
                let amount = next_kv_i32(line, &mut cursor)?;
                if remainder_starts_directive(&line[cursor..]) {
                    return None;
                }
                let first_byte = (first as u32 & 0xff) as u8;
                let second_byte = (second as u32 & 0xff) as u8;
                if low_glyphs[first_byte as usize].is_some() {
                    kernings.push((first_byte, second_byte, amount as i16));
                }
            }
            other if is_directive_token(other) => return None,
            _ => {}
        }
    }

    Some(ParsedFnt { line_height, base, low_glyphs, high_glyphs, high_duplicates, kernings })
}

unsafe fn font_fnt_path(font: usize) -> Option<String> {
    let graphics = *(font.wrapping_add(BitmapFont::CONTEXT) as *const usize);
    if graphics == 0 {
        return None;
    }
    let scale = *(graphics.wrapping_add(GraphicsContext::INTERFACE_SCALE) as *const f32);
    let hidpi_len = *(font.wrapping_add(BitmapFont::HIDPI_LEN) as *const usize);
    let name_offset = if scale >= 1.1 && hidpi_len != 0 { BitmapFont::HIDPI_NAME } else { BitmapFont::BASE_NAME };
    let bytes = game_string::text((font + name_offset) as *const u8);
    if bytes.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    Some(format!("{text}.fnt"))
}

/// Preserves original case for PhysFS ZIP archiver lookup (`0x19f9280` hashes
/// archive entries case-sensitively) while normalizing slashes.
fn physfs_virtual_path(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest.to_string();
    }
    s
}

fn load_or_parse(path: &str) -> Option<Arc<ParsedFnt>> {
    let key = physfs::normalize(path);
    {
        let cache = FNT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&key) {
            return cached.clone();
        }
    }
    let vpath = physfs_virtual_path(path);
    let parsed = physfs::read(&vpath).ok().and_then(|bytes| parse_fnt_bytes(&bytes)).map(Arc::new);
    let mut cache = FNT_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.insert(key, parsed.clone());
    parsed
}

unsafe fn materialize(font: usize, path: &str, parsed: &ParsedFnt) {
    if let Some(lh) = parsed.line_height {
        *(font.wrapping_add(BitmapFont::LINE_HEIGHT) as *mut i32) = lh;
    }
    if let Some(b) = parsed.base {
        *(font.wrapping_add(BitmapFont::BASE) as *mut i32) = b;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let table = font.wrapping_add(BitmapFont::OWN_GLYPHS) as *mut *mut FontGlyph;
    for (id, slot) in parsed.low_glyphs.iter().enumerate() {
        if let Some(glyph) = slot {
            if !(*table.add(id)).is_null() {
                continue;
            }
            let Ok(addr) = game_heap::new(&m, std::mem::size_of::<FontGlyph>()) else {
                continue;
            };
            if addr == 0 {
                continue;
            }
            let ptr = addr as *mut FontGlyph;
            ptr.write(*glyph);
            *table.add(id) = ptr;
        }
    }
    let kerning_emplace = KERNING_EMPLACE_FN.get();
    let kerning_map = font.wrapping_add(BitmapFont::KERNING_MAP);
    for &(first, second, amount) in &parsed.kernings {
        let gptr = *table.add(first as usize);
        if gptr.is_null() {
            continue;
        }
        let key = (u32::from(first) << 16) | u32::from(second);
        let mut out_pair = [0usize; 2];
        kerning_emplace(kerning_map, &raw mut out_pair, &raw const key);
        let node = out_pair[0];
        if node != 0 {
            let packed = (u32::from(amount as u16) << 16) | (u32::from(second) << 8) | u32::from(first);
            *(node.wrapping_add(KERNING_NODE_VAL) as *mut u32) = packed;
            (*gptr).kerned = 1;
        }
    }
    if !parsed.high_glyphs.is_empty() || parsed.high_duplicates != 0 {
        if let Some(&(install, _)) = HIGH_GLYPH_HOOKS.get() {
            let key = physfs::normalize(path);
            install(font, &key, &parsed.high_glyphs, parsed.high_duplicates);
        }
    }
}

unsafe fn verify_against_native(font: usize, parsed: &ParsedFnt) -> Result<(), String> {
    if let Some(lh) = parsed.line_height {
        let actual = *(font.wrapping_add(BitmapFont::LINE_HEIGHT) as *const i32);
        if actual != lh {
            return Err(format!("lineHeight fast={lh} game={actual}"));
        }
    }
    if let Some(b) = parsed.base {
        let actual = *(font.wrapping_add(BitmapFont::BASE) as *const i32);
        if actual != b {
            return Err(format!("base fast={b} game={actual}"));
        }
    }
    let mut kerned_firsts = [false; 256];
    let mut expected_kernings: HashMap<u32, u32> = HashMap::new();
    for &(first, second, amount) in &parsed.kernings {
        kerned_firsts[first as usize] = true;
        let key = (u32::from(first) << 16) | u32::from(second);
        let packed = (u32::from(amount as u16) << 16) | (u32::from(second) << 8) | u32::from(first);
        expected_kernings.insert(key, packed);
    }
    let table = font.wrapping_add(BitmapFont::OWN_GLYPHS) as *const *const FontGlyph;
    for (id, expected) in parsed.low_glyphs.iter().enumerate() {
        let actual_ptr = *table.add(id);
        match (expected, actual_ptr.is_null()) {
            (None, true) => {}
            (Some(exp), false) => {
                let mut exp_with_kern = *exp;
                if kerned_firsts[id] {
                    exp_with_kern.kerned = 1;
                }
                let mut act = *actual_ptr;
                // Native `0x1595570` writes bytes 0..=14; byte 15 (`page`) is uninitialized padding.
                act.page = 0;
                if act != exp_with_kern {
                    return Err(format!("glyph id={id} fast={exp_with_kern:?} game={act:?}"));
                }
            }
            (Some(_), true) => return Err(format!("glyph id={id} present in fast but null in game")),
            (None, false) => return Err(format!("glyph id={id} null in fast but present in game")),
        }
    }
    // Verify the native `std::unordered_map<u32, Kerning>` at `font + 0x920`.
    let kerning_map = font.wrapping_add(BitmapFont::KERNING_MAP);
    let head = *(kerning_map.wrapping_add(KERNING_MAP_HEAD) as *const usize);
    let native_size = *(kerning_map.wrapping_add(KERNING_MAP_SIZE) as *const usize);
    if native_size != expected_kernings.len() {
        return Err(format!("kerning count fast={} game={native_size}", expected_kernings.len()));
    }
    if head != 0 && native_size != 0 {
        let mut actual_kernings: HashMap<u32, u32> = HashMap::with_capacity(native_size);
        let mut node = *(head as *const usize);
        let mut steps = 0usize;
        while node != 0 && node != head && steps <= native_size {
            let key = *(node.wrapping_add(KERNING_NODE_KEY) as *const u32);
            let val = *(node.wrapping_add(KERNING_NODE_VAL) as *const u32);
            actual_kernings.insert(key, val);
            node = *(node as *const usize);
            steps += 1;
        }
        if actual_kernings != expected_kernings {
            return Err(format!("kerning map mismatch (fast={} game={})", expected_kernings.len(), actual_kernings.len()));
        }
    }
    if let Some(&(_, verify)) = HIGH_GLYPH_HOOKS.get() {
        if !verify(font, &parsed.high_glyphs) {
            return Err(format!("high glyphs mismatch (fast count={})", parsed.high_glyphs.len()));
        }
    }
    Ok(())
}

#[called_by_game]
unsafe extern "C" fn load_fnt(font: usize) {
    if font == 0 {
        ORIGINAL_LOAD_FNT.get()(font);
        return;
    }
    let Some(path) = font_fnt_path(font) else {
        ORIGINAL_LOAD_FNT.get()(font);
        return;
    };
    let Some(parsed) = load_or_parse(&path) else {
        ORIGINAL_LOAD_FNT.get()(font);
        return;
    };
    if speed::checked(&SPEED_UP) {
        ORIGINAL_LOAD_FNT.get()(font);
        let check = verify_against_native(font, &parsed);
        speed::compared(&SPEED_UP, check.is_ok(), || format!("font-parse {path}: {}", check.unwrap_err()));
        return;
    }
    materialize(font, &path, &parsed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_chars_space_height_high_ids_and_kernings() {
        let data = b"\xef\xbb\xbf\
info face=\"Test\" size=18\r\n\
common lineHeight=18 base=13 scaleW=256 scaleH=256 pages=1\r\n\
char id=32 x=10 y=20 width=4 height=12 xoffset=0 yoffset=18 xadvance=4 page=0 chnl=0\r\n\
char id=65 x=1 y=2 width=8 height=11 xoffset=-1 yoffset=3 xadvance=9 page=0\r\n\
char id=0 x=0 y=0 width=1 height=1 xoffset=0 yoffset=0 xadvance=1 page=0\r\n\
char id=55296 x=5 y=6 width=7 height=8 xoffset=0 yoffset=0 xadvance=7 page=0\r\n\
char id=20013 x=100 y=200 width=12 height=12 xoffset=0 yoffset=1 xadvance=12 page=0\r\n\
char id=20013 x=999 y=999 width=1 height=1 xoffset=0 yoffset=0 xadvance=1 page=0\r\n\
kerning first=65 second=32 amount=-2\r\n\
kerning first=65 second=32 amount=-5\r\n\
kerning first=99 second=32 amount=1\r\n";

        let parsed = parse_fnt_bytes(data).expect("valid .fnt");
        assert_eq!(parsed.line_height, Some(18));
        assert_eq!(parsed.base, Some(13));
        // Space (id=32) height is forced to 0 just like native 0x1595570.
        let space = parsed.low_glyphs[32].expect("space");
        assert_eq!(space.height, 0);
        assert_eq!(space.advance, 4);
        assert!(parsed.low_glyphs[0].is_some());
        let cap_a = parsed.low_glyphs[65].expect("A");
        assert_eq!(cap_a.x_offset, -1);
        assert_eq!(cap_a.advance, 9);
        assert_eq!(
            parsed.high_glyphs,
            vec![
                HighGlyph { scalar: 0xd800, glyph: FontGlyph { x: 5, y: 6, width: 7, height: 8, x_offset: 0, y_offset: 0, advance: 7, kerned: 0, page: 0 } },
                HighGlyph {
                    scalar: 20013,
                    glyph: FontGlyph { x: 100, y: 200, width: 12, height: 12, x_offset: 0, y_offset: 1, advance: 12, kerned: 0, page: 0 }
                },
            ]
        );
        assert_eq!(parsed.high_duplicates, 1);
        // Duplicate kerning preserves arrival order (last wins on emplace); kerning
        // for missing `first` glyph (99) is dropped just like native.
        assert_eq!(parsed.kernings, vec![(65, 32, -2), (65, 32, -5)]);
    }

    #[test]
    fn falls_back_on_edge_syntax_comments_macros_and_multi_directive_lines() {
        let dup = b"char id=65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0\n\
                    char id=65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0\n";
        assert!(parse_fnt_bytes(dup).is_none());

        for bad in [
            b"char id=10 x=0 y=0 width=1 height=1 xoffset=0 yoffset=0 xadvance=1 page=0\n".as_slice(),
            b"char id=-1 x=0 y=0 width=1 height=1 xoffset=0 yoffset=0 xadvance=1 page=0\n".as_slice(),
            b"char id=1114112 x=0 y=0 width=1 height=1 xoffset=0 yoffset=0 xadvance=1 page=0\n".as_slice(),
            b"@scale = 1\ncommon lineHeight=18 base=13 scaleW=256 scaleH=256 pages=1\n".as_slice(),
            b"# comment\ncommon lineHeight=18 base=13 scaleW=256 scaleH=256 pages=1\n".as_slice(),
            b"! bang comment\n".as_slice(),
            b"; semicolon comment\n".as_slice(),
            b"char id=65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0 # inline\n".as_slice(),
            b"char id=65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0 ! inline\n".as_slice(),
            b"char id=65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0 \"q\"\n".as_slice(),
            b"char id=65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5\n".as_slice(),
            b"char id = 65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0\n".as_slice(),
            b"char=1 id=65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0\n".as_slice(),
            b"char id=65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0 char id=66 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0\n".as_slice(),
        ] {
            assert!(parse_fnt_bytes(bad).is_none(), "expected fallback for {:?}", String::from_utf8_lossy(bad));
        }

        // `key= value` spacing is tolerated and kerning before its `char` is skipped.
        let spaced = b"kerning first=65 second=32 amount=-1\n\
                       char id= 65 x=1 y=2 width=3 height=4 xoffset=0 yoffset=0 xadvance=5 page=0\n";
        let parsed = parse_fnt_bytes(spaced).expect("key= value tolerated");
        assert!(parsed.low_glyphs[65].is_some());
        assert!(parsed.kernings.is_empty());
    }

    #[test]
    fn physfs_virtual_path_preserves_case_for_zip_lookup() {
        assert_eq!(physfs_virtual_path(r".\gfx\fonts\Arial12.fnt"), "gfx/fonts/Arial12.fnt");
        assert_eq!(physfs_virtual_path("/gfx/fonts/Main_16.fnt"), "gfx/fonts/Main_16.fnt");
    }
}
