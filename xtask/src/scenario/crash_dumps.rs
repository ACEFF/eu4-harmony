//! `crash-dumps`: end-to-end verification of Harmony's fault, crash, panic,
//! startup-failure and non-fatal recovery paths on the `dev` build:
//! 1. Controlled access violation (`[test-switches] crash = true`):
//!    non-zero crash exit code, `crash:` exception line (`0xc0000005`),
//!    `crashes\*\minidump.dmp`, `dbgeng` readable raw stack, and end-to-end
//!    verification that troubleshooting's `slim_minidump` shrinks the real
//!    EU4 dump while preserving `.ecxr` / `kn` and multi-thread `~*kn` stacks.
//! 2. Controlled Rust panic (`[test-switches] panic = true`):
//!    guarded panic log (`fatal error, ending the game:`) and exit code 3.
//! 3. Controlled startup failure (`[test-switches] fail-startup = true`):
//!    unattended clean exit with code 3 and `report.txt` recording
//!    `startup FAILED; nothing was hooked and no extension runs:`.
//! 4. Non-fatal startup recovery: missing configured font (`body_font`),
//!    incompatible extension manifest (`api_version = "99.99"`), and
//!    `[test-switches] test-notice = true` all reach the main menu cleanly
//!    with framework notices posted and no crash.
use super::{
    framework_ui::{click_control, find_control, read_zip_entries, wait_state, wait_troubleshooting_zip, RemoveOnDrop},
    logs::Mark,
    text, Build, Game, Parameter, Parameters, Played, Scenario, Stop, CRASH_HANDLER, READING_A_DUMP,
};
use eu4_harmony_remote::{
    framework_ui::{FrameworkUiRequest, UiState},
    menu::MenuRequest,
    session::Session,
    CountryTag,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

pub struct CrashDumps;

impl Scenario for CrashDumps {
    fn name(&self) -> &'static str {
        "crash-dumps"
    }

    fn about(&self) -> &'static str {
        "controlled crash dump, guarded panic, fail-startup report, and non-fatal recovery (missing font, bad mod manifest, test notices)"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Dev
    }

    fn options(&self, _: &Parameters) -> Option<String> {
        Some("[test-switches]\ncrash = true\n".into())
    }

    fn minutes(&self) -> u32 {
        4
    }

    fn expects_crash(&self) -> bool {
        true
    }

    fn expected_log_patterns(&self) -> &'static [&'static str] {
        &[
            "test switch crash:",
            "crash:",
            "test switch panic:",
            "panic on thread of the game's",
            "fatal error, ending the game:",
            "the test switch panic is on",
            "startup failed in an unattended run",
            "fail-startup",
            "Nonexistent QA Font 12345",
            "qa-bad-manifest",
            "api_version",
            "not loaded:",
            "EU4HARMONY_TEST_NOTICE",
            "failed to load ",
            "ending the game: the core -harmony_core names did not load",
        ]
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[]
    }

    fn play(&self, game: &mut Game, _: &Parameters, record: &mut Value) -> Played<()> {
        let user = game.user()?;
        let crashes_before = user.crash_folders().unwrap_or_default();
        let log_mark = Mark::of(&user);

        // Phase 1: controlled access violation (`crash = true`).
        match game.try_ask::<Session>(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) }, Duration::from_secs(120)) {
            Err(Stop::Crashed(_)) => {}
            Ok(_) => {
                game.wait_gone(CRASH_HANDLER);
            }
            Err(other) => return Err(other),
        }
        game.wait_gone(CRASH_HANDLER);
        let ended = game.ended();
        game.end();

        let crash_folder = user.new_crash_folders(&crashes_before).pop();
        let dump = crash_folder.as_ref().map(|folder| folder.join("minidump.dmp")).filter(|path| path.is_file());
        let dump_bytes = dump.as_ref().and_then(|p| fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
        let crash_lines: Vec<String> = log_mark.since(&user.core_log()).into_iter().filter(|l| l.contains("crash:")).collect();

        let symbols: Vec<_> = game.build_dir().map(|p| vec![p.to_path_buf()]).unwrap_or_default();
        let raw_output = dump
            .as_deref()
            .and_then(|dump_path| {
                crate::crash_dump::read_all(
                    dump_path,
                    &user.logs().join("crash-dumps-check.log"),
                    &symbols,
                    &[".ecxr", "kn 20", ".echo ===THREADS===", "~*kn 6"],
                    READING_A_DUMP,
                )
            })
            .unwrap_or_default();
        let raw_summary = parse_dump_analysis(&raw_output);
        let stack = raw_summary.exception_tail(24);

        let has_exception_log = crash_lines.iter().any(|l| l.contains("0xc0000005"));
        let stack_readable = raw_summary.exception_readable;
        game.check(ended.as_ref().is_some_and(|e| e.code != 0), format!("expected non-zero crash exit code, saw {ended:?}"))?;
        game.check(has_exception_log, format!("core.log missing 0xc0000005 crash record: {crash_lines:?}"))?;
        game.check(dump.is_some() && dump_bytes > 0, "no game minidump.dmp written in crashes\\")?;
        game.check(stack_readable, format!("minidump stack was not readable: {stack:?}"))?;

        // Slim the real EU4 dump via the production troubleshooting slimmer and
        // confirm dbgeng still resolves both the faulting exception stack and
        // the other threads' stacks.
        let dump_path = dump.as_deref().ok_or_else(|| Stop::Failed("missing minidump.dmp".into()))?;
        let slim_bytes_buf = eu4_harmony_core_base::troubleshooting::slim_minidump(dump_path)
            .map_err(|e| Stop::Failed(format!("troubleshooting::slim_minidump failed on {}: {e}", dump_path.display())))?;
        let slim_dump_bytes = slim_bytes_buf.len() as u64;
        let slim_dump_path = user.logs().join("crash-dumps-slim.dmp");
        fs::write(&slim_dump_path, &slim_bytes_buf).map_err(|e| Stop::Failed(format!("write slimmed minidump {}: {e}", slim_dump_path.display())))?;
        let slim_output = crate::crash_dump::read_all(
            &slim_dump_path,
            &user.logs().join("crash-dumps-slim-check.log"),
            &symbols,
            &[".ecxr", "kn 20", ".echo ===THREADS===", "~*kn 6"],
            READING_A_DUMP,
        )
        .unwrap_or_default();
        let slim_summary = parse_dump_analysis(&slim_output);
        game.check(
            slim_dump_bytes > 0 && slim_dump_bytes < dump_bytes,
            format!("slimmed minidump did not shrink raw dump (raw {dump_bytes} bytes, slim {slim_dump_bytes} bytes)"),
        )?;
        game.check(
            dump_bytes <= 8 * 1024 * 1024 || slim_dump_bytes < dump_bytes / 2,
            format!("slimmed minidump remained too large (raw {dump_bytes} bytes, slim {slim_dump_bytes} bytes)"),
        )?;
        game.check(
            slim_summary.exception_readable && slim_summary.exception_frames >= 2,
            format!("slimmed minidump faulting stack lost readability (frames={}): {:?}", slim_summary.exception_frames, slim_summary.exception_tail(24)),
        )?;
        game.check(
            slim_summary.threads_total == raw_summary.threads_total && slim_summary.threads_total >= 2,
            format!("slimmed minidump thread count mismatch (raw {}, slim {})", raw_summary.threads_total, slim_summary.threads_total),
        )?;
        game.check(
            slim_summary.threads_with_multiframe >= raw_summary.threads_with_multiframe && slim_summary.threads_with_multiframe >= 2,
            format!(
                "slimmed minidump dropped thread stacks (raw {}/{} multi-frame threads, slim {}/{})",
                raw_summary.threads_with_multiframe, raw_summary.threads_total, slim_summary.threads_with_multiframe, slim_summary.threads_total
            ),
        )?;

        // Phase 2: controlled Rust panic (`panic = true`) -> guarded fatal exit code 3.
        let panic_mark = Mark::of(&user);
        game.options(Some("[test-switches]\npanic = true\n".into()));
        game.mark_ends();
        game.restart()?;
        match game.try_ask::<Session>(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) }, Duration::from_secs(120)) {
            Err(Stop::Crashed(_)) => {}
            Ok(_) => {
                game.wait_gone(CRASH_HANDLER);
            }
            Err(other) => return Err(other),
        }
        game.wait_gone(CRASH_HANDLER);
        let panic_ended = game.last_ended();
        game.end();
        let panic_lines = panic_mark.since(&user.core_log());
        let saw_fatal_log = panic_lines.iter().any(|l| l.contains("fatal error, ending the game:") && l.contains("the test switch panic is on"));
        game.check(panic_ended.as_ref().is_some_and(|e| e.code == 3), format!("expected panic exit code 3, saw {panic_ended:?}"))?;
        game.check(saw_fatal_log, "core.log missing guarded panic fatal line")?;

        // Phase 3: controlled startup failure (`fail-startup = true`) -> unattended exit 3 + report.txt.
        let report_path = user.logs().join("report.txt");
        let _ = fs::remove_file(&report_path);
        game.options(Some("[test-switches]\nfail-startup = true\n".into()));
        game.mark_ends();
        match game.restart() {
            Err(Stop::Crashed(_)) => {}
            Ok(_) => return Err(Stop::Failed("fail-startup = true unexpectedly reached the main menu".into())),
            Err(other) => return Err(other),
        }
        game.wait_gone(CRASH_HANDLER);
        let fail_ended = game.last_ended();
        game.end();
        let report_txt = fs::read_to_string(&report_path).unwrap_or_default();
        let report_recorded = report_txt.contains("startup FAILED; nothing was hooked and no extension runs:");
        game.check(fail_ended.as_ref().is_some_and(|e| e.code == 3), format!("expected fail-startup exit code 3, saw {fail_ended:?}"))?;
        game.check(report_recorded, format!("report.txt did not record startup failure: {report_txt:?}"))?;

        // Phase 4: non-fatal startup recovery (missing font + incompatible mod manifest + test-notice).
        let bad_mod = std::env::temp_dir().join(format!("eu4h-bad-manifest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&bad_mod);
        fs::create_dir_all(bad_mod.join("eu4-harmony")).map_err(|e| Stop::Failed(format!("create bad mod dir: {e}")))?;
        fs::write(bad_mod.join("descriptor.mod"), "name=\"QA Bad Manifest\"\nsupported_version=\"1.37.*\"\n").map_err(|e| Stop::Failed(e.to_string()))?;
        fs::write(bad_mod.join("eu4-harmony").join("manifest.toml"), "id = \"qa-bad-manifest\"\napi_version = \"99.99\"\n")
            .map_err(|e| Stop::Failed(e.to_string()))?;
        let _cleanup_mod = RemoveDirOnDrop(bad_mod.clone());

        game.set_harmony_setting("body_font", "\"Nonexistent QA Font 12345\"")?;
        let recovery_mark = Mark::of(&user);
        game.mods(vec![bad_mod]);
        game.options(Some("[test-switches]\ntest-notice = true\n".into()));
        game.restart()?;

        // Wait briefly for framework UI to display the notice window at the main menu.
        let deadline = Instant::now() + Duration::from_secs(20);
        let notice_shown = loop {
            if let Ok(state) = game.try_ask::<UiState>(&FrameworkUiRequest::State {}, Duration::from_secs(15))? {
                if state.notice_visible {
                    break true;
                }
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(120));
        };
        let recovery_msgs = recovery_mark.messages(&user.core_log(), eu4_harmony_logging::CORE);
        let skipped_bad_mod = recovery_msgs.iter().any(|m| m.contains("qa-bad-manifest") || m.contains("api_version") || m.contains("not loaded:"));
        let missing_font_logged = recovery_msgs.iter().any(|m| m.contains("Nonexistent QA Font 12345") && m.contains("is not installed;"));
        game.check(notice_shown, "framework UI did not display notice window during non-fatal recovery")?;
        game.check(skipped_bad_mod, "core.log did not record skipping incompatible qa-bad-manifest mod")?;
        game.check(missing_font_logged, "core.log did not record fallback for missing body_font `Nonexistent QA Font 12345`")?;

        // Phase 4b: End-to-end troubleshooting ZIP export through the live About
        // UI with Phase 1's real crash folder present, verifying the zipped
        // slimmed `minidump.dmp` is actually slimmed, redacted, and readable in dbgeng.
        let main_bar =
            wait_state(game, Duration::from_secs(15), "main menu corner bar in crash-dumps", |s| s.corner_context == "main_menu" && s.corner_items.len() == 3)?;
        click_control(game, find_control(&main_bar.corner_items, "about")?)?;
        let about = wait_state(game, Duration::from_secs(10), "about page in crash-dumps", |s| {
            s.active_modal == "settings" && s.settings_page.as_deref() == Some("about")
        })?;
        let zip_mark = Mark::of(&user);
        click_control(game, find_control(&about.controls, "troubleshooting")?)?;
        let zip_path = wait_troubleshooting_zip(game, &user, &zip_mark, Duration::from_secs(30))?;
        let _cleanup_zip = RemoveOnDrop(zip_path.clone());
        let zip_bytes = fs::read(&zip_path).map_err(|e| Stop::Failed(format!("read {}: {e}", zip_path.display())))?;
        let zip_entries = read_zip_entries(&zip_bytes).map_err(|e| Stop::Failed(format!("parse {}: {e}", zip_path.display())))?;
        let expected_dump_entry = crash_folder
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(|name| format!("crashes/{name}/minidump.dmp"))
            .ok_or_else(|| Stop::Failed("missing Phase 1 crash folder name".into()))?;
        let zipped_dump_data = zip_entries.iter().find(|(name, _)| *name == expected_dump_entry).map(|(_, data)| data.as_slice()).ok_or_else(|| {
            Stop::Failed(format!(
                "exported troubleshooting ZIP omitted Phase 1 dump {expected_dump_entry:?}; entries: {:?}",
                zip_entries.iter().map(|(n, _)| n).collect::<Vec<_>>()
            ))
        })?;
        let about_txt = zip_entries
            .iter()
            .find(|(name, _)| name == "about.txt")
            .map(|(_, data)| String::from_utf8_lossy(data).into_owned())
            .ok_or_else(|| Stop::Failed("exported troubleshooting ZIP omitted about.txt".into()))?;
        game.check(
            (zipped_dump_data.len() as u64) < dump_bytes,
            format!("troubleshooting ZIP minidump {expected_dump_entry:?} was not slimmed ({} >= raw {dump_bytes})", zipped_dump_data.len()),
        )?;
        game.check(
            about_txt.contains("slimmed=true path_redaction=true"),
            format!("about.txt did not confirm slimmed=true path_redaction=true for {expected_dump_entry:?}"),
        )?;
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if profile.len() > 6 {
                game.check(
                    !contains_bytes_ascii_ci(zipped_dump_data, profile.as_bytes()) && !contains_utf16le_ascii_ci(zipped_dump_data, &profile),
                    format!("troubleshooting ZIP minidump {expected_dump_entry:?} leaked unredacted USERPROFILE"),
                )?;
            }
        }
        let extracted_dump_path = user.logs().join("crash-dumps-from-zip.dmp");
        fs::write(&extracted_dump_path, zipped_dump_data).map_err(|e| Stop::Failed(format!("write {}: {e}", extracted_dump_path.display())))?;
        let zip_dump_output = crate::crash_dump::read_all(
            &extracted_dump_path,
            &user.logs().join("crash-dumps-from-zip-check.log"),
            &symbols,
            &[".ecxr", "kn 20", ".echo ===THREADS===", "~*kn 6"],
            READING_A_DUMP,
        )
        .unwrap_or_default();
        let zip_dump_summary = parse_dump_analysis(&zip_dump_output);
        game.check(
            zip_dump_summary.exception_readable && zip_dump_summary.exception_frames >= 2,
            format!("troubleshooting ZIP minidump {expected_dump_entry:?} lost readable exception stack (frames={})", zip_dump_summary.exception_frames),
        )?;
        game.check(
            zip_dump_summary.threads_total == raw_summary.threads_total
                && zip_dump_summary.threads_with_multiframe >= raw_summary.threads_with_multiframe
                && zip_dump_summary.threads_with_multiframe >= 2,
            format!(
                "troubleshooting ZIP minidump {expected_dump_entry:?} dropped thread stacks (raw {}/{}, zip {}/{})",
                raw_summary.threads_with_multiframe, raw_summary.threads_total, zip_dump_summary.threads_with_multiframe, zip_dump_summary.threads_total
            ),
        )?;
        let zipped_dump_name = expected_dump_entry;
        game.end();

        // Phase 5: Live `version.dll` proxy load-failure path with a non-PE
        // `-harmony_core` target: must write `proxy.log` and terminate cleanly
        // with exit code 3 without blocking on a modal dialog.
        let proxy_mark = Mark::of(&user);
        game.mods(Vec::new());
        game.options(Some(String::new()));
        game.corrupt_core(true);
        game.mark_ends();
        match game.restart() {
            Err(Stop::Crashed(_)) => {}
            Ok(_) => return Err(Stop::Failed("corrupt_core launch unexpectedly reached the main menu".into())),
            Err(other) => return Err(other),
        }
        game.wait_gone(CRASH_HANDLER);
        let proxy_ended = game.last_ended();
        game.end();
        let proxy_lines = proxy_mark.since(&user.logs().join("proxy.log"));
        let proxy_logged_failure = proxy_lines.iter().any(|l| l.contains("failed to load "));
        game.check(proxy_ended.as_ref().is_some_and(|e| e.code == 3), format!("expected proxy corrupt-core exit code 3, saw {proxy_ended:?}"))?;
        game.check(proxy_logged_failure, format!("proxy.log did not record failed core load: {proxy_lines:?}"))?;

        *record = json!({
            "ended": ended.as_ref().map(|e| json!({ "exit_code": format!("0x{:x}", e.code), "said": e.describe() })).unwrap_or(Value::Null),
            "crash_folder": crash_folder.as_ref().map(|p| p.display().to_string()),
            "minidump": dump.as_ref().map(|p| p.display().to_string()),
            "dump_bytes": dump_bytes,
            "crash_log_lines": crash_lines,
            "stack": stack,
            "stack_readable": stack_readable,
            "slim_minidump": {
                "bytes": slim_dump_bytes,
                "stack_readable": slim_summary.exception_readable,
                "exception_frames": slim_summary.exception_frames,
                "threads_total": slim_summary.threads_total,
                "threads_with_multiframe": slim_summary.threads_with_multiframe,
                "raw_threads_with_multiframe": raw_summary.threads_with_multiframe,
            },
            "panic": {
                "exit_code": panic_ended.as_ref().map(|e| e.code),
                "fatal_logged": saw_fatal_log,
            },
            "fail_startup": {
                "exit_code": fail_ended.as_ref().map(|e| e.code),
                "report_recorded": report_recorded,
            },
            "recovery": {
                "notice_shown": notice_shown,
                "bad_mod_skipped": skipped_bad_mod,
                "zipped_dump_name": zipped_dump_name,
                "zipped_dump_frames": zip_dump_summary.exception_frames,
                "zipped_dump_multiframe_threads": zip_dump_summary.threads_with_multiframe,
            },
            "proxy_corrupt_core": {
                "exit_code": proxy_ended.as_ref().map(|e| e.code),
                "logged_failure": proxy_logged_failure,
            },
        });
        Ok(())
    }

    fn report(&self, record: &Value) -> Vec<String> {
        let mut md = vec![
            "### Controlled crash, panic, startup failure and recovery".into(),
            String::new(),
            format!("SEH crash end: {}.", text(&record["ended"]["said"])),
            format!(
                "Crash minidump: `{}` ({} bytes). Stack readable by dbgeng: {}.",
                text(&record["minidump"]),
                text(&record["dump_bytes"]),
                text(&record["stack_readable"])
            ),
            format!(
                "Slimmed troubleshooting minidump: {} bytes, stack readable: {} ({} frames), multi-frame threads: {}/{} (raw {}).",
                text(&record["slim_minidump"]["bytes"]),
                text(&record["slim_minidump"]["stack_readable"]),
                text(&record["slim_minidump"]["exception_frames"]),
                text(&record["slim_minidump"]["threads_with_multiframe"]),
                text(&record["slim_minidump"]["threads_total"]),
                text(&record["slim_minidump"]["raw_threads_with_multiframe"]),
            ),
            format!(
                "Guarded panic: exit code {}, fatal logged {}. Fail-startup: exit code {}, report.txt recorded {}.",
                text(&record["panic"]["exit_code"]),
                text(&record["panic"]["fatal_logged"]),
                text(&record["fail_startup"]["exit_code"]),
                text(&record["fail_startup"]["report_recorded"]),
            ),
            format!(
                "Non-fatal recovery (missing font + bad manifest + test-notice): notice shown {}, bad mod skipped {}.",
                text(&record["recovery"]["notice_shown"]),
                text(&record["recovery"]["bad_mod_skipped"]),
            ),
        ];
        let lines: Vec<String> = record["crash_log_lines"].as_array().into_iter().flatten().map(text).collect();
        if !lines.is_empty() {
            md.extend([String::new(), "Crash log records:".into(), String::new(), "```text".into()]);
            md.extend(lines);
            md.push("```".into());
        }
        md
    }
}

struct RemoveDirOnDrop(PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Default)]
struct DumpAnalysis {
    exception_lines: Vec<String>,
    exception_readable: bool,
    exception_frames: usize,
    threads_total: usize,
    threads_with_multiframe: usize,
}

impl DumpAnalysis {
    fn exception_tail(&self, n: usize) -> Vec<String> {
        let start = self.exception_lines.len().saturating_sub(n);
        self.exception_lines[start..].to_vec()
    }
}

fn is_stack_frame_line(line: &str) -> bool {
    let b = line.trim_start().as_bytes();
    b.len() >= 3 && b[0].is_ascii_hexdigit() && b[1].is_ascii_hexdigit() && b[2] == b' '
}

fn is_thread_header_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let starts_thread = trimmed.starts_with('.') || trimmed.starts_with('#') || trimmed.bytes().next().is_some_and(|b| b.is_ascii_digit());
    starts_thread && trimmed.contains(" Id: ") && trimmed.contains(" Teb: ")
}

fn parse_dump_analysis(output: &str) -> DumpAnalysis {
    let (exc_part, threads_part) = match output.split_once("===THREADS===") {
        Some((a, b)) => (a, b),
        None => (output, ""),
    };
    let exception_lines: Vec<String> = exc_part.lines().map(ToOwned::to_owned).collect();
    let exception_frames = exception_lines.iter().filter(|l| is_stack_frame_line(l)).count();
    let exception_readable = exception_lines.iter().any(|l| is_stack_frame_line(l) && (l.contains("eu4_harmony_core") || l.contains("eu4+")));

    let mut threads_total = 0usize;
    let mut threads_with_multiframe = 0usize;
    let mut current_frames: Option<usize> = None;
    for line in threads_part.lines() {
        if is_thread_header_line(line) {
            if let Some(frames) = current_frames.take() {
                if frames >= 2 {
                    threads_with_multiframe += 1;
                }
            }
            threads_total += 1;
            current_frames = Some(0);
        } else if let Some(frames) = current_frames.as_mut() {
            if is_stack_frame_line(line) {
                *frames += 1;
            }
        }
    }
    if let Some(frames) = current_frames {
        if frames >= 2 {
            threads_with_multiframe += 1;
        }
    }

    DumpAnalysis { exception_lines, exception_readable, exception_frames, threads_total, threads_with_multiframe }
}

fn contains_bytes_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn contains_utf16le_ascii_ci(haystack: &[u8], needle: &str) -> bool {
    let units: Vec<u16> = needle.encode_utf16().collect();
    let byte_len = units.len() * 2;
    if byte_len == 0 || haystack.len() < byte_len {
        return false;
    }
    haystack.windows(byte_len).any(|w| {
        units.iter().enumerate().all(|(i, &u)| {
            let got = u16::from_le_bytes([w[i * 2], w[i * 2 + 1]]);
            if u < 128 && got < 128 {
                (got as u8).eq_ignore_ascii_case(&(u as u8))
            } else {
                got == u
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dbgeng_exception_and_thread_stacks() {
        let sample = "\
Minidump doesn't have an exception context
rax=0000000000000000
00 00000000`0014f100 00007ff6`12345678 eu4_harmony_core!crash_switch+0x12
01 00000000`0014f140 00007ff6`12349999 eu4+0x769ea0
===THREADS===
.  0  Id: 1234.5678 Suspend: 0 Teb: 00000000`00200000 Unfrozen
 # Child-SP          RetAddr           Call Site
00 00000000`0014f100 00007ff6`12345678 eu4_harmony_core!crash_switch+0x12
01 00000000`0014f140 00007ff6`12349999 eu4+0x769ea0
   1  Id: 1234.5679 Suspend: 0 Teb: 00000000`00202000 Unfrozen
 # Child-SP          RetAddr           Call Site
00 00000000`0100f000 00007ffd`11111111 ntdll!NtWaitForSingleObject+0x14
01 00000000`0100f008 00007ffd`22222222 KERNELBASE!WaitForSingleObjectEx+0x8e
   2  Id: 1234.567a Suspend: 0 Teb: 00000000`00204000 Unfrozen
 # Child-SP          RetAddr           Call Site
00 00000000`0200f000 00000000`00000000 0x0
";
        let parsed = parse_dump_analysis(sample);
        assert!(parsed.exception_readable);
        assert_eq!(parsed.exception_frames, 2);
        assert_eq!(parsed.threads_total, 3);
        assert_eq!(parsed.threads_with_multiframe, 2);
    }
}
