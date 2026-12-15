//! The campaign's objects: the world, countries, provinces and their map
//! data, units and their routes, battles, commands, the map manager, and the
//! game's events and diplomatic actions waiting for the player's answer
//! (docs/research/: provinces.md, armies.md, routes.md, defeat.md, time.md,
//! questions-and-offers.md).

/// Globals, by RVA.
pub mod globals {
    /// The world, the campaign's state. It is not null in the main menu
    /// either, so it is no sign of a game (docs/game/day/safe-points.md).
    pub const WORLD: usize = 0x233fe78;
    /// The country manager.
    pub const COUNTRY_MANAGER: usize = 0x233d8d0;
    /// The map.
    pub const MAP: usize = 0x233fed8;
    /// The indices (i32) of the rebel-like special countries, hostile to
    /// everyone.
    pub const SPECIAL_COUNTRIES: [usize; 3] = [0x233d8a4, 0x233d8d8, 0x233d8dc];
    /// The idle task units without one share, made on first use.
    pub const IDLE_TASK: usize = 0x2340020;
    /// The normal movement policy route queries take (its vtable).
    pub const ROUTE_POLICY: usize = 0x1c3af98;
    /// The game's end date, i32 (docs/game/day/time.md): past it, time
    /// stands still unless the player plays on ([`super::world::PLAY_ON`]).
    pub const END_DATE: usize = 0x1fc2328;
    /// The campaign's achievements ([`super::achievements`]), made on first
    /// use and kept until the process ends.
    pub const ACHIEVEMENTS: usize = 0x233d890;
    /// The religions ([`super::religions`]), made on first use and kept until
    /// the process ends.
    pub const RELIGIONS: usize = 0x242bd98;
    /// Fixed-point zero army-strength constant used for attached units sharing
    /// their leader's province.
    pub const ZERO_STRENGTH_CONST: usize = 0x23582d0;
    /// Global random-forbidden flag (`u8`) toggled around `CSession::Update`
    /// and mid-day frames.
    pub const RANDOM_FORBIDDEN: usize = 0x1fd10c4;
}

/// Classes, by vtable RVA.
pub mod classes {
    pub const ARMY: usize = 0x1c42540;
    pub const FLEET: usize = 0x1cca7e0;
    pub const MAP_MANAGER: usize = 0x1cb8460;
    pub const IDLE_TASK: usize = 0x1d1e800;
    /// A kind of regiment or ship (see [`super::unit_type`]); the placeholder
    /// for none, `---`, has a class of its own.
    pub const UNIT_TYPE: usize = 0x1ce3830;
    pub const WAR: usize = 0x1d1f768;
    /// A subject relation (see [`super::subject_relation`]).
    pub const SUBJECT_RELATION: usize = 0x1c81758;
    /// The window of one of the game's events, as the map manager shows it
    /// to the player (see [`super::event_window`]).
    pub const EVENT_WINDOW: usize = 0x1d590f8;
    /// A rebel faction, which a country holds among its
    /// [`super::country::REBEL_FACTIONS`].
    pub const REBEL_FACTION: usize = 0x1cdfc80;
    /// A leader (see [`super::leader`]), and the game's null leader.
    pub const LEADER: usize = 0x1cbc1b8;
    pub const NULL_LEADER: usize = 0x1cbc158;
    /// The agent at the top of a country's AI (see [`super::ai_king`]).
    pub const AI_KING: usize = 0x1c3e9e0;
    /// A set of modifiers, by value (see [`super::modifiers`]).
    pub const MODIFIER_SET: usize = 0x1c42ae0;
    /// The panels of the units the player selected (see [`super::unit_view`]).
    pub const UNIT_VIEW: usize = 0x1d87540;
}

/// The game's functions whose code the points here keep, which other parts
/// call or put in a vtable's slot.
pub mod functions {
    /// The subject type a country is to its overlord: `(country)`, null for
    /// none.
    pub const SUBJECT_TYPE: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x3d79f0);
    /// The A* route query for an army or fleet.
    pub const ROUTE_QUERY: crate::points::GameFunction<8> = crate::points::GameFunction::at(0x96c520);
    /// `(country + MODIFIERS)`: the country's modifiers, brought up to date.
    pub const COUNTRY_MODIFIERS: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x93d750);
    /// `(country + MODIFIERS + 8)`: the destructor of a country's modifiers.
    pub const MODIFIERS_DESTRUCTOR: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x93ae10);
    /// `(papacy) -> curia`: the curia of the papacy's religion.
    pub const PAPACY_CURIA: crate::points::GameFunction<1> = crate::points::GameFunction::at(0xa47db0);
    /// `(unit, out_strength, ..., out_pips) -> *mut i64`: land army strength evaluation.
    pub const ARMY_STRENGTH: crate::points::GameFunction<6> = crate::points::GameFunction::at(0xd46800);
    /// `(p1, p2, width, height, spherical) -> i32`: squared planar or spherical map distance.
    pub const MAP_DISTANCE_SQ: crate::points::GameFunction<5> = crate::points::GameFunction::at(0x88a390);
    /// `(province, capital, check_sea) -> u8`: whether a province is separated (overseas) from a capital.
    pub const IS_SEPARATED: crate::points::GameFunction<3> = crate::points::GameFunction::at(0x9fabe0);
    /// `(out, tag, from_prov, target_prov, reached, which) -> *mut i32`: land/sea province distance.
    pub const PROVINCE_SEA_DIST: crate::points::GameFunction<6> = crate::points::GameFunction::at(0x2d2520);
    /// `(graphical_map, level, force)`: rebuild the 3D map's country/province name meshes.
    pub const MAKE_NAMES: crate::points::GameFunction<3> = crate::points::GameFunction::at(0x10a9be0);
    /// `(province, out, tag, explanation, flag) -> out`: a province's supply limit for a country.
    pub const SUPPLY_LIMIT: crate::points::GameFunction<5> = crate::points::GameFunction::at(0x9fbce0);
    /// `(province, country_tag) -> fort_province_or_null`: province enemy fort zone-of-control check.
    pub const PROVINCE_FORT_ZOC: crate::points::GameFunction<2> = crate::points::GameFunction::at(0xa275d0);
    /// `(unit, modifier_id, flag) -> u8`: unit boolean modifier check.
    pub const UNIT_HAS_MODIFIER: crate::points::GameFunction<3> = crate::points::GameFunction::at(0xd40ae0);
    /// `()`: answers yes; answers no. Many classes' methods are one of them.
    pub const YES: usize = 0x8f440;
    pub const NO: usize = 0x8f450;
    /// `CInGameIdler::Update(idler, is_normal)`: the in-game frame method
    /// (`MAP_MANAGER` vtable slot `+0x20`).
    pub const MAP_MANAGER_FRAME: usize = 0x8137c0;
    /// `CWorld::DailyUpdate(world)`: advances the campaign by one day.
    pub const DAILY_UPDATE: usize = 0x758430;
    pub const DAILY_UPDATE_BYTES: &str = "48 8b c4 55 53 56 57 41 54 41 55 41 56 41 57 48";
    /// Autosave entry point (`()`) tail-called by `CInGameIdler::CheckAutoSave`.
    pub const DO_AUTOSAVE: usize = 0x5cbb00;
    pub const DO_AUTOSAVE_BYTES: &str = "48 89 5c 24 10 48 89 6c 24 18 56 57 41 56 48 83";
    /// Local non-ironman save (`(save_context)`).
    pub const LOCAL_SAVE: usize = 0x5c6500;
    pub const LOCAL_SAVE_BYTES: &str = "48 89 5c 24 10 48 89 74 24 18 57 41 54 41 55";
    /// Local ironman save (`(save_context)`).
    pub const IRONMAN_SAVE: usize = 0x5c7ac0;
    pub const IRONMAN_SAVE_BYTES: &str = "48 89 5c 24 18 48 89 74 24 20 57 41 54 41 55";
    /// `(from, to) -> bool`: the game's file move, both paths in the folder the
    /// game writes to.
    pub const MOVE_FILE: usize = 0x1715bb0;
    pub const MOVE_FILE_BYTES: &str = "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 20";
    /// `(pause_state)`: whether the session is currently paused.
    pub const IS_PAUSED: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x7e01b0);
    /// The date as month and year, moved on to the first of the next month,
    /// with a comma: `(&date, out string)`.
    pub const NEXT_MONTH_YEAR: crate::points::GameFunction<2> = crate::points::GameFunction::at(0x6e5b40);
    /// `() -> logger`: OOS static logger singleton initializer (`0x14d4c80`).
    pub const STATIC_LOGGER_INIT: crate::points::GameFunction<0> = crate::points::GameFunction::at(0x14d4c80);
    /// `(province)`: rebuilds a province's cached modifier set (`0x9f9500`).
    pub const REBUILD_PROVINCE_MODIFIERS: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x9f9500);
    /// `(country) -> u8`: whether a country is primitive (`0x40d2b0`).
    pub const IS_PRIMITIVE: usize = 0x40d2b0;
    /// `(country + MODIFIERS, out, flag) -> *mut i64`: sums a country's army strength (`0x93c790`).
    pub const COUNTRY_ARMY_STRENGTH: usize = 0x93c790;
    /// `(manager, event, scope)`: fires an event in a scope (`eventmanager.cpp`
    /// "TriggerEvent"; docs/game/diplomacy/questions-and-offers.md).
    pub const TRIGGER_EVENT: crate::points::GameFunction<3> = crate::points::GameFunction::at(0x6f4f40);
    pub const TRIGGER_EVENT_BYTES: &str = "48 89 5c 24 18 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 83 ec 30 4d 8b f8 48 8b f2";
    /// Frees what a `CEventScope` owns, without freeing the scope itself (`0x947f0`).
    pub const SCOPE_DESTROY: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x947f0);
    /// Deep-copies a `CEventScope` into `dst`: `(dst, src) -> dst` (`0xcf6a0`).
    pub const SCOPE_COPY: crate::points::GameFunction<2> = crate::points::GameFunction::at(0xcf6a0);
    /// `CInGameIdler::ShowEvent(idler, event, scope, pending_id)` (`0x828c00`,
    /// `MAP_MANAGER` vtable slot `+0x108`).
    pub const SHOW_EVENT: usize = 0x828c00;
}

/// A country tag, a u64: three letters, then at these bit positions the
/// country's index (i16), its kind (u8) and a byte that is nonzero when the
/// tag is valid.
pub mod tag {
    pub const INDEX: usize = 32;
    pub const KIND: usize = 48;
    pub const VALID: usize = 56;
    /// The kind of rebel factions.
    pub const REBELS: u8 = 7;
}

/// Country tag as stored by the game (see [`tag`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tag(pub u64);
impl Tag {
    pub fn index(self) -> i16 {
        (self.0 >> tag::INDEX) as u16 as i16
    }
    pub fn kind(self) -> u8 {
        (self.0 >> tag::KIND) as u8
    }
    pub fn valid(self) -> bool {
        self.0 >> tag::VALID != 0
    }
    /// A real country (not a rebel faction or an empty tag).
    pub fn normal(self) -> bool {
        self.valid() && self.index() > 0 && self.kind() != tag::REBELS
    }
    pub fn letters(self) -> [u8; 3] {
        let b = self.0.to_le_bytes();
        [b[0], b[1], b[2]]
    }
}

/// The world, at [`globals::WORLD`].
pub mod world {
    /// The date, i32 (docs/game/day/dates.md).
    pub const DATE: usize = 0x1dd0;
    /// Nonzero once the player chose to play on past the end date
    /// ([`super::globals::END_DATE`]), u8: set as the end-of-game summary
    /// the end date shows is closed (docs/game/day/time.md).
    pub const PLAY_ON: usize = 0x1dd8;
    /// Nonzero when the game lets the player run time with a tag whose last
    /// byte is clear, u8: the pause key resumes such a game only then
    /// (docs/game/day/time.md).
    pub const OBSERVER_RUNS_TIME: usize = 0x74dc;
    /// The map manager.
    pub const MAP_MANAGER: usize = 0x1e00;
    /// Nonzero while the daily update runs, u8.
    pub const DAILY_UPDATE: usize = 0x1e10;
    /// The game speed, i32: 0 for speed 1 to 4 for speed 5.
    pub const SPEED: usize = 0x1e08;
    /// Frame-time accumulator (`f32` seconds since last posted `DailyTick`).
    pub const DAY_ACCUMULATOR: usize = 0x1df8;
    /// The player's own tag: the country they play, or in observe mode the
    /// observer's tag, whose kind ([`PLAYER_KIND`], u8) is [`OBSERVE`].
    pub const PLAYER: usize = 0x1e60;
    pub const PLAYER_KIND: usize = PLAYER + 6;
    /// The kind of the observer's tag `O00`, the rebels' kind
    /// ([`super::tag::REBELS`]).
    pub const OBSERVE: u8 = 7;
    /// The country in view in observe mode, a tag, when its last byte
    /// ([`IN_VIEW_VALID`], u8) is nonzero (GLOSSARY: Country in view).
    pub const IN_VIEW: usize = 0x1e68;
    pub const IN_VIEW_VALID: usize = IN_VIEW + 7;
    /// The provinces, [`super::province::SIZE`] bytes each, by ID.
    pub const PROVINCES: usize = 0x1ca8;
    /// Active province pointers array (`CArray<CProvince*>`).
    pub const PROVINCE_PTRS: usize = 0x1cd8;
    /// Active countries array (pointers to countries) and its count (i32).
    pub const COUNTRIES: usize = 0x1d08;
    pub const COUNTRIES_COUNT: usize = 0x1d14;
    /// Whether each institution has appeared, a vector (begin, end) of i32
    /// by the institution's [`super::institution::INDEX`], nonzero once it
    /// has.
    pub const INSTITUTIONS: usize = 0x22a0;
    /// The age the world is in, a pointer to the age (its key a
    /// `std::string` at [`super::age_ability::AGE_KEY`]).
    pub const AGE: usize = 0x2420;
    /// The great projects' manager: the projects, [`super::great_project`]s
    /// of [`super::great_project::SIZE`] bytes, in an array of the game's
    /// own, its data at [`GREAT_PROJECTS_DATA`] and its length (i32) at
    /// [`GREAT_PROJECTS_COUNT`] of the manager.
    pub const GREAT_PROJECTS: usize = 0x25b0;
    pub const GREAT_PROJECTS_DATA: usize = 0x58;
    pub const GREAT_PROJECTS_COUNT: usize = 0x64;
    /// Nonzero while there is fog of war, u8.
    pub const FOG: usize = 0x23a6;
    /// The wars going on: pointers to [`super::war`]s, and their count (i32).
    pub const WARS: usize = 0x1e30;
    pub const WAR_COUNT: usize = 0x1e3c;
    /// The events shown to players and not answered yet: an array of
    /// [`super::pending_event`]s, its data at [`PENDING_EVENTS`] and its
    /// length (i32) at [`PENDING_EVENT_COUNT`].
    pub const PENDING_EVENTS: usize = 0x1ea0;
    pub const PENDING_EVENT_COUNT: usize = 0x1eac;
    /// 0 in single player, i32.
    pub const MULTIPLAYER: usize = 0x747c;
    /// Set to 1 (i32) before the single player setup is entered to continue
    /// a save (docs/game/interface/main-menu.md).
    pub const SETUP: usize = 0x23b4;
    /// The session is ironman, u8, as its save says.
    pub const IRONMAN: usize = 0x24d0;
    /// Nonzero when the ironman session saves to Steam Cloud rather than local
    /// disk (`0x5cc282`), u8. The world's own reset and in-game load leave it
    /// unchanged (docs/game/interface/main-menu.md).
    pub const CLOUD_IRONMAN: usize = 0x7481;
    /// The Empire's religious status, u32, which saves call
    /// `hre_religion_status`: 0 at a new start. The world's own reset leaves
    /// it (docs/game/interface/main-menu.md).
    pub const HRE_RELIGION_STATUS: usize = 0x2418;
    /// Nonzero while the world's own reset clears it (`0x74a260`), u8: a
    /// rebel faction's destructor then leaves its provinces be.
    pub const CLEARING: usize = 0x7485;
    /// What the world keeps of each religion, a pointer to an object whose
    /// [`RELIGION_STATES_DATA`] is an array of [`RELIGION_STATE_SIZE`]-byte
    /// records by the religion's [`super::religion::INDEX`] less one
    /// (docs/game/provinces/religion.md, "The defender of the faith").
    pub const RELIGION_STATES: usize = 0x25a8;
    pub const RELIGION_STATES_DATA: usize = 0x30;
    pub const RELIGION_STATE_SIZE: usize = 0x50;
    /// A religion's record: the tag of the country that defends it, whose
    /// valid byte is clear while none does.
    pub const RELIGION_DEFENDER: usize = 0x34;
}

/// A religion, as a country's [`country::STATE_RELIGION`] points to it.
pub mod religion {
    /// Its index among the religions, from 1.
    pub const INDEX: usize = 0x70;
    /// Its papacy, null for a religion without one (Catholicism has it).
    pub const PAPACY: usize = 0x578;
}

/// The religions, at [`globals::RELIGIONS`].
pub mod religions {
    /// The Empire's religion and its heretic religion, pointers to
    /// religions, which a session changes; and the ones the game's
    /// definitions give, which a new start has (saves call them
    /// `hre_religion`, `hre_heretic_religion` and their `original_` forms).
    pub const HRE: usize = 0x60;
    pub const HRE_HERETIC: usize = 0x68;
    pub const ORIGINAL_HRE: usize = 0x70;
    pub const ORIGINAL_HRE_HERETIC: usize = 0x78;
}

/// The campaign's achievements, at [`globals::ACHIEVEMENTS`].
pub mod achievements {
    /// Its lists of achievements, each a vector of i16, empty at a new start
    /// and filled by a load from the save: the campaign's when it can still
    /// earn them and when it cannot (both written to saves as
    /// `achievement`), and `completed_achievements`.
    pub const WHEN_POSSIBLE: usize = 0x38;
    pub const WHEN_NOT: usize = 0x88;
    pub const COMPLETED: usize = 0x50;
    pub const LISTS: [usize; 3] = [WHEN_POSSIBLE, WHEN_NOT, COMPLETED];
    /// Whether the game checksum (GLOSSARY) is vanilla's (u8), as startup
    /// took it.
    pub const VANILLA_GAME_CHECKSUM: usize = 0x2;
    /// The player country tag the game expects for achievement eligibility
    /// after loading a save (`ACHIEVEMENTS_DISABLED_WRONG_PLAYER`,
    /// `docs/game/countries/achievements.md`).
    pub const PLAYER_TAG: usize = 0x80;
    /// The empty country tag (`"---\0\0\0\0\0"`, index 0), as `0x96080`
    /// initializes [`PLAYER_TAG`] and as the main menu resets it.
    pub const EMPTY_PLAYER_TAG: u64 = u64::from_le_bytes(*b"---\0\0\0\0\0");
}

/// What the game's in-game load (`game::menu::leave`) is asked to load, a
/// struct of [`SIZE`] bytes the load question builds on its stack
/// (docs/game/interface/main-menu.md).
pub mod load_request {
    /// The save's name without `.eu4`, a `std::string`.
    pub const NAME: usize = 0;
    /// The folders below `save games` it is in, a vector of `std::string`s.
    pub const FOLDERS: usize = 0x20;
    pub const MAP_MANAGER: usize = 0x38;
    /// It is in the cloud, u8.
    pub const CLOUD: usize = 0x40;
    /// What the game's `0x8bf160` answers, which may be null.
    pub const CONTEXT: usize = 0x48;
    pub const SIZE: usize = 0x50;
}

/// The country manager, at [`globals::COUNTRY_MANAGER`].
pub mod countries {
    /// The countries: an array whose data, pointers by tag index, is at
    /// [`LIST`] and whose length (i32) is at [`COUNT`].
    pub const ARRAY: usize = 0x110;
    pub const LIST: usize = ARRAY + 8;
    pub const COUNT: usize = ARRAY + 0x14;

    /// Reads `(data_ptr, count)` from `CCountryManager`'s `CArray<CCountry*>`
    /// (`+0x118` data pointer, `+0x120` capacity `i32`, `+0x124` count `i32`).
    ///
    /// # Safety
    /// `country_mgr` must be a valid `CCountryManager` pointer (or `0`, which
    /// returns `None`).
    #[inline]
    pub unsafe fn list_and_count(country_mgr: usize) -> Option<(usize, usize)> {
        if country_mgr == 0 {
            return None;
        }
        let list = unsafe { *((country_mgr + LIST) as *const usize) };
        let count = unsafe { *((country_mgr + COUNT) as *const i32) };
        if list == 0 || count <= 0 {
            return None;
        }
        Some((list, count as usize))
    }
}

pub mod country {
    /// Its tag.
    pub const TAG: usize = 0x20;
    /// The age abilities it has taken (`active_age_ability` in saves): a
    /// vector (begin, end) of pointers to [`super::age_ability`]s.
    pub const AGE_ABILITIES: usize = 0x30;
    /// Its splendor, i32 thousandths.
    pub const SPLENDOR: usize = 0x48;
    /// The date its golden era started (`golden_era_date` in saves), i32,
    /// and the months the golden era is lengthened by, i32.
    pub const GOLDEN_ERA_START: usize = 0x2788;
    pub const GOLDEN_ERA_MONTHS: usize = 0x278c;
    /// Whether it has embraced each institution (`institutions` in saves): a
    /// vector (begin, end) of i32 by the institution's
    /// [`super::institution::INDEX`], 1 once embraced.
    pub const EMBRACED: usize = 0xc68;
    /// A byte for each idea group of the game's database (`[0x242bce0]`),
    /// set when the country has taken it: an array the country tags' setup
    /// (`0x283d20`) gives each country that has none, and that the
    /// country's destructor never frees (docs/game/interface/main-menu.md).
    pub const ENTRY_BYTES: usize = 0x10a0;
    /// The countries it shares a support of independence with, either way,
    /// while it has an overlord (`support_independence` in saves): a list of
    /// 0x20-byte nodes (a tag, the previous node, the next) that its refresh
    /// of its diplomatic caches (`0x93fe30`) clears and builds again
    /// (docs/game/diplomacy/dependency-teardown.md).
    pub const SUPPORT_INDEPENDENCE: usize = 0x19a0;
    /// The countries in a coalition against it: a list of 0x20-byte nodes
    /// (a member's tag, the previous node, the next, a byte marking it to
    /// leave), which the interface shows as the coalition's members.
    pub const COALITION: usize = 0x1928;
    /// The rebel factions in it, which it owns: a vector (begin, end) of
    /// pointers. The country's clear (`0x2e1a30`) lets the vector go
    /// without destroying them (docs/game/interface/main-menu.md).
    pub const REBEL_FACTIONS: usize = 0xe68;
    /// A native country's tribe, its `native` object; null for a country
    /// that is not a native one (docs/game/countries/power-spending.md, "The
    /// province view's and the army panel's spendings").
    pub const NATIVE: usize = 0x9a78;
    /// Its armies and fleets, a [`super::list`].
    pub const UNITS: usize = 0xd18;
    /// The countries it is at war with: a pointer to [`HOSTILE_SIZE`]-byte
    /// records whose first i32 is the other country's index, and their count
    /// (i32).
    pub const HOSTILE: usize = 0x1548;
    pub const HOSTILE_COUNT: usize = 0x1554;
    pub const HOSTILE_SIZE: usize = 16;
    /// The regiments and ships it recruits now: [`UNIT_KINDS`] pointers to
    /// [`super::unit_type`]s, by kind (infantry, cavalry, artillery, heavy
    /// ship, light ship, galley, transport).
    pub const UNIT_TYPES: usize = 0xd48;
    pub const UNIT_KINDS: usize = 7;
    /// Fixed-point numbers, i32 thousandths, as the game keeps its numbers:
    /// the treasury in ducats, stability, prestige, and manpower and its
    /// maximum in thousands of men (so in men).
    pub const TREASURY: usize = 0xbb0;
    pub const STABILITY: usize = 0xbd8;
    /// Its estates: a `std::vector` (begin, end) of 0xa8-byte entries,
    /// each with its estate, loyalty, land share (thousandths of a
    /// percentage point) and the privileges granted, a `std::map` whose
    /// head node is at `+0x90`.
    pub const ESTATES: usize = 0x21b0;
    pub const PRESTIGE: usize = 0xcf8;
    pub const MANPOWER: usize = 0xdb8;
    pub const MAX_MANPOWER: usize = 0xdbc;
    /// Monarch points, an i32 each: administrative, diplomatic, military.
    pub const POWER: usize = 0x260;
    pub const POWER_DIP: usize = POWER + 4;
    pub const POWER_MIL: usize = POWER + 8;
    /// Its overlord's tag, not valid when it has none.
    pub const OVERLORD: usize = 0x18f0;
    /// Its allies, a [`super::list`] whose items are the allies' tags.
    pub const ALLIES: usize = 0x19b8;
    /// Its subjects' tags, a vector (begin, end).
    pub const SUBJECTS: usize = 0x1a18;
    /// Its embedded diplomacy sub-object (`CCountryDiplomacy`).
    pub const DIPLOMACY: usize = 0x14f8;
    /// How it stands to each other country: a pointer to records of
    /// [`RELATION_SIZE`] bytes by the other's index, each starting with a
    /// pointer to a [`super::country_diplomacy`] and holding the other's tag
    /// at [`RELATION_OTHER`].
    pub const RELATIONS: usize = 0x1510;
    pub const RELATION_SIZE: usize = 0x48;
    pub const RELATION_OTHER: usize = 0x10;
    /// In a record, its trust in the other (u8, up to 100), and the favors
    /// it owes the other (i32, thousandths).
    pub const RELATION_TRUST: usize = 0x1e;
    pub const RELATION_FAVORS: usize = 0x20;
    /// Special-unit modifier entries (`data` pointer and `i32` count).
    pub const SPECIAL_MODS: usize = 0x210;
    pub const SPECIAL_MODS_COUNT: usize = 0x21c;
    /// Its capital, a pointer to the [`super::province`].
    pub const CAPITAL: usize = 0x14b0;
    /// The countries it rivals: the first of a chain of nodes, each with the
    /// rival's tag at [`RIVAL_TAG`] and the next node at [`RIVAL_NEXT`].
    pub const RIVALS: usize = 0x2248;
    pub const RIVAL_TAG: usize = 0x10;
    pub const RIVAL_NEXT: usize = 0x28;
    /// Its [`super::technology`], a pointer.
    pub const TECHNOLOGY: usize = 0x2440;
    /// The idea groups it has taken: a vector (begin, end) of
    /// [`IDEA_GROUP_SIZE`]-byte items, each a pointer to an
    /// [`super::idea_group`] and, at [`IDEA_GROUP_COUNT`], how many of its
    /// ideas are taken (i32). The national ideas come first.
    pub const IDEA_GROUPS: usize = 0x1438;
    pub const IDEA_GROUP_SIZE: usize = 0x10;
    pub const IDEA_GROUP_COUNT: usize = 8;
    /// The governing capacity it uses, fixed point.
    pub const USED_GOVERNING_CAPACITY: usize = 0xe2c;
    /// Its modifiers, which the game's getter (`0x93d750`) turns into the
    /// values its other getters read.
    pub const MODIFIERS: usize = 0x28c0;
    /// Its provinces: an array of their IDs (i32), and its count (i32).
    pub const OWNED: usize = 0x1338;
    pub const OWNED_COUNT: usize = 0x1344;
    /// Its primary culture and its state religion, pointers to a culture and
    /// a religion as a province's ([`super::province::CULTURE`]).
    pub const PRIMARY_CULTURE: usize = 0x1228;
    pub const STATE_RELIGION: usize = 0xf30;
    /// The personal deity it follows, a pointer to one of the game's
    /// deities, null for none; and its cult, a pointer to a cult or the
    /// game's no-cult object (docs/game/provinces/religion.md).
    pub const PERSONAL_DEITY: usize = 0xfa0;
    pub const CULT: usize = 0xfa8;
    /// Its church, a pointer to the object that keeps its church power and
    /// the aspects its church has chosen; and the blessings it has taken, a
    /// `std::vector` of pointers to aspects (docs/game/provinces/religion.md).
    pub const CHURCH: usize = 0xf68;
    pub const BLESSINGS: usize = 0xf70;
    /// Its religious reforms, a `std::vector` of entries, one for each reform
    /// group of its religion: the group and which of its reforms are passed
    /// (docs/game/provinces/religion.md).
    pub const RELIGIOUS_REFORMS: usize = 0x1450;
    /// Its fervor, a pointer to the object that keeps it and the fervor
    /// effects active (docs/game/provinces/religion.md).
    pub const FERVOR: usize = 0xf60;
    /// The religion it is harmonizing with now and the religion group, each a
    /// pointer, null while it harmonizes with none (docs/game/provinces/religion.md).
    pub const HARMONIZING: usize = 0x1040;
    pub const HARMONIZING_GROUP: usize = 0x1048;
    /// Its patriarch authority, i32 thousandths of the whole, and the icon it
    /// has commissioned, a pointer, null for none (docs/game/provinces/religion.md).
    pub const PATRIARCH_AUTHORITY: usize = 0xf88;
    pub const ICON: usize = 0xf90;
    /// Its papal influence, i32 thousandths, which the papacy's actions
    /// spend (docs/game/provinces/religion.md).
    pub const PAPAL_INFLUENCE: usize = 0xf50;
    /// The Islamic school it follows, a pointer, null for none: a country
    /// follows one, and invites a scholar of another from a country that
    /// follows it (docs/game/provinces/religion.md).
    pub const SCHOOL: usize = 0x28b8;
    /// Its secondary religion (Tengri's syncretic faith), a pointer to the
    /// game's no-religion while it has none (docs/game/provinces/religion.md).
    pub const SECONDARY_RELIGION: usize = 0xf38;
    /// The gurus' teachings it has taken (Sikhism), the game's own array of
    /// pointers (docs/game/provinces/religion.md).
    pub const TEACHINGS: usize = 0x9aa8;
    /// The named modifiers its scripts put on it, a [`super::super::list`]
    /// of [`super::named_modifier`]s.
    pub const NAMED_MODIFIERS: usize = 0x1f0;
    /// Its ruler, heir and consort (`monarch`, `heir` and `queen` in saves),
    /// each a pointer to a [`super::person`]: the game's null person of its
    /// kind while it has none, whose [`super::person::PRESENT`] method says
    /// no.
    pub const RULER: usize = 0x1280;
    pub const HEIR: usize = 0x1298;
    pub const CONSORT: usize = 0x12b0;
    /// Its legitimacy of each kind, i32 thousandths from 0 to 100: a
    /// monarchy's legitimacy, which is a horde's horde unity as well,
    /// republican tradition, devotion and meritocracy. Which one its
    /// government has, the government says (docs/game/countries/government.md).
    pub const LEGITIMACY: usize = 0x1090;
    pub const REPUBLICAN_TRADITION: usize = 0x1094;
    pub const DEVOTION: usize = 0x1430;
    pub const MERITOCRACY: usize = 0x1434;
    /// Army and navy tradition, corruption and absolutism, i32 thousandths.
    pub const ARMY_TRADITION: usize = 0xe40;
    pub const NAVY_TRADITION: usize = 0xe44;
    pub const CORRUPTION: usize = 0xed0;
    pub const ABSOLUTISM: usize = 0x4c;
    /// Army professionalism, an i64 fixed-point number with 15 bits after
    /// the point: [`ARMY_PROFESSIONALISM_ONE`] is the whole, 100%.
    pub const ARMY_PROFESSIONALISM: usize = 0x50;
    pub const ARMY_PROFESSIONALISM_ONE: i64 = 1 << 15;
    /// Inflation and mercantilism, fixed point, in percent.
    pub const INFLATION: usize = 0xbd4;
    pub const MERCANTILISM: usize = 0x1098;
    /// Its loans, a [`super::super::list`] of [`super::loan`]s.
    pub const LOANS: usize = 0xde8;
    /// Whether its war taxes are raised, a byte.
    pub const WAR_TAXES: usize = 0xd08;
    /// Its ledger's tables of this month's income ([`INCOME_CATEGORIES`]
    /// i32 thousandths of a ducat) and expenses ([`EXPENSE_CATEGORIES`]), in
    /// the order of the categories' names.
    pub const INCOME: usize = 0xab4;
    pub const INCOME_CATEGORIES: usize = 19;
    pub const EXPENSES: usize = 0xb00;
    pub const EXPENSE_CATEGORIES: usize = 38;
}

/// A ruler, an heir or a consort (`CMonarch`, monarch.cpp), as its save
/// writer (`0xa4a750`) writes it.
pub mod person {
    /// The method (vtable offset) that says whether it is a person and not
    /// the game's null one of its kind.
    pub const PRESENT: usize = 0x58;
    /// The given name, a `std::string` with a ruler's regnal number in it.
    pub const GIVEN_NAME: usize = 0x28;
    /// Administrative, diplomatic and military skill, whole i32.
    pub const ADM: usize = 0x48;
    pub const DIP: usize = 0x4c;
    pub const MIL: usize = 0x50;
    /// Their culture, a pointer to one as a province's.
    pub const CULTURE: usize = 0x60;
    /// Their dynasty: a pointer to one whose method [`DYNASTY_VALID`] says
    /// whether it is one, its name a `std::string` at [`DYNASTY_NAME`].
    pub const DYNASTY: usize = 0x68;
    pub const DYNASTY_VALID: usize = 8;
    pub const DYNASTY_NAME: usize = 8;
    /// The day they were born, a date.
    pub const BIRTH: usize = 0x70;
}

/// What a country keeps of its technology.
pub mod technology {
    /// The levels, a vector (begin, end) of i32 by technology category;
    /// which index is which kind is in the globals [`ADM`], [`DIP`] and
    /// [`MIL`], set as the categories are read.
    pub const LEVELS: usize = 0x128;
    pub const ADM: usize = 0x2340000;
    pub const DIP: usize = 0x233fffc;
    pub const MIL: usize = 0x233fff8;
}

/// An idea group.
pub mod idea_group {
    /// Its key, as a token: the token's name is the key.
    pub const TOKEN: usize = 0x56c;
    /// A byte set for a country's national ideas, which take no slot.
    pub const FREE: usize = 0x568;
}

/// A loan.
pub mod loan {
    /// The lender's tag letters, `---` for none (the bank).
    pub const LENDER: usize = 0x20;
    /// Interest, fixed point, in percent.
    pub const INTEREST: usize = 0x28;
    /// Whole ducats.
    pub const AMOUNT: usize = 0x2c;
    /// When it falls due, a date.
    pub const DUE: usize = 0x30;
}

/// A rebel faction.
pub mod rebel_faction {
    /// Its ID, u64: its type in the low half, its number in the high.
    pub const ID: usize = 0x10;
    /// Its rebel type, whose key is a `std::string` at [`TYPE_KEY`].
    pub const TYPE: usize = 0x20;
    pub const TYPE_KEY: usize = 0x18;
    /// Its name, a `std::string`.
    pub const NAME: usize = 0x60;
    /// Its progress, fixed point, in percent.
    pub const PROGRESS: usize = 0x148;
}

/// A mercenary company, which a country keeps among those it can hire.
pub mod mercenary_company {
    /// Its leader, which it owns: a [`super::leader`], the game's null
    /// leader, or null.
    pub const LEADER: usize = 0x48;
}

/// A leader: a general, an admiral, a conquistador or an explorer.
pub mod leader {
    /// A method, by vtable offset, answering whether it is a leader: the
    /// game's null leader (`NO_LEADER`, made once, at `[0x233fec0]`) answers
    /// no.
    pub const REAL: usize = 0x50;
}

/// The agent at the top of a country's AI (`ai_king.cpp`), which the
/// country's AI makes and deletes with itself; the AIs go with the world's
/// clear. The agents it starts are not among those it deletes as it goes,
/// the ones working for it.
pub mod ai_king {
    /// The agents it started ("Start new agents"), a [`super::list`] it owns.
    /// One that retires leaves it for [`RETIRED`]. Its destructor lets the
    /// nodes go, not the agents.
    pub const AGENTS: usize = 0xc50;
    /// Its children's list, the agents working for it.
    #[cfg(feature = "dev")]
    pub const CHILDREN: usize = 0x40;
    /// The agents that retired since its last update, a [`super::list`],
    /// which that update deletes; its destructor lets the nodes go.
    pub const RETIRED: usize = 0xac8;
}

/// A country's diplomacy, which its [`country::RELATIONS`] records point to.
pub mod country_diplomacy {
    /// The subject relations it takes part in, by the other country: a
    /// pointer to [`SUBJECT_SIZE`]-byte items, each the other country's index
    /// (i32) and at [`SUBJECT_RELATION`] a [`super::subject_relation`], and
    /// their count (i32).
    pub const SUBJECTS: usize = 0x128;
    pub const SUBJECT_COUNT: usize = 0x134;
    pub const SUBJECT_SIZE: usize = 16;
    pub const SUBJECT_RELATION: usize = 8;
    /// The opinion modifiers its country has toward each other country: a
    /// pointer to [`OPINIONS_SIZE`]-byte items by the other's index, and
    /// their count (i32); in an item, a pointer to the
    /// [`super::opinion_modifier`]s' pointers at [`OPINIONS_LIST`] and their
    /// count (i32) at [`OPINIONS_COUNT`].
    pub const OPINIONS: usize = 0x308;
    pub const OPINIONS_ITEMS: usize = 0x314;
    pub const OPINIONS_SIZE: usize = 0x18;
    pub const OPINIONS_LIST: usize = 8;
    pub const OPINIONS_COUNT: usize = 0x14;
}

/// One opinion modifier a country has toward another (an `opinion` in
/// saves).
pub mod opinion_modifier {
    /// Its type, whose key is a `std::string` at [`TYPE_KEY`] in it (the
    /// key `common/opinion_modifiers` gives it, such as
    /// `aggressive_expansion`).
    pub const TYPE: usize = 0x10;
    pub const TYPE_KEY: usize = 0x10;
    /// What it adds to the opinion now (i32, thousandths).
    pub const VALUE: usize = 0x20;
}

/// What a subject is to its overlord, of [`classes::SUBJECT_RELATION`] (a
/// `dependency` in saves).
pub mod subject_relation {
    /// Its [`super::subject_type`].
    pub const TYPE: usize = 0x40;
}

/// A kind of subject, one that `common/subject_types` defines.
pub mod subject_type {
    /// Its key there (`vassal`), a `std::string` (`crate::game_string`).
    pub const KEY: usize = 0x10;
}

/// A war going on, of [`classes::WAR`].
pub mod war {
    /// Its name, a `std::string` (`crate::game_string`).
    pub const NAME: usize = 0x28;
    /// The tags of its attackers and of its defenders, each a vector (begin,
    /// end); the first of each side is the side's leader.
    pub const ATTACKERS: usize = 0x48;
    pub const DEFENDERS: usize = 0x78;
}

pub mod province {
    pub const SIZE: usize = 0x2e10;
    /// Its own modifiers, a [`super::modifier_set`]: what its buildings,
    /// terrain, named modifiers and the like give it.
    pub const MODIFIERS: usize = 0x998;
    /// The named modifiers its scripts put on it, a vector (begin, end) of
    /// pointers to [`super::named_modifier`]s.
    pub const NAMED_MODIFIERS: usize = 0x2f0;
    /// Its ID, i32.
    pub const ID: usize = 0x20;
    /// Its map data (see [`super::geometry`]).
    pub const GEOMETRY: usize = 0x28;
    /// The units in it, a [`super::list`].
    pub const UNITS: usize = 0x350;
    /// The tags of its owner and its controller.
    pub const OWNER: usize = 0x468;
    pub const CONTROLLER: usize = 0x470;
    /// Fog of war hides it from the player when [`FOGGED_BIT`] of the byte
    /// at [`FOGGED`] and [`HIDDEN_BIT`] of the byte at [`HIDDEN`] are set.
    pub const HIDDEN: usize = 0x958;
    pub const HIDDEN_BIT: u8 = 2;
    pub const FOGGED: usize = 0x959;
    pub const FOGGED_BIT: u8 = 0x20;
    /// A province with [`UNDISCOVERED_BIT`] of the byte at [`FOGGED`] set is
    /// terra incognita to a country whose index is not set in the bits at
    /// [`DISCOVERED_BY`], a pointer to u32 words, as the fog of war refresh
    /// reads them for the player (docs/game/provinces/fog-of-war.md).
    pub const UNDISCOVERED_BIT: u8 = 0x10;
    pub const DISCOVERED_BY: usize = 0x5e0;
    /// Its base tax, production and manpower, i32 in thousandths. The game's
    /// own getters add a native country's tribal development to its capital
    /// (docs/game/provinces/provinces.md).
    pub const BASE_MANPOWER: usize = 0x3e0;
    pub const BASE_TAX: usize = 0x3e4;
    pub const BASE_PRODUCTION: usize = 0x3e8;
    /// Its buildings: a vector (begin, end) of [`BUILDING_SLOT`]-byte slots,
    /// one per kind of building by its [`super::building::INDEX`], each
    /// holding the building there (the placeholder, index 0, where there is
    /// none) and the tag of who built it.
    pub const BUILDINGS: usize = 0x3b0;
    pub const BUILDING_SLOT: usize = 0x10;
    /// Its fort's state, u8 ([`MOTHBALLED`] when mothballed), and its fort
    /// levels (i32): [`FORT_LEVEL`], and [`FORT_LEVEL_MOTHBALLED`], what is
    /// left of it while mothballed (a capital's own).
    pub const MOTHBALL: usize = 0x8f4;
    pub const MOTHBALLED: u8 = 2;
    pub const FORT_LEVEL_MOTHBALLED: usize = 0x2ddc;
    pub const FORT_LEVEL: usize = 0x2de0;
    /// Its culture, religion and trade good, pointers; each object's key is
    /// the name of the token at [`CULTURE_TOKEN`], [`RELIGION_TOKEN`] and
    /// [`TRADE_GOOD_TOKEN`] in it. A culture or religion is valid when its
    /// method [`VALID`] says so.
    pub const CULTURE: usize = 0x440;
    pub const RELIGION: usize = 0x448;
    pub const TRADE_GOOD: usize = 0x458;
    pub const CULTURE_TOKEN: usize = 0x10;
    pub const RELIGION_TOKEN: usize = 0xd0;
    pub const TRADE_GOOD_TOKEN: usize = 0x10;
    pub const VALID: usize = 0x40;
    /// Its trade node, a pointer to an object whose definition, at
    /// [`TRADE_NODE_DEFINITION`], has its key, a `std::string`, at
    /// [`TRADE_NODE_KEY`].
    pub const TRADE_NODE: usize = 0xe8;
    pub const TRADE_NODE_DEFINITION: usize = 0xa8;
    pub const TRADE_NODE_KEY: usize = 0x10;
    /// Its center of trade, a pointer, null for none: the object at its
    /// `+8` has the level, i32, at [`CENTER_OF_TRADE_LEVEL`].
    pub const CENTER_OF_TRADE: usize = 0x960;
    pub const CENTER_OF_TRADE_DATA: usize = 8;
    pub const CENTER_OF_TRADE_LEVEL: usize = 0x14;
    /// Bits of the byte at [`HIDDEN`]: in a trade company; a city, not a
    /// colony.
    pub const TRADE_COMPANY_BIT: u8 = 4;
    pub const CITY_BIT: u8 = 0x10;
    /// Its owner's country state in its area, null when it is not in a
    /// state; the state's edict, a pointer at [`STATE_EDICT`], has its
    /// definition at [`EDICT_DEFINITION`], whose key is a `std::string` at
    /// [`EDICT_KEY`].
    pub const STATE: usize = 0x2e0;
    pub const STATE_EDICT: usize = 0x28;
    pub const EDICT_DEFINITION: usize = 0x10;
    pub const EDICT_KEY: usize = 0x10;
    /// The countries with a core on it, a vector (begin, end) of tags.
    pub const CORES: usize = 0x490;
    /// The countries with a claim on it, a list of nodes each with the tag
    /// at 0 and the next node at `+0x10`.
    pub const CLAIMS: usize = 0x4c0;
    /// What is being built or done there, a list of nodes each with a
    /// [`super::construction`] at 0 and the next node at `+0x10`.
    pub const CONSTRUCTIONS: usize = 0x4d8;
    /// The missionary's progress, fixed point, 100 when done.
    pub const MISSIONARY_PROGRESS: usize = 0x894;
    /// A colony's size, fixed point, in settlers.
    pub const COLONY_SIZE: usize = 0x3f8;
    /// Its devastation, fixed point, in percent.
    pub const DEVASTATION: usize = 0x42c;
    /// The years of separatism left, i32 (saved as `nationalism`).
    pub const SEPARATISM: usize = 0x5a0;
    /// Its colonial region (`CColonialRegion*`), null outside colonial regions.
    pub const COLONIAL_REGION: usize = 0x8a0;
    /// Its owner-change and core-change history vectors (`begin`, `end`), each
    /// pointing to history entries whose date is at [`HISTORY_ENTRY_DATE`] and
    /// tag at [`HISTORY_ENTRY_TAG`].
    pub const OWNER_HISTORY: usize = 0x88;
    pub const CORE_HISTORY: usize = 0xa0;
    pub const HISTORY_ENTRY_DATE: usize = 0x10;
    pub const HISTORY_ENTRY_TAG: usize = 0x58;
    /// Its progress toward each institution, a vector (begin, end) of i32
    /// in fixed point by the institution's [`super::institution::INDEX`],
    /// 100 when it has it.
    pub const INSTITUTIONS: usize = 0xd0;
    /// The prosperity of the country state at [`STATE`], fixed point, in
    /// percent.
    pub const STATE_PROSPERITY: usize = 0x18;
}

/// One of the game's institutions (`common/institutions`), as its database
/// holds it.
pub mod institution {
    /// Its index among the institutions, i32: the order of the database's
    /// vector, which a province's progress and the world's appearances
    /// follow.
    pub const INDEX: usize = 0x10;
    /// Its key (`renaissance`), a `std::string`.
    pub const KEY: usize = 0x18;
    /// The database's vector (begin, end) of pointers to institutions, from
    /// the database its getter answers.
    pub const DATABASE_LIST: usize = 0x10;
}

/// An ability of one of the ages (`common/ages`), from the ages' database:
/// its getter (`0x8db70`) makes it on first use and keeps it at
/// `[0x242b9e0]`; its abilities of every age are a vector (begin, end) of
/// pointers at [`DATABASE_LIST`], in order of their [`INDEX`].
pub mod age_ability {
    /// Its index among every age's abilities, i32: what the command writes.
    pub const INDEX: usize = 0x10;
    /// The age it is of, a pointer to the age.
    pub const AGE: usize = 0x18;
    /// Its key (`ab_justified_wars`), a `std::string`.
    pub const KEY: usize = 0x98;
    /// The database's vector of every age's abilities.
    pub const DATABASE_LIST: usize = 0x60;
    /// An age's key (`age_of_discovery`), a `std::string`.
    pub const AGE_KEY: usize = 0x10;
}

/// A great project, a monument or a canal: its definition from
/// `common/great_projects` and its state in the world, one of the great
/// projects' manager's (`world::GREAT_PROJECTS`).
pub mod great_project {
    /// Each project's bytes in the manager's array.
    pub const SIZE: usize = 0x5e8;
    /// Its definition: a pointer whose key (`great_wall_of_china`), a
    /// `std::string`, is at [`DEFINITION_KEY`] and whose kind, u8, at
    /// [`DEFINITION_KIND`]: 1 a canal, 2 a monument.
    pub const DEFINITION: usize = 0x10;
    pub const DEFINITION_KEY: usize = 0x10;
    pub const DEFINITION_KIND: usize = 0x1d36;
    pub const CANAL: u8 = 1;
    /// The definition's site, the province it is built in, i32 (0 for
    /// none), and whether it may be built and moved anywhere instead, u8.
    pub const DEFINITION_SITE: usize = 0x1d30;
    pub const DEFINITION_MOVABLE: usize = 0x1d34;
    /// The province it stands in, i32; 0 for one the world does not have.
    pub const PROVINCE: usize = 0x5e0;
    /// Its tier, u8, from 0 to 3.
    pub const TIER: usize = 0x5e4;
}

/// A province's map data, at [`province::GEOMETRY`].
pub mod geometry {
    /// The province's ID again, i32.
    pub const ID: usize = 0x150;
    /// Its neighbors: a vector (begin, end) of [`super::adjacency`] records.
    pub const ADJACENT: usize = 0x168;
    /// Land and lake bits, u8.
    pub const TERRAIN: usize = 0x228;
    pub const LAND: u8 = 8;
    pub const LAKE: u8 = 0x10;
    /// The impassable bit, u8.
    pub const CLIMATE: usize = 0x229;
    pub const IMPASSABLE: u8 = 8;
    /// The province's name, a `std::string` of game text: the localisation
    /// of `PROV<id>`, or what it was renamed to.
    pub const NAME: usize = 0x10;
    /// Its terrain (see [`super::terrain`]), such as farmlands: not the land
    /// and lake bits of [`TERRAIN`].
    pub const TERRAIN_TYPE: usize = 0x30;
}

/// A kind of terrain, one of the map's [`map::TERRAINS`].
pub mod terrain {
    /// Its key as in map/terrain.txt (`farmlands`), a `std::string`.
    pub const NAME: usize = 0x118;
}

/// A kind of building.
pub mod building {
    /// Its index in the building database, i32; 0 for the placeholder that
    /// stands for none.
    pub const INDEX: usize = 0x14;
    /// Its key as in common/buildings (`marketplace`), a `std::string`.
    pub const NAME: usize = 0x28;
}

/// Something being built or done in a province: a building, regiments or
/// ships, a missionary's work, a colony, a core, a culture conversion.
pub mod construction {
    /// What it is, a token whose name is its key (`building_construction`).
    pub const KIND: usize = 8;
    /// Its start and end dates.
    pub const START: usize = 0x20;
    pub const END: usize = 0x24;
    /// Its progress, fixed point, from 0 to 1.
    pub const PROGRESS: usize = 0x30;
    /// Whose it is, a tag.
    pub const COUNTRY: usize = 0x40;
    /// What a building's or a military construction makes: a
    /// [`super::building`] or a [`super::unit_type`]; a great project's
    /// construction, the project's definition
    /// ([`super::great_project::DEFINITION`]).
    pub const MAKES: usize = 0x80;
    /// A great project's construction's builder, a tag, which its cancel
    /// and boost commands check against the country.
    pub const BUILDER: usize = 0x88;
}

/// A kind of regiment or ship, of class [`classes::UNIT_TYPE`].
pub mod unit_type {
    /// Which of a country's [`super::country::UNIT_KINDS`] it is, i32.
    pub const KIND: usize = 0x10;
    /// Its key as in common/units (`western_medieval_infantry`), a
    /// `std::string`.
    pub const NAME: usize = 0x60;
    /// The strength a regiment of it has at full, fixed point.
    pub const MAX_STRENGTH: usize = 0x58;
}

/// A connection to a neighbor, [`SIZE`] bytes: the neighbor's ID, the
/// province's own, the sea zone a strait crosses (i32 each) and the kind.
pub mod adjacency {
    pub const TO: usize = 0;
    pub const FROM: usize = 4;
    pub const THROUGH: usize = 8;
    pub const KIND: usize = 0x1c;
    pub const SIZE: usize = 0x24;
    /// Kinds: plain land, then `sea` (a strait), `river`, `impassable`, `canal`.
    pub const LAND: i32 = 0;
    pub const STRAIT: i32 = 1;
    pub const RIVER: i32 = 2;
    pub const CANAL: i32 = 4;
}

/// The map, at [`globals::MAP`].
pub mod map {
    /// The provinces: a vector (begin, end) of [`super::province::SIZE`]-byte
    /// records, the same the world's [`super::world::PROVINCES`] points to.
    pub const PROVINCES: usize = 0x6f0;
    /// The kinds of terrain: a vector (begin, end) of pointers to
    /// [`super::terrain`]s.
    pub const TERRAINS: usize = 0x758;
}

/// An army or a fleet.
pub mod unit {
    /// What the game's ID lookup answers for it: the unit is registered
    /// under its ID from here (docs/game/military/armies.md, "Identity").
    pub const ID_HOLDER: usize = 0x10;
    /// Its ID, u64, kept in saves.
    pub const ID: usize = 0x20;
    /// Its regiments: a vector (begin, end) of pointers.
    pub const REGIMENTS: usize = 0x30;
    /// The army it is attached to, and the [`super::list`] of those
    /// attached to it.
    pub const ATTACHED_TO: usize = 0x50;
    pub const FOLLOWERS: usize = 0x58;
    /// Two pointers and a vector (begin, end) of what it is busy with besides
    /// its task; all empty when it is idle.
    pub const CONTEXTS: [usize; 2] = [0x98, 0xa0];
    pub const CONTEXT_VECTOR: usize = 0xa8;
    /// The battle and the siege it is in.
    pub const BATTLE: usize = 0xc0;
    pub const SIEGE: usize = 0xc8;
    /// Its owner's tag.
    pub const OWNER: usize = 0xd0;
    /// The province it is in.
    pub const LOCATION: usize = 0xe8;
    /// Its route, a [`super::list`] of province IDs (i32).
    pub const PATH: usize = 0x100;
    /// Its task; [`super::globals::IDLE_TASK`] or null when idle.
    pub const TASK: usize = 0x1f8;
    /// An army's fleet while it is aboard one, null on land; a fleet's
    /// armies aboard, a [`super::list`] of them.
    pub const FLEET: usize = 0x218;
    pub const ABOARD: usize = 0x218;
    /// u8 each.
    pub const MOVEMENT_LOCKED: usize = 0x202;
    pub const RETREATING: [usize; 2] = [0x203, 0x204];
    pub const EXILED: usize = 0x207;
    /// u8: an army attached to the transports in its port, which it embarks
    /// on when they leave.
    pub const TO_TRANSPORT: usize = 0x20d;
    /// u8 each: a fleet carrying armies on its own, and a fleet mothballed.
    pub const AUTO_TRANSPORT: usize = 0x280;
    pub const MOTHBALLED: usize = 0x281;
    /// Methods of [`super::classes::ARMY`], by vtable offset.
    pub const LOCKED_IN_MOVE_SLOT: usize = 0x118;
    pub const CAN_ENTER: usize = 0x120;
    pub const MILITARY_TAG: usize = 0x138;
    /// The method of [`super::classes::ARMY`] and [`super::classes::FLEET`]
    /// that answers what its regiments or ships cost a month: (unit, out).
    pub const MAINTENANCE: usize = 0xb8;
}

/// A regiment of an army, or a ship of a fleet, as [`unit::REGIMENTS`]
/// holds them.
pub mod regiment {
    /// Its ID: the type, u32, then the number, u32.
    pub const ID: usize = 0x10;
    pub const NUMBER: usize = 0x14;
    /// Its unit type (see [`super::unit_type`]).
    pub const TYPE: usize = 0x20;
    /// Its strength and its morale, fixed point; a strength of 1 is a full
    /// regiment's, 1000 men.
    pub const STRENGTH: usize = 0x28;
    pub const MORALE: usize = 0x2c;
    /// Its name, a `std::string`.
    pub const NAME: usize = 0x68;
}

/// A task's methods an idle task has as [`super::classes::IDLE_TASK`] does,
/// by vtable offset.
pub mod task {
    pub const IDLE_METHODS: [usize; 3] = [0x50, 0x78, 0x80];
}

/// What a route query is told, as the game's own callers fill it: flags at
/// [`ONE_HOP`], an i32 at [`LIMIT`] and a tag at [`TAG`].
pub mod route_options {
    pub const SIZE: usize = 0x48;
    pub const ONE_HOP: usize = 8;
    pub const LIMIT: usize = 0xc;
    pub const TAG: usize = 0x14;
    /// The tag that names no country, `---`.
    pub const NO_TAG: u64 = 0x2d2d2d;
}

pub mod battle {
    /// The two sides, winner first once it is decided.
    pub const SIDES: [usize; 2] = [0x20, 0x28];
    /// Nonzero once the result is in, u8.
    pub const SETTLED: usize = 0x44;
}

/// A side in a battle.
pub mod side {
    /// Its units, a [`super::list`], and their count (i32).
    pub const UNITS: usize = 0xe8;
    pub const COUNT: usize = 0xf8;
}

/// The map manager, at [`world::MAP_MANAGER`].
pub mod map_manager {
    /// The current map mode, i32.
    pub const MODE: usize = 0x2c;
    /// The map mode before the current one, i32.
    pub const PREVIOUS_MODE: usize = 0x30;
    /// The application, as every idler keeps it.
    pub use crate::objects::application::idler::APPLICATION;
    /// Its pause state (see [`super::pause`]).
    pub const PAUSE: usize = 0x418;
    /// Its methods, by vtable offset: the refresh, and the one that answers
    /// its session (`objects::session`).
    pub const REFRESH: usize = 0xc8;
    pub const SESSION: usize = 0x80;
    /// Its method that shows one of the game's events to the player, by
    /// vtable offset: it makes an event window ([`super::classes::EVENT_WINDOW`])
    /// and adds it to [`POPUPS`].
    pub const SHOW_EVENT: usize = 0x108;
    /// The popup windows open on the map, a [`super::list`] of windows, each
    /// asked every frame whether it stays ([`super::popup::UPDATE`]); a node
    /// whose window closed while the list was walked is marked
    /// [`super::list::REMOVED`] and goes later.
    pub const POPUPS: usize = 0x78;
    /// What holds the diplomatic message icons, `gui::message_icon_holder`.
    pub const MESSAGE_ICON_HOLDER: usize = 0x1400;
    /// The panel button strip, the `floating_buttons` window of the
    /// menubar (docs/game/interface/extension-windows.md §5).
    pub const PANEL_BUTTONS: usize = 0x1198;
    /// The menubar's message windows, a [`super::list`] of the
    /// [`super::message_window`]s its message list shows, which go with
    /// that list.
    pub const MESSAGE_WINDOWS: usize = 0x4b8;
    /// The dialogs open from those icons, a [`super::list`].
    pub const OPEN_DIALOGS: usize = 0x370;
    /// Return to the main menu at its next frame, u8: the game starts
    /// `eu4.exe` again (docs/game/interface/main-menu.md).
    pub const RETURN: usize = 0x12e9;
    /// The in-game menu container window (`menu`, built by `0x8318f0`),
    /// whose `menu_panel` subwindow shows while the top-level in-game menu
    /// is open (docs/game/interface/main-menu.md).
    pub const MENU: usize = 0x12f0;
    /// Its minimap, a window it makes and never lets go: its destructor lets
    /// the others go, not this one.
    pub const MINIMAP: usize = 0x10e0;
    /// More of the session's interface it makes, in its rebuild (`0x81af10`),
    /// and its destructor never lets go, in the order the rebuild makes them
    /// but for the end-of-game summary, last (docs/game/interface/main-menu.md).
    /// Each has its deleting destructor in its vtable's first slot.
    pub const SESSION_WINDOWS: [usize; 19] =
        [0x12e0, 0x558, 0x1450, 0x11b8, 0x11b0, 0x1b80, 0x5ba0, 0x1280, 0x1288, 0x1290, 0x1270, 0x1278, 0x12c0, 0x12a8, 0x12b0, 0x1228, 0x1230, 0x1408, 0x1458];
    /// Lets its outliner go: `(outliner)`.
    pub const LET_OUTLINER_GO: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x81dc30);
    /// Lets its map modes' panel go: `(panel)`.
    pub const LET_MAP_MODES_GO: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x81de20);
    /// The in-game idler's per-frame window list (`0x6ecc80`): head pointer to
    /// nodes holding `CWindow*` at `+0`, next pointer at `+0x10`, and pending
    /// removal flag at `+0x18` (`docs/game/interface/window-construction.md`).
    pub const WINDOWS: usize = 0x90;
    /// `(map manager, window)`: takes a window off the map manager's windows.
    pub const TAKE_WINDOW_OFF: crate::points::GameFunction<2> = crate::points::GameFunction::at(0x6ecc80);
    /// Two more, which the game lets go with a function of their own (the
    /// rebuild calls it before it makes them again): the field and the
    /// function.
    pub const SESSION_OBJECTS: [(usize, crate::points::GameFunction<1>); 2] = [(0x1418, LET_OUTLINER_GO), (0x2448, LET_MAP_MODES_GO)];
    /// The size of [`MESSAGE_ICON_HOLDER`], which its function `0xdffca0`
    /// empties of its icons without freeing it.
    pub const MESSAGE_ICON_HOLDER_SIZE: usize = 0x7000;
}

/// A country's modifiers, at `+0x28c8`, which the country makes again in
/// place as they change, and copies whole from ones it makes on the stack.
pub mod modifiers {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };

    /// Calculation state (`0` empty/reset, `1` calculating, `2` ready), i32.
    pub const STATE: usize = 0;
    /// Sets of modifiers they copy from others and add to their own, a vector
    /// of pointers to [`super::classes::MODIFIER_SET`]s nothing else owns.
    /// Their destructor frees the vector, not the sets; their copy copies
    /// the pointers.
    pub const COPIES: usize = 0x6440;
    /// Their own set, the [`super::modifier_set`] the copies are added to.
    pub const OWN: usize = 8;
    /// The sets of what its legitimacy adds, made again as the modifiers are
    /// ([`super::modifier_set`]s): the first for every kind of legitimacy,
    /// the second a republic's for republican tradition below its whole.
    pub const LEGITIMACY_EFFECTS: usize = 0x2f08;
    pub const LEGITIMACY_EFFECTS_SECOND: usize = 0x2fc8;

    static WAITING_COUNT: AtomicUsize = AtomicUsize::new(0);
    static WAITING_OWNERS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    /// Records that the modifier-leak repair holds deferred sets waiting for
    /// `mods`'s destructor (`0x93ae10`) to run.
    pub fn mark_waiting(mods: usize) {
        let mut owners = WAITING_OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        if !owners.contains(&mods) {
            owners.push(mods);
            WAITING_COUNT.fetch_add(1, Ordering::Release);
        }
    }

    /// Clears `mods` once its destructor has drained any deferred sets.
    pub fn clear_waiting(mods: usize) {
        if WAITING_COUNT.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut owners = WAITING_OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = owners.iter().position(|&m| m == mods) {
            owners.swap_remove(pos);
            WAITING_COUNT.fetch_sub(1, Ordering::Release);
        }
    }

    /// Returns whether the modifier-leak repair currently holds deferred sets
    /// waiting for `mods`'s destructor. Uses a single relaxed atomic check when
    /// no modifiers anywhere are waiting.
    #[inline]
    pub fn has_waiting(mods: usize) -> bool {
        if WAITING_COUNT.load(Ordering::Acquire) == 0 {
            return false;
        }
        let owners = WAITING_OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        owners.contains(&mods)
    }
}

/// A set of modifiers, the base of [`classes::MODIFIER_SET`] and of the sets
/// a country's modifiers hold.
pub mod modifier_set {
    /// The sets added to it, a vector of pointers it does not own. A set's
    /// copy leaves the destination's as it was; its destructor frees the
    /// vector.
    pub const ADDED: usize = 0x38;
    /// Its values: a byte set when it keeps them by modifier, each at the
    /// modifier's place; otherwise as pairs. Either way an array of
    /// [`PAIR`]-byte pairs at [`PAIRS`], a modifier's index (i32), then its
    /// value (i32 thousandths), and their count (i32) at [`COUNT`]; a place
    /// kept by modifier that holds none holds [`NONE`].
    pub const BY_MODIFIER: usize = 0x10;
    pub const PAIRS: usize = 0x58;
    pub const COUNT: usize = 0x64;
    pub const PAIR: usize = 8;
    pub const NONE: i32 = 0x286;
    /// A named set's key, such as an event modifier's: a `std::string`.
    pub const NAME: usize = 0x158;
}

/// A named modifier a country or a province has: the named set of
/// modifiers it gives ([`super::modifier_set::NAME`]), the day it ends (a
/// day no later than [`NEVER`], 1.1.1, for none: one given for good holds
/// -1.1.1), and bytes set when it does not end and when the scripts hide
/// it.
pub mod named_modifier {
    pub const SET: usize = 0x30;
    pub const EXPIRES: usize = 0x44;
    pub const NEVER: i32 = 0x29c77f8;
    pub const PERMANENT: usize = 0x4a;
    pub const HIDDEN: usize = 0x4b;
}

/// The kinds of modifier, built into the code: a vector (begin, end) at
/// [`TYPES`] of [`SIZE`]-byte records by the modifier's index, each with its
/// key (a `std::string`) at [`KEY`] and its index at [`INDEX`].
pub mod modifier_type {
    pub const TYPES: usize = 0x2358080;
    pub const SIZE: usize = 0x60;
    pub const KEY: usize = 0;
    pub const INDEX: usize = 0x54;
}

/// The map modes' panel, at the map manager's `+0x2448`, which the game
/// lets go with `0x81de20`: it hides its window and takes it off the map
/// manager's windows, and never kills it.
pub mod map_modes {
    /// Its window, with the map modes' entries.
    pub const WINDOW: usize = 8;
}

/// The panels of the units the player selected, at the map manager's
/// `+0x5ba0`, of [`classes::UNIT_VIEW`], which the interface rebuild deletes
/// and makes again.
pub mod unit_view {
    /// The map manager, among whose windows it puts its own.
    pub const MAP_MANAGER: usize = 8;
    /// The window of the selection's bar (`multi_unitpanel`: how many units
    /// are selected, and the buttons to merge, reorganize and deselect them).
    /// Made again, it is taken off the map manager's windows and killed;
    /// the unit view's destructor never lets it go.
    pub const SELECTION_BAR: usize = 0x200;
}

/// The outliner, at the map manager's `+0x1418`, which the game lets go
/// with `0x81dc30`.
pub mod outliner {
    /// Its categories, [`CATEGORY_COUNT`] of [`CATEGORY_SIZE`] bytes each:
    /// each holds the outliner's entries of the category, a [`super::list`]
    /// at [`ENTRIES`]; the first holds the categories' headers, each holding
    /// its window. Its refresh tells [`VIEW`] by its method [`VIEW_EMPTIED`],
    /// then deletes the entries by their first slots before it makes them
    /// again; `0x81dc30` lets the nodes go, and the headers stay.
    pub const CATEGORIES: usize = 0x18;
    pub const CATEGORY_SIZE: usize = 0x28;
    pub const CATEGORY_COUNT: usize = 0x1a;
    pub const ENTRIES: usize = 8;
    /// What shows the entries, and its method the refresh calls first.
    pub const VIEW: usize = 0x4b0;
    pub const VIEW_EMPTIED: usize = 0x48;
}

/// The map manager's pause state, at [`map_manager::PAUSE`].
pub mod pause {
    /// The map manager it belongs to.
    pub const MANAGER: usize = 0x50;
    /// The player's pause, u8: nonzero once the player paused the game (or
    /// remote control or an extension did); when it is zero and the game is
    /// paused, windows hold it paused.
    pub const PLAYER_PAUSED: usize = 0x48;
}

/// One of the map manager's [`map_manager::MESSAGE_WINDOWS`].
pub mod message_window {
    /// Closed, u8: its popup is gone. The in-game load marks every one so.
    pub const CLOSING: usize = 0x1d0;
    /// The popup it holds, made with it and never let go by it.
    pub const POPUP: usize = 0x130;
}

/// A window among the map manager's [`map_manager::POPUPS`].
pub mod popup {
    /// Its update, by vtable offset: whether it stays, u8.
    pub const UPDATE: usize = 0x18;
}

/// One of the game's events shown to a player and not answered yet, one of
/// the world's [`world::PENDING_EVENTS`], [`SIZE`] bytes.
pub mod pending_event {
    /// The event (see [`super::event`]).
    pub const EVENT: usize = 0x10;
    /// The last day to answer, i32; later, the event window picks an option.
    pub const DEADLINE: usize = 0x20;
    /// Its id, i32, unique in the save.
    pub const ID: usize = 0x24;
    pub const SIZE: usize = 0x28;
}

/// One of the game's events, as its files define it.
pub mod event {
    /// Its numeric id (`u32`), used in event logs and trigger counters.
    pub const NUMBER: usize = 0x14;
    /// Its id in the game's files (`flavor_fra.1`), a `std::string`.
    pub const NAME: usize = 0x20;
    /// Its trigger, a content trigger (`game::conditions`), which firing it
    /// from script asks first.
    pub const TRIGGER: usize = 0x40;
    /// Its options: a vector (begin, end) of pointers to
    /// [`super::event_option`]s.
    pub const OPTIONS: usize = 0x790;
    /// The localisation key of its title, a `std::string`.
    pub const TITLE: usize = 0x7e0;
}

pub mod event_option {
    /// The localisation key of its text, a `std::string`.
    pub const NAME: usize = 0x88;
    /// Its trigger, a content trigger: whether it may be chosen.
    pub const TRIGGER: usize = 0xa8;
}

/// An event window, of [`classes::EVENT_WINDOW`], among the map manager's
/// popups.
pub mod event_window {
    /// The event, the scope it happens in (an object of the window's own,
    /// copied from the pending event's) and the pending event's id (i32).
    pub const EVENT: usize = 0x48;
    pub const SCOPE: usize = 0x50;
    pub const PENDING: usize = 0x120;
    /// Nonzero while the window is open, u8; choosing an option clears it.
    pub const OPEN: usize = 0x124;
}

pub use super::list;
use crate::points::Point;

pub fn points() -> Vec<Point> {
    use self::{functions::*, globals::*, *};
    vec![
        // The player's country, as the game's own getter reads it.
        Point::keep(
            0x811b20usize,
            "48 8b 05 51 e3 b2 01 80 b8 66 1e 00 00 07 75 17 80 b8 6f 1e 00 00 00 74 0e 48 8b 80 68 1e 00 00 48 89 02 48 8b c2 c3 \
             48 8b 80 60 1e 00 00 48 89 02 48 8b c2 c3",
            "player country",
        )
        .uses(&[WORLD, world::PLAYER_KIND, world::OBSERVE as usize, world::IN_VIEW_VALID, world::IN_VIEW, world::PLAYER]),
        Point::keep(0x9c376usize, "48 8b 0d fb 3a 2a 02 8b 44 24 60 39 81 d0 1d 00 00", "world date").uses(&[WORLD, world::DATE]),
        Point::keep(0x10a5213usize, "48 8b 05 5e ac 29 01 80 b8 10 1e 00 00 00", "daily update flag").uses(&[WORLD, world::DAILY_UPDATE]),
        Point::keep(0xa3595usize, "48 8b 05 dc c8 29 02 48 8b 88 00 1e 00 00", "world map manager").uses(&[WORLD, world::MAP_MANAGER]),
        // The panel button strip, fetched from the menubar as the interface
        // is made.
        Point::keep(0x81c19dusize, "49 89 86 98 11 00 00", "panel button strip").uses(&[map_manager::PANEL_BUTTONS]),
        Point::keep(0x80b241usize, "48 89 86 e0 10 00 00", "map manager minimap").uses(&[map_manager::MINIMAP]),
        // The interface rebuild keeping what the map manager's destructor
        // never lets go.
        Point::keep(0x81b2e1usize, "49 89 86 e0 12 00 00", "map manager window 0x12e0").uses(&[0x12e0]),
        Point::keep(0x81b453usize, "49 89 86 58 05 00 00", "map manager window 0x558").uses(&[0x558]),
        Point::keep(0x81c902usize, "49 89 86 50 14 00 00", "map manager window 0x1450").uses(&[0x1450]),
        Point::keep(0x81cd5eusize, "49 89 86 b8 11 00 00", "map manager window 0x11b8").uses(&[0x11b8]),
        Point::keep(0x81cdb5usize, "49 89 86 80 1b 00 00", "map manager window 0x1b80").uses(&[0x1b80]),
        Point::keep(0x81cdefusize, "49 89 86 a0 5b 00 00", "map manager window 0x5ba0").uses(&[0x5ba0]),
        Point::keep(0x81d091usize, "49 89 86 58 14 00 00", "map manager window 0x1458").uses(&[0x1458]),
        Point::keep(0x81d200usize, "49 89 86 80 12 00 00", "map manager window 0x1280").uses(&[0x1280]),
        Point::keep(0x81d224usize, "49 89 86 88 12 00 00", "map manager window 0x1288").uses(&[0x1288]),
        Point::keep(0x81d248usize, "49 89 86 90 12 00 00", "map manager window 0x1290").uses(&[0x1290]),
        Point::keep(0x81d26cusize, "49 89 86 70 12 00 00", "map manager window 0x1270").uses(&[0x1270]),
        Point::keep(0x81d290usize, "49 89 86 78 12 00 00", "map manager window 0x1278").uses(&[0x1278]),
        Point::keep(0x81d2d5usize, "49 89 86 c0 12 00 00", "map manager window 0x12c0").uses(&[0x12c0]),
        Point::keep(0x81d31ausize, "49 89 86 a8 12 00 00", "map manager window 0x12a8").uses(&[0x12a8]),
        Point::keep(0x81d33eusize, "49 89 86 b0 12 00 00", "map manager window 0x12b0").uses(&[0x12b0]),
        Point::keep(0x81d495usize, "49 89 86 28 12 00 00", "map manager window 0x1228").uses(&[0x1228]),
        Point::keep(0x81d4b6usize, "49 89 86 30 12 00 00", "map manager window 0x1230").uses(&[0x1230]),
        Point::keep(0x81d4dausize, "49 89 86 08 14 00 00", "map manager window 0x1408").uses(&[0x1408]),
        Point::keep(0x81cd7busize, "49 89 b6 b0 11 00 00", "map manager window 0x11b0").uses(&[0x11b0]),
        Point::keep(0x81b7c0usize, "49 89 86 18 14 00 00", "map manager window 0x1418").uses(&[0x1418]),
        Point::keep(0x81c509usize, "49 89 86 48 24 00 00", "map manager window 0x2448").uses(&[0x2448]),
        // The unit view makes its selection's bar again: the old one off the
        // map manager's windows first.
        Point::keep(
            0x14756f4usize,
            "48 8b d9 48 8b 79 08 40 32 f6 48 8b 91 00 02 00 00 48 85 d2 74 0f 0f b6 b2 f5 00 00 00 48 8b cf e8 67 75 27 ff",
            "unit view selection bar",
        )
        .uses(&[unit_view::MAP_MANAGER, unit_view::SELECTION_BAR]),
        Point::keep(0x81d568usize, "49 89 86 00 14 00 00", "map manager message icon holder").uses(&[map_manager::MESSAGE_ICON_HOLDER]),
        Point::keep(0x814824usize, "49 8b 8d b8 04 00 00", "map manager message windows").uses(&[map_manager::MESSAGE_WINDOWS]),
        // A message window that is not closed has its popup closed as it
        // goes out of date; it holds the popup it is made with.
        Point::keep(
            0x8147f5usize,
            "80 bf d0 01 00 00 00 75 26 8b 8f cc 01 00 00 48 8b 05 6d b6 b2 01 39 88 d0 1d 00 00 0f 8e a5 00 00 00 48 8b 8f 30 01 00 00",
            "message window popup",
        )
        .uses(&[message_window::CLOSING, message_window::POPUP]),
        Point::keep(0x123f9e1usize, "4c 89 a6 30 01 00 00", "message window keeps its popup").uses(&[message_window::POPUP]),
        // The country tags' setup gives a country its array of bytes.
        Point::keep(0x283d8dusize, "48 89 83 a0 10 00 00", "country entry bytes").uses(&[country::ENTRY_BYTES]),
        // A rebel faction's destructor leaves its provinces be while the
        // world is being cleared.
        Point::keep(0xaa02cbusize, "48 8b 35 a6 fb 89 01 80 be 85 74 00 00 00 0f 85 e9 00 00 00", "rebel faction provinces").uses(&[WORLD, world::CLEARING]),
        // The country's clear lets its rebel factions' vector go.
        Point::keep(0x2e2209usize, "48 8d 9f 68 0e 00 00 48 8d 45 0f 48 3b d8 74 13 48 8b cb e8 9f c8 da ff 4c 89 2b 4c 89 6b 08 4c 89 6b 10", "country rebel factions")
            .uses(&[country::REBEL_FACTIONS]),
        // A mercenary company's leader, which the game takes for one only
        // when it answers that it is.
        Point::keep(0x8fe37cusize, "48 8b 49 48 48 85 c9 0f 84 2e 0a 00 00 48 8b 01 ff 50 50 84 c0", "mercenary company leader")
            .uses(&[mercenary_company::LEADER, leader::REAL]),
        // The outliner's refresh deletes every category's entries; its
        // function that lets it go lets only the nodes go.
        Point::keep(
            0x1290640usize,
            "48 0f be c6 48 8d 0c 80 49 8d 3c ce 48 8b 5f 08 48 85 db 74 1e 48 8b 0b 48 85 c9 74 0a 48 8b 01 ba 01 00 00 00 ff 10",
            "outliner entries deleted",
        )
        .uses(&[outliner::ENTRIES]),
        Point::keep(0x12906a2usize, "ff c6 83 fe 1a", "outliner categories").uses(&[outliner::CATEGORY_COUNT]),
        Point::keep(0x1290618usize, "49 8b 8f b0 04 00 00 48 85 c9 74 06 48 8b 01 ff 50 48", "outliner view emptied").uses(&[outliner::VIEW, outliner::VIEW_EMPTIED]),
        Point::keep(0x81dcb8usize, "48 8d 4b 18 4c 8d 0d 1d f0 a6 00 ba 28 00 00 00 44 8d 42 f2", "outliner categories' nodes let go")
            .uses(&[outliner::CATEGORIES, outliner::CATEGORY_SIZE]),
        // A country's modifiers keep the sets they copy, and their destructor
        // frees only the vector.
        Point::keep(0x931d69usize, "48 8b 5d 67 48 8b 0b 48 81 c1 40 64 00 00 48 8b 51 08 48 3b 51 10 74 14 4c 89 2a", "modifier copies kept")
            .uses(&[modifiers::COPIES]),
        Point::keep(0x93ae6dusize, "48 8d 8b 40 64 00 00 e8 47 3c 75 ff", "modifier copies' vector freed").uses(&[modifiers::COPIES]),
        Point::keep(0x3eaf2busize, "48 8d 05 ae 7b 85 01", "modifier set copied").uses(&[classes::MODIFIER_SET]),
        Point::keep(0x931da2usize, "48 8b 0b 48 83 c1 08 49 8b d5 e8 6f 86 fb ff", "modifier copy added to the modifiers' own set").uses(&[modifiers::OWN]),
        Point::keep(0x8ea5ccusize, "48 8b 55 40 48 8d 4d 38 4c 8b 7c 24 20", "modifier set added to a set's list").uses(&[modifier_set::ADDED]),
        Point::keep(0x943bdusize, "48 8d 4b 38 48 89 43 50 c7 43 64 00 00 00 00 e8 ef a6 ff ff", "modifier set's list freed").uses(&[modifier_set::ADDED]),
        // The modifiers' copy copies their own set by a set's copy, which
        // copies its name, its shared sets and its values, and leaves the
        // destination's list of sets added as it was.
        Point::keep(0x3296c9usize, "48 8b f9 48 83 c1 08 48 83 c2 08 e8 f7 0b 5c 00", "modifiers' own set copied").uses(&[modifiers::OWN]),
        Point::keep(0x8ea2d0usize, "40 53 55 57 48 83 ec 20 48 8b 02 48 8b e9 48 8b ca 48 8b fa ff 50 40", "modifier set copy"),
        Point::keep(0x8ea316usize, "33 db 48 8d 97 a8 00 00 00 48 8d 8d a8 00 00 00 89 5d 64", "modifier set copy's shared sets and values"),
        // An agent of the AI that retires leaves its parent's agents for
        // those retired, which the parent's update deletes; the parent's
        // destructor lets both lists' nodes go.
        Point::keep(0x14a1f0usize, "48 8d 8f 50 0c 00 00", "AI agent retires").uses(&[ai_king::AGENTS]),
        Point::keep(0x14b2e5usize, "48 8b 9f c8 0a 00 00", "AI retired agents deleted").uses(&[ai_king::RETIRED]),
        Point::keep(0x14833fusize, "48 8b 8f 50 0c 00 00", "AI agents' nodes let go").uses(&[ai_king::AGENTS]),
        Point::keep(0x148422usize, "48 8b 8f c8 0a 00 00", "AI retired agents' nodes let go").uses(&[ai_king::RETIRED]),
        // The saver writes the Empire's religious status, and the
        // achievements' lists.
        Point::keep(0x75117busize, "45 8b 86 18 24 00 00", "world religious status").uses(&[world::HRE_RELIGION_STATUS]),
        Point::keep(0x96080usize, "48 83 ec 28 48 8b 05 05 78 2a 02 48 85 c0", "achievements").uses(&[ACHIEVEMENTS]),
        Point::keep(0x751b07usize, "84 db 74 06 48 83 c0 38 eb 06 48 05 88 00 00 00", "achievement lists").uses(&[achievements::WHEN_POSSIBLE, achievements::WHEN_NOT]),
        Point::keep(0x751b2cusize, "4c 8d 40 50 ba 8a 33 00 00", "completed achievements").uses(&[achievements::COMPLETED]),
        Point::keep(0x9694dusize, "48 8b 89 80 00 00 00 48 c1 e9 20 66 85 c9", "achievement expected player tag").uses(&[achievements::PLAYER_TAG]),
        // A religion's saver, which says which of the Empire's religions it is.
        Point::keep(0x99b60usize, "48 89 5c 24 10 57 48 83 ec 20 48 8b 05 27 22 39 02 48 85 c0", "religions").uses(&[RELIGIONS]),
        Point::keep(0xa7bdb4usize, "48 39 68 60", "Empire religion").uses(&[religions::HRE]),
        Point::keep(0xa7be0ausize, "48 39 68 68", "Empire heretic religion").uses(&[religions::HRE_HERETIC]),
        Point::keep(0xa7be5ausize, "48 39 68 70", "original Empire religion").uses(&[religions::ORIGINAL_HRE]),
        Point::keep(0xa7beaausize, "48 39 68 78", "original Empire heretic religion").uses(&[religions::ORIGINAL_HRE_HERETIC]),
        // The ironman exit save, which writes only for an ironman session.
        Point::keep(0x5cc17ausize, "48 8b 3d f7 3c d7 01 80 bf d0 24 00 00 00", "world ironman").uses(&[WORLD, world::IRONMAN]),
        // The in-game load reading its request.
        Point::keep(0x5d059fusize, "4c 8b 71 38", "load request map manager").uses(&[load_request::MAP_MANAGER]),
        Point::keep(0x5d0714usize, "80 7e 40 00", "load request cloud").uses(&[load_request::CLOUD]),
        Point::keep(0x5d093busize, "4c 8d 46 20", "load request folders").uses(&[load_request::FOLDERS]),
        Point::keep(0x5d0a08usize, "48 8b 46 48", "load request context").uses(&[load_request::CONTEXT]),
        Point::keep(0x9b811usize, "4c 8b 25 60 46 2a 02 48 8b bb 88 00 00 00 48 63 07 48 69 c0 10 2e 00 00 49 03 84 24 a8 1c 00 00", "province by ID")
            .uses(&[WORLD, province::SIZE, world::PROVINCES]),
        // The fog of war refresh reads the player and whether there is fog.
        Point::keep(
            0x827610usize,
            "80 bb 66 1e 00 00 07 75 12 80 bb 6f 1e 00 00 00 74 09 48 8b bb 68 1e 00 00 eb 07 48 8b bb 60 1e 00 00 80 bb a6 23 00 00 00",
            "world fog",
        )
        .uses(&[world::PLAYER, world::FOG]),
        // A country finding itself by its tag.
        Point::keep(0xb239cusize, "4c 8b 05 2d b5 28 02 48 8b 41 20 48 c1 e8 20 48 0f bf d0 49 8b 80 18 01 00 00 48 8b 1c d0", "country by tag")
            .uses(&[COUNTRY_MANAGER, country::TAG, tag::INDEX, countries::LIST]),
        // The country manager, made, hands its country array to 0xb510f0,
        // which walks it to its length, reading each country's tag.
        Point::keep(0xb510c6usize, "48 89 05 03 c8 7e 01 48 8d 90 10 01 00 00", "country array").uses(&[COUNTRY_MANAGER, countries::ARRAY]),
        Point::keep(
            0xb5113fusize,
            "41 8b 46 14 4d 8b 76 08 48 98 49 8d 2c c6 4c 3b f5 0f 84 1c 01 00 00 48 89 74 24 50 4c 89 64 24 58 4c 8d 25 39 ea 15 01              4c 89 7c 24 60 45 33 ff 90 8b 57 14 49 8b 1e 8b 77 10 8d 42 01 48 8b 5b 20",
            "country array walk",
        )
        .uses(&[countries::COUNT - countries::ARRAY, countries::LIST - countries::ARRAY, country::TAG]),
        Point::keep(0xb252eusize, "49 8b 89 48 15 00 00 4d 63 81 54 15 00 00 49 c1 e0 04 4c 03 c1", "country wars")
            .uses(&[country::HOSTILE, country::HOSTILE_COUNT, 4]),
        // The country snapshot (docs/game/countries/countries.md). The country
        // writer in saves: each field, then its key's token.
        Point::keep(
            0x2df116usize,
            "49 8d 97 f8 0c 00 00 48 8d 8d 00 11 00 00 e8 c7 65 db ff 4c 8b c0 ba a1 29 00 00 48 8b ce e8 a7 89 42 01 \
             49 8d 97 d8 0b 00 00 48 8d 8d 10 11 00 00 e8 a4 65 db ff 4c 8b c0 ba 86 28 00 00 48 8b ce e8 84 89 42 01 \
             49 8d 97 b0 0b 00 00 48 8d 8d 18 11 00 00 e8 81 65 db ff 4c 8b c0 ba 76 28 00 00",
            "country prestige, stability and treasury",
        )
        .uses(&[country::PRESTIGE, country::STABILITY, country::TREASURY]),
        Point::keep(
            0x2e00a9usize,
            "49 8d 97 b8 0d 00 00 48 8d 8d 00 11 00 00 e8 34 56 db ff 4c 8b c0 ba 3f 28 00 00 48 8b ce e8 14 7a 42 01 \
             49 8d 97 bc 0d 00 00 48 8d 8d 10 11 00 00 e8 11 56 db ff 4c 8b c0 ba 73 29 00 00",
            "country manpower",
        )
        .uses(&[country::MANPOWER, country::MAX_MANPOWER]),
        Point::keep(0x2e0b23usize, "4d 8d 87 60 02 00 00 ba b2 2a 00 00", "country monarch points").uses(&[country::POWER]),
        Point::keep(
            0x2ddee6usize,
            "49 8d 8f f0 18 00 00 e8 ce a6 db ff 84 c0 74 1c 49 8d 8f f0 18 00 00 e8 1e 70 db ff 4c 8b c0 ba b6 2c 00 00",
            "country overlord",
        )
        .uses(&[country::OVERLORD]),
        Point::keep(
            0x2def0cusize,
            "49 8d 97 18 1a 00 00 41 b8 db 2e 00 00 48 8b ce e8 9f 20 14 00 49 8d 97 b8 19 00 00 41 b8 9b 2e 00 00",
            "country subjects and allies",
        )
        .uses(&[country::SUBJECTS, country::ALLIES]),
        // The triggers on monarch points, one for each kind: the country by
        // its tag, then its points of that kind.
        Point::keep(
            0xcb4197usize,
            "48 8b 4f 48 48 8b 05 2e 97 68 01 48 c1 e9 20 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 14 c8 8b 8a 60 02 00 00",
            "administrative points",
        )
        .uses(&[COUNTRY_MANAGER, tag::INDEX, countries::LIST, country::POWER]),
        Point::keep(0xcb4c0dusize, "48 8b 05 bc 8c 68 01 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 34 c8 48 81 c6 64 02 00 00", "diplomatic points")
            .uses(&[COUNTRY_MANAGER, countries::LIST, country::POWER_DIP]),
        Point::keep(0xcb566dusize, "48 8b 05 5c 82 68 01 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 34 c8 48 81 c6 68 02 00 00", "military points")
            .uses(&[COUNTRY_MANAGER, countries::LIST, country::POWER_MIL]),
        // The trade favors for trust window's button: the record the other
        // country keeps of the player, the trust and the favors in it.
        Point::keep(0xeebc95usize, "49 8b 82 10 15 00 00 8b 4c d0 20 44 0f b6 4c d0 1e", "relation's trust and favors").uses(&[
            country::RELATIONS,
            country::RELATION_FAVORS,
            country::RELATION_TRUST,
        ]),
        // A relation's writer in saves: its country's opinion modifiers
        // toward the other, by the other's index, each written in turn.
        Point::keep(
            0xa66935usize,
            "41 3b 88 14 03 00 00 7d 5f 48 8b d1 49 8b 88 08 03 00 00 48 8d 04 52 83 7c c1 14 00 74 4a 48 8d 04 52 4d 89 7b 20 48 8b 74 c1 08 48 63 44 c1 14",
            "opinion modifiers toward a country",
        )
        .uses(&[country_diplomacy::OPINIONS_ITEMS, country_diplomacy::OPINIONS, country_diplomacy::OPINIONS_COUNT, country_diplomacy::OPINIONS_LIST]),
        // An opinion modifier's writer in saves: its type's key, then (after
        // the date) the token of `current_opinion` and its value.
        Point::keep(0x94963fusize, "48 8b 59 10 48 8b fa 48 8b f1 ba 68 29 00 00 48 8b cf 48 83 c3 10", "opinion modifier type key")
            .uses(&[opinion_modifier::TYPE, opinion_modifier::TYPE_KEY]),
        Point::keep(0x94969busize, "8b 5e 20 ba ca 2d 00 00", "opinion modifier value").uses(&[opinion_modifier::VALUE]),
        // The sell province window leaving out the capital.
        Point::keep(0x13a3397usize, "48 8b 80 18 01 00 00 48 8b 0c d0 48 8b 03 48 39 81 b0 14 00 00", "country capital").uses(&[country::CAPITAL]),
        // Walking a country's allies, as the AI does.
        Point::keep(0x3a37a7usize, "48 8b bf b8 19 00 00 48 85 ff 0f 84 19 07 00 00 44 8b 45 d8 0f 1f 44 00 00 48 8b 0f 48 8b 7f 10", "country allies")
            .uses(&[country::ALLIES, list::ITEM, list::NEXT]),
        // The subject type a country is to its overlord, as the game's getter
        // finds it: its record of its overlord, the record's diplomacy, the
        // subject relation it keeps for the overlord, that relation's type.
        Point::keep(
            SUBJECT_TYPE,
            "80 b9 f7 18 00 00 00 74 4c 48 8b 81 f0 18 00 00 48 c1 e8 20 98 4c 8d 04 c0 48 8b 81 10 15 00 00 4a 8b 14 c0 4a 8b 44 c0 10 \
             48 c1 e8 20 98 48 8b 8a 28 01 00 00 4c 63 82 34 01 00 00 49 c1 e0 04 4c 03 c1 49 3b c8 74 0d 39 01 74 0c 48 83 c1 10 49 3b c8 \
             75 f3 33 c0 c3 48 8b 41 08 48 85 c0 74 f4 48 8b 40 40 c3",
            "subject type",
        )
        .uses(&[
            country::OVERLORD + tag::VALID / 8,
            country::OVERLORD,
            country::RELATIONS,
            country::RELATION_OTHER,
            country_diplomacy::SUBJECTS,
            country_diplomacy::SUBJECT_COUNT,
            country_diplomacy::SUBJECT_SIZE,
            country_diplomacy::SUBJECT_RELATION,
            subject_relation::TYPE,
        ]),
        Point::keep(NO, "32 c0 c3", "answers no"),
        // A subject relation made: its class, its subject type.
        Point::keep(0x4e5d4busize, "48 8d 05 06 ba 79 01 48 89 03 4c 89 63 40", "subject relation")
            .uses(&[classes::SUBJECT_RELATION, subject_relation::TYPE]),
        // A subject relation's writer in saves: its subject type's key, then
        // the token of `subject_type`.
        Point::keep(0xa62b6cusize, "48 8b 7b 40 48 85 ff 74 2c 48 83 c7 10 ba 2a 35 00 00", "subject type key")
            .uses(&[subject_relation::TYPE, subject_type::KEY]),
        // A country's diplomacy cleared: no subjects, their storage kept.
        Point::keep(0x2e2ca7usize, "48 8b 87 18 1a 00 00 48 89 87 20 1a 00 00", "country subjects").uses(&[country::SUBJECTS, country::SUBJECTS + 8]),
        // The `is_rival` trigger walking the country's rivals.
        Point::keep(
            0xc848d6usize,
            "48 8b 83 48 22 00 00 48 85 c0 74 aa 48 c1 ea 20 66 66 0f 1f 84 00 00 00 00 00 48 8b 48 10 48 c1 e9 20 66 3b ca 74 0b 48 8b 40 28",
            "country rivals",
        )
        .uses(&[country::RIVALS, country::RIVAL_TAG, country::RIVAL_NEXT]),
        // The wars going on, walked; a war made: its class, its name, its
        // sides; the leaders of the sides, the first of each.
        Point::keep(0x291997usize, "48 8b 05 da e4 0a 02 48 8b b8 30 1e 00 00 48 63 80 3c 1e 00 00", "wars").uses(&[WORLD, world::WARS, world::WAR_COUNT]),
        Point::keep(
            0xd856ceusize,
            "48 8d 05 93 a0 f9 00 48 89 01 66 c7 41 10 00 00 33 f6 48 89 71 18 40 88 71 20 c7 41 24 f8 77 9c 02 48 89 71 28 48 89 71 38 \
             48 c7 41 40 0f 00 00 00 40 88 71 28 48 89 71 48 48 89 71 50 48 89 71 58 48 89 71 60 48 89 71 68 48 89 71 70 48 89 71 78 \
             48 89 b1 80 00 00 00 48 89 b1 88 00 00 00",
            "war",
        )
        .uses(&[
            classes::WAR,
            war::NAME,
            war::NAME + crate::game_string::SIZE,
            war::NAME + crate::game_string::CAPACITY,
            war::ATTACKERS,
            war::ATTACKERS + 8,
            war::DEFENDERS,
            war::DEFENDERS + 8,
        ]),
        Point::keep(
            0xd8950ausize,
            "48 8b 41 48 48 8b fa 48 8b da 48 c1 ef 20 41 0f b6 e8 48 8b f1 48 8b 10 48 c1 ea 20 66 3b d7 0f 84 b1 01 00 00 48 8b 41 78",
            "war leaders",
        )
        .uses(&[war::ATTACKERS, war::DEFENDERS]),
        // The fog of war refresh walks a country's units.
        Point::keep(
            0x827c59usize,
            "48 8b 9d 18 0d 00 00 48 85 db 0f 84 0f 01 00 00 0f 1f 80 00 00 00 00 48 8b 33 48 8b 5b 10 48 8b 06 48 8b ce ff 90 80 00 00 00 \
             84 c0 74 49 48 8b 8e d0 00 00 00 48 8b c1",
            "country units",
        )
        .uses(&[country::UNITS, list::ITEM, list::NEXT, unit::OWNER]),
        Point::keep(0x15d443usize, "4c 8b 35 8e 2a 1e 02 49 8b 8e f0 06 00 00 49 8b 86 f8 06 00 00", "map provinces").uses(&[MAP, map::PROVINCES, map::PROVINCES + 8]),
        // Whether a unit is exiled: its owner's tag, the special countries,
        // the flag.
        Point::keep(
            0x99cb6usize,
            "48 8b 93 d0 00 00 00 48 8b c2 48 c1 e8 38 84 c0 74 37 48 8b c2 48 c1 e8 30 3c 07 74 2c 48 c1 ea 20 0f bf c2 \
             3b 05 c4 3b 2a 02 74 1d 3b 05 f0 3b 2a 02 74 15 3b 05 ec 3b 2a 02 74 0d 0f b6 83 07 02 00 00",
            "unit exiled",
        )
        .uses(&[unit::OWNER, tag::VALID, tag::KIND, tag::REBELS as usize, tag::INDEX, SPECIAL_COUNTRIES[0], SPECIAL_COUNTRIES[1], SPECIAL_COUNTRIES[2], unit::EXILED]),
        // The unit constructor.
        Point::keep(0xd3ace9usize, "48 89 69 30 48 89 69 38", "unit regiments").uses(&[unit::REGIMENTS, unit::REGIMENTS + 8]),
        Point::keep(0xd3ad0busize, "48 8b 05 96 51 60 01 48 89 41 20", "unit ID").uses(&[unit::ID]),
        Point::keep(0xd3ad1eusize, "48 89 69 50", "unit attached to").uses(&[unit::ATTACHED_TO]),
        // The army panel's Attach to Transport button, toggled on; the fleet
        // panel's automatic transportation, toggled on, and its refusal of a
        // mothballed fleet.
        Point::keep(0x1487313usize, "0f b6 80 0d 02 00 00", "army attached to transport").uses(&[unit::TO_TRANSPORT]),
        Point::keep(0x14868abusize, "0f b6 80 80 02 00 00", "fleet auto transport").uses(&[unit::AUTO_TRANSPORT]),
        Point::keep(0x14863c2usize, "80 bd 81 02 00 00 00", "fleet mothballed").uses(&[unit::MOTHBALLED]),
        Point::keep(0xd3ad6eusize, "48 89 a9 98 00 00 00 48 89 a9 a0 00 00 00 48 89 a9 a8 00 00 00 48 89 a9 b0 00 00 00", "unit contexts")
            .uses(&[unit::CONTEXTS[0], unit::CONTEXTS[1], unit::CONTEXT_VECTOR, unit::CONTEXT_VECTOR + 8]),
        Point::keep(0xd3ae28usize, "48 89 af 00 01 00 00 48 89 af 08 01 00 00 89 af 10 01 00 00 c6 87 14 01 00 00 00", "unit route")
            .uses(&[unit::PATH + list::HEAD, unit::PATH + list::TAIL, unit::PATH + list::COUNT, unit::PATH + list::CHANGING]),
        // Stopping an army: its followers, where they are and what they are
        // in, its lock and its route.
        Point::keep(0xd4fcebusize, "48 8b 59 58 4c 8d 3d a2 b2 ee 00 45 33 f6 48 85 db 0f 84 9b 00 00 00 48 8b 3b 48 8b 5b 10", "army followers")
            .uses(&[unit::FOLLOWERS, ROUTE_POLICY, list::ITEM, list::NEXT]),
        Point::keep(
            0xd4fd28usize,
            "4c 8b bf e8 00 00 00 4d 85 ff 74 59 4c 8b b6 e8 00 00 00 4d 85 f6 74 4a 80 bf 04 02 00 00 00 75 41 80 bf 03 02 00 00 00 \
             0f 85 24 02 00 00 48 8b 8f c8 00 00 00 48 85 c9 74 0a 48 8b 01 ff 50 70 84 c0 74 1e 48 8b 8f c0 00 00 00",
            "army state",
        )
        .uses(&[unit::LOCATION, unit::RETREATING[1], unit::RETREATING[0], unit::SIEGE, unit::BATTLE]),
        Point::keep(0xd4fda4usize, "c6 86 02 02 00 00 00", "army movement lock").uses(&[unit::MOVEMENT_LOCKED]),
        Point::keep(
            0xd4fdf2usize,
            "48 8b 8e 00 01 00 00 48 85 c9 74 18 66 90 48 8b 59 10 ba 20 00 00 00 e8 e2 96 9e 00 48 8b cb 48 85 db 75 ea \
             4c 89 b6 00 01 00 00 4c 89 b6 08 01 00 00 44 89 b6 10 01 00 00",
            "army route clear",
        )
        .uses(&[unit::PATH + list::HEAD, list::NEXT, list::NODE_SIZE, unit::PATH + list::TAIL, unit::PATH + list::COUNT]),
        // Giving a unit the idle task.
        Point::keep(
            0x2dc549usize,
            "48 8b 05 d0 3a 06 02 48 85 c0 75 20 8d 48 10 e8 77 6d 75 01 c7 40 08 65 01 00 00 48 8d 0d 95 22 a4 01 48 89 08 48 89 05 ab 3a 06 02 \
             48 8b 8f f8 01 00 00",
            "idle task",
        )
        .uses(&[IDLE_TASK, classes::IDLE_TASK, unit::TASK]),
        // Moving an army: where it is, and a province added to its route.
        Point::keep(0xd5060dusize, "49 8b 87 e8 00 00 00 8b 58 20", "army location").uses(&[unit::LOCATION, province::ID]),
        Point::keep(
            0xd50733usize,
            "49 8b 9f 08 01 00 00 b9 20 00 00 00 e8 90 2b ce 00 89 30 48 89 58 08 48 c7 40 10 00 00 00 00 c6 40 18 00 49 89 87 08 01 00 00 \
             41 8b 97 10 01 00 00 8d 4a 01 41 89 8f 10 01 00 00 85 d2 74 06 48 89 43 10 eb 07 49 89 87 00 01 00 00",
            "route node",
        )
        .uses(&[
            unit::PATH + list::TAIL,
            list::NODE_SIZE,
            list::ITEM,
            list::PREVIOUS,
            list::NEXT,
            list::REMOVED,
            unit::PATH + list::COUNT,
            unit::PATH + list::HEAD,
        ]),
        // A route query's options, as the rebel hunt fills them.
        Point::keep(
            0x1c878eusize,
            "48 c7 45 c7 00 00 00 00 66 c7 45 cf 01 01 c7 45 d3 ff ff ff ff 44 89 65 d7 66 c7 45 db 2d 2d c7 45 dd 2d 00 00 00",
            "route options",
        ),
        // Fog of war on a province: its map data's bit and its own.
        Point::keep(0xa0b15ausize, "4c 8b 41 28 0f b6 c2 c0 e0 02 0f b6 fa 48 8b d9 41 80 a0 28 02 00 00 fb 41 08 80 28 02 00 00", "province map data")
            .uses(&[province::GEOMETRY, geometry::TERRAIN]),
        Point::keep(0xa075d1usize, "f6 81 59 09 00 00 20 74 23 f6 81 58 09 00 00 02", "province fog")
            .uses(&[province::FOGGED, province::FOGGED_BIT as usize, province::HIDDEN, province::HIDDEN_BIT as usize]),
        // The fog of war refresh's test of whether the player discovered a
        // province.
        Point::keep(0x827c0cusize, "44 0f b6 91 59 09 00 00 41 f6 c2 10 0f 84 44 04 00 00 45 8b ce 49 c1 e9 05 4c 8b 81 e0 05 00 00", "province discovery")
            .uses(&[province::FOGGED, province::UNDISCOVERED_BIT as usize, province::DISCOVERED_BY]),
        // A strait's sea zone and the units in it.
        Point::keep(
            0x96f691usize,
            "48 63 43 08 85 c0 0f 84 0f 01 00 00 48 8b 0d 34 08 9d 01 48 8b d0 e8 d4 b3 72 ff 48 8b 98 50 03 00 00",
            "strait units",
        )
        .uses(&[adjacency::THROUGH, province::UNITS]),
        // The province writer in saves.
        Point::keep(0x9d70fbusize, "49 8d 97 68 04 00 00", "province owner").uses(&[province::OWNER]),
        Point::keep(0x9d71adusize, "49 8d 97 70 04 00 00", "province controller").uses(&[province::CONTROLLER]),
        Point::keep(0x9d7d67usize, "45 8b 67 20", "province ID").uses(&[province::ID]),
        // The route edge check: impassable, the kind of connection, the
        // neighbors, land.
        Point::keep(0x96f88dusize, "49 8b 47 28 f6 80 29 02 00 00 08 0f 85 81 03 00 00 48 8b 9c 24 a8 00 00 00 8b 43 1c", "province impassable")
            .uses(&[province::GEOMETRY, geometry::CLIMATE, geometry::IMPASSABLE as usize, adjacency::KIND]),
        Point::keep(0x96fa7busize, "4d 8b a6 70 01 00 00 4d 2b a6 68 01 00 00", "province neighbors").uses(&[geometry::ADJACENT + 8, geometry::ADJACENT]),
        // The map's set-up: the ID, land and not lake.
        Point::keep(0x87bd78usize, "89 bb 50 01 00 00", "map data ID").uses(&[geometry::ID]),
        Point::keep(0x87be67usize, "80 a3 28 02 00 00 ef 80 8b 28 02 00 00 08", "map data land").uses(&[geometry::TERRAIN, geometry::LAND as usize]),
        // Reading adjacencies.csv: a new connection.
        Point::keep(
            0x8802d6usize,
            "49 8b 57 08 49 3b 57 10 0f 84 dc 01 00 00 44 89 1a 44 89 72 04 8b 8d a0 00 00 00 89 4a 08 4c 89 52 0c 8b 4c 24 5c 89 4a 14 \
             89 42 18 44 89 62 1c 44 88 52 20 49 83 47 08 24",
            "adjacency record",
        )
        .uses(&[adjacency::TO, adjacency::FROM, adjacency::THROUGH, adjacency::KIND, adjacency::SIZE]),
        // Settling a battle; a side losing a unit.
        Point::keep(
            0x23a066usize,
            "80 7f 44 00 0f 85 e1 04 00 00 c6 47 44 01 4c 8b 05 fd 5d 10 02 45 84 f6 0f 85 e6 01 00 00 48 8b 57 20",
            "battle result",
        )
        .uses(&[battle::SETTLED, WORLD, battle::SIDES[0]]),
        Point::keep(0x23a0e3usize, "4c 8d 67 28", "battle loser").uses(&[battle::SIDES[1]]),
        Point::keep(0x21eb42usize, "48 8b b9 e8 00 00 00", "battle side units").uses(&[side::UNITS]),
        Point::keep(0x21ec87usize, "41 ff 8f f8 00 00 00", "battle side count").uses(&[side::COUNT]),
        // The map manager.
        Point::keep(0xb7f874usize, "49 8b 8e 18 04 00 00 e8 30 09 c6 ff", "map manager pause").uses(&[map_manager::PAUSE]),
        Point::keep(0x7e01cdusize, "48 8b 49 50", "pause owner").uses(&[pause::MANAGER]),
        Point::keep(0x82205cusize, "8b 5e 2c 8d 45 fe 83 f8 41 77 60", "map mode").uses(&[map_manager::MODE]),
        Point::keep(0x6ec52eusize, "8b 47 2c 3b c6 74 0d 83 fe 49 74 08 83 f8 49 74 03 89 47 30 89 77 2c", "map mode change")
            .uses(&[map_manager::MODE, map_manager::PREVIOUS_MODE]),
        // Classes, where their constructors set them.
        Point::keep(0x1a20aeusize, "48 8d 05 8b 04 aa 01 48 89 03", "army class").uses(&[classes::ARMY]),
        Point::keep(0x909600usize, "48 8d 05 d9 11 3c 01 48 89 03", "fleet class").uses(&[classes::FLEET]),
        Point::keep(0x8032deusize, "48 8d 05 7b 51 4b 01 48 89 06", "map manager class").uses(&[classes::MAP_MANAGER]),
        // Returning to the main menu: the question's answer sets the flag,
        // the map manager's frame acts on it.
        Point::keep(0x11bde0busize, "48 8b 83 b8 01 00 00 c6 83 14 01 00 00 01 c6 80 e9 12 00 00 01", "return to main menu answer")
            .uses(&[map_manager::RETURN]),
        Point::keep(0x815c9fusize, "41 80 bd e9 12 00 00 00", "return to main menu").uses(&[map_manager::RETURN]),
        // The player's pause key, resuming: refused past the end date
        // unless the player plays on (docs/game/day/time.md).
        Point::keep(0x8105bbusize, "8b 05 67 1d 7b 01 39 87 d0 1d 00 00 7e 0d 80 bf d8 1d 00 00 00 0f 84 25 02 00 00", "resume past the end date")
            .uses(&[END_DATE, world::DATE, world::PLAY_ON]),
        // The same, with no country to play: refused unless the game lets
        // an observer run time.
        Point::keep(
            0x8105d6usize,
            "80 bf 66 1e 00 00 07 75 12 80 bf 6f 1e 00 00 00 74 09 0f b6 87 6f 1e 00 00 eb 07 0f b6 87 67 1e 00 00 84 c0 75 0c              38 87 dc 74 00 00 0f 84 f3 01 00 00",
            "resume with no country",
        )
        .uses(&[world::PLAYER_KIND, world::OBSERVE as usize, world::IN_VIEW_VALID, world::PLAYER + 7, world::OBSERVER_RUNS_TIME]),
        // A province's snapshot (docs/game/provinces/provinces.md). The province
        // writer in saves: its name.
        Point::keep(0x9d6fb0usize, "49 8b 5f 28 48 83 c3 10", "province name").uses(&[province::GEOMETRY, geometry::NAME]),
        // The has_terrain trigger compares the province's terrain; the
        // map finds a terrain by its key among its terrains.
        Point::keep(0xcd915eusize, "48 8b 54 0a 28 48 8b 47 68 48 39 42 30", "province terrain").uses(&[province::GEOMETRY, geometry::TERRAIN_TYPE]),
        Point::keep(0x88a10ausize, "4c 8b b1 58 07 00 00 33 db 48 8b a9 60 07 00 00", "map terrains").uses(&[map::TERRAINS, map::TERRAINS + 8]),
        Point::keep(0x88a139usize, "48 81 c1 18 01 00 00", "terrain name").uses(&[terrain::NAME]),
        // The fort's defense: the level left while mothballed, or the
        // level.
        Point::keep(0xa0e890usize, "80 b9 f4 08 00 00 02 75 08 8b 81 dc 2d 00 00 eb 06 8b 81 e0 2d 00 00", "province fort level")
            .uses(&[province::MOTHBALL, province::MOTHBALLED as usize, province::FORT_LEVEL_MOTHBALLED, province::FORT_LEVEL]),
        // Whether a province has a building: the slot at the building's
        // index holds a building whose index is not 0.
        Point::keep(
            0x26a3dfusize,
            "4c 8b 8c 0a b0 03 00 00 48 8b 84 0a b8 03 00 00 49 2b c1 48 c1 f8 04 44 3b c0 7d 13 41 8b c0 48 03 c0 49 8b 04 c1 83 78 14 00",
            "province buildings",
        )
        .uses(&[province::BUILDINGS, province::BUILDINGS + 8, building::INDEX]),
        // The building database finds a building by its key.
        Point::keep(0x1e5ea0usize, "48 8b 33 48 8b d7 48 8d 4e 28", "building name").uses(&[building::NAME]),
        // The country writer in saves: each kind's unit type by its key,
        // for the seven kinds, in the order of the kinds' tokens.
        Point::keep(
            0x2e0191usize,
            "8b d7 49 8d 8f 48 0d 00 00 e8 81 de e3 ff 48 8b 08 e8 99 79 f8 ff 4c 8b c0 45 33 c9 41 8b d5 48 8b ce e8 08 7f 42 01 ff c7 83 ff 07",
            "country unit types",
        )
        .uses(&[country::UNIT_TYPES, country::UNIT_KINDS]),
        Point::keep(0x267b40usize, "48 8d 41 60 c3", "unit type name").uses(&[unit_type::NAME]),
        // infantry, cavalry, artillery, heavy_ship (these four in data),
        // light_ship, galley, transport.
        Point::keep(0x1dc2380usize, "81 27 00 00 80 27 00 00 82 27 00 00 84 27 00 00", "unit kind tokens"),
        Point::keep(
            0x2c7341usize,
            "66 0f 6f 05 37 b0 af 01 48 8d 0d 8c 39 19 02 f3 0f 7f 05 88 39 19 02 c7 05 8e 39 19 02 85 27 00 00 \
             c7 05 88 39 19 02 87 27 00 00 c7 05 82 39 19 02 86 27 00 00",
            "unit kind tokens",
        ),
        Point::keep(0xad8c5eusize, "48 8d 05 cb ab 20 01 48 89 01", "unit type class").uses(&[classes::UNIT_TYPE]),
        // Questions and offers (docs/game/diplomacy/questions-and-offers.md).
        // Removing a pending event: the world's array, each record's id.
        Point::keep(
            0x7570b8usize,
            "4c 63 81 ac 1e 00 00 33 ed 4c 8b f1 45 85 c0 0f 8e 82 01 00 00 4c 8b 91 a0 1e 00 00 45 33 c9 49 8d 42 24 0f 1f 44 00 00 \
             39 10 74 16 ff c5 49 ff c1 48 83 c0 28",
            "pending events",
        )
        .uses(&[world::PENDING_EVENT_COUNT, world::PENDING_EVENTS, pending_event::ID, pending_event::SIZE]),
        // Adding one: the event, its scope, the deadline and the id.
        Point::keep(
            0x757058usize,
            "49 63 c0 48 8d 0c 80 48 8b 45 08 48 8d 14 c8 41 8d 40 01 89 45 14 8b 44 24 28 89 42 08 4c 89 22 48 8b 44 24 30 48 89 42 10 \
             4c 89 72 18 8b 44 24 40 89 42 20 89 7a 24",
            "pending event record",
        )
        .uses(&[pending_event::EVENT, pending_event::DEADLINE, pending_event::ID]),
        // The map manager asking each popup whether it stays.
        Point::keep(0x6ea4e7usize, "49 8b 5c 24 78 48 85 db 74 58 48 8b 75 f7 48 8b 0b 48 8b 01 ff 50 18", "popups").uses(&[map_manager::POPUPS, popup::UPDATE]),
        // Adding a popup walks the list for one of its kind.
        Point::keep(
            0x6ecb14usize,
            "48 8b 5e 78 48 85 db 74 1c 0f 1f 00 48 8b 0b 48 8b 01 ff 50 08 84 c0 75 60 48 8b 43 10 48 8b d8 48 85 c0 75 e7",
            "map manager popups",
        )
        .uses(&[map_manager::POPUPS + list::HEAD, list::ITEM, list::NEXT]),
        // A popup that closes while the list is being walked is marked to go
        // later.
        Point::keep(0x6ea583usize, "41 80 bc 24 8c 00 00 00 00 74 06 c6 41 18 01", "popup gone").uses(&[map_manager::POPUPS + list::CHANGING, list::REMOVED]),
        // The event window's constructor: its class, the event, the scope,
        // the pending event's id, open.
        Point::keep(
            0x10b9b3busize,
            "48 8d 05 b6 f5 c9 00 48 89 03 48 8d 05 94 f5 c9 00 48 89 43 08 c7 43 30 ff ff ff ff 33 f6 48 89 73 38 48 89 7b 40 \
             4c 89 7b 48 48 8d 4b 50 49 8b d6 e8 2f 5b 01 ff 90 8b 45 60 89 83 20 01 00 00 40 88 b3 24 01 00 00",
            "event window",
        )
        .uses(&[classes::EVENT_WINDOW, event_window::EVENT, event_window::SCOPE, event_window::PENDING, event_window::OPEN]),
        // Choosing an option logs the event's id, and closes the window.
        Point::keep(0x10bc44cusize, "48 8b 56 48 48 83 c2 20", "event id").uses(&[event_window::EVENT, event::NAME]),
        Point::keep(0x10bc54busize, "c6 86 24 01 00 00 00", "event window closed").uses(&[event_window::OPEN]),
        // The event window's title and options.
        Point::keep(0x10ba2bfusize, "49 8b 57 48 48 81 c2 e0 07 00 00", "event title").uses(&[event_window::EVENT, event::TITLE]),
        Point::keep(0x6f2778usize, "48 8b 80 98 07 00 00 48 2b 87 90 07 00 00 48 c1 f8 03", "event options").uses(&[event::OPTIONS + 8, event::OPTIONS]),
        Point::keep(0x10bb6a8usize, "48 8d 97 88 00 00 00 48 8d 4d b8 e8 c8 9b fd fe", "event option text").uses(&[event_option::NAME]),
        // A popup that goes leaves the open dialogs too.
        Point::keep(0x6ea5deusize, "49 8b 8c 24 70 03 00 00 48 85 c9 74 79 0f 1f 44 00 00 48 39 39 74 0e", "open dialogs").uses(&[map_manager::OPEN_DIALOGS]),
        // In-game frame drawing checks whether the in-game menu window is open.
        Point::keep(0x81892dusize, "49 8b 87 f0 12 00 00 80 b8 f5 00 00 00 00", "in-game menu open check")
            .uses(&[map_manager::MENU, super::gui::window::OPEN]),
        Point::keep(map_manager::TAKE_WINDOW_OFF, "40 53 48 83 ec 20 48 8b d9 48 8b 89 90 00 00 00 48 85 c9", "take a window off the map manager's windows")
            .uses(&[map_manager::WINDOWS]),
        Point::keep(0x5cc282usize, "80 bf 81 74 00 00 00", "ironman exit save checks cloud flag").uses(&[world::CLOUD_IRONMAN]),
        Point::keep(ARMY_STRENGTH, "44 88 4c 24 20 4c 89 44 24 18 48 89 4c 24 08 55", "army strength evaluation"),
        Point::keep(MAP_DISTANCE_SQ, "40 53 48 81 ec 80 00 00 00 41 8b d8 4c 8b da 44", "squared map distance between two points"),
        Point::keep(IS_SEPARATED, "48 83 ec 28 48 8b 82 60 05 00 00 48 39 81 60 05 00 00", "province capital separation predicate"),
        Point::keep(PROVINCE_SEA_DIST, "4c 89 4c 24 20 4c 89 44 24 18 48 89 54 24 10 48", "province land/sea distance"),
        Point::keep(MAKE_NAMES, "48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57", "the map's names made"),
        Point::keep(
            0xd1a671usize,
            "48 8b 05 00 58 62 01 4c 8b a0 b0 1c 00 00 4c 8b b0 a8 1c 00 00 49 81 c6 10 2e 00 00",
            "world province vector bounds",
        )
        .uses(&[WORLD, world::PROVINCES + 8, world::PROVINCES, province::SIZE]),
        Point::keep(0x3528e4usize, "49 8b 8a 10 15 00 00 49 8b 82 18 15 00 00", "country relations vector bounds")
            .uses(&[country::RELATIONS, country::RELATIONS + 8]),
        Point::keep(0x1067e9usize, "4c 8b 05 e0 1a 25 02", "zero strength constant").uses(&[ZERO_STRENGTH_CONST]),
        Point::keep(STATIC_LOGGER_INIT, "48 83 ec 28 65 48 8b 04 25 58 00 00 00 ba 08 00", "OOS static logger singleton"),
        Point::keep(REBUILD_PROVINCE_MODIFIERS, "48 89 5c 24 10 57 b8 90 24 00 00 e8 e0 a2 03 01", "rebuild province modifiers"),
        Point::keep(0x2ca75eusize, "49 8d 8e f8 14 00 00 e8 e6 f3 fb ff", "country embedded diplomacy sub-object").uses(&[country::DIPLOMACY]),
        Point::keep(0xaedf36usize, "48 8b ba 10 02 00 00 48 63 82 1c 02 00 00", "special unit modifiers array")
            .uses(&[country::SPECIAL_MODS, country::SPECIAL_MODS_COUNT]),
        Point::keep(0x941f45usize, "4c 8b b6 a0 08 00 00", "province colonial region").uses(&[province::COLONIAL_REGION]),
        Point::keep(0x9fa1adusize, "4c 8b 89 a0 00 00 00 48 8b 81 a8 00 00 00", "province core history vector bounds")
            .uses(&[province::CORE_HISTORY, province::CORE_HISTORY + 8]),
        Point::keep(0x9fa1dbusize, "48 8b 51 58 48 c1 ea 20", "history entry tag offset").uses(&[province::HISTORY_ENTRY_TAG]),
        Point::keep(0x9fa1ffusize, "44 8b 58 10 49 8b ca 45 89 1a", "history entry date offset").uses(&[province::HISTORY_ENTRY_DATE]),
        Point::keep(0x93d77fusize, "48 83 c3 08 48 39 18 0f 84 3f 02 00 00 83 3b 01", "country modifiers calculating state check")
            .uses(&[modifiers::STATE]),
        Point::keep(
            SUPPLY_LIMIT,
            "48 89 5c 24 18 48 89 54 24 10 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 e0 48 81 ec 20 01 00 00",
            "province supply limit getter",
        ),
        Point::keep(PROVINCE_FORT_ZOC, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "province fort zone of control"),
        Point::keep(UNIT_HAS_MODIFIER, "48 89 5c 24 08 48 89 74 24 10 4c 89 4c 24 20 55", "unit boolean modifier check"),
        Point::keep(0xd4535busize, "ff 90 18 01 00 00 84 c0", "unit locked-in-movement vtable slot").uses(&[unit::LOCKED_IN_MOVE_SLOT]),
        Point::keep(SCOPE_DESTROY, "48 89 5c 24 08 57 48 83 ec 20 48 8b 99 c0 00 00 00 48 8b f9 48 85 db", "scope destructor"),
        Point::keep(SCOPE_COPY, "48 89 5c 24 18 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 83 ec 20 48 8b ea 48 8b f1 c7 41 08 65 01", "scope copy"),
    ]
}
