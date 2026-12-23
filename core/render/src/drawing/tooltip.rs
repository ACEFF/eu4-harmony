//! Tooltip preparation and L1 cursor-following under the simulation-thread
//! model. The in-game frame normally updates tooltips after its drawing
//! (`0x6eb6e0` → `0x1414ef0`). For staged frames, the OS main thread runs
//! [`update`] while holding `WorldGate` before staging and skips the post-draw
//! `0x6eb6e0` call; between full/L2 frames, L1 frames move the prepared tooltip
//! window with the live cursor ([`follow_cursor`]). For inline/paused frames,
//! `0x815946` runs `0x6eb6e0` natively after `0xe1ac80` clears temporary map
//! highlights so hovered highlights stay visible.
use super::{drawing_on, on_main, IDLER_MAP, OTHER_CAMERA};
use crate::input::{GameCursor, GuiPos};
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{GuiElement, GuiScene, InGameIdler};
use eu4_harmony_core_native::points::Point;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const INVALIDATE: usize = 0x1414e50;
const DELETE_OWNER: usize = 0x1414b60;
const DELETE_HOLDER: usize = 0x15a1240;
pub(super) fn points() -> Vec<Point> {
    vec![
        // mov rax, [r13 + 0x11c0]; cmp byte ptr [rax + 0x530], 0; je;
        // movss xmm1, [r13 + 0x310]: the tooltips' update's condition and time,
        // after the drawing.
        Point::keep(
            0x81592d,
            "49 8b 85 c0 11 00 00 80 b8 30 05 00 00 00 74 11 f3 41 0f 10 8d 10 03 00 00",
            "the tooltips updated after the drawing, the condition",
        )
        .uses(&[IDLER_MAP, MAP_TOOLTIPS_ON, IDLER_TOOLTIPS_TIME]),
        // mov rcx, r13; call 0x6eb6e0 (UPDATE): skipped only when this frame
        // was staged and already ran `tooltip::update`; inline/paused frames
        // still run `0x6eb6e0` here (after `0xe1ac80`) so tooltip-driven
        // temporary map highlights stay visible.
        Point::mid_hook(UPDATE_AFTER_DRAWING, "49 8b cd e8 92 5d ed ff", "the tooltips updated after the drawing", &UPDATE_AFTER_DRAWING_HOOK),
        Point::keep(UPDATE_AFTER_DONE, "41 c6 45 70 01", "after the tooltips updated after the drawing"),
        // mov rcx, [rcx + 0x3b0]; test rcx, rcx: the idler's tooltips.
        Point::keep(UPDATE, "48 8b 89 b0 03 00 00 48 85 c9", "the tooltips' update"),
        Point::mid_hook(PLACED, "4c 8b 5e 08 48 8b 85 a0 00 00 00", "the tooltip's place worked out", &PLACED_HOOK),
        // mov [rbp + 0xa0], rax; lea r8, [r11 + 0x16c]; lea r9, [rbp + 0xa0];
        // mov edx, [r11 + 0x168]; lea rcx, [rbp + 0xa8]; call ORIENTED;
        // mov rdx, [rax]; mov [r11 + 0x154], rdx; mov rcx, [r11 + 0xd0];
        // mov rax, [rcx]; mov r8, [rax + 0x168]: the place turned into the
        // window's by its orientation, kept, and set.
        Point::keep(
            PLACED_GOES_ON,
            "48 89 85 a0 00 00 00 4d 8d 83 6c 01 00 00 4c 8d 8d a0 00 00 00 41 8b 93 68 01 00 00 48 8d 8d a8 00 00 00 e8 db 82 11 00 48 8b 10 49 89 93 54 01 00 00 49 8b 8b d0 00 00 00 48 8b 01 4c 8b 80 68 01 00 00",
            "the tooltip's place set",
        )
        .uses(&[WINDOW_ANCHOR, WINDOW_ORIENTATION, WINDOW_PLACE, WINDOW_GUI, GUI_SET_PLACE]),
        Point::keep(ORIENTED, "33 c0 48 89 01 83 fa 08", "a place turned by an orientation"),
        // mov rcx, [rsi + 0x20]; mov rax, [rcx]; call [rax + 0x78]; ...;
        // mulss xmm1, [rax + 0x4dc]; ...; mulss xmm0, [rax + 0x4d8]: the cursor
        // in GUI units.
        Point::keep(
            0x1415781,
            "48 8b 4e 20 48 8b 01 ff 50 78 66 41 0f 6e 4c 24 04 0f 5b c9 f3 0f 59 88 dc 04 00 00 66 41 0f 6e 04 24 0f 5b c0 f3 0f 59 80 d8 04 00 00",
            "the tooltip's cursor in GUI units",
        )
        .uses(&[TOOLTIPS_MANAGER, MANAGER_GRAPHICS, GuiScene::CURSOR_SCALE_X, GuiScene::CURSOR_SCALE_Y]),
        // mov rcx, [rsi + 0x20]; mov rax, [rcx]; call [rax + 0x78];
        // mov rcx, [rax + 0x490]: the screen's size in GUI units.
        Point::keep(0x1415744, "48 8b 4e 20 48 8b 01 ff 50 78 48 8b 88 90 04 00 00", "the tooltip's screen").uses(&[GuiScene::SIZE]),
        // mov rax, [rsi + 8]; mov rcx, [rax + 0xd0]; mov rax, [rcx];
        // lea rdx, [rbp + 0xa8]; call [rax + 0x180]: the tooltip's size.
        Point::keep(0x14157cb, "48 8b 46 08 48 8b 88 d0 00 00 00 48 8b 01 48 8d 95 a8 00 00 00 ff 90 80 01 00 00", "the tooltip's size")
            .uses(&[TOOLTIPS_WINDOW, GUI_SIZE]),
        Point::observe(INVALIDATE, "48 89 5c 24 08 57 48 83 ec 20 48 8b 79 08", "native tooltip holder invalidation", 1, Some(observe_owner_invalidated), None),
        Point::observe(DELETE_OWNER, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20", "native tooltip owner deletion", 2, Some(observe_owner_invalidated), None),
        Point::observe(DELETE_HOLDER, "48 89 5c 24 08 57 48 83 ec 20 8b da 48 8b f9", "native tooltip holder deletion", 2, Some(observe_holder_deleted), None),
        // `0x15a16d0` attaches the tooltip's scene node to the second GUI scene
        // root (`graphics + 0x2b0`), which `0x14dd540` always walks fresh even
        // when `GUI_WALK_GATE_HOOK` reuses the first scene's draw list.
        Point::keep(0x15a16f7, "48 8d 93 b0 02 00 00", "the tooltip node attached to the second GUI scene").uses(&[SECOND_SCENE_ROOT]),
        Point::keep(0x156246a, "48 89 bb 10 01 00 00", "a GUI scene node's parent link").uses(&[NODE_PARENT]),
    ]
}

/// The tooltips' update (`0x6eb6e0`: the idler's tooltips at its `+0x3b0`,
/// `0x1414ef0`), given the idler and a time (`+0x310`, written each frame at
/// `0x813e75`): the tooltip of the element under the cursor is built again
/// when its text changed, the text drawn into a texture of its own in a
/// scene of the renderer's (`0x1415bf0` → `0x1550e90` → `0x1596660`). The
/// in-game frame calls it after its drawing, while the graphical map's
/// `+0x530` is set (`0x81592d`–`0x815949`), so a tooltip built again began a
/// scene after the frame was prepared, and held the drawing thread back to
/// the next update; at speed 5 the text under the cursor changes every day.
/// That call after the drawing is taken out: when staging for the drawing
/// thread, `drawing::prepare_scene` first rebuilds `scene+0x298` (`DRAW_LIST`), which
/// tooltip hit-testing (`0x14debe0` / `0x14de440` → `0x14dda50`) reads; when
/// falling back to main-thread drawing, `draw_here` (`0x14dd010`) rebuilds it
/// before `update` runs. Its only caller in the game is `0x815949`.
const UPDATE: usize = 0x6eb6e0;
/// The idler's tooltips, which the update reads first (`0x6eb6e0`).
const IDLER_TOOLTIPS: usize = 0x3b0;
const UPDATE_AFTER_DRAWING: usize = 0x815946;
const UPDATE_AFTER_DONE: usize = 0x81594e;
/// Set by `staged::stage_or_fallback` when a staged frame already ran `tooltip::update`
/// before staging, telling `UPDATE_AFTER_DRAWING_HOOK` to skip the post-draw
/// `0x6eb6e0` call on that frame while letting inline/paused frames run it
/// after `0xe1ac80` in vanilla order.
static SKIP_AFTER_DRAW: AtomicBool = AtomicBool::new(false);

pub(super) fn mark_updated_before_draw(skip: bool) {
    SKIP_AFTER_DRAW.store(skip, Ordering::Release);
}

mid_hook! {
    UPDATE_AFTER_DRAWING_HOOK(ctx) -> Done = UPDATE_AFTER_DONE => {
        if !SKIP_AFTER_DRAW.swap(false, Ordering::AcqRel) {
            let update: unsafe extern "C" fn(usize, f32) =
                unsafe { std::mem::transmute(eu4_harmony_core_native::hooked_memory().at(UPDATE)) };
            ctx.rcx = ctx.r13;
            unsafe { update(ctx.r13, ctx.xmm_f32(1)) };
        }
        Exit::Done
    }
}
const IDLER_TOOLTIPS_TIME: usize = 0x310;
const MAP_TOOLTIPS_ON: usize = 0x530;
/// In the tooltip's build and placing (`0x1415390`, `rsi` the tooltips,
/// `r12` the cursor in pixels of the frame): `mov r11, [rsi + 8]; mov rax,
/// [rbp + 0xa0]`, with the tooltip's place in GUI units at `[rbp + 0xa0]`
/// (the cursor in GUI units, moved by the tooltip offset, kept on the screen
/// by `0x14164a0`), before it is turned into the window's place.
const PLACED: usize = 0x14159d2;
const PLACED_GOES_ON: usize = 0x14159dd;
/// The tooltips' window holder, and in it the window's orientation, the
/// anchor its place is turned by, the window's place kept, and the GUI object
/// with the slots that set its place and give its size.
const TOOLTIPS_WINDOW: usize = 0x8;
const WINDOW_ORIENTATION: usize = 0x168;
const WINDOW_ANCHOR: usize = 0x16c;
const WINDOW_PLACE: usize = 0x154;
const WINDOW_GUI: usize = 0xd0;
const GUI_SET_PLACE: usize = 0x168;
const GUI_SIZE: usize = 0x180;
/// A place turned by an orientation (`0x152dce0`: out, the orientation, the
/// anchor, the place): the place plus what of the anchor the orientation
/// takes. It writes only its out.
const ORIENTED: usize = 0x152dce0;
/// The tooltips' GUI manager and its slot that gives the [`GuiScene`] object.
const TOOLTIPS_MANAGER: usize = 0x20;
const MANAGER_GRAPHICS: usize = 0x78;
/// Second GUI scene root embedded in `graphics` (`0x14dd540`, walked every frame).
const SECOND_SCENE_ROOT: usize = 0x2b0;
/// Parent scene-node pointer (`CSceneNode + 0x110`, written by `0x1562420`).
const NODE_PARENT: usize = 0x110;

/// Width and height of a tooltip or screen in GUI logical units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuiSize([i32; 2]);

impl GuiSize {
    #[cfg(test)]
    const fn new(width: i32, height: i32) -> Self {
        Self([width, height])
    }

    const fn wh(self) -> [i32; 2] {
        self.0
    }
}

/// The tooltip as the main thread last placed it: the tooltips, the cursor in
/// the game's `0x14e5e50` coordinate space, and the place in GUI units.
#[derive(Clone, Copy)]
struct Placed {
    tooltips: usize,
    cursor: GameCursor,
    place: GuiPos,
}

/// The last placing, and the place the drawing thread last set from it.
static PLACING: Mutex<Option<(Placed, GuiPos)>> = Mutex::new(None);

pub(super) fn clear() {
    *PLACING.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// At every in-game frame, as it calls its drawing, by the main thread: the
/// tooltips updated as the frame would after its drawing ([`UPDATE`]).
pub(super) fn update(m: &Memory, idler: InGameIdler) -> eu4_harmony_core_base::Result<()> {
    let idler = idler.addr();
    let map = m.ptr(idler + IDLER_MAP)?;
    if map == 0 || m.u8(map + MAP_TOOLTIPS_ON)? == 0 {
        return Ok(());
    }
    let time = f32::from_bits(m.u32(idler + IDLER_TOOLTIPS_TIME)?);
    let update: unsafe extern "C" fn(usize, f32) = unsafe { std::mem::transmute(m.at(UPDATE)) };
    unsafe { update(idler, time) };
    Ok(())
}

mid_hook! {
    PLACED_HOOK(ctx) -> Done = PLACED_GOES_ON => {
        placed(ctx.rsi, ctx.r12, ctx.frame_addr(0xa0));
        ctx.r11 = unsafe { *((ctx.rsi + 8) as *const usize) };
        ctx.rax = unsafe { *(ctx.frame_addr(0xa0) as *const usize) };
        Exit::Done
    }
}

/// The game works the tooltip's place out from the cursor at `cursor`, the
/// place at `place_at`.
fn placed(tooltips: usize, cursor: usize, place_at: usize) {
    if !on_main() || !drawing_on() {
        return;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let pair = |at: usize| -> eu4_harmony_core_base::Result<[i32; 2]> { Ok([m.u32(at)? as i32, m.u32(at + 4)? as i32]) };
    match (pair(cursor), pair(place_at)) {
        (Ok(cursor), Ok(place)) => {
            let place = GuiPos::from_raw(place);
            *PLACING.lock().unwrap_or_else(|e| e.into_inner()) = Some((Placed { tooltips, cursor: GameCursor::from_raw(cursor), place }, place));
        }
        _ => log!("drawing: the tooltip's place could not be read"),
    }
}

/// Clears the cached tooltip when its owner is invalidated or destroyed
/// (`0` clears unconditionally).
fn owner_invalidated(owner: usize) {
    let mut placing = PLACING.lock().unwrap_or_else(|e| e.into_inner());
    if owner == 0 || placing.as_ref().is_some_and(|(p, _)| p.tooltips == owner) {
        *placing = None;
    }
}

fn observe_owner_invalidated(call: &mut Call) {
    owner_invalidated(call.arg(0));
}

fn observe_holder_deleted(_: &mut Call) {
    owner_invalidated(0);
}

/// Before an L1 frame draws, under the presentation lock: moves the tooltip by
/// what the cursor moved since the main thread placed it, kept on the screen as
/// the game keeps it, and set as the game sets it. Returns whether the first
/// GUI scene's cached draw list (`0x14dd010`) must be rebuilt — `false` when
/// the tooltip node lives in the second GUI scene (`graphics + 0x2b0`), which
/// `0x14dd540` always walks fresh on every frame.
pub(super) fn follow_cursor(m: &Memory, idler: InGameIdler) -> eu4_harmony_core_base::Result<bool> {
    let mut placing = PLACING.lock().unwrap_or_else(|e| e.into_inner());
    let Some((placed, set)) = placing.as_mut() else {
        return Ok(false);
    };
    // A tooltip placed by another idler's tooltips (the main menu's, before
    // a game was loaded) is not this frame's, and they may be gone.
    if m.ptr(idler.addr() + IDLER_TOOLTIPS)? != placed.tooltips {
        *placing = None;
        return Ok(false);
    }
    // Another camera's tooltip is placed otherwise (`0x1415816`).
    if m.u8(m.at(OTHER_CAMERA))? != 0 {
        return Ok(false);
    }
    // Read from the game's own cursor source (`0x14e5e50`), not `ScreenToClient`:
    // in windowed mode `0x14e5e50` omits Windows' padded border (so its returned
    // coordinates differ from `ScreenToClient` by several pixels), and when
    // unfocused it returns `SDL_GetMouseState`. Using the same source as
    // `placed.cursor` ensures a stationary cursor produces zero delta on L1
    // frames.
    let Some(now) = crate::input::game_cursor(m) else {
        return Ok(false);
    };
    let manager = m.ptr(placed.tooltips + TOOLTIPS_MANAGER)?;
    if manager == 0 {
        return Ok(false);
    }
    let graphics_of: unsafe extern "C" fn(usize) -> usize = unsafe { std::mem::transmute(m.ptr(m.ptr(manager)? + MANAGER_GRAPHICS)?) };
    let Some(graphics) = GuiScene::from_addr(unsafe { graphics_of(manager) }) else {
        return Ok(false);
    };
    let to_gui = [graphics.cursor_scale_x(m)?, graphics.cursor_scale_y(m)?];
    let screen = GuiSize(graphics.size().read_array(m)?);
    let Some(window) = GuiElement::from_addr(m.ptr(placed.tooltips + TOOLTIPS_WINDOW)?) else {
        *placing = None;
        return Ok(false);
    };
    if window.dead(m)? {
        *placing = None;
        return Ok(false);
    }
    if !window.visible(m)? {
        return Ok(false);
    }
    let gui = m.ptr(window.addr() + WINDOW_GUI)?;
    if gui == 0 {
        return Ok(false);
    }
    let mut raw_size = [0i32; 2];
    let size_of: unsafe extern "C" fn(usize, *mut [i32; 2]) -> usize = unsafe { std::mem::transmute(m.ptr(m.ptr(gui)? + GUI_SIZE)?) };
    unsafe { size_of(gui, &mut raw_size) };
    let size = GuiSize(raw_size);
    let place = followed(placed.place, placed.cursor, now, to_gui, screen, size);
    if place == *set {
        return Ok(false);
    }
    *set = place;
    let place_xy = place.xy();
    let mut out = 0u64;
    let oriented: unsafe extern "C" fn(*mut u64, u32, usize, *const [i32; 2]) -> *const u64 = unsafe { std::mem::transmute(m.at(ORIENTED)) };
    let window_place = unsafe { *oriented(&mut out, m.u32(window.addr() + WINDOW_ORIENTATION)?, window.addr() + WINDOW_ANCHOR, &place_xy) };
    m.write(window.addr() + WINDOW_PLACE, &window_place.to_le_bytes())?;
    let pair = [window_place as u32 as i32, (window_place >> 32) as u32 as i32];
    let set_place: unsafe extern "C" fn(usize, *const [i32; 2]) -> usize = unsafe { std::mem::transmute(m.ptr(m.ptr(gui)? + GUI_SET_PLACE)?) };
    unsafe { set_place(gui, &pair) };
    let in_second_scene = m.ptr(gui + NODE_PARENT)? == graphics.addr() + SECOND_SCENE_ROOT;
    Ok(!in_second_scene)
}

/// Where a tooltip placed at `place` for the cursor at `was` goes for the
/// cursor at `now` (both in the game's `0x14e5e50` coordinate space), `to_gui`
/// the factors from game cursor pixels to GUI units: moved by what the cursor
/// moved in GUI units, as the game works them out, and kept on a screen of
/// `screen` whole, as `0x14164a0` keeps it.
fn followed(place: GuiPos, was: GameCursor, now: GameCursor, to_gui: [f32; 2], screen: GuiSize, size: GuiSize) -> GuiPos {
    let now_gui = now.to_gui(to_gui).xy();
    let was_gui = was.to_gui(to_gui).xy();
    let place = place.xy();
    let screen = screen.wh();
    let size = size.wh();
    GuiPos::from_raw(std::array::from_fn(|i| {
        let delta = now_gui[i].saturating_sub(was_gui[i]);
        if delta == 0 || size[i] >= screen[i] {
            return place[i];
        }
        let moved = place[i].saturating_add(delta);
        if moved.saturating_add(size[i]) > screen[i] {
            screen[i].saturating_sub(size[i])
        } else {
            moved.max(0)
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::{followed, GameCursor, GuiPos, GuiSize};

    #[test]
    fn a_tooltip_moves_with_the_cursor_and_stays_on_the_screen() {
        let screen = GuiSize::new(1920, 1080);
        let size = GuiSize::new(300, 100);
        let c = GameCursor::from_raw;
        let p = GuiPos::new;
        assert_eq!(followed(p(500, 400), c([1000, 800]), c([1000, 800]), [0.5, 0.5], screen, size), p(500, 400));
        assert_eq!(followed(p(500, 400), c([1000, 800]), c([1100, 760]), [0.5, 0.5], screen, size), p(550, 380));
        assert_eq!(followed(p(1600, 400), c([1000, 800]), c([1200, 800]), [1.0, 1.0], screen, size), p(1620, 400));
        assert_eq!(followed(p(10, 10), c([100, 100]), c([0, 0]), [1.0, 1.0], screen, size), p(0, 0));
    }

    #[test]
    fn stationary_cursor_preserves_place_across_ui_scales_and_oversized_bounds() {
        let c = GameCursor::from_raw;
        let p = GuiPos::new;
        let s = GuiSize::new;
        for scale in [0.5_f32, 0.75, 1.0, 1.25, 1.5, 2.0] {
            let cursor = c([804, 455]);
            assert_eq!(followed(p(500, 400), cursor, cursor, [scale, scale], s(1600, 900), s(300, 100)), p(500, 400));
        }

        // When a tooltip is at least as tall as the screen (e.g. a dense
        // province tooltip at 1600x900), 0x14164a0 pins y to `screen_h - size_h`
        // (below-cursor) or `0` (above-cursor) rather than sliding continuously.
        // Neither zero movement nor small L1 cursor movement may teleport it to
        // the opposite clamp bound.
        assert_eq!(followed(p(500, -50), c([800, 500]), c([800, 500]), [1.0, 1.0], s(1600, 900), s(300, 950)), p(500, -50));
        assert_eq!(followed(p(500, -50), c([800, 500]), c([800, 499]), [1.0, 1.0], s(1600, 900), s(300, 950)), p(500, -50));
        assert_eq!(followed(p(500, 0), c([800, 800]), c([800, 801]), [1.0, 1.0], s(1600, 900), s(300, 950)), p(500, 0));
        assert_eq!(followed(p(500, 0), c([800, 500]), c([805, 499]), [1.0, 1.0], s(1600, 900), s(300, 900)), p(505, 0));
    }
}
