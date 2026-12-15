//! The mods' extensions, remote control only: reloading one, wired to the Lua
//! host through `capabilities::CapabilityHooks`.
use eu4_harmony_core_world::{fail, Caller, GResult, Status};
use eu4_harmony_remote::extensions::Reloaded;

/// The group's dependency points: none of its own.
pub fn points() -> Vec<eu4_harmony_core_native::points::Point> {
    Vec::new()
}

fn reload(caller: Caller, args: eu4_harmony_remote::extensions::args::Reload) -> GResult<Reloaded> {
    if let Caller::Extension(_) = caller {
        return fail(Status::Unavailable, "only remote control reloads extensions");
    }
    match crate::hooks() {
        Some(h) => (h.reload_extension)(caller, args),
        None => fail(Status::Unavailable, "extension host unavailable"),
    }
}

crate::catalogue::bind! {
    eu4_harmony_remote::extensions: ExtensionRequest => ExtensionAnswer;
    Reload => caller reload;
}
