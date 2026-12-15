//! Simplified Chinese pinyin search for the game's four single-player search
//! boxes (docs/game/interface/search.md):
//!
//! - **Find / Goto box** (`0x1141e00`, shared by in-game, lobby and nudge):
//!   six-tier ranking (literal exact, literal substring, pinyin exact, pinyin
//!   prefix, pinyin substring, vanilla Levenshtein fallback). In exact-match
//!   mode (`exact != 0`), drops misses and sorts the remaining hits.
//! - **Diplomacy country list** (`0xefc38f`), **Ledger country filter**
//!   (`0x11989ba`) and **Message settings search** (`0x825aa2`): fall back to
//!   pinyin matching when the game's byte substring search (`0x17061a0`) misses.
//!
//! Active only when the player language is Simplified Chinese.
use super::{
    pinyin::{self, MatchKind},
    strings,
};
use eu4_harmony_core_base::{called_by_game, lang};
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_loc::Language;

const GOTO_SEARCH: usize = 0x1141e00;
const DIPLO_FIND_CALL: usize = 0xefc38f;
const DIPLO_AFTER: usize = 0xefc394;
const LEDGER_FIND_CALL: usize = 0x11989ba;
const LEDGER_AFTER: usize = 0x11989bf;
const MSG_FIND_CALL: usize = 0x825aa2;
const MSG_AFTER: usize = 0x825aa7;

const LIST_END: usize = 0x08;
const LIST_HAS_EXACT: usize = 0x18;
const ENTRY_SIZE: usize = 0x90;
const ENTRY_AREA_KEY: usize = 0x10;
const ENTRY_DISPLAY_NAME: usize = 0x30;
const ENTRY_NORMALIZED_NAME: usize = 0x50;
const ENTRY_DYNAMIC_NAME: usize = 0x70;

type GotoSearch = unsafe extern "C" fn(*mut GotoSearchList, *const u8, u8);
static ORIGINAL_GOTO_SEARCH: Function<GotoSearch> = Function::new();

#[repr(C)]
struct GotoEntry {
    score: i32,
    province_id: i32,
    tag: [u8; 8],
    area_key: [u8; game_string::OBJECT],
    display_name: [u8; game_string::OBJECT],
    normalized_name: [u8; game_string::OBJECT],
    normalized_dynamic_name: [u8; game_string::OBJECT],
}

#[repr(C)]
struct GotoSearchList {
    begin: *mut GotoEntry,
    end: *mut GotoEntry,
    cap: *mut GotoEntry,
    has_exact_match: u8,
}

const _: () = {
    assert!(std::mem::size_of::<GotoEntry>() == ENTRY_SIZE);
    assert!(std::mem::offset_of!(GotoEntry, score) == 0);
    assert!(std::mem::offset_of!(GotoEntry, area_key) == ENTRY_AREA_KEY);
    assert!(std::mem::offset_of!(GotoEntry, display_name) == ENTRY_DISPLAY_NAME);
    assert!(std::mem::offset_of!(GotoEntry, normalized_name) == ENTRY_NORMALIZED_NAME);
    assert!(std::mem::offset_of!(GotoEntry, normalized_dynamic_name) == ENTRY_DYNAMIC_NAME);
    assert!(std::mem::offset_of!(GotoSearchList, end) == LIST_END);
    assert!(std::mem::offset_of!(GotoSearchList, has_exact_match) == LIST_HAS_EXACT);
};

fn normalize_query(raw: &[u8]) -> Vec<u8> {
    let mut out = raw.to_vec();
    out.make_ascii_lowercase();
    let len = strings::fold(&mut out);
    out.truncate(len);
    out
}

fn byte_find(haystack: &[u8], pos: usize, needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() || pos > haystack.len() - needle.len() {
        return None;
    }
    if needle.is_empty() {
        return Some(pos);
    }
    haystack[pos..].windows(needle.len()).position(|w| w == needle).map(|off| pos + off)
}

/// Scores one goto-box candidate (`(score, is_exact)`), returning `None` for
/// misses in exact mode.
fn score_goto_entry(
    display: &[u8],
    normalized: &[u8],
    dynamic: &[u8],
    raw_query: &[u8],
    norm_query: &[u8],
    pinyin_query: &mut pinyin::Query,
    exact: bool,
) -> (Option<i32>, bool) {
    if display == raw_query {
        return (Some(-6), true);
    }
    if normalized == norm_query {
        return (Some(-5), true);
    }
    if (exact || norm_query.len() > 2) && byte_find(normalized, 0, norm_query).is_some() {
        return (Some(-4), false);
    }
    if let Some(kind) = pinyin_query.match_target(normalized) {
        let score = match kind {
            MatchKind::Exact => -3,
            MatchKind::Prefix => -2,
            MatchKind::Substring => -1,
        };
        return (Some(score), false);
    }
    if exact {
        return (None, false);
    }
    let mut dist = pinyin::levenshtein(normalized, norm_query);
    if !dynamic.is_empty() {
        dist = dist.min(pinyin::levenshtein(dynamic, norm_query).saturating_add(1));
    }
    (Some(dist), false)
}

#[called_by_game]
unsafe extern "C" fn goto_search(list: *mut GotoSearchList, raw_query_str: *const u8, exact: u8) {
    let raw_query = game_string::text(raw_query_str);
    if lang::player() != Language::SimpChinese || raw_query.is_empty() {
        ORIGINAL_GOTO_SEARCH.get()(list, raw_query_str, exact);
        return;
    }

    let norm_query = normalize_query(raw_query);
    let mut pinyin_query = pinyin::Query::new(&norm_query, true);
    (*list).has_exact_match = 0;

    let begin = (*list).begin;
    let count = ((*list).end as usize).saturating_sub(begin as usize) / ENTRY_SIZE;
    if count == 0 {
        return;
    }

    let exact_mode = exact != 0;
    let mut write = 0usize;
    for read in 0..count {
        let entry = begin.add(read);
        let (score, is_exact) = score_goto_entry(
            game_string::text((*entry).display_name.as_ptr()),
            game_string::text((*entry).normalized_name.as_ptr()),
            game_string::text((*entry).normalized_dynamic_name.as_ptr()),
            raw_query,
            &norm_query,
            &mut pinyin_query,
            exact_mode,
        );
        if let Some(score) = score {
            (*entry).score = score;
            if is_exact {
                (*list).has_exact_match = 1;
            }
            if write != read {
                std::ptr::copy_nonoverlapping(entry, begin.add(write), 1);
            }
            write += 1;
        } else {
            for field in [
                (*entry).normalized_dynamic_name.as_mut_ptr(),
                (*entry).normalized_name.as_mut_ptr(),
                (*entry).display_name.as_mut_ptr(),
                (*entry).area_key.as_mut_ptr(),
            ] {
                game_string::destroy(field);
            }
        }
    }
    (*list).end = begin.add(write);
    if write > 1 {
        std::slice::from_raw_parts_mut(begin, write).sort_by_key(|e| e.score);
    }
}

fn find_in_bytes(haystack: &[u8], pos: usize, needle: &[u8], simplified_chinese: bool, ignore_query_spaces: bool) -> isize {
    if let Some(at) = byte_find(haystack, pos, needle) {
        return at as isize;
    }
    if simplified_chinese && pos == 0 && !needle.is_empty() && pinyin::match_text(haystack, needle, ignore_query_spaces).is_some() {
        return 0;
    }
    -1
}

unsafe fn find_raw(haystack: *const u8, hlen: usize, pos: usize, needle: *const u8, nlen: usize, ignore_spaces: bool) -> isize {
    let h = if hlen == 0 || haystack.is_null() { &[] } else { std::slice::from_raw_parts(haystack, hlen) };
    let n = if nlen == 0 || needle.is_null() { &[] } else { std::slice::from_raw_parts(needle, nlen) };
    find_in_bytes(h, pos, n, lang::player() == Language::SimpChinese, ignore_spaces)
}

/// Replaces a 5-byte `call 0x17061a0` site. The caller already placed args
/// 1..4 in `rcx`, `rdx`, `r8`, `r9` and arg 5 (`needle_len`) at `[rsp + 0x20]`.
macro_rules! find_hook {
    ($hook:ident, $after:expr => $ignore_spaces:expr) => {
        mid_hook! {
            $hook(ctx) -> Done = $after => {
                let nlen = unsafe { *(ctx.stack_addr(0x20) as *const usize) };
                ctx.rax = unsafe { find_raw(ctx.rcx as *const u8, ctx.rdx, ctx.r8, ctx.r9 as *const u8, nlen, $ignore_spaces) } as usize;
                Exit::Done
            }
        }
    };
}

find_hook!(DIPLO_FIND_HOOK, DIPLO_AFTER => true);
find_hook!(LEDGER_FIND_HOOK, LEDGER_AFTER => true);
find_hook!(MSG_FIND_HOOK, MSG_AFTER => false);

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::replace(
            GOTO_SEARCH,
            "48 89 5c 24 08 44 88 44 24 18 55 56 57 41 54 41 55 41 56 41 57 48",
            "goto box search",
            goto_search as GotoSearch,
            &ORIGINAL_GOTO_SEARCH,
        ),
        Point::keep(0x1141eabusize, "49 8b 77 08 4d 8b 37", "goto search list begin and end").uses(&[LIST_END]),
        Point::keep(0x1141f54usize, "41 c6 47 18 01", "goto search list has exact match").uses(&[LIST_HAS_EXACT]),
        Point::keep(0x1141f88usize, "48 81 ef 90 00 00 00", "goto search entry stride").uses(&[ENTRY_SIZE]),
        Point::keep(0x114207cusize, "42 c7 04 37 fd ff ff ff", "goto search entry score at offset 0"),
        Point::keep(0x1144d8busize, "48 8d 4b 10 e8 cc 08 f5 fe", "goto search entry area key").uses(&[ENTRY_AREA_KEY]),
        Point::keep(0x1142041usize, "49 8d 4e 30", "goto search entry display name").uses(&[ENTRY_DISPLAY_NAME]),
        Point::keep(0x1142099usize, "49 8d 5e 50", "goto search entry normalized name").uses(&[ENTRY_NORMALIZED_NAME]),
        Point::keep(0x11421a1usize, "49 8d 4e 70", "goto search entry dynamic name").uses(&[ENTRY_DYNAMIC_NAME]),
        Point::mid_hook(DIPLO_FIND_CALL, "e8 0c 9e 80 00", "diplomacy country search substring", &DIPLO_FIND_HOOK),
        Point::keep(DIPLO_AFTER, "83 f8 ff 75 3f", "diplomacy country search result check"),
        Point::mid_hook(LEDGER_FIND_CALL, "e8 e1 d7 56 00", "ledger country search substring", &LEDGER_FIND_HOOK),
        Point::keep(LEDGER_AFTER, "48 8b f0 c1 ee 1f 40 80 f6 01", "ledger country search result check"),
        Point::mid_hook(MSG_FIND_CALL, "e8 f9 06 ee 00", "message settings search substring", &MSG_FIND_HOOK),
        Point::keep(MSG_AFTER, "83 f8 ff 74 0a", "message settings search result check"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::game_text;

    fn gt(s: &str) -> Vec<u8> {
        game_text::from_str(s)
    }

    fn score_one(display: &[u8], normalized: &[u8], dynamic: &[u8], query: &[u8], exact: bool) -> (Option<i32>, bool) {
        let nq = normalize_query(query);
        let mut pq = pinyin::Query::new(&nq, true);
        score_goto_entry(display, normalized, dynamic, query, &nq, &mut pq, exact)
    }

    #[test]
    fn goto_scoring_ranks_all_six_tiers_in_order() {
        let q = gt("beijing");
        let nq = normalize_query(&q);
        let mut pq = pinyin::Query::new(&nq, true);
        let cases = [
            (&gt("beijing"), &gt("beijing"), true),
            (&gt("Beijing"), &gt("beijing"), true),
            (&gt("New Beijing"), &gt("new beijing"), false),
            (&gt("北京"), &gt("北京"), false),
            (&gt("北京城"), &gt("北京城"), false),
            (&gt("新北京"), &gt("新北京"), false),
            (&gt("上海"), &gt("上海"), false),
        ];
        let scores: Vec<i32> = cases
            .iter()
            .map(|(d, n, expect_exact)| {
                let (s, ex) = score_goto_entry(d, n, b"", &q, &nq, &mut pq, false);
                assert_eq!(ex, *expect_exact);
                s.unwrap()
            })
            .collect();
        assert!(scores.windows(2).all(|w| w[0] < w[1]), "expected strictly ascending scores: {scores:?}");
        assert!(scores[5] < 0 && scores[6] >= 0);
    }

    #[test]
    fn goto_exact_mode_keeps_hits_drops_misses_and_handles_edge_cases() {
        let q = gt("bj");
        assert!(score_one(&gt("Bja"), &gt("bja"), b"", &q, true).0 < score_one(&gt("北京"), &gt("北京"), b"", &q, true).0);
        assert!(score_one(&gt("北京"), &gt("北京"), b"", &q, true).0 < score_one(&gt("保加利亚"), &gt("保加利亚"), b"", &q, true).0);
        assert_eq!(score_one(&gt("上海"), &gt("上海"), b"", &q, true).0, None);
        // Short fuzzy ASCII query matches pinyin without letting stray Latin substrings cut ahead.
        assert!(score_one(&gt("北京"), &gt("北京"), b"", &q, false).0.unwrap() < 0);
        assert!(score_one(&gt("Abjure"), &gt("abjure"), b"", &q, false).0.unwrap() >= 0);
        // 1-2 byte normalized exact match sets exact flag and beats pinyin.
        assert_eq!(score_one(&gt("Wu"), &gt("wu"), b"", &gt("wu"), false), (Some(-5), true));
        // Folded ü -> u in normalize_query still matches lv readings (both Win-1252 and raw UTF-8).
        assert_eq!(score_one(&gt("吕贝克"), &gt("吕贝克"), b"", &gt("lübeike"), true), (Some(-3), false));
        assert_eq!(score_one(&gt("吕贝克"), &gt("吕贝克"), b"", "lübeike".as_bytes(), true), (Some(-3), false));
        assert_eq!(normalize_query("Grönhörn".as_bytes()), b"gronhorn");
        // Whitespace-only query misses in exact mode and falls back to Levenshtein in fuzzy mode.
        assert_eq!(score_one(&gt("北京"), &gt("北京"), b"", b"   ", true), (None, false));
        assert!(score_one(&gt("北京"), &gt("北京"), b"", b"   ", false).0.unwrap() >= 0);
        // Hidden secondary dynamic name is only used by vanilla Levenshtein fallback.
        assert!(score_one(&gt("科斯坦丁尼耶"), &gt("科斯坦丁尼耶"), &gt("君士坦丁堡"), &gt("jsddb"), false).0.unwrap() >= 0);
    }

    #[test]
    fn filter_box_helper_matches_pinyin_only_in_simplified_chinese() {
        assert_eq!(find_in_bytes(&gt("大明"), 0, b"dm", true, true), 0);
        assert_eq!(find_in_bytes(&gt("大明"), 0, b"da ming", true, true), 0);
        assert_eq!(find_in_bytes(&gt("大明"), 0, b"dm", false, true), -1);
        // Non-zero pos does not fall back to pinyin; empty needle follows vanilla find semantics.
        assert_eq!(find_in_bytes(&gt("大明"), 1, b"dm", true, true), -1);
        assert_eq!(find_in_bytes(b"abc", 2, b"", true, true), 2);
        assert_eq!(find_in_bytes(b"abc", 4, b"", true, true), -1);
        assert_eq!(find_in_bytes(b"france", 0, b"anc", false, true), 2);
        assert_eq!(find_in_bytes(&gt("当我们的军队到达目的地时"), 0, b"mdd", true, false), 0);
        assert_eq!(find_in_bytes(&gt("当我们的军队到达目的地时"), 0, b"xyz", true, false), -1);
    }
}
