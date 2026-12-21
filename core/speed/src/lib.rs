//! Speed-up implementations (loading, saving, AI checks, modifier sums,
//! POPS polling). The `SpeedUp` descriptor and switch queries live in
//! `eu4_harmony_core_native::speed_up`, while the complete `ALL` registry is
//! assembled in `eu4-harmony-core` so `speed` and `render` remain independent
//! siblings.
//!
//! All leaf speed-up submodules stay private to this crate; callers interact
//! solely through [`ALL`], [`non_switchable_points`], [`set_hooks`], and the
//! lifecycle entrypoints declared below.

#[macro_use]
extern crate eu4_harmony_core_base;
#[macro_use]
extern crate eu4_harmony_core_native;

use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

mod ai_strategy;
mod alert_refresh;
mod army_checks;
mod army_upkeep_cache;
mod campaign_cache;
mod core_loss_history;
mod country_knowledge;
mod country_modifier_reset;
mod daily_strength;
mod hazard;
mod loading;
mod loading_times;
mod map_name_cache;
mod memory;
mod mercenary_checks;
mod modifier_set;
mod modifier_sums;
mod nationalism_timeout;
mod opinion_cache;
mod outliner_layout;
mod parallel_wait;
mod pool;
mod pops;
mod regiment_upkeep;
mod relation_monthly_fast;
mod saving;
mod settlement_growth;
mod support_checks;
mod threat_queries;
mod trade_dirty;
mod trade_node_presence;
mod trade_range;
mod triggered_modifiers;
mod war_declare_batch;

pub use loading::font_parse::{InstallHighGlyphs, VerifyHighGlyphs};

/// Callbacks wired once by `core/app` so `core/speed` stays decoupled from
/// `core/text`.
pub struct SpeedHooks {
    pub install_high_glyphs: InstallHighGlyphs,
    pub verify_high_glyphs: VerifyHighGlyphs,
    pub before_main_menu: fn(),
}

/// Time limits for draining background speed-up workers before `PHYSFS_deinit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrainLimits {
    pub ui_textures: Duration,
    pub background_saves: Duration,
}

/// Outcome of draining speed-up background workers during shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrainReport {
    pub ui_textures_drained: bool,
    pub background_saves_drained: bool,
    pub watchers_stopped: usize,
}

/// Every speed-up owned by `eu4-harmony-core-speed`, in registration order.
pub static ALL: [&SpeedUp; 68] = [
    &pops::SPEED_UP,
    &parallel_wait::SPEED_UP,
    &loading::music::SPEED_UP,
    &loading::lookups::SPEED_UP,
    &loading::children::SPEED_UP,
    &loading::province_shapes::SPEED_UP,
    &loading::country_distances::SPEED_UP,
    &loading::discovery_spread::SPEED_UP,
    &loading::province_modifiers::SPEED_UP,
    &loading::ui_textures::SPEED_UP,
    &loading::flag_atlas::SPEED_UP,
    &loading::token_lookup::SPEED_UP,
    &loading::opens::SPEED_UP,
    &loading::listed::SPEED_UP,
    &loading::transfer::SPEED_UP,
    &loading::save_input::SPEED_UP,
    &loading::save_list::SPEED_UP,
    &loading::stack_walks::SPEED_UP,
    &loading::naval_supply::SPEED_UP,
    &loading::save_switch_reset::SPEED_UP,
    &loading::save_parse::SPEED_UP,
    &loading::distance_scratch::SPEED_UP,
    &loading::parameters::SPEED_UP,
    &loading::localisation::SPEED_UP,
    &loading::trigger_profile::SPEED_UP,
    &loading::loading_screen::SPEED_UP,
    &loading::dlc_verify::SPEED_UP,
    &loading::if_else_chain::SPEED_UP,
    &loading::font_parse::SPEED_UP,
    &loading::loc_lookup::SPEED_UP,
    &loading::picture_check_wait::SPEED_UP,
    &loading::zip_extract::SPEED_UP,
    &loading::diplomacy_slots::SPEED_UP,
    &loading::neighbor_paths::SPEED_UP,
    &loading::fast_lexer::SPEED_UP,
    &memory::scope_names::SPEED_UP,
    &memory::trigger_switch::SPEED_UP,
    &memory::scratch_buffer::SPEED_UP,
    &memory::lazy_meshes::SPEED_UP,
    &saving::background::SPEED_UP,
    &saving::stored::SPEED_UP,
    &saving::parallel::SPEED_UP,
    &saving::sum::SPEED_UP,
    &saving::update_thread::SPEED_UP,
    &ai_strategy::SPEED_UP,
    &army_checks::SPEED_UP,
    &support_checks::SPEED_UP,
    &settlement_growth::SPEED_UP,
    &threat_queries::SPEED_UP,
    &modifier_sums::SPEED_UP,
    &regiment_upkeep::SPEED_UP,
    &daily_strength::SPEED_UP,
    &country_knowledge::SPEED_UP,
    &opinion_cache::SPEED_UP,
    &trade_range::SPEED_UP,
    &mercenary_checks::SPEED_UP,
    &country_modifier_reset::SPEED_UP,
    &trade_node_presence::SPEED_UP,
    &nationalism_timeout::SPEED_UP,
    &relation_monthly_fast::SPEED_UP,
    &army_upkeep_cache::SPEED_UP,
    &core_loss_history::SPEED_UP,
    &war_declare_batch::SPEED_UP,
    &trade_dirty::SPEED_UP,
    &map_name_cache::SPEED_UP,
    &triggered_modifiers::SPEED_UP,
    &alert_refresh::SPEED_UP,
    &outliner_layout::SPEED_UP,
];

/// Declarative per-speed-up world-reset callbacks.
const WORLD_RESET_HOOKS: &[fn()] = &[
    loading::ui_textures::clear_preload,
    loading::if_else_chain::invalidate,
    loading::font_parse::clear_cache,
    loading::save_parse::clear_tag_cache,
    loading::children::clear_current_thread,
    threat_queries::on_world_reset,
];

/// Declarative per-speed-up D3D9 device-reset callbacks.
const DEVICE_RESET_HOOKS: &[fn()] = &[loading::flag_atlas::on_device_reset];

/// Declarative per-speed-up early shutdown signals (before D3D9 teardown).
const BEGIN_SHUTDOWN_HOOKS: &[fn()] = &[loading::ui_textures::begin_shutdown];

/// Wires callbacks needed by loading-stage speed-ups before startup hooks run.
pub fn set_hooks(hooks: SpeedHooks) {
    loading::font_parse::set_high_glyph_hooks(hooks.install_high_glyphs, hooks.verify_high_glyphs);
    loading_times::set_before_main_menu(hooks.before_main_menu);
}

/// Dependency points owned by `core/speed` that are always installed rather
/// than toggleable as individual speed-ups (startup loading-time observers).
pub fn non_switchable_points() -> Vec<Point> {
    loading_times::points()
}

/// Configures game/user directories and starts background workers once PhysFS
/// initializes.
pub fn configure_folders(game_dir: &Path, user_dir: &Path) {
    saving::background::set_folder(user_dir);
    loading::set_folders(game_dir, user_dir);
    saving::parallel::start();
}

/// Synchronizes internal hook registrations that depend on `points::install`
/// having completed.
pub fn on_after_install() {
    loading::fast_lexer::sync_registration();
}

/// Records the main-menu startup timing milestone once the menu renders.
pub fn on_main_menu_frame() {
    loading_times::log_main_menu();
}

/// Monotonic campaign/world generation incremented whenever the game resets,
/// reloads, or replaces the world (`Happening::WorldReset`,
/// `Happening::CampaignChanges`, `Happening::ResetWithHistory`).
///
/// Speed-ups that keep per-thread or global caches keyed by campaign IDs MUST
/// invalidate against [`world_generation`] rather than comparing raw `WORLD`
/// pointers: main-menu loads reset `CWorld` in place (same pointer) and
/// in-game loads free and reallocate a same-sized `CWorld` (frequent heap ABA
/// reuse).
static WORLD_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Advances [`world_generation`] so every cross-call speed-up cache discards
/// entries from the previous campaign or world state.
pub fn on_world_reset() {
    WORLD_GENERATION.fetch_add(1, Ordering::Release);
    for hook in WORLD_RESET_HOOKS {
        hook();
    }
}

/// Releases load-scoped transient caches once a ready in-game frame has
/// completed rendering (so unconsumed UI texture preload bytes release
/// immediately without interfering with main-menu setup transitions).
#[inline]
pub fn on_game_frame() {
    loading::ui_textures::clear_preload_if_active();
}

/// Releases speed-up D3D9 resources before device loss/reset or shutdown.
pub fn on_device_reset() {
    for hook in DEVICE_RESET_HOOKS {
        hook();
    }
}

/// Signals background speed-up workers to begin shutting down (before D3D9
/// teardown).
pub fn begin_shutdown() {
    for hook in BEGIN_SHUTDOWN_HOOKS {
        hook();
    }
}

fn drain_shutdown_with(
    limits: DrainLimits,
    drain_ui_textures: impl FnOnce(Duration) -> bool,
    drain_background_saves: impl FnOnce(Duration) -> bool,
    join_trigger_free: impl FnOnce(),
    stop_dir_watchers: impl FnOnce() -> usize,
) -> DrainReport {
    let ui_textures_drained = drain_ui_textures(limits.ui_textures);
    let background_saves_drained = drain_background_saves(limits.background_saves);
    join_trigger_free();
    let watchers_stopped = stop_dir_watchers();
    DrainReport { ui_textures_drained, background_saves_drained, watchers_stopped }
}

/// Drains every speed-up background worker and stops directory watchers before
/// `PHYSFS_deinit`.
pub fn drain_shutdown(limits: DrainLimits) -> DrainReport {
    drain_shutdown_with(
        limits,
        loading::ui_textures::shutdown,
        saving::background::wait_within,
        loading::trigger_profile::join_background_free,
        loading::listed::stop,
    )
}

/// Waits for any in-flight background save compression before reading or
/// restarting.
pub fn wait_background_save() {
    saving::background::wait();
}

/// Joins any in-flight parallel save worker batch before save data handoff.
pub fn join_parallel_save(writer: usize) {
    saving::parallel::join(writer);
}

/// Re-compresses a stored local save ZIP in memory (exposed for cross-crate
/// save-reader round-trip tests).
pub fn compact_background_save(raw: &[u8]) -> eu4_harmony_core_base::Result<Option<Vec<u8>>> {
    saving::background::compact(raw)
}

/// Returns the current monotonic world generation (always `>= 1`).
#[inline]
pub fn world_generation() -> u64 {
    WORLD_GENERATION.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_world_reset_advances_world_generation_monotonically() {
        let before = world_generation();
        on_world_reset();
        let after = world_generation();
        assert!(after > before);
    }

    #[test]
    fn non_switchable_points_collects_loading_times_observers() {
        assert!(!non_switchable_points().is_empty());
    }

    #[test]
    fn drain_shutdown_runs_every_stage_even_when_earlier_drains_time_out() {
        let order = std::cell::RefCell::new(Vec::new());
        let limits = DrainLimits { ui_textures: Duration::from_millis(250), background_saves: Duration::from_millis(500) };
        let report = drain_shutdown_with(
            limits,
            |d| {
                assert_eq!(d, Duration::from_millis(250));
                order.borrow_mut().push("ui_textures");
                false
            },
            |d| {
                assert_eq!(d, Duration::from_millis(500));
                order.borrow_mut().push("background_saves");
                false
            },
            || order.borrow_mut().push("trigger_free"),
            || {
                order.borrow_mut().push("dir_watchers");
                3
            },
        );
        assert_eq!(*order.borrow(), ["ui_textures", "background_saves", "trigger_free", "dir_watchers"]);
        assert_eq!(report, DrainReport { ui_textures_drained: false, background_saves_drained: false, watchers_stopped: 3 });
    }
}
