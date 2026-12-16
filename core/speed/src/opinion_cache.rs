//! Low-overhead parallel evaluation of per-country opinion caches (`0x424380`).
//!
//! `CCountry::UpdateCachedOpinions` (`0x38b1f0`) resizes `country + 0x2380`
//! (`std::vector<i16>`) and calls `0x424380(&world.countries, &country)` to
//! populate `country.opinion_cache[idx] = GetOpinion(country, other.tag, 0, 1)`
//! for every living or rebel country `other` (`other + 0x1344 != 0 || other +
//! 0x26 == 7`).
//!
//! Across ~380 countries, the ~144,000 `GetOpinion` calls represent ~300 ms of
//! total CPU work, so running them serially regresses wall time. In vanilla,
//! `0x424380` dispatches each single-country call through the game's worker
//! thread pool (`0x1798a0` / `0x179e90`), paying heap allocation, global mutex
//! (`0x242b8e0`), and main-thread idle waits on every country.
//!
//! Dispatching through the shared [`crate::loading::pool`] (where the
//! calling thread participates alongside the pool's workers with zero per-item
//! heap allocation) preserves `RANDOM_FORBIDDEN` (`0x1fd10c4`) guarding and
//! produces the exact same `i16` array while eliminating the engine pool's
//! synchronization overhead.
//!
//! Checked mode (`speed::checked`) compares the entire `i16` cache against the
//! game's original `0x424380` on every call.
use crate::pool::Work;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::objects::{
    campaign::{functions::STATIC_LOGGER_INIT, globals::RANDOM_FORBIDDEN},
    Country,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const FILL_OPINION_CACHE: usize = 0x424380;
const GET_OPINION: usize = 0x3839b0;

const COUNTRY_TAG_KIND: usize = Country::TAG + 6;
const COUNTRY_OPINION_CACHE: usize = 0x2380;
const REBEL_KIND: u8 = 7;

type FillOpinionCacheFn = unsafe extern "C" fn(usize, usize);
type GetOpinionFn = unsafe extern "C" fn(usize, u64, u8, u8) -> i32;

static ORIGINAL_FILL: Function<FillOpinionCacheFn> = Function::new();
static GET_OPINION_FN: Function<GetOpinionFn> = Function::new();

/// Checked, the filled `i16` opinion array is compared entry for entry against
/// the game's original `0x424380`.
pub const SPEED_UP: SpeedUp = SpeedUp::new("opinion-cache", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            FILL_OPINION_CACHE,
            "48 89 5c 24 10 48 89 74 24 20 55 57 41 54 41 56 41 57 48 8d 6c",
            "fill per-country cached opinion table",
            fill_opinion_cache as FillOpinionCacheFn,
            &ORIGINAL_FILL,
        ),
        Point::keep(GET_OPINION, "48 89 5c 24 18 48 89 54 24 10 55 56 57 41 54 41", "country GetOpinion").recorded(GET_OPINION_FN.slot()),
        Point::keep(0x432e8b, "83 ba 44 13 00 00 00 75 06 80 7a 26 07 75 20 48 8b 52 20 41", "opinion cache living/rebel filter and tag read").uses(&[
            Country::OWNED_COUNT,
            COUNTRY_TAG_KIND,
            Country::TAG,
        ]),
        Point::keep(0x432eaf, "48 8b 91 80 23 00 00 66 89 04 7a", "opinion cache store offset").uses(&[COUNTRY_OPINION_CACHE]),
    ]
}

const CHUNK_SIZE: usize = 32;
const PARALLEL_THRESHOLD: usize = 64;
const TIMEOUT: Duration = Duration::from_secs(30);

struct OpinionWork {
    countries: usize,
    count: usize,
    country_a: usize,
    out_ptr: usize,
    next: AtomicUsize,
    abandoned: AtomicBool,
}

impl Work for OpinionWork {
    fn work(&self, _on_worker: bool) {
        let countries = self.countries as *const usize;
        let out_ptr = self.out_ptr as *mut i16;
        let get_opinion = GET_OPINION_FN.get();
        loop {
            if self.abandoned.load(Ordering::Relaxed) {
                return;
            }
            let start = self.next.fetch_add(CHUNK_SIZE, Ordering::Relaxed);
            if start >= self.count {
                return;
            }
            let end = (start + CHUNK_SIZE).min(self.count);
            for idx in start..end {
                let other = unsafe { *countries.add(idx) };
                if other == 0 {
                    continue;
                }
                let owned = unsafe { *((other + Country::OWNED_COUNT) as *const i32) };
                let kind = unsafe { *((other + COUNTRY_TAG_KIND) as *const u8) };
                if owned != 0 || kind == REBEL_KIND {
                    let other_tag = unsafe { *((other + Country::TAG) as *const u64) };
                    let val = unsafe { get_opinion(self.country_a, other_tag, 0, 1) };
                    unsafe { *out_ptr.add(idx) = val as i16 };
                }
            }
        }
    }

    fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

fn fill_serial(countries_ptr: *const usize, count: usize, country_a: usize, out_ptr: *mut i16) {
    let get_opinion = GET_OPINION_FN.get();
    for idx in 0..count {
        let other = unsafe { *countries_ptr.add(idx) };
        if other == 0 {
            continue;
        }
        let owned = unsafe { *((other + Country::OWNED_COUNT) as *const i32) };
        let kind = unsafe { *((other + COUNTRY_TAG_KIND) as *const u8) };
        if owned != 0 || kind == REBEL_KIND {
            let other_tag = unsafe { *((other + Country::TAG) as *const u64) };
            let val = unsafe { get_opinion(country_a, other_tag, 0, 1) };
            unsafe { *out_ptr.add(idx) = val as i16 };
        }
    }
}

#[called_by_game]
unsafe extern "C" fn fill_opinion_cache(countries_vec: usize, country_ptr_ptr: usize) {
    eu4_harmony_core_base::guarded("opinion cache", || {
        if countries_vec == 0 || country_ptr_ptr == 0 {
            return;
        }
        let begin = unsafe { *(countries_vec as *const usize) };
        let end = unsafe { *((countries_vec + 8) as *const usize) };
        if begin == 0 || end <= begin {
            return;
        }
        let count = (end - begin) / std::mem::size_of::<usize>();
        if count == 0 {
            return;
        }

        // Preserve OOS sync-log path verbatim when sync logging is enabled.
        let m = eu4_harmony_core_native::hooked_memory();
        let logger = STATIC_LOGGER_INIT.call(&m, []).unwrap_or(0);
        if logger != 0 && (unsafe { *((logger + 0x38) as *const u8) } & 1) != 0 {
            unsafe { ORIGINAL_FILL.get()(countries_vec, country_ptr_ptr) };
            return;
        }

        let country_a = unsafe { *(country_ptr_ptr as *const usize) };
        if country_a == 0 {
            return;
        }
        let out_ptr = unsafe { *((country_a + COUNTRY_OPINION_CACHE) as *const *mut i16) };
        if out_ptr.is_null() {
            return;
        }

        let forbidden = m.at(RANDOM_FORBIDDEN) as *mut u8;
        let prev_forbidden = unsafe { *forbidden };
        unsafe { *forbidden = 1 };

        let ran_parallel = if count >= PARALLEL_THRESHOLD {
            let pool = crate::loading::pool();
            if !pool.is_broken() {
                let work = Arc::new(OpinionWork {
                    countries: begin,
                    count,
                    country_a,
                    out_ptr: out_ptr as usize,
                    next: AtomicUsize::new(0),
                    abandoned: AtomicBool::new(false),
                });
                pool.run_draining(work, TIMEOUT, "opinion-cache: worker pool timed out").is_some()
            } else {
                false
            }
        } else {
            false
        };
        if !ran_parallel {
            fill_serial(begin as *const usize, count, country_a, out_ptr);
        }

        unsafe { *forbidden = prev_forbidden };

        if speed::checked(&SPEED_UP) {
            let fast = unsafe { std::slice::from_raw_parts(out_ptr, count) }.to_vec();
            unsafe { ORIGINAL_FILL.get()(countries_vec, country_ptr_ptr) };
            let game = unsafe { std::slice::from_raw_parts(out_ptr, count) };
            speed::compared(&SPEED_UP, fast.as_slice() == game, || {
                let a_idx = (unsafe { *((country_a + Country::TAG) as *const u64) } >> 32) as i16;
                format!("opinion cache mismatch for country={a_idx} (len={count})")
            });
        }
    });
}
