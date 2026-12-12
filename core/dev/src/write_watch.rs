//! What a game function writes (a developer build: a player build has none
//! of this). dev.toml's `[write-watch]` names a function by
//! its RVA; during its first `calls` calls on the main thread, the process's
//! other threads are suspended, but for the threads that write a save's
//! countries and provinces with the main thread (`saving::parallel`), whose
//! writes are recorded too, and every page of the process heap that
//! holds a block, and every writable page of `eu4.exe`, is read-only. Each
//! write to one stops at an exception handler, which records the
//! instruction, the calls it was in and what it wrote to, makes the page
//! writable for that one instruction, and makes it read-only again once it
//! has run. When the call returns, the pages get their protection back, the
//! threads go on, and the log lists the writes, grouped by instruction and
//! calls, most first.
//!
//! What was written to is one of:
//! - `static`: `eu4.exe`'s own data;
//! - `block`: a heap block that was there when the call began (its size and
//!   the offset written are given): memory the function did not make;
//! - `new`: the rest of the heap's pages, where blocks allocated during the
//!   call lie, and the heap's own records.
//!
//! With `reads-before`, the next call on the main thread of each function it
//! names, before each watched call, is watched first, its pages inaccessible
//! instead of read-only, so that what it reads stops too; the blocks and the
//! eight bytes of `eu4.exe`'s data it read or wrote are kept, and the watched
//! call's writes to them are marked "read before". So a drawing function and
//! the day after it say what the day changes of what the drawing read. With
//! `after-days`, the watch begins once that many game days have passed one
//! after another, as the watched functions see the date.
//!
//! The other threads are held because the kernel's writes for a system call
//! (a message read into a heap buffer) fail on a read-only page instead of
//! stopping, and Windows' messaging ended the game so when they ran on
//! (docs/research/mechanics-evidence.md). A function that
//! waits for another thread waits for ever, and so does one that takes a lock
//! a held thread has: the census takes one at every allocation, so build the
//! watch without it. The game runs many times slower while watched: the watch
//! is for finding out, not for play.
pub mod drawing;

use crate::pe;
use eu4_harmony_analysis as analysis;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::memory::{Memory, PAGE};
use eu4_harmony_core_native::objects::campaign;
use eu4_harmony_core_native::points::Point;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_SINGLE_STEP};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_FULL_AMD64,
    EXCEPTION_POINTERS, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32};
use windows_sys::Win32::System::Memory::{
    GetProcessHeap, HeapLock, HeapUnlock, HeapWalk, VirtualAlloc, VirtualProtect, VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_RESERVE,
    PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, PROCESS_HEAP_ENTRY,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, GetCurrentThreadStackLimits, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

/// A heap entry that is an allocated block (winnt.h).
const PROCESS_HEAP_ENTRY_BUSY: u32 = 4;
/// The groups the table holds; writes past them are only counted.
const GROUPS: usize = 1 << 17;
/// The calls recorded for a write, innermost first.
const FRAMES: usize = 12;
/// The calls that tell two groups apart.
const KEY_FRAMES: usize = 8;
const THREADS: usize = 1024;
/// The most threads held.
const HELD: usize = 1024;
/// What the arena reserves for the heap's blocks and the protected ranges.
const BLOCKS_RESERVED: usize = 1 << 31;
const RANGES_RESERVED: usize = 1 << 28;
/// The blocks and statics a round's reading calls' table of what they read
/// holds.
const SEEN: usize = 1 << 23;
/// The function whose writes are watched and those of `reads-before`.
const FUNCTIONS: usize = 9;
/// The pages the drawing's reads have stopped on, and how often: an open
/// table of the page with its count in the low bits.
const PAGES: usize = 1 << 22;
/// The stops on one page after which the drawing's reads go on there
/// unwatched: a frame reads the same pages over and over, and each read
/// stopped would make a frame take an hour; the blocks read first on a page
/// are kept.
const PAGE_STOPS: u64 = 32;
/// No function is being watched.
const NONE: usize = usize::MAX;
/// What a reading call's report lists of its groups, and a marking call's of
/// those not marked.
const LISTED: usize = 300;

const STATIC: u8 = 0;
const BLOCK: u8 = 1;
const NEW: u8 = 2;

const READ: u8 = 0;
const WRITE: u8 = 1;

/// Who wrote, in [`drawing`]'s second part.
const OTHER_THREAD: u8 = 0;
const MAIN_LOCKED: u8 = 1;
const MAIN_UNLOCKED: u8 = 2;
const DRAWING_THREAD: u8 = 3;

const CONTINUE_EXECUTION: i32 = -1;
const CONTINUE_SEARCH: i32 = 0;
const TRAP_FLAG: u32 = 0x100;

#[repr(C)]
struct Group {
    key: AtomicU64,
    count: AtomicU64,
    rip: u64,
    frames: [u64; FRAMES],
    class: u8,
    main: u8,
    kind: u8,
    /// To what a reading call read before.
    seen: u8,
    address: u64,
    block: u64,
    block_size: u64,
}

/// A thread's pages made writable for the instruction it is stepping over.
#[repr(C)]
struct Pending {
    thread: AtomicU32,
    pages: [AtomicUsize; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
struct Range {
    start: usize,
    end: usize,
    protection: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
struct Block {
    start: usize,
    size: usize,
}

/// Memory outside the heap and the image, so that the handler writes
/// nothing it watches.
struct Arena {
    held: *mut HANDLE,
    groups: *mut Group,
    pending: *mut Pending,
    blocks: *mut Block,
    ranges: *mut Range,
    /// The blocks' starts and the statics' eight bytes the round's reading
    /// calls read or wrote, an open table.
    seen: *mut AtomicU64,
    /// [`PAGES`].
    pages: *mut AtomicU64,
}
unsafe impl Send for Arena {}
unsafe impl Sync for Arena {}

/// The functions watched, in arrays, so that looking them up while a watch
/// is on reads no heap.
struct Watched {
    /// The function whose writes are watched, then those of `reads-before`.
    addresses: [usize; FUNCTIONS],
    rvas: [usize; FUNCTIONS],
    count: usize,
    calls: usize,
    after_days: usize,
}

impl Watched {
    fn reads(&self) -> bool {
        self.count > 1
    }

    fn index(&self, address: usize) -> Option<usize> {
        self.addresses[..self.count].iter().position(|&a| a == address)
    }
}

/// Lock-free, heap-free atomic state read and updated by the VEH handler and
/// watchdog thread during an active watch session.
pub(super) struct ActiveWatch {
    active: AtomicBool,
    /// Reads are watched too, the pages inaccessible, and what is read kept.
    reads_on: AtomicBool,
    /// Writes to what was read before are marked.
    mark: AtomicBool,
    /// Only what `eu4.exe`'s own code reads is kept (the drawing's watch).
    game_reads_only: AtomicBool,
    /// Only writes to what was read before are recorded, by who wrote them
    /// ([`drawing`]'s second part).
    who_wrote: AtomicBool,
    protection: AtomicU32,
    seen_count: AtomicUsize,
    seen_full: AtomicU64,
    marked: AtomicU64,
    blocks: AtomicUsize,
    ranges: AtomicUsize,
    writes: AtomicU64,
    /// The groups the main thread's reads and writes made: the watched call
    /// goes on while new ones come, not while a loop waits, reading the same
    /// again.
    main_groups: AtomicU64,
    ungrouped: AtomicU64,
    base: AtomicUsize,
    image_end: AtomicUsize,
    main_thread: AtomicU32,
    held_count: AtomicUsize,
    opened: AtomicUsize,
    /// The watchdog's thread, which is never held.
    watchdog_thread: AtomicU32,
    /// The main thread's stack, as the watched call began, for the watchdog.
    main_stack: [AtomicUsize; 2],
    /// The watch was given up by the watchdog.
    given_up: AtomicBool,
    /// The main thread's calls when the watchdog gave up, innermost first.
    stuck: [AtomicU64; FRAMES],
}

impl ActiveWatch {
    const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            reads_on: AtomicBool::new(false),
            mark: AtomicBool::new(false),
            game_reads_only: AtomicBool::new(false),
            who_wrote: AtomicBool::new(false),
            protection: AtomicU32::new(PAGE_READONLY),
            seen_count: AtomicUsize::new(0),
            seen_full: AtomicU64::new(0),
            marked: AtomicU64::new(0),
            blocks: AtomicUsize::new(0),
            ranges: AtomicUsize::new(0),
            writes: AtomicU64::new(0),
            main_groups: AtomicU64::new(0),
            ungrouped: AtomicU64::new(0),
            base: AtomicUsize::new(0),
            image_end: AtomicUsize::new(0),
            main_thread: AtomicU32::new(0),
            held_count: AtomicUsize::new(0),
            opened: AtomicUsize::new(0),
            watchdog_thread: AtomicU32::new(0),
            main_stack: [AtomicUsize::new(0), AtomicUsize::new(0)],
            given_up: AtomicBool::new(false),
            stuck: [const { AtomicU64::new(0) }; FRAMES],
        }
    }

    pub(super) fn set_game_reads_only(&self, on: bool) {
        self.game_reads_only.store(on, Ordering::Release);
    }

    pub(super) fn set_who_wrote(&self, on: bool) {
        self.who_wrote.store(on, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DateGateOutcome {
    AlreadyBegun,
    Waiting,
    JustBegun,
}

/// Counts consecutive in-game days before a function write-watch activates,
/// resetting if the date jumps backwards or forwards by more than a month
/// (such as loading a save).
struct DateGate {
    last_date: AtomicI64,
    days: AtomicUsize,
    begun: AtomicBool,
}

impl DateGate {
    const fn new() -> Self {
        Self { last_date: AtomicI64::new(i64::MIN), days: AtomicUsize::new(0), begun: AtomicBool::new(false) }
    }

    fn is_begun(&self, after_days: usize) -> bool {
        after_days == 0 || self.begun.load(Ordering::Relaxed)
    }

    fn observe(&self, date: i32, after_days: usize) -> DateGateOutcome {
        if self.is_begun(after_days) {
            return DateGateOutcome::AlreadyBegun;
        }
        let date = date as i64;
        let last = self.last_date.swap(date, Ordering::Relaxed);
        // A date is hours; a step of more than a month is a load, not days.
        match (last != i64::MIN).then(|| date.checked_sub(last)).flatten() {
            Some(0) => {}
            Some(step) if step > 0 && step <= 31 * 24 => {
                self.days.fetch_add(step as usize / 24, Ordering::Relaxed);
            }
            _ => self.days.store(0, Ordering::Relaxed),
        }
        if self.days.load(Ordering::Relaxed) >= after_days {
            self.begun.store(true, Ordering::Relaxed);
            DateGateOutcome::JustBegun
        } else {
            DateGateOutcome::Waiting
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnterDecision {
    Ignore,
    Nested,
    Start { index: usize, reads: bool, first_read: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaveStep {
    Ignore,
    Nested,
    /// Outer watched call is returning; caller must `stop()` before calling
    /// [`WatchRound::finish_leave`].
    Finish {
        index: usize,
    },
}

/// Tracks the active watched call, its recursion depth, the `reads-before`
/// bitmask for the current round, and how many complete rounds have run.
struct WatchRound {
    calls: AtomicUsize,
    watching: AtomicUsize,
    watching_address: AtomicUsize,
    watching_thread: AtomicU32,
    depth: AtomicUsize,
    read_done: AtomicU64,
}

impl WatchRound {
    const fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            watching: AtomicUsize::new(NONE),
            watching_address: AtomicUsize::new(0),
            watching_thread: AtomicU32::new(0),
            depth: AtomicUsize::new(0),
            read_done: AtomicU64::new(0),
        }
    }

    fn current_call(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn enter(
        &self,
        watched: Option<&Watched>,
        tid: u32,
        observed: impl FnOnce() -> Option<usize>,
        is_world_thread: bool,
        begun: impl FnOnce(&Watched) -> bool,
    ) -> EnterDecision {
        // While a watch is on, a call of the watched function within itself
        // only counts; `observed()` reads the heap-backed hooks registry, so
        // only evaluate it after ruling out unrelated threads.
        if self.watching.load(Ordering::SeqCst) != NONE {
            if tid == self.watching_thread.load(Ordering::Acquire) && observed() == Some(self.watching_address.load(Ordering::SeqCst)) {
                self.depth.fetch_add(1, Ordering::SeqCst);
                return EnterDecision::Nested;
            }
            return EnterDecision::Ignore;
        }
        let Some(w) = watched else { return EnterDecision::Ignore };
        let Some(address) = observed() else { return EnterDecision::Ignore };
        let Some(index) = w.index(address) else { return EnterDecision::Ignore };
        if !is_world_thread || !begun(w) || self.calls.load(Ordering::SeqCst) >= w.calls {
            return EnterDecision::Ignore;
        }
        let done = self.read_done.load(Ordering::SeqCst);
        let reads = index > 0;
        if reads && done & (1 << (index - 1)) != 0 {
            return EnterDecision::Ignore;
        }
        // The watched call waits for something read before it in its round.
        if !reads && w.reads() && done == 0 {
            return EnterDecision::Ignore;
        }
        self.watching_thread.store(tid, Ordering::Release);
        self.watching.store(index, Ordering::SeqCst);
        self.watching_address.store(address, Ordering::SeqCst);
        self.depth.store(0, Ordering::SeqCst);
        EnterDecision::Start { index, reads, first_read: reads && done == 0 }
    }

    fn abort_start(&self) {
        self.watching.store(NONE, Ordering::SeqCst);
        self.watching_thread.store(0, Ordering::Release);
    }

    /// Checks whether a returning call belongs to the active watch, evaluating
    /// `observed` only when `tid` matches the watching thread.
    fn check_leave(&self, tid: u32, observed: impl FnOnce() -> Option<usize>) -> LeaveStep {
        let index = self.watching.load(Ordering::SeqCst);
        if index == NONE || tid != self.watching_thread.load(Ordering::Acquire) || observed() != Some(self.watching_address.load(Ordering::SeqCst)) {
            return LeaveStep::Ignore;
        }
        if self.depth.load(Ordering::SeqCst) > 0 {
            self.depth.fetch_sub(1, Ordering::SeqCst);
            return LeaveStep::Nested;
        }
        LeaveStep::Finish { index }
    }

    /// Commits completion of the outer watched call after `stop()` has restored
    /// memory protections and resumed suspended threads. Returns
    /// `(call_number, is_read)`.
    fn finish_leave(&self, index: usize) -> (usize, bool) {
        self.watching.store(NONE, Ordering::SeqCst);
        self.watching_thread.store(0, Ordering::Release);
        let call_number = self.calls.load(Ordering::SeqCst);
        if index > 0 {
            self.read_done.fetch_or(1 << (index - 1), Ordering::SeqCst);
        } else {
            self.read_done.store(0, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
        (call_number, index > 0)
    }
}

/// Private virtual-memory query seam so protected-range planning, coalescing,
/// and kept-page exclusion can be unit-tested without calling `VirtualQuery`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionInfo {
    base: usize,
    size: usize,
    state: u32,
    protect: u32,
}

trait MemoryQuery {
    fn query(&self, addr: usize) -> Option<RegionInfo>;
}

struct OsMemoryQuery;

impl MemoryQuery for OsMemoryQuery {
    fn query(&self, addr: usize) -> Option<RegionInfo> {
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { VirtualQuery(addr as _, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            return None;
        }
        Some(RegionInfo { base: info.BaseAddress as usize, size: info.RegionSize, state: info.State, protect: info.Protect })
    }
}

static WATCHED: OnceLock<Watched> = OnceLock::new();
static ARENA: OnceLock<Arena> = OnceLock::new();
pub(super) static ACTIVE_WATCH: ActiveWatch = ActiveWatch::new();
static DATE_GATE: DateGate = DateGate::new();
static ROUND: WatchRound = WatchRound::new();
/// What the watch's start said, for the report.
pub(super) static STARTED: Mutex<String> = Mutex::new(String::new());
/// What `let-run` names: the threads that start in these modules go on.
static LET_RUN: OnceLock<Vec<String>> = OnceLock::new();
/// ntdll's `NtQueryInformationThread`, for where a thread starts.
type QueryThread = unsafe extern "system" fn(HANDLE, u32, *mut std::ffi::c_void, u32, *mut u32) -> i32;
static QUERY_THREAD: OnceLock<Option<QueryThread>> = OnceLock::new();

/// The file name of the module a thread starts in, lowercase, if any.
fn start_module(thread: HANDLE) -> Option<String> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    let query = *QUERY_THREAD.get_or_init(|| {
        let ntdll = unsafe { GetModuleHandleA(c"ntdll.dll".as_ptr() as _) };
        let f = unsafe { GetProcAddress(ntdll, c"NtQueryInformationThread".as_ptr() as _) }?;
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryThread>(f) })
    });
    let mut start = 0usize;
    // ThreadQuerySetWin32StartAddress
    if unsafe { query?(thread, 9, &mut start as *mut usize as _, 8, std::ptr::null_mut()) } < 0 {
        return None;
    }
    place(start as u64).split('+').next().filter(|m| m.contains('.')).map(str::to_lowercase)
}

/// Opens the process's other threads, into the arena.
fn open_threads(a: &Arena) -> usize {
    let (process, me) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return 0;
    }
    let let_run = LET_RUN.get().map_or(&[][..], Vec::as_slice);
    let watchdog = ACTIVE_WATCH.watchdog_thread.load(Ordering::Relaxed);
    let mut n = 0;
    let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more && n < HELD {
        // The threads that write a save's countries and provinces or
        // precompute daily army strengths with the main thread go on, and
        // their writes are watched too.
        let framework_worker = eu4_harmony_core_base::is_worker_thread(entry.th32ThreadID);
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me && entry.th32ThreadID != watchdog && !framework_worker {
            let h = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, entry.th32ThreadID) };
            // A thread of a module `let-run` names goes on, what it reads and
            // writes recorded as another thread's.
            let runs = !h.is_null() && !let_run.is_empty() && start_module(h).is_some_and(|m| let_run.contains(&m));
            if runs {
                unsafe { CloseHandle(h) };
            } else if !h.is_null() {
                unsafe { *a.held.add(n) = h };
                n += 1;
            }
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    n
}

/// Suspends the threads opened, each stopped once its context can be read.
fn hold(a: &Arena, n: usize) {
    for i in 0..n {
        let h = unsafe { *a.held.add(i) };
        if unsafe { SuspendThread(h) } != u32::MAX {
            let mut context: CONTEXT = unsafe { std::mem::zeroed() };
            context.ContextFlags = CONTEXT_CONTROL_AMD64;
            unsafe { GetThreadContext(h, &mut context) };
        }
    }
    ACTIVE_WATCH.held_count.store(n, Ordering::Release);
}

/// Lets the held threads go on, and closes every thread opened.
fn let_go(a: &Arena, opened: usize) {
    let held = ACTIVE_WATCH.held_count.swap(0, Ordering::AcqRel);
    for i in 0..opened.max(held) {
        let h = unsafe { *a.held.add(i) };
        unsafe {
            if i < held {
                ResumeThread(h);
            }
            CloseHandle(h);
        }
    }
}

fn reserve<T>(bytes: usize, commit: bool) -> *mut T {
    let kind = if commit { MEM_RESERVE | MEM_COMMIT } else { MEM_RESERVE };
    unsafe { VirtualAlloc(std::ptr::null(), bytes, kind, PAGE_READWRITE).cast::<T>() }
}

/// Commits the arena's pages up to `bytes` past `start`, as a list grows.
fn commit(start: *mut u8, bytes: usize) -> bool {
    !unsafe { VirtualAlloc(start as _, bytes.max(1), MEM_COMMIT, PAGE_READWRITE) }.is_null()
}

fn arena() -> Option<&'static Arena> {
    if let Some(a) = ARENA.get() {
        return Some(a);
    }
    let held: *mut HANDLE = reserve(HELD * std::mem::size_of::<HANDLE>(), true);
    let groups: *mut Group = reserve(GROUPS * std::mem::size_of::<Group>(), true);
    let pending: *mut Pending = reserve(THREADS * std::mem::size_of::<Pending>(), true);
    let blocks: *mut Block = reserve(BLOCKS_RESERVED, false);
    let ranges: *mut Range = reserve(RANGES_RESERVED, false);
    let seen: *mut AtomicU64 = reserve(SEEN * std::mem::size_of::<AtomicU64>(), true);
    let pages: *mut AtomicU64 = reserve(PAGES * std::mem::size_of::<AtomicU64>(), true);
    if held.is_null() || groups.is_null() || pending.is_null() || blocks.is_null() || ranges.is_null() || seen.is_null() || pages.is_null() {
        return None;
    }
    let _ = ARENA.set(Arena { held, groups, pending, blocks, ranges, seen, pages });
    ARENA.get()
}

fn ranges(a: &Arena) -> &'static [Range] {
    unsafe { std::slice::from_raw_parts(a.ranges, ACTIVE_WATCH.ranges.load(Ordering::Acquire)) }
}

fn blocks(a: &Arena) -> &'static [Block] {
    unsafe { std::slice::from_raw_parts(a.blocks, ACTIVE_WATCH.blocks.load(Ordering::Acquire)) }
}

fn find_range(ranges: &[Range], address: usize) -> Option<Range> {
    let i = ranges.partition_point(|x| x.end <= address);
    ranges.get(i).filter(|x| x.start <= address).copied()
}

fn find_block(blocks: &[Block], address: usize) -> Option<Block> {
    let i = blocks.partition_point(|x| x.start <= address);
    i.checked_sub(1).map(|i| blocks[i]).filter(|x| address < x.start + x.size)
}

/// The protected range holding `address`.
fn range_of(a: &Arena, address: usize) -> Option<Range> {
    find_range(ranges(a), address)
}

/// The block that held `address` when the call began.
fn block_of(a: &Arena, address: usize) -> Option<Block> {
    find_block(blocks(a), address)
}

/// Every busy block of the process heap, sorted, into the arena; the heap
/// is locked meanwhile, so that it does not change while it is walked.
fn take_blocks(a: &Arena) -> Result<usize, String> {
    let heap = unsafe { GetProcessHeap() };
    let mut n = 0usize;
    let mut committed = 0usize;
    let mut entry: PROCESS_HEAP_ENTRY = unsafe { std::mem::zeroed() };
    while unsafe { HeapWalk(heap, &mut entry) } != 0 {
        if entry.wFlags as u32 & PROCESS_HEAP_ENTRY_BUSY == 0 {
            continue;
        }
        let need = (n + 1) * std::mem::size_of::<Block>();
        if need > committed {
            if need > BLOCKS_RESERVED || !commit(a.blocks as *mut u8, committed + (64 << 20)) {
                return Err(format!("more than {n} blocks"));
            }
            committed = (committed + (64 << 20)).min(BLOCKS_RESERVED);
        }
        unsafe { *a.blocks.add(n) = Block { start: entry.lpData as usize, size: entry.cbData as usize } };
        n += 1;
    }
    let all = unsafe { std::slice::from_raw_parts_mut(a.blocks, n) };
    all.sort_unstable_by_key(|b| b.start);
    Ok(n)
}

/// The ranges being made, in the arena.
struct Ranges<'a> {
    arena: &'a Arena,
    n: usize,
    committed: usize,
}

impl Ranges<'_> {
    fn push(&mut self, start: usize, end: usize, protection: u32) -> Result<(), String> {
        if start >= end {
            return Ok(());
        }
        let need = (self.n + 1) * std::mem::size_of::<Range>();
        if need > self.committed {
            if need > RANGES_RESERVED || !commit(self.arena.ranges as *mut u8, self.committed + (1 << 20)) {
                return Err(format!("more than {} ranges", self.n));
            }
            self.committed += 1 << 20;
        }
        let previous = (self.n > 0).then(|| unsafe { &mut *self.arena.ranges.add(self.n - 1) });
        match previous {
            Some(p) if p.end == start && p.protection == protection => p.end = end,
            _ => {
                unsafe { *self.arena.ranges.add(self.n) = Range { start, end, protection } };
                self.n += 1;
            }
        }
        Ok(())
    }
}

/// Coalesces sorted heap blocks into merged page-aligned `[start, end)` spans.
fn merge_block_pages(blocks: &[Block]) -> Vec<(usize, usize)> {
    let mut pages = Vec::new();
    let mut last: Option<(usize, usize)> = None;
    for b in blocks {
        let (start, end) = (b.start & !(PAGE - 1), (b.start + b.size).next_multiple_of(PAGE));
        last = match last {
            Some((s, e)) if start <= e => Some((s, e.max(end))),
            Some(done) => {
                pages.push(done);
                Some((start, end))
            }
            None => Some((start, end)),
        };
    }
    pages.extend(last);
    pages
}

/// Intersects `pages` with committed writable regions returned by `query`,
/// splitting around sorted `kept` pages and forwarding surviving segments to
/// `push`.
fn plan_protected_ranges(
    mut pages: Vec<(usize, usize)>,
    kept: &[usize],
    query: &impl MemoryQuery,
    push: &mut impl FnMut(usize, usize, u32) -> Result<(), String>,
) -> Result<(), String> {
    pages.sort_unstable();
    for (start, end) in pages {
        let mut at = start;
        while at < end {
            let Some(info) = query.query(at) else { break };
            let region_end = (info.base + info.size).min(end);
            if region_end <= at {
                break;
            }
            let writable = info.protect == PAGE_READWRITE || info.protect == PAGE_WRITECOPY;
            if info.state == MEM_COMMIT && writable {
                let mut from = at;
                for &page in kept.iter().filter(|&&p| (at..region_end).contains(&p)) {
                    push(from, page, info.protect)?;
                    from = page + PAGE;
                }
                push(from, region_end, info.protect)?;
            }
            at = region_end;
        }
    }
    Ok(())
}

/// The pages to make read-only: those of the blocks and the image's
/// writable sections, merged, and of them the committed ones that are
/// writable now, each with its protection; but not the `kept` pages, sorted,
/// which the exception's own dispatch writes to. With `only_seen`, only the
/// pages of the eight bytes the table of what was read holds.
fn take_ranges(a: &Arena, m: &Memory, kept: &[usize], only_seen: bool) -> Result<usize, String> {
    let mut pages: Vec<(usize, usize)> = Vec::new();
    if only_seen {
        for i in 0..SEEN {
            let key = unsafe { &*a.seen.add(i) }.load(Ordering::Relaxed) as usize;
            if key != 0 {
                pages.push((key & !(PAGE - 1), (key & !(PAGE - 1)) + PAGE));
            }
        }
        pages.sort_unstable();
        pages.dedup();
    } else {
        let image = unsafe { analysis::loaded(m.base) };
        pages.extend(pe::sections_with_flag(image, m.base, pe::SECTION_WRITE));
        pages.extend(merge_block_pages(blocks(a)));
    }
    let mut ranges = Ranges { arena: a, n: 0, committed: 0 };
    plan_protected_ranges(pages, kept, &OsMemoryQuery, &mut |start, end, prot| ranges.push(start, end, prot))?;
    Ok(ranges.n)
}

fn pending(a: &Arena, thread: u32) -> Option<&'static Pending> {
    let start = thread as usize % THREADS;
    for i in 0..THREADS {
        let p = unsafe { &*a.pending.add((start + i) % THREADS) };
        match p.thread.compare_exchange(0, thread, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Some(p),
            Err(t) if t == thread => return Some(p),
            Err(_) => {}
        }
    }
    None
}

/// Counts a stop on `page`; whether it is the page's last watched one.
fn page_done(a: &Arena, page: usize) -> bool {
    let key = page as u64;
    let start = ((key >> 12).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 42) as usize % PAGES;
    for i in 0..64 {
        let slot = unsafe { &*a.pages.add((start + i) % PAGES) };
        let v = slot.load(Ordering::Relaxed);
        if v == 0 {
            if slot.compare_exchange(0, key | 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                return false;
            }
            continue;
        }
        if v & !0xfff == key {
            let n = slot.fetch_add(1, Ordering::Relaxed) & 0xfff;
            return n + 1 >= PAGE_STOPS;
        }
    }
    false
}

fn protect(page: usize, protection: u32) {
    let mut old = 0u32;
    unsafe { VirtualProtect(page as _, PAGE, protection, &mut old) };
}

/// The return addresses of the calls `context` is in, innermost first.
fn frames(context: &CONTEXT) -> [u64; FRAMES] {
    let (mut low, mut high) = (0usize, 0usize);
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    frames_in(context, low, high)
}

/// [`frames`] of a thread whose stack lies from `low` to `high`.
fn frames_in(context: &CONTEXT, low: usize, high: usize) -> [u64; FRAMES] {
    let mut out = [0u64; FRAMES];
    let mut c = *context;
    for slot in out.iter_mut() {
        let mut image = 0u64;
        let entry = unsafe { RtlLookupFunctionEntry(c.Rip, &mut image, std::ptr::null_mut()) };
        if entry.is_null() {
            let rsp = c.Rsp as usize;
            if rsp < low || rsp + 8 > high {
                break;
            }
            c.Rip = unsafe { *(rsp as *const u64) };
            c.Rsp += 8;
        } else {
            let mut data = std::ptr::null_mut();
            let mut frame = 0u64;
            unsafe { RtlVirtualUnwind(UNW_FLAG_NHANDLER, image, c.Rip, entry, &mut c, &mut data, &mut frame, std::ptr::null_mut()) };
        }
        if c.Rip == 0 || (c.Rsp as usize) < low || c.Rsp as usize > high {
            break;
        }
        *slot = c.Rip;
    }
    out
}

fn seen_slot(key: u64, i: usize) -> usize {
    ((key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) as usize + i) % SEEN
}

/// Keeps `key` in the table of what was read.
fn see(a: &Arena, key: u64) {
    for i in 0..64 {
        let slot = unsafe { &*a.seen.add(seen_slot(key, i)) };
        match slot.compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                ACTIVE_WATCH.seen_count.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(k) if k == key => return,
            Err(_) => {}
        }
    }
    ACTIVE_WATCH.seen_full.fetch_add(1, Ordering::Relaxed);
}

fn was_seen(a: &Arena, key: u64) -> bool {
    for i in 0..64 {
        match unsafe { &*a.seen.add(seen_slot(key, i)) }.load(Ordering::Acquire) {
            0 => return false,
            k if k == key => return true,
            _ => {}
        }
    }
    false
}

fn record(a: &Arena, context: &CONTEXT, address: usize, thread: u32, kind: u8) {
    ACTIVE_WATCH.writes.fetch_add(1, Ordering::Relaxed);
    let base = ACTIVE_WATCH.base.load(Ordering::Relaxed);
    let image_end = ACTIVE_WATCH.image_end.load(Ordering::Relaxed);
    let (class, block) = if (base..image_end).contains(&address) {
        (STATIC, None)
    } else {
        match block_of(a, address) {
            Some(b) => (BLOCK, Some(b)),
            None => (NEW, None),
        }
    };
    // What a reading call keeps of what it touched, and a marking call
    // looks for: a block by its start, `eu4.exe`'s data by its eight bytes.
    // The drawing's watch keeps the eight bytes read wherever they are: a
    // block it reads may be an array of all the provinces, which the day
    // writes all over.
    let game_reads_only = ACTIVE_WATCH.game_reads_only.load(Ordering::Relaxed);
    let who_wrote = ACTIVE_WATCH.who_wrote.load(Ordering::Relaxed);
    let by_word = game_reads_only || who_wrote;
    let what = match block {
        _ if by_word => address as u64 & !7,
        Some(b) => b.start as u64,
        None if class == STATIC => address as u64 & !7,
        None => 0,
    };
    let mut seen = 0u8;
    if what != 0 {
        if ACTIVE_WATCH.reads_on.load(Ordering::Relaxed) {
            let by_game = (base as u64..image_end as u64).contains(&context.Rip);
            if by_game || !game_reads_only {
                see(a, what);
            }
        } else if ACTIVE_WATCH.mark.load(Ordering::Relaxed) && was_seen(a, what) {
            seen = 1;
            ACTIVE_WATCH.marked.fetch_add(1, Ordering::Relaxed);
        }
    }
    if who_wrote && seen == 0 {
        return;
    }
    let main = if who_wrote {
        match eu4_harmony_core_base::current_thread_role() {
            eu4_harmony_core_base::ThreadRole::Simulation | eu4_harmony_core_base::ThreadRole::SimParallelWorker => {
                if eu4_harmony_core_render::drawing::sim_holds_presentation() {
                    MAIN_LOCKED
                } else {
                    MAIN_UNLOCKED
                }
            }
            eu4_harmony_core_base::ThreadRole::Main | eu4_harmony_core_base::ThreadRole::MainParallelWorker => {
                if eu4_harmony_core_base::sim_thread() != 0 {
                    // Under the inverted two-thread model, the OS main-thread
                    // domain is the presenting side whose reads were captured.
                    DRAWING_THREAD
                } else if eu4_harmony_core_render::drawing::main_holds() {
                    MAIN_LOCKED
                } else {
                    MAIN_UNLOCKED
                }
            }
            eu4_harmony_core_base::ThreadRole::Background => OTHER_THREAD,
        }
    } else {
        (thread == ACTIVE_WATCH.main_thread.load(Ordering::Relaxed)) as u8
    };
    let frames = frames(context);
    // FNV-1a over the instruction, the calls, the class, the thread, the
    // kind and the mark.
    let mut key = 0xcbf2_9ce4_8422_2325u64;
    for v in [context.Rip, class as u64, main as u64, kind as u64, seen as u64].into_iter().chain(frames[..KEY_FRAMES].iter().copied()) {
        key = (key ^ v).wrapping_mul(0x100_0000_01b3);
    }
    let key = key.max(1);
    let start = key as usize % GROUPS;
    for i in 0..64 {
        let g = unsafe { &mut *a.groups.add((start + i) % GROUPS) };
        match g.key.compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                if main == 1 || who_wrote {
                    ACTIVE_WATCH.main_groups.fetch_add(1, Ordering::Relaxed);
                }
                g.rip = context.Rip;
                g.frames = frames;
                g.class = class;
                g.main = main;
                g.kind = kind;
                g.seen = seen;
                g.address = address as u64;
                g.block = block.map_or(0, |b| b.start as u64);
                g.block_size = block.map_or(0, |b| b.size as u64);
                g.count.fetch_add(1, Ordering::Release);
                return;
            }
            Err(k) if k == key => {
                g.count.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(_) => {}
        }
    }
    ACTIVE_WATCH.ungrouped.fetch_add(1, Ordering::Relaxed);
}

#[called_by_game]
unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    let Some(a) = ARENA.get() else { return CONTINUE_SEARCH };
    let (record_, context) = (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord);
    let thread = GetCurrentThreadId();
    match record_.ExceptionCode {
        // A write, or a read while reads are watched: the pages are
        // inaccessible only then.
        EXCEPTION_ACCESS_VIOLATION
            if record_.NumberParameters >= 2
                && (record_.ExceptionInformation[0] == 1 || record_.ExceptionInformation[0] == 0 && ACTIVE_WATCH.reads_on.load(Ordering::Acquire)) =>
        {
            let kind = if record_.ExceptionInformation[0] == 1 { WRITE } else { READ };
            let address = record_.ExceptionInformation[1];
            let Some(range) = range_of(a, address) else { return CONTINUE_SEARCH };
            let page = address & !(PAGE - 1);
            protect(page, range.protection);
            if !ACTIVE_WATCH.active.load(Ordering::Acquire) {
                // The watch ended while this write was on its way.
                return CONTINUE_EXECUTION;
            }
            record(a, context, address, thread, kind);
            // The drawing's reads: a page read often enough stays open.
            let open = ACTIVE_WATCH.game_reads_only.load(Ordering::Relaxed) && page_done(a, page);
            if let Some(p) = pending(a, thread) {
                let slot = if p.pages[0].load(Ordering::Relaxed) == 0 { 0 } else { 1 };
                p.pages[slot].store(page | open as usize, Ordering::Relaxed);
            }
            context.EFlags |= TRAP_FLAG;
            CONTINUE_EXECUTION
        }
        EXCEPTION_SINGLE_STEP => {
            let Some(p) = pending(a, thread) else { return CONTINUE_SEARCH };
            let pages = [p.pages[0].swap(0, Ordering::Relaxed), p.pages[1].swap(0, Ordering::Relaxed)];
            if pages == [0, 0] {
                return CONTINUE_SEARCH;
            }
            if ACTIVE_WATCH.active.load(Ordering::Acquire) {
                // A page marked open (bit 0) keeps its own protection.
                for page in pages.into_iter().filter(|&p| p != 0 && p & 1 == 0) {
                    protect(page, ACTIVE_WATCH.protection.load(Ordering::Relaxed));
                }
            }
            context.EFlags &= !TRAP_FLAG;
            CONTINUE_EXECUTION
        }
        _ => CONTINUE_SEARCH,
    }
}

/// Watches the call on its way: its reads too when `reads`, into the table
/// of what was read, emptied first at the round's first reading call; or
/// its writes, those to what the round's reading calls read marked.
fn start(m: &Memory, reads: bool, first_read: bool) -> Result<String, String> {
    start_on(m, Watch { reads, first_read, thread: eu4_harmony_core_base::main_thread(), hold: true, only_seen: false })
}

/// What a watch watches: reads or writes, the thread it is for, whether the
/// other threads are held, whether only what was read is protected.
pub(super) struct Watch {
    pub(super) reads: bool,
    pub(super) first_read: bool,
    pub(super) thread: u32,
    pub(super) hold: bool,
    pub(super) only_seen: bool,
}

pub(super) fn start_on(m: &Memory, w: Watch) -> Result<String, String> {
    let Watch { reads, first_read, thread, hold: holding, only_seen } = w;
    let a = arena().ok_or("no memory for the arena")?;
    static HANDLER: OnceLock<usize> = OnceLock::new();
    let entry = *HANDLER.get_or_init(|| unsafe { AddVectoredExceptionHandler(1, Some(handler)) } as usize);
    if entry == 0 {
        return Err(format!("AddVectoredExceptionHandler failed: {}", std::io::Error::last_os_error()));
    }
    // The handler's entry in the process's list is a heap block, whose count
    // of the calls under way the dispatch of every exception writes, holding
    // the list's lock: read-only, the first exception waits on itself. The
    // count lies in the entry or, in some Windows versions, in a block of its
    // own the entry points to at +0x10.
    let mut kept = vec![entry & !(PAGE - 1), (entry + 0x30) & !(PAGE - 1)];
    if let Ok(count) = eu4_harmony_core_native::memory().ok_or(()).and_then(|m| m.ptr(entry + 0x10).map_err(|_| ())) {
        if count != 0 {
            kept.extend([count & !(PAGE - 1), (count + 8) & !(PAGE - 1)]);
        }
    }
    kept.sort_unstable();
    kept.dedup();
    unsafe { std::ptr::write_bytes(a.groups, 0, GROUPS) };
    if reads {
        unsafe { std::ptr::write_bytes(a.pages, 0, PAGES) };
    }
    if first_read {
        unsafe { std::ptr::write_bytes(a.seen, 0, SEEN) };
        ACTIVE_WATCH.seen_count.store(0, Ordering::Relaxed);
        ACTIVE_WATCH.seen_full.store(0, Ordering::Relaxed);
    }
    let protection = if reads { PAGE_NOACCESS } else { PAGE_READONLY };
    ACTIVE_WATCH.protection.store(protection, Ordering::Relaxed);
    ACTIVE_WATCH.reads_on.store(reads, Ordering::Release);
    ACTIVE_WATCH.mark.store(!reads && ACTIVE_WATCH.seen_count.load(Ordering::Relaxed) > 0, Ordering::Release);
    ACTIVE_WATCH.marked.store(0, Ordering::Relaxed);
    ACTIVE_WATCH.writes.store(0, Ordering::Relaxed);
    ACTIVE_WATCH.ungrouped.store(0, Ordering::Relaxed);
    ACTIVE_WATCH.base.store(m.base, Ordering::Relaxed);
    ACTIVE_WATCH.image_end.store(m.base + unsafe { analysis::loaded(m.base) }.len(), Ordering::Relaxed);
    ACTIVE_WATCH.main_thread.store(thread, Ordering::Relaxed);
    let (mut low, mut high) = (0usize, 0usize);
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    ACTIVE_WATCH.main_stack[0].store(low, Ordering::Relaxed);
    ACTIVE_WATCH.main_stack[1].store(high, Ordering::Relaxed);
    ACTIVE_WATCH.given_up.store(false, Ordering::Relaxed);
    let began = std::time::Instant::now();
    let threads = if holding { open_threads(a) } else { 0 };
    ACTIVE_WATCH.opened.store(threads, Ordering::Release);
    let heap = unsafe { GetProcessHeap() };
    // The heap stays locked until the other threads are held, so that none
    // makes a block after the walk, and none is held with the heap's lock;
    // the lists are in the arena, outside it.
    unsafe { HeapLock(heap) };
    let taken = take_blocks(a);
    ACTIVE_WATCH.blocks.store(*taken.as_ref().unwrap_or(&0), Ordering::Release);
    let ranges = taken.and_then(|_| take_ranges(a, m, &kept, only_seen));
    if let Ok(n) = ranges {
        hold(a, threads);
        ACTIVE_WATCH.ranges.store(n, Ordering::Release);
        ACTIVE_WATCH.active.store(true, Ordering::Release);
        for r in self::ranges(a) {
            let mut old = 0u32;
            unsafe { VirtualProtect(r.start as _, r.end - r.start, protection, &mut old) };
        }
    }
    unsafe { HeapUnlock(heap) };
    let n = ranges?;
    let bytes: usize = self::ranges(a).iter().map(|r| r.end - r.start).sum();
    Ok(format!(
        "{threads} other threads held, {} blocks, {n} ranges of {} MB {} in {} ms",
        ACTIVE_WATCH.blocks.load(Ordering::Relaxed),
        bytes >> 20,
        if reads { "inaccessible" } else { "read-only" },
        began.elapsed().as_millis()
    ))
}

pub(super) fn stop() {
    let Some(a) = ARENA.get() else { return };
    ACTIVE_WATCH.active.store(false, Ordering::Release);
    for r in ranges(a) {
        let mut old = 0u32;
        unsafe { VirtualProtect(r.start as _, r.end - r.start, r.protection, &mut old) };
    }
    let_go(a, ACTIVE_WATCH.opened.swap(0, Ordering::AcqRel));
}

/// Ends a watch that has seen nothing new of the main thread for `seconds`: it
/// then waits on a thread held, or on a lock one has, maybe in a loop. Where it waits is kept for
/// the report, and the threads go on.
fn watchdog(seconds: u64) {
    ACTIVE_WATCH.watchdog_thread.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
    let (mut last, mut quiet) = (u64::MAX, 0u64);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if !ACTIVE_WATCH.active.load(Ordering::Acquire) {
            (last, quiet) = (u64::MAX, 0);
            continue;
        }
        let seen = ACTIVE_WATCH.main_groups.load(Ordering::Relaxed);
        if seen != last {
            (last, quiet) = (seen, 0);
            continue;
        }
        quiet += 500;
        if quiet < seconds * 1000 {
            continue;
        }
        // Nothing here reads the heap until the watch has ended.
        let main = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, ACTIVE_WATCH.main_thread.load(Ordering::Relaxed)) };
        if !main.is_null() {
            if unsafe { SuspendThread(main) } != u32::MAX {
                let mut context: CONTEXT = unsafe { std::mem::zeroed() };
                context.ContextFlags = CONTEXT_FULL_AMD64;
                if unsafe { GetThreadContext(main, &mut context) } != 0 {
                    let calls = frames_in(&context, ACTIVE_WATCH.main_stack[0].load(Ordering::Relaxed), ACTIVE_WATCH.main_stack[1].load(Ordering::Relaxed));
                    for (slot, f) in ACTIVE_WATCH.stuck.iter().zip(std::iter::once(context.Rip).chain(calls)) {
                        slot.store(f, Ordering::Relaxed);
                    }
                }
                unsafe { ResumeThread(main) };
            }
            unsafe { CloseHandle(main) };
        }
        ACTIVE_WATCH.given_up.store(true, Ordering::Release);
        stop();
        let calls: Vec<String> = ACTIVE_WATCH.stuck.iter().map(|f| f.load(Ordering::Relaxed)).take_while(|&f| f != 0).map(place).collect();
        log!("write watch: given up after {seconds} s with nothing watched, the main thread at {}", calls.join(" < "));
        (last, quiet) = (u64::MAX, 0);
    }
}

/// `eu4.exe` RVAs as such, other code as its module and offset.
fn place(address: u64) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };
    let base = ACTIVE_WATCH.base.load(Ordering::Relaxed) as u64;
    if (base..ACTIVE_WATCH.image_end.load(Ordering::Relaxed) as u64).contains(&address) {
        return format!("{:#x}", address - base);
    }
    let mut module = std::ptr::null_mut();
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    if unsafe { GetModuleHandleExW(flags, address as _, &mut module) } == 0 {
        return format!("{address:#x}");
    }
    let mut name = [0u16; 260];
    let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    let file = path.rsplit('\\').next().unwrap_or(&path).to_string();
    format!("{file}+{:#x}", address - module as u64)
}

pub(super) fn report(rva: usize, call: usize, reads: bool) {
    let Some(a) = ARENA.get() else { return };
    let mut groups: Vec<&Group> = (0..GROUPS).map(|i| unsafe { &*a.groups.add(i) }).filter(|g| g.key.load(Ordering::Acquire) != 0).collect();
    let who_wrote = ACTIVE_WATCH.who_wrote.load(Ordering::Relaxed);
    // Who wrote, the main thread without the lock first.
    let order = |g: &Group| match (who_wrote, g.main) {
        (true, MAIN_UNLOCKED) => 0,
        (true, OTHER_THREAD) => 1,
        (true, MAIN_LOCKED) => 2,
        (true, _) => 3,
        _ => 0,
    };
    groups.sort_unstable_by_key(|g| (order(g), std::cmp::Reverse(g.seen), std::cmp::Reverse(g.count.load(Ordering::Relaxed))));
    let marking = ACTIVE_WATCH.mark.load(Ordering::Relaxed);
    log!("write watch {rva:#x} #{call}: {}", STARTED.lock().unwrap_or_else(|e| e.into_inner()));
    log!(
        "write watch {rva:#x} #{call}: {} {}{} in {} groups ({} not grouped)",
        ACTIVE_WATCH.writes.load(Ordering::Relaxed),
        if reads { "reads and writes" } else { "writes" },
        if ACTIVE_WATCH.given_up.load(Ordering::Acquire) { " until the watch was given up" } else { "" },
        groups.len(),
        ACTIVE_WATCH.ungrouped.load(Ordering::Relaxed)
    );
    if reads {
        // What was read, by the size of its block: the kind of object it is.
        let mut sizes = std::collections::BTreeMap::<usize, usize>::new();
        let mut statics = 0usize;
        for i in 0..SEEN {
            let key = unsafe { &*a.seen.add(i) }.load(Ordering::Relaxed) as usize;
            if key == 0 {
                continue;
            }
            match block_of(a, key) {
                Some(b) if b.start == key => *sizes.entry(b.size).or_default() += 1,
                _ => statics += 1,
            }
        }
        log!(
            "write watch {rva:#x} #{call}: what the round read so far: {} blocks of {} sizes, {statics} statics ({} not kept)",
            sizes.values().sum::<usize>(),
            sizes.len(),
            ACTIVE_WATCH.seen_full.load(Ordering::Relaxed)
        );
        let mut by_count: Vec<(usize, usize)> = sizes.into_iter().collect();
        by_count.sort_unstable_by_key(|&(size, n)| (std::cmp::Reverse(n), size));
        for (size, n) in by_count.into_iter().take(60) {
            log!("write watch {rva:#x} #{call}: read {n} blocks of {size:#x} bytes");
        }
    }
    if marking {
        log!(
            "write watch {rva:#x} #{call}: {} writes to what the reading calls read before, in {} groups",
            ACTIVE_WATCH.marked.load(Ordering::Relaxed),
            groups.iter().filter(|g| g.seen == 1).count()
        );
    }
    // Everything a plain watch wrote; else the marked groups and the largest
    // others.
    if who_wrote {
        for (code, who) in [
            (MAIN_UNLOCKED, "the simulation thread without the lock"),
            (OTHER_THREAD, "other threads"),
            (MAIN_LOCKED, "the simulation thread with the lock"),
            (DRAWING_THREAD, "the presenting thread"),
        ] {
            let of: Vec<&&Group> = groups.iter().filter(|g| g.main == code).collect();
            let writes: u64 = of.iter().map(|g| g.count.load(Ordering::Relaxed)).sum();
            log!("write watch {rva:#x} #{call}: {writes} writes by {who} to what presentation read, in {} groups", of.len());
        }
    }
    let listed = if who_wrote {
        groups.iter().filter(|g| g.main == MAIN_UNLOCKED || g.main == OTHER_THREAD).count() + LISTED
    } else {
        groups.iter().filter(|g| g.seen == 1).count() + if reads || marking { LISTED } else { groups.len() }
    };
    for g in groups.into_iter().take(listed) {
        let class = ["static", "block", "new"][g.class as usize];
        let thread = match (who_wrote, g.main) {
            (true, MAIN_UNLOCKED) => "sim-unlocked",
            (true, MAIN_LOCKED) => "sim-locked",
            (true, DRAWING_THREAD) => "presenting",
            (true, _) => "other",
            (false, 1) => "watched",
            (false, _) => "other",
        };
        let kind = if g.kind == READ { "read" } else { "write" };
        let calls: Vec<String> = g.frames.iter().take_while(|&&f| f != 0).map(|&f| place(f)).collect();
        let target = match g.class {
            STATIC => place(g.address),
            BLOCK => format!("{:#x} bytes +{:#x}", g.block_size, g.address - g.block),
            _ => format!("{:#x}", g.address),
        };
        let seen = if g.seen == 1 { " (read before)" } else { "" };
        log!("write watch #{call}: {} {thread} {kind} {class} at {} to {target}{seen} in {}", g.count.load(Ordering::Relaxed), place(g.rip), calls.join(" < "));
    }
}

/// Whether the watch has begun: at once, or once `after-days` game days
/// have passed one after another, as the date is at the watched functions'
/// calls.
fn begun(w: &Watched, m: &Memory) -> bool {
    if DATE_GATE.is_begun(w.after_days) {
        return true;
    }
    let date = m.ptr(m.at(campaign::globals::WORLD)).and_then(|world| match world {
        0 => Err("no world".into()),
        world => m.i32(world + campaign::world::DATE),
    });
    let Ok(date) = date else { return false };
    match DATE_GATE.observe(date, w.after_days) {
        DateGateOutcome::AlreadyBegun => true,
        DateGateOutcome::Waiting => false,
        DateGateOutcome::JustBegun => {
            log!("write watch: begins after {} game days, at the date {:#x}", w.after_days, date as i64);
            true
        }
    }
}

fn before(call: &mut Call) {
    let tid = eu4_harmony_core_base::thread_id();
    let m = call.memory();
    let EnterDecision::Start { index, reads, first_read } =
        ROUND.enter(WATCHED.get(), tid, || call.observed(), eu4_harmony_core_base::current_thread_role().is_sequential_world(), |w| begun(w, &m))
    else {
        return;
    };
    let Some(w) = WATCHED.get() else { return };
    match start(&m, reads, first_read) {
        // Logged with the report: the log's lock may be a held thread's.
        Ok(what) => *STARTED.lock().unwrap_or_else(|e| e.into_inner()) = what,
        Err(e) => {
            stop();
            ROUND.abort_start();
            log!("write watch {:#x} #{}: not watched: {e}", w.rvas[index], ROUND.current_call());
        }
    }
}

fn after(call: &mut Call) {
    // Before anything else, so that the framework's own work here is not
    // watched; a return from within the watched call only counts.
    let LeaveStep::Finish { index } = ROUND.check_leave(eu4_harmony_core_base::thread_id(), || call.observed()) else {
        return;
    };
    stop();
    let (call_number, is_read) = ROUND.finish_leave(index);
    let Some(w) = WATCHED.get() else { return };
    report(w.rvas[index], call_number, is_read);
}

/// A function to observe: its RVA, its argument count and the bytes it holds
/// now.
type Function = (usize, u32, &'static str);

/// The functions dev.toml names, chosen to be watched: what the watch keeps
/// of them, and each one to observe.
pub struct Chosen(Option<(Watched, Vec<Function>)>);

/// The functions dev.toml names, when they can be watched.
pub fn chosen(m: &Memory) -> Chosen {
    let options = &super::options::options().write_watch;
    if options.function.is_empty() {
        return Chosen(None);
    }
    let image = unsafe { analysis::loaded(m.base) };
    let names: Vec<&str> = std::iter::once(options.function.as_str()).chain(options.reads_before.iter().map(String::as_str)).collect();
    if names.len() > FUNCTIONS {
        log!("write watch: {} functions, more than {FUNCTIONS}", names.len());
        return Chosen(None);
    }
    let mut watched = Watched { addresses: [0; FUNCTIONS], rvas: [0; FUNCTIONS], count: 0, calls: options.calls, after_days: options.after_days };
    let mut functions = Vec::new();
    for name in names {
        let Some(rva) = usize::from_str_radix(name.trim().trim_start_matches("0x"), 16).ok().filter(|&r| r < image.len()) else {
            log!("write watch: {name:?} is not an RVA in the game");
            return Chosen(None);
        };
        let Some(argc) = analysis::bounds(image, rva).map(|range| analysis::arguments(&image[range], rva)) else {
            log!("write watch: {rva:#x} starts no function in the exception directory");
            return Chosen(None);
        };
        if watched.index(m.base + rva).is_some() {
            log!("write watch: {rva:#x} is named twice");
            return Chosen(None);
        }
        let what = if watched.count == 0 { "writes" } else { "reads, before each watched call" };
        log!("write watch: {rva:#x}, {argc} argument(s), its {what}, the first {} round(s) on the main thread", options.calls);
        watched.addresses[watched.count] = m.base + rva;
        watched.rvas[watched.count] = rva;
        watched.count += 1;
        // The bytes there now: the watch checks nothing about the game.
        let bytes: Vec<String> = image[rva..rva + 8].iter().map(|b| format!("{b:02x}")).collect();
        functions.push((rva, argc, &*bytes.join(" ").leak()));
    }
    Chosen(Some((watched, functions)))
}

impl Chosen {
    /// Their observe points.
    pub fn points(&self) -> Vec<Point> {
        let functions = self.0.iter().flat_map(|(_, functions)| functions);
        functions.map(|&(rva, argc, bytes)| Point::observe(rva, bytes, "watched function", argc.min(12), Some(before), Some(after))).collect()
    }

    /// Watches them, or the drawing thread ([`drawing`]), with the watchdog
    /// `give-up-after` asks for.
    pub fn start(self) {
        let options = &super::options::options().write_watch;
        match self.0 {
            Some((watched, _)) if !options.drawing => {
                if WATCHED.set(watched).is_err() {
                    return;
                }
            }
            None if options.drawing => drawing::on(),
            Some(_) => {
                log!("write watch: a function and the drawing named; neither watched");
                return;
            }
            None => return,
        }
        let _ = LET_RUN.set(options.let_run.iter().map(|m| m.to_lowercase()).collect());
        if options.give_up_after > 0 {
            let seconds = options.give_up_after;
            let spawned = std::thread::Builder::new().name("write watch".into()).spawn(move || watchdog(seconds));
            if let Err(e) = spawned {
                log!("write watch: no watchdog: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockMemoryQuery(Vec<RegionInfo>);

    impl MemoryQuery for MockMemoryQuery {
        fn query(&self, addr: usize) -> Option<RegionInfo> {
            self.0.iter().copied().find(|r| (r.base..r.base + r.size).contains(&addr))
        }
    }

    fn watched_with_reads() -> Watched {
        let mut addresses = [0; FUNCTIONS];
        let mut rvas = [0; FUNCTIONS];
        addresses[0] = 0x1000;
        addresses[1] = 0x2000;
        addresses[2] = 0x3000;
        rvas[0] = 0x100;
        rvas[1] = 0x200;
        rvas[2] = 0x300;
        Watched { addresses, rvas, count: 3, calls: 2, after_days: 0 }
    }

    #[test]
    fn date_gate_counts_consecutive_days_and_resets_on_load_jump() {
        let gate = DateGate::new();
        assert_eq!(gate.observe(1000, 0), DateGateOutcome::AlreadyBegun);

        let gate = DateGate::new();
        // First observation seeds `last_date` without adding days.
        assert_eq!(gate.observe(240, 3), DateGateOutcome::Waiting);
        // Same date is a no-op; +1 day advances to 1.
        assert_eq!(gate.observe(240, 3), DateGateOutcome::Waiting);
        assert_eq!(gate.observe(264, 3), DateGateOutcome::Waiting);
        // Jump > 31 days (a save load) resets day counter back to 0.
        assert_eq!(gate.observe(264 + 40 * 24, 3), DateGateOutcome::Waiting);
        // Three consecutive days trigger once and stay begun forever.
        assert_eq!(gate.observe(264 + 41 * 24, 3), DateGateOutcome::Waiting);
        assert_eq!(gate.observe(264 + 42 * 24, 3), DateGateOutcome::Waiting);
        assert_eq!(gate.observe(264 + 43 * 24, 3), DateGateOutcome::JustBegun);
        assert_eq!(gate.observe(264 + 44 * 24, 3), DateGateOutcome::AlreadyBegun);
    }

    #[test]
    fn watch_round_gates_reads_before_handles_recursion_and_advances_rounds() {
        let w = watched_with_reads();
        let round = WatchRound::new();

        // Watched write function (index 0) waits until at least one reads-before call has run.
        assert_eq!(round.enter(Some(&w), 7, || Some(0x1000), true, |_| true), EnterDecision::Ignore);

        // First reads-before function starts with `first_read = true`.
        assert_eq!(round.enter(Some(&w), 7, || Some(0x2000), true, |_| true), EnterDecision::Start { index: 1, reads: true, first_read: true });
        // Non-watching threads short-circuit without evaluating `observed` (avoiding heap reads under read-watch).
        let mut probed = false;
        assert_eq!(
            round.enter(
                Some(&w),
                99,
                || {
                    probed = true;
                    Some(0x2000)
                },
                true,
                |_| true
            ),
            EnterDecision::Ignore
        );
        assert_eq!(
            round.check_leave(99, || {
                probed = true;
                Some(0x2000)
            }),
            LeaveStep::Ignore
        );
        assert!(!probed);

        // Nested recursive call on the watching thread increments/decrements depth.
        assert_eq!(round.enter(Some(&w), 7, || Some(0x2000), true, |_| true), EnterDecision::Nested);
        assert_eq!(round.check_leave(7, || Some(0x2000)), LeaveStep::Nested);
        assert_eq!(round.check_leave(7, || Some(0x2000)), LeaveStep::Finish { index: 1 });
        assert_eq!(round.finish_leave(1), (0, true));

        // Repeating the same reads-before function in the same round is skipped; the second runs with `first_read = false`.
        assert_eq!(round.enter(Some(&w), 7, || Some(0x2000), true, |_| true), EnterDecision::Ignore);
        assert_eq!(round.enter(Some(&w), 7, || Some(0x3000), true, |_| true), EnterDecision::Start { index: 2, reads: true, first_read: false });
        // Aborting on start failure clears active state without marking the bit done.
        round.abort_start();
        assert_eq!(round.enter(Some(&w), 7, || Some(0x3000), true, |_| true), EnterDecision::Start { index: 2, reads: true, first_read: false });
        assert_eq!(round.check_leave(7, || Some(0x3000)), LeaveStep::Finish { index: 2 });
        assert_eq!(round.finish_leave(2), (0, true));

        // Now the watched write function runs round 0 and resets read_done for round 1.
        assert_eq!(round.enter(Some(&w), 7, || Some(0x1000), true, |_| true), EnterDecision::Start { index: 0, reads: false, first_read: false });
        assert_eq!(round.check_leave(7, || Some(0x1000)), LeaveStep::Finish { index: 0 });
        assert_eq!(round.finish_leave(0), (0, false));
        assert_eq!(round.current_call(), 1);
        assert_eq!(round.enter(Some(&w), 7, || Some(0x2000), true, |_| true), EnterDecision::Start { index: 1, reads: true, first_read: true });
    }

    #[test]
    fn merges_blocks_splits_kept_pages_and_binary_searches_ranges_and_blocks() {
        let blocks = [
            Block { start: 0x1000_0020, size: 0x100 },
            Block { start: 0x1000_0800, size: 0x900 }, // overlaps page 0x1000_0000..0x1000_2000
            Block { start: 0x1000_5000, size: 0x10 },
        ];
        assert_eq!(merge_block_pages(&blocks), vec![(0x1000_0000, 0x1000_2000), (0x1000_5000, 0x1000_6000)]);

        let query = MockMemoryQuery(vec![
            RegionInfo { base: 0x1000_0000, size: 0x3000, state: MEM_COMMIT, protect: PAGE_READWRITE },
            RegionInfo { base: 0x1000_3000, size: 0x1000, state: MEM_COMMIT, protect: PAGE_READONLY },
            RegionInfo { base: 0x1000_4000, size: 0x2000, state: MEM_COMMIT, protect: PAGE_WRITECOPY },
        ]);
        let kept = [0x1000_1000];
        let mut out = Vec::new();
        plan_protected_ranges(vec![(0x1000_0000, 0x1000_6000)], &kept, &query, &mut |start, end, protection| {
            if start < end {
                out.push(Range { start, end, protection });
            }
            Ok(())
        })
        .unwrap();

        assert_eq!(
            out,
            vec![
                Range { start: 0x1000_0000, end: 0x1000_1000, protection: PAGE_READWRITE },
                Range { start: 0x1000_2000, end: 0x1000_3000, protection: PAGE_READWRITE },
                Range { start: 0x1000_4000, end: 0x1000_6000, protection: PAGE_WRITECOPY },
            ]
        );

        assert_eq!(find_range(&out, 0x1000_0500), Some(out[0]));
        assert_eq!(find_range(&out, 0x1000_1000), None);
        assert_eq!(find_range(&out, 0x1000_5fff), Some(out[2]));
        assert_eq!(find_range(&out, 0x1000_6000), None);

        assert_eq!(find_block(&blocks, 0x1000_0020), Some(blocks[0]));
        assert_eq!(find_block(&blocks, 0x1000_011f), Some(blocks[0]));
        assert_eq!(find_block(&blocks, 0x1000_0120), None);
        assert_eq!(find_block(&blocks, 0x1000_500f), Some(blocks[2]));
    }
}
