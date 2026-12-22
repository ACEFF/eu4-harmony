//! Read-only framework UI layout and state inspection for developer builds
//! (`dev` feature). Never compiled into player builds; never bypasses input.
use serde::{Deserialize, Serialize};

group! {
    /// Read-only inspection of the framework UI's current layout and state
    /// (developer builds only).
    "framework_ui": FrameworkUiRequest, FrameworkUiAnswer;

    /// Returns the framework UI's current viewport, corner bar, active modal,
    /// notice state, and laid-out interactive controls in physical pixels.
    remote_anywhere State "" {} -> UiState, "viewport width/height/scale, corner_context, active_modal, settings_page, language, notice_visible, notice_title, corner_items, active window pixel bounds, and laid-out interactive controls with pixel rectangles";
}

/// Physical pixel rectangle on the game's client viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct PixelRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// One laid-out interactive control in the framework UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct Control {
    /// Widget or item identifier (e.g. `settings`, `side:0`, `save`, `return_without_restart`, `language:1`).
    pub id: String,
    /// Control kind (`corner`, `side`, `close`, `button`, `toggle`, `choice`, `dropdown`, `dropdown_option`, `slider`, `link`).
    pub kind: String,
    /// Current rendered label or text.
    pub label: String,
    /// Whether the control currently accepts input.
    pub enabled: bool,
    /// Selection or on/off state when applicable (`Toggle`, `Side`, `Choice`, `dropdown_option`).
    pub selected: Option<bool>,
    /// Whether the control's center lies inside the visible body/window viewport.
    pub in_viewport: bool,
    /// Hit rectangle in physical client pixels (`gui * scale`).
    pub rect: PixelRect,
}

/// Snapshot of the framework UI's live state and layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct UiState {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    /// `"none"`, `"main_menu"`, or `"in_game_menu"`.
    pub corner_context: String,
    /// `"none"`, `"settings"`, `"mods"`, `"update_notes"`, `"peer_loader_prompt"`,
    /// `"switch_loader_confirm"`, `"restart_prompt"`, or `"discard_prompt"`.
    pub active_modal: String,
    /// Active settings page key when `active_modal == "settings"`.
    pub settings_page: Option<String>,
    /// Current display language id (e.g. `"english"`, `"simp_chinese"`).
    pub language: String,
    pub notice_visible: bool,
    pub notice_title: Option<String>,
    pub corner_items: Vec<Control>,
    /// Bounds of the active modal window (or visible notice window when no modal is open).
    pub window: Option<PixelRect>,
    /// Interactive controls inside the active modal (or notice window).
    pub controls: Vec<Control>,
}
