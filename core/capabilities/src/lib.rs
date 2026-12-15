//! Unified capability layer and capability catalogue (ADR one-capability-catalogue):
//! all 56 capability groups, map coloring, stateful group adapters, and the
//! `Catalogue` seam shared by Lua extensions and remote control.
// The capability groups' list declares every group's modules inside its
// macro, so a module's own macros, such as a test's large `json!`, expand
// deeper with each group the list holds.
#![recursion_limit = "256"]

#[macro_use]
extern crate eu4_harmony_core_base;

pub mod catalogue;
#[cfg(any(test, feature = "testing"))]
pub mod fake_game;
pub mod game;

use eu4_harmony_core_native::points::Point;
use std::sync::OnceLock;

/// Top-level callbacks wired by `app` so `capabilities` never depends on
/// `lua`, `framework_ui`, `dev`, or `app` safe-point orchestration.
pub struct CapabilityHooks {
    pub on_safe_frame: fn(),
    pub reload_extension: fn(
        eu4_harmony_core_world::Caller,
        eu4_harmony_remote::extensions::args::Reload,
    ) -> eu4_harmony_core_world::GResult<eu4_harmony_remote::extensions::Reloaded>,
    #[cfg(feature = "dev")]
    pub answer_memory: fn(eu4_harmony_remote::memory::MemoryRequest) -> Result<eu4_harmony_remote::memory::MemoryAnswer, eu4_harmony_remote::Error>,
    #[cfg(feature = "dev")]
    pub answer_performance:
        fn(eu4_harmony_remote::performance::PerformanceRequest) -> eu4_harmony_core_world::GResult<eu4_harmony_remote::performance::PerformanceAnswer>,
    #[cfg(feature = "dev")]
    pub answer_framework_ui:
        fn(eu4_harmony_remote::framework_ui::FrameworkUiRequest) -> Result<eu4_harmony_remote::framework_ui::FrameworkUiAnswer, eu4_harmony_remote::Error>,
}

static HOOKS: OnceLock<CapabilityHooks> = OnceLock::new();

pub fn set_hooks(hooks: CapabilityHooks) {
    let _ = HOOKS.set(hooks);
}

pub(crate) fn hooks() -> Option<&'static CapabilityHooks> {
    HOOKS.get()
}

pub fn points() -> Vec<Point> {
    game::points()
}

#[cfg(test)]
mod tests {
    #[cfg(not(miri))]
    fn declared_for_tests() -> Vec<super::Point> {
        let mut all = super::points();
        all.extend(eu4_harmony_core_interface::points());
        all.extend(eu4_harmony_core_session::points());
        all.extend(eu4_harmony_core_world::points());
        all.extend(eu4_harmony_core_render::points());
        all.extend(eu4_harmony_core_text::points());
        all.extend(eu4_harmony_core_native::physfs::points());
        all.extend(eu4_harmony_core_native::objects::points());
        all.extend(eu4_harmony_core_native::game_string::points());
        all.extend(eu4_harmony_core_native::game_heap::points());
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
}
