//! What the OS main thread prepares while holding `WorldGate` before releasing
//! the world lock to the simulation thread: the parts of the game's drawing
//! (and post-draw work) that read the world, draw into an interface texture, or
//! prepare live GUI lists so subsequent prepared and L1 draws never read
//! mutable world state concurrently with `CWorld::DailyUpdate`.
//!
//! - [`scene`], before tooltips when staging a prepared frame: rebuilds
//!   the first GUI scene's prepared draw, cursor-hit, and owner lists from the
//!   live scene tree (`0x14dd010`'s CPU pass), after `0x14e9fa0` and deferred
//!   calls may have freed GUI elements whose embedded scene nodes (such as
//!   `CScrollbar+0x528`) bypass `0x14db6a0`.
//! - [`tooltips`], after the scene lists are fresh: updates tooltips
//!   ([`super::tooltip`]) so prepared/L1 frames skip the post-draw `0x6eb6e0`
//!   call (inline/paused frames run `0x6eb6e0` after `0xe1ac80` natively).
//! - [`frame`], for a prepared frame, in the drawing's order: its two first
//!   steps (docs/game/interface/frame-lifecycle.md, "The drawing's first
//!   steps"), the off-screen passes' rebuilds, the map's names when due
//!   (docs/game/interface/map-drawing-reads.md), and always-visible ambient map
//!   border meshes across all three camera views. Prepared/L1 draws then skip
//!   the first steps, skip map-name rebuilds, and run off-screen passes with no
//!   rebuilds requested.
use super::{direct1, direct3, is_prepared_draw, IDLER_MAP, SETTINGS};
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{Application, Camera, GraphicalMap, InGameIdler};
use eu4_harmony_core_native::points::{GameFunction, Point};
use std::sync::atomic::{AtomicU32, Ordering};

pub(super) fn points() -> Vec<Point> {
    vec![
        // cmp byte ptr [rbx + 0x25a0], 0: the names due, in the 3D map's drawing.
        Point::keep(0x10a5b55, "80 bb a0 25 00 00 00", "the map's names due").uses(&[GraphicalMap::NAMES_DUE]),
        // mov dword ptr [rbx + 0x638], 15; mov rcx, rbx; call 0x10a9be0; mov byte ptr [rbx + 0x25a0], 0.
        // Prepared/L1 draws jump past `0x10a9be0` without clearing `GraphicalMap::NAMES_DUE`
        // so mid-day name invalidations never halt L1 rendering and are rebuilt
        // safely by `prepare::make_names` at the next full frame.
        Point::mid_hook(NAMES_MADE, "c7 83 38 06 00 00 0f 00 00 00", "the map's names made in the drawing", &NAMES_MADE_HOOK).uses(&[MAP_NAMES_LEVEL]),
        Point::keep(NAMES_GO_ON, "48 8b cb e8 61 40 00 00 c6 83 a0 25 00 00 00", "the map's names call in the drawing").uses(&[GraphicalMap::NAMES_DUE]),
        Point::keep(NAMES_SKIP, "4c 8b 4b 60 4d 8b c5", "after the map's names in the drawing"),
        // cmp byte ptr [r15 + 0x34], 0; jne; cmp byte ptr [r15 + 0x44], 0; je
        Point::keep(0x818619, "41 80 7f 34 00 75 07 41 80 7f 44 00 74 3a", "the map mode's colors' flags").uses(&[IDLER_COLORS_DUE, IDLER_COLORS_ASKED]),
        // comiss xmm0, [floor]: the ambient sound's floor of the master volume.
        Point::keep(0x8185f6, "0f 2f 05 db 93 5a 01", "the ambient sound's volume floor").uses(&[VOLUME_FLOOR]),
        Point::keep(AMBIENT, "48 8b c4 4c 89 40 18 48 89 50 10 48 89 48 08 55 53 56 57", "the ambient sound"),
        Point::keep(CLOCK, "48 89 5c 24 08 57 48 83 ec 20 48 8b d9", "the colors' clock"),
        // lea rax, [r15 + 0x33d]; lea r10, [r15 + 0x33c]; lea r11, [r15 + 0x33a];
        // lea r9, [r15 + 0x339]; lea r8, [r15 + 0x338]: the passes' bytes.
        Point::mid_hook(
            PASSES_ASKED,
            "49 8d 87 3d 03 00 00 4d 8d 97 3c 03 00 00 4d 8d 9f 3a 03 00 00 4d 8d 8f 39 03 00 00 4d 8d 87 38 03 00 00",
            "the off-screen passes' bytes, in the drawing",
            &PASSES_ASKED_HOOK,
        )
        .uses(&[IDLER_PASSES, IDLER_PASSES + 1, IDLER_PASSES + 2, IDLER_PASSES + 4, IDLER_PASSES + 5]),
        // mov [rsp + 0x30], rax; mov [rsp + 0x28], r10; mov [rsp + 0x20], r11;
        // mov rdx, [r15 + 0x1200]; call PASSES
        Point::keep(PASSES_ASKED_GO_ON, "48 89 44 24 30 4c 89 54 24 28 4c 89 5c 24 20 49 8b 97 00 12 00 00 e8 26 c9 88 00", "the off-screen passes called")
            .uses(&[InGameIdler::CAMERA]),
        Point::keep(PASSES, "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20 57 41 54", "the off-screen passes"),
        Point::mid_hook(PASSES_SUFFIX, "48 8b 3d c4 11 15 01", "the off-screen passes' camera suffix", &PASSES_SUFFIX_HOOK).uses(&[SETTINGS]),
        Point::keep(PASSES_SUFFIX_GO_ON, "80 bf 3b 01 00 00 00", "the off-screen passes' camera suffix goes on"),
        Point::keep(PASSES_SUFFIX_EPILOGUE, "48 8b 5c 24 30 48 8b 74 24 38 48 83 c4 20 5f c3", "the off-screen passes' epilogue"),
        // Camera main view passed to entity system update (0x81586a):
        // mov rcx, [r13 + 0x1200]; lea rax, [rcx + 0x30]
        Point::keep(0x81586a, "49 8b 8d 00 12 00 00 48 8d 41 30", "the camera's main view for 3D mesh submission")
            .uses(&[InGameIdler::CAMERA, Camera::MAIN_VIEW]),
        // CGraphicalMap::UpdateAmbientObjects (0x10a8180): 16 horizontal buckets at map+0x120 (stride 0x38)
        // and the camera's world-wrap views (+0x248 left, +0x460 right) gated by +0x778 and +0x678/+0x679.
        Point::keep(0x10a8200, "49 8d bc 24 2c 01 00 00 48 89 bd 40 01 00 00 bb 10 00 00 00", "the map's ambient object buckets")
            .uses(&[MAP_AMBIENT_BUCKETS + 0xc, MAP_AMBIENT_BUCKET_COUNT]),
        Point::keep(
            0x10a8247,
            "49 8b 44 24 20 80 b8 78 07 00 00 00 74 12 80 b8 78 06 00 00 00 74 09 4c 8d a8 48 02 00 00",
            "the camera's left world-wrap view",
        )
        .uses(&[Camera::WRAPS, Camera::LEFT_WRAP_ACTIVE, Camera::LEFT_WRAP_VIEW]),
        Point::keep(
            0x10a8272,
            "49 8b 44 24 20 80 b8 78 07 00 00 00 0f 84 fe 02 00 00 80 b8 79 06 00 00 00 0f 84 f1 02 00 00 4c 8d a8 60 04 00 00",
            "the camera's right world-wrap view",
        )
        .uses(&[Camera::WRAPS, Camera::RIGHT_WRAP_ACTIVE, Camera::RIGHT_WRAP_VIEW]),
        Point::keep(0x10a84b0, "4c 8d 77 f4 49 8b 46 20 49 2b 46 18 48 c1 f8 03", "an ambient bucket's object list")
            .uses(&[AMBIENT_BUCKET_OBJECTS, AMBIENT_BUCKET_OBJECTS_END]),
        Point::keep(0x10a84e0, "49 8b 46 18 48 8b 0c d8 48 8b 41 58", "an ambient object's type pointer").uses(&[AMBIENT_BUCKET_OBJECTS, AMBIENT_OBJECT_TYPE]),
        Point::keep(0x10a84f1, "8b 90 80 00 00 00 85 d2 7e 0c 39 90 88 00 00 00", "an ambient type's instance limit")
            .uses(&[AMBIENT_TYPE_MAX, AMBIENT_TYPE_COUNT]),
        Point::keep(0x10a8507, "80 79 60 00 0f 85 c0 00 00 00 80 79 68 00", "an ambient object's spawned and hidden flags")
            .uses(&[AMBIENT_OBJECT_SPAWNED, AMBIENT_OBJECT_HIDDEN]),
        Point::keep(0x10a8520, "40 38 b8 84 00 00 00", "an ambient type's always_visible flag").uses(&[AMBIENT_TYPE_ALWAYS_VISIBLE]),
        Point::keep(0x10a852d, "b9 28 00 00 00 e8 9d ad 98 00", "an ambient object instance's allocation size").uses(&[AMBIENT_INSTANCE_SIZE]),
        Point::keep(0x10a8555, "49 8b 94 24 a8 04 00 00 49 3b 94 24 b0 04 00 00", "the map's spawned ambient instances end and capacity")
            .uses(&[MAP_AMBIENT_INSTANCES + 8, MAP_AMBIENT_INSTANCES + 16]),
        Point::keep(0x10a85a3, "4c 8d 44 24 20 49 8d 8c 24 a0 04 00 00", "the map's spawned ambient instances vector").uses(&[MAP_AMBIENT_INSTANCES]),
        Point::keep(0x10a85c3, "48 8b 41 58 ff 80 88 00 00 00", "an ambient type's spawned counter increment").uses(&[AMBIENT_OBJECT_TYPE, AMBIENT_TYPE_COUNT]),
        Point::keep(0x10a85eb, "48 83 c7 38", "an ambient bucket's stride").uses(&[AMBIENT_BUCKET_STRIDE]),
        Point::keep(0x10a865f, "4c 8b 43 08 4d 85 c0 74 29", "an ambient instance's entity pointer").uses(&[AMBIENT_INSTANCE_ENTITY]),
        Point::keep(AMBIENT_INSTANCE_CTOR, "48 8b c4 48 89 58 20 55 56 57 41 56 41 57 48 8d", "ambient object instance constructor"),
        // 3D entity visibility and mesh submission (0x14f5c40 -> 0x15400a0 -> 0x2358840 / 0x23588d0).
        Point::keep(0x14f7f26, "41 80 bd e8 00 00 00 00 0f 84 7a 01 00 00 49 8b 4d 10", "a 3D entity's visible flag and mesh pointer")
            .uses(&[ENTITY_VISIBLE, ENTITY_MESH]),
        Point::keep(0x14f7f78, "49 8b 4d 10 48 8b 01 4d 8b c4 8b b5 98 0e 00 00 8b d6 ff 50 78", "a 3D mesh's submission vtable call")
            .uses(&[ENTITY_MESH, MESH_SUBMIT_SLOT]),
        Point::keep(
            MESH_SUBMIT,
            "4c 8b dc 49 89 5b 10 49 89 73 18 49 89 7b 20 55 49 8d 6b a1 48 81 ec 90 00 00 00 f6 41 50 01",
            "3D mesh submission into view render lists",
        )
        .uses(&[MESH_FLAGS]),
        Point::keep(0x1540200, "48 89 42 08", "a mesh draw item's mesh pointer").uses(&[MESH_DRAW_ITEM_MESH]),
        Point::keep(0x1540224, "49 83 41 08 50", "a mesh draw item's stride").uses(&[MESH_DRAW_ITEM_SIZE]),
        Point::keep(
            0x10a69e0,
            "48 8b 05 59 1e 2b 01 48 8b 0d 52 15 2c 01 48 89 05 53 1e 2b 01 48 8b 05 d4 1e 2b 01 48 89 05 d5 1e 2b 01",
            "3D mesh opaque and transparent render lists (view 0)",
        )
        .uses(&[MESH_OPAQUE_LISTS, MESH_TRANSPARENT_LISTS]),
        Point::keep(
            0x10a6a11,
            "48 8b 05 40 1e 2b 01 48 89 05 41 1e 2b 01 48 8b 05 c2 1e 2b 01 48 89 05 c3 1e 2b 01",
            "3D mesh opaque and transparent render lists (view 1)",
        )
        .uses(&[MESH_OPAQUE_LISTS + MESH_VIEW_STRIDE, MESH_TRANSPARENT_LISTS + MESH_VIEW_STRIDE]),
        Point::keep(
            0x10a6a3b,
            "48 8b 05 2e 1e 2b 01 48 89 05 2f 1e 2b 01 48 8b 05 b0 1e 2b 01 48 89 05 b1 1e 2b 01",
            "3D mesh opaque and transparent render lists (view 2)",
        )
        .uses(&[MESH_OPAQUE_LISTS + 2 * MESH_VIEW_STRIDE, MESH_TRANSPARENT_LISTS + 2 * MESH_VIEW_STRIDE]),
    ]
}

/// The graphical map's names' level, which the names are made for.
const MAP_NAMES_LEVEL: usize = 0x638;
/// The map's names made again (rcx the graphical map, edx the level, r8b
/// whether even for the level they have): from the countries and the
/// provinces, their meshes through the back end. The 3D map's drawing does
/// it when they are due: the level set to 15, which none is, the names made
/// for the level they had, and the flag cleared (`0x10a5b55`–`0x10a5b7f`).
const MAKE_NAMES: GameFunction<3> = eu4_harmony_core_native::objects::campaign::functions::MAKE_NAMES;
const NAMES_MADE: usize = 0x10a5b6d;
const NAMES_GO_ON: usize = 0x10a5b77;
const NAMES_SKIP: usize = 0x10a5b86;

mid_hook! {
    NAMES_MADE_HOOK(ctx) -> GoesOn = NAMES_GO_ON, Skip = NAMES_SKIP => {
        if is_prepared_draw() {
            return Exit::Skip;
        }
        unsafe { *((ctx.rbx + MAP_NAMES_LEVEL) as *mut u32) = 0xf };
        Exit::GoesOn
    }
}
/// The settings' master volume, and the floor above which the ambient sound
/// is worked out.
const MASTER_VOLUME: usize = 0xb4;
const VOLUME_FLOOR: usize = 0x1dc19d8;
/// The ambient sound: the idler's sound object, the graphical map, the camera.
const AMBIENT: GameFunction<3> = GameFunction::at(0x6e7a50);
/// The map mode's colors: the graphical map, the map mode, a second value.
const COLORS: GameFunction<3> = GameFunction::at(eu4_harmony_core_native::objects::map_rva::RENDERER);
/// The clock the colors' refresh is timed by: writes the time at its
/// argument and returns it.
const CLOCK: GameFunction<1> = GameFunction::at(0x5bf840);
/// The in-game idler's fields the first steps read.
const IDLER_SOUND: usize = 0x5a0;
const IDLER_COLORS_DUE: usize = 0x34;
const IDLER_COLORS_ASKED: usize = 0x44;
const IDLER_COLORS_AT: usize = 0x38;
const IDLER_MAP_MODE: usize = 0x2c;
const IDLER_MAP_MODE_ARG: usize = 0x40;
/// The off-screen passes (`0x10a51e0`: the graphical map, the camera, and
/// pointers to five of the idler's bytes from `+0x338`: `+0x338`, `+0x339`,
/// `+0x33a`, `+0x33c`, `+0x33d`), which the drawing calls before its scene:
/// the rebuilds the bytes ask for (the provinces' texture made again from the
/// list of provinces at `[world + 0x1e00] + 0x340`, the trees, `0x13bd3a0`),
/// the bytes cleared after (`+0x339` only once the map's fade `+0x104` is
/// whole), the names set due when a rebuild ran; then what follows the
/// camera, whatever the bytes. The day asks for the rebuild (`0x9f5ee7`) and
/// appends to that list (`0x9f7a12`), with no crossing: run by the drawing
/// thread, the rebuild emptied a vector the day was appending to, and read
/// the provinces as the day changed them (docs/game/interface/map-drawing-reads.md).
/// The main thread runs the passes at the frame's preparation instead, and the
/// drawing thread's call (`0x81887c`–`0x8188b5`) is given five bytes of the
/// framework's, never set, so that it asks for no rebuild.
const PASSES: usize = 0x10a51e0;
const PASSES_ASKED: usize = 0x81887c;
const PASSES_ASKED_GO_ON: usize = 0x81889f;
/// Inside `0x12dab90`, after the flagged rebuilds (`0x12efe40`, trees,
/// `0x13bd3a0`) and right where the camera-dependent suffix (`0x12e8c00`,
/// `0x12e5d30`, `0x12dac90`) begins: `mov rdi, [SETTINGS]`. Main-thread
/// preparation skips this suffix (jumping to the common epilogue `0x12dac7a`)
/// so the drawing thread runs it once with its live camera and without
/// colliding with Direct3D 9's device lock during `Present`
/// (docs/game/interface/drawing-boundaries.md).
const PASSES_SUFFIX: usize = 0x12dac1d;
const PASSES_SUFFIX_GO_ON: usize = 0x12dac24;
const PASSES_SUFFIX_EPILOGUE: usize = 0x12dac7a;
/// Thread ID currently running main-thread `prepare::passes`, or 0.
static SKIP_PASSES_SUFFIX_THREAD: AtomicU32 = AtomicU32::new(0);
const IDLER_PASSES: usize = 0x338;

mid_hook! {
    PASSES_SUFFIX_HOOK(ctx) -> GoesOn = PASSES_SUFFIX_GO_ON, Epilogue = PASSES_SUFFIX_EPILOGUE => {
        let skip = SKIP_PASSES_SUFFIX_THREAD.load(Ordering::Acquire);
        if skip != 0 && skip == eu4_harmony_core_base::thread_id() {
            return Exit::Epilogue;
        }
        ctx.rdi = unsafe { *(eu4_harmony_core_native::hooked_memory().at(SETTINGS) as *const usize) };
        Exit::GoesOn
    }
}

/// The bytes the drawing thread's passes are given: never set, so no
/// rebuild is asked for; the passes write zeros into them as they clear them.
static mut NO_PASSES: [u8; 8] = [0; 8];

mid_hook! {
    PASSES_ASKED_HOOK(ctx) -> Done = PASSES_ASKED_GO_ON => {
        if is_prepared_draw() {
            let base = (&raw mut NO_PASSES) as *mut u8 as usize;
            ctx.r8 = base;
            ctx.r9 = base + 1;
            ctx.r11 = base + 2;
            ctx.r10 = base + 3;
            ctx.rax = base + 4;
        } else {
            ctx.r8 = ctx.r15 + 0x338;
            ctx.r9 = ctx.r15 + 0x339;
            ctx.r11 = ctx.r15 + 0x33a;
            ctx.r10 = ctx.r15 + 0x33c;
            ctx.rax = ctx.r15 + 0x33d;
        }
        Exit::Done
    }
}

/// For a prepared frame drawn concurrently with simulation, in the drawing's
/// order: the first steps, the off-screen passes' rebuilds, the map's names,
/// and retaining always-visible ambient map-frame meshes across all three
/// camera views so L1 panning never exposes the red out-of-bounds strip.
pub(super) fn frame(m: &Memory, idler: InGameIdler) -> eu4_harmony_core_base::Result<()> {
    first_steps(m, idler)?;
    passes(m, idler)?;
    make_names(m)?;
    keep_map_frame_meshes(m, idler)
}

/// The drawing's first steps, as the drawing does them (`0x8185e7`–`0x81865c`).
fn first_steps(m: &Memory, idler: InGameIdler) -> eu4_harmony_core_base::Result<()> {
    let idler_addr = idler.addr();
    let settings = m.ptr(m.at(SETTINGS))?;
    let volume = f32::from_bits(m.u32(settings + MASTER_VOLUME)?);
    let floor = f32::from_bits(m.u32(m.at(VOLUME_FLOOR))?);
    if volume > floor {
        let map = m.ptr(idler_addr + IDLER_MAP)?;
        let camera = idler.camera(m)?.map_or(0, Camera::addr);
        unsafe { direct3(m, AMBIENT)(idler_addr + IDLER_SOUND, map, camera) };
    }
    if m.u8(idler_addr + IDLER_COLORS_DUE)? != 0 || m.u8(idler_addr + IDLER_COLORS_ASKED)? != 0 {
        let mut now = 0i64;
        let at = unsafe { direct1(m, CLOCK)(&mut now as *mut i64 as usize) };
        let now = if at != 0 { m.u64(at)? as i64 } else { now };
        if now >= m.u64(idler_addr + IDLER_COLORS_AT)? as i64 {
            let map = Application::current(m)?.map(|a| a.map(m)).transpose()?.flatten().map_or(0, GraphicalMap::addr);
            let (mode, arg) = (m.u32(idler_addr + IDLER_MAP_MODE)? as usize, m.u32(idler_addr + IDLER_MAP_MODE_ARG)? as usize);
            unsafe { direct3(m, COLORS)(map, mode, arg) };
            m.write(idler_addr + IDLER_COLORS_DUE, &[0])?;
            m.write(idler_addr + IDLER_COLORS_ASKED, &[0])?;
        }
    }
    Ok(())
}

/// The off-screen passes ([`PASSES`]) as the drawing calls them, with the
/// idler's own bytes: only the rebuilds they ask for are done here; when no
/// rebuild byte is set, `0x10a51e0` does nothing to flags or world-derived
/// state and is skipped, and when a rebuild runs, `passes_suffix_stub` skips
/// the camera-dependent suffix (`0x12dac1d..0x12dac7a`) so the drawing thread
/// runs it once without colliding with `Present`.
fn passes(m: &Memory, idler: InGameIdler) -> eu4_harmony_core_base::Result<()> {
    let Some(map) = Application::current(m)?.map(|a| a.map(m)).transpose()?.flatten() else {
        return Ok(());
    };
    let Some(camera) = idler.camera(m)? else {
        return Ok(());
    };
    let idler_addr = idler.addr();
    let mut asked = false;
    for i in [0usize, 1, 2, 4, 5] {
        if m.u8(idler_addr + IDLER_PASSES + i)? != 0 {
            asked = true;
            break;
        }
    }
    if !asked {
        return Ok(());
    }
    struct SkipSuffixGuard;
    impl Drop for SkipSuffixGuard {
        fn drop(&mut self) {
            SKIP_PASSES_SUFFIX_THREAD.store(0, Ordering::Release);
        }
    }
    SKIP_PASSES_SUFFIX_THREAD.store(eu4_harmony_core_base::thread_id(), Ordering::Release);
    let _guard = SkipSuffixGuard;
    let byte = |i: usize| (idler_addr + IDLER_PASSES + i) as *mut u8;
    type Passes = unsafe extern "C" fn(usize, usize, *mut u8, *mut u8, *mut u8, *mut u8, *mut u8);
    let run: Passes = unsafe { std::mem::transmute(m.at(PASSES)) };
    unsafe { run(map.addr(), camera.addr(), byte(0), byte(1), byte(2), byte(4), byte(5)) };
    Ok(())
}

/// The map's names made again when they are due, as the 3D map's drawing
/// makes them.
fn make_names(m: &Memory) -> eu4_harmony_core_base::Result<()> {
    let Some(map) = Application::current(m)?.map(|a| a.map(m)).transpose()?.flatten() else {
        return Ok(());
    };
    if !map.names_due(m)? {
        return Ok(());
    }
    let level = m.u32(map.addr() + MAP_NAMES_LEVEL)?;
    m.write(map.addr() + MAP_NAMES_LEVEL, &15u32.to_le_bytes())?;
    unsafe { direct3(m, MAKE_NAMES)(map.addr(), level as usize, 0) };
    map.set_names_due(m, false)?;
    Ok(())
}

/// Camera and ambient-object offsets used by [`keep_map_frame_meshes`].
///
/// The game renders the decorative wooden top and bottom map borders
/// (`frame_top_*_entity` / `frame_bottom_*_entity`) as `always_visible = yes`
/// ambient objects (`type + 0x84 != 0`) partitioned across 16 horizontal
/// buckets (`map + 0x120`, stride `0x38`). On a normal full frame:
/// 1. `0x10a8180` lazily spawns each bucket's ambient objects only once the
///    camera frustum intersects that bucket.
/// 2. `0x815914` -> `0x14f8180` -> `0x14f5c40` frustum-culls 3D entities into
///    the three per-view mesh draw lists (`0x2358840` opaque, `0x23588d0`
///    transparent, `0x2358960` shadow; stride `0x18` per view).
///
/// On L1 frames, the camera pans (and may activate world-wrap views 1 and 2)
/// without re-running `0x10a8180` or `0x14f8180`. Any border segment that was
/// not spawned yet or was frustum-culled on the previous full frame is missing
/// from `0x2358840[0..3]`, revealing the flat red out-of-bounds strip until the
/// next full frame. Pre-spawning unspawned `always_visible` ambient objects
/// (once per map, ~22 static border meshes) and ensuring each is present in
/// all three views' mesh render lists eliminates the red gap with zero L1 work.
const MAP_AMBIENT_BUCKETS: usize = 0x120;
const MAP_AMBIENT_BUCKET_COUNT: usize = 16;
const AMBIENT_BUCKET_STRIDE: usize = 0x38;
const AMBIENT_BUCKET_OBJECTS: usize = 0x18;
const AMBIENT_BUCKET_OBJECTS_END: usize = 0x20;
const MAP_AMBIENT_INSTANCES: usize = 0x4a0;
const AMBIENT_INSTANCE_SIZE: usize = 0x28;
const AMBIENT_INSTANCE_ENTITY: usize = 0x08;
const AMBIENT_OBJECT_TYPE: usize = 0x58;
const AMBIENT_OBJECT_SPAWNED: usize = 0x60;
const AMBIENT_OBJECT_HIDDEN: usize = 0x68;
const AMBIENT_TYPE_MAX: usize = 0x80;
const AMBIENT_TYPE_ALWAYS_VISIBLE: usize = 0x84;
const AMBIENT_TYPE_COUNT: usize = 0x88;
const ENTITY_MESH: usize = 0x10;
const ENTITY_VISIBLE: usize = 0xe8;
const MESH_FLAGS: usize = 0x50;
const MESH_SUBMIT_SLOT: usize = 0x78;
const MESH_OPAQUE_LISTS: usize = 0x2358840;
const MESH_TRANSPARENT_LISTS: usize = 0x23588d0;
const MESH_VIEW_STRIDE: usize = 0x18;
const MESH_DRAW_ITEM_MESH: usize = 0x08;
const MESH_DRAW_ITEM_SIZE: usize = 0x50;
/// `CAmbientObjectInstance(mem, obj, bucket) -> inst`.
const AMBIENT_INSTANCE_CTOR: GameFunction<3> = GameFunction::at(0xe14cc0);
/// `mesh->vtbl[+0x78](mesh, view_idx, camera_view)`.
const MESH_SUBMIT: GameFunction<3> = GameFunction::at(0x15400a0);

/// Ensures every non-hidden `always_visible = yes` ambient object is spawned
/// and submitted to all three camera views (`0..3`) before releasing
/// `WorldGate` to concurrent/L1 presentation.
fn keep_map_frame_meshes(m: &Memory, idler: InGameIdler) -> eu4_harmony_core_base::Result<()> {
    let Some(map) = Application::current(m)?.map(|a| a.map(m)).transpose()?.flatten() else {
        return Ok(());
    };
    let Some(camera) = idler.camera(m)? else {
        return Ok(());
    };
    pre_spawn_always_visible_ambient(m, map.addr())?;
    submit_always_visible_ambient_meshes(m, map.addr(), camera)
}

fn within_spawn_limit(max_instances: i32, current_instances: i32) -> bool {
    max_instances <= 0 || current_instances <= max_instances
}

fn pre_spawn_always_visible_ambient(m: &Memory, map: usize) -> eu4_harmony_core_base::Result<()> {
    for bucket_idx in 0..MAP_AMBIENT_BUCKET_COUNT {
        let bucket = map + MAP_AMBIENT_BUCKETS + bucket_idx * AMBIENT_BUCKET_STRIDE;
        let begin = m.ptr(bucket + AMBIENT_BUCKET_OBJECTS)?;
        let end = m.ptr(bucket + AMBIENT_BUCKET_OBJECTS_END)?;
        if begin == 0 || end <= begin || !(end - begin).is_multiple_of(8) {
            continue;
        }
        let count = (end - begin) / 8;
        for i in 0..count {
            let obj = m.ptr(begin + i * 8)?;
            if obj == 0 {
                continue;
            }
            let obj_type = m.ptr(obj + AMBIENT_OBJECT_TYPE)?;
            if obj_type == 0 || m.u8(obj_type + AMBIENT_TYPE_ALWAYS_VISIBLE)? == 0 {
                continue;
            }
            if m.u8(obj + AMBIENT_OBJECT_SPAWNED)? != 0 || m.u8(obj + AMBIENT_OBJECT_HIDDEN)? != 0 {
                continue;
            }
            let max_instances = m.i32(obj_type + AMBIENT_TYPE_MAX)?;
            let cur_instances = m.i32(obj_type + AMBIENT_TYPE_COUNT)?;
            if !within_spawn_limit(max_instances, cur_instances) {
                continue;
            }
            let mem = eu4_harmony_core_native::game_heap::new(m, AMBIENT_INSTANCE_SIZE)?;
            if mem == 0 {
                continue;
            }
            let inst = unsafe { direct3(m, AMBIENT_INSTANCE_CTOR)(mem, obj, bucket) };
            push_ptr_vec(m, map + MAP_AMBIENT_INSTANCES, inst)?;
            if m.u8(obj + AMBIENT_OBJECT_SPAWNED)? != 1 {
                m.write(obj_type + AMBIENT_TYPE_COUNT, &(cur_instances.saturating_add(1)).to_le_bytes())?;
            }
            m.write(obj + AMBIENT_OBJECT_SPAWNED, &[1])?;
        }
    }
    Ok(())
}

fn push_ptr_vec(m: &Memory, vec_addr: usize, value: usize) -> eu4_harmony_core_base::Result<()> {
    let end = m.ptr(vec_addr + 8)?;
    let cap = m.ptr(vec_addr + 16)?;
    if end != 0 && end < cap {
        m.write(end, &value.to_le_bytes())?;
        m.write(vec_addr + 8, &(end + 8).to_le_bytes())?;
    } else {
        let mut slot = value;
        unsafe { direct3(m, eu4_harmony_core_native::game_heap::PTR_VEC_EMPLACE_REALLOC)(vec_addr, end, &mut slot as *mut usize as usize) };
    }
    Ok(())
}

fn submit_always_visible_ambient_meshes(m: &Memory, map: usize, camera: Camera) -> eu4_harmony_core_base::Result<()> {
    let begin = m.ptr(map + MAP_AMBIENT_INSTANCES)?;
    let end = m.ptr(map + MAP_AMBIENT_INSTANCES + 8)?;
    if begin == 0 || end <= begin || !(end - begin).is_multiple_of(8) {
        return Ok(());
    }
    let submit_addr = m.at(MESH_SUBMIT.rva());
    let count = (end - begin) / 8;
    // Collect the small set (~22) of eligible `always_visible` border meshes
    // first so view-list checks avoid allocating and hashing full scene-wide
    // `HashSet`s (hundreds to thousands of unrelated 3D meshes) every frame.
    let mut candidates = Vec::with_capacity(32);
    for i in 0..count {
        let inst = m.ptr(begin + i * 8)?;
        if inst == 0 {
            continue;
        }
        let obj = m.ptr(inst)?;
        if obj == 0 || m.u8(obj + AMBIENT_OBJECT_HIDDEN)? != 0 {
            continue;
        }
        let obj_type = m.ptr(obj + AMBIENT_OBJECT_TYPE)?;
        if obj_type == 0 || m.u8(obj_type + AMBIENT_TYPE_ALWAYS_VISIBLE)? == 0 {
            continue;
        }
        let entity = m.ptr(inst + AMBIENT_INSTANCE_ENTITY)?;
        if entity == 0 || m.u8(entity + ENTITY_VISIBLE)? == 0 {
            continue;
        }
        let mesh = m.ptr(entity + ENTITY_MESH)?;
        if mesh == 0 || (m.u8(mesh + MESH_FLAGS)? & 1) == 0 {
            continue;
        }
        let vtable = m.ptr(mesh)?;
        if vtable == 0 || m.ptr(vtable + MESH_SUBMIT_SLOT)? != submit_addr {
            continue;
        }
        candidates.push(mesh);
    }
    if candidates.is_empty() {
        return Ok(());
    }
    candidates.sort_unstable();
    candidates.dedup();

    let camera_views = camera.views(m)?.mesh_submission_views();
    let mut seen = vec![false; candidates.len()];
    for (view_idx, &camera_view) in camera_views.iter().enumerate() {
        seen.fill(false);
        let mut remaining = candidates.len();
        let offset = view_idx * MESH_VIEW_STRIDE;
        mark_submitted_candidates(m, m.at(MESH_OPAQUE_LISTS) + offset, &candidates, &mut seen, &mut remaining)?;
        if remaining > 0 {
            mark_submitted_candidates(m, m.at(MESH_TRANSPARENT_LISTS) + offset, &candidates, &mut seen, &mut remaining)?;
        }
        if remaining > 0 {
            for (&mesh, &already) in candidates.iter().zip(&seen) {
                if !already {
                    unsafe { direct3(m, MESH_SUBMIT)(mesh, view_idx, camera_view) };
                }
            }
        }
    }
    Ok(())
}

fn mark_submitted_candidates(m: &Memory, vec_addr: usize, candidates: &[usize], seen: &mut [bool], remaining: &mut usize) -> eu4_harmony_core_base::Result<()> {
    let begin = m.ptr(vec_addr)?;
    let end = m.ptr(vec_addr + 8)?;
    let Some(count) = mesh_list_item_count(begin, end) else {
        return Ok(());
    };
    for i in 0..count {
        if *remaining == 0 {
            break;
        }
        let mesh = m.ptr(begin + i * MESH_DRAW_ITEM_SIZE + MESH_DRAW_ITEM_MESH)?;
        if let Ok(idx) = candidates.binary_search(&mesh) {
            if !seen[idx] {
                seen[idx] = true;
                *remaining -= 1;
            }
        }
    }
    Ok(())
}

fn mesh_list_item_count(begin: usize, end: usize) -> Option<usize> {
    if begin == 0 || end <= begin {
        return None;
    }
    let bytes = end - begin;
    if !bytes.is_multiple_of(MESH_DRAW_ITEM_SIZE) {
        return None;
    }
    Some(bytes / MESH_DRAW_ITEM_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::objects::CameraViews;

    #[test]
    fn spawn_limit_matches_game_check() {
        assert!(within_spawn_limit(0, 0));
        assert!(within_spawn_limit(0, 100));
        assert!(within_spawn_limit(-1, 100));
        assert!(within_spawn_limit(5, 4));
        assert!(within_spawn_limit(5, 5));
        assert!(!within_spawn_limit(5, 6));
    }

    #[test]
    fn wrap_view_falls_back_to_main_view_when_inactive() {
        let base = 0x1000;
        let views = CameraViews {
            main: base + Camera::MAIN_VIEW,
            left: base + Camera::LEFT_WRAP_VIEW,
            right: base + Camera::RIGHT_WRAP_VIEW,
            left_active: false,
            right_active: true,
        };
        assert_eq!(views.mesh_submission_views(), [base + Camera::MAIN_VIEW, base + Camera::MAIN_VIEW, base + Camera::RIGHT_WRAP_VIEW]);
        let (active, count) = views.active_addrs();
        assert_eq!(&active[..count], &[base + Camera::MAIN_VIEW, base + Camera::RIGHT_WRAP_VIEW]);
    }

    #[test]
    fn mesh_list_count_rejects_empty_and_misaligned_ranges() {
        assert_eq!(mesh_list_item_count(0, 0), None);
        assert_eq!(mesh_list_item_count(0, MESH_DRAW_ITEM_SIZE), None);
        assert_eq!(mesh_list_item_count(0x1000, 0x1000), None);
        assert_eq!(mesh_list_item_count(0x1000, 0x0ff0), None);
        assert_eq!(mesh_list_item_count(0x1000, 0x1000 + 8), None);
        assert_eq!(mesh_list_item_count(0x1000, 0x1000 + 3 * MESH_DRAW_ITEM_SIZE), Some(3));
    }

    #[test]
    fn mark_submitted_candidates_tracks_subset_duplicates_and_early_exit() {
        let m = Memory { base: 0 };
        let make_items = |meshes: &[usize]| -> Vec<u8> {
            let mut buf = vec![0u8; meshes.len() * MESH_DRAW_ITEM_SIZE];
            for (i, &mesh) in meshes.iter().enumerate() {
                let off = i * MESH_DRAW_ITEM_SIZE + MESH_DRAW_ITEM_MESH;
                buf[off..off + 8].copy_from_slice(&mesh.to_le_bytes());
            }
            buf
        };
        let make_vec_hdr = |begin: usize, end: usize| -> [usize; 2] { [begin, end] };

        // Sorted, deduplicated candidate meshes.
        let candidates = [0x100usize, 0x200, 0x300];

        // Partial match with duplicates and unrelated meshes updates only the
        // matched subset and decrements `remaining` once per candidate.
        let partial_buf = make_items(&[0x999, 0x200, 0x200, 0x555, 0x100]);
        let begin = partial_buf.as_ptr() as usize;
        let end = begin + partial_buf.len();
        let hdr = make_vec_hdr(begin, end);
        let mut seen = [false; 3];
        let mut remaining = candidates.len();
        mark_submitted_candidates(&m, hdr.as_ptr() as usize, &candidates, &mut seen, &mut remaining).unwrap();
        assert_eq!(seen, [true, true, false]);
        assert_eq!(remaining, 1);

        // Second list (e.g. transparent pass) supplies the final candidate early
        // and exits before reaching trailing entries.
        let rest_buf = make_items(&[0x300, 0x777, 0x888]);
        let rest_begin = rest_buf.as_ptr() as usize;
        let rest_hdr = make_vec_hdr(rest_begin, rest_begin + rest_buf.len());
        mark_submitted_candidates(&m, rest_hdr.as_ptr() as usize, &candidates, &mut seen, &mut remaining).unwrap();
        assert_eq!(seen, [true, true, true]);
        assert_eq!(remaining, 0);

        // Invalid / empty vector ranges leave `seen` and `remaining` untouched.
        let mut untouched = [false; 3];
        let mut untouched_rem = 3;
        for (b, e) in [(0usize, 0usize), (begin, begin), (begin, begin + 8)] {
            let bad_hdr = make_vec_hdr(b, e);
            mark_submitted_candidates(&m, bad_hdr.as_ptr() as usize, &candidates, &mut untouched, &mut untouched_rem).unwrap();
        }
        assert_eq!(untouched, [false; 3]);
        assert_eq!(untouched_rem, 3);
    }
}
