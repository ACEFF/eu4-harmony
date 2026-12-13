//! `sessions`: every way into and out of a session, round after round, on
//! the player build.
//!
//! Covers:
//! 1. Cold-start 1444 vs post-1800 in-process-return 1444 `WorldSnapshot`
//!    state hygiene diff (deterministic core strict equal + RNG layer hygiene);
//! 2. Multi-format save-load round-trip `WorldSnapshot` fidelity across
//!    default compressed autosaves (`compress_autosave=yes`), uncompressed
//!    plain-text autosaves (`compress_autosave=no`), non-ASCII saves
//!    (`test-中文-1444`) and ironman saves (`test-ironman-1444`);
//! 3. Session setting toggles and UI load path: `menu_load` listing and loading
//!    ironman saves, `save_ironman_before_load = no` (undo) vs `yes`
//!    (save before load), and `return_without_restart = no` (process PID swap);
//! 4. Repeated rounds of loads, in-game loads, new games, observe mode,
//!    ironman, running-time transitions, player shield + visual liveness checks,
//!    and memory / growth bounds.
use super::{
    game::{read_setting, set_setting},
    logs::Mark,
    perf::Process,
    snapshot::{self, DEFAULT_COUNTRIES, DEFAULT_PROVINCES},
    text, visual, Build, Game, Parameter, Parameters, Played, Scenario, Stop,
};
use eu4_harmony_remote::{
    camera::{Camera, CameraRequest},
    input::{Button, InputRequest, Keys},
    menu::{Menu, MenuRequest, Save},
    questions::{Question, QuestionRequest},
    session::{Session, SessionRequest},
    time::TimeRequest,
    CountryTag, ProvinceId,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub struct Sessions;

/// The days each game in a round runs.
const DAYS: u32 = 10;

impl Scenario for Sessions {
    fn name(&self) -> &'static str {
        "sessions"
    }

    fn about(&self) -> &'static str {
        "session transitions, state-hygiene and multi-format save-load WorldSnapshot fidelity, return/ironman settings, visual liveness and memory bounds"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Player
    }

    fn minutes(&self) -> u32 {
        9
    }

    fn expected_log_patterns(&self) -> &'static [&'static str] {
        // Step 2b intentionally attempts to load nonexistent and corrupt saves
        // during ironman play to verify clean refusal and disk rollback safety.
        &["loading qa-nonexistent-save in the session's place failed:", "loading qa-corrupt in the session's place failed:"]
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[
            Parameter { name: "rounds", default: "3", about: "rounds of every way in and out" },
            Parameter { name: "country", default: "FRA", about: "the country of each round's new game, and the one put in view in observe mode" },
            Parameter { name: "first_save", default: "test-regular-1444", about: "the save each round loads first" },
            Parameter { name: "second_save", default: "test-中文-1444", about: "the save each round loads from the first one's game" },
            Parameter { name: "ironman_save", default: "test-ironman-1444", about: "an ironman save, loaded each round" },
            Parameter { name: "late_save", default: "observer-1800.7.1", about: "late save played before in-process return state-hygiene check" },
            Parameter { name: "memory_mb", default: "6000", about: "the game's private bytes, in MB, it must stay under" },
            Parameter {
                name: "max_growth_mb",
                default: "150",
                about: "maximum average private bytes growth per round after round 1, in MB (checked with 3+ rounds)",
            },
        ]
    }

    fn saves(&self, parameters: &Parameters) -> Vec<String> {
        ["first_save", "second_save", "ironman_save", "late_save"].iter().map(|p| parameters.text(p)).collect()
    }

    fn play(&self, game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()> {
        let rounds = parameters.number("rounds")?;
        let memory_mb = parameters.number("memory_mb")? as u64;
        let max_growth_mb = parameters.number("max_growth_mb")? as f64;
        let country = parameters.text("country");
        let tag = CountryTag::parse(&country).ok_or_else(|| Stop::Failed(format!("no country tag {country:?}")))?;
        let [first, second, ironman, late] = ["first_save", "second_save", "ironman_save", "late_save"].map(|p| crate::saves::save_name(&parameters.text(p)));
        let user = game.user()?;
        let game_settings = user.path().join("settings.txt");
        let harmony_settings = user.harmony().join("settings.txt");

        // Phase 1: default player settings (compress_autosave = yes,
        // save_ironman_before_load = no, return_without_restart = yes).
        game.end();
        set_setting(&game_settings, "compress_autosave", "yes")?;
        set_setting(&harmony_settings, "return_without_restart", "yes")?;
        set_setting(&harmony_settings, "save_ironman_before_load", "no")?;
        game.restart()?;

        let there: Vec<Save> = game.ask(&MenuRequest::Saves {})?;
        for save in [&first, &second, &ironman, &late] {
            game.check(there.iter().any(|s| &s.name == save), format!("no save {save} on this computer"))?;
        }
        *record = json!({ "rounds": [], "snapshots": {} });
        let mut steps = Steps { last: 0, process: game.ask::<Menu>(&MenuRequest::State {})?.process, record: Vec::new() };

        // 1a. Cold 1444 start vs post-1800 in-process return 1444 state hygiene.
        steps.new_game(game, Some(tag))?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let cold_1444 = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        steps.back(game, "return after cold 1444 baseline")?;

        steps.load(game, &late)?;
        game.run(5)?;
        steps.back(game, "in-process return after 1800 late game")?;

        steps.new_game(game, Some(tag))?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let shield = visual::verify_player_shield(game, &user)?;
        record["shield_check"] = json!({
            "width": shield.width,
            "height": shield.height,
            "mean_luma": (shield.mean_luma * 10.0).round() / 10.0,
            "non_black_ratio": (shield.non_black_ratio * 1000.0).round() / 1000.0,
        });
        let warm_1444 = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        let hygiene_diffs = snapshot::diff_unseeded_new_game(&cold_1444.deterministic, &warm_1444.deterministic);
        let rng_hygiene = snapshot::check_rng_layer_hygiene(&warm_1444.rng_dependent);
        record["snapshots"]["cold_vs_post_1800_return_diffs"] = json!(hygiene_diffs);
        record["snapshots"]["post_1800_return_rng_hygiene"] = json!(rng_hygiene);
        game.check(hygiene_diffs.is_empty(), format!("post-1800 in-process return leaked deterministic state into 1444 start: {hygiene_diffs:?}"))?;
        if let (Some(a), Some(b)) = (
            cold_1444.deterministic.countries.get(&country).and_then(|c| c.treasury_milli),
            warm_1444.deterministic.countries.get(&country).and_then(|c| c.treasury_milli),
        ) {
            game.check((a - b).abs() <= 5_000, format!("post-1800 return starting treasury diverged excessively: {a} vs {b} milli"))?;
        }
        game.check(rng_hygiene.is_empty(), format!("post-1800 in-process return left invalid RNG state: {rng_hygiene:?}"))?;

        // 1b. Compressed autosave (player default) round-trip fidelity (in-game + menu load).
        game.run(DAYS)?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let before_zip = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        let loaded_zip = steps.timed("compressed autosave and in-game load", |_| game.autosave_and_load())?;
        steps.session(game, &loaded_zip, Some(tag), false, "compressed autosave in-game load")?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let after_zip_ingame = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        let zip_ingame_diffs = snapshot::diff_save_load(&before_zip, &after_zip_ingame);
        record["snapshots"]["compressed_ingame_diffs"] = json!(zip_ingame_diffs);
        game.check(zip_ingame_diffs.is_empty(), format!("compressed autosave in-game load altered world state: {zip_ingame_diffs:?}"))?;

        steps.back(game, "return before compressed menu reload")?;
        steps.load(game, "autosave")?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let after_zip_menu = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        let zip_menu_diffs = snapshot::diff_full(&after_zip_ingame, &after_zip_menu);
        record["snapshots"]["compressed_menu_diffs"] = json!(zip_menu_diffs);
        game.check(zip_menu_diffs.is_empty(), format!("compressed autosave menu load differed from in-game load: {zip_menu_diffs:?}"))?;
        steps.back(game, "return after compressed menu reload")?;

        // 1c. Ironman in-game Load Game window (`menu_load`, `0x1172e30` ->
        // `0x1175f90` -> `0x11756b0` -> `0x1176020`) must list and load ironman
        // saves, and `save_ironman_before_load = no` must undo advanced days.
        steps.load(game, &ironman)?;
        let ironman_initial = game.session()?;
        let ironman_start = ironman_initial.date;
        let ironman_player = ironman_initial.player;
        let ui_mark = Mark::of(&user);
        let ui_scale = read_setting(&game_settings, "game_ui_scale")
            .or_else(|| read_setting(&game_settings, "gui_scale"))
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|&s| s > 0.25 && s <= 4.0)
            .unwrap_or(1.0);
        let ui_loaded: Session = steps.timed("ironman menu_load UI reload", |_| {
            let frame = visual::capture(game, Some(25))?;
            let cx = frame.frame_width as f64 / 2.0;
            let cy = frame.frame_height as f64 / 2.0;
            let max_x = frame.frame_width.saturating_sub(1) as f64;
            let max_y = frame.frame_height.saturating_sub(1) as f64;
            let pt = |dx: f64, dy: f64| -> (u32, u32) {
                ((cx + dx * ui_scale).round().clamp(0.0, max_x) as u32, (cy + dy * ui_scale).round().clamp(0.0, max_y) as u32)
            };
            // Vanilla `CENTER` layout in `menubar.gui` (`menu` at (-224, -262),
            // `menu_panel` (+46, +24), `menu_load_button` (+86, +80) -> center
            // (0, -144)) and `ingameloadmenu.gui` (`menu_load` at (-224, -262),
            // `games` listbox (+61, +141) with 320x41 `ingamesavegameentry` ->
            // top row center (-43, -101), `load` button (+292, +402) -> center
            // (+138, +154)). The synthetic claim has no subfolders under
            // `save games/`, so the just-loaded ironman save (whose setup save
            // gave it the newest mtime) sorts first.
            let (load_btn_x, load_btn_y) = pt(0.0, -144.0);
            let (top_entry_x, top_entry_y) = pt(-43.0, -101.0);
            let (confirm_load_x, confirm_load_y) = pt(138.0, 154.0);
            let () = game.ask(&InputRequest::Key { keys: Keys::parse("escape").expect("escape key"), repeat: None })?;
            std::thread::sleep(Duration::from_millis(500));
            let () = game.ask(&InputRequest::Click { x: load_btn_x, y: load_btn_y, button: Some(Button::Left), count: None, modifiers: None, scale: None })?;
            std::thread::sleep(Duration::from_millis(800));
            let () =
                game.ask(&InputRequest::Click { x: top_entry_x, y: top_entry_y, button: Some(Button::Left), count: None, modifiers: None, scale: None })?;
            std::thread::sleep(Duration::from_millis(400));
            let () =
                game.ask(&InputRequest::Click { x: confirm_load_x, y: confirm_load_y, button: Some(Button::Left), count: None, modifiers: None, scale: None })?;
            std::thread::sleep(Duration::from_millis(500));
            let () = game.ask(&InputRequest::Key { keys: Keys::parse("return").expect("return key"), repeat: None })?;
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if let Ok(s) = game.session() {
                    if s.number > ironman_initial.number {
                        return Ok(s);
                    }
                }
                if Instant::now() >= deadline {
                    return Err(Stop::Failed("timed out waiting for in-game UI load of ironman save from menu_load".into()));
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        })?;
        steps.session(game, &ui_loaded, ironman_player, ironman_initial.observing, "ironman menu_load UI reload")?;
        let ui_log = ui_mark.since(&user.core_log());
        let loaded_ironman_setup_save =
            ui_log.iter().any(|l| l.contains("leave: the save the game makes as it sets the loaded ironman session up, now that the load let its file go"));
        record["ironman_menu_load_ui"] = json!({
            "player": ui_loaded.player.map(|p| p.to_string()),
            "date": ui_loaded.date.to_string(),
            "setup_save_logged": loaded_ironman_setup_save,
        });
        game.check(
            ui_loaded.date == ironman_start,
            format!("menu_load UI loaded {} instead of ironman date {} (ironman save hidden from list?)", ui_loaded.date, ironman_start),
        )?;
        game.check(
            loaded_ironman_setup_save,
            "menu_load UI load did not run the deferred ironman setup save (loaded a non-ironman save instead of the ironman save?)",
        )?;

        game.run(15)?;
        let ironman_advanced = game.session()?.date;
        game.check(ironman_advanced.0 > ironman_start.0, "ironman did not advance")?;
        let undo_loaded: Session = steps.timed("ironman reload (save_before_load=no)", |_| game.ask(&MenuRequest::Load { save: ironman.clone() }))?;
        steps.last = undo_loaded.number;
        record["ironman_undo"] = json!({
            "initial": ironman_start.to_string(),
            "advanced": ironman_advanced.to_string(),
            "reloaded": undo_loaded.date.to_string(),
        });
        game.check(
            undo_loaded.date == ironman_start,
            format!("save_ironman_before_load=no reloaded {} instead of initial {}", undo_loaded.date, ironman_start),
        )?;
        steps.back(game, "return after ironman undo check")?;

        // Phase 2: uncompressed autosaves (exercises buffered plain-text save-input)
        // + save_ironman_before_load = yes + repeated memory/stability rounds.
        game.end();
        set_setting(&game_settings, "compress_autosave", "no")?;
        set_setting(&harmony_settings, "save_ironman_before_load", "yes")?;
        game.restart()?;
        steps = Steps { last: 0, process: game.ask::<Menu>(&MenuRequest::State {})?.process, record: steps.record };

        // 2a. save_ironman_before_load = yes preserves advanced date and snapshot.
        // Run 20 days from 1444.11.11 to land on 1444.12.1 right after the monthly
        // tick (`0x75d690` -> `0x2f6480` -> `CalculateModifier` `0x327dc0`). Stopping
        // mid-month right after the 1444.11.25 random event pulse can catch vanilla
        // EU4's stale modifier cache (e.g. event 738's `add_prestige = -10` calls
        // `CCountry::AddPrestige` `0x333650` without recalculating modifiers or
        // setting the daily dirty flag at `country+0x2882`, whereas reloading the
        // save immediately runs `CalculateModifier`).
        steps.load(game, &ironman)?;
        let ironman_yes_start = game.session()?.date;
        game.run(20)?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let ironman_yes_mid = game.session()?.date;
        let before_im_save = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        let saved_loaded: Session = steps.timed("ironman reload (save_before_load=yes)", |_| game.ask(&MenuRequest::Load { save: ironman.clone() }))?;
        steps.last = saved_loaded.number;
        let () = game.ask(&TimeRequest::Pause {})?;
        let after_im_save = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        let im_diffs = snapshot::diff_save_load(&before_im_save, &after_im_save);
        record["ironman_save_before_load"] = json!({
            "initial": ironman_yes_start.to_string(),
            "advanced": ironman_yes_mid.to_string(),
            "reloaded": saved_loaded.date.to_string(),
            "diffs": im_diffs,
        });
        game.check(
            saved_loaded.date == ironman_yes_mid,
            format!("save_ironman_before_load=yes reloaded {} instead of advanced {}", saved_loaded.date, ironman_yes_mid),
        )?;
        game.check(im_diffs.is_empty(), format!("ironman save_before_load=yes altered world state: {im_diffs:?}"))?;

        // 2b. Failed ironman in-game loads (missing save and corrupt save) must
        // refuse cleanly, keep the live session intact, and leave the existing
        // ironman save file on disk bit-for-bit untouched (regression guard for #283).
        // Advance 3 days first so live game state strictly differs from the
        // on-disk ironman file and any premature save-before-validate would alter it.
        let before_failed_date = game.run(3)?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let ironman_file = user.save_games().join(format!("{ironman}.eu4"));
        let ironman_bytes_before = std::fs::read(&ironman_file).map_err(|e| Stop::Failed(format!("read {}: {e}", ironman_file.display())))?;
        let corrupt_file = user.save_games().join("qa-corrupt.eu4");
        let _cleanup_corrupt = super::framework_ui::RemoveOnDrop(corrupt_file.clone());
        std::fs::write(&corrupt_file, b"EU4bin\x00\xffCORRUPT_TRUNCATED_SAVE").map_err(|e| Stop::Failed(format!("write {}: {e}", corrupt_file.display())))?;
        let missing_res = game.try_ask::<Session>(&MenuRequest::Load { save: "qa-nonexistent-save".into() }, Duration::from_secs(60))?;
        let corrupt_res = game.try_ask::<Session>(&MenuRequest::Load { save: "qa-corrupt".into() }, Duration::from_secs(60))?;
        drop(_cleanup_corrupt);
        game.check(missing_res.is_err(), format!("loading nonexistent save unexpectedly succeeded: {missing_res:?}"))?;
        game.check(corrupt_res.is_err(), format!("loading corrupt save unexpectedly succeeded: {corrupt_res:?}"))?;
        let survived = game.session()?;
        game.check(
            survived.number == saved_loaded.number && survived.date == before_failed_date,
            format!("failed ironman load disrupted live session: before={before_failed_date:?}, after={survived:?}"),
        )?;
        let ironman_bytes_after = std::fs::read(&ironman_file).map_err(|e| Stop::Failed(format!("read {}: {e}", ironman_file.display())))?;
        game.check(
            ironman_bytes_after == ironman_bytes_before,
            format!(
                "failed ironman in-game load mutated {} on disk ({} -> {} bytes)",
                ironman_file.display(),
                ironman_bytes_before.len(),
                ironman_bytes_after.len()
            ),
        )?;
        let after_rollback_run = game.run(3)?;
        game.check(after_rollback_run.0 > survived.date.0, "ironman session could not advance after failed load rollback")?;
        record["ironman_failed_load_rollback"] = json!({
            "missing_refused": missing_res.is_err(),
            "corrupt_refused": corrupt_res.is_err(),
            "disk_bytes_unchanged": true,
            "advanced_after_rollback": after_rollback_run.to_string(),
        });
        steps.back(game, "return after ironman save_before_load=yes and rollback checks")?;

        let mut privates = Vec::new();
        for round in 1..=rounds {
            let began = Instant::now();
            steps.load(game, &first)?;
            game.run(DAYS)?;
            steps.load(game, &second)?;
            if round == 1 {
                let () = game.ask(&TimeRequest::Pause {})?;
                let non_ascii_1 = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
                steps.back(game, "return before non-ASCII reload diff")?;
                steps.load(game, &second)?;
                let () = game.ask(&TimeRequest::Pause {})?;
                let non_ascii_2 = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
                let non_ascii_diffs = snapshot::diff_full(&non_ascii_1, &non_ascii_2);
                record["snapshots"]["non_ascii_reload_diffs"] = json!(non_ascii_diffs);
                game.check(non_ascii_diffs.is_empty(), format!("non-ASCII save reload altered world state: {non_ascii_diffs:?}"))?;
            }
            game.run(DAYS)?;
            steps.back(game, "a return after an in-game load")?;

            steps.new_game(game, Some(tag))?;
            if round == 1 {
                // Visual liveness check after returning to menu and starting new game.
                let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(ProvinceId(183)), x: None, y: None, glide: Some(false) })?;
                std::thread::sleep(Duration::from_millis(200));
                let frame_a = visual::capture(game, Some(25))?;
                frame_a.assert_not_blank(game, "round 1 new game frame")?;
                let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(ProvinceId(151)), x: None, y: None, glide: Some(false) })?;
                std::thread::sleep(Duration::from_millis(200));
                let frame_b = visual::capture(game, Some(25))?;
                visual::assert_frames_changed(game, &frame_a, &frame_b, 0.05, "round 1 camera move after return")?;
            }
            game.run(DAYS)?;
            let () = game.ask(&TimeRequest::Pause {})?;
            let at = game.session()?;
            let before_text = if round == 1 { Some(snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?) } else { None };
            let loaded = steps.timed("the autosave and its load", |_| game.autosave_and_load())?;
            steps.session(game, &loaded, Some(tag), false, "the autosave's load")?;
            game.check(loaded.date == at.date, format!("the autosave loaded on {}, written on {}", loaded.date, at.date))?;
            if let Some(before_text) = before_text {
                let () = game.ask(&TimeRequest::Pause {})?;
                let after_text = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
                let text_diffs = snapshot::diff_save_load(&before_text, &after_text);
                record["snapshots"]["uncompressed_ingame_diffs"] = json!(text_diffs);
                game.check(text_diffs.is_empty(), format!("uncompressed autosave in-game load altered world state: {text_diffs:?}"))?;
            }
            game.run(DAYS)?;
            steps.back(game, "a return after the autosave's load")?;

            steps.new_game(game, None)?;
            game.run(DAYS)?;
            let viewed: Session = steps.timed("session.view", |_| game.ask(&SessionRequest::View { country: tag }))?;
            game.check(viewed.player == Some(tag) && viewed.observing, format!("session.view {country} answered {viewed:?}"))?;
            let left: Session = steps.timed("session.leave_view", |_| game.ask(&SessionRequest::LeaveView {}))?;
            game.check(left.player.is_none() && left.observing, format!("session.leave_view answered {left:?}"))?;
            game.run(DAYS)?;
            steps.back(game, "a return from observe mode")?;

            steps.load(game, &ironman)?;
            game.run(DAYS)?;
            steps.load(game, &first)?;
            steps.back(game, "a return after an in-game load in ironman")?;

            // Each way out again, asked while time runs.
            steps.new_game(game, Some(tag))?;
            steps.running(game)?;
            steps.load(game, &first)?;
            steps.running(game)?;
            steps.new_game(game, Some(tag))?;
            steps.running(game)?;
            steps.back(game, "a return asked while time ran")?;

            std::thread::sleep(Duration::from_secs(2));
            let sample = Process::find(game)?.sample()?;
            privates.push(sample.private);
            let seconds = began.elapsed().as_secs_f64();
            println!("round {round}: {seconds:.0} s, private {} MB", sample.private);
            record["rounds"]
                .as_array_mut()
                .expect("rounds")
                .push(json!({ "round": round, "seconds": seconds.round(), "ws": sample.ws, "priv": sample.private }));
            record["steps"] = json!(steps.record);
            game.check(sample.private < memory_mb, format!("the game's private bytes are {} MB after round {round}, over {memory_mb} MB", sample.private))?;
        }
        if let Some(growth) = average_growth_mb(&privates) {
            record["private_growth_mb_per_round"] = json!((growth * 10.0).round() / 10.0);
            game.check(
                growth <= max_growth_mb,
                format!("private bytes grew by {growth:.1} MB/round after round 1 (rounds: {privates:?}), over {max_growth_mb:.0} MB/round"),
            )?;
        }

        // Phase 3: return_without_restart = no must restart the process (new process ID).
        game.end();
        set_setting(&harmony_settings, "return_without_restart", "no")?;
        game.restart()?;
        let pid_before = game.ask::<Menu>(&MenuRequest::State {})?.process;
        let _: Session = game.ask(&MenuRequest::Start { country: Some(tag) })?;
        game.return_to_menu()?;
        let pid_after = game.ask::<Menu>(&MenuRequest::State {})?.process;
        record["restart_return"] = json!({ "before": pid_before, "after": pid_after, "changed": pid_after != pid_before });
        game.check(pid_after != pid_before, format!("return_without_restart=no kept the same process ({pid_before} -> {pid_after}) instead of restarting"))?;

        Ok(())
    }

    fn report(&self, record: &Value) -> Vec<String> {
        let mut md =
            vec!["### The rounds".to_string(), String::new(), "| Round | Seconds | Working set MB | Private MB |".into(), "| --- | --- | --- | --- |".into()];
        for r in record["rounds"].as_array().into_iter().flatten() {
            md.push(format!("| {} | {} | {} | {} |", text(&r["round"]), text(&r["seconds"]), text(&r["ws"]), text(&r["priv"])));
        }
        if !record["private_growth_mb_per_round"].is_null() {
            md.extend([String::new(), format!("Average private bytes growth after round 1: {} MB/round.", text(&record["private_growth_mb_per_round"]))]);
        }
        let mut steps: Vec<&Value> = record["steps"].as_array().into_iter().flatten().collect();
        steps.sort_by(|a, b| b["seconds"].as_f64().unwrap_or(0.0).total_cmp(&a["seconds"].as_f64().unwrap_or(0.0)));
        md.extend([String::new(), "### The steps that took longest".into(), String::new(), "| Step | Seconds |".into(), "| --- | --- |".into()]);
        for s in steps.iter().take(10) {
            md.push(format!("| {} | {} |", text(&s["step"]), text(&s["seconds"])));
        }
        if record["shield_check"].is_object() {
            md.extend([
                String::new(),
                format!(
                    "Post-return player shield check ({}x{}): mean luma {}, non-black ratio {}.",
                    text(&record["shield_check"]["width"]),
                    text(&record["shield_check"]["height"]),
                    text(&record["shield_check"]["mean_luma"]),
                    text(&record["shield_check"]["non_black_ratio"]),
                ),
            ]);
        }
        if record["restart_return"].is_object() {
            md.extend([
                String::new(),
                format!(
                    "return_without_restart=no process restart: {} -> {} (changed={}).",
                    text(&record["restart_return"]["before"]),
                    text(&record["restart_return"]["after"]),
                    text(&record["restart_return"]["changed"]),
                ),
            ]);
        }
        md
    }
}

/// The steps of the rounds: the last session's number, the process every
/// return must stay in, and how long each step took.
struct Steps {
    last: u64,
    process: u64,
    record: Vec<Value>,
}

impl Steps {
    fn timed<T>(&mut self, step: &str, f: impl FnOnce(&mut Self) -> Played<T>) -> Played<T> {
        let began = Instant::now();
        let done = f(self)?;
        self.record.push(json!({ "step": step, "seconds": (began.elapsed().as_secs_f64() * 10.0).round() / 10.0 }));
        Ok(done)
    }

    /// Loads `save`, from the main menu or in the game, and checks the
    /// session it began against the save's header.
    fn load(&mut self, game: &mut Game, save: &str) -> Played<()> {
        let saves: Vec<Save> = game.ask(&MenuRequest::Saves {})?;
        let header = saves.into_iter().find(|s| s.name == save).ok_or_else(|| Stop::Failed(format!("the save {save} is gone")))?;
        let session: Session = self.timed(&format!("menu.load {save}"), |_| game.ask(&MenuRequest::Load { save: save.into() }))?;
        let what = format!("the load of {save}");
        let expected_player = if session.observing && header.player.is_none() { session.player } else { header.player };
        self.session(game, &session, expected_player, session.observing, &what)?;
        if let Some(date) = header.date {
            game.check(session.date == date, format!("{what} began on {}, the save's date {date}", session.date))?;
        }
        Ok(())
    }

    /// Starts a new game as `country`, or in observe mode with none.
    fn new_game(&mut self, game: &mut Game, country: Option<CountryTag>) -> Played<()> {
        let step = match country {
            Some(tag) => format!("menu.start {tag}"),
            None => "menu.start in observe mode".into(),
        };
        let session: Session = self.timed(&step, |_| game.ask(&MenuRequest::Start { country }))?;
        self.session(game, &session, country, country.is_none(), &step)
    }

    /// Checks a new session: a new number, the country and whether it
    /// observes as asked.
    fn session(&mut self, game: &Game, session: &Session, player: Option<CountryTag>, observing: bool, what: &str) -> Played<()> {
        game.check(session.number > self.last, format!("{what} answered session {}, after session {}", session.number, self.last))?;
        game.check(session.player == player && session.observing == observing, format!("{what} answered {session:?}, not {player:?} observing {observing}"))?;
        self.last = session.number;
        Ok(())
    }

    /// Lets time run at speed 5 for a few seconds, and leaves it running.
    fn running(&mut self, game: &mut Game) -> Played<()> {
        let questions: Vec<Question> = game.ask(&QuestionRequest::List {})?;
        for q in questions {
            if let Some(first) = q.options.first() {
                let () = game.ask(&QuestionRequest::Answer { question: q.id, option: first.option })?;
            }
        }
        let () = game.ask(&TimeRequest::SetSpeed { speed: 5 })?;
        let () = game.ask(&TimeRequest::Resume {})?;
        std::thread::sleep(std::time::Duration::from_secs(3));
        Ok(())
    }

    /// Returns to the main menu, which must come in this process.
    fn back(&mut self, game: &mut Game, what: &str) -> Played<()> {
        self.timed(what, |_| game.return_to_menu())?;
        let menu: Menu = game.ask(&MenuRequest::State {})?;
        game.check(menu.process == self.process, format!("{what} started the game again (process {} then {})", self.process, menu.process))
    }
}

/// Average private bytes growth per round from round 2 onward (round 1 loads
/// permanent caches and is excluded from the baseline).
fn average_growth_mb(privates: &[u64]) -> Option<f64> {
    if privates.len() < 3 {
        return None;
    }
    let baseline = privates[1] as f64;
    let last = *privates.last()? as f64;
    Some((last - baseline) / (privates.len() - 2) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn average_growth_ignores_round_one_warmup() {
        assert_eq!(average_growth_mb(&[]), None);
        assert_eq!(average_growth_mb(&[2000, 2500]), None);
        assert_eq!(average_growth_mb(&[2000, 2500, 2600]), Some(100.0));
        assert_eq!(average_growth_mb(&[2000, 2500, 2400]), Some(-100.0));
        assert_eq!(average_growth_mb(&[2000, 2500, 2600, 2900]), Some(200.0));
    }
}
