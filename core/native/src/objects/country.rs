//! Strongly typed handles for countries (`CCountry`) and their directly
//! referenced sub-objects (`CReligion`, `CTechGroup`, `CTechnology`,
//! `CCountryDiplomacy`).
use crate::{
    layout::{NativeCArray, NativeList, NativeVec},
    objects::{campaign::Tag, province::Province, world::World},
    points::Point,
};
use eu4_harmony_core_macros::native_object;

native_object! {
    /// A religion (`CReligion`, pointed to by [`Country::STATE_RELIGION`] and [`Province::RELIGION`]).
    pub struct Religion {
        /// One-based index among religions (`i32`).
        index: i32 @ 0x70,
        /// Papacy object pointer (`0` for religions without one).
        papacy: usize @ 0x578,
    }
}

native_object! {
    /// A technology group (`CTechGroup`, pointed to by [`Country::TECH_GROUP`]).
    pub struct TechGroup {
        /// Zero-based technology group index (`i32`).
        index: i32 @ 0x34,
        /// Nonzero when countries in this tech group count as primitive; kept as
        /// raw `u8` (rather than `bool`) so exact-byte cache fingerprints
        /// (`nationalism_timeout`) preserve bit-for-bit equality.
        primitive: u8 @ 0x178,
    }
}

native_object! {
    /// A country's technology object (`CTechnology`, pointed to by [`Country::TECHNOLOGY`]).
    pub struct Technology {
        /// Technology levels vector (`std::vector<i32>`, indexed by category).
        sub levels: NativeVec @ 0x128,
    }
}

native_object! {
    /// A country's diplomacy sub-object (`CCountryDiplomacy`, embedded at [`Country::DIPLOMACY`]).
    pub struct CountryDiplomacy {
        /// Subject relation records (`SUBJECT_SIZE`-byte items) pointer.
        subjects: usize @ 0x128,
        /// Number of subject relation items (`i32`).
        subject_count: i32 @ 0x134,
        /// Opinion modifier buckets by other country index (`OPINIONS_SIZE`-byte items).
        opinions: usize @ 0x308,
        /// Number of opinion modifier buckets (`i32`).
        opinions_items: i32 @ 0x314,
    }
}

impl CountryDiplomacy {
    pub const SUBJECT_SIZE: usize = 16;
    pub const SUBJECT_RELATION: usize = 8;
    pub const OPINIONS_SIZE: usize = 0x18;
    pub const OPINIONS_LIST: usize = 8;
    pub const OPINIONS_COUNT: usize = 0x14;
}

native_object! {
    /// Embedded country modifier cache (`CCountryModifiers`, at [`Country::MODIFIERS`]).
    pub struct CountryModifiers {}
}

native_object! {
    /// A country (`CCountry`).
    pub struct Country {
        /// Country tag (`Tag`).
        tag: Tag @ 0x20,
        /// Active age abilities (`std::vector<CAgeAbility*>`).
        sub age_abilities: NativeVec @ 0x30,
        /// Splendor (`i32` thousandths).
        splendor: i32 @ 0x48,
        /// Absolutism (`i32` thousandths).
        absolutism: i32 @ 0x4c,
        /// Army professionalism (`i64` fixed-point with 15 fractional bits).
        army_professionalism: i64 @ 0x50,
        /// Scripted named modifiers (`list` header).
        sub named_modifiers: NativeList @ 0x1f0,
        /// Special-unit modifier entries (`data` pointer).
        special_mods: usize @ 0x210,
        /// Special-unit modifier count (`i32`).
        special_mods_count: i32 @ 0x21c,
        /// Administrative monarch points (`i32`).
        power: i32 @ 0x260,
        /// Diplomatic monarch points (`i32`).
        power_dip: i32 @ 0x264,
        /// Military monarch points (`i32`).
        power_mil: i32 @ 0x268,
        /// Inline ledger table of this month's income (`[i32; INCOME_CATEGORIES]`).
        addr income @ 0xab4,
        /// Inline ledger table of this month's expenses (`[i32; EXPENSE_CATEGORIES]`).
        addr expenses @ 0xb00,
        /// Treasury in thousandths of a ducat (`i32`).
        treasury: i32 @ 0xbb0,
        /// Inflation in fixed-point percent (`i32` thousandths).
        inflation: i32 @ 0xbd4,
        /// Stability (`i32` thousandths).
        stability: i32 @ 0xbd8,
        /// Embraced institutions (`std::vector<i32>`, `1` once embraced).
        sub embraced: NativeVec @ 0xc68,
        /// Prestige (`i32` thousandths).
        prestige: i32 @ 0xcf8,
        /// Whether war taxes are currently raised.
        mut war_taxes: bool @ 0xd08,
        /// Armies and fleets (`list` header).
        sub units: NativeList @ 0xd18,
        /// Currently recruited unit types (`[CUnitType*; UNIT_KINDS]`).
        addr unit_types @ 0xd48,
        /// Current manpower in men (`i32` thousandths of 1,000 men).
        manpower: i32 @ 0xdb8,
        /// Maximum manpower in men (`i32` thousandths of 1,000 men).
        max_manpower: i32 @ 0xdbc,
        /// Active loans (`list` header).
        sub loans: NativeList @ 0xde8,
        /// Used governing capacity (`i32` thousandths).
        used_governing_capacity: i32 @ 0xe2c,
        /// Army tradition (`i32` thousandths).
        army_tradition: i32 @ 0xe40,
        /// Navy tradition (`i32` thousandths).
        navy_tradition: i32 @ 0xe44,
        /// Owned rebel factions (`std::vector<CRebelFaction*>`).
        sub rebel_factions: NativeVec @ 0xe68,
        /// Corruption (`i32` thousandths).
        corruption: i32 @ 0xed0,
        /// State religion (`CReligion*`).
        state_religion: Option<Religion> @ 0xf30,
        /// Secondary / syncretic religion (`CReligion*`).
        secondary_religion: Option<Religion> @ 0xf38,
        /// Papal influence (`i32` thousandths).
        papal_influence: i32 @ 0xf50,
        /// Fervor state object pointer.
        fervor: usize @ 0xf60,
        /// Church power / aspects object pointer.
        church: usize @ 0xf68,
        /// Active blessings (`std::vector<CChurchAspect*>`).
        sub blessings: NativeVec @ 0xf70,
        /// Patriarch authority (`i32` thousandths).
        patriarch_authority: i32 @ 0xf88,
        /// Commissioned Orthodox icon pointer.
        icon: usize @ 0xf90,
        /// Personal deity pointer (`0` for none).
        personal_deity: usize @ 0xfa0,
        /// Fetishist cult pointer.
        cult: usize @ 0xfa8,
        /// Religion currently being harmonized (`CReligion*`).
        harmonizing: Option<Religion> @ 0x1040,
        /// Religion group currently being harmonized.
        harmonizing_group: usize @ 0x1048,
        /// Monarchy legitimacy / horde unity (`i32` thousandths).
        legitimacy: i32 @ 0x1090,
        /// Republican tradition (`i32` thousandths).
        republican_tradition: i32 @ 0x1094,
        /// Mercantilism (`i32` thousandths).
        mercantilism: i32 @ 0x1098,
        /// Idea-group byte array allocated during setup (`0x283d20`).
        entry_bytes: usize @ 0x10a0,
        /// Country history linked list head (`list::HEAD`).
        history_head: usize @ 0x11c8,
        /// Primary culture pointer.
        primary_culture: usize @ 0x1228,
        /// Current ruler (`CMonarch*`).
        ruler: usize @ 0x1280,
        /// Current heir (`CMonarch*`).
        heir: usize @ 0x1298,
        /// Current consort (`CMonarch*`).
        consort: usize @ 0x12b0,
        /// Owned province IDs array (`i32*` data pointer).
        owned: usize @ 0x1338,
        /// Number of owned provinces (`i32`).
        owned_count: i32 @ 0x1344,
        /// Devotion (`i32` thousandths).
        devotion: i32 @ 0x1430,
        /// Meritocracy (`i32` thousandths).
        meritocracy: i32 @ 0x1434,
        /// Taken idea groups (`std::vector` of `IDEA_GROUP_SIZE`-byte entries).
        sub idea_groups: NativeVec @ 0x1438,
        /// Passed religious reforms (`std::vector`).
        sub religious_reforms: NativeVec @ 0x1450,
        /// Capital province (`CProvince*`).
        capital: Option<Province> @ 0x14b0,
        /// Embedded diplomacy sub-object (`CCountryDiplomacy`).
        sub diplomacy: CountryDiplomacy @ 0x14f8,
        /// Relation records by other country index (`RELATION_SIZE`-byte entries).
        relations: usize @ 0x1510,
        /// Hostile countries array (`HOSTILE_SIZE`-byte entries).
        hostile: usize @ 0x1548,
        /// Number of hostile countries (`i32`).
        hostile_count: i32 @ 0x1554,
        /// Overlord tag (invalid when independent).
        overlord: Tag @ 0x18f0,
        /// Coalition members (`list` header of tags).
        sub coalition: NativeList @ 0x1928,
        /// Support-independence relations (`list` header of tags).
        sub support_independence: NativeList @ 0x19a0,
        /// Allies (`list` header of tags).
        sub allies: NativeList @ 0x19b8,
        /// Subjects (`std::vector<Tag>`).
        sub subjects: NativeVec @ 0x1a18,
        /// Estates (`std::vector` of `0xa8`-byte entries).
        sub estates: NativeVec @ 0x21b0,
        /// Head of rival node chain.
        rivals: usize @ 0x2248,
        /// Technology state (`CTechnology*`).
        technology: Option<Technology> @ 0x2440,
        /// Technology group (`CTechGroup*`).
        tech_group: Option<TechGroup> @ 0x2448,
        /// Golden era start date (`i32`).
        golden_era_start: i32 @ 0x2788,
        /// Months the golden era has been extended (`i32`).
        golden_era_months: i32 @ 0x278c,
        /// Islamic school pointer (`0` for none).
        school: usize @ 0x28b8,
        /// Embedded country modifier cache (`CCountryModifiers`).
        sub modifiers: CountryModifiers @ 0x28c0,
        /// Native tribe object pointer (`0` for non-natives).
        native: usize @ 0x9a78,
        /// Sikh guru teachings (`CArray` of pointers).
        sub teachings: NativeCArray @ 0x9aa8,
    }
}

impl Country {
    pub const HOSTILE_SIZE: usize = 16;
    pub const UNIT_KINDS: usize = 7;
    pub const RELATION_SIZE: usize = 0x48;
    pub const RELATION_OTHER: usize = 0x10;
    pub const RELATION_TRUST: usize = 0x1e;
    pub const RELATION_FAVORS: usize = 0x20;
    pub const RIVAL_TAG: usize = 0x10;
    pub const RIVAL_NEXT: usize = 0x28;
    pub const IDEA_GROUP_SIZE: usize = 0x10;
    pub const IDEA_GROUP_COUNT: usize = 8;
    pub const ARMY_PROFESSIONALISM_ONE: i64 = 1 << 15;
    pub const INCOME_CATEGORIES: usize = 19;
    pub const EXPENSE_CATEGORIES: usize = 38;
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x13c2b80usize, "49 8b 80 e8 1c 00 00 48 8b 14 d8 4c 8d 82 c8 11 00 00 48 8b 52 20", "country history list and final tag").uses(&[
            World::ALL_COUNTRIES_BEGIN,
            Country::HISTORY_HEAD,
            Country::TAG,
        ]),
        Point::keep(0xa08e25usize, "49 8b 85 48 24 00 00 0f b6 90 78 01 00 00 49 8b 80 48 24 00 00", "country tech group and primitive flag")
            .uses(&[Country::TECH_GROUP, TechGroup::PRIMITIVE]),
    ]
}
