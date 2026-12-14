//! The application, which runs the game's main loop and switches between the
//! main menu and a game by its idler switch (docs/game/interface/main-menu.md,
//! docs/game/interface/window-construction.md). Every idler keeps it at
//! [`idler::APPLICATION`].

/// Globals, by RVA.
pub mod globals {
    /// `CEU4Settings` global pointer.
    pub const SETTINGS: usize = 0x242bde8;
    /// Pointer to PhysFS's heap-allocated global `CRITICAL_SECTION` (`stateLock`).
    pub const PHYSFS_STATE_LOCK: usize = 0x2339238;
}

/// Shared engine functions, by RVA.
pub mod functions {
    /// The game's spin lock helper (`SwitchToThread`), used by parallel stages
    /// and PhysFS opens.
    pub const SPIN: usize = 0x1581820;
    /// CRT `sscanf` helper used by text-save parsing and excluded from
    /// presentation-crossing faults.
    pub const CRT_SSCANF: usize = 0x125b470;
    /// Branch inside `CEU4Application::ResetGame` (`0x210000`) that skips
    /// `history/` reloading when `without_history` (`r13b`) is nonzero.
    pub const RESET_GAME_HISTORY_CHECK: usize = 0x210485;
}

/// An idler, what the application's frame runs: the main menu, or a game's
/// map manager.
pub mod idler {
    /// The application.
    pub const APPLICATION: usize = 0x330;
}

/// An idler switch is pending, u8: the application's frame switches to the
/// idler it keeps, such as a game's.
pub const SWITCH_PENDING: usize = 0x48;
/// What the main menu is made with, besides the application: startup hands
/// these two to its constructor.
pub const MAIN_MENU_ARGS: (usize, usize) = (0x350, 0x358);
/// The continue box's information (`0x210a80` copies it), and a task of
/// startup's that fills it in, which whatever touches it waits for first.
pub const CONTINUE: usize = 0x5d8;
pub const CONTINUE_TASK: usize = 0x5d0;
/// The map the game draws (`objects::text::map`).
pub const MAP: usize = 0x360;

use crate::points::Point;

pub fn points() -> Vec<Point> {
    vec![
        // The idler switch.
        Point::keep(0x14c2542usize, "c6 41 48 01", "idler switch pending").uses(&[SWITCH_PENDING]),
        // Startup making the main menu.
        Point::keep(0x205841usize, "4d 8b cf 4d 8b 87 58 03 00 00 49 8b 97 50 03 00 00", "main menu made with").uses(&[MAIN_MENU_ARGS.0, MAIN_MENU_ARGS.1]),
        // Setting the continue information, after its task.
        Point::keep(0x2110d0usize, "48 8b 89 d0 05 00 00 48 85 c9 74 05 e8 df 28 50 01", "continue task").uses(&[CONTINUE_TASK]),
        Point::keep(0x210aa8usize, "48 8b b6 d8 05 00 00", "continue information").uses(&[CONTINUE]),
        // The map manager's frame building the names on the map again,
        // through its application's map.
        Point::keep(0x8152aausize, "49 8b 8d 30 03 00 00 48 8b 89 60 03 00 00 e8 b3 9f 89 00", "map manager's map")
            .uses(&[crate::objects::campaign::map_manager::APPLICATION, MAP]),
    ]
}
