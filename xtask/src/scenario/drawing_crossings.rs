//! `drawing-crossings`: two-phase rendering-concurrency crossing audit driven
//! by the `qa-drawing-crossings` test mod (rare map/visual mutations executed
//! inside `CWorld::DailyUpdate`, including `0 -> 1 -> 0` canal rebuilds,
//! monument tiers, buildings, centers of trade, reformation centers, capital
//! relocation, province ceding, and devastation):
//!
//! 1. **Concurrent phase (`[crossings] log-renderer-fallbacks = true`)**:
//!    runs speed-5 single-player simulation alongside L1 main-thread drawing
//!    and fails deterministically on any unallowlisted simulation-thread call
//!    that reaches `RENDERER_TABLE` / `BeginScene` without already holding the
//!    presentation lock (or drops a mesh object without the lock), even if no
//!    crash happened to occur during the race window. Also verifies that
//!    `0x78f040` (canal map graphics update) actually executed under
//!    concurrency.
//! 2. **Full day-crossing scan (`[crossings] enabled = true`)**:
//!    restarts with the page-protection crossing scanner enabled across the
//!    same scripted day mutations and resolves every reported `crossing:` call
//!    stack against `eu4.exe`'s `.pdata` unwind table, failing if any stack
//!    entering graphics/UI code lacks a frame in `CROSSINGS_AT`, the deferred
//!    hook table, or an explicitly audited safe allowlist.
use super::{logs::Mark, text, Build, Game, Parameter, Parameters, Played, Scenario, Stop};
use eu4_harmony_analysis::{ExceptionTable, PeImage};
use eu4_harmony_remote::{
    menu::MenuRequest,
    questions::{Question, QuestionRequest},
    session::Session,
    time::TimeRequest,
    CountryTag,
};
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, path::PathBuf, time::Duration};

pub struct DrawingCrossings;

const MOD: &str = "qa-drawing-crossings";

/// Audited simulation-thread renderer fallback entries (resolved primary
/// function RVAs on the call stack) that are explicitly verified safe to cross
/// at `RENDERER_TABLE` without an enclosing high-level `CROSSINGS_AT` entry.
///
/// Every entry MUST state why CPU-side render state cannot be observed
/// half-mutated before the `RENDERER_TABLE` call. Start empty and add only
/// after reading the game code end-to-end.
const AUDITED_RENDERER_FALLBACK_CALLERS: &[(u32, &str)] = &[];

/// Audited leaf day-crossing function RVAs (matched ONLY against the innermost
/// faulting function `primaries[0]`, never masking deeper callees) that enter
/// `GAME_RANGES` during `CWorld::DailyUpdate` without mutating concurrent
/// L1-drawn state.
///
/// Every entry MUST document its game logic and why concurrent L1 drawing is
/// safe.
const AUDITED_SAFE_DAY_CROSSINGS: &[(u32, &str)] = &[
    (0x1580370, "tick profiler table helper (already in dev/crossings NOT_PRESENTATION)"),
    (0x1580ff0, "tick profiler helper called by 0x1580370"),
    (0x15632d0, "CLog::Write game log writer in clausewitzlib (not graphics/UI)"),
    (0x15cc050, "DbgHelp module/symbol diagnostic helper called by CProvince::AddAdjacency (0xa41570)"),
    (0x15cb6b0, "DbgHelp GetModuleInfo helper called by 0x15cc050"),
    (0x1570230, "pure integer Bresenham line rasterizer writing only into a caller stack buffer"),
    (0x1054a20, "read-only CInGameIdler visibility/flag getter (no mutations)"),
    (0x10a10f0, "read-only vtable+0x2f0 visibility predicate called by 0x1054a20"),
    (0x10b3b20, "read-only single-field getter returning *(param_1 + 0x220)"),
    (0x16a32d0, "pdx_audio.cpp sound-table hash lookup (pure audio subsystem; touches no L1 graphics or GUI state)"),
    (0x16a9e10, "pdx_audiosound_sdl.cpp WAV loader / SDL_ConvertAudio (pure audio subsystem; touches no L1 graphics or GUI state)"),
    (0x14e3f00, "save stream header/token writer and checksum calculator in DO_AUTOSAVE (touches only save stream, no graphics or GUI state)"),
];

impl Scenario for DrawingCrossings {
    fn name(&self) -> &'static str {
        "drawing-crossings"
    }

    fn about(&self) -> &'static str {
        "concurrent rendering crossing audit: rare map/visual effects under unheld renderer-fallback and day-crossing coverage checks"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Dev
    }

    fn minutes(&self) -> u32 {
        3
    }

    fn options(&self, _: &Parameters) -> Option<String> {
        Some("[crossings]\nlog-renderer-fallbacks = true\nsimulate-present-overlay = true\n".into())
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[Parameter { name: "days", default: "18", about: "game days run in each audit phase" }]
    }

    fn mods(&self, _: &Parameters) -> Vec<PathBuf> {
        vec![crate::repo().join("xtask/src/scenario/mods").join(MOD)]
    }

    fn play(&self, game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()> {
        let days = parameters.number("days")?.max(6);
        let exceptions = load_game_exceptions()?;
        let guarded = declared_guarded_rvas();
        let guarded_ranges = declared_guarded_ranges();
        let user = game.user()?;

        // Phase 1: concurrent L1 drawing with unheld renderer-fallback stack logging.
        let p1_mark = Mark::of(&user);
        let _: Session = game.ask(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        game.console("event qa_drawing_crossings.100")?;
        std::thread::sleep(Duration::from_millis(200));
        answer_all_questions(game)?;
        game.run(days)?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        game.return_to_menu()?;
        // Wait briefly for the drawing summary line (`drawing: ... crossings`)
        // to flush on session exit.
        std::thread::sleep(Duration::from_millis(300));

        let p1_msgs = p1_mark.messages(&user.core_log(), eu4_harmony_logging::CORE);
        let crossing_summaries: Vec<&String> = p1_msgs
            .iter()
            .filter(|m| m.starts_with("drawing: crossings seen:") || m.starts_with("drawing: crossings summary:") || m.contains("held back longest by"))
            .collect();
        let crossings_by_frequency = extract_crossings_by_frequency(&p1_msgs);
        let canal_crossing_logged = crossing_summaries.iter().any(|m| m.contains("0x78f040 "));
        let message_ui_crossings: Vec<&str> =
            ["0x1240490 ", "0x8c1430 ", "0x123f800 "].into_iter().filter(|pat| crossing_summaries.iter().any(|m| m.contains(pat))).map(str::trim).collect();
        let overlay_probe_active = p1_msgs.iter().any(|m| m.contains("drawing: present overlay probe completed 10 passes"));
        let overlay_probe_errors: Vec<String> = p1_msgs
            .iter()
            .filter(|m| m.contains("present overlay probe observed released") || m.contains("present overlay probe BeginScene/EndScene failed"))
            .cloned()
            .collect();
        let mesh_unheld: Vec<String> = p1_msgs.iter().filter(|m| m.contains("let a mesh object go without the lock")).cloned().collect();
        let renderer_fallbacks: Vec<ParsedStack> = p1_msgs.iter().filter_map(|m| parse_renderer_fallback_line(m, &exceptions)).collect();
        let unexpected_fallbacks: Vec<String> =
            renderer_fallbacks.iter().filter(|s| !is_allowlisted(&s.primaries, AUDITED_RENDERER_FALLBACK_CALLERS)).map(ParsedStack::describe).collect();

        // Phase 2: single-threaded day scan with `[crossings] enabled = true`.
        game.end();
        game.options(Some(format!("[crossings]\nenabled = true\nreport-every = {days}\n")));
        game.restart()?;

        let p2_mark = Mark::of(&user);
        let _: Session = game.ask(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        game.console("event qa_drawing_crossings.100")?;
        std::thread::sleep(Duration::from_millis(200));
        answer_all_questions(game)?;
        // Trigger a local autosave before advancing days so `DO_AUTOSAVE`
        // (`0x5cbb00`) is scanned alongside `CWorld::DailyUpdate` (`0x758430`).
        game.console("autosave")?;
        game.run(days)?;
        let () = game.ask(&TimeRequest::Pause {})?;
        answer_all_questions(game)?;
        game.return_to_menu()?;
        std::thread::sleep(Duration::from_millis(300));

        let p2_msgs = p2_mark.messages(&user.core_log(), eu4_harmony_logging::CORE);
        let p2_report_seen = p2_msgs.iter().any(|m| m.contains("crossings after "));
        let autosave_scan_seen = p2_msgs.iter().any(|m| m.contains("crossings: scanned autosave #"));
        let mut background_thread_stacks = 0usize;
        let mut day_crossings = Vec::new();
        for msg in &p2_msgs {
            if let Some((is_world_thread, stack)) = parse_day_crossing_line(msg, &exceptions) {
                if is_world_thread {
                    day_crossings.push(stack);
                } else {
                    background_thread_stacks += 1;
                }
            }
        }
        let message_dispatch_seen = day_crossings.iter().any(|s| s.primaries.contains(&0x8c07b0));
        let uncovered_day_crossings: Vec<String> = day_crossings
            .iter()
            .filter(|s| !is_guarded_day_crossing(&s.raw_rvas, &s.primaries, &guarded, &guarded_ranges, AUDITED_SAFE_DAY_CROSSINGS))
            .map(ParsedStack::describe)
            .collect();

        *record = json!({
            "days": days,
            "phase1": {
                "canal_crossing_logged": canal_crossing_logged,
                "message_ui_crossings": message_ui_crossings,
                "crossings_by_frequency": crossings_by_frequency,
                "overlay_probe_active": overlay_probe_active,
                "overlay_probe_errors": overlay_probe_errors,
                "mesh_unheld_count": mesh_unheld.len(),
                "mesh_unheld": mesh_unheld,
                "renderer_fallbacks_total": renderer_fallbacks.len(),
                "unexpected_renderer_fallbacks": unexpected_fallbacks,
            },
            "phase2": {
                "report_seen": p2_report_seen,
                "autosave_scan_seen": autosave_scan_seen,
                "message_dispatch_seen": message_dispatch_seen,
                "world_stacks_total": day_crossings.len(),
                "background_thread_stacks_ignored": background_thread_stacks,
                "uncovered_count": uncovered_day_crossings.len(),
                "uncovered": uncovered_day_crossings,
            },
        });

        game.check(
            canal_crossing_logged,
            "Phase 1 core.log did not record 0x78f040 (canal map graphics crossing); qa_drawing_crossings pulse may not have run concurrently",
        )?;
        game.check(
            message_ui_crossings.is_empty(),
            format!(
                "Phase 1 core.log recorded message UI crossing(s) {message_ui_crossings:?} on the simulation thread; 0x8c07b0 deferral should prevent 0x1240490/0x8c1430/0x123f800 from crossing"
            ),
        )?;
        game.check(
            overlay_probe_active,
            "Phase 1 core.log did not record `drawing: present overlay probe completed 10 passes`; simulated Present overlay did not execute repeatedly on prepared frames",
        )?;
        game.check(
            overlay_probe_errors.is_empty(),
            format!("Phase 1 simulated Present overlay observed lock or D3D9 collision(s): {overlay_probe_errors:#?}"),
        )?;
        game.check(mesh_unheld.is_empty(), format!("Phase 1 recorded unheld mesh drops during concurrent drawing: {mesh_unheld:#?}"))?;
        game.check(
            unexpected_fallbacks.is_empty(),
            format!(
                "Phase 1 recorded {} unallowlisted unheld RENDERER_TABLE/BeginScene fallback stack(s) on the simulation thread:\n{}",
                unexpected_fallbacks.len(),
                unexpected_fallbacks.join("\n")
            ),
        )?;
        game.check(p2_report_seen && !day_crossings.is_empty(), "Phase 2 [crossings] scanner did not emit any crossing stacks")?;
        game.check(
            autosave_scan_seen,
            "Phase 2 [crossings] scanner did not observe DO_AUTOSAVE (0x5cbb00); offloaded autosave crossing coverage would be vacuous",
        )?;
        game.check(
            message_dispatch_seen,
            "Phase 2 [crossings] scanner did not observe any 0x8c07b0 (message dispatch) stacks; Phase 1 zero message UI crossings check would be vacuous",
        )?;
        game.check(
            uncovered_day_crossings.is_empty(),
            format!(
                "Phase 2 [crossings] scanner found {} day-crossing stack(s) entering graphics/UI code without a CROSSINGS_AT, deferred, or audited frame:\n{}",
                uncovered_day_crossings.len(),
                uncovered_day_crossings.join("\n")
            ),
        )?;
        Ok(())
    }

    fn report(&self, record: &Value) -> Vec<String> {
        let crossings_by_frequency = record["phase1"]["crossings_by_frequency"]
            .as_array()
            .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "none".into());
        vec![
            "### Drawing crossings concurrency audit".into(),
            String::new(),
            format!(
                "Phase 1 (concurrent, {} days): 0x78f040 logged {}, message UI crossings {}, Present overlay probe active {} (errors {}), unheld mesh drops {}, renderer fallbacks {} (unexpected {}).",
                text(&record["days"]),
                text(&record["phase1"]["canal_crossing_logged"]),
                record["phase1"]["message_ui_crossings"].as_array().map_or(0, Vec::len),
                text(&record["phase1"]["overlay_probe_active"]),
                record["phase1"]["overlay_probe_errors"].as_array().map_or(0, Vec::len),
                text(&record["phase1"]["mesh_unheld_count"]),
                text(&record["phase1"]["renderer_fallbacks_total"]),
                record["phase1"]["unexpected_renderer_fallbacks"].as_array().map_or(0, Vec::len),
            ),
            format!("Phase 1 crossings by frequency: {crossings_by_frequency}."),
            format!(
                "Phase 2 ([crossings] page scan, {} days): report seen {}, autosave scanned {}, 0x8c07b0 seen {}, world-thread stacks {}, background-thread stacks ignored {}, uncovered {}.",
                text(&record["days"]),
                text(&record["phase2"]["report_seen"]),
                text(&record["phase2"]["autosave_scan_seen"]),
                text(&record["phase2"]["message_dispatch_seen"]),
                text(&record["phase2"]["world_stacks_total"]),
                text(&record["phase2"]["background_thread_stacks_ignored"]),
                text(&record["phase2"]["uncovered_count"]),
            ),
        ]
    }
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

fn load_game_exceptions() -> Played<ExceptionTable> {
    let exe = crate::game::dir().map_err(|e| Stop::Failed(format!("locate eu4.exe: {e}")))?.join("eu4.exe");
    let bytes = fs::read(&exe).map_err(|e| Stop::Failed(format!("read {}: {e}", exe.display())))?;
    let pe = PeImage::from_file(bytes).ok_or_else(|| Stop::Failed(format!("parse PE image {}", exe.display())))?;
    ExceptionTable::from_image(&pe).ok_or_else(|| Stop::Failed(format!("read .pdata exception directory from {}", exe.display())))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedStack {
    raw_line: String,
    raw_rvas: Vec<u32>,
    primaries: Vec<u32>,
}

impl ParsedStack {
    fn describe(&self) -> String {
        let funcs: Vec<String> = self.primaries.iter().map(|rva| format!("{rva:#x}")).collect();
        format!("{}  [functions: {}]", self.raw_line, funcs.join(" < "))
    }
}

/// Parses a single formatted crossing stat entry (`0x78f040 6x 18 ms` or
/// `0x828c00 6x 0 ms (6 masked)`) into `(rva, times, held_ms, masked)`.
fn parse_crossing_stat_entry(entry: &str) -> Option<(u32, u64, u64, u64)> {
    let mut parts = entry.split_whitespace();
    let rva = u32::from_str_radix(parts.next()?.strip_prefix("0x")?, 16).ok()?;
    let times = parts.next()?.strip_suffix('x')?.parse::<u64>().ok()?;
    let held_ms = parts.next()?.parse::<u64>().ok()?;
    if parts.next()? != "ms" {
        return None;
    }
    let masked = match (parts.next(), parts.next()) {
        (None, None) => 0,
        (Some(n), Some("masked)")) => n.strip_prefix('(')?.parse::<u64>().ok()?,
        _ => return None,
    };
    Some((rva, times, held_ms, masked))
}

fn format_merged_crossings(entries: impl Iterator<Item = String>) -> Vec<String> {
    let mut by_rva: std::collections::BTreeMap<u32, (u64, u64, u64)> = std::collections::BTreeMap::new();
    let mut unparsed = Vec::new();
    for entry in entries {
        if let Some((rva, times, held_ms, masked)) = parse_crossing_stat_entry(&entry) {
            let slot = by_rva.entry(rva).or_insert((0, 0, 0));
            slot.0 += times;
            slot.1 += held_ms;
            slot.2 += masked;
        } else {
            unparsed.push(entry);
        }
    }
    let mut merged: Vec<(u32, u64, u64, u64)> = by_rva.into_iter().map(|(rva, (t, ms, m))| (rva, t, ms, m)).collect();
    merged.sort_by_key(|&(rva, times, held_ms, _)| (std::cmp::Reverse(times), std::cmp::Reverse(held_ms), rva));
    let mut out: Vec<String> = merged
        .into_iter()
        .map(
            |(rva, times, held_ms, masked)| {
                if masked > 0 {
                    format!("{rva:#x} {times}x {held_ms} ms ({masked} masked)")
                } else {
                    format!("{rva:#x} {times}x {held_ms} ms")
                }
            },
        )
        .collect();
    out.extend(unparsed);
    out
}

/// Extracts frequency-ranked crossing entries emitted by `CrossingsTracker`,
/// merging and re-sorting across any `drawing: crossings seen:` lines (falling
/// back to the last non-empty `drawing: crossings summary:` line if no
/// session-exit flush was logged).
fn extract_crossings_by_frequency(messages: &[String]) -> Vec<String> {
    let seen: Vec<String> = messages
        .iter()
        .filter_map(|m| m.strip_prefix("drawing: crossings seen:"))
        .flat_map(|rest| rest.split(", "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if !seen.is_empty() {
        return format_merged_crossings(seen.into_iter());
    }
    messages
        .iter()
        .rev()
        .find_map(|m| {
            let rest = m.strip_prefix("drawing: crossings summary:")?;
            let items: Vec<String> = rest.split(", ").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
            (!items.is_empty()).then(|| format_merged_crossings(items.into_iter()))
        })
        .unwrap_or_default()
}

/// Parses a `drawing: unheld renderer fallback <into>: <f0> < <f1> ...` line.
fn parse_renderer_fallback_line(msg: &str, exceptions: &ExceptionTable) -> Option<ParsedStack> {
    let rest = msg.strip_prefix("drawing: unheld renderer fallback ")?;
    let (_, stack_part) = rest.split_once(": ")?;
    let (raw_rvas, primaries) = resolve_stack_rvas(stack_part, exceptions);
    Some(ParsedStack { raw_line: msg.to_string(), raw_rvas, primaries })
}

/// Parses a `crossing: <n> time(s), <thread>, first <date>: <f0> < <f1> ...` line,
/// returning `(is_world_thread, stack)`. Process-wide `PAGE_READONLY` also
/// faults EU4's background audio threads (`thread <tid>`), which are not
/// daily-update crossings.
fn parse_day_crossing_line(msg: &str, exceptions: &ExceptionTable) -> Option<(bool, ParsedStack)> {
    let rest = msg.strip_prefix("crossing: ")?;
    let (meta, stack_part) = rest.split_once(": ")?;
    let is_world_thread = meta.contains(", main, ") || meta.contains(", sim, ");
    let (raw_rvas, primaries) = resolve_stack_rvas(stack_part, exceptions);
    Some((is_world_thread, ParsedStack { raw_line: msg.to_string(), raw_rvas, primaries }))
}

/// Extracts bare `eu4.exe` RVAs (`0x...`) from `stack::describe` output and
/// resolves each to both its raw RVA and its primary `.pdata` function entry
/// RVA (preserving order, deduplicating adjacent primary duplicates).
fn resolve_stack_rvas(stack_text: &str, exceptions: &ExceptionTable) -> (Vec<u32>, Vec<u32>) {
    let mut raw = Vec::new();
    let mut primaries = Vec::new();
    for token in stack_text.split(" < ") {
        let token = token.trim();
        let Some(hex) = token.strip_prefix("0x") else { continue };
        let Ok(rva) = u32::from_str_radix(hex, 16) else { continue };
        raw.push(rva);
        let primary = exceptions.primary(rva).unwrap_or(rva);
        if primaries.last().copied() != Some(primary) {
            primaries.push(primary);
        }
    }
    (raw, primaries)
}

fn is_allowlisted(primaries: &[u32], allowlist: &[(u32, &str)]) -> bool {
    primaries.iter().any(|rva| allowlist.iter().any(|(allowed, _)| allowed == rva))
}

fn is_guarded_day_crossing(raw_rvas: &[u32], primaries: &[u32], guarded: &BTreeSet<u32>, guarded_ranges: &[(u32, u32)], allowlist: &[(u32, &str)]) -> bool {
    primaries.iter().any(|rva| guarded.contains(rva))
        || raw_rvas.iter().any(|&rva| guarded_ranges.iter().any(|&(lo, hi)| (lo..hi).contains(&rva)))
        || primaries.first().is_some_and(|leaf| allowlist.iter().any(|(allowed, _)| allowed == leaf))
}

/// Collects half-open mid-function code ranges deferred by
/// `core/render/src/drawing/deferred.rs` (such as `SAVE_POST_UI..SAVE_POST_SKIP`
/// inside `0x5cbee0`) so only calls originating inside the deferred block are
/// accepted without masking the rest of the enclosing function.
fn declared_guarded_ranges() -> Vec<(u32, u32)> {
    let mut ranges = Vec::new();
    let deferred_src = include_str!("../../../core/render/src/drawing/deferred.rs");
    if let (Some(lo), Some(hi)) = (parse_const_hex(deferred_src, "SAVE_POST_UI"), parse_const_hex(deferred_src, "SAVE_POST_SKIP")) {
        ranges.push((lo, hi));
    }
    ranges
}

/// Collects every function RVA guarded by `core/render/src/drawing/crossings.rs`
/// (`CROSSINGS_AT`, `PLACE_RESET`, `UNIT_DESTROYED`) and
/// `core/render/src/drawing/deferred.rs` directly from source so the audit
/// cannot drift from the runtime hook tables.
fn declared_guarded_rvas() -> BTreeSet<u32> {
    let mut rvas = BTreeSet::new();

    let crossings_src = include_str!("../../../core/render/src/drawing/crossings.rs");
    if let Some(start) = crossings_src.find("const CROSSINGS_AT:") {
        let table = &crossings_src[start..];
        if let Some(end) = table.find("];") {
            for line in table[..end].lines() {
                if let Some(rest) = line.trim().strip_prefix("(0x") {
                    if let Some(hex) = rest.split(',').next() {
                        if let Ok(rva) = u32::from_str_radix(hex.trim(), 16) {
                            rvas.insert(rva);
                        }
                    }
                }
            }
        }
    }
    for name in ["PLACE_RESET", "UNIT_DESTROYED"] {
        if let Some(rva) = parse_const_hex(crossings_src, name) {
            rvas.insert(rva);
        }
    }

    let deferred_src = include_str!("../../../core/render/src/drawing/deferred.rs");
    for name in [
        "MAP_TEXT",
        "DAILY_REFRESH",
        "MONTHLY_REFRESH",
        "OWNER_TOLD",
        "MINIMAP",
        "PORT_MODEL",
        "PROVINCE_MAP_UPLOAD_FN",
        "TEXTURE_UPLOAD_FN",
        "TEXTURE_DESC_FN",
        "TEXTURE_RELEASE_FN",
        "MESH_LET_GO",
        "SAVE_ERROR_POPUP",
        "MESSAGE_DISPATCH",
    ] {
        if let Some(rva) = parse_const_hex(deferred_src, name) {
            rvas.insert(rva);
        }
    }
    // `MAP_MODE_SET` delegates to `objects::map_rva::REFRESH` (`0x821ff0`).
    let objects_src = include_str!("../../../core/native/src/objects/mod.rs");
    if let Some(start) = objects_src.find("pub const REFRESH:") {
        if let Some(rest) = objects_src[start..].split("GameFunction::at(0x").nth(1) {
            if let Some(hex) = rest.split(')').next() {
                if let Ok(rva) = u32::from_str_radix(hex.trim(), 16) {
                    rvas.insert(rva);
                }
            }
        }
    }
    // `SHOW_EVENT` (`0x828c00`) is shared in `objects::campaign::functions` and deferred in `deferred.rs`.
    if deferred_src.contains("SHOW_EVENT") {
        let campaign_src = include_str!("../../../core/native/src/objects/campaign.rs");
        if let Some(start) = campaign_src.find("pub const SHOW_EVENT: usize = 0x") {
            let rest = &campaign_src[start + "pub const SHOW_EVENT: usize = 0x".len()..];
            if let Some(hex) = rest.split(';').next() {
                if let Ok(rva) = u32::from_str_radix(hex.trim(), 16) {
                    rvas.insert(rva);
                }
            }
        }
    }

    // `core/repairs/src/cursor.rs` redirects `CMouse::SetCursor` (`0x162e410`)
    // and suppresses all simulation-thread calls; its caller `0x4708d0`
    // (`cursor manager set busy`, reached from `0x5cbde0` during `DO_AUTOSAVE`)
    // still runs on the main thread during Phase 2's single-threaded scan.
    // Safety on the simulation thread also relies on `should_offload_local_autosave`
    // rejecting tablet mode (`OTHER_CAMERA != 0`) so `0x470980` (`tablet_busy`,
    // called before `CMouse::SetCursor` inside `0x4708d0`) returns immediately.
    let cursor_src = include_str!("../../../core/repairs/src/cursor.rs");
    if cursor_src.contains("CallerThread::Simulation => HookDispatch::Ignore") {
        if let Some(rva) = parse_const_hex(cursor_src, "MOUSE_SET_CURSOR") {
            rvas.insert(rva);
        }
        rvas.insert(0x4708d0);
    }

    rvas
}

fn parse_const_hex(src: &str, name: &str) -> Option<u32> {
    let prefix = format!("const {name}: usize = 0x");
    for line in src.lines() {
        if let Some(rest) = line.trim().strip_prefix(&prefix) {
            let hex = rest.split(';').next()?.trim();
            return u32::from_str_radix(hex, 16).ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_analysis::ExceptionEntry;

    #[test]
    fn declared_guarded_rvas_includes_crossings_and_deferred_hooks() {
        let rvas = declared_guarded_rvas();
        // High-level CROSSINGS_AT entries (including the canal graphics fix)
        assert!(rvas.contains(&0x78f040), "missing canal crossing 0x78f040");
        assert!(rvas.contains(&0x1448880), "missing PLACE_RESET");
        assert!(rvas.contains(&0xd3b130), "missing UNIT_DESTROYED");
        // Deferred hook entries
        assert!(rvas.contains(&0x153e560), "missing MESH_LET_GO");
        assert!(rvas.contains(&0x8339f0), "missing DAILY_REFRESH");
        assert!(rvas.contains(&0x10af990), "missing OWNER_TOLD");
        assert!(rvas.contains(&0x821ff0), "missing MAP_MODE_SET (map_rva::REFRESH)");
        assert!(rvas.contains(&0x8c07b0), "missing MESSAGE_DISPATCH");
        assert!(rvas.contains(&0x828c00), "missing SHOW_EVENT");
        // Cursor repair suppression of simulation-thread busy-cursor updates
        assert!(rvas.contains(&0x162e410), "missing MOUSE_SET_CURSOR");
        assert!(rvas.contains(&0x4708d0), "missing cursor manager set busy 0x4708d0");
    }

    #[test]
    fn resolves_crossing_and_renderer_fallback_stacks_via_pdata() {
        let dir = ExceptionTable::from_entries(vec![
            ExceptionEntry { begin: 0x78f040, end: 0x78f400, unwind: 0, primary: 0x78f040 },
            ExceptionEntry { begin: 0x12e0dd0, end: 0x12e0e40, unwind: 0, primary: 0x12e0dd0 },
            ExceptionEntry { begin: 0x12e1cd0, end: 0x12e1ff0, unwind: 0, primary: 0x12e1cd0 },
        ]);
        let fallback = parse_renderer_fallback_line("drawing: unheld renderer fallback 0x16d7030: 0x12e1d55 < 0x12e0df2 < 0x78f288", &dir).unwrap();
        assert_eq!(fallback.primaries, vec![0x12e1cd0, 0x12e0dd0, 0x78f040]);

        let (is_world, crossing) =
            parse_day_crossing_line("crossing: 4 time(s), main, first 1444.11.12: 0x12e0dd0 < 0x78f288 < d3d9.dll+0x1234", &dir).unwrap();
        assert!(is_world);
        assert_eq!(crossing.primaries, vec![0x12e0dd0, 0x78f040]);

        let (bg_is_world, _) = parse_day_crossing_line("crossing: 10 time(s), thread 7828, first 1444.11.11: 0x16a6b6e", &dir).unwrap();
        assert!(!bg_is_world);

        let guarded = declared_guarded_rvas();
        let guarded_ranges = declared_guarded_ranges();
        assert!(guarded.contains(&0x1240490), "missing message log crossing 0x1240490");
        assert!(guarded.contains(&0x8c07b0), "missing deferred message dispatch 0x8c07b0");
        assert!(guarded_ranges.contains(&(0x5cc055, 0x5cc095)), "missing SAVE_POST_UI range");
        assert!(is_guarded_day_crossing(&crossing.raw_rvas, &crossing.primaries, &guarded, &guarded_ranges, &[]));
        assert!(is_guarded_day_crossing(&[0x1241af0, 0x8c07b0], &[0x1241af0, 0x8c07b0], &guarded, &guarded_ranges, &[]));
        assert!(!is_guarded_day_crossing(&[0x12e0dd0, 0x12e1cd0], &[0x12e0dd0, 0x12e1cd0], &guarded, &guarded_ranges, &[]));
        // Half-open mid-function deferred range matches calls inside SAVE_POST_UI
        // (`0x5cc055..0x5cc095`) but neither before it nor at SAVE_POST_SKIP (`0x5cc095`).
        assert!(is_guarded_day_crossing(&[0x1547b00, 0x5cc087], &[0x1547b00, 0x5cbee0], &guarded, &guarded_ranges, &[]));
        assert!(!is_guarded_day_crossing(&[0x1547b00, 0x5cc010], &[0x1547b00, 0x5cbee0], &guarded, &guarded_ranges, &[]));
        assert!(!is_guarded_day_crossing(&[0x1547b00, 0x5cc095], &[0x1547b00, 0x5cbee0], &guarded, &guarded_ranges, &[]));
        // Leaf-only allowlist must match the faulting leaf (primaries[0]) and
        // never mask an unguarded deeper callee.
        assert!(is_guarded_day_crossing(&[0x1054a20, 0x75bbe0], &[0x1054a20, 0x75bbe0], &guarded, &guarded_ranges, AUDITED_SAFE_DAY_CROSSINGS));
        assert!(!is_guarded_day_crossing(&[0x1543f80, 0x1054a20], &[0x1543f80, 0x1054a20], &guarded, &guarded_ranges, AUDITED_SAFE_DAY_CROSSINGS));
    }

    #[test]
    fn extracts_phase1_crossings_by_frequency_preferring_session_seen_flush() {
        assert!(extract_crossings_by_frequency(&[]).is_empty());

        let multi_seen = vec![
            "drawing: crossings summary: 0x78f040 1x 3 ms".to_string(),
            "drawing: crossings seen: 0x78f040 4x 10 ms, 0x10a03f0 2x 0 ms (2 masked)".to_string(),
            "drawing: crossings seen: 0x10a03f0 5x 12 ms (1 masked), 0x78f040 2x 8 ms".to_string(),
        ];
        assert_eq!(extract_crossings_by_frequency(&multi_seen), vec!["0x10a03f0 7x 12 ms (3 masked)", "0x78f040 6x 18 ms"]);

        let summary_only = vec![
            "drawing: crossings summary: 0x78f040 1x 3 ms".to_string(),
            "drawing: crossings summary: 0x78f040 4x 12 ms, 0x1347a50 2x 0 ms (2 masked)".to_string(),
            "drawing: crossings summary: ".to_string(),
        ];
        assert_eq!(extract_crossings_by_frequency(&summary_only), vec!["0x78f040 4x 12 ms", "0x1347a50 2x 0 ms (2 masked)"]);
    }
}
