//! `mod-compat`: end-to-end compatibility matrix for real-world CJK and
//! community mod patterns on the player build:
//! 1. Legacy CJK mod corpus (`qa-cjk-legacy`): 52-era three-byte legacy escapes
//!    in YAML localisation and scripts, `¿`-prefixed surnames (Han without
//!    trailing space and Manchu with trailing space), Spanish `¿Seguro?`
//!    preservation, DXT3 `Mapfont.dds` override without degrading `map_outline`,
//!    and Windows-1252 `.gui` coexistence;
//! 2. Modern UTF-8 CJK mod corpus (`qa-cjk-utf8`): UTF-8 BOM `.txt` scripts,
//!    BOM-less UTF-8 `.yml` localisation, UTF-8 token normalization (`René`),
//!    unmarked East Asian (`MNG`) and Manchu (`MJZ`) family-first name wording,
//!    and zero parse-error explosion in `logs/error.log`;
//! 3. Extreme community-script stress corpus (`qa-extreme-scripts`, generated
//!    into a temporary folder on demand): 12,000-line comment-only file,
//!    UTF-8-BOM 30,000-line mixed `#`/`;`/`!` comment file followed by a live
//!    decision (locking in the O(1)-stack `0x170e8bf` comment tail-call stub)
//!    whose `allow` evaluates a 16-deep nested trigger and an 80-branch wide
//!    non-short-circuiting `OR` trigger, 100 `common/event_modifiers` entries +
//!    100 `remove_country_modifier` calls removing the first and last entries
//!    while applying `#50`, near-512-byte (506-byte) quoted UTF-8/Win-1252
//!    token read back verbatim from an unlocalized event option, BOM-less YAML
//!    overridden by `localisation/replace/` legacy escapes, and non-ASCII
//!    `descriptor.mod` metadata;
//! 4. Corrupt `dlc_load.json` startup recovery: confirms the framework still
//!    reaches the main menu and mounts Unicode system font pages when the
//!    launcher's playset file is unreadable.
use super::{logs::Mark, text, visual, Build, Game, Parameter, Parameters, Played, Scenario, Stop};
use eu4_harmony_remote::{
    countries::{Country, CountryRequest, Modifiers},
    decisions::{Decision, DecisionRequest},
    leaders::{Leader, LeaderRequest},
    menu::MenuRequest,
    questions::{Question, QuestionRequest},
    session::Session,
    time::TimeRequest,
    CountryTag, Words,
};
use serde_json::{json, Value};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

pub struct ModCompat;

const LEGACY_MOD: &str = "qa-cjk-legacy";
const UTF8_MOD: &str = "qa-cjk-utf8";
const EXTREME_MOD: &str = "qa-extreme-scripts";
const EXTREME_COMMENTS_ONLY_LINES: usize = 12_000;
const EXTREME_MIXED_COMMENT_LINES: usize = 30_000;
const EXTREME_MODIFIER_COUNT: usize = 100;
const EXTREME_WIDE_TRIGGER_BRANCHES: usize = 80;
const EXTREME_NESTED_TRIGGER_DEPTH: usize = 16;
/// Legacy 52-era three-byte escape for "训练度加成" (includes Win-1252 0x8b
/// and consecutive 0x10 0x10 0x62 marker bytes as seen in Workshop mod 3291878149).
const EXTREME_LEGACY_TITLE_RAW: &[u8] = b"\x10\xc2\xad\xe2\x80\xb9\x12\xc3\x83u\x10\xc2\xa6^\x10\xc2\xa0R\x10\x10b";
const EXTREME_LEGACY_TITLE_DECODED: &str = "训练度加成";
const EXTREME_DECISION_KEY: &str = "qa_extreme_after_comments_decision";
const EXTREME_LONG_TOKEN_UNIT: &str = "René·长文本—…";
const EXTREME_LONG_TOKEN_REPEATS: usize = 23;

fn extreme_long_token() -> String {
    EXTREME_LONG_TOKEN_UNIT.repeat(EXTREME_LONG_TOKEN_REPEATS)
}

fn mod_path(name: &str) -> PathBuf {
    crate::repo().join("xtask/src/scenario/mods").join(name)
}

impl Scenario for ModCompat {
    fn name(&self) -> &'static str {
        "mod-compat"
    }

    fn about(&self) -> &'static str {
        "CJK and community mod compatibility matrix: legacy 52 escapes, ¿ surnames, DXT3 map font override, UTF-8 BOM scripts, BOM-less YAML, culture naming, extreme comment/event/token stress, and corrupt dlc_load.json recovery"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Player
    }

    fn minutes(&self) -> u32 {
        5
    }

    fn expected_log_patterns(&self) -> &'static [&'static str] {
        // Phase 4 intentionally writes corrupt JSON into `dlc_load.json` to
        // verify non-fatal startup fallback.
        &["mod discovery failed:"]
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[]
    }

    fn mods(&self, _: &Parameters) -> Vec<PathBuf> {
        vec![mod_path(LEGACY_MOD)]
    }

    fn play(&self, game: &mut Game, _: &Parameters, record: &mut Value) -> Played<()> {
        let user = game.user()?;
        let harmony_settings = user.harmony().join("settings.txt");
        let mng = CountryTag(*b"MNG");
        let mjz = CountryTag(*b"MJZ");
        let fra = CountryTag(*b"FRA");
        let tur = CountryTag(*b"TUR");
        *record = json!({});

        // Phase 1: Legacy CJK mod (52 three-byte escapes, ¿ surnames, Spanish ¿, DXT3 Mapfont.dds).
        game.end();
        let _ = fs::remove_file(&harmony_settings);
        game.set_harmony_setting("language", "\"simp_chinese\"")?;
        game.set_harmony_setting("map_outline", "yes")?;
        game.preserve_dlc_load(false);
        game.mods(vec![mod_path(LEGACY_MOD)]);
        let mark_legacy = Mark::of(&user);
        game.restart()?;

        let legacy_lines = mark_legacy.messages(&user.core_log(), eu4_harmony_logging::CORE);
        let legacy_unicode = find_unicode_summary(&legacy_lines).ok_or_else(|| Stop::Failed("missing `unicode:` summary line in Phase 1 core.log".into()))?;
        game.check(legacy_unicode.loc_legacy_escapes > 0, format!("qa-cjk-legacy did not decode any YAML legacy escapes: {legacy_unicode:?}"))?;
        game.check(legacy_unicode.script_legacy_escapes > 0, format!("qa-cjk-legacy did not decode any script legacy escapes: {legacy_unicode:?}"))?;
        let map_outline_preserved = legacy_lines.iter().any(|l| {
            l.contains("fill: system page ")
                && l.contains("\"tahoma_60\"")
                && l.contains("(Map)")
                && l.contains("outline 838283, 6 px")
                && !l.contains("outline none")
        });
        game.check(
            map_outline_preserved,
            format!(
                "DXT3 Mapfont.dds override degraded map_outline=yes on tahoma_60; map lines: {:?}",
                legacy_lines.iter().filter(|l| l.contains("tahoma_60")).collect::<Vec<_>>()
            ),
        )?;

        // Check ¿-prefixed Han surname ("¿朱") and legacy 52 escape title + Spanish "¿Seguro?" on MNG.
        let _: Session = game.ask(&MenuRequest::Start { country: Some(mng) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        let q_han = fire_and_read_question(game, "event qa_cjk_legacy.10", "天命所归")?;
        let mng_country: Country = game.ask(&CountryRequest::Get { country: mng })?;
        let mng_ruler = mng_country.ruler.as_ref().ok_or_else(|| Stop::Failed("MNG has no ruler after qa_cjk_legacy.10".into()))?;
        let mng_leaders: Vec<Leader> = game.ask(&LeaderRequest::List {})?;
        game.check(mng_ruler.name == "元璋", format!("expected decoded legacy given name \"元璋\", got {:?}", mng_ruler.name))?;
        game.check(mng_ruler.dynasty.as_deref() == Some("朱"), format!("expected stripped Han dynasty \"朱\", got {:?}", mng_ruler.dynasty))?;
        game.check(q_han.title == "天命所归", format!("expected decoded legacy event title \"天命所归\", got {:?}", q_han.title))?;
        game.check(
            q_han.description.contains("全名:朱元璋|名:元璋|王朝:朱|西语:¿Seguro?"),
            format!("legacy ¿ Han event text mismatch (expected 朱元璋, 元璋, 朱, and preserved ¿Seguro?): {:?}", q_han.description),
        )?;
        game.check(
            mng_leaders.iter().any(|l| l.name == "朱元璋"),
            format!("expected define_ruler_to_general full_name \"朱元璋\" in leader.list, got {:?}", mng_leaders.iter().map(|l| &l.name).collect::<Vec<_>>()),
        )?;
        answer_all_questions(game)?;

        // Check ¿-prefixed Manchu surname with trailing space ("¿爱新觉罗 ") on MJZ.
        game.return_to_menu()?;
        let _: Session = game.ask(&MenuRequest::Start { country: Some(mjz) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        let q_manchu = fire_and_read_question(game, "event qa_cjk_legacy.11", "天命所归")?;
        let mjz_country: Country = game.ask(&CountryRequest::Get { country: mjz })?;
        let mjz_ruler = mjz_country.ruler.as_ref().ok_or_else(|| Stop::Failed("MJZ has no ruler after qa_cjk_legacy.11".into()))?;
        let mjz_leaders: Vec<Leader> = game.ask(&LeaderRequest::List {})?;
        game.check(
            mjz_ruler.dynasty.as_deref() == Some("爱新觉罗"),
            format!("expected stripped/trimmed Manchu dynasty \"爱新觉罗\", got {:?}", mjz_ruler.dynasty),
        )?;
        game.check(
            q_manchu.description.contains("全名:爱新觉罗 充善|名:充善|王朝:爱新觉罗 |西语:¿Seguro?")
                || q_manchu.description.contains("全名:爱新觉罗 充善|名:充善|王朝:爱新觉罗|西语:¿Seguro?"),
            format!("legacy ¿ Manchu event text mismatch: {:?}", q_manchu.description),
        )?;
        game.check(
            mjz_leaders.iter().any(|l| l.name == "爱新觉罗 充善"),
            format!(
                "expected define_ruler_to_general full_name \"爱新觉罗 充善\" in leader.list, got {:?}",
                mjz_leaders.iter().map(|l| &l.name).collect::<Vec<_>>()
            ),
        )?;
        answer_all_questions(game)?;
        let legacy_frame = visual::capture(game, Some(25))?;
        legacy_frame.assert_not_blank(game, "qa-cjk-legacy MJZ frame")?;
        game.return_to_menu()?;
        game.end();
        assert_phase_audit(game, "Phase 1 (qa-cjk-legacy)", &mark_legacy, &user, &[], &[LEGACY_MOD])?;
        let legacy_err_issues = find_mod_error_log_issues(&user, &[LEGACY_MOD, "qa_cjk_legacy", "qa_legacy", "mapfont"])?;
        game.check(legacy_err_issues.is_empty(), format!("qa-cjk-legacy produced EU4 error.log entries: {legacy_err_issues:?}"))?;

        // Phase 2: Modern UTF-8 CJK mod (UTF-8 BOM scripts, BOM-less UTF-8 YAML,
        // UTF-8 token normalization, unmarked East Asian / Manchu culture names).
        let _ = fs::remove_file(&harmony_settings);
        game.set_harmony_setting("language", "\"simp_chinese\"")?;
        game.mods(vec![mod_path(UTF8_MOD)]);
        let mark_utf8 = Mark::of(&user);
        game.restart()?;

        let utf8_lines = mark_utf8.messages(&user.core_log(), eu4_harmony_logging::CORE);
        let utf8_unicode = find_unicode_summary(&utf8_lines).ok_or_else(|| Stop::Failed("missing `unicode:` summary line in Phase 2 core.log".into()))?;
        game.check(utf8_unicode.bomless_loc_files > 0, format!("qa-cjk-utf8 did not wrap any BOM-less UTF-8 .yml file: {utf8_unicode:?}"))?;
        game.check(utf8_unicode.script_boms_skipped >= 2, format!("qa-cjk-utf8 expected >=2 script UTF-8 BOMs skipped: {utf8_unicode:?}"))?;
        game.check(utf8_unicode.script_utf8_normalized > 0, format!("qa-cjk-utf8 did not normalize any UTF-8 script token: {utf8_unicode:?}"))?;

        let _: Session = game.ask(&MenuRequest::Start { country: Some(mng) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        let q_utf8_han = fire_and_read_question(game, "event qa_cjk_utf8.10", "无BOM本地化生效")?;
        let utf8_mng_leaders: Vec<Leader> = game.ask(&LeaderRequest::List {})?;
        game.check(q_utf8_han.title == "无BOM本地化生效", format!("BOM-less UTF-8 .yml title mismatch: {:?}", q_utf8_han.title))?;
        game.check(q_utf8_han.description.contains("君主:祁镇|王朝:朱"), format!("unmarked Han event text mismatch: {:?}", q_utf8_han.description))?;
        game.check(
            utf8_mng_leaders.iter().any(|l| l.name == "朱祁镇"),
            format!(
                "unmarked Han culture family-first full_name mismatch (expected 朱祁镇 in leader.list): {:?}",
                utf8_mng_leaders.iter().map(|l| &l.name).collect::<Vec<_>>()
            ),
        )?;
        answer_all_questions(game)?;

        game.return_to_menu()?;
        let _: Session = game.ask(&MenuRequest::Start { country: Some(mjz) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        let q_utf8_manchu = fire_and_read_question(game, "event qa_cjk_utf8.11", "无BOM本地化生效")?;
        let utf8_mjz_leaders: Vec<Leader> = game.ask(&LeaderRequest::List {})?;
        game.check(
            q_utf8_manchu.description.contains("君主:充善|王朝:爱新觉罗"),
            format!("unmarked Manchu event text mismatch: {:?}", q_utf8_manchu.description),
        )?;
        game.check(
            utf8_mjz_leaders.iter().any(|l| l.name == "爱新觉罗 充善"),
            format!(
                "unmarked Manchu culture family-first spaced full_name mismatch (expected 爱新觉罗 充善 in leader.list): {:?}",
                utf8_mjz_leaders.iter().map(|l| &l.name).collect::<Vec<_>>()
            ),
        )?;
        answer_all_questions(game)?;

        game.return_to_menu()?;
        let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        let q_utf8_fra = fire_and_read_question(game, "event qa_cjk_utf8.12", "无BOM本地化生效")?;
        let utf8_fra_leaders: Vec<Leader> = game.ask(&LeaderRequest::List {})?;
        game.check(
            q_utf8_fra.description.contains("君主:René|王朝:Valois"),
            format!("UTF-8 Win-1252 normalized script token event text mismatch: {:?}", q_utf8_fra.description),
        )?;
        game.check(
            utf8_fra_leaders.iter().any(|l| l.name == "René Valois"),
            format!(
                "UTF-8 Win-1252 normalized script token full_name mismatch (expected René Valois in leader.list): {:?}",
                utf8_fra_leaders.iter().map(|l| &l.name).collect::<Vec<_>>()
            ),
        )?;
        answer_all_questions(game)?;

        game.return_to_menu()?;
        game.end();
        assert_phase_audit(game, "Phase 2 (qa-cjk-utf8)", &mark_utf8, &user, &[], &[UTF8_MOD])?;
        let utf8_err_issues: Vec<String> = find_mod_error_log_issues(&user, &[UTF8_MOD, "qa_cjk_utf8", "qa_utf8_bom", "qa_bomless"])?
            .into_iter()
            // Vanilla EU4 logs `[localize.cpp:540]` for intentionally BOM-less `.yml` files
            // before Harmony's BOM-less fallback loads them.
            .filter(|line| !is_expected_bomless_warning(line, "qa_bomless_l_english.yml"))
            .collect();
        game.check(utf8_err_issues.is_empty(), format!("qa-cjk-utf8 produced EU4 error.log entries: {utf8_err_issues:?}"))?;
        let utf8_err_lines = count_non_teardown_error_log_lines(&user)?;
        game.check(utf8_err_lines < 200, format!("qa-cjk-utf8 exploded EU4 error.log to {utf8_err_lines} non-teardown lines"))?;

        // Phase 3: Extreme community-script stress mod (12k comment-only file,
        // 30k mixed-comment UTF-8-BOM file + live decision evaluating 16-deep
        // nested & 80-branch non-short-circuiting triggers, 100 modifiers +
        // 100 removes, 506-byte quoted UTF-8/Win-1252 token readback,
        // localisation/replace legacy override over BOM-less UTF-8 YAML).
        let extreme_dir = TempDirGuard::create(EXTREME_MOD)?;
        let extreme_mod_path = extreme_dir.path.join(EXTREME_MOD);
        build_extreme_scripts_mod(&extreme_mod_path)?;
        let _ = fs::remove_file(&harmony_settings);
        game.set_harmony_setting("language", "\"simp_chinese\"")?;
        game.mods(vec![extreme_mod_path]);
        let mark_extreme = Mark::of(&user);
        game.restart()?;

        let extreme_lines = mark_extreme.messages(&user.core_log(), eu4_harmony_logging::CORE);
        let extreme_unicode = find_unicode_summary(&extreme_lines).ok_or_else(|| Stop::Failed("missing `unicode:` summary line in Phase 3 core.log".into()))?;
        game.check(extreme_unicode.bomless_loc_files > 0, format!("qa-extreme-scripts did not wrap BOM-less UTF-8 base .yml: {extreme_unicode:?}"))?;
        let expected_replace_escapes = (EXTREME_MODIFIER_COUNT + 1) as u64;
        game.check(
            extreme_unicode.loc_legacy_escapes >= expected_replace_escapes,
            format!("qa-extreme-scripts expected >= {expected_replace_escapes} legacy YAML escapes in localisation/replace: {extreme_unicode:?}"),
        )?;
        game.check(extreme_unicode.script_boms_skipped >= 2, format!("qa-extreme-scripts expected >= 2 script UTF-8 BOMs skipped: {extreme_unicode:?}"))?;
        game.check(extreme_unicode.script_utf8_normalized > 0, format!("qa-extreme-scripts did not normalize UTF-8 script tokens: {extreme_unicode:?}"))?;

        let _: Session = game.ask(&MenuRequest::Start { country: Some(tur) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;

        // Snapshot baseline combat ability values before taking the decision or firing the event.
        let combat_keys = ["infantry_power", "cavalry_power", "artillery_power"];
        let before_mods = read_country_modifiers(game, tur, &combat_keys)?;

        // Verify the trailing decision after 30,000 mixed comments parsed, its 16-deep nested
        // and 80-branch non-short-circuiting allow trigger evaluated true, and taking it applies
        // both the first (#1) and last (#100) named modifiers.
        let decisions: Vec<Decision> = game.ask(&DecisionRequest::List {})?;
        let extreme_decision = decisions
            .iter()
            .find(|d| d.decision == EXTREME_DECISION_KEY)
            .ok_or_else(|| Stop::Failed(format!("TUR decision list missing {EXTREME_DECISION_KEY}")))?;
        game.check(extreme_decision.choice.can, format!("{EXTREME_DECISION_KEY} allow trigger evaluated false: {:?}", extreme_decision.choice.reasons))?;
        let () = game.ask(&DecisionRequest::Take { decision: EXTREME_DECISION_KEY.into() })?;
        let tur_after_decision = wait_for_named_modifiers(game, tur, &["qa_extreme_mod_1", "qa_extreme_mod_100"], &[], Duration::from_secs(5))?;
        game.check(
            country_has_named_modifier(&tur_after_decision, "qa_extreme_mod_1") && country_has_named_modifier(&tur_after_decision, "qa_extreme_mod_100"),
            format!("taking {EXTREME_DECISION_KEY} did not apply qa_extreme_mod_1 and qa_extreme_mod_100: {:?}", tur_after_decision.named_modifiers),
        )?;

        let expected_long_token = extreme_long_token();
        let q_extreme = fire_and_read_question(game, "event qa_extreme.1", EXTREME_LEGACY_TITLE_DECODED)?;
        game.check(
            q_extreme.title == EXTREME_LEGACY_TITLE_DECODED,
            format!("localisation/replace legacy escape title mismatch (expected {EXTREME_LEGACY_TITLE_DECODED:?}): {:?}", q_extreme.title),
        )?;
        game.check(
            q_extreme.description.contains("极端脚本事件：René·测试—…"),
            format!("BOM-less UTF-8 event description mismatch: {:?}", q_extreme.description),
        )?;
        let readback_long_token = q_extreme.options.get(1).map(|opt| opt.text.as_str());
        game.check(
            readback_long_token == Some(expected_long_token.as_str()),
            format!("506-byte quoted UTF-8/Win-1252 token readback mismatch: got {readback_long_token:?}, expected {expected_long_token:?}"),
        )?;
        answer_all_questions(game)?;

        // Answering qa_extreme.1 (option 0) queues 100 remove_country_modifier calls plus adding #50;
        // wait until #50 is present and both #1 and #100 have been removed.
        let tur_country = wait_for_named_modifiers(game, tur, &["qa_extreme_mod_50"], &["qa_extreme_mod_1", "qa_extreme_mod_100"], Duration::from_secs(5))?;
        let has_extreme_mod = country_has_named_modifier(&tur_country, "qa_extreme_mod_50");
        let removed_endpoints =
            !country_has_named_modifier(&tur_country, "qa_extreme_mod_1") && !country_has_named_modifier(&tur_country, "qa_extreme_mod_100");
        game.check(has_extreme_mod, format!("TUR missing qa_extreme_mod_50 after answering qa_extreme.1: {:?}", tur_country.named_modifiers))?;
        game.check(removed_endpoints, format!("qa_extreme.1 failed to remove qa_extreme_mod_1 and qa_extreme_mod_100: {:?}", tur_country.named_modifiers))?;

        let after_mods = read_country_modifiers(game, tur, &combat_keys)?;
        for expected_key in combat_keys {
            let before = before_mods.get(expected_key).copied();
            let after = after_mods.get(expected_key).copied();
            let delta = before.zip(after).map(|(b, a)| a - b);
            game.check(
                delta.is_some_and(|d| (d - 0.05).abs() < 1e-4),
                format!("TUR {expected_key} delta expected +0.05 from qa_extreme_mod_50, got before={before:?} after={after:?} delta={delta:?}"),
            )?;
        }
        let extreme_frame = visual::capture(game, Some(25))?;
        extreme_frame.assert_not_blank(game, "qa-extreme-scripts TUR frame")?;
        game.return_to_menu()?;
        // Stop the process before reading EU4's log files so nothing writes concurrently or holds handles.
        game.end();
        drop(extreme_dir);

        assert_phase_audit(game, "Phase 3 (qa-extreme-scripts)", &mark_extreme, &user, &[], &[EXTREME_MOD])?;
        let extreme_setup = read_game_log_lossy(&user, "setup.log")?;
        let loaded_comments_only = extreme_setup.contains("Decisions loaded decisions/qa_extreme_comments_only.txt' #0");
        let loaded_mixed_decision = extreme_setup.contains("Decisions loaded decisions/qa_extreme_mixed_comments_bom.txt' #1");
        let loaded_extreme_event = extreme_setup.contains("Events loaded events/qa_extreme_stress_event.txt' #1");
        game.check(loaded_comments_only, "setup.log missing 12k comment-only decision file (#0)")?;
        game.check(loaded_mixed_decision, "setup.log missing 30k mixed-comment BOM decision file (#1)")?;
        game.check(loaded_extreme_event, "setup.log missing qa_extreme_stress_event.txt (#1)")?;

        let extreme_err_issues: Vec<String> = find_mod_error_log_issues(&user, &[EXTREME_MOD, "qa_extreme", "lexer.cpp", "quoted string"])?
            .into_iter()
            .filter(|line| !is_expected_bomless_warning(line, "qa_extreme_base_l_english.yml"))
            .collect();
        game.check(extreme_err_issues.is_empty(), format!("qa-extreme-scripts produced EU4 error.log entries: {extreme_err_issues:?}"))?;
        let extreme_err_lines = count_non_teardown_error_log_lines(&user)?;
        game.check(extreme_err_lines < 200, format!("qa-extreme-scripts exploded EU4 error.log to {extreme_err_lines} non-teardown lines"))?;

        // Phase 4: Corrupt `dlc_load.json` must fall back cleanly without
        // skipping `unicode::plan` or crashing startup.
        let _ = fs::remove_file(&harmony_settings);
        game.set_harmony_setting("language", "\"simp_chinese\"")?;
        let dlc_load = user.path().join("dlc_load.json");
        let _restore_dlc_load = RestoreFileOnDrop { path: dlc_load.clone(), original: fs::read(&dlc_load).ok() };
        fs::write(&dlc_load, "{not valid json").map_err(|e| Stop::Failed(format!("write corrupt {}: {e}", dlc_load.display())))?;
        game.mods(Vec::new());
        game.preserve_dlc_load(true);
        let mark_corrupt = Mark::of(&user);
        game.restart()?;

        let corrupt_lines = mark_corrupt.messages(&user.core_log(), eu4_harmony_logging::CORE);
        let corrupt_logged = corrupt_lines.iter().any(|l| l.contains("mod discovery failed:"));
        let corrupt_unicode_planned = find_unicode_summary(&corrupt_lines).is_some();
        let corrupt_pages = corrupt_lines.iter().filter(|l| l.contains("fill: system page ")).count();
        game.check(corrupt_logged, "corrupt dlc_load.json did not log expected fallback warning")?;
        game.check(corrupt_unicode_planned, "corrupt dlc_load.json skipped unicode::plan summary")?;
        game.check(corrupt_pages > 0, "corrupt dlc_load.json skipped Unicode system font pages")?;
        let menu_frame = visual::capture_after_fade_in(game, Some(25), Duration::from_secs(6))?;
        menu_frame.assert_not_blank(game, "corrupt dlc_load.json main menu frame")?;
        game.end();
        assert_phase_audit(game, "Phase 4 (corrupt dlc_load.json)", &mark_corrupt, &user, &["mod discovery failed:"], &[])?;
        drop(_restore_dlc_load);

        *record = json!({
            "legacy": {
                "loc_legacy_escapes": legacy_unicode.loc_legacy_escapes,
                "script_legacy_escapes": legacy_unicode.script_legacy_escapes,
                "map_outline_preserved_under_dxt3": map_outline_preserved,
                "mng_title": q_han.title,
                "mng_body": q_han.description,
                "mjz_body": q_manchu.description,
            },
            "utf8": {
                "bomless_loc_files": utf8_unicode.bomless_loc_files,
                "script_boms_skipped": utf8_unicode.script_boms_skipped,
                "script_utf8_normalized": utf8_unicode.script_utf8_normalized,
                "mng_body": q_utf8_han.description,
                "mjz_body": q_utf8_manchu.description,
                "fra_body": q_utf8_fra.description,
                "error_log_lines": utf8_err_lines,
            },
            "extreme_scripts": {
                "comments_only_lines": EXTREME_COMMENTS_ONLY_LINES,
                "mixed_comment_lines": EXTREME_MIXED_COMMENT_LINES,
                "loaded_comments_only": loaded_comments_only,
                "loaded_mixed_decision": loaded_mixed_decision,
                "bomless_loc_files": extreme_unicode.bomless_loc_files,
                "loc_legacy_escapes": extreme_unicode.loc_legacy_escapes,
                "script_boms_skipped": extreme_unicode.script_boms_skipped,
                "script_utf8_normalized": extreme_unicode.script_utf8_normalized,
                "event_title": q_extreme.title,
                "modifier_applied": has_extreme_mod,
                "error_log_lines": extreme_err_lines,
            },
            "corrupt_dlc_load": {
                "fallback_logged": corrupt_logged,
                "system_pages": corrupt_pages,
            },
        });
        Ok(())
    }

    fn report(&self, record: &Value) -> Vec<String> {
        vec![
            "### CJK and community mod compatibility matrix".into(),
            String::new(),
            format!(
                "Legacy mod: {} YAML legacy escapes, {} script legacy escapes, DXT3 map_outline preserved: {}.",
                text(&record["legacy"]["loc_legacy_escapes"]),
                text(&record["legacy"]["script_legacy_escapes"]),
                text(&record["legacy"]["map_outline_preserved_under_dxt3"]),
            ),
            format!(
                "UTF-8 mod: {} BOM-less .yml wrapped, {} script UTF-8 BOMs skipped, {} UTF-8 tokens normalized, {} error.log lines.",
                text(&record["utf8"]["bomless_loc_files"]),
                text(&record["utf8"]["script_boms_skipped"]),
                text(&record["utf8"]["script_utf8_normalized"]),
                text(&record["utf8"]["error_log_lines"]),
            ),
            format!(
                "Extreme scripts mod: {} comment-only lines (#0: {}), {} mixed-comment BOM lines + decision (#1: {}), {} replace legacy escapes, modifier applied {}, {} error.log lines.",
                text(&record["extreme_scripts"]["comments_only_lines"]),
                text(&record["extreme_scripts"]["loaded_comments_only"]),
                text(&record["extreme_scripts"]["mixed_comment_lines"]),
                text(&record["extreme_scripts"]["loaded_mixed_decision"]),
                text(&record["extreme_scripts"]["loc_legacy_escapes"]),
                text(&record["extreme_scripts"]["modifier_applied"]),
                text(&record["extreme_scripts"]["error_log_lines"]),
            ),
            format!(
                "Corrupt dlc_load.json recovery: fallback logged {}, system font pages {}.",
                text(&record["corrupt_dlc_load"]["fallback_logged"]),
                text(&record["corrupt_dlc_load"]["system_pages"]),
            ),
        ]
    }
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(tag: &str) -> Played<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("eu4-harmony-{tag}-{}-{id}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path).map_err(|e| Stop::Failed(format!("clean {}: {e}", path.display())))?;
        }
        fs::create_dir_all(&path).map_err(|e| Stop::Failed(format!("mkdir {}: {e}", path.display())))?;
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_mod_file(root: &Path, rel: &str, bytes: &[u8]) -> Played<()> {
    let dst = root.join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| Stop::Failed(format!("mkdir {}: {e}", parent.display())))?;
    }
    fs::write(&dst, bytes).map_err(|e| Stop::Failed(format!("write {}: {e}", dst.display())))
}

/// Generates a synthetic extreme community-script stress mod covering:
/// - 12,000 consecutive `#` comment lines (0 tokens), reproducing Workshop mod
///   3291878149's stack-overflow pattern above the prior 4 MiB threshold;
/// - a UTF-8-BOM file with 30,000 consecutive `#`/`;`/`!` mixed comment lines
///   followed by a live `country_decisions` block whose `allow` evaluates a
///   16-deep nested trigger and an 80-branch non-short-circuiting `OR` trigger
///   and applies `qa_extreme_mod_1` and `qa_extreme_mod_100`;
/// - 100 `common/event_modifiers` entries in a UTF-8-BOM script file;
/// - a large event with 100 `remove_country_modifier` calls, a near-512-byte
///   (506-byte) quoted UTF-8/Win-1252 token placed in both `custom_tooltip` and
///   an unlocalized second option for exact runtime readback, and
///   `add_country_modifier = qa_extreme_mod_50`;
/// - BOM-less UTF-8 base localisation overridden by `localisation/replace/`
///   legacy three-byte escapes (including consecutive `0x10 0x10` bytes and
///   versionless entries with trailing spaces);
/// - non-ASCII `descriptor.mod` metadata for EU4 mod-loader coexistence.
fn build_extreme_scripts_mod(root: &Path) -> Played<()> {
    const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

    // 1. descriptor.mod with non-ASCII UTF-8 name and missing non-ASCII dependency.
    write_mod_file(
        root,
        "descriptor.mod",
        "version=\"1.0\"\nname=\"极端脚本压测\"\ndependencies={\n\t\"!不存在的前置\"\n}\nsupported_version=\"v1.37.*.*\"\n".as_bytes(),
    )?;

    // 2. 12,000-line comment-only decision file (0 non-comment lines).
    let mut comments_only = String::with_capacity(EXTREME_COMMENTS_ONLY_LINES * 28);
    for i in 0..EXTREME_COMMENTS_ONLY_LINES {
        let _ = writeln!(comments_only, "# commented_out_decision_line_{i}");
    }
    write_mod_file(root, "decisions/qa_extreme_comments_only.txt", comments_only.as_bytes())?;

    // 3. UTF-8 BOM + 30,000 mixed `#`/`;`/`!` comment lines + live decision at EOF.
    //    Its `allow` evaluates a 16-deep nested trigger and an 80-branch wide `OR`
    //    where branches 1..=79 are false for 1444 TUR before branch 80 passes.
    let mut mixed = Vec::with_capacity(EXTREME_MIXED_COMMENT_LINES * 24 + 8192);
    mixed.extend_from_slice(UTF8_BOM);
    let mut mixed_body = String::with_capacity(EXTREME_MIXED_COMMENT_LINES * 24 + 8192);
    for i in 0..EXTREME_MIXED_COMMENT_LINES {
        let prefix = match i % 3 {
            0 => '#',
            1 => ';',
            _ => '!',
        };
        let _ = writeln!(mixed_body, "{prefix} mixed_comment_{i}");
    }
    let _ = writeln!(mixed_body, "country_decisions = {{\n\t{EXTREME_DECISION_KEY} = {{\n\t\tpotential = {{ tag = TUR }}\n\t\tallow = {{");
    for depth in 0..EXTREME_NESTED_TRIGGER_DEPTH {
        let op = if depth % 2 == 0 { "AND" } else { "OR" };
        let _ = writeln!(mixed_body, "\t\t\t{op} = {{");
    }
    mixed_body.push_str("\t\t\ttag = TUR\n");
    for _ in 0..EXTREME_NESTED_TRIGGER_DEPTH {
        mixed_body.push_str("\t\t\t}\n");
    }
    mixed_body.push_str("\t\t\tOR = {\n");
    for i in 1..EXTREME_WIDE_TRIGGER_BRANCHES {
        let _ = writeln!(mixed_body, "\t\t\t\thas_country_modifier = qa_extreme_mod_{i}");
    }
    let _ = writeln!(mixed_body, "\t\t\t\tNOT = {{ has_country_modifier = qa_extreme_mod_{EXTREME_WIDE_TRIGGER_BRANCHES} }}");
    mixed_body.push_str(
        "\t\t\t}\n\
         \t\t}\n\
         \t\teffect = {\n\
         \t\t\tadd_country_modifier = { name = qa_extreme_mod_1 duration = 365 }\n\
         \t\t\tadd_country_modifier = { name = qa_extreme_mod_100 duration = 365 }\n\
         \t\t}\n\
         \t}\n\
         }\n",
    );
    mixed.extend_from_slice(mixed_body.as_bytes());
    write_mod_file(root, "decisions/qa_extreme_mixed_comments_bom.txt", &mixed)?;

    // 4. UTF-8 BOM + 100 `common/event_modifiers` entries.
    let mut modifiers = Vec::with_capacity(EXTREME_MODIFIER_COUNT * 96 + 3);
    modifiers.extend_from_slice(UTF8_BOM);
    let mut mod_body = String::with_capacity(EXTREME_MODIFIER_COUNT * 96);
    for i in 1..=EXTREME_MODIFIER_COUNT {
        let value = format!("{:.3}", i as f64 * 0.001);
        let _ = writeln!(mod_body, "qa_extreme_mod_{i} = {{ infantry_power = {value} cavalry_power = {value} artillery_power = {value} }}");
    }
    modifiers.extend_from_slice(mod_body.as_bytes());
    write_mod_file(root, "common/event_modifiers/qa_extreme_modifiers.txt", &modifiers)?;

    // 5. Large event: 100 `remove_country_modifier` calls + near-512-byte (506-byte) quoted
    //    UTF-8/Win-1252 token in both `custom_tooltip` and an unlocalized second option.
    let long_tooltip = extreme_long_token();
    debug_assert!((500..512).contains(&long_tooltip.len()), "got {}", long_tooltip.len());
    let mut event = String::with_capacity(32 * 1024);
    event.push_str(
        "namespace = qa_extreme\n\n\
         country_event = {\n\
         \tid = qa_extreme.1\n\
         \ttitle = qa_extreme.1.t\n\
         \tdesc = qa_extreme.1.d\n\
         \tpicture = MILITARY_CAMP_eventPicture\n\
         \tis_triggered_only = yes\n\n\
         \toption = {\n\
         \t\tname = qa_extreme.1.a\n",
    );
    let _ = writeln!(event, "\t\tcustom_tooltip = \"{long_tooltip}\"");
    for i in 1..=EXTREME_MODIFIER_COUNT {
        let _ = writeln!(event, "\t\tremove_country_modifier = qa_extreme_mod_{i}");
    }
    let _ = writeln!(
        event,
        "\t\tadd_country_modifier = {{\n\
         \t\t\tname = qa_extreme_mod_50\n\
         \t\t\tduration = 365\n\
         \t\t}}\n\
         \t}}\n\
         \toption = {{\n\
         \t\tname = \"{long_tooltip}\"\n\
         \t}}\n\
         }}"
    );
    write_mod_file(root, "events/qa_extreme_stress_event.txt", event.as_bytes())?;

    // 6. BOM-less UTF-8 base localisation (title will be overridden by localisation/replace/).
    write_mod_file(
        root,
        "localisation/qa_extreme_base_l_english.yml",
        "l_english:\n qa_extreme.1.t:0 \"BASE_SHOULD_BE_REPLACED\"\n qa_extreme.1.d:0 \"极端脚本事件：René·测试—…\"\n qa_extreme.1.a:0 \"确认\"\n".as_bytes(),
    )?;

    // 7. UTF-8 BOM localisation/replace/ file overriding qa_extreme.1.t and naming all 100 modifiers
    //    with legacy 52-era escapes, versionless keys, and trailing spaces (matching Workshop mod 3291878149).
    let mut replace_loc = Vec::with_capacity(EXTREME_MODIFIER_COUNT * 64 + 128);
    replace_loc.extend_from_slice(UTF8_BOM);
    replace_loc.extend_from_slice(b"l_english:\n qa_extreme.1.t: \"");
    replace_loc.extend_from_slice(EXTREME_LEGACY_TITLE_RAW);
    replace_loc.extend_from_slice(b"\" \n");
    for i in 1..=EXTREME_MODIFIER_COUNT {
        replace_loc.extend_from_slice(format!(" qa_extreme_mod_{i}: \"").as_bytes());
        replace_loc.extend_from_slice(EXTREME_LEGACY_TITLE_RAW);
        replace_loc.extend_from_slice(b"\" \n");
    }
    write_mod_file(root, "localisation/replace/qa_extreme_replace_l_english.yml", &replace_loc)?;
    Ok(())
}

struct RestoreFileOnDrop {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

impl Drop for RestoreFileOnDrop {
    fn drop(&mut self) {
        match &self.original {
            Some(bytes) => {
                let _ = fs::write(&self.path, bytes);
            }
            None => {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct UnicodeSummary {
    loc_kept: u64,
    loc_legacy_escapes: u64,
    bomless_loc_files: u64,
    script_boms_skipped: u64,
    script_legacy_escapes: u64,
    script_utf8_normalized: u64,
}

fn parse_unicode_summary(line: &str) -> Option<UnicodeSummary> {
    let rest = line.strip_prefix("unicode: ")?;
    Some(UnicodeSummary {
        loc_kept: extract_count_before(rest, " localisation entries kept")?,
        loc_legacy_escapes: extract_count_before(rest, " with legacy escapes")?,
        bomless_loc_files: extract_count_before(rest, " BOM-less UTF-8 files")?,
        script_boms_skipped: extract_count_before(rest, " script UTF-8 BOMs skipped")?,
        script_legacy_escapes: extract_count_before(rest, " tokens with legacy escapes")?,
        script_utf8_normalized: extract_count_before(rest, " UTF-8 tokens normalized")?,
    })
}

fn extract_count_before(haystack: &str, suffix: &str) -> Option<u64> {
    let idx = haystack.find(suffix)?;
    let prefix = haystack[..idx].trim_end();
    let digits = prefix.rsplit(|c: char| !c.is_ascii_digit()).next()?;
    digits.parse().ok()
}

fn find_unicode_summary(lines: &[String]) -> Option<UnicodeSummary> {
    lines.iter().rev().find_map(|l| parse_unicode_summary(l))
}

fn answer_all_questions(game: &mut Game) -> Played<()> {
    let questions: Vec<Question> = game.ask(&QuestionRequest::List {})?;
    for q in questions {
        if let Some(first) = q.options.first() {
            let () = game.ask(&QuestionRequest::Answer { question: q.id, option: first.option })?;
        }
    }
    Ok(())
}

fn fire_and_read_question(game: &mut Game, command: &str, expected_title: &str) -> Played<Question> {
    game.console(command)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let questions: Vec<Question> = game.ask(&QuestionRequest::List {})?;
        if let Some(found) = questions.iter().find(|q| q.title == expected_title).cloned() {
            return Ok(found);
        }
        if let Some(any) = questions.into_iter().last() {
            if Instant::now() >= deadline {
                return Ok(any);
            }
        } else if Instant::now() >= deadline {
            return Err(Stop::Failed(format!("command {command:?} produced no event question within 15 s")));
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

fn country_has_named_modifier(country: &Country, key: &str) -> bool {
    country.named_modifiers.as_deref().is_some_and(|mods| mods.iter().any(|m| m.key == key))
}

fn wait_for_named_modifiers(game: &mut Game, country: CountryTag, required: &[&str], absent: &[&str], timeout: Duration) -> Played<Country> {
    let deadline = Instant::now() + timeout;
    loop {
        let state: Country = game.ask(&CountryRequest::Get { country })?;
        let has_all_required = required.iter().all(|k| country_has_named_modifier(&state, k));
        let lacks_all_absent = absent.iter().all(|k| !country_has_named_modifier(&state, k));
        if (has_all_required && lacks_all_absent) || Instant::now() >= deadline {
            return Ok(state);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn read_country_modifiers(game: &mut Game, country: CountryTag, keys: &[&str]) -> Played<std::collections::HashMap<String, f64>> {
    let mods: Modifiers = game.ask(&CountryRequest::Modifiers { country, keys: Words(keys.iter().map(|k| (*k).into()).collect()) })?;
    Ok(mods.values.unwrap_or_default().into_iter().map(|v| (v.modifier, v.value)).collect())
}

fn assert_phase_audit(
    game: &Game,
    phase: &str,
    mark: &Mark,
    user: &eu4_harmony_folders::UserFolder,
    expected_framework: &[&str],
    loaded_mods: &[&str],
) -> Played<()> {
    let mod_names: Vec<String> = loaded_mods.iter().map(|m| (*m).to_string()).collect();
    let audit = mark.audit(user, expected_framework, &mod_names);
    game.check(audit.framework_issues.is_empty(), format!("{phase} produced unexpected framework log issues: {:?}", audit.framework_issues))?;
    game.check(audit.game_error_issues.is_empty(), format!("{phase} produced unexpected EU4 error.log issues: {:?}", audit.game_error_issues))?;
    Ok(())
}

/// Read an EU4 game log (`setup.log`, `error.log`) lossily: EU4 writes these
/// logs in Windows-1252, so strict UTF-8 `fs::read_to_string` fails on European
/// accented names (e.g. `Skåne`, `Lüneburg`). Fails closed if the log file is
/// missing or unreadable.
fn read_game_log_lossy(user: &eu4_harmony_folders::UserFolder, file: &str) -> Played<String> {
    let path = user.path().join("logs").join(file);
    let bytes = fs::read(&path).map_err(|e| Stop::Failed(format!("read {}: {e}", path.display())))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn is_expected_bomless_warning(line: &str, filename: &str) -> bool {
    line.contains("[localize.cpp:540]") && line.contains(filename) && line.contains("utf-8-bom")
}

/// Count `logs/error.log` lines excluding vanilla EU4's per-country rebel
/// teardown chatter (`[rebelfaction.cpp:2239]`), which always emits ~800 lines
/// on `return_to_menu`.
fn count_non_teardown_error_log_lines(user: &eu4_harmony_folders::UserFolder) -> Played<usize> {
    Ok(read_game_log_lossy(user, "error.log")?.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with("[rebelfaction.cpp:2239]:")).count())
}

fn find_mod_error_log_issues(user: &eu4_harmony_folders::UserFolder, needles: &[&str]) -> Played<Vec<String>> {
    let text = read_game_log_lossy(user, "error.log")?;
    let lowers: Vec<String> = needles.iter().map(|n| n.to_ascii_lowercase()).collect();
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            !line.is_empty() && lowers.iter().any(|n| lower.contains(n))
        })
        .map(String::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unicode_startup_summary_line() {
        let line = "unicode: 126772 localisation entries kept (124399 with legacy escapes, 2 BOM-less UTF-8 files, 0 left to the game); 300 font glyphs above 0xFF (12 duplicates), kept as 4 shared sets of 288 in all; 5756 script UTF-8 BOMs skipped, 229713 tokens with legacy escapes, 2364 UTF-8 tokens normalized";
        assert_eq!(
            parse_unicode_summary(line),
            Some(UnicodeSummary {
                loc_kept: 126772,
                loc_legacy_escapes: 124399,
                bomless_loc_files: 2,
                script_boms_skipped: 5756,
                script_legacy_escapes: 229713,
                script_utf8_normalized: 2364,
            })
        );
        assert_eq!(parse_unicode_summary("unrelated log line"), None);
    }

    #[test]
    fn builds_extreme_scripts_mod_with_expected_stress_payloads() {
        let dir = TempDirGuard::create("unit-extreme").unwrap();
        let mod_root = dir.path.join(EXTREME_MOD);
        build_extreme_scripts_mod(&mod_root).unwrap();

        let comments_only = fs::read_to_string(mod_root.join("decisions/qa_extreme_comments_only.txt")).unwrap();
        assert_eq!(comments_only.lines().count(), EXTREME_COMMENTS_ONLY_LINES);
        assert!(comments_only.lines().all(|l| l.starts_with('#')));

        let mixed = fs::read(mod_root.join("decisions/qa_extreme_mixed_comments_bom.txt")).unwrap();
        assert!(mixed.starts_with(b"\xef\xbb\xbf"));
        let mixed_text = std::str::from_utf8(&mixed[3..]).unwrap();
        assert!(mixed_text.contains("qa_extreme_after_comments_decision"));
        assert!(mixed_text.lines().count() > EXTREME_MIXED_COMMENT_LINES);

        let event = fs::read_to_string(mod_root.join("events/qa_extreme_stress_event.txt")).unwrap();
        let tooltip_line = event.lines().find(|l| l.contains("custom_tooltip = \"")).unwrap();
        let quoted = tooltip_line.split('"').nth(1).unwrap();
        assert!((500..512).contains(&quoted.len()), "expected near-512-byte quoted token (500..512), got {}", quoted.len());
        assert_eq!(quoted, extreme_long_token());
        assert!(event.contains(&format!("name = \"{quoted}\"")));

        let base_loc = fs::read(mod_root.join("localisation/qa_extreme_base_l_english.yml")).unwrap();
        assert!(!base_loc.starts_with(b"\xef\xbb\xbf"), "base localisation must be BOM-less UTF-8");
        let replace_loc = fs::read(mod_root.join("localisation/replace/qa_extreme_replace_l_english.yml")).unwrap();
        assert!(replace_loc.starts_with(b"\xef\xbb\xbf"));
        assert!(replace_loc.windows(EXTREME_LEGACY_TITLE_RAW.len()).any(|w| w == EXTREME_LEGACY_TITLE_RAW));
    }

    #[test]
    fn game_log_helpers_decode_win1252_and_fail_closed_on_missing_file() {
        let dir = TempDirGuard::create("unit-logs").unwrap();
        let user = eu4_harmony_folders::UserFolder::new(&dir.path);
        assert!(read_game_log_lossy(&user, "error.log").is_err(), "missing error.log must fail closed");

        fs::create_dir_all(user.path().join("logs")).unwrap();
        // Raw Windows-1252 bytes: Skåne (0xE5) and Lüneburg (0xFC).
        let mut raw = Vec::new();
        raw.extend_from_slice(b"[localize.cpp:540]: Localization file 'localisation/qa_extreme_base_l_english.yml' should be in in utf-8-bom encoding\n");
        raw.extend_from_slice(b"[rebelfaction.cpp:2239]: Rebel Faction type 'Noble' in L\xfcneburg was deleted!\n");
        raw.extend_from_slice(b"[lexer.cpp:440]: Location: Sk\xe5ne(1): Quoted string longer than max length (512)\n");
        fs::write(user.path().join("logs").join("error.log"), &raw).unwrap();

        let text = read_game_log_lossy(&user, "error.log").unwrap();
        assert!(text.contains("qa_extreme_base_l_english.yml"));
        assert!(text.contains("[lexer.cpp:440]"));
        assert_eq!(count_non_teardown_error_log_lines(&user).unwrap(), 2);

        let raw_issues = find_mod_error_log_issues(&user, &["qa_extreme", "lexer.cpp"]).unwrap();
        assert_eq!(raw_issues.len(), 2);
        let filtered: Vec<_> = raw_issues.into_iter().filter(|l| !is_expected_bomless_warning(l, "qa_extreme_base_l_english.yml")).collect();
        assert_eq!(filtered.len(), 1);
        assert!(filtered[0].contains("[lexer.cpp:440]"));
    }
}
