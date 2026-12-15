//! L1 3D skeletal animation (`CAnimationManager`, `0x169bd80`) and particle
//! system (`CPdxParticleSystemManager`, `0x16b57b0`) advancement.
//!
//! On full and L2 frames, `CApplication::Update` (`0x14c5810`) advances
//! skeletal bone matrices (`0x169bd80`) and particle physics/sorting
//! (`0x16b57b0`) right before `0x8183b0` draws the scene. Under Speed 5 (and
//! heavy Speed 4 days), full frames arrive only once per game day (~15–20 Hz,
//! pausing 300–400 ms on month-start), leaving unit animations and map
//! particles visibly choppy even while L1 presentation renders at display
//! refresh rate.
//!
//! On each L1 frame under `PresentationLock` (after L1 camera update and before
//! `0x8183b0`), [`advance_l1`]:
//! - advances `CAnimationManager::time` (`+0x18`, `f64`) by wall-clock `dt` and
//!   runs the single-item skeletal worker (`0x169bf90`) directly on the OS main
//!   thread, updating bone matrices and AABBs without contending on the game's
//!   `"Short Task"` parallel pool (`0x1798a0`) or allocating per-frame work sets;
//! - restores the last full frame's visibility latch (`particle_inst + 0x55`)
//!   when visibility culling (`part_mgr + 0x3c`) is active, runs the pure
//!   particle update (`0x16b1570`) and camera-relative depth sort (`0x16b16a0`)
//!   directly on the OS main thread (avoiding TBB pool contention), and advances
//!   `CPdxParticleSystemManager::time` (`+0x00`, `f64`).
//!
//! On full and L2 frames, [`enter_dt_guard`] replaces only the `dt` argument of
//! `0x169bd80` and `0x16b57b0` with the remaining wall-clock delta since the
//! previous L1/L2/full step so animations and particles progress at uniform
//! 1.0x wall-clock time without altering `0x14f8180` (`CPdxEntitySystem::Update`),
//! which still observes the full elapsed range for animation events.
use super::{on_main, APP, IDLER_CAMERA};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::camera::camera::{LOOK_AT as CAMERA_LOOK_AT, POSITION as CAMERA_POSITION};
use eu4_harmony_core_native::points::{Function, Point};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// `CApplication` engine-services table pointer (`[app + 0x348]`), holding
/// `CAnimationManager` at `+0x08` and `CPdxParticleSystemManager` at `+0x18`.
const APP_SERVICES: usize = 0x348;
const SERVICES_ANIM_MGR: usize = 0x08;
const SERVICES_PARTICLE_MGR: usize = 0x18;

/// Engine globals gating `0x169bd80` and `0x16b57b0` in `CApplication::Update`.
const ANIM_ENABLED: usize = 0x1fc23db;
const PARTICLE_ENABLED: usize = 0x1fc23da;

/// `CAnimationManager::Update(mgr, dt_f64)` (`0x169bd80`), sole caller `0x14c5a2e`.
const ANIM_UPDATE: usize = 0x169bd80;
type AnimUpdate = unsafe extern "C" fn(usize, f64);
static ORIGINAL_ANIM_UPDATE: Function<AnimUpdate> = Function::new();

/// Single-instance skeletal animation worker (`0x169bf90`), tail-called by
/// `0x16a2f10`. Pure keyframe/quaternion/bone-matrix/AABB math with zero heap
/// allocations, locks, or D3D9/world/RNG access.
const ANIM_STEP_ONE: usize = 0x169bf90;
/// `CAnimationManager` layout: `std::vector<AnimInstance*>` at `+0x00..+0x10`,
/// accumulated `f64` clock at `+0x18`.
const ANIM_MGR_BEGIN: usize = 0x00;
const ANIM_MGR_END: usize = 0x08;
const ANIM_MGR_TIME: usize = 0x18;

/// `CPdxParticleSystemManager::Update(mgr, dt_f64, cam_pos, cam_dir)` (`0x16b57b0`),
/// sole caller `0x14c5a78`.
const PARTICLE_UPDATE: usize = 0x16b57b0;
type ParticleUpdate = unsafe extern "C" fn(usize, f64, *const [f32; 3], *const [f32; 3]);
static ORIGINAL_PARTICLE_UPDATE: Function<ParticleUpdate> = Function::new();

/// Single-threaded range workers called by `0x16b57b0` when parallel dispatch
/// is off: pure particle physics/emission (`0x16b1570`) and camera-relative
/// transparent sorting (`0x16b16a0`).
const PARTICLE_STEP_RANGE: usize = 0x16b1570;
const PARTICLE_SORT_RANGE: usize = 0x16b16a0;
/// `CPdxParticleSystemManager` layout: accumulated `f64` clock at `+0x00`,
/// `std::vector<ParticleInstance*>` at `+0x08..+0x18`, max particle scratch
/// count (`u32`) at `+0x38`, visibility-cull update flag (`u8`) at `+0x3c`.
const PARTICLE_MGR_TIME: usize = 0x00;
const PARTICLE_MGR_BEGIN: usize = 0x08;
const PARTICLE_MGR_END: usize = 0x10;
const PARTICLE_MGR_MAX_PARTICLES: usize = 0x38;
const PARTICLE_MGR_CULL_FLAG: usize = 0x3c;
/// `ParticleInstance` flags: active (`+0x54`) and rendered-visible latch
/// (`+0x55`, set during full-frame `0x14f5c40` -> `0x15a75d0` and cleared by
/// `0x16b1570`).
const PARTICLE_INST_ACTIVE: usize = 0x54;
const PARTICLE_INST_VISIBLE: usize = 0x55;

/// Sanity cap on instance vector lengths walked during L1 frames.
const MAX_INSTANCES: usize = 65_536;
/// Matches EU4's per-substep particle cap (`0x1dc1528` = `0.1f`) and `WallClockDt`.
const MAX_ANIM_DT: f64 = 0.1;
/// Minimum full/L2-frame `dt` fed to `0x16b57b0` so its `while (dt != 0.0)`
/// loop always runs `0x16b1570` and clears `particle_inst + 0x55`, even when
/// a full/L2 frame lands on the same `Instant` tick as the preceding L1 frame.
/// Remains strictly positive after `0x16b57b0`'s `f32` conversion.
const FULL_FRAME_MIN_PARTICLE_DT: f64 = 1e-6;

/// Override state for `anim_update_hook`: `0` = passthrough, `1` = override `dt`.
static ANIM_DT_OVERRIDE: AtomicU32 = AtomicU32::new(0);
static ANIM_DT_VALUE: AtomicU64 = AtomicU64::new(0);

/// Frame guard state for `particle_update_hook`:
/// - `0`: outside `CInGameIdler::Update` (passthrough, no snapshot);
/// - `1`: inside `CInGameIdler::Update`, keep native `dt` and snapshot visible particles;
/// - `2`: inside `CInGameIdler::Update`, override `dt` and snapshot visible particles.
const PARTICLE_GUARD_OFF: u32 = 0;
const PARTICLE_GUARD_CAPTURE_ONLY: u32 = 1;
const PARTICLE_GUARD_OVERRIDE_DT: u32 = 2;
static PARTICLE_FRAME_STATE: AtomicU32 = AtomicU32::new(PARTICLE_GUARD_OFF);
static PARTICLE_DT_VALUE: AtomicU64 = AtomicU64::new(0);

/// Double-precision wall-clock delta tracker for 3D animation and particle
/// updates, keeping L1 and full/L2 frames aligned to 1.0x wall time.
struct WallClockDt64 {
    last_step: Option<Instant>,
    min_full_dt: f64,
    max_dt: f64,
}

impl WallClockDt64 {
    const fn new(min_full_dt: f64, max_dt: f64) -> Self {
        Self { last_step: None, min_full_dt, max_dt }
    }

    fn take_l1(&mut self, now: Instant) -> Option<f64> {
        let dt = self.last_step.map(|prev| now.saturating_duration_since(prev).as_secs_f64().min(self.max_dt));
        self.last_step = Some(now);
        dt
    }

    fn take_full(&mut self, now: Instant) -> Option<f64> {
        let dt = self.last_step.map(|prev| now.saturating_duration_since(prev).as_secs_f64().clamp(self.min_full_dt, self.max_dt));
        self.last_step = Some(now);
        dt
    }

    fn reset(&mut self) {
        self.last_step = None;
    }
}

/// Visible particle instances captured right before the full frame's
/// `0x16b57b0` clears their `+0x55` visibility latch.
#[derive(Default)]
struct VisibleParticlesSnapshot {
    part_mgr: usize,
    count: usize,
    entries: Vec<(usize, usize)>,
}

impl VisibleParticlesSnapshot {
    /// Clears entries while retaining capacity for per-frame reuse.
    fn clear(&mut self) {
        self.part_mgr = 0;
        self.count = 0;
        self.entries.clear();
    }

    /// Clears entries and releases the backing allocation on quiesce/reset/shutdown.
    fn release(&mut self) {
        self.part_mgr = 0;
        self.count = 0;
        self.entries = Vec::new();
    }
}

/// Context struct passed as `rcx` to `0x16b1570` (`[rbp-0x69]` in `0x16b58d1`).
#[repr(C)]
struct ParticleStepCtx {
    part_mgr: usize,
    dt: f32,
    max_particles: u32,
}

/// Range struct passed as `rdx` to `0x16b1570` and `0x16b16a0`.
#[repr(C)]
struct ParticleRange {
    start: u32,
    end: u32,
    grain: u32,
}

/// Context struct passed as `rcx` to `0x16b16a0` (`[rbp-0x49]` in `0x16b59df`).
#[repr(C)]
struct ParticleSortCtx {
    part_mgr: usize,
    cam_pos: [f32; 3],
    cam_dir_norm: [f32; 3],
}

thread_local! {
    static ANIM_CLOCK: RefCell<WallClockDt64> = const { RefCell::new(WallClockDt64::new(0.0, MAX_ANIM_DT)) };
    static PARTICLE_CLOCK: RefCell<WallClockDt64> = const { RefCell::new(WallClockDt64::new(FULL_FRAME_MIN_PARTICLE_DT, MAX_ANIM_DT)) };
    static VISIBLE_PARTICLES: RefCell<VisibleParticlesSnapshot> = const { RefCell::new(VisibleParticlesSnapshot { part_mgr: 0, count: 0, entries: Vec::new() }) };
}

/// RAII scope active across `CInGameIdler::Update` (`0x8137c0`) so `0x169bd80`
/// and `0x16b57b0` advance by the remaining wall-clock delta after L1 frames
/// and snapshot visible particles before `+0x55` is cleared.
pub(super) struct AnimDtGuard;

impl Drop for AnimDtGuard {
    fn drop(&mut self) {
        ANIM_DT_OVERRIDE.store(0, Ordering::Release);
        PARTICLE_FRAME_STATE.store(PARTICLE_GUARD_OFF, Ordering::Release);
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        // `CApplication::Update` calls `CAnimationManager::Update` (`[app+0x348]+0x08`, gated by `0x1fc23db`).
        Point::keep(
            0x14c5a12,
            "48 8b 83 48 03 00 00 48 8b 48 08 48 85 c9 74 18 80 3d b2 c9 af 00 00 74 0f 0f 28 ce e8 4d 63 1d 00",
            "animation manager update call",
        )
        .uses(&[APP_SERVICES, SERVICES_ANIM_MGR, ANIM_ENABLED]),
        // `CApplication::Update` calls `CPdxParticleSystemManager::Update` (`[app+0x348]+0x18`, gated by `0x1fc23da`).
        Point::keep(
            0x14c5a52,
            "48 8b 83 48 03 00 00 48 8b 48 18 48 85 c9 74 22 80 3d 71 c9 af 00 00 74 19 4c 8d 4c 24 50 0f 28 ce 4c 8d 44 24 30 e8 33 fd 1e 00",
            "particle manager update call",
        )
        .uses(&[APP_SERVICES, SERVICES_PARTICLE_MGR, PARTICLE_ENABLED]),
        Point::replace(
            ANIM_UPDATE,
            "48 89 5c 24 10 48 89 74 24 18 55 57 41 56",
            "skeletal animation manager update",
            anim_update_hook as AnimUpdate,
            &ORIGINAL_ANIM_UPDATE,
        ),
        // `CAnimationManager::Update` clock accumulation (`+0x18`) and vector bounds (`+0x00`, `+0x08`).
        Point::keep(
            0x169bd9a,
            "48 89 4d 67 f2 0f 58 49 18 f2 0f 11 49 18 48 8b 45 67 48 8b 58 08 48 2b 18 48 c1 fb 03",
            "animation manager clock and instance list",
        )
        .uses(&[ANIM_MGR_BEGIN, ANIM_MGR_END, ANIM_MGR_TIME]),
        Point::keep(ANIM_STEP_ONE, "4c 89 44 24 18 55 53 56 57 41 54 41 55 41 56 41 57", "skeletal animation single-instance worker"),
        Point::replace(
            PARTICLE_UPDATE,
            "48 8b c4 48 89 58 10 48 89 70 18 55 57 41 54 41 55 41 57",
            "particle system manager update",
            particle_update_hook as ParticleUpdate,
            &ORIGINAL_PARTICLE_UPDATE,
        ),
        // `CPdxParticleSystemManager::Update` vector bounds (`+0x08`, `+0x10`), max particles (`+0x38`), and clock epilogue (`+0x00`).
        Point::keep(0x16b57ce, "48 8b 59 10", "particle manager instance end").uses(&[PARTICLE_MGR_END]),
        Point::keep(0x16b581a, "48 2b 59 08 48 c1 fb 03", "particle manager instance begin").uses(&[PARTICLE_MGR_BEGIN]),
        Point::keep(0x16b58d1, "8b 47 38 89 45 a3 f3 0f 11 4d 9f 48 89 7d 97 44 89 6d 87 89 5d 8b 89 75", "particle step context setup")
            .uses(&[PARTICLE_MGR_MAX_PARTICLES]),
        Point::keep(
            0x16b59d8,
            "44 38 2d 13 b7 91 00 f2 0f 10 45 87 8b 45 8f f2 0f 11 45 cb f3 0f 11 75 bf f3 0f 11 7d c3 f3 44 0f 11 45 c7 48 89 7d b7 89 45 d3",
            "particle sort context setup",
        ),
        Point::keep(0x16b5a4d, "f2 44 0f 58 1f", "particle manager clock accumulate").uses(&[PARTICLE_MGR_TIME]),
        Point::keep(PARTICLE_STEP_RANGE, "4c 8b dc 55 41 54 41 55 41 57 48 83 ec 58 48 8b 01", "particle range update worker"),
        Point::keep(0x16b158a, "44 0f b6 68 3c", "particle manager visibility cull flag").uses(&[PARTICLE_MGR_CULL_FLAG]),
        Point::keep(0x16b15cd, "80 7b 54 00 0f 84 8c 00 00 00 45 84 ed 74 0a 80 7b 55 00", "particle instance active and visible flags")
            .uses(&[PARTICLE_INST_ACTIVE, PARTICLE_INST_VISIBLE]),
        Point::keep(0x16b165f, "c6 43 55 00", "particle instance visible flag clear").uses(&[PARTICLE_INST_VISIBLE]),
        Point::keep(PARTICLE_SORT_RANGE, "40 55 41 56 41 57 48 83 ec 20 44 8b 7a 04", "particle range depth sort worker"),
    ]
}

/// Resets wall-clock animation/particle anchors, releases the visible-particle
/// snapshot buffer, and disarms any active full-frame `dt` overrides (e.g. on
/// nested quiesce inside `CInGameIdler::Update`, idler switch, or shutdown).
pub(super) fn reset() {
    ANIM_DT_OVERRIDE.store(0, Ordering::Release);
    PARTICLE_FRAME_STATE.store(PARTICLE_GUARD_OFF, Ordering::Release);
    ANIM_CLOCK.with(|c| c.borrow_mut().reset());
    PARTICLE_CLOCK.with(|c| c.borrow_mut().reset());
    VISIBLE_PARTICLES.with(|v| v.borrow_mut().release());
}

/// Scopes wall-clock `dt` overrides for `0x169bd80` and `0x16b57b0` around
/// `CInGameIdler::Update` (`0x8137c0`). When `capture_for_l1` is false (paused
/// or non-staged inline frames where no L1 presentation follows), skips arming
/// the particle visibility snapshot and overrides so paused frames avoid
/// walking the entire `CPdxParticleSystemManager` instance array.
pub(super) fn enter_dt_guard(now: Instant, capture_for_l1: bool) -> AnimDtGuard {
    if !capture_for_l1 {
        ANIM_DT_OVERRIDE.store(0, Ordering::Release);
        PARTICLE_FRAME_STATE.store(PARTICLE_GUARD_OFF, Ordering::Release);
        ANIM_CLOCK.with(|c| c.borrow_mut().reset());
        PARTICLE_CLOCK.with(|c| c.borrow_mut().reset());
        VISIBLE_PARTICLES.with(|v| v.borrow_mut().clear());
        return AnimDtGuard;
    }
    let anim_dt = ANIM_CLOCK.with(|c| c.borrow_mut().take_full(now));
    if let Some(dt) = anim_dt {
        ANIM_DT_VALUE.store(dt.to_bits(), Ordering::Relaxed);
        ANIM_DT_OVERRIDE.store(1, Ordering::Release);
    } else {
        ANIM_DT_OVERRIDE.store(0, Ordering::Release);
    }

    let part_dt = PARTICLE_CLOCK.with(|c| c.borrow_mut().take_full(now));
    if let Some(dt) = part_dt {
        PARTICLE_DT_VALUE.store(dt.to_bits(), Ordering::Relaxed);
        PARTICLE_FRAME_STATE.store(PARTICLE_GUARD_OVERRIDE_DT, Ordering::Release);
    } else {
        PARTICLE_FRAME_STATE.store(PARTICLE_GUARD_CAPTURE_ONLY, Ordering::Release);
    }
    AnimDtGuard
}

#[called_by_game]
unsafe extern "C" fn anim_update_hook(mgr: usize, dt: f64) {
    let effective_dt = if on_main() && ANIM_DT_OVERRIDE.load(Ordering::Acquire) != 0 { f64::from_bits(ANIM_DT_VALUE.load(Ordering::Relaxed)) } else { dt };
    unsafe { ORIGINAL_ANIM_UPDATE.get()(mgr, effective_dt) };
}

#[called_by_game]
unsafe extern "C" fn particle_update_hook(mgr: usize, dt: f64, cam_pos: *const [f32; 3], cam_dir: *const [f32; 3]) {
    let mut effective_dt = dt;
    if on_main() {
        let state = PARTICLE_FRAME_STATE.load(Ordering::Acquire);
        if state != PARTICLE_GUARD_OFF {
            if state == PARTICLE_GUARD_OVERRIDE_DT {
                effective_dt = f64::from_bits(PARTICLE_DT_VALUE.load(Ordering::Relaxed));
            }
            let m = eu4_harmony_core_native::hooked_memory();
            snapshot_visible_particles(&m, mgr);
        }
    }
    unsafe { ORIGINAL_PARTICLE_UPDATE.get()(mgr, effective_dt, cam_pos, cam_dir) };
}

fn vec_ptr_count(begin: usize, end: usize) -> Option<usize> {
    if begin == 0 || end <= begin {
        return None;
    }
    let bytes = end - begin;
    if !bytes.is_multiple_of(8) {
        return None;
    }
    let count = bytes / 8;
    (count <= MAX_INSTANCES).then_some(count)
}

/// Captures every active particle instance whose `+0x55` visibility latch is
/// set before the full frame's `0x16b57b0` consumes and clears it.
fn snapshot_visible_particles(m: &Memory, part_mgr: usize) {
    VISIBLE_PARTICLES.with(|cell| {
        let mut snap = cell.borrow_mut();
        snap.clear();
        if part_mgr == 0 {
            return;
        }
        let Ok(cull) = m.u8(part_mgr + PARTICLE_MGR_CULL_FLAG) else {
            return;
        };
        if cull == 0 {
            return;
        }
        let (Ok(begin), Ok(end)) = (m.ptr(part_mgr + PARTICLE_MGR_BEGIN), m.ptr(part_mgr + PARTICLE_MGR_END)) else {
            return;
        };
        let Some(count) = vec_ptr_count(begin, end) else {
            return;
        };
        snap.part_mgr = part_mgr;
        snap.count = count;
        for idx in 0..count {
            let Ok(inst) = m.ptr(begin + idx * 8) else {
                continue;
            };
            if inst == 0 {
                continue;
            }
            if m.u8(inst + PARTICLE_INST_ACTIVE).is_ok_and(|b| b != 0) && m.u8(inst + PARTICLE_INST_VISIBLE).is_ok_and(|b| b != 0) {
                snap.entries.push((idx, inst));
            }
        }
    });
}

fn normalized_camera_dir(pos: [f32; 3], look_at: [f32; 3]) -> [f32; 3] {
    let dir = [look_at[0] - pos[0], look_at[1] - pos[1], look_at[2] - pos[2]];
    let len_sq = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
    if len_sq > 0.0 && len_sq.is_finite() {
        let len = len_sq.sqrt();
        [dir[0] / len, dir[1] / len, dir[2] / len]
    } else {
        dir
    }
}

fn read_vec3(m: &Memory, addr: usize) -> eu4_harmony_core_base::Result<[f32; 3]> {
    Ok([f32::from_bits(m.u32(addr)?), f32::from_bits(m.u32(addr + 4)?), f32::from_bits(m.u32(addr + 8)?)])
}

/// Advances 3D skeletal animations and particle effects during an L1 frame on
/// the OS main thread (holding `PresentationLock`, after L1 camera update and
/// before `0x8183b0`).
pub(super) fn advance_l1(m: &Memory, idler: usize) -> eu4_harmony_core_base::Result<()> {
    let now = Instant::now();
    let app = m.ptr(m.at(APP))?;
    if app == 0 {
        return Ok(());
    }
    let services = m.ptr(app + APP_SERVICES)?;
    if services == 0 {
        return Ok(());
    }
    let skeletal = advance_skeletal_l1(m, services, now);
    let particles = advance_particles_l1(m, idler, services, now);
    skeletal.and(particles)
}

fn advance_skeletal_l1(m: &Memory, services: usize, now: Instant) -> eu4_harmony_core_base::Result<()> {
    let Some(dt) = ANIM_CLOCK.with(|c| c.borrow_mut().take_l1(now)) else {
        return Ok(());
    };
    if !dt.is_finite() || dt <= 0.0 {
        return Ok(());
    }
    if m.u8(m.at(ANIM_ENABLED))? == 0 {
        return Ok(());
    }
    let anim_mgr = m.ptr(services + SERVICES_ANIM_MGR)?;
    if anim_mgr == 0 {
        return Ok(());
    }
    let cur_time = f64::from_bits(m.u64(anim_mgr + ANIM_MGR_TIME)?);
    if !cur_time.is_finite() {
        return Ok(());
    }
    let next_time = cur_time + dt;
    m.write_in_process(anim_mgr + ANIM_MGR_TIME, &next_time.to_bits().to_le_bytes())?;

    let begin = m.ptr(anim_mgr + ANIM_MGR_BEGIN)?;
    let end = m.ptr(anim_mgr + ANIM_MGR_END)?;
    let Some(count) = vec_ptr_count(begin, end) else {
        return Ok(());
    };
    let step_one: unsafe extern "C" fn(*const *const usize, u32, usize) = unsafe { std::mem::transmute(m.at(ANIM_STEP_ONE)) };
    let mgr_slot: usize = anim_mgr;
    let ptr_to_mgr: *const usize = &mgr_slot;
    let env: *const *const usize = &ptr_to_mgr;
    for idx in 0..count {
        unsafe { step_one(env, idx as u32, 0) };
    }
    Ok(())
}

fn advance_particles_l1(m: &Memory, idler: usize, services: usize, now: Instant) -> eu4_harmony_core_base::Result<()> {
    let Some(dt) = PARTICLE_CLOCK.with(|c| c.borrow_mut().take_l1(now)) else {
        return Ok(());
    };
    if !dt.is_finite() || dt <= 0.0 {
        return Ok(());
    }
    if m.u8(m.at(PARTICLE_ENABLED))? == 0 {
        return Ok(());
    }
    let part_mgr = m.ptr(services + SERVICES_PARTICLE_MGR)?;
    if part_mgr == 0 {
        return Ok(());
    }
    let begin = m.ptr(part_mgr + PARTICLE_MGR_BEGIN)?;
    let end = m.ptr(part_mgr + PARTICLE_MGR_END)?;
    let count = vec_ptr_count(begin, end).unwrap_or(0);

    if count > 0 {
        let cull = m.u8(part_mgr + PARTICLE_MGR_CULL_FLAG)? != 0;
        let has_work = if cull {
            VISIBLE_PARTICLES.with(|cell| {
                let snap = cell.borrow();
                if snap.part_mgr != part_mgr || snap.count != count || snap.entries.is_empty() {
                    return false;
                }
                let mut latched = false;
                for &(idx, expected_inst) in &snap.entries {
                    if m.ptr(begin + idx * 8).ok() == Some(expected_inst)
                        && m.u8(expected_inst + PARTICLE_INST_ACTIVE).is_ok_and(|b| b != 0)
                        && m.write_in_process(expected_inst + PARTICLE_INST_VISIBLE, &[1]).is_ok()
                    {
                        latched = true;
                    }
                }
                latched
            })
        } else {
            true
        };

        if has_work {
            let max_particles = m.u32(part_mgr + PARTICLE_MGR_MAX_PARTICLES)?;
            let range = ParticleRange { start: 0, end: count as u32, grain: (count / 16).max(1) as u32 };
            let step_ctx = ParticleStepCtx { part_mgr, dt: dt as f32, max_particles };
            let step_range: unsafe extern "C" fn(*const ParticleStepCtx, *const ParticleRange) = unsafe { std::mem::transmute(m.at(PARTICLE_STEP_RANGE)) };
            unsafe { step_range(&step_ctx, &range) };

            let camera = m.ptr(idler + IDLER_CAMERA)?;
            if camera != 0 {
                let cam_pos = read_vec3(m, camera + CAMERA_POSITION)?;
                let cam_look = read_vec3(m, camera + CAMERA_LOOK_AT)?;
                let sort_ctx = ParticleSortCtx { part_mgr, cam_pos, cam_dir_norm: normalized_camera_dir(cam_pos, cam_look) };
                let sort_range: unsafe extern "C" fn(*const ParticleSortCtx, *const ParticleRange) = unsafe { std::mem::transmute(m.at(PARTICLE_SORT_RANGE)) };
                unsafe { sort_range(&sort_ctx, &range) };
            }
        }
    }

    let cur_time = f64::from_bits(m.u64(part_mgr + PARTICLE_MGR_TIME)?);
    if !cur_time.is_finite() {
        return Ok(());
    }
    let next_time = cur_time + dt;
    m.write_in_process(part_mgr + PARTICLE_MGR_TIME, &next_time.to_bits().to_le_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};
    use std::time::Duration;

    #[test]
    fn native_particle_struct_layouts_match_disassembly() {
        assert_eq!(size_of::<ParticleStepCtx>(), 0x10);
        assert_eq!(offset_of!(ParticleStepCtx, part_mgr), 0x00);
        assert_eq!(offset_of!(ParticleStepCtx, dt), 0x08);
        assert_eq!(offset_of!(ParticleStepCtx, max_particles), 0x0c);

        assert_eq!(size_of::<ParticleRange>(), 0x0c);
        assert_eq!(offset_of!(ParticleRange, start), 0x00);
        assert_eq!(offset_of!(ParticleRange, end), 0x04);
        assert_eq!(offset_of!(ParticleRange, grain), 0x08);

        assert_eq!(size_of::<ParticleSortCtx>(), 0x20);
        assert_eq!(offset_of!(ParticleSortCtx, part_mgr), 0x00);
        assert_eq!(offset_of!(ParticleSortCtx, cam_pos), 0x08);
        assert_eq!(offset_of!(ParticleSortCtx, cam_dir_norm), 0x14);
    }

    #[test]
    fn wall_clock_dt64_accumulates_uniform_wall_time_enforces_full_floor_and_clamps_spikes() {
        let t0 = Instant::now();
        let mut anim = WallClockDt64::new(0.0, MAX_ANIM_DT);
        assert_eq!(anim.take_l1(t0), None);

        let mut total = 0.0_f64;
        for ms in [7u64, 14, 21, 28, 35, 42] {
            total += anim.take_l1(t0 + Duration::from_millis(ms)).expect("delta after seed");
        }
        assert!((total - 0.042).abs() < 1e-9, "expected 0.042 s wall time, got {total}");

        // Large stall (e.g. month-start or alt-tab) is capped at MAX_ANIM_DT.
        assert_eq!(anim.take_full(t0 + Duration::from_millis(542)), Some(MAX_ANIM_DT));

        // Reset discards anchor so the next frame falls back to native dt.
        anim.reset();
        assert_eq!(anim.take_l1(t0 + Duration::from_millis(550)), None);

        // Particle clock floors immediate full frames to a strictly positive f32-surviving step
        // so `0x16b57b0` always executes `0x16b1570` and clears `+0x55`.
        let mut part = WallClockDt64::new(FULL_FRAME_MIN_PARTICLE_DT, MAX_ANIM_DT);
        assert_eq!(part.take_l1(t0), None);
        let t1 = t0 + Duration::from_millis(7);
        assert!((part.take_l1(t1).unwrap() - 0.007).abs() < 1e-6);
        let full_dt = part.take_full(t1).expect("immediate full delta");
        assert_eq!(full_dt, FULL_FRAME_MIN_PARTICLE_DT);
        assert!((full_dt as f32) > 0.0);
        assert_eq!(part.take_full(t1 + Duration::from_millis(500)), Some(MAX_ANIM_DT));
    }

    #[test]
    fn visible_particles_snapshot_clear_reuses_and_release_reclaims_capacity() {
        let mut snap = VisibleParticlesSnapshot { part_mgr: 0x1000, count: 4, entries: vec![(0, 0x2000), (2, 0x2100)] };
        let cap = snap.entries.capacity();
        assert!(cap >= 2);

        snap.clear();
        assert_eq!(snap.part_mgr, 0);
        assert_eq!(snap.count, 0);
        assert!(snap.entries.is_empty());
        assert_eq!(snap.entries.capacity(), cap);

        snap.entries.push((1, 0x2200));
        snap.release();
        assert_eq!(snap.part_mgr, 0);
        assert_eq!(snap.count, 0);
        assert!(snap.entries.is_empty());
        assert_eq!(snap.entries.capacity(), 0);
    }

    #[test]
    fn dt_guard_drop_and_nested_reset_disarm_override_atomics() {
        reset();
        let t0 = Instant::now();
        // Paused / non-staged inline frames skip particle snapshotting entirely.
        let guard_inline = enter_dt_guard(t0, false);
        assert_eq!(ANIM_DT_OVERRIDE.load(Ordering::Acquire), 0);
        assert_eq!(PARTICLE_FRAME_STATE.load(Ordering::Acquire), PARTICLE_GUARD_OFF);
        drop(guard_inline);

        let guard1 = enter_dt_guard(t0, true);
        assert_eq!(ANIM_DT_OVERRIDE.load(Ordering::Acquire), 0);
        assert_eq!(PARTICLE_FRAME_STATE.load(Ordering::Acquire), PARTICLE_GUARD_CAPTURE_ONLY);
        drop(guard1);
        assert_eq!(ANIM_DT_OVERRIDE.load(Ordering::Acquire), 0);
        assert_eq!(PARTICLE_FRAME_STATE.load(Ordering::Acquire), PARTICLE_GUARD_OFF);

        let guard2 = enter_dt_guard(t0 + Duration::from_millis(10), true);
        assert_eq!(ANIM_DT_OVERRIDE.load(Ordering::Acquire), 1);
        assert_eq!(PARTICLE_FRAME_STATE.load(Ordering::Acquire), PARTICLE_GUARD_OVERRIDE_DT);

        // Nested quiesce/reset while guard is live disarms overrides immediately.
        reset();
        assert_eq!(ANIM_DT_OVERRIDE.load(Ordering::Acquire), 0);
        assert_eq!(PARTICLE_FRAME_STATE.load(Ordering::Acquire), PARTICLE_GUARD_OFF);
        drop(guard2);
    }

    #[test]
    fn vec_ptr_count_rejects_empty_misaligned_and_oversized_ranges() {
        assert_eq!(vec_ptr_count(0, 0), None);
        assert_eq!(vec_ptr_count(0, 16), None);
        assert_eq!(vec_ptr_count(0x1000, 0x1000), None);
        assert_eq!(vec_ptr_count(0x1000, 0x0ff8), None);
        assert_eq!(vec_ptr_count(0x1000, 0x1004), None);
        assert_eq!(vec_ptr_count(0x1000, 0x1000 + (MAX_INSTANCES + 1) * 8), None);
        assert_eq!(vec_ptr_count(0x1000, 0x1000 + 8 * 42), Some(42));
    }

    #[test]
    fn normalized_camera_dir_normalizes_nonzero_and_preserves_zero_vector() {
        let dir = normalized_camera_dir([10.0, 20.0, 30.0], [13.0, 24.0, 30.0]);
        assert!((dir[0] - 0.6).abs() < 1e-6);
        assert!((dir[1] - 0.8).abs() < 1e-6);
        assert!((dir[2] - 0.0).abs() < 1e-6);

        assert_eq!(normalized_camera_dir([1.0, 2.0, 3.0], [1.0, 2.0, 3.0]), [0.0, 0.0, 0.0]);
    }
}
