//! Single-player frame-turn coordinator (`FrameTurnCoordinator`) for
//! off-main-thread simulation (ADR simulation-runs-off-the-main-thread).
//!
//! Unifies main-thread `MainWorldTurn` dispatch (`BusySkip`, `YieldWaitFallback`,
//! `YieldedInDay`, `Idle`), L1 presentation-turn pacing and camera-input routing,
//! re-entrant native hook decisions (`session_update`, `autosave_check`,
//! `frame_draws`, `icons::placed`), and lifecycle quiesce/shutdown cleanup in
//! one state machine. Native memory reads, game calls, Win32 deadline waits,
//! and presentation staging sit behind the private internal [`FrameHost`] seam
//! so all high-risk fallback, pacing, camera-routing, and nested-quiesce paths
//! are verified directly through this module's interface.
use super::pacing::{DeadlineWake, ForwardedInput, FrameRateConfig, InputPacingPolicy, L2Request, MsgWakeMode, PaceOutcome, WaitPlan};
use super::sim::{MainWorldTurn, SimJob};
use crate::input::ClientCursor;
use eu4_harmony_core_native::objects::{InGameIdler, World};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

/// Maximum time the OS main thread waits for a cooperative L2 yield on urgent
/// discrete input before falling back to a presentation-only L1 turn
/// (`YieldWaitFallback`).
const L2_YIELD_MAX_WAIT: Duration = Duration::from_millis(6);
/// Shorter best-effort wait budget for throttled bare-hover L2 refreshes so a
/// non-yielding simulation stretch never stalls L1 presentation.
const L2_HOVER_MAX_WAIT: Duration = Duration::from_millis(2);

/// Saved world flags while the OS main thread executes a yielded mid-day L2
/// frame (`0x8137c0(idler, 0)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MidDayYieldState {
    pub(super) world: Option<World>,
    pub(super) saved_rand: u8,
    pub(super) saved_daily: u8,
}

/// Snapshot of live GUI hover/focus/cursor state read under `WorldGate` at the
/// end of a full or L2 frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GuiHintsSnapshot {
    pub(super) blocks_wheel: bool,
    pub(super) edit_box_focused: bool,
    pub(super) cursor: Option<ClientCursor>,
}

/// Snapshot of native camera-blocking and pending event-list state read under
/// `PresentationLock` at the start of an L1 camera update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct L1CameraState {
    pub(super) camera_blocked: bool,
    pub(super) gui_blocks_wheel: bool,
    pub(super) edit_box_focused: bool,
    pub(super) has_wheel: bool,
    pub(super) has_arrow: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnPhase {
    None,
    IdleFull { can_async: bool, staged_idler: Option<InGameIdler>, pending_autosave: bool, quiesced: bool },
    MidDayL2 { stage_only: bool, staged_idler: Option<InGameIdler>, yield_state: Option<MidDayYieldState> },
}

/// Decision returned to `autosave_check_hook` (`0x826bc0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutosaveCheckAction {
    /// Mid-day L2 frame: return immediately without clearing autosave flags so
    /// the save runs cleanly at the imminent day boundary.
    DeferMidDay,
    /// Unpaused single-player day-boundary frame: local autosave flags were
    /// cleared and offloaded for dispatch after `0x8137c0` returns.
    Offloaded,
    /// Run native `CInGameIdler::CheckAutoSave` inline.
    RunInline,
}

/// What to do with queued deferred main-thread calls after quiescing or
/// stopping the simulation thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeferredCleanup {
    /// Keep queued calls for a later frame (e.g. across a D3D9 device reset).
    Keep,
    /// Replay queued calls on the main thread and release mesh handles.
    Drain,
    /// Drop queued calls without replaying game UI callbacks (process shutdown)
    /// and release mesh handles.
    Discard,
}

/// Private internal seam isolating native game memory/calls, Win32 waits, and
/// D3D9 queries underneath [`FrameTurnCoordinator`].
pub(super) trait FrameHost {
    fn now(&self) -> Instant;
    fn staged_active(&self) -> bool;
    fn take_l2_pending(&mut self) -> bool;
    fn take_hover_l2_pending(&mut self) -> bool;
    fn has_l2_pending(&self) -> bool;
    fn is_sim_busy(&self) -> bool;
    fn request_l2_input(&mut self);
    fn begin_main_turn(&mut self, need_world: bool, max_wait: Option<Duration>) -> MainWorldTurn;
    fn begin_hover_turn(&mut self, max_wait: Duration) -> MainWorldTurn;
    fn with_presentation_lock<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R;
    fn with_l1_presentation_locks<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R;
    fn current_idler(&self) -> Option<InGameIdler>;
    fn crossing_held_back(&self) -> Option<usize>;
    fn display_refresh_rate(&self) -> u32;
    fn vsync_active(&self) -> bool;
    fn screenshot_active(&self) -> bool;
    fn wait_for_l1_deadline(&mut self, until: Instant, wake_mode: MsgWakeMode) -> DeadlineWake;
    fn read_l1_camera_state(&self, idler: InGameIdler, can_live_hit_test: bool) -> Option<L1CameraState>;
    fn reset_camera_dt(&mut self);
    fn run_camera_update_l1(&mut self, idler: InGameIdler, suppress_events: bool);
    fn draw_l1_staged(&mut self, current: Option<InGameIdler>, held: Option<usize>, draw_started: Instant) -> bool;
    fn note_l1_skipped(&mut self);
    fn replay_deferred(&mut self);
    fn world(&self) -> Option<World>;
    fn single_player_session(&self, idler: InGameIdler) -> Option<(usize, usize)>;
    fn is_game_paused(&self, idler: InGameIdler) -> bool;
    fn main_draws(&self) -> bool;
    fn same_live_world(&self, idler: InGameIdler, world_before: Option<World>, quiesced: bool) -> bool;
    fn prepared_idler(&self) -> Option<InGameIdler>;
    fn local_command_queue_nonempty(&self, session: usize) -> bool;
    fn enter_mid_day_flags(&mut self, world: Option<World>) -> MidDayYieldState;
    fn restore_mid_day_flags_for_resume(&mut self, state: MidDayYieldState);
    fn restore_mid_day_flags_for_quiesce(&mut self, state: MidDayYieldState);
    fn restore_random_forbidden(&mut self, saved_rand: u8);
    fn run_ingame_frame(&mut self, idler: InGameIdler, is_normal: u8);
    fn run_session_update_sync(&mut self, job: SimJob);
    fn poll_save_data(&mut self);
    fn run_autosave_sync(&mut self);
    fn read_gui_input_hints(&self) -> GuiHintsSnapshot;
    fn complete_prepared_full_frame(&mut self);
    fn end_main_turn(&mut self, turn: MainWorldTurn, dispatch: Option<SimJob>);
    fn draw_staged_full(&mut self, idler: InGameIdler, draw_started: Instant);
    fn quiesce_gate(&mut self, on_main: bool);
    fn cleanup_after_quiesce(&mut self, on_main: bool, deferred: DeferredCleanup);
}

/// Coordinates main-thread frame turns (L1, L2, and full day-boundary/paused),
/// L1 camera-input routing, frame-rate pacing, re-entrant hook decisions, and
/// lifecycle quiesce/shutdown cleanup.
pub(super) struct FrameTurnCoordinator {
    phase: Cell<TurnPhase>,
    drained_queue_last_turn: Cell<bool>,
    pacing: RefCell<InputPacingPolicy>,
}

struct ResetPhaseGuard<'a>(&'a Cell<TurnPhase>);

impl Drop for ResetPhaseGuard<'_> {
    fn drop(&mut self) {
        self.0.set(TurnPhase::None);
    }
}

impl FrameTurnCoordinator {
    pub(super) fn new(now: Instant) -> Self {
        Self { phase: Cell::new(TurnPhase::None), drained_queue_last_turn: Cell::new(false), pacing: RefCell::new(InputPacingPolicy::new(now)) }
    }

    /// Classifies one forwarded game-bound Win32 message and returns what
    /// cooperative mid-day L2 yield (if any) should be requested.
    pub(super) fn on_forwarded_input(&self, input: ForwardedInput) -> L2Request {
        self.pacing.borrow_mut().on_forwarded_input(input)
    }

    /// Top-level single-player main-thread frame turn entry (`0x8137c0`).
    /// Decides whether L1 presentation is available, acquires or skips
    /// `WorldGate`, and dispatches across all four `MainWorldTurn` paths.
    pub(super) fn run_main_turn(&self, host: &mut impl FrameHost, config: &FrameRateConfig, idler: InGameIdler) {
        let can_l1 = host.staged_active() && !host.main_draws();
        let discrete_l2 = host.take_l2_pending();
        let hover_l2 = host.take_hover_l2_pending();

        let turn = if discrete_l2 || !can_l1 {
            host.begin_main_turn(true, can_l1.then_some(L2_YIELD_MAX_WAIT))
        } else if hover_l2 {
            host.begin_hover_turn(L2_HOVER_MAX_WAIT)
        } else {
            host.begin_main_turn(false, Some(L2_YIELD_MAX_WAIT))
        };

        match turn {
            MainWorldTurn::BusySkip => self.run_l1(host, config, idler, false),
            MainWorldTurn::YieldWaitFallback => self.run_l1(host, config, idler, true),
            MainWorldTurn::YieldedInDay => host.with_presentation_lock(|host| self.run_l2_yielded(host, config, idler)),
            MainWorldTurn::Idle => host.with_presentation_lock(|host| self.run_idle_full(host, config, idler)),
        }
    }

    /// Runs one L1 presentation-only frame on the OS main thread while the
    /// simulation thread continues executing `CWorld::DailyUpdate` or an
    /// autosave undisturbed.
    fn run_l1(&self, host: &mut impl FrameHost, config: &FrameRateConfig, idler: InGameIdler, skip_pacing: bool) {
        if !skip_pacing && matches!(self.pace_l1(host, config), PaceOutcome::SkipDraw) {
            host.note_l1_skipped();
            return;
        }

        let draw_started = host.now();
        let (drew, held_back, bailed) = host.with_l1_presentation_locks(|host| {
            if !skip_pacing && (host.has_l2_pending() || !host.is_sim_busy()) {
                host.note_l1_skipped();
                return (false, false, true);
            }
            let current = host.current_idler();
            let held = host.crossing_held_back();
            let can_draw_l1 = current == Some(idler) && held.is_none() && host.staged_active() && !host.main_draws();
            if held.is_some() {
                // Reset camera dt across a crossing hold-back so the next full
                // frame never consumes a stale pre-hold-back timestamp.
                host.reset_camera_dt();
            }
            if current == Some(idler) {
                if let Some(state) = host.read_l1_camera_state(idler, can_draw_l1) {
                    if state.camera_blocked {
                        host.reset_camera_dt();
                    } else {
                        let wheel_for_gui = state.gui_blocks_wheel && state.has_wheel;
                        let arrow_for_edit = state.edit_box_focused && state.has_arrow;
                        let suppress_events = wheel_for_gui || arrow_for_edit;
                        if suppress_events {
                            host.request_l2_input();
                        }
                        if !skip_pacing && (host.has_l2_pending() || !host.is_sim_busy()) {
                            host.note_l1_skipped();
                            return (false, false, true);
                        }
                        if can_draw_l1 {
                            host.run_camera_update_l1(idler, suppress_events);
                        }
                    }
                }
            }
            let drew = host.draw_l1_staged(current, held, draw_started);
            (drew, held.is_some(), false)
        });
        if bailed {
            return;
        }
        // Advance L1 pacing AFTER dropping presentation locks—even when held
        // back by a crossing—so the Above-Normal OS main thread paces cleanly
        // instead of spinning at 100% CPU against the simulation thread
        // (including under `FrameRateLimit::Unlimited`).
        if drew {
            self.note_presented(host, config, draw_started, false);
        } else if held_back {
            self.note_presented(host, config, draw_started, true);
        }
    }

    fn pace_l1(&self, host: &mut impl FrameHost, config: &FrameRateConfig) -> PaceOutcome {
        let chosen = config.chosen_limit();
        let held_back = host.crossing_held_back().is_some();
        let (plan, perf_rate) =
            self.pacing.borrow_mut().plan_wait(chosen, host.now(), host.is_sim_busy(), host.has_l2_pending(), held_back, || host.display_refresh_rate());
        if let Some(rate) = perf_rate {
            config.set_target_rate(rate);
        }
        match plan {
            WaitPlan::SkipDraw => PaceOutcome::SkipDraw,
            WaitPlan::DrawNow => PaceOutcome::Draw,
            WaitPlan::Wait { until, wake_mode, capped_for_drag } => {
                let wake = host.wait_for_l1_deadline(until, wake_mode);
                self.pacing.borrow_mut().apply_wake(until, wake_mode, capped_for_drag, wake, host.is_sim_busy(), host.has_l2_pending())
            }
        }
    }

    fn note_presented(&self, host: &impl FrameHost, config: &FrameRateConfig, draw_started: Instant, held_back: bool) {
        let chosen = config.chosen_limit();
        if let Some(perf_rate) = self.pacing.borrow_mut().note_presented(chosen, draw_started, host.now(), held_back, || host.display_refresh_rate()) {
            config.set_target_rate(perf_rate);
        }
    }

    /// Plans a software wait after an idle normal application frame (main menu,
    /// paused, Speed 1–4 between days, or simulation on the main thread).
    pub(super) fn plan_idle_frame_wait(
        &self,
        config: &FrameRateConfig,
        now: Instant,
        vsync_active: bool,
        next_day_due: Option<Instant>,
        query_display: impl FnOnce() -> u32,
    ) -> Option<Instant> {
        self.pacing.borrow_mut().plan_idle_frame_wait(config.chosen_limit(), now, vsync_active, next_day_due, query_display)
    }

    fn refresh_hints(&self, host: &impl FrameHost) {
        let hints = host.read_gui_input_hints();
        self.pacing.borrow_mut().refresh_hints(hints.blocks_wheel, hints.edit_box_focused, hints.cursor, host.now());
    }

    /// Whether `session_update_hook` (`0x14ca360`) should skip inline execution
    /// on the OS main thread because the current idle turn expects async
    /// simulation-thread dispatch.
    pub(super) fn should_skip_session_update(&self) -> bool {
        matches!(self.phase.get(), TurnPhase::IdleFull { can_async: true, .. })
    }

    /// Whether `frame_draws` (`0x815919`) should stage the frame for concurrent
    /// drawing instead of drawing inline.
    pub(super) fn should_stage_draw(&self) -> bool {
        matches!(self.phase.get(), TurnPhase::IdleFull { can_async: true, .. } | TurnPhase::MidDayL2 { stage_only: true, .. })
    }

    /// Whether `icons::placed` should record map-icon placements for the
    /// upcoming L1 frames.
    pub(super) fn recording_icons(&self) -> bool {
        self.should_stage_draw()
    }

    /// Records that `frame_draws` staged `idler` for post-`WorldGate` drawing.
    pub(super) fn record_staged_draw(&self, idler: InGameIdler) {
        let next = match self.phase.get() {
            TurnPhase::IdleFull { can_async, pending_autosave, quiesced, .. } => {
                TurnPhase::IdleFull { can_async, staged_idler: Some(idler), pending_autosave, quiesced }
            }
            TurnPhase::MidDayL2 { stage_only, yield_state, .. } => TurnPhase::MidDayL2 { stage_only, staged_idler: Some(idler), yield_state },
            TurnPhase::None => TurnPhase::None,
        };
        self.phase.set(next);
    }

    /// Handles `autosave_check_hook` (`0x826bc0`) according to the active turn
    /// phase: defers mid-day L2 checks, offloads eligible local autosaves on
    /// unpaused single-player idle frames, and otherwise runs inline.
    pub(super) fn on_autosave_check(&self, try_offload: impl FnOnce() -> bool) -> AutosaveCheckAction {
        match self.phase.get() {
            TurnPhase::MidDayL2 { yield_state: Some(_), .. } => AutosaveCheckAction::DeferMidDay,
            TurnPhase::IdleFull { can_async: true, staged_idler, quiesced, .. } => {
                if try_offload() {
                    self.phase.set(TurnPhase::IdleFull { can_async: true, staged_idler, pending_autosave: true, quiesced });
                    AutosaveCheckAction::Offloaded
                } else {
                    AutosaveCheckAction::RunInline
                }
            }
            _ => AutosaveCheckAction::RunInline,
        }
    }

    /// Runs one mid-day L2 input/UI frame (`is_normal = 0`) while the
    /// simulation thread is parked at `0x769ea0`, releasing `WorldGate` before
    /// presenting so simulation resumes immediately without waiting for VSync.
    pub(super) fn run_l2_yielded(&self, host: &mut impl FrameHost, config: &FrameRateConfig, idler: InGameIdler) {
        let world = host.world();
        let yield_state = host.enter_mid_day_flags(world);
        // Replay deferred calls with mid-day flags already in place.
        host.replay_deferred();

        let stage_only = !host.main_draws();
        self.phase.set(TurnPhase::MidDayL2 { stage_only, staged_idler: None, yield_state: Some(yield_state) });
        let guard = ResetPhaseGuard(&self.phase);

        host.run_ingame_frame(idler, 0);

        let phase = self.phase.replace(TurnPhase::None);
        drop(guard);

        let TurnPhase::MidDayL2 { staged_idler, yield_state, .. } = phase else {
            return;
        };
        // If a nested lifecycle hook called `quiesce`, it already restored
        // world flags, let the simulation day finish back to `Idle`, and
        // cleared staged artifacts — do not touch the potentially replaced world.
        let Some(state) = yield_state else {
            return;
        };
        self.refresh_hints(host);
        host.restore_mid_day_flags_for_resume(state);
        host.end_main_turn(MainWorldTurn::YieldedInDay, None);

        if let Some(staged_idler) = staged_idler.filter(|&i| host.prepared_idler() == Some(i)) {
            let draw_started = host.now();
            host.draw_staged_full(staged_idler, draw_started);
            self.note_presented(host, config, draw_started, false);
        }
    }

    /// Runs a full `is_normal = 1` frame while simulation is `Idle` (paused or
    /// at a day boundary). Dispatches queued `CSession::Update` or local
    /// autosave work to the simulation thread when running single-player, and
    /// falls back cleanly to synchronous execution if staging failed or the
    /// session paused mid-frame.
    pub(super) fn run_idle_full(&self, host: &mut impl FrameHost, config: &FrameRateConfig, idler: InGameIdler) {
        host.replay_deferred();

        // Inside `0x8137c0`, `0x813fb5` (`CSession::Update`) runs BEFORE
        // `0x8152e5` (`CheckAutoSave`) and `0x815312` (`0x757ad0`, which posts
        // the next day's `DailyTick`). When the previous frame offloaded a
        // local autosave (or paused mid-frame), that `DailyTick` stays queued
        // while the autosave runs. Drain the pre-existing queue on the
        // simulation thread before entering `0x8137c0` again; otherwise
        // `0x757ad0` would enqueue a second `DailyTick` onto the non-empty
        // queue and `CSession::Update` would advance two days in one call,
        // skipping an intermediate main-thread safe frame.
        if !host.main_draws() && !host.is_game_paused(idler) {
            if let Some((app, session)) = host.single_player_session(idler) {
                if host.local_command_queue_nonempty(session) && !self.drained_queue_last_turn.get() {
                    self.drained_queue_last_turn.set(true);
                    host.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app, session, run_autosave: false, run_session_update: true }));
                    return;
                }
            }
        }
        self.drained_queue_last_turn.set(false);

        let world_before = host.world();
        let can_async = host.single_player_session(idler).is_some() && !host.is_game_paused(idler) && !host.main_draws();

        self.phase.set(TurnPhase::IdleFull { can_async, staged_idler: None, pending_autosave: false, quiesced: false });
        let guard = ResetPhaseGuard(&self.phase);

        host.run_ingame_frame(idler, 1);

        let phase = self.phase.replace(TurnPhase::None);
        drop(guard);

        let (staged_idler, pending_autosave, frame_quiesced) = match phase {
            TurnPhase::IdleFull { staged_idler, pending_autosave, quiesced, .. } => (staged_idler, pending_autosave, quiesced),
            _ => (None, false, true),
        };
        let live_world = host.same_live_world(idler, world_before, frame_quiesced);
        let drawable_idler = staged_idler.filter(|&i| live_world && host.prepared_idler() == Some(i));

        // If `orig(idler, 1)` skipped inline `CSession::Update` expecting async
        // staging, but `frame_draws` fell back inline (e.g. `prepare` error),
        // run any queued session work synchronously so simulation never stalls.
        if can_async && staged_idler.is_none() && live_world && !host.is_game_paused(idler) {
            if let Some((app, session)) = host.single_player_session(idler) {
                if host.local_command_queue_nonempty(session) {
                    host.run_session_update_sync(SimJob { app, session, run_autosave: false, run_session_update: true });
                }
            }
        }

        // Re-check single-player/pause/quit state after `0x8137c0`. Never
        // bundle a local autosave with the next day's `CSession::Update` so a
        // pause pressed during the save stops cleanly before advancing.
        let dispatch = if can_async && drawable_idler.is_some() && !host.is_game_paused(idler) {
            host.single_player_session(idler).and_then(|(app, session)| {
                if pending_autosave {
                    host.poll_save_data();
                    Some(SimJob { app, session, run_autosave: true, run_session_update: false })
                } else if host.local_command_queue_nonempty(session) {
                    Some(SimJob { app, session, run_autosave: false, run_session_update: true })
                } else {
                    None
                }
            })
        } else {
            None
        };

        if pending_autosave && dispatch.is_none() && live_world {
            host.run_autosave_sync();
        }

        if live_world {
            self.refresh_hints(host);
        }
        if drawable_idler.is_some() {
            host.complete_prepared_full_frame();
        }

        let paused = host.is_game_paused(idler);
        host.end_main_turn(MainWorldTurn::Idle, dispatch);

        if let Some(staged_idler) = drawable_idler {
            let draw_started = host.now();
            let skip_draw = !paused
                && self
                    .pacing
                    .borrow_mut()
                    .should_skip_full_draw(config.chosen_limit(), draw_started, host.vsync_active(), host.screenshot_active(), || host.display_refresh_rate());
            if !skip_draw {
                host.draw_staged_full(staged_idler, draw_started);
                self.note_presented(host, config, draw_started, false);
            }
        }
    }

    /// Quiesces the simulation thread back to `Idle` and clears staged
    /// presentation artifacts before world-replacing transitions, idler
    /// switches, device resets, or shutdown.
    pub(super) fn quiesce(&self, host: &mut impl FrameHost, on_main: bool, drain_deferred: bool) {
        let mut taken_yield = None;
        if on_main {
            self.drained_queue_last_turn.set(false);
            match self.phase.get() {
                TurnPhase::MidDayL2 { stage_only, yield_state, .. } => {
                    taken_yield = yield_state;
                    self.phase.set(TurnPhase::MidDayL2 { stage_only, staged_idler: None, yield_state: None });
                }
                TurnPhase::IdleFull { can_async, pending_autosave, .. } => {
                    self.phase.set(TurnPhase::IdleFull { can_async, staged_idler: None, pending_autosave, quiesced: true });
                }
                TurnPhase::None => {}
            }
        }
        if let Some(state) = taken_yield {
            host.restore_mid_day_flags_for_quiesce(state);
        }
        host.quiesce_gate(on_main);
        if let Some(state) = taken_yield {
            host.restore_random_forbidden(state.saved_rand);
        }
        if on_main {
            self.pacing.borrow_mut().clear();
        }
        host.cleanup_after_quiesce(on_main, if drain_deferred { DeferredCleanup::Drain } else { DeferredCleanup::Keep });
    }

    /// Runs the unified post-stop cleanup after shutdown has stopped and
    /// joined the simulation thread.
    pub(super) fn finish_stop(&self, host: &mut impl FrameHost, on_main: bool) {
        if on_main {
            self.drained_queue_last_turn.set(false);
            match self.phase.get() {
                TurnPhase::IdleFull { can_async, pending_autosave, .. } => {
                    self.phase.set(TurnPhase::IdleFull { can_async, staged_idler: None, pending_autosave, quiesced: true });
                }
                TurnPhase::MidDayL2 { stage_only, .. } => {
                    self.phase.set(TurnPhase::MidDayL2 { stage_only, staged_idler: None, yield_state: None });
                }
                TurnPhase::None => {}
            }
            self.pacing.borrow_mut().clear();
        }
        host.cleanup_after_quiesce(on_main, DeferredCleanup::Discard);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_base::settings::FrameRateLimit;
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;

    struct MockHost<'a> {
        turn: &'a FrameTurnCoordinator,
        clock: Instant,
        staged_active: bool,
        l2_pending: bool,
        hover_l2_pending: bool,
        sim_busy: bool,
        next_turn: MainWorldTurn,
        last_begin: Option<(bool, Option<Duration>)>,
        last_hover_wait: Option<Duration>,
        current_idler: Option<InGameIdler>,
        crossing_held: Option<usize>,
        display_hz: u32,
        vsync_active: bool,
        screenshot_active: bool,
        display_queries: Cell<usize>,
        l1_locks_held: Cell<bool>,
        wait_result: DeadlineWake,
        wait_calls: Vec<(Instant, MsgWakeMode)>,
        camera_state: Option<L1CameraState>,
        camera_state_reads: Cell<usize>,
        last_live_hit_test: Cell<Option<bool>>,
        camera_suppress_calls: Vec<bool>,
        l1_draw_succeeds: bool,
        world: Option<World>,
        session: Option<(usize, usize)>,
        paused_before: bool,
        paused_after: Option<bool>,
        main_draws: bool,
        queue_before_frame: bool,
        queue_nonempty: bool,
        stage_succeeds: bool,
        trigger_autosave: bool,
        quiesce_inside_frame: bool,
        prepared: Option<InGameIdler>,
        dispatched: Option<SimJob>,
        hints: GuiHintsSnapshot,
        events: Vec<&'static str>,
    }

    impl<'a> MockHost<'a> {
        fn new(turn: &'a FrameTurnCoordinator, clock: Instant) -> Self {
            Self {
                turn,
                clock,
                staged_active: true,
                l2_pending: false,
                hover_l2_pending: false,
                sim_busy: true,
                next_turn: MainWorldTurn::Idle,
                last_begin: None,
                last_hover_wait: None,
                current_idler: InGameIdler::from_addr(0x900),
                crossing_held: None,
                display_hz: 60,
                vsync_active: true,
                screenshot_active: false,
                display_queries: Cell::new(0),
                l1_locks_held: Cell::new(false),
                wait_result: DeadlineWake::Reached,
                wait_calls: Vec::new(),
                camera_state: Some(L1CameraState {
                    camera_blocked: false,
                    gui_blocks_wheel: false,
                    edit_box_focused: false,
                    has_wheel: false,
                    has_arrow: false,
                }),
                camera_state_reads: Cell::new(0),
                last_live_hit_test: Cell::new(None),
                camera_suppress_calls: Vec::new(),
                l1_draw_succeeds: true,
                world: World::from_addr(0x1000),
                session: Some((0x10, 0x20)),
                paused_before: false,
                paused_after: None,
                main_draws: false,
                queue_before_frame: false,
                queue_nonempty: true,
                stage_succeeds: true,
                trigger_autosave: false,
                quiesce_inside_frame: false,
                prepared: None,
                dispatched: None,
                hints: GuiHintsSnapshot { blocks_wheel: false, edit_box_focused: false, cursor: Some(ClientCursor::new(100, 100)) },
                events: Vec::new(),
            }
        }
    }

    impl FrameHost for MockHost<'_> {
        fn now(&self) -> Instant {
            self.clock
        }
        fn staged_active(&self) -> bool {
            self.staged_active
        }
        fn take_l2_pending(&mut self) -> bool {
            std::mem::take(&mut self.l2_pending)
        }
        fn take_hover_l2_pending(&mut self) -> bool {
            std::mem::take(&mut self.hover_l2_pending)
        }
        fn has_l2_pending(&self) -> bool {
            self.l2_pending
        }
        fn is_sim_busy(&self) -> bool {
            self.sim_busy
        }
        fn request_l2_input(&mut self) {
            self.l2_pending = true;
            self.events.push("request_l2_input");
        }
        fn begin_main_turn(&mut self, need_world: bool, max_wait: Option<Duration>) -> MainWorldTurn {
            self.last_begin = Some((need_world, max_wait));
            self.next_turn
        }
        fn begin_hover_turn(&mut self, max_wait: Duration) -> MainWorldTurn {
            self.last_hover_wait = Some(max_wait);
            self.next_turn
        }
        fn with_presentation_lock<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
            self.events.push("acquire_pres");
            let r = f(self);
            self.events.push("release_pres");
            r
        }
        fn with_l1_presentation_locks<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
            self.events.push("acquire_l1_locks");
            self.l1_locks_held.set(true);
            let r = f(self);
            self.l1_locks_held.set(false);
            self.events.push("release_l1_locks");
            r
        }
        fn current_idler(&self) -> Option<InGameIdler> {
            self.current_idler
        }
        fn crossing_held_back(&self) -> Option<usize> {
            self.crossing_held
        }
        fn display_refresh_rate(&self) -> u32 {
            assert!(!self.l1_locks_held.get(), "display_refresh_rate must never be queried while holding L1 presentation locks");
            self.display_queries.set(self.display_queries.get() + 1);
            self.display_hz
        }
        fn vsync_active(&self) -> bool {
            self.vsync_active
        }
        fn screenshot_active(&self) -> bool {
            self.screenshot_active
        }
        fn wait_for_l1_deadline(&mut self, until: Instant, wake_mode: MsgWakeMode) -> DeadlineWake {
            self.wait_calls.push((until, wake_mode));
            self.events.push("wait_l1_deadline");
            self.wait_result
        }
        fn read_l1_camera_state(&self, _: InGameIdler, can_live_hit_test: bool) -> Option<L1CameraState> {
            self.camera_state_reads.set(self.camera_state_reads.get() + 1);
            self.last_live_hit_test.set(Some(can_live_hit_test));
            self.camera_state
        }
        fn reset_camera_dt(&mut self) {
            self.events.push("reset_camera_dt");
        }
        fn run_camera_update_l1(&mut self, _: InGameIdler, suppress_events: bool) {
            self.camera_suppress_calls.push(suppress_events);
            self.events.push(if suppress_events { "camera_l1_suppressed" } else { "camera_l1" });
        }
        fn draw_l1_staged(&mut self, _: Option<InGameIdler>, held: Option<usize>, _: Instant) -> bool {
            if self.l1_draw_succeeds && held.is_none() {
                self.events.push("draw_l1");
                true
            } else {
                self.events.push("skip_l1_held");
                false
            }
        }
        fn note_l1_skipped(&mut self) {}
        fn replay_deferred(&mut self) {
            self.events.push("replay_deferred");
        }
        fn world(&self) -> Option<World> {
            self.world
        }
        fn single_player_session(&self, _: InGameIdler) -> Option<(usize, usize)> {
            self.session
        }
        fn is_game_paused(&self, _: InGameIdler) -> bool {
            self.paused_before
        }
        fn main_draws(&self) -> bool {
            self.main_draws
        }
        fn same_live_world(&self, _: InGameIdler, world_before: Option<World>, quiesced: bool) -> bool {
            !quiesced && world_before.is_some() && self.world == world_before
        }
        fn prepared_idler(&self) -> Option<InGameIdler> {
            self.prepared
        }
        fn local_command_queue_nonempty(&self, _: usize) -> bool {
            self.queue_before_frame
        }
        fn enter_mid_day_flags(&mut self, world: Option<World>) -> MidDayYieldState {
            self.events.push("enter_mid_day_flags");
            MidDayYieldState { world, saved_rand: 0, saved_daily: 1 }
        }
        fn restore_mid_day_flags_for_resume(&mut self, _: MidDayYieldState) {
            self.events.push("restore_mid_day_resume");
        }
        fn restore_mid_day_flags_for_quiesce(&mut self, _: MidDayYieldState) {
            self.events.push("restore_mid_day_quiesce");
        }
        fn restore_random_forbidden(&mut self, _: u8) {
            self.events.push("restore_random_forbidden");
        }
        fn run_ingame_frame(&mut self, idler: InGameIdler, is_normal: u8) {
            self.events.push(if is_normal == 1 { "orig_full" } else { "orig_l2" });
            if is_normal == 1 && self.turn.should_skip_session_update() {
                self.events.push("skipped_session_update");
            }
            if is_normal == 1 {
                self.queue_before_frame = self.queue_nonempty;
            }
            if self.trigger_autosave {
                match self.turn.on_autosave_check(|| true) {
                    AutosaveCheckAction::DeferMidDay => self.events.push("autosave_deferred_mid_day"),
                    AutosaveCheckAction::Offloaded => self.events.push("autosave_offloaded"),
                    AutosaveCheckAction::RunInline => self.events.push("autosave_inline"),
                }
            }
            if self.quiesce_inside_frame {
                self.turn.quiesce(self, true, true);
                return;
            }
            if let Some(p) = self.paused_after {
                self.paused_before = p;
            }
            if self.turn.should_stage_draw() && self.stage_succeeds {
                self.prepared = Some(idler);
                self.turn.record_staged_draw(idler);
                self.events.push("staged");
            } else {
                self.prepared = None;
                self.events.push("inline_draw");
            }
        }
        fn run_session_update_sync(&mut self, _: SimJob) {
            self.events.push("session_update_sync");
        }
        fn poll_save_data(&mut self) {
            self.events.push("poll_save_data");
        }
        fn run_autosave_sync(&mut self) {
            self.events.push("autosave_sync_fallback");
        }
        fn read_gui_input_hints(&self) -> GuiHintsSnapshot {
            self.hints
        }
        fn complete_prepared_full_frame(&mut self) {
            self.events.push("complete_prepared_full_frame");
        }
        fn end_main_turn(&mut self, turn: MainWorldTurn, dispatch: Option<SimJob>) {
            self.dispatched = dispatch;
            self.events.push(match turn {
                MainWorldTurn::Idle => "end_turn_idle",
                MainWorldTurn::YieldedInDay => "end_turn_yielded",
                _ => "end_turn_other",
            });
        }
        fn draw_staged_full(&mut self, _: InGameIdler, _: Instant) {
            self.events.push("draw_staged_full");
        }
        fn quiesce_gate(&mut self, _: bool) {
            self.events.push("quiesce_gate");
        }
        fn cleanup_after_quiesce(&mut self, _: bool, deferred: DeferredCleanup) {
            self.prepared = None;
            self.events.push(match deferred {
                DeferredCleanup::Keep => "cleanup_after_quiesce_keep",
                DeferredCleanup::Drain => "cleanup_after_quiesce",
                DeferredCleanup::Discard => "cleanup_after_quiesce_discard",
            });
        }
    }

    fn test_idler() -> InGameIdler {
        InGameIdler::from_addr(0x900).unwrap()
    }

    fn config(limit: FrameRateLimit, display_hz: u32) -> FrameRateConfig {
        let cfg = FrameRateConfig::new();
        cfg.set_limit(limit, display_hz);
        cfg
    }

    #[test]
    fn idle_full_turn_stages_dispatches_session_update_and_draws_concurrently() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&turn, t0);
        turn.run_idle_full(&mut host, &cfg, test_idler());
        assert_eq!(host.dispatched, Some(SimJob { app: 0x10, session: 0x20, run_autosave: false, run_session_update: true }));
        assert_eq!(
            host.events,
            ["replay_deferred", "orig_full", "skipped_session_update", "staged", "complete_prepared_full_frame", "end_turn_idle", "draw_staged_full"]
        );
        assert!(!turn.should_skip_session_update());
        assert!(!turn.recording_icons());
    }

    #[test]
    fn idle_full_turn_runs_skipped_session_update_synchronously_when_staging_fails() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&turn, t0);
        host.stage_succeeds = false;
        turn.run_idle_full(&mut host, &cfg, test_idler());
        assert_eq!(host.dispatched, None);
        assert_eq!(host.events, ["replay_deferred", "orig_full", "skipped_session_update", "inline_draw", "session_update_sync", "end_turn_idle"]);
    }

    #[test]
    fn idle_full_turn_offloads_local_autosave_without_bundling_and_falls_back_on_pause() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&turn, t0);
        host.trigger_autosave = true;
        turn.run_idle_full(&mut host, &cfg, test_idler());
        assert_eq!(host.dispatched, Some(SimJob { app: 0x10, session: 0x20, run_autosave: true, run_session_update: false }));
        assert!(host.events.contains(&"autosave_offloaded"));
        assert!(host.events.contains(&"poll_save_data"));
        assert!(!host.events.contains(&"autosave_sync_fallback"));

        let mut paused_host = MockHost::new(&turn, t0);
        paused_host.trigger_autosave = true;
        paused_host.paused_after = Some(true);
        turn.run_idle_full(&mut paused_host, &cfg, test_idler());
        assert_eq!(paused_host.dispatched, None);
        assert!(paused_host.events.contains(&"autosave_offloaded"));
        assert!(paused_host.events.contains(&"autosave_sync_fallback"));
    }

    #[test]
    fn idle_full_turn_drains_preexisting_queue_before_running_next_ingame_frame() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&turn, t0);
        host.trigger_autosave = true;
        turn.run_idle_full(&mut host, &cfg, test_idler());
        assert_eq!(host.dispatched, Some(SimJob { app: 0x10, session: 0x20, run_autosave: true, run_session_update: false }));
        assert!(host.queue_before_frame);

        host.trigger_autosave = false;
        host.dispatched = None;
        host.events.clear();
        turn.run_idle_full(&mut host, &cfg, test_idler());
        assert_eq!(host.dispatched, Some(SimJob { app: 0x10, session: 0x20, run_autosave: false, run_session_update: true }));
        assert_eq!(host.events, ["replay_deferred", "end_turn_idle"]);

        host.dispatched = None;
        host.events.clear();
        turn.run_idle_full(&mut host, &cfg, test_idler());
        assert!(host.events.contains(&"orig_full"));
    }

    #[test]
    fn l2_yielded_turn_defers_autosave_and_handles_nested_quiesce_without_touching_stale_world() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);
        let mut host = MockHost::new(&turn, t0);
        host.trigger_autosave = true;
        turn.run_l2_yielded(&mut host, &cfg, test_idler());
        assert_eq!(
            host.events,
            [
                "enter_mid_day_flags",
                "replay_deferred",
                "orig_l2",
                "autosave_deferred_mid_day",
                "staged",
                "restore_mid_day_resume",
                "end_turn_yielded",
                "draw_staged_full"
            ]
        );

        let mut quiesced_host = MockHost::new(&turn, t0);
        quiesced_host.quiesce_inside_frame = true;
        turn.run_l2_yielded(&mut quiesced_host, &cfg, test_idler());
        assert_eq!(
            quiesced_host.events,
            [
                "enter_mid_day_flags",
                "replay_deferred",
                "orig_l2",
                "restore_mid_day_quiesce",
                "quiesce_gate",
                "restore_random_forbidden",
                "cleanup_after_quiesce"
            ]
        );
    }

    #[test]
    fn l1_unlimited_held_back_by_crossing_paces_at_display_refresh_after_releasing_locks() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Unlimited, 144);
        let mut host = MockHost::new(&turn, t0);
        host.display_hz = 100;
        host.next_turn = MainWorldTurn::BusySkip;
        host.crossing_held = Some(7);

        // Turn 1: held back -> resets camera dt, skips camera advance and draw,
        // drops L1 presentation locks, and advances pacing under display refresh
        // even when limit is Unlimited.
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.last_begin, Some((false, Some(L2_YIELD_MAX_WAIT))));
        assert!(host.wait_calls.is_empty());
        assert_eq!(host.display_queries.get(), 1);
        assert_eq!(host.last_live_hit_test.get(), Some(false));
        assert_eq!(host.events, ["acquire_l1_locks", "reset_camera_dt", "skip_l1_held", "release_l1_locks"]);
        assert!(host.camera_suppress_calls.is_empty(), "held-back L1 turn must not advance camera invisibly");

        // Turn 2 (1 ms later, still held back): must sleep interruptibly until the 10 ms display deadline.
        host.events.clear();
        host.clock = t0 + Duration::from_millis(1);
        host.wait_result = DeadlineWake::MessageArrived;
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.wait_calls.len(), 1);
        assert_eq!(host.wait_calls[0].0, t0 + Duration::from_millis(10));
        assert_eq!(host.wait_calls[0].1, MsgWakeMode::AllInput);
        assert!(!host.events.contains(&"acquire_l1_locks"), "MessageArrived wake must skip draw immediately");

        // Turn 3 (2 s later, display refresh cache expired): refreshes display rate outside locks.
        host.events.clear();
        host.wait_calls.clear();
        host.clock = t0 + Duration::from_secs(2);
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.display_queries.get(), 2);
        assert_eq!(host.events, ["acquire_l1_locks", "reset_camera_dt", "skip_l1_held", "release_l1_locks"]);
    }

    #[test]
    fn busy_skip_bails_before_camera_when_l2_arrives_and_hover_uses_short_wait() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 60);

        // BusySkip with pending GUI wheel escalates to L2 and bails BEFORE stepping camera.
        let mut host = MockHost::new(&turn, t0);
        host.next_turn = MainWorldTurn::BusySkip;
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: true, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.events, ["acquire_l1_locks", "request_l2_input", "release_l1_locks"]);
        assert!(host.camera_suppress_calls.is_empty(), "bailing L1 turn must not step camera");

        // YieldWaitFallback: skips initial pacing and draws L1 with suppressed events.
        let mut fallback = MockHost::new(&turn, t0);
        fallback.next_turn = MainWorldTurn::YieldWaitFallback;
        fallback.l2_pending = true;
        fallback.camera_state = host.camera_state;
        turn.run_main_turn(&mut fallback, &cfg, test_idler());
        assert_eq!(fallback.last_begin, Some((true, Some(L2_YIELD_MAX_WAIT))));
        assert!(fallback.wait_calls.is_empty());
        assert_eq!(fallback.events, ["acquire_l1_locks", "request_l2_input", "camera_l1_suppressed", "draw_l1", "release_l1_locks"]);

        // Best-effort hover L2 uses the shorter L2_HOVER_MAX_WAIT budget and
        // falls back cleanly to paced BusySkip without re-latching l2_pending.
        let mut hover = MockHost::new(&turn, t0);
        hover.hover_l2_pending = true;
        hover.next_turn = MainWorldTurn::BusySkip;
        turn.run_main_turn(&mut hover, &cfg, test_idler());
        assert_eq!(hover.last_hover_wait, Some(L2_HOVER_MAX_WAIT));
        assert_eq!(hover.last_begin, None);
        assert!(!hover.l2_pending);
        assert!(!hover.hover_l2_pending);
    }

    #[test]
    fn l1_camera_routing_resets_dt_when_blocked_and_escalates_gui_wheel_and_edit_arrows_to_l2() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Unlimited, 60);

        // 1. Blocked camera resets dt and skips camera_update_l1.
        let mut host = MockHost::new(&turn, t0);
        host.next_turn = MainWorldTurn::BusySkip;
        host.camera_state = Some(L1CameraState { camera_blocked: true, gui_blocks_wheel: false, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert!(host.events.contains(&"reset_camera_dt"));
        assert!(host.camera_suppress_calls.is_empty());

        // 2. Refresh hints at (100, 100), move cursor >= 4 px, then send wheel:
        //    - When live hit-test says cursor is still on open map (`gui_blocks_wheel == false`),
        //      BusySkip zooms immediately on L1 without requesting L2.
        host.events.clear();
        host.next_turn = MainWorldTurn::Idle;
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(
            turn.on_forwarded_input(ForwardedInput {
                message: WM_MOUSEMOVE,
                wparam: 0,
                lparam: (100 << 16) | 120,
                wheel_cursor: None,
                prepared_active: true,
                sim_can_yield: true,
                now: t0,
            }),
            L2Request::None
        );
        host.events.clear();
        host.next_turn = MainWorldTurn::BusySkip;
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: false, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.last_live_hit_test.get(), Some(true));
        assert_eq!(host.camera_suppress_calls, [false]);
        assert!(!host.events.contains(&"request_l2_input"));
        assert!(host.events.contains(&"draw_l1"));

        // 3. When live hit-test detects a wheel-blocking GUI element:
        //    - BusySkip requests L2 and bails immediately without moving camera or drawing L1;
        //    - YieldWaitFallback requests L2, suppresses camera events, and still draws L1.
        host.events.clear();
        host.camera_suppress_calls.clear();
        host.l2_pending = false;
        host.next_turn = MainWorldTurn::BusySkip;
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: true, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert!(host.events.contains(&"request_l2_input"));
        assert!(host.camera_suppress_calls.is_empty(), "BusySkip bailing for GUI wheel must not step camera");
        assert!(!host.events.contains(&"draw_l1"));

        host.events.clear();
        host.camera_suppress_calls.clear();
        host.next_turn = MainWorldTurn::YieldWaitFallback;
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.camera_suppress_calls, [true]);
        assert!(host.events.contains(&"request_l2_input"));
        assert!(host.events.contains(&"draw_l1"));

        // 4. Held-back crossing with pending wheel resets camera dt and escalates to L2 without stepping camera.
        host.events.clear();
        host.camera_suppress_calls.clear();
        host.l2_pending = false;
        host.next_turn = MainWorldTurn::BusySkip;
        host.crossing_held = Some(0x1234);
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: true, edit_box_focused: false, has_wheel: true, has_arrow: false });
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.last_live_hit_test.get(), Some(false));
        assert!(host.events.contains(&"reset_camera_dt"));
        assert!(host.events.contains(&"request_l2_input"));
        assert!(host.camera_suppress_calls.is_empty());

        // 5. Arrow key with focused edit box suppresses camera events and requests L2 on YieldWaitFallback.
        host.crossing_held = None;
        host.events.clear();
        host.camera_suppress_calls.clear();
        host.next_turn = MainWorldTurn::YieldWaitFallback;
        host.camera_state = Some(L1CameraState { camera_blocked: false, gui_blocks_wheel: false, edit_box_focused: true, has_wheel: false, has_arrow: true });
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.camera_suppress_calls, [true]);
        assert!(host.events.contains(&"request_l2_input"));
    }

    #[test]
    fn main_turn_without_staged_frame_requests_world_with_no_max_wait() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Display, 120);
        let mut host = MockHost::new(&turn, t0);
        host.staged_active = false;
        host.next_turn = MainWorldTurn::Idle;

        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert_eq!(host.last_begin, Some((true, None)));
        assert_eq!(host.events.first(), Some(&"acquire_pres"));
        assert_eq!(host.events.last(), Some(&"release_pres"));
    }

    #[test]
    fn finish_stop_discards_deferred_queue_instead_of_replaying_ui() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let mut host = MockHost::new(&turn, t0);
        turn.finish_stop(&mut host, true);
        assert_eq!(host.events, ["cleanup_after_quiesce_discard"]);
    }

    #[test]
    fn idle_full_skips_redundant_gpu_draw_during_fast_days_without_throttling_dispatch() {
        let t0 = Instant::now();
        let turn = FrameTurnCoordinator::new(t0);
        let cfg = config(FrameRateLimit::Hz(60), 144);
        let mut host = MockHost::new(&turn, t0);
        host.vsync_active = false;
        host.display_hz = 144;
        host.next_turn = MainWorldTurn::Idle;

        // First day boundary draws and advances next_l1 by 1/60 s (~16.67 ms).
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert!(host.dispatched.is_some());
        assert!(host.events.contains(&"draw_staged_full"));

        // Second day finishes 3 ms later (< 16.67 ms): dispatches next day and
        // completes safe point, but skips redundant GPU draw.
        host.clock = t0 + Duration::from_millis(3);
        host.queue_before_frame = false;
        host.events.clear();
        host.dispatched = None;
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert!(host.dispatched.is_some());
        assert!(host.events.contains(&"complete_prepared_full_frame"));
        assert!(!host.events.contains(&"draw_staged_full"));

        // Active screenshot forces presenting even before the deadline.
        host.clock = t0 + Duration::from_millis(6);
        host.queue_before_frame = false;
        host.screenshot_active = true;
        host.events.clear();
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert!(host.events.contains(&"draw_staged_full"));

        // Pausing forces presenting immediately even before the deadline.
        host.clock = t0 + Duration::from_millis(9);
        host.queue_before_frame = false;
        host.screenshot_active = false;
        host.paused_after = Some(true);
        host.events.clear();
        turn.run_main_turn(&mut host, &cfg, test_idler());
        assert!(host.events.contains(&"draw_staged_full"));
    }
}
