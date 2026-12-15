//! Faster AI strategy recalculation (`0x182580`):
//!
//! 1. **1A (all call sites)**: Replaces the fine-grained engine thread-pool
//!    dispatches `0x191f30` (province conquest scoring inside `0x187ad0`) and
//!    `0x191a60` (decision scoring inside `0x1829b0`) with the shared
//!    [`crate::loading::pool`] when called singly, and tight inline
//!    loops when already running inside an outer country-parallel batch. This
//!    removes per-country heap allocations, global mutex (`0x242b8e0`) lock
//!    contention, condition-variable wake-ups, and per-province `lock xadd`
//!    atomics.
//! 2. **1B (new-game Call #2 at `0x77513d..0x775174`)**: Splits the final
//!    all-country `0x182580(..., 0)` loop into three order-preserving passes:
//!    - **Pass 1 (main thread, serial)**: runs each country's strategy prep,
//!      scripted trigger checks (`0x17dff0`, `0x18aa50`), and `0x1829b0` (which
//!      uses 1A parallel scoring), stopping `0x184360` cleanly at `0x184573`.
//!    - **Pass 2 (outer country-parallel on `loading::pool()`)**: runs the
//!      pure, RNG-free, script-free heavy objectives (`0x187ad0`, `0x189e70` +
//!      `0x17fc00`, `0x18b370` + `0x17fc00` × 2) across countries with inner
//!      `0x191f30` running inline and zero nested dispatches.
//!    - **Pass 3 (main thread, strict country order)**: resumes `0x184360` at
//!      `0x1845b2` (`0x18c8f0` with its `0x14c7420` RNG draws, `0x18dd00`, and
//!      the native `0xf0` cleanup), followed by `0x184180`, `0x17db00`, and
//!      `0x1802c0`.
//!
//! When OOS sync logging is enabled (`*(0x14d4c80() + 0x38) & 1 != 0`), every
//! hook falls back verbatim to the game's original code.
use crate::pool::Work;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::campaign::{
    countries,
    country::{MODIFIERS as COUNTRY_MODIFIERS, OWNED_COUNT as COUNTRY_OWNED_COUNT, TAG as COUNTRY_TAG},
    functions::{COUNTRY_ARMY_STRENGTH as CALC_STRENGTH_93C790, STATIC_LOGGER_INIT},
    globals::{COUNTRY_MANAGER, RANDOM_FORBIDDEN, SPECIAL_COUNTRIES},
    world,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const PARALLEL_CONQUEST: usize = 0x191f30;
const PARALLEL_DECISIONS: usize = 0x191a60;
const SCORE_CONQUEST_PROV: usize = 0x187c00;
const SCORE_DECISION: usize = 0x183100;

const STRATEGY_RECALC: usize = 0x182580;
const CALC_OBJECTIVES: usize = 0x184360;
const CALC_OBJ_AFTER_PROLOGUE: usize = 0x184374;
const CALC_OBJ_MID_SPLIT: usize = 0x184573;
const CALC_OBJ_AFTER_MID: usize = 0x184583;
const CALC_OBJ_TAIL_ENTRY: usize = 0x1845b2;
const CALC_OBJ_EPILOGUE: usize = 0x1849a9;

const CALL2_LOOP_START: usize = 0x77513d;
const CALL2_LOOP_DONE: usize = 0x775174;

const PREP_17B400: usize = 0x17b400;
const PREP_17DFF0: usize = 0x17dff0;
const PREP_182800: usize = 0x182800;
const OBJ_CONQUEST: usize = 0x187ad0;
const OBJ_THREAT: usize = 0x189e70;
const OBJ_ANTAGONIZE: usize = 0x18b370;
const NORMALIZE_LIST: usize = 0x17fc00;
const CALC_ATTITUDES: usize = 0x184180;
const POST_17DB00: usize = 0x17db00;
const POST_1802C0: usize = 0x1802c0;

const OPINION_MODIFIERS_GLOBAL: usize = 0x233ff08;

const WORLD_COUNTRIES_ALL_BEGIN: usize = eu4_harmony_core_native::objects::World::ALL_COUNTRIES_BEGIN;
const WORLD_COUNTRIES_ALL_END: usize = eu4_harmony_core_native::objects::World::ALL_COUNTRIES_END;
const WORLD_SKIP_AI_STRATEGY: usize = 0x7483;

const COUNTRY_STRATEGY: usize = 0x3d8;
const COUNTRY_TAG_KIND: usize = COUNTRY_TAG + 6;
const COUNTRY_STRATEGY_DIRTY: usize = 0x2889;
const COUNTRY_CACHED_STRENGTH: usize = 0x96c0;
const REBEL_KIND: u8 = 7;

const STRATEGY_TAG_IDX: usize = 0x20;
const STRATEGY_TAG_KIND: usize = 0x22;
const STRATEGY_TAG_VALID: usize = 0x23;
const STRATEGY_LAST_DATE: usize = 0x24;
const STRATEGY_FLAG_28: usize = 0x28;
const STRATEGY_FLAG_29: usize = 0x29;
const STRATEGY_SIMPLE_MODE: usize = 0x81;
const STRATEGY_THREAT_LIST: usize = 0xc8;
const STRATEGY_ANTAGONIZE_LIST: usize = 0xf0;
const STRATEGY_EXTRA_LIST: usize = 0x2c0;
const STRATEGY_RESULT_374: usize = 0x374;

const CONQUEST_CHUNK: usize = 128;
const DECISION_CHUNK: usize = 16;
const TIMEOUT: Duration = Duration::from_secs(60);

const MODE_NORMAL: u8 = 0;
const MODE_PREP_ONLY: u8 = 1;
const MODE_TAIL_ONLY: u8 = 2;

static CALC_OBJ_MODE: AtomicU8 = AtomicU8::new(MODE_NORMAL);
static IN_OUTER_BATCH: AtomicBool = AtomicBool::new(false);

type ParallelDispatchFn = unsafe extern "C" fn(usize, usize);
type ScoreConquestFn = unsafe extern "C" fn(usize, usize) -> i32;
type ScoreDecisionFn = unsafe extern "C" fn(usize, u32, usize);
type RecalcFn = unsafe extern "C" fn(usize, *const u8, u8);
type StrategyVoidFn = unsafe extern "C" fn(usize);
type NormalizeFn = unsafe extern "C" fn(usize, usize);
type PostScoreFn = unsafe extern "C" fn(usize) -> i32;
type CalcStrengthFn = unsafe extern "C" fn(usize, *mut i64) -> *mut i64;

static ORIG_PARALLEL_CONQUEST: Function<ParallelDispatchFn> = Function::new();
static ORIG_PARALLEL_DECISIONS: Function<ParallelDispatchFn> = Function::new();
static SCORE_CONQUEST_FN: Function<ScoreConquestFn> = Function::new();
static SCORE_DECISION_FN: Function<ScoreDecisionFn> = Function::new();
static RECALC_FN: Function<RecalcFn> = Function::new();
static PREP_17B400_FN: Function<StrategyVoidFn> = Function::new();
static PREP_17DFF0_FN: Function<StrategyVoidFn> = Function::new();
static PREP_182800_FN: Function<StrategyVoidFn> = Function::new();
static OBJ_CONQUEST_FN: Function<StrategyVoidFn> = Function::new();
static OBJ_THREAT_FN: Function<StrategyVoidFn> = Function::new();
static OBJ_ANTAGONIZE_FN: Function<StrategyVoidFn> = Function::new();
static NORMALIZE_FN: Function<NormalizeFn> = Function::new();
static CALC_ATTITUDES_FN: Function<StrategyVoidFn> = Function::new();
static POST_17DB00_FN: Function<StrategyVoidFn> = Function::new();
static POST_1802C0_FN: Function<PostScoreFn> = Function::new();
static CALC_STRENGTH_FN: Function<CalcStrengthFn> = Function::new();

/// Replaces `CAIStrategy` fine-grained pool dispatches and parallelizes the
/// RNG-free objective passes of the new-game Call #2 recalculation.
pub const SPEED_UP: SpeedUp = SpeedUp::new("ai-strategy", "ai", points, false);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            PARALLEL_CONQUEST,
            "48 89 5c 24 10 48 89 74 24 20 55 57 41 54 41 56 41 57 48 8d 6c",
            "AI strategy province conquest parallel dispatch",
            parallel_conquest_dispatch as ParallelDispatchFn,
            &ORIG_PARALLEL_CONQUEST,
        ),
        Point::replace(
            PARALLEL_DECISIONS,
            "48 89 5c 24 10 48 89 74 24 20 55 57 41 54 41 56 41 57 48 8d 6c",
            "AI strategy decision parallel dispatch",
            parallel_decisions_dispatch as ParallelDispatchFn,
            &ORIG_PARALLEL_DECISIONS,
        ),
        Point::jump(
            CALC_OBJECTIVES,
            "48 89 5c 24 20 55 56 57 41 54 41 55 41 56 41 57 48 83 ec 40",
            "AI strategy CalcObjectives entry split",
            calc_obj_entry_stub as *const () as usize,
            &CALC_OBJ_PROLOGUE_RESUME,
        ),
        Point::keep(CALC_OBJ_AFTER_PROLOGUE, "48 8b f1 4c 8b 05 52 95 1b 02 48 8b 41 1c 48 c1 e8 20", "AI strategy CalcObjectives after prologue"),
        Point::mid_hook(CALC_OBJ_MID_SPLIT, "48 8b ce e8 55 35 00 00 48 8b ce e8 ed 58 00 00", "AI strategy CalcObjectives mid split", &CALC_OBJ_MID_HOOK),
        Point::keep(CALC_OBJ_AFTER_MID, "48 8d 96 c8 00 00 00 e8 71 b6 ff ff", "AI strategy CalcObjectives after threat list"),
        Point::keep(CALC_OBJ_TAIL_ENTRY, "48 8b ce e8 36 83 00 00 48 8d 96 18 01 00 00", "AI strategy CalcObjectives tail entry"),
        Point::keep(CALC_OBJ_EPILOGUE, "48 8b 9c 24 98 00 00 00 48 83 c4 40 41 5f 41 5e", "AI strategy CalcObjectives epilogue"),
        Point::mid_hook(CALL2_LOOP_START, "49 8b 9d e8 1c 00 00 49 8b bd f0 1c 00 00", "new-game final AI strategy recalculation loop", &CALL2_BATCH_HOOK),
        Point::keep(CALL2_LOOP_DONE, "48 8d 4d d0 e8 e3 04 92 ff 90 40 88 35 3f bf", "after new-game final AI strategy loop"),
        Point::keep(SCORE_CONQUEST_PROV, "48 89 54 24 10 48 89 4c 24 08 55 53 56 57 41 54", "score province for conquest").recorded(SCORE_CONQUEST_FN.slot()),
        Point::keep(SCORE_DECISION, "48 89 5c 24 10 48 89 74 24 18 55 57 41 54 41 56", "score decision for AI strategy").recorded(SCORE_DECISION_FN.slot()),
        Point::keep(STRATEGY_RECALC, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57", "CAIStrategy::Recalculate").recorded(RECALC_FN.slot()),
        Point::keep(PREP_17B400, "40 53 48 83 ec 20 48 8b d9 e8 92 fd ff ff 33 c9", "AI strategy prep 0x17b400").recorded(PREP_17B400_FN.slot()),
        Point::keep(PREP_17DFF0, "48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41", "AI strategy prep 0x17dff0").recorded(PREP_17DFF0_FN.slot()),
        Point::keep(PREP_182800, "40 53 57 41 57 48 83 ec 20 48 8b f9 48 8b 49 40", "AI strategy prep 0x182800").recorded(PREP_182800_FN.slot()),
        Point::keep(OBJ_CONQUEST, "40 55 48 83 ec 50 48 8d 6c 24 20 48 89 5d 48 48", "AI strategy conquest list").recorded(OBJ_CONQUEST_FN.slot()),
        Point::keep(OBJ_THREAT, "4c 8b dc 49 89 4b 08 53 55 56 57 41 54 41 55 41", "AI strategy threat list").recorded(OBJ_THREAT_FN.slot()),
        Point::keep(OBJ_ANTAGONIZE, "48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41", "AI strategy antagonize list").recorded(OBJ_ANTAGONIZE_FN.slot()),
        Point::keep(NORMALIZE_LIST, "48 83 ec 08 48 8b 0a 4c 8b da 41 b9 e8 03 00 00", "AI strategy normalize list").recorded(NORMALIZE_FN.slot()),
        Point::keep(CALC_ATTITUDES, "48 89 5c 24 10 48 89 6c 24 18 56 57 41 56 48 83", "CAIStrategy::CalcAttitudes").recorded(CALC_ATTITUDES_FN.slot()),
        Point::keep(POST_17DB00, "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57", "AI strategy post 0x17db00").recorded(POST_17DB00_FN.slot()),
        Point::keep(POST_1802C0, "48 89 4c 24 08 53 55 56 57 41 54 41 55 41 56 41", "AI strategy post 0x1802c0").recorded(POST_1802C0_FN.slot()),
        Point::keep(CALC_STRENGTH_93C790, "48 8b c4 44 88 40 18 53 41 54 41 55 41 57 48 83", "country strength helper").recorded(CALC_STRENGTH_FN.slot()),
        Point::keep(0x18b3ccusize, "48 8b 05 35 4b 1b 02 48 85 c0 75 1e b9 70 1c 00", "opinion modifiers singleton").uses(&[OPINION_MODIFIERS_GLOBAL]),
    ]
}

#[inline]
unsafe fn oos_logging_enabled() -> bool {
    let m = eu4_harmony_core_native::hooked_memory();
    let logger = STATIC_LOGGER_INIT.call(&m, []).unwrap_or(0);
    logger != 0 && (unsafe { *((logger + 0x38) as *const u8) } & 1) != 0
}

struct ConquestWork {
    provs: usize,
    count: usize,
    strategy: usize,
    out_count: usize,
    out_buf: usize,
    next: AtomicUsize,
    abandoned: AtomicBool,
}

impl Work for ConquestWork {
    fn work(&self, _on_worker: bool) {
        let provs = self.provs as *const usize;
        let out_count = unsafe { &*(self.out_count as *const AtomicI32) };
        let out_buf = self.out_buf as *mut [i32; 2];
        let score_fn = SCORE_CONQUEST_FN.get();
        let mut local: Vec<[i32; 2]> = Vec::with_capacity(64);
        loop {
            if self.abandoned.load(Ordering::Relaxed) {
                return;
            }
            let start = self.next.fetch_add(CONQUEST_CHUNK, Ordering::Relaxed);
            if start >= self.count {
                break;
            }
            let end = (start + CONQUEST_CHUNK).min(self.count);
            for idx in start..end {
                let prov = unsafe { *provs.add(idx) };
                let score = unsafe { score_fn(self.strategy, prov) };
                if score > 0 {
                    local.push([idx as i32, score]);
                }
            }
        }
        if !local.is_empty() {
            let base = out_count.fetch_add(local.len() as i32, Ordering::Relaxed) as usize;
            unsafe {
                std::ptr::copy_nonoverlapping(local.as_ptr(), out_buf.add(base), local.len());
            }
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

struct DecisionWork {
    decisions: usize,
    count: usize,
    closure: usize,
    next: AtomicUsize,
    abandoned: AtomicBool,
}

impl Work for DecisionWork {
    fn work(&self, _on_worker: bool) {
        let decisions = self.decisions as *const usize;
        let score_fn = SCORE_DECISION_FN.get();
        loop {
            if self.abandoned.load(Ordering::Relaxed) {
                return;
            }
            let start = self.next.fetch_add(DECISION_CHUNK, Ordering::Relaxed);
            if start >= self.count {
                return;
            }
            let end = (start + DECISION_CHUNK).min(self.count);
            for idx in start..end {
                let dec = unsafe { *decisions.add(idx) };
                unsafe { score_fn(self.closure, idx as u32, dec) };
            }
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

#[called_by_game]
unsafe extern "C" fn parallel_conquest_dispatch(vec_ptr: usize, closure: usize) {
    eu4_harmony_core_base::guarded("AI strategy conquest dispatch", || {
        if vec_ptr == 0 || closure == 0 {
            return;
        }
        let begin = unsafe { *(vec_ptr as *const usize) };
        let end = unsafe { *((vec_ptr + 8) as *const usize) };
        if begin == 0 || end <= begin {
            return;
        }
        let count = (end - begin) / std::mem::size_of::<usize>();
        if count == 0 {
            return;
        }
        if unsafe { oos_logging_enabled() } {
            unsafe { ORIG_PARALLEL_CONQUEST.get()(vec_ptr, closure) };
            return;
        }

        let strategy = unsafe { *(closure as *const usize) };
        let out_count_ptr = unsafe { *(*((closure + 8) as *const *const *mut i32)) };
        let out_buf_ptr = unsafe { *(*((closure + 0x10) as *const *const *mut [i32; 2])) };

        // Already inside outer country-parallel batch: run inline with zero atomics/locks.
        if IN_OUTER_BATCH.load(Ordering::Relaxed) {
            let provs = begin as *const usize;
            let score_fn = SCORE_CONQUEST_FN.get();
            let mut n = unsafe { *out_count_ptr } as usize;
            for idx in 0..count {
                let prov = unsafe { *provs.add(idx) };
                let score = unsafe { score_fn(strategy, prov) };
                if score > 0 {
                    unsafe { *out_buf_ptr.add(n) = [idx as i32, score] };
                    n += 1;
                }
            }
            unsafe { *out_count_ptr = n as i32 };
            return;
        }

        let m = eu4_harmony_core_native::hooked_memory();
        let forbidden = m.at(RANDOM_FORBIDDEN) as *mut u8;
        let prev_forbidden = unsafe { *forbidden };
        unsafe { *forbidden = 1 };

        let initial_count = unsafe { *out_count_ptr } as usize;
        let pool = crate::loading::pool();
        let ran = if count >= CONQUEST_CHUNK && !pool.is_broken() {
            let work = Arc::new(ConquestWork {
                provs: begin,
                count,
                strategy,
                out_count: out_count_ptr as usize,
                out_buf: out_buf_ptr as usize,
                next: AtomicUsize::new(0),
                abandoned: AtomicBool::new(false),
            });
            pool.run_draining(work, TIMEOUT, "ai-strategy: conquest pool timed out").is_some()
        } else {
            false
        };
        if !ran {
            let provs = begin as *const usize;
            let score_fn = SCORE_CONQUEST_FN.get();
            let mut n = initial_count;
            for idx in 0..count {
                let prov = unsafe { *provs.add(idx) };
                let score = unsafe { score_fn(strategy, prov) };
                if score > 0 {
                    unsafe { *out_buf_ptr.add(n) = [idx as i32, score] };
                    n += 1;
                }
            }
            unsafe { *out_count_ptr = n as i32 };
        }

        unsafe { *forbidden = prev_forbidden };
    });
}

#[called_by_game]
unsafe extern "C" fn parallel_decisions_dispatch(vec_ptr: usize, closure: usize) {
    eu4_harmony_core_base::guarded("AI strategy decision dispatch", || {
        if vec_ptr == 0 || closure == 0 {
            return;
        }
        let begin = unsafe { *(vec_ptr as *const usize) };
        let end = unsafe { *((vec_ptr + 8) as *const usize) };
        if begin == 0 || end <= begin {
            return;
        }
        let count = (end - begin) / std::mem::size_of::<usize>();
        if count == 0 {
            return;
        }
        if unsafe { oos_logging_enabled() } {
            unsafe { ORIG_PARALLEL_DECISIONS.get()(vec_ptr, closure) };
            return;
        }

        if IN_OUTER_BATCH.load(Ordering::Relaxed) {
            let decisions = begin as *const usize;
            let score_fn = SCORE_DECISION_FN.get();
            for idx in 0..count {
                let dec = unsafe { *decisions.add(idx) };
                unsafe { score_fn(closure, idx as u32, dec) };
            }
            return;
        }

        let m = eu4_harmony_core_native::hooked_memory();
        let forbidden = m.at(RANDOM_FORBIDDEN) as *mut u8;
        let prev_forbidden = unsafe { *forbidden };
        unsafe { *forbidden = 1 };

        let pool = crate::loading::pool();
        let ran = if count >= DECISION_CHUNK && !pool.is_broken() {
            let work = Arc::new(DecisionWork { decisions: begin, count, closure, next: AtomicUsize::new(0), abandoned: AtomicBool::new(false) });
            pool.run_draining(work, TIMEOUT, "ai-strategy: decision pool timed out").is_some()
        } else {
            false
        };
        if !ran {
            let decisions = begin as *const usize;
            let score_fn = SCORE_DECISION_FN.get();
            for idx in 0..count {
                let dec = unsafe { *decisions.add(idx) };
                unsafe { score_fn(closure, idx as u32, dec) };
            }
        }

        unsafe { *forbidden = prev_forbidden };
    });
}

struct OuterObjectiveWork {
    strategies: Vec<usize>,
    next: AtomicUsize,
    abandoned: AtomicBool,
}

impl Work for OuterObjectiveWork {
    fn work(&self, _on_worker: bool) {
        let conquest = OBJ_CONQUEST_FN.get();
        let threat = OBJ_THREAT_FN.get();
        let antagonize = OBJ_ANTAGONIZE_FN.get();
        let normalize = NORMALIZE_FN.get();
        loop {
            if self.abandoned.load(Ordering::Relaxed) {
                return;
            }
            let idx = self.next.fetch_add(1, Ordering::Relaxed);
            if idx >= self.strategies.len() {
                return;
            }
            let s = self.strategies[idx];
            unsafe {
                conquest(s);
                threat(s);
                normalize(0, s + STRATEGY_THREAT_LIST);
                antagonize(s);
                normalize(0, s + STRATEGY_ANTAGONIZE_LIST);
                normalize(0, s + STRATEGY_EXTRA_LIST);
            }
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

unsafe fn run_call2_batch(world_ptr: usize) {
    if world_ptr == 0 {
        return;
    }
    let begin = unsafe { *((world_ptr + WORLD_COUNTRIES_ALL_BEGIN) as *const usize) };
    let end = unsafe { *((world_ptr + WORLD_COUNTRIES_ALL_END) as *const usize) };
    if begin == 0 || end <= begin {
        return;
    }
    let count = (end - begin) / std::mem::size_of::<usize>();
    let all_countries = unsafe { std::slice::from_raw_parts(begin as *const usize, count) };

    let recalc = RECALC_FN.get();
    let m = eu4_harmony_core_native::hooked_memory();
    let skip_flag = unsafe { *((world_ptr + WORLD_SKIP_AI_STRATEGY) as *const u8) };
    if skip_flag != 0 || unsafe { oos_logging_enabled() } || crate::loading::pool().is_broken() {
        for &c in all_countries {
            if c != 0 {
                unsafe { recalc(c + COUNTRY_STRATEGY, std::ptr::null(), 0) };
            }
        }
        return;
    }

    let sp0 = unsafe { *(m.at(SPECIAL_COUNTRIES[0]) as *const i32) };
    let sp1 = unsafe { *(m.at(SPECIAL_COUNTRIES[1]) as *const i32) };
    let sp2 = unsafe { *(m.at(SPECIAL_COUNTRIES[2]) as *const i32) };
    let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
    let Some((table_data, table_count)) = (unsafe { countries::list_and_count(country_mgr) }) else {
        for &c in all_countries {
            if c != 0 {
                unsafe { recalc(c + COUNTRY_STRATEGY, std::ptr::null(), 0) };
            }
        }
        return;
    };
    let table = table_data as *const usize;

    // Ensure cached country strength (`+0x96c0`) is populated for every
    // living country before worker threads enter `0x189e70` / `0x18b370`.
    let calc_strength = CALC_STRENGTH_FN.get();
    for &c in all_countries {
        if c == 0 {
            continue;
        }
        let owned = unsafe { *((c + COUNTRY_OWNED_COUNT) as *const i32) };
        let kind = unsafe { *((c + COUNTRY_TAG_KIND) as *const u8) };
        if (owned != 0 || kind == REBEL_KIND) && unsafe { *((c + COUNTRY_CACHED_STRENGTH) as *const i64) } < 0 {
            let mut out = 0i64;
            unsafe {
                calc_strength(c + COUNTRY_MODIFIERS, &mut out);
                *((c + COUNTRY_CACHED_STRENGTH) as *mut i64) = out;
            }
        }
    }

    // Filter eligible countries matching `0x182580`'s exact preamble.
    // If `DAT_0x233ff08` (opinion modifiers singleton) is still null, run
    // the first normal country serially via `recalc` to initialize it safely.
    let mut normal: Vec<(usize, usize)> = Vec::with_capacity(count);
    let mut special: Vec<usize> = Vec::new();
    let mut warmed_global = unsafe { *(m.at(OPINION_MODIFIERS_GLOBAL) as *const usize) } != 0;

    for &c in all_countries {
        if c == 0 {
            continue;
        }
        let s = c + COUNTRY_STRATEGY;
        if unsafe { *((s + STRATEGY_TAG_VALID) as *const u8) } == 0 || unsafe { *((s + STRATEGY_TAG_KIND) as *const u8) } == REBEL_KIND {
            continue;
        }
        let idx = unsafe { *((s + STRATEGY_TAG_IDX) as *const i16) } as i32;
        if idx == sp0 || idx == sp1 || idx == sp2 || idx < 0 || (idx as usize) >= table_count {
            continue;
        }
        let owner = unsafe { *table.add(idx as usize) };
        if owner == 0 {
            continue;
        }
        let owned = unsafe { *((owner + COUNTRY_OWNED_COUNT) as *const i32) };
        let kind = unsafe { *((owner + COUNTRY_TAG_KIND) as *const u8) };
        if owned == 0 && kind != REBEL_KIND {
            continue;
        }
        if unsafe { *((s + STRATEGY_SIMPLE_MODE) as *const u8) } != 0 {
            special.push(s);
            continue;
        }
        if !warmed_global {
            unsafe { recalc(s, std::ptr::null(), 0) };
            warmed_global = unsafe { *(m.at(OPINION_MODIFIERS_GLOBAL) as *const usize) } != 0;
            continue;
        }
        normal.push((owner, s));
    }

    if !normal.is_empty() {
        let cur_date = unsafe { *((world_ptr + world::DATE) as *const i32) };
        let calc_objectives: StrategyVoidFn = unsafe { std::mem::transmute(m.at(CALC_OBJECTIVES)) };
        let prep_17b400 = PREP_17B400_FN.get();
        let prep_17dff0 = PREP_17DFF0_FN.get();
        let prep_182800 = PREP_182800_FN.get();

        struct ModeGuard;
        impl Drop for ModeGuard {
            fn drop(&mut self) {
                CALC_OBJ_MODE.store(MODE_NORMAL, Ordering::Release);
            }
        }
        struct OuterBatchGuard;
        impl Drop for OuterBatchGuard {
            fn drop(&mut self) {
                IN_OUTER_BATCH.store(false, Ordering::Release);
            }
        }

        // Pass 1 (main thread): prep + scripted triggers + `0x1829b0` (1A parallel),
        // stopping `0x184360` right before `0x187ad0`.
        {
            let _mode = ModeGuard;
            CALC_OBJ_MODE.store(MODE_PREP_ONLY, Ordering::Release);
            for &(_, s) in &normal {
                unsafe {
                    prep_17b400(s);
                    prep_17dff0(s);
                    *((s + STRATEGY_LAST_DATE) as *mut i32) = cur_date;
                    prep_182800(s);
                    calc_objectives(s);
                }
            }
        }

        // Pass 2 (outer country-parallel): conquest + threat + antagonize lists,
        // with inner `0x191f30` running inline to eliminate nested dispatches.
        let strategies: Vec<usize> = normal.iter().map(|&(_, s)| s).collect();
        let ran = {
            let _batch = OuterBatchGuard;
            IN_OUTER_BATCH.store(true, Ordering::Release);
            let work = Arc::new(OuterObjectiveWork { strategies, next: AtomicUsize::new(0), abandoned: AtomicBool::new(false) });
            crate::loading::pool().run_draining(work, TIMEOUT, "ai-strategy: call2 outer objective pool timed out").is_some()
        };

        if !ran {
            let conquest = OBJ_CONQUEST_FN.get();
            let threat = OBJ_THREAT_FN.get();
            let antagonize = OBJ_ANTAGONIZE_FN.get();
            let normalize = NORMALIZE_FN.get();
            for &(_, s) in &normal {
                unsafe {
                    conquest(s);
                    threat(s);
                    normalize(0, s + STRATEGY_THREAT_LIST);
                    antagonize(s);
                    normalize(0, s + STRATEGY_ANTAGONIZE_LIST);
                    normalize(0, s + STRATEGY_EXTRA_LIST);
                }
            }
        }

        // Pass 3 (main thread, strict country order): resume `0x184360` at `0x18c8f0`
        // (preserving exact `0x14c7420` RNG draws) and finish `0x182580`.
        let attitudes = CALC_ATTITUDES_FN.get();
        let post_17db00 = POST_17DB00_FN.get();
        let post_1802c0 = POST_1802C0_FN.get();
        {
            let _mode = ModeGuard;
            CALC_OBJ_MODE.store(MODE_TAIL_ONLY, Ordering::Release);
            for &(owner, s) in &normal {
                unsafe {
                    calc_objectives(s);
                    attitudes(s);
                    *((s + STRATEGY_FLAG_29) as *mut u8) = 1;
                    post_17db00(s);
                    *((s + STRATEGY_FLAG_28) as *mut u8) = 1;
                    *((owner + COUNTRY_STRATEGY_DIRTY) as *mut u8) = 1;
                    *((s + STRATEGY_RESULT_374) as *mut i32) = post_1802c0(s);
                }
            }
        }
    }

    for s in special {
        unsafe { recalc(s, std::ptr::null(), 0) };
    }
}

resume!(
    CALC_OBJ_PROLOGUE_RESUME:
    CALC_OBJ_NORMAL_AT = CALC_OBJ_AFTER_PROLOGUE,
    CALC_OBJ_TAIL_AT = CALC_OBJ_TAIL_ENTRY
);

/// Structural naked-assembly exception: rewrites `0x184360`'s prologue stack
/// frame (`push rbp..r15; sub rsp, 0x40`) before branching to `CALC_OBJ_TAIL_ENTRY`.
#[unsafe(naked)]
extern "C" fn calc_obj_entry_stub() {
    std::arch::naked_asm!(
        "mov [rsp + 0x20], rbx",
        "push rbp",
        "push rsi",
        "push rdi",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "sub rsp, 0x40",
        "cmp byte ptr [rip + {mode}], 2",
        "je 2f",
        "jmp qword ptr [rip + {normal}]",
        "2:",
        "mov rsi, rcx",
        "lea r12, [rsi + 0xf0]",
        "jmp qword ptr [rip + {tail}]",
        mode = sym CALC_OBJ_MODE,
        normal = sym CALC_OBJ_NORMAL_AT,
        tail = sym CALC_OBJ_TAIL_AT,
    );
}

mid_hook! {
    CALC_OBJ_MID_HOOK(ctx) -> AfterMid = CALC_OBJ_AFTER_MID, Epilogue = CALC_OBJ_EPILOGUE => {
        if CALC_OBJ_MODE.load(Ordering::Acquire) == MODE_PREP_ONLY {
            Exit::Epilogue
        } else {
            unsafe {
                OBJ_CONQUEST_FN.get()(ctx.rsi);
                OBJ_THREAT_FN.get()(ctx.rsi);
            }
            ctx.rcx = ctx.rsi;
            Exit::AfterMid
        }
    }
}

mid_hook! {
    CALL2_BATCH_HOOK(ctx) -> Done = CALL2_LOOP_DONE => {
        unsafe { run_call2_batch(ctx.r13) };
        Exit::Done
    }
}
