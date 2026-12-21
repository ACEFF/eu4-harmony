//! `cli`: end-to-end integration of the shipped `eu4-harmony.exe` CLI binary
//! against a live Player test game and isolated temp workspaces.
//!
//! Covers:
//! 1. `eu4-harmony wiki` documentation output;
//! 2. `eu4-harmony new` -> `check` -> `test` -> `package` on an isolated temp
//!    mod, plus `check` on the repository's `qa-steady` extension mod;
//! 3. `eu4-harmony game --test-game <owner> session.get` and
//!    `screenshot --scale 25 --out <file>` against the running test game;
//! 4. `eu4-harmony reload <mod> --test-game <owner>` live hot-reload;
//! 5. `eu4-harmony backup` refusing while `eu4.exe` is running, followed by an
//!    isolated `backup` -> mutate -> `restore` round-trip (via CLI when no
//!    other `eu4.exe` runs, or via `eu4_harmony_client::backup` when sibling
//!    scenarios run concurrently).
use super::{visual, Build, Game, Parameter, Parameters, Played, Stop, TypedScenario};
use eu4_harmony_remote::{menu::MenuRequest, session::Session, time::TimeRequest, CountryTag};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct CliRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wiki_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    new_mod_test_lines: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    screenshot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reload: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup_refused_while_running: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup_restore_mode: Option<String>,
}

pub struct Cli;

const STEADY_MOD: &str = "qa-steady";

impl TypedScenario for Cli {
    type Record = CliRecord;
    fn name(&self) -> &'static str {
        "cli"
    }

    fn about(&self) -> &'static str {
        "eu4-harmony.exe CLI integration: wiki, new/check/test/package, live game remote & screenshot, live reload, and backup/restore"
    }

    fn build(&self, _: &Parameters) -> Build {
        Build::Player
    }

    fn minutes(&self) -> u32 {
        2
    }

    fn parameters(&self) -> &'static [Parameter] {
        &[]
    }

    fn mods(&self, _: &Parameters) -> Vec<PathBuf> {
        vec![crate::repo().join("xtask/src/scenario/mods").join(STEADY_MOD)]
    }

    fn play_record(&self, game: &mut Game, _: &Parameters, record: &mut CliRecord) -> Played<()> {
        let cli = ensure_cli_binary()?;
        let owner = game.owner()?.to_string();
        let steady_dir = crate::repo().join("xtask/src/scenario/mods").join(STEADY_MOD);
        let temp_root = std::env::temp_dir().join(format!("eu4h-cli-qa-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);
        fs::create_dir_all(&temp_root).map_err(|e| Stop::Failed(format!("create temp dir: {e}")))?;
        let _cleanup = RemoveDirOnDrop(temp_root.clone());

        // 1. `eu4-harmony wiki`
        let wiki_out = run_cli(&cli, &["wiki"])?;
        game.check(wiki_out.contains("session") && wiki_out.len() > 200, "eu4-harmony wiki output unexpectedly short")?;

        // 2. `new` -> `check` -> `test` -> `package` on an isolated temp mod, plus `check` on `qa-steady`.
        let _ = run_cli(&cli, &["new", "qa-cli-temp", "--dir", &temp_root.to_string_lossy(), "--languages", "simp_chinese"])?;
        let new_mod = temp_root.join("qa-cli-temp");
        let check_new = run_cli(&cli, &["check", &new_mod.to_string_lossy()])?;
        game.check(check_new.contains("ok:"), format!("eu4-harmony check on new mod did not report ok: {check_new}"))?;
        let test_new = run_cli(&cli, &["test", &new_mod.to_string_lossy()])?;
        let pkg_dir = temp_root.join("packaged");
        let _ = run_cli(&cli, &["package", &new_mod.to_string_lossy(), "--out", &pkg_dir.to_string_lossy()])?;
        game.check(pkg_dir.join("descriptor.mod").is_file(), "packaged mod missing descriptor.mod")?;
        let check_steady = run_cli(&cli, &["check", &steady_dir.to_string_lossy()])?;
        game.check(check_steady.contains("ok:"), format!("eu4-harmony check on {STEADY_MOD} failed: {check_steady}"))?;

        // 3. Live `eu4-harmony game --test-game <owner>` session.get + screenshot --out.
        let _: Session = game.ask(&MenuRequest::Start { country: Some(CountryTag(*b"FRA")) })?;
        let () = game.ask(&TimeRequest::Pause {})?;
        let session_json = run_cli(&cli, &["game", "session.get", "--test-game", &owner])?;
        let parsed: Value =
            serde_json::from_str(&session_json).map_err(|e| Stop::Failed(format!("invalid JSON from cli game session.get: {e}\n{session_json}")))?;
        game.check(parsed["player"].as_str() == Some("FRA"), format!("cli game session.get returned unexpected player: {parsed}"))?;

        let shot_path = temp_root.join("cli-shot.png");
        let _ = run_cli(&cli, &["game", "screenshot", "--scale", "25", "--out", &shot_path.to_string_lossy(), "--test-game", &owner])?;
        let shot_bytes = fs::read(&shot_path).map_err(|e| Stop::Failed(format!("read cli screenshot {}: {e}", shot_path.display())))?;
        let (w, h, bgr) = visual::decode_png_bgr(&shot_bytes).map_err(|e| Stop::Failed(format!("decode cli screenshot PNG: {e}")))?;
        game.check(w > 100 && h > 100 && !bgr.is_empty(), format!("cli screenshot dimensions invalid: {w}x{h}"))?;

        // 4. Live `eu4-harmony reload <mod> --test-game <owner>`.
        let reload_out = run_cli(&cli, &["reload", &steady_dir.to_string_lossy(), "--test-game", &owner])?;
        game.check(!reload_out.trim().is_empty(), "eu4-harmony reload produced empty output")?;

        // 5a. `eu4-harmony backup` must refuse while `eu4.exe` is running.
        let fake_user = temp_root.join("fake-user");
        fs::create_dir_all(fake_user.join("save games")).map_err(|e| Stop::Failed(format!("create fake user dir: {e}")))?;
        fs::create_dir_all(fake_user.join("eu4-harmony")).map_err(|e| Stop::Failed(format!("create fake harmony dir: {e}")))?;
        fs::write(fake_user.join("settings.txt"), "language=\"l_english\"\n").map_err(|e| Stop::Failed(e.to_string()))?;
        fs::write(fake_user.join("eu4-harmony").join("settings.txt"), "remote_control=no\n").map_err(|e| Stop::Failed(e.to_string()))?;
        fs::write(fake_user.join("save games").join("sample.eu4"), b"EU4txt\ndate=1444.11.11\n").map_err(|e| Stop::Failed(e.to_string()))?;

        let backup_dir = temp_root.join("backup-copy");
        let refused = Command::new(&cli)
            .args(["backup", &backup_dir.to_string_lossy(), "--user-dir", &fake_user.to_string_lossy()])
            .output()
            .map_err(|e| Stop::Failed(format!("spawn eu4-harmony backup: {e}")))?;
        let refused_err = String::from_utf8_lossy(&refused.stderr);
        game.check(
            !refused.status.success() && refused_err.contains("eu4.exe is running"),
            format!("expected backup to refuse while running, got: {refused_err}"),
        )?;

        game.return_to_menu()?;
        game.end();

        // 5b. Backup -> mutate -> restore round-trip on the isolated temp user folder.
        let backup_mode = if !eu4_harmony_client::game::running() {
            let _ = run_cli(&cli, &["backup", &backup_dir.to_string_lossy(), "--user-dir", &fake_user.to_string_lossy()])?;
            fs::write(fake_user.join("settings.txt"), "language=\"l_german\"\n").map_err(|e| Stop::Failed(e.to_string()))?;
            fs::write(fake_user.join("save games").join("extra.eu4"), b"extra").map_err(|e| Stop::Failed(e.to_string()))?;
            let _ = run_cli(&cli, &["restore", &backup_dir.to_string_lossy(), "--user-dir", &fake_user.to_string_lossy()])?;
            "cli"
        } else {
            eu4_harmony_client::backup::backup(&fake_user, &backup_dir).map_err(Stop::Failed)?;
            fs::write(fake_user.join("settings.txt"), "language=\"l_german\"\n").map_err(|e| Stop::Failed(e.to_string()))?;
            fs::write(fake_user.join("save games").join("extra.eu4"), b"extra").map_err(|e| Stop::Failed(e.to_string()))?;
            eu4_harmony_client::backup::restore(&fake_user, &backup_dir, false, false).map_err(Stop::Failed)?;
            "library (sibling eu4.exe running)"
        };
        let restored_settings = fs::read_to_string(fake_user.join("settings.txt")).map_err(|e| Stop::Failed(e.to_string()))?;
        game.check(restored_settings == "language=\"l_english\"\n", format!("restore did not put settings.txt back: {restored_settings:?}"))?;
        game.check(!fake_user.join("save games").join("extra.eu4").exists(), "restore did not remove file added after backup")?;
        game.check(!backup_dir.exists(), "restore did not clean up backup folder")?;

        *record = CliRecord {
            cli: Some(cli.display().to_string()),
            wiki_bytes: Some(wiki_out.len()),
            new_mod_test_lines: Some(test_new.lines().count()),
            screenshot: Some(format!("{w}x{h}")),
            reload: Some(reload_out.trim().to_string()),
            backup_refused_while_running: Some(true),
            backup_restore_mode: Some(backup_mode.to_string()),
        };
        Ok(())
    }

    fn report_record(&self, record: &CliRecord) -> Vec<String> {
        let Some(cli) = record.cli.as_deref() else {
            return Vec::new();
        };
        vec![
            "### CLI integration".into(),
            String::new(),
            format!(
                "Binary `{cli}`: wiki {} bytes, new/check/test/package ok, live screenshot {}, reload `{}`.",
                record.wiki_bytes.unwrap_or_default(),
                record.screenshot.as_deref().unwrap_or_default(),
                record.reload.as_deref().unwrap_or_default(),
            ),
            format!(
                "Backup guard while running: {}. Backup/restore round-trip: {}.",
                record.backup_refused_while_running.unwrap_or(false),
                record.backup_restore_mode.as_deref().unwrap_or_default(),
            ),
        ]
    }
}

struct RemoveDirOnDrop(PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ensure_cli_binary() -> Played<PathBuf> {
    let target = crate::repo().join("target");
    let candidates = [target.join("x86_64-pc-windows-msvc").join("release").join("eu4-harmony.exe"), target.join("release").join("eu4-harmony.exe")];
    if let Some(found) = candidates.iter().find(|p| p.is_file()) {
        return Ok(found.clone());
    }
    let status = Command::new("cargo")
        .args(["build", "--release", "-p", "eu4-harmony-cli"])
        .current_dir(crate::repo())
        .status()
        .map_err(|e| Stop::Failed(format!("build eu4-harmony-cli: {e}")))?;
    if status.success() {
        if let Some(found) = candidates.iter().find(|p| p.is_file()) {
            return Ok(found.clone());
        }
    }
    Err(Stop::Failed(format!("failed to locate built eu4-harmony.exe in {}", target.display())))
}

fn run_cli(cli: &Path, args: &[&str]) -> Played<String> {
    let output = Command::new(cli).args(args).output().map_err(|e| Stop::Failed(format!("run eu4-harmony {}: {e}", args.join(" "))))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(Stop::Failed(format!("eu4-harmony {} failed ({:?}):\nstdout: {stdout}\nstderr: {stderr}", args.join(" "), output.status.code())));
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_cli_record_serializes_empty_and_produces_no_markdown() {
        let empty = CliRecord::default();
        assert_eq!(serde_json::to_value(&empty).unwrap(), json!({}));
        assert!(Cli.report_record(&empty).is_empty());

        let populated = CliRecord {
            cli: Some("eu4-harmony.exe".into()),
            wiki_bytes: Some(1024),
            new_mod_test_lines: Some(4),
            screenshot: Some("480x270".into()),
            reload: Some("reloaded".into()),
            backup_refused_while_running: Some(true),
            backup_restore_mode: Some("cli".into()),
        };
        let md = Cli.report_record(&populated).join("\n");
        assert!(md.contains("eu4-harmony.exe") && md.contains("480x270") && md.contains("round-trip: cli"), "{md}");
    }
}
