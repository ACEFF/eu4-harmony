//! Game-world read and command primitives shared by `capabilities` and `dev`:
//! world/country context, caller/view/result types, command posting, player
//! state, script conditions, content registries, modifiers, envoys, and power
//! spendings. Depends only on `base` and `native`.

#[macro_use]
extern crate eu4_harmony_core_base;

pub mod action;
pub mod commands;
pub mod conditions;
pub mod content;
pub mod envoys;
pub mod modifiers;
pub mod player;
pub mod power;
pub mod status;

use eu4_harmony_core_native::{
    containers,
    memory::Memory,
    objects::campaign::{self, countries as country_list, country as country_fields, globals, map, map_manager, pause, province},
    points::{GameFunction, Point},
};

pub use eu4_harmony_core_native::objects::campaign::Tag;
pub use status::{fail, view, As, Caller, Fail, GResult, Status, View};

/// A fixed-point number of the game's, kept in thousandths (a treasury, a
/// development), as the number it stands for: 9500 is 9.5. Extensions and
/// remote clients get it so (ADR snapshots-cross-the-abi-as-json).
pub fn thousandths(value: i32) -> f64 {
    value as f64 / 1000.0
}

/// The game, for a capability: on the game's main thread only, once startup
/// has found it.
pub fn game() -> GResult<&'static Memory> {
    if eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() {
        return fail(Status::WrongContext, "called off the game's main thread");
    }
    eu4_harmony_core_native::memory().ok_or_else(|| Fail { status: Status::Unavailable, message: "game capabilities unavailable".into() })
}

/// A tooltip's reasons, as the game wrote them into a string: plain lines,
/// without color codes, the bullet a line may start with, or empty lines
/// (docs/adding-a-capability.md, "Choices, reasons, costs").
pub fn reasons(text: &[u8]) -> Vec<String> {
    eu4_harmony_core_native::game_text::plain(text).lines().map(|l| unbulleted(l).trim_end()).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// A reason's line without the bullets it starts with: a check's own `- `
/// and the full-width dash a localisation text may start with after it.
pub fn unbulleted(line: &str) -> &str {
    line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '－' | '•' | '·'))
}

/// Every country's tag, by tag index; empty slots and invalid tags are skipped.
pub fn countries(m: &Memory, ctx: &impl InWorld) -> GResult<Vec<Tag>> {
    let manager = m.ptr(m.at(globals::COUNTRY_MANAGER))?;
    if m.ptr(manager + country_list::LIST)? != ctx.countries() {
        return Err("country array moved".to_string().into());
    }
    let count = m.i32(manager + country_list::COUNT)?;
    if !(0..=32767).contains(&count) {
        return Err("country array bound".to_string().into());
    }
    let mut out = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        let country = m.ptr(ctx.countries() + index * 8)?;
        if country == 0 {
            continue;
        }
        let tag = Tag(m.u64(country + country_fields::TAG)?);
        if !tag.valid() {
            continue;
        }
        if tag.index() as usize != index {
            return Err(format!("country {index} has the tag of country {}", tag.index()).into());
        }
        out.push(tag);
    }
    Ok(out)
}

/// Finds a country in `ctx` by its 3-letter tag (`CAS`), returning
/// `Status::NotFound` when no country holds that tag.
pub fn country_named(m: &Memory, ctx: &impl InWorld, tag: eu4_harmony_remote::CountryTag) -> GResult<Tag> {
    match countries(m, ctx)?.into_iter().find(|t| t.letters() == tag.0) {
        Some(found) => Ok(found),
        None => Err(eu4_harmony_remote::checks::countries::not_found(&tag.to_string()).into()),
    }
}

/// The session as seen at one instant: its world, its date, and the country
/// acted as, by its tag and its object, among the countries: the one the
/// player plays, or in observe mode the country in view
/// ([`player::Player::acting`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx {
    pub world: usize,
    pub date: i32,
    pub player: Tag,
    pub country: usize,
    pub countries: usize,
}

/// The game going on as seen at one instant, whether there is a country to
/// act as or not: its world, its date, its countries and its player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct World {
    pub world: usize,
    pub date: i32,
    pub countries: usize,
    pub player: player::Player,
}

/// What holds the game's world and its countries: [`Ctx`], with a country to
/// act as, or [`World`], with or without one.
pub trait InWorld {
    fn world(&self) -> usize;
    fn countries(&self) -> usize;
}

impl InWorld for Ctx {
    fn world(&self) -> usize {
        self.world
    }
    fn countries(&self) -> usize {
        self.countries
    }
}

impl InWorld for World {
    fn world(&self) -> usize {
        self.world
    }
    fn countries(&self) -> usize {
        self.countries
    }
}

/// The session going on, refusing while the daily update is running.
pub fn context(m: &Memory) -> GResult<Ctx> {
    context_impl(m, true)
}

/// Also during the daily update; only for boundary observers.
pub fn context_any(m: &Memory) -> GResult<Ctx> {
    context_impl(m, false)
}

/// The game going on, also with no country to act as, refusing while the
/// daily update is running.
pub fn world_context(m: &Memory) -> GResult<World> {
    world_impl(m, true)
}

/// [`world_context`], also during the daily update; only for boundary
/// observers.
pub fn world_context_any(m: &Memory) -> GResult<World> {
    world_impl(m, false)
}

fn world_impl(m: &Memory, require_stable: bool) -> GResult<World> {
    let world = m.ptr(m.at(globals::WORLD))?;
    if world == 0 {
        return fail(Status::NotInGame, "no world");
    }
    if require_stable && m.u8(world + campaign::world::DAILY_UPDATE)? != 0 {
        return fail(Status::NotReady, "daily update in progress");
    }
    let player = player::read(m, world)?;
    let manager = m.ptr(m.at(globals::COUNTRY_MANAGER))?;
    let countries = m.ptr(manager + country_list::LIST)?;
    Ok(World { world, date: m.i32(world + campaign::world::DATE)?, countries, player })
}

fn context_impl(m: &Memory, require_stable: bool) -> GResult<Ctx> {
    let World { world, date, countries, player } = world_impl(m, require_stable)?;
    let Some(acting) = player.acting() else {
        return fail(Status::NoCountry, "the player observes with no country in view");
    };
    let country = m.ptr(countries + acting.index() as usize * 8)?;
    if m.u64(country + country_fields::TAG)? != acting.0 {
        return fail(Status::NotInGame, "the player's country does not match its tag");
    }
    Ok(Ctx { world, date, player: acting, country, countries })
}

/// Country object for a tag, verified against the tag it stores.
pub fn country(m: &Memory, ctx: &impl InWorld, tag: Tag) -> GResult<usize> {
    if !tag.valid() || tag.index() < 0 {
        return fail(Status::NotFound, "invalid country");
    }
    let p = m.ptr(ctx.countries() + tag.index() as usize * 8)?;
    if p == 0 || m.u64(p + country_fields::TAG)? != tag.0 {
        return fail(Status::NotFound, "country does not match its tag");
    }
    Ok(p)
}

pub fn special_countries(m: &Memory) -> GResult<[i32; 3]> {
    let mut out = [0; 3];
    for (slot, rva) in out.iter_mut().zip(globals::SPECIAL_COUNTRIES) {
        *slot = m.i32(m.at(rva))?;
        if !(0..=32767).contains(slot) {
            return Err(format!("invalid special country index {slot}").into());
        }
    }
    Ok(out)
}

/// The map manager's pause state, checked by its owner.
pub fn pause_state_of(m: &Memory, ctx: &impl InWorld) -> GResult<usize> {
    let manager = map_manager(m, ctx)?;
    let state = m.ptr(manager + map_manager::PAUSE)?;
    if m.ptr(state + pause::MANAGER)? != manager {
        return Err("unexpected pause owner".to_string().into());
    }
    Ok(state)
}

/// Whether the game is paused (the map manager's pause owner says so).
pub fn paused(m: &Memory, ctx: &impl InWorld) -> GResult<bool> {
    Ok(IS_PAUSED.call(m, [pause_state_of(m, ctx)?])? as u8 != 0)
}

/// `(pause state)`: the toggle the game console's `gamespeed` uses. When
/// nothing holds the game paused, it sets the player's pause; paused for any
/// reason, it resumes and lets go of every window holding the game paused, as
/// the player's resuming does.
pub const TOGGLE_PAUSE: GameFunction<1> = GameFunction::at(0x7e0250);

/// Toggles the game's pause state once via the native pause toggle.
pub fn toggle_pause(m: &Memory, state: usize) -> GResult<()> {
    TOGGLE_PAUSE.call(m, [state])?;
    Ok(())
}

/// Sets the player's pause, whatever else holds the game paused, so that the
/// game stays paused once a window holding it closes. The toggle sets it only
/// when nothing holds the game, and resumes a game that windows hold; so then
/// it toggles twice: the windows are let go (they stay open, as when the
/// player resumes), and the player's pause holds the game.
pub fn pause_game(m: &Memory, ctx: &impl InWorld) -> GResult<()> {
    let state = pause_state_of(m, ctx)?;
    if m.u8(state + pause::PLAYER_PAUSED)? != 0 {
        return Ok(());
    }
    if paused(m, ctx)? {
        toggle_pause(m, state)?;
    }
    toggle_pause(m, state)?;
    if m.u8(state + pause::PLAYER_PAUSED)? == 0 || !paused(m, ctx)? {
        return fail(Status::Rejected, "the game does not pause");
    }
    Ok(())
}

/// Pauses an active session before a transition, returning whether it was running.
pub fn pause_for_transition(m: &Memory) -> GResult<bool> {
    let world = world_context_any(m)?;
    let ran = !paused(m, &world)?;
    if ran {
        pause_game(m, &world)?;
    }
    Ok(ran)
}

/// Whether the active session is paused with no daily update running.
pub fn is_still(m: &Memory) -> bool {
    let Ok(world) = world_context_any(m) else { return false };
    let busy = !m.u8(world.world + campaign::world::DAILY_UPDATE).is_ok_and(|b| b == 0);
    paused(m, &world).unwrap_or(false) && !busy
}

/// The world's map manager, checked by its class.
pub fn map_manager(m: &Memory, ctx: &impl InWorld) -> GResult<usize> {
    let manager = m.ptr(ctx.world() + campaign::world::MAP_MANAGER)?;
    if m.ptr(manager)? != m.at(campaign::classes::MAP_MANAGER) {
        return Err("unexpected map manager".to_string().into());
    }
    Ok(manager)
}

/// The game's session, which takes the player's commands, as the player's
/// buttons find it: the map manager's method answers it
/// (`objects::session`).
pub fn command_session(m: &Memory, ctx: &impl InWorld) -> GResult<usize> {
    let session = eu4_harmony_core_native::objects::session::OF_MAP_MANAGER.call(m, [map_manager(m, ctx)?])?;
    if session == 0 || m.ptr(session)? != m.at(eu4_harmony_core_native::objects::session::CLASS) {
        return Err("the map manager has no session".to_string().into());
    }
    Ok(session)
}

pub use eu4_harmony_core_native::objects::campaign::functions::IS_PAUSED;

pub fn named(tag: Tag) -> eu4_harmony_remote::CountryTag {
    eu4_harmony_remote::CountryTag(tag.letters())
}

/// Base address and element count of the game's contiguous province array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProvinceArray {
    pub first: usize,
    pub count: usize,
}

/// First province and count, cross-checked between the map and `world`.
pub fn province_array(m: &Memory, world: usize) -> GResult<ProvinceArray> {
    let the_map = m.ptr(m.at(globals::MAP))?;
    let first = m.ptr(the_map + map::PROVINCES)?;
    let end = m.ptr(the_map + map::PROVINCES + 8)?;
    let count = containers::span(first, end, province::SIZE, MAX_PROVINCES)?;
    if count == 0 || m.ptr(world + campaign::world::PROVINCES)? != first {
        return Err("world and map province arrays differ".to_string().into());
    }
    Ok(ProvinceArray { first, count })
}

/// How many provinces `owner` owns in `world`, which need not have a player.
pub fn owned_provinces(m: &Memory, world: usize, owner: Tag) -> GResult<usize> {
    let provinces = province_array(m, world)?;
    let mut owned = 0;
    for index in 0..provinces.count {
        if m.u64(provinces.first + index * province::SIZE + province::OWNER)? == owner.0 {
            owned += 1;
        }
    }
    Ok(owned)
}

/// The provinces `owner` owns in `world`, their addresses in array order.
pub fn provinces_owned_by(m: &Memory, world: usize, owner: Tag) -> GResult<Vec<usize>> {
    let provinces = province_array(m, world)?;
    let mut owned = Vec::new();
    for index in 0..provinces.count {
        let addr = provinces.first + index * province::SIZE;
        if m.u64(addr + province::OWNER)? == owner.0 {
            owned.push(addr);
        }
    }
    Ok(owned)
}

pub const MAX_PROVINCES: usize = 50_000;
pub const MAX_UNITS: usize = 100_000;

/// Dependency points owned by the shared game-world primitives.
pub fn points() -> Vec<Point> {
    let mut points = vec![
        Point::keep(IS_PAUSED, "40 53 48 83 ec 20 80 79 48 00 48 8b d9 74 0e", "pause query"),
        Point::keep(TOGGLE_PAUSE, "40 53 48 83 ec 20 80 79 48 00 48 8b d9 75 5c", "pause toggle").uses(&[pause::PLAYER_PAUSED]),
    ];
    points.extend(commands::points());
    points.extend(player::points());
    points.extend(conditions::points());
    points.extend(power::points());
    points.extend(modifiers::points());
    points.extend(envoys::points());
    points
}

#[cfg(test)]
mod tests {
    use super::{unbulleted, view, As, Caller, View};

    #[cfg(not(miri))]
    fn declared_for_tests() -> Vec<super::Point> {
        let mut all = super::points();
        all.extend(eu4_harmony_core_native::objects::points());
        all
    }

    #[cfg(not(miri))]
    extern "C" fn register_test_points_provider() {
        eu4_harmony_core_native::points::set_fallback_declared(declared_for_tests);
    }

    #[cfg(not(miri))]
    #[used]
    #[unsafe(link_section = ".CRT$XCU")]
    static REGISTER_TEST_POINTS: extern "C" fn() = register_test_points_provider;

    #[test]
    fn a_reason_loses_the_check_s_bullet_and_the_text_s_own_dash() {
        assert_eq!(unbulleted("- －提升政府等级你至少需要 50 威望。"), "提升政府等级你至少需要 50 威望。");
        assert_eq!(unbulleted("• 你已经借贷了56笔贷款"), "你已经借贷了56笔贷款");
        assert_eq!(unbulleted("你没有外交官可供派遣。"), "你没有外交官可供派遣。");
    }

    #[test]
    fn extensions_and_requests_as_the_game_read_the_full_view_and_as_the_player_the_players() {
        assert_eq!(view(Caller::Extension(0)), View::Full);
        assert_eq!(view(Caller::Remote(As::Player)), View::Player);
        assert_eq!(view(Caller::Remote(As::Game)), View::Full);
    }
}
