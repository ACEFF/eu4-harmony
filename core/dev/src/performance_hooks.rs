//! Game hooks for on-demand performance collection. Existing research in
//! docs/game/interface/frame-lifecycle.md, headless.md and time.md establishes
//! these sites; no sampling reads live world state on the drawing thread.
use super::performance;
use eu4_harmony_core_native::{hooks::Call, points::Point};
use eu4_harmony_core_world as game;
use eu4_harmony_remote::performance::{PerformanceAnswer, PerformanceRequest};

pub fn answer(request: PerformanceRequest) -> game::GResult<PerformanceAnswer> {
    if !super::options::options().performance.enabled {
        return Err(game::Fail::new(game::Status::Unavailable, "performance collection is off: set [performance] enabled = true in dev.toml"));
    }
    match request {
        PerformanceRequest::Begin { seconds, input_probe } => {
            refresh_context()?;
            performance::begin(seconds, input_probe.unwrap_or(false))?;
            Ok(PerformanceAnswer::Begin(()))
        }
        PerformanceRequest::End {} => performance::end().map(PerformanceAnswer::End),
    }
}

/// Only the main thread reads the world, including at frames inside a day.
fn refresh_context() -> game::GResult<()> {
    let m = eu4_harmony_core_native::memory().ok_or_else(|| game::Fail { status: game::Status::NotReady, message: "game memory is unavailable".into() })?;
    let world = game::world_context_any(m)?;
    let index = world.world.speed(m)?;
    if !(0..=4).contains(&index) {
        return Err("invalid game speed during performance collection".to_string().into());
    }
    let paused = game::paused(m, &world)?;
    let target = if paused { None } else { eu4_harmony_core_render::drawing::target_interval() };
    performance::context(eu4_harmony_core_base::runtime::session_number(), index as u32 + 1, paused, target);
    Ok(())
}

pub fn frame() {
    if performance::active() && refresh_context().is_err() {
        performance::interruption("game context unavailable");
    }
}

pub fn session_ended() {
    if performance::active() {
        performance::interruption("session ended");
        performance::context(0, 0, true, None);
    }
}

fn day_begins(call: &mut Call) {
    if performance::active() {
        let m = call.memory();
        match eu4_harmony_core_native::objects::World::from_addr(call.arg(0)).and_then(|w| w.date(&m).ok()) {
            Some(date) => performance::day_begins(date),
            None => performance::interruption("day date unavailable"),
        }
    }
}

fn day_ends(call: &mut Call) {
    if performance::active() {
        let m = call.memory();
        match eu4_harmony_core_native::objects::World::from_addr(call.arg(0)).and_then(|w| w.date(&m).ok()) {
            Some(date) => performance::day_ends(date, call.faulted()),
            None => performance::interruption("day date unavailable"),
        }
    }
}

pub fn main_draws(_: &mut Call) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() && !eu4_harmony_core_render::drawing::is_prepared_draw() {
        // The native/inline path has no separately published frame: its
        // interface is ready when the in-game drawing is entered. Prepared
        // full/L2 frames call `probes::frame_prepared()` during staging, and
        // L1 presentation-only draws reuse the last prepared frame.
        performance::prepared();
    }
}

fn save_begins(_: &mut Call) {
    performance::interruption("local save begins");
}

fn save_ends(call: &mut Call) {
    performance::interruption(if call.faulted() { "local save faulted" } else { "local save ends" });
}

fn input_consumed(_: &mut Call) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        performance::input_consumed();
    }
}

/// In-game input dispatcher (`0x830fd0`, reads `idler` in `rcx`).
const IN_GAME_INPUT: usize = 0x830fd0;

pub fn points() -> Vec<Point> {
    use eu4_harmony_core_native::objects::campaign::functions::{
        DAILY_UPDATE, DAILY_UPDATE_BYTES, IRONMAN_SAVE, IRONMAN_SAVE_BYTES, LOCAL_SAVE, LOCAL_SAVE_BYTES,
    };
    vec![
        eu4_harmony_core_render::drawing::main_draw_point(main_draws),
        Point::observe(DAILY_UPDATE, DAILY_UPDATE_BYTES, "performance: daily update", 1, Some(day_begins), Some(day_ends)),
        Point::observe(LOCAL_SAVE, LOCAL_SAVE_BYTES, "performance: local save", 1, Some(save_begins), Some(save_ends)),
        Point::observe(IRONMAN_SAVE, IRONMAN_SAVE_BYTES, "performance: local ironman save", 1, Some(save_begins), Some(save_ends)),
        Point::observe(IN_GAME_INPUT, "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20 57", "performance: in-game input consumed", 1, None, Some(input_consumed)),
    ]
}
