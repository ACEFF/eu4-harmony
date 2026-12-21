//! Staged scene preparation, L1 visual-follower pipeline, and shared wall-clock
//! `dt` override helpers (ADR simulation-runs-off-the-main-thread).
//!
//! Collapses the scattered coordination of `prepare`, `marks`, `icons`,
//! `tooltip`, `slides`, `crossings`, `deferred`, and GUI draw-list reuse behind
//! one module with four coarse lifecycle operations:
//! - [`stage_or_fallback`]: prepares a frame under `WorldGate`, falling back
//!   cleanly to inline drawing (clearing every staged artifact) on failure;
//! - [`fallback_inline`]: discards staged artifacts and draws synchronously;
//! - [`draw_prepared`]: advances L1 visual followers (`icons`, `tooltip`,
//!   `slides`), manages GUI draw-list reuse and `PREPARED_DRAW_THREAD` via
//!   RAII, and invokes `0x8183b0`;
//! - [`reset_all`]: clears all staged presentation artifacts and wall-clock
//!   anchors in one place on quiesce, idler switch, or shutdown.
use super::{animations, crossings, direct1, icons, marks, prepare, slides, tooltip, DRAWING, DRAWING_LENGTH, PREPARED_DRAW_THREAD};
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{GuiScene, InGameIdler};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

/// Shared wall-clock delta tracker used by UI window slide animations and 3D
/// skeletal/particle animations so L1 and full/L2 frames advance at uniform
/// 1.0x wall time.
pub(super) struct WallClockDt {
    last_step: Option<Instant>,
    min_full_dt: f64,
    max_dt: f64,
}

impl WallClockDt {
    pub(super) const fn new(min_full_dt: f32, max_dt: f32) -> Self {
        Self { last_step: None, min_full_dt: min_full_dt as f64, max_dt: max_dt as f64 }
    }

    pub(super) const fn new_f64(min_full_dt: f64, max_dt: f64) -> Self {
        Self { last_step: None, min_full_dt, max_dt }
    }

    pub(super) fn take_l1_f64(&mut self, now: Instant) -> Option<f64> {
        let dt = self.last_step.map(|prev| now.saturating_duration_since(prev).as_secs_f64().min(self.max_dt));
        self.last_step = Some(now);
        dt
    }

    pub(super) fn take_full_f64(&mut self, now: Instant) -> Option<f64> {
        let dt = self.last_step.map(|prev| now.saturating_duration_since(prev).as_secs_f64().clamp(self.min_full_dt, self.max_dt));
        self.last_step = Some(now);
        dt
    }

    pub(super) fn take_l1(&mut self, now: Instant) -> Option<f32> {
        self.take_l1_f64(now).map(|dt| dt as f32)
    }

    pub(super) fn take_full(&mut self, now: Instant) -> Option<f32> {
        self.take_full_f64(now).map(|dt| dt as f32)
    }

    pub(super) fn reset(&mut self) {
        self.last_step = None;
    }
}

/// Number of recent raw frame intervals kept in [`CameraClockDt`]'s rolling-mean
/// smoothing window.
const CAMERA_DT_WINDOW: usize = 8;
/// Lower bound on every camera `dt` fed to `0x109bee0` (1 ms), preventing
/// division by zero or extreme velocity spikes in middle-mouse drag (`0x109f240`).
const MIN_CAMERA_DT: f32 = 1e-3;
/// Upper bound on every camera `dt` recorded into [`CameraClockDt`] (100 ms).
const MAX_CAMERA_DT: f32 = 0.1;
/// Wall-clock gap above which [`CameraClockDt`] treats the step as a
/// discontinuity (alt-tab, minimize, modal dialog, or long hold-back), clearing
/// stale history rather than polluting the smoothing window with `MAX_CAMERA_DT`.
const DISCONTINUITY_CAMERA_DT: f32 = 0.25;
/// Safe positive fallback `dt` for an L1 camera turn when no prior timestamp
/// exists yet (for example immediately after a focus-loss or camera-block reset),
/// so `0x109bee0` still consumes pending input without passing `0.0` into
/// `0x109f240`'s `delta / dt`.
pub(super) const DEFAULT_FIRST_CAMERA_DT: f32 = 1.0 / 60.0;

/// Smoothed wall-clock delta tracker for camera updates (`0x109bee0`) across
/// full, L2, and L1 turns.
///
/// Uses an 8-frame rolling mean so alternating Full (~13 ms) vs L1 (~7 ms)
/// turns and VSync VBlank quantization (e.g. 6.94 ms vs 13.88 ms on 144 Hz
/// displays) settle to one steady cadence while preserving exact 1.0x
/// wall-clock pan speed on periodic day-boundary full frames. Gaps above 250 ms
/// reset the window, and sub-millisecond back-to-back calls return
/// `MIN_CAMERA_DT` without double-stepping a full frame period.
pub(super) struct CameraClockDt {
    last_step: Option<Instant>,
    samples: [f32; CAMERA_DT_WINDOW],
    len: usize,
    next: usize,
}

impl CameraClockDt {
    pub(super) const fn new() -> Self {
        Self { last_step: None, samples: [0.0; CAMERA_DT_WINDOW], len: 0, next: 0 }
    }

    fn record(&mut self, raw_dt: f32) -> f32 {
        let clamped = raw_dt.clamp(MIN_CAMERA_DT, MAX_CAMERA_DT);
        self.samples[self.next] = clamped;
        self.next = (self.next + 1) % CAMERA_DT_WINDOW;
        if self.len < CAMERA_DT_WINDOW {
            self.len += 1;
        }
        let sum: f32 = self.samples[..self.len].iter().sum();
        (sum / self.len as f32).clamp(MIN_CAMERA_DT, MAX_CAMERA_DT)
    }

    pub(super) fn take_step(&mut self, now: Instant) -> Option<f32> {
        let Some(prev) = self.last_step else {
            self.last_step = Some(now);
            return None;
        };
        let raw_dt = now.saturating_duration_since(prev).as_secs_f32();
        self.last_step = Some(now);
        if raw_dt > DISCONTINUITY_CAMERA_DT {
            self.len = 0;
            self.next = 0;
            return None;
        }
        if raw_dt < MIN_CAMERA_DT {
            return Some(MIN_CAMERA_DT);
        }
        Some(self.record(raw_dt))
    }

    pub(super) fn reset(&mut self) {
        self.last_step = None;
        self.len = 0;
        self.next = 0;
    }
}

/// RAII scope driving a pair of static override atomics (`active`, `value`)
/// read by a naked jump stub (`camera_length_stub` / `slide_length_stub`).
pub(super) struct DtOverrideGuard {
    active: &'static AtomicU32,
}

impl DtOverrideGuard {
    pub(super) fn enter(active: &'static AtomicU32, value: &'static AtomicU32, dt: Option<f32>) -> Self {
        if let Some(dt) = dt {
            value.store(dt.to_bits(), Ordering::Relaxed);
            active.store(1, Ordering::Release);
        } else {
            active.store(0, Ordering::Release);
        }
        Self { active }
    }
}

impl Drop for DtOverrideGuard {
    fn drop(&mut self) {
        self.active.store(0, Ordering::Release);
    }
}

/// Combined RAII guard overriding camera, window-slide, and 3D animation/particle
/// `dt` around `CInGameIdler::Update` (`0x8137c0`).
pub(super) struct FrameDtGuards {
    _camera: DtOverrideGuard,
    _slide: DtOverrideGuard,
    _animations: animations::AnimDtGuard,
}

/// Tracks the published prepared in-game idler and GUI draw-list reuse epoch.
struct PreparedIndex {
    prepared_idler: AtomicUsize,
    prepared_seq: AtomicU64,
    gui_reuse_epoch: AtomicU64,
}

impl PreparedIndex {
    const fn new() -> Self {
        Self { prepared_idler: AtomicUsize::new(0), prepared_seq: AtomicU64::new(0), gui_reuse_epoch: AtomicU64::new(1) }
    }

    fn prepared_idler(&self) -> Option<InGameIdler> {
        InGameIdler::from_addr(self.prepared_idler.load(Ordering::Acquire))
    }

    fn prepared_seq(&self) -> u64 {
        self.prepared_seq.load(Ordering::Acquire)
    }

    fn is_active(&self) -> bool {
        self.prepared_idler().is_some()
    }

    fn gui_reuse_epoch(&self) -> u64 {
        self.gui_reuse_epoch.load(Ordering::Acquire)
    }

    fn bump_gui_reuse_epoch(&self) {
        self.gui_reuse_epoch.fetch_add(1, Ordering::Release);
    }

    fn publish_prepared(&self, idler: InGameIdler) -> u64 {
        let seq = self.prepared_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.prepared_idler.store(idler.addr(), Ordering::Release);
        seq
    }

    fn clear_idler(&self) {
        self.prepared_idler.store(0, Ordering::Release);
        self.bump_gui_reuse_epoch();
    }

    fn drawable(&self, current_idler: Option<InGameIdler>, holding_back: Option<usize>, must_draw_here: bool) -> Option<(InGameIdler, u64)> {
        let idler = self.prepared_idler()?;
        let seq = self.prepared_seq.load(Ordering::Acquire);
        if current_idler != Some(idler) || holding_back.is_some() || must_draw_here {
            return None;
        }
        Some((idler, seq))
    }
}

/// Tracks whether the current prepared draw may reuse the GUI draw list built
/// on an earlier frame. Uses `Cell` (never `RefCell`) because the game's
/// `0x8183b0` draw hook re-enters [`can_reuse_gui_lists`] synchronously from
/// inside [`draw_prepared`].
#[derive(Default)]
struct GuiReuseState {
    current: Cell<Option<(u64, u64, bool)>>,
    walked: Cell<Option<(GuiScene, u64, u64, bool)>>,
}

impl GuiReuseState {
    const fn new() -> Self {
        Self { current: Cell::new(None), walked: Cell::new(None) }
    }

    fn begin_frame(&self, seq: u64, epoch: u64, dirty: bool) {
        if dirty {
            self.walked.set(None);
        }
        self.current.set(Some((seq, epoch, dirty)));
    }

    fn end_frame(&self) {
        self.current.set(None);
    }

    fn can_reuse(&self, scene: GuiScene, other_camera: bool) -> bool {
        let Some((seq, epoch, dirty)) = self.current.get() else {
            return false;
        };
        if !dirty && self.walked.get() == Some((scene, seq, epoch, other_camera)) {
            return true;
        }
        self.walked.set(Some((scene, seq, epoch, other_camera)));
        false
    }
}

static INDEX: PreparedIndex = PreparedIndex::new();

thread_local! {
    static GUI_REUSE: GuiReuseState = const { GuiReuseState::new() };
    static CAMERA_CLOCK: RefCell<CameraClockDt> = const { RefCell::new(CameraClockDt::new()) };
}

/// Private internal seam wrapping the native presentation subsystems so
/// staging, inline fallback, L1 draw orchestration, and full reset can be
/// tested deterministically without live game memory.
trait PresentationSubs {
    fn prepare_scene(&mut self) -> eu4_harmony_core_base::Result<()>;
    fn update_tooltips(&mut self, idler: InGameIdler);
    fn prepare_frame(&mut self, idler: InGameIdler) -> eu4_harmony_core_base::Result<()>;
    fn keep_marks(&mut self, idler: InGameIdler);
    fn mark_crossings_prepared(&mut self);
    fn mark_icons_prepared(&mut self);
    fn notify_frame_prepared(&mut self);
    fn mark_tooltip_before_draw(&mut self, updated: bool);
    fn clear_tooltip(&mut self);
    fn clear_marks(&mut self);
    fn discard_placing_icons(&mut self);
    fn clear_all_icons(&mut self);
    fn clear_crossings(&mut self);
    fn draw_inline_native(&mut self, idler: InGameIdler);
    fn step_l1_followers(&mut self, idler: InGameIdler) -> bool;
    fn draw_prepared_native(&mut self, idler: InGameIdler, length: f32);
    fn reset_slides(&mut self);
    fn reset_animations(&mut self);
}

struct LiveSubs<'a> {
    m: &'a Memory,
}

impl PresentationSubs for LiveSubs<'_> {
    fn prepare_scene(&mut self) -> eu4_harmony_core_base::Result<()> {
        super::prepare_scene(self.m)
    }

    fn update_tooltips(&mut self, idler: InGameIdler) {
        if let Err(e) = tooltip::update(self.m, idler) {
            log!("drawing: the tooltips could not be updated: {e}");
        }
    }

    fn prepare_frame(&mut self, idler: InGameIdler) -> eu4_harmony_core_base::Result<()> {
        prepare::frame(self.m, idler)
    }

    fn keep_marks(&mut self, idler: InGameIdler) {
        if let Err(e) = marks::keep(self.m, idler) {
            log!("drawing: temporary map highlights could not be kept: {e}");
        }
    }

    fn mark_crossings_prepared(&mut self) {
        crossings::frame_prepared();
    }

    fn mark_icons_prepared(&mut self) {
        icons::prepared();
    }

    fn notify_frame_prepared(&mut self) {
        eu4_harmony_core_native::probes::frame_prepared();
    }

    fn mark_tooltip_before_draw(&mut self, updated: bool) {
        tooltip::mark_updated_before_draw(updated);
    }

    fn clear_tooltip(&mut self) {
        tooltip::clear();
    }

    fn clear_marks(&mut self) {
        marks::clear();
    }

    fn discard_placing_icons(&mut self) {
        icons::discard_placing();
    }

    fn clear_all_icons(&mut self) {
        icons::clear();
    }

    fn clear_crossings(&mut self) {
        crossings::clear();
    }

    fn draw_inline_native(&mut self, idler: InGameIdler) {
        unsafe { direct1(self.m, DRAWING)(idler.addr()) };
    }

    fn step_l1_followers(&mut self, idler: InGameIdler) -> bool {
        let icons_moved = match icons::follow_camera(self.m, idler) {
            Ok(moved) => moved,
            Err(e) => {
                log!("drawing: map icons could not follow camera: {e}");
                true
            }
        };
        let tooltip_moved = match tooltip::follow_cursor(self.m, idler) {
            Ok(moved) => moved,
            Err(e) => {
                log!("drawing: tooltip could not follow cursor: {e}");
                true
            }
        };
        let slides_moved = match slides::advance_l1(self.m, idler) {
            Ok(moved) => moved,
            Err(e) => {
                log!("drawing: window slides could not advance: {e}");
                true
            }
        };
        if let Err(e) = animations::advance_l1(self.m, idler) {
            log!("drawing: 3D animations could not advance: {e}");
        }
        icons_moved || tooltip_moved || slides_moved
    }

    fn draw_prepared_native(&mut self, idler: InGameIdler, length: f32) {
        DRAWING_LENGTH.store(length.to_bits(), Ordering::Relaxed);
        struct DrawGuard;
        impl Drop for DrawGuard {
            fn drop(&mut self) {
                PREPARED_DRAW_THREAD.store(0, Ordering::Release);
            }
        }
        PREPARED_DRAW_THREAD.store(eu4_harmony_core_base::thread_id(), Ordering::Release);
        let _guard = DrawGuard;

        let watched = eu4_harmony_core_native::probes::drawing_frame_begins(self.m);
        unsafe { direct1(self.m, DRAWING)(idler.addr()) };
        eu4_harmony_core_native::probes::drawing_frame_ends(watched);
    }

    fn reset_slides(&mut self) {
        slides::reset();
    }

    fn reset_animations(&mut self) {
        animations::reset();
    }
}

fn stage_or_fallback_with(index: &PreparedIndex, subs: &mut impl PresentationSubs, idler: InGameIdler, allow_stage: bool) -> bool {
    if allow_stage {
        if let Err(e) = subs.prepare_scene() {
            log!("drawing: GUI scene could not be prepared: {e}");
            fallback_inline_with(index, subs, idler);
            return false;
        }
        subs.update_tooltips(idler);
        if let Err(e) = subs.prepare_frame(idler) {
            log!("drawing: frame could not be prepared: {e}");
            fallback_inline_with(index, subs, idler);
            return false;
        }
        subs.keep_marks(idler);
        index.publish_prepared(idler);
        subs.mark_crossings_prepared();
        subs.mark_icons_prepared();
        subs.notify_frame_prepared();
        subs.mark_tooltip_before_draw(true);
        return true;
    }
    fallback_inline_with(index, subs, idler);
    false
}

fn fallback_inline_with(index: &PreparedIndex, subs: &mut impl PresentationSubs, idler: InGameIdler) {
    // Let `0x815946` run `0x6eb6e0` AFTER `0x815928` (`0xe1ac80`) clears
    // temporary map highlights, matching vanilla order on paused/inline frames.
    subs.mark_tooltip_before_draw(false);
    subs.clear_tooltip();
    subs.clear_marks();
    index.clear_idler();
    subs.discard_placing_icons();
    subs.clear_crossings();
    subs.draw_inline_native(idler);
}

fn draw_prepared_with(index: &PreparedIndex, reuse: &GuiReuseState, subs: &mut impl PresentationSubs, idler: InGameIdler, seq: u64, length: f32, is_l1: bool) {
    let dirty = if is_l1 { subs.step_l1_followers(idler) } else { true };
    let reuse_epoch = index.gui_reuse_epoch();
    reuse.begin_frame(seq, reuse_epoch, dirty);
    struct EndReuse<'a>(&'a GuiReuseState);
    impl Drop for EndReuse<'_> {
        fn drop(&mut self) {
            self.0.end_frame();
        }
    }
    let _end_reuse = EndReuse(reuse);
    subs.draw_prepared_native(idler, length);
}

fn reset_all_with(index: &PreparedIndex, subs: &mut impl PresentationSubs, on_main: bool, reset_camera: impl FnOnce()) {
    index.clear_idler();
    subs.clear_all_icons();
    subs.clear_tooltip();
    subs.clear_marks();
    subs.clear_crossings();
    if on_main {
        reset_camera();
        subs.reset_slides();
        subs.reset_animations();
    }
}

// -----------------------------------------------------------------------------
// Module interface used by `drawing` and `crossings`
// -----------------------------------------------------------------------------

pub(super) fn is_active() -> bool {
    INDEX.is_active()
}

pub(super) fn prepared_idler() -> Option<InGameIdler> {
    INDEX.prepared_idler()
}

pub(super) fn prepared_seq() -> u64 {
    INDEX.prepared_seq()
}

pub(super) fn bump_gui_reuse_epoch() {
    INDEX.bump_gui_reuse_epoch();
}

pub(super) fn drawable(current_idler: Option<InGameIdler>, holding_back: Option<usize>, must_draw_here: bool) -> Option<(InGameIdler, u64)> {
    INDEX.drawable(current_idler, holding_back, must_draw_here)
}

pub(super) fn can_reuse_gui_lists(scene: GuiScene, other_camera: bool) -> bool {
    GUI_REUSE.with(|reuse| reuse.can_reuse(scene, other_camera))
}

pub(super) fn take_camera_l1_dt(now: Instant) -> f32 {
    CAMERA_CLOCK.with(|c| c.borrow_mut().take_step(now)).unwrap_or(DEFAULT_FIRST_CAMERA_DT)
}

pub(super) fn reset_camera_dt() {
    CAMERA_CLOCK.with(|c| c.borrow_mut().reset());
}

/// Enters paired wall-clock `dt` overrides for camera updates, UI window
/// slides, and 3D skeletal/particle animations around `CInGameIdler::Update`
/// (`0x8137c0`).
pub(super) fn enter_frame_dt_guards(cam_active: &'static AtomicU32, cam_value: &'static AtomicU32, capture_for_l1: bool) -> FrameDtGuards {
    let now = Instant::now();
    let cam_dt = CAMERA_CLOCK.with(|c| c.borrow_mut().take_step(now));
    FrameDtGuards {
        _camera: DtOverrideGuard::enter(cam_active, cam_value, cam_dt),
        _slide: slides::enter_dt_guard(now),
        _animations: animations::enter_dt_guard(now, capture_for_l1),
    }
}

/// Stages a frame under `WorldGate` when `allow_stage` is true, or falls back
/// cleanly to inline drawing (returning `false`).
pub(super) fn stage_or_fallback(m: &Memory, idler: InGameIdler, allow_stage: bool) -> bool {
    let mut subs = LiveSubs { m };
    stage_or_fallback_with(&INDEX, &mut subs, idler, allow_stage)
}

/// Runs an already-prepared draw (`0x8183b0`) on the OS main thread under
/// `PresentationLock`, advancing L1 followers when `is_l1` is true.
pub(super) fn draw_prepared(m: &Memory, idler: InGameIdler, seq: u64, length: f32, is_l1: bool) {
    let mut subs = LiveSubs { m };
    GUI_REUSE.with(|reuse| {
        draw_prepared_with(&INDEX, reuse, &mut subs, idler, seq, length, is_l1);
    });
}

/// Clears every staged presentation artifact and resets camera/slide clocks.
pub(super) fn reset_all(m: &Memory, on_main: bool) {
    let mut subs = LiveSubs { m };
    reset_all_with(&INDEX, &mut subs, on_main, reset_camera_dt);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[derive(Default)]
    struct MockSubs {
        fail_scene: bool,
        fail_frame: bool,
        l1_dirty: bool,
        reentrant_reuse_probe: Option<(GuiScene, bool)>,
        reentrant_reuse_results: Vec<bool>,
        events: Vec<&'static str>,
    }

    impl PresentationSubs for MockSubs {
        fn prepare_scene(&mut self) -> eu4_harmony_core_base::Result<()> {
            self.events.push("prepare_scene");
            if self.fail_scene {
                Err("scene error".into())
            } else {
                Ok(())
            }
        }
        fn update_tooltips(&mut self, _: InGameIdler) {
            self.events.push("update_tooltips");
        }
        fn prepare_frame(&mut self, _: InGameIdler) -> eu4_harmony_core_base::Result<()> {
            self.events.push("prepare_frame");
            if self.fail_frame {
                Err("frame error".into())
            } else {
                Ok(())
            }
        }
        fn keep_marks(&mut self, _: InGameIdler) {
            self.events.push("keep_marks");
        }
        fn mark_crossings_prepared(&mut self) {
            self.events.push("crossings_prepared");
        }
        fn mark_icons_prepared(&mut self) {
            self.events.push("icons_prepared");
        }
        fn notify_frame_prepared(&mut self) {
            self.events.push("notify_prepared");
        }
        fn mark_tooltip_before_draw(&mut self, updated: bool) {
            self.events.push(if updated { "tooltip_before_draw:true" } else { "tooltip_before_draw:false" });
        }
        fn clear_tooltip(&mut self) {
            self.events.push("clear_tooltip");
        }
        fn clear_marks(&mut self) {
            self.events.push("clear_marks");
        }
        fn discard_placing_icons(&mut self) {
            self.events.push("discard_placing_icons");
        }
        fn clear_all_icons(&mut self) {
            self.events.push("clear_all_icons");
        }
        fn clear_crossings(&mut self) {
            self.events.push("clear_crossings");
        }
        fn draw_inline_native(&mut self, _: InGameIdler) {
            self.events.push("draw_inline");
        }
        fn step_l1_followers(&mut self, _: InGameIdler) -> bool {
            self.events.push("step_l1");
            self.l1_dirty
        }
        fn draw_prepared_native(&mut self, _: InGameIdler, _: f32) {
            self.events.push("draw_prepared");
            if let Some((scene, other_camera)) = self.reentrant_reuse_probe {
                self.reentrant_reuse_results.push(can_reuse_gui_lists(scene, other_camera));
            }
        }
        fn reset_slides(&mut self) {
            self.events.push("reset_slides");
        }
        fn reset_animations(&mut self) {
            self.events.push("reset_animations");
        }
    }

    #[test]
    fn wall_clock_dt_tracks_l1_and_full_deltas_with_floor_and_cap() {
        let t0 = Instant::now();
        let mut plain = WallClockDt::new(0.0, 0.1);
        assert_eq!(plain.take_l1(t0), None);
        let mut total = 0.0_f32;
        for step in [7u64, 14, 21, 28, 35, 41, 48] {
            total += plain.take_l1(t0 + Duration::from_millis(step)).expect("delta after seed");
        }
        assert!((total - 0.048).abs() < 1e-5, "expected 0.048 s wall time, got {total}");
        assert_eq!(plain.take_full(t0 + Duration::from_millis(400)), Some(0.1));
        plain.reset();
        assert_eq!(plain.take_l1(t0 + Duration::from_millis(407)), None);

        // Slide clock floors immediate full frames to min_full_dt so clamped slides finish.
        let mut slide = WallClockDt::new(1e-4, 0.1);
        assert_eq!(slide.take_l1(t0), None);
        let t1 = t0 + Duration::from_millis(7);
        assert!((slide.take_l1(t1).unwrap() - 0.007).abs() < 0.001);
        assert_eq!(slide.take_full(t1), Some(1e-4));
        assert_eq!(slide.take_full(t1 + Duration::from_millis(500)), Some(0.1));
    }

    #[test]
    fn staging_success_failure_fallback_and_full_reset_preserve_order_and_clear_marks() {
        let index = PreparedIndex::new();
        let mut subs = MockSubs::default();
        let idler = InGameIdler::from_addr(0x100).unwrap();

        // Successful stage publishes prepared idler and arms pre-draw tooltip flag.
        assert!(stage_or_fallback_with(&index, &mut subs, idler, true));
        assert_eq!(index.drawable(Some(idler), None, false), Some((idler, 1)));
        assert_eq!(index.drawable(Some(idler), Some(0x1400_1234), false), None);
        assert_eq!(index.drawable(Some(idler), None, true), None);
        assert_eq!(
            subs.events,
            [
                "prepare_scene",
                "update_tooltips",
                "prepare_frame",
                "keep_marks",
                "crossings_prepared",
                "icons_prepared",
                "notify_prepared",
                "tooltip_before_draw:true"
            ]
        );

        // Failure in prepare_frame triggers inline fallback, including `clear_marks`.
        subs.events.clear();
        subs.fail_frame = true;
        assert!(!stage_or_fallback_with(&index, &mut subs, idler, true));
        assert!(!index.is_active());
        assert_eq!(
            subs.events,
            [
                "prepare_scene",
                "update_tooltips",
                "prepare_frame",
                "tooltip_before_draw:false",
                "clear_tooltip",
                "clear_marks",
                "discard_placing_icons",
                "clear_crossings",
                "draw_inline"
            ]
        );

        // Full reset clears every staged artifact and resets both clocks on main.
        subs.events.clear();
        let mut cam_reset = false;
        reset_all_with(&index, &mut subs, true, || cam_reset = true);
        assert!(cam_reset);
        assert_eq!(subs.events, ["clear_all_icons", "clear_tooltip", "clear_marks", "clear_crossings", "reset_slides", "reset_animations"]);
    }

    #[test]
    fn draw_prepared_manages_gui_reuse_and_l1_dirty_invalidation() {
        let index = PreparedIndex::new();
        let scene = GuiScene::from_addr(0x10).unwrap();
        let idler = InGameIdler::from_addr(0x200).unwrap();
        let mut subs = MockSubs { reentrant_reuse_probe: Some((scene, false)), ..MockSubs::default() };
        let seq = index.publish_prepared(idler);

        // Full frame (`is_l1 = false`) does not step L1 followers, invalidates
        // GUI reuse, and allows `0x8183b0` to re-enter `can_reuse_gui_lists`
        // on the thread-local `GUI_REUSE` without borrowing conflicts.
        GUI_REUSE.with(|reuse| {
            draw_prepared_with(&index, reuse, &mut subs, idler, seq, 0.016, false);
        });
        assert_eq!(subs.events, ["draw_prepared"]);
        assert_eq!(subs.reentrant_reuse_results, [false]);
        // Outside a prepared draw, `can_reuse_gui_lists` reports false.
        assert!(!can_reuse_gui_lists(scene, false));

        // Clean L1 frame steps followers; re-entrant `can_reuse_gui_lists`
        // matches the walked `(scene, seq, epoch, other_camera)` tuple.
        subs.events.clear();
        subs.l1_dirty = false;
        GUI_REUSE.with(|reuse| {
            draw_prepared_with(&index, reuse, &mut subs, idler, seq, 0.007, true);
        });
        assert_eq!(subs.events, ["step_l1", "draw_prepared"]);
        assert_eq!(subs.reentrant_reuse_results, [false, true]);

        // Switching camera invalidates reuse for that draw; dirty L1 resets it.
        subs.reentrant_reuse_probe = Some((scene, true));
        GUI_REUSE.with(|reuse| {
            draw_prepared_with(&index, reuse, &mut subs, idler, seq, 0.007, true);
        });
        assert_eq!(subs.reentrant_reuse_results, [false, true, false]);

        subs.l1_dirty = true;
        GUI_REUSE.with(|reuse| {
            draw_prepared_with(&index, reuse, &mut subs, idler, seq, 0.007, true);
        });
        assert_eq!(subs.reentrant_reuse_results, [false, true, false, false]);
    }

    #[test]
    fn camera_clock_smooths_alternating_full_l1_conserves_wall_time_and_handles_edges() {
        let mut clock = CameraClockDt::new();
        let mut t = Instant::now();
        // First step seeds timestamp; callers use native dt (full) or DEFAULT_FIRST_CAMERA_DT (L1).
        assert_eq!(clock.take_step(t), None);
        // Zero / sub-millisecond elapsed time returns MIN_CAMERA_DT without recording into samples.
        assert_eq!(clock.take_step(t), Some(MIN_CAMERA_DT));

        // Feed alternating 7 ms (L1) / 13 ms (Full) frames: once filled, the
        // 8-frame rolling mean holds steady at ~10 ms instead of oscillating 2x.
        let mut steady = Vec::new();
        for i in 0..16 {
            t += Duration::from_millis(if i % 2 == 0 { 13 } else { 7 });
            let dt = clock.take_step(t).unwrap();
            if i >= CAMERA_DT_WINDOW {
                steady.push(dt);
            }
        }
        for dt in steady {
            assert!((dt - 0.010).abs() < 0.0005, "expected ~10 ms steady dt, got {dt}");
        }

        // Back-to-back sub-millisecond step after a full window returns MIN_CAMERA_DT
        // instead of double-stepping a full 10 ms period.
        t += Duration::from_micros(200);
        assert_eq!(clock.take_step(t), Some(MIN_CAMERA_DT));

        // A single 80 ms hitch is spread smoothly over the 8-frame window (~18.8 ms)
        // rather than jerking 80 ms or distorting drag velocity to 11x.
        t += Duration::from_millis(80);
        let after_hitch = clock.take_step(t).unwrap();
        assert!(after_hitch > 0.015 && after_hitch < 0.025, "expected smoothed hitch dt, got {after_hitch}");

        // Long discontinuity (> 250 ms, e.g. alt-tab / crossing hold-back) resets
        // history and returns None instead of pushing 0.1 s into the window.
        t += Duration::from_millis(500);
        assert_eq!(clock.take_step(t), None);
        t += Duration::from_millis(7);
        let resumed = clock.take_step(t).unwrap();
        assert!((resumed - 0.007).abs() < 0.0005, "post-discontinuity sample must start fresh, got {resumed}");

        // Periodic 1-in-8 heavy Full frame (20 ms + seven 7 ms L1 frames = 69 ms):
        // rolling mean conserves exact 1.0x wall time without downward bias.
        clock.reset();
        assert_eq!(clock.take_step(t), None);
        let mut cycle_sum = 0.0f32;
        for cycle in 0..2 {
            for frame in 0..CAMERA_DT_WINDOW {
                t += Duration::from_millis(if frame == 0 { 20 } else { 7 });
                let dt = clock.take_step(t).unwrap();
                if cycle == 1 {
                    cycle_sum += dt;
                }
            }
        }
        assert!((cycle_sum - 0.069).abs() < 0.001, "expected exact 69 ms wall time conservation, got {cycle_sum}");
    }
}
