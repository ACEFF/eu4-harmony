//! Map icons following the live camera on L1 frames. The interface places each
//! map icon's window (unit flags, trade nodes, sieges, etc.) where its 3D map
//! point projects during the full/L2 update (`0x132e300`,
//! docs/game/interface/frame-lifecycle.md, "Where the map icons are placed").
//! While a day runs on the simulation thread, the OS main thread moves the
//! camera on L1 frames and re-projects each recorded icon across the camera's
//! active views, parking behind-camera icons off-screen.
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::gui::globals::SCALE as GRAPHICS;
use eu4_harmony_core_native::objects::{GuiScale, GuiScene, GuiWindow, InGameIdler};
use eu4_harmony_core_native::points::Point;
use std::sync::Mutex;

/// Off-screen park coordinates used when an icon moves behind the camera
/// plane (`w <= 0` or clip depth outside `[0, 1]`) during L1 panning so it is
/// neither mirror-projected back onto the screen nor frozen on-screen.
const OFF_SCREEN_PUT: [i32; 2] = [-100_000, -100_000];
/// Minimum positive clip-space `w` accepted for perspective division.
const MIN_CLIP_W: f32 = 1e-3;

/// In the placing, the window put at its place: `mov rdx, [rsp + 0xb8]`, the
/// place's two i32, before `call r8`, the window's slot `+0x30`. Here
/// `r14` is the window, `[rsp + 0xc0]` the point's place on the screen in
/// pixels (two f32), `[rsp + 0xd8]` the point on the map (three f32) and
/// `[rsp + 0xe0]` what the matrix it was projected with is in: the camera's
/// view (the camera's `+0x30`, seen in the game), which the drawing thread's
/// camera moves.
const PLACED: usize = 0x132e5c4;
const PLACED_GOES_ON: usize = 0x132e5cc;
/// The projection (`0x132e210`): the point times the 4×4 matrix at `+0x80`
/// of the object it is given, the rows at `+0x80`, `+0x90`, `+0xa0` and
/// `+0xb0`, the last times the constant at `0x1dc25c0` (all ones); x and y
/// over w.
const PROJECTION: usize = 0x132e210;
const MATRIX: usize = 0x80;
/// The screen's place from the projection: x × 0.5 + 0.5 and y × −0.5 + 0.5
/// (`0x1d99d94`, `0x1dc19fc`), times the screen's size in pixels at the
/// graphics object's `+0x490` (two i32), the object that also scales the
/// GUI's units ([`GRAPHICS`]).
const HALF: usize = 0x1d99d94;
const MINUS_HALF: usize = 0x1dc19fc;
const SCREEN_SIZE: usize = 0x490;
/// The window's slot that puts it at a place (`0x132e58c`).
const SET_PLACE: usize = 0x30;
/// `CFixedWindow`'s embedded `CGuiObject::dead` flag (`+0x30 + 0xc4 = +0xf4`),
/// checked when retiring a map icon (`0x132e11d`).
const ICON_DEAD: usize = 0xf4;

/// One icon placed: its window, where the window was put originally, where the
/// drawing thread last moved it, where the point showed on the screen, the
/// point on the map, and what the matrix is in.
#[derive(Clone, Copy, Debug)]
struct Icon {
    window: usize,
    put: [i32; 2],
    last_put: [i32; 2],
    screen: [f32; 2],
    point: [f32; 3],
    matrix: usize,
}

/// The icons the current update placed, and those of the frame prepared.
static PLACING: Mutex<Vec<Icon>> = Mutex::new(Vec::new());
static PREPARED: Mutex<Vec<Icon>> = Mutex::new(Vec::new());

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(PLACED, "48 8b 94 24 b8 00 00 00", "a map icon's window put at its place", &PLACED_HOOK),
        Point::keep(0x132e58c, "4c 8b 40 30", "a map icon's window's slot that puts it").uses(&[SET_PLACE]),
        Point::keep(PROJECTION, "48 83 ec 28 0f 10 81 90 00 00 00", "a map icon's projection"),
        // movups xmm0, [rcx + 0xb0]; mulps xmm0, [ones]: the matrix's last row.
        Point::keep(0x132e25f, "0f 10 81 b0 00 00 00 0f 59 05 53 43 a9 00", "a map icon's projection, the matrix's last row").uses(&[MATRIX + 0x30]),
        Point::keep(0x132e3ee, "f3 0f 59 1d 06 36 a9 00", "a map icon's place, y").uses(&[MINUS_HALF]),
        Point::keep(0x132e40e, "f3 44 0f 10 0d 7d b9 a6 00", "a map icon's place, the half").uses(&[HALF]),
        // mov rax, [graphics]; ...; mov rbp, [rax + 0x490]: the screen's size.
        Point::keep(0x132e3d5, "48 8b 05 dc b0 01 01", "a map icon's place, the graphics").uses(&[GRAPHICS]),
        Point::keep(0x132e3fe, "48 8b a8 90 04 00 00", "a map icon's place, the screen's size").uses(&[SCREEN_SIZE]),
        Point::keep(0x132e11d, "80 bb f4 00 00 00 00", "a retired map icon's dead flag").uses(&[ICON_DEAD]),
    ]
}

mid_hook! {
    PLACED_HOOK(ctx) -> Done = PLACED_GOES_ON => {
        placed(ctx.r14, ctx.rsp());
        ctx.rdx = unsafe { *(ctx.stack_addr(0xb8) as *const usize) };
        Exit::Done
    }
}

/// Whether a map icon placement should be recorded for the drawing thread:
/// only while the in-game idler has a prepared drawing-thread frame, so
/// `CFrontEnd` (main menu / country select / lobby) and `CNudge` never grow
/// `PLACING` unboundedly.
fn should_record(on_main: bool, drawing_on: bool, has_prepared_idler: bool, window: usize) -> bool {
    on_main && drawing_on && has_prepared_idler && window != 0
}

/// A map icon's window is put at its place, on the main thread; `frame` is
/// the placing's stack.
fn placed(window: usize, frame: usize) {
    if !should_record(super::on_main(), super::drawing_on(), super::recording_icons(), window) {
        return;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let read = || -> eu4_harmony_core_base::Result<Icon> {
        let put = m.u64(frame + 0xb8)?;
        let point_at = m.ptr(frame + 0xd8)?;
        let put = [put as u32 as i32, (put >> 32) as u32 as i32];
        Ok(Icon {
            window,
            put,
            last_put: put,
            screen: [f32::from_bits(m.u32(frame + 0xc0)?), f32::from_bits(m.u32(frame + 0xc4)?)],
            point: [f32::from_bits(m.u32(point_at)?), f32::from_bits(m.u32(point_at + 4)?), f32::from_bits(m.u32(point_at + 8)?)],
            matrix: m.ptr(frame + 0xe0)?,
        })
    };
    match read() {
        Ok(icon) => PLACING.lock().unwrap_or_else(|e| e.into_inner()).push(icon),
        Err(e) => log!("drawing: a map icon's placing could not be read: {e}"),
    }
}

/// The frame is prepared: the icons its update placed go with it.
pub(super) fn prepared() {
    let placed = std::mem::take(&mut *PLACING.lock().unwrap_or_else(|e| e.into_inner()));
    *PREPARED.lock().unwrap_or_else(|e| e.into_inner()) = placed;
}

/// Discards icons staged during an update whose frame was drawn on the main
/// thread or aborted before publication, preventing stale windows from
/// accumulating into the next prepared frame.
pub(super) fn discard_placing() {
    PLACING.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Clears both staged and prepared icons on idler switch or shutdown.
pub(super) fn clear() {
    PLACING.lock().unwrap_or_else(|e| e.into_inner()).clear();
    PREPARED.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn read_view_matrix(m: &Memory, view_addr: usize) -> eu4_harmony_core_base::Result<[[f32; 4]; 4]> {
    let mut raw = [0u8; 64];
    m.read_into(view_addr + MATRIX, &mut raw)?;
    Ok(std::array::from_fn(|r| {
        std::array::from_fn(|c| {
            let at = (r * 4 + c) * 4;
            f32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]])
        })
    }))
}

/// Projects a 3D map point through one camera view matrix into screen GUI
/// coordinates, rejecting points behind the camera (`w <= MIN_CLIP_W`), outside
/// Direct3D 9 clip depth `[0.0, 1.0]`, or with extreme/non-finite coordinates.
fn project_point(row: &[[f32; 4]; 4], point: [f32; 3], half: f32, minus_half: f32, width: f32, height: f32) -> Option<[f32; 2]> {
    let [x, y, z] = point;
    let v: [f32; 4] = std::array::from_fn(|c| x * row[0][c] + y * row[1][c] + z * row[2][c] + row[3][c]);
    if !v[3].is_finite() || v[3] <= MIN_CLIP_W {
        return None;
    }
    let inv_w = 1.0 / v[3];
    let depth = v[2] * inv_w;
    if !depth.is_finite() || !(0.0..=1.0).contains(&depth) {
        return None;
    }
    let sx = (v[0] * inv_w * half + half) * width;
    let sy = (v[1] * inv_w * minus_half + half) * height;
    if !sx.is_finite() || !sy.is_finite() || sx.abs() > 1_000_000.0 || sy.abs() > 1_000_000.0 {
        return None;
    }
    Some([sx, sy])
}

/// Projects `point` across all active views of the camera and selects the
/// valid projection closest to the horizontal center of the viewport so icons
/// track seamlessly across horizontal world-wrap seams.
fn project_across_views(views: &[[[f32; 4]; 4]], point: [f32; 3], half: f32, minus_half: f32, width: f32, height: f32) -> Option<[f32; 2]> {
    let center_x = width * 0.5;
    let mut best: Option<([f32; 2], f32)> = None;
    for row in views {
        if let Some(screen) = project_point(row, point, half, minus_half, width, height) {
            let dist = (screen[0] - center_x).abs();
            if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                best = Some((screen, dist));
            }
        }
    }
    best.map(|(screen, _)| screen)
}

/// Before an L1 frame draws, under the presentation lock: moves each icon of
/// the prepared frame to where its map point projects under the live camera
/// (across all active world-wrap views), parking behind-camera icons off-screen.
/// Returns whether any icon changed position.
pub(super) fn follow_camera(m: &Memory, idler: usize) -> eu4_harmony_core_base::Result<bool> {
    let mut icons = PREPARED.lock().unwrap_or_else(|e| e.into_inner());
    if icons.is_empty() {
        return Ok(false);
    }
    let f32_at = |at: usize| m.u32(at).map(f32::from_bits);
    let (half, minus_half) = (f32_at(m.at(HALF))?, f32_at(m.at(MINUS_HALF))?);
    let graphics = GuiScale::current(m)?.ok_or_else(|| "null graphics object".to_string())?;
    let scene = GuiScene::from_addr(graphics.addr()).ok_or_else(|| "null graphics object".to_string())?;
    let [w, h] = scene.size().read_array(m)?;
    let (width, height) = (w as f32, h as f32);

    let mut camera_view_addrs = [0usize; 3];
    let mut active_views = Vec::with_capacity(3);
    if let Some(camera) = InGameIdler::from_addr(idler).map(|i| i.camera(m)).transpose()?.flatten() {
        let views = camera.views(m)?;
        camera_view_addrs = views.all_addrs();
        let (addrs, count) = views.active_addrs();
        for &view_addr in &addrs[..count] {
            active_views.push(read_view_matrix(m, view_addr)?);
        }
    }

    let mut cached_other: Option<(usize, [[f32; 4]; 4])> = None;
    let mut any_moved = false;
    for icon in icons.iter_mut() {
        let projected = if !active_views.is_empty() && camera_view_addrs.contains(&icon.matrix) {
            project_across_views(&active_views, icon.point, half, minus_half, width, height)
        } else {
            let row = match cached_other {
                Some((addr, row)) if addr == icon.matrix => row,
                _ => {
                    let row = read_view_matrix(m, icon.matrix)?;
                    cached_other = Some((icon.matrix, row));
                    row
                }
            };
            project_point(&row, icon.point, half, minus_half, width, height)
        };
        let put = match projected {
            Some(screen) => [moved(icon.put[0], icon.screen[0], screen[0]), moved(icon.put[1], icon.screen[1], screen[1])],
            None => OFF_SCREEN_PUT,
        };
        if put == icon.last_put {
            continue;
        }
        let Some(window) = GuiWindow::from_addr(icon.window) else {
            continue;
        };
        if window.dead(m)? {
            continue;
        }
        let vtable = window.vtable(m)?;
        if vtable == 0 {
            continue;
        }
        let set_addr = m.ptr(vtable + SET_PLACE)?;
        if set_addr == 0 {
            continue;
        }
        let set: unsafe extern "C" fn(usize, u64) = unsafe { std::mem::transmute(set_addr) };
        unsafe { set(icon.window, put[0] as u32 as u64 | (put[1] as u32 as u64) << 32) };
        icon.last_put = put;
        any_moved = true;
    }
    Ok(any_moved)
}

/// Where a window put at `put` for a point shown at `was` goes for the point
/// shown at `now`. Preserves `put` identically when `now == was`.
fn moved(put: i32, was: f32, now: f32) -> i32 {
    if now == was {
        return put;
    }
    put.saturating_add((now - was).round() as i32)
}

#[cfg(test)]
mod tests {
    use super::{moved, project_across_views, project_point, should_record};

    #[test]
    fn a_window_moves_by_what_its_point_moved() {
        assert_eq!(moved(100, 140.0, 140.0), 100);
        assert_eq!(moved(20_000_001, 140.0, 140.0), 20_000_001);
        assert_eq!(moved(100, 140.0, 152.4), 112);
        assert_eq!(moved(-5, 10.0, 0.0), -15);
    }

    #[test]
    fn front_end_and_null_windows_are_not_recorded_without_a_prepared_idler() {
        assert!(!should_record(true, true, false, 0x1000));
        assert!(!should_record(true, true, true, 0));
        assert!(!should_record(false, true, true, 0x1000));
        assert!(!should_record(true, false, true, 0x1000));
        assert!(should_record(true, true, true, 0x1000));
    }

    #[test]
    fn projection_rejects_behind_camera_and_out_of_depth_points() {
        // Simple identity-like clip matrix where v = (x, y, z, w_bias + z).
        let mat = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.5, 1.0], [0.0, 0.0, 0.0, 0.0]];
        // In front: w = 2.0, depth = 0.5 -> valid screen center.
        let front = project_point(&mat, [0.0, 0.0, 2.0], 0.5, -0.5, 1920.0, 1080.0);
        assert_eq!(front, Some([960.0, 540.0]));
        // Behind camera: w = -2.0 -> rejected (no perspective mirror flip!).
        assert_eq!(project_point(&mat, [0.5, 0.5, -2.0], 0.5, -0.5, 1920.0, 1080.0), None);
        // Near clip plane zero w -> rejected.
        assert_eq!(project_point(&mat, [0.5, 0.5, 0.0001], 0.5, -0.5, 1920.0, 1080.0), None);
        // Depth > 1.0 -> rejected.
        let past_far = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.5, 1.0], [0.0, 0.0, 0.0, 0.0]];
        assert_eq!(project_point(&past_far, [0.0, 0.0, 2.0], 0.5, -0.5, 1920.0, 1080.0), None);
    }

    #[test]
    fn world_wrap_selects_active_view_closest_to_viewport_center() {
        // View 0 shifted far off-screen to the left (ndc x = -3.0);
        // View 1 wrapped onto the screen center (ndc x = 0.1).
        let view0 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.5, 0.0], [-3.0, 0.0, 0.5, 1.0]];
        let view1 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 0.5, 0.0], [0.1, 0.0, 0.5, 1.0]];
        let chosen = project_across_views(&[view0, view1], [0.0, 0.0, 0.0], 0.5, -0.5, 1000.0, 1000.0).unwrap();
        assert!((chosen[0] - 550.0).abs() < 1e-3, "expected wrapped view x=550, got {}", chosen[0]);
    }
}
