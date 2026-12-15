//! Development tools seam: the one crate through which the rest of the core
//! interacts with developer-only instrumentation, test switches and remote
//! capabilities.
//!
//! In a developer build (`feature = "dev"`), the functions here fan out to the
//! tool implementations under this crate according to `dev.toml`. In a player
//! build (or a `dev-test-games`-only build), every entry point compiles to an
//! inlined no-op or constant `false`, keeping `#[cfg]` out of the framework's
//! runtime modules and avoiding feature-unifying `dev` onto upstream crates.

#[cfg(feature = "dev")]
#[macro_use]
extern crate eu4_harmony_core_base;
#[cfg(feature = "dev")]
#[macro_use]
extern crate eu4_harmony_core_native;

#[cfg(feature = "dev")]
mod agents_order;
#[cfg(feature = "dev")]
mod census;
#[cfg(feature = "dev")]
mod command_log;
#[cfg(feature = "dev")]
mod crossings;
#[cfg(feature = "dev")]
mod fixed_rng;
#[cfg(feature = "dev")]
mod memory_account;
#[cfg(any(test, feature = "dev"))]
pub mod options;
#[cfg(feature = "dev")]
mod pe;
#[cfg(feature = "dev")]
mod performance;
#[cfg(feature = "dev")]
mod performance_hooks;
#[cfg(feature = "dev")]
mod trace;
#[cfg(feature = "dev")]
mod write_watch;

use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::{memory::Memory, points::Point};
use std::path::Path;

/// Installs domain-scoped runtime probe adapters into `native::probes` in a
/// developer build.
#[cfg(feature = "dev")]
pub fn install_probes() {
    use eu4_harmony_core_native::probes::{self, DayProbes, DrawingProbes, PerformanceProbes, QuarantineProbes};

    probes::install_day(DayProbes {
        frame_check_before: || {
            if options::options().crossings.enabled {
                crossings::check_before();
            }
        },
        frame_check_after: || {
            if options::options().crossings.enabled {
                crossings::check_after();
            }
        },
    });

    probes::install_drawing(DrawingProbes {
        day_begins: write_watch::drawing::day_begins,
        frame_begins: write_watch::drawing::frame_begins,
        frame_ends: write_watch::drawing::frame_ends,
    });

    probes::install_performance(PerformanceProbes {
        frame_prepared: performance::prepared,
        frame_invalidated: performance::invalidated,
        submission_begins: performance::probe_submission_begins,
        submission_ends: performance::probe_submission_ends,
        input_pumped: performance::input_pumped,
        device_reset: || performance::interruption("device reset"),
    });

    probes::install_quarantine(QuarantineProbes {
        begin: |repair| {
            if options::options().heap_census.enabled {
                census::quarantine::begin(repair);
            }
        },
        end: || {
            if options::options().heap_census.enabled {
                census::quarantine::end();
            }
        },
    });
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn install_probes() {}

#[cfg(feature = "dev")]
pub fn load(core_dir: &Path) -> Result<()> {
    options::load(core_dir)
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn load(_core_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(feature = "dev")]
pub fn report_lines() -> Vec<String> {
    options::report_lines()
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn report_lines() -> Vec<String> {
    Vec::new()
}

#[cfg(feature = "dev")]
pub fn fail_startup() -> bool {
    options::options().test_switches.fail_startup
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub const fn fail_startup() -> bool {
    false
}

#[cfg(feature = "dev")]
pub fn test_notice() -> bool {
    options::options().test_switches.test_notice
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub const fn test_notice() -> bool {
    false
}

#[cfg(feature = "dev")]
pub fn validate_speed_plan(drawing_left_to_game: bool) -> Result<()> {
    options::options().validate_drawing_speed_up(drawing_left_to_game)
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn validate_speed_plan(_drawing_left_to_game: bool) -> Result<()> {
    Ok(())
}

#[cfg(feature = "dev")]
pub fn speed_switches() -> (&'static [String], &'static [String]) {
    let switches = &options::options().test_switches;
    (&switches.game_paths, &switches.checked)
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn speed_switches() -> (&'static [String], &'static [String]) {
    (&[], &[])
}

/// Repair-related developer switches forwarded to `repairs::Config` by `app`.
pub struct RepairSwitches {
    pub log_stats: bool,
    pub check_repairs: bool,
    pub game_ends_dependencies: bool,
    pub game_shares_ai_draws: bool,
}

#[cfg(feature = "dev")]
pub fn repair_switches() -> RepairSwitches {
    let opts = options::options();
    RepairSwitches {
        log_stats: true,
        check_repairs: opts.heap_census.enabled,
        game_ends_dependencies: opts.test_switches.game_ends_dependencies,
        game_shares_ai_draws: opts.test_switches.game_shares_ai_draws,
    }
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub const fn repair_switches() -> RepairSwitches {
    RepairSwitches { log_stats: false, check_repairs: false, game_ends_dependencies: false, game_shares_ai_draws: false }
}

#[cfg(feature = "dev")]
pub fn grow_pages() -> bool {
    options::options().test_switches.grow_pages
}

#[cfg(feature = "dev")]
pub fn grow_pages_on_menu() -> bool {
    options::options().test_switches.grow_pages_on_menu
}

/// All static dependency points declared by development tools, checked by the
/// offline checks in a developer build regardless of `dev.toml`.
#[cfg(feature = "dev")]
pub fn points() -> Vec<Point> {
    let mut all = memory_account::points();
    all.extend(census::points());
    all.extend(crossings::points());
    all.extend(performance_hooks::points());
    all.extend(agents_order::points());
    all.extend(fixed_rng::points());
    all
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn points() -> Vec<Point> {
    Vec::new()
}

/// Adds and starts the development tools active for this run according to
/// `dev.toml`.
#[cfg(feature = "dev")]
pub fn installed_points(m: Memory, all: &mut Vec<Point>) {
    let opts = options::options();
    all.extend(memory_account::points());
    if opts.heap_census.enabled {
        all.extend(census::points());
    }
    if opts.crossings.enabled {
        all.extend(crossings::points());
    }
    if opts.performance.enabled {
        all.extend(performance_hooks::points());
    }
    if agents_order::chosen() {
        all.extend(agents_order::points());
    }
    if fixed_rng::chosen() {
        all.extend(fixed_rng::points());
    }
    let watch = write_watch::chosen(&m);
    all.extend(watch.points());
    watch.start();
    let traced = trace::chosen(&m);
    all.extend(traced.points());
    traced.start();
    if opts.crossings.enabled {
        eu4_harmony_core_render::drawing::set_disable_sim_offload(true);
        crossings::start();
    }
    if opts.crossings.log_renderer_fallbacks {
        eu4_harmony_core_render::drawing::set_log_renderer_fallbacks(true);
    }
    if opts.crossings.simulate_present_overlay {
        eu4_harmony_core_render::present::set_simulate_overlay(true);
    }
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn installed_points(_m: Memory, _all: &mut Vec<Point>) {}

/// Starts post-install development listeners once all dependency points are in
/// place.
#[cfg(feature = "dev")]
pub fn after_install() {
    if options::options().command_log.enabled {
        command_log::start();
    }
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn after_install() {}

/// First-frame test-switch actions when a new game session begins.
#[cfg(feature = "dev")]
pub fn new_session() {
    let switches = &options::options().test_switches;
    for text in &switches.post {
        match eu4_harmony_core_world::commands::Commands::Game.post(text) {
            Ok(()) => log!("test command carried out: {text}"),
            Err(refused) => log!("test command not posted ({refused:?}): {text}"),
        }
    }
    if switches.crash {
        log!("test switch crash: crashing the game");
        // An access violation, which the game's crash handling takes.
        unsafe { std::ptr::read_volatile(8 as *const u8) };
    }
    if switches.panic {
        log!("test switch panic: panicking in framework code");
        panic!("the test switch panic is on");
    }
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn new_session() {}

/// A safe-point frame boundary (`app::safe_point`).
#[cfg(feature = "dev")]
pub fn frame_tick() {
    performance_hooks::frame();
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn frame_tick() {}

/// The current game session ended (`app::safe_point`).
#[cfg(feature = "dev")]
pub fn session_ended() {
    performance_hooks::session_ended();
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn session_ended() {}

/// The game world reset (`session::sessions`).
#[cfg(feature = "dev")]
pub fn world_reset() {
    if options::options().heap_census.enabled {
        census::world_reset();
    }
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn world_reset() {}

/// Answers remote control's `memory` capability group (`catalogue`).
#[cfg(feature = "dev")]
pub fn answer_memory(
    request: eu4_harmony_remote::memory::MemoryRequest,
) -> std::result::Result<eu4_harmony_remote::memory::MemoryAnswer, eu4_harmony_remote::Error> {
    memory_account::answer(request)
}

/// Answers remote control's `performance` capability group (`catalogue`).
#[cfg(feature = "dev")]
pub fn answer_performance(
    request: eu4_harmony_remote::performance::PerformanceRequest,
) -> eu4_harmony_core_world::GResult<eu4_harmony_remote::performance::PerformanceAnswer> {
    performance_hooks::answer(request)
}
