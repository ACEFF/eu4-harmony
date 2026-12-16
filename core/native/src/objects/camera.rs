//! The map camera, and what the camera capabilities read beside it: where
//! the map manager keeps the camera and the map's grid of province IDs
//! (docs/game/interface/camera.md).
//!
//! The camera works in the map's world: x across the map from its left edge,
//! z up the map from its bottom edge, both in pixels of the province map, and
//! y the height above it.

/// The camera's class, by vtable RVA.
pub const CLASS: usize = 0x1d57348;

/// The map manager's camera, a pointer at this offset of the map manager
/// (`InGameIdler`).
pub const IN_MAP_MANAGER: usize = 0x1200;

/// The camera's own fields. A point is three f32: x, y (the height) and z.
#[expect(clippy::module_inception, reason = "named after its class, as the object modules' field modules are")]
pub mod camera {
    /// Camera view structs (`+0x80..+0xbf` holds the 4×4 projection matrix):
    /// main view and the two horizontal world-wrap views.
    pub const MAIN_VIEW: usize = 0x30;
    pub const LEFT_WRAP_VIEW: usize = 0x248;
    pub const RIGHT_WRAP_VIEW: usize = 0x460;
    /// Nonzero while the left/right world-wrap view is active for the current
    /// frame (u8, gated by [`WRAPS`]).
    pub const LEFT_WRAP_ACTIVE: usize = 0x678;
    pub const RIGHT_WRAP_ACTIVE: usize = 0x679;
    /// Where the camera is and the point it looks at, as drawn now.
    pub const POSITION: usize = 0x67c;
    pub const LOOK_AT: usize = 0x688;
    /// Where it is going and the point it will look at: the game moves the
    /// camera towards them a little every frame.
    pub const GOAL_POSITION: usize = 0x694;
    pub const GOAL_LOOK_AT: usize = 0x6a0;
    /// The lowest and the highest it may be (i32 each), from the defines
    /// `NFrontend.CAMERA_MIN_HEIGHT` and `CAMERA_MAX_HEIGHT`, which the
    /// constructor reads from the globals [`MIN_HEIGHT_DEFINE`] and
    /// [`MAX_HEIGHT_DEFINE`] (f32 each).
    pub const MIN_HEIGHT: usize = 0x6ec;
    pub const MAX_HEIGHT: usize = 0x6f0;
    pub const MIN_HEIGHT_DEFINE: usize = 0x233e714;
    pub const MAX_HEIGHT_DEFINE: usize = 0x233e770;
    /// Nonzero while the camera may not move (u8): the game's own moves
    /// leave it where it is.
    pub const LOCKED: usize = 0x758;
    /// Nonzero when the map wraps around from its right edge to its left
    /// (u8). The map manager makes its camera with it set (`0x80a16d`).
    pub const WRAPS: usize = 0x778;
}

/// Live view addresses and world-wrap activation flags read from one `CCamera`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CameraViews {
    pub main: usize,
    pub left: usize,
    pub right: usize,
    pub left_active: bool,
    pub right_active: bool,
}

impl CameraViews {
    pub fn read(m: &crate::memory::Memory, camera_ptr: usize) -> eu4_harmony_core_base::Result<Self> {
        let wraps = m.u8(camera_ptr + camera::WRAPS)? != 0;
        let left_active = wraps && m.u8(camera_ptr + camera::LEFT_WRAP_ACTIVE)? != 0;
        let right_active = wraps && m.u8(camera_ptr + camera::RIGHT_WRAP_ACTIVE)? != 0;
        Ok(Self {
            main: camera_ptr + camera::MAIN_VIEW,
            left: camera_ptr + camera::LEFT_WRAP_VIEW,
            right: camera_ptr + camera::RIGHT_WRAP_VIEW,
            left_active,
            right_active,
        })
    }

    /// All three view addresses `[main, left, right]`.
    pub const fn all_addrs(self) -> [usize; 3] {
        [self.main, self.left, self.right]
    }

    /// Active view addresses in priority order (main first, then active wrap
    /// views) together with the valid count (`1..=3`).
    pub const fn active_addrs(self) -> ([usize; 3], usize) {
        let mut out = [self.main, 0, 0];
        let mut len = 1;
        if self.left_active {
            out[len] = self.left;
            len += 1;
        }
        if self.right_active {
            out[len] = self.right;
            len += 1;
        }
        (out, len)
    }

    /// Camera view pointer for each of the 3 mesh render lists: uses the wrap
    /// view when active and falls back to the main view when inactive so
    /// uninitialized wrap transforms never feed LOD selection.
    pub const fn mesh_submission_views(self) -> [usize; 3] {
        [self.main, if self.left_active { self.left } else { self.main }, if self.right_active { self.right } else { self.main }]
    }
}

/// The map (`campaign::globals::MAP`): the province at each pixel.
pub mod grid {
    /// The province IDs (i16), row after row from the bottom row up, each
    /// row [`WIDTH`] long; 0 or less where there is no province.
    pub const IDS: usize = 0x10;
    /// The map's size in pixels (i32 each).
    pub const WIDTH: usize = 0x28;
    pub const HEIGHT: usize = 0x2c;
}

use super::campaign::globals::MAP;
use crate::points::Point;

pub fn points() -> Vec<Point> {
    use self::{camera::*, grid::*};
    vec![
        // The camera's constructor: its class and the heights it may take.
        Point::keep(0x109b871usize, "48 8d 05 d0 ba cb 00 48 89 01", "camera class").uses(&[CLASS]),
        Point::keep(0x109bbbausize, "f3 0f 2c 05 52 2b 2a 01 89 87 ec 06 00 00 f3 0f 2c 05 a0 2b 2a 01 89 87 f0 06 00 00", "camera heights").uses(&[
            MIN_HEIGHT_DEFINE,
            MIN_HEIGHT,
            MAX_HEIGHT_DEFINE,
            MAX_HEIGHT,
        ]),
        // Keeping the camera on the map: where it is and looks now, then
        // where it is going and will look.
        Point::keep(
            0x109d0ffusize,
            "4c 8d 81 88 06 00 00 4c 8b cb 48 8d 91 7c 06 00 00 e8 4b fe ff ff 4c 8d 87 a0 06 00 00 4c 8b cb 48 8d 97 94 06 00 00",
            "camera points",
        )
        .uses(&[LOOK_AT, POSITION, GOAL_LOOK_AT, GOAL_POSITION]),
        // The map manager's camera getter.
        Point::keep(0x5c44e0usize, "48 8b 81 00 12 00 00 c3", "map manager camera").uses(&[IN_MAP_MANAGER]),
        // Finding the province at a point of the map: the map, then its size
        // and the province ID at the point.
        Point::keep(0x109315ausize, "4c 8b 3d 77 cd 2a 01", "map for the province grid").uses(&[MAP]),
        Point::keep(0x10931a5usize, "41 8b 47 28 3b c8 7d 2c 41 3b 5f 2c 7d 26 0f af d8 03 d9 8b cb 49 8b 47 10 48 0f bf 14 58", "province grid")
            .uses(&[WIDTH, HEIGHT, IDS]),
    ]
}
