//! `framework-ui`: end-to-end verification of the framework's own UI on the
//! `dev` build using the read-only `framework_ui` layout probe and real mouse
//! and keyboard input (`input.click`, `input.key`).
//!
//! Covers:
//! 1. Main-menu corner bar (`Harmony` version badge, `Mods`, `Settings`),
//!    opening and closing the Mods window;
//! 2. Settings window at `game_ui_scale = 1.0` across all 8 pages
//!    (`LanguageFonts`, `Sessions`, `GameSpeed`, `Achievements`, `Display`,
//!    `Sound`, `Advanced`, `About`) with viewport fit assertions;
//! 3. Immediate setting toggle (`save_ironman_before_load`), next-start toggle
//!    (`remote_control`) with `restart_prompt` (`restart_later`), and
//!    persistence in `eu4-harmony/settings.txt`;
//! 4. UI language hot-switch preview without restart + `discard_prompt`
//!    (`discard_confirm`);
//! 5. About page troubleshooting ZIP export: archive structure, no `.eu4`
//!    saves, user-profile redaction, and cleanup of the exported file;
//! 6. In-game pause menu corner bar and settings locking
//!    (`LanguageFonts`/`Achievements`/`Advanced` disabled; `Sessions`,
//!    `GameSpeed`, `Display`, `Sound` editable);
//! 7. HiDPI / scaled layout (`game_ui_scale = 1.5`) verifying corner bar and
//!    settings windows stay inside the viewport.
use super::{
    game::{read_setting, set_setting},
    logs::Mark,
    text, Build, Game, Parameter, Parameters, Played, Scenario, Stop,
};
use eu4_harmony_remote::{
    framework_ui::{Control, FrameworkUiRequest, UiState},
    input::{Button, InputRequest, Keys},
    menu::MenuRequest,
    session::Session,
    time::TimeRequest,
    CountryTag,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub struct FrameworkUi;

const PAGES: [&str; 8] = ["language_fonts", "sessions", "game_speed", "achievements", "display", "sound", "advanced", "about"];

impl Scenario for FrameworkUi {
    fn name(&self) -> &'static str {
        "framework-ui"
    }

    fn about(&self) -> &'static str {
        "framework UI corner bar, Mods and 8-page Settings flow, immediate/next-start persistence, language hot-switch, troubleshooting ZIP, in-game locking and 1.5x scale"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Dev
    }

    fn minutes(&self) -> u32 {
        4
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[]
    }

    fn play(&self, game: &mut Game, _: &Parameters, record: &mut Value) -> Played<()> {
        let user = game.user()?;
        let game_settings = user.path().join("settings.txt");
        let pdx_settings = user.path().join("pdx_settings.txt");
        let harmony_settings = user.harmony().join("settings.txt");
        game.end();
        set_graphics_game_ui_scale(&game_settings, "1.000")?;
        // Start without `pdx_settings.txt` so step 3c verifies that saving
        // `vsync` creates `"Graphics" -> "vsync"` in `pdx_settings.txt` via
        // `0x1574960` + `CSystemSettings::Save` even when the launcher never ran.
        let _ = fs::remove_file(&pdx_settings);
        set_setting(&harmony_settings, "save_ironman_before_load", "no")?;
        set_setting(&harmony_settings, "remote_control", "no")?;
        game.restart()?;

        // 1. Main-menu corner bar and Mods window.
        let main = wait_state(game, Duration::from_secs(20), "main menu corner bar", |s| {
            s.corner_context == "main_menu" && s.corner_items.len() == 3 && s.active_modal == "none"
        })?;
        let brand = find_control(&main.corner_items, "about")?;
        game.check(brand.label.contains("Harmony"), format!("corner brand badge missing Harmony: {:?}", brand.label))?;
        assert_controls_fit(game, &main, &main.corner_items, "main menu corner bar (1.0x)")?;

        click_control(game, find_control(&main.corner_items, "mods")?)?;
        let mods_open = wait_state(game, Duration::from_secs(10), "mods window open", |s| s.active_modal == "mods")?;
        assert_window_fits(game, &mods_open, "mods window (1.0x)")?;
        click_control(game, find_control(&mods_open.controls, "close")?)?;
        let _ = wait_state(game, Duration::from_secs(10), "mods window closed", |s| s.active_modal == "none")?;

        // 2. Open Settings and visit all 8 sidebar pages.
        let before_settings = wait_state(game, Duration::from_secs(10), "main menu before settings", |s| s.corner_items.len() == 3)?;
        click_control(game, find_control(&before_settings.corner_items, "settings")?)?;
        let mut state = wait_state(game, Duration::from_secs(10), "settings window open", |s| s.active_modal == "settings")?;
        assert_window_fits(game, &state, "settings initial (1.0x)")?;

        let mut visited_pages = Vec::new();
        for (idx, expected_page) in PAGES.iter().enumerate() {
            let side_id = format!("side:{idx}");
            let side = find_control(&state.controls, &side_id)?;
            click_control(game, side)?;
            state =
                wait_state(game, Duration::from_secs(10), &format!("settings page {expected_page}"), |s| s.settings_page.as_deref() == Some(*expected_page))?;
            assert_window_fits(game, &state, &format!("settings page {expected_page} (1.0x)"))?;
            visited_pages.push((*expected_page).to_string());
        }

        // 3a. Immediate setting persistence (`save_ironman_before_load` on Sessions page).
        click_control(game, find_control(&state.controls, "side:1")?)?;
        let sessions_page = wait_state(game, Duration::from_secs(10), "sessions page", |s| s.settings_page.as_deref() == Some("sessions"))?;
        let ironman_toggle = find_control(&sessions_page.controls, "save_ironman_before_load")?;
        game.check(ironman_toggle.enabled && ironman_toggle.selected == Some(false), format!("expected save_ironman_before_load off: {ironman_toggle:?}"))?;
        click_control(game, ironman_toggle)?;
        let toggled = wait_state(game, Duration::from_secs(10), "save_ironman_before_load toggled", |s| {
            s.controls.iter().any(|c| c.id == "save_ironman_before_load" && c.selected == Some(true))
        })?;
        click_control(game, find_control(&toggled.controls, "save")?)?;
        let _ = wait_state(game, Duration::from_secs(10), "settings closed after immediate save", |s| s.active_modal == "none")?;
        game.check(
            read_setting(&harmony_settings, "save_ironman_before_load").as_deref() == Some("yes"),
            "save_ironman_before_load=yes was not persisted to eu4-harmony/settings.txt",
        )?;

        // 3b. Next-start setting (`remote_control` on Advanced page) -> `restart_prompt` -> `restart_later`.
        let ready = wait_state(game, Duration::from_secs(10), "main menu before advanced settings", |s| s.corner_items.len() == 3)?;
        click_control(game, find_control(&ready.corner_items, "settings")?)?;
        let open_adv = wait_state(game, Duration::from_secs(10), "settings reopened", |s| s.active_modal == "settings")?;
        click_control(game, find_control(&open_adv.controls, "side:6")?)?;
        let adv_page = wait_state(game, Duration::from_secs(10), "advanced page", |s| s.settings_page.as_deref() == Some("advanced"))?;
        let rc_toggle = find_control(&adv_page.controls, "remote_control")?;
        game.check(rc_toggle.enabled && rc_toggle.selected == Some(false), format!("expected remote_control off: {rc_toggle:?}"))?;
        click_control(game, rc_toggle)?;
        let adv_toggled = wait_state(game, Duration::from_secs(10), "remote_control toggled", |s| {
            s.controls.iter().any(|c| c.id == "remote_control" && c.selected == Some(true))
        })?;
        click_control(game, find_control(&adv_toggled.controls, "save")?)?;
        let restart_prompt = wait_state(game, Duration::from_secs(10), "restart_prompt shown", |s| s.active_modal == "restart_prompt")?;
        assert_window_fits(game, &restart_prompt, "restart_prompt (1.0x)")?;
        click_control(game, find_control(&restart_prompt.controls, "restart_later")?)?;
        let _ = wait_state(game, Duration::from_secs(10), "restart_prompt dismissed", |s| s.active_modal == "none")?;
        game.check(
            read_setting(&harmony_settings, "remote_control").as_deref() == Some("yes"),
            "remote_control=yes was not persisted to eu4-harmony/settings.txt",
        )?;

        // 3c. Game-stored next-start setting (`vsync` on Display page) -> `restart_prompt`
        //     -> `restart_later`, persisting via `CSystemSettings::Save` to both
        //     `settings.txt` and `pdx_settings.txt` while omitting `vsync=` from
        //     `eu4-harmony/settings.txt`.
        let ready = wait_state(game, Duration::from_secs(10), "main menu before display settings", |s| s.corner_items.len() == 3)?;
        click_control(game, find_control(&ready.corner_items, "settings")?)?;
        let open_disp = wait_state(game, Duration::from_secs(10), "settings reopened for vsync", |s| s.active_modal == "settings")?;
        click_control(game, find_control(&open_disp.controls, "side:4")?)?;
        let disp_page = wait_state(game, Duration::from_secs(10), "display page", |s| s.settings_page.as_deref() == Some("display"))?;
        let vsync_toggle = find_control(&disp_page.controls, "vsync")?;
        game.check(vsync_toggle.enabled && vsync_toggle.selected == Some(true), format!("expected vsync hydrated on: {vsync_toggle:?}"))?;
        click_control(game, vsync_toggle)?;
        let disp_toggled =
            wait_state(game, Duration::from_secs(10), "vsync toggled off", |s| s.controls.iter().any(|c| c.id == "vsync" && c.selected == Some(false)))?;
        click_control(game, find_control(&disp_toggled.controls, "save")?)?;
        let vsync_restart = wait_state(game, Duration::from_secs(10), "vsync restart_prompt shown", |s| s.active_modal == "restart_prompt")?;
        click_control(game, find_control(&vsync_restart.controls, "restart_later")?)?;
        let _ = wait_state(game, Duration::from_secs(10), "vsync restart_prompt dismissed", |s| s.active_modal == "none")?;
        let sync_deadline = Instant::now() + Duration::from_secs(5);
        let mut game_vsync_saved = false;
        let mut pdx_vsync_saved = false;
        let mut last_pdx_text = String::new();
        while Instant::now() < sync_deadline {
            game_vsync_saved = fs::read_to_string(&game_settings).unwrap_or_default().contains("vsync=no");
            last_pdx_text = fs::read_to_string(&pdx_settings).unwrap_or_default();
            pdx_vsync_saved = pdx_vsync_value(&last_pdx_text).as_deref() == Some("no");
            if game_vsync_saved && pdx_vsync_saved {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        game.check(game_vsync_saved, "vsync=no was not flushed to game settings.txt via CSystemSettings::Save")?;
        game.check(pdx_vsync_saved, format!("vsync=no was not flushed to pdx_settings.txt via CSystemSettings::Save:\n{last_pdx_text}"))?;
        game.check(read_setting(&harmony_settings, "vsync").is_none(), "game-stored vsync must not be written to eu4-harmony/settings.txt")?;

        // 4. UI language hot-switch preview without restart + discard prompt.
        let ready = wait_state(game, Duration::from_secs(10), "main menu before language switch", |s| s.corner_items.len() == 3)?;
        click_control(game, find_control(&ready.corner_items, "settings")?)?;
        let lang_page = wait_state(game, Duration::from_secs(10), "language_fonts page", |s| {
            s.active_modal == "settings" && s.settings_page.as_deref() == Some("language_fonts")
        })?;
        let initial_lang = lang_page.language.clone();
        let initial_save_label = find_control(&lang_page.controls, "save")?.label.clone();
        click_control(game, find_control(&lang_page.controls, "language")?)?;
        let dropdown_open = wait_state(game, Duration::from_secs(10), "language dropdown open", |s| {
            s.controls.iter().any(|c| c.kind == "dropdown_option" && c.id.starts_with("language:"))
        })?;
        let target_opt = dropdown_open
            .controls
            .iter()
            .find(|c| c.kind == "dropdown_option" && c.id.starts_with("language:") && c.selected != Some(true))
            .ok_or_else(|| Stop::Failed("no alternate language option visible in dropdown".into()))?
            .clone();
        click_control(game, &target_opt)?;
        let switched = wait_state(game, Duration::from_secs(10), "language hot-switched", |s| s.language != initial_lang)?;
        let switched_save_label = find_control(&switched.controls, "save")?.label.clone();
        game.check(
            switched_save_label != initial_save_label,
            format!("save button label did not update on language hot-switch ({initial_lang} -> {}): {initial_save_label:?}", switched.language),
        )?;
        click_control(game, find_control(&switched.controls, "cancel")?)?;
        let discard = wait_state(game, Duration::from_secs(10), "discard_prompt shown", |s| s.active_modal == "discard_prompt")?;
        click_control(game, find_control(&discard.controls, "discard_confirm")?)?;
        let _ = wait_state(game, Duration::from_secs(10), "discarded settings closed", |s| s.active_modal == "none")?;

        // 5. About page update notes (when shipped for this version) and troubleshooting ZIP export.
        let ready = wait_state(game, Duration::from_secs(10), "main menu before about export", |s| s.corner_items.len() == 3)?;
        click_control(game, find_control(&ready.corner_items, "about")?)?;
        let about =
            wait_state(game, Duration::from_secs(10), "about page open", |s| s.active_modal == "settings" && s.settings_page.as_deref() == Some("about"))?;
        if let Some(view_notes) = about.controls.iter().find(|c| c.id == "view_update_notes") {
            click_control(game, view_notes)?;
            let notes_modal = wait_state(game, Duration::from_secs(10), "update_notes modal open", |s| s.active_modal == "update_notes")?;
            assert_window_fits(game, &notes_modal, "update_notes modal (1.0x)")?;
            let auto_toggle = find_control(&notes_modal.controls, "auto_show_update_notes")?;
            let initial_auto = auto_toggle.selected.unwrap_or(true);
            click_control(game, auto_toggle)?;
            let toggled = wait_state(game, Duration::from_secs(10), "auto_show_update_notes toggled", |s| {
                s.controls.iter().any(|c| c.id == "auto_show_update_notes" && c.selected == Some(!initial_auto))
            })?;
            click_control(game, find_control(&toggled.controls, "auto_show_update_notes")?)?;
            let restored = wait_state(game, Duration::from_secs(10), "auto_show_update_notes restored", |s| {
                s.controls.iter().any(|c| c.id == "auto_show_update_notes" && c.selected == Some(initial_auto))
            })?;
            click_control(game, find_control(&restored.controls, "update_notes_close")?)?;
            let _ = wait_state(game, Duration::from_secs(10), "returned to about page after update_notes", |s| {
                s.active_modal == "settings" && s.settings_page.as_deref() == Some("about")
            })?;
        }
        let log_mark = Mark::of(&user);
        let dirty_guard = seed_dirty_troubleshooting_state(&user, &game_settings)?;
        click_control(game, find_control(&about.controls, "troubleshooting")?)?;
        let zip_path = wait_troubleshooting_zip(game, &user, &log_mark, Duration::from_secs(30))?;
        let _cleanup = RemoveOnDrop(zip_path.clone());
        let zip_summary = inspect_troubleshooting_zip(game, &zip_path)?;
        drop(dirty_guard);
        click_control(game, find_control(&about.controls, "cancel")?)?;
        let _ = wait_state(game, Duration::from_secs(10), "about closed", |s| s.active_modal == "none")?;

        // 6. In-game pause menu corner bar and settings page locking.
        let _: Session = game.ask(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        // New games open the country startup_screen dialog; the first Escape
        // closes it, and the next Escape opens the in-game pause menu.
        let mut in_game_bar = None;
        for _ in 0..4 {
            press_key(game, "escape")?;
            std::thread::sleep(Duration::from_millis(500));
            if let Ok(state) = game.try_ask::<UiState>(&FrameworkUiRequest::State {}, Duration::from_secs(15))? {
                if state.corner_context == "in_game_menu" && state.corner_items.len() == 3 {
                    in_game_bar = Some(state);
                    break;
                }
            }
        }
        let in_game_bar = match in_game_bar {
            Some(s) => s,
            None => {
                wait_state(game, Duration::from_secs(10), "in-game pause menu corner bar", |s| s.corner_context == "in_game_menu" && s.corner_items.len() == 3)?
            }
        };
        click_control(game, find_control(&in_game_bar.corner_items, "settings")?)?;
        let mut ig = wait_state(game, Duration::from_secs(10), "in-game settings open", |s| s.active_modal == "settings")?;

        // Main-menu-only pages: LanguageFonts (0), Achievements (3), Advanced (6).
        for (idx, page, expect_disabled) in [
            (0usize, "language_fonts", true),
            (1, "sessions", false),
            (2, "game_speed", false),
            (3, "achievements", true),
            (4, "display", false),
            (5, "sound", false),
            (6, "advanced", true),
        ] {
            click_control(game, find_control(&ig.controls, &format!("side:{idx}"))?)?;
            ig = wait_state(game, Duration::from_secs(10), &format!("in-game page {page}"), |s| s.settings_page.as_deref() == Some(page))?;
            let page_controls: Vec<&Control> = ig
                .controls
                .iter()
                .filter(|c| {
                    !matches!(c.kind.as_str(), "side" | "close" | "corner")
                        && !matches!(c.id.as_str(), "reset_page" | "save" | "cancel" | "open_logs" | "enable_windows_dumps" | "disable_windows_dumps")
                })
                .collect();
            game.check(!page_controls.is_empty(), format!("in-game page {page} had no controls"))?;
            if expect_disabled {
                game.check(
                    page_controls.iter().all(|c| !c.enabled),
                    format!(
                        "in-game main-menu-only page {page} had enabled controls: {:?}",
                        page_controls.iter().filter(|c| c.enabled).map(|c| &c.id).collect::<Vec<_>>()
                    ),
                )?;
            } else {
                game.check(page_controls.iter().any(|c| c.enabled), format!("in-game editable page {page} had no enabled controls"))?;
                if page == "display" {
                    let ig_vsync = find_control(&ig.controls, "vsync")?;
                    game.check(
                        !ig_vsync.enabled && ig_vsync.selected == Some(false),
                        format!("expected in-game vsync locked and keeping pending off state: {ig_vsync:?}"),
                    )?;
                }
            }
        }
        click_control(game, find_control(&ig.controls, "cancel")?)?;
        let _ = wait_state(game, Duration::from_secs(10), "in-game settings closed", |s| s.active_modal == "none")?;
        press_key(game, "escape")?;
        game.return_to_menu()?;

        // 7. HiDPI / scaled layout (`graphics { game_ui_scale = 1.500 }`).
        game.end();
        set_graphics_game_ui_scale(&game_settings, "1.500")?;
        game.restart()?;
        let scaled_main =
            wait_state(game, Duration::from_secs(20), "main menu corner bar (1.5x)", |s| s.corner_context == "main_menu" && s.corner_items.len() == 3)?;
        game.check((scaled_main.scale - 1.5).abs() < 0.05, format!("expected scale ~1.5, got {}", scaled_main.scale))?;
        assert_controls_fit(game, &scaled_main, &scaled_main.corner_items, "main menu corner bar (1.5x)")?;
        click_control(game, find_control(&scaled_main.corner_items, "settings")?)?;
        let mut scaled = wait_state(game, Duration::from_secs(10), "settings at 1.5x", |s| s.active_modal == "settings")?;
        for (idx, page) in [(0usize, "language_fonts"), (4, "display"), (7, "about")] {
            click_control(game, find_control(&scaled.controls, &format!("side:{idx}"))?)?;
            scaled = wait_state(game, Duration::from_secs(10), &format!("settings {page} (1.5x)"), |s| s.settings_page.as_deref() == Some(page))?;
            assert_window_fits(game, &scaled, &format!("settings {page} (1.5x)"))?;
            if page == "display" {
                let reloaded_vsync = find_control(&scaled.controls, "vsync")?;
                game.check(
                    reloaded_vsync.enabled && reloaded_vsync.selected == Some(false),
                    format!("expected vsync off hydrated from saved pdx_settings.txt after restart: {reloaded_vsync:?}"),
                )?;
            }
        }
        let restart_log = fs::read_to_string(user.core_log()).unwrap_or_default();
        game.check(
            restart_log.contains("D3D9 device created with PresentationInterval=0x80000000 (vsync off)"),
            "expected restarted process to create D3D9 device with PresentationInterval=0x80000000 from saved pdx_settings.txt",
        )?;
        click_control(game, find_control(&scaled.controls, "cancel")?)?;
        let _ = wait_state(game, Duration::from_secs(10), "settings closed (1.5x)", |s| s.active_modal == "none")?;

        // 8. Compact windowed viewport (`1280x720` windowed @ `game_ui_scale = 1.0`,
        // EU4's minimum supported logical resolution): visit all 8 settings pages
        // verifying viewport clamping and zero clamp panics, then leave the main
        // menu while Settings is open and confirm the modal auto-closes.
        game.end();
        // Remove EU4's generated `pdx_settings.txt` so its cached
        // `display_mode="borderless_fullscreen"` does not override windowed
        // `settings.txt` on restart (`0x1573c10`).
        let _ = fs::remove_file(user.path().join("pdx_settings.txt"));
        set_graphics_window_and_scale(&game_settings, 1280, 720, "1.000")?;
        game.restart()?;
        let compact_main = wait_state(game, Duration::from_secs(20), "main menu corner bar (compact 1280x720)", |s| {
            s.corner_context == "main_menu" && s.corner_items.len() == 3
        })?;
        assert_controls_fit(game, &compact_main, &compact_main.corner_items, "main menu corner bar (compact)")?;
        let compact_logical_w = compact_main.width / compact_main.scale.max(0.1);
        let compact_logical_h = compact_main.height / compact_main.scale.max(0.1);
        game.check(
            compact_logical_w <= 1285.0 && compact_logical_h <= 725.0,
            format!(
                "expected compact logical viewport <= 1280x720 GUI units, got {:.1}x{:.1} ({}x{} @ {}x)",
                compact_logical_w, compact_logical_h, compact_main.width, compact_main.height, compact_main.scale
            ),
        )?;
        click_control(game, find_control(&compact_main.corner_items, "settings")?)?;
        let mut compact = wait_state(game, Duration::from_secs(10), "settings at compact 1280x720", |s| s.active_modal == "settings")?;
        for (idx, page) in PAGES.iter().enumerate() {
            click_control(game, find_control(&compact.controls, &format!("side:{idx}"))?)?;
            compact = wait_state(game, Duration::from_secs(10), &format!("settings {page} (compact)"), |s| s.settings_page.as_deref() == Some(*page))?;
            assert_window_fits(game, &compact, &format!("settings {page} (compact)"))?;
            assert_controls_fit(game, &compact, &compact.controls, &format!("settings {page} controls (compact)"))?;
            for required in ["close", "save", "cancel"] {
                let c = find_control(&compact.controls, required)?;
                game.check(c.in_viewport, format!("settings {page} (compact): required control {required:?} clipped outside viewport"))?;
            }
        }
        // Leave main menu while Settings modal is still open; it must close automatically.
        let _: Session = game.ask(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let _ = wait_state(game, Duration::from_secs(10), "main-menu modal auto-closed on game start", |s| s.active_modal == "none")?;
        game.return_to_menu()?;

        *record = json!({
            "brand": brand.label,
            "visited_pages": visited_pages,
            "language_switch": { "from": initial_lang, "to": switched.language },
            "troubleshooting_zip": zip_summary,
            "in_game_locking_verified": true,
            "scaled_ui_scale": scaled_main.scale,
            "compact_viewport": {
                "width": compact_main.width,
                "height": compact_main.height,
                "scale": compact_main.scale,
                "logical_width": (compact_logical_w * 10.0).round() / 10.0,
                "logical_height": (compact_logical_h * 10.0).round() / 10.0,
                "modal_closed_on_leave": true,
            },
        });
        Ok(())
    }

    fn report(&self, record: &Value) -> Vec<String> {
        vec![
            "### Framework UI".into(),
            String::new(),
            format!("Brand badge: {}. Visited settings pages: {}.", text(&record["brand"]), text(&record["visited_pages"])),
            format!(
                "Hot language preview switch: {} -> {}. In-game locking verified: {}. HiDPI scale verified: {}x.",
                text(&record["language_switch"]["from"]),
                text(&record["language_switch"]["to"]),
                text(&record["in_game_locking_verified"]),
                text(&record["scaled_ui_scale"]),
            ),
            format!(
                "Troubleshooting ZIP: {} entries, {} bytes, no saves: {}, profile redacted: {}.",
                text(&record["troubleshooting_zip"]["entries"]),
                text(&record["troubleshooting_zip"]["bytes"]),
                text(&record["troubleshooting_zip"]["no_saves"]),
                text(&record["troubleshooting_zip"]["redacted"]),
            ),
        ]
    }
}

pub(super) struct RemoveOnDrop(pub(super) PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Sets windowed `size={ x=<w> y=<h> }`, `fullScreen=no`, `borderless=no`, and
/// `game_ui_scale=<scale>` inside EU4's `graphics={ ... }` block.
fn set_graphics_window_and_scale(path: &Path, width: u32, height: u32, scale: &str) -> Played<()> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let updated = with_graphics_window_and_scale(&text, width, height, scale);
    fs::write(path, updated).map_err(|e| Stop::Failed(format!("write {}: {e}", path.display())))
}

fn with_graphics_window_and_scale(text: &str, width: u32, height: u32, scale: &str) -> String {
    let base = with_graphics_game_ui_scale(text, scale);
    let min_w = (width / 2).max(320);
    let min_h = (height / 2).max(240);
    let mut out = Vec::new();
    let mut in_graphics = false;
    let mut in_size = false;
    let mut in_min_gui = false;
    let mut depth = 0usize;
    for line in base.lines() {
        let trimmed = line.trim();
        if !in_graphics && trimmed.starts_with("graphics={") {
            in_graphics = true;
            depth = 1;
            out.push(line.to_string());
            continue;
        }
        if in_graphics {
            let opens = trimmed.chars().filter(|&c| c == '{').count();
            let closes = trimmed.chars().filter(|&c| c == '}').count();
            if depth == 1 && trimmed.starts_with("size={") {
                in_size = true;
                depth = depth + opens - closes;
                out.push(line.to_string());
                continue;
            }
            if depth == 1 && trimmed.starts_with("min_gui={") {
                in_min_gui = true;
                depth = depth + opens - closes;
                out.push(line.to_string());
                continue;
            }
            if in_size {
                if trimmed.starts_with("x=") {
                    out.push(format!("\t\tx={width}"));
                    continue;
                }
                if trimmed.starts_with("y=") {
                    out.push(format!("\t\ty={height}"));
                    continue;
                }
                if closes > 0 {
                    in_size = false;
                }
            } else if in_min_gui {
                if trimmed.starts_with("x=") {
                    out.push(format!("\t\tx={min_w}"));
                    continue;
                }
                if trimmed.starts_with("y=") {
                    out.push(format!("\t\ty={min_h}"));
                    continue;
                }
                if closes > 0 {
                    in_min_gui = false;
                }
            } else if depth == 1 && trimmed.starts_with("borderless=") {
                out.push("\tborderless=no".to_string());
                continue;
            } else if depth == 1 && trimmed.starts_with("fullScreen=") {
                out.push("\tfullScreen=no".to_string());
                continue;
            }
            let next_depth = depth + opens;
            if next_depth <= closes {
                in_graphics = false;
                in_size = false;
                in_min_gui = false;
                depth = 0;
            } else {
                depth = next_depth - closes;
            }
            out.push(line.to_string());
            continue;
        }
        out.push(line.to_string());
    }
    let mut joined = out.join("\n");
    joined.push('\n');
    joined
}

/// Sets `game_ui_scale=<value>` inside EU4's `graphics={ ... }` block in
/// `settings.txt` (token `0x3e3`; legacy `gui_scale` is ignored by EU4 1.37.5).
fn set_graphics_game_ui_scale(path: &Path, value: &str) -> Played<()> {
    super::game::set_graphics_setting(path, "game_ui_scale", value)
}

fn with_graphics_game_ui_scale(text: &str, value: &str) -> String {
    super::game::with_graphics_setting(text, "game_ui_scale", value)
}

/// Extracts the `value=...` inside `"vsync"={ ... }` in Clausewitz-format
/// `pdx_settings.txt`.
fn pdx_vsync_value(text: &str) -> Option<String> {
    let mut in_vsync = false;
    let mut depth = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if !in_vsync {
            if trimmed.starts_with("\"vsync\"={") || trimmed.starts_with("vsync={") {
                in_vsync = true;
                depth = 1;
            }
            continue;
        }
        if depth == 1 {
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim().trim_matches('"') == "value" {
                    return Some(v.trim().trim_matches('"').to_string());
                }
            }
        }
        let opens = trimmed.chars().filter(|&c| c == '{').count();
        let closes = trimmed.chars().filter(|&c| c == '}').count();
        let next_depth = depth + opens;
        if next_depth <= closes {
            in_vsync = false;
            depth = 0;
        } else {
            depth = next_depth - closes;
        }
    }
    None
}

pub(super) fn wait_state(game: &mut Game, timeout: Duration, what: &str, pred: impl Fn(&UiState) -> bool) -> Played<UiState> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(state) = game.try_ask::<UiState>(&FrameworkUiRequest::State {}, Duration::from_secs(15))? {
            if pred(&state) {
                return Ok(state);
            }
            if Instant::now() >= deadline {
                return Err(Stop::Failed(format!(
                    "framework UI did not reach {what:?} within {} s (corner={}, modal={}, page={:?}, lang={})",
                    timeout.as_secs(),
                    state.corner_context,
                    state.active_modal,
                    state.settings_page,
                    state.language
                )));
            }
        } else if Instant::now() >= deadline {
            return Err(Stop::Failed(format!("framework UI not ready while waiting for {what:?}")));
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}

pub(super) fn find_control<'a>(controls: &'a [Control], id: &str) -> Played<&'a Control> {
    controls
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| Stop::Failed(format!("control {id:?} not found; available: {:?}", controls.iter().map(|c| &c.id).collect::<Vec<_>>())))
}

pub(super) fn click_control(game: &mut Game, control: &Control) -> Played<()> {
    let x = (control.rect.x + control.rect.w * 0.5).round().max(0.0) as u32;
    let y = (control.rect.y + control.rect.h * 0.5).round().max(0.0) as u32;
    let () = game.ask(&InputRequest::Click { x, y, button: Some(Button::Left), count: None, modifiers: None, scale: None })?;
    std::thread::sleep(Duration::from_millis(120));
    Ok(())
}

fn press_key(game: &mut Game, name: &str) -> Played<()> {
    let keys = Keys::parse(name).map_err(Stop::Failed)?;
    game.ask(&InputRequest::Key { keys, repeat: None })
}

fn assert_window_fits(game: &Game, state: &UiState, what: &str) -> Played<()> {
    let w = state.window.ok_or_else(|| Stop::Failed(format!("{what}: no active window bounds reported")))?;
    let ok = w.x >= -1.0 && w.y >= -1.0 && w.x + w.w <= state.width + 1.0 && w.y + w.h <= state.height + 1.0 && w.w > 40.0 && w.h > 40.0;
    game.check(ok, format!("{what}: window rect {w:?} exceeds viewport {}x{}", state.width, state.height))
}

fn assert_controls_fit(game: &Game, state: &UiState, controls: &[Control], what: &str) -> Played<()> {
    for c in controls {
        let r = c.rect;
        let horiz_ok = r.x >= -1.0 && r.x + r.w <= state.width + 1.0;
        let vert_ok = !c.in_viewport || (r.y >= -1.0 && r.y + r.h <= state.height + 1.0);
        game.check(
            horiz_ok && vert_ok,
            format!("{what}: control {:?} (in_viewport={}) rect {r:?} exceeds viewport {}x{}", c.id, c.in_viewport, state.width, state.height),
        )?;
    }
    Ok(())
}

pub(super) fn wait_troubleshooting_zip(game: &mut Game, user: &eu4_harmony_folders::UserFolder, mark: &Mark, timeout: Duration) -> Played<PathBuf> {
    let deadline = Instant::now() + timeout;
    loop {
        let msgs = mark.messages(&user.core_log(), eu4_harmony_logging::CORE);
        if let Some(err) = msgs.iter().find(|m| m.contains("troubleshooting files not saved:")) {
            return Err(Stop::Failed(format!("troubleshooting export failed: {err}")));
        }
        if let Some(saved) = msgs.iter().find_map(|m| parse_saved_zip_path(m)) {
            if saved.is_file() {
                return Ok(saved);
            }
        }
        if Instant::now() >= deadline {
            return Err(Stop::Failed("troubleshooting ZIP was not written within 30 s".into()));
        }
        let _: UiState = game.ask(&FrameworkUiRequest::State {})?;
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn parse_saved_zip_path(line: &str) -> Option<PathBuf> {
    let rest = line.split_once("troubleshooting files saved to ")?.1;
    let path = rest.rsplit_once(" (")?.0.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Restores pre-existing `settings.txt` and `logs/error.log` and cleans up
/// temporary dirty crash fixtures seeded for troubleshooting redaction and
/// allowlist verification.
struct DirtyFixtureGuard {
    game_settings: PathBuf,
    original_settings: String,
    error_log: PathBuf,
    original_error_log: Option<String>,
    dirty_crash_dir: PathBuf,
}

impl Drop for DirtyFixtureGuard {
    fn drop(&mut self) {
        let _ = fs::write(&self.game_settings, &self.original_settings);
        match &self.original_error_log {
            Some(orig) => {
                let _ = fs::write(&self.error_log, orig);
            }
            None => {
                let _ = fs::remove_file(&self.error_log);
            }
        }
        let _ = fs::remove_dir_all(&self.dirty_crash_dir);
    }
}

const DIRTY_PLAYER: &str = "QaSecretPlayer";
const DIRTY_HOST: &str = "203.0.113.42";
const DIRTY_CRASH_PLAYER: &str = "QaCrashPlayer";
const DIRTY_CJK_MOD_PATH: &str = "mod/中文汉化_路径测试.mod";
const PRESERVED_SCRIPT_TOKEN_LINE: &str = "[script.cpp:1]: Script Object Token: \"qa_token_ok\"";
const ESCAPED_SECRET_SUFFIX: &str = "\\\\secret_dir\\\\file.txt";

/// Seeds realistic dirty player files (credentials in `settings.txt`, multibyte
/// CJK mod path, `Script Object Token` + escaped `\\` path in `error.log`, and
/// a crash folder containing `settings.txt` + large `screenshot.bmp`) before
/// triggering About -> troubleshooting ZIP export.
fn seed_dirty_troubleshooting_state(user: &eu4_harmony_folders::UserFolder, game_settings: &Path) -> Played<DirtyFixtureGuard> {
    let original_settings = fs::read_to_string(game_settings).unwrap_or_default();
    let error_log = user.path().join("logs").join("error.log");
    let original_error_log = fs::read_to_string(&error_log).ok();
    let dirty_crash_dir = user.path().join("crashes").join("eu4_qa_dirty");

    // Construct the guard BEFORE mutating any file so an error mid-seed still
    // restores `settings.txt` / `error.log` and removes `crashes/eu4_qa_dirty`.
    let guard = DirtyFixtureGuard {
        game_settings: game_settings.to_path_buf(),
        original_settings: original_settings.clone(),
        error_log: error_log.clone(),
        original_error_log: original_error_log.clone(),
        dirty_crash_dir: dirty_crash_dir.clone(),
    };

    let mut dirty_settings = original_settings;
    if !dirty_settings.ends_with('\n') {
        dirty_settings.push('\n');
    }
    dirty_settings.push_str(&format!("lastplayer=\"{DIRTY_PLAYER}\"\nlasthost=\"{DIRTY_HOST}\"\nlast_mods={{\n\t\"{DIRTY_CJK_MOD_PATH}\"\n}}\n"));
    fs::write(game_settings, &dirty_settings).map_err(|e| Stop::Failed(format!("seed dirty {}: {e}", game_settings.display())))?;

    let mut err_text = original_error_log.unwrap_or_default();
    if !err_text.is_empty() && !err_text.ends_with('\n') {
        err_text.push('\n');
    }
    err_text.push_str(PRESERVED_SCRIPT_TOKEN_LINE);
    err_text.push('\n');
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let escaped = profile.replace('\\', "\\\\");
        err_text.push_str(&format!("[path.cpp:1]: escaped debug path {escaped}{ESCAPED_SECRET_SUFFIX}\n"));
    }
    let _ = fs::create_dir_all(user.path().join("logs"));
    fs::write(&error_log, err_text).map_err(|e| Stop::Failed(format!("seed dirty {}: {e}", error_log.display())))?;

    let _ = fs::remove_dir_all(&dirty_crash_dir);
    fs::create_dir_all(&dirty_crash_dir).map_err(|e| Stop::Failed(format!("create {}: {e}", dirty_crash_dir.display())))?;
    fs::write(dirty_crash_dir.join("settings.txt"), format!("language=\"l_english\"\nlastplayer=\"{DIRTY_CRASH_PLAYER}\"\nlasthost=\"{DIRTY_HOST}\"\n"))
        .map_err(|e| Stop::Failed(e.to_string()))?;
    fs::write(dirty_crash_dir.join("exception.txt"), "Application: EUIV\nException: 0xc0000005\n").map_err(|e| Stop::Failed(e.to_string()))?;
    // 4 MiB uncompressed screenshot.bmp must be excluded by the crash-folder allowlist.
    fs::write(dirty_crash_dir.join("screenshot.bmp"), vec![0x42u8; 4 * 1024 * 1024]).map_err(|e| Stop::Failed(e.to_string()))?;

    Ok(guard)
}

fn inspect_troubleshooting_zip(game: &Game, path: &Path) -> Played<Value> {
    let bytes = fs::read(path).map_err(|e| Stop::Failed(format!("read troubleshooting zip {}: {e}", path.display())))?;
    let entries = read_zip_entries(&bytes).map_err(|e| Stop::Failed(format!("parse troubleshooting zip {}: {e}", path.display())))?;
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    let has_about = names.contains(&"about.txt");
    let has_log = names.iter().any(|n| n.ends_with("core.log") || n.ends_with("report.txt"));
    let has_top_settings = names.contains(&"settings/settings.txt");
    let has_crash_settings = names.contains(&"crashes/eu4_qa_dirty/settings.txt");
    let no_saves = !names.iter().any(|n| Path::new(n).extension().is_some_and(|e| e.eq_ignore_ascii_case("eu4")));
    let no_bmp = !names.iter().any(|n| n.to_ascii_lowercase().ends_with("screenshot.bmp"));
    game.check(has_about && has_log && has_top_settings, format!("troubleshooting zip missing expected entries: {names:?}"))?;
    game.check(has_crash_settings, format!("troubleshooting zip missing seeded crash settings.txt: {names:?}"))?;
    game.check(no_saves, format!("troubleshooting zip must not contain .eu4 saves: {names:?}"))?;
    game.check(no_bmp, format!("troubleshooting zip must exclude raw screenshot.bmp: {names:?}"))?;

    let profile = std::env::var("USERPROFILE").ok().filter(|p| p.len() > 6);
    let mut leaked = Vec::new();
    let mut secret_leaks = Vec::new();
    let mut preserved_script_token = false;
    let mut escaped_path_redacted = profile.is_none();
    let mut top_settings_verified = false;
    let mut crash_settings_verified = false;
    let mut core_log_prose_verified = false;
    let mut over_redacted_prose = Vec::new();
    for (name, data) in &entries {
        if Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("txt") || e.eq_ignore_ascii_case("log") || e.eq_ignore_ascii_case("json")) {
            let text = String::from_utf8_lossy(data);
            let lower = text.to_ascii_lowercase();
            if let Some(profile) = profile.as_deref() {
                let lower_profile = profile.to_ascii_lowercase();
                let slash_profile = lower_profile.replace('\\', "/");
                let dbl_profile = lower_profile.replace('\\', "\\\\");
                if lower.contains(&lower_profile) || lower.contains(&slash_profile) || lower.contains(&dbl_profile) {
                    leaked.push(name.clone());
                }
            }
            for secret in [DIRTY_PLAYER, DIRTY_HOST, DIRTY_CRASH_PLAYER] {
                if text.contains(secret) {
                    secret_leaks.push(format!("{name}:{secret}"));
                }
            }
            if name == "settings/settings.txt" {
                top_settings_verified =
                    text.contains("lastplayer=\"[redacted]\"") && text.contains("lasthost=\"[redacted]\"") && text.contains(DIRTY_CJK_MOD_PATH);
            }
            if name == "crashes/eu4_qa_dirty/settings.txt" {
                crash_settings_verified = text.contains("lastplayer=\"[redacted]\"") && text.contains("lasthost=\"[redacted]\"");
            }
            if name.ends_with("error.log") {
                if text.contains(PRESERVED_SCRIPT_TOKEN_LINE) {
                    preserved_script_token = true;
                }
                if text.contains("<USER>") && text.contains(ESCAPED_SECRET_SUFFIX) {
                    escaped_path_redacted = true;
                }
            }
            if name.ends_with("core.log") {
                if text.contains("tokens with legacy escapes") {
                    core_log_prose_verified = true;
                }
                if text.contains("tokens [redacted]") {
                    over_redacted_prose.push(name.clone());
                }
            }
        }
    }
    game.check(leaked.is_empty(), format!("troubleshooting zip leaked unredacted USERPROFILE in {leaked:?}"))?;
    game.check(secret_leaks.is_empty(), format!("troubleshooting zip leaked sensitive settings fields: {secret_leaks:?}"))?;
    game.check(
        top_settings_verified,
        "troubleshooting zip settings/settings.txt did not preserve multibyte mod path and redacted lastplayer/lasthost placeholders",
    )?;
    game.check(crash_settings_verified, "troubleshooting zip crashes/eu4_qa_dirty/settings.txt missing redacted lastplayer/lasthost placeholders")?;
    game.check(preserved_script_token, "troubleshooting zip over-redacted EU4 `Script Object Token` line in error.log")?;
    game.check(escaped_path_redacted, "troubleshooting zip error.log missing redacted `<USER>\\\\secret_dir\\\\file.txt` line")?;
    game.check(core_log_prose_verified, "troubleshooting zip core.log missing expected `tokens with legacy escapes` line")?;
    game.check(over_redacted_prose.is_empty(), format!("troubleshooting zip over-redacted normal prose in {over_redacted_prose:?}"))?;
    Ok(json!({
        "entries": entries.len(),
        "bytes": bytes.len(),
        "no_saves": no_saves,
        "no_bmp": no_bmp,
        "redacted": leaked.is_empty() && secret_leaks.is_empty() && top_settings_verified && crash_settings_verified && escaped_path_redacted,
        "preserved_script_token": preserved_script_token,
    }))
}

/// Minimal ZIP central-directory reader supporting stored (0), deflate (8),
/// and ZIP64 extra fields (written by `core/base/src/zip/stream.rs`) via `miniz_oxide`.
pub(super) fn read_zip_entries(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let eocd = bytes.windows(4).rposition(|w| w == b"PK\x05\x06").ok_or_else(|| "missing ZIP end-of-central-directory signature".to_string())?;
    if eocd + 22 > bytes.len() {
        return Err("truncated EOCD record".into());
    }
    let mut count = u64::from(u16::from_le_bytes(bytes[eocd + 10..eocd + 12].try_into().unwrap()));
    let mut cd_offset = u64::from(u32::from_le_bytes(bytes[eocd + 16..eocd + 20].try_into().unwrap()));
    if count == u64::from(u16::MAX) || cd_offset == u64::from(u32::MAX) {
        let loc = eocd.checked_sub(20).ok_or("missing ZIP64 locator")?;
        if &bytes[loc..loc + 4] != b"PK\x06\x07" {
            return Err("bad ZIP64 locator".into());
        }
        let rec = u64::from_le_bytes(bytes[loc + 8..loc + 16].try_into().unwrap()) as usize;
        if rec + 56 > bytes.len() || &bytes[rec..rec + 4] != b"PK\x06\x06" {
            return Err("bad ZIP64 end record".into());
        }
        count = u64::from_le_bytes(bytes[rec + 32..rec + 40].try_into().unwrap());
        cd_offset = u64::from_le_bytes(bytes[rec + 48..rec + 56].try_into().unwrap());
    }
    let mut pos = cd_offset as usize;
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        if pos + 46 > bytes.len() || &bytes[pos..pos + 4] != b"PK\x01\x02" {
            return Err("invalid central directory header".into());
        }
        let method = u16::from_le_bytes(bytes[pos + 10..pos + 12].try_into().unwrap());
        let mut comp_size = u64::from(u32::from_le_bytes(bytes[pos + 20..pos + 24].try_into().unwrap()));
        let mut uncomp_size = u64::from(u32::from_le_bytes(bytes[pos + 24..pos + 28].try_into().unwrap()));
        let name_len = u16::from_le_bytes(bytes[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(bytes[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(bytes[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let mut local_offset = u64::from(u32::from_le_bytes(bytes[pos + 42..pos + 46].try_into().unwrap()));
        let name_end = pos + 46 + name_len;
        let extra_end = name_end + extra_len;
        if extra_end + comment_len > bytes.len() {
            return Err("truncated central directory entry".into());
        }
        let name = String::from_utf8_lossy(&bytes[pos + 46..name_end]).into_owned();
        let extra = &bytes[name_end..extra_end];
        if [comp_size, uncomp_size, local_offset].contains(&u64::from(u32::MAX)) {
            let mut f = 0usize;
            while f + 4 <= extra.len() {
                let id = u16::from_le_bytes(extra[f..f + 2].try_into().unwrap());
                let len = u16::from_le_bytes(extra[f + 2..f + 4].try_into().unwrap()) as usize;
                let Some(val) = extra.get(f + 4..f + 4 + len) else { break };
                if id == 1 {
                    let mut cur = 0usize;
                    for slot in [&mut uncomp_size, &mut comp_size, &mut local_offset] {
                        if *slot == u64::from(u32::MAX) && cur + 8 <= val.len() {
                            *slot = u64::from_le_bytes(val[cur..cur + 8].try_into().unwrap());
                            cur += 8;
                        }
                    }
                    break;
                }
                f += 4 + len;
            }
        }
        pos = extra_end + comment_len;

        let local = local_offset as usize;
        if local + 30 > bytes.len() || &bytes[local..local + 4] != b"PK\x03\x04" {
            return Err(format!("invalid local file header for {name}"));
        }
        let l_name_len = u16::from_le_bytes(bytes[local + 26..local + 28].try_into().unwrap()) as usize;
        let l_extra_len = u16::from_le_bytes(bytes[local + 28..local + 30].try_into().unwrap()) as usize;
        let data_start = local + 30 + l_name_len + l_extra_len;
        let data_end = data_start.checked_add(comp_size as usize).filter(|&e| e <= bytes.len()).ok_or_else(|| format!("truncated entry {name}"))?;
        let raw = &bytes[data_start..data_end];
        let content = match method {
            0 => raw.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec(raw).map_err(|e| format!("inflate {name}: {e:?}"))?,
            other => return Err(format!("unsupported ZIP method {other} for {name}")),
        };
        out.push((name, content));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_troubleshooting_saved_path() {
        let line = r"troubleshooting files saved to C:\Users\Test\Desktop\eu4-harmony-2026-12-03.zip (12345 bytes)";
        assert_eq!(parse_saved_zip_path(line), Some(PathBuf::from(r"C:\Users\Test\Desktop\eu4-harmony-2026-12-03.zip")));
        assert_eq!(parse_saved_zip_path("unrelated"), None);
    }

    #[test]
    fn updates_game_ui_scale_inside_graphics_block() {
        let input = "language=\"l_english\"\ngraphics={\n\tsize={\n\t\tx=1920\n\t\ty=1080\n\t}\n\tmin_gui={\n\t\tx=1280\n\t\ty=720\n\t}\n\tborderless=yes\n}\n";
        let added = with_graphics_game_ui_scale(input, "1.500");
        assert!(added.contains("\tborderless=yes\n\tgame_ui_scale=1.500\n}\n"));
        let replaced = with_graphics_game_ui_scale(&added, "1.000");
        assert!(replaced.contains("\tgame_ui_scale=1.000\n"));
        assert!(!replaced.contains("1.500"));

        let narrow = with_graphics_window_and_scale(&added, 1280, 720, "2.000");
        assert!(narrow.contains("\tsize={\n\t\tx=1280\n\t\ty=720\n\t}\n"));
        assert!(narrow.contains("\tmin_gui={\n\t\tx=640\n\t\ty=360\n\t}\n"));
        assert!(narrow.contains("\tborderless=no\n"));
        assert!(narrow.contains("\tgame_ui_scale=2.000\n"));
    }
}
