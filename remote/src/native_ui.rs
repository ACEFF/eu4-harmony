//! Read-only inspection of live native EU4 GUI windows and child controls for
//! developer builds (`dev` feature). Never compiled into player builds; never
//! mutates UI state or bypasses input.
use serde::{Deserialize, Serialize};

group! {
    /// Read-only inspection of live native EU4 windows and child controls
    /// (developer builds only).
    "native_ui": NativeUiRequest, NativeUiAnswer;

    /// Finds a live native window on the in-game idler's window list
    /// (optionally descending into a named subwindow) and reports its open
    /// state plus the visibility and focus state of named child controls.
    remote_world Window "window" {
        /// Root window name (e.g. `"provinceview"`).
        window: String,
        /// Optional subwindow name inside `window` (e.g. `"top_section_window"`).
        subwindow: Option<String>,
        /// Optional comma-separated child control names to inspect.
        controls: Option<String>,
    } -> NativeWindowState, "found, open, dead, and controls (name, kind, visible, dead, focused)";
}

/// Read-only state of one named child control inside a native EU4 window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct NativeControlState {
    pub name: String,
    /// `"edit_box"`, `"text_box"`, `"button"`, `"icon"`, or `"missing"`.
    pub kind: String,
    pub visible: bool,
    pub dead: bool,
    /// Edit-box keyboard focus flag (`Some(bool)` for `"edit_box"`, `None` otherwise).
    pub focused: Option<bool>,
}

/// Read-only snapshot of a native EU4 window (or subwindow) and requested controls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct NativeWindowState {
    pub found: bool,
    pub open: bool,
    pub dead: bool,
    pub controls: Vec<NativeControlState>,
}
