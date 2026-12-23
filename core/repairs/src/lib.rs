//! Repairs (GLOSSARY): the game's own defects the framework puts right, each
//! where the game goes wrong, so that they hold in vanilla's paths too
//! (docs/game/interface/main-menu.md). One file each, which says what it puts
//! right and declares the repair as its `REPAIR`; [`REPAIRS`] holds them all.
//!
//! Here is what they share: letting the game's memory go ([`LettingGo`]),
//! before/after destructor handoff and `Memory`-level teardown primitives
//! ([`teardown`]), what waits to be let go until the game can no longer use it
//! ([`waiting`]), and the moments of the sessions a repair acts on, which the
//! sessions tell (`crate::session::sessions`) and a repair declares: the main menu
//! shown, the world's clear, the world's reset, after which all say what they
//! did, the history read after it, the first frame after it, and the map
//! manager tearing down on an in-process return.

#[macro_use]
extern crate eu4_harmony_core_base;
#[macro_use]
extern crate eu4_harmony_core_native;

mod ai_draws;
mod canal_text;
mod coalitions;
mod cursor;
mod estates;
mod event_scope_log;
mod font_color_log;
mod great_project_triggers;
mod histories;
mod history_lists;
mod interface_parts;
mod list_entries;
mod masks;
mod modifiers;
mod names;
mod new_start;
mod pages;
mod panels;
mod province_view;
mod reformation_centers;
mod reset_leaks;
mod ruler_personalities;
mod save_checksum;
mod session_interface;
mod sprite_types;
mod supporters;
mod teardown;
mod text_boxes;
mod threat_balance;
mod timeline;
mod trade_nodes;
mod unit_spline;
mod waiting;
mod war_overview;

pub use cursor::simulation_suppressed_rvas as cursor_simulation_suppressed_rvas;
pub use session_interface::around_in_process_reset;

use eu4_harmony_core_native::{
    memory::Memory,
    objects::{InGameIdler, World},
    points::Point,
};
use std::sync::OnceLock;

/// Where the world's own reset begins to clear the world (`0x74a260`), as
/// it marks it as being cleared (`mov byte ptr [rsi + World::CLEARING], 1`);
/// and what follows. Its clear then clears every country.
const WORLD_CLEARING: usize = 0x74a289;
const WORLD_CLEARING_DONE: usize = 0x74a290;

/// Optional developer-build switches passed in once at startup so repairs never
/// read `dev.toml` directly.
#[derive(Clone, Copy, Debug, Default)]
pub struct Config {
    pub log_stats: bool,
    pub check_repairs: bool,
    pub game_ends_dependencies: bool,
    pub game_shares_ai_draws: bool,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

pub fn configure(config: Config) {
    let _ = CONFIG.set(config);
}

pub(crate) fn config() -> Config {
    CONFIG.get().copied().unwrap_or_default()
}

/// While it lives, `repair` lets the game's memory go on this thread: a
/// developer build's quarantine keeps what is freed then, while it is on
/// (docs/dev-tools.md, M4). What the game frees later, as the GUI's sweep
/// frees a window a repair killed, is not kept.
struct LettingGo;

impl LettingGo {
    fn new(repair: &'static str) -> Self {
        Self::begin(repair);
        Self
    }

    /// Manual quarantine entry for repairs whose teardown spans separate
    /// `before` and `after` hook callbacks.
    fn begin(repair: &'static str) {
        eu4_harmony_core_native::probes::quarantine_begin(repair);
    }

    /// Paired manual quarantine exit for [`Self::begin`].
    fn end() {
        eu4_harmony_core_native::probes::quarantine_end();
    }
}

impl Drop for LettingGo {
    fn drop(&mut self) {
        Self::end();
    }
}

/// The first safe frame after a world reset (`crate::session::sessions`), of the main
/// menu or of the session it began: each repair lets go what had to wait
/// for it.
pub fn first_frame_after_reset(m: &Memory) {
    for (_, repair) in REPAIRS {
        if let Some(act) = repair.first_frame_after_reset {
            act(m);
        }
    }
}

/// A frame of the main menu ran (`crate::safe_point`): each repair acts on
/// it in turn.
pub fn main_menu_shown(m: &Memory) {
    for (_, repair) in REPAIRS {
        if let Some(act) = repair.main_menu_shown {
            act(m);
        }
    }
}

/// The world's own reset begins to clear the world, before any country is
/// cleared: each repair acts on it in turn.
fn world_clearing_hook() {
    let m = eu4_harmony_core_native::hooked_memory();
    for (_, repair) in REPAIRS {
        if let Some(act) = repair.world_clearing {
            act(&m);
        }
    }
}

mid_hook! {
    /// Replaces the world's clear marking the world as being cleared: marks it,
    /// then dispatches `world_clearing` across [`REPAIRS`].
    WORLD_CLEARING_HOOK(ctx) -> Done = WORLD_CLEARING_DONE => {
        if let Some(world) = World::from_addr(ctx.rsi) {
            unsafe { world.set_clearing_raw(true) };
        }
        world_clearing_hook();
        Exit::Done
    }
}

/// An in-process return is tearing down the leaving map manager: each repair
/// that cleans up map-manager-owned panels acts on it in turn.
fn map_manager_going(m: &Memory, manager: InGameIdler) {
    for (_, repair) in REPAIRS {
        if let Some(act) = repair.map_manager_going {
            act(m, manager);
        }
    }
}

/// After every world reset (`crate::session::sessions`), of the world `world`: what
/// waited for it to end is due, each repair acts on it, and all say what
/// they let go since the last.
pub fn world_reset(m: &Memory, world: usize) {
    waiting::Moment::Reset.passed();
    for (_, repair) in REPAIRS {
        if let Some(act) = repair.world_reset {
            act(m, world);
        }
    }
    log!("repair: since the last world reset, {}", since_reset());
}

/// After a world reset that read the game's history (`crate::session::sessions`):
/// each repair acts on it in turn.
pub fn after_history(m: &Memory) {
    for (_, repair) in REPAIRS {
        if let Some(act) = repair.after_history {
            act(m);
        }
    }
}

/// A repair as the sessions and startup see it, which its own file declares
/// as its `REPAIR`: its dependency points, what it says it let go since the
/// last world reset, taking its counts, if it counts any, and the moments of
/// the sessions it acts on.
struct Repair {
    points: fn() -> Vec<Point>,
    since_reset: Option<fn() -> String>,
    /// At every frame of the main menu.
    main_menu_shown: Option<fn(&Memory)>,
    /// As the world's own reset begins to clear the world, before any
    /// country is cleared.
    world_clearing: Option<fn(&Memory)>,
    /// As the map manager torn down by an in-process return enters its destructor.
    map_manager_going: Option<fn(&Memory, InGameIdler)>,
    /// After every world reset, of the world given.
    world_reset: Option<fn(&Memory, usize)>,
    /// After a world reset that read the game's history.
    after_history: Option<fn(&Memory)>,
    /// The first safe frame after a world reset.
    first_frame_after_reset: Option<fn(&Memory)>,
}

impl Repair {
    /// A repair with no points that counts nothing and acts at no moment, to
    /// declare one from.
    const NONE: Repair = Repair {
        points: Vec::new,
        since_reset: None,
        main_menu_shown: None,
        world_clearing: None,
        map_manager_going: None,
        world_reset: None,
        after_history: None,
        first_frame_after_reset: None,
    };
}

/// Declares [`REPAIRS`] from a single list of `<module>::REPAIR` items so
/// each repair's exported name (`stringify!($module)`) can never drift from
/// the `REPAIR` struct it points to, while keeping literal `<module>::REPAIR`
/// tokens visible to `app::this_build`'s point-collection audit.
macro_rules! repair_table {
    ($($module:ident :: REPAIR),* $(,)?) => {
        /// Every repair, in the order they act at each moment.
        const REPAIRS: &[(&str, Repair)] = &[
            $((stringify!($module), $module::REPAIR)),*
        ];
    };
}

repair_table! {
    save_checksum::REPAIR,
    canal_text::REPAIR,
    event_scope_log::REPAIR,
    font_color_log::REPAIR,
    great_project_triggers::REPAIR,
    cursor::REPAIR,
    masks::REPAIR,
    coalitions::REPAIR,
    threat_balance::REPAIR,
    ruler_personalities::REPAIR,
    unit_spline::REPAIR,
    ai_draws::REPAIR,
    names::REPAIR,
    supporters::REPAIR,
    reformation_centers::REPAIR,
    reset_leaks::REPAIR,
    modifiers::REPAIR,
    histories::REPAIR,
    history_lists::REPAIR,
    session_interface::REPAIR,
    interface_parts::REPAIR,
    panels::REPAIR,
    text_boxes::REPAIR,
    sprite_types::REPAIR,
    trade_nodes::REPAIR,
    estates::REPAIR,
    list_entries::REPAIR,
    new_start::REPAIR,
    pages::REPAIR,
    province_view::REPAIR,
    timeline::REPAIR,
    war_overview::REPAIR,
}

/// Names of every declared repair, in registration order.
pub fn repair_names() -> impl Iterator<Item = &'static str> {
    REPAIRS.iter().map(|(name, _)| *name)
}

/// What every repair that counts let go since the last world reset, one
/// after another; their counts start again.
fn since_reset() -> String {
    REPAIRS.iter().filter_map(|(_, r)| r.since_reset).map(|said| said()).collect::<Vec<_>>().join("; ")
}

pub fn points() -> Vec<Point> {
    let mut all = vec![
        Point::mid_hook(WORLD_CLEARING, "c6 86 85 74 00 00 01", "world clearing", &WORLD_CLEARING_HOOK).uses(&[World::CLEARING]),
        Point::keep(WORLD_CLEARING_DONE, "c7 44 24 50 65 01 00 00", "world clearing marked"),
    ];
    all.extend(REPAIRS.iter().flat_map(|(_, r)| (r.points)()));
    all
}

#[cfg(test)]
mod tests {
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

    /// Each repair's file is among [`super::REPAIRS`], which alone gives it
    /// its moments and its points: one left out would neither act nor be
    /// hooked.
    #[test]
    fn every_repair_is_among_the_repairs() {
        let text = include_str!("lib.rs");
        let modules: std::collections::BTreeSet<&str> =
            text.lines().filter_map(|l| l.strip_prefix("mod ").and_then(|r| r.strip_suffix(';'))).filter(|&m| !matches!(m, "waiting" | "teardown")).collect();
        let names: Vec<&str> = super::repair_names().collect();
        let unique_names: std::collections::BTreeSet<&str> = names.iter().copied().collect();
        assert!(modules.len() > 10, "the repairs' modules were not found");
        assert_eq!(names.len(), unique_names.len(), "REPAIRS contains duplicate entries");
        assert_eq!(unique_names, modules, "REPAIRS must match every repair module exactly");
    }
}
