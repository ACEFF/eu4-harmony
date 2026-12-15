//! Low-level binary interface to `eu4.exe`: memory access, baseline check,
//! hooks, jump stubs, dependency point definitions and installation, speed-up
//! switches, native game object layouts, strings/text codec, containers,
//! framework files, splice planning, PhysFS hooks, and developer probe stubs.

#[macro_use]
extern crate eu4_harmony_core_base;
extern crate eu4_harmony_core_native_sys as _;

#[macro_use]
pub mod stub;
#[macro_use]
pub mod mid_hook;
#[macro_use]
pub mod points;
pub mod baseline;
pub mod containers;
pub mod crash;
pub mod game_heap;
pub mod game_string;
pub mod game_text;
pub mod hooks;
pub mod layout;
pub mod memory;
pub mod objects;
pub mod physfs;
pub mod probes;
pub mod save_sum;
pub mod speed_up;
pub mod splice;
#[cfg(any(test, feature = "testing"))]
pub mod test_image;
pub mod text_lexer;

pub use memory::{hooked_memory, memory, set_memory};
