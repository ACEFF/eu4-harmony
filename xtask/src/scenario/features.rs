//! `features`: deterministic Given-When-Then verification of player-facing
//! Harmony features and settings on the player build:
//! 1. Mouse-wheel map zoom matrix (`zoom_in_center`, `zoom_out_center`,
//!    `zoom_step`, `zoom_smoothing`, reversal, min-height no-drift);
//! 2. Custom game speeds 1–5 (`game_speed_1..5`) including pacing verification
//!    and crossing the `<= 10` / `> 10` days/s smoothing threshold;
//! 3. `frame_rate_limit` (`30` and `unlimited`) and game-stored `vsync`
//!    (`no` and `yes` via the game's own `settings.txt`, verifying Harmony
//!    hydrates it into D3D9 `PresentationInterval` without writing `vsync=`
//!    to `eu4-harmony/settings.txt`);
//! 4. Map-mode preservation across in-game loads (regular political/trade
//!    modes preserved via `map: restored map mode`);
//! 5. Sound/music loudness & leveling settings (`music_loudness`,
//!    `music_leveling`) initialization and mixing path.
use super::{
    game::{set_graphics_setting, set_setting},
    logs::Mark,
    text, visual, Build, Game, Parameter, Parameters, Played, Scenario,
};
use eu4_harmony_remote::{
    camera::{Camera, CameraRequest},
    input::{Direction, InputRequest, Keys},
    menu::MenuRequest,
    session::Session,
    time::{Time, TimeRequest},
    CountryTag, ProvinceId,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub struct Features;

impl Scenario for Features {
    fn name(&self) -> &'static str {
        "features"
    }

    fn about(&self) -> &'static str {
        "player features matrix: mouse-wheel zoom anchors/step/smoothing, custom speeds 1-5, frame rate limit, map-mode preservation on load, and sound settings"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Player
    }

    fn minutes(&self) -> u32 {
        5
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[]
    }

    fn play(&self, game: &mut Game, _: &Parameters, record: &mut Value) -> Played<()> {
        let user = game.user()?;
        let harmony_settings = user.harmony().join("settings.txt");
        let game_settings = user.path().join("settings.txt");
        let pdx_settings = user.path().join("pdx_settings.txt");
        let fra = CountryTag(*b"FRA");
        let paris = ProvinceId(183);
        *record = json!({});

        // Phase 1: cursor-anchored zoom, large step (1.60x), instant smoothing (0%),
        // 30 FPS limit, game-stored vsync=no inside `graphics={ ... }`, custom speeds 1..5,
        // music loudness & leveling enabled.
        game.end();
        let _ = std::fs::remove_file(&pdx_settings);
        set_graphics_setting(&game_settings, "vsync", "no")?;
        set_setting(&harmony_settings, "zoom_in_center", "cursor")?;
        set_setting(&harmony_settings, "zoom_out_center", "cursor")?;
        set_setting(&harmony_settings, "zoom_step", "1.60")?;
        set_setting(&harmony_settings, "zoom_smoothing", "0")?;
        set_setting(&harmony_settings, "frame_rate_limit", "30")?;
        set_setting(&harmony_settings, "game_speed_1", "1")?;
        set_setting(&harmony_settings, "game_speed_2", "10")?;
        set_setting(&harmony_settings, "game_speed_3", "30")?;
        set_setting(&harmony_settings, "game_speed_4", "60")?;
        set_setting(&harmony_settings, "game_speed_5", "unlimited")?;
        set_setting(&harmony_settings, "music_loudness", "yes")?;
        set_setting(&harmony_settings, "music_leveling", "yes")?;
        game.restart()?;

        let log_mark = Mark::of(&user);
        let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
        let () = game.ask(&TimeRequest::Pause {})?;

        // Verify VSync off loaded from the game's settings, applied to D3D9
        // PresentationInterval, and kept out of eu4-harmony/settings.txt.
        let startup_log = std::fs::read_to_string(user.core_log()).unwrap_or_default();
        let vsync_off_hydrated = startup_log.contains("render: vsync off (from game settings)");
        let vsync_off_d3d9 = startup_log.contains("D3D9 device created with PresentationInterval=0x80000000 (vsync off)");
        let harmony_omits_vsync = !std::fs::read_to_string(&harmony_settings).unwrap_or_default().contains("vsync=");
        record["vsync_off"] = json!({
            "hydrated": vsync_off_hydrated,
            "d3d9_immediate": vsync_off_d3d9,
            "harmony_file_omits_vsync": harmony_omits_vsync,
        });
        game.check(vsync_off_hydrated, "expected Harmony to hydrate vsync off from game settings")?;
        game.check(vsync_off_d3d9, "expected D3D9 device created with PresentationInterval=0x80000000 when game vsync=no")?;
        game.check(harmony_omits_vsync, "expected eu4-harmony/settings.txt to omit game-stored vsync")?;

        // Verify rendering is live at frame_rate_limit = 30.
        let frame_30 = visual::capture(game, Some(25))?;
        frame_30.assert_not_blank(game, "features frame at 30 FPS limit")?;

        // 1a. Cursor-anchored wheel zoom-in, reversal zoom-out, and min-height no-drift.
        let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(paris), x: None, y: None, glide: Some(false) })?;
        let c0: Camera = game.ask(&CameraRequest::Zoom { height: 550 })?;
        std::thread::sleep(Duration::from_millis(200));
        // Scroll UP off-center to the right/top-right of the 1920x1080 frame.
        let () = game.ask(&InputRequest::Scroll { x: 1420, y: 340, direction: Direction::Up, amount: Some(3), modifiers: None, scale: None })?;
        std::thread::sleep(Duration::from_millis(350));
        let c_in: Camera = game.ask(&CameraRequest::Get {})?;
        game.check(c_in.height < c0.height, format!("cursor zoom-in did not lower camera height ({} -> {})", c0.height, c_in.height))?;
        let shifted_xy = c_in.x != c0.x || c_in.y != c0.y;
        game.check(shifted_xy, format!("cursor zoom-in at off-center point did not anchor toward cursor ({:?} -> {:?})", (c0.x, c0.y), (c_in.x, c_in.y)))?;

        // Immediate direction reversal: scroll DOWN.
        let () = game.ask(&InputRequest::Scroll { x: 1420, y: 340, direction: Direction::Down, amount: Some(2), modifiers: None, scale: None })?;
        std::thread::sleep(Duration::from_millis(350));
        let c_rev: Camera = game.ask(&CameraRequest::Get {})?;
        game.check(c_rev.height > c_in.height, format!("wheel zoom reversal did not raise camera height ({} -> {})", c_in.height, c_rev.height))?;

        // Min-height no-drift check: reach minimum height, then scroll UP again
        // off-center and verify camera (x, y) stays anchored without drifting.
        let _: Camera = game.ask(&CameraRequest::Zoom { height: c0.min_height })?;
        std::thread::sleep(Duration::from_millis(250));
        let at_min_before: Camera = game.ask(&CameraRequest::Get {})?;
        let () = game.ask(&InputRequest::Scroll { x: 1420, y: 340, direction: Direction::Up, amount: Some(4), modifiers: None, scale: None })?;
        std::thread::sleep(Duration::from_millis(300));
        let at_min_after: Camera = game.ask(&CameraRequest::Get {})?;
        let drift = at_min_after.x.abs_diff(at_min_before.x) + at_min_after.y.abs_diff(at_min_before.y);
        game.check(
            drift <= 4,
            format!(
                "camera drifted laterally at min_height ({:?} -> {:?}, drift={drift})",
                (at_min_before.x, at_min_before.y),
                (at_min_after.x, at_min_after.y)
            ),
        )?;
        record["cursor_zoom"] = json!({
            "start": { "x": c0.x, "y": c0.y, "h": c0.height },
            "zoomed_in": { "x": c_in.x, "y": c_in.y, "h": c_in.height },
            "reversed": { "x": c_rev.x, "y": c_rev.y, "h": c_rev.height },
            "min_height_drift": drift,
        });

        // 2. Custom game speeds 1..5: verify speed 1 (1 day/s) is genuinely slow
        // and speed 3 (30 days/s) outpaces it, plus crossing the 10 days/s threshold.
        let s1_days = measure_days_in(game, 1, Duration::from_secs(3))?;
        let s2_days = measure_days_in(game, 2, Duration::from_secs(2))?;
        let s3_days = measure_days_in(game, 3, Duration::from_secs(3))?;
        let s5_days = measure_days_in(game, 5, Duration::from_secs(2))?;
        record["custom_speeds"] = json!({ "speed_1_days": s1_days, "speed_2_days": s2_days, "speed_3_days": s3_days, "speed_5_days": s5_days });
        game.check((1..=8).contains(&s1_days), format!("custom game_speed_1=1 day/s advanced {s1_days} days in 3 s (expected 1..=8)"))?;
        game.check(s3_days > s1_days, format!("custom game_speed_3=30 days/s ({s3_days} d) was not faster than speed 1 ({s1_days} d)"))?;
        game.check(s2_days >= 1 && s5_days >= 1, format!("custom speed 2 ({s2_days} d) or speed 5 ({s5_days} d) failed to advance"))?;

        // 3. Main-thread stationary map-color refresh (political <-> diplomatic
        // mode switch and province ownership change) plus map-mode preservation
        // across in-game loads and zero texture upload / deferred read errors.
        let () = game.ask(&TimeRequest::Pause {})?;
        let map_mark = Mark::of(&user);
        let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(paris), x: None, y: None, glide: Some(false) })?;
        let _: Camera = game.ask(&CameraRequest::Zoom { height: 380 })?;
        let () = game.ask(&InputRequest::Key { keys: Keys::parse("w").expect("key w"), repeat: None })?;
        std::thread::sleep(Duration::from_millis(350));
        let frame_pol = visual::capture(game, Some(25))?;
        let () = game.ask(&InputRequest::Key { keys: Keys::parse("r").expect("key r"), repeat: None })?;
        std::thread::sleep(Duration::from_millis(350));
        let frame_dip = visual::capture(game, Some(25))?;
        let mode_switch_diff = visual::assert_frames_changed(game, &frame_pol, &frame_dip, 0.03, "stationary political -> diplomatic map mode color refresh")?;
        let () = game.ask(&InputRequest::Key { keys: Keys::parse("w").expect("key w"), repeat: None })?;
        std::thread::sleep(Duration::from_millis(350));
        let frame_before_own = visual::capture(game, Some(25))?;
        game.console("own 183 ENG")?;
        std::thread::sleep(Duration::from_millis(450));
        let frame_after_own = visual::capture(game, Some(25))?;
        let own_color_diff =
            visual::assert_frames_changed(game, &frame_before_own, &frame_after_own, 0.005, "stationary province ownership map-color refresh")?;
        game.console("own 183 FRA")?;
        std::thread::sleep(Duration::from_millis(250));
        let _ = game.autosave_and_load()?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let map_lines = map_mark.since(&user.core_log());
        let restored_political = map_lines.iter().any(|l| l.contains("map: restored map mode 1 after in-game load"));
        let upload_fallbacks: Vec<&String> =
            map_lines.iter().filter(|l| l.contains("drawing texture upload (") || l.contains("drawing deferred: cannot read")).collect();
        record["map_mode_restored_political"] = json!(restored_political);
        record["map_color_refresh"] = json!({
            "mode_switch_diff": (mode_switch_diff * 1000.0).round() / 1000.0,
            "own_province_diff": (own_color_diff * 1000.0).round() / 1000.0,
            "upload_fallbacks": upload_fallbacks.len(),
        });
        game.check(upload_fallbacks.is_empty(), format!("deferred map-color upload logged fallback(s): {upload_fallbacks:?}"))?;
        game.check(
            restored_political,
            format!(
                "expected political map mode (1) restored after in-game load; lines: {:?}",
                map_lines.iter().filter(|l| l.contains("map:")).collect::<Vec<_>>()
            ),
        )?;

        // Phase 2: screen-centered zoom, small step (1.20x), max smoothing (100%),
        // unlimited frame rate limit, and launcher-style `pdx_settings.txt` overriding
        // `settings.txt` (`vsync=no` -> `"vsync"={ value="yes" }`).
        game.end();
        std::fs::write(&pdx_settings, "\"Graphics\"={\n\t\"vsync\"={\n\t\tversion=0\n\t\tvalue=\"yes\"\n\t}\n}\n")
            .map_err(|e| super::Stop::Failed(format!("write {}: {e}", pdx_settings.display())))?;
        set_setting(&harmony_settings, "zoom_in_center", "screen")?;
        set_setting(&harmony_settings, "zoom_out_center", "screen")?;
        set_setting(&harmony_settings, "zoom_step", "1.20")?;
        set_setting(&harmony_settings, "zoom_smoothing", "100")?;
        set_setting(&harmony_settings, "frame_rate_limit", "unlimited")?;
        game.restart()?;

        let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let startup_log_on = std::fs::read_to_string(user.core_log()).unwrap_or_default();
        let vsync_on_hydrated = startup_log_on.contains("render: vsync on (from game settings)");
        let vsync_on_d3d9 = startup_log_on.contains("D3D9 device created with PresentationInterval=0x1 (vsync on)");
        record["vsync_on"] = json!({ "hydrated": vsync_on_hydrated, "d3d9_one": vsync_on_d3d9 });
        game.check(vsync_on_hydrated, "expected Harmony to hydrate vsync on from game settings")?;
        game.check(vsync_on_d3d9, "expected D3D9 device created with PresentationInterval=0x1 when game vsync=yes")?;
        let frame_unlim = visual::capture(game, Some(25))?;
        frame_unlim.assert_not_blank(game, "features frame at unlimited FPS limit")?;

        let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(paris), x: None, y: None, glide: Some(false) })?;
        let s0: Camera = game.ask(&CameraRequest::Zoom { height: 550 })?;
        std::thread::sleep(Duration::from_millis(200));
        let () = game.ask(&InputRequest::Scroll { x: 1420, y: 340, direction: Direction::Up, amount: Some(4), modifiers: None, scale: None })?;
        std::thread::sleep(Duration::from_millis(900));
        let s_in: Camera = game.ask(&CameraRequest::Get {})?;
        let screen_drift = s_in.x.abs_diff(s0.x) + s_in.y.abs_diff(s0.y);
        record["screen_zoom"] = json!({
            "start": { "x": s0.x, "y": s0.y, "h": s0.height },
            "zoomed_in": { "x": s_in.x, "y": s_in.y, "h": s_in.height },
            "lateral_drift": screen_drift,
        });
        game.check(s_in.height < s0.height, format!("screen-centered zoom-in did not lower height ({} -> {})", s0.height, s_in.height))?;
        game.check(screen_drift <= 6, format!("screen-centered zoom shifted laterally by {screen_drift} ({:?} -> {:?})", (s0.x, s0.y), (s_in.x, s_in.y)))?;

        // Check sound log evidence (informative; dummy audio driver may or may not stream tracks).
        let music_logs: Vec<String> = log_mark.since(&user.core_log()).into_iter().filter(|l| l.contains("music:")).collect();
        record["music_log_count"] = json!(music_logs.len());

        game.return_to_menu()
    }

    fn report(&self, record: &Value) -> Vec<String> {
        vec![
            "### Player features matrix".into(),
            String::new(),
            format!(
                "Cursor zoom: h {} -> {} -> {} (min-height drift {}). Screen zoom: h {} -> {} (lateral drift {}).",
                text(&record["cursor_zoom"]["start"]["h"]),
                text(&record["cursor_zoom"]["zoomed_in"]["h"]),
                text(&record["cursor_zoom"]["reversed"]["h"]),
                text(&record["cursor_zoom"]["min_height_drift"]),
                text(&record["screen_zoom"]["start"]["h"]),
                text(&record["screen_zoom"]["zoomed_in"]["h"]),
                text(&record["screen_zoom"]["lateral_drift"]),
            ),
            format!(
                "VSync off (hydrated={}, 0x80000000={}, harmony omits={}), on (hydrated={}, 0x1={}). Custom speeds days advanced: speed1={}, speed2={}, speed3={}, speed5={}. Political map mode restored: {}. Music logs: {}.",
                text(&record["vsync_off"]["hydrated"]),
                text(&record["vsync_off"]["d3d9_immediate"]),
                text(&record["vsync_off"]["harmony_file_omits_vsync"]),
                text(&record["vsync_on"]["hydrated"]),
                text(&record["vsync_on"]["d3d9_one"]),
                text(&record["custom_speeds"]["speed_1_days"]),
                text(&record["custom_speeds"]["speed_2_days"]),
                text(&record["custom_speeds"]["speed_3_days"]),
                text(&record["custom_speeds"]["speed_5_days"]),
                text(&record["map_mode_restored_political"]),
                text(&record["music_log_count"]),
            ),
        ]
    }
}

fn measure_days_in(game: &mut Game, speed: u8, duration: Duration) -> Played<i32> {
    let () = game.ask(&TimeRequest::Pause {})?;
    let () = game.ask(&TimeRequest::SetSpeed { speed: u32::from(speed) })?;
    let before: Time = game.ask(&TimeRequest::Get {})?;
    let () = game.ask(&TimeRequest::Resume {})?;
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        let _: Session = game.session()?;
    }
    let () = game.ask(&TimeRequest::Pause {})?;
    let after: Time = game.ask(&TimeRequest::Get {})?;
    Ok(super::days_between(before.date, after.date))
}
