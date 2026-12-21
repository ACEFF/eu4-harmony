//! A shorter startup and load, the game's data the same (docs/game/program/loading.md,
//! docs/game/program/loading.md). Each part is a speed-up of its own
//! (`crate::speed`).
//!
//! - `music`: what the game reads each music file whole for at startup, its
//!   channels, rate and length, kept from one start to the next.
//! - `lookups`: whether a file is in a folder of the game's or of the
//!   workshop's, answered from the folder's listing instead of asking
//!   Windows each time.
//! - `children`: dated history node lists (`0x7e7cd0`) maintained with an O(1)
//!   membership set and O(log K) date-ordered predecessor index.
//! - `province_shapes`: province pixel shape updates (`0xa402a0`) retain the
//!   last-span cache on existing-point hits so world resets stay O(1).
//! - `country_distances`: country distance rebuilds (`0x2d0b30`) precompute
//!   capital separation once per province, detect adjacency in O(|T|*deg), and
//!   prune planar distances with x-sorted wrapped coordinates.
//! - `flag_atlas`: flag cache validation (`0x10c5ff0`) cached and flag atlas
//!   page textures reused across in-game world resets.
//! - `token_lookup`: text lexer keyword lookups (`0x6e4880`) answered from a
//!   lock-free flat hash table instead of walking the ternary search tree.
//! - `opens`: files opened, looked up and closed by several threads at once,
//!   instead of one at a time under two global locks.
//! - `listed`: every folder of the search path answered from its listing,
//!   which a watch of the folder keeps up to date.
//! - `transfer`: a save chosen in single player added to the file transfer
//!   without the deflated copy that only a multiplayer peer would read.
//! - `save_input`: a local text save buffered once for the in-game load,
//!   using the game's memory stream while its original file stays open.
//! - `distance_scratch`: country distance rebuilds omit target lists when
//!   there are no source provinces, and otherwise reuse their allocation.
//! - `parameters`: a parameterized scripted trigger's or effect's use given
//!   its arguments in one pass, instead of the whole text made again for
//!   each parameter.
//! - `localisation`: localisation loaded once at startup instead of twice,
//!   its replacement provenance lookups indexed, and its duplicate check
//!   answered without discarded formatting when `text.log` is off.
//! - `trigger_profile`: the triggers' optimization profile matched through a
//!   compact interned index instead of allocating a temporary hash table at
//!   every tree node.
//! - `loading_screen`: redundant loading-screen redraws (`0x11bb4f0`) throttled
//!   so rapid progress updates do not stall on repeated DWM/vsync presents.
//! - `dlc_verify`: when `dlc_signature` misses, skips archive MD5 scans for
//!   DLCs that fail the store ownership check and hashes owned archives live in
//!   parallel across worker threads.
//! - `if_else_chain`: caches the tail and `else`-terminator of `if / else_if`
//!   effect chains (`0xdd6bd0`) so long chains append in O(1) instead of O(N^2).
//! - `font_parse`: parses each `.fnt` file once with a direct byte scanner and
//!   reuses parsed glyphs and kernings across fonts sharing the same `.fnt`.
//! - `loc_lookup`: answers localisation lookups (`0x16fb030` / `0x14b34a0`)
//!   through a lock-free flat hash index and skips 64 KiB stack probing on
//!   plain or missing keys.
//! - `picture_check_wait`: parks the startup modifier-picture checker
//!   (`0x8d80d0`) on a condvar while its queue is empty instead of busy-spinning.
//! - `zip_extract`: ZIP entry extraction (`0x153bce0`) uses `zip::inflate`,
//!   parallel slice-by-8 CRC32 and pre-reserved destination streams.
//! - `diplomacy_slots`: defers per-relation diplomatic slot recalculation
//!   (`0x4e0cb0` -> `0x93e630`) during `0x14e4240` save parsing and flushes once
//!   per touched country.
//! - `neighbor_paths`: speeds up `CalculateNeighborPaths` (`0xa41570`) with a
//!   row-major river scan, O(1) target lookup and exact edge-result cache.
//! - `fast_lexer`: single-pass ASCII text lexer for contiguous `CMemoryStream`
//!   save/script streams (`0x170e700`), paired with inline `token_lookup`.
//!
//! `folder` is shared by `lookups` and `listed`: a folder's listing and the
//! names Windows reads as they are written, written once.
use std::path::Path;
use std::sync::OnceLock;

pub(crate) mod children;
pub(crate) mod country_distances;
pub(crate) mod diplomacy_slots;
pub(crate) mod discovery_spread;
pub(crate) mod distance_scratch;
pub(crate) mod dlc_verify;
pub(crate) mod fast_lexer;
pub(crate) mod flag_atlas;
mod folder;
pub(crate) mod font_parse;
pub(crate) mod if_else_chain;
pub(crate) mod listed;
pub(crate) mod loading_screen;
pub(crate) mod loc_lookup;
pub(crate) mod localisation;
pub(crate) mod lookups;
pub(crate) mod music;
pub(crate) mod naval_supply;
pub(crate) mod neighbor_paths;
pub(crate) mod opens;
pub(crate) mod parameters;
pub(crate) mod picture_check_wait;
pub(crate) mod province_modifiers;
pub(crate) mod province_shapes;
pub(crate) mod save_input;
pub(crate) mod save_list;
pub(crate) mod save_parse;
pub(crate) mod save_switch_reset;
pub(crate) mod stack_walks;
pub(crate) mod token_lookup;
pub(crate) mod transfer;
pub(crate) mod trigger_profile;
pub(crate) mod ui_textures;
pub(crate) mod zip_extract;

/// Shared reusable worker pool for parallel loading/recalculation speed-ups
/// (`country_distances`, `naval_supply`, `province_modifiers`, `zip_extract`).
/// Lazily initialized on first batch use.
pub(crate) fn pool() -> &'static crate::pool::WorkerPool {
    static POOL: OnceLock<crate::pool::WorkerPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().map(usize::from).unwrap_or(4);
        let wanted = cores.saturating_sub(1).clamp(1, 7);
        crate::pool::WorkerPool::new("eu4-harmony loading", "loading pool", wanted, || {})
    })
}

/// Whether `zip-extract` is active in the current run (its method 0/8 fast
/// path never touches `zip_reader + 0x50` / `[app + 0x338]`).
pub(crate) fn zip_extract_active() -> bool {
    !eu4_harmony_core_native::speed_up::game_path(&zip_extract::SPEED_UP)
}

/// Where the game and the player's files are, once known; before the game
/// reads its music.
pub fn set_folders(game_dir: &Path, user_dir: &Path) {
    music::set_folder(user_dir);
    lookups::set_roots(game_dir, user_dir);
    save_list::set_user_dir(user_dir);
}
