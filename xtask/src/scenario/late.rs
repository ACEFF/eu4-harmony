//! Late-game stability and speed-up equivalence checks:
//! - `long-1800`: plays `observer-1800.7.1` in observe mode to the vanilla/ironman
//!   end date (`1821.1.2`), reloads its autosave mid-run, verifies memory stays
//!   under a bound, and advances across the `1821.1.2` -> `1821.1.3` game-over
//!   boundary confirming that resuming is refused;
//! - `checked`: runs early (1444) and late (`observer-1800.7.1`) observe phases
//!   on the developer build with `[test-switches] checked = ["all"]`, requiring
//!   every checkable speed-up to check at least one answer with no unexpected
//!   differences from the game.
//!
//! Each records, for each stretch, how many game days a minute it ran and
//! the game's working set and private bytes after it.
use super::{
    game::days_between,
    logs::Mark,
    perf::Process,
    snapshot::{self, DEFAULT_COUNTRIES, DEFAULT_PROVINCES},
    text, visual, Build, Game, Parameter, Parameters, Played, Scenario, Stop,
};
use eu4_harmony_remote::{
    camera::{Camera, CameraRequest},
    diplomacy::{AnswerKind, CallAllies, DiplomacyRequest, Outcome as DiplomacyOutcome},
    menu::MenuRequest,
    questions::{Question, QuestionRequest},
    session::Session,
    time::{Stop as AdvanceStop, TimeRequest},
    Code, CountryTag, Date, Error, ProvinceId,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

pub struct Long {
    /// The speed-ups checked against the game: `checked`; or late-to-end run: `long-1800`.
    pub checked: bool,
}

pub const LONG_1800: Long = Long { checked: false };
pub const CHECKED: Long = Long { checked: true };

/// Unmodded / ironman EU4 `END_DATE` (`defines.lua`, `docs/game/day/time.md`).
const END_DATE: (i32, u32, u32) = (1821, 1, 2);

fn end_date() -> Date {
    Date::from_ymd(END_DATE.0, END_DATE.1, END_DATE.2).expect("EU4 end date")
}

/// After which of a stretch's years, numbered from 1, the autosave is
/// written and loaded: every `save_every`, and once in a stretch too short
/// for that, after its middle year; never after its last.
fn loads_after(year: u32, years: u32, save_every: u32) -> bool {
    year < years && (year.is_multiple_of(save_every) || (years <= save_every && year == years.div_ceil(2)))
}

/// Checkable speed-ups that must check at least one answer during `checked`:
/// `music` is triggered by restarting once `music.txt` has been written, and
/// `localisation`/`trigger-profile` are exercised via `qa-complex`.
const REQUIRED_CHECKED: &[&str] = &[
    "music",
    "lookups",
    "listed-folders",
    "script-parameters",
    "localisation",
    "trigger-profile",
    "if-else-chain",
    "font-parse",
    "loc-lookup",
    "parallel-saves",
    "army-checks",
    "support-checks",
    "settlement-growth",
    "threat-queries",
    "modifier-sums",
    "regiment-upkeep",
    "daily-strength",
    "country-knowledge",
    "trade-range",
    "country-distances",
    "flag-atlas",
    "token-lookup",
    "neighbor-paths",
    "fast-lexer",
    "naval-supply",
    "save-parse",
    "discovery-spread",
    "opinion-cache",
    "mercenary-checks",
    "country-modifier-reset",
    "trade-node-presence",
    "nationalism-timeout",
    "relation-monthly-fast",
    "army-upkeep-cache",
    "core-loss-history",
    "trade-dirty",
    "map-name-cache",
    "triggered-modifiers",
    "alert-refresh",
];

/// `dlc-verify` is omitted because direct `CreateProcessW` test-game launches
/// (outside the Steam/Paradox launcher) set `[dlc_manager + 0xe0] = 1` in
/// vanilla `0x877517` -> `0x15058c0`, causing `0x150b8d0` to return before
/// calling `0x150ae80` even when `dlc_signature` is absent.
#[cfg(test)]
/// `save-list-sort` is also omitted because remote `menu.load` does not open
/// the Saved Games UI tab.
const OMITTED_CHECKED: &[&str] = &["dlc-verify", "save-list-sort"];

/// Fixed opening RNG seed used by `checked` (without setting EU4's `-seed`
/// single-threaded AI flag) so vanilla vs Harmony paused snapshots match
/// strictly across both deterministic and RNG-dependent fields.
const CHECKED_RNG_SEED: u32 = 1444;

/// Late-game great powers and sample provinces used for `long-1800` AI world
/// liveness assertions.
const LATE_LIVENESS_COUNTRIES: [&str; 7] = ["TUR", "FRA", "GBR", "RUS", "HAB", "SPA", "MNG"];
const LATE_LIVENESS_PROVINCES: [u32; 10] = [151, 183, 236, 295, 134, 217, 1816, 50, 118, 121];

/// Countries and provinces sampled for `war-declare-batch` A/B equivalence
/// inside `checked`: attacker leader (`HAB`), defender leader (`VEN`),
/// attacker allies (`HUN`, `PAL`), defender allies (`PAP`, `SAV`, `GEN`,
/// `KNI`, `MLO`), defender vassal (`NAX`), attacker vassal (`BOH`), and an
/// uninvolved neighbor (`TUR`).
const WAR_EQUIV_COUNTRIES: [&str; 12] = ["HAB", "VEN", "HUN", "PAL", "PAP", "SAV", "GEN", "KNI", "MLO", "NAX", "BOH", "TUR"];
const WAR_EQUIV_PROVINCES: [u32; 6] = [134, 112, 118, 101, 104, 151];

/// Parses `<name>: <checked> answer(s) checked, <differed> differing from the game's`.
fn parse_check_line(line: &str) -> Option<(String, u64, u64)> {
    let (name, rest) = line.split_once(':')?;
    let rest = rest.trim();
    let checked = rest.split_whitespace().next()?.parse().ok()?;
    let after_comma = rest.split_once(',')?.1.trim();
    let differed = after_comma.split_whitespace().next()?.parse().ok()?;
    Some((name.trim().to_string(), checked, differed))
}

/// The days a year is let run.
const YEAR: u32 = 365;

impl Scenario for Long {
    fn name(&self) -> &'static str {
        if self.checked {
            "checked"
        } else {
            "long-1800"
        }
    }

    fn about(&self) -> &'static str {
        if self.checked {
            "early (1444) and late (1800) observe runs with every checkable speed-up verified against the game, none differing"
        } else {
            "late game in observe mode from 1800 to the game end date (1821.1.2) and game-over boundary, with autosave reloads and memory bound"
        }
    }

    fn build(&self, _: &Parameters) -> Build {
        if self.checked {
            Build::Dev
        } else {
            Build::Player
        }
    }

    fn options(&self, _: &Parameters) -> Option<String> {
        Some(if self.checked { format!("[test-switches]\nchecked = [\"all\"]\nfixed-rng-seed = {CHECKED_RNG_SEED}\n") } else { String::new() })
    }

    fn mods(&self, _: &Parameters) -> Vec<PathBuf> {
        if self.checked {
            vec![crate::repo().join("xtask/src/scenario/mods/qa-complex")]
        } else {
            Vec::new()
        }
    }

    fn minutes(&self) -> u32 {
        if self.checked {
            10
        } else {
            15
        }
    }

    fn saves(&self, parameters: &Parameters) -> Vec<String> {
        if self.checked {
            let save = parameters.text("late_save");
            let late_years = parameters.text("late_years");
            if !save.is_empty() && late_years != "0" {
                vec![save]
            } else {
                Vec::new()
            }
        } else {
            vec![parameters.text("save")]
        }
    }

    fn parameters(&self) -> &'static [Parameter] {
        const LONG_1800_PARAMS: [Parameter; 3] = [
            Parameter { name: "save", default: "observer-1800.7.1", about: "the late save to play to the game's end date (1821.1.2)" },
            Parameter { name: "save_every", default: "10", about: "the years between two autosaves loaded in the game; at least one is" },
            Parameter { name: "memory_mb", default: "6000", about: "the game's private bytes, in MB, it must stay under" },
        ];
        const CHECKED_PARAMS: [Parameter; 6] = [
            Parameter { name: "years", default: "2", about: "early-game years to run from 1444.11.11" },
            Parameter { name: "late_save", default: "observer-1800.7.1", about: "late-game save to check after the early phase (empty to skip)" },
            Parameter { name: "late_years", default: "5", about: "late-game years to run on late_save" },
            Parameter { name: "save_every", default: "1", about: "years between autosaves loaded in the game" },
            Parameter { name: "memory_mb", default: "6000", about: "the game's private bytes, in MB, it must stay under" },
            Parameter {
                name: "may_differ",
                default: "",
                about: "speed-ups explicitly allowed to differ during debugging (empty by default under ADR speed-ups-preserve-game-answers), by commas: counted, not failed",
            },
        ];
        if self.checked {
            &CHECKED_PARAMS
        } else {
            &LONG_1800_PARAMS
        }
    }

    fn play(&self, game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()> {
        if self.checked {
            play_checked(game, parameters, record)
        } else {
            play_long_1800(game, parameters, record)
        }
    }

    fn report(&self, record: &Value) -> Vec<String> {
        let years: Vec<&Value> = record["years"].as_array().into_iter().flatten().collect();
        let shown: Vec<&Value> = if years.len() <= 12 {
            years.clone()
        } else {
            years.iter().enumerate().filter(|(i, _)| i % 5 == 4 || *i + 1 == years.len()).map(|(_, y)| *y).collect()
        };
        let mut md = stretches_table(&format!("### Stretches from {}", text(&record["began"])), shown.into_iter());
        if let Some(slowest) = years.iter().min_by(|a, b| a["days_a_minute"].as_f64().unwrap_or(0.0).total_cmp(&b["days_a_minute"].as_f64().unwrap_or(0.0))) {
            md.extend([
                String::new(),
                format!("The slowest: {}, to {}, at {} days a minute.", text(&slowest["what"]), text(&slowest["date"]), text(&slowest["days_a_minute"])),
            ]);
        }
        let loads: Vec<String> =
            record["loads"].as_array().into_iter().flatten().map(|l| format!("{} ({} s)", text(&l["date"]), text(&l["seconds"]))).collect();
        if !loads.is_empty() {
            md.extend([String::new(), format!("The autosaves loaded in the game: {}.", loads.join(", "))]);
        }
        if record["end_date_boundary"].is_object() {
            md.extend([
                String::new(),
                format!(
                    "End-date boundary: reached {}, resume refused after game over: {}.",
                    text(&record["end_date_boundary"]["reached"]),
                    text(&record["end_date_boundary"]["resume_refused"])
                ),
            ]);
        }
        if let Some(checks) = record["checks"].as_array() {
            md.extend([String::new(), "### The speed-ups checked against the game".into(), String::new()]);
            md.extend(checks.iter().map(|c| format!("- {}", text(c))));
            let war_eq = &record["vanilla_equivalence"]["war_declare_batch"];
            if war_eq.is_object() {
                md.push(format!(
                    "- war-declare-batch A/B ({} attackers vs {} defenders): vanilla {} ms, Harmony {} ms, {} day0 diff(s), day5 wars match: {}",
                    text(&war_eq["attackers"]),
                    text(&war_eq["defenders"]),
                    text(&war_eq["vanilla_ms"]),
                    text(&war_eq["harmony_ms"]),
                    war_eq["day0_diffs"].as_array().map_or(0, Vec::len),
                    text(&war_eq["day5_wars_match"]),
                ));
            }
            let may: Vec<String> = record["may_differ"].as_array().into_iter().flatten().map(text).collect();
            if !may.is_empty() {
                md.extend([String::new(), format!("Differences counted, not failed, of {}, whose differences have their reasons.", may.join(", "))]);
            }
            for d in record["differences"].as_array().into_iter().flatten() {
                md.push(format!("- differed: `{}`", text(d)));
            }
        }
        md
    }
}

fn play_long_1800(game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()> {
    let save = crate::saves::save_name(&parameters.text("save"));
    let save_every = parameters.number("save_every")?.max(1);
    let memory_mb = parameters.number("memory_mb")? as u64;
    let end = end_date();

    game.ask::<Session>(&MenuRequest::Load { save })?;
    let session = game.observe_with_no_country()?;
    game.check(session.observing && session.player.is_none(), format!("the game began in observe mode with no country in view, answered {session:?}"))?;

    // Start-of-run AI world liveness + visual liveness baseline.
    let liveness_start = snapshot::capture_liveness(game, &LATE_LIVENESS_COUNTRIES, &LATE_LIVENESS_PROVINCES)?;
    let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(ProvinceId(151)), x: None, y: None, glide: Some(false) })?;
    std::thread::sleep(Duration::from_millis(200));
    let start_frame = visual::capture(game, Some(25))?;
    start_frame.assert_not_blank(game, "long-1800 start frame")?;

    let lengths = stretches(days_between(session.date, end));
    let mid_idx = lengths.len() / 2;
    *record = json!({ "began": session.date.to_string(), "years": [], "loads": [], "liveness": [liveness_start] });
    run_phase_with_mid(game, "year", &lengths, save_every, memory_mb, Some(mid_idx), record)?;

    // End-of-run AI world liveness + visual liveness check.
    let liveness_end = snapshot::capture_liveness(game, &LATE_LIVENESS_COUNTRIES, &LATE_LIVENESS_PROVINCES)?;
    record["liveness"].as_array_mut().expect("liveness").push(json!(liveness_end));
    let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(ProvinceId(183)), x: None, y: None, glide: Some(false) })?;
    std::thread::sleep(Duration::from_millis(200));
    let end_frame = visual::capture(game, Some(25))?;
    end_frame.assert_not_blank(game, "long-1800 end frame")?;
    visual::assert_frames_changed(game, &start_frame, &end_frame, 0.03, "long-1800 start vs end visual liveness")?;

    let samples = record["liveness"].as_array().cloned().unwrap_or_default();
    let any_wars = samples.iter().any(|s| s["sample_wars"].as_u64().unwrap_or(0) > 0);
    game.check(
        liveness_end.land_provinces_owned >= 2000 && liveness_end.distinct_owners >= 50,
        format!("long-1800 world collapsed: {} owned land provinces across {} owners", liveness_end.land_provinces_owned, liveness_end.distinct_owners),
    )?;
    game.check(
        liveness_end.sample_tech_sum >= liveness_start.sample_tech_sum && liveness_end.sample_tech_sum > 0,
        format!("long-1800 tech regressed: {} -> {}", liveness_start.sample_tech_sum, liveness_end.sample_tech_sum),
    )?;
    game.check(liveness_end.sample_total_manpower > 0, format!("long-1800 sample total manpower collapsed to {}", liveness_end.sample_total_manpower))?;
    let evolved = liveness_end.owner_fingerprint != liveness_start.owner_fingerprint
        || liveness_end.sample_tech_sum > liveness_start.sample_tech_sum
        || liveness_end.sample_total_manpower != liveness_start.sample_total_manpower
        || any_wars;
    game.check(evolved, "long-1800 AI world showed no observable evolution over 20 years")?;

    // Advance one day past END_DATE (1821.1.2 -> 1821.1.3) to verify EU4's
    // end-of-game boundary and confirm resuming is refused once the game is over.
    let reached = advance_past_end_date(game, end)?;
    game.check(reached.0 > end.0, format!("expected to cross end date {end}, stopped at {reached}"))?;
    let resume = game.try_ask::<()>(&TimeRequest::Resume {}, Duration::from_secs(30))?;
    let refused = matches!(resume, Err(Error { code: Code::Rejected, .. }));
    record["end_date_boundary"] = json!({ "reached": reached.to_string(), "resume_refused": refused });
    game.check(refused, format!("expected time.resume to be refused after game over on {reached}, got {resume:?}"))?;

    game.return_to_menu()
}

struct WarDeclareEquivalence {
    outcome: DiplomacyOutcome,
    called: Vec<String>,
    attackers: usize,
    defenders: usize,
    elapsed_ms: f64,
    day0: snapshot::WorldSnapshot,
    day5_wars: Vec<(String, Vec<String>, Vec<String>)>,
}

/// Starts a fresh 1444 campaign as Austria (`HAB`), advances date to 1445.1.1,
/// fires `qa_complex.11` (creating a subject swarm with attacker allies `HUN`
/// and `PAL`, and defender allies `PAP`, `SAV`, `GEN`, `KNI`, `MLO` for `VEN`),
/// declares war on `VEN` with `cb_core` and `call_allies = all`, and captures
/// full snapshots on declaration day and after 5 simulated days.
fn capture_war_declare_batch_equivalence(game: &mut Game) -> Played<WarDeclareEquivalence> {
    let hab = CountryTag(*b"HAB");
    let ven = CountryTag(*b"VEN");

    let _: Session = game.ask(&MenuRequest::Start { country: Some(hab) })?;
    let () = game.ask(&TimeRequest::Pause {})?;
    let _ = game.console("date 1445.1.1")?;
    let _ = game.console("event qa_complex.11")?;
    for question in game.ask::<Vec<Question>>(&QuestionRequest::List {})? {
        if let Some(first) = question.options.first() {
            let () = game.ask(&QuestionRequest::Answer { question: question.id, option: first.option })?;
        }
    }

    let began = Instant::now();
    let outcome: DiplomacyOutcome = game.ask(&DiplomacyRequest::DeclareWar {
        country: ven,
        casus_belli: "cb_core".into(),
        war_goal: None,
        province: None,
        target: None,
        call_allies: Some(CallAllies::All),
    })?;
    let elapsed_ms = began.elapsed().as_secs_f64() * 1000.0;

    let day0 = snapshot::capture(game, &WAR_EQUIV_COUNTRIES, &WAR_EQUIV_PROVINCES)?;
    let (attackers, defenders) = day0.deterministic.countries.get("VEN").and_then(|c| c.wars.first()).map_or((0, 0), |(_, atk, def)| (atk.len(), def.len()));

    game.run(5)?;
    let day5 = snapshot::capture(game, &["VEN"], &[])?;
    let day5_wars = day5.deterministic.countries.get("VEN").map(|c| c.wars.clone()).unwrap_or_default();
    game.return_to_menu()?;

    let called = outcome.called.clone().unwrap_or_default().into_iter().map(|t| t.to_string()).collect();
    Ok(WarDeclareEquivalence { outcome, called, attackers, defenders, elapsed_ms, day0, day5_wars })
}

fn read_checked_report(user: &eu4_harmony_folders::UserFolder) -> Vec<(String, u64, u64)> {
    let report = std::fs::read_to_string(user.report()).unwrap_or_default();
    report
        .lines()
        .skip_while(|l| !l.starts_with("Speed-ups checked against the game"))
        .skip(1)
        .map(|l| l.trim().to_string())
        .take_while(|l| !l.is_empty())
        .filter_map(|line| parse_check_line(&line))
        .collect()
}

fn play_checked(game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()> {
    let early_years = parameters.number("years")?;
    let late_save = parameters.text("late_save");
    let late_years = parameters.number("late_years")?;
    let save_every = parameters.number("save_every")?.max(1);
    let memory_mb = parameters.number("memory_mb")? as u64;
    let user = game.user()?;
    let mark = Mark::of(&user);
    let fra = CountryTag(*b"FRA");

    *record = json!({ "began": "1444.11.11", "years": [], "loads": [], "vanilla_equivalence": {} });

    // Phase 0: Vanilla reference snapshots (`game-paths = ["all"]`) with
    // `fixed-rng-seed` (keeping multi-threaded AI active, never using `-seed`).
    game.end();
    game.options(Some(format!("[test-switches]\ngame-paths = [\"all\"]\nfixed-rng-seed = {CHECKED_RNG_SEED}\n")));
    game.restart()?;

    let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
    let () = game.ask(&TimeRequest::Pause {})?;
    let vanilla_1444 = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
    game.return_to_menu()?;

    let vanilla_war = capture_war_declare_batch_equivalence(game)?;

    let vanilla_1800 = if !late_save.is_empty() {
        let save_name = crate::saves::save_name(&late_save);
        game.ask::<Session>(&MenuRequest::Load { save: save_name })?;
        game.observe_with_no_country()?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let snap = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        game.return_to_menu()?;
        Some(snap)
    } else {
        None
    };

    // Phase 1a: Cold Harmony launch with `checked = ["all"]`, cleared
    // `dlc_signature` (forces `dlc-verify`), cleared `shadercache` (nested-dir
    // cache invalidation), and cleared `music.txt` (warmed for launch 2).
    game.end();
    let _ = std::fs::remove_file(user.path().join("dlc_signature"));
    let _ = std::fs::remove_dir_all(user.path().join("shadercache"));
    let _ = std::fs::remove_file(user.harmony().join("music.txt"));
    game.options(Some(format!("[test-switches]\nchecked = [\"all\"]\nfixed-rng-seed = {CHECKED_RNG_SEED}\n")));
    game.restart()?;

    // Compare cold 1444 Harmony snapshot against vanilla reference (100% full fields).
    let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
    let () = game.ask(&TimeRequest::Pause {})?;
    let harmony_cold_1444 = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
    let diff_1444 = snapshot::diff_full(&vanilla_1444, &harmony_cold_1444);
    record["vanilla_equivalence"]["cold_1444_diffs"] = json!(diff_1444);
    game.check(diff_1444.is_empty(), format!("1444.11.11 Harmony cold start differed from vanilla paths: {diff_1444:?}"))?;
    game.return_to_menu()?;

    let harmony_war = capture_war_declare_batch_equivalence(game)?;
    let diff_war_day0 = snapshot::diff_full(&vanilla_war.day0, &harmony_war.day0);
    // `checked` keeps multi-threaded AI active (`fixed-rng-seed` without
    // `-seed`), so paused `day0` (after `0x502e80` and all next-frame
    // `0x53e100` ally accept/decline commands) must match 100% full fields,
    // while `day5` verifies clean 5-day progression with identical war rosters.
    let day5_wars_match = vanilla_war.day5_wars == harmony_war.day5_wars;
    record["vanilla_equivalence"]["war_declare_batch"] = json!({
        "attackers": harmony_war.attackers,
        "defenders": harmony_war.defenders,
        "called": harmony_war.called,
        "vanilla_ms": rounded(vanilla_war.elapsed_ms),
        "harmony_ms": rounded(harmony_war.elapsed_ms),
        "day0_diffs": diff_war_day0,
        "day5_wars_match": day5_wars_match,
    });
    game.check(
        harmony_war.outcome.answer == AnswerKind::Declared,
        format!("war-declare-batch Harmony declaration did not complete as declared: {:?}", harmony_war.outcome),
    )?;
    game.check(
        harmony_war.called == vanilla_war.called,
        format!("war-declare-batch called allies differed: vanilla={:?}, harmony={:?}", vanilla_war.called, harmony_war.called),
    )?;
    game.check(
        harmony_war.attackers >= 40 && harmony_war.defenders >= 6,
        format!("war-declare-batch test war too small: attackers={}, defenders={}", harmony_war.attackers, harmony_war.defenders),
    )?;
    game.check(diff_war_day0.is_empty(), format!("war-declare-batch day0 snapshot differed from vanilla paths: {diff_war_day0:?}"))?;
    game.check(
        day5_wars_match,
        format!("war-declare-batch day5 war roster differed: vanilla={:?}, harmony={:?}", vanilla_war.day5_wars, harmony_war.day5_wars),
    )?;
    let launch1_parsed = read_checked_report(&user);

    // Phase 1b: Second Harmony launch (now `music.txt` is populated, exercising
    // `music` speed-up checks alongside every remaining reachable checkable speed-up).
    // Preserve framework files across this intra-scenario restart so `music.txt`
    // warmed in Phase 1a is not wiped before Phase 1b starts.
    game.mark_settings_dirty();
    game.restart()?;

    if let Some(vanilla_1800) = &vanilla_1800 {
        let save_name = crate::saves::save_name(&late_save);
        game.ask::<Session>(&MenuRequest::Load { save: save_name })?;
        game.observe_with_no_country()?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let harmony_1800 = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        let diff_1800 = snapshot::diff_full(vanilla_1800, &harmony_1800);
        record["vanilla_equivalence"]["load_1800_diffs"] = json!(diff_1800);
        game.check(diff_1800.is_empty(), format!("1800 save Harmony load differed from vanilla paths: {diff_1800:?}"))?;

        // Advance 5 days in 1800, return in-process, and verify fresh 1444 start
        // with the same `fixed-rng-seed` still matches vanilla 100% full fields.
        game.run(5)?;
        game.return_to_menu()?;
        let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let harmony_warm_1444 = snapshot::capture(game, &DEFAULT_COUNTRIES, &DEFAULT_PROVINCES)?;
        let diff_warm = snapshot::diff_full(&vanilla_1444, &harmony_warm_1444);
        record["vanilla_equivalence"]["post_1800_return_1444_diffs"] = json!(diff_warm);
        game.check(diff_warm.is_empty(), format!("post-1800 return 1444 start differed from vanilla paths: {diff_warm:?}"))?;
        game.return_to_menu()?;
    }

    // Phase 2: early game (new game from 1444.11.11 in observe mode).
    if early_years > 0 {
        let session: Session = game.ask(&MenuRequest::Start { country: None })?;
        game.check(session.observing && session.player.is_none(), format!("the game began in observe mode with no country in view, answered {session:?}"))?;
        record["began"] = json!(session.date.to_string());
        let lengths = vec![YEAR; early_years as usize];
        run_phase_with_mid(game, "early year", &lengths, save_every, memory_mb, None, record)?;
        game.return_to_menu()?;
    }

    // Phase 3: late game (observer-1800.7.1) to exercise large-map speed-ups.
    if !late_save.is_empty() && late_years > 0 {
        let save_name = crate::saves::save_name(&late_save);
        game.ask::<Session>(&MenuRequest::Load { save: save_name })?;
        let session = game.observe_with_no_country()?;
        game.check(session.observing && session.player.is_none(), format!("late phase began in observe mode with no country in view, answered {session:?}"))?;
        if early_years == 0 {
            record["began"] = json!(session.date.to_string());
        }
        let lengths = vec![YEAR; late_years as usize];
        run_phase_with_mid(game, "late year", &lengths, save_every, memory_mb, None, record)?;
        if late_years == 1 {
            let after = game.session()?.date;
            let began = Instant::now();
            let again = game.autosave_and_load()?;
            game.check(again.date == after && again.observing, format!("the late autosave of {after} loaded as {again:?}"))?;
            game.observe_with_no_country()?;
            record["loads"].as_array_mut().expect("loads").push(json!({ "date": after.to_string(), "seconds": rounded(began.elapsed().as_secs_f64()) }));
            let stretch = Stretch::run(game, 30, "late post-reload (30 days)")?;
            record["years"].as_array_mut().expect("years").push(stretch);
        }
        // Deterministically exercise AI `settlement-growth` (`0x1b5170` ->
        // `0xbde10`) after the clean 1800 phase finishes: grant free colonists
        // and tax surplus to several large AI nations via the trigger-only
        // `qa_complex.10` event and advance 60 days so at least one idle
        // colonizer scans its domestic provinces regardless of AI war RNG.
        for tag in ["TUR", "FRA", "MNG", "RUS"] {
            let _ = game.console(&format!("event qa_complex.10 {tag}"));
        }
        game.run(60)?;
        game.return_to_menu()?;
    }

    let differences: Vec<String> = mark.since(&user.core_log()).into_iter().filter(|l| l.contains(" differs from the game's: ")).collect();
    let launch2_parsed = read_checked_report(&user);
    let mut totals: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for (name, checked, differed) in launch1_parsed.into_iter().chain(launch2_parsed) {
        let entry = totals.entry(name).or_default();
        entry.0 += checked;
        entry.1 += differed;
    }
    let checks: Vec<String> =
        totals.iter().map(|(name, (checked, differed))| format!("{name}: {checked} answer(s) checked, {differed} differing from the game's")).collect();
    let may_differ = listed(&parameters.text("may_differ"));
    let of = |line: &str| line.split("speed-up ").nth(1).and_then(|rest| rest.split(':').next()).unwrap_or("").to_string();
    let wrong: Vec<&String> = differences.iter().filter(|l| !may_differ.contains(&of(l))).collect();
    let unexercised: Vec<&str> = REQUIRED_CHECKED.iter().copied().filter(|name| totals.get(*name).is_none_or(|(checked, _)| *checked == 0)).collect();
    let reported_diffs: Vec<String> = totals
        .iter()
        .filter(|(name, (_, differed))| *differed > 0 && !may_differ.contains(*name))
        .map(|(name, (checked, differed))| format!("{name}: {differed} of {checked} differed"))
        .collect();
    record["checks"] = json!(checks);
    record["may_differ"] = json!(may_differ);
    record["unexercised"] = json!(unexercised);
    record["differences"] = json!(wrong.iter().take(20).collect::<Vec<_>>());
    game.check(!checks.is_empty(), "the startup report says nothing of the speed-ups checked")?;
    game.check(unexercised.is_empty(), format!("checkable speed-ups checked zero answers in this run: {}", unexercised.join(", ")))?;
    game.check(
        wrong.is_empty() && reported_diffs.is_empty(),
        format!(
            "{} answers of the speed-ups that must not differ differed from the game's; reported: {:?}; the first: {}",
            wrong.len(),
            reported_diffs,
            wrong.first().map_or("", |l| l)
        ),
    )
}

fn run_phase_with_mid(
    game: &mut Game,
    label: &str,
    lengths: &[u32],
    save_every: u32,
    memory_mb: u64,
    mid_liveness_after: Option<usize>,
    record: &mut Value,
) -> Played<()> {
    let years = lengths.len() as u32;
    for (idx, (year, &days)) in (1..=years).zip(lengths).enumerate() {
        let before = game.session()?.date;
        let stretch = Stretch::run(game, days, &format!("{label} {year}"))?;
        let after = game.session()?.date;
        game.check(days_between(before, after) >= days as i32, format!("{label} {year} ran from {before} to {after}"))?;
        let private = stretch["priv"].as_u64().unwrap_or(0);
        record["years"].as_array_mut().expect("years").push(stretch);
        game.check(private < memory_mb, format!("the game's private bytes are {private} MB on {after}, over {memory_mb} MB"))?;
        if mid_liveness_after == Some(idx) {
            let mid = snapshot::capture_liveness(game, &LATE_LIVENESS_COUNTRIES, &LATE_LIVENESS_PROVINCES)?;
            record["liveness"].as_array_mut().expect("liveness").push(json!(mid));
        }
        if loads_after(year, years, save_every) {
            let began = Instant::now();
            let again = game.autosave_and_load()?;
            game.check(again.date == after && again.observing, format!("the autosave of {after} loaded as {again:?}"))?;
            game.observe_with_no_country()?;
            record["loads"].as_array_mut().expect("loads").push(json!({ "date": after.to_string(), "seconds": rounded(began.elapsed().as_secs_f64()) }));
        }
    }
    Ok(())
}

/// Advances across `end` (`1821.1.2`) into `1821.1.3`, answering any blocking
/// questions along the way and accepting the end-of-game pause once past `end`.
fn advance_past_end_date(game: &mut Game, end: Date) -> Played<Date> {
    for _ in 0..10 {
        let current = game.session()?.date;
        if current.0 > end.0 {
            return Ok(current);
        }
        let advanced = game.advance(1)?;
        if advanced.date.0 > end.0 {
            return Ok(advanced.date);
        }
        match advanced.stopped {
            AdvanceStop::Question => {
                let questions: Vec<Question> = game.ask(&QuestionRequest::List {})?;
                for q in questions {
                    if let Some(first) = q.options.first() {
                        let () = game.ask(&QuestionRequest::Answer { question: q.id, option: first.option })?;
                    }
                }
            }
            AdvanceStop::Date | AdvanceStop::Paused => {}
            AdvanceStop::Session | AdvanceStop::MainMenu => {
                return Err(Stop::Failed(format!("stopped unexpectedly at {} before crossing {end}: {}", advanced.date, advanced.reason)));
            }
        }
    }
    Ok(game.session()?.date)
}

/// A stretch of days let run: what it was, the date after it, how many days
/// a minute it ran, and the game's memory after it.
struct Stretch;

impl Stretch {
    fn run(game: &mut Game, days: u32, what: &str) -> Played<Value> {
        let process = Process::find(game)?;
        let began = Instant::now();
        let before = game.session()?.date;
        let after: Date = game.run(days)?;
        let minutes = began.elapsed().as_secs_f64() / 60.0;
        let sample = process.sample().map_err(|stop| match stop {
            Stop::Crashed(_) => Stop::Crashed(format!("the game ended after {what}")),
            other => other,
        })?;
        let days_a_minute = rounded(f64::from(days_between(before, after)) / minutes.max(1e-6));
        println!("{what}: to {after}, {days_a_minute} days a minute, private {} MB", sample.private);
        Ok(json!({ "what": what, "date": after.to_string(), "days_a_minute": days_a_minute, "ws": sample.ws, "priv": sample.private }))
    }
}

fn stretches_table<'a>(title: &str, stretches: impl Iterator<Item = &'a Value>) -> Vec<String> {
    let mut md = vec![
        title.to_string(),
        String::new(),
        "| Stretch | To | Days a minute | Working set MB | Private MB |".into(),
        "| --- | --- | --- | --- | --- |".into(),
    ];
    for s in stretches {
        md.push(format!("| {} | {} | {} | {} | {} |", text(&s["what"]), text(&s["date"]), text(&s["days_a_minute"]), text(&s["ws"]), text(&s["priv"])));
    }
    md
}

/// A stretch of `days` in years and the days left after them.
fn stretches(days: i32) -> Vec<u32> {
    let days = days.max(0) as u32;
    let mut lengths = vec![YEAR; (days / YEAR) as usize];
    if !days.is_multiple_of(YEAR) {
        lengths.push(days % YEAR);
    }
    lengths
}

/// Words joined with commas.
fn listed(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

fn rounded(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_1800_targets_official_eu4_end_date_and_loads_mid_run() {
        let start = Date::from_ymd(1800, 7, 1).unwrap();
        let end = end_date();
        assert_eq!(end, Date::from_ymd(1821, 1, 2).unwrap());
        let lengths = stretches(days_between(start, end));
        assert_eq!(lengths.len(), 21);
        assert_eq!(lengths[0], 365);
        assert_eq!(*lengths.last().unwrap(), 185);
        let loads: Vec<u32> = (1..=lengths.len() as u32).filter(|&y| loads_after(y, lengths.len() as u32, 10)).collect();
        assert_eq!(loads, [10, 20]);
        assert_eq!(LONG_1800.saves(&Parameters::of(&LONG_1800, &[]).unwrap()), ["observer-1800.7.1"]);
    }

    #[test]
    fn checked_requires_late_save_by_default_and_skips_it_when_disabled() {
        let defaults = Parameters::of(&CHECKED, &[]).unwrap();
        assert_eq!(CHECKED.saves(&defaults), ["observer-1800.7.1"]);
        let no_late = Parameters::of(&CHECKED, &[("checked".into(), "late_save".into(), String::new())]).unwrap();
        assert!(CHECKED.saves(&no_late).is_empty());
        let zero_late = Parameters::of(&CHECKED, &[("checked".into(), "late_years".into(), "0".into())]).unwrap();
        assert!(CHECKED.saves(&zero_late).is_empty());
    }

    #[test]
    fn a_stretch_runs_in_years_and_loads_its_autosave_at_least_once() {
        assert_eq!(stretches(3 * 365 + 10), [365, 365, 365, 10]);
        assert_eq!(stretches(130), [130]);
        let loads = |years: u32, every: u32| (1..=years).filter(|&y| loads_after(y, years, every)).collect::<Vec<_>>();
        assert_eq!(loads(2, 1), [1]);
        assert_eq!(loads(20, 20), [10]);
        assert_eq!(loads(1, 10), Vec::<u32>::new());
    }

    #[test]
    fn parses_checked_speed_up_counts_from_report_lines() {
        assert_eq!(parse_check_line("localisation: 1234 answer(s) checked, 0 differing from the game's"), Some(("localisation".into(), 1234, 0)));
        assert_eq!(parse_check_line("army-checks: 2520 answer(s) checked, 3 differing from the game's"), Some(("army-checks".into(), 2520, 3)));
        assert_eq!(parse_check_line("unrelated"), None);
    }

    #[test]
    fn report_includes_slowest_loads_and_end_date_boundary() {
        let years: Vec<Value> = (1..=3)
            .map(|y| json!({ "what": format!("year {y}"), "date": format!("{}.7.1", 1800 + y), "days_a_minute": if y == 2 { 100.0 } else { 600.0 }, "ws": 3000, "priv": 3500 }))
            .collect();
        let record = json!({
            "began": "1800.7.1",
            "years": years,
            "loads": [{ "date": "1810.7.1", "seconds": 40.0 }],
            "end_date_boundary": { "reached": "1821.1.3", "resume_refused": true },
        });
        let md = LONG_1800.report(&record).join("\n");
        assert!(md.contains("| year 2 | 1802.7.1 | 100.0 | 3000 | 3500 |"), "{md}");
        assert!(md.contains("The slowest: year 2, to 1802.7.1, at 100.0 days a minute."), "{md}");
        assert!(md.contains("1810.7.1 (40.0 s)"), "{md}");
        assert!(md.contains("End-date boundary: reached 1821.1.3, resume refused after game over: true."), "{md}");
    }

    #[test]
    fn every_checkable_speed_up_is_accounted_for_in_checked_scenario() {
        use std::collections::BTreeSet;
        use std::path::Path;

        fn skip_non_code(b: &[u8], i: usize) -> Option<(usize, bool)> {
            let is_ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
            let n = b.len();
            if i + 1 < n && b[i] == b'/' && b[i + 1] == b'/' {
                let mut j = i + 2;
                while j < n && b[j] != b'\n' {
                    j += 1;
                }
                return Some((j, true));
            }
            if i + 1 < n && b[i] == b'/' && b[i + 1] == b'*' {
                let mut j = i + 2;
                let mut depth = 1usize;
                while j + 1 < n && depth > 0 {
                    if b[j] == b'/' && b[j + 1] == b'*' {
                        depth += 1;
                        j += 2;
                    } else if b[j] == b'*' && b[j + 1] == b'/' {
                        depth -= 1;
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                return Some((j, true));
            }
            let raw_r = if b[i] == b'r' && (i == 0 || !is_ident(b[i - 1])) {
                Some(i)
            } else if (b[i] == b'b' || b[i] == b'c') && i + 1 < n && b[i + 1] == b'r' && (i == 0 || !is_ident(b[i - 1])) {
                Some(i + 1)
            } else {
                None
            };
            if let Some(r_pos) = raw_r {
                let mut j = r_pos + 1;
                let mut hashes = 0usize;
                while j < n && b[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < n && b[j] == b'"' {
                    j += 1;
                    while j < n {
                        if b[j] == b'"' {
                            let mut k = 0usize;
                            while k < hashes && j + 1 + k < n && b[j + 1 + k] == b'#' {
                                k += 1;
                            }
                            if k == hashes {
                                return Some((j + 1 + hashes, false));
                            }
                        }
                        j += 1;
                    }
                    return Some((n, false));
                }
            }
            let quote_pos = if b[i] == b'"' {
                Some(i)
            } else if (b[i] == b'b' || b[i] == b'c') && i + 1 < n && b[i + 1] == b'"' && (i == 0 || !is_ident(b[i - 1])) {
                Some(i + 1)
            } else {
                None
            };
            if let Some(q) = quote_pos {
                let mut j = q + 1;
                while j < n {
                    if b[j] == b'\\' {
                        j = (j + 2).min(n);
                        continue;
                    }
                    if b[j] == b'"' {
                        return Some((j + 1, false));
                    }
                    j += 1;
                }
                return Some((n, false));
            }
            let tick_pos = if b[i] == b'\'' {
                Some(i)
            } else if b[i] == b'b' && i + 1 < n && b[i + 1] == b'\'' && (i == 0 || !is_ident(b[i - 1])) {
                Some(i + 1)
            } else {
                None
            };
            if let Some(t) = tick_pos {
                if t + 2 < n && b[t + 1] == b'\\' {
                    let mut j = t + 3;
                    while j < n && b[j] != b'\'' && b[j] != b'\n' {
                        j += 1;
                    }
                    if j < n && b[j] == b'\'' {
                        return Some((j + 1, false));
                    }
                } else if t + 2 < n && b[t + 2] == b'\'' {
                    return Some((t + 3, false));
                }
            }
            None
        }

        fn strip_cfg_test_and_comments(src: &str) -> String {
            let b = src.as_bytes();
            let n = b.len();
            let mut out = Vec::with_capacity(n);
            let mut i = 0usize;
            while i < n {
                if let Some((next, is_comment)) = skip_non_code(b, i) {
                    if is_comment {
                        for &ch in &b[i..next] {
                            out.push(if ch == b'\n' { b'\n' } else { b' ' });
                        }
                    } else {
                        out.extend_from_slice(&b[i..next]);
                    }
                    i = next;
                    continue;
                }
                if b[i..].starts_with(b"#[cfg(test)]") {
                    i += b"#[cfg(test)]".len();
                    loop {
                        while i < n && b[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        if let Some((next, true)) = skip_non_code(b, i) {
                            i = next;
                            continue;
                        }
                        if i + 1 < n && b[i] == b'#' && b[i + 1] == b'[' {
                            let mut br = 0usize;
                            while i < n {
                                if let Some((next, _)) = skip_non_code(b, i) {
                                    i = next;
                                    continue;
                                }
                                if b[i] == b'[' {
                                    br += 1;
                                } else if b[i] == b']' {
                                    br -= 1;
                                    if br == 0 {
                                        i += 1;
                                        break;
                                    }
                                }
                                i += 1;
                            }
                            continue;
                        }
                        break;
                    }
                    let mut brace = 0usize;
                    let mut paren = 0usize;
                    let mut bracket = 0usize;
                    let mut saw_brace = false;
                    while i < n {
                        if let Some((next, _)) = skip_non_code(b, i) {
                            i = next;
                            continue;
                        }
                        match b[i] {
                            b'{' => {
                                saw_brace = true;
                                brace += 1;
                                i += 1;
                            }
                            b'}' => {
                                if brace == 0 && paren == 0 && bracket == 0 {
                                    break;
                                }
                                i += 1;
                                brace = brace.saturating_sub(1);
                                if saw_brace && brace == 0 && paren == 0 && bracket == 0 {
                                    break;
                                }
                            }
                            b'(' => {
                                paren += 1;
                                i += 1;
                            }
                            b')' => {
                                if brace == 0 && paren == 0 && bracket == 0 {
                                    break;
                                }
                                paren = paren.saturating_sub(1);
                                i += 1;
                            }
                            b'[' => {
                                bracket += 1;
                                i += 1;
                            }
                            b']' => {
                                if brace == 0 && paren == 0 && bracket == 0 {
                                    break;
                                }
                                bracket = bracket.saturating_sub(1);
                                i += 1;
                            }
                            b';' | b',' if !saw_brace && brace == 0 && paren == 0 && bracket == 0 => {
                                i += 1;
                                break;
                            }
                            _ => i += 1,
                        }
                    }
                    out.push(b'\n');
                    continue;
                }
                out.push(b[i]);
                i += 1;
            }
            String::from_utf8_lossy(&out).into_owned()
        }

        fn split_call_args(s: &str) -> Option<Vec<&str>> {
            let b = s.as_bytes();
            let n = b.len();
            let mut args = Vec::new();
            let mut start = 0usize;
            let mut depth = 0usize;
            let mut i = 0usize;
            while i < n {
                if let Some((next, _)) = skip_non_code(b, i) {
                    i = next;
                    continue;
                }
                match b[i] {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' if depth == 0 => {
                        let part = s[start..i].trim();
                        if !part.is_empty() {
                            args.push(part);
                        }
                        return Some(args);
                    }
                    b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                    b',' if depth == 0 => {
                        let part = s[start..i].trim();
                        if !part.is_empty() {
                            args.push(part);
                        }
                        start = i + 1;
                    }
                    _ => {}
                }
                i += 1;
            }
            None
        }

        fn collect_checkable(dir: &Path, out: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect_checkable(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let prod = strip_cfg_test_and_comments(&text);
                    for (at, _) in prod.match_indices("SpeedUp::new(") {
                        let tail = &prod[at + "SpeedUp::new(".len()..];
                        let Some(args) = split_call_args(tail) else { continue };
                        if args.len() == 4 && args[3] == "true" {
                            if let Some(name) = args[0].strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                                out.insert(name.to_string());
                            }
                        }
                    }
                }
            }
        }

        let core_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("core");
        let mut checkable = BTreeSet::new();
        for entry in std::fs::read_dir(&core_dir).unwrap().map(Result::unwrap) {
            let path = entry.path();
            let sub_src = path.join("src");
            if path.is_dir() && path.join("Cargo.toml").is_file() && sub_src.is_dir() {
                collect_checkable(&sub_src, &mut checkable);
            }
        }
        assert!(!checkable.is_empty(), "found no checkable SpeedUp declarations under {}", core_dir.display());

        let required: BTreeSet<String> = REQUIRED_CHECKED.iter().map(|s| (*s).to_string()).collect();
        let omitted: BTreeSet<String> = OMITTED_CHECKED.iter().map(|s| (*s).to_string()).collect();
        let overlap: Vec<_> = required.intersection(&omitted).cloned().collect();
        assert!(overlap.is_empty(), "speed-ups listed in both REQUIRED_CHECKED and OMITTED_CHECKED: {overlap:?}");

        let covered: BTreeSet<String> = required.union(&omitted).cloned().collect();
        let missing: Vec<_> = checkable.difference(&covered).cloned().collect();
        let stale: Vec<_> = covered.difference(&checkable).cloned().collect();
        assert!(missing.is_empty(), "checkable speed-ups missing from REQUIRED_CHECKED or OMITTED_CHECKED: {missing:?}");
        assert!(stale.is_empty(), "unknown or non-checkable speed-ups in REQUIRED_CHECKED/OMITTED_CHECKED: {stale:?}");
    }
}
