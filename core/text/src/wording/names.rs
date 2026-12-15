//! People's names family name first where their culture writes them so (East
//! Asian and Manchu), when the player language asks for it, or where a mod
//! marks the family name with a leading `¿` (docs/game/countries/names.md).
//! The game always joins a person's given name, a space and their dynasty:
//! "Qizhen Zhu", "祁镇 朱". It does so for rulers, heirs and consorts in
//! 0xa4b2c0, which the court view, their tooltips and most messages use, in
//! place for the heir in the lines on what follows the ruler's death
//! (0x318870), and when naming generated leaders, advisors and envoys
//! (0x313f40, 0x868a20).
//!
//! The player language's template (`EU4HARMONY_NAME_FAMILY_FIRST`, with
//! `$FAMILY$` and `$GIVEN$`) words unmarked family-first names: a space left
//! between two Chinese, Japanese or Korean characters is dropped for Han,
//! Japanese, Korean and Vietnamese cultures ("朱祁镇", but "Zhu Qizhen"), and
//! kept for Manchu cultures ("爱新觉罗 努尔哈赤"). Older CJK mods prefix
//! surnames in `dynasty_names`, `leader_names` and country histories with `¿`
//! (0xBF) — without a trailing space for Han/Japanese/Korean surnames (`"¿朱"`)
//! and with a trailing space for Manchu/Mongol ones (`"¿爱新觉罗 "`). Marked
//! surnames are reordered for any culture by stripping `¿` and placing the
//! surname directly before the given name, keeping any trailing space on the
//! surname; `[...Dynasty.GetName]` (`0x5b9be0`) and the dynasty map mode
//! (`0x10a9be0`) strip the marker from standalone dynasty names without
//! touching `CDynasty` in memory so script triggers like `dynasty = "¿朱"` and
//! saves keep matching.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_base::lang;
use eu4_harmony_core_base::loc;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_loc::Language;

// A ruler, heir or consort: their given name (a `std::string`, regnal number
// included), their dynasty, whose name is a `std::string` at +8, and their
// culture.
use eu4_harmony_core_native::objects::campaign::person::{CULTURE, DYNASTY, DYNASTY_NAME, GIVEN_NAME};
/// A culture: its key as in common/cultures and its group; a group's key.
const CULTURE_KEY: usize = 0x48;
const CULTURE_GROUP: usize = 0x88;
const GROUP_KEY: usize = 0x38;

/// How a culture orders family and given names when the player language asks
/// for family-first wording (`EU4HARMONY_NAME_FAMILY_FIRST`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameOrder {
    /// Family name first, closing any space between two CJK characters
    /// ("朱祁镇", "Zhu Qizhen").
    FamilyFirstClosed,
    /// Family name first, keeping the space between family and given names
    /// ("爱新觉罗 努尔哈赤", "Aisin Gioro Nurhachi").
    FamilyFirstSpaced,
}

/// Culture groups whose people put their family name first without a CJK space,
/// the cultures in them that do not, cultures elsewhere that do, and cultures
/// that write family name first with a separating space (common/cultures).
const GROUPS: &[&str] = &["east_asian", "korean_g", "japanese_g"];
const EXCEPT: &[&str] = &["tibetan_new", "altaic_new", "zhuang_new"];
const CULTURES: &[&str] = &["vietnamese"];
const SPACED_CULTURES: &[&str] = &["manchu", "manchu_new"];

fn name_order(culture: &[u8], group: &[u8]) -> Option<NameOrder> {
    let listed = |list: &[&str], key: &[u8]| list.iter().any(|k| k.as_bytes() == key);
    if listed(SPACED_CULTURES, culture) {
        Some(NameOrder::FamilyFirstSpaced)
    } else if listed(CULTURES, culture) || (listed(GROUPS, group) && !listed(EXCEPT, culture)) {
        Some(NameOrder::FamilyFirstClosed)
    } else {
        None
    }
}

/// Family-first ordering for `culture` (`CCulture*`), if its culture writes
/// family name first.
fn culture_order(m: &Memory, culture: usize) -> Option<NameOrder> {
    if culture == 0 {
        return None;
    }
    let read = || -> eu4_harmony_core_base::Result<Option<NameOrder>> {
        let group = m.ptr(culture + CULTURE_GROUP)?;
        if group == 0 {
            return Ok(None);
        }
        Ok(name_order(&game_string::read(m, culture + CULTURE_KEY)?, &game_string::read(m, group + GROUP_KEY)?))
    };
    read().unwrap_or(None)
}

/// Family-first ordering for the person at `person`.
fn person_order(m: &Memory, person: usize) -> Option<NameOrder> {
    let culture = m.ptr(person + CULTURE).ok()?;
    culture_order(m, culture)
}

/// Drops each space that stands between two Chinese, Japanese or Korean
/// characters.
fn close_cjk_spaces(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let gap = |i: usize| chars[i] == ' ' && i > 0 && i + 1 < chars.len() && game_text::is_cjk(chars[i - 1]) && game_text::is_cjk(chars[i + 1]);
    (0..chars.len()).filter(|&i| !gap(i)).map(|i| chars[i]).collect()
}

/// `text` (game text) whose `family` carries a leading legacy `¿` marker put
/// in family-first order: strips the marker (and any stray marker on `given`),
/// keeps any trailing space authored on `family` (e.g. `"¿爱新觉罗 "`) when a
/// given name follows, and leaves any suffix after the name (such as
/// `" (Regent)"`) in place.
fn reordered_marked(text: &[u8], given: &[u8], family: &[u8]) -> Option<Vec<u8>> {
    let family_clean = game_text::strip_family_first_marker(family)?;
    let prefix = [given, b" ", family].concat();
    let rest = text.strip_prefix(prefix.as_slice())?;
    let given_clean = game_text::strip_family_first_marker(given).unwrap_or(given);
    let family_clean = if given_clean.is_empty() { trim_trailing_spaces(family_clean) } else { family_clean };
    Some([family_clean, given_clean, rest].concat())
}

/// Reorders a generated leader's or advisor's name when `family` carries the
/// legacy `¿` marker: `0x313f40` builds `given` with a trailing space before
/// appending `family`, so stripping that separator and the marker produces
/// `family + given`.
fn leader_marked_name(given_with_space: &[u8], family: &[u8]) -> Option<Vec<u8>> {
    let family_clean = game_text::strip_family_first_marker(family)?;
    let given = given_with_space.strip_suffix(b" ").unwrap_or(given_with_space);
    let given = game_text::strip_family_first_marker(given).unwrap_or(given);
    let family_clean = if given.is_empty() { trim_trailing_spaces(family_clean) } else { family_clean };
    Some([family_clean, given].concat())
}

fn trim_trailing_spaces(mut text: &[u8]) -> &[u8] {
    while let Some(trimmed) = text.strip_suffix(b" ") {
        text = trimmed;
    }
    text
}

/// Formats a dynasty name for standalone map display: strips a leading legacy
/// `¿` marker and any trailing spaces that served only to separate surname
/// from given name.
fn format_dynasty_map_name(src: &[u8]) -> &[u8] {
    match game_text::strip_family_first_marker(src) {
        Some(rest) => trim_trailing_spaces(rest),
        None => src,
    }
}

/// Writes `formatted` into a `count`-byte C string buffer, truncating on a
/// whole character boundary with room for a NUL terminator and zero-padding
/// the rest.
fn copy_dynasty_map_bytes(dst: &mut [u8], formatted: &[u8]) {
    if dst.is_empty() {
        return;
    }
    let max_bytes = dst.len() - 1;
    let copy_len = if formatted.len() > max_bytes { game_text::floor_boundary(formatted, max_bytes) } else { formatted.len() };
    dst[..copy_len].copy_from_slice(&formatted[..copy_len]);
    dst[copy_len..].fill(0);
}

/// Formats `family` and `given` (game text) in `language`'s family-first order
/// according to `order`; None when either part is empty or the language keeps
/// the game's order.
fn reordered_parts(language: Language, order: NameOrder, given: &[u8], family: &[u8]) -> Option<Vec<u8>> {
    if given.is_empty() || family.is_empty() {
        return None;
    }
    let (family, given) = (game_text::to_utf8(family), game_text::to_utf8(given));
    let family = family.trim();
    if family.is_empty() {
        return None;
    }
    let name = loc::framework_own(language, "EU4HARMONY_NAME_FAMILY_FIRST", &[("FAMILY", family), ("GIVEN", &given)])?;
    let name = match order {
        NameOrder::FamilyFirstClosed => close_cjk_spaces(&name),
        NameOrder::FamilyFirstSpaced => name,
    };
    Some(game_text::from_str(&name))
}

/// `text` (game text) with `given`, a space and `family` at its start put in
/// `language`'s family-first order; None when it does not start so or the
/// language keeps the game's order.
fn reordered(language: Language, order: NameOrder, text: &[u8], given: &[u8], family: &[u8]) -> Option<Vec<u8>> {
    let prefix = [given, b" ", family].concat();
    let rest = text.strip_prefix(prefix.as_slice())?;
    let name = reordered_parts(language, order, given, family)?;
    Some([name.as_slice(), rest].concat())
}

/// Reorders a generated leader, advisor or envoy name (`given_with_space` may
/// end with `" "` as in `0x313f40`, or have no trailing space as in `0x868a20`)
/// when `family` carries `¿` or `order` is family-first for `language`.
fn leader_reordered_name(language: Language, order: Option<NameOrder>, given_with_space: &[u8], family: &[u8]) -> Option<Vec<u8>> {
    if let Some(marked) = leader_marked_name(given_with_space, family) {
        return Some(marked);
    }
    let given = given_with_space.strip_suffix(b" ").unwrap_or(given_with_space);
    reordered_parts(language, order?, given, family)
}

type FullName = unsafe extern "C" fn(usize, *mut u8) -> *mut u8;

static ORIGINAL_FULL_NAME: Function<FullName> = Function::new();

/// A ruler's, heir's or consort's full name (0xa4b2c0): the game's, then
/// reordered.
#[called_by_game]
extern "C" fn full_name(person: usize, out: *mut u8) -> *mut u8 {
    let original = ORIGINAL_FULL_NAME.get();
    let out = unsafe { original(person, out) };
    eu4_harmony_core_base::guarded("full name", || {
        let reorder = || -> Option<()> {
            let m = eu4_harmony_core_native::memory()?;
            let dynasty = m.ptr(person + DYNASTY).ok()?;
            if dynasty == 0 {
                return None;
            }
            let family = game_string::read(m, dynasty + DYNASTY_NAME).ok()?;
            if family.is_empty() {
                return None;
            }
            let marked = game_text::strip_family_first_marker(&family).is_some();
            let order = if marked { None } else { Some(person_order(m, person)?) };
            let given = game_string::read(m, person + GIVEN_NAME).ok()?;
            let text = unsafe { game_string::text(out) };
            let name = if marked { reordered_marked(text, &given, &family)? } else { reordered(lang::player(), order?, text, &given, &family)? };
            unsafe { game_string::assign(out, &name) };
            Some(())
        };
        reorder();
    });
    out
}

/// Safely reads a byte slice from a game pointer/length pair, returning an
/// empty slice when `ptr` is null or `len` is zero (avoiding UB in
/// `std::slice::from_raw_parts` if the game passes a null empty buffer).
unsafe fn raw_bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

/// Where the heir's given name in the `std::string` `name` gets `suffix` (a
/// space and the dynasty): the heir's name in family-first order when their
/// dynasty is marked with `¿` or their culture writes it so, else the suffix
/// appended as the game does.
fn heir_name(name: *mut u8, suffix: *const u8, len: usize, heir: usize) {
    if name.is_null() {
        return;
    }
    unsafe {
        let suffix = raw_bytes(suffix, len);
        let reordered = (|| {
            let family = suffix.strip_prefix(b" ")?;
            let given = game_string::text(name);
            let text = [given, suffix].concat();
            if let Some(marked) = reordered_marked(&text, given, family) {
                return Some(marked);
            }
            let m = eu4_harmony_core_native::memory()?;
            let order = person_order(m, heir)?;
            reordered(lang::player(), order, &text, given, family)
        })();
        match reordered {
            Some(text) => game_string::assign(name, &text),
            None => game_string::append(name as usize, suffix),
        }
    }
}

/// Where a generated leader's, advisor's or envoy's given name in `name`
/// (`given + " "`) gets `family` appended (`0x3142f7`): reorders when `family`
/// carries the legacy `¿` marker or `culture` writes family name first, else
/// appends as the game does.
fn leader_name(name: *mut u8, family: *const u8, len: usize, culture: usize) {
    if name.is_null() {
        return;
    }
    unsafe {
        let family = raw_bytes(family, len);
        let order = eu4_harmony_core_native::memory().and_then(|m| culture_order(m, culture));
        let reordered = leader_reordered_name(lang::player(), order, game_string::text(name), family);
        match reordered {
            Some(text) => game_string::assign(name, &text),
            None => game_string::append(name as usize, family),
        }
    }
}

mid_hook! {
    /// Replaces `call append` (0x932f0) at `0x3142f7` in `0x313f40` where the
    /// leader, advisor or envoy family name (`rdx`, `r8` bytes) is appended to
    /// `rcx`; the culture (`CCulture*`) is in `r14`.
    LEADER_NAME_HOOK(ctx) -> Done = 0x3142fc => {
        leader_name(ctx.rcx as *mut u8, ctx.rdx as *const u8, ctx.r8, ctx.r14);
        Exit::Done
    }
}

/// Where a generated mercenary company leader's given name in `name` gets
/// `suffix` (`" " + family`) appended (`0x868c0f` in `0x868a20`): reorders
/// when `family` carries `¿` or `culture` writes family name first, else
/// appends as the game does.
fn merc_leader_name(name: *mut u8, suffix: *const u8, len: usize, culture: usize) {
    if name.is_null() {
        return;
    }
    unsafe {
        let suffix = raw_bytes(suffix, len);
        let reordered = (|| {
            let family = suffix.strip_prefix(b" ")?;
            let order = eu4_harmony_core_native::memory().and_then(|m| culture_order(m, culture));
            leader_reordered_name(lang::player(), order, game_string::text(name), family)
        })();
        match reordered {
            Some(text) => game_string::assign(name, &text),
            None => game_string::append(name as usize, suffix),
        }
    }
}

mid_hook! {
    /// Replaces `call append` (0x932f0) at `0x868c0f` in `0x868a20` where `" " +
    /// family` (`rdx`, `r8` bytes) is appended to `rcx`; the culture (`CCulture*`)
    /// is in `r14`.
    MERC_LEADER_NAME_HOOK(ctx) -> Done = 0x868c14 => {
        merc_leader_name(ctx.rcx as *mut u8, ctx.rdx as *const u8, ctx.r8, ctx.r14);
        Exit::Done
    }
}

type DynastyGetName = unsafe extern "C" fn(usize, *mut u8, usize) -> *mut u8;

static ORIGINAL_DYNASTY_GET_NAME: Function<DynastyGetName> = Function::new();

/// `[...Dynasty.GetName]` (`0x5b9be0`): runs the game's function, then strips a
/// leading legacy `¿` marker from the copied string. Any trailing space is kept
/// so mod templates like `[Root.Monarch.Dynasty.GetName][Root.Monarch.GetName]`
/// preserve the spacing in Manchu/Mongol surnames.
#[called_by_game]
extern "C" fn dynasty_get_name(dynasty: usize, out: *mut u8, arg: usize) -> *mut u8 {
    let original = ORIGINAL_DYNASTY_GET_NAME.get();
    let out = unsafe { original(dynasty, out, arg) };
    if out.is_null() {
        return out;
    }
    eu4_harmony_core_base::guarded("dynasty GetName", || {
        let should_strip = eu4_harmony_core_native::memory().and_then(|m| m.i32(arg + 0x20).ok()) == Some(0);
        if should_strip {
            unsafe {
                if let Some(clean) = game_text::strip_family_first_marker(game_string::text(out)) {
                    let clean = clean.to_vec();
                    game_string::assign(out, &clean);
                }
            }
        }
    });
    out
}

/// Replaces `strncpy(dst, src, count)` at `0x10ab97c` when building dynasty
/// map mode labels: reads past `count` so a leading `¿` marker is stripped
/// before truncating on a UTF-8 character boundary, trims trailing spaces so
/// single-character dynasties stay upright and centered, and always NUL-pads
/// the slot so `0xfd5b70`'s `strlen` never reads into uninitialized stack bytes.
unsafe fn copy_dynasty_map_name(dst: *mut u8, src: *const u8, count: usize) -> *mut u8 {
    if dst.is_null() || count == 0 {
        return dst;
    }
    let source = if src.is_null() { &[] } else { game_text::up_to_nul(src, count.saturating_add(64)) };
    let formatted = format_dynasty_map_name(source);
    copy_dynasty_map_bytes(std::slice::from_raw_parts_mut(dst, count), formatted);
    dst
}

mid_hook! {
    /// Replaces `call strncpy` (`0x1a4b410`) at `0x10ab97c` in `0x10a9be0`.
    DYNASTY_MAP_NAME_HOOK(ctx) -> Done = 0x10ab981 => {
        ctx.rax = unsafe { copy_dynasty_map_name(ctx.rcx as *mut u8, ctx.rdx as *const u8, ctx.r8) } as usize;
        Exit::Done
    }
}

macro_rules! heir_hook {
    ($hook:ident, $rva:expr) => {
        mid_hook! {
            /// Replaces `call append` (0x932f0) of the heir's given name in
            /// `rcx` with " " + dynasty (`rdx`, `r8` bytes); the heir is in `rbx`.
            $hook(ctx) -> Done = $rva => {
                heir_name(ctx.rcx as *mut u8, ctx.rdx as *const u8, ctx.r8, ctx.rbx);
                Exit::Done
            }
        }
    };
}

heir_hook!(HEIR_SUCCEEDS_HOOK, 0x31925c);
heir_hook!(HEIR_REGENCY_HOOK, 0x319329);

pub fn points() -> Vec<Point> {
    vec![
        Point::replace(0xa4b2c0usize, "48 89 5c 24 18 48 89 54 24 10 55 56 57 48 8b ec", "person's full name", full_name as FullName, &ORIGINAL_FULL_NAME),
        // How 0xa4b2c0 joins them: the given name, a space, the dynasty's name.
        Point::keep(0xa4b2dfusize, "48 8d 51 28", "person given name"),
        Point::keep(0xa4b44cusize, "48 8b 57 68 48 83 c2 08", "person dynasty name"),
        Point::keep(0xa4b468usize, "66 c7 45 b8 20 00", "person name separator"),
        Point::keep(0x280abausize, "48 8b 41 60", "person culture"),
        Point::keep(0x27e8a7usize, "4c 8d 76 48", "culture key"),
        Point::keep(0x280952usize, "48 8b 91 88 00 00 00", "culture group"),
        Point::keep(0x27ca3cusize, "48 8d 71 38", "culture group key"),
        // The ruler's death lines: the heir (rbx) was the given name's owner.
        Point::keep(0x3191fausize, "48 8b cb", "heir for the death lines"),
        Point::keep(0x319252usize, "48 8d 4c 24 40", "heir name for succession"),
        Point::mid_hook(0x319257usize, "e8 94 a0 d7 ff", "heir name and dynasty for succession", &HEIR_SUCCEEDS_HOOK),
        Point::keep(0x31931fusize, "48 8d 4c 24 40", "heir name for regency"),
        Point::mid_hook(0x319324usize, "e8 c7 9f d7 ff", "heir name and dynasty for regency", &HEIR_REGENCY_HOOK),
        // Generated leaders, advisors and envoys (0x313f40): given + " " gets family appended; culture is in r14.
        Point::keep(0x313f68usize, "4d 8b f0", "generated leader culture saved"),
        Point::keep(0x3142causize, "49 8b d6 e8 be f1 47 00", "generated leader culture lookup"),
        Point::keep(0x3142f2usize, "48 8d 4c 24 30", "generated leader given name"),
        Point::mid_hook(0x3142f7usize, "e8 f4 ef d7 ff", "generated leader family name append", &LEADER_NAME_HOOK),
        // Generated mercenary company leaders (0x868a20): given gets " " + family appended; culture is in r14.
        Point::keep(0x868a49usize, "4c 8b f1", "mercenary leader culture saved"),
        Point::keep(0x868b61usize, "49 8b d6 48 8d 8b 28 25 00 00 e8 20 a9 f2 ff", "mercenary leader culture lookup"),
        Point::keep(0x868c0busize, "48 8d 4d e0", "mercenary leader given name"),
        Point::mid_hook(0x868c0fusize, "e8 dc a6 82 ff", "mercenary leader family name append", &MERC_LEADER_NAME_HOOK),
        // `[...Dynasty.GetName]` scope property.
        Point::replace(
            0x5b9be0usize,
            "41 83 78 20 00 48 8b c2 75 28 48 83 79 20 10 48",
            "dynasty GetName localisation property",
            dynasty_get_name as DynastyGetName,
            &ORIGINAL_DYNASTY_GET_NAME,
        ),
        // Dynasty map mode labels (0x10a9be0): dynasty name copied into the 45-byte map label slot.
        Point::keep(0x10ab959usize, "49 8d 57 08", "dynasty map label source").uses(&[DYNASTY_NAME]),
        Point::keep(0x10ab976usize, "41 b8 2d 00 00 00", "dynasty map label capacity"),
        Point::mid_hook(0x10ab97cusize, "e8 8f fa 99 00", "dynasty map label copy", &DYNASTY_MAP_NAME_HOOK),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn east_asian_and_manchu_cultures_put_the_family_first() {
        assert_eq!(name_order(b"chihan", b"east_asian"), Some(NameOrder::FamilyFirstClosed));
        assert_eq!(name_order(b"korean", b"korean_g"), Some(NameOrder::FamilyFirstClosed));
        assert_eq!(name_order(b"japanese", b"japanese_g"), Some(NameOrder::FamilyFirstClosed));
        assert_eq!(name_order(b"vietnamese", b"southeastasian_group"), Some(NameOrder::FamilyFirstClosed));
        assert_eq!(name_order(b"manchu", b"evenks"), Some(NameOrder::FamilyFirstSpaced));
        assert_eq!(name_order(b"manchu_new", b"east_asian"), Some(NameOrder::FamilyFirstSpaced));
        assert_eq!(name_order(b"tibetan_new", b"east_asian"), None);
        assert_eq!(name_order(b"khmer", b"southeastasian_group"), None);
        assert_eq!(name_order(b"hungarian", b"carpathian"), None);
        assert_eq!(name_order(b"english", b"british"), None);
    }

    #[test]
    fn chinese_puts_the_family_first_and_closes_the_gap_between_characters() {
        let chinese = Language::SimpChinese;
        assert_eq!(reordered(chinese, NameOrder::FamilyFirstClosed, b"Qizhen Zhu", b"Qizhen", b"Zhu").as_deref(), Some(&b"Zhu Qizhen"[..]));
        let cjk = game_text::from_str("祁镇 朱");
        let (given, family) = (game_text::from_str("祁镇"), game_text::from_str("朱"));
        assert_eq!(reordered(chinese, NameOrder::FamilyFirstClosed, &cjk, &given, &family), Some(game_text::from_str("朱祁镇")));
        // Manchu keeps the space between family and given names.
        let manchu = game_text::from_str("充善 爱新觉罗");
        assert_eq!(
            reordered(chinese, NameOrder::FamilyFirstSpaced, &manchu, &game_text::from_str("充善"), &game_text::from_str("爱新觉罗")),
            Some(game_text::from_str("爱新觉罗 充善"))
        );
        // A regency's title after the name stays where it is.
        assert_eq!(reordered(chinese, NameOrder::FamilyFirstClosed, b"Qizhen Zhu (Regent)", b"Qizhen", b"Zhu").as_deref(), Some(&b"Zhu Qizhen (Regent)"[..]));
        assert_eq!(reordered(chinese, NameOrder::FamilyFirstClosed, b"Qizhen", b"Qizhen", b"Zhu"), None);
        assert_eq!(reordered(Language::English, NameOrder::FamilyFirstClosed, b"Qizhen Zhu", b"Qizhen", b"Zhu"), None);
    }

    #[test]
    fn legacy_inverted_question_mark_reorders_and_strips_the_marker() {
        // Han surname without trailing space.
        let (given, family) = (game_text::from_str("元璋"), game_text::from_str("¿朱"));
        let full = game_text::from_str("元璋 ¿朱");
        assert_eq!(reordered_marked(&full, &given, &family), Some(game_text::from_str("朱元璋")));
        // Regnal numeral and regency suffix stay attached in order.
        let (given_num, full_regent) = (game_text::from_str("元璋 II"), game_text::from_str("元璋 II ¿朱 (摄政)"));
        assert_eq!(reordered_marked(&full_regent, &given_num, &family), Some(game_text::from_str("朱元璋 II (摄政)")));
        // Manchu/Mongol surname with deliberate trailing space keeps that space.
        let (manchu_given, manchu_family) = (game_text::from_str("努尔哈赤"), game_text::from_str("¿爱新觉罗 "));
        let manchu_full = game_text::from_str("努尔哈赤 ¿爱新觉罗 ");
        assert_eq!(reordered_marked(&manchu_full, &manchu_given, &manchu_family), Some(game_text::from_str("爱新觉罗 努尔哈赤")));
        // Stray marker on the given name is stripped too.
        let (stray_given, stray_family) = (game_text::from_str("¿季犛"), game_text::from_str("¿胡"));
        let stray_full = game_text::from_str("¿季犛 ¿胡");
        assert_eq!(reordered_marked(&stray_full, &stray_given, &stray_family), Some(game_text::from_str("胡季犛")));
        // Empty given name drops any trailing space on the marked surname.
        assert_eq!(reordered_marked(&game_text::from_str(" ¿爱新觉罗 "), b"", &manchu_family), Some(game_text::from_str("爱新觉罗")));
        // Unmarked surnames return None so the culture-based path handles them.
        assert_eq!(reordered_marked(&game_text::from_str("祁镇 朱"), &game_text::from_str("祁镇"), &game_text::from_str("朱")), None);
    }

    #[test]
    fn generated_leaders_reorder_marked_and_family_first_cultures() {
        // Legacy `¿` works for any culture and any player language.
        assert_eq!(
            leader_reordered_name(Language::English, None, &game_text::from_str("尚烈 "), &game_text::from_str("¿朱")),
            Some(game_text::from_str("朱尚烈"))
        );
        assert_eq!(
            leader_reordered_name(Language::English, None, &game_text::from_str("哈剌 旭烈兀 "), &game_text::from_str("¿苏伦 赤那 ")),
            Some(game_text::from_str("苏伦 赤那 哈剌 旭烈兀"))
        );
        assert_eq!(leader_marked_name(&game_text::from_str("尚烈"), &game_text::from_str("¿朱")), Some(game_text::from_str("朱尚烈")));
        assert_eq!(leader_marked_name(&game_text::from_str("¿季犛 "), &game_text::from_str("¿胡")), Some(game_text::from_str("胡季犛")));
        assert_eq!(leader_marked_name(b"", &game_text::from_str("¿爱新觉罗 ")), Some(game_text::from_str("爱新觉罗")));
        assert_eq!(leader_marked_name(&game_text::from_str("尚烈 "), &game_text::from_str("朱")), None);

        // Unmarked East Asian / Manchu leaders reorder under CJK player languages.
        assert_eq!(
            leader_reordered_name(Language::SimpChinese, Some(NameOrder::FamilyFirstClosed), &game_text::from_str("长芳 "), &game_text::from_str("袁")),
            Some(game_text::from_str("袁长芳"))
        );
        assert_eq!(
            leader_reordered_name(Language::SimpChinese, Some(NameOrder::FamilyFirstClosed), &game_text::from_str("长芳"), &game_text::from_str("袁")),
            Some(game_text::from_str("袁长芳"))
        );
        assert_eq!(leader_reordered_name(Language::SimpChinese, Some(NameOrder::FamilyFirstClosed), b"Changfang ", b"Yuan"), Some(b"Yuan Changfang".to_vec()));
        assert_eq!(
            leader_reordered_name(Language::SimpChinese, Some(NameOrder::FamilyFirstSpaced), &game_text::from_str("塔克世 "), &game_text::from_str("爱新觉罗")),
            Some(game_text::from_str("爱新觉罗 塔克世"))
        );
        // Unmarked trailing-space surname does not produce a double space.
        assert_eq!(
            leader_reordered_name(Language::SimpChinese, Some(NameOrder::FamilyFirstSpaced), &game_text::from_str("充善 "), &game_text::from_str("爱新觉罗 ")),
            Some(game_text::from_str("爱新觉罗 充善"))
        );
        assert_eq!(
            leader_reordered_name(Language::SimpChinese, Some(NameOrder::FamilyFirstClosed), &game_text::from_str("祁镇 "), &game_text::from_str("朱 ")),
            Some(game_text::from_str("朱祁镇"))
        );
        // Legacy `¿` takes precedence on Manchu cultures too without adding a second space.
        assert_eq!(
            leader_reordered_name(
                Language::SimpChinese,
                Some(NameOrder::FamilyFirstSpaced),
                &game_text::from_str("努尔哈赤 "),
                &game_text::from_str("¿爱新觉罗 ")
            ),
            Some(game_text::from_str("爱新觉罗 努尔哈赤"))
        );
        assert_eq!(
            leader_reordered_name(Language::English, Some(NameOrder::FamilyFirstSpaced), &game_text::from_str("努尔哈赤 "), &game_text::from_str("¿爱新觉罗 ")),
            Some(game_text::from_str("爱新觉罗 努尔哈赤"))
        );
        // Non-family-first cultures or English player language stay given-first.
        assert_eq!(leader_reordered_name(Language::SimpChinese, None, &game_text::from_str("亚诺什 "), &game_text::from_str("匈雅提")), None);
        assert_eq!(
            leader_reordered_name(Language::English, Some(NameOrder::FamilyFirstClosed), &game_text::from_str("长芳 "), &game_text::from_str("袁")),
            None
        );
    }

    #[test]
    fn dynasty_map_name_strips_marker_and_trailing_space() {
        assert_eq!(format_dynasty_map_name(&game_text::from_str("¿朱")), game_text::from_str("朱"));
        assert_eq!(format_dynasty_map_name(&game_text::from_str("¿爱新觉罗 ")), game_text::from_str("爱新觉罗"));
        assert_eq!(format_dynasty_map_name(b"von Habsburg"), b"von Habsburg");
        // A 45-byte slot truncates on a UTF-8 boundary and always stays NUL-terminated.
        let long = game_text::from_str("¿爱新觉罗博尔济吉特乌拉那拉叶赫那拉");
        let mut slot = [0xAAu8; 45];
        copy_dynasty_map_bytes(&mut slot, format_dynasty_map_name(&long));
        assert_eq!(slot[44], 0);
        let nul = slot.iter().position(|&b| b == 0).unwrap();
        assert_eq!(nul, 42);
        assert_eq!(std::str::from_utf8(&slot[..nul]).unwrap(), "爱新觉罗博尔济吉特乌拉那拉叶");
    }

    #[test]
    fn raw_bytes_and_copy_dynasty_map_name_guard_null_and_empty_inputs() {
        assert_eq!(unsafe { raw_bytes(std::ptr::null(), 0) }, b"");
        assert_eq!(unsafe { raw_bytes(std::ptr::null(), 8) }, b"");
        let sample = b"abc";
        assert_eq!(unsafe { raw_bytes(sample.as_ptr(), 0) }, b"");
        assert_eq!(unsafe { raw_bytes(sample.as_ptr(), 3) }, b"abc");

        assert!(unsafe { copy_dynasty_map_name(std::ptr::null_mut(), c"Zhu".as_ptr().cast(), 16) }.is_null());
        let mut slot = [0xAAu8; 8];
        assert_eq!(unsafe { copy_dynasty_map_name(slot.as_mut_ptr(), c"Zhu".as_ptr().cast(), 0) }, slot.as_mut_ptr());
        assert_eq!(slot, [0xAAu8; 8]);
        assert_eq!(unsafe { copy_dynasty_map_name(slot.as_mut_ptr(), std::ptr::null(), slot.len()) }, slot.as_mut_ptr());
        assert_eq!(slot, [0u8; 8]);
    }
}
