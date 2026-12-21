//! `cargo xtask game`: isolated test games (GLOSSARY), whose claims follow the
//! test game's lifetime — created automatically by `game start` and released
//! automatically when the game ends or by `game stop` (docs/dev-tools.md#test-games).
//!
//! The claim's course is `course.rs`, over the computer as `machine.rs`
//! reaches it; its record and the decisions over it are `record.rs`. This
//! file reads the command line and gives the rest of xtask the claim's
//! operations on this computer.
mod course;
mod machine;
mod record;
#[cfg(test)]
pub(crate) mod recorded;
mod workspace;

use crate::{Args, Result};
pub use course::{Run, Starting};
use machine::ThisComputer;
use record::Claim;
#[cfg(test)]
pub use record::Process;
pub use record::{GameEnd, AT_ONCE};
use std::{path::Path, time::Duration};
pub(crate) use workspace::reset_synthetic_settings;

/// The owner `--owner` names, which every command of a claim needs.
pub fn owner(args: &Args) -> Result<String> {
    named_owner(args.value("owner"))
}

/// The owner `given`, which names the owner's test game and its pipe: made
/// of letters, digits, `.`, `_` and `-`, at most 64 of them. There is no
/// default: two runs that took the same one would share a test game.
pub fn named_owner(given: Option<&str>) -> Result<String> {
    let name = given.ok_or("--owner <name> is needed: it names the test game, as each command of the claim gives it")?;
    let fits = !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    match fits {
        true => Ok(name.to_string()),
        false => Err(format!("--owner {name:?}: letters, digits, '.', '_' and '-', at most 64 of them")),
    }
}

/// `owner`'s claim, once it is made.
pub fn held_by(owner: &str) -> Result<Claim> {
    course::held_by(&ThisComputer, owner)
}

/// The pipe of `owner`'s test game.
pub fn pipe_of(owner: &str) -> Result<String> {
    course::pipe_of(owner)
}

/// The user folder of `owner`'s test game.
pub fn user_dir(owner: &str) -> Result<std::path::PathBuf> {
    held_by(owner).map(|c| course::user_dir(&c))
}

/// The `eu4.exe` serving the test game `name`'s pipe, if any.
pub fn game_named(name: &str) -> Option<u32> {
    use machine::Machine as _;
    ThisComputer.serving(&pipe_of(name).ok()?)
}

/// `cargo xtask game <command>`.
pub fn run(raw: &[String]) -> Result<()> {
    let (command, rest) = raw.split_first().ok_or("cargo xtask game start | stop | status")?;
    if command == "follow" {
        return follow(rest);
    }
    let args = Args::parse_repeated(
        rest,
        &["sound", "visible", "player", "player-settings", "player-framework-settings", "player-playset"],
        &["purpose", "owner", "timeout", "game-dir", "seed"],
        &["save", "mod"],
    )?;
    match command.as_str() {
        "status" => course::status(&ThisComputer),
        "start" => start(&args).map(|_| ()),
        "stop" => course::stop_and_release(&ThisComputer, &owner(&args)?),
        "claim" | "release" => Err(format!(
            "game {command} was removed: `cargo xtask game start` claims automatically and the claim is released when the game ends or by `cargo xtask game stop`"
        )),
        other => Err(format!("unknown command game {other:?}; cargo xtask --help lists them")),
    }
}

/// `cargo xtask game follow <folder> <id> <pipe> [<owner> <auto|keep>]`: what
/// a claim's `follow.exe` runs, started by `game start`.
fn follow(rest: &[String]) -> Result<()> {
    match rest {
        [folder, id, pipe, owner, mode] => {
            let id = id.parse().map_err(|_| format!("{id}: a process id"))?;
            let auto_release = mode == "auto";
            machine::follow_games(Path::new(folder), id, pipe, Some(owner.as_str()), auto_release)
        }
        [folder, id, pipe] => {
            let id = id.parse().map_err(|_| format!("{id}: a process id"))?;
            machine::follow_games(Path::new(folder), id, pipe, None, false)
        }
        _ => Err("cargo xtask game follow <folder> <process id> <pipe> [<owner> <auto|keep>]".into()),
    }
}

/// Claims a test game for a run, as the scenario runner's, which the run
/// releases when it ends.
pub fn claim_for_run(owner: &str, purpose: &str, game_dir: &Path) -> Result<Run> {
    course::claim_for_run(&ThisComputer, owner, purpose, game_dir)
}

/// Plays `play` within `run`'s claim; then, whatever `play` comes to, ends
/// the test game and releases the claim.
pub fn play_within<T>(run: &Run, interrupted: &(dyn Fn() -> bool + Sync), play: impl FnOnce() -> Result<T>) -> Result<T> {
    course::play_within(&ThisComputer, run, interrupted, play)
}

/// The test game of a run within a claim, the scenario runner's, as the run
/// reaches its process: through the claim's machine, so that how a run's
/// game ends can be tried on a recorded one.
pub trait RunGame {
    /// The test game's process while it runs.
    fn game(&self) -> Option<u32>;
    /// Starts the test game hidden, waiting up to `wait` for its main menu:
    /// the seconds it took.
    fn start(&self, starting: &Starting, wait: Duration) -> Result<f64>;
    /// Ends the test game, if it runs.
    fn stop(&self) -> Result<()>;
    /// How its games have ended so far, as the claim follows them.
    fn ends(&self) -> Vec<GameEnd>;
    /// Waits before looking again.
    fn wait(&self, time: Duration);
    /// How many other `eu4.exe` processes run beside this claim's own game.
    fn others_running(&self) -> usize {
        0
    }
}

/// The test game of `owner`'s run on `m`.
pub struct InClaim<'m, M> {
    m: &'m M,
    owner: String,
    game_dir: std::path::PathBuf,
    /// Whether a start waiting for a place to run in gives up.
    given_up: fn() -> bool,
}

impl<M: machine::Machine> RunGame for InClaim<'_, M> {
    fn game(&self) -> Option<u32> {
        course::game_of_owner(self.m, &self.owner)
    }

    fn start(&self, starting: &Starting, wait: Duration) -> Result<f64> {
        course::start_game(self.m, &self.owner, &self.game_dir, starting, wait, &self.given_up)
    }

    fn stop(&self) -> Result<()> {
        course::stop_game(self.m, &self.owner)
    }

    fn ends(&self) -> Vec<GameEnd> {
        course::ends_of(self.m, &self.owner)
    }

    fn wait(&self, time: Duration) {
        self.m.wait(time);
    }

    fn others_running(&self) -> usize {
        let own = self.game();
        self.m.games().map(|all| all.into_iter().filter(|&id| Some(id) != own).count()).unwrap_or(0)
    }
}

/// The test game of `owner`'s run on this computer, started from
/// `game_dir`; a start waiting for a place to run in gives up once
/// `given_up`.
pub fn run_game(owner: &str, game_dir: &Path, given_up: fn() -> bool) -> InClaim<'static, ThisComputer> {
    InClaim { m: &ThisComputer, owner: owner.into(), game_dir: game_dir.into(), given_up }
}

/// The test game of `owner`'s run on the recorded computer `m`.
#[cfg(test)]
pub fn recorded_run_game<'m>(m: &'m recorded::Recorded, owner: &str) -> InClaim<'m, recorded::Recorded> {
    InClaim { m, owner: owner.into(), game_dir: recorded::GAME_DIR.into(), given_up: || false }
}

/// `cargo xtask game start`: automatically claims an isolated test game for
/// `--owner`, starts it (hidden and muted by default) and waits for its main
/// menu; the claim is released automatically when the game ends or via
/// `cargo xtask game stop`. `--purpose` records a short note for `status`.
/// `--visible` starts with its window shown from launch (still allowing
/// `desktop.hide` / `desktop.show` later), and `--sound` keeps its sound; the
/// two flags are independent. `--player` copies the player's game settings,
/// framework settings and active playset into the test game's user folder
/// (`--player-settings`, `--player-framework-settings` and `--player-playset`
/// choose them individually). `--seed` starts it with the game's own `-seed`;
/// each `--save` copies a save (explicit path or name in
/// `%LOCALAPPDATA%\eu4-harmony-dev\saves\`) into the test game's user folder
/// first, and each `--mod` puts a mod's folder in its playset, as a scenario's
/// test mods are.
fn start(args: &Args) -> Result<f64> {
    let wait = args
        .value("timeout")
        .map_or(Ok(eu4_harmony_client::start::WAIT), |v| v.parse().map(Duration::from_secs).map_err(|_| format!("--timeout {v}: seconds")))?;
    let owner = owner(args)?;
    let purpose = args.value("purpose").unwrap_or("");
    let starting = starting_from_args(args)?;
    course::launch(&ThisComputer, &owner, purpose, &args.game_dir()?, &starting, wait, &|| false)
}

fn starting_from_args(args: &Args) -> Result<Starting> {
    let seed = args.value("seed").map(|v| v.parse::<u32>().map_err(|_| format!("--seed {v}: a whole number below 2^32"))).transpose()?;
    let player = args.flag("player");
    let mods = args.values("mod").into_iter().map(std::path::PathBuf::from).collect();
    Ok(Starting {
        visible: args.flag("visible"),
        sound: args.flag("sound"),
        player_settings: player || args.flag("player-settings"),
        player_framework_settings: player || args.flag("player-framework-settings"),
        player_playset: player || args.flag("player-playset"),
        seed,
        saves: args.values("save"),
        options: None,
        mods,
        build: None,
        preserve_dlc_load: false,
        preserve_settings: false,
        corrupt_core: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_start(line: &str) -> Starting {
        let words: Vec<String> = line.split_whitespace().map(String::from).collect();
        let args = Args::parse_repeated(
            &words,
            &["sound", "visible", "player", "player-settings", "player-framework-settings", "player-playset"],
            &["purpose", "owner", "timeout", "game-dir", "seed"],
            &["save", "mod"],
        )
        .unwrap();
        starting_from_args(&args).unwrap()
    }

    #[test]
    fn player_flags_enable_all_or_individual_player_sources() {
        let clean = parse_start("--owner a");
        assert!(!clean.player_settings && !clean.player_framework_settings && !clean.player_playset);

        let all = parse_start("--owner a --visible --sound --player");
        assert!(all.visible && all.sound && all.player_settings && all.player_framework_settings && all.player_playset);

        let settings_only = parse_start("--owner a --player-settings --player-framework-settings");
        assert!(settings_only.player_settings && settings_only.player_framework_settings && !settings_only.player_playset);

        let playset_only = parse_start("--owner a --player-playset --mod D:\\mods\\extra");
        assert!(!playset_only.player_settings && !playset_only.player_framework_settings && playset_only.player_playset);
        assert_eq!(playset_only.mods, [std::path::PathBuf::from(r"D:\mods\extra")]);
    }

    #[test]
    fn removed_claim_and_release_commands_point_to_start_and_stop() {
        for sub in ["claim", "release"] {
            let err = run(&[sub.into(), "--owner".into(), "a".into()]).unwrap_err();
            assert!(err.contains("was removed") && err.contains("game start") && err.contains("game stop"), "{err}");
        }
    }
}
