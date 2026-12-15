//! A province becoming a conversion center stops being another center's
//! target. Both creation paths forget the old center's target but leave the
//! province referring to it: normal later removal cannot find that province
//! and leaves a dangling pointer (docs/game/provinces/reformation-centers.md).
//! Complete that detach at the two writes, before the new center is installed,
//! using the game's setter so conversion progress and map colors follow it.
use eu4_harmony_core_native::points::{GameFunction, Point};

const CREATE_DETACH: usize = 0xdae38f;
const CREATE_DETACHED: usize = 0xdae397;
const POLICY_DETACH: usize = 0xd37b17;
const POLICY_DETACHED: usize = 0xd37b1f;
/// `(province, &progress, center)`: updates both province fields and marks
/// the map colors stale when the conversion is cleared.
const SET_CONVERSION: GameFunction<3> = GameFunction::at(0xa16a50);
const PROGRESS: usize = 0x830;
const CONVERTING_CENTER: usize = 0x838;
const CENTER_TARGET: usize = 0x20;

pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

/// Only reached after the game has discarded this province as the old
/// center's target. The source's located center is left for creation to set.
fn detached(province: usize) {
    let progress = 0i32;
    if let Err(e) = SET_CONVERSION.call(&eu4_harmony_core_native::hooked_memory(), [province, (&raw const progress) as usize, 0]) {
        log!("repair: a new conversion center's source was not detached from its old conversion: {e}");
    }
}

mid_hook! {
    /// The manager's successful creation: `rax` is the old center, `rbp` the
    /// province, `rdi` the new center and `rcx` zero. Replay both displaced moves.
    CREATE_DETACH_HOOK(ctx) -> Done = CREATE_DETACHED => {
        unsafe { *((ctx.rax + CENTER_TARGET) as *mut usize) = ctx.rcx };
        detached(ctx.rbp);
        ctx.rbx = unsafe { *((ctx.rdi + 0x10) as *const usize) };
        Exit::Done
    }
}

mid_hook! {
    /// The trading policy's successful creation: `rax` is the old center, `rdi`
    /// the province, `rsi` the new center and `rdx` zero. Earlier refusals never
    /// reach this point; replay both displaced moves.
    POLICY_DETACH_HOOK(ctx) -> Done = POLICY_DETACHED => {
        unsafe { *((ctx.rax + CENTER_TARGET) as *mut usize) = ctx.rdx };
        detached(ctx.rdi);
        ctx.rbp = unsafe { *((ctx.rsi + 0x10) as *const usize) };
        Exit::Done
    }
}

fn points() -> Vec<Point> {
    vec![
        Point::keep(0xdae383usize, "48 8b 85 38 08 00 00 48 85 c0 74 08", "center creation tests the source's converting center").uses(&[CONVERTING_CENTER]),
        Point::mid_hook(CREATE_DETACH, "48 89 48 20 48 8b 5f 10", "center creation detaches both conversion references", &CREATE_DETACH_HOOK)
            .uses(&[CENTER_TARGET]),
        Point::keep(CREATE_DETACHED, "48 89 7c 24 50 48 c7 c5 ff ff ff ff", "center creation after detaching its source"),
        Point::keep(0xd37b0busize, "48 8b 87 38 08 00 00 48 85 c0 74 08", "policy center creation tests the source's converting center")
            .uses(&[CONVERTING_CENTER]),
        Point::mid_hook(POLICY_DETACH, "48 89 50 20 48 8b 6e 10", "policy center creation detaches both conversion references", &POLICY_DETACH_HOOK)
            .uses(&[CENTER_TARGET]),
        Point::keep(POLICY_DETACHED, "48 89 74 24 60 49 c7 c7 ff ff ff ff", "policy center creation after detaching its source"),
        Point::keep(SET_CONVERSION, "8b 02 89 81 30 08 00 00 4c 89 81 38 08 00 00", "set a province's converting center and progress")
            .uses(&[PROGRESS, CONVERTING_CENTER]),
    ]
}
