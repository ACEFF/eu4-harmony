//! Coexisting `version.dll` peer-loader prompt state and modal builders
//! (`<user_dir>/eu4-harmony/peer_loaders.txt`).
//!
//! Keeps peer-loader discovery, dismissed-ID persistence, and prompt/confirm
//! modal layout self-contained and loader-agnostic: any `version.dll.<id>`
//! backup whose Windows `ProductName` matches `<id>` is surfaced by its own
//! `ProductName` without hardcoding external loader names.
use crate::mods_window;
use crate::widgets::{ButtonStyle, RowButton, Widget, Window};
use eu4_harmony_folders::peer_loaders::{self, PeerLoader};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub(crate) const PROMPT_WIDTH: f32 = 500.0;
pub(crate) const CONFIRM_WIDTH: f32 = 480.0;

/// Widget IDs on the one-time main-menu peer-loader prompt.
pub(crate) const PROMPT_SELECT: &str = "peer_loader_prompt_select";
pub(crate) const PROMPT_STAY: &str = "peer_loader_prompt_stay";
pub(crate) const PROMPT_SWITCH: &str = "peer_loader_prompt_switch";

/// Widget IDs on the switch confirmation window.
pub(crate) const CONFIRM_CANCEL: &str = "peer_loader_confirm_cancel";
pub(crate) const CONFIRM_SWITCH: &str = "peer_loader_confirm_switch";

/// Discovered peer loaders queued for the one-time main-menu prompt, along
/// with the default selected index (preferring the first unseen loader).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPrompt {
    pub peers: Vec<PeerLoader>,
    pub selected: usize,
}

/// Persisted dismissed peer-loader IDs stored in
/// `<user_dir>/eu4-harmony/peer_loaders.txt`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DismissedState {
    pub dismissed: BTreeSet<String>,
}

impl DismissedState {
    pub fn parse(text: &str) -> Self {
        let mut dismissed = BTreeSet::new();
        for (key, value) in eu4_harmony_manifest::line_entries(text) {
            if key == "dismissed" {
                if let Some(id) = peer_loaders::peer_id(value) {
                    dismissed.insert(id);
                }
            }
        }
        Self { dismissed }
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        for id in &self.dismissed {
            out.push_str(&format!("dismissed=\"{id}\"\n"));
        }
        out
    }

    /// Index of the first currently discovered peer loader not yet dismissed.
    pub fn first_unseen_index(&self, peers: &[PeerLoader]) -> Option<usize> {
        peers.iter().position(|peer| !self.dismissed.contains(&peer.id))
    }

    /// Whether any currently discovered peer loader has not yet been dismissed.
    pub fn has_unseen(&self, peers: &[PeerLoader]) -> bool {
        self.first_unseen_index(peers).is_some()
    }
}

struct Store {
    game_dir: PathBuf,
    state_path: PathBuf,
    state: DismissedState,
    pending_prompt: bool,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

fn store() -> Option<std::sync::MutexGuard<'static, Store>> {
    STORE.get().map(|s| s.lock().unwrap_or_else(|e| e.into_inner()))
}

fn state_path(user_dir: &Path) -> PathBuf {
    user_dir.join("eu4-harmony").join("peer_loaders.txt")
}

fn read_state(path: &Path) -> DismissedState {
    match std::fs::read_to_string(path) {
        Ok(text) => DismissedState::parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DismissedState::default(),
        Err(e) => {
            log!("peer loaders: cannot read {}: {e}", path.display());
            DismissedState::default()
        }
    }
}

fn write_state(path: &Path, state: &DismissedState) -> eu4_harmony_core_base::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let new = path.with_extension("txt.new");
    let written = std::fs::write(&new, state.render()).map_err(|e| format!("{}: {e}", new.display()));
    let replaced = written.and_then(|()| std::fs::rename(&new, path).map_err(|e| format!("{}: {e}", path.display())));
    if replaced.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    replaced
}

/// Initializes peer-loader discovery and one-time prompt tracking at startup.
/// Never writes any file when no peer loader backup is present, and never
/// queues a prompt during unattended runs.
pub fn load(game_dir: &Path, user_dir: &Path) {
    let path = state_path(user_dir);
    let state = read_state(&path);
    let peers = peer_loaders::discover(game_dir);
    let pending_prompt = !eu4_harmony_core_base::unattended() && state.has_unseen(&peers);
    if !peers.is_empty() {
        let names: Vec<&str> = peers.iter().map(|p| p.product_name.as_str()).collect();
        log!("peer loaders: found {} backup(s) ({})", peers.len(), names.join(", "));
    }
    if let Some(mut s) = store() {
        s.game_dir = game_dir.to_path_buf();
        s.state_path = path;
        s.state = state;
        s.pending_prompt = pending_prompt;
    } else {
        let _ = STORE.set(Mutex::new(Store { game_dir: game_dir.to_path_buf(), state_path: path, state, pending_prompt }));
    }
}

/// Discovers currently backed-up peer loaders in the game folder when
/// `<game_dir>\version.dll` is still Harmony.
pub fn discovered() -> Vec<PeerLoader> {
    let game_dir = {
        let Some(s) = store() else { return Vec::new() };
        s.game_dir.clone()
    };
    if !peer_loaders::is_harmony_proxy_file(&game_dir.join("version.dll")) {
        return Vec::new();
    }
    peer_loaders::discover(&game_dir)
}

/// Clears any pending one-time main-menu prompt without writing `peer_loaders.txt`
/// (used after a Settings-initiated switch succeeds).
pub fn clear_pending_prompt() {
    if let Some(mut s) = store() {
        s.pending_prompt = false;
    }
}

/// Takes the one-time main-menu peer-loader prompt if any unseen peer loader is
/// still present on disk and `<game_dir>\version.dll` is still Harmony.
/// Returns `None` once consumed or if all backups were removed before the main
/// menu appeared.
pub fn take_pending_prompt() -> Option<PendingPrompt> {
    let (game_dir, state) = {
        let mut s = store()?;
        if !s.pending_prompt {
            return None;
        }
        s.pending_prompt = false;
        (s.game_dir.clone(), s.state.clone())
    };
    if !peer_loaders::is_harmony_proxy_file(&game_dir.join("version.dll")) {
        return None;
    }
    let peers = peer_loaders::discover(&game_dir);
    let selected = state.first_unseen_index(&peers)?;
    Some(PendingPrompt { peers, selected })
}

/// Records `ids` as dismissed so the one-time main-menu prompt does not repeat
/// for those loaders on subsequent launches (while still prompting if a new,
/// previously unseen peer loader appears later).
pub fn dismiss(ids: &[String]) -> eu4_harmony_core_base::Result<()> {
    let Some(mut s) = store() else { return Ok(()) };
    s.pending_prompt = false;
    for id in ids {
        if let Some(clean) = peer_loaders::peer_id(id) {
            s.state.dismissed.insert(clean);
        }
    }
    write_state(&s.state_path, &s.state)
}

/// Builds the one-time main-menu prompt shown when one or more unseen peer
/// loader backups exist beside `eu4.exe`.
pub(crate) fn prompt_window(peers: &[PeerLoader], selected: usize, words_with: mods_window::Words) -> Window {
    let options: Vec<String> = peers.iter().map(|p| p.product_name.clone()).collect();
    let selected = selected.min(options.len().saturating_sub(1));
    let body = vec![
        Widget::Label(words_with("EU4HARMONY_PEER_LOADER_PROMPT_BODY", &[])),
        Widget::Gap,
        Widget::Labeled {
            label: words_with("EU4HARMONY_PEER_LOADER_SELECT", &[]),
            status: None,
            control: Box::new(Widget::Dropdown { id: PROMPT_SELECT, options, selected }),
        },
    ];
    let footer = vec![Widget::ButtonRow(vec![
        RowButton { id: PROMPT_STAY, label: words_with("EU4HARMONY_PEER_LOADER_STAY", &[]), style: ButtonStyle::Normal, enabled: true, align_right: true },
        RowButton {
            id: PROMPT_SWITCH,
            label: words_with("EU4HARMONY_PEER_LOADER_SWITCH", &[]),
            style: ButtonStyle::Primary,
            enabled: !peers.is_empty(),
            align_right: true,
        },
    ])];
    Window::new(words_with("EU4HARMONY_PEER_LOADER_PROMPT_TITLE", &[]), body, PROMPT_WIDTH).with_footer(footer)
}

/// Builds the confirmation window shown before swapping `version.dll` to `peer`
/// and restarting `eu4.exe`, warning about Harmony mod save data.
pub(crate) fn confirm_window(peer: &PeerLoader, error: Option<&str>, words_with: mods_window::Words) -> Window {
    let mut body = vec![Widget::Label(words_with("EU4HARMONY_PEER_LOADER_CONFIRM_BODY", &[("LOADER", &peer.product_name)]))];
    if let Some(err) = error {
        body.push(Widget::Gap);
        body.push(Widget::Label(words_with("EU4HARMONY_PEER_LOADER_SWITCH_FAILED", &[("ERROR", err)])));
    }
    let footer = vec![Widget::ButtonRow(vec![
        RowButton {
            id: CONFIRM_CANCEL,
            label: words_with("EU4HARMONY_PEER_LOADER_CONFIRM_CANCEL", &[]),
            style: ButtonStyle::Normal,
            enabled: true,
            align_right: true,
        },
        RowButton {
            id: CONFIRM_SWITCH,
            label: words_with("EU4HARMONY_PEER_LOADER_CONFIRM_ACTION", &[("LOADER", &peer.product_name)]),
            style: ButtonStyle::Danger,
            enabled: true,
            align_right: true,
        },
    ])];
    Window::new(words_with("EU4HARMONY_PEER_LOADER_CONFIRM_TITLE", &[]), body, CONFIRM_WIDTH).with_footer(footer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(name: &str) -> PeerLoader {
        let id = peer_loaders::peer_id(name).unwrap();
        let file_name = peer_loaders::backup_filename(name).unwrap();
        PeerLoader { product_name: name.into(), id, file_name: file_name.clone(), path: PathBuf::from(file_name) }
    }

    #[test]
    fn dismissed_state_round_trips_and_detects_new_unseen_loaders() {
        let mut state = DismissedState::default();
        let alpha = peer("Alpha");
        let beta = peer("Beta");
        assert!(state.has_unseen(std::slice::from_ref(&alpha)));

        state.dismissed.insert("alpha".into());
        let rendered = state.render();
        let parsed = DismissedState::parse(&rendered);
        assert_eq!(parsed, state);
        assert!(!parsed.has_unseen(std::slice::from_ref(&alpha)));
        // Adding a second previously unseen loader triggers the prompt again and
        // selects the newly added loader rather than the already-dismissed one.
        let both = [alpha, beta];
        assert!(parsed.has_unseen(&both));
        assert_eq!(parsed.first_unseen_index(&both), Some(1));
    }

    #[test]
    fn dismissed_state_ignores_invalid_or_reserved_entries() {
        let parsed = DismissedState::parse("dismissed=\"harmony\"\ndismissed=\"../bad\"\ndismissed=\"Alpha\"\nother=\"x\"\n");
        assert_eq!(parsed.dismissed, BTreeSet::from(["alpha".to_string()]));
    }
}
