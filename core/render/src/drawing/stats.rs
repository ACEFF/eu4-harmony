//! Zero-allocation frame-interval histogram and `Present` duration tracking for
//! periodic `drawing:` diagnostics (ADR simulation-runs-off-the-main-thread).
//!
//! Keeps all per-frame timing inside a fixed ~300-byte inline struct on the OS
//! main thread so 10-second `drawing:` log lines report `p50 / p95 / max`
//! frame intervals, `>16.7 ms` / `>33.3 ms` hitches, `Present` wait duration,
//! and display/VSync context with zero heap allocations and zero locks.
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const BUCKETS: usize = 64;
/// Intervals above 2 seconds (alt-tab, minimize, save/map load) reset the
/// anchor instead of polluting the current window's `p95` and `max`.
const DISCONTINUITY: Duration = Duration::from_secs(2);
const HITCH_16_7_US: u32 = 16_700;
const HITCH_33_3_US: u32 = 33_300;

/// Fixed-bucket hybrid linear/coarse histogram of presented frame intervals.
///
/// Bucket edges (upper bound in microseconds):
/// - `0..32`: 0.5 ms steps (`0.5 ms` .. `16.0 ms`) — sub-ms precision for 60–240 Hz
/// - `32..48`: 1.0 ms steps (`17.0 ms` .. `32.0 ms`)
/// - `48..56`: 2.0 ms steps (`34.0 ms` .. `48.0 ms`)
/// - `56..63`: 8.0 ms steps (`56.0 ms` .. `104.0 ms`)
/// - `63`: overflow (`> 104.0 ms`)
pub(super) struct FrameTimeStats {
    last_present: Option<Instant>,
    buckets: [u32; BUCKETS],
    count: u32,
    max_us: u32,
    over_16_7ms: u32,
    over_33_3ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FrameTimeSummary {
    pub(super) count: u32,
    pub(super) p50_ms: f64,
    pub(super) p95_ms: f64,
    pub(super) max_ms: f64,
    pub(super) over_16_7ms: u32,
    pub(super) over_33_3ms: u32,
}

impl FrameTimeStats {
    pub(super) const fn new() -> Self {
        Self { last_present: None, buckets: [0; BUCKETS], count: 0, max_us: 0, over_16_7ms: 0, over_33_3ms: 0 }
    }

    /// Records the completion (or presentation start) timestamp of one main-thread
    /// presented frame (inline, staged full, or L1).
    pub(super) fn note_present(&mut self, now: Instant) {
        if let Some(prev) = self.last_present {
            let delta = now.saturating_duration_since(prev);
            if delta <= DISCONTINUITY {
                let us = delta.as_micros().min(u32::MAX as u128) as u32;
                self.record_us(us);
            }
        }
        self.last_present = Some(now);
    }

    fn record_us(&mut self, us: u32) {
        self.buckets[bucket_for_us(us)] += 1;
        self.count += 1;
        if us > self.max_us {
            self.max_us = us;
        }
        if us > HITCH_16_7_US {
            self.over_16_7ms += 1;
        }
        if us > HITCH_33_3_US {
            self.over_33_3ms += 1;
        }
    }

    /// Clears all accumulated samples and the timestamp anchor (used across
    /// idler transitions so main-menu and loading-screen frames do not skew the
    /// first in-game summary window).
    pub(super) fn reset(&mut self) {
        *self = Self::new();
    }

    /// Computes summary metrics for the elapsed window and resets the window
    /// counters while preserving `last_present` continuity.
    pub(super) fn take_summary(&mut self) -> Option<FrameTimeSummary> {
        let count = self.count;
        if count == 0 {
            return None;
        }
        let p50_us = self.percentile_us(50).min(self.max_us);
        let p95_us = self.percentile_us(95).min(self.max_us);
        let summary = FrameTimeSummary {
            count,
            p50_ms: p50_us as f64 / 1000.0,
            p95_ms: p95_us as f64 / 1000.0,
            max_ms: self.max_us as f64 / 1000.0,
            over_16_7ms: self.over_16_7ms,
            over_33_3ms: self.over_33_3ms,
        };
        self.buckets = [0; BUCKETS];
        self.count = 0;
        self.max_us = 0;
        self.over_16_7ms = 0;
        self.over_33_3ms = 0;
        Some(summary)
    }

    fn percentile_us(&self, pct: u32) -> u32 {
        let target = (u64::from(self.count) * u64::from(pct)).div_ceil(100).max(1);
        let mut seen = 0u64;
        for (idx, &n) in self.buckets.iter().enumerate() {
            seen += u64::from(n);
            if seen >= target {
                return bucket_upper_us(idx);
            }
        }
        self.max_us
    }
}

fn bucket_for_us(us: u32) -> usize {
    if us < 16_000 {
        (us / 500) as usize
    } else if us < 32_000 {
        32 + ((us - 16_000) / 1000) as usize
    } else if us < 48_000 {
        48 + ((us - 32_000) / 2000) as usize
    } else if us < 104_000 {
        56 + ((us - 48_000) / 8000) as usize
    } else {
        BUCKETS - 1
    }
}

fn bucket_upper_us(bucket: usize) -> u32 {
    if bucket < 32 {
        ((bucket + 1) * 500) as u32
    } else if bucket < 48 {
        (16_000 + (bucket - 31) * 1000) as u32
    } else if bucket < 56 {
        (32_000 + (bucket - 47) * 2000) as u32
    } else if bucket < 63 {
        (48_000 + (bucket - 55) * 8000) as u32
    } else {
        u32::MAX
    }
}

/// Lock-free accumulator for main-thread Direct3D 9 `Present` durations.
pub(super) struct PresentTiming {
    count: AtomicU32,
    sum_us: AtomicU64,
    max_us: AtomicU32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PresentTimingSummary {
    pub(super) avg_ms: f64,
    pub(super) max_ms: f64,
}

impl PresentTiming {
    pub(super) const fn new() -> Self {
        Self { count: AtomicU32::new(0), sum_us: AtomicU64::new(0), max_us: AtomicU32::new(0) }
    }

    pub(super) fn record(&self, elapsed: Duration) {
        let us = elapsed.as_micros().min(u32::MAX as u128) as u32;
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_us.fetch_add(u64::from(us), Ordering::Relaxed);
        self.max_us.fetch_max(us, Ordering::Relaxed);
    }

    pub(super) fn reset(&self) {
        self.count.store(0, Ordering::Relaxed);
        self.sum_us.store(0, Ordering::Relaxed);
        self.max_us.store(0, Ordering::Relaxed);
    }

    pub(super) fn take_summary(&self) -> Option<PresentTimingSummary> {
        let count = self.count.swap(0, Ordering::Relaxed);
        let sum_us = self.sum_us.swap(0, Ordering::Relaxed);
        let max_us = self.max_us.swap(0, Ordering::Relaxed);
        (count > 0).then(|| PresentTimingSummary { avg_ms: (sum_us as f64 / f64::from(count)) / 1000.0, max_ms: f64::from(max_us) / 1000.0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_computes_p50_p95_max_hitches_and_ignores_long_discontinuities() {
        let mut stats = FrameTimeStats::new();
        let mut t = Instant::now();
        stats.note_present(t);
        // 18 frames at 7 ms + 1 frame at 14 ms + 1 frame at 40 ms.
        for _ in 0..18 {
            t += Duration::from_millis(7);
            stats.note_present(t);
        }
        t += Duration::from_millis(14);
        stats.note_present(t);
        t += Duration::from_millis(40);
        stats.note_present(t);
        // A 5-second alt-tab gap must not pollute max or hitch counters.
        t += Duration::from_secs(5);
        stats.note_present(t);

        let s = stats.take_summary().expect("20 samples recorded");
        assert_eq!(s.count, 20);
        assert!((s.p50_ms - 7.5).abs() <= 0.5, "p50={}", s.p50_ms);
        assert!((s.p95_ms - 14.5).abs() <= 0.5, "p95={}", s.p95_ms);
        assert!((s.max_ms - 40.0).abs() < 0.01, "max={}", s.max_ms);
        assert_eq!(s.over_16_7ms, 1);
        assert_eq!(s.over_33_3ms, 1);
        assert!(stats.take_summary().is_none(), "summary must reset counters");
    }

    #[test]
    fn present_timing_tracks_average_and_peak_then_resets() {
        let timing = PresentTiming::new();
        assert!(timing.take_summary().is_none());
        timing.record(Duration::from_millis(4));
        timing.record(Duration::from_millis(10));
        let s = timing.take_summary().unwrap();
        assert!((s.avg_ms - 7.0).abs() < 0.01);
        assert!((s.max_ms - 10.0).abs() < 0.01);
        assert!(timing.take_summary().is_none());
    }
}
