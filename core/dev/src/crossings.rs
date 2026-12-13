//! Where the day goes into the interface's or the graphics' code (a
//! developer build with `[crossings] enabled = true`; a player build has none
//! of this), for off-main-thread simulation: each crossing (GLOSSARY)
//! a day or autosave reaches, by its call stack and how often.
//!
//! While the daily update runs on the main thread, between two of the game's
//! points for a frame inside a day (`0x769ea0`), the code of the interface and
//! the graphics is not executable: the game's own (`eu4\source\graphics`), the
//! engine's GUI and graphics, its graphics back end, animation, particles and
//! sound, and `d3d9.dll` and `d3dx9_43.dll`. A call into it stops at an
//! exception handler, which counts the call's stack and makes that page
//! executable again for the rest of the stretch; at the next point, and at
//! the day's end, every page is executable again, and the next stretch
//! begins with them all not. So each crossing is counted at least once in a
//! stretch it comes in, the first call into each page of it; a crossing into
//! a page an earlier one opened in the same stretch is not seen, which many
//! days make up for. What the day writes of the interface's data without
//! calling its code is not seen at all.
//!
//! dev.toml's `[crossings]` says how many days pass between two reports in
//! the framework log (`report-every`), each the stacks counted since the
//! start, most first.
use crate::pe;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::memory::PAGE;
use eu4_harmony_core_native::objects::campaign::functions::{DAILY_UPDATE, DAILY_UPDATE_BYTES, DO_AUTOSAVE, DO_AUTOSAVE_BYTES};
use eu4_harmony_core_native::points::Point;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, RtlLookupFunctionEntry, CONTEXT, EXCEPTION_POINTERS};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_EXECUTE_READ, PAGE_READONLY};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

const FRAMES: usize = 32;
const STACKS: usize = 4096;

/// The code of the interface, graphics, and SDL window/input subsystem in
/// `eu4.exe`, as RVAs: the game's `eu4\source\graphics\` and the code after it
/// up to the engine's (no source file named there, the units' models among it),
/// the engine's graphics and GUI (`clausewitzlib\graphics`), its animation,
/// sound, particles and graphics back end (`pdx_anim`, `pdx_audio`,
/// `pdx_particle`, `pdx_gfx`), plus SDL's video/window/mouse core
/// (`0x174f000..0x1755000`) and Windows IME/keyboard/window/cursor backend
/// (`0x1764000..0x1769000`)—deliberately excluding `operator delete`
/// (`0x17394f0`), SDL's Windows mutex/semaphore/condvar primitives
/// (`0x17559c0..0x1755fff`), `SDL_free` (`0x175da20`), and SDL thread/TLS
/// helpers (`0x1761000..0x1764000`).
const GAME_RANGES: [(usize, usize); 6] =
    [(0xde6000, 0x14a6000), (0x14d9000, 0x1500000), (0x1540000, 0x1640000), (0x169e000, 0x16fb000), (0x174f000, 0x1755000), (0x1764000, 0x1769000)];
/// Functions in those ranges that are no part of the interface or the
/// graphics, read in the code: a spin wait (`SwitchToThread`) the parallel
/// stages and the flags take, a clock, a string's helper, a number's
/// formatting, and a table of the tick profiler's. A call into them opens
/// their page and is not counted.
const NOT_PRESENTATION: [usize; 5] = [
    eu4_harmony_core_native::objects::application::functions::SPIN,
    0x15e4f00,
    0x16f7a20,
    eu4_harmony_core_native::objects::application::functions::CRT_SSCANF,
    0x1580370,
];
/// Modules whose code is the graphics' too.
const MODULES: [&str; 2] = ["d3d9.dll", "d3dx9_43.dll"];

const CONTINUE_EXECUTION: i32 = -1;
const CONTINUE_SEARCH: i32 = 0;

/// One stack counted.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stack {
    frames: [u64; FRAMES],
    count: u64,
    thread: u32,
    role: eu4_harmony_core_base::ThreadRole,
    date: i32,
}

/// Snapshot of accumulated crossings sorted by descending count for logging.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CrossingsReport {
    days: usize,
    faults: u64,
    stretches: u64,
    stacks: Vec<Stack>,
}

/// Private page-protection seam so [`CrossingsSession`] can be tested without
/// invoking `VirtualProtect` on live code pages.
trait PageGuard {
    fn protect_range(&self, start: usize, end: usize, protection: u32);
    fn protect_page(&self, page: usize, protection: u32);
}

struct OsPageGuard;

impl PageGuard for OsPageGuard {
    fn protect_range(&self, start: usize, end: usize, protection: u32) {
        let mut old = 0u32;
        unsafe { VirtualProtect(start as _, end - start, protection, &mut old) };
    }

    fn protect_page(&self, page: usize, protection: u32) {
        let mut old = 0u32;
        unsafe { VirtualProtect(page as _, PAGE, protection, &mut old) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanBeginOutcome {
    Ignored,
    DisabledForSimThreadFirstTime,
    Started,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ScanExitOutcome {
    None,
    Autosave(usize),
    DayReport(CrossingsReport),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultAction {
    NotWatched,
    Ignored,
    Recorded,
}

/// Cohesive state machine for crossings diagnostics: watched code ranges,
/// nested day/autosave scan bracketing, VEH fault recording, and periodic
/// report snapshots.
struct CrossingsSession {
    ranges: OnceLock<Vec<(usize, usize)>>,
    base: AtomicUsize,
    stacks: Mutex<Vec<Stack>>,
    /// Stack of prior `on` states saved by [`enter_scan`] and restored by
    /// [`exit_scan`], preventing underflow on unwind and ensuring nested scans
    /// (such as `DO_AUTOSAVE` invoked during a `CheckFrame` pause) re-arm page
    /// protection cleanly.
    scan_stack: Mutex<Vec<bool>>,
    /// A stretch is on: the watched pages are currently not executable.
    on: AtomicBool,
    /// Nesting depth of active scanned world operations (`DAILY_UPDATE` and
    /// `DO_AUTOSAVE`).
    active_depth: AtomicU32,
    days: AtomicUsize,
    autosaves: AtomicUsize,
    faults: AtomicU64,
    stretches: AtomicU64,
    date: AtomicU32,
    sim_conflict_logged: AtomicBool,
}

impl CrossingsSession {
    const fn new() -> Self {
        Self {
            ranges: OnceLock::new(),
            base: AtomicUsize::new(0),
            stacks: Mutex::new(Vec::new()),
            scan_stack: Mutex::new(Vec::new()),
            on: AtomicBool::new(false),
            active_depth: AtomicU32::new(0),
            days: AtomicUsize::new(0),
            autosaves: AtomicUsize::new(0),
            faults: AtomicU64::new(0),
            stretches: AtomicU64::new(0),
            date: AtomicU32::new(0),
            sim_conflict_logged: AtomicBool::new(false),
        }
    }

    fn init_ranges(&self, base: usize, ranges: Vec<(usize, usize)>) -> &[(usize, usize)] {
        self.ranges.get_or_init(|| {
            self.base.store(base, Ordering::Relaxed);
            ranges
        })
    }

    fn ranges(&self) -> &[(usize, usize)] {
        self.ranges.get().map_or(&[], Vec::as_slice)
    }

    fn base(&self) -> usize {
        self.base.load(Ordering::Relaxed)
    }

    fn watched(&self, address: usize) -> bool {
        self.ranges().iter().any(|&(lo, hi)| (lo..hi).contains(&address))
    }

    fn protect_all(&self, guard: &impl PageGuard, protection: u32) {
        for &(lo, hi) in self.ranges() {
            guard.protect_range(lo, hi, protection);
        }
    }

    /// A scanned stretch begins: from the start of a day or autosave, and as
    /// each check for a frame inside a day returns.
    fn begin_stretch(&self, guard: &impl PageGuard) {
        if self.active_depth.load(Ordering::Acquire) > 0 {
            self.stretches.fetch_add(1, Ordering::Relaxed);
            self.protect_all(guard, PAGE_READONLY);
            self.on.store(true, Ordering::Release);
        }
    }

    /// A stretch ends: at each check for a frame, and at the day's or
    /// autosave's end.
    fn end_stretch(&self, guard: &impl PageGuard) {
        if self.on.swap(false, Ordering::AcqRel) {
            self.protect_all(guard, PAGE_EXECUTE_READ);
        }
    }

    /// Enters a scanned world operation (`DAILY_UPDATE` or `DO_AUTOSAVE`).
    fn enter_scan(&self, guard: &impl PageGuard, role: eu4_harmony_core_base::ThreadRole, date: Option<i32>) -> ScanBeginOutcome {
        match role {
            eu4_harmony_core_base::ThreadRole::Main => {}
            eu4_harmony_core_base::ThreadRole::Simulation => {
                // Process-wide PAGE_READONLY would fault the OS main thread during
                // concurrent L1 drawing and hide real simulation-thread crossings.
                return if !self.sim_conflict_logged.swap(true, Ordering::Relaxed) {
                    ScanBeginOutcome::DisabledForSimThreadFirstTime
                } else {
                    ScanBeginOutcome::Ignored
                };
            }
            eu4_harmony_core_base::ThreadRole::MainParallelWorker
            | eu4_harmony_core_base::ThreadRole::SimParallelWorker
            | eu4_harmony_core_base::ThreadRole::Background => {
                return ScanBeginOutcome::Ignored;
            }
        }
        if let Some(d) = date {
            self.date.store(d as u32, Ordering::Relaxed);
        }
        let was_on = self.on.load(Ordering::Acquire);
        self.scan_stack.lock().unwrap_or_else(|e| e.into_inner()).push(was_on);
        self.active_depth.fetch_add(1, Ordering::AcqRel);
        if !was_on {
            self.begin_stretch(guard);
        }
        ScanBeginOutcome::Started
    }

    /// Exits a scanned world operation (`DAILY_UPDATE` or `DO_AUTOSAVE`).
    fn exit_scan(&self, guard: &impl PageGuard, role: eu4_harmony_core_base::ThreadRole, is_autosave: bool, report_every: usize) -> ScanExitOutcome {
        if !role.is_main() {
            return ScanExitOutcome::None;
        }
        let Some(was_on) = self.scan_stack.lock().unwrap_or_else(|e| e.into_inner()).pop() else {
            return ScanExitOutcome::None;
        };
        self.active_depth.fetch_sub(1, Ordering::AcqRel);
        if !was_on {
            self.end_stretch(guard);
        }
        if is_autosave {
            let autosaves = self.autosaves.fetch_add(1, Ordering::Relaxed) + 1;
            return ScanExitOutcome::Autosave(autosaves);
        }
        let days = self.days.fetch_add(1, Ordering::Relaxed) + 1;
        if days.is_multiple_of(report_every.max(1)) {
            ScanExitOutcome::DayReport(self.snapshot(days))
        } else {
            ScanExitOutcome::None
        }
    }

    fn check_before(&self, guard: &impl PageGuard, role: eu4_harmony_core_base::ThreadRole) {
        if role.is_main() {
            self.end_stretch(guard);
        }
    }

    fn check_after(&self, guard: &impl PageGuard, role: eu4_harmony_core_base::ThreadRole) {
        if role.is_main() {
            self.begin_stretch(guard);
        }
    }

    /// Handles an execute-violation fault at `address`. `lookup_game_fn_rva` is
    /// evaluated only after confirming `address` is watched and restoring its
    /// page protection.
    fn on_exec_fault(
        &self,
        guard: &impl PageGuard,
        address: usize,
        lookup_game_fn_rva: impl FnOnce() -> Option<usize>,
        walk_frames: impl FnOnce() -> [u64; FRAMES],
        current_thread: impl FnOnce() -> (u32, eu4_harmony_core_base::ThreadRole),
    ) -> FaultAction {
        if !self.watched(address) {
            return FaultAction::NotWatched;
        }
        guard.protect_page(address & !(PAGE - 1), PAGE_EXECUTE_READ);
        if lookup_game_fn_rva().is_some_and(|rva| NOT_PRESENTATION.contains(&rva)) {
            return FaultAction::Ignored;
        }
        if !self.on.load(Ordering::Acquire) {
            // The stretch ended while this call was on its way.
            return FaultAction::Ignored;
        }
        self.faults.fetch_add(1, Ordering::Relaxed);
        let frames = walk_frames();
        let (thread, role) = current_thread();
        let mut stacks = self.stacks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = stacks.iter_mut().find(|s| s.frames == frames && s.thread == thread && s.role == role) {
            s.count += 1;
        } else if stacks.len() < STACKS {
            stacks.push(Stack { frames, count: 1, thread, role, date: self.date.load(Ordering::Relaxed) as i32 });
        }
        FaultAction::Recorded
    }

    fn snapshot(&self, days: usize) -> CrossingsReport {
        let mut stacks = self.stacks.lock().unwrap_or_else(|e| e.into_inner()).clone();
        stacks.sort_by_key(|s| std::cmp::Reverse(s.count));
        CrossingsReport { days, faults: self.faults.load(Ordering::Relaxed), stretches: self.stretches.load(Ordering::Relaxed), stacks }
    }
}

static SESSION: CrossingsSession = CrossingsSession::new();

fn report_every() -> usize {
    super::options::options().crossings.report_every.max(1)
}

/// Discovers `eu4.exe`'s presentation/SDL code ranges plus each graphics DLL's
/// executable PE sections.
fn discover_ranges() -> (usize, Vec<(usize, usize)>) {
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let mut out: Vec<(usize, usize)> = GAME_RANGES.iter().map(|&(lo, hi)| (base + lo, base + hi)).collect();
    for module in MODULES {
        let name: Vec<u16> = module.encode_utf16().chain([0]).collect();
        let at = unsafe { GetModuleHandleW(name.as_ptr()) } as usize;
        if at == 0 {
            log!("crossings: {module} is not loaded, its code is not watched");
            continue;
        }
        let header = unsafe { std::slice::from_raw_parts(at as *const u8, PAGE) };
        out.extend(pe::sections_with_flag(header, at, pe::SECTION_EXECUTE));
    }
    (base, out)
}

/// The return addresses of the calls `context` is in, its own address first.
fn frames(context: &CONTEXT) -> [u64; FRAMES] {
    let mut out = [0u64; FRAMES];
    eu4_harmony_core_base::stack::walk(context, &mut out);
    out
}

#[called_by_game]
unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    let (record, context) = (&*(*info).ExceptionRecord, &*(*info).ContextRecord);
    // An execution of a page that is not executable.
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION || record.NumberParameters < 2 || record.ExceptionInformation[0] != 8 {
        return CONTINUE_SEARCH;
    }
    let address = record.ExceptionInformation[1];
    let lookup_rva = || {
        let mut image = 0u64;
        let entry = RtlLookupFunctionEntry(address as u64, &mut image, std::ptr::null_mut());
        (!entry.is_null() && image as usize == SESSION.base()).then(|| (*entry).BeginAddress as usize)
    };
    match SESSION.on_exec_fault(&OsPageGuard, address, lookup_rva, || frames(context), || (GetCurrentThreadId(), eu4_harmony_core_base::current_thread_role()))
    {
        FaultAction::NotWatched => CONTINUE_SEARCH,
        FaultAction::Ignored | FaultAction::Recorded => CONTINUE_EXECUTION,
    }
}

fn enter_scan(call: &mut Call) {
    let m = call.memory();
    let date = eu4_harmony_core_world::world_context_any(&m).ok().map(|w| w.date);
    if matches!(SESSION.enter_scan(&OsPageGuard, eu4_harmony_core_base::current_thread_role(), date), ScanBeginOutcome::DisabledForSimThreadFirstTime) {
        log!("crossings: disabled while the simulation thread runs concurrently; add \"drawing-thread\" to dev.toml [game-paths] to count day crossings");
    }
}

fn exit_scan(is_autosave: bool) {
    match SESSION.exit_scan(&OsPageGuard, eu4_harmony_core_base::current_thread_role(), is_autosave, report_every()) {
        ScanExitOutcome::Autosave(n) => log!("crossings: scanned autosave #{n}"),
        ScanExitOutcome::DayReport(report) => log_report(&report),
        ScanExitOutcome::None => {}
    }
}

/// The daily update begins (`DAILY_UPDATE`).
fn daily_before(call: &mut Call) {
    enter_scan(call);
}

/// The daily update has returned (`DAILY_UPDATE`).
fn daily_after(_call: &mut Call) {
    exit_scan(false);
}

/// An autosave begins (`DO_AUTOSAVE`).
fn autosave_before(call: &mut Call) {
    enter_scan(call);
}

/// An autosave has returned (`DO_AUTOSAVE`).
fn autosave_after(_call: &mut Call) {
    exit_scan(true);
}

/// The check for a frame inside a day begins (`drawing`, which hooks it).
pub fn check_before() {
    SESSION.check_before(&OsPageGuard, eu4_harmony_core_base::current_thread_role());
}

/// The check for a frame inside a day returns.
pub fn check_after() {
    SESSION.check_after(&OsPageGuard, eu4_harmony_core_base::current_thread_role());
}

fn log_report(report: &CrossingsReport) {
    use eu4_harmony_core_base::ThreadRole;
    log!(
        "crossings after {} day(s): {} stacks, {} calls into the interface's or the graphics' code in {} stretches",
        report.days,
        report.stacks.len(),
        report.faults,
        report.stretches
    );
    for s in &report.stacks {
        let thread = match s.role {
            ThreadRole::Main => "main".to_string(),
            ThreadRole::MainParallelWorker => format!("main-worker ({})", s.thread),
            ThreadRole::Simulation => "sim".to_string(),
            ThreadRole::SimParallelWorker => format!("sim-worker ({})", s.thread),
            ThreadRole::Background => format!("thread {}", s.thread),
        };
        let date = eu4_harmony_remote::Date(s.date).to_string();
        log!("crossing: {} time(s), {thread}, first {date}: {}", s.count, eu4_harmony_core_base::stack::describe(&s.frames));
    }
}

/// The handler, installed as startup installs the points.
pub fn start() {
    let (base, ranges) = discover_ranges();
    let ranges = SESSION.init_ranges(base, ranges);
    if unsafe { AddVectoredExceptionHandler(1, Some(handler)) }.is_null() {
        log!("crossings: no exception handler, nothing is counted");
        return;
    }
    log!("crossings: watching the day's calls into {} code ranges, a report every {} day(s)", ranges.len(), report_every());
}

/// Observes the daily update (combined with `session::day`'s observer on
/// `DAILY_UPDATE`) and `DO_AUTOSAVE` (`0x5cbb00`), the two game entries
/// offloaded to the simulation thread. The check for a frame inside a day is
/// still observed via `probes` by `render::drawing`, which calls
/// [`check_before`] and [`check_after`].
pub fn points() -> Vec<Point> {
    vec![
        Point::observe(DAILY_UPDATE, DAILY_UPDATE_BYTES, "crossings: daily update", 1, Some(daily_before), Some(daily_after)),
        Point::observe(DO_AUTOSAVE, DO_AUTOSAVE_BYTES, "crossings: autosave", 0, Some(autosave_before), Some(autosave_after)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum ProtectCall {
        Range(usize, usize, u32),
        Page(usize, u32),
    }

    #[derive(Default)]
    struct MockPageGuard {
        calls: Mutex<Vec<ProtectCall>>,
    }

    impl MockPageGuard {
        fn take(&self) -> Vec<ProtectCall> {
            std::mem::take(&mut *self.calls.lock().unwrap())
        }
    }

    impl PageGuard for MockPageGuard {
        fn protect_range(&self, start: usize, end: usize, protection: u32) {
            self.calls.lock().unwrap().push(ProtectCall::Range(start, end, protection));
        }

        fn protect_page(&self, page: usize, protection: u32) {
            self.calls.lock().unwrap().push(ProtectCall::Page(page, protection));
        }
    }

    fn stack_with(head: u64) -> [u64; FRAMES] {
        let mut f = [0u64; FRAMES];
        f[0] = head;
        f
    }

    #[test]
    fn brackets_stretches_across_frame_checks_and_emits_sorted_reports() {
        use eu4_harmony_core_base::ThreadRole;
        let session = CrossingsSession::new();
        let base = 0x1000_0000;
        session.init_ranges(base, vec![(base + 0x1000, base + 0x5000)]);
        let guard = MockPageGuard::default();

        // Day 1 starts stretch 1.
        assert_eq!(session.enter_scan(&guard, ThreadRole::Main, Some(100)), ScanBeginOutcome::Started);
        assert_eq!(guard.take(), vec![ProtectCall::Range(base + 0x1000, base + 0x5000, PAGE_READONLY)]);

        // Unwatched address is left alone without querying function table, walking stack, or reading thread role.
        let mut looked_up = false;
        assert_eq!(
            session.on_exec_fault(
                &guard,
                base + 0x9000,
                || {
                    looked_up = true;
                    None
                },
                || stack_with(1),
                || (10, ThreadRole::Main),
            ),
            FaultAction::NotWatched
        );
        assert!(!looked_up);
        assert!(guard.take().is_empty());

        // NOT_PRESENTATION opens its page but does not record a crossing.
        let mut walked = false;
        assert_eq!(
            session.on_exec_fault(
                &guard,
                base + 0x1234,
                || Some(NOT_PRESENTATION[0]),
                || {
                    walked = true;
                    stack_with(99)
                },
                || (10, ThreadRole::Main),
            ),
            FaultAction::Ignored
        );
        assert!(!walked);
        assert_eq!(guard.take(), vec![ProtectCall::Page(base + 0x1000, PAGE_EXECUTE_READ)]);

        // Recorded faults deduplicate by (frames, thread, role) and keep distinct roles on the same thread separate.
        assert_eq!(session.on_exec_fault(&guard, base + 0x2010, || Some(0x2000), || stack_with(0xA), || (10, ThreadRole::Main)), FaultAction::Recorded);
        assert_eq!(
            session.on_exec_fault(&guard, base + 0x3020, || Some(0x3000), || stack_with(0xB), || (20, ThreadRole::MainParallelWorker)),
            FaultAction::Recorded
        );
        assert_eq!(
            session.on_exec_fault(&guard, base + 0x3030, || Some(0x3000), || stack_with(0xB), || (20, ThreadRole::MainParallelWorker)),
            FaultAction::Recorded
        );
        assert_eq!(
            session.on_exec_fault(&guard, base + 0x3040, || Some(0x3000), || stack_with(0xB), || (20, ThreadRole::SimParallelWorker)),
            FaultAction::Recorded
        );
        let _ = guard.take();

        // Frame check pauses and resumes the stretch; a fault while paused only restores its page.
        session.check_before(&guard, ThreadRole::Main);
        assert_eq!(guard.take(), vec![ProtectCall::Range(base + 0x1000, base + 0x5000, PAGE_EXECUTE_READ)]);
        assert_eq!(session.on_exec_fault(&guard, base + 0x2010, || Some(0x2000), || stack_with(0xC), || (10, ThreadRole::Main)), FaultAction::Ignored);
        assert_eq!(guard.take(), vec![ProtectCall::Page(base + 0x2000, PAGE_EXECUTE_READ)]);

        // Nested autosave during a CheckFrame pause arms protection and restores pause on exit.
        assert_eq!(session.enter_scan(&guard, ThreadRole::Main, Some(100)), ScanBeginOutcome::Started);
        assert_eq!(guard.take(), vec![ProtectCall::Range(base + 0x1000, base + 0x5000, PAGE_READONLY)]);
        assert_eq!(session.exit_scan(&guard, ThreadRole::Main, true, 2), ScanExitOutcome::Autosave(1));
        assert_eq!(guard.take(), vec![ProtectCall::Range(base + 0x1000, base + 0x5000, PAGE_EXECUTE_READ)]);

        session.check_after(&guard, ThreadRole::Main);
        assert_eq!(guard.take(), vec![ProtectCall::Range(base + 0x1000, base + 0x5000, PAGE_READONLY)]);

        // Day 1 ends without report (report_every = 2).
        assert_eq!(session.exit_scan(&guard, ThreadRole::Main, false, 2), ScanExitOutcome::None);
        assert_eq!(guard.take(), vec![ProtectCall::Range(base + 0x1000, base + 0x5000, PAGE_EXECUTE_READ)]);

        // Day 2 emits a sorted report with stack B (count 2, MainParallelWorker) before single-hit entries.
        assert_eq!(session.enter_scan(&guard, ThreadRole::Main, Some(124)), ScanBeginOutcome::Started);
        let ScanExitOutcome::DayReport(report) = session.exit_scan(&guard, ThreadRole::Main, false, 2) else {
            panic!("expected report on day 2");
        };
        assert_eq!(report.days, 2);
        assert_eq!(report.faults, 4);
        assert_eq!(report.stretches, 4);
        assert_eq!(report.stacks.len(), 3);
        assert_eq!((report.stacks[0].frames[0], report.stacks[0].count, report.stacks[0].role), (0xB, 2, ThreadRole::MainParallelWorker));
        assert_eq!((report.stacks[1].frames[0], report.stacks[1].count, report.stacks[1].role), (0xA, 1, ThreadRole::Main));
        assert_eq!((report.stacks[2].frames[0], report.stacks[2].count, report.stacks[2].role), (0xB, 1, ThreadRole::SimParallelWorker));
    }

    #[test]
    fn disables_once_when_running_on_sim_thread_and_ignores_non_main_roles() {
        use eu4_harmony_core_base::ThreadRole;
        let session = CrossingsSession::new();
        session.init_ranges(0x1000, vec![(0x2000, 0x3000)]);
        let guard = MockPageGuard::default();

        assert_eq!(session.enter_scan(&guard, ThreadRole::Background, Some(1)), ScanBeginOutcome::Ignored);
        assert_eq!(session.enter_scan(&guard, ThreadRole::MainParallelWorker, Some(1)), ScanBeginOutcome::Ignored);
        assert_eq!(session.enter_scan(&guard, ThreadRole::SimParallelWorker, Some(1)), ScanBeginOutcome::Ignored);
        assert_eq!(session.enter_scan(&guard, ThreadRole::Simulation, Some(1)), ScanBeginOutcome::DisabledForSimThreadFirstTime);
        assert_eq!(session.enter_scan(&guard, ThreadRole::Simulation, Some(2)), ScanBeginOutcome::Ignored);
        assert_eq!(session.exit_scan(&guard, ThreadRole::Simulation, false, 1), ScanExitOutcome::None);
        session.check_before(&guard, ThreadRole::Simulation);
        session.check_after(&guard, ThreadRole::Simulation);
        assert!(guard.take().is_empty());
    }
}
