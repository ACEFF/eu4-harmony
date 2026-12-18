//! Strongly typed handles for the campaign world (`CWorld`) and country
//! manager (`CCountryManager`) singletons.
use crate::{
    layout::{self, NativeString, PtrCArray, PtrList, PtrVec, StructVec, ValVec},
    memory::Memory,
    objects::{
        application::{self, Application},
        camera::Camera,
        campaign::{globals, Tag},
        country::{Age, Country},
        gui::{GuiDialog, GuiWindow, MessageIconHolder},
        province::Province,
    },
    points::{GameFunction, Point},
};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_macros::native_object;

native_object! {
    /// One option of a game event.
    pub struct EventOption {
        /// Localisation key of the option text (`std::string`).
        sub name: NativeString @ 0x88,
        /// Embedded option trigger (`game::conditions`).
        addr trigger @ 0xa8,
    }
}

native_object! {
    /// A game event definition.
    pub struct Event {
        /// Numeric event ID (`u32`), used in event logs and trigger counters.
        number: u32 @ 0x14,
        /// Event ID in script files (`std::string`, e.g. `flavor_fra.1`).
        sub name: NativeString @ 0x20,
        /// Embedded event trigger (`game::conditions`).
        addr trigger @ 0x40,
        /// Event options (`std::vector<CEventOption*>`).
        sub options: PtrVec<EventOption> @ 0x790,
        /// Localisation key of the event title (`std::string`).
        sub title: NativeString @ 0x7e0,
    }
}

native_object! {
    /// A pending event shown to a player (`0x28` bytes, in [`World::PENDING_EVENTS`]).
    pub struct PendingEvent (size = 0x28) {
        /// Event definition pointer.
        event: Option<Event> @ 0x10,
        /// Last date to answer (`i32`).
        deadline: i32 @ 0x20,
        /// Save-unique pending event ID (`i32`).
        id: i32 @ 0x24,
    }
}

native_object! {
    /// An open event popup window (`CEventWindow`).
    pub struct EventWindow {
        /// Event definition pointer.
        event: Option<Event> @ 0x48,
        /// Embedded event scope (`CEventScope`, `0xd0` bytes).
        addr scope @ 0x50,
        /// Matching pending event ID (`i32`).
        pending: i32 @ 0x120,
        /// Nonzero while the window is open.
        open: bool @ 0x124,
    }
}

native_object! {
    /// One of the menubar's message windows.
    pub struct MessageWindow {
        /// Owned popup window pointer.
        mut popup: Option<GuiWindow> @ 0x130,
        /// Nonzero once closed.
        mut closing: bool @ 0x1d0,
    }
}

native_object! {
    /// The map manager's pause state (`InGameIdler::PAUSE`).
    pub struct PauseState {
        /// Nonzero when the player (or remote control/extension) paused the game.
        mut player_paused: bool @ 0x48,
        /// Owning in-game map manager (`CInGameIdler*`).
        manager: Option<InGameIdler> @ 0x50,
    }
}

native_object! {
    /// The map modes panel (at `InGameIdler + 0x2448`).
    pub struct MapModesPanel {
        /// Backing GUI window pointer.
        window: Option<GuiWindow> @ 0x08,
    }
}

native_object! {
    /// The selected-units panel (`CUnitView`, at `InGameIdler + 0x5ba0`).
    pub struct UnitView {
        /// Owning in-game map manager (`CInGameIdler*`).
        map_manager: Option<InGameIdler> @ 0x08,
        /// `multi_unitpanel` selection bar window pointer.
        selection_bar: Option<GuiWindow> @ 0x200,
    }
}

native_object! {
    /// One inline category entry in [`Outliner::CATEGORIES`] (`0x28` bytes).
    pub struct OutlinerCategory (size = 0x28) {
        /// Linked-list header of entries in this category.
        addr entries @ 0x08,
    }
}

native_object! {
    /// The outliner (at `InGameIdler + 0x1418`).
    pub struct Outliner {
        /// Inline category headers (`CATEGORY_COUNT` entries of [`OutlinerCategory`]).
        addr categories @ 0x18,
        /// Outliner view object pointer.
        view: usize @ 0x4b0,
    }
}

impl Outliner {
    pub const CATEGORY_COUNT: usize = 0x1a;
    pub const VIEW_EMPTIED: usize = 0x48;

    /// Returns the typed handle for category `index` (`0..CATEGORY_COUNT`).
    #[inline(always)]
    pub const fn category(self, index: usize) -> Option<OutlinerCategory> {
        if index >= Self::CATEGORY_COUNT {
            return None;
        }
        match index.checked_mul(OutlinerCategory::SIZE) {
            Some(off) => match self.categories_addr().checked_add(off) {
                Some(addr) => OutlinerCategory::from_addr(addr),
                None => None,
            },
            None => None,
        }
    }
}

native_object! {
    /// The in-game map manager / idler (`CInGameIdler`, vtable [`crate::objects::campaign::classes::MAP_MANAGER`]).
    pub struct InGameIdler {
        /// Current map mode (`i32`).
        mode: i32 @ 0x2c,
        /// Previous map mode (`i32`).
        previous_mode: i32 @ 0x30,
        /// Open popup windows (`list` of `GuiWindow*`).
        sub popups: PtrList<GuiWindow> @ 0x78,
        /// Per-frame active GUI windows (`list` of `GuiWindow*`).
        sub windows: PtrList<GuiWindow> @ 0x90,
        /// The application pointer, as every idler keeps it.
        application: Option<Application> @ application::idler::APPLICATION,
        /// Open diplomatic dialogs (`list` of `GuiDialog*`).
        sub open_dialogs: PtrList<GuiDialog> @ 0x370,
        /// Pause state pointer (`PauseState*`).
        pause: Option<PauseState> @ 0x418,
        /// Menubar message windows (`list` of `MessageWindow*`).
        sub message_windows: PtrList<MessageWindow> @ 0x4b8,
        /// Minimap window pointer.
        minimap: Option<GuiWindow> @ 0x10e0,
        /// Panel button strip (`floating_buttons` window pointer).
        panel_buttons: Option<GuiWindow> @ 0x1198,
        /// Active map camera (`CCamera*`).
        camera: Option<Camera> @ 0x1200,
        /// Nonzero when returning to the main menu on the next frame.
        mut r#return: bool @ 0x12e9,
        /// Top-level in-game menu container window pointer.
        menu: Option<GuiWindow> @ 0x12f0,
        /// Diplomatic message icon holder ([`super::MessageIconHolder`]).
        message_icon_holder: Option<MessageIconHolder> @ 0x1400,
    }
}

impl InGameIdler {
    /// Vtable offset of the refresh method.
    pub const REFRESH: usize = 0xc8;
    /// Vtable offset of the method returning the session ([`super::GameSession`]).
    pub const SESSION: usize = 0x80;
    /// Vtable offset of `CInGameIdler::ShowEvent`.
    pub const SHOW_EVENT: usize = 0x108;
    /// Vtable offset of a popup window's `Update` method answering whether it stays.
    pub const POPUP_UPDATE: usize = 0x18;
    /// Session-scoped interface windows allocated by rebuild (`0x81af10`) and
    /// never freed by `CInGameIdler`'s destructor.
    pub const SESSION_WINDOWS: [usize; 19] =
        [0x12e0, 0x558, 0x1450, 0x11b8, 0x11b0, 0x1b80, 0x5ba0, 0x1280, 0x1288, 0x1290, 0x1270, 0x1278, 0x12c0, 0x12a8, 0x12b0, 0x1228, 0x1230, 0x1408, 0x1458];
    /// Releases the outliner: `(outliner)`.
    pub const LET_OUTLINER_GO: GameFunction<1> = GameFunction::at(0x81dc30);
    /// Releases the map modes panel: `(panel)`.
    pub const LET_MAP_MODES_GO: GameFunction<1> = GameFunction::at(0x81de20);
    /// `(map_manager, window)`: removes a window from [`Self::WINDOWS`].
    pub const TAKE_WINDOW_OFF: GameFunction<2> = GameFunction::at(0x6ecc80);
    /// Session-scoped objects released via dedicated teardown functions.
    pub const SESSION_OBJECTS: [(usize, GameFunction<1>); 2] = [(0x1418, Self::LET_OUTLINER_GO), (0x2448, Self::LET_MAP_MODES_GO)];
    /// Byte size of [`Self::MESSAGE_ICON_HOLDER`].
    pub const MESSAGE_ICON_HOLDER_SIZE: usize = 0x7000;
}

native_object! {
    /// The campaign's achievements manager (`globals::ACHIEVEMENTS`).
    pub struct Achievements {
        /// Nonzero when the startup game checksum matches vanilla (`u8`).
        mut vanilla_game_checksum: bool @ 0x02,
        /// Achievements still earnable in this campaign (`std::vector<i16>`).
        sub when_possible: ValVec<i16> @ 0x38,
        /// Completed achievements (`std::vector<i16>`).
        sub completed: ValVec<i16> @ 0x50,
        /// Expected player tag for achievement eligibility (`Tag`).
        mut player_tag: Tag @ 0x80,
        /// Achievements saved while ineligible (`std::vector<i16>`).
        sub when_not: ValVec<i16> @ 0x88,
    }
}

impl Achievements {
    /// Offsets of all three achievement ID vectors on [`Achievements`].
    pub const LISTS: [usize; 3] = [Self::WHEN_POSSIBLE, Self::WHEN_NOT, Self::COMPLETED];
    /// Empty country tag (`"---\0\0\0\0\0"`) written into [`Self::PLAYER_TAG`] at reset.
    pub const EMPTY_PLAYER_TAG: u64 = u64::from_le_bytes(*b"---\0\0\0\0\0");

    /// Reads the live global achievements manager pointer from [`globals::ACHIEVEMENTS`].
    #[inline]
    pub fn current(m: &Memory) -> Result<Option<Self>> {
        Ok(Self::from_addr(m.ptr(m.at(globals::ACHIEVEMENTS))?))
    }
}

native_object! {
    /// Stack-built in-game load request (`0x50` bytes).
    pub struct LoadRequest (size = 0x50) {
        /// Save name without `.eu4` (`std::string`).
        sub name: NativeString @ 0x00,
        /// Subfolders below `save games` (`std::vector<std::string>`).
        sub folders: StructVec<NativeString> @ 0x20,
        /// Active map manager (`CInGameIdler*`).
        map_manager: Option<InGameIdler> @ 0x38,
        /// Nonzero when loading from Steam Cloud.
        cloud: bool @ 0x40,
        /// Context pointer returned by `0x8bf160` (may be null).
        context: usize @ 0x48,
    }
}

native_object! {
    /// The world's great-projects manager (`World::GREAT_PROJECTS`).
    pub struct GreatProjects {
        /// Contiguous array of `CGreatProject` entries (`great_project::SIZE` bytes each).
        data: usize @ 0x58,
        /// Number of entries in [`Self::DATA`].
        count: i32 @ 0x64,
    }
}

native_object! {
    /// One inline per-religion world state record (`0x50` bytes, in [`ReligionStates::DATA`]).
    pub struct ReligionState (size = 0x50) {
        /// Defender of the faith country tag (`Tag`).
        defender: Tag @ 0x34,
    }
}

native_object! {
    /// Per-religion world state table (`World::RELIGION_STATES`).
    pub struct ReligionStates {
        /// Contiguous array of [`ReligionState`] records by religion index minus one.
        data: usize @ 0x30,
    }
}

impl ReligionStates {
    /// Returns the state record for zero-based religion slot `index`.
    #[inline]
    pub fn get(self, m: &Memory, index: usize) -> Result<Option<ReligionState>> {
        let base = self.data(m)?;
        if base == 0 {
            return Ok(None);
        }
        let addr = index.checked_mul(ReligionState::SIZE).and_then(|off| base.checked_add(off)).ok_or_else(|| "religion state address overflow".to_string())?;
        Ok(ReligionState::from_addr(addr))
    }
}

native_object! {
    /// Backing pointer table (`CCountry**`) indexed by country tag index.
    pub struct CountryTable {}
}

impl CountryTable {
    /// Reads the country handle at tag `index`, returning `None` for null slots.
    #[inline]
    pub fn get(self, m: &Memory, index: usize) -> Result<Option<Country>> {
        let addr = index.checked_mul(8).and_then(|off| self.addr().checked_add(off)).ok_or_else(|| "country table index overflow".to_string())?;
        Ok(Country::from_addr(m.ptr(addr)?))
    }

    /// Reads the country handle at tag `index` directly without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a valid country pointer array with at least `index + 1` slots.
    #[inline(always)]
    pub unsafe fn get_raw(self, index: usize) -> Option<Country> {
        Country::from_addr(unsafe { std::ptr::read_unaligned((self.addr() + index * 8) as *const usize) })
    }
}

native_object! {
    /// The country manager singleton (`CCountryManager`, at [`globals::COUNTRY_MANAGER`]).
    pub struct CountryManager {
        /// Embedded `CArray<CCountry*>` header (`0x110..0x128`).
        sub array: PtrCArray<Country> @ 0x110,
        /// Convenience alias for `array.data` (`+0x118`): backing `CCountry**` table indexed by tag index.
        list: Option<CountryTable> @ 0x118,
        /// Convenience alias for `array.count` (`+0x124`): number of slots in [`Self::LIST`] (`i32`).
        count: i32 @ 0x124,
    }
}

impl CountryManager {
    /// Reads the global country manager singleton, returning `None` if null.
    #[inline]
    pub fn current(m: &Memory) -> Result<Option<Self>> {
        Ok(Self::from_addr(m.ptr(m.at(globals::COUNTRY_MANAGER))?))
    }

    /// Reads the global country manager singleton without SEH overhead.
    ///
    /// # Safety
    /// `m.at(globals::COUNTRY_MANAGER)` must be a valid, readable global slot in live game memory.
    #[inline(always)]
    pub unsafe fn current_raw(m: &Memory) -> Option<Self> {
        Self::from_addr(unsafe { std::ptr::read_unaligned(m.at(globals::COUNTRY_MANAGER) as *const usize) })
    }

    /// Reads every slot in the country table through SEH-guarded [`Memory`],
    /// preserving tag indices as `Option<Country>`.
    #[inline]
    pub fn countries(self, m: &Memory, most: usize) -> Result<Vec<Option<Country>>> {
        self.array().slots(m, most)
    }

    /// Reads `(data_ptr, count)` from the embedded `CArray<CCountry*>` without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `CCountryManager`.
    #[inline(always)]
    pub unsafe fn list_and_count_raw(self) -> Option<(usize, usize)> {
        unsafe { self.array().raw_bounds() }
    }

    /// Returns a zero-copy slice over the country table without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live `CCountryManager` whose backing array stays valid while the returned slice is in use.
    #[inline(always)]
    pub unsafe fn countries_raw(&self) -> &[Option<Country>] {
        unsafe { layout::raw_carray_slice(self.array().addr()) }
    }
}

native_object! {
    /// The campaign world (`CWorld`, at [`globals::WORLD`]).
    ///
    /// Note that the global pointer is non-null in the main menu as well, so
    /// its presence alone does not indicate an active campaign
    /// (`docs/game/day/safe-points.md`).
    pub struct World {
        /// All province pointer slots (`std::vector<CProvince*>` begin).
        province_slots_begin: usize @ 0x1c90,
        /// All province pointer slots (`std::vector<CProvince*>` end).
        province_slots_end: usize @ 0x1c98,
        /// Contiguous `CProvince` storage base (`Province::SIZE` bytes each, by ID).
        provinces: usize @ 0x1ca8,
        /// Active province pointers array (`CArray<CProvince*>` data).
        province_ptrs: usize @ 0x1cd8,
        /// Number of active province pointers in [`Self::PROVINCE_PTRS`] (`i32`).
        province_ptrs_count: i32 @ 0x1ce4,
        /// All countries pointer vector (`std::vector<CCountry*>` begin).
        all_countries_begin: usize @ 0x1ce8,
        /// All countries pointer vector (`std::vector<CCountry*>` end).
        all_countries_end: usize @ 0x1cf0,
        /// Active countries array (`CCountry**` data pointer).
        countries: usize @ 0x1d08,
        /// Number of active countries in [`Self::COUNTRIES`] (`i32`).
        countries_count: i32 @ 0x1d14,
        /// Per-country human-player flags (`std::vector<i32>`, indexed by country tag index).
        sub humans: ValVec<i32> @ 0x1d48,
        /// Date of the player's last alliance-family offer (`i32`).
        mut alliance_offer_date: i32 @ 0x1d90,
        /// Sender tag of the player's last alliance-family offer (`Tag`, unaligned).
        mut alliance_offer_from: Tag @ 0x1d94,
        /// Date of the player's last peace offer (`i32`).
        mut peace_offer_date: i32 @ 0x1d9c,
        /// Sender tag of the player's last peace offer (`Tag`).
        mut peace_offer_from: Tag @ 0x1da0,
        /// Current game date in hours since 5000 BC (`i32`, `docs/game/day/dates.md`).
        date: i32 @ 0x1dd0,
        /// Nonzero once the player chose to play past [`globals::END_DATE`].
        mut play_on: bool @ 0x1dd8,
        /// Frame-time accumulator (`f32` seconds since last posted `DailyTick`).
        mut day_accumulator: f32 @ 0x1df8,
        /// The in-game map manager / idler (`CInGameIdler*`).
        map_manager: Option<InGameIdler> @ 0x1e00,
        /// Current game speed (`0` for speed 1 .. `4` for speed 5).
        mut speed: i32 @ 0x1e08,
        /// Nonzero while `CWorld::DailyUpdate` is running.
        mut daily_update: bool @ 0x1e10,
        /// Active wars array (`CWar**` data pointer).
        wars: usize @ 0x1e30,
        /// Number of active wars (`i32`).
        war_count: i32 @ 0x1e3c,
        /// Player's own tag (or observer tag `O00` in observe mode).
        player: Tag @ 0x1e60,
        /// Country in view in observe mode (valid when its high byte is nonzero).
        in_view: Tag @ 0x1e68,
        /// Pending events array (`pending_event` records).
        pending_events: usize @ 0x1ea0,
        /// Number of pending events (`i32`).
        pending_event_count: i32 @ 0x1eac,
        /// Institution appearance flags (`std::vector<i32>`).
        sub institutions: ValVec<i32> @ 0x22a0,
        /// Nonzero while fog of war is active.
        fog: bool @ 0x23a6,
        /// Set to `1` before entering single-player setup to continue a save.
        mut setup: i32 @ 0x23b4,
        /// HRE religious status (`hre_religion_status`, `0` at a new start).
        mut hre_religion_status: u32 @ 0x2418,
        /// Current age pointer.
        age: Option<Age> @ 0x2420,
        /// Nonzero when the session is ironman.
        ironman: bool @ 0x24d0,
        /// Per-religion world state table (defender of the faith, etc.).
        religion_states: Option<ReligionStates> @ 0x25a8,
        /// Great projects manager.
        great_projects: Option<GreatProjects> @ 0x25b0,
        /// `0` in single player (`i32`).
        mut multiplayer: i32 @ 0x747c,
        /// Nonzero when ironman saves to Steam Cloud rather than local disk.
        mut cloud_ironman: bool @ 0x7481,
        /// Nonzero while `CWorld::Clear` (`0x74a260`) is clearing the world.
        mut clearing: bool @ 0x7485,
        /// Nonzero when the game allows an observer with no country to run time.
        observer_runs_time: bool @ 0x74dc,
    }
}

impl World {
    /// Byte offset of the player tag's kind byte (`Self::PLAYER + 6`).
    pub const PLAYER_KIND: usize = Self::PLAYER + 6;
    /// Tag kind of the observer tag `O00` (same as `tag::REBELS`).
    pub const OBSERVE: u8 = 7;
    /// Byte offset of the `in_view` tag's validity byte (`Self::IN_VIEW + 7`).
    pub const IN_VIEW_VALID: usize = Self::IN_VIEW + 7;

    /// Address of the embedded game date field (`+0x1dd0`).
    #[inline(always)]
    pub const fn date_addr(self) -> usize {
        self.addr() + Self::DATE
    }

    /// Reads the global `CWorld` singleton, returning `None` if null.
    #[inline]
    pub fn current(m: &Memory) -> Result<Option<Self>> {
        Ok(Self::from_addr(m.ptr(m.at(globals::WORLD))?))
    }

    /// Reads the global `CWorld` singleton without SEH overhead.
    ///
    /// # Safety
    /// `m.at(globals::WORLD)` must be a valid, readable global slot in live game memory.
    #[inline(always)]
    pub unsafe fn current_raw(m: &Memory) -> Option<Self> {
        Self::from_addr(unsafe { std::ptr::read_unaligned(m.at(globals::WORLD) as *const usize) })
    }

    /// Typed view of the province pointer vector (`0x1c90..0x1c98`).
    #[inline(always)]
    pub const fn province_slots_vec(self) -> PtrVec<Province> {
        match self.addr().checked_add(Self::PROVINCE_SLOTS_BEGIN) {
            Some(addr) => match core::num::NonZeroUsize::new(addr) {
                Some(nz) => PtrVec::new(nz),
                None => panic!("province_slots_vec address is null"),
            },
            None => panic!("province_slots_vec address overflow"),
        }
    }

    /// Typed view of the all-countries pointer vector (`0x1ce8..0x1cf0`).
    #[inline(always)]
    pub const fn all_countries_vec(self) -> PtrVec<Country> {
        match self.addr().checked_add(Self::ALL_COUNTRIES_BEGIN) {
            Some(addr) => match core::num::NonZeroUsize::new(addr) {
                Some(nz) => PtrVec::new(nz),
                None => panic!("all_countries_vec address is null"),
            },
            None => panic!("all_countries_vec address overflow"),
        }
    }

    /// Reads the province pointer vector (`0x1c90..0x1c98`) through SEH-guarded [`Memory`].
    #[inline]
    pub fn province_slots(self, m: &Memory, most: usize) -> Result<Vec<Option<Province>>> {
        self.province_slots_vec().slots(m, most)
    }

    /// Returns a zero-copy slice over the province pointer vector (`0x1c90..0x1c98`).
    ///
    /// # Safety
    /// `self` must point to a live `CWorld` whose province pointer vector stays valid while the returned slice is in use.
    #[inline(always)]
    pub unsafe fn province_slots_raw(&self) -> &[Option<Province>] {
        unsafe { layout::raw_ptr_vec_slice(self.province_slots_vec().addr()) }
    }

    /// Reads the all-countries pointer vector (`0x1ce8..0x1cf0`) through SEH-guarded [`Memory`].
    #[inline]
    pub fn all_countries(self, m: &Memory, most: usize) -> Result<Vec<Option<Country>>> {
        self.all_countries_vec().slots(m, most)
    }

    /// Returns a zero-copy slice over the all-countries pointer vector (`0x1ce8..0x1cf0`).
    ///
    /// # Safety
    /// `self` must point to a live `CWorld` whose all-countries vector stays valid while the returned slice is in use.
    #[inline(always)]
    pub unsafe fn all_countries_raw(&self) -> &[Option<Country>] {
        unsafe { layout::raw_ptr_vec_slice(self.all_countries_vec().addr()) }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x13c29dfusize, "48 8b 82 98 1c 00 00 48 2b 82 90 1c 00 00 48 c1 f8 03", "world province pointer vector")
            .uses(&[World::PROVINCE_SLOTS_BEGIN, World::PROVINCE_SLOTS_END]),
        Point::keep(0x13c2b5busize, "49 8b 80 f0 1c 00 00 49 2b 80 e8 1c 00 00 48 c1 f8 03", "world country pointer vector")
            .uses(&[World::ALL_COUNTRIES_BEGIN, World::ALL_COUNTRIES_END]),
    ]
}
