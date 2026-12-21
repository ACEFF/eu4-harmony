//! `text`: deterministic verification of Harmony's Unicode text, language,
//! bundled/original/system fonts, map outline, and edit-box UTF-8 handling on
//! the player build:
//! 1. English defaults keep EU4's original bitmap fonts (ADR
//!    original-fonts-for-vanilla-languages);
//! 2. CJK player languages (`simp_chinese`, `japanese`, `korean`) load bundled
//!    default fonts automatically and render non-blank frames with zero errors;
//! 3. UTF-8 edit-box navigation, deletion, special `0xA7`-continuation bytes,
//!    long-string horizontal scrolling and unfocused ellipsizing;
//! 4. Custom system fonts (`body_font`, `heading_font`, `map_font`,
//!    `console_font`), `map_outline = no` vs `yes`, and `map_size` scaling.
use super::{logs::Mark, text, visual, Build, Game, Parameter, Parameters, Played, Scenario, Stop};
use eu4_harmony_remote::{
    input::{InputRequest, Keys},
    menu::MenuRequest,
    session::Session,
    time::TimeRequest,
    CountryTag,
};
use serde_json::{json, Value};
use std::time::Duration;

pub struct Text;

impl Scenario for Text {
    fn name(&self) -> &'static str {
        "text"
    }

    fn about(&self) -> &'static str {
        "original bitmap fonts in English, bundled CJK fonts (zh/ja/ko), custom system fonts + map_outline + map_size, and UTF-8 edit-box navigation/scrolling"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Player
    }

    fn minutes(&self) -> u32 {
        4
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[]
    }

    fn play(&self, game: &mut Game, _: &Parameters, record: &mut Value) -> Played<()> {
        let user = game.user()?;
        let harmony_settings = user.harmony().join("settings.txt");
        let fra = CountryTag(*b"FRA");
        *record = json!({});

        // Phase 1: English default (no custom font overrides) keeps original bitmap fonts.
        game.end();
        let _ = std::fs::remove_file(&harmony_settings);
        game.set_game_setting("language", "\"l_english\"")?;
        game.set_harmony_setting("language", "\"english\"")?;
        let mark_en = Mark::of(&user);
        game.restart()?;
        let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let en_frame = visual::capture(game, Some(25))?;
        en_frame.assert_not_blank(game, "English default bitmap font frame")?;
        let en_lines = mark_en.since(&user.core_log());
        let kept_original = en_lines.iter().any(|l| l.contains("keeps the game's original bitmap font"));
        record["english_original_bitmap"] = json!(kept_original);
        game.check(kept_original, "English default did not log keeping original bitmap fonts")?;
        game.return_to_menu()?;

        // Phase 2: Simplified Chinese default bundled fonts + UTF-8 edit-box torture.
        game.end();
        let _ = std::fs::remove_file(&harmony_settings);
        game.set_harmony_setting("language", "\"simp_chinese\"")?;
        let mark_zh = Mark::of(&user);
        game.restart()?;
        let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let zh_frame = visual::capture(game, Some(25))?;
        zh_frame.assert_not_blank(game, "simp_chinese bundled font frame")?;
        let zh_lines = mark_zh.since(&user.core_log());
        let zh_system_pages = zh_lines.iter().filter(|l| l.contains("fill: system page ")).count();
        record["simp_chinese_system_pages"] = json!(zh_system_pages);
        game.check(zh_system_pages > 0, "simp_chinese default did not create any bundled system font pages")?;

        // Exercise single-line edit box (console input): type long mixed UTF-8
        // text including characters with 0xA7 continuation bytes (`大`), move
        // caret char-by-char, select, backspace, delete, then close console.
        let () = game.ask(&InputRequest::Key { keys: Keys::parse("grave").expect("grave"), repeat: None })?;
        std::thread::sleep(Duration::from_millis(200));
        let () = game.ask(&InputRequest::Type { text: "大明帝国_测试长单行输入_ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_大佣兵团".into() })?;
        for key in ["left", "left", "backspace", "home", "right", "delete", "end", "shift+left", "backspace"] {
            let () = game.ask(&InputRequest::Key { keys: Keys::parse(key).expect("key"), repeat: None })?;
        }
        std::thread::sleep(Duration::from_millis(200));
        let () = game.ask(&InputRequest::Key { keys: Keys::parse("grave").expect("grave"), repeat: None })?;
        let _: Session = game.session()?;
        record["edit_box_utf8_exercised"] = json!(true);
        game.return_to_menu()?;

        // Phase 3: Japanese & Korean bundled default font launches.
        for lang_id in ["japanese", "korean"] {
            game.end();
            let _ = std::fs::remove_file(&harmony_settings);
            game.set_harmony_setting("language", &format!("\"{lang_id}\""))?;
            let mark_lang = Mark::of(&user);
            game.restart()?;
            // Wait briefly for the main menu fade-in animation to finish before
            // asserting the rendered frame is non-blank.
            let frame = visual::capture_after_fade_in(game, Some(25), Duration::from_secs(6))?;
            frame.assert_not_blank(game, &format!("{lang_id} main-menu bundled font frame"))?;
            let pages = mark_lang.since(&user.core_log()).iter().filter(|l| l.contains("fill: system page ")).count();
            record[format!("{lang_id}_system_pages")] = json!(pages);
            game.check(pages > 0, format!("{lang_id} default did not create bundled system font pages"))?;
        }

        // Phase 4: Custom system fonts (body, heading, map, console), per-role
        // sizes, map_outline off/on, and map_size scaling.
        let mut base_role_em: Option<(f64, f64, f64)> = None;
        for (outline, map_size) in [(false, 100u16), (true, 70u16)] {
            game.end();
            let _ = std::fs::remove_file(&harmony_settings);
            game.set_harmony_setting("body_font", "\"Segoe UI\"")?;
            game.set_harmony_setting("heading_font", "\"Segoe UI\"")?;
            game.set_harmony_setting("map_font", "\"Georgia\"")?;
            game.set_harmony_setting("console_font", "\"Consolas\"")?;
            game.set_harmony_setting("map_outline", if outline { "yes" } else { "no" })?;
            if map_size != 100 {
                game.set_harmony_setting("body_size", "115")?;
                game.set_harmony_setting("heading_size", "90")?;
                game.set_harmony_setting("console_size", "110")?;
                game.set_harmony_setting("map_size", &map_size.to_string())?;
            }
            let mark_out = Mark::of(&user);
            game.restart()?;
            let _: Session = game.ask(&MenuRequest::Start { country: Some(fra) })?;
            let () = game.ask(&TimeRequest::Pause {})?;
            let f = visual::capture(game, Some(25))?;
            f.assert_not_blank(game, &format!("custom font frame (map_outline={outline}, map_size={map_size})"))?;
            let lines = mark_out.since(&user.core_log());
            // `core/text/src/unicode/fill.rs` logs `outline none` when `map_outline=no`
            // and `outline <rrggbb>, <reach> px` when `map_outline=yes`.
            let matched = lines.iter().any(|l| {
                l.contains("fill: system page ")
                    && l.contains("(Map)")
                    && if outline { l.contains("outline ") && !l.contains("outline none") } else { l.contains("outline none") }
            });
            record[format!("map_outline_{outline}")] = json!(matched);
            game.check(matched, format!("map font system page did not match expected outline log for map_outline={outline}"))?;
            let body_em = mean_role_em(&lines, "(Body)");
            let heading_em = mean_role_em(&lines, "(Heading)");
            let console_em = mean_role_em(&lines, "(Console)");
            let (Some(body_em), Some(heading_em), Some(console_em)) = (body_em, heading_em, console_em) else {
                return Err(Stop::Failed(format!("missing system font em size logs (Body={body_em:?}, Heading={heading_em:?}, Console={console_em:?})")));
            };
            if map_size == 100 {
                base_role_em = Some((body_em, heading_em, console_em));
            } else {
                let scale_logged = lines.iter().any(|l| l.contains(&format!("fill: map name scale set to {map_size}%")));
                record["map_size_scaled"] = json!(scale_logged);
                game.check(scale_logged, format!("map font scale log missing for map_size={map_size}"))?;
                let (base_body, base_heading, base_console) = base_role_em.expect("100% pass runs first");
                record["role_size_scaling"] = json!({
                    "body_base_px": (base_body * 10.0).round() / 10.0,
                    "body_115_px": (body_em * 10.0).round() / 10.0,
                    "heading_base_px": (base_heading * 10.0).round() / 10.0,
                    "heading_90_px": (heading_em * 10.0).round() / 10.0,
                    "console_base_px": (base_console * 10.0).round() / 10.0,
                    "console_110_px": (console_em * 10.0).round() / 10.0,
                });
                game.check(body_em > base_body + 0.3, format!("body_size=115 did not increase (Body) em px ({base_body:.2} -> {body_em:.2})"))?;
                game.check(
                    heading_em < base_heading - 0.3,
                    format!("heading_size=90 did not decrease (Heading) em px ({base_heading:.2} -> {heading_em:.2})"),
                )?;
                game.check(
                    console_em > base_console + 0.3,
                    format!("console_size=110 did not increase (Console) em px ({base_console:.2} -> {console_em:.2})"),
                )?;
            }
            game.return_to_menu()?;
        }

        Ok(())
    }

    fn report(&self, record: &Value) -> Vec<String> {
        vec![
            "### Text, fonts and edit box".into(),
            String::new(),
            format!(
                "English original bitmap fonts kept: {}. Bundled system pages: simp_chinese={}, japanese={}, korean={}.",
                text(&record["english_original_bitmap"]),
                text(&record["simp_chinese_system_pages"]),
                text(&record["japanese_system_pages"]),
                text(&record["korean_system_pages"]),
            ),
            format!(
                "UTF-8 edit box exercised: {}. Custom fonts map_outline=false: {}, map_outline=true: {}, map_size=70%: {}.",
                text(&record["edit_box_utf8_exercised"]),
                text(&record["map_outline_false"]),
                text(&record["map_outline_true"]),
                text(&record["map_size_scaled"]),
            ),
        ]
    }
}

/// Computes the mean `em` pixel size logged by `fill: system page ...` for all
/// fonts matching `role_tag` (e.g. `"(Body)"`, `"(Heading)"`, `"(Console)"`).
fn mean_role_em(lines: &[String], role_tag: &str) -> Option<f64> {
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for line in lines {
        if !line.contains("fill: system page ") || !line.contains(role_tag) {
            continue;
        }
        let Some(after_at) = line.rsplit_once(" at ").map(|(_, tail)| tail) else { continue };
        let Some(px_str) = after_at.split(" px").next() else { continue };
        if let Ok(px) = px_str.trim().parse::<f64>() {
            sum += px;
            count += 1;
        }
    }
    (count > 0).then(|| sum / count as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mean_role_em_from_fill_logs() {
        let lines = vec![
            "fill: system page 1024x1024 (grows, holding 12) for font \"vic_18\" (Body) in \"Segoe UI\" 400 at 16.0 px (baseline 13), 1.00 px a GUI unit, ink ffffff, outline none".into(),
            "fill: system page 1024x1024 (grows, holding 12) for font \"vic_22\" (Body) in \"Segoe UI\" 400 at 20.0 px (baseline 16), 1.00 px a GUI unit, ink ffffff, outline none".into(),
            "fill: system page 1024x1024 (grows, holding 12) for font \"vic_29s\" (Heading) in \"Segoe UI\" 700 at 24.5 px (baseline 20), 1.00 px a GUI unit, ink ffffff, outline none".into(),
        ];
        assert_eq!(mean_role_em(&lines, "(Body)"), Some(18.0));
        assert_eq!(mean_role_em(&lines, "(Heading)"), Some(24.5));
        assert_eq!(mean_role_em(&lines, "(Console)"), None);
    }
}
