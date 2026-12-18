//! Shared native tooltip handoff state and late-drawing hooks used by both
//! element owners (`ui`, `windows`) and the top-level tooltip aggregator
//! (`tooltips`). Has no dependency on `ui` or `windows`.

mod drawing;
mod handoff;

pub use drawing::{clear, discard_late, draw_late};
pub(super) use drawing::{points, showing, with_handoff};
pub(super) use handoff::{Content, Handoff};

/// Records the hovered element hit during tooltip presentation (including the
/// alternative camera path whose scene lookup differs from normal cursor hits).
pub(super) fn hit(element: usize) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        with_handoff(|handoff| handoff.hit(element));
    }
}

use eu4_harmony_core_native::objects::GuiTextBox;

/// Records an ellipsized read-only `CTextBox` under the cursor during the
/// current tooltip presentation call.
pub(super) fn hit_truncated(text_box: GuiTextBox) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        with_handoff(|handoff| handoff.hit_truncated(text_box));
    }
}
