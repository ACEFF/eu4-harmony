//! `quarantine`: use-after-free gate for all native repairs (`core/repairs/src/`)
//! on the developer build with `[heap-census] enabled = true` and
//! `memory.quarantine` enabled.
//!
//! Exercises session resets, in-game loads, `province_view` state-tab header
//! hiding (verified directly on the live `CEditBox`/`CTextBox` controls via
//! `native_ui.window`), `supporters` subject teardown, and reformation-center
//! replacement while every block freed by a repair is poisoned with `0xdd` and
//! periodically checked for post-free writes. Any UAF read faults immediately;
//! any UAF write fails `written.is_empty()`.
use super::{game::read_setting, logs::Mark, Build, Game, Parameter, Parameters, Played, Stop, TypedScenario};
use eu4_harmony_remote::{
    camera::{Camera, CameraRequest},
    framework_ui::{FrameworkUiRequest, UiState},
    input::{Button, InputRequest, Keys},
    memory::{MemoryRequest, Quarantine as QuarantineReport},
    menu::MenuRequest,
    native_ui::{NativeUiRequest, NativeWindowState},
    questions::{Question, QuestionRequest},
    session::Session,
    time::TimeRequest,
    CountryTag, ProvinceId,
};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct QuarantineRepairEntry {
    repair: String,
    blocks: u64,
    bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct QuarantineRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocks_remaining: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocks_recycled: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_kept_blocks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    repairs: Vec<QuarantineRepairEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    written: Vec<eu4_harmony_remote::memory::Written>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    province_view_header_controls_verified: Option<bool>,
}

pub struct Quarantine;

impl TypedScenario for Quarantine {
    type Record = QuarantineRecord;
    fn name(&self) -> &'static str {
        "quarantine"
    }

    fn about(&self) -> &'static str {
        "repairs UAF gate: poisons blocks freed by native repairs with 0xdd across session resets and targeted repairs, asserting zero post-free writes"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Dev
    }

    fn options(&self, _: &Parameters) -> Option<String> {
        Some("[heap-census]\nenabled = true\n".into())
    }

    fn minutes(&self) -> u32 {
        4
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[
            Parameter { name: "first_save", default: "test-regular-1444", about: "first save loaded under quarantine" },
            Parameter { name: "second_save", default: "test-中文-1444", about: "second save loaded in-game under quarantine" },
        ]
    }

    fn saves(&self, parameters: &Parameters) -> Vec<String> {
        vec![parameters.text("first_save"), parameters.text("second_save")]
    }

    fn mods(&self, _: &Parameters) -> Vec<PathBuf> {
        vec![crate::repo().join("xtask/src/scenario/mods/qa-repairs")]
    }

    fn play_record(&self, game: &mut Game, parameters: &Parameters, record: &mut QuarantineRecord) -> Played<()> {
        let first = crate::saves::save_name(&parameters.text("first_save"));
        let second = crate::saves::save_name(&parameters.text("second_save"));

        let armed: QuarantineReport = game.ask(&MemoryRequest::Quarantine { on: Some(true) })?;
        game.check(armed.on, "memory.quarantine failed to turn on")?;

        // 1. Session transitions + world resets under quarantine.
        let _: Session = game.ask(&MenuRequest::Load { save: first })?;
        game.run(10)?;
        let _: Session = game.ask(&MenuRequest::Load { save: second })?;
        game.run(10)?;
        game.return_to_menu()?;

        // 2. Targeted gameplay repairs under quarantine: `province_view` state
        // tab header hiding + `supporters` teardown (Orleans with 3
        // independence supporters released) + reformation center.
        let user = game.user()?;
        let _: Session = game.ask(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_questions(game)?;
        verify_province_view_state_tab(game, &user)?;
        game.console("event qa_repairs.4")?;
        std::thread::sleep(Duration::from_millis(250));
        answer_questions(game)?;
        game.run(15)?;
        let _ = game.autosave_and_load()?;
        game.run(10)?;
        game.return_to_menu()?;

        // 3. One more fresh session & return so deferred `waiting` repair frees
        // settle and are checked by the quarantine scanner.
        let _: Session = game.ask(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) })?;
        game.run(5)?;
        game.return_to_menu()?;
        std::thread::sleep(Duration::from_secs(3));

        let final_report: QuarantineReport = game.ask(&MemoryRequest::Quarantine { on: Some(false) })?;
        let total_kept = final_report.blocks + final_report.freed;
        *record = QuarantineRecord {
            checks: Some(final_report.checks),
            blocks_remaining: Some(final_report.blocks),
            blocks_recycled: Some(final_report.freed),
            total_kept_blocks: Some(total_kept),
            bytes: Some(final_report.bytes),
            repairs: final_report.repairs.iter().map(|r| QuarantineRepairEntry { repair: r.repair.clone(), blocks: r.blocks, bytes: r.bytes }).collect(),
            written: final_report.written.clone(),
            province_view_header_controls_verified: Some(true),
        };

        game.check(final_report.checks > 0, "quarantine performed zero pattern scans")?;
        game.check(total_kept > 0 && !final_report.repairs.is_empty(), format!("quarantine captured zero blocks from repairs: {final_report:?}"))?;
        game.check(final_report.written.is_empty(), format!("use-after-free writes detected on quarantined repair blocks: {:?}", final_report.written))
    }

    fn report_record(&self, record: &QuarantineRecord) -> Vec<String> {
        if record.checks.is_none() && record.total_kept_blocks.is_none() && record.repairs.is_empty() && record.written.is_empty() {
            return Vec::new();
        }
        vec![
            "### Repairs UAF quarantine".into(),
            String::new(),
            format!(
                "Scans: {}. Quarantined blocks: {} across {} repair(s). Post-free writes (UAF): {}. Province-view header controls verified: {}.",
                record.checks.unwrap_or_default(),
                record.total_kept_blocks.unwrap_or_default(),
                record.repairs.len(),
                record.written.len(),
                record.province_view_header_controls_verified.unwrap_or(false),
            ),
        ]
    }
}

fn answer_questions(game: &mut Game) -> Played<()> {
    let questions: Vec<Question> = game.ask(&QuestionRequest::List {})?;
    for q in questions {
        if let Some(first) = q.options.first() {
            let () = game.ask(&QuestionRequest::Answer { question: q.id, option: first.option })?;
        }
    }
    Ok(())
}

const PROVINCE_HEADER_CONTROLS: &str = "provincename,capitalname,area_name,region_name";

fn wait_native_window(
    game: &mut Game,
    window: &str,
    subwindow: Option<&str>,
    controls: Option<&str>,
    timeout: Duration,
    what: &str,
    pred: impl Fn(&NativeWindowState) -> bool,
) -> Played<NativeWindowState> {
    let deadline = Instant::now() + timeout;
    let req = NativeUiRequest::Window { window: window.into(), subwindow: subwindow.map(str::to_owned), controls: controls.map(str::to_owned) };
    let mut last = None;
    while Instant::now() < deadline {
        let state: NativeWindowState = game.ask(&req)?;
        if pred(&state) {
            return Ok(state);
        }
        last = Some(state);
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(Stop::Failed(format!("timed out waiting for {what}; last state: {last:?}")))
}

fn assert_header_visibility(game: &Game, state: &NativeWindowState, expected_visible: bool, phase: &str) -> Played<()> {
    game.check(state.found, format!("{phase}: top_section_window not found"))?;
    game.check(state.controls.len() == 4, format!("{phase}: expected 4 header controls, got {:?}", state.controls))?;
    for c in &state.controls {
        game.check(c.kind != "missing", format!("{phase}: control {} missing", c.name))?;
        game.check(c.visible == expected_visible, format!("{phase}: control {} ({}) expected visible={expected_visible}, got {}", c.name, c.kind, c.visible))?;
        if !expected_visible && c.kind == "edit_box" {
            game.check(c.focused == Some(false), format!("{phase}: hidden edit box {} still focused ({:?})", c.name, c.focused))?;
        }
    }
    Ok(())
}

/// Verifies `repairs/province_view.rs` by directly reading the live
/// `CEditBox`/`CTextBox` visibility and focus flags on `top_section_window`
/// across province-tab <-> state-tab transitions.
fn verify_province_view_state_tab(game: &mut Game, user: &eu4_harmony_folders::UserFolder) -> Played<()> {
    let mark = Mark::of(user);
    let ui_scale =
        read_setting(&user.path().join("settings.txt"), "game_ui_scale").and_then(|s| s.parse::<f64>().ok()).filter(|&s| s > 0.25 && s <= 4.0).unwrap_or(1.0);
    let ui: UiState = game.ask(&FrameworkUiRequest::State {})?;
    let cx = f64::from(ui.width) / 2.0;
    let cy = f64::from(ui.height) / 2.0;

    let _: Camera = game.ask(&CameraRequest::LookAt { province: Some(ProvinceId(203)), x: None, y: None, glide: Some(false) })?;
    let _: Camera = game.ask(&CameraRequest::Zoom { height: 220 })?;
    std::thread::sleep(Duration::from_millis(250));
    // Dismiss `startup_screen` (`close_button` centered at `(cx, cy + 340 * ui_scale)`),
    // then click the centered province (Lyonnais, 203) to open `provinceview`.
    let () = game.ask(&InputRequest::Click {
        x: cx.round() as u32,
        y: (cy + 340.0 * ui_scale).round().min(f64::from(ui.height - 1.0)) as u32,
        button: Some(Button::Left),
        count: None,
        modifiers: None,
        scale: None,
    })?;
    std::thread::sleep(Duration::from_millis(250));
    let () =
        game.ask(&InputRequest::Click { x: cx.round() as u32, y: cy.round() as u32, button: Some(Button::Left), count: None, modifiers: None, scale: None })?;
    let _ = wait_native_window(game, "provinceview", None, None, Duration::from_secs(5), "provinceview open", |s| s.found && s.open)?;

    let state_closed: NativeWindowState =
        game.ask(&NativeUiRequest::Window { window: "provinceview".into(), subwindow: Some("state_window".into()), controls: None })?;
    game.check(state_closed.found && !state_closed.open, format!("expected state_window closed initially, got {state_closed:?}"))?;
    let header_open: NativeWindowState = game.ask(&NativeUiRequest::Window {
        window: "provinceview".into(),
        subwindow: Some("top_section_window".into()),
        controls: Some(PROVINCE_HEADER_CONTROLS.into()),
    })?;
    assert_header_visibility(game, &header_open, true, "province tab open")?;

    // Switch to the state tab (`s`): all four header controls must be hidden and unfocused.
    let key_s = Keys::parse("s").expect("s");
    let () = game.ask(&InputRequest::Key { keys: key_s.clone(), repeat: None })?;
    let _ = wait_native_window(game, "provinceview", Some("state_window"), None, Duration::from_secs(5), "state_window open", |s| s.found && s.open)?;
    let header_hidden: NativeWindowState = game.ask(&NativeUiRequest::Window {
        window: "provinceview".into(),
        subwindow: Some("top_section_window".into()),
        controls: Some(PROVINCE_HEADER_CONTROLS.into()),
    })?;
    assert_header_visibility(game, &header_hidden, false, "state tab open")?;

    // Switch back to the province tab (`s`): all four header controls must be restored.
    let () = game.ask(&InputRequest::Key { keys: key_s, repeat: None })?;
    let _ = wait_native_window(game, "provinceview", Some("state_window"), None, Duration::from_secs(5), "state_window closed", |s| s.found && !s.open)?;
    let header_restored: NativeWindowState = game.ask(&NativeUiRequest::Window {
        window: "provinceview".into(),
        subwindow: Some("top_section_window".into()),
        controls: Some(PROVINCE_HEADER_CONTROLS.into()),
    })?;
    assert_header_visibility(game, &header_restored, true, "province tab restored")?;

    let () = game.ask(&InputRequest::Key { keys: Keys::parse("escape").expect("escape"), repeat: None })?;
    let _ = wait_native_window(game, "provinceview", None, None, Duration::from_secs(5), "provinceview close", |s| !s.open)?;
    let pv_err = mark.since(&user.core_log()).iter().any(|l| l.contains("repair: province view"));
    game.check(!pv_err, "province_view repair logged an error during state-tab toggle")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_quarantine_record_serializes_empty_and_produces_no_markdown() {
        let empty = QuarantineRecord::default();
        assert_eq!(serde_json::to_value(&empty).unwrap(), json!({}));
        assert!(Quarantine.report_record(&empty).is_empty());

        let populated = QuarantineRecord {
            checks: Some(12),
            blocks_remaining: Some(3),
            blocks_recycled: Some(9),
            total_kept_blocks: Some(12),
            bytes: Some(4096),
            repairs: vec![QuarantineRepairEntry { repair: "supporters".into(), blocks: 12, bytes: 4096 }],
            written: Vec::new(),
            province_view_header_controls_verified: Some(true),
        };
        let md = Quarantine.report_record(&populated).join("\n");
        assert!(md.contains("Scans: 12.") && md.contains("across 1 repair(s)") && md.contains("verified: true."), "{md}");
    }
}
