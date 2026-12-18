//! Speed-up implementations (loading, saving, AI checks, modifier sums,
//! POPS polling). The `SpeedUp` descriptor and switch queries live in
//! `eu4_harmony_core_native::speed_up`, while the complete `ALL` registry is
//! assembled in `eu4-harmony-core` so `speed` and `render` remain independent
//! siblings.

#[macro_use]
extern crate eu4_harmony_core_base;
#[macro_use]
extern crate eu4_harmony_core_native;

use std::sync::atomic::{AtomicU64, Ordering};

pub mod ai_strategy;
pub mod alert_refresh;
pub mod army_checks;
pub mod army_upkeep_cache;
mod campaign_cache;
pub mod core_loss_history;
pub mod country_knowledge;
pub mod country_modifier_reset;
pub mod daily_strength;
mod hazard;
pub mod loading;
pub mod loading_times;
pub mod map_name_cache;
pub mod memory;
pub mod mercenary_checks;
pub mod modifier_set;
pub mod modifier_sums;
pub mod nationalism_timeout;
pub mod opinion_cache;
pub mod outliner_layout;
pub mod parallel_wait;
pub mod pool;
pub mod pops;
pub mod regiment_upkeep;
pub mod relation_monthly_fast;
pub mod saving;
pub mod settlement_growth;
pub mod support_checks;
pub mod threat_queries;
pub mod trade_dirty;
pub mod trade_node_presence;
pub mod trade_range;
pub mod triggered_modifiers;
pub mod war_declare_batch;

use eu4_harmony_core_native::speed_up::SpeedUp;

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
    loading::ui_textures::clear_preload();
    loading::if_else_chain::invalidate();
    loading::font_parse::clear_cache();
    loading::save_parse::clear_tag_cache();
    loading::children::clear_current_thread();
    threat_queries::on_world_reset();
}

/// Releases load-scoped transient caches once a ready in-game frame has
/// completed rendering (so unconsumed UI texture preload bytes release
/// immediately without interfering with main-menu setup transitions).
#[inline]
pub fn on_game_frame() {
    loading::ui_textures::clear_preload_if_active();
}

/// Returns the current monotonic world generation (always `>= 1`).
#[inline]
pub fn world_generation() -> u64 {
    WORLD_GENERATION.load(Ordering::Acquire)
}
