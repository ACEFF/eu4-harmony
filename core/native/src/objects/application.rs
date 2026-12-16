//! The application (`CEU4Application`), which runs the game's main loop and
//! switches between the main menu and a game by its idler switch
//! (docs/game/interface/main-menu.md, docs/game/interface/window-construction.md).
//! Every idler keeps it at [`idler::APPLICATION`].
use super::GraphicalMap;
use crate::{memory::Memory, points::Point};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_macros::native_object;

/// Globals, by RVA.
pub mod globals {
    /// `CEU4Settings` global pointer.
    pub const SETTINGS: usize = 0x242bde8;
    /// Global `CEU4Application` pointer.
    pub const APP: usize = 0x242bf50;
    /// Pointer to PhysFS's heap-allocated global `CRITICAL_SECTION` (`stateLock`).
    pub const PHYSFS_STATE_LOCK: usize = 0x2339238;
}

/// Shared engine functions, by RVA.
pub mod functions {
    use crate::points::GameFunction;

    /// The game's spin lock helper (`SwitchToThread`), used by parallel stages
    /// and PhysFS opens.
    pub const SPIN: usize = 0x1581820;
    /// CRT `sscanf` helper used by text-save parsing and excluded from
    /// presentation-crossing faults.
    pub const CRT_SSCANF: usize = 0x125b470;
    /// Branch inside `CEU4Application::ResetGame` (`0x210000`) that skips
    /// `history/` reloading when `without_history` (`r13b`) is nonzero.
    pub const RESET_GAME_HISTORY_CHECK: usize = 0x210485;
    /// MSVC `_Allocate<16>(bytes)` used by `std::vector` allocations.
    pub const VECTOR_ALLOC: GameFunction<1> = GameFunction::at(0x950b0);
    /// `(vec, new_buf, new_len, new_cap)`: frees old byte-vector buffer and adopts `new_buf`.
    pub const VECTOR_ADOPT: GameFunction<4> = GameFunction::at(0x419210);
    /// Destructor of `std::vector<u32>` (frees buffer and resets pointers).
    pub const VECTOR_U32_DTOR: GameFunction<1> = GameFunction::at(0x943e0);
}

/// An idler, what the application's frame runs: the main menu, or a game's
/// map manager.
pub mod idler {
    /// The application.
    pub const APPLICATION: usize = 0x330;
}

native_object! {
    /// The global application singleton (`CEU4Application`, at [`globals::APP`]).
    pub struct Application {
        /// Nonzero when an idler switch is pending on the next frame.
        mut switch_pending: bool @ 0x48,
        /// First extra argument passed to the main menu constructor at startup.
        main_menu_arg_a: usize @ 0x350,
        /// Second extra argument passed to the main menu constructor at startup.
        main_menu_arg_b: usize @ 0x358,
        /// The graphical map (`GraphicalMap*`).
        map: Option<GraphicalMap> @ 0x360,
        /// Startup task that populates [`Self::CONTINUE_INFO`].
        continue_task: usize @ 0x5d0,
        /// Continue-game metadata copied by `0x210a80`.
        continue_info: usize @ 0x5d8,
    }
}

impl Application {
    /// Pair of constructor argument offsets passed when rebuilding the main menu.
    pub const MAIN_MENU_ARGS: (usize, usize) = (Self::MAIN_MENU_ARG_A, Self::MAIN_MENU_ARG_B);

    /// Reads the live global application singleton from [`globals::APP`].
    #[inline]
    pub fn current(m: &Memory) -> Result<Option<Self>> {
        Ok(Self::from_addr(m.ptr(m.at(globals::APP))?))
    }
}

pub fn points() -> Vec<Point> {
    vec![
        // The idler switch.
        Point::keep(0x14c2542usize, "c6 41 48 01", "idler switch pending").uses(&[Application::SWITCH_PENDING]),
        // Startup making the main menu.
        Point::keep(0x205841usize, "4d 8b cf 4d 8b 87 58 03 00 00 49 8b 97 50 03 00 00", "main menu made with")
            .uses(&[Application::MAIN_MENU_ARGS.0, Application::MAIN_MENU_ARGS.1]),
        // Setting the continue information, after its task.
        Point::keep(0x2110d0usize, "48 8b 89 d0 05 00 00 48 85 c9 74 05 e8 df 28 50 01", "continue task").uses(&[Application::CONTINUE_TASK]),
        Point::keep(0x210aa8usize, "48 8b b6 d8 05 00 00", "continue information").uses(&[Application::CONTINUE_INFO]),
        // The map manager's frame building the names on the map again,
        // through its application's map.
        Point::keep(0x8152aausize, "49 8b 8d 30 03 00 00 48 8b 89 60 03 00 00 e8 b3 9f 89 00", "map manager's map")
            .uses(&[idler::APPLICATION, Application::MAP]),
        // Global CEU4Application pointer.
        Point::keep(0x81590dusize, "48 8b 0d 3c 66 c1 01", "the application, in the in-game frame").uses(&[globals::APP]),
        // Shared MSVC std::vector allocator and u32 vector destructor.
        Point::keep(functions::VECTOR_ALLOC, "48 83 ec 28 48 81 f9 00 10 00 00 72 2a 48 8d 41 27 48 3b c1 76 36", "MSVC std::vector buffer allocator"),
        Point::keep(functions::VECTOR_ADOPT, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 20 48 8b", "byte vector adopt buffer"),
        Point::keep(functions::VECTOR_U32_DTOR, "40 53 48 83 ec 20 48 8b d9 48 8b 09 48 85 c9 74 3e 48 8b 53 10 48 2b d1", "vector of u32 destructor")
            .uses(&[crate::objects::gui::transparency_mask::CAPACITY]),
    ]
}
