//! Unified two-thread synchronization gate (`TwoThreadGate`) for single-player
//! off-main-thread simulation (ADR simulation-runs-off-the-main-thread).
//!
//! Owns both mutually exclusive world ownership (`WorldGate` state) and the
//! fair presentation lock (GLOSSARY: presentation lock) in one module so the
//! global lock order `WorldLock -> PresentationLock -> GameLock` is enforced
//! structurally by the module's interface rather than by caller convention:
//!
//! - In `Idle`, the OS main thread takes the world turn immediately with zero
//!   waiting (paused sessions, day-boundary UI updates, safe points).
//! - In `Running`, the simulation thread owns the world lock while executing
//!   `CSession::Update` (`0x14ca360` -> `CWorld::DailyUpdate` `0x758430`) or an
//!   offloaded local autosave (`0x5cbb00`). Without discrete L2 input, the OS
//!   main thread skips the world lock and runs L1 presentation-only frames.
//! - When discrete L2 input arrives, the OS main thread sets `yield_requested`
//!   and waits up to `max_wait` for the simulation thread to reach its next
//!   `0x769ea0` safe point (`sim_frame_check`) or finish the day.
//! - `sim_frame_check()` atomically releases any crossing presentation lock
//!   before parking in `Yielded`, and `sim_finish_job()` releases any remaining
//!   crossing lock before returning to `Idle`.
//! - `quiesce(on_main)` and `stop(on_main)` automatically suspend any held
//!   main-thread presentation lock while waiting for `WorldGate` and restore it
//!   on return, making `PresentationLock -> WorldGate` AB-BA deadlocks
//!   unreachable through this interface.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// One simulation turn dispatched from the OS main thread to the simulation
/// thread: runs a deferred local autosave (`0x5cbb00`) or
/// `CSession::Update(session)` with the `0x20f810` callback and
/// random-forbidden guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SimJob {
    pub(super) app: usize,
    pub(super) session: usize,
    pub(super) run_autosave: bool,
    pub(super) run_session_update: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SimPhase {
    /// Simulation thread is waiting for a job; OS main thread may take the
    /// world turn immediately.
    Idle,
    /// Simulation thread holds the world lock running a session update / day
    /// or local autosave.
    Running,
    /// Simulation thread parked at a `0x769ea0` safe point and lent the world
    /// lock to the OS main thread for one `is_normal = 0` frame.
    Yielded,
    /// Shutdown requested; no more jobs will run.
    Stopped,
}

/// Outcome of the OS main thread attempting to start a frame turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MainWorldTurn {
    /// Simulation is idle (or stopped); main thread owns the world lock for a
    /// full day-boundary or paused frame (`is_normal = 1`).
    Idle,
    /// Simulation parked inside a day at `0x769ea0`; main thread owns the
    /// world lock for one `is_normal = 0` L2 input/UI frame.
    YieldedInDay,
    /// Simulation is running and no L2 yield was requested; main thread does
    /// not hold the world lock and should run an L1 presentation-only frame.
    BusySkip,
    /// L2 input requested a yield, but the simulation thread is inside a long
    /// non-yielding section (such as a local autosave or heavy AI stage) past
    /// the single-frame wait budget: `yield_requested` is cleared while
    /// `l2_pending` stays latched so the OS main thread renders one L1 frame
    /// and pumps Win32 messages before retrying.
    YieldWaitFallback,
}

struct WorldState {
    phase: SimPhase,
    main_holds_world: bool,
    pending_job: Option<SimJob>,
    quiescing: bool,
    yields: u64,
    yield_wait_us: u64,
}

impl WorldState {
    const fn new() -> Self {
        Self { phase: SimPhase::Idle, main_holds_world: false, pending_job: None, quiescing: false, yields: 0, yield_wait_us: 0 }
    }
}

/// Fair ticket lock backing the presentation lock.
struct Tickets {
    tickets: Mutex<(u64, u64)>,
    turn: Condvar,
}

impl Tickets {
    const fn new() -> Self {
        Self { tickets: Mutex::new((0, 0)), turn: Condvar::new() }
    }

    fn take(&self) -> Duration {
        let began = Instant::now();
        let mut t = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        let mine = t.0;
        t.0 += 1;
        while t.1 != mine {
            t = self.turn.wait(t).unwrap_or_else(|e| e.into_inner());
        }
        began.elapsed()
    }

    fn give(&self) {
        let mut t = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        t.1 += 1;
        self.turn.notify_all();
    }
}

/// Simulation thread's presentation-lock ownership state.
struct SimPresentation {
    holds: bool,
    in_job: bool,
    crossing: bool,
}

impl SimPresentation {
    const fn new() -> Self {
        Self { holds: false, in_job: false, crossing: false }
    }
}

/// OS main thread's re-entrant presentation-lock ownership state.
struct MainPresentation {
    depth: u32,
    held: bool,
}

impl MainPresentation {
    const fn new() -> Self {
        Self { depth: 0, held: false }
    }
}

/// RAII guard holding the presentation lock on the OS main thread with
/// re-entrant depth tracking so inner drains/quiesces never release an outer
/// turn's lock.
pub(super) struct PresentationGuard<'a> {
    gate: &'a TwoThreadGate,
}

impl Drop for PresentationGuard<'_> {
    fn drop(&mut self) {
        self.gate.end_main_presentation_turn();
    }
}

/// Outcome of a simulation-side presentation crossing attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SimCrossing {
    /// Presentation lock was newly acquired for this simulation stretch.
    Acquired,
    /// Simulation side already held the presentation lock.
    AlreadyHeld,
    /// Simulation is not actively executing a job (`Idle`, `Yielded`, or `Stopped`).
    NotInJob,
}

/// Coordinates exclusive world ownership, cooperative mid-day yielding, and
/// the fair presentation lock between the OS main thread and the dedicated
/// simulation thread.
pub(super) struct TwoThreadGate {
    /// Fast-path atomic checked at every `0x769ea0` call on the simulation
    /// thread so uncontended days pay only one atomic load per phase.
    yield_requested: AtomicBool,
    /// Latched whenever discrete L2 input arrives while simulation may run.
    l2_pending: AtomicBool,
    /// Best-effort hover L2 refresh requested by bare cursor motion during long
    /// yieldable simulation days; never re-latches on timeout so a non-yielding
    /// stretch cannot cause repeated main-thread stalls or bypass FPS pacing.
    hover_l2_pending: AtomicBool,
    /// Manual-reset Win32 event signaled whenever `phase` is `Idle` or
    /// `Stopped` (and reset when a `SimJob` is dispatched), allowing the OS
    /// main thread's L1 pacing wait (`MsgWaitForMultipleObjectsEx`) to wake
    /// immediately at day boundaries with zero polling lag.
    idle_event: OnceLock<isize>,
    world: Mutex<WorldState>,
    world_cv: Condvar,
    tickets: Tickets,
    sim_pres: Mutex<SimPresentation>,
    main_pres: Mutex<MainPresentation>,
    sim_holds: AtomicBool,
    /// Lock-free mirror of `matches!(world.phase, Running | Yielded) || world.pending_job.is_some()`.
    sim_busy: AtomicBool,
    sim_running: AtomicBool,
    /// Whether the currently dispatched `SimJob` executes `CSession::Update`
    /// (`0x769ea0` cooperative yield points) rather than a non-yielding
    /// offloaded local autosave (`0x5cbb00`).
    sim_can_yield: AtomicBool,
    main_holds: AtomicBool,
    sim_waited_us: AtomicU64,
    draw_waited_us: AtomicU64,
}

impl TwoThreadGate {
    pub(super) const fn new() -> Self {
        Self {
            yield_requested: AtomicBool::new(false),
            l2_pending: AtomicBool::new(false),
            hover_l2_pending: AtomicBool::new(false),
            idle_event: OnceLock::new(),
            world: Mutex::new(WorldState::new()),
            world_cv: Condvar::new(),
            tickets: Tickets::new(),
            sim_pres: Mutex::new(SimPresentation::new()),
            main_pres: Mutex::new(MainPresentation::new()),
            sim_holds: AtomicBool::new(false),
            sim_busy: AtomicBool::new(false),
            sim_running: AtomicBool::new(false),
            sim_can_yield: AtomicBool::new(false),
            main_holds: AtomicBool::new(false),
            sim_waited_us: AtomicU64::new(0),
            draw_waited_us: AtomicU64::new(0),
        }
    }

    // -------------------------------------------------------------------------
    // World ownership & cooperative L2 yielding
    // -------------------------------------------------------------------------

    /// Returns the manual-reset Win32 event handle signaled while simulation is
    /// `Idle` or `Stopped`, creating it lazily on first use under `self.world`
    /// so its initial signaled state cannot race with a concurrent transition.
    pub(super) fn idle_event_handle(&self) -> isize {
        if let Some(&handle) = self.idle_event.get() {
            return handle;
        }
        let g = self.world.lock().unwrap_or_else(|e| e.into_inner());
        let idle = !matches!(g.phase, SimPhase::Running | SimPhase::Yielded) && g.pending_job.is_none();
        *self.idle_event.get_or_init(|| {
            use windows_sys::Win32::System::Threading::CreateEventW;
            unsafe { CreateEventW(std::ptr::null(), 1, i32::from(idle), std::ptr::null()) as isize }
        })
    }

    fn set_idle_event(&self, signaled: bool) {
        if let Some(&handle) = self.idle_event.get() {
            if handle != 0 {
                use windows_sys::Win32::System::Threading::{ResetEvent, SetEvent};
                unsafe {
                    if signaled {
                        let _ = SetEvent(handle as _);
                    } else {
                        let _ = ResetEvent(handle as _);
                    }
                }
            }
        }
    }

    /// Marks discrete L2 input pending so the OS main thread will request a
    /// cooperative yield on its next frame if simulation is running.
    pub(super) fn request_l2_input(&self) {
        self.l2_pending.store(true, Ordering::Release);
    }

    /// Consumes whether discrete L2 input is currently pending.
    pub(super) fn take_l2_pending(&self) -> bool {
        self.l2_pending.swap(false, Ordering::AcqRel)
    }

    /// Peeks whether discrete L2 input is pending without clearing it.
    pub(super) fn has_l2_pending(&self) -> bool {
        self.l2_pending.load(Ordering::Acquire)
    }

    /// Requests a single best-effort hover L2 yield (non-relatching on timeout).
    pub(super) fn request_hover_l2(&self) {
        self.hover_l2_pending.store(true, Ordering::Release);
    }

    /// Consumes whether a best-effort hover L2 refresh is pending.
    pub(super) fn take_hover_l2_pending(&self) -> bool {
        self.hover_l2_pending.swap(false, Ordering::AcqRel)
    }

    /// Whether the simulation thread is currently executing or parked mid-day
    /// (i.e. `0x14ca360` / `0x758430` / `0x5cbb00` is live on its stack).
    pub(super) fn is_sim_busy(&self) -> bool {
        self.sim_busy.load(Ordering::Acquire)
    }

    /// Lock-free check for whether the simulation thread is actively executing
    /// a yieldable `CSession::Update` turn (false when idle, parked in
    /// `Yielded`, finishing a job, or running a non-yielding offloaded autosave).
    pub(super) fn sim_can_yield(&self) -> bool {
        self.sim_running.load(Ordering::Acquire) && self.sim_can_yield.load(Ordering::Acquire)
    }

    /// OS main thread: attempts to begin a frame turn.
    ///
    /// - If `need_world` is `false` and simulation is `Running`, returns
    ///   `MainWorldTurn::BusySkip` immediately without blocking.
    /// - If `need_world` is `true` and simulation is `Running`, raises
    ///   `yield_requested` and waits up to `max_wait` (or indefinitely when
    ///   `None`) until the simulation thread parks in `Yielded` or finishes
    ///   back to `Idle`. On timeout, clears `yield_requested` and re-latches
    ///   `l2_pending`, returning `MainWorldTurn::YieldWaitFallback` so L1
    ///   rendering and Win32 message pumping never freeze during a long
    ///   autosave or AI stage.
    pub(super) fn begin_main_turn(&self, need_world: bool, max_wait: Option<Duration>) -> MainWorldTurn {
        self.begin_turn_with(need_world, max_wait, true)
    }

    /// OS main thread: attempts a best-effort hover L2 yield up to `max_wait`.
    /// On timeout, clears `yield_requested` without re-latching `l2_pending`
    /// and returns `MainWorldTurn::BusySkip` so normal L1 pacing runs cleanly.
    pub(super) fn begin_hover_turn(&self, max_wait: Duration) -> MainWorldTurn {
        self.begin_turn_with(true, Some(max_wait), false)
    }

    fn begin_turn_with(&self, need_world: bool, max_wait: Option<Duration>, relatch_on_timeout: bool) -> MainWorldTurn {
        let mut g = self.world.lock().unwrap_or_else(|e| e.into_inner());
        if g.phase == SimPhase::Running && !need_world {
            return MainWorldTurn::BusySkip;
        }
        if g.phase == SimPhase::Running && need_world {
            if !relatch_on_timeout && !self.sim_can_yield.load(Ordering::Acquire) {
                return MainWorldTurn::BusySkip;
            }
            let began = Instant::now();
            self.yield_requested.store(true, Ordering::Release);
            while g.phase == SimPhase::Running {
                match max_wait {
                    Some(limit) => {
                        let Some(remaining) = limit.checked_sub(began.elapsed()) else {
                            break;
                        };
                        if remaining.is_zero() {
                            break;
                        }
                        let (guard, timeout) = self.world_cv.wait_timeout(g, remaining).unwrap_or_else(|e| e.into_inner());
                        g = guard;
                        if timeout.timed_out() {
                            break;
                        }
                    }
                    None => {
                        g = self.world_cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
            if g.phase == SimPhase::Running {
                self.yield_requested.store(false, Ordering::Release);
                if relatch_on_timeout {
                    self.l2_pending.store(true, Ordering::Release);
                    return MainWorldTurn::YieldWaitFallback;
                }
                return MainWorldTurn::BusySkip;
            }
            self.yield_requested.store(false, Ordering::Release);
            let waited_us = began.elapsed().as_micros() as u64;
            if g.phase == SimPhase::Yielded {
                g.yields += 1;
                g.yield_wait_us += waited_us;
            }
        } else if g.phase == SimPhase::Yielded {
            self.yield_requested.store(false, Ordering::Release);
        }
        g.main_holds_world = true;
        match g.phase {
            SimPhase::Yielded => MainWorldTurn::YieldedInDay,
            SimPhase::Idle | SimPhase::Stopped => MainWorldTurn::Idle,
            SimPhase::Running => unreachable!("loop exited while simulation still running"),
        }
    }

    /// OS main thread: releases the world lock taken by [`begin_main_turn`].
    ///
    /// - From `YieldedInDay`: wakes the parked simulation thread to finish the
    ///   current day (`dispatch` must be `None`).
    /// - From `Idle`: optionally dispatches `SimJob` to start the next job on
    ///   the simulation thread.
    pub(super) fn end_main_turn(&self, turn: MainWorldTurn, dispatch: Option<SimJob>) {
        let mut g = self.world.lock().unwrap_or_else(|e| e.into_inner());
        g.main_holds_world = false;
        match turn {
            MainWorldTurn::BusySkip | MainWorldTurn::YieldWaitFallback => return,
            MainWorldTurn::YieldedInDay => {
                debug_assert!(dispatch.is_none(), "cannot dispatch a new job while a day is yielded");
                if g.phase == SimPhase::Yielded {
                    g.phase = SimPhase::Running;
                }
            }
            MainWorldTurn::Idle => {
                if let Some(job) = dispatch {
                    if g.phase == SimPhase::Idle && !g.quiescing {
                        g.pending_job = Some(job);
                        g.phase = SimPhase::Running;
                        self.sim_busy.store(true, Ordering::Release);
                        self.sim_can_yield.store(job.run_session_update && !job.run_autosave, Ordering::Release);
                        self.set_idle_event(false);
                    }
                }
            }
        }
        self.world_cv.notify_all();
    }

    /// Waits until any in-flight simulation day or autosave completes all the
    /// way back to `Idle` (never stopping mid-day in `Yielded`).
    ///
    /// When `on_main` is true, automatically suspends any held main-thread
    /// presentation lock across the world wait and re-acquires it on return,
    /// preserving the global lock order `WorldLock -> PresentationLock`.
    pub(super) fn quiesce(&self, on_main: bool) {
        self.with_main_presentation_suspended(on_main, || {
            let mut g = self.world.lock().unwrap_or_else(|e| e.into_inner());
            if g.phase == SimPhase::Idle || g.phase == SimPhase::Stopped {
                g.pending_job = None;
                return;
            }
            g.quiescing = true;
            self.yield_requested.store(false, Ordering::Release);
            if g.phase == SimPhase::Yielded {
                g.main_holds_world = false;
                g.phase = SimPhase::Running;
                self.world_cv.notify_all();
            }
            while g.phase != SimPhase::Idle && g.phase != SimPhase::Stopped {
                g = self.world_cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            g.pending_job = None;
            g.quiescing = false;
            self.sim_busy.store(false, Ordering::Release);
            self.sim_can_yield.store(false, Ordering::Release);
        });
    }

    /// Permanently stops the simulation thread during shutdown after waiting
    /// for any in-flight job to complete.
    ///
    /// Automatically suspends any held main-thread presentation lock when
    /// `on_main` is true.
    pub(super) fn stop(&self, on_main: bool) {
        self.with_main_presentation_suspended(on_main, || {
            let mut g = self.world.lock().unwrap_or_else(|e| e.into_inner());
            g.quiescing = true;
            self.yield_requested.store(false, Ordering::Release);
            if g.phase == SimPhase::Yielded {
                g.main_holds_world = false;
                g.phase = SimPhase::Running;
                self.world_cv.notify_all();
            }
            while g.phase == SimPhase::Running || g.phase == SimPhase::Yielded {
                g = self.world_cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            g.pending_job = None;
            g.phase = SimPhase::Stopped;
            self.sim_busy.store(false, Ordering::Release);
            self.sim_can_yield.store(false, Ordering::Release);
            self.set_idle_event(true);
            self.world_cv.notify_all();
        });
    }

    /// Simulation thread: blocks until a `SimJob` is dispatched or shutdown is
    /// signaled (`None`), arming the simulation side of the presentation lock.
    pub(super) fn sim_take_job(&self) -> Option<SimJob> {
        let mut g = self.world.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(job) = g.pending_job.take() {
                g.phase = SimPhase::Running;
                drop(g);
                let mut sp = self.sim_pres.lock().unwrap_or_else(|e| e.into_inner());
                sp.in_job = true;
                sp.crossing = false;
                self.sim_running.store(true, Ordering::Release);
                return Some(job);
            }
            if g.phase == SimPhase::Stopped {
                return None;
            }
            g = self.world_cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Simulation thread: releases any held crossing presentation lock, marks
    /// the current `SimJob` complete, and returns to `Idle`, waking any waiting
    /// OS main thread.
    pub(super) fn sim_finish_job(&self) {
        {
            let mut sp = self.sim_pres.lock().unwrap_or_else(|e| e.into_inner());
            self.sim_running.store(false, Ordering::Release);
            sp.in_job = false;
            sp.crossing = false;
            if sp.holds {
                sp.holds = false;
                self.give_sim_ticket();
            }
        }
        let mut g = self.world.lock().unwrap_or_else(|e| e.into_inner());
        if g.phase != SimPhase::Stopped {
            g.phase = SimPhase::Idle;
        }
        self.sim_busy.store(false, Ordering::Release);
        self.sim_can_yield.store(false, Ordering::Release);
        self.set_idle_event(true);
        self.world_cv.notify_all();
    }

    /// Simulation thread: releases any held crossing presentation lock and, if
    /// discrete L2 input requested a yield, parks in `Yielded` until the OS
    /// main thread finishes its `is_normal = 0` turn.
    pub(super) fn sim_frame_check(&self) {
        if !self.yield_requested.load(Ordering::Acquire) {
            self.sim_release_crossing();
            return;
        }
        // Disarm simulation crossings and release any presentation lock in one
        // lock acquisition before parking so `WorldLock -> PresentationLock` is
        // never inverted and no simulation-side crossing can acquire a lock
        // while yielded.
        {
            let mut sp = self.sim_pres.lock().unwrap_or_else(|e| e.into_inner());
            self.sim_running.store(false, Ordering::Release);
            sp.in_job = false;
            sp.crossing = false;
            if sp.holds {
                sp.holds = false;
                self.give_sim_ticket();
            }
        }
        {
            let mut g = self.world.lock().unwrap_or_else(|e| e.into_inner());
            if !g.quiescing && g.phase == SimPhase::Running && self.yield_requested.load(Ordering::Acquire) {
                g.phase = SimPhase::Yielded;
                self.world_cv.notify_all();
                while g.phase == SimPhase::Yielded {
                    g = self.world_cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
        let mut sp = self.sim_pres.lock().unwrap_or_else(|e| e.into_inner());
        sp.in_job = true;
        self.sim_running.store(true, Ordering::Release);
    }

    // -------------------------------------------------------------------------
    // Fair presentation lock (simulation & main thread sides)
    // -------------------------------------------------------------------------

    fn take_sim_ticket(&self) {
        let waited = self.tickets.take();
        self.sim_waited_us.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
        self.sim_holds.store(true, Ordering::Release);
    }

    fn give_sim_ticket(&self) {
        self.sim_holds.store(false, Ordering::Release);
        self.tickets.give();
    }

    fn take_draw_ticket(&self) {
        let waited = self.tickets.take();
        self.draw_waited_us.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
        self.main_holds.store(true, Ordering::Release);
    }

    fn give_draw_ticket(&self) {
        self.main_holds.store(false, Ordering::Release);
        self.tickets.give();
    }

    /// Simulation side (the simulation thread or an active fork-join parallel
    /// worker): takes the presentation lock for a crossing or ordered game lock
    /// until the next `sim_frame_check` / `sim_release_crossing` or
    /// `sim_finish_job`.
    pub(super) fn sim_cross_presentation(&self) -> SimCrossing {
        let mut sp = self.sim_pres.lock().unwrap_or_else(|e| e.into_inner());
        if !sp.in_job {
            return SimCrossing::NotInJob;
        }
        if sp.holds {
            return SimCrossing::AlreadyHeld;
        }
        self.take_sim_ticket();
        sp.holds = true;
        sp.crossing = true;
        SimCrossing::Acquired
    }

    /// Simulation thread: releases any held crossing presentation lock without
    /// checking for a cooperative yield (used at `day_ends` and after an
    /// offloaded autosave).
    pub(super) fn sim_release_crossing(&self) {
        if !self.sim_holds.load(Ordering::Acquire) {
            return;
        }
        let mut sp = self.sim_pres.lock().unwrap_or_else(|e| e.into_inner());
        if sp.crossing {
            sp.crossing = false;
            if sp.holds {
                sp.holds = false;
                self.give_sim_ticket();
            }
        }
    }

    /// Lock-free check of whether the simulation thread is actively executing
    /// a `SimJob` (not `Idle`, `Yielded`, or `Stopped`), covering both the
    /// simulation thread itself and any game worker threads running a
    /// fork-join parallel stage (`0x179e90`) dispatched from it.
    pub(super) fn is_sim_running(&self) -> bool {
        self.sim_running.load(Ordering::Acquire)
    }

    /// Lock-free check of whether the simulation thread holds the presentation
    /// lock.
    pub(super) fn sim_holds_presentation(&self) -> bool {
        self.sim_holds.load(Ordering::Acquire)
    }

    /// Lock-free check of whether the OS main thread holds the presentation
    /// lock.
    pub(super) fn main_holds_presentation(&self) -> bool {
        self.main_holds.load(Ordering::Acquire)
    }

    /// OS main thread: acquires the presentation lock for a turn with
    /// re-entrant nesting depth tracking.
    pub(super) fn acquire_presentation(&self) -> PresentationGuard<'_> {
        let need_take = {
            let mut mp = self.main_pres.lock().unwrap_or_else(|e| e.into_inner());
            mp.depth += 1;
            !mp.held
        };
        if need_take {
            self.take_draw_ticket();
            self.main_pres.lock().unwrap_or_else(|e| e.into_inner()).held = true;
        }
        PresentationGuard { gate: self }
    }

    fn end_main_presentation_turn(&self) {
        let should_give = {
            let mut mp = self.main_pres.lock().unwrap_or_else(|e| e.into_inner());
            mp.depth = mp.depth.saturating_sub(1);
            if mp.depth == 0 {
                if mp.held {
                    mp.held = false;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if should_give {
            self.give_draw_ticket();
        }
    }

    fn with_main_presentation_suspended<T>(&self, on_main: bool, f: impl FnOnce() -> T) -> T {
        if !on_main {
            return f();
        }
        let was_held = {
            let mut mp = self.main_pres.lock().unwrap_or_else(|e| e.into_inner());
            if mp.held {
                mp.held = false;
                true
            } else {
                false
            }
        };
        if was_held {
            self.give_draw_ticket();
        }
        struct ResumeGuard<'a> {
            gate: &'a TwoThreadGate,
            was_held: bool,
        }
        impl Drop for ResumeGuard<'_> {
            fn drop(&mut self) {
                if !self.was_held {
                    return;
                }
                let should_take = {
                    let mp = self.gate.main_pres.lock().unwrap_or_else(|e| e.into_inner());
                    mp.depth > 0 && !mp.held
                };
                if should_take {
                    self.gate.take_draw_ticket();
                    self.gate.main_pres.lock().unwrap_or_else(|e| e.into_inner()).held = true;
                }
            }
        }
        let _resume = ResumeGuard { gate: self, was_held };
        f()
    }

    // -------------------------------------------------------------------------
    // Diagnostic telemetry
    // -------------------------------------------------------------------------

    /// Drains periodic yield telemetry `(yield_count, total_wait_duration)`.
    pub(super) fn take_yield_stats(&self) -> (u64, Duration) {
        let mut g = self.world.lock().unwrap_or_else(|e| e.into_inner());
        let yields = std::mem::take(&mut g.yields);
        let wait_us = std::mem::take(&mut g.yield_wait_us);
        (yields, Duration::from_micros(wait_us))
    }

    /// Drains periodic presentation lock waits `(sim_wait_us, main_wait_us)`.
    pub(super) fn swap_presentation_waits(&self) -> (u64, u64) {
        (self.sim_waited_us.swap(0, Ordering::Relaxed), self.draw_waited_us.swap(0, Ordering::Relaxed))
    }
}

impl Drop for TwoThreadGate {
    fn drop(&mut self) {
        if let Some(&handle) = self.idle_event.get() {
            if handle != 0 {
                unsafe {
                    let _ = windows_sys::Win32::Foundation::CloseHandle(handle as _);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Barrier,
    };

    #[test]
    fn busy_skip_does_not_block_when_no_l2_input_requested() {
        let gate = Arc::new(TwoThreadGate::new());
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let idle_event = gate.idle_event_handle();
        assert_ne!(idle_event, 0);

        let g2 = Arc::clone(&gate);
        let e2 = Arc::clone(&entered);
        let r2 = Arc::clone(&release);
        let sim = std::thread::spawn(move || {
            let job = g2.sim_take_job().expect("job");
            assert_eq!(job, SimJob { app: 1, session: 2, run_autosave: false, run_session_update: true });
            e2.wait();
            r2.wait();
            // After `YieldWaitFallback` cleared `yield_requested`, reaching
            // `sim_frame_check` must not park the simulation thread.
            g2.sim_frame_check();
            g2.sim_finish_job();
        });

        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 1, session: 2, run_autosave: false, run_session_update: true }));
        entered.wait();

        assert_eq!(unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(idle_event as _, 0) }, windows_sys::Win32::Foundation::WAIT_TIMEOUT);
        assert_eq!(gate.begin_main_turn(false, None), MainWorldTurn::BusySkip);
        assert!(gate.is_sim_busy());

        // Bounded wait falls back to L1 without stranding the simulation thread.
        assert_eq!(gate.begin_main_turn(true, Some(Duration::from_millis(5))), MainWorldTurn::YieldWaitFallback);
        assert!(gate.has_l2_pending());

        release.wait();
        sim.join().unwrap();
        assert_eq!(unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(idle_event as _, 0) }, windows_sys::Win32::Foundation::WAIT_OBJECT_0);
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, None);
    }

    #[test]
    fn cooperative_yield_releases_crossing_lock_parks_sim_and_resumes() {
        let gate = Arc::new(TwoThreadGate::new());
        let started = Arc::new(Barrier::new(2));
        let sim_step = Arc::new(AtomicUsize::new(0));

        let g2 = Arc::clone(&gate);
        let s2 = Arc::clone(&started);
        let step2 = Arc::clone(&sim_step);
        let sim = std::thread::spawn(move || {
            let _ = g2.sim_take_job().expect("job");
            assert_eq!(g2.sim_cross_presentation(), SimCrossing::Acquired, "first crossing acquires presentation lock");
            assert_eq!(g2.sim_cross_presentation(), SimCrossing::AlreadyHeld, "second crossing reuses held lock");
            assert!(g2.sim_holds_presentation());
            s2.wait();
            while step2.load(Ordering::Acquire) == 0 {
                g2.sim_frame_check();
                assert!(!g2.sim_holds_presentation(), "sim_frame_check must release crossing lock");
                std::thread::yield_now();
            }
            assert_eq!(g2.sim_cross_presentation(), SimCrossing::Acquired);
            g2.sim_finish_job();
            assert!(!g2.sim_holds_presentation(), "sim_finish_job must release crossing lock");
        });

        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 10, session: 20, run_autosave: false, run_session_update: true }));
        started.wait();

        let turn = gate.begin_main_turn(true, None);
        assert_eq!(turn, MainWorldTurn::YieldedInDay);
        // Main thread can acquire the presentation lock while sim is parked.
        {
            let _pres = gate.acquire_presentation();
            assert!(gate.main_holds_presentation());
            assert!(!gate.sim_holds_presentation());
        }
        assert!(!gate.main_holds_presentation());

        sim_step.store(1, Ordering::Release);
        gate.end_main_turn(turn, None);

        gate.quiesce(true);
        sim.join().unwrap();
        let (yields, _) = gate.take_yield_stats();
        assert_eq!(yields, 1);
    }

    #[test]
    fn quiesce_under_held_main_presentation_avoids_ab_ba_deadlock_with_sim_crossing() {
        let gate = Arc::new(TwoThreadGate::new());
        let crossing_attempt = Arc::new(Barrier::new(2));
        let sim_crossed = Arc::new(AtomicBool::new(false));

        let g2 = Arc::clone(&gate);
        let b2 = Arc::clone(&crossing_attempt);
        let crossed2 = Arc::clone(&sim_crossed);
        let sim = std::thread::spawn(move || {
            let _ = g2.sim_take_job().expect("job");
            b2.wait();
            // Blocks until main's `quiesce(true)` suspends its presentation lock.
            assert_eq!(g2.sim_cross_presentation(), SimCrossing::Acquired);
            crossed2.store(true, Ordering::Release);
            g2.sim_finish_job();
        });

        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 1, session: 2, run_autosave: false, run_session_update: true }));

        // Hold nested presentation guards on the OS main thread while sim tries
        // to acquire the presentation lock at a crossing.
        let _outer = gate.acquire_presentation();
        let _inner = gate.acquire_presentation();
        assert!(gate.main_holds_presentation());
        crossing_attempt.wait();
        // Give sim a moment to queue behind main's presentation lock.
        std::thread::sleep(Duration::from_millis(5));

        gate.quiesce(true);
        assert!(sim_crossed.load(Ordering::Acquire), "quiesce must suspend main presentation so sim crossing completes");
        assert!(gate.main_holds_presentation(), "quiesce must restore main presentation for active outer guard");
        assert!(!gate.is_sim_busy());

        drop(_inner);
        assert!(gate.main_holds_presentation(), "inner guard drop must keep outer presentation lock");
        drop(_outer);
        assert!(!gate.main_holds_presentation());

        gate.stop(true);
        sim.join().unwrap();
    }

    #[test]
    fn main_presentation_stays_held_until_outer_guard_drops_and_blocks_sim_crossing() {
        let gate = Arc::new(TwoThreadGate::new());
        let crossing_ready = Arc::new(Barrier::new(2));
        let sim_crossed = Arc::new(AtomicBool::new(false));

        let g2 = Arc::clone(&gate);
        let ready2 = Arc::clone(&crossing_ready);
        let crossed2 = Arc::clone(&sim_crossed);
        let sim = std::thread::spawn(move || {
            let _ = g2.sim_take_job().expect("job");
            ready2.wait();
            assert_eq!(g2.sim_cross_presentation(), SimCrossing::Acquired);
            crossed2.store(true, Ordering::Release);
            g2.sim_finish_job();
        });

        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 1, session: 2, run_autosave: false, run_session_update: true }));

        {
            let _outer = gate.acquire_presentation();
            assert!(gate.main_holds_presentation());
            {
                let _inner = gate.acquire_presentation();
                assert!(gate.main_holds_presentation());
            }
            assert!(gate.main_holds_presentation(), "inner guard drop must keep outer presentation lock");
            crossing_ready.wait();
            // Simulate a Present() (with overlay BeginScene..EndScene) running
            // while the outer presentation guard is held: sim crossings must wait.
            std::thread::sleep(Duration::from_millis(10));
            assert!(!sim_crossed.load(Ordering::Acquire), "sim crossing must wait until main presentation turn ends");
            assert!(gate.main_holds_presentation());
        }
        assert!(!gate.main_holds_presentation());
        gate.stop(true);
        sim.join().unwrap();
        assert!(sim_crossed.load(Ordering::Acquire));
    }

    #[test]
    fn quiesce_and_stop_from_yielded_wake_sim_to_completion() {
        let gate = Arc::new(TwoThreadGate::new());
        let started = Arc::new(Barrier::new(2));
        let done_jobs = Arc::new(AtomicUsize::new(0));

        let g2 = Arc::clone(&gate);
        let s2 = Arc::clone(&started);
        let d2 = Arc::clone(&done_jobs);
        let sim = std::thread::spawn(move || {
            let _ = g2.sim_take_job().expect("job 1");
            s2.wait();
            while d2.load(Ordering::Acquire) == 0 {
                g2.sim_frame_check();
                std::thread::yield_now();
            }
            g2.sim_finish_job();

            let _ = g2.sim_take_job().expect("job 2");
            s2.wait();
            while d2.load(Ordering::Acquire) == 1 {
                g2.sim_frame_check();
                std::thread::yield_now();
            }
            g2.sim_finish_job();
            assert!(g2.sim_take_job().is_none(), "stopped gate must return None");
        });

        // Job 1: quiesce(true) from Yielded resumes sim to Idle.
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 1, session: 1, run_autosave: false, run_session_update: true }));
        started.wait();
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::YieldedInDay);
        done_jobs.store(1, Ordering::Release);
        gate.quiesce(true);
        assert!(!gate.is_sim_busy());

        // Job 2: stop(true) from Yielded wakes, finishes day, and transitions to Stopped.
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 2, session: 2, run_autosave: false, run_session_update: true }));
        started.wait();
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::YieldedInDay);
        done_jobs.store(2, Ordering::Release);
        gate.stop(true);
        sim.join().unwrap();
    }

    #[test]
    fn bounded_wait_finishing_to_idle_does_not_count_yield_and_lazy_event_reflects_running() {
        let gate = Arc::new(TwoThreadGate::new());
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let g2 = Arc::clone(&gate);
        let e2 = Arc::clone(&entered);
        let r2 = Arc::clone(&release);
        let sim = std::thread::spawn(move || {
            let _ = g2.sim_take_job().expect("job");
            e2.wait();
            r2.wait();
            g2.sim_finish_job();
        });

        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 5, session: 6, run_autosave: false, run_session_update: true }));
        entered.wait();

        // Lazily creating the idle event while Running must start unsignaled.
        let idle_event = gate.idle_event_handle();
        assert_ne!(idle_event, 0);
        assert_eq!(unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(idle_event as _, 0) }, windows_sys::Win32::Foundation::WAIT_TIMEOUT);

        release.wait();
        let turn = gate.begin_main_turn(true, Some(Duration::from_secs(1)));
        assert_eq!(turn, MainWorldTurn::Idle);
        let (yields, _) = gate.take_yield_stats();
        assert_eq!(yields, 0);

        gate.end_main_turn(turn, None);
        gate.stop(true);
        // Dispatch after stop must be ignored.
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 7, session: 8, run_autosave: false, run_session_update: true }));
        assert!(!gate.is_sim_busy());
        sim.join().unwrap();
    }

    #[test]
    fn worker_thread_crossing_serializes_disarms_on_yield_and_rearms_after_resume() {
        let gate = Arc::new(TwoThreadGate::new());
        assert!(!gate.is_sim_running());
        assert_eq!(gate.sim_cross_presentation(), SimCrossing::NotInJob);
        let workers_ready = Arc::new(Barrier::new(3));
        let worker_done = Arc::new(AtomicBool::new(false));
        let allow_finish = Arc::new(AtomicBool::new(false));
        let post_yield_acquired = Arc::new(AtomicBool::new(false));

        let g_sim = Arc::clone(&gate);
        let ready_sim = Arc::clone(&workers_ready);
        let done_sim = Arc::clone(&worker_done);
        let finish_sim = Arc::clone(&allow_finish);
        let resumed_sim = Arc::clone(&post_yield_acquired);
        let sim = std::thread::spawn(move || {
            let _ = g_sim.sim_take_job().expect("job");
            assert!(g_sim.is_sim_running());

            // Fork-join parallel stage: two worker threads deterministically
            // reach the barrier together while main holds the presentation lock,
            // then contend on `sim_cross_presentation()` without deadlocking
            // each other or the simulation thread.
            let g_w1 = Arc::clone(&g_sim);
            let b_w1 = Arc::clone(&ready_sim);
            let g_w2 = Arc::clone(&g_sim);
            let b_w2 = Arc::clone(&ready_sim);
            let w1 = std::thread::spawn(move || {
                assert!(g_w1.is_sim_running());
                b_w1.wait();
                g_w1.sim_cross_presentation()
            });
            let w2 = std::thread::spawn(move || {
                assert!(g_w2.is_sim_running());
                b_w2.wait();
                g_w2.sim_cross_presentation()
            });
            let r1 = w1.join().unwrap();
            let r2 = w2.join().unwrap();
            assert!(
                matches!((r1, r2), (SimCrossing::Acquired, SimCrossing::AlreadyHeld) | (SimCrossing::AlreadyHeld, SimCrossing::Acquired)),
                "exactly one concurrent worker must acquire and the other must reuse, got ({r1:?}, {r2:?})"
            );
            assert!(g_sim.sim_holds_presentation());
            assert_eq!(g_sim.sim_cross_presentation(), SimCrossing::AlreadyHeld, "sim thread reuses worker-acquired ticket without deadlocking");
            done_sim.store(true, Ordering::Release);

            while !finish_sim.load(Ordering::Acquire) {
                g_sim.sim_frame_check();
                std::thread::yield_now();
            }

            // After resuming from yield, `is_sim_running()` and crossings must
            // be re-armed for subsequent parallel stages in the same day.
            assert!(g_sim.is_sim_running());
            let g_w3 = Arc::clone(&g_sim);
            let r3 = std::thread::spawn(move || {
                assert!(g_w3.is_sim_running());
                g_w3.sim_cross_presentation()
            })
            .join()
            .unwrap();
            assert_eq!(r3, SimCrossing::Acquired);
            resumed_sim.store(true, Ordering::Release);

            g_sim.sim_finish_job();
            assert!(!g_sim.is_sim_running());
            assert!(!g_sim.sim_holds_presentation());
            assert_eq!(g_sim.sim_cross_presentation(), SimCrossing::NotInJob);
        });

        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 1, session: 1, run_autosave: false, run_session_update: true }));

        // Hold presentation on main while both workers synchronize at the
        // barrier and enter `sim_cross_presentation()`.
        {
            let _pres = gate.acquire_presentation();
            workers_ready.wait();
            std::thread::sleep(Duration::from_millis(10));
            assert!(!worker_done.load(Ordering::Acquire), "worker crossing must not proceed while main holds presentation lock");
        }

        // Now yield the simulation thread and verify `is_sim_running()` and
        // `sim_cross_presentation()` are both disarmed while yielded.
        let turn = gate.begin_main_turn(true, None);
        assert_eq!(turn, MainWorldTurn::YieldedInDay);
        assert!(worker_done.load(Ordering::Acquire));
        assert!(!gate.is_sim_running());
        assert!(!gate.sim_holds_presentation());
        assert_eq!(gate.sim_cross_presentation(), SimCrossing::NotInJob, "crossing must be a no-op while yielded");

        allow_finish.store(true, Ordering::Release);
        gate.end_main_turn(turn, None);
        gate.quiesce(true);
        sim.join().unwrap();
        assert!(post_yield_acquired.load(Ordering::Acquire), "post-yield worker crossing must re-arm and acquire");
        assert!(!gate.is_sim_running());
    }

    #[test]
    fn sim_frame_check_rearms_when_yield_request_is_cancelled_by_quiesce() {
        let gate = Arc::new(TwoThreadGate::new());
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 1, session: 1, run_autosave: false, run_session_update: true }));
        let _ = gate.sim_take_job().expect("job");

        // Request an L2 yield, then simulate a quiesce / fallback clearing it
        // (or setting `quiescing`) before `sim_frame_check()` parks: the
        // non-yielding return path must still re-arm `sim_running` and `in_job`.
        assert_eq!(gate.sim_cross_presentation(), SimCrossing::Acquired);
        gate.request_l2_input();
        {
            let mut g = gate.world.lock().unwrap_or_else(|e| e.into_inner());
            g.quiescing = true;
        }
        gate.sim_frame_check();
        assert!(!gate.sim_holds_presentation(), "crossing lock must be released on check");
        assert!(gate.is_sim_running(), "sim_running must be re-armed when sim_frame_check does not park");
        assert_eq!(gate.sim_cross_presentation(), SimCrossing::Acquired, "crossings must still work after non-parking check");

        {
            let mut g = gate.world.lock().unwrap_or_else(|e| e.into_inner());
            g.quiescing = false;
        }
        gate.sim_finish_job();
        assert!(!gate.is_sim_running());
    }

    #[test]
    fn sim_can_yield_tracks_session_updates_separately_from_autosaves_and_yielded_state() {
        let gate = Arc::new(TwoThreadGate::new());
        assert!(!gate.sim_can_yield());

        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 1, session: 1, run_autosave: false, run_session_update: true }));
        assert!(!gate.sim_can_yield(), "sim_can_yield waits until simulation thread takes the job");
        let _ = gate.sim_take_job().expect("session job");
        assert!(gate.sim_can_yield());

        // Hover turn timing out during a non-yielding stretch returns BusySkip without re-latching.
        assert_eq!(gate.begin_hover_turn(Duration::from_millis(1)), MainWorldTurn::BusySkip);
        assert!(!gate.has_l2_pending());
        assert!(!gate.take_hover_l2_pending());

        // While parked in Yielded, sim_can_yield must report false so mid-L2 mouse
        // messages cannot schedule a redundant back-to-back hover yield.
        let gate_sim = Arc::clone(&gate);
        let parked = std::thread::spawn(move || {
            while !gate_sim.yield_requested.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            gate_sim.sim_frame_check();
        });
        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::YieldedInDay);
        assert!(gate.is_sim_busy(), "is_sim_busy must stay true while simulation is parked in Yielded");
        assert!(!gate.sim_can_yield(), "sim_can_yield must be false while parked in Yielded");
        gate.end_main_turn(MainWorldTurn::YieldedInDay, None);
        parked.join().unwrap();
        assert!(gate.sim_can_yield());

        gate.sim_finish_job();
        assert!(!gate.sim_can_yield());
        assert!(!gate.is_sim_busy());

        assert_eq!(gate.begin_main_turn(true, None), MainWorldTurn::Idle);
        gate.end_main_turn(MainWorldTurn::Idle, Some(SimJob { app: 1, session: 1, run_autosave: true, run_session_update: false }));
        let _ = gate.sim_take_job().expect("autosave job");
        assert!(gate.is_sim_busy());
        assert!(!gate.sim_can_yield(), "offloaded local autosaves cannot yield at 0x769ea0");
        // Non-yielding jobs must short-circuit `begin_hover_turn` immediately
        // instead of sleeping for the timeout budget.
        let started = Instant::now();
        assert_eq!(gate.begin_hover_turn(Duration::from_secs(5)), MainWorldTurn::BusySkip);
        assert!(started.elapsed() < Duration::from_millis(100), "non-yielding hover turn must return immediately without waiting");
        assert!(!gate.has_l2_pending());
        gate.sim_finish_job();
        assert!(!gate.sim_can_yield());
        assert!(!gate.is_sim_busy());
    }
}
