//! War overview (`waroverview`) sorting and header repairs:
//!
//! 1. **Unstable participant ordering** (`CWarOverview::SortParticipants`, `0x1492f90`):
//!    sorts the `"us"` and `"them"` `listBoxType` display lists (`[listbox + 0xe0]`)
//!    using twelve recursive linked-list merge sorts (`0x1496e40`..`0x1497520`) and
//!    merge helpers (`0x1498040`..`0x1498a60`), called on every daily interface
//!    refresh (`0x8339f0` -> `0x1490320`) as well as on column header clicks
//!    (`0x1492790`). All twelve vanilla merge helpers have two defects:
//!    - **Anti-stable tie-breaking**: merging `left` and `right` picks `left` only
//!      on a strict comparison (`<` / `>`) and picks `right` on equality, reversing
//!      every equal-key run on every sort. Tied participants (for example 0%
//!      participation, 0.0 war exhaustion, or identical stability) flip back and
//!      forth every day.
//!    - **Asymmetric war-leader check**: each merge helper checks only
//!      `left->is_war_leader` (`+0x258`) and never `right->is_war_leader`,
//!      violating strict weak ordering so a war leader placed in the right half can
//!      drop below non-leader participants.
//!
//! 2. **Misspelled enemy war-exhaustion header button** (`CWarOverview::OnClick`, `0x1492790`):
//!    `interface/waroverview.gui`, `CWarOverview`'s constructor (`0x148eb00`), and
//!    its tooltip handler (`0x14934f0`) all use `"sort_them_war_exhaustion"`
//!    (`0x1d89580`), but the click handler at `0x149299f` compares against
//!    `"sort_them_war_exhaThemtion"` (`0x1d897a0`), so clicking the enemy
//!    war-exhaustion sort button does nothing. Repointing the `lea rdx, [rip+...]`
//!    at `0x149299f` to `0x1d89580` restores the click handler.
//!
//! 3. **Unstable battle list ordering** (`CWarOverview::SortBattles`, `0x1493220`):
//!    sorts the `"battles"` `listBoxType` in `waroverview_battles` (`overview + 0x40`)
//!    with twelve recursive linked-list merge sorts (`0x14975c0`..`0x1497f20`) and
//!    merge helpers (`0x1498b40`..`0x1499460`) that suffer from the same anti-stable
//!    tie-breaking defect, reversing tied battles (same type, win/loss result,
//!    warscore, numbers, or name) on every sort.
//!
//! Replacing `0x1492f90` and `0x1493220` with deterministic total-order sorts keeps
//! war leaders pinned first, preserves each column's vanilla direction, and breaks
//! ties deterministically (country name then tag index for participants;
//! chronological `battle_index` for battles) (docs/game/diplomacy/peace.md).
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::{
    game_string,
    memory::Memory,
    objects::{campaign::Tag, GuiWindow, Province, ProvinceGeometry},
    points::{Function, GameFunction, Point},
};
use std::cmp::Ordering;

/// `CWarOverview::SortParticipants(overview, is_us)`.
const SORT_PARTICIPANTS: usize = 0x1492f90;
/// `CWarOverview::SortBattles(overview)`.
const SORT_BATTLES: usize = 0x1493220;
/// `CCountryManager::GetCountryName(&tag, 0, 0, 0) -> std::string*`.
const COUNTRY_NAME: GameFunction<4> = GameFunction::at(0x2892a0);

/// Click-handler `lea rdx, [rip+...]` that loads `"sort_them_war_exhaThemtion"`
/// instead of `"sort_them_war_exhaustion"` (`0x1d89580`).
const THEM_WAR_EXHAUSTION_BUTTON_LEA: usize = 0x149299f;
const THEM_WAR_EXHAUSTION_BUTTON_NAME: usize = 0x1d89580;

/// `CWarOverview` field offsets.
const OVERVIEW_WINDOW: usize = 0x30;
const OVERVIEW_BATTLES_WINDOW: usize = 0x40;
const US_SORT_COLUMN: usize = 0x3a0;
const US_SORT_REVERSE: usize = 0x3a4;
const THEM_SORT_COLUMN: usize = 0x3a8;
const THEM_SORT_REVERSE: usize = 0x3ac;
const BATTLE_SORT_COLUMN: usize = 0x3b0;
const BATTLE_SORT_REVERSE: usize = 0x3b4;

/// `listBoxType` (`0x1d90ea0`) display-list and layout offsets.
const LIST_BOX_CLASS: usize = 0x1d90ea0;
const LIST_BOX_HEAD: usize = 0xe0;
const LIST_BOX_TAIL: usize = 0xe8;
const LIST_BOX_LAYOUT: usize = 0xd8;
const LIST_BOX_LAYOUT_FN: usize = 0x1531850;

/// Doubly-linked node offsets in `[listbox + LIST_BOX_HEAD]`.
const NODE_ITEM: usize = 0x00;
const NODE_PREV: usize = 0x08;
const NODE_NEXT: usize = 0x10;

/// Offsets from the participant `entry + 0x38` list-item subobject stored at `[node + 0]`.
const ITEM_TAG: usize = 0x30;
const ITEM_WAR_ENTHUSIASM: usize = 0x118;
const ITEM_WAR_EXHAUSTION: usize = 0x178;
const ITEM_STABILITY: usize = 0x1c0;
const ITEM_ECONOMY: usize = 0x1e8;
const ITEM_PARTICIPATION: usize = 0x210;
const ITEM_IS_WAR_LEADER: usize = 0x258;

/// Offsets from the battle `entry + 0x38` list-item subobject (`waroverview_battleItem`)
/// stored at `[node + 0]`, and into its referenced `CBattleResult`.
const BATTLE_PTR: usize = 0x18;
const BATTLE_WON: usize = 0x21;
const BATTLE_NUMBERS: usize = 0x28;
const BATTLE_SCORE: usize = 0x48;
const BATTLE_INDEX: usize = 0x54;
const BATTLE_RESULT_PROVINCE: usize = 0x110;
const BATTLE_RESULT_NAME: usize = 0x118;

/// Upper bound on rows walked in one list to guard against corrupted cycles.
const MAX_LIST_ENTRIES: usize = 10_000;

type SortParticipantsFn = unsafe extern "C" fn(usize, u8);
type SortBattlesFn = unsafe extern "C" fn(usize);

static ORIGINAL_SORT_PARTICIPANTS: Function<SortParticipantsFn> = Function::new();
static ORIGINAL_SORT_BATTLES: Function<SortBattlesFn> = Function::new();

/// The repair as the world reset sees it ([`super::REPAIRS`]): it counts
/// nothing.
pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParticipantSortColumn {
    Name,
    WarEnthusiasm,
    WarExhaustion,
    Stability,
    Economy,
    Participation,
}

impl ParticipantSortColumn {
    fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Name),
            1 => Some(Self::WarEnthusiasm),
            2 => Some(Self::WarExhaustion),
            3 => Some(Self::Stability),
            4 => Some(Self::Economy),
            5 => Some(Self::Participation),
            _ => None,
        }
    }

    fn metric_offset(self) -> Option<usize> {
        match self {
            Self::Name => None,
            Self::WarEnthusiasm => Some(ITEM_WAR_ENTHUSIASM),
            Self::WarExhaustion => Some(ITEM_WAR_EXHAUSTION),
            Self::Stability => Some(ITEM_STABILITY),
            Self::Economy => Some(ITEM_ECONOMY),
            Self::Participation => Some(ITEM_PARTICIPATION),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParticipantEntry {
    node: usize,
    is_war_leader: bool,
    name: Vec<u8>,
    tag_index: i16,
    metric: i32,
    original_index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BattleSortColumn {
    Index,
    Type,
    Name,
    Numbers,
    Score,
    Result,
}

impl BattleSortColumn {
    fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Index),
            1 => Some(Self::Type),
            2 => Some(Self::Name),
            3 => Some(Self::Numbers),
            4 => Some(Self::Score),
            5 => Some(Self::Result),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BattleEntry {
    node: usize,
    battle_index: i32,
    is_land: bool,
    name: Vec<u8>,
    numbers: Vec<u8>,
    score: i32,
    won: bool,
    original_index: usize,
}

fn compare_participants(a: &ParticipantEntry, b: &ParticipantEntry, column: ParticipantSortColumn, reverse: bool) -> Ordering {
    // War leader always stays at the top regardless of column or direction.
    let leader_ord = b.is_war_leader.cmp(&a.is_war_leader);
    if leader_ord != Ordering::Equal {
        return leader_ord;
    }

    // Primary sort key matches vanilla's per-column direction:
    // - Name (`case 0`): `reverse == false` is ascending, `reverse == true` is descending.
    // - Numeric columns (`case 1..=5`): `reverse == false` is descending, `reverse == true` is ascending.
    let primary = match column {
        ParticipantSortColumn::Name => {
            if reverse {
                b.name.cmp(&a.name)
            } else {
                a.name.cmp(&b.name)
            }
        }
        ParticipantSortColumn::WarEnthusiasm
        | ParticipantSortColumn::WarExhaustion
        | ParticipantSortColumn::Stability
        | ParticipantSortColumn::Economy
        | ParticipantSortColumn::Participation => {
            if reverse {
                a.metric.cmp(&b.metric)
            } else {
                b.metric.cmp(&a.metric)
            }
        }
    };
    if primary != Ordering::Equal {
        return primary;
    }

    // Deterministic total-order tie-breakers so repeated daily refreshes and
    // list rebuilds always produce the exact same order.
    a.name.cmp(&b.name).then_with(|| a.tag_index.cmp(&b.tag_index)).then_with(|| a.original_index.cmp(&b.original_index))
}

fn sort_participants(entries: &mut [ParticipantEntry], column: ParticipantSortColumn, reverse: bool) {
    entries.sort_by(|a, b| compare_participants(a, b, column, reverse));
}

fn compare_battles(a: &BattleEntry, b: &BattleEntry, column: BattleSortColumn, reverse: bool) -> Ordering {
    // Primary sort key matches vanilla's per-column direction in `0x1493220`:
    // - Index (`case 0`), Name (`case 2`), Numbers (`case 3`): `reverse == false` is ascending.
    // - Type (`case 1`, land first), Score (`case 4`), Result (`case 5`, wins first): `reverse == false` is descending.
    let primary = match column {
        BattleSortColumn::Index => {
            if reverse {
                b.battle_index.cmp(&a.battle_index)
            } else {
                a.battle_index.cmp(&b.battle_index)
            }
        }
        BattleSortColumn::Type => {
            if reverse {
                a.is_land.cmp(&b.is_land)
            } else {
                b.is_land.cmp(&a.is_land)
            }
        }
        BattleSortColumn::Name => {
            if reverse {
                b.name.cmp(&a.name)
            } else {
                a.name.cmp(&b.name)
            }
        }
        BattleSortColumn::Numbers => {
            if reverse {
                b.numbers.cmp(&a.numbers)
            } else {
                a.numbers.cmp(&b.numbers)
            }
        }
        BattleSortColumn::Score => {
            if reverse {
                a.score.cmp(&b.score)
            } else {
                b.score.cmp(&a.score)
            }
        }
        BattleSortColumn::Result => {
            if reverse {
                a.won.cmp(&b.won)
            } else {
                b.won.cmp(&a.won)
            }
        }
    };
    if primary != Ordering::Equal {
        return primary;
    }

    // Deterministic chronological tie-break so equal-key battles never flip.
    a.battle_index.cmp(&b.battle_index).then_with(|| a.original_index.cmp(&b.original_index))
}

fn sort_battles(entries: &mut [BattleEntry], column: BattleSortColumn, reverse: bool) {
    entries.sort_by(|a, b| compare_battles(a, b, column, reverse));
}

fn find_listbox(m: &Memory, parent_window: usize, name: &[u8]) -> eu4_harmony_core_base::Result<usize> {
    if name.len() > game_string::INLINE {
        return Err("war overview listbox name exceeds inline string capacity".into());
    }
    let mut list_name = game_string::empty();
    unsafe { game_string::set_inline(list_name.as_mut_ptr().cast::<u8>(), name) };
    let find_list_box = m.vslot(parent_window, GuiWindow::FIND_LIST_BOX)?;
    let listbox = m.call(find_list_box, &[parent_window, list_name.as_ptr() as usize])?;
    if listbox == 0 {
        return Err("war overview listbox is null".into());
    }
    Ok(listbox)
}

fn layout_listbox(m: &Memory, listbox: usize) -> eu4_harmony_core_base::Result<()> {
    let layout = m.vslot(listbox, LIST_BOX_LAYOUT)?;
    m.call(layout, &[listbox])?;
    Ok(())
}

fn relink_nodes(m: &Memory, listbox: usize, nodes: &[usize]) -> eu4_harmony_core_base::Result<()> {
    let Some(&first) = nodes.first() else {
        return Ok(());
    };
    let last = *nodes.last().expect("non-empty nodes");
    for (i, &node) in nodes.iter().enumerate() {
        let prev = if i == 0 { 0 } else { nodes[i - 1] };
        let next = if i + 1 == nodes.len() { 0 } else { nodes[i + 1] };
        m.write(node + NODE_PREV, &prev.to_ne_bytes())?;
        m.write(node + NODE_NEXT, &next.to_ne_bytes())?;
    }
    m.write(listbox + LIST_BOX_HEAD, &first.to_ne_bytes())?;
    m.write(listbox + LIST_BOX_TAIL, &last.to_ne_bytes())?;
    Ok(())
}

fn read_participants(m: &Memory, head: usize, column: ParticipantSortColumn) -> eu4_harmony_core_base::Result<Vec<ParticipantEntry>> {
    let mut entries = Vec::new();
    let mut node = head;
    while node != 0 {
        if entries.len() >= MAX_LIST_ENTRIES {
            return Err("war participant list exceeded bound".into());
        }
        let item = m.ptr(node + NODE_ITEM)?;
        if item == 0 {
            return Err("null war participant item".into());
        }
        let is_war_leader = m.u8(item + ITEM_IS_WAR_LEADER)? != 0;
        let tag = m.u64(item + ITEM_TAG)?;
        let tag_index = Tag(tag).index();
        let name_ptr = COUNTRY_NAME.call(m, [&tag as *const u64 as usize, 0, 0, 0])?;
        if name_ptr == 0 {
            return Err("null country name string".into());
        }
        let name = game_string::read(m, name_ptr)?;
        let metric = match column.metric_offset() {
            Some(off) => m.i32(item + off)?,
            None => 0,
        };
        let original_index = entries.len();
        entries.push(ParticipantEntry { node, is_war_leader, name, tag_index, metric, original_index });
        node = m.ptr(node + NODE_NEXT)?;
    }
    Ok(entries)
}

fn read_battles(m: &Memory, head: usize, column: BattleSortColumn) -> eu4_harmony_core_base::Result<Vec<BattleEntry>> {
    let mut entries = Vec::new();
    let mut node = head;
    while node != 0 {
        if entries.len() >= MAX_LIST_ENTRIES {
            return Err("war battle list exceeded bound".into());
        }
        let item = m.ptr(node + NODE_ITEM)?;
        if item == 0 {
            return Err("null war battle item".into());
        }
        let battle_index = m.i32(item + BATTLE_INDEX)?;
        let is_land = if column == BattleSortColumn::Type {
            let battle = m.ptr(item + BATTLE_PTR)?;
            if battle == 0 {
                return Err("null battle result".into());
            }
            let prov = m.ptr(battle + BATTLE_RESULT_PROVINCE)?;
            if prov == 0 {
                return Err("null battle province".into());
            }
            let geom = m.ptr(prov + Province::GEOMETRY)?;
            if geom == 0 {
                return Err("null battle province geometry".into());
            }
            (m.u8(geom + ProvinceGeometry::TERRAIN)? & ProvinceGeometry::LAND) != 0
        } else {
            false
        };
        let name = if column == BattleSortColumn::Name {
            let battle = m.ptr(item + BATTLE_PTR)?;
            if battle == 0 {
                return Err("null battle result".into());
            }
            game_string::read(m, battle + BATTLE_RESULT_NAME)?
        } else {
            Vec::new()
        };
        let numbers = if column == BattleSortColumn::Numbers { game_string::read(m, item + BATTLE_NUMBERS)? } else { Vec::new() };
        let score = if column == BattleSortColumn::Score { m.i32(item + BATTLE_SCORE)? } else { 0 };
        let won = if column == BattleSortColumn::Result { m.u8(item + BATTLE_WON)? != 0 } else { false };
        let original_index = entries.len();
        entries.push(BattleEntry { node, battle_index, is_land, name, numbers, score, won, original_index });
        node = m.ptr(node + NODE_NEXT)?;
    }
    Ok(entries)
}

fn sort_participants_impl(overview: usize, is_us: u8) -> eu4_harmony_core_base::Result<()> {
    let m = eu4_harmony_core_native::hooked_memory();
    let main_window = m.ptr(overview + OVERVIEW_WINDOW)?;
    if main_window == 0 {
        return Err("war overview window is null".into());
    }

    let listbox = find_listbox(&m, main_window, if is_us != 0 { b"us" } else { b"them" })?;
    let (raw_col, reverse) = if is_us != 0 {
        (m.u32(overview + US_SORT_COLUMN)?, m.u8(overview + US_SORT_REVERSE)? != 0)
    } else {
        (m.u32(overview + THEM_SORT_COLUMN)?, m.u8(overview + THEM_SORT_REVERSE)? != 0)
    };

    if let Some(column) = ParticipantSortColumn::from_raw(raw_col) {
        let head = m.ptr(listbox + LIST_BOX_HEAD)?;
        if head != 0 && m.ptr(head + NODE_NEXT)? != 0 {
            let mut entries = read_participants(&m, head, column)?;
            if entries.len() > 1 {
                sort_participants(&mut entries, column, reverse);
                let ordered: Vec<usize> = entries.iter().map(|e| e.node).collect();
                relink_nodes(&m, listbox, &ordered)?;
            }
        }
    }

    layout_listbox(&m, listbox)
}

fn sort_battles_impl(overview: usize) -> eu4_harmony_core_base::Result<()> {
    let m = eu4_harmony_core_native::hooked_memory();
    let battles_window = m.ptr(overview + OVERVIEW_BATTLES_WINDOW)?;
    if battles_window == 0 {
        return Err("war overview battles window is null".into());
    }

    let listbox = find_listbox(&m, battles_window, b"battles")?;
    let raw_col = m.u32(overview + BATTLE_SORT_COLUMN)?;
    let reverse = m.u8(overview + BATTLE_SORT_REVERSE)? != 0;

    if let Some(column) = BattleSortColumn::from_raw(raw_col) {
        let head = m.ptr(listbox + LIST_BOX_HEAD)?;
        if head != 0 && m.ptr(head + NODE_NEXT)? != 0 {
            let mut entries = read_battles(&m, head, column)?;
            if entries.len() > 1 {
                sort_battles(&mut entries, column, reverse);
                let ordered: Vec<usize> = entries.iter().map(|e| e.node).collect();
                relink_nodes(&m, listbox, &ordered)?;
            }
        }
    }

    layout_listbox(&m, listbox)
}

#[called_by_game]
unsafe extern "C" fn sort_participants_hook(overview: usize, is_us: u8) {
    let handled = eu4_harmony_core_base::guarded("war participant sort", || match sort_participants_impl(overview, is_us) {
        Ok(()) => true,
        Err(e) => {
            log!("repair: war participant sort fell back to vanilla: {e}");
            false
        }
    });
    if !handled {
        unsafe { ORIGINAL_SORT_PARTICIPANTS.get()(overview, is_us) };
    }
}

#[called_by_game]
unsafe extern "C" fn sort_battles_hook(overview: usize) {
    let handled = eu4_harmony_core_base::guarded("war battle sort", || match sort_battles_impl(overview) {
        Ok(()) => true,
        Err(e) => {
            log!("repair: war battle sort fell back to vanilla: {e}");
            false
        }
    });
    if !handled {
        unsafe { ORIGINAL_SORT_BATTLES.get()(overview) };
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        // 1. Participant sort (`CWarOverview::SortParticipants`).
        Point::replace(
            SORT_PARTICIPANTS,
            "48 89 5c 24 10 48 89 74 24 18 55 57 41 56 48 8b ec 48 83 ec 60 0f b6 fa 48 8b d9",
            "war overview participant sort",
            sort_participants_hook as SortParticipantsFn,
            &ORIGINAL_SORT_PARTICIPANTS,
        ),
        Point::keep(0x1492fabusize, "48 8b 49 30", "war overview main window").uses(&[OVERVIEW_WINDOW]),
        Point::keep(0x149302fusize, "0f b6 93 a4 03 00 00 8b 83 a0 03 00 00", "war overview us sort column and direction")
            .uses(&[US_SORT_COLUMN, US_SORT_REVERSE]),
        Point::keep(
            0x14930c4usize,
            "0f b6 93 ac 03 00 00 8b 83 a8 03 00 00 48 8d 9e e0 00 00 00",
            "war overview them sort column, direction, and listbox head",
        )
        .uses(&[THEM_SORT_COLUMN, THEM_SORT_REVERSE, LIST_BOX_HEAD]),
        Point::keep(
            0x14931a3usize,
            "48 8b 03 48 85 c0 74 26 48 8b 48 10 48 85 c9 75 05 48 8b c8 eb 10 48 89 41 08 48 8b 50 10 e8 1a 71 f9 fe 48 8b 0b 48 89 43 08 4c 89 71 08 48 8b 06 48 8b ce ff 90 d8 00 00 00",
            "war overview participant list relink and layout",
        )
        .uses(&[NODE_PREV, NODE_NEXT, LIST_BOX_TAIL - LIST_BOX_HEAD, LIST_BOX_LAYOUT]),
        Point::method(LIST_BOX_CLASS, LIST_BOX_LAYOUT, LIST_BOX_LAYOUT_FN, "list box layout method"),
        Point::keep(
            COUNTRY_NAME,
            "40 55 53 56 57 41 56 48 8b ec 48 83 ec 40 4c 8b 1d 1b 46 0b 02",
            "country name lookup by tag",
        ),
        Point::keep(0x14981b2usize, "48 8d 81 58 02 00 00", "war participant item war-leader flag").uses(&[ITEM_IS_WAR_LEADER]),
        Point::keep(0x14981ceusize, "48 8d 41 30", "war participant item tag").uses(&[ITEM_TAG]),
        Point::keep(0x14982dfusize, "48 8d 8a 18 01 00 00", "war participant item war enthusiasm").uses(&[ITEM_WAR_ENTHUSIASM]),
        Point::keep(0x149849fusize, "48 8d 8a 78 01 00 00", "war participant item war exhaustion").uses(&[ITEM_WAR_EXHAUSTION]),
        Point::keep(0x149865fusize, "48 8d 8a c0 01 00 00", "war participant item stability").uses(&[ITEM_STABILITY]),
        Point::keep(0x149881fusize, "48 8d 8a e8 01 00 00", "war participant item economy").uses(&[ITEM_ECONOMY]),
        Point::keep(0x14989dfusize, "48 8d 8a 10 02 00 00", "war participant item participation").uses(&[ITEM_PARTICIPATION]),
        // 2. Enemy war-exhaustion header button typo (`"sort_them_war_exhaThemtion"` -> `"sort_them_war_exhaustion"`).
        Point::write(
            THEM_WAR_EXHAUSTION_BUTTON_LEA,
            "48 8d 15 fa 6d 8f 00",
            "war overview enemy war-exhaustion sort button name",
            "48 8d 15 da 6b 8f 00",
        ),
        Point::keep(
            THEM_WAR_EXHAUSTION_BUTTON_NAME,
            "73 6f 72 74 5f 74 68 65 6d 5f 77 61 72 5f 65 78 68 61 75 73 74 69 6f 6e 00",
            "sort_them_war_exhaustion button name literal",
        ),
        // 3. Battle list sort (`CWarOverview::SortBattles`).
        Point::replace(
            SORT_BATTLES,
            "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55 48 8b ec 48 83 ec 40 48 8b f9",
            "war overview battle list sort",
            sort_battles_hook as SortBattlesFn,
            &ORIGINAL_SORT_BATTLES,
        ),
        Point::keep(0x149323ausize, "48 8b 49 40", "war overview battles window").uses(&[OVERVIEW_BATTLES_WINDOW]),
        Point::keep(
            0x14932dausize,
            "48 63 87 b0 03 00 00 83 f8 05 0f 87 11 01 00 00",
            "war overview battle sort column",
        )
        .uses(&[BATTLE_SORT_COLUMN]),
        Point::keep(0x1493307usize, "80 bf b4 03 00 00 00", "war overview battle sort direction").uses(&[BATTLE_SORT_REVERSE]),
        Point::keep(
            0x14933cdusize,
            "48 8b 03 48 85 c0 74 26 48 8b 48 10 48 85 c9 75 05 48 8b c8 eb 10 48 89 41 08 48 8b 50 10 e8 f0 6e f9 fe 48 8b 0b 48 89 43 08 48 89 71 08",
            "war overview battle list relink",
        )
        .uses(&[NODE_PREV, NODE_NEXT, LIST_BOX_TAIL - LIST_BOX_HEAD]),
        Point::keep(0x1498b8dusize, "48 8d 48 54", "war battle item index").uses(&[BATTLE_INDEX]),
        Point::keep(
            0x1498d0dusize,
            "48 8d 48 18 49 0f 44 c8 48 8b 01 48 8b 88 10 01 00 00 48 8b 41 28 f6 80 28 02 00 00 08",
            "war battle item land-or-naval terrain check",
        )
        .uses(&[BATTLE_PTR, BATTLE_RESULT_PROVINCE, Province::GEOMETRY, ProvinceGeometry::TERRAIN, ProvinceGeometry::LAND as usize]),
        Point::keep(
            0x1498fa4usize,
            "49 8d 48 18 48 8b 10 48 81 c2 18 01 00 00",
            "war battle item battle name",
        )
        .uses(&[BATTLE_PTR, BATTLE_RESULT_NAME]),
        Point::keep(0x1499181usize, "48 8d 50 28", "war battle item numbers text").uses(&[BATTLE_NUMBERS]),
        Point::keep(0x149926dusize, "48 8d 48 48", "war battle item warscore").uses(&[BATTLE_SCORE]),
        Point::keep(0x1497eb4usize, "48 8d 48 21", "war battle item won flag").uses(&[BATTLE_WON]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn participant(node: usize, leader: bool, name: &str, tag_index: i16, metric: i32, original_index: usize) -> ParticipantEntry {
        ParticipantEntry { node, is_war_leader: leader, name: name.as_bytes().to_vec(), tag_index, metric, original_index }
    }

    fn participant_names(entries: &[ParticipantEntry]) -> Vec<String> {
        entries.iter().map(|e| String::from_utf8_lossy(&e.name).into_owned()).collect()
    }

    fn battle(battle_index: i32, is_land: bool, name: &str, numbers: &str, score: i32, won: bool, original_index: usize) -> BattleEntry {
        BattleEntry {
            node: original_index + 1,
            battle_index,
            is_land,
            name: name.as_bytes().to_vec(),
            numbers: numbers.as_bytes().to_vec(),
            score,
            won,
            original_index,
        }
    }

    fn battle_indices(entries: &[BattleEntry]) -> Vec<i32> {
        entries.iter().map(|e| e.battle_index).collect()
    }

    #[test]
    fn tied_numeric_participants_stay_stable_across_repeated_sorts() {
        for column in [
            ParticipantSortColumn::WarEnthusiasm,
            ParticipantSortColumn::WarExhaustion,
            ParticipantSortColumn::Stability,
            ParticipantSortColumn::Economy,
            ParticipantSortColumn::Participation,
        ] {
            for reverse in [false, true] {
                let mut entries = vec![
                    participant(1, true, "France", 1, 100, 0),
                    participant(2, false, "Orleans", 5, 0, 1),
                    participant(3, false, "Foix", 4, 0, 2),
                    participant(4, false, "Bourbonnais", 3, 0, 3),
                    participant(5, false, "Auvergne", 2, 0, 4),
                    participant(6, false, "Armagnac", 6, 0, 5),
                ];

                sort_participants(&mut entries, column, reverse);
                let first_order = participant_names(&entries);
                assert_eq!(first_order, vec!["France", "Armagnac", "Auvergne", "Bourbonnais", "Foix", "Orleans"]);

                // Repeated daily refreshes must not flip tied rows.
                for _ in 0..5 {
                    for (i, e) in entries.iter_mut().enumerate() {
                        e.original_index = i;
                    }
                    sort_participants(&mut entries, column, reverse);
                    assert_eq!(participant_names(&entries), first_order);
                }
            }
        }
    }

    #[test]
    fn war_leader_always_pins_to_top_even_when_starting_late_in_list() {
        for column in [
            ParticipantSortColumn::Name,
            ParticipantSortColumn::WarEnthusiasm,
            ParticipantSortColumn::WarExhaustion,
            ParticipantSortColumn::Stability,
            ParticipantSortColumn::Economy,
            ParticipantSortColumn::Participation,
        ] {
            for reverse in [false, true] {
                let mut entries = vec![
                    participant(1, false, "Albania", 1, 50, 0),
                    participant(2, false, "Byzantium", 2, 10, 1),
                    participant(3, true, "Ottomans", 3, 25, 2),
                    participant(4, false, "Venice", 4, 90, 3),
                ];
                sort_participants(&mut entries, column, reverse);
                assert_eq!(participant_names(&entries)[0], "Ottomans", "leader dropped for {column:?} reverse={reverse}");
            }
        }
    }

    #[test]
    fn participant_column_directions_match_vanilla_semantics() {
        // Name: reverse=false ascending, reverse=true descending.
        let mut by_name = vec![participant(1, true, "France", 1, 0, 0), participant(2, false, "Orleans", 2, 0, 1), participant(3, false, "Armagnac", 3, 0, 2)];
        sort_participants(&mut by_name, ParticipantSortColumn::Name, false);
        assert_eq!(participant_names(&by_name), vec!["France", "Armagnac", "Orleans"]);
        sort_participants(&mut by_name, ParticipantSortColumn::Name, true);
        assert_eq!(participant_names(&by_name), vec!["France", "Orleans", "Armagnac"]);

        // Numeric columns: reverse=false descending, reverse=true ascending.
        let mut by_part = vec![
            participant(1, true, "France", 1, 10, 0),
            participant(2, false, "Orleans", 2, 20, 1),
            participant(3, false, "Armagnac", 3, 60, 2),
            participant(4, false, "Foix", 4, 20, 3),
        ];
        sort_participants(&mut by_part, ParticipantSortColumn::Participation, false);
        assert_eq!(participant_names(&by_part), vec!["France", "Armagnac", "Foix", "Orleans"]);
        sort_participants(&mut by_part, ParticipantSortColumn::Participation, true);
        assert_eq!(participant_names(&by_part), vec!["France", "Foix", "Orleans", "Armagnac"]);
    }

    #[test]
    fn duplicate_participant_names_break_ties_by_tag_index() {
        let mut entries = vec![participant(1, true, "Leader", 1, 0, 0), participant(2, false, "Custom", 42, 0, 1), participant(3, false, "Custom", 7, 0, 2)];
        sort_participants(&mut entries, ParticipantSortColumn::Name, false);
        assert_eq!(entries.iter().map(|e| e.tag_index).collect::<Vec<_>>(), vec![1, 7, 42]);
        sort_participants(&mut entries, ParticipantSortColumn::Name, true);
        assert_eq!(entries.iter().map(|e| e.tag_index).collect::<Vec<_>>(), vec![1, 7, 42]);
    }

    #[test]
    fn tied_battles_stay_stable_by_chronological_index_across_repeated_sorts() {
        for column in [BattleSortColumn::Type, BattleSortColumn::Name, BattleSortColumn::Numbers, BattleSortColumn::Score, BattleSortColumn::Result] {
            for reverse in [false, true] {
                let mut entries = vec![
                    battle(3, true, "Paris", "10k vs 10k", 2500, true, 0),
                    battle(1, true, "Paris", "10k vs 10k", 2500, true, 1),
                    battle(4, true, "Paris", "10k vs 10k", 2500, true, 2),
                    battle(2, true, "Paris", "10k vs 10k", 2500, true, 3),
                ];

                sort_battles(&mut entries, column, reverse);
                let first_order = battle_indices(&entries);
                assert_eq!(first_order, vec![1, 2, 3, 4], "tied order failed for {column:?} reverse={reverse}");

                for _ in 0..5 {
                    for (i, e) in entries.iter_mut().enumerate() {
                        e.original_index = i;
                    }
                    sort_battles(&mut entries, column, reverse);
                    assert_eq!(battle_indices(&entries), first_order);
                }
            }
        }
    }

    #[test]
    fn battle_column_directions_match_vanilla_semantics() {
        let base = vec![
            battle(2, false, "English Channel", "12 vs 8", -1500, false, 0),
            battle(0, true, "Normandie", "20 vs 15", 3200, true, 1),
            battle(1, true, "Calais", "15 vs 15", 3200, true, 2),
        ];

        // Index: reverse=false ascending, reverse=true descending.
        let mut by_idx = base.clone();
        sort_battles(&mut by_idx, BattleSortColumn::Index, false);
        assert_eq!(battle_indices(&by_idx), vec![0, 1, 2]);
        sort_battles(&mut by_idx, BattleSortColumn::Index, true);
        assert_eq!(battle_indices(&by_idx), vec![2, 1, 0]);

        // Type: reverse=false land first, reverse=true naval first; tied land battles stay in battle_index order.
        let mut by_type = base.clone();
        sort_battles(&mut by_type, BattleSortColumn::Type, false);
        assert_eq!(battle_indices(&by_type), vec![0, 1, 2]);
        sort_battles(&mut by_type, BattleSortColumn::Type, true);
        assert_eq!(battle_indices(&by_type), vec![2, 0, 1]);

        // Name: reverse=false ascending, reverse=true descending.
        let mut by_name = base.clone();
        sort_battles(&mut by_name, BattleSortColumn::Name, false);
        assert_eq!(battle_indices(&by_name), vec![1, 2, 0]);
        sort_battles(&mut by_name, BattleSortColumn::Name, true);
        assert_eq!(battle_indices(&by_name), vec![0, 2, 1]);

        // Numbers: reverse=false ascending lexicographical, reverse=true descending.
        let mut by_numbers = base.clone();
        sort_battles(&mut by_numbers, BattleSortColumn::Numbers, false);
        assert_eq!(battle_indices(&by_numbers), vec![2, 1, 0]);
        sort_battles(&mut by_numbers, BattleSortColumn::Numbers, true);
        assert_eq!(battle_indices(&by_numbers), vec![0, 1, 2]);

        // Score: reverse=false descending, reverse=true ascending; ties stay in battle_index order.
        let mut by_score = base.clone();
        sort_battles(&mut by_score, BattleSortColumn::Score, false);
        assert_eq!(battle_indices(&by_score), vec![0, 1, 2]);
        sort_battles(&mut by_score, BattleSortColumn::Score, true);
        assert_eq!(battle_indices(&by_score), vec![2, 0, 1]);

        // Result: reverse=false wins first, reverse=true losses first; ties stay in battle_index order.
        let mut by_result = base.clone();
        sort_battles(&mut by_result, BattleSortColumn::Result, false);
        assert_eq!(battle_indices(&by_result), vec![0, 1, 2]);
        sort_battles(&mut by_result, BattleSortColumn::Result, true);
        assert_eq!(battle_indices(&by_result), vec![2, 0, 1]);
    }

    #[cfg(not(miri))]
    #[test]
    fn relink_nodes_updates_prev_next_head_and_tail() {
        #[repr(C)]
        struct Node {
            item: usize,
            prev: usize,
            next: usize,
            pad: usize,
        }
        let mut nodes = [
            Node { item: 0x100, prev: 0xdead, next: 0xbeef, pad: 0 },
            Node { item: 0x200, prev: 0xdead, next: 0xbeef, pad: 0 },
            Node { item: 0x300, prev: 0xdead, next: 0xbeef, pad: 0 },
        ];
        let mut fake_listbox = [0usize; 0x30];
        let n0 = &raw mut nodes[0] as usize;
        let n1 = &raw mut nodes[1] as usize;
        let n2 = &raw mut nodes[2] as usize;
        let lb = fake_listbox.as_mut_ptr() as usize;

        let ordered = [n2, n0, n1];
        let m = Memory { base: 0 };
        relink_nodes(&m, lb, &ordered).unwrap();

        assert_eq!(fake_listbox[LIST_BOX_HEAD / 8], n2);
        assert_eq!(fake_listbox[LIST_BOX_TAIL / 8], n1);
        assert_eq!((nodes[2].prev, nodes[2].next), (0, n0));
        assert_eq!((nodes[0].prev, nodes[0].next), (n2, n1));
        assert_eq!((nodes[1].prev, nodes[1].next), (n0, 0));

        // Empty slice leaves head/tail untouched.
        relink_nodes(&m, lb, &[]).unwrap();
        assert_eq!(fake_listbox[LIST_BOX_HEAD / 8], n2);
        assert_eq!(fake_listbox[LIST_BOX_TAIL / 8], n1);

        // Single-node slice clears prev/next and sets both head and tail to that node.
        relink_nodes(&m, lb, &[n0]).unwrap();
        assert_eq!(fake_listbox[LIST_BOX_HEAD / 8], n0);
        assert_eq!(fake_listbox[LIST_BOX_TAIL / 8], n0);
        assert_eq!((nodes[0].prev, nodes[0].next), (0, 0));
    }

    #[test]
    fn unknown_sort_columns_return_none() {
        for raw in 0..=5 {
            assert!(ParticipantSortColumn::from_raw(raw).is_some());
            assert!(BattleSortColumn::from_raw(raw).is_some());
        }
        assert_eq!(ParticipantSortColumn::from_raw(6), None);
        assert_eq!(ParticipantSortColumn::from_raw(u32::MAX), None);
        assert_eq!(BattleSortColumn::from_raw(6), None);
        assert_eq!(BattleSortColumn::from_raw(u32::MAX), None);
    }

    #[test]
    fn negative_signed_metrics_and_scores_sort_in_signed_order() {
        let mut participants = vec![
            participant(1, true, "Leader", 1, -3, 0),
            participant(2, false, "Beta", 2, -2, 1),
            participant(3, false, "Alpha", 3, 1, 2),
            participant(4, false, "Gamma", 4, -3, 3),
        ];
        sort_participants(&mut participants, ParticipantSortColumn::Stability, false);
        assert_eq!(participant_names(&participants), vec!["Leader", "Alpha", "Beta", "Gamma"]);
        sort_participants(&mut participants, ParticipantSortColumn::Stability, true);
        assert_eq!(participant_names(&participants), vec!["Leader", "Gamma", "Beta", "Alpha"]);

        let mut battles = vec![
            battle(0, true, "A", "10 vs 10", -2500, false, 0),
            battle(1, true, "B", "10 vs 10", 1200, true, 1),
            battle(2, true, "C", "10 vs 10", -500, false, 2),
        ];
        sort_battles(&mut battles, BattleSortColumn::Score, false);
        assert_eq!(battle_indices(&battles), vec![1, 2, 0]);
        sort_battles(&mut battles, BattleSortColumn::Score, true);
        assert_eq!(battle_indices(&battles), vec![0, 2, 1]);
    }

    #[test]
    fn zero_and_multiple_war_leaders_obey_strict_total_order() {
        let cases = [
            vec![participant(1, false, "Beta", 2, 10, 0), participant(2, false, "Alpha", 1, 10, 1), participant(3, false, "Gamma", 3, 5, 2)],
            vec![
                participant(1, true, "LeaderB", 2, 10, 0),
                participant(2, false, "SubjectA", 3, 99, 1),
                participant(3, true, "LeaderA", 1, 20, 2),
                participant(4, false, "SubjectB", 4, 5, 3),
            ],
        ];
        for base in &cases {
            for column in [ParticipantSortColumn::Name, ParticipantSortColumn::Participation] {
                for reverse in [false, true] {
                    // Check antisymmetry and transitivity across all triples.
                    for a in base {
                        assert_eq!(compare_participants(a, a, column, reverse), Ordering::Equal);
                        for b in base {
                            let ab = compare_participants(a, b, column, reverse);
                            let ba = compare_participants(b, a, column, reverse);
                            assert_eq!(ab, ba.reverse());
                            for c in base {
                                let bc = compare_participants(b, c, column, reverse);
                                let ac = compare_participants(a, c, column, reverse);
                                if ab == Ordering::Less && bc == Ordering::Less {
                                    assert_eq!(ac, Ordering::Less);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn find_listbox_rejects_names_longer_than_inline_capacity() {
        let m = Memory { base: 0 };
        let err = find_listbox(&m, 0x1000, b"listbox_name_over_15_bytes").unwrap_err();
        assert!(err.contains("inline string capacity"), "{err}");
    }
}
