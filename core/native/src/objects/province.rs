//! Strongly typed handle for provinces (`CProvince`).
use crate::{
    layout::{PtrList, PtrVec, StructVec, ValList, ValVec},
    memory::Memory,
    objects::{
        campaign::Tag,
        country::{NamedModifier, Religion, Unit},
    },
};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_macros::native_object;

native_object! {
    /// A set of modifiers (`CModifierSet`, `campaign::modifier_set`).
    pub struct ModifierSet {
        /// Nonzero when values are indexed directly by modifier ID rather than stored as `(id, value)` pairs.
        by_modifier: bool @ 0x10,
        /// Added modifier sets (`std::vector<CModifierSet*>`).
        sub added: PtrVec<ModifierSet> @ 0x38,
        /// Backing array of `(id: i32, value: i32)` pairs.
        pairs: usize @ 0x58,
        /// Number of active entries in [`Self::PAIRS`] (`i32`).
        count: i32 @ 0x64,
        /// Named modifier set key (`std::string`).
        addr name @ 0x158,
    }
}

native_object! {
    /// A province owner/core history entry (`Province::OWNER_HISTORY`, `Province::CORE_HISTORY`).
    pub struct HistoryEntry {
        /// Game date (`i32`) of the history record.
        date: i32 @ 0x10,
        /// Country tag (`Tag`) recorded by the history entry.
        tag: Tag @ 0x58,
    }
}

native_object! {
    /// An inline building slot (`0x10` bytes) in `Province::BUILDINGS`.
    pub struct BuildingSlot (size = 0x10) {
        /// Building definition pointer (`0` when empty).
        building: usize @ 0x00,
    }
}

native_object! {
    /// An active province construction (`CConstruction`, `campaign::construction`).
    pub struct Construction {
        /// Construction kind token (`u32`, e.g. `building_construction`).
        kind: u32 @ 0x08,
        /// Start date (`i32`).
        start: i32 @ 0x20,
        /// Expected completion date (`i32`).
        end: i32 @ 0x24,
        /// Completion progress (`i32`, fixed-point thousandths from 0 to 1000).
        progress: i32 @ 0x30,
        /// Owning country tag (`Tag`).
        country: Tag @ 0x40,
        /// Pointer to what is being constructed (`CBuilding`, `CUnitType`, or great project definition).
        makes: usize @ 0x80,
        /// Builder country tag (`Tag`, checked by great project cancel/boost commands).
        builder: Tag @ 0x88,
    }
}

native_object! {
    /// A province (`CProvince`, `Province::SIZE` bytes per element in `World::PROVINCES`).
    pub struct Province (size = 0x2e10) {
        /// Province ID (`i32`).
        id: i32 @ 0x20,
        /// Map geometry data pointer (`campaign::geometry`).
        geometry: usize @ 0x28,
        /// Owner-change history vector (`std::vector<HistoryEntry*>`).
        sub owner_history: PtrVec<HistoryEntry> @ 0x88,
        /// Core-change history vector (`std::vector<HistoryEntry*>`).
        sub core_history: PtrVec<HistoryEntry> @ 0xa0,
        /// Institution progress vector (`std::vector<i32>`, fixed-point thousandths).
        sub institutions: ValVec<i32> @ 0xd0,
        /// Trade node pointer.
        trade_node: usize @ 0xe8,
        /// Owner's country state in this area (`0` when not in a state).
        state: usize @ 0x2e0,
        /// Scripted named modifiers (`std::vector<CNamedModifier*>`).
        sub named_modifiers: PtrVec<NamedModifier> @ 0x2f0,
        /// Units currently located in this province (`list` of `CUnit*`).
        sub units: PtrList<Unit> @ 0x350,
        /// Building slots (`std::vector` of `BuildingSlot`).
        sub buildings: StructVec<BuildingSlot> @ 0x3b0,
        /// Base manpower (`i32` thousandths).
        base_manpower: i32 @ 0x3e0,
        /// Base tax (`i32` thousandths).
        base_tax: i32 @ 0x3e4,
        /// Base production (`i32` thousandths).
        base_production: i32 @ 0x3e8,
        /// Colony size in settlers (`i32` thousandths).
        colony_size: i32 @ 0x3f8,
        /// Devastation in percent (`i32` thousandths).
        devastation: i32 @ 0x42c,
        /// Culture pointer.
        culture: usize @ 0x440,
        /// Religion (`CReligion*`).
        religion: Option<Religion> @ 0x448,
        /// Trade good pointer.
        trade_good: usize @ 0x458,
        /// Owner country tag.
        owner: Tag @ 0x468,
        /// Controller country tag.
        controller: Tag @ 0x470,
        /// Countries holding a core (`std::vector<Tag>`).
        sub cores: ValVec<Tag> @ 0x490,
        /// Countries holding a claim (`list` of `Tag`).
        sub claims: ValList<Tag> @ 0x4c0,
        /// Active constructions (`list` of `Construction*`).
        sub constructions: PtrList<Construction> @ 0x4d8,
        /// Years of separatism left (`i32`, saved as `nationalism`).
        separatism: i32 @ 0x5a0,
        /// Discovery bitset (`u32*`, indexed by country tag index).
        discovered_by: usize @ 0x5e0,
        /// Missionary progress (`i32` thousandths, `100_000` when done).
        missionary_progress: i32 @ 0x894,
        /// Colonial region (`CColonialRegion*`, `0` outside colonial regions).
        colonial_region: usize @ 0x8a0,
        /// Fort mothball state (`MOTHBALLED` when mothballed).
        mothball: u8 @ 0x8f4,
        /// Flags byte (`HIDDEN_BIT`, `TRADE_COMPANY_BIT`, `CITY_BIT`).
        hidden: u8 @ 0x958,
        /// Fog/discovery byte (`FOGGED_BIT`, `UNDISCOVERED_BIT`).
        fogged: u8 @ 0x959,
        /// Center of trade pointer (`0` for none).
        center_of_trade: usize @ 0x960,
        /// Embedded modifier set (`campaign::modifier_set`).
        sub modifiers: ModifierSet @ 0x998,
        /// Residual fort level while mothballed (`i32`).
        fort_level_mothballed: i32 @ 0x2ddc,
        /// Active fort level (`i32`).
        fort_level: i32 @ 0x2de0,
    }
}

impl Province {
    pub const HIDDEN_BIT: u8 = 2;
    pub const FOGGED_BIT: u8 = 0x20;
    pub const UNDISCOVERED_BIT: u8 = 0x10;
    pub const BUILDING_SLOT: usize = BuildingSlot::SIZE;
    pub const MOTHBALLED: u8 = 2;
    pub const CULTURE_TOKEN: usize = 0x10;
    pub const RELIGION_TOKEN: usize = 0xd0;
    pub const TRADE_GOOD_TOKEN: usize = 0x10;
    pub const VALID: usize = 0x40;
    pub const TRADE_NODE_DEFINITION: usize = 0xa8;
    pub const TRADE_NODE_KEY: usize = 0x10;
    pub const CENTER_OF_TRADE_DATA: usize = 8;
    pub const CENTER_OF_TRADE_LEVEL: usize = 0x14;
    pub const TRADE_COMPANY_BIT: u8 = 4;
    pub const CITY_BIT: u8 = 0x10;
    pub const STATE_EDICT: usize = 0x28;
    pub const EDICT_DEFINITION: usize = 0x10;
    pub const EDICT_KEY: usize = 0x10;
    pub const HISTORY_ENTRY_DATE: usize = HistoryEntry::DATE;
    pub const HISTORY_ENTRY_TAG: usize = HistoryEntry::TAG;
    pub const STATE_PROSPERITY: usize = 0x18;

    /// Returns the province at `index` inside a contiguous `World::PROVINCES` array,
    /// returning `None` on null base or address overflow.
    #[inline(always)]
    pub const fn at_index(array_base: usize, index: usize) -> Option<Self> {
        if array_base == 0 {
            return None;
        }
        match index.checked_mul(Self::SIZE) {
            Some(off) => match array_base.checked_add(off) {
                Some(addr) => Self::from_addr(addr),
                None => None,
            },
            None => None,
        }
    }

    /// Whether this province is a finished city (not a colony) via SEH-guarded [`Memory`].
    #[inline]
    pub fn is_city(self, m: &Memory) -> Result<bool> {
        Ok((self.hidden(m)? & Self::CITY_BIT) != 0)
    }

    /// Whether this province is a finished city without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `CProvince`.
    #[inline(always)]
    pub unsafe fn is_city_raw(self) -> bool {
        (unsafe { self.hidden_raw() } & Self::CITY_BIT) != 0
    }

    /// Whether this province's fort is currently mothballed via SEH-guarded [`Memory`].
    #[inline]
    pub fn is_mothballed(self, m: &Memory) -> Result<bool> {
        Ok(self.mothball(m)? == Self::MOTHBALLED)
    }
}
