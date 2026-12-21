//! The single player setup, the main menu's page 3 (`gamesetup.cpp`), and
//! the text the `-start_tag` launch option leaves for it
//! (docs/game/interface/main-menu.md).
use super::{campaign::Tag, MainMenu};
use crate::{game_string, layout::NativeString, points::Point};
use eu4_harmony_core_macros::native_object;

native_object! {
    /// Single-player setup page (`CGameSetup`, vtable [`Self::CLASS`], main menu page 3).
    pub struct GameSetup {
        /// Embedded page interface held in [`MainMenu::PAGES`] (vtable [`Self::INTERFACE_CLASS`]).
        addr interface @ 0x28,
        /// Owning main menu (`MainMenu*`).
        main_menu: Option<MainMenu> @ 0x30,
        /// PhysFS path of the selected save (`std::string`).
        sub save_path: NativeString @ 0x338,
        /// Nonzero when the selected save lives in Steam Cloud.
        mut cloud_save: bool @ 0x358,
        /// Save list selection index (`i32`, `-1` for none).
        mut save_index: i32 @ 0x35c,
        /// Country tag played by the selected save (`Tag`).
        mut save_player: Tag @ 0xc48,
        /// Nonzero once a game start has been triggered (cleared only by the constructor).
        started: bool @ 0x2cb0,
    }
}

impl GameSetup {
    /// Setup page vtable RVA.
    pub const CLASS: usize = 0x1d5e278;
    /// Embedded page interface vtable RVA (at [`Self::INTERFACE`]).
    pub const INTERFACE_CLASS: usize = 0x1d5e320;
    /// Global `std::string` (`-start_tag`) consumed when entering setup.
    pub const START_TAG: usize = 0x1fd39a8;
}

pub fn points() -> Vec<Point> {
    vec![
        // The constructor: its main menu, its classes and its interface.
        Point::keep(0x110878busize, "49 89 74 24 30", "single player setup main menu").uses(&[GameSetup::MAIN_MENU]),
        Point::keep(
            0x11087b0usize,
            "48 8d 05 c1 5a c5 00 49 89 04 24 48 8d 05 d6 5a c5 00 48 89 03 48 8d 05 54 5b c5 00 49 89 44 24 28",
            "single player setup classes",
        )
        .uses(&[GameSetup::CLASS, GameSetup::INTERFACE_CLASS, GameSetup::INTERFACE]),
        // The continue box writing the save it continues into the setup.
        Point::keep(0x10ef790usize, "41 89 b4 24 5c 03 00 00", "continue box save index").uses(&[GameSetup::SAVE_INDEX]),
        Point::keep(0x10ef7afusize, "49 8d 8c 24 38 03 00 00 4c 8b c6 e8 51 59 fa fe 41 88 bc 24 58 03 00 00", "continue box save path")
            .uses(&[GameSetup::SAVE_PATH, GameSetup::CLOUD_SAVE]),
        Point::keep(0x10ef7e3usize, "49 89 9c 24 48 0c 00 00 49 8b cc e8 4d 17 04 00", "continue box save player").uses(&[GameSetup::SAVE_PLAYER]),
        // Its start.
        Point::keep(0x11202a5usize, "c6 81 b0 2c 00 00 01", "single player setup started").uses(&[GameSetup::STARTED]),
        // Entering the setup: whether `-start_tag` left a country, and its text.
        Point::keep(0x110e7b4usize, "83 3d fd 51 ec 00 00", "start tag set").uses(&[GameSetup::START_TAG + game_string::SIZE]),
        Point::keep(0x110e7e6usize, "48 8d 3d bb 51 ec 00 4c 8b c7 48 83 3d c8 51 ec 00 10 4c 0f 43 05 a8 51 ec 00", "start tag text")
            .uses(&[GameSetup::START_TAG, GameSetup::START_TAG + game_string::CAPACITY]),
    ]
}
