//! `concurrency`: deterministic interactive concurrency stress against 0.5.0's
//! off-main-thread single-player simulation and background save compression on
//! the player build.
//!
//! 1. High-load late game (`observer-1800.7.1`) running at speed 5 while the
//!    scenario continuously injects wheel zooms, drags, cursor hover sweeps
//!    across HUD and map, native panel toggles, and pause/resume switches—
//!    asserting prompt main-thread responsiveness, live changing frames, and
//!    forward date progression.
//! 2. Interruption boundary checks: triggering in-game load and in-process
//!    return to main menu immediately after `autosave` while speed-5
//!    simulation and background saving (both compressed and uncompressed) are
//!    actively in flight, then confirming the saved file reloads cleanly.
use super::{logs::Mark, text, visual, Build, Game, Parameter, Parameters, Played, Scenario};
use eu4_harmony_remote::{
    camera::{Camera, CameraRequest},
    input::{Button, Direction, InputRequest, Keys},
    menu::MenuRequest,
    session::Session,
    time::TimeRequest,
    ProvinceId,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub struct Concurrency;

impl Scenario for Concurrency {
    fn name(&self) -> &'static str {
        "concurrency"
    }

    fn about(&self) -> &'static str {
        "concurrent speed-5 off-main-thread simulation + rapid pan/zoom/hover/panel interactions and immediate load/return during active background saves"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Player
    }

    fn minutes(&self) -> u32 {
        4
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[Parameter { name: "save", default: "observer-1800.7.1", about: "late-game save used for high-load speed-5 concurrent stress" }]
    }

    fn saves(&self, parameters: &Parameters) -> Vec<String> {
        vec![parameters.text("save")]
    }

    fn play(&self, game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()> {
        let save = crate::saves::save_name(&parameters.text("save"));
        let user = game.user()?;
        *record = json!({});

        // Phase 1: default compressed autosaves + high-load speed-5 interaction burst.
        game.end();
        game.set_game_setting("compress_autosave", "yes")?;
        game.restart()?;

        game.ask::<Session>(&MenuRequest::Load { save: save.clone() })?;
        let began = game.observe_with_no_country()?;
        let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(ProvinceId(151)), x: None, y: None, glide: Some(false) })?;
        let () = game.ask(&TimeRequest::SetSpeed { speed: 5 })?;
        let () = game.ask(&TimeRequest::Resume {})?;

        let frame_start = visual::capture(game, Some(25))?;
        frame_start.assert_not_blank(game, "concurrency speed-5 initial frame")?;

        let mut max_rpc_ms = 0u128;
        let mut live_checks = 0u32;
        let key_f1 = Keys::parse("f1").expect("f1");
        let key_esc = Keys::parse("escape").expect("escape");
        let key_space = Keys::parse("space").expect("space");

        for step in 0..24u32 {
            let x = 300 + ((step * 197) % 1300);
            let y = 180 + ((step * 131) % 720);
            let dir = if step % 2 == 0 { Direction::Up } else { Direction::Down };

            let t0 = Instant::now();
            let () = game.ask_within(&InputRequest::Move { x, y, modifiers: None, scale: None }, Duration::from_secs(20))?;
            let () = game.ask_within(&InputRequest::Scroll { x, y, direction: dir, amount: Some(2), modifiers: None, scale: None }, Duration::from_secs(20))?;
            if step % 3 == 0 {
                let () = game.ask_within(
                    &InputRequest::Drag {
                        from_x: 960,
                        from_y: 540,
                        to_x: 760 + ((step * 43) % 400),
                        to_y: 440 + ((step * 29) % 200),
                        button: Some(Button::Middle),
                        modifiers: None,
                        scale: None,
                    },
                    Duration::from_secs(20),
                )?;
            }
            if step % 4 == 0 {
                let () = game.ask_within(&InputRequest::Key { keys: key_f1.clone(), repeat: None }, Duration::from_secs(20))?;
                let () = game.ask_within(&InputRequest::Move { x: 180, y: 260, modifiers: None, scale: None }, Duration::from_secs(20))?;
                let () = game.ask_within(&InputRequest::Key { keys: key_esc.clone(), repeat: None }, Duration::from_secs(20))?;
            }
            if step % 6 == 5 {
                let () = game.ask_within(&InputRequest::Key { keys: key_space.clone(), repeat: None }, Duration::from_secs(20))?;
                std::thread::sleep(Duration::from_millis(80));
                let () = game.ask_within(&InputRequest::Key { keys: key_space.clone(), repeat: None }, Duration::from_secs(20))?;
            }
            let _: Camera = game.ask_within(&CameraRequest::Get {}, Duration::from_secs(20))?;
            max_rpc_ms = max_rpc_ms.max(t0.elapsed().as_millis());

            if step % 8 == 7 {
                let f = visual::capture(game, Some(25))?;
                f.assert_not_blank(game, &format!("concurrency frame step {step}"))?;
                live_checks += 1;
            }
            std::thread::sleep(Duration::from_millis(120));
        }

        let after_burst = game.session()?;
        let days_advanced = super::days_between(began.date, after_burst.date);
        let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(ProvinceId(183)), x: None, y: None, glide: Some(false) })?;
        std::thread::sleep(Duration::from_millis(200));
        let frame_end = visual::capture(game, Some(25))?;
        frame_end.assert_not_blank(game, "concurrency post-burst frame")?;
        let visual_diff = visual::assert_frames_changed(game, &frame_start, &frame_end, 0.03, "concurrency post-burst rendering liveness")?;
        game.check(days_advanced >= 5, format!("speed-5 simulation stalled during concurrent interactions ({} -> {})", began.date, after_burst.date))?;

        // Phase 2: Interruption races during active speed-5 simulation &
        // background saving (compressed first, then uncompressed in true
        // windowed mode with `frame_rate_limit = unlimited` to also verify
        // windowed cursor/tooltip stability and bounded held-back pacing).
        let mut race_results = Vec::new();
        let mut windowed_unlimited_stats = json!({});
        for compress in [true, false] {
            if !compress {
                game.end();
                // Remove EU4's generated `pdx_settings.txt` so its cached
                // `display_mode="borderless_fullscreen"` does not override
                // windowed `settings.txt` on restart (`0x1573c10`).
                let _ = std::fs::remove_file(user.path().join("pdx_settings.txt"));
                game.set_game_setting("compress_autosave", "no")?;
                game.set_game_setting("fullScreen", "no")?;
                game.set_game_setting("borderless", "no")?;
                game.set_harmony_setting("frame_rate_limit", "unlimited")?;
                let restart_mark = Mark::of(&user);
                game.restart()?;

                let startup_msgs = restart_mark.messages(&user.core_log(), eu4_harmony_logging::CORE);
                game.check(
                    startup_msgs.iter().any(|m| m.contains("presentation unlimited")),
                    "restarted windowed run did not activate `frame_rate_limit = unlimited`",
                )?;
                let pdx_settings = std::fs::read_to_string(user.path().join("pdx_settings.txt")).unwrap_or_default();
                game.check(!pdx_settings.contains("borderless_fullscreen"), "restarted windowed run fell back to `borderless_fullscreen` in pdx_settings.txt")?;

                let windowed_mark = Mark::of(&user);
                game.ask::<Session>(&MenuRequest::Load { save: save.clone() })?;
                let windowed_began = game.observe_with_no_country()?;
                let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(ProvinceId(151)), x: None, y: None, glide: Some(false) })?;
                let () = game.ask(&TimeRequest::SetSpeed { speed: 5 })?;
                let () = game.ask(&TimeRequest::Resume {})?;

                // Hold the cursor steady over a province in true windowed mode
                // under `Unlimited` for > 10 s so `maybe_log_stats` emits a
                // window. Guards steady-state windowed `Unlimited` L1 liveness
                // and no-draw turn bounds (forced held-back transitions are
                // unit-tested directly in `drawing::pacing::tests`).
                let () = game.ask_within(&InputRequest::Move { x: 960, y: 540, modifiers: None, scale: None }, Duration::from_secs(20))?;
                let burst_start = Instant::now();
                let mut windowed_checks = 0u32;
                while burst_start.elapsed() < Duration::from_secs(11) {
                    let frame = visual::capture(game, Some(25))?;
                    frame.assert_not_blank(game, &format!("concurrency windowed unlimited check {windowed_checks}"))?;
                    windowed_checks += 1;
                    std::thread::sleep(Duration::from_secs(3));
                }
                let windowed_after = game.session()?;
                let windowed_days = super::days_between(windowed_began.date, windowed_after.date);
                game.check(
                    windowed_days >= 5,
                    format!("speed-5 simulation stalled in windowed unlimited mode ({} -> {})", windowed_began.date, windowed_after.date),
                )?;

                let msgs = windowed_mark.messages(&user.core_log(), eu4_harmony_logging::CORE);
                let windows: Vec<DrawingWindowStats> = msgs.iter().filter_map(|m| parse_drawing_window_stats(m)).collect();
                let max_l1_fps = windows.iter().map(|w| w.l1_fps).fold(0.0_f64, f64::max);
                let max_skipped = windows.iter().map(|w| w.skipped).max().unwrap_or(0);
                let max_held = windows.iter().map(|w| w.held).max().unwrap_or(0);
                game.check(!windows.is_empty(), "windowed unlimited burst did not emit a `drawing:` stats window")?;
                game.check(max_l1_fps > 0.0, format!("windowed unlimited burst recorded 0 L1 fps across {} stats window(s)", windows.len()))?;
                // At most ~240 Hz display pacing -> <= 2,400 held turns in 10 s;
                // an unpaced busy-spin under `Unlimited` hits tens of thousands.
                game.check(max_held <= 4_000, format!("windowed unlimited mode spun on held-back L1 turns: max {max_held} held turns in a 10 s window"))?;
                game.check(
                    max_skipped <= 10_000,
                    format!("windowed unlimited mode spun on skipped L1 turns: max {max_skipped} skipped turns in a 10 s window"),
                )?;
                windowed_unlimited_stats = json!({
                    "days_advanced": windowed_days,
                    "live_frame_checks": windowed_checks,
                    "stats_windows": windows.len(),
                    "max_l1_fps": (max_l1_fps * 10.0).round() / 10.0,
                    "max_skipped_per_10s": max_skipped,
                    "max_held_per_10s": max_held,
                });
            }
            let () = game.ask(&TimeRequest::SetSpeed { speed: 5 })?;
            let () = game.ask(&TimeRequest::Resume {})?;
            std::thread::sleep(Duration::from_millis(500));
            // Trigger background autosave and immediately issue an in-game load.
            game.console("autosave")?;
            let reloaded: Session = game.ask(&MenuRequest::Load { save: save.clone() })?;
            game.observe_with_no_country()?;

            // Trigger background autosave while running at speed 5 and immediately return to menu.
            let () = game.ask(&TimeRequest::SetSpeed { speed: 5 })?;
            let () = game.ask(&TimeRequest::Resume {})?;
            std::thread::sleep(Duration::from_millis(500));
            let expected_date = game.session()?.date;
            game.console("autosave")?;
            game.return_to_menu()?;

            // Confirm the autosave completed cleanly and loads without corruption.
            let check_loaded: Session = game.ask(&MenuRequest::Load { save: "autosave".into() })?;
            game.check(
                check_loaded.date.0 >= expected_date.0,
                format!("interrupted autosave (compress={compress}) loaded stale/corrupt date {} < {expected_date}", check_loaded.date),
            )?;
            game.return_to_menu()?;
            race_results.push(json!({
                "compress_autosave": compress,
                "mid_save_load_date": reloaded.date.to_string(),
                "post_return_autosave_date": check_loaded.date.to_string(),
            }));
        }

        *record = json!({
            "began": began.date.to_string(),
            "after_burst": after_burst.date.to_string(),
            "days_advanced": days_advanced,
            "max_rpc_ms": max_rpc_ms,
            "live_frame_checks": live_checks,
            "visual_diff": (visual_diff * 1000.0).round() / 1000.0,
            "windowed_unlimited": windowed_unlimited_stats,
            "save_races": race_results,
        });
        Ok(())
    }

    fn report(&self, record: &Value) -> Vec<String> {
        vec![
            "### Concurrent interaction & save races".into(),
            String::new(),
            format!(
                "Speed-5 interaction burst: {} -> {} ({} days), max batch RPC {} ms, {} non-blank checks, frame diff {}.",
                text(&record["began"]),
                text(&record["after_burst"]),
                text(&record["days_advanced"]),
                text(&record["max_rpc_ms"]),
                text(&record["live_frame_checks"]),
                text(&record["visual_diff"]),
            ),
            format!(
                "Windowed unlimited burst: {} days, {} non-blank checks, {} stats window(s), max L1 fps {}, max skipped/10s {}, max held/10s {}.",
                text(&record["windowed_unlimited"]["days_advanced"]),
                text(&record["windowed_unlimited"]["live_frame_checks"]),
                text(&record["windowed_unlimited"]["stats_windows"]),
                text(&record["windowed_unlimited"]["max_l1_fps"]),
                text(&record["windowed_unlimited"]["max_skipped_per_10s"]),
                text(&record["windowed_unlimited"]["max_held_per_10s"]),
            ),
            format!("Background save interruption races passed: {}.", record["save_races"].as_array().map_or(0, Vec::len)),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DrawingWindowStats {
    l1_fps: f64,
    skipped: u64,
    held: u64,
}

/// Parses L1 FPS and no-draw L1 counts from a periodic `drawing:` stats line:
/// `drawing: <l1_fps> L1 fps + ... (<inline> inline, <skipped> skipped, <held> held); ...`.
fn parse_drawing_window_stats(msg: &str) -> Option<DrawingWindowStats> {
    let rest = msg.strip_prefix("drawing: ")?;
    let (l1_str, after_l1) = rest.split_once(" L1 fps")?;
    let l1_fps = l1_str.trim().parse::<f64>().ok()?;
    let (_, paren) = after_l1.split_once('(')?;
    let (inside, _) = paren.split_once(')')?;
    let mut skipped = None;
    let mut held = None;
    for part in inside.split(',') {
        let part = part.trim();
        if let Some(n) = part.strip_suffix(" skipped") {
            skipped = n.trim().parse::<u64>().ok();
        } else if let Some(n) = part.strip_suffix(" held") {
            held = n.trim().parse::<u64>().ok();
        }
    }
    Some(DrawingWindowStats { l1_fps, skipped: skipped?, held: held? })
}

#[cfg(test)]
mod tests {
    use super::{parse_drawing_window_stats, DrawingWindowStats};

    #[test]
    fn parses_drawing_window_stats() {
        let line = "drawing: 42.3 L1 fps + 18.0 full fps (0 inline, 127 skipped, 14 held); L2 yields 3 (1.2 ms total); async saves 1; presentation wait sim 4 ms / main 1 ms; 2 crossing(s), 9 deferred, held back longest by 0x8c1430 2x 12 ms";
        assert_eq!(parse_drawing_window_stats(line), Some(DrawingWindowStats { l1_fps: 42.3, skipped: 127, held: 14 }));
        assert_eq!(parse_drawing_window_stats("drawing: simulation thread started (tid 123)"), None);
    }
}
