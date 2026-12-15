//! Dirty-gated top-bar alert refresh (`CAlertManager::Update`, `0xdf5860`,
//! `docs/game/interface/alerts.md`).
//!
//! `CInGameIdler::Update` (`0x8137c0`) calls `0xdf5860(mgr)` every frame:
//! - Part 1 (`0xdf5966..0xdf5ba7`) animates active alert icons' slide/drop-in
//!   positions (`dt = [idler+0x310]`).
//! - Part 2 (`0xdf5bad..0xdf5e6b`) animates diplomatic offer icons (`mgr+0x4c78`)
//!   and drives their flash/auto-decline timers (`0x10805f0`).
//! - Part 3 (`0xdf5e6b..0xdf6e9b`) evaluates 114 alert types (`0..0x72`):
//!   one round-robin inactive alert (`[mgr+0x4af8]`) plus **every currently
//!   active alert** (`alert[i].window != NULL`), rebuilding each active alert's
//!   full localized tooltip via `0xe02260`.
//!
//! In a late-game empire (e.g. 1780 Ottomans with ~17 active alerts), Part 3
//! runs every single paused frame (~24% of main-thread time plus ~0.4–0.75
//! cores across TBB worker threads woken every frame by
//! `alert_national_decisions` at `0xe075b0` -> `0xe0fe50`), even when no game
//! day has passed, no command or console command has run, and no discrete user
//! input has arrived.
//!
//! Because `CAlertManager` is presentation-only (no simulation, AI, RNG, save,
//! or checksum path reads it), Part 1 and Part 2 continue running natively on
//! every frame while Part 3 tracks a state signature
//! `(world_gen, world_ptr, mgr_ptr, date, country_tag, country_ptr, dirty_seq,
//! dismissed_mask, disabled_mask)` plus the post-pass `active_mask`:
//! - Mid-day frames (`world + 0x1e10 != 0`) reset the cached state and run
//!   native Part 3 directly so half-computed day state is never cached across
//!   day completion.
//! - When the signature changes or any active alert window was altered outside
//!   Part 3 (observe-mode no-country clear `0xdf5950`, top-bar teardown
//!   `0x14318c0`, D3D9 device reset ABA reuse, or right-click dismiss), Part 3
//!   runs normally (all active alerts plus one round-robin slot, zero frames of
//!   latency).
//! - On subsequent frames with the exact same signature and matching
//!   `active_mask`, already-active alerts are skipped while the round-robin
//!   sweep finishes checking the remaining inactive slots once
//!   (`SweepInactiveOnly`, 0..113 frames). If `0xdf5800` clears a session-
//!   dismissed flag (`base + 0x40`) during the sweep, `dismissed_mask` changes
//!   on the next frame and restarts the sweep so the alert resurfaces on its
//!   second visit as in vanilla.
//! - Once all 114 slots have been evaluated for the unchanged signature, Part 3
//!   jumps straight to its epilogue (`0xdf6e9b`, `SkipAll`).
//!
//! Checked mode (`speed::checked`) runs the game's full Part 3 on every
//! `SweepInactiveOnly` / `SkipAll` frame and verifies that no skipped alert
//! changed visibility, dismissed/disabled flags, priority, or tooltip text
//! (`instant_text` / `delayed_text`). Banner/icon overlay textures set by
//! `0xe0cfb0`/`0xe0d180` are not separately hashed.
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::objects::campaign::{globals::WORLD, world};
use eu4_harmony_core_native::objects::gui::mouse_input;
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU8, Ordering};

const ALERT_COUNT: usize = 0x72;
const ALERT_STRIDE: usize = 0xa8;
const MGR_ALERTS_BASE: usize = 0x28;
const ALERT_DISMISSED_OFF: usize = 0x40;
const ALERT_DISABLED_OFF: usize = 0x41;
const ALERT_WINDOW_REL: usize = 0x20;
const ALERT_WINDOW_OFF: usize = MGR_ALERTS_BASE + ALERT_WINDOW_REL;
const ALERT_INSTANT_TEXT_OFF: usize = 0x58;
const ALERT_DELAYED_TEXT_OFF: usize = 0x78;
const ALERT_PRIORITY_REL: usize = 0xa0;
const ALERT_PRIORITY_OFF: usize = MGR_ALERTS_BASE + ALERT_PRIORITY_REL;
const MGR_ROUND_ROBIN: usize = 0x4af8;
const STACK_TAG_OFFSET: usize = 0x68;

/// Entry to Part 3 of `0xdf5860` (`mov ebx, esi; mov [rbp], ebx; mov r15, rsi; mov [rbp+0x1a8], rsi`).
const PART3_ENTRY: usize = 0xdf5e6b;
const PART3_BODY: usize = 0xdf5e7a;
const ALERT_EPILOGUE: usize = 0xdf6e9b;

/// Inside the 114-alert loop (`cmp ebx, [r12+0x4af8]; je; imul; cmp window, 0; jne`).
const LOOP_FILTER: usize = 0xdf5ec8;
const LOOP_SKIP: usize = 0xdf5ee1;
const LOOP_EVAL: usize = 0xdf5ef2;

/// End of the 114-alert loop (`inc dword ptr [r12+0x4af8]`).
const LOOP_DONE: usize = 0xdf6e7d;
const LOOP_DONE_NEXT: usize = 0xdf6e85;

/// `0x836f10`: `CInputEvent` enqueued on an idler (filters out bare mouse motion).
/// Commands (`0x14cea10`), daily update completion (`0x758430`), game console
/// runs (`0x1721320`), observe country-in-view changes, and `as_game` script
/// mutations bump [`speed::note_world_state_changed`] from their owning modules.
const INPUT_ENQUEUE: usize = 0x836f10;
const MOUSE_MOVE_KIND: u32 = 1;

/// Active during a single `0xdf5860` call on the OS main thread: when `1`,
/// `LOOP_FILTER_HOOK` evaluates only the inactive round-robin slot.
static SWEEP_INACTIVE_ONLY: AtomicU8 = AtomicU8::new(0);

/// Active during a single `0xdf5860` call on the OS main thread: when `1`,
/// `LOOP_DONE_HOOK` calls `finish_alert_pass` to record the post-pass active
/// mask (and verify `PENDING_CHECK` in checked mode). Zero on mid-day frames
/// and never reached on `SkipAll`.
static POST_PASS_PENDING: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AlertMasks {
    active: u128,
    dismissed: u128,
    disabled: u128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AlertSig {
    world_gen: u64,
    world_ptr: usize,
    mgr_ptr: usize,
    date: i32,
    country_tag: u64,
    country_ptr: usize,
    dirty_seq: u64,
    dismissed_mask: u128,
    disabled_mask: u128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassDecision {
    Full,
    SweepInactiveOnly,
    SkipAll,
}

#[derive(Default)]
struct RefreshState {
    last: Option<AlertSig>,
    last_post_active: Option<u128>,
    swept: usize,
}

impl RefreshState {
    fn reset(&mut self) {
        self.last = None;
        self.last_post_active = None;
        self.swept = 0;
    }

    fn decide(&mut self, sig: AlertSig, cur_active: u128) -> PassDecision {
        if self.last != Some(sig) || self.last_post_active != Some(cur_active) {
            self.last = Some(sig);
            self.last_post_active = None;
            self.swept = 1;
            PassDecision::Full
        } else if self.swept < ALERT_COUNT {
            self.last_post_active = None;
            self.swept += 1;
            PassDecision::SweepInactiveOnly
        } else {
            PassDecision::SkipAll
        }
    }

    fn record_post_active(&mut self, active: u128) {
        if self.last.is_some() {
            self.last_post_active = Some(active);
        }
    }
}

struct AlertSnapshot {
    masks: AlertMasks,
    priorities: [i32; ALERT_COUNT],
    hashes: [u64; ALERT_COUNT],
}

struct PendingCheck {
    decision: PassDecision,
    dirty_seq: u64,
    pre: AlertSnapshot,
}

thread_local! {
    static STATE: RefCell<RefreshState> = RefCell::new(RefreshState::default());
    static PENDING_CHECK: RefCell<Option<PendingCheck>> = const { RefCell::new(None) };
}

#[inline]
unsafe fn read_alert_masks(mgr: usize) -> AlertMasks {
    let mut masks = AlertMasks::default();
    for i in 0..ALERT_COUNT {
        let base = mgr + i * ALERT_STRIDE;
        let bit = 1u128 << i;
        if unsafe { *((base + ALERT_WINDOW_OFF) as *const usize) } != 0 {
            masks.active |= bit;
        }
        if unsafe { *((base + ALERT_DISMISSED_OFF) as *const u8) } != 0 {
            masks.dismissed |= bit;
        }
        if unsafe { *((base + ALERT_DISABLED_OFF) as *const u8) } != 0 {
            masks.disabled |= bit;
        }
    }
    masks
}

#[inline]
unsafe fn hash_msvc_string(addr: usize, seed: u64) -> u64 {
    let len = unsafe { *((addr + game_string::SIZE) as *const usize) };
    let cap = unsafe { *((addr + game_string::CAPACITY) as *const usize) };
    let mut h = seed ^ (len as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    if len == 0 || len > cap || len > 1 << 20 {
        return h;
    }
    let ptr = if cap > game_string::INLINE { unsafe { *(addr as *const *const u8) } } else { addr as *const u8 };
    if ptr.is_null() {
        return h;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    for &b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x1000_0000_01b3);
    }
    h
}

#[inline]
unsafe fn snapshot_alerts(mgr: usize) -> AlertSnapshot {
    let mut masks = AlertMasks::default();
    let mut priorities = [0i32; ALERT_COUNT];
    let mut hashes = [0u64; ALERT_COUNT];
    for i in 0..ALERT_COUNT {
        let base = mgr + i * ALERT_STRIDE;
        let bit = 1u128 << i;
        priorities[i] = unsafe { *((base + ALERT_PRIORITY_OFF) as *const i32) };
        if unsafe { *((base + ALERT_DISMISSED_OFF) as *const u8) } != 0 {
            masks.dismissed |= bit;
        }
        if unsafe { *((base + ALERT_DISABLED_OFF) as *const u8) } != 0 {
            masks.disabled |= bit;
        }
        if unsafe { *((base + ALERT_WINDOW_OFF) as *const usize) } != 0 {
            masks.active |= bit;
            let h1 = unsafe { hash_msvc_string(base + ALERT_INSTANT_TEXT_OFF, 0xcbf2_9ce4_8422_2325) };
            hashes[i] = unsafe { hash_msvc_string(base + ALERT_DELAYED_TEXT_OFF, h1) };
        }
    }
    AlertSnapshot { masks, priorities, hashes }
}

fn decide_alert_pass(mgr: usize, country_tag: u64, country_ptr: usize) -> bool {
    SWEEP_INACTIVE_ONLY.store(0, Ordering::Relaxed);
    POST_PASS_PENDING.store(0, Ordering::Relaxed);
    PENDING_CHECK.with(|p| *p.borrow_mut() = None);
    if mgr == 0 || country_ptr == 0 {
        STATE.with(|s| s.borrow_mut().reset());
        return true;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let world_ptr = unsafe { *(m.at(WORLD) as *const usize) };
    if world_ptr == 0 {
        STATE.with(|s| s.borrow_mut().reset());
        return true;
    }
    // Frames inside a day see partially updated day state (date is
    // incremented at `0x7584f9` before daily/monthly work finishes). Never
    // cache across them.
    if unsafe { *((world_ptr + world::DAILY_UPDATE) as *const u8) } != 0 {
        STATE.with(|s| s.borrow_mut().reset());
        return true;
    }

    let date = unsafe { *((world_ptr + world::DATE) as *const i32) };
    let dirty_seq = speed::world_state_seq();
    let masks = unsafe { read_alert_masks(mgr) };
    let sig = AlertSig {
        world_gen: super::world_generation(),
        world_ptr,
        mgr_ptr: mgr,
        date,
        country_tag,
        country_ptr,
        dirty_seq,
        dismissed_mask: masks.dismissed,
        disabled_mask: masks.disabled,
    };
    let decision = STATE.with(|s| s.borrow_mut().decide(sig, masks.active));

    if speed::checked(&SPEED_UP) && decision != PassDecision::Full {
        let pre = unsafe { snapshot_alerts(mgr) };
        PENDING_CHECK.with(|p| {
            *p.borrow_mut() = Some(PendingCheck { decision, dirty_seq, pre });
        });
        POST_PASS_PENDING.store(1, Ordering::Relaxed);
        return true;
    }

    match decision {
        PassDecision::Full => {
            POST_PASS_PENDING.store(1, Ordering::Relaxed);
            true
        }
        PassDecision::SweepInactiveOnly => {
            SWEEP_INACTIVE_ONLY.store(1, Ordering::Relaxed);
            POST_PASS_PENDING.store(1, Ordering::Relaxed);
            true
        }
        PassDecision::SkipAll => false,
    }
}

fn finish_alert_pass(mgr: usize) {
    POST_PASS_PENDING.store(0, Ordering::Relaxed);
    let pending = PENDING_CHECK.with(|p| p.borrow_mut().take());
    if mgr == 0 {
        return;
    }

    let Some(pending) = pending else {
        let post_active = unsafe { read_alert_masks(mgr) }.active;
        STATE.with(|s| s.borrow_mut().record_post_active(post_active));
        return;
    };

    let post = unsafe { snapshot_alerts(mgr) };
    STATE.with(|s| s.borrow_mut().record_post_active(post.masks.active));
    if speed::world_state_seq() != pending.dirty_seq {
        return;
    }
    let mut mismatch: Option<(usize, &'static str)> = None;
    for i in 0..ALERT_COUNT {
        let was_active = (pending.pre.masks.active >> i) & 1 != 0;
        let now_active = (post.masks.active >> i) & 1 != 0;
        let was_dismissed = (pending.pre.masks.dismissed >> i) & 1 != 0;
        let now_dismissed = (post.masks.dismissed >> i) & 1 != 0;
        let was_disabled = (pending.pre.masks.disabled >> i) & 1 != 0;
        let now_disabled = (post.masks.disabled >> i) & 1 != 0;
        let prio_changed = pending.pre.priorities[i] != post.priorities[i];
        let text_changed = pending.pre.hashes[i] != post.hashes[i];

        match pending.decision {
            PassDecision::SweepInactiveOnly => {
                if was_active {
                    if !now_active {
                        mismatch = Some((i, "active alert disappeared"));
                        break;
                    }
                    if was_dismissed != now_dismissed || was_disabled != now_disabled {
                        mismatch = Some((i, "active alert dismiss/disable flag changed"));
                        break;
                    }
                    if prio_changed {
                        mismatch = Some((i, "active alert priority changed"));
                        break;
                    }
                    if text_changed {
                        mismatch = Some((i, "active alert text changed"));
                        break;
                    }
                }
            }
            PassDecision::SkipAll => {
                if was_active != now_active {
                    mismatch = Some((i, if now_active { "inactive alert appeared" } else { "active alert disappeared" }));
                    break;
                }
                if was_dismissed != now_dismissed || was_disabled != now_disabled {
                    mismatch = Some((i, "alert dismiss/disable flag changed"));
                    break;
                }
                if prio_changed {
                    mismatch = Some((i, "alert priority changed"));
                    break;
                }
                if was_active && text_changed {
                    mismatch = Some((i, "active alert text changed"));
                    break;
                }
            }
            PassDecision::Full => {}
        }
    }
    speed::compared(&SPEED_UP, mismatch.is_none(), || {
        let (idx, why) = mismatch.unwrap_or((0, "unknown"));
        format!("alert-refresh {:?} alert={idx} ({idx:#x}): {why}", pending.decision)
    });
}

fn input_enqueue_before(call: &mut Call) {
    let event = call.arg(1);
    if event == 0 {
        return;
    }
    let device = unsafe { *((event + mouse_input::DEVICE) as *const u32) };
    let kind = unsafe { *((event + mouse_input::KIND) as *const u32) };
    if device != mouse_input::MOUSE || kind != MOUSE_MOVE_KIND {
        speed::note_world_state_changed();
    }
}

mid_hook! {
    // At `0xdf5e6b`, `r12` is `CAlertManager*`, `r13` is `CCountry*`, and
    // `[rsp + 0x68]` is the resolved player / country-in-view tag.
    PART3_ENTRY_HOOK(ctx) -> Body = PART3_BODY, Skip = ALERT_EPILOGUE => {
        let country_tag = unsafe { *(ctx.stack_addr(STACK_TAG_OFFSET as isize) as *const u64) };
        if decide_alert_pass(ctx.r12, country_tag, ctx.r13) {
            let esi = ctx.esi();
            ctx.set_ebx(esi);
            unsafe { *(ctx.frame_addr(0) as *mut u32) = esi };
            ctx.r15 = ctx.rsi;
            unsafe { *(ctx.frame_addr(0x1a8) as *mut usize) = ctx.rsi };
            Exit::Body
        } else {
            Exit::Skip
        }
    }
}

mid_hook! {
    LOOP_FILTER_HOOK(ctx) -> Skip = LOOP_SKIP, Eval = LOOP_EVAL => {
        let rr = unsafe { *((ctx.r12 + MGR_ROUND_ROBIN) as *const u32) };
        let is_rr = ctx.ebx() == rr;
        let window_addr = ctx.r15.wrapping_mul(ALERT_STRIDE).wrapping_add(ctx.rdi).wrapping_add(ALERT_WINDOW_REL);
        if SWEEP_INACTIVE_ONLY.load(Ordering::Relaxed) != 0 {
            if is_rr && unsafe { *(window_addr as *const usize) } == 0 {
                Exit::Eval
            } else {
                Exit::Skip
            }
        } else if is_rr || unsafe { *(window_addr as *const usize) } != 0 {
            Exit::Eval
        } else {
            Exit::Skip
        }
    }
}

mid_hook! {
    LOOP_DONE_HOOK(ctx) -> Next = LOOP_DONE_NEXT => {
        if POST_PASS_PENDING.load(Ordering::Relaxed) != 0 {
            finish_alert_pass(ctx.r12);
        }
        unsafe {
            let rr = (ctx.r12 + MGR_ROUND_ROBIN) as *mut u32;
            *rr = (*rr).wrapping_add(1);
        }
        Exit::Next
    }
}

/// Checked, every skipped or sweep-only alert refresh runs the game's full
/// Part 3 pass and verifies no skipped alert changed visibility,
/// dismissed/disabled flags, priority, or tooltip text.
pub const SPEED_UP: SpeedUp = SpeedUp::new("alert-refresh", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(PART3_ENTRY, "8b de 89 5d 00 4c 8b fe 48 89 b5 a8 01 00 00", "top-bar alert evaluation loop entry", &PART3_ENTRY_HOOK),
        Point::keep(PART3_BODY, "f3 44 0f 10 2d 81 b7 fc 00 f3 44 0f 10 0d 3c ba", "top-bar alert evaluation loop constants"),
        Point::keep(ALERT_EPILOGUE, "4c 8d 9c 24 98 25 00 00 41 0f 28 73 e8 41 0f 28", "top-bar alert update epilogue"),
        Point::keep(0xdf5918, "48 89 44 24 68 4c 8b 05", "top-bar alert resolved country tag stack slot").uses(&[STACK_TAG_OFFSET]),
        Point::keep(0xdf5936, "4c 8b 2c d1 4c 89 6c 24", "top-bar alert resolved country pointer in r13"),
        Point::mid_hook(
            LOOP_FILTER,
            "41 3b 9c 24 f8 4a 00 00 74 20 49 69 c7 a8 00 00 00 48 83 7c 38 20 00 75 11",
            "top-bar alert active and round-robin filter",
            &LOOP_FILTER_HOOK,
        )
        .uses(&[MGR_ROUND_ROBIN, ALERT_STRIDE, ALERT_WINDOW_REL]),
        Point::keep(LOOP_SKIP, "48 8d 8d 60 0c 00 00 e8 13 f9 ff ff", "top-bar alert loop skip branch"),
        Point::keep(LOOP_EVAL, "49 69 c7 a8 00 00 00 83 bc 38 a0 00 00 00 03", "top-bar alert loop eval branch").uses(&[ALERT_STRIDE, ALERT_PRIORITY_REL]),
        Point::mid_hook(LOOP_DONE, "41 ff 84 24 f8 4a 00 00", "top-bar alert round-robin increment", &LOOP_DONE_HOOK).uses(&[MGR_ROUND_ROBIN]),
        Point::keep(LOOP_DONE_NEXT, "41 8b 84 24 f8 4a 00 00 83 f8 72 0f 44 c6", "top-bar alert round-robin wrap"),
        Point::keep(
            0xe0cf4e,
            "49 83 7c 08 48 00 75 1c 41 80 7c 08 40 00 75 14 41 80 7c 08 41 00 75 0c",
            "show top-bar alert window, dismissed, and disabled fields",
        )
        .uses(&[ALERT_WINDOW_OFF, ALERT_DISMISSED_OFF, ALERT_DISABLED_OFF]),
        Point::keep(0xdf5666, "48 8d 5f 58 48 8d 45 b7", "alert instant tooltip text field").uses(&[ALERT_INSTANT_TEXT_OFF]),
        Point::keep(0xdf56c1, "48 8d 5f 78 48 8d 45 b7", "alert delayed tooltip text field").uses(&[ALERT_DELAYED_TEXT_OFF]),
        Point::observe(
            INPUT_ENQUEUE,
            "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48 8b 71 08 48 8b f9",
            "alert refresh: idler input event enqueue",
            2,
            Some(input_enqueue_before),
            None,
        ),
        Point::keep(0x156a3a3, "48 c7 44 24 30 01 00 00 00", "mouse motion input kind constant").uses(&[MOUSE_MOVE_KIND as usize]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(date: i32, dirty_seq: u64) -> AlertSig {
        AlertSig {
            world_gen: 1,
            world_ptr: 0x1000,
            mgr_ptr: 0x2000,
            date,
            country_tag: 0x0100_0005_0000_0001,
            country_ptr: 0x3000,
            dirty_seq,
            dismissed_mask: 0,
            disabled_mask: 0,
        }
    }

    #[test]
    fn full_then_sweep_113_times_then_skip_until_state_changes() {
        let mut st = RefreshState::default();
        let s1 = sig(100, 1);
        let active = 0b10101u128;
        assert_eq!(st.decide(s1, active), PassDecision::Full);
        st.record_post_active(active);
        for _ in 1..ALERT_COUNT {
            assert_eq!(st.decide(s1, active), PassDecision::SweepInactiveOnly);
            st.record_post_active(active);
        }
        assert_eq!(st.decide(s1, active), PassDecision::SkipAll);
        assert_eq!(st.decide(s1, active), PassDecision::SkipAll);

        // Any change resets immediately to Full.
        let s2 = sig(101, 1);
        assert_eq!(st.decide(s2, active), PassDecision::Full);
        st.record_post_active(active);
        assert_eq!(st.decide(s2, active), PassDecision::SweepInactiveOnly);

        let s3 = sig(101, 2);
        assert_eq!(st.decide(s3, active), PassDecision::Full);
    }

    #[test]
    fn external_window_clear_or_undismiss_restarts_sweep() {
        let mut st = RefreshState::default();
        let mut s = sig(100, 1);
        s.dismissed_mask = 1u128 << 10;
        let active = 0b111u128;
        assert_eq!(st.decide(s, active), PassDecision::Full);
        st.record_post_active(active);
        for _ in 1..ALERT_COUNT {
            assert_eq!(st.decide(s, active), PassDecision::SweepInactiveOnly);
            st.record_post_active(active);
        }
        assert_eq!(st.decide(s, active), PassDecision::SkipAll);

        // Observe-mode no-country clear / D3D9 ABA reset clears active windows.
        assert_eq!(st.decide(s, 0), PassDecision::Full);
        st.record_post_active(active);

        // `0xdf5800` clearing a session-dismissed bit restarts the sweep so
        // the alert gets its second visit with `base + 0x40 == 0`.
        s.dismissed_mask = 0;
        assert_eq!(st.decide(s, active), PassDecision::Full);
        st.record_post_active(active);
        assert_eq!(st.decide(s, active), PassDecision::SweepInactiveOnly);
    }

    #[test]
    fn aborted_pass_or_mid_day_reset_forces_full_next_frame() {
        let mut st = RefreshState::default();
        let s = sig(100, 1);
        assert_eq!(st.decide(s, 1), PassDecision::Full);
        // No `record_post_active` (simulated early exit/exception) -> must rerun Full.
        assert_eq!(st.decide(s, 1), PassDecision::Full);
        st.record_post_active(1);
        assert_eq!(st.decide(s, 1), PassDecision::SweepInactiveOnly);
        st.record_post_active(1);

        // Mid-day reset clears everything.
        st.reset();
        assert_eq!(st.decide(s, 1), PassDecision::Full);
    }
}
