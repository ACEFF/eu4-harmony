//! The drawing thread's watch (dev.toml's `[write-watch]` `drawing`): which
//! writes land in what the drawing thread reads, and whose (docs/dev-tools.md,
//! "Write watch").
//!
//! 1. **What the drawing reads.** Once `after-days` game days have passed, the
//!    drawing thread's next `drawing-frames` frames are watched as a function
//!    is: every other thread held but `let-run`'s (the graphics driver's,
//!    whose own threads the drawing waits on), the heap's pages and
//!    `eu4.exe`'s data inaccessible. What `eu4.exe`'s own code reads is kept
//!    (the blocks by their start, the data by its eight bytes); what the
//!    graphics runtime and the driver read of their own is not, so that the
//!    second part does not make their memory read-only under the kernel.
//! 2. **Who writes it.** From the next day on, for `drawing-days` days, the
//!    pages of what was read are read-only while every thread runs, and each
//!    write to a block or bytes read is recorded by who wrote it: the main
//!    thread without the presentation lock (a race with the drawing thread,
//!    unless the drawing does not read it while the main thread may write
//!    it), another thread (the AI's workers and the rest: a race as well), the
//!    main thread with the lock, or the drawing thread itself. The report
//!    lists the first two first.
//!
//! The game runs many times slower while watched: the watch is for finding
//! out, not for play. A block freed and made again at the same start between
//! the two parts passes for the one read.
use super::{report, start_on, stop, Watch, ACTIVE_WATCH, STARTED};
use eu4_harmony_core_native::memory::Memory;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;

const TAG_OFF: u8 = 0;
const TAG_WAITING: u8 = 1;
const TAG_READING: u8 = 2;
const TAG_READ: u8 = 3;
const TAG_WATCHING: u8 = 4;
const TAG_DONE: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DrawingConfig {
    after_days: usize,
    drawing_frames: usize,
    drawing_days: usize,
}

impl DrawingConfig {
    fn from_options() -> Self {
        let options = &super::super::options::options().write_watch;
        Self { after_days: options.after_days, drawing_frames: options.drawing_frames, drawing_days: options.drawing_days }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DrawingPhase {
    Off,
    Waiting { days_passed: usize },
    Reading { frames_read: usize },
    Read,
    Watching { days_watched: usize },
    Done,
}

impl DrawingPhase {
    const fn tag(self) -> u8 {
        match self {
            Self::Off => TAG_OFF,
            Self::Waiting { .. } => TAG_WAITING,
            Self::Reading { .. } => TAG_READING,
            Self::Read => TAG_READ,
            Self::Watching { .. } => TAG_WATCHING,
            Self::Done => TAG_DONE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DayStep {
    Noop,
    EnteredReading { frames: usize },
    StartWatching,
    FinishWatching { days: usize },
}

/// Six-phase state machine for the drawing write-watch.
///
/// Callers acquire [`WATCH`] only to advance or commit state transitions and
/// always release the lock before calling `start_on` (which suspends other
/// threads), `stop`, or `report`.
struct DrawingWatch {
    phase: DrawingPhase,
}

impl DrawingWatch {
    const fn new() -> Self {
        Self { phase: DrawingPhase::Off }
    }

    fn tag(&self) -> u8 {
        self.phase.tag()
    }

    fn enable(&mut self) {
        self.phase = DrawingPhase::Waiting { days_passed: 0 };
    }

    fn mark_done(&mut self) {
        self.phase = DrawingPhase::Done;
    }

    fn commit_watching(&mut self) {
        self.phase = DrawingPhase::Watching { days_watched: 0 };
    }

    fn step_day(&mut self, cfg: DrawingConfig) -> DayStep {
        match self.phase {
            DrawingPhase::Waiting { days_passed } => {
                let next = days_passed + 1;
                if next >= cfg.after_days {
                    self.phase = DrawingPhase::Reading { frames_read: 0 };
                    DayStep::EnteredReading { frames: cfg.drawing_frames }
                } else {
                    self.phase = DrawingPhase::Waiting { days_passed: next };
                    DayStep::Noop
                }
            }
            DrawingPhase::Read => DayStep::StartWatching,
            DrawingPhase::Watching { days_watched } => {
                let next = days_watched + 1;
                if next >= cfg.drawing_days {
                    self.phase = DrawingPhase::Done;
                    DayStep::FinishWatching { days: cfg.drawing_days }
                } else {
                    self.phase = DrawingPhase::Watching { days_watched: next };
                    DayStep::Noop
                }
            }
            DrawingPhase::Off | DrawingPhase::Reading { .. } | DrawingPhase::Done => DayStep::Noop,
        }
    }

    /// Returns `Some(first_read)` when the next drawing frame should be watched.
    fn plan_frame_begin(&self) -> Option<bool> {
        match self.phase {
            DrawingPhase::Reading { frames_read } => Some(frames_read == 0),
            _ => None,
        }
    }

    /// Records completion of one watched frame (called after `stop()` has
    /// already resumed all threads and restored heap protection) and returns
    /// the 1-based frame count for the report.
    fn finish_frame(&mut self, cfg: DrawingConfig) -> usize {
        let next = match self.phase {
            DrawingPhase::Reading { frames_read } => frames_read + 1,
            _ => 1,
        };
        if matches!(self.phase, DrawingPhase::Reading { .. }) {
            self.phase = if next >= cfg.drawing_frames { DrawingPhase::Read } else { DrawingPhase::Reading { frames_read: next } };
        }
        next
    }
}

static WATCH: Mutex<DrawingWatch> = Mutex::new(DrawingWatch::new());
/// Lock-free mirror of `WATCH.phase.tag()` so `day_begins` never touches
/// `WATCH` during `Off`, `Reading`, or `Done` (preventing contention while
/// `start_on` suspends the main thread), and `frame_begins` returns
/// immediately outside `Reading`.
static PHASE_TAG: AtomicU8 = AtomicU8::new(TAG_OFF);

fn with_watch<R>(f: impl FnOnce(&mut DrawingWatch) -> R) -> R {
    let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    let out = f(&mut watch);
    PHASE_TAG.store(watch.tag(), Ordering::Release);
    out
}

/// The watch is asked for: it waits for its days.
pub(super) fn on() {
    with_watch(DrawingWatch::enable);
}

/// A day begins, on the main thread, holding the presentation lock.
pub fn day_begins(m: &Memory) {
    match PHASE_TAG.load(Ordering::Acquire) {
        TAG_OFF | TAG_READING | TAG_DONE => return,
        _ => {}
    }
    let cfg = DrawingConfig::from_options();
    match with_watch(|w| w.step_day(cfg)) {
        DayStep::Noop => {}
        DayStep::EnteredReading { frames } => {
            log!("write watch: the drawing thread's next {frames} frame(s) watched for what they read");
        }
        DayStep::StartWatching => {
            let watch = Watch { reads: false, first_read: false, thread: eu4_harmony_core_base::thread_id(), hold: false, only_seen: true };
            ACTIVE_WATCH.set_who_wrote(true);
            match start_on(m, watch) {
                Ok(what) => {
                    *STARTED.lock().unwrap_or_else(|e| e.into_inner()) = what;
                    with_watch(DrawingWatch::commit_watching);
                }
                Err(e) => {
                    stop();
                    ACTIVE_WATCH.set_who_wrote(false);
                    with_watch(DrawingWatch::mark_done);
                    log!("write watch: what the drawing read not watched: {e}");
                }
            }
        }
        DayStep::FinishWatching { days } => {
            stop();
            report(eu4_harmony_core_render::drawing::drawing_rva(), 0, false);
            ACTIVE_WATCH.set_who_wrote(false);
            log!("write watch: done, {days} day(s) watched");
        }
    }
}

/// The drawing thread is about to draw a frame: watched for what it reads,
/// while the first part wants frames.
pub fn frame_begins(m: &Memory) -> bool {
    if PHASE_TAG.load(Ordering::Acquire) != TAG_READING {
        return false;
    }
    let Some(first_read) = with_watch(|w| w.plan_frame_begin()) else {
        return false;
    };
    ACTIVE_WATCH.set_game_reads_only(true);
    let watch = Watch { reads: true, first_read, thread: eu4_harmony_core_base::thread_id(), hold: true, only_seen: false };
    match start_on(m, watch) {
        Ok(what) => {
            *STARTED.lock().unwrap_or_else(|e| e.into_inner()) = what;
            true
        }
        Err(e) => {
            stop();
            ACTIVE_WATCH.set_game_reads_only(false);
            with_watch(DrawingWatch::mark_done);
            log!("write watch: the drawing thread's frame not watched: {e}");
            false
        }
    }
}

/// The frame [`frame_begins`] watched is drawn.
pub fn frame_ends(watched: bool) {
    if !watched {
        return;
    }
    // Always restore page protection and resume suspended threads before
    // locking `WATCH` or logging the report.
    stop();
    ACTIVE_WATCH.set_game_reads_only(false);
    let cfg = DrawingConfig::from_options();
    let frame_number = with_watch(|w| w.finish_frame(cfg));
    report(eu4_harmony_core_render::drawing::drawing_rva(), frame_number, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progresses_through_all_six_phases() {
        let cfg = DrawingConfig { after_days: 2, drawing_frames: 2, drawing_days: 2 };
        let mut watch = DrawingWatch::new();

        // Off ignores days and frames.
        assert_eq!(watch.tag(), TAG_OFF);
        assert_eq!(watch.step_day(cfg), DayStep::Noop);
        assert_eq!(watch.plan_frame_begin(), None);

        // Waiting counts `after_days` before entering Reading.
        watch.enable();
        assert_eq!(watch.tag(), TAG_WAITING);
        assert_eq!(watch.step_day(cfg), DayStep::Noop);
        assert_eq!(watch.tag(), TAG_WAITING);
        assert_eq!(watch.step_day(cfg), DayStep::EnteredReading { frames: 2 });
        assert_eq!(watch.tag(), TAG_READING);

        // Reading ignores days and watches `drawing_frames` frames, marking only frame 1 as `first_read`.
        assert_eq!(watch.step_day(cfg), DayStep::Noop);
        assert_eq!(watch.plan_frame_begin(), Some(true));
        assert_eq!(watch.finish_frame(cfg), 1);
        assert_eq!(watch.tag(), TAG_READING);

        assert_eq!(watch.plan_frame_begin(), Some(false));
        assert_eq!(watch.finish_frame(cfg), 2);
        assert_eq!(watch.tag(), TAG_READ);
        assert_eq!(watch.plan_frame_begin(), None);

        // Next day triggers StartWatching; after commit and `drawing_days` days, FinishWatching moves to Done.
        assert_eq!(watch.step_day(cfg), DayStep::StartWatching);
        watch.commit_watching();
        assert_eq!(watch.tag(), TAG_WATCHING);
        assert_eq!(watch.step_day(cfg), DayStep::Noop);
        assert_eq!(watch.step_day(cfg), DayStep::FinishWatching { days: 2 });
        assert_eq!(watch.tag(), TAG_DONE);
        assert_eq!(watch.step_day(cfg), DayStep::Noop);
    }

    #[test]
    fn start_failures_mark_done_cleanly() {
        let cfg = DrawingConfig { after_days: 1, drawing_frames: 1, drawing_days: 1 };

        // Reading start failure moves Reading -> Done.
        let mut watch = DrawingWatch::new();
        watch.enable();
        assert_eq!(watch.step_day(cfg), DayStep::EnteredReading { frames: 1 });
        assert_eq!(watch.plan_frame_begin(), Some(true));
        watch.mark_done();
        assert_eq!(watch.tag(), TAG_DONE);
        assert_eq!(watch.plan_frame_begin(), None);

        // Write-watch start failure moves Read -> Done.
        let mut watch = DrawingWatch::new();
        watch.enable();
        assert_eq!(watch.step_day(cfg), DayStep::EnteredReading { frames: 1 });
        assert_eq!(watch.finish_frame(cfg), 1);
        assert_eq!(watch.step_day(cfg), DayStep::StartWatching);
        watch.mark_done();
        assert_eq!(watch.tag(), TAG_DONE);
        assert_eq!(watch.step_day(cfg), DayStep::Noop);
    }
}
