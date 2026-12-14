//! The deferred calls : what the main
//! thread asks of the interface and the graphics and waits for nothing of,
//! kept and done by it as the next frame is prepared ([`done`]), while it
//! holds the lock and the frame's update has finished: a text floating on the
//! map, a message dispatched to the interface (its popup, message-list icon,
//! map text, and message-log row), an event window shown to the player, the
//! interface's daily and monthly refreshes,
//! the map told of a province's new owner, the minimap drawn again, a mesh
//! object let go; and, from the
//! day's and the commands' code, the map mode set and a port's model. Until then the drawing thread draws on, as
//! nothing changed. Done anywhere else, each would be a crossing, which holds
//! the frame prepared back to the next update: from the commands' step before
//! a day, through the whole day.
use super::{drawing_on, on_main, on_sim_work, APP, APP_IDLER, APP_MAP};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::campaign::{
    functions::{SCOPE_COPY, SCOPE_DESTROY, SHOW_EVENT},
    globals::WORLD,
};
use eu4_harmony_core_native::points::{Function, Point};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Mutex, RwLock,
};

/// Bounded queue and reentry guard for main-thread calls deferred to frame
/// preparation.
struct DeferredQueue<T> {
    items: Mutex<Vec<T>>,
    count: AtomicU64,
    doing: AtomicBool,
}

struct DoingGuard<'a, T>(&'a DeferredQueue<T>);

impl<T> Drop for DoingGuard<'_, T> {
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

impl<T> DeferredQueue<T> {
    const fn new() -> Self {
        Self { items: Mutex::new(Vec::new()), count: AtomicU64::new(0), doing: AtomicBool::new(false) }
    }

    fn is_doing(&self) -> bool {
        self.doing.load(Ordering::Acquire)
    }

    fn decide(&self, on_sim: bool, active: bool, policy: DeferPolicy) -> DeferredAction {
        if !on_sim || !active {
            return DeferredAction::RunNow;
        }
        if self.is_doing() {
            return DeferredAction::RunNow;
        }
        match policy {
            DeferPolicy::DeferOnly | DeferPolicy::DeferOrCross { caller_matches: true } => DeferredAction::Defer,
            DeferPolicy::DeferOrCross { caller_matches: false } => DeferredAction::RunWithCrossing,
        }
    }

    fn push(&self, item: T) {
        self.items.lock().unwrap_or_else(|e| e.into_inner()).push(item);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    fn push_if_absent(&self, item: T, mut same: impl FnMut(&T) -> bool) {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        if !items.iter().any(&mut same) {
            items.push(item);
            self.count.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn take_for_execution(&self) -> Option<(Vec<T>, DoingGuard<'_, T>)> {
        let taken = std::mem::take(&mut *self.items.lock().unwrap_or_else(|e| e.into_inner()));
        if taken.is_empty() {
            return None;
        }
        self.doing.store(true, Ordering::Release);
        Some((taken, DoingGuard(self)))
    }

    fn logged(&self) -> u64 {
        self.count.swap(0, Ordering::Relaxed)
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
        Point::jump(MINIMAP, "48 8b c4 48 89 58 10", "the minimap drawn again", minimap_stub as *const () as usize, &MINIMAP_RESUME),
        Point::jump(MAP_MODE_SET, "48 89 5c 24 08 48 89 6c 24 10", "the map mode set", map_mode_stub as *const () as usize, &MAP_MODE_RESUME),
        Point::jump(PORT_MODEL, "48 8b c4 4c 89 40 18", "a port's model", port_model_stub as *const () as usize, &PORT_MODEL_RESUME),
        // call MAP_MODE_SET; call PORT_MODEL: the deferred callers, known by
        // where they return to.
        Point::keep(MAP_MODE_FROM_CAPITAL - 5, "e8 5c 7e e0 ff", "a moved capital's map mode set"),
        Point::keep(PORT_MODEL_FROM_TRADE - 5, "e8 9a eb ea 00", "a center of trade's port model"),
        Point::keep(PORT_MODEL_FROM_MARKERS_A - 5, "e8 49 1e 00 00", "a port's model in the markers update, first"),
        Point::keep(PORT_MODEL_FROM_MARKERS_B - 5, "e8 13 1e 00 00", "a port's model in the markers update, second"),
        Point::keep(PORT_MODEL_FROM_MARKERS_C - 5, "e8 03 1d 00 00", "a port's model in the markers update, third"),
        Point::keep(0x10b7e3a, "4c 8b 87 60 02 00 00", "a minimap's texture").uses(&[MINIMAP_TEXTURE]),
        Point::jump(
            MINIMAP_UPLOAD_CALL,
            "45 8b c5 ff 15 02 95 f1 00",
            "the minimap's texture uploaded",
            minimap_upload_stub as *const () as usize,
            &MINIMAP_UPLOAD_RESUME,
        )
        .uses(&[TEXTURE_UPLOAD_SLOT])
        .recorded(&MINIMAP_UPLOAD_AT),
        Point::keep(MINIMAP_UPLOAD_DONE, "48 8d 97 68 02 00 00", "the minimap's texture upload done"),
        Point::keep(0x10a8c91, "48 8b 85 98 16 00 00", "the map mode color texture").uses(&[MAP_COLORS_TEXTURE]),
        Point::jump(
            MAP_COLORS_UPLOAD_CALL,
            "49 8b ce ff 15 3b 86 f2 00",
            "the map mode color texture uploaded",
            map_colors_upload_stub as *const () as usize,
            &MAP_COLORS_UPLOAD_RESUME,
        )
        .uses(&[TEXTURE_UPLOAD_SLOT])
        .recorded(&MAP_COLORS_UPLOAD_AT),
        Point::keep(MAP_COLORS_UPLOAD_DONE, "39 5f 7c 7e 1d", "the map mode color texture upload done"),
        Point::replace(
            PROVINCE_MAP_UPLOAD_FN,
            "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 70",
            "a province map texture uploaded",
            province_map_upload as ProvinceMapUploadFn,
            &ORIGINAL_PROVINCE_MAP_UPLOAD,
        ),
        Point::keep(TEXTURE_UPLOAD_FN, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 60 48 8b 84 24 98 00 00", "the graphics back end's texture upload"),
        Point::replace(
            TEXTURE_DESC_FN,
            "48 85 c9 0f 84 38 01 00 00 53 48 83 ec 40 48 8b 09",
            "a texture's dimensions and format",
            get_texture_desc as TextureDescFn,
            &ORIGINAL_TEXTURE_DESC,
        ),
        Point::replace(
            TEXTURE_RELEASE_FN,
            "48 85 c9 74 63 53 48 83 ec 20 48 8b d9 48 89 7c 24 30",
            "a texture's Direct3D interfaces released",
            release_texture as TextureReleaseFn,
            &ORIGINAL_TEXTURE_RELEASE,
        ),
        Point::jump(OWNER_TOLD, "4c 8b c9 83 fa ff", "the map told of a province's new owner", owner_told_stub as *const () as usize, &OWNER_TOLD_RESUME),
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
        Point::jump(
            SAVE_POST_UI,
            "48 8b 0d 1c 3e d7 01",
            "post-save dialog hide and camera unlock",
            save_post_ui_stub as *const () as usize,
            &SAVE_POST_RESUME,
        )
        .uses(&[WORLD]),
        Point::keep(SAVE_POST_GOES_ON, "48 8b b9 00 1e 00 00 48 8b 17 48 8b cf ff 92 88 03 00 00 84 c0 74 22", "post-save interface load and in-game check")
            .uses(&[WORLD_INTERFACE, IDLER_IS_IN_GAME_SLOT]),
        Point::keep(
            0x5cc073,
            "48 8b 8f f0 12 00 00 48 83 c1 30 48 8b 11 ff 92 90 00 00 00 48 8b 87 00 12 00 00 c6 80 58 07 00 00 00",
            "post-save dialog hide and camera unlock body",
        )
        .uses(&[
            eu4_harmony_core_native::objects::campaign::map_manager::MENU,
            SAVE_DIALOG_GUI,
            SAVE_DIALOG_HIDE,
            super::IDLER_CAMERA,
            eu4_harmony_core_native::objects::camera::camera::LOCKED,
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
const WORLD_INTERFACE: usize = 0x1e00;
/// The graphical map told that a province changed owner (`0xa00598`,
/// `0xa0e734`): its map entry's flag `+0x13f8` gets bit 3 (`|= 8`), or every
/// entry's for -1, which the map's drawing reads. It answers nothing. Its
/// callers keep `r10` and `r11` across the call (`0xa0e748`, `0xa0e755`),
/// which the function does not touch, so it is entered through a stub that
/// keeps every register, and goes on at its third instruction.
const OWNER_TOLD: usize = 0x10af990;
const OWNER_TOLD_GOES_ON: usize = 0x10af996;
resume!(OWNER_TOLD_RESUME: OWNER_TOLD_GOES_ON_AT = OWNER_TOLD_GOES_ON);
/// The minimap drawn again (`0x10b6c50`: the minimap and a flag): its texture
/// made from `map/minimap_base.bmp` once and the countries' colors, which
/// the drawing draws. It answers nothing its callers read, and they call it
/// directly, so that it is entered through a stub that keeps every register,
/// and goes on at its third instruction. The in-game frame calls it before
/// its commands when the idler's `+0x33b` asks for it (`0x8143b5`–`0x8143eb`),
/// so that it held the frame back through the day that followed; the
/// interface's daily refresh calls it too (`0x833b7d`).
const MINIMAP: usize = 0x10b6c50;
/// The in-game idler's map mode set (`0x821ff0`, its slot `+0xc8`: the idler,
/// the map mode, two flags): the names made again, the colors asked for, the
/// windows that show the map mode told. Nearly a hundred places call it
/// directly, the interface's buttons among them, which read the map mode back;
/// a moved capital calls it from the provinces' code (`0xa1a18f`, which reads
/// nothing after it), in a day or in the commands' step, and only that call
/// is deferred, to the frame's preparation, known by where it returns to. It
/// is entered through a stub that keeps every register, and goes on at its
/// third instruction.
const MAP_MODE_SET: usize = eu4_harmony_core_native::objects::map_rva::REFRESH.rva();
const MAP_MODE_GOES_ON: usize = 0x821ffa;
const MAP_MODE_FROM_CAPITAL: usize = 0xa1a194;
resume!(MAP_MODE_RESUME: MAP_MODE_GOES_ON_AT = MAP_MODE_GOES_ON);
/// A port's model on the map (`0x13238b0`: the province's entry of the
/// graphical map's, the province, the graphical map, a flag), made, moved or
/// let go. The map's markers' update calls it (`0x1321880`); the center of
/// trade's update does (`0x474d11`, which reads nothing after it), in a day
/// or in the commands' step, and only that call is deferred, known by where
/// it returns to. Entered through a stub that keeps every register, going on
/// at its third instruction.
const PORT_MODEL: usize = 0x13238b0;
const PORT_MODEL_GOES_ON: usize = 0x13238b7;
const PORT_MODEL_FROM_TRADE: usize = 0x474d16;
/// Calls to `PORT_MODEL` inside the map's markers update (`0x1321880`), which
/// runs on the main thread during the frame update while already holding the
/// presentation lock right before `frame_draws`. They are part of the update
/// itself, not a crossing.
const PORT_MODEL_FROM_MARKERS_A: usize = 0x1321a67;
const PORT_MODEL_FROM_MARKERS_B: usize = 0x1321a9d;
const PORT_MODEL_FROM_MARKERS_C: usize = 0x1321bad;
resume!(PORT_MODEL_RESUME: PORT_MODEL_GOES_ON_AT = PORT_MODEL_GOES_ON);
const MINIMAP_GOES_ON: usize = 0x10b6c57;
resume!(MINIMAP_RESUME: MINIMAP_GOES_ON_AT = MINIMAP_GOES_ON);
/// Direct3D 9 texture uploads via `[0x1fd1378]` (`0x16d7e70`, 4-byte RGBA
/// upload through `D3DXLoadSurfaceFromMemory`). Running these uploads on the
/// main thread while the drawing thread is inside `Present` blocks on
/// Direct3D 9's internal device critical section; capturing the CPU pixel
/// buffers and flushing them on the drawing thread before drawing removes that
/// lock stall without racing on world state:
/// - `0x10b7e6d` in `0x10b6c50` (`eu3minimap.cpp`): minimap texture (`[minimap + 0x260]`).
/// - `0x10a8d34` in `0x10a8c30` (`pdxmaptexturegeneration.cpp`): map-mode color texture (`[pdxmap + 0x1698]`).
/// - `0x12ef4e0` (`pdxmaptexturegeneration.cpp`): province color & stripe textures (`*slot_ptr`), replaced at entry when `*slot_ptr` is already created.
const MINIMAP_TEXTURE: usize = 0x260;
const MINIMAP_UPLOAD_CALL: usize = 0x10b7e6d;
const MINIMAP_UPLOAD_DONE: usize = 0x10b7ea0;
const MAP_COLORS_TEXTURE: usize = 0x1698;
const MAP_COLORS_UPLOAD_CALL: usize = 0x10a8d34;
const MAP_COLORS_UPLOAD_DONE: usize = 0x10a8d3d;
const PROVINCE_MAP_UPLOAD_FN: usize = 0x12ef4e0;
type ProvinceMapUploadFn = unsafe extern "C" fn(usize, usize, usize, u32, u32);
static ORIGINAL_PROVINCE_MAP_UPLOAD: Function<ProvinceMapUploadFn> = Function::new();
const TEXTURE_UPLOAD_SLOT: usize = 0x1fd1378;
const TEXTURE_UPLOAD_FN: usize = 0x16d7e70;
resume!(MINIMAP_UPLOAD_RESUME: MINIMAP_UPLOAD_DONE_AT = MINIMAP_UPLOAD_DONE);
static MINIMAP_UPLOAD_AT: AtomicUsize = AtomicUsize::new(0);
resume!(MAP_COLORS_UPLOAD_RESUME: MAP_COLORS_UPLOAD_DONE_AT = MAP_COLORS_UPLOAD_DONE);
static MAP_COLORS_UPLOAD_AT: AtomicUsize = AtomicUsize::new(0);

/// `0x16d7f30(wrapper, out[4])` calls `IDirect3DTexture9::GetLevelDesc(0)` to
/// read the immutable `(width, height, format, bpp)` of a texture, blocking on
/// Direct3D 9's device critical section whenever the drawing thread is inside
/// `Present`. Caching by `(wrapper, *wrapper)` and evicting in `0x16d8080`
/// (the single back-end function that releases `*wrapper`) plus device reset
/// removes those repeated lock stalls cleanly.
const TEXTURE_DESC_FN: usize = 0x16d7f30;
const TEXTURE_RELEASE_FN: usize = 0x16d8080;
type TextureDescFn = unsafe extern "C" fn(usize, *mut u32);
type TextureReleaseFn = unsafe extern "C" fn(usize);
static ORIGINAL_TEXTURE_DESC: Function<TextureDescFn> = Function::new();
static ORIGINAL_TEXTURE_RELEASE: Function<TextureReleaseFn> = Function::new();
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
resume!(SAVE_POST_RESUME: SAVE_POST_GOES_ON_AT = SAVE_POST_GOES_ON, SAVE_POST_SKIP_AT = SAVE_POST_SKIP);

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
const WORLD_OBSERVER_MODE: u8 = 7;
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
/// Byte size of `CEventScope` (`event_window::PENDING - event_window::SCOPE`).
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
/// next application frame, before its update (docs/plans/README.md#drawing,
/// C2). Until then the drawing thread draws on, as nothing changed.
enum Deferred {
    MapText { idler: usize, province: u32, kind: Vec<u8>, text: Vec<u8>, number: usize, last: usize },
    DailyRefresh { interface: usize },
    MonthlyRefresh { interface: usize },
    OwnerTold { map: usize, province: i32 },
    Minimap { idler: usize, minimap: usize, flag: u32 },
    MapMode { idler: usize, mode: u32, first: u32, second: u32 },
    PortModel { entry: usize, province: usize, map: usize, flag: u32 },
    SaveErrorPopup { code: u32 },
    SavePostUi { interface: usize },
    MessageDispatch { interface: usize, handler: usize, message: DeferredMessage },
    ShowEvent { idler: usize, event: usize, scope: DeferredEventScope, pending_id: u32, opens_window: bool },
}

static DEFERRED: DeferredQueue<Deferred> = DeferredQueue::new();
/// Mesh object deletions (`0x153e560`) deferred until after the next in-game
/// update (`0x10a6d00`) has removed their pointers from map marker lists.
static MESH_FREES: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());

fn defer(call: Deferred) {
    DEFERRED.push(call);
}

/// How many calls were deferred since the last log.
pub(super) fn logged() -> u64 {
    DEFERRED.logged()
}

fn has_deferred_events_in(queue: &DeferredQueue<Deferred>) -> bool {
    queue
        .items
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|d| matches!(d, Deferred::ShowEvent { opens_window: true, pending_id, .. } if *pending_id != 0))
}

/// Whether at least one simulation-deferred event (`0x828c00`) is waiting to
/// open a `CEventWindow` on the OS main thread at frame preparation.
pub(super) fn has_deferred_events() -> bool {
    has_deferred_events_in(&DEFERRED)
}

/// Whether simulation-side deferrals are active. Both the simulation thread and
/// game worker threads running a parallel stage (`on_sim_work()`) enter the
/// queue, so this stays active throughout a running day even if a mid-day L2
/// yield falls back to an inline draw and clears `FRAMES`.
fn defer_active() -> bool {
    drawing_on()
}

/// Whether a call from the simulation side waits for the OS main thread's next
/// full frame turn. `on_sim_work()` already checks `drawing_on()`.
fn deferring() -> bool {
    let active = on_sim_work();
    DEFERRED.decide(active, active, DeferPolicy::DeferOnly) == DeferredAction::Defer
}

/// Decides a call that may either be deferred to the OS main thread's next
/// full frame turn or cross immediately when called from another site on the
/// simulation side. `on_sim_work()` already checks `drawing_on()`.
fn defer_or_cross(caller_matches: bool, crossing_at: usize) -> bool {
    let active = on_sim_work();
    match DEFERRED.decide(active, active, DeferPolicy::DeferOrCross { caller_matches }) {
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
#[called_by_game]
extern "C" fn owner_told(map: usize, province: i32) -> bool {
    if !deferring() {
        return false;
    }
    DEFERRED.push_if_absent(Deferred::OwnerTold { map, province }, |d| matches!(d, Deferred::OwnerTold { map: m, province: p } if *m == map && *p == province));
    true
}

#[unsafe(naked)]
extern "C" fn owner_told_stub() {
    std::arch::naked_asm!(
        call_rust!(call owner_told => bool),
        "jne 2f",
        "mov r9, rcx",
        "cmp edx, -1",
        "jmp qword ptr [rip + {goes_on}]",
        "2:",
        "ret",
        owner_told = sym owner_told,
        goes_on = sym OWNER_TOLD_GOES_ON_AT,
    );
}

/// Whether the minimap's drawing waits for the next frame; once for each
/// minimap and flag in a frame.
#[called_by_game]
extern "C" fn minimap(minimap: usize, flag: u32) -> bool {
    if !defer_or_cross(true, MINIMAP) {
        return false;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let idler = m.ptr(m.at(APP)).and_then(|app| m.ptr(app + APP_IDLER)).unwrap_or(0);
    let flag = flag & 0xff;
    let due = Deferred::Minimap { idler, minimap, flag };
    DEFERRED.push_if_absent(due, |d| matches!(d, Deferred::Minimap { minimap: m, flag: f, .. } if *m == minimap && *f == flag));
    true
}

/// Whether the map mode's set waits for the next frame: from a moved capital.
#[called_by_game]
extern "C" fn map_mode_set(idler: usize, mode: u32, first: u32, second: u32, from: usize) -> bool {
    if !defer_or_cross(from == eu4_harmony_core_native::hooked_memory().at(MAP_MODE_FROM_CAPITAL), MAP_MODE_SET) {
        return false;
    }
    defer(Deferred::MapMode { idler, mode, first: first & 0xff, second: second & 0xff });
    true
}

#[unsafe(naked)]
extern "C" fn map_mode_stub() {
    std::arch::naked_asm!(
        call_rust!("mov rax, qword ptr [rbp + 8]", "mov qword ptr [rsp + 0x20], rax", call map_mode_set => bool),
        "jne 2f",
        "mov qword ptr [rsp + 8], rbx",
        "mov qword ptr [rsp + 0x10], rbp",
        "jmp qword ptr [rip + {goes_on}]",
        "2:",
        "ret",
        map_mode_set = sym map_mode_set,
        goes_on = sym MAP_MODE_GOES_ON_AT,
    );
}

/// Whether a port's model waits for the next frame: from the center of
/// trade's update. Calls from the map's markers update (`0x1321880`) run
/// inline without crossing since that update already owns the presentation
/// lock immediately before `frame_draws`.
#[called_by_game]
extern "C" fn port_model(entry: usize, province: usize, map: usize, flag: u32, from: usize) -> bool {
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

/// Latest CPU pixel buffers staged by the main thread for upload on the
/// drawing thread before its next frame, coalesced by owner `slot_ptr` (the
/// address holding the game's `GfxTexture*`), plus recycled pixel buffers so
/// steady-state frames do not allocate.
struct PendingTexture {
    slot_ptr: usize,
    renderer: usize,
    texture: usize,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

struct TextureUpload {
    slot_ptr: usize,
    renderer: usize,
    pixels: usize,
    width: u32,
    height: u32,
    texture: usize,
}

struct PendingTextures {
    staged: Vec<PendingTexture>,
    recycle: Vec<Vec<u8>>,
}

impl PendingTextures {
    const fn new() -> Self {
        Self { staged: Vec::new(), recycle: Vec::new() }
    }

    fn take_buffer(&mut self, len: usize) -> Vec<u8> {
        // Prefer the smallest recycled buffer that already fits `len`, else any recycled buffer.
        let best = self
            .recycle
            .iter()
            .enumerate()
            .filter(|(_, b)| b.capacity() >= len)
            .min_by_key(|(_, b)| b.capacity())
            .map(|(i, _)| i)
            .or_else(|| (!self.recycle.is_empty()).then_some(0));
        let mut buf = best.map_or_else(Vec::new, |i| self.recycle.swap_remove(i));
        buf.resize(len, 0);
        buf
    }

    fn return_buffer(&mut self, buf: Vec<u8>) {
        if self.recycle.len() < 8 {
            self.recycle.push(buf);
        }
    }

    fn evict_slot(&mut self, slot_ptr: usize) {
        if let Some(idx) = self.staged.iter().position(|p| p.slot_ptr == slot_ptr) {
            let old = self.staged.swap_remove(idx);
            self.return_buffer(old.pixels);
        }
    }

    fn stage(&mut self, m: &Memory, upload: TextureUpload) -> Result<bool, &'static str> {
        if !m.ptr(upload.slot_ptr).is_ok_and(|t| t == upload.texture) {
            return Err("slot pointer does not hold texture");
        }
        let len = (upload.width as usize) * (upload.height as usize) * 4;
        if let Some(idx) = self.staged.iter().position(|p| p.slot_ptr == upload.slot_ptr) {
            let mut buf = self.take_buffer(len);
            if let Err(e) = m.read_into(upload.pixels, &mut buf) {
                log_once!("drawing deferred: cannot read replacement texture pixels at {:#x} ({}x{}): {e}", upload.pixels, upload.width, upload.height);
                self.return_buffer(buf);
                let old = self.staged.swap_remove(idx);
                self.return_buffer(old.pixels);
                return Ok(false);
            }
            let existing = &mut self.staged[idx];
            let old_buf = std::mem::replace(&mut existing.pixels, buf);
            existing.renderer = upload.renderer;
            existing.texture = upload.texture;
            existing.width = upload.width;
            existing.height = upload.height;
            self.return_buffer(old_buf);
            return Ok(true);
        }
        let mut buf = self.take_buffer(len);
        if let Err(e) = m.read_into(upload.pixels, &mut buf) {
            log_once!("drawing deferred: cannot read texture pixels at {:#x} ({}x{}): {e}", upload.pixels, upload.width, upload.height);
            self.return_buffer(buf);
            return Ok(false);
        }
        self.staged.push(PendingTexture {
            slot_ptr: upload.slot_ptr,
            renderer: upload.renderer,
            texture: upload.texture,
            width: upload.width,
            height: upload.height,
            pixels: buf,
        });
        Ok(true)
    }
}

static PENDING_TEXTURES: Mutex<PendingTextures> = Mutex::new(PendingTextures::new());
static SLOT_MISMATCH_LOGGED: AtomicBool = AtomicBool::new(false);

fn defer_texture_upload_inner(slot_ptr: usize, renderer: usize, pixels: usize, width: u32, height: u32, texture: usize) -> bool {
    if !on_sim_work() || slot_ptr == 0 || renderer == 0 || pixels == 0 || texture == 0 || width == 0 || height == 0 || width > 8192 || height > 8192 {
        // When falling back to a direct main-thread GPU upload (for example
        // during `S_PRESENT_OCCLUDED` fallback), evict any older staged upload
        // for the same slot so recovery cannot overwrite newer pixels.
        if slot_ptr != 0 && on_main() {
            PENDING_TEXTURES.lock().unwrap_or_else(|e| e.into_inner()).evict_slot(slot_ptr);
        }
        return false;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let staged = {
        let mut state = PENDING_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
        state.stage(&m, TextureUpload { slot_ptr, renderer, pixels, width, height, texture })
    };
    match staged {
        Ok(staged) => staged,
        Err(reason) => {
            eu4_harmony_core_base::broken_invariant(
                &SLOT_MISMATCH_LOGGED,
                format_args!("drawing texture upload ({reason}): slot={slot_ptr:#x} texture={texture:#x}"),
            );
            false
        }
    }
}

#[called_by_game]
extern "C" fn defer_texture_upload(slot_ptr: usize, renderer: usize, pixels: usize, width: u32, height: u32, texture: usize) -> bool {
    defer_texture_upload_inner(slot_ptr, renderer, pixels, width, height, texture)
}

#[called_by_game]
unsafe extern "C" fn province_map_upload(renderer: usize, slot_ptr: usize, pixels: usize, width: u32, height: u32) {
    if slot_ptr != 0 {
        let texture = unsafe { *(slot_ptr as *const usize) };
        if texture != 0 && defer_texture_upload_inner(slot_ptr, renderer, pixels, width, height, texture) {
            return;
        }
    }
    unsafe { ORIGINAL_PROVINCE_MAP_UPLOAD.get()(renderer, slot_ptr, pixels, width, height) };
}

#[unsafe(naked)]
extern "C" fn minimap_upload_stub() {
    std::arch::naked_asm!(
        call_rust!(
            "mov qword ptr [rsp + 0x28], r8",
            "mov dword ptr [rsp + 0x20], r9d",
            "mov r9d, r13d",
            "mov r8, rdx",
            "mov rdx, rcx",
            "lea rcx, [rdi + {slot_off}]",
            call defer_texture_upload => bool
        ),
        "jne 2f",
        "mov r8d, r13d",
        "mov rax, qword ptr [rip + {at}]",
        "add rax, {to_slot}",
        "call qword ptr [rax]",
        "2:",
        "jmp qword ptr [rip + {done}]",
        slot_off = const MINIMAP_TEXTURE,
        defer_texture_upload = sym defer_texture_upload,
        at = sym MINIMAP_UPLOAD_AT,
        to_slot = const TEXTURE_UPLOAD_SLOT - MINIMAP_UPLOAD_CALL,
        done = sym MINIMAP_UPLOAD_DONE_AT,
    );
}

#[unsafe(naked)]
extern "C" fn map_colors_upload_stub() {
    std::arch::naked_asm!(
        // `call_rust!` saves the game's `rbp` (`pdxmap`) at `[rbp]` before setting
        // up its own frame pointer, so dereference `[rbp]` for `slot_ptr`.
        call_rust!(
            "mov qword ptr [rsp + 0x28], rax",
            "mov dword ptr [rsp + 0x20], r9d",
            "mov r9d, r10d",
            "mov r8, r11",
            "mov rdx, r14",
            "mov rcx, qword ptr [rbp]",
            "add rcx, {slot_off}",
            call defer_texture_upload => bool
        ),
        "jne 2f",
        "mov rcx, r14",
        "mov rax, qword ptr [rip + {at}]",
        "add rax, {to_slot}",
        "call qword ptr [rax]",
        "2:",
        "jmp qword ptr [rip + {done}]",
        slot_off = const MAP_COLORS_TEXTURE,
        defer_texture_upload = sym defer_texture_upload,
        at = sym MAP_COLORS_UPLOAD_AT,
        to_slot = const TEXTURE_UPLOAD_SLOT - MAP_COLORS_UPLOAD_CALL,
        done = sym MAP_COLORS_UPLOAD_DONE_AT,
    );
}

/// Uploads all staged RGBA texture pixel buffers into Direct3D 9. Called on
/// the drawing thread under the presentation lock (outside `Present`), or on
/// the main thread immediately before inline fallback drawing once `Present`
/// has returned.
pub(super) fn flush_textures(m: &Memory) {
    let pending = {
        let mut state = PENDING_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
        if state.staged.is_empty() {
            return;
        }
        std::mem::take(&mut state.staged)
    };
    type UploadTexture = unsafe extern "C" fn(usize, *const u8, u32, u32, u32, usize);
    let upload: UploadTexture = unsafe { std::mem::transmute(m.at(TEXTURE_UPLOAD_FN)) };
    for item in &pending {
        if m.ptr(item.slot_ptr).is_ok_and(|t| t == item.texture) {
            unsafe { upload(item.renderer, item.pixels.as_ptr(), item.width, item.height, 4, item.texture) };
        }
    }
    let mut state = PENDING_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    for item in pending {
        state.return_buffer(item.pixels);
    }
}

/// Discards any staged texture uploads on idler switch, shutdown, or device reset.
pub(super) fn clear_textures() {
    let mut state = PENDING_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    let old = std::mem::take(&mut state.staged);
    for item in old {
        state.return_buffer(item.pixels);
    }
}

/// Cached immutable level-0 descriptor returned by `0x16d7f30`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CachedTexDesc {
    width: u32,
    height: u32,
    format_and_bpp: Option<(u32, u32)>,
}

static TEX_DESC_CACHE: std::sync::LazyLock<RwLock<HashMap<(usize, usize), CachedTexDesc>>> = std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));
static TEX_DESC_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Clears cached texture descriptors (called before Direct3D device reset and
/// on idler switches).
pub(super) fn clear_texture_desc_cache() {
    TEX_DESC_GEN.fetch_add(1, Ordering::AcqRel);
    TEX_DESC_CACHE.write().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Evicts cached texture descriptors matching `wrapper` or `d3d_tex`, called
/// from `0x16d8080` and whenever framework code replaces `*wrapper` directly.
pub(super) fn evict_texture_desc(wrapper: usize, d3d_tex: usize) {
    if wrapper == 0 && d3d_tex == 0 {
        return;
    }
    TEX_DESC_GEN.fetch_add(1, Ordering::AcqRel);
    let mut cache = TEX_DESC_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if wrapper != 0 && d3d_tex != 0 {
        cache.remove(&(wrapper, d3d_tex));
    }
    cache.retain(|&(w, t), _| (wrapper == 0 || w != wrapper) && (d3d_tex == 0 || t != d3d_tex));
}

fn cache_texture_desc_if_fresh(key: (usize, usize), desc: CachedTexDesc, generation: u64, current_d3d_tex: impl FnOnce() -> usize) -> bool {
    if desc.width == 0 || desc.height == 0 {
        return false;
    }
    let mut cache = TEX_DESC_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if TEX_DESC_GEN.load(Ordering::Acquire) != generation || current_d3d_tex() != key.1 {
        return false;
    }
    cache.insert(key, desc);
    true
}

#[called_by_game]
unsafe extern "C" fn get_texture_desc(wrapper: usize, out: *mut u32) {
    if wrapper == 0 || out.is_null() {
        return;
    }
    let generation = TEX_DESC_GEN.load(Ordering::Acquire);
    let d3d_tex = unsafe { *(wrapper as *const usize) };
    if d3d_tex == 0 {
        return;
    }
    let key = (wrapper, d3d_tex);
    if let Some(desc) = TEX_DESC_CACHE.read().unwrap_or_else(|e| e.into_inner()).get(&key).copied() {
        unsafe {
            *out = desc.width;
            *out.add(1) = desc.height;
            if let Some((fmt, bpp)) = desc.format_and_bpp {
                *out.add(2) = fmt;
                *out.add(3) = bpp;
            }
        }
        return;
    }
    if on_sim_work() {
        super::crossings::renderer_crossing(eu4_harmony_core_native::hooked_memory().at(TEXTURE_DESC_FN));
    }
    const UNSET: u32 = u32::MAX;
    let mut probe = [0u32, 0u32, UNSET, UNSET];
    unsafe { ORIGINAL_TEXTURE_DESC.get()(wrapper, probe.as_mut_ptr()) };
    let desc = CachedTexDesc { width: probe[0], height: probe[1], format_and_bpp: (probe[2] != UNSET).then_some((probe[2], probe[3])) };
    unsafe {
        *out = desc.width;
        *out.add(1) = desc.height;
        if let Some((fmt, bpp)) = desc.format_and_bpp {
            *out.add(2) = fmt;
            *out.add(3) = bpp;
        }
    }
    cache_texture_desc_if_fresh(key, desc, generation, || unsafe { *(wrapper as *const usize) });
}

#[called_by_game]
unsafe extern "C" fn release_texture(wrapper: usize) {
    let d3d_tex = if wrapper != 0 { unsafe { *(wrapper as *const usize) } } else { 0 };
    if wrapper != 0 {
        evict_texture_desc(wrapper, d3d_tex);
    }
    unsafe { ORIGINAL_TEXTURE_RELEASE.get()(wrapper) };
    if wrapper != 0 {
        // Evict again after `*wrapper` has been updated/cleared so a concurrent
        // `get_texture_desc` that raced before release cannot repopulate a stale entry.
        evict_texture_desc(wrapper, d3d_tex);
    }
}

#[unsafe(naked)]
extern "C" fn port_model_stub() {
    std::arch::naked_asm!(
        call_rust!("mov rax, qword ptr [rbp + 8]", "mov qword ptr [rsp + 0x20], rax", call port_model => bool),
        "jne 2f",
        "mov rax, rsp",
        "mov qword ptr [rax + 0x18], r8",
        "jmp qword ptr [rip + {goes_on}]",
        "2:",
        "ret",
        port_model = sym port_model,
        goes_on = sym PORT_MODEL_GOES_ON_AT,
    );
}

#[unsafe(naked)]
extern "C" fn minimap_stub() {
    std::arch::naked_asm!(
        call_rust!(call minimap => bool),
        "jne 2f",
        "mov rax, rsp",
        "mov qword ptr [rax + 0x10], rbx",
        "jmp qword ptr [rip + {goes_on}]",
        "2:",
        "ret",
        minimap = sym minimap,
        goes_on = sym MINIMAP_GOES_ON_AT,
    );
}

/// A mesh object freed waits until after the next in-game update (`0x10a6d00`)
/// has removed its pointer from the map's marker lists (both when freed on the
/// simulation thread and when freed during [`done`] replay before `0x10a6d00`).
#[called_by_game]
unsafe extern "C" fn mesh_let_go(mesh: usize, free: u32) -> usize {
    if free & 1 != 0 && (on_sim_work() || (defer_active() && DEFERRED.is_doing())) {
        MESH_FREES.lock().unwrap_or_else(|e| e.into_inner()).push((mesh, free));
        return mesh;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    super::crossings::mesh_let_go(m.at(MESH_LET_GO));
    unsafe { ORIGINAL_MESH_LET_GO.get()(mesh, free) }
}

/// Frees deferred mesh objects after the in-game update (`0x10a6d00`) has
/// dropped their pointers from map marker lists, or during quiesce/shutdown.
pub(super) fn free_meshes() {
    let freed = {
        let mut queue = MESH_FREES.lock().unwrap_or_else(|e| e.into_inner());
        if queue.is_empty() {
            return;
        }
        std::mem::take(&mut *queue)
    };
    for (mesh, free) in freed {
        unsafe { ORIGINAL_MESH_LET_GO.get()(mesh, free) };
    }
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
    let world = m.ptr(m.at(WORLD)).ok().filter(|&w| w != 0)?;
    if m.u8(world + WORLD_OBSERVER_STATE).ok()? == WORLD_OBSERVER_MODE {
        return None;
    }
    let interface = m.ptr(world + WORLD_INTERFACE).ok().filter(|&i| i != 0)?;
    if m.u8(handler + MESSAGE_HANDLER_ENABLED).ok()? == 0 || m.u8(world + WORLD_MESSAGES_ACTIVE).ok()? == 0 {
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
        let world = m.ptr(m.at(WORLD)).unwrap_or(0);
        if world != 0 {
            if m.u8(world + WORLD_MESSAGES_ACTIVE).unwrap_or(1) == 0 {
                // Matches `0x828c20`: `ShowEvent` returns without building a
                // window when `world + 0x74e0 == 0`.
                return;
            }
            let opens_window = m.u8(world + WORLD_EVENT_WINDOW_OPEN).unwrap_or(1) != 0;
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

#[called_by_game]
extern "C" fn save_post_ui() -> usize {
    let m = eu4_harmony_core_native::hooked_memory();
    let world = m.ptr(m.at(WORLD)).unwrap_or(0);
    if deferring() {
        let interface = if world != 0 { m.ptr(world + WORLD_INTERFACE).unwrap_or(0) } else { 0 };
        if interface != 0 {
            DEFERRED.push_if_absent(Deferred::SavePostUi { interface }, |d| matches!(d, Deferred::SavePostUi { interface: i } if *i == interface));
        }
        return 0;
    }
    world
}

#[unsafe(naked)]
extern "C" fn save_post_ui_stub() {
    std::arch::naked_asm!(
        call_rust!(call save_post_ui -> rcx),
        "test rcx, rcx",
        "je 2f",
        "jmp qword ptr [rip + {goes_on}]",
        "2:",
        "jmp qword ptr [rip + {skip}]",
        save_post_ui = sym save_post_ui,
        goes_on = sym SAVE_POST_GOES_ON_AT,
        skip = sym SAVE_POST_SKIP_AT,
    );
}

/// Discards any queued deferred calls without invoking game callbacks (for
/// process shutdown where game objects may already be tearing down), dropping
/// owned `DeferredMessage` and `DeferredEventScope` buffers cleanly.
pub(super) fn discard() {
    let _ = DEFERRED.take_for_execution();
}

/// The calls deferred, done as the game would have done them, by the main
/// thread holding the lock: as a frame is prepared, after its update, and
/// before the idler is switched or the game quits. Those whose idler,
/// interface or map has gone since are left out; every mesh object is let go.
pub(super) fn done(m: &Memory) {
    let Some((deferred, _doing)) = DEFERRED.take_for_execution() else {
        return;
    };
    let idler = match m.ptr(m.at(APP)).and_then(|app| m.ptr(app + APP_IDLER)) {
        Ok(v) => v,
        Err(e) => {
            log_once!("drawing deferred: cannot read current idler in done(): {e}");
            0
        }
    };
    let interface = match m.ptr(m.at(WORLD)).and_then(|world| m.ptr(world + WORLD_INTERFACE)) {
        Ok(v) => v,
        Err(e) => {
            log_once!("drawing deferred: cannot read current interface in done(): {e}");
            0
        }
    };
    let map = match m.ptr(m.at(APP)).and_then(|app| m.ptr(app + APP_MAP)) {
        Ok(v) => v,
        Err(e) => {
            log_once!("drawing deferred: cannot read current map in done(): {e}");
            0
        }
    };
    for d in deferred {
        match d {
            Deferred::MapText { idler: of, province, kind, text, number, last } if of == idler => unsafe {
                // Made as the game makes them, for the call to destroy.
                let (mut kind_s, mut text_s) = (game_string::empty(), game_string::empty());
                let (kind_at, text_at) = (kind_s.as_mut_ptr() as usize, text_s.as_mut_ptr() as usize);
                game_string::append(kind_at, &kind);
                game_string::append(text_at, &text);
                ORIGINAL_MAP_TEXT.get()(of, province, kind_at, text_at, number, last);
            },
            Deferred::OwnerTold { map: of, province } if of == map => unsafe {
                let told: unsafe extern "C" fn(usize, i32) = std::mem::transmute(m.at(OWNER_TOLD));
                told(of, province);
            },
            Deferred::DailyRefresh { interface: of } if of == interface => unsafe {
                ORIGINAL_DAILY_REFRESH.get()(of);
            },
            Deferred::MonthlyRefresh { interface: of } if of == interface => unsafe {
                ORIGINAL_MONTHLY_REFRESH.get()(of);
            },
            Deferred::Minimap { idler: of, minimap, flag } if of == idler => unsafe {
                let draw: unsafe extern "C" fn(usize, u32) = std::mem::transmute(m.at(MINIMAP));
                draw(minimap, flag);
            },
            Deferred::MapMode { idler: of, mode, first, second } if of == idler => unsafe {
                let set: unsafe extern "C" fn(usize, u32, u32, u32) = std::mem::transmute(m.at(MAP_MODE_SET));
                set(of, mode, first, second);
            },
            Deferred::PortModel { entry, province, map: of, flag } if of == map => unsafe {
                let model: unsafe extern "C" fn(usize, usize, usize, u32) = std::mem::transmute(m.at(PORT_MODEL));
                model(entry, province, of, flag);
            },
            Deferred::SaveErrorPopup { code } if interface != 0 => unsafe {
                ORIGINAL_SAVE_ERROR_POPUP.get()(code);
            },
            Deferred::SavePostUi { interface: of } if of == interface => {
                if let Ok(is_in_game_fn) = m.vslot(of, IDLER_IS_IN_GAME_SLOT) {
                    if m.call(is_in_game_fn, &[of]).is_ok_and(|r| (r as u8) != 0) {
                        if let Some(dialog) = m.ptr(of + eu4_harmony_core_native::objects::campaign::map_manager::MENU).ok().filter(|&p| p != 0) {
                            let elem = dialog + SAVE_DIALOG_GUI;
                            if let Ok(hide_fn) = m.vslot(elem, SAVE_DIALOG_HIDE) {
                                let _ = m.call(hide_fn, &[elem]);
                            }
                        }
                        if let Some(camera) = m.ptr(of + super::IDLER_CAMERA).ok().filter(|&p| p != 0) {
                            let _ = m.write(camera + eu4_harmony_core_native::objects::camera::camera::LOCKED, &[0]);
                        }
                    }
                }
            }
            Deferred::MessageDispatch { interface: of, handler, mut message } if of == interface => {
                let (msg_ptr, action_ptr) = message.take_for_dispatch();
                unsafe { ORIGINAL_MESSAGE_DISPATCH.get()(handler, msg_ptr, action_ptr) };
            }
            Deferred::ShowEvent { idler: of, event, scope, pending_id, .. } if of == idler && of == interface => unsafe {
                ORIGINAL_SHOW_EVENT.get()(of, event, scope.scope_ptr(), pending_id);
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_queue_deduplicates_and_resets_doing_even_on_unwind() {
        let queue: DeferredQueue<(usize, u32)> = DeferredQueue::new();
        queue.push_if_absent((10, 1), |x| *x == (10, 1));
        queue.push_if_absent((10, 1), |x| *x == (10, 1));
        queue.push_if_absent((10, 2), |x| *x == (10, 2));
        assert_eq!(queue.logged(), 2);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (items, _guard) = queue.take_for_execution().unwrap();
            assert_eq!(items.len(), 2);
            assert!(queue.is_doing());
            panic!("simulated unwind during deferred execution");
        }));
        assert!(result.is_err());
        assert!(!queue.is_doing(), "RAII guard must clear `doing` on unwind");
        assert!(queue.take_for_execution().is_none());
    }

    #[test]
    fn deferred_policy_runs_inline_during_replay_without_spurious_crossings() {
        let queue: DeferredQueue<u32> = DeferredQueue::new();
        assert_eq!(queue.decide(true, false, DeferPolicy::DeferOnly), DeferredAction::RunNow);
        assert_eq!(queue.decide(true, false, DeferPolicy::DeferOrCross { caller_matches: false }), DeferredAction::RunNow);

        assert_eq!(queue.decide(true, true, DeferPolicy::DeferOnly), DeferredAction::Defer);
        assert_eq!(queue.decide(true, true, DeferPolicy::DeferOrCross { caller_matches: true }), DeferredAction::Defer);
        assert_eq!(queue.decide(true, true, DeferPolicy::DeferOrCross { caller_matches: false }), DeferredAction::RunWithCrossing);

        queue.push(1);
        let (_items, _guard) = queue.take_for_execution().unwrap();
        assert_eq!(queue.decide(true, true, DeferPolicy::DeferOnly), DeferredAction::RunNow);
        assert_eq!(queue.decide(true, true, DeferPolicy::DeferOrCross { caller_matches: true }), DeferredAction::RunNow);
        assert_eq!(queue.decide(true, true, DeferPolicy::DeferOrCross { caller_matches: false }), DeferredAction::RunNow);
    }

    #[test]
    fn pending_textures_rejects_mismatched_slot_and_coalesces_matching_uploads() {
        let m = Memory { base: 0 };
        let mut pending = PendingTextures::new();
        let tex_a: usize = 0x1111_2222;
        let tex_b: usize = 0x3333_4444;
        let wrong_slot: usize = 0xdead_beef;
        let pixels_1: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
        let pixels_2: [u8; 8] = [9, 10, 11, 12, 13, 14, 15, 16];

        // A wrong slot_ptr (such as reading call_rust!'s frame pointer instead of the
        // game's saved rbp) must be rejected instead of staging an upload that
        // flush_textures would silently drop.
        assert!(pending
            .stage(
                &m,
                TextureUpload {
                    slot_ptr: &wrong_slot as *const usize as usize,
                    renderer: 1,
                    pixels: pixels_1.as_ptr() as usize,
                    width: 2,
                    height: 1,
                    texture: tex_a
                }
            )
            .is_err());
        assert!(pending.staged.is_empty());

        // Matching slots stage cleanly, coalesce by slot_ptr, and keep distinct slots separate.
        assert_eq!(
            pending.stage(
                &m,
                TextureUpload {
                    slot_ptr: &tex_a as *const usize as usize,
                    renderer: 1,
                    pixels: pixels_1.as_ptr() as usize,
                    width: 2,
                    height: 1,
                    texture: tex_a
                }
            ),
            Ok(true)
        );
        assert_eq!(
            pending.stage(
                &m,
                TextureUpload {
                    slot_ptr: &tex_a as *const usize as usize,
                    renderer: 2,
                    pixels: pixels_2.as_ptr() as usize,
                    width: 2,
                    height: 1,
                    texture: tex_a
                }
            ),
            Ok(true)
        );
        assert_eq!(
            pending.stage(
                &m,
                TextureUpload {
                    slot_ptr: &tex_b as *const usize as usize,
                    renderer: 3,
                    pixels: pixels_1.as_ptr() as usize,
                    width: 2,
                    height: 1,
                    texture: tex_b
                }
            ),
            Ok(true)
        );
        assert_eq!(pending.staged.len(), 2);
        assert_eq!(pending.staged[0].renderer, 2);
        assert_eq!(pending.staged[0].pixels, pixels_2);
        assert_eq!(pending.staged[1].slot_ptr, &tex_b as *const usize as usize);
        assert_eq!(pending.staged[1].pixels, pixels_1);
    }

    extern "C" fn capture_slot(slot_ptr: usize) -> usize {
        slot_ptr
    }

    #[unsafe(naked)]
    extern "C" fn map_colors_rbp_slot_probe(_game_rbp: usize) -> usize {
        std::arch::naked_asm!(
            "push rbp",
            "mov rbp, rcx",
            call_rust!(
                "mov rcx, qword ptr [rbp]",
                "add rcx, {slot_off}",
                call capture_slot -> rax
            ),
            "pop rbp",
            "ret",
            slot_off = const MAP_COLORS_TEXTURE,
            capture_slot = sym capture_slot,
        );
    }

    #[test]
    fn map_colors_slot_ptr_uses_saved_game_rbp_through_call_rust() {
        let base = 0x1000_0000usize;
        assert_eq!(map_colors_rbp_slot_probe(base), base + MAP_COLORS_TEXTURE);
    }

    static TEX_DESC_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn evict_texture_desc_clears_matching_wrapper_or_texture_entries() {
        let _guard = TEX_DESC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let desc = CachedTexDesc { width: 512, height: 512, format_and_bpp: Some((0xb, 4)) };
        {
            let mut cache = TEX_DESC_CACHE.write().unwrap_or_else(|e| e.into_inner());
            cache.insert((0x9001, 0xa001), desc);
            cache.insert((0x9001, 0xa002), desc);
            cache.insert((0x9002, 0xa001), desc);
            cache.insert((0x9003, 0xa003), desc);
        }
        evict_texture_desc(0x9001, 0xa001);
        let cache = TEX_DESC_CACHE.read().unwrap_or_else(|e| e.into_inner());
        assert!(!cache.contains_key(&(0x9001, 0xa001)));
        assert!(!cache.contains_key(&(0x9001, 0xa002)), "same wrapper evicted");
        assert!(!cache.contains_key(&(0x9002, 0xa001)), "same d3d texture evicted");
        assert!(cache.contains_key(&(0x9003, 0xa003)), "unrelated entry preserved");
        drop(cache);
        evict_texture_desc(0x9003, 0xa003);
    }

    #[test]
    fn texture_desc_cache_skips_zero_results_and_stale_generations() {
        let _guard = TEX_DESC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let valid = CachedTexDesc { width: 256, height: 128, format_and_bpp: Some((0xb, 4)) };
        let empty = CachedTexDesc { width: 0, height: 0, format_and_bpp: None };
        let gen = TEX_DESC_GEN.load(Ordering::Acquire);
        assert!(!cache_texture_desc_if_fresh((0x9100, 0xa100), empty, gen, || 0xa100));
        assert!(!cache_texture_desc_if_fresh((0x9100, 0xa100), valid, gen, || 0xa101));
        assert!(!cache_texture_desc_if_fresh((0x9100, 0xa100), valid, gen.wrapping_sub(1), || 0xa100));
        assert!(cache_texture_desc_if_fresh((0x9100, 0xa100), valid, gen, || 0xa100));
        evict_texture_desc(0x9100, 0xa100);
    }

    #[test]
    fn pending_textures_evict_slot_drops_only_matching_slot() {
        let mut pending = PendingTextures::new();
        let tex_a = 0x100usize;
        let tex_b = 0x200usize;
        let pixels = [1u8, 2, 3, 4];
        let m = Memory { base: 0 };
        assert_eq!(
            pending.stage(
                &m,
                TextureUpload { slot_ptr: &tex_a as *const usize as usize, renderer: 1, pixels: pixels.as_ptr() as usize, width: 1, height: 1, texture: tex_a }
            ),
            Ok(true)
        );
        assert_eq!(
            pending.stage(
                &m,
                TextureUpload { slot_ptr: &tex_b as *const usize as usize, renderer: 1, pixels: pixels.as_ptr() as usize, width: 1, height: 1, texture: tex_b }
            ),
            Ok(true)
        );
        pending.evict_slot(&tex_a as *const usize as usize);
        assert_eq!(pending.staged.len(), 1);
        assert_eq!(pending.staged[0].slot_ptr, &tex_b as *const usize as usize);
    }

    static MSG_DROP_LOG: Mutex<Vec<(&'static str, usize)>> = Mutex::new(Vec::new());

    fn record_msg_destroy(ptr: usize) {
        MSG_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("msg", ptr));
    }

    fn record_action_destroy(ptr: usize) {
        // Read back the simulated MSVC `std::function` SBO self-pointer stored
        // at `+0x38` and dereference it to verify provenance stayed intact
        // across by-value `DeferredQueue` moves.
        let sbo_self = unsafe { *((ptr + 0x38) as *const *const u64) };
        assert_eq!(sbo_self as usize, ptr);
        assert_eq!(unsafe { *sbo_self }, 0x1234_5678_9abc_def0);
        MSG_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("action", ptr));
    }

    #[test]
    fn deferred_message_pins_storage_across_queue_moves_and_frees_only_unconsumed_parts() {
        static TEST_LOCK: Mutex<()> = Mutex::new(());
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        MSG_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();

        let (mut m1_init, mut a1_init) = (0usize, 0usize);
        let (mut m2_init, mut a2_init) = (0usize, 0usize);
        let msg1 = unsafe {
            DeferredMessage::new_pinned(
                |m, a| {
                    m1_init = m;
                    a1_init = a;
                    *(a as *mut u64) = 0x1234_5678_9abc_def0;
                    *((a + 0x38) as *mut usize) = a;
                },
                record_msg_destroy,
                record_action_destroy,
            )
        };
        let msg2 = unsafe {
            DeferredMessage::new_pinned(
                |m, a| {
                    m2_init = m;
                    a2_init = a;
                    *(a as *mut u64) = 0x1234_5678_9abc_def0;
                    *((a + 0x38) as *mut usize) = a;
                },
                record_msg_destroy,
                record_action_destroy,
            )
        };

        // Push through `DeferredQueue` (growing its backing `Vec`) and take it out
        // to verify the pinned `Box` addresses never change across moves.
        let queue = DeferredQueue::new();
        queue.push(msg1);
        queue.push(msg2);
        let (mut drained, _doing) = queue.take_for_execution().unwrap();

        // First message is replayed (callee destroys `msg`; Drop destroys `action` only).
        let mut replayed = drained.remove(0);
        let (m1_replay, a1_replay) = replayed.take_for_dispatch();
        assert_eq!(m1_replay, m1_init);
        assert_eq!(a1_replay, a1_init);
        drop(replayed);

        // Second message is discarded (Drop destroys both `action` and `msg`).
        drop(drained);

        let log = MSG_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(log, vec![("action", a1_init), ("action", a2_init), ("msg", m2_init)]);
    }

    static SCOPE_DROP_LOG: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    fn record_scope_destroy(ptr: usize) {
        // Read back the simulated `CEventScope` ROOT/FROM/PREV self-pointers
        // at `+0x10`, `+0x18`, `+0x20` to verify provenance stayed intact
        // across by-value `DeferredQueue` moves.
        for offset in [0x10usize, 0x18, 0x20] {
            let self_ptr = unsafe { *((ptr + offset) as *const *const u64) };
            assert_eq!(self_ptr as usize, ptr);
            assert_eq!(unsafe { *self_ptr }, 0x0165_0000_cafe_babe);
        }
        SCOPE_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).push(ptr);
    }

    #[test]
    fn deferred_event_scope_pins_storage_destroys_on_drop_and_reports_open_events() {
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

        let (mut s1_init, mut s2_init, mut s3_init) = (0usize, 0usize, 0usize);
        let s1 = make_scope(&mut s1_init);
        let s2 = make_scope(&mut s2_init);
        let s3 = make_scope(&mut s3_init);

        let queue: DeferredQueue<Deferred> = DeferredQueue::new();
        assert!(!has_deferred_events_in(&queue));
        queue.push(Deferred::ShowEvent { idler: 1, event: 2, scope: s1, pending_id: 10, opens_window: false });
        assert!(!has_deferred_events_in(&queue), "hidden event window must not pause advance");
        queue.push(Deferred::ShowEvent { idler: 1, event: 4, scope: s3, pending_id: 0, opens_window: true });
        assert!(!has_deferred_events_in(&queue), "zero-option event (pending_id 0) must not pause advance");
        queue.push(Deferred::ShowEvent { idler: 1, event: 3, scope: s2, pending_id: 11, opens_window: true });
        assert!(has_deferred_events_in(&queue), "open event window with pending_id must signal pending question");

        let (drained, _doing) = queue.take_for_execution().unwrap();
        assert!(!has_deferred_events_in(&queue));
        match &drained[0] {
            Deferred::ShowEvent { scope, .. } => assert_eq!(scope.scope_ptr(), s1_init),
            _ => unreachable!(),
        }
        match &drained[1] {
            Deferred::ShowEvent { scope, .. } => assert_eq!(scope.scope_ptr(), s3_init),
            _ => unreachable!(),
        }
        match &drained[2] {
            Deferred::ShowEvent { scope, .. } => assert_eq!(scope.scope_ptr(), s2_init),
            _ => unreachable!(),
        }
        drop(drained);

        let log = SCOPE_DROP_LOG.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(log, vec![s1_init, s3_init, s2_init]);
    }
}
