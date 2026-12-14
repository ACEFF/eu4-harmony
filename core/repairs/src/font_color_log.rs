//! Deduplicates repeated `[bitmapfont.cpp:3424]: Could not find coloring for
//! character '%c'` errors in `0x15a0410` so each unknown color code is logged
//! once per process instead of on every frame or tooltip redraw.
//!
//! `0x15a0410(font, ch: i8, out_color)` is called from `0x15a0390` (invoked on
//! every main-text draw `0x15988e0`, button/tooltip texture draw `0x1596660`,
//! and floating map text draw `0x159c600`) and from text-box construction
//! (`0x1529d20`). When an overhaul or UI mod uses color codes missing from
//! `textcolors` (such as `§I`, `§D`, or `§S`), every redraw hits `0x15a04b2`
//! and calls `0x17122a0`, formatting a message, allocating two `std::string`s,
//! and writing to `error.log` hundreds of thousands of times (10+ MiB in a
//! single session).
//!
//! Leaving the first occurrence for each byte value `0..=255` intact preserves
//! full diagnostic visibility for mod authors while skipping all subsequent
//! duplicate log writes and returning `0` (unchanged fallback color behavior).
use eu4_harmony_core_native::points::Point;
use std::sync::atomic::{AtomicU64, Ordering};

/// Prologue instruction in `0x15a0410` that moves the character argument `dl`
/// into `r10d` (`movsx r10d, dl`), which remains untouched until `0x15a04c1`.
const COLOR_CHAR_LOADED: usize = 0x15a0414;
/// Start of the missing-color logging branch in `0x15a0410`:
/// `lea rax, [0x1d98fc0]` (7 bytes).
const MISSING_COLOR_LOG: usize = 0x15a04b2;
/// Next instruction after `lea rax, [0x1d98fc0]`: populates the log record on
/// the stack and calls `0x17122a0`.
const MISSING_COLOR_LOG_BODY: usize = 0x15a04b9;
/// Common failure epilogue after `call 0x17122a0`:
/// `xor al, al; add rsp, 0x38; ret`.
const MISSING_COLOR_RETURN: usize = 0x15a04e2;
/// Static source-file string `"C:\\mnt\\gsg\\eu4\\eu4\\clausewitz\\clausewitzlib\\graphics\\bitmapfont.cpp"`.
const BITMAPFONT_SOURCE_PATH: usize = 0x1d98fc0;

/// Lock-free 256-bit set tracking which unknown color-code bytes have already
/// been logged to `error.log` in this process.
struct SeenChars([AtomicU64; 4]);

impl SeenChars {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; 4])
    }

    /// Marks `ch` as logged and returns `true` only on the first call for `ch`.
    fn mark_if_new(&self, ch: u8) -> bool {
        let word = (ch >> 6) as usize;
        let bit = 1u64 << (ch & 63);
        (self.0[word].fetch_or(bit, Ordering::Relaxed) & bit) == 0
    }
}

static SEEN_CHARS: SeenChars = SeenChars::new();

mid_hook! {
    /// Replaces `lea rax, [0x1d98fc0]` at `0x15a04b2`. On the first missing
    /// lookup for a given character byte (`r10b`), restores `rax` and runs the
    /// game's original `0x17122a0` error log call; on repeats, jumps straight
    /// to `0x15a04e2` (`xor al, al; add rsp, 0x38; ret`).
    MISSING_COLOR_HOOK(ctx) -> Log = MISSING_COLOR_LOG_BODY, Skip = MISSING_COLOR_RETURN => {
        if SEEN_CHARS.mark_if_new(ctx.r10 as u8) {
            ctx.rax = eu4_harmony_core_native::hooked_memory().at(BITMAPFONT_SOURCE_PATH);
            Exit::Log
        } else {
            Exit::Skip
        }
    }
}

/// The repair as the world reset sees it ([`super::REPAIRS`]): deduplication
/// spans the whole process because `error.log` is a single file per run.
pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(COLOR_CHAR_LOADED, "44 0f be d2", "missing font color character loaded into r10d"),
        Point::mid_hook(MISSING_COLOR_LOG, "48 8d 05 07 8b 7f 00", "missing font color error log entry", &MISSING_COLOR_HOOK).uses(&[BITMAPFONT_SOURCE_PATH]),
        Point::keep(
            MISSING_COLOR_LOG_BODY,
            "c7 44 24 28 60 0d 00 00 45 8b c2 48 89 44 24 20 48 8d 15 b8 88 7f 00 c7 44 24 2c 00 10 00 00 48 8d 4c 24 20 e8 be 1d 17 00",
            "missing font color error log call",
        ),
        Point::keep(MISSING_COLOR_RETURN, "32 c0 48 83 c4 38 c3", "missing font color return false"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seen_chars_marks_each_byte_once_across_all_256_values() {
        let seen = SeenChars::new();
        for ch in 0u8..=255 {
            assert!(seen.mark_if_new(ch), "first occurrence of byte {ch:#x} must log");
            assert!(!seen.mark_if_new(ch), "second occurrence of byte {ch:#x} must skip");
        }
        for ch in [0u8, 63, 64, b'I', b'D', 127, 128, 191, 192, 255] {
            assert!(!seen.mark_if_new(ch), "subsequent occurrence of byte {ch:#x} must still skip");
        }
    }

    #[test]
    fn seen_chars_allows_exactly_one_winner_under_concurrent_access() {
        let seen = std::sync::Arc::new(SeenChars::new());
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let seen = std::sync::Arc::clone(&seen);
                std::thread::spawn(move || (0u8..=255).filter(|&ch| seen.mark_if_new(ch)).count())
            })
            .collect();
        let total_logged: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(total_logged, 256);
    }
}
