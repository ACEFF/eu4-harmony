//! The deferred calls : what the main
//! thread asks of the interface and the graphics and waits for nothing of,
//! kept and done by it as the next frame is prepared ([`done`]), while it
//! holds the lock and the frame's update has finished: a text floating on the
//! map, a message dispatched to the interface (its popup, message-list icon,
//! map text, and message-log row), an event window shown to the player, the
//! interface's daily and monthly refreshes, the map told of a province's new
//! owner, the map's province and sea names rebuilt, the minimap drawn again,
//! a mesh object let go; and, from the day's and the commands' code, the map
//! mode set, a port's model, and a province's flag model. Until then the
//! drawing thread draws on, as
//! nothing changed. Done anywhere else, each would be a crossing, which holds
//! the frame prepared back to the next update: from the commands' step before
//! a day, through the whole day.
use super::{drawing_on, on_sim_work, APP_IDLER};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    campaign::{
        functions::{SCOPE_COPY, SCOPE_DESTROY, SHOW_EVENT},
        globals::WORLD,
    },
    Application, Camera, GraphicalMap, InGameIdler, World,
};
use eu4_harmony_core_native::points::{Function, Point};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Mutex,
};

/// Live native object pointers read once at replay start to drop deferred calls
/// targeting a superseded idler, interface, or graphical map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LiveTargets {
    idler: usize,
    interface: usize,
    map: usize,
}

/// Internal seam isolating native game calls and memory reads underneath
/// [`DeferredLog`].
trait ReplayTarget {
    fn live_targets(&self) -> LiveTargets;
    fn replay(&mut self, call: Deferred);
    fn free_mesh(&mut self, mesh: usize, free: u32);
}

/// Unified queue, mesh-free buffer, and reentry guard for main-thread calls
/// deferred to frame preparation or quiesce teardown.
struct DeferredLog {
    items: Mutex<Vec<Deferred>>,
    meshes: Mutex<Vec<(usize, u32)>>,
    count: AtomicU64,
    doing: AtomicBool,
}

struct DoingGuard<'a>(&'a DeferredLog);

impl Drop for DoingGuard<'_> {
    fn drop(&mut self) {
        self.0.doing.store(false, Ordering::Release);
    }
}

/// Deferral rule for a hookable call while the simulation thread is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeferPolicy {
    /// Defer during the day; while replaying `done()`, run inline.
    DeferOnly,
    /// Defer when the caller matches the expected day-side call site;
    /// otherwise record a crossing during the day. While replaying `done()`,
    /// run inline.
    DeferOrCross { caller_matches: bool },
}

/// Decision for a hookable call that may be deferred until frame preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeferredAction {
    Defer,
    RunNow,
    RunWithCrossing,
}

impl DeferredLog {
    const fn new() -> Self {
        Self { items: Mutex::new(Vec::new()), meshes: Mutex::new(Vec::new()), count: AtomicU64::new(0), doing: AtomicBool::new(false) }
    }

    fn is_doing(&self) -> bool {
        self.doing.load(Ordering::Acquire)
    }

    fn decide(&self, on_sim: bool, policy: DeferPolicy) -> DeferredAction {
        if !on_sim || self.is_doing() {
            return DeferredAction::RunNow;
        }
        match policy {
            DeferPolicy::DeferOnly | DeferPolicy::DeferOrCross { caller_matches: true } => DeferredAction::Defer,
            DeferPolicy::DeferOrCross { caller_matches: false } => DeferredAction::RunWithCrossing,
        }
    }

    /// Whether a mesh deletion (`0x153e560`) must be held back until after the
    /// next in-game marker update (`0x10a6d00`): true on simulation threads and
    /// reentrantly while [`Self::replay`] runs before `0x10a6d00`.
    fn should_defer_mesh(&self, free: u32, on_sim: bool, drawing_active: bool) -> bool {
        free & 1 != 0 && (on_sim || (drawing_active && self.is_doing()))
    }

    fn push(&self, item: Deferred) {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).push(item);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    fn push_if_absent(&self, item: Deferred, mut same: impl FnMut(&Deferred) -> bool) {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        if !items.iter().any(&mut same) {
            items.push(item);
            self.count.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn push_mesh_free(&self, mesh: usize, free: u32) {
        self.meshes.lock().unwrap_or_else(|e| e.into_inner()).push((mesh, free));
    }

    fn has_open_events(&self) -> bool {
        self.items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|d| matches!(d, Deferred::ShowEvent { opens_window: true, pending_id, .. } if *pending_id != 0))
    }

    fn take_items(&self) -> Option<(Vec<Deferred>, DoingGuard<'_>)> {
        let taken = std::mem::take(&mut *self.items.lock().unwrap_or_else(|e| e.into_inner()));
        if taken.is_empty() {
            return None;
        }
        self.doing.store(true, Ordering::Release);
        Some((taken, DoingGuard(self)))
    }

    /// Replays all queued calls targeting live game objects, skipping stale
    /// targets and superseded `FlagModel` entries. Keeps any mesh deletions
    /// queued (including those triggered reentrantly during replay) until
    /// [`Self::release_meshes`] runs after `0x10a6d00`.
    fn replay(&self, target: &mut impl ReplayTarget) {
        let Some((deferred, _doing)) = self.take_items() else {
            return;
        };
        let last_flag_models = last_flag_model_indices(&deferred);
        let live = target.live_targets();
        for (idx, d) in deferred.into_iter().enumerate() {
            if is_live_for_replay(&d, idx, &last_flag_models, live) {
                target.replay(d);
            }
        }
    }

    /// Releases every deferred mesh object queued since the previous release.
    fn release_meshes(&self, target: &mut impl ReplayTarget) {
        let freed = {
            let mut queue = self.meshes.lock().unwrap_or_else(|e| e.into_inner());
            if queue.is_empty() {
                return;
            }
            std::mem::take(&mut *queue)
        };
        for (mesh, free) in freed {
            target.free_mesh(mesh, free);
        }
    }

    /// Replays queued calls and releases all queued meshes together (for
    /// quiesce transitions where no subsequent `0x10a6d00` frame draw follows).
    fn drain_and_release_meshes(&self, target: &mut impl ReplayTarget) {
        self.replay(target);
        self.release_meshes(target);
    }

    /// Discards queued calls (dropping owned native buffers cleanly without
    /// replaying into tearing-down game objects) and releases queued meshes.
    fn discard_and_release_meshes(&self, target: &mut impl ReplayTarget) {
        if let Some((taken, doing)) = self.take_items() {
            // Drop owned buffers before clearing `doing`, matching `replay`.
            drop(taken);
            drop(doing);
        }
        self.release_meshes(target);
    }

    fn logged(&self) -> u64 {
        self.count.swap(0, Ordering::Relaxed)
    }
}

fn is_live_for_replay(d: &Deferred, idx: usize, last_flag_models: &HashMap<(usize, usize), usize>, live: LiveTargets) -> bool {
    match *d {
        Deferred::MapText { idler, .. } | Deferred::Minimap { idler, .. } | Deferred::MapMode { idler, .. } => idler == live.idler,
        Deferred::OwnerTold { map, .. } | Deferred::PortModel { map, .. } => map == live.map,
        Deferred::ProvinceNames { map } => map != 0 && map == live.map,
        Deferred::DailyRefresh { interface }
        | Deferred::MonthlyRefresh { interface }
        | Deferred::SavePostUi { interface }
        | Deferred::MessageDispatch { interface, .. } => interface == live.interface,
        Deferred::FlagModel { entry, map, .. } => map == live.map && last_flag_models.get(&(entry, map)) == Some(&idx),
        Deferred::SaveErrorPopup { .. } => live.interface != 0,
        Deferred::ShowEvent { idler, .. } => idler == live.idler && idler == live.interface,
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::replace(
            MESH_LET_GO,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18",
            "a mesh object's destructor",
            mesh_let_go as MeshLetGo,
            &ORIGINAL_MESH_LET_GO,
        ),
        Point::replace(MAP_TEXT, "48 89 5c 24 10 4c 89 4c 24 20", "a text floating on the map", map_text as MapText, &ORIGINAL_MAP_TEXT),
        // mov rcx, rsi; call string destructor: the text's type destroyed.
        Point::keep(0x6e9f68, "48 8b ce e8 f0 b6 9a ff 90 48 8b 8d a8 00 00 00", "a floating text's strings destroyed"),
        Point::replace(DAILY_REFRESH, "4c 8b dc 49 89 5b 18 55 56 57", "the interface's daily refresh", daily_refresh as DailyRefresh, &ORIGINAL_DAILY_REFRESH),
        Point::replace(
            MONTHLY_REFRESH,
            "40 55 53 56 57 41 54 41 55 41 56 41 57",
            "the interface's monthly refresh",
            monthly_refresh as MonthlyRefresh,
            &ORIGINAL_MONTHLY_REFRESH,
        ),
        Point::replace_hook(MINIMAP, "48 8b c4 48 89 58 10", "the minimap drawn again", &MINIMAP_HOOK),
        Point::replace_hook(MAP_MODE_SET, "48 89 5c 24 08 48 89 6c 24 10", "the map mode set", &MAP_MODE_HOOK),
        Point::replace_hook(PORT_MODEL, "48 8b c4 4c 89 40 18", "a port's model", &PORT_MODEL_HOOK),
        Point::replace_hook(FLAG_MODEL, "48 89 5c 24 10 4c 89 4c 24 20 55 56 57 41 56 41 57", "a province's flag model", &FLAG_MODEL_HOOK),
        // call MAP_MODE_SET; call PORT_MODEL; call FLAG_MODEL: the deferred
        // callers, known by where they return to.
        Point::keep(MAP_MODE_FROM_CAPITAL - 5, "e8 5c 7e e0 ff", "a moved capital's map mode set"),
        Point::keep(PORT_MODEL_FROM_TRADE - 5, "e8 9a eb ea 00", "a center of trade's port model"),
        Point::keep(PORT_MODEL_FROM_MARKERS_A - 5, "e8 49 1e 00 00", "a port's model in the markers update, first"),
        Point::keep(PORT_MODEL_FROM_MARKERS_B - 5, "e8 13 1e 00 00", "a port's model in the markers update, second"),
        Point::keep(PORT_MODEL_FROM_MARKERS_C - 5, "e8 03 1d 00 00", "a port's model in the markers update, third"),
        Point::keep(FLAG_MODEL_FROM_REFORM - 5, "e8 d8 11 b7 00", "a government reform's province flag model"),
        Point::keep(FLAG_MODEL_FROM_MARKERS - 5, "e8 df 0d 00 00", "a province's flag model in the markers update"),
        Point::replace_hook(OWNER_TOLD, "4c 8b c9 83 fa ff", "the map told of a province's new owner", &OWNER_TOLD_HOOK),
        Point::replace_hook(
            PROVINCE_NAMES,
            "40 55 53 56 57 41 54 41 55 41 56 41 57",
            "the map's province and sea names rebuilt",
            &PROVINCE_NAMES_HOOK,
        ),
        // mov rcx, [r13 + 0x1e00]; test rcx, rcx; je; mov rax, [rcx];
        // call [rax + 0x2a8]: the day's call of the interface's daily refresh.
        Point::keep(0x75c5e7, "49 8b 8d 00 1e 00 00 48 85 c9 74 09 48 8b 01 ff 90 a8 02 00 00", "the day's daily refresh of the interface")
            .uses(&[WORLD_INTERFACE, 0x2a8]),
        // mov rcx, [rsi + 0x1e00]; mov rax, [rcx]; call [rax + 0x2b0]: the
        // day's call of the interface's monthly refresh (`0x81e280`).
        Point::keep(0x758c1f, "48 8b 8e 00 1e 00 00 48 8b 01 ff 90 b0 02 00 00", "the day's monthly refresh of the interface").uses(&[WORLD_INTERFACE, 0x2b0]),
        Point::replace(
            SAVE_ERROR_POPUP,
            "48 89 5c 24 08 55 48 8b ec 48 83 ec 60 33 db 48",
            "save error popup window",
            save_error_popup as SaveErrorPopup,
            &ORIGINAL_SAVE_ERROR_POPUP,
        ),
        Point::mid_hook(SAVE_POST_UI, "48 8b 0d 1c 3e d7 01", "post-save dialog hide and camera unlock", &SAVE_POST_UI_HOOK).uses(&[WORLD]),
        Point::keep(SAVE_POST_GOES_ON, "48 8b b9 00 1e 00 00 48 8b 17 48 8b cf ff 92 88 03 00 00 84 c0 74 22", "post-save interface load and in-game check")
            .uses(&[WORLD_INTERFACE, IDLER_IS_IN_GAME_SLOT]),
        Point::keep(
            0x5cc073,
            "48 8b 8f f0 12 00 00 48 83 c1 30 48 8b 11 ff 92 90 00 00 00 48 8b 87 00 12 00 00 c6 80 58 07 00 00 00",
            "post-save dialog hide and camera unlock body",
        )
        .uses(&[
            InGameIdler::MENU,
            SAVE_DIALOG_GUI,
            SAVE_DIALOG_HIDE,
            InGameIdler::CAMERA,
            Camera::LOCKED,
        ]),
        Point::keep(SAVE_POST_SKIP, "48 8d 4d d8 e8 c2 8d ac ff", "post-save cleanup resume"),
        Point::replace(
            MESSAGE_DISPATCH,
            "48 89 5c 24 08 4c 89 44 24 18 48 89 54 24 10",
            "a message dispatched to the interface",
            message_dispatch as MessageDispatch,
            &ORIGINAL_MESSAGE_DISPATCH,
        ),
        Point::keep(
            0x8c07ee,
            "48 8b 1d 83 f6 a7 01 80 bb 66 1e 00 00 07 0f 84 01 0a 00 00 48 39 b3 00 1e 00 00 0f 84 f4 09 00 00 40 38 71 48 0f 84 ea 09 00 00 40 38 b3 e0 74 00 00 0f 84 dd 09 00 00 e8 35 15 00 00 4c 8b f8 48 85 c0 0f 84 cc 09 00 00 4c 8b a3 00 1e 00 00 4c 89 65 c8 40 38 70 12 75 0a 40 38 70 13 0f 84 a0 01 00 00",
            "message dispatch early guards and popup flags",
        )
        .uses(&[
            WORLD,
            WORLD_OBSERVER_STATE,
            WORLD_INTERFACE,
            MESSAGE_HANDLER_ENABLED,
            WORLD_MESSAGES_ACTIVE,
            MESSAGE_SETTINGS_POPUP,
            MESSAGE_SETTINGS_PAUSE,
        ]),
        Point::keep(0x8c09f2, "80 78 14 00 0f 84 97 00 00 00", "message dispatch icon flag").uses(&[MESSAGE_SETTINGS_ICON]),
        Point::keep(0x8c0a93, "41 80 7f 10 00 0f 84 db 02 00 00", "message dispatch map text flag").uses(&[MESSAGE_SETTINGS_MAP]),
        Point::keep(0x8c0d8d, "83 3d 9c ee a7 01 00 0f 84 8a 00 00 00", "message dispatch log file flag").uses(&[MESSAGE_LOG_FILE_ENABLED]),
        Point::keep(0x8c0e24, "41 80 7f 11 00 0f 84 9d 01 00 00", "message dispatch message log flag").uses(&[MESSAGE_SETTINGS_LOG]),
        Point::keep(0x8c1203, "49 8d 4d 60 e8 54 44 7d ff 49 8d 4d 10 e8 fb e4 8e ff", "message dispatch parameter teardown")
            .uses(&[MESSAGE_STRING_OFFSET, MESSAGE_LIST_OFFSET]),
        Point::keep(MESSAGE_SETTINGS_LOOKUP, "48 83 ec 28 48 8b 05 0d e1 a7 01 4c 8b d2", "message settings lookup"),
        Point::keep(MESSAGE_MOVE_CTOR, "45 33 c0 48 8d 05 86 33 a9 01 48 89 01", "message move constructor"),
        Point::keep(MESSAGE_ACTION_CLONE, "48 89 4c 24 08 53 48 83 ec 20 48 8b d9 48 c7 41 38 00 00 00 00", "message action clone"),
        Point::keep(MESSAGE_ACTION_DESTROY, "40 53 48 83 ec 20 48 8b d9 48 8b 49 38 48 85 c9 74 14", "message action destructor"),
        Point::keep(MESSAGE_LIST_DESTROY, "48 89 5c 24 10 56 48 83 ec 20 48 8b 19 48 8b f1", "message parameter list destructor"),
        Point::replace(
            SHOW_EVENT,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 40",
            "an event's window shown to the player",
            show_event as ShowEvent,
            &ORIGINAL_SHOW_EVENT,
        ),
        Point::keep(0x828c20, "48 8b 05 51 72 b1 01 80 b8 e0 74 00 00 00 74 30", "show event world active guard").uses(&[WORLD, WORLD_MESSAGES_ACTIVE]),
        Point::keep(0x10b9eeb, "48 8b 3d 86 5f 28 01 40 38 b7 84 74 00 00 0f 84 fe 00 00 00", "event window open guard")
            .uses(&[WORLD, WORLD_EVENT_WINDOW_OPEN]),
    ]
}

/// Every function RVA guarded by a deferred or crossing-protected hook in this module.
pub(super) fn guarded_rvas() -> &'static [u32] {
    &[
        MAP_TEXT as u32,
        DAILY_REFRESH as u32,
        MONTHLY_REFRESH as u32,
        OWNER_TOLD as u32,
        PROVINCE_NAMES as u32,
        MINIMAP as u32,
        MAP_MODE_SET as u32,
        PORT_MODEL as u32,
        FLAG_MODEL as u32,
        MESH_LET_GO as u32,
        SAVE_ERROR_POPUP as u32,
        MESSAGE_DISPATCH as u32,
        SHOW_EVENT as u32,
    ]
}

/// Sub-function address ranges `[lo, hi)` guarded by mid-function deferred hooks.
pub(super) fn guarded_ranges() -> &'static [(u32, u32)] {
    &[(SAVE_POST_UI as u32, SAVE_POST_SKIP as u32)]
}

/// A text floating on the map (`AnimatedMapText`, eu3idler.cpp): the in-game
/// idler, a province, the text's type and its text, and a number; it makes
/// the text and puts it on the province's list of the map's, which the
/// drawing draws, and answers nothing its callers read. The two strings are
/// passed by value: it destroys them as it returns (`0x6e9f68`).
const MAP_TEXT: usize = 0x6e9860;
type MapText = unsafe extern "C" fn(usize, u32, usize, usize, usize, usize) -> usize;
static ORIGINAL_MAP_TEXT: Function<MapText> = Function::new();
/// The interface's daily refresh, its method `+0x2a8`, which the day calls on
/// the world's interface (`world+0x1e00`) once a day: the windows' values and
/// the minimap. It answers nothing the day reads.
const DAILY_REFRESH: usize = 0x8339f0;
type DailyRefresh = unsafe extern "C" fn(usize) -> usize;
static ORIGINAL_DAILY_REFRESH: Function<DailyRefresh> = Function::new();
/// The interface's monthly refresh, its method `+0x2b0`, called only from
/// `0x758c29` in `0x758430` (return value ignored): flushes unreferenced
/// textures and sounds, marks map colors dirty, sets the autosave flag read on
/// the next frame, posts floating tax text, and updates the UI.
const MONTHLY_REFRESH: usize = 0x81e280;
type MonthlyRefresh = unsafe extern "C" fn(usize) -> usize;
static ORIGINAL_MONTHLY_REFRESH: Function<MonthlyRefresh> = Function::new();
const WORLD_INTERFACE: usize = World::MAP_MANAGER;
/// The graphical map told that a province changed owner (`0xa00598`,
/// `0xa0e734`): its map entry's flag `+0x13f8` gets bit 3 (`|= 8`), or every
/// entry's for -1, which the map's drawing reads. It answers nothing. Its
/// callers keep `r10` and `r11` across the call (`0xa0e748`, `0xa0e755`),
/// which the function does not touch, so it is entered through a stub that
/// keeps every register, and goes on at its third instruction.
const OWNER_TOLD: usize = 0x10af990;
/// The graphical map's province and sea name mesh rebuild (`0x10af270(map)`):
/// walks every province in `world+0x1cd8`, lazily initializes `map+0x4e8`'s
/// shared index buffer and render states via `0xfd7f00`, and rebuilds every
/// discovered province and sea name mesh via `0xfd58b0` (through `0xfd5b70`)
/// and `0xfd7200` (each hitting renderer slot `[0x1fd1280]` = `0x16d4da0`
/// alongside vertex-buffer updates). Returns `void` and writes only `map+0x4e8`
/// (read solely by map rendering). During exploration, unit movement
/// (`0xd54572` in `0xd51520` after sending `"DISCOVER"`), tribal migration
/// (`0x2eb380`, `country.cpp:8076`), `change_province_name` effects
/// (`0x66a620`), and rename commands (`0x2a6440`) invoke it directly from the
/// simulation thread, taking ~20-25 ms under the presentation lock and holding
/// back L1 frames for the rest of the day. Coalescing and deferring it to
/// frame preparation eliminates the crossing and collapses multiple discoveries
/// into one main-thread rebuild.
const PROVINCE_NAMES: usize = 0x10af270;
/// The minimap drawn again (`0x10b6c50`: the minimap and a flag): its texture
/// made from `map/minimap_base.bmp` once and the countries' colors, which
/// the drawing draws. It answers nothing its callers read, and they call it
/// directly, so that it is entered through a passthrough `replace_hook!` that
/// preserves every register. The in-game frame calls it before
/// its commands when the idler's `+0x33b` asks for it (`0x8143b5`–`0x8143eb`),
/// so that it held the frame back through the day that followed; the
/// interface's daily refresh calls it too (`0x833b7d`).
const MINIMAP: usize = eu4_harmony_core_native::objects::map_rva::MINIMAP_REDRAW;
/// The in-game idler's map mode set (`0x821ff0`, its slot `+0xc8`: the idler,
/// the map mode, two flags): the names made again, the colors asked for, the
/// windows that show the map mode told. Nearly a hundred places call it
/// directly, the interface's buttons among them, which read the map mode back;
/// a moved capital calls it from the provinces' code (`0xa1a18f`, which reads
/// nothing after it), in a day or in the commands' step, and only that call
/// is deferred, to the frame's preparation, known by where it returns to.
const MAP_MODE_SET: usize = eu4_harmony_core_native::objects::map_rva::REFRESH.rva();
const MAP_MODE_FROM_CAPITAL: usize = 0xa1a194;
/// A port's model on the map (`0x13238b0`: the province's entry of the
/// graphical map's, the province, the graphical map, a flag), made, moved or
/// let go. The map's markers' update calls it (`0x1321880`); the center of
/// trade's update does (`0x474d11`, which reads nothing after it), in a day
/// or in the commands' step, and only that call is deferred, known by where
/// it returns to.
const PORT_MODEL: usize = 0x13238b0;
const PORT_MODEL_FROM_TRADE: usize = 0x474d16;
/// Calls to `PORT_MODEL` inside the map's markers update (`0x1321880`), which
/// runs on the main thread during the frame update while already holding the
/// presentation lock right before `frame_draws`. They are part of the update
/// itself, not a crossing.
const PORT_MODEL_FROM_MARKERS_A: usize = 0x1321a67;
const PORT_MODEL_FROM_MARKERS_B: usize = 0x1321a9d;
const PORT_MODEL_FROM_MARKERS_C: usize = 0x1321bad;
/// A province's animated 3D flag model on the map (`0x1323560`: the province's
/// entry of the graphical map, the graphical map, owner index, packed 64-bit
/// country tag), destroyed and recreated with `"idle"` animation. Only two
/// call sites exist: the map's markers update (`0x132277c` in `0x1321880`, on
/// the main thread under the presentation lock) and government reform changes
/// (`0x7b2383` in `0x7b1e10`, which loops over every province of the reforming
/// country during the day, reads nothing back from the entry, and sets
/// `map+0x25a0 = 1` afterward). Only the reform call is deferred to frame
/// preparation, known by where it returns to.
const FLAG_MODEL: usize = 0x1323560;
const FLAG_MODEL_FROM_REFORM: usize = 0x7b2388;
/// Call to `FLAG_MODEL` inside the map's markers update (`0x1321880`), running
/// inline on the main thread while already holding the presentation lock
/// immediately before `frame_draws`.
const FLAG_MODEL_FROM_MARKERS: usize = 0x1322781;
/// A mesh object's scalar deleting destructor (`pdxmeshobject.cpp`, the slot
/// 0 of its vtable `0x1d92408`, called through it only): the object and
/// whether to free it (bit 0). It takes the object off its mesh's list of
/// objects (`[+8]+0x140`), lets its parts go (`+0x58`, `+0x90`, `+0xa0`) and
/// frees its 0xf0 bytes; it answers the object. The map's markers keep the
/// objects of the units and the ports they draw on lists of theirs, which the
/// next update takes them off; the drawing reads them there until then. Freed
/// as the frame is prepared instead, the object outlives every frame that
/// draws it (docs/game/interface/frame-lifecycle.md, "Frames late at speed
/// 5").
const MESH_LET_GO: usize = 0x153e560;
type MeshLetGo = unsafe extern "C" fn(usize, u32) -> usize;
static ORIGINAL_MESH_LET_GO: Function<MeshLetGo> = Function::new();
/// Save error popup dialog (`0x5cb110(error_code)`): deferred to the OS main
/// thread if a simulation-thread autosave fails.
const SAVE_ERROR_POPUP: usize = 0x5cb110;
type SaveErrorPopup = unsafe extern "C" fn(u32);
static ORIGINAL_SAVE_ERROR_POPUP: Function<SaveErrorPopup> = Function::new();
/// Post-save UI cleanup in `0x5cbee0` (`0x5cc055..0x5cc095`): hides the
/// in-game save dialog (`[idler + MENU] + 0x30`, vtable `+0x90`) and clears
/// `camera + LOCKED`. Deferred when `0x5cbee0` runs on the simulation thread.
const SAVE_POST_UI: usize = 0x5cc055;
const SAVE_POST_GOES_ON: usize = 0x5cc05c;
const SAVE_POST_SKIP: usize = 0x5cc095;
const IDLER_IS_IN_GAME_SLOT: usize = 0x388;
const SAVE_DIALOG_GUI: usize = 0x30;
const SAVE_DIALOG_HIDE: usize = 0x90;

/// `CMessageHandler` message dispatch (`0x8c07b0(handler, msg_by_val, action_ref)`,
/// `messagehandler.cpp`): the sole caller of message popup construction
/// (`0x8c1430`), right-side message icon construction (`0x123f800`), and the
/// in-game idler's message log addition (`vtable+0x228` -> `0x1241af0` ->
/// `0x1240490`), plus map floating text (`0x6e9860`). Returns `void`.
///
/// `msg_by_val` (`0x90` bytes, vtable `0x1c426e0`) is passed by value and
/// destroyed by the callee (`0x95660` at `+0x60` and `0x1af710` at `+0x10`);
/// moving it via `0x1af350` transfers ownership in O(1) and leaves the caller's
/// stack temporary empty. `action_ref` (`0x40` bytes, MSVC `std::function`) is
/// owned by the caller; cloning it via `0x8d2e20` into a heap-pinned buffer
/// keeps any small-buffer self-pointer at `+0x38` valid until destroyed via
/// `0x9b210`.
const MESSAGE_DISPATCH: usize = 0x8c07b0;
type MessageDispatch = unsafe extern "C" fn(usize, usize, usize);
static ORIGINAL_MESSAGE_DISPATCH: Function<MessageDispatch> = Function::new();
const MESSAGE_SETTINGS_LOOKUP: usize = 0x8c1d60;
const MESSAGE_MOVE_CTOR: usize = 0x1af350;
const MESSAGE_ACTION_CLONE: usize = 0x8d2e20;
const MESSAGE_ACTION_DESTROY: usize = 0x9b210;
const MESSAGE_LIST_DESTROY: usize = 0x1af710;
const MESSAGE_LOG_FILE_ENABLED: usize = 0x233fc30;
const WORLD_OBSERVER_STATE: usize = 0x1e66;
const WORLD_MESSAGES_ACTIVE: usize = 0x74e0;
const MESSAGE_HANDLER_ENABLED: usize = 0x48;
const MESSAGE_SETTINGS_MAP: usize = 0x10;
const MESSAGE_SETTINGS_LOG: usize = 0x11;
const MESSAGE_SETTINGS_POPUP: usize = 0x12;
const MESSAGE_SETTINGS_PAUSE: usize = 0x13;
const MESSAGE_SETTINGS_ICON: usize = 0x14;
const MESSAGE_LIST_OFFSET: usize = 0x10;
const MESSAGE_STRING_OFFSET: usize = 0x60;
const MESSAGE_SIZE: usize = 0x90;
const ACTION_SIZE: usize = 0x40;
/// `CInGameIdler::ShowEvent(idler, event, scope, pending_id)` (`0x828c00`):
/// constructs a `CEventWindow` and adds it to the idler's popup list.
type ShowEvent = unsafe extern "C" fn(usize, usize, usize, u32);
static ORIGINAL_SHOW_EVENT: Function<ShowEvent> = Function::new();
/// World flag checked by `CEventWindow`'s constructor (`0x10b9eeb`) before
/// opening the window (`+0x124 = 1`), building its GUI, and auto-pausing.
const WORLD_EVENT_WINDOW_OPEN: usize = 0x7484;
/// Byte size of `CEventScope` (`EventWindow::PENDING - EventWindow::SCOPE`).
const EVENT_SCOPE_SIZE: usize = 0xd0;

#[repr(C, align(16))]
struct RawMessageStorage {
    msg: [u8; MESSAGE_SIZE],
    action: [u8; ACTION_SIZE],
}

/// Heap-pinned native `CMessage` (`0x90` bytes) and cloned MSVC `std::function`
/// (`0x40` bytes) deferred from the simulation thread to the OS main thread.
///
/// Stored behind a raw [`std::ptr::NonNull`] (reclaimed via `Box::from_raw` in
/// `Drop`) rather than a `Box<RawMessageStorage>` directly so moving
/// `DeferredMessage` by value through [`DeferredQueue`] never reasserts
/// `noalias` unique provenance over MSVC `std::function`'s self-referential
/// small-buffer pointer at `action + 0x38`.
struct DeferredMessage {
    storage: std::ptr::NonNull<RawMessageStorage>,
    msg_consumed: bool,
    destroy_msg: fn(usize),
    destroy_action: fn(usize),
}

// SAFETY: `DeferredMessage` owns its heap allocation exclusively and is only
// transferred from the simulation thread to the OS main thread through
// `DEFERRED`'s `Mutex` while synchronized by `WorldGate` before replay.
unsafe impl Send for DeferredMessage {}

impl DeferredMessage {
    /// Allocates pinned storage and initializes `msg` and `action` in place.
    ///
    /// # Safety
    /// `init` must leave `storage.msg` and `storage.action` in a state valid to
    /// pass to `destroy_msg` / `destroy_action` (and, for `msg`, to replay into
    /// `ORIGINAL_MESSAGE_DISPATCH`).
    unsafe fn new_pinned(init: impl FnOnce(usize, usize), destroy_msg: fn(usize), destroy_action: fn(usize)) -> Self {
        let raw = Box::into_raw(Box::new(RawMessageStorage { msg: [0; MESSAGE_SIZE], action: [0; ACTION_SIZE] }));
        let storage = unsafe { std::ptr::NonNull::new_unchecked(raw) };
        let (msg_ptr, action_ptr) = Self::field_ptrs(storage);
        init(msg_ptr, action_ptr);
        Self { storage, msg_consumed: false, destroy_msg, destroy_action }
    }

    fn field_ptrs(storage: std::ptr::NonNull<RawMessageStorage>) -> (usize, usize) {
        let base = storage.as_ptr();
        let msg_ptr = unsafe { std::ptr::addr_of_mut!((*base).msg) } as usize;
        let action_ptr = unsafe { std::ptr::addr_of_mut!((*base).action) } as usize;
        (msg_ptr, action_ptr)
    }

    fn take_for_dispatch(&mut self) -> (usize, usize) {
        self.msg_consumed = true;
        Self::field_ptrs(self.storage)
    }
}

impl Drop for DeferredMessage {
    fn drop(&mut self) {
        let (msg_ptr, action_ptr) = Self::field_ptrs(self.storage);
        (self.destroy_action)(action_ptr);
        if !self.msg_consumed {
            (self.destroy_msg)(msg_ptr);
        }
        drop(unsafe { Box::from_raw(self.storage.as_ptr()) });
    }
}

fn destroy_game_message(msg_ptr: usize) {
    let m = eu4_harmony_core_native::hooked_memory();
    let destroy_string: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(m.at(game_string::DESTROY_AT.rva())) };
    let destroy_list: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(m.at(MESSAGE_LIST_DESTROY)) };
    unsafe {
        destroy_string(msg_ptr + MESSAGE_STRING_OFFSET);
        destroy_list(msg_ptr + MESSAGE_LIST_OFFSET);
    }
}

fn destroy_game_action(action_ptr: usize) {
    let m = eu4_harmony_core_native::hooked_memory();
    let destroy_action: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(m.at(MESSAGE_ACTION_DESTROY)) };
    unsafe { destroy_action(action_ptr) };
}

#[repr(C, align(16))]
struct RawEventScopeStorage {
    scope: [u8; EVENT_SCOPE_SIZE],
}

/// Heap-pinned native `CEventScope` (`0xd0` bytes) deep-copied via `0xcf6a0`
/// when deferring `CInGameIdler::ShowEvent` (`0x828c00`) from simulation work
/// to the OS main thread.
///
/// Stored behind a raw [`std::ptr::NonNull`] (reclaimed via `Box::from_raw` in
/// `Drop`) rather than a `Box<RawEventScopeStorage>` directly because `0xcf6a0`
/// writes self-referential pointers (`ROOT` at `+0x10`, `FROM` at `+0x18`,
/// `PREV` at `+0x20`) pointing into the storage itself; moving a `Box` by value
/// through [`DeferredQueue`] would assert `noalias` unique provenance over
/// those self-pointers.
struct DeferredEventScope {
    storage: std::ptr::NonNull<RawEventScopeStorage>,
    destroy: fn(usize),
}

// SAFETY: `DeferredEventScope` owns its heap allocation and deep-copied child
// scopes exclusively, and is only transferred from simulation threads to the
// OS main thread through `DEFERRED`'s `Mutex` while synchronized by `WorldGate`
// before replay.
unsafe impl Send for DeferredEventScope {}

impl DeferredEventScope {
    /// Allocates pinned storage and initializes the `CEventScope` in place.
    ///
    /// # Safety
    /// `init` must leave `storage.scope` in a valid state for `destroy` (and
    /// for reading as the `scope` parameter of `CInGameIdler::ShowEvent`).
    unsafe fn new_pinned(init: impl FnOnce(usize), destroy: fn(usize)) -> Self {
        let raw = Box::into_raw(Box::new(RawEventScopeStorage { scope: [0; EVENT_SCOPE_SIZE] }));
        let storage = unsafe { std::ptr::NonNull::new_unchecked(raw) };
        init(Self::raw_ptr(storage));
        Self { storage, destroy }
    }

    fn raw_ptr(storage: std::ptr::NonNull<RawEventScopeStorage>) -> usize {
        let base = storage.as_ptr();
        let ptr = unsafe { std::ptr::addr_of_mut!((*base).scope) };
        ptr as usize
    }

    fn scope_ptr(&self) -> usize {
        Self::raw_ptr(self.storage)
    }
}

impl Drop for DeferredEventScope {
    fn drop(&mut self) {
        // Unlike `CMessageHandler` (`0x8c07b0`), `CInGameIdler::ShowEvent`
        // (`0x828c00`) only reads `scope` (copying it into `CEventWindow` via
        // `0xcf6a0`), so our cloned scope is always destroyed here whether
        // replayed or discarded.
        (self.destroy)(self.scope_ptr());
        drop(unsafe { Box::from_raw(self.storage.as_ptr()) });
    }
}

fn destroy_game_scope(scope_ptr: usize) {
    let m = eu4_harmony_core_native::hooked_memory();
    let destroy: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(m.at(SCOPE_DESTROY.rva())) };
    unsafe { destroy(scope_ptr) };
}

/// What the day asked of the interface and waits for nothing of: done at the
/// next application frame, before its update. Until then the drawing thread
/// draws on, as nothing changed.
enum Deferred {
    MapText { idler: usize, province: u32, kind: Vec<u8>, text: Vec<u8>, number: usize, last: usize },
    DailyRefresh { interface: usize },
    MonthlyRefresh { interface: usize },
    OwnerTold { map: usize, province: i32 },
    ProvinceNames { map: usize },
    Minimap { idler: usize, minimap: usize, flag: u32 },
    MapMode { idler: usize, mode: u32, first: u32, second: u32 },
    PortModel { entry: usize, province: usize, map: usize, flag: u32 },
    FlagModel { entry: usize, map: usize, owner_index: i32, country_tag: u64 },
    SaveErrorPopup { code: u32 },
    SavePostUi { interface: usize },
    MessageDispatch { interface: usize, handler: usize, message: DeferredMessage },
    ShowEvent { idler: usize, event: usize, scope: DeferredEventScope, pending_id: u32, opens_window: bool },
}

static DEFERRED: DeferredLog = DeferredLog::new();

fn defer(call: Deferred) {
    DEFERRED.push(call);
}

/// How many calls were deferred since the last log.
pub(super) fn logged() -> u64 {
    DEFERRED.logged()
}

/// Whether at least one simulation-deferred event (`0x828c00`) is waiting to
/// open a `CEventWindow` on the OS main thread at frame preparation.
pub(super) fn has_deferred_events() -> bool {
    DEFERRED.has_open_events()
}

/// Whether a call from the simulation side waits for the OS main thread's next
/// full frame turn. `on_sim_work()` already checks `drawing_on()`.
fn deferring() -> bool {
    DEFERRED.decide(on_sim_work(), DeferPolicy::DeferOnly) == DeferredAction::Defer
}

/// Decides a call that may either be deferred to the OS main thread's next
/// full frame turn or cross immediately when called from another site on the
/// simulation side. `on_sim_work()` already checks `drawing_on()`.
fn defer_or_cross(caller_matches: bool, crossing_at: usize) -> bool {
    match DEFERRED.decide(on_sim_work(), DeferPolicy::DeferOrCross { caller_matches }) {
        DeferredAction::Defer => true,
        DeferredAction::RunWithCrossing => {
            super::crossings::crossing(eu4_harmony_core_native::hooked_memory().at(crossing_at));
            false
        }
        DeferredAction::RunNow => false,
    }
}

#[called_by_game]
unsafe extern "C" fn map_text(idler: usize, province: u32, kind: usize, text: usize, number: usize, last: usize) -> usize {
    if deferring() {
        let m = eu4_harmony_core_native::hooked_memory();
        match (game_string::read(&m, kind), game_string::read(&m, text)) {
            (Ok(kind_text), Ok(text_text)) => {
                // The strings are the call's to destroy.
                let destroy: unsafe extern "C" fn(usize) = unsafe { std::mem::transmute(m.at(game_string::DESTROY_AT.rva())) };
                unsafe {
                    destroy(kind);
                    destroy(text);
                }
                defer(Deferred::MapText { idler, province, kind: kind_text, text: text_text, number, last });
                return 0;
            }
            (k, t) => {
                log_once!(
                    "drawing deferred: cannot read map_text strings while deferring (kind={:?}, text={:?}); taking crossing before original call",
                    k.err(),
                    t.err()
                );
                super::crossings::crossing(m.at(MAP_TEXT));
            }
        }
    }
    unsafe { ORIGINAL_MAP_TEXT.get()(idler, province, kind, text, number, last) }
}

#[called_by_game]
unsafe extern "C" fn daily_refresh(interface: usize) -> usize {
    if deferring() {
        defer(Deferred::DailyRefresh { interface });
        return 0;
    }
    unsafe { ORIGINAL_DAILY_REFRESH.get()(interface) }
}

#[called_by_game]
unsafe extern "C" fn monthly_refresh(interface: usize) -> usize {
    if deferring() {
        defer(Deferred::MonthlyRefresh { interface });
        return 1;
    }
    unsafe { ORIGINAL_MONTHLY_REFRESH.get()(interface) }
}

/// Whether the map's owner mark waits for the next frame.
fn owner_told(map: usize, province: i32) -> bool {
    if !deferring() {
        return false;
    }
    DEFERRED.push_if_absent(Deferred::OwnerTold { map, province }, |d| matches!(d, Deferred::OwnerTold { map: m, province: p } if *m == map && *p == province));
    true
}

replace_hook! {
    OWNER_TOLD_HOOK(ctx) => {
        if owner_told(ctx.rcx, ctx.edx() as i32) {
            Replace::Return
        } else {
            Replace::Original
        }
    }
}

/// Queues a coalesced province/sea name rebuild for `map`, ignoring null pointers.
fn queue_province_names(log: &DeferredLog, map: usize) {
    if map != 0 {
        log.push_if_absent(Deferred::ProvinceNames { map }, |d| matches!(d, Deferred::ProvinceNames { map: m } if *m == map));
    }
}

/// Whether rebuilding every province and sea name mesh on `map` waits for the
/// next frame; coalesced to once per map.
fn province_names(map: usize) -> bool {
    if !deferring() {
        return false;
    }
    queue_province_names(&DEFERRED, map);
    true
}

replace_hook! {
    PROVINCE_NAMES_HOOK(ctx) => {
        if province_names(ctx.rcx) {
            Replace::Return
        } else {
            Replace::Original
        }
    }
}

/// Whether the minimap's drawing waits for the next frame; once for each
/// minimap and flag in a frame.
fn minimap(minimap: usize, flag: u32) -> bool {
    if !defer_or_cross(true, MINIMAP) {
        return false;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let idler = Application::current(&m).ok().flatten().and_then(|app| m.ptr(app.addr() + APP_IDLER).ok()).unwrap_or(0);
    let flag = flag & 0xff;
    let due = Deferred::Minimap { idler, minimap, flag };
    DEFERRED.push_if_absent(due, |d| matches!(d, Deferred::Minimap { minimap: m, flag: f, .. } if *m == minimap && *f == flag));
    true
}

/// Whether the map mode's set waits for the next frame: from a moved capital.
fn map_mode_set(idler: usize, mode: u32, first: u32, second: u32, from: usize) -> bool {
    if !defer_or_cross(from == eu4_harmony_core_native::hooked_memory().at(MAP_MODE_FROM_CAPITAL), MAP_MODE_SET) {
        return false;
    }
    defer(Deferred::MapMode { idler, mode, first: first & 0xff, second: second & 0xff });
    true
}

replace_hook! {
    MAP_MODE_HOOK(ctx) => {
        let from = unsafe { *(ctx.stack_addr(0) as *const usize) };
        if map_mode_set(ctx.rcx, ctx.edx(), ctx.r8d(), ctx.r9d(), from) {
            Replace::Return
        } else {
            Replace::Original
        }
    }
}

/// Whether a port's model waits for the next frame: from the center of
/// trade's update. Calls from the map's markers update (`0x1321880`) run
/// inline without crossing since that update already owns the presentation
/// lock immediately before `frame_draws`.
fn port_model(entry: usize, province: usize, map: usize, flag: u32, from: usize) -> bool {
    let base = eu4_harmony_core_native::hooked_memory().base;
    let rva = from.wrapping_sub(base);
    if matches!(rva, PORT_MODEL_FROM_MARKERS_A | PORT_MODEL_FROM_MARKERS_B | PORT_MODEL_FROM_MARKERS_C) {
        return false;
    }
    if !defer_or_cross(rva == PORT_MODEL_FROM_TRADE, PORT_MODEL) {
        return false;
    }
    defer(Deferred::PortModel { entry, province, map, flag: flag & 0xff });
    true
}

replace_hook! {
    PORT_MODEL_HOOK(ctx) => {
        let from = unsafe { *(ctx.stack_addr(0) as *const usize) };
        if port_model(ctx.rcx, ctx.rdx, ctx.r8, ctx.r9d(), from) {
            Replace::Return
        } else {
            Replace::Original
        }
    }
}

/// Classifies a `FLAG_MODEL` (`0x1323560`) call by return RVA. Returns `None`
/// for the main-thread markers update call site (`0x1321880`) so it runs
/// inline without crossing; otherwise defers the government-reform site and
/// crosses for any unexpected caller.
fn flag_model_policy(rva: usize) -> Option<DeferPolicy> {
    if rva == FLAG_MODEL_FROM_MARKERS {
        return None;
    }
    Some(DeferPolicy::DeferOrCross { caller_matches: rva == FLAG_MODEL_FROM_REFORM })
}

/// Whether a province's flag model waits for the next frame: from a government
/// reform change (`0x7b1e10`). Calls from the map's markers update
/// (`0x1321880`) run inline without crossing since that update already owns
/// the presentation lock immediately before `frame_draws`.
fn flag_model(entry: usize, map: usize, owner_index: i32, country_tag: u64, from: usize) -> bool {
    let base = eu4_harmony_core_native::hooked_memory().base;
    let rva = from.wrapping_sub(base);
    let Some(DeferPolicy::DeferOrCross { caller_matches }) = flag_model_policy(rva) else {
        return false;
    };
    if !defer_or_cross(caller_matches, FLAG_MODEL) {
        return false;
    }
    defer(Deferred::FlagModel { entry, map, owner_index, country_tag });
    true
}

replace_hook! {
    FLAG_MODEL_HOOK(ctx) => {
        let from = unsafe { *(ctx.stack_addr(0) as *const usize) };
        if flag_model(ctx.rcx, ctx.rdx, ctx.r8d() as i32, ctx.r9 as u64, from) {
            Replace::Return
        } else {
            Replace::Original
        }
    }
}

replace_hook! {
    MINIMAP_HOOK(ctx) => {
        if minimap(ctx.rcx, ctx.edx()) {
            Replace::Return
        } else {
            Replace::Original
        }
    }
}

/// A mesh object freed waits until after the next in-game update (`0x10a6d00`)
/// has removed its pointer from the map's marker lists (both when freed on the
/// simulation thread and when freed during [`done`] replay before `0x10a6d00`).
#[called_by_game]
unsafe extern "C" fn mesh_let_go(mesh: usize, free: u32) -> usize {
    if DEFERRED.should_defer_mesh(free, on_sim_work(), drawing_on()) {
        DEFERRED.push_mesh_free(mesh, free);
        return mesh;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    super::crossings::mesh_let_go(m.at(MESH_LET_GO));
    unsafe { ORIGINAL_MESH_LET_GO.get()(mesh, free) }
}

/// Frees deferred mesh objects after the in-game update (`0x10a6d00`) has
/// dropped their pointers from map marker lists.
pub(super) fn free_meshes(m: &Memory) {
    DEFERRED.release_meshes(&mut NativeReplay(m));
}

#[called_by_game]
unsafe extern "C" fn save_error_popup(code: u32) {
    if deferring() {
        defer(Deferred::SaveErrorPopup { code });
        return;
    }
    unsafe { ORIGINAL_SAVE_ERROR_POPUP.get()(code) };
}

/// Returns the live `world + WORLD_INTERFACE` when `0x8c07b0` will perform any
/// UI, map-text, log, or message-log-file work, or `None` when `0x8c07b0` is
/// guaranteed to take its early no-op exit (observer mode, disabled handler,
/// or no display flags set).
fn message_defer_interface(m: &Memory, handler: usize, msg_ptr: usize) -> Option<usize> {
    let world = World::current(m).ok()??;
    if world.player(m).ok()?.kind() == World::OBSERVE {
        return None;
    }
    let interface = world.map_manager(m).ok()??.addr();
    if m.u8(handler + MESSAGE_HANDLER_ENABLED).ok()? == 0 || world.read_at::<u8>(m, WORLD_MESSAGES_ACTIVE).ok()? == 0 {
        return None;
    }
    let lookup: unsafe extern "C" fn(usize, usize) -> usize = unsafe { std::mem::transmute(m.at(MESSAGE_SETTINGS_LOOKUP)) };
    let settings = unsafe { lookup(handler, msg_ptr) };
    if settings == 0 {
        return None;
    }
    let has_display = [MESSAGE_SETTINGS_MAP, MESSAGE_SETTINGS_LOG, MESSAGE_SETTINGS_POPUP, MESSAGE_SETTINGS_PAUSE, MESSAGE_SETTINGS_ICON]
        .iter()
        .any(|&off| m.u8(settings + off).unwrap_or(1) != 0);
    if has_display || m.u32(m.at(MESSAGE_LOG_FILE_ENABLED)).unwrap_or(1) != 0 {
        Some(interface)
    } else {
        None
    }
}

#[called_by_game]
unsafe extern "C" fn message_dispatch(handler: usize, msg_ptr: usize, action_ptr: usize) {
    if deferring() && handler != 0 && msg_ptr != 0 && action_ptr != 0 {
        let m = eu4_harmony_core_native::hooked_memory();
        if let Some(interface) = message_defer_interface(&m, handler, msg_ptr) {
            let move_msg: unsafe extern "C" fn(usize, usize) -> usize = unsafe { std::mem::transmute(m.at(MESSAGE_MOVE_CTOR)) };
            let clone_action: unsafe extern "C" fn(usize, usize) -> usize = unsafe { std::mem::transmute(m.at(MESSAGE_ACTION_CLONE)) };
            let message = unsafe {
                DeferredMessage::new_pinned(
                    |dst_msg, dst_action| {
                        move_msg(dst_msg, msg_ptr);
                        clone_action(dst_action, action_ptr);
                    },
                    destroy_game_message,
                    destroy_game_action,
                )
            };
            defer(Deferred::MessageDispatch { interface, handler, message });
            return;
        }
    }
    unsafe { ORIGINAL_MESSAGE_DISPATCH.get()(handler, msg_ptr, action_ptr) };
}

/// Defers `CInGameIdler::ShowEvent(idler, event, scope, pending_id)` (`0x828c00`)
/// from simulation work to OS main-thread frame preparation by deep-copying
/// `scope` (`0xcf6a0`) into pinned storage, eliminating the presentation-lock
/// crossing and L1 hold-back during heavy/monthly event days.
#[called_by_game]
unsafe extern "C" fn show_event(idler: usize, event: usize, scope: usize, pending_id: u32) {
    if deferring() && idler != 0 && event != 0 && scope != 0 {
        let m = eu4_harmony_core_native::hooked_memory();
        if let Some(world) = World::current(&m).ok().flatten() {
            if world.read_at::<u8>(&m, WORLD_MESSAGES_ACTIVE).unwrap_or(1) == 0 {
                // Matches `0x828c20`: `ShowEvent` returns without building a
                // window when `world + 0x74e0 == 0`.
                return;
            }
            let opens_window = world.read_at::<u8>(&m, WORLD_EVENT_WINDOW_OPEN).unwrap_or(1) != 0;
            let copy_scope: unsafe extern "C" fn(usize, usize) -> usize = unsafe { std::mem::transmute(m.at(SCOPE_COPY.rva())) };
            let owned_scope = unsafe {
                DeferredEventScope::new_pinned(
                    |dst| {
                        copy_scope(dst, scope);
                    },
                    destroy_game_scope,
                )
            };
            defer(Deferred::ShowEvent { idler, event, scope: owned_scope, pending_id, opens_window });
            return;
        }
    }
    unsafe { ORIGINAL_SHOW_EVENT.get()(idler, event, scope, pending_id) };
}

fn save_post_ui() -> usize {
    let m = eu4_harmony_core_native::hooked_memory();
    let world = World::current(&m).ok().flatten();
    if deferring() {
        let interface = world.and_then(|w| w.map_manager(&m).ok().flatten()).map_or(0, |i| i.addr());
        if interface != 0 {
            DEFERRED.push_if_absent(Deferred::SavePostUi { interface }, |d| matches!(d, Deferred::SavePostUi { interface: i } if *i == interface));
        }
        return 0;
    }
    world.map_or(0, |w| w.addr())
}

mid_hook! {
    SAVE_POST_UI_HOOK(ctx) -> GoesOn = SAVE_POST_GOES_ON, Skip = SAVE_POST_SKIP => {
        let world = save_post_ui();
        ctx.rcx = world;
        if world == 0 {
            Exit::Skip
        } else {
            Exit::GoesOn
        }
    }
}

struct NativeReplay<'a>(&'a Memory);

impl ReplayTarget for NativeReplay<'_> {
    fn live_targets(&self) -> LiveTargets {
        let m = self.0;
        let idler = match Application::current(m).and_then(|app| match app {
            Some(a) => m.ptr(a.addr() + APP_IDLER),
            None => Ok(0),
        }) {
            Ok(v) => v,
            Err(e) => {
                log_once!("drawing deferred: cannot read current idler in done(): {e}");
                0
            }
        };
        let interface = match World::current(m).and_then(|world| match world {
            Some(w) => w.map_manager(m).map(|i| i.map_or(0, |i| i.addr())),
            None => Ok(0),
        }) {
            Ok(v) => v,
            Err(e) => {
                log_once!("drawing deferred: cannot read current interface in done(): {e}");
                0
            }
        };
        let map = match Application::current(m).and_then(|app| match app {
            Some(a) => a.map(m).map(|mp| mp.map_or(0, GraphicalMap::addr)),
            None => Ok(0),
        }) {
            Ok(v) => v,
            Err(e) => {
                log_once!("drawing deferred: cannot read current map in done(): {e}");
                0
            }
        };
        LiveTargets { idler, interface, map }
    }

    fn replay(&mut self, call: Deferred) {
        let m = self.0;
        match call {
            Deferred::MapText { idler: of, province, kind, text, number, last } => unsafe {
                // Made as the game makes them, for the call to destroy.
                let (mut kind_s, mut text_s) = (game_string::empty(), game_string::empty());
                let (kind_at, text_at) = (kind_s.as_mut_ptr() as usize, text_s.as_mut_ptr() as usize);
                game_string::append(kind_at, &kind);
                game_string::append(text_at, &text);
                ORIGINAL_MAP_TEXT.get()(of, province, kind_at, text_at, number, last);
            },
            Deferred::OwnerTold { map: of, province } => unsafe {
                let told: unsafe extern "C" fn(usize, i32) = OWNER_TOLD_HOOK.original();
                told(of, province);
            },
            Deferred::ProvinceNames { map: of } => unsafe {
                let rebuild: unsafe extern "C" fn(usize) = PROVINCE_NAMES_HOOK.original();
                rebuild(of);
            },
            Deferred::DailyRefresh { interface: of } => unsafe {
                ORIGINAL_DAILY_REFRESH.get()(of);
            },
            Deferred::MonthlyRefresh { interface: of } => unsafe {
                ORIGINAL_MONTHLY_REFRESH.get()(of);
            },
            Deferred::Minimap { minimap, flag, .. } => unsafe {
                let draw: unsafe extern "C" fn(usize, u32) = MINIMAP_HOOK.original();
                draw(minimap, flag);
            },
            Deferred::MapMode { idler: of, mode, first, second } => unsafe {
                let set: unsafe extern "C" fn(usize, u32, u32, u32) = MAP_MODE_HOOK.original();
                set(of, mode, first, second);
            },
            Deferred::PortModel { entry, province, map: of, flag } => unsafe {
                let model: unsafe extern "C" fn(usize, usize, usize, u32) = PORT_MODEL_HOOK.original();
                model(entry, province, of, flag);
            },
            Deferred::FlagModel { entry, map: of, owner_index, country_tag } => unsafe {
                let model: unsafe extern "C" fn(usize, usize, i32, u64) = FLAG_MODEL_HOOK.original();
                model(entry, of, owner_index, country_tag);
            },
            Deferred::SaveErrorPopup { code } => unsafe {
                ORIGINAL_SAVE_ERROR_POPUP.get()(code);
            },
            Deferred::SavePostUi { interface: of } => {
                if let Some(idler_obj) = InGameIdler::from_addr(of) {
                    if let Ok(is_in_game_fn) = idler_obj.vslot(m, IDLER_IS_IN_GAME_SLOT) {
                        if m.call(is_in_game_fn, &[idler_obj.addr()]).is_ok_and(|r| (r as u8) != 0) {
                            if let Ok(Some(dialog)) = idler_obj.menu(m) {
                                let elem = dialog.gui_addr();
                                if let Ok(hide_fn) = m.vslot(elem, SAVE_DIALOG_HIDE) {
                                    let _ = m.call(hide_fn, &[elem]);
                                }
                            }
                            if let Ok(Some(camera)) = idler_obj.camera(m) {
                                let _ = camera.set_locked(m, false);
                            }
                        }
                    }
                }
            }
            Deferred::MessageDispatch { handler, mut message, .. } => {
                let (msg_ptr, action_ptr) = message.take_for_dispatch();
                unsafe { ORIGINAL_MESSAGE_DISPATCH.get()(handler, msg_ptr, action_ptr) };
            }
            Deferred::ShowEvent { idler: of, event, scope, pending_id, .. } => unsafe {
                ORIGINAL_SHOW_EVENT.get()(of, event, scope.scope_ptr(), pending_id);
            },
        }
    }

    fn free_mesh(&mut self, mesh: usize, free: u32) {
        unsafe { ORIGINAL_MESH_LET_GO.get()(mesh, free) };
    }
}

/// Records the last queued index for each `(entry, map)` `FlagModel` item so
/// [`DeferredLog::replay`] skips superseded intermediate rebuilds on
/// multi-reform days in O(N) time, allocating nothing when no `FlagModel` items
/// are present.
fn last_flag_model_indices(deferred: &[Deferred]) -> HashMap<(usize, usize), usize> {
    let mut last = HashMap::new();
    for (idx, item) in deferred.iter().enumerate() {
        if let Deferred::FlagModel { entry, map, .. } = *item {
            last.insert((entry, map), idx);
        }
    }
    last
}

/// Replays deferred calls before the next in-game frame update (`0x8137c0`),
/// leaving queued mesh deletions intact until [`free_meshes`] runs after
/// `0x10a6d00`.
pub(super) fn done(m: &Memory) {
    DEFERRED.replay(&mut NativeReplay(m));
}

/// Replays queued calls and releases all deferred meshes atomically during a
/// quiesce transition.
pub(super) fn drain_and_free_meshes(m: &Memory) {
    DEFERRED.drain_and_release_meshes(&mut NativeReplay(m));
}

/// Discards queued deferred calls without invoking game callbacks (for process
/// shutdown where game objects may already be tearing down), dropping owned
/// `DeferredMessage` and `DeferredEventScope` buffers cleanly and releasing
/// queued meshes.
pub(super) fn discard_and_free_meshes(m: &Memory) {
    DEFERRED.discard_and_release_meshes(&mut NativeReplay(m));
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeReplay<'a> {
        live: LiveTargets,
        replayed: Vec<String>,
        freed_meshes: Vec<(usize, u32)>,
        panic_on_replay: bool,
        reentrant_mesh: Option<(&'a DeferredLog, usize, u32)>,
    }

    impl<'a> FakeReplay<'a> {
        fn new(live: LiveTargets) -> Self {
            Self { live, replayed: Vec::new(), freed_meshes: Vec::new(), panic_on_replay: false, reentrant_mesh: None }
        }
    }

    impl ReplayTarget for FakeReplay<'_> {
        fn live_targets(&self) -> LiveTargets {
            self.live
        }

        fn replay(&mut self, call: Deferred) {
            if self.panic_on_replay {
                panic!("simulated unwind during deferred replay");
            }
            if let Some((log, mesh, free)) = self.reentrant_mesh.take() {
                assert!(log.is_doing());
                assert!(log.should_defer_mesh(free, false, true));
                log.push_mesh_free(mesh, free);
            }
            let tag = match call {
                Deferred::MapText { province, .. } => format!("map_text:{province}"),
                Deferred::DailyRefresh { interface } => format!("daily:{interface:#x}"),
                Deferred::MonthlyRefresh { interface } => format!("monthly:{interface:#x}"),
                Deferred::OwnerTold { province, .. } => format!("owner:{province}"),
                Deferred::ProvinceNames { map } => format!("names:{map:#x}"),
                Deferred::Minimap { flag, .. } => format!("minimap:{flag}"),
                Deferred::MapMode { mode, .. } => format!("map_mode:{mode}"),
                Deferred::PortModel { entry, .. } => format!("port:{entry:#x}"),
                Deferred::FlagModel { entry, owner_index, .. } => format!("flag:{entry:#x}:{owner_index}"),
                Deferred::SaveErrorPopup { code } => format!("save_err:{code}"),
                Deferred::SavePostUi { interface } => format!("save_post:{interface:#x}"),
                Deferred::MessageDispatch { handler, mut message, .. } => {
                    let _ = message.take_for_dispatch();
                    format!("msg:{handler:#x}")
                }
                Deferred::ShowEvent { pending_id, .. } => format!("event:{pending_id}"),
            };
            self.replayed.push(tag);
        }

        fn free_mesh(&mut self, mesh: usize, free: u32) {
            self.freed_meshes.push((mesh, free));
        }
    }

    #[test]
    fn replay_filters_stale_targets_coalesces_flag_models_and_keeps_meshes_until_release() {
        let log = DeferredLog::new();
        let live = LiveTargets { idler: 0x100, interface: 0x100, map: 0x200 };

        // Live and stale calls across idler, interface, and map targets.
        log.push(Deferred::DailyRefresh { interface: 0x100 });
        log.push(Deferred::DailyRefresh { interface: 0x999 }); // stale interface
        log.push(Deferred::MapMode { idler: 0x100, mode: 3, first: 0, second: 0 });
        log.push(Deferred::MapMode { idler: 0x888, mode: 4, first: 0, second: 0 }); // stale idler
        log.push(Deferred::FlagModel { entry: 0x10, map: 0x200, owner_index: 1, country_tag: 10 });
        log.push(Deferred::OwnerTold { map: 0x200, province: 7 });
        log.push(Deferred::OwnerTold { map: 0x777, province: 8 }); // stale map
        log.push(Deferred::FlagModel { entry: 0x10, map: 0x200, owner_index: 2, country_tag: 20 }); // supersedes index 4
        log.push(Deferred::FlagModel { entry: 0x20, map: 0x200, owner_index: 3, country_tag: 30 });
        queue_province_names(&log, 0);
        queue_province_names(&log, 0x200);
        queue_province_names(&log, 0x200);
        queue_province_names(&log, 0x777); // stale map
        log.push(Deferred::SaveErrorPopup { code: 42 });
        log.push_mesh_free(0xaa00, 1);

        let mut target = FakeReplay::new(live);
        target.reentrant_mesh = Some((&log, 0xbb00, 1));
        log.replay(&mut target);

        assert!(!log.is_doing());
        assert_eq!(target.replayed, ["daily:0x100", "map_mode:3", "owner:7", "flag:0x10:2", "flag:0x20:3", "names:0x200", "save_err:42"]);
        // Normal frame replay holds both pre-queued and reentrant meshes until `release_meshes`.
        assert!(target.freed_meshes.is_empty());

        log.release_meshes(&mut target);
        assert_eq!(target.freed_meshes, [(0xaa00, 1), (0xbb00, 1)]);
    }

    #[test]
    fn drain_and_discard_atomically_release_meshes_and_reset_doing_on_unwind() {
        let log = DeferredLog::new();
        let live = LiveTargets { idler: 0x100, interface: 0x100, map: 0x200 };

        // Unwind safety during replay.
        log.push(Deferred::DailyRefresh { interface: 0x100 });
        let mut panicking = FakeReplay::new(live);
        panicking.panic_on_replay = true;
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| log.replay(&mut panicking))).is_err());
        assert!(!log.is_doing(), "RAII guard must clear `doing` on unwind");

        // Atomic drain replays calls and frees reentrant meshes in one step.
        log.push(Deferred::MonthlyRefresh { interface: 0x100 });
        log.push_mesh_free(0x1111, 1);
        let mut drained = FakeReplay::new(live);
        drained.reentrant_mesh = Some((&log, 0x2222, 1));
        log.drain_and_release_meshes(&mut drained);
        assert_eq!(drained.replayed, ["monthly:0x100"]);
        assert_eq!(drained.freed_meshes, [(0x1111, 1), (0x2222, 1)]);

        // Atomic discard drops queued calls without replay while still freeing meshes.
        log.push(Deferred::SaveErrorPopup { code: 9 });
        log.push_mesh_free(0x3333, 1);
        let mut discarded = FakeReplay::new(live);
        log.discard_and_release_meshes(&mut discarded);
        assert!(discarded.replayed.is_empty());
        assert_eq!(discarded.freed_meshes, [(0x3333, 1)]);
    }

    #[test]
    fn deferred_policy_and_mesh_deferral_respect_replay_reentrancy() {
        let log = DeferredLog::new();
        assert_eq!(log.decide(false, DeferPolicy::DeferOnly), DeferredAction::RunNow);
        assert_eq!(log.decide(false, DeferPolicy::DeferOrCross { caller_matches: false }), DeferredAction::RunNow);
        assert_eq!(log.decide(true, DeferPolicy::DeferOnly), DeferredAction::Defer);
        assert_eq!(log.decide(true, DeferPolicy::DeferOrCross { caller_matches: true }), DeferredAction::Defer);
        assert_eq!(log.decide(true, DeferPolicy::DeferOrCross { caller_matches: false }), DeferredAction::RunWithCrossing);

        assert!(!log.should_defer_mesh(0, true, true), "non-freeing dtor runs inline");
        assert!(log.should_defer_mesh(1, true, false));
        assert!(!log.should_defer_mesh(1, false, true));

        log.push(Deferred::DailyRefresh { interface: 1 });
        let (_items, _guard) = log.take_items().unwrap();
        assert_eq!(log.decide(true, DeferPolicy::DeferOnly), DeferredAction::RunNow);
        assert_eq!(log.decide(true, DeferPolicy::DeferOrCross { caller_matches: false }), DeferredAction::RunNow);
        assert!(log.should_defer_mesh(1, false, true), "main-thread mesh deletion during replay must defer until after 0x10a6d00");
        assert!(!log.should_defer_mesh(1, false, false));
    }

    static MSG_DROP_LOG: Mutex<Vec<(&'static str, usize)>> = Mutex::new(Vec::new());

    fn record_msg_destroy(ptr: usize) {
        MSG_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("msg", ptr));
    }

    fn record_action_destroy(ptr: usize) {
        // Read back the simulated MSVC `std::function` SBO self-pointer stored
        // at `+0x38` and dereference it to verify provenance stayed intact
        // across by-value `DeferredLog` moves.
        let sbo_self = unsafe { *((ptr + 0x38) as *const *const u64) };
        assert_eq!(sbo_self as usize, ptr);
        assert_eq!(unsafe { *sbo_self }, 0x1234_5678_9abc_def0);
        MSG_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("action", ptr));
    }

    #[test]
    fn deferred_message_pins_storage_through_live_replay_stale_drop_and_discard() {
        static TEST_LOCK: Mutex<()> = Mutex::new(());
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        MSG_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();

        let make_msg = |m_slot: &mut usize, a_slot: &mut usize| unsafe {
            DeferredMessage::new_pinned(
                |m, a| {
                    *m_slot = m;
                    *a_slot = a;
                    *(a as *mut u64) = 0x1234_5678_9abc_def0;
                    *((a + 0x38) as *mut usize) = a;
                },
                record_msg_destroy,
                record_action_destroy,
            )
        };

        let (mut m1, mut a1, mut m2, mut a2, mut m3, mut a3) = (0, 0, 0, 0, 0, 0);
        let msg1 = make_msg(&mut m1, &mut a1);
        let msg2 = make_msg(&mut m2, &mut a2);
        let msg3 = make_msg(&mut m3, &mut a3);

        let log = DeferredLog::new();
        // msg1 matches live interface (replayed -> msg consumed, Drop destroys action only).
        log.push(Deferred::MessageDispatch { interface: 0x100, handler: 1, message: msg1 });
        // msg2 targets a stale interface (skipped -> Drop destroys action and msg).
        log.push(Deferred::MessageDispatch { interface: 0x999, handler: 2, message: msg2 });

        let mut target = FakeReplay::new(LiveTargets { idler: 0x100, interface: 0x100, map: 0x200 });
        log.replay(&mut target);
        assert_eq!(target.replayed, ["msg:0x1"]);

        // msg3 is discarded on shutdown (never replayed -> Drop destroys action and msg).
        log.push(Deferred::MessageDispatch { interface: 0x100, handler: 3, message: msg3 });
        log.discard_and_release_meshes(&mut target);
        assert_eq!(target.replayed, ["msg:0x1"]);

        let drops = MSG_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(drops, vec![("action", a1), ("action", a2), ("msg", m2), ("action", a3), ("msg", m3)]);
    }

    #[test]
    fn flag_model_policy_defers_reform_skips_markers_and_crosses_unknown() {
        let log = DeferredLog::new();
        assert_eq!(flag_model_policy(FLAG_MODEL_FROM_MARKERS), None);

        let reform = flag_model_policy(FLAG_MODEL_FROM_REFORM).expect("reform site must use DeferOrCross");
        assert_eq!(log.decide(true, reform), DeferredAction::Defer);
        assert_eq!(log.decide(false, reform), DeferredAction::RunNow);

        let unknown = flag_model_policy(0x1234).expect("unknown site must use DeferOrCross");
        assert_eq!(log.decide(true, unknown), DeferredAction::RunWithCrossing);
        assert_eq!(log.decide(false, unknown), DeferredAction::RunNow);
    }

    #[test]
    fn guarded_metadata_covers_every_installed_hook_point() {
        use eu4_harmony_core_native::points::{Action, Place};

        let rvas = guarded_rvas();
        let ranges = guarded_ranges();
        for p in points() {
            let is_hook = !matches!(p.action, Action::Keep);
            if !is_hook {
                continue;
            }
            if let Place::Rva(rva) = p.place {
                let rva = rva as u32;
                let covered = rvas.contains(&rva) || ranges.iter().any(|&(lo, hi)| rva >= lo && rva < hi);
                assert!(covered, "deferred hook {} ({rva:#x}) missing from guarded_rvas/guarded_ranges", p.what);
            }
        }
    }

    static SCOPE_DROP_LOG: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    fn record_scope_destroy(ptr: usize) {
        // Read back the simulated `CEventScope` ROOT/FROM/PREV self-pointers
        // at `+0x10`, `+0x18`, `+0x20` to verify provenance stayed intact
        // across by-value `DeferredLog` moves.
        for offset in [0x10usize, 0x18, 0x20] {
            let self_ptr = unsafe { *((ptr + offset) as *const *const u64) };
            assert_eq!(self_ptr as usize, ptr);
            assert_eq!(unsafe { *self_ptr }, 0x0165_0000_cafe_babe);
        }
        SCOPE_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).push(ptr);
    }

    #[test]
    fn deferred_event_scope_pins_storage_respects_live_idler_and_reports_open_events() {
        static TEST_LOCK: Mutex<()> = Mutex::new(());
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        SCOPE_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();

        let make_scope = |slot: &mut usize| unsafe {
            DeferredEventScope::new_pinned(
                |dst| {
                    *slot = dst;
                    *(dst as *mut u64) = 0x0165_0000_cafe_babe;
                    *((dst + 0x10) as *mut usize) = dst;
                    *((dst + 0x18) as *mut usize) = dst;
                    *((dst + 0x20) as *mut usize) = dst;
                },
                record_scope_destroy,
            )
        };

        let (mut s1_init, mut s2_init, mut s3_init, mut s4_init) = (0, 0, 0, 0);
        let s1 = make_scope(&mut s1_init);
        let s2 = make_scope(&mut s2_init);
        let s3 = make_scope(&mut s3_init);
        let s4 = make_scope(&mut s4_init);

        let log = DeferredLog::new();
        assert!(!log.has_open_events());
        log.push(Deferred::ShowEvent { idler: 0x100, event: 2, scope: s1, pending_id: 10, opens_window: false });
        assert!(!log.has_open_events(), "hidden event window must not pause advance");
        log.push(Deferred::ShowEvent { idler: 0x100, event: 4, scope: s3, pending_id: 0, opens_window: true });
        assert!(!log.has_open_events(), "zero-option event (pending_id 0) must not pause advance");
        log.push(Deferred::ShowEvent { idler: 0x100, event: 3, scope: s2, pending_id: 11, opens_window: true });
        assert!(log.has_open_events(), "open event window with pending_id must signal pending question");
        // Stale idler (or idler != interface) is dropped without replay.
        log.push(Deferred::ShowEvent { idler: 0x999, event: 5, scope: s4, pending_id: 12, opens_window: true });

        let mut target = FakeReplay::new(LiveTargets { idler: 0x100, interface: 0x100, map: 0x200 });
        log.replay(&mut target);
        assert!(!log.has_open_events());
        assert_eq!(target.replayed, ["event:10", "event:0", "event:11"]);

        let drops = SCOPE_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(drops, vec![s1_init, s3_init, s2_init, s4_init]);
    }
}
