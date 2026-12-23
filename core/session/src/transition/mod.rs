//! Player and remote-control session transitions: leaving a session (in-game
//! load, in-process return to the main menu, setup back button, restart) and
//! launching a save or new game from the main menu.
//!
//! All session-transition hooks and state machines live here beside
//! [`super::sessions`] so `capabilities::game::menu` stays a thin capability
//! front-end and `session` stays decoupled from `repairs`, `render`, and
//! `capabilities`.
mod course;
mod leave;

use crate::{
    saves::file as save_file,
    sessions::{self, At, End},
};
use course::{Action, Course, Reads, Rules, Steps};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::{
    game_string,
    memory::Memory,
    objects::{
        campaign::{classes as campaign_classes, Tag},
        gui::classes as gui_classes,
        Achievements, Application, CountryManager, GameSetup, InGameIdler, LoadRequest, MainMenu, NativeString, World,
    },
    points::{GameFunction, Point},
};
use eu4_harmony_core_world::status::{fail, GResult, Status};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};
use std::time::Instant;

/// `(main menu, page, animate)`: shows a page of the main menu.
const SHOW_PAGE: GameFunction<3> = GameFunction::at(0x10daf60);
/// `(setup)`: loads the save [`GameSetup::SAVE_PATH`] names into the setup and
/// selects [`GameSetup::SAVE_PLAYER`]'s country, or the world's player for ironman.
const CHOOSE_SAVE: GameFunction<1> = GameFunction::at(0x1130f40);
/// `(setup, true)`: starts the game as the continue box does.
const CONTINUE: GameFunction<2> = GameFunction::at(0x1120740);
/// `(world, tag)`: makes the country the player's.
const SET_PLAYER: GameFunction<2> = GameFunction::at(0x763840);
/// `(world, &tag, kind)`: the tag of that kind for the letters.
const KIND_TAG: GameFunction<3> = GameFunction::at(0x76ee40);
/// `(setup, &tag, false)`: selects the country in the setup.
const SELECT: GameFunction<3> = GameFunction::at(0x111cb80);
/// `(setup)`: starts the game from the single player setup.
const START: GameFunction<1> = GameFunction::at(0x1120280);

/// Callback bracketing an in-process return's interface teardown and world
/// reset so `repairs` can snapshot and clear session-interface popups around
/// it without `session` depending on `repairs`.
pub type AroundInProcessReset = fn(&Memory, usize, &mut dyn FnMut() -> Result<()>) -> Result<()>;

/// Callbacks wired once by `app` so `session::transition` never depends on
/// `render`, `repairs`, or `capabilities`.
pub struct TransitionHooks {
    pub before_transition: fn(),
    pub hold_present: fn(),
    pub release_present: fn() -> u64,
    pub around_in_process_reset: AroundInProcessReset,
    pub mode_before_load: fn(&Memory, usize) -> Option<i32>,
    pub restore_after_load: fn(&Memory, usize, i32),
}

static HOOKS: OnceLock<TransitionHooks> = OnceLock::new();

pub fn set_hooks(hooks: TransitionHooks) {
    let _ = HOOKS.set(hooks);
}

pub(super) fn hooks() -> Option<&'static TransitionHooks> {
    HOOKS.get()
}

/// Where the game is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    MainMenu,
    /// A game is being set up or loaded.
    Starting,
    Game,
}

/// What came of a load or start.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Launch {
    /// It ran, and the game is starting.
    #[default]
    Waiting,
    /// It has not run yet: a game frame now is still the session it leaves.
    Asked,
    /// It failed, and why.
    Failed(String),
}

/// What came of a return to the main menu so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Returned {
    Waiting,
    /// The session stays, and why: its ironman exit save failed, say.
    Failed(String),
    /// The main menu is up, in this process.
    Done,
}

/// Every request made of the main menu and of a session, and its course.
static COURSE: Course = Course::new();

/// Set from the UI thread when the player accepts an immediate restart from
/// the main menu; consumed on the main thread's next main-menu frame.
static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Optional override notice posted when a queued main-menu restart fails
/// (for example after swapping `version.dll` to a peer loader).
static RESTART_FAILURE_NOTICE: std::sync::Mutex<Option<(&'static str, eu4_harmony_core_base::notice::Message)>> = std::sync::Mutex::new(None);

/// Schedules a graceful restart of `eu4.exe -skiplauncher` on the next
/// main-menu frame. Refuses when not in the main menu.
pub fn request_restart() -> std::result::Result<(), String> {
    if !matches!(sessions::at(), At::MainMenu(_)) {
        return Err("restart is only available from the main menu".into());
    }
    *RESTART_FAILURE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    RESTART_REQUESTED.store(true, Ordering::Release);
    Ok(())
}

/// Schedules a graceful restart of `eu4.exe -skiplauncher` on the next
/// main-menu frame, posting `(notice_key, message)` instead of the default
/// restart-failed notice if the main-menu restart fails asynchronously.
pub fn request_restart_with_failure_notice(notice_key: &'static str, message: eu4_harmony_core_base::notice::Message) -> std::result::Result<(), String> {
    if !matches!(sessions::at(), At::MainMenu(_)) {
        return Err("restart is only available from the main menu".into());
    }
    *RESTART_FAILURE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some((notice_key, message));
    RESTART_REQUESTED.store(true, Ordering::Release);
    Ok(())
}

/// Where the game is.
pub fn place(m: &Memory) -> Place {
    let at = sessions::at();
    COURSE.place(at, &mut InGame::at(m, at))
}

fn starting_frontend(m: &Memory, frontend: Option<MainMenu>) -> bool {
    COURSE.starting(&mut InGame { frontend, ..InGame::new(m) })
}

/// Whether a game is being started from the main menu `frontend`.
pub fn starting(m: &Memory, frontend: usize) -> bool {
    starting_frontend(m, MainMenu::from_addr(frontend))
}

/// Whether an in-game load is already pending or running.
pub fn loading_in_game() -> bool {
    COURSE.loading_in_game()
}

/// Queues a load from the main menu or in-game.
pub fn ask_load(in_game: bool, save_name: String, path: String, player: Tag) {
    COURSE.ask(if in_game { Action::LoadInGame(save_name) } else { Action::Load(path, player) });
}

/// Queues a new game start from the main menu.
pub fn ask_start(letters: [u8; 3]) {
    COURSE.ask(Action::Start(letters));
}

/// Starts a new game from an active session (returns in-process, then starts).
pub fn new_game_from_session(m: &Memory, letters: [u8; 3], check_country: impl FnOnce() -> GResult<()>) -> GResult<u64> {
    COURSE.new_game_from_session(&mut InGame::new(m), letters, check_country)
}

/// The last load or start asked for, to query [`launch`] about.
pub fn last() -> u64 {
    COURSE.last()
}

/// What came of the load or start `number`.
pub fn launch(number: u64) -> Launch {
    COURSE.outcome(number, reads())
}

/// Returns to the main menu from an active session.
pub fn return_to_main_menu(m: &Memory) -> GResult<Option<u64>> {
    COURSE.return_to_main_menu(&mut InGame::new(m))
}

/// What came of the return asked for as `number`.
pub fn returned(number: u64) -> Returned {
    COURSE.returned(number, || eu4_harmony_core_native::memory().is_some_and(|m| place(m) == Place::MainMenu))
}

/// At a game frame, after the map manager's: runs any pending in-game load.
pub fn game_frame(m: &Memory) -> bool {
    COURSE.game_frame(&mut InGame::new(m))
}

/// A daily update just finished: resets the stillness count before leaving.
pub fn day_ran() {
    COURSE.day_ran();
}

/// At the end of the main menu's frame: runs any pending restart, load, or start.
pub fn main_menu_frame(m: &Memory, frontend: usize) {
    let frontend = MainMenu::from_addr(frontend);
    leave::main_menu_frame(frontend);
    if RESTART_REQUESTED.swap(false, Ordering::AcqRel) {
        let failure_notice = RESTART_FAILURE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()).take();
        let res = frontend.ok_or_else(|| "unexpected main menu object".to_string()).and_then(|f| leave::request_restart_from_main_menu(m, f));
        if let Err(e) = res {
            log!("leave: graceful restart from main menu failed: {e}");
            let (key, message) = failure_notice.unwrap_or_else(|| ("restart failed", eu4_harmony_core_base::notice::Message::new("EU4HARMONY_RESTART_FAILED")));
            eu4_harmony_core_base::notice::post(key, eu4_harmony_core_base::notice::Repeat::Always, message);
        }
        return;
    }
    COURSE.main_menu_frame(&mut InGame { frontend, ..InGame::new(m) });
}

/// The main menu at this safe point, on its first page, with nothing starting.
pub fn first_page(m: &Memory) -> GResult<usize> {
    let At::MainMenu(frontend_addr) = sessions::at() else {
        return fail(Status::Unavailable, "only in the main menu");
    };
    let Some(frontend) = MainMenu::from_addr(frontend_addr) else {
        return Err("unexpected main menu object".to_string().into());
    };
    if !frontend.is_class(m, gui_classes::MAIN_MENU)? {
        return Err("unexpected main menu object".to_string().into());
    }
    if starting_frontend(m, Some(frontend)) {
        return fail(Status::Unavailable, "a game is already being started");
    }
    if frontend.page(m)? != MainMenu::FIRST_PAGE {
        return fail(Status::Unavailable, "only from the main menu's first page");
    }
    Ok(frontend.addr())
}

/// The live world handle, when there is one.
pub(super) fn world_handle(m: &Memory) -> Result<World> {
    World::current(m)?.ok_or_else(|| "no world".into())
}

/// The world, when there is one.
pub fn world_now(m: &Memory) -> Result<usize> {
    Ok(world_handle(m)?.addr())
}

/// The session's map manager, checked by its class; None outside a game.
pub(super) fn map_manager(m: &Memory) -> Result<Option<InGameIdler>> {
    let Some(world) = World::current(m)? else {
        return Ok(None);
    };
    let Some(manager) = world.map_manager(m)? else {
        return Ok(None);
    };
    Ok(manager.is_class(m, campaign_classes::MAP_MANAGER)?.then_some(manager))
}

/// The country whose tag is `letters`, among the countries the world has.
pub fn find_country(m: &Memory, letters: [u8; 3]) -> GResult<Tag> {
    let Some(manager) = CountryManager::current(m)? else {
        return fail(Status::NotReady, "no countries yet");
    };
    let count = manager.count(m)?;
    if !(0..=32767).contains(&count) {
        return Err("country array bound".to_string().into());
    }
    if count > 0 {
        let Some(list) = manager.list(m)? else {
            return Err("no country table".to_string().into());
        };
        for index in 0..count as usize {
            let Some(country) = list.get(m, index)? else {
                continue;
            };
            let tag = country.tag(m)?;
            let player = tag.normal() || (letters == save_file::OBSERVER && tag.valid() && tag.kind() == World::OBSERVE);
            if player && tag.letters() == letters && tag.index() as usize == index {
                return Ok(tag);
            }
        }
    }
    Err(eu4_harmony_remote::checks::countries::not_found(&String::from_utf8_lossy(&letters)).into())
}

struct InGame<'a> {
    m: &'a Memory,
    frontend: Option<MainMenu>,
    request: Option<LoadRequest>,
    app: Option<Application>,
    argument: usize,
}

impl<'a> InGame<'a> {
    fn new(m: &'a Memory) -> Self {
        Self { m, frontend: None, request: None, app: None, argument: 0 }
    }

    fn at(m: &'a Memory, at: At) -> Self {
        Self { frontend: if let At::MainMenu(frontend) = at { MainMenu::from_addr(frontend) } else { None }, ..Self::new(m) }
    }
}

impl course::Game for InGame<'_> {
    fn steps(&mut self) -> std::result::Result<Steps, String> {
        let frontend = self.frontend.ok_or("unexpected main menu object")?;
        steps(self.m, frontend)
    }

    fn first_page(&mut self) -> std::result::Result<(), String> {
        let m = self.m;
        let Some(frontend) = self.frontend else {
            return Err("unexpected main menu object".into());
        };
        if !frontend.is_class(m, gui_classes::MAIN_MENU).unwrap_or(false) {
            Err("unexpected main menu object".into())
        } else if frontend.page(m).ok() != Some(MainMenu::FIRST_PAGE) {
            Err("the main menu left its first page before the game could take it up".into())
        } else {
            Ok(())
        }
    }

    fn carry_out(&mut self, action: &Action) -> std::result::Result<(), String> {
        match action {
            Action::Load(path, player) => load_now(self.m, self.frontend.ok_or("unexpected main menu object")?, path, *player),
            Action::Start(letters) => start_now(self.m, self.frontend.ok_or("unexpected main menu object")?, *letters),
            Action::LoadInGame(_) => Err("an in-game load runs only in a session".into()),
        }
    }

    fn back_to_first_page(&mut self) {
        if let Some(frontend) = self.frontend {
            back_to_first_page(self.m, frontend);
        }
    }

    fn not_continuing(&mut self) {
        if let Some(frontend) = self.frontend {
            if let Err(e) = frontend.set_continuing(self.m, false) {
                log!("transition: cannot clear main menu continuing flag: {e}");
            }
        }
    }

    fn reads(&self) -> Reads {
        reads()
    }

    fn going_on(&self) -> bool {
        sessions::going_on()
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn rules(&self) -> Rules {
        Rules::now()
    }

    fn ironman(&self) -> bool {
        leave::ironman(self.m)
    }

    fn ask_return(&mut self) -> GResult<()> {
        ask_return(self.m)
    }

    fn pause(&mut self) -> GResult<bool> {
        eu4_harmony_core_world::pause_for_transition(self.m)
    }

    fn still(&mut self) -> bool {
        eu4_harmony_core_world::is_still(self.m)
    }

    fn load_in_game(&mut self, name: &str) -> std::result::Result<u32, String> {
        leave::load_in_game(self.m, name)
    }

    fn exit_save(&mut self) -> std::result::Result<(), String> {
        leave::exit_save(self.m)
    }

    fn end(&mut self, end: End) {
        // An in-game load (`0x5d0580`) returns `Nothing` / `NoFile` before
        // resetting the world when the save name is empty or missing. Defer
        // `End::Load` until `RESET` (`0x826c20`) actually runs so a missed
        // load never leaves the live session permanently ended.
        match end {
            End::Load => leave::defer_load_end(),
            other => sessions::ending(other),
        }
    }

    fn load(&mut self) -> u32 {
        leave::load(self.m, self.request)
    }

    fn return_in_process(&mut self) -> std::result::Result<(), String> {
        leave::return_in_process(self.m, self.app)
    }

    fn restart(&mut self) -> usize {
        leave::restart_game(self.app.map_or(0, Application::addr), self.argument)
    }

    fn stay(&mut self) {
        leave::stay(self.m);
    }

    fn save_failed(&mut self) {
        leave::save_failed();
    }
}

fn reads() -> Reads {
    Reads { loads: sessions::loads(), reading: sessions::loading(), last_read: sessions::last_load_read() }
}

fn steps(m: &Memory, frontend: MainMenu) -> Result<Steps> {
    if !frontend.is_class(m, gui_classes::MAIN_MENU)? {
        return Err("unexpected main menu object".into());
    }
    let page = frontend.page(m)?;
    let switching = match frontend.application(m)? {
        Some(app) => app.switch_pending(m)?,
        None => false,
    };
    let idler = match World::current(m)? {
        Some(world) => world.map_manager(m)?.map(InGameIdler::addr) == Some(frontend.addr()),
        None => false,
    };
    Ok(Steps {
        loads: sessions::loads(),
        page,
        started: page == MainMenu::SETUP_PAGE && setup(m, frontend).and_then(|setup| setup.started(m)).unwrap_or(false),
        accepted: frontend.launch_accepted(m)?,
        launch: frontend.launch(m)?,
        switching,
        idler,
    })
}

fn back_to_first_page(m: &Memory, frontend: MainMenu) {
    if let Err(e) = frontend.set_continuing(m, false) {
        log!("transition: rollback cannot clear continuing flag: {e}");
    }
    match frontend.launch(m) {
        Ok(false) => {
            if let Err(e) = frontend.set_launch_accepted(m, false) {
                log!("transition: rollback cannot clear launch_accepted flag: {e}");
            }
        }
        Ok(true) => {}
        Err(e) => log!("transition: rollback cannot read launch flag: {e}"),
    }
    match frontend.page(m) {
        Ok(page) if page == MainMenu::SETUP_PAGE => {
            if let Err(e) = SHOW_PAGE.call(m, [frontend.addr(), MainMenu::FIRST_PAGE as usize, 1]) {
                log!("transition: rollback cannot return main menu to first page: {e}");
            }
        }
        Ok(_) => {}
        Err(e) => log!("transition: rollback cannot read main menu page: {e}"),
    }
}

fn setup(m: &Memory, frontend: MainMenu) -> Result<GameSetup> {
    if frontend.page(m)? != MainMenu::SETUP_PAGE {
        return Err("the main menu did not enter the single player setup".into());
    }
    let interface = frontend.page_interface(m, MainMenu::SETUP_PAGE)?;
    let page = interface.checked_sub(GameSetup::INTERFACE).filter(|_| interface != 0).and_then(GameSetup::from_addr).ok_or("no single player setup")?;
    if !page.is_class(m, GameSetup::CLASS)? || m.ptr(interface)? != m.at(GameSetup::INTERFACE_CLASS) || page.main_menu(m)? != Some(frontend) {
        return Err("unexpected single player setup".into());
    }
    Ok(page)
}

fn start_tag_string(m: &Memory) -> Result<NativeString> {
    NativeString::from_addr(m.at(GameSetup::START_TAG)).ok_or_else(|| "null START_TAG".into())
}

fn start_now(m: &Memory, frontend: MainMenu, letters: [u8; 3]) -> Result<()> {
    let world = world_handle(m)?;
    world.set_multiplayer(m, 0)?;
    frontend.set_continuing(m, false)?;
    if letters == save_file::OBSERVER {
        return observe_now(m, frontend);
    }
    let start_tag = start_tag_string(m)?;
    set_text(m, start_tag, &letters)?;
    let shown = SHOW_PAGE.call(m, [frontend.addr(), MainMenu::SETUP_PAGE as usize, 0]);
    let left = start_tag.read(m);
    if left.as_ref().map_or(true, |text| !text.is_empty()) {
        if let Err(e) = set_text(m, start_tag, b"") {
            log!("transition: failed to clear leftover START_TAG: {e}");
        }
    }
    shown?;
    let page = setup(m, frontend)?;
    if !left?.is_empty() {
        return Err("the single player setup did not take the country".into());
    }
    if !page.started(m)? {
        return Err("the single player setup did not start the game".into());
    }
    Ok(())
}

fn observe_now(m: &Memory, frontend: MainMenu) -> Result<()> {
    let start_tag = start_tag_string(m)?;
    if !start_tag.read(m)?.is_empty() {
        set_text(m, start_tag, b"")?;
    }
    SHOW_PAGE.call(m, [frontend.addr(), MainMenu::SETUP_PAGE as usize, 0])?;
    let page = setup(m, frontend)?;
    let world = world_handle(m)?;
    let none = u64::from_le_bytes(*b"---\0\0\0\0\0");
    let observer = KIND_TAG.call(m, [world.addr(), &none as *const u64 as usize, World::OBSERVE as usize])?;
    let observer = Tag(m.u64(observer)?);
    if observer.kind() != World::OBSERVE || !observer.valid() {
        return Err(format!("the game gave {:#x} for the observer's tag", observer.0));
    }
    SELECT.call(m, [page.addr(), &observer.0 as *const u64 as usize, 0])?;
    START.call(m, [page.addr()])?;
    if !page.started(m)? {
        return Err("the single player setup did not start the game".into());
    }
    Ok(())
}

fn load_now(m: &Memory, frontend: MainMenu, path: &str, player: Tag) -> Result<()> {
    // Wait for any background compression before `CHOOSE_SAVE` (`0x1132ca0`)
    // opens the save file via PhysFS.
    crate::saves::wait_background_save();
    let world = world_handle(m)?;
    world.set_multiplayer(m, 0)?;
    world.set_setup(m, 1)?;
    frontend.set_continuing(m, true)?;
    SHOW_PAGE.call(m, [frontend.addr(), MainMenu::SETUP_PAGE as usize, 0])?;
    let page = setup(m, frontend)?;
    page.set_save_index(m, -1)?;
    set_text(m, page.save_path(), path.as_bytes())?;
    page.set_cloud_save(m, false)?;
    page.set_save_player(m, player)?;
    // Match vanilla `0x1130bb0` (`0x1130c4d`): update `achievements+0x80` to the
    // save's expected player tag (or `---` for observer) so a stale tag from
    // `continue_game.json` on the main menu cannot disable achievements.
    if let Ok(Some(achievements)) = Achievements::current(m) {
        let expected = if player.normal() { player } else { Tag(Achievements::EMPTY_PLAYER_TAG) };
        achievements.set_player_tag(m, expected)?;
    }
    CHOOSE_SAVE.call(m, [page.addr()])?;
    let chosen = |why: String| format!("{why}; the game still reads the save into the main menu's world, which starts no game");
    SET_PLAYER.call(m, [world.addr(), player.0 as usize]).map_err(chosen)?;
    CONTINUE.call(m, [page.addr(), 1]).map_err(chosen)?;
    if !page.started(m).map_err(chosen)? {
        return Err(chosen("the single player setup did not start the game".into()));
    }
    Ok(())
}

fn set_text(m: &Memory, string: NativeString, text: &[u8]) -> Result<()> {
    string.read(m)?;
    unsafe { game_string::truncate(string.addr() as *mut u8, 0) };
    if text.is_empty() {
        return Ok(());
    }
    game_string::append_checked(m, string.addr(), text)
}

fn ask_return(m: &Memory) -> GResult<()> {
    let Some(manager) = map_manager(m)? else {
        return fail(Status::NotInGame, "no game is going on");
    };
    manager.set_return(m, true)?;
    Ok(())
}

pub fn points() -> Vec<Point> {
    let mut points = leave::points();
    points.extend([
        Point::keep(SHOW_PAGE, "48 89 5c 24 10 48 89 74 24 20 55 57 41 54 41 56 41 57 48 8d 6c 24 e0 48", "main menu show page"),
        Point::keep(CHOOSE_SAVE, "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 d9 48 81 ec", "single player setup choose save"),
        Point::keep(CONTINUE, "48 89 5c 24 08 55 56 57 41 56 41 57 48 8d 6c 24 c9 48 81 ec 00 01 00 00", "single player setup continue"),
        Point::keep(SET_PLAYER, "40 57 48 83 ec 20 48 8b c2 48 89 91 60 1e 00 00 48 c1 e8 38 48 8b f9 84", "world set player").uses(&[World::PLAYER]),
        Point::keep(SELECT, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55 41 56 41 57 48 8b ec 48 83 ec 70", "single player setup select"),
        Point::keep(KIND_TAG, "48 89 5c 24 10 48 89 74 24 18 55 57 41 54 41 56 41 57 48 8d 6c 24 d0 48 81 ec 30 01 00 00 45 0f b6 f8", "tag of a kind"),
        Point::keep(
            START,
            "48 89 5c 24 18 55 56 57 41 56 41 57 48 8d 6c 24 a0 48 81 ec 60 01 00 00 48 8b f9 45 33 ff 44 89 bd 90 00 00 00 c6 81 b0 2c 00 00 01",
            "single player setup start",
        )
        .uses(&[GameSetup::STARTED]),
        Point::keep(0x1137502usize, "66 c7 44 24 78 2d 2d c7 44 24 7a 2d 00 00 00", "observe button no tag"),
        Point::keep(0x1137528usize, "41 b0 07 48 8d 54 24 78 e8 0b 79 63 ff", "observe button observer's tag").uses(&[World::OBSERVE as usize]),
        Point::keep(
            0x110e863usize,
            "45 33 c0 48 8d 95 f8 00 00 00 48 8d 4e d8 e8 0a e3 00 00 45 33 c0 48 8d 15 d0 98 b2 00 48 8b cf e8 88 68 f8 fe 48 8d 4e d8 e8 ef 19 01 00",
            "start tag select and start",
        ),
    ]);
    points
}
