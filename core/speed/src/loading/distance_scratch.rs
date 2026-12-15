//! Keep the target province list's allocation during one country's distance
//! rebuild. With source provinces, the native rebuild still fills the list
//! afresh for every target. All distance writes stay in their original order.
//! See docs/game/program/saves.md, "Country distance scratch space".
use eu4_harmony_core_native::{points::Point, speed_up::SpeedUp};

const INITIALIZE: usize = 0x2d0b5d;
const INITIALIZED: usize = 0x2d0b65;
const TARGET: usize = 0x2d1220;
const FILL: usize = 0x2d1236;
const RESERVE: usize = 0x2d1251;
const GROW: usize = 0x2d1256;
const APPEND: usize = 0x2d12c3;
const CLEAR: usize = 0x2d2036;
const CLEARED: usize = 0x2d2048;
const STORE: usize = 0x2d2052;
const FINISH: usize = 0x2d20c8;
const FINISHED: usize = 0x2d20d0;

pub const SPEED_UP: SpeedUp = SpeedUp::new("distance-scratch", "loading", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::keep(0x2d0b45usize, "48 8d ac 24 08 fc ff ff 48 81 ec f8 04 00 00", "country distance scratch stack frame"),
        Point::keep(0x2d11ddusize, "66 89 bd 58 04 00 00 66 89 bd 50 04 00 00", "country distance minima initialized for each target"),
        Point::keep(
            0x2d15d0usize,
            "48 8b 4d d8 48 89 4c 24 68 48 63 45 e4 48 8d 04 81 48 89 45 80 48 3b c8 0f 84 34 0a 00 00",
            "country distance pair loop uses the assembled source list",
        ),
        Point::mid_hook(INITIALIZE, "89 44 24 30 89 44 24 60", "country distance scratch initialized once", &INITIALIZE_HOOK),
        Point::mid_hook(
            TARGET,
            "48 89 54 24 38 4c 89 64 24 40 41 8b fc 48 c7 44 24 48 00 00 00 00",
            "country distance target retains its scratch capacity",
            &TARGET_HOOK,
        ),
        Point::keep(FILL, "45 8b c4 4d 8b a5 40 23 00 00", "country distance target filled afresh"),
        Point::mid_hook(RESERVE, "45 85 ff 7e 6d", "country distance target uses its retained capacity", &RESERVE_HOOK),
        Point::keep(APPEND, "4d 3b f4 0f 84 2c 01 00 00", "country distance target appends its current provinces"),
        Point::mid_hook(CLEAR, "4c 8b 4c 24 40 4d 85 c9 74 08 49 8b c9 e8 a8 74 46 01", "country distance target keeps its scratch allocation", &CLEAR_HOOK),
        Point::keep(CLEARED, "4c 8b 7c 24 70 4c 8b 74 24 78", "country distance proceeds to the next target"),
        Point::keep(STORE, "44 0f b7 8d 50 04 00 00 44 0f b7 85 58 04 00 00", "country distance writes both default minima without source provinces"),
        Point::mid_hook(FINISH, "48 89 45 d0 44 89 65 e4", "country distance scratch released once", &FINISH_HOOK),
    ]
}

fn release(block: usize, capacity: usize) {
    if block != 0 {
        eu4_harmony_core_native::game_heap::delete(&eu4_harmony_core_native::hooked_memory(), block, capacity * 4)
            .expect("the native scratch allocation must be released");
    }
}

mid_hook! {
    /// The scratch vector is at rsp+0x38: vtable, pointer, capacity, length.
    /// No allocation exists on the early return before the country loop.
    INITIALIZE_HOOK(ctx) -> Next = INITIALIZED => {
        unsafe {
            *(ctx.stack_addr(0x30) as *mut u32) = ctx.eax();
            *(ctx.stack_addr(0x60) as *mut u32) = ctx.eax();
            *(ctx.stack_addr(0x40) as *mut u64) = 0;
            *(ctx.stack_addr(0x48) as *mut u64) = 0;
        }
        Exit::Next
    }
}

mid_hook! {
    TARGET_HOOK(ctx) -> Fill = FILL, Store = STORE => {
        // With no source provinces the native product loop is empty. Its
        // target list is discarded without reading an item, and both
        // minima stay at the native 64000 initialized before this site.
        if unsafe { *(ctx.frame_addr(-0x1c) as *const i32) } == 0 {
            return Exit::Store;
        }
        unsafe {
            *(ctx.stack_addr(0x38) as *mut usize) = ctx.rdx;
            ctx.set_edi(*(ctx.stack_addr(0x48) as *const u32));
            *(ctx.stack_addr(0x4c) as *mut u32) = 0;
        }
        Exit::Fill
    }
}

mid_hook! {
    RESERVE_HOOK(ctx) -> Grow = GROW, Append = APPEND => {
        if (ctx.r15d() as i32) <= (ctx.edi() as i32) {
            Exit::Append
        } else {
            Exit::Grow
        }
    }
}

mid_hook! {
    /// The native instructions just before this site clear the length. Only
    /// the free is omitted; the buffer and capacity stay local to this call.
    CLEAR_HOOK(_ctx) -> Cleared = CLEARED => {
        Exit::Cleared
    }
}

mid_hook! {
    FINISH_HOOK(ctx) -> Finished = FINISHED => {
        let block = unsafe { *(ctx.stack_addr(0x40) as *const usize) };
        let capacity = unsafe { *(ctx.stack_addr(0x48) as *const u32) as usize };
        release(block, capacity);
        unsafe {
            *(ctx.frame_addr(-0x30) as *mut usize) = ctx.rax;
            *(ctx.frame_addr(-0x1c) as *mut u32) = ctx.r12d();
        }
        Exit::Finished
    }
}
