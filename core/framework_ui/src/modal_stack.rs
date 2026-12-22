//! Single ordered stack of open framework UI modal windows (`ModalStack`).
//!
//! Drawing, input dispatch, tooltip hit-testing, viewport clamping, context
//! eviction, and developer debug inspection all read from this one stack so
//! topmost modal precedence can never drift across code paths.
use crate::fonts_page::FontSystem;
use crate::settings_session::SettingsSession;
use crate::widgets::{Measure, Window};
use eu4_harmony_folders::peer_loaders::PeerLoader;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModalKind {
    Settings,
    Mods,
    UpdateNotes,
    RestartPrompt,
    DiscardPrompt,
    PeerLoaderPrompt,
    SwitchLoaderConfirm,
}

impl ModalKind {
    #[cfg(feature = "dev")]
    pub(crate) fn debug_name(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Mods => "mods",
            Self::UpdateNotes => "update_notes",
            Self::RestartPrompt => "restart_prompt",
            Self::DiscardPrompt => "discard_prompt",
            Self::PeerLoaderPrompt => "peer_loader_prompt",
            Self::SwitchLoaderConfirm => "switch_loader_confirm",
        }
    }

    /// Whether tooltips on this modal should resolve in the open settings
    /// session's preview language when one is active.
    pub(crate) fn uses_settings_preview_language(self) -> bool {
        matches!(self, Self::Settings | Self::DiscardPrompt | Self::UpdateNotes | Self::SwitchLoaderConfirm)
    }
}

pub(crate) enum Modal<F: FontSystem> {
    Settings(Box<SettingsSession<F>>),
    Mods { window: Window, in_game: bool },
    UpdateNotes { window: Window, in_game: bool },
    RestartPrompt(Window),
    DiscardPrompt(Window),
    PeerLoaderPrompt { window: Window, peers: Vec<PeerLoader>, selected: usize },
    SwitchLoaderConfirm { window: Window, peer: PeerLoader, from_prompt: bool },
}

impl<F: FontSystem> Modal<F> {
    pub(crate) fn kind(&self) -> ModalKind {
        match self {
            Self::Settings(_) => ModalKind::Settings,
            Self::Mods { .. } => ModalKind::Mods,
            Self::UpdateNotes { .. } => ModalKind::UpdateNotes,
            Self::RestartPrompt(_) => ModalKind::RestartPrompt,
            Self::DiscardPrompt(_) => ModalKind::DiscardPrompt,
            Self::PeerLoaderPrompt { .. } => ModalKind::PeerLoaderPrompt,
            Self::SwitchLoaderConfirm { .. } => ModalKind::SwitchLoaderConfirm,
        }
    }

    pub(crate) fn window(&self) -> &Window {
        match self {
            Self::Settings(s) => s.window(),
            Self::Mods { window, .. }
            | Self::UpdateNotes { window, .. }
            | Self::RestartPrompt(window)
            | Self::DiscardPrompt(window)
            | Self::PeerLoaderPrompt { window, .. }
            | Self::SwitchLoaderConfirm { window, .. } => window,
        }
    }

    pub(crate) fn window_mut(&mut self) -> &mut Window {
        match self {
            Self::Settings(s) => s.window_mut(),
            Self::Mods { window, .. }
            | Self::UpdateNotes { window, .. }
            | Self::RestartPrompt(window)
            | Self::DiscardPrompt(window)
            | Self::PeerLoaderPrompt { window, .. }
            | Self::SwitchLoaderConfirm { window, .. } => window,
        }
    }

    fn expired(&self, in_game_menu: bool, left_main_menu: bool) -> bool {
        match self {
            Self::Settings(s) => (s.in_game() && !in_game_menu) || (!s.in_game() && left_main_menu),
            Self::Mods { in_game, .. } | Self::UpdateNotes { in_game, .. } => (*in_game && !in_game_menu) || (!*in_game && left_main_menu),
            Self::RestartPrompt(_) | Self::PeerLoaderPrompt { .. } | Self::SwitchLoaderConfirm { .. } => left_main_menu,
            // DiscardPrompt follows Settings' lifetime and is evicted right after
            // whenever Settings is no longer in the stack.
            Self::DiscardPrompt(_) => false,
        }
    }
}

/// Ordered modal stack where the last entry is always the topmost modal.
pub(crate) struct ModalStack<F: FontSystem> {
    stack: Vec<Modal<F>>,
}

impl<F: FontSystem> Default for ModalStack<F> {
    fn default() -> Self {
        Self { stack: Vec::new() }
    }
}

impl<F: FontSystem> ModalStack<F> {
    pub(crate) fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub(crate) fn top_kind(&self) -> Option<ModalKind> {
        self.stack.last().map(Modal::kind)
    }

    pub(crate) fn top_window(&self) -> Option<&Window> {
        self.stack.last().map(Modal::window)
    }

    pub(crate) fn top_window_mut(&mut self) -> Option<&mut Window> {
        self.stack.last_mut().map(Modal::window_mut)
    }

    /// Pushes `modal` on top of the stack, replacing any existing entry of the
    /// same kind so each modal kind appears at most once.
    pub(crate) fn push(&mut self, modal: Modal<F>) {
        let kind = modal.kind();
        self.stack.retain(|m| m.kind() != kind);
        self.stack.push(modal);
    }

    pub(crate) fn remove(&mut self, kind: ModalKind) {
        self.stack.retain(|m| m.kind() != kind);
    }

    /// Closes Settings and any pending discard or settings-launched switch
    /// confirmation attached to it.
    pub(crate) fn close_settings(&mut self) {
        self.stack.retain(|m| !matches!(m, Modal::Settings(_) | Modal::DiscardPrompt(_) | Modal::SwitchLoaderConfirm { from_prompt: false, .. }));
    }

    pub(crate) fn peer_loader_prompt_mut(&mut self) -> Option<(&mut Vec<PeerLoader>, &mut usize)> {
        self.stack.iter_mut().find_map(|m| match m {
            Modal::PeerLoaderPrompt { peers, selected, .. } => Some((peers, selected)),
            _ => None,
        })
    }

    pub(crate) fn switch_loader_confirm(&self) -> Option<(&PeerLoader, bool)> {
        self.stack.iter().find_map(|m| match m {
            Modal::SwitchLoaderConfirm { peer, from_prompt, .. } => Some((peer, *from_prompt)),
            _ => None,
        })
    }

    pub(crate) fn settings(&self) -> Option<&SettingsSession<F>> {
        self.stack.iter().find_map(|m| match m {
            Modal::Settings(s) => Some(s.as_ref()),
            _ => None,
        })
    }

    pub(crate) fn settings_mut(&mut self) -> Option<&mut SettingsSession<F>> {
        self.stack.iter_mut().find_map(|m| match m {
            Modal::Settings(s) => Some(s.as_mut()),
            _ => None,
        })
    }

    pub(crate) fn mods_window_mut(&mut self) -> Option<&mut Window> {
        self.stack.iter_mut().find_map(|m| match m {
            Modal::Mods { window, .. } => Some(window),
            _ => None,
        })
    }

    pub(crate) fn set_screen(&mut self, width: f32, height: f32) {
        for modal in &mut self.stack {
            modal.window_mut().set_screen(width, height);
        }
    }

    pub(crate) fn clamp_to_screen(&mut self, measure: &dyn Measure) {
        for modal in &mut self.stack {
            modal.window_mut().clamp_to_screen(measure);
        }
    }

    pub(crate) fn cancel_interactions(&mut self) {
        for modal in &mut self.stack {
            modal.window_mut().cancel_interaction();
        }
    }

    /// Evicts modals whose menu context ended (main menu closed or in-game
    /// pause menu closed), and drops any orphaned discard confirmation.
    pub(crate) fn evict_for_context(&mut self, in_game_menu: bool, left_main_menu: bool) {
        self.stack.retain(|m| !m.expired(in_game_menu, left_main_menu));
        if self.settings().is_none() {
            self.remove(ModalKind::DiscardPrompt);
        }
    }

    #[cfg(test)]
    pub(crate) fn find(&self, kind: ModalKind) -> Option<&Modal<F>> {
        self.stack.iter().find(|m| m.kind() == kind)
    }
}
