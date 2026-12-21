//! The claim's course: a standalone test game claims before starting and
//! releases automatically when the game ends (or via `game stop`), keeping its
//! logs and removing private runtime files; at most [`AT_ONCE`] test games run
//! at once, a start waiting for a place while they run; and a multi-launch
//! run, such as the scenario runner's, holds a claim across restarts from
//! `claim_for_run` to `play_within`'s release (docs/dev-tools.md#test-games).
//! It reaches the computer only through [`Machine`], so that the order of its
//! writes of the record against what it does to the games and the folders is
//! what the tests below follow.
use super::machine::{Kept, Machine, ProxyStatus, StartedGame};
use super::record::{self, Claim, Found, GameEnd, Process, Seen, State, AT_ONCE};
use crate::Result;
use eu4_harmony_client::start::{Start, TestGame};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// How a test game is started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Starting {
    /// Start with the window shown from launch (instead of `-harmony_hidden`).
    pub visible: bool,
    /// Keep audio enabled (instead of `-harmony_mute`).
    pub sound: bool,
    /// Copy the player's game settings into the test game's user folder.
    pub player_settings: bool,
    /// Copy the player's framework settings into the test game's user folder.
    pub player_framework_settings: bool,
    /// Copy the player's active playset (relocated `.mod` descriptors) into
    /// the test game's user folder before layering any `--mod` test mods.
    pub player_playset: bool,
    pub seed: Option<u32>,
    /// The saves to copy (explicit paths or names from `%LOCALAPPDATA%\eu4-harmony-dev\saves\`) into the test game's user folder.
    pub saves: Vec<String>,
    /// The developer tools' options to start the core with, in place of this
    /// checkout's `dev.toml`.
    pub options: Option<String>,
    /// Test mods, folders of Harmony mods, put in the test game's playset
    /// ; a start with none takes them out.
    pub mods: Vec<PathBuf>,
    /// The folder of the build to start the core of, in place of this
    /// checkout's last build: a copy of a build of its, made aside so that
    /// another build may follow while this one plays.
    pub build: Option<PathBuf>,
    /// Leave the test game's `dlc_load.json` untouched on launch (for testing
    /// missing or corrupt playset recovery).
    pub preserve_dlc_load: bool,
    /// Leave the test game's synthetic `settings.txt` and
    /// `eu4-harmony/settings.txt` untouched on launch (for multi-phase
    /// scenarios that edit settings before restarting).
    pub preserve_settings: bool,
    /// Point `-harmony_core` at a non-PE dummy DLL containing only client
    /// launch marker strings so `version.dll` exercises its live load-failure
    /// path.
    pub corrupt_core: bool,
}

/// How often a start waiting for a place looks whether one is free.
const PLACE_LOOKS_EVERY: Duration = Duration::from_secs(5);
/// How long `launch` or `stop` waits for a previous follower/releaser to finish
/// releasing the same owner's claim.
const FINISH_WAIT_STEPS: usize = 40;
const FINISH_POLL: Duration = Duration::from_millis(250);

/// What this process sees now, for a look at the record.
fn seen<M: Machine>(m: &M) -> Seen<'_> {
    Seen { me: m.me(), alive: Box::new(|p| m.alive(p)) }
}

/// The pipe of `owner`'s test game.
pub fn pipe_of(owner: &str) -> Result<String> {
    eu4_harmony_remote::pipe_of(Some(owner))
}

/// The claim's test game's user folder.
pub fn user_dir(claim: &Claim) -> PathBuf {
    Path::new(&claim.folder).join("user")
}

/// `owner`'s claim, once its folder is made.
pub fn held_by<M: Machine>(m: &M, owner: &str) -> Result<Claim> {
    match m.locked(|s| s.of(owner).cloned())? {
        Some(c) if c.ready => Ok(c),
        Some(_) => Err(format!("{owner}'s test game is being set up")),
        None => Err(format!("{owner} has no active test game")),
    }
}

/// The process of the claim's test game while it runs: the one it was
/// started as, or the one serving its pipe, which a restart started.
fn game_of<M: Machine>(m: &M, claim: &Claim) -> Option<u32> {
    claim.game.filter(|g| m.alive(g)).map(|g| g.id).or_else(|| m.serving(&pipe_of(&claim.owner).ok()?))
}

/// The process of `owner`'s test game while it runs.
pub fn game_of_owner<M: Machine>(m: &M, owner: &str) -> Option<u32> {
    game_of(m, &held_by(m, owner).ok()?)
}

/// How the games of `owner`'s test game have ended so far, as its follower
/// wrote them; none when `owner` has no active test game.
pub fn ends_of<M: Machine>(m: &M, owner: &str) -> Vec<GameEnd> {
    held_by(m, owner).map(|c| m.ends(Path::new(&c.folder))).unwrap_or_default()
}

/// Verifies that `game_dir` has an up-to-date framework proxy (`version.dll`).
fn require_proxy<M: Machine>(m: &M, game_dir: &Path) -> Result<()> {
    match m.proxy_status(game_dir) {
        ProxyStatus::Ready => Ok(()),
        ProxyStatus::Missing => Err(format!(
            "Harmony's proxy version.dll is not installed in {}: run `cargo build --release` and `cargo xtask install` with the game closed first",
            game_dir.display()
        )),
        ProxyStatus::Outdated => Err(format!(
            "the framework's proxy in {} cannot load a test game's core: run `cargo xtask install` with the game closed to update it",
            game_dir.display()
        )),
    }
}

/// Whether `claim` has no live game and no live process owning it. Checks fast
/// process liveness before probing the named pipe.
fn is_orphaned<M: Machine>(m: &M, claim: &Claim, seen: &Seen) -> bool {
    if !claim.orphaned(seen, false) {
        return false;
    }
    game_of(m, claim).is_none()
}

/// Reaps claims that were cut short while their folder was made, or ready
/// claims whose game, starter, runner, follower and releaser have all ended
/// (for example if `follow.exe` was terminated externally).
fn reap_stale<M: Machine>(m: &M, skip_owner: Option<&str>) -> Result<()> {
    let me = m.me();
    let (cut, orphaned) = m.locked(|s| {
        let seen = seen(m);
        let mut cut = Vec::new();
        let mut orphaned = Vec::new();
        let mut kept = Vec::with_capacity(s.claims.len());
        for mut c in s.claims.drain(..) {
            if c.cut_short(&seen) {
                cut.push(c);
            } else if skip_owner != Some(c.owner.as_str()) && is_orphaned(m, &c, &seen) {
                c.releasing = Some(me);
                orphaned.push(c.clone());
                kept.push(c);
            } else {
                kept.push(c);
            }
        }
        s.claims = kept;
        (cut, orphaned)
    })?;
    for c in &cut {
        m.say(&format!("{}'s claim was cut short while it was made; its folder goes", c.owner));
        let _ = m.remove_folder(Path::new(&c.folder));
    }
    for c in &orphaned {
        let folder = Path::new(&c.folder);
        m.mark_released(folder);
        m.stop_following(folder);
        match m.keep_and_remove(folder) {
            Ok(kept) => {
                let _ = m.locked(|s| s.claims.retain(|entry| !(entry.owner == c.owner && entry.folder == c.folder)));
                if kept.any {
                    m.say(&format!("cleaned up ended test game {} (kept: {})", c.owner, folder.join("kept").display()));
                } else {
                    m.say(&format!("cleaned up ended test game {}", c.owner));
                }
            }
            Err(e) => {
                let _ = m.locked(|s| {
                    if let Some(entry) = s.claims.iter_mut().find(|entry| entry.owner == c.owner && entry.folder == c.folder) {
                        entry.releasing = None;
                    }
                });
                m.say(&format!("could not clean up ended test game {}: {e}", c.owner));
            }
        }
    }
    Ok(())
}

/// Waits briefly if `owner`'s previous game has ended and its follower or a
/// concurrent `stop` is still finishing release (or checking for a vanilla
/// restart).
fn wait_finishing<M: Machine>(m: &M, owner: &str) -> Result<()> {
    for _ in 0..FINISH_WAIT_STEPS {
        let finishing = m.locked(|s| {
            let Some(c) = s.of(owner) else { return false };
            let seen = seen(m);
            c.finishing(&seen, game_of(m, c).is_some())
        })?;
        if !finishing {
            return Ok(());
        }
        m.wait(FINISH_POLL);
    }
    Ok(())
}

/// Creates a new claim record and its synthetic user folder. When `runner` is
/// `None`, `maker` stays set after `ready = true` so the claim is protected
/// while `launch` waits for a place and starts the game.
fn create_claim<M: Machine>(m: &M, owner: &str, purpose: &str, game_dir: &Path, runner: Option<Process>) -> Result<Claim> {
    require_proxy(m, game_dir)?;
    reap_stale(m, None)?;
    if runner.is_none() {
        wait_finishing(m, owner)?;
        reap_stale(m, None)?;
    }
    let claims = m.claims()?;
    let seen = seen(m);
    let mut created: Option<Claim> = None;
    let mut existing: Option<(Claim, Option<u32>)> = None;
    let (found, cut) = m.locked(|s| {
        let (found, cut) = record::look(owner, s, &seen);
        match found {
            Found::Free => {
                let (since, stamp) = m.stamps();
                let folder = claims.join(format!("{owner}-{stamp}"));
                let claim = Claim {
                    owner: owner.to_string(),
                    purpose: purpose.to_string(),
                    checkout: crate::repo().display().to_string(),
                    since,
                    folder: folder.display().to_string(),
                    maker: Some(m.me()),
                    ready: false,
                    game: None,
                    starting: None,
                    runner,
                    follower: None,
                    releasing: None,
                };
                s.claims.push(claim.clone());
                created = Some(claim);
            }
            Found::Held => {
                if let Some(c) = s.of(owner).cloned() {
                    let pid = game_of(m, &c);
                    existing = Some((c, pid));
                }
            }
            Found::BeingMade(_) => {}
        }
        (found, cut)
    })?;
    for c in &cut {
        m.say(&format!("{}'s claim was cut short while it was made; its folder goes", c.owner));
        m.remove_folder(Path::new(&c.folder))?;
    }
    match found {
        Found::Held => {
            if let Some((held, Some(id))) = existing {
                Err(format!("{}'s test game runs already (eu4.exe {id}); cargo xtask game stop ends it", held.owner))
            } else if let Some((held, None)) = existing {
                Err(format!("{owner} holds a test game already: {}", held.describe()))
            } else {
                Err(format!("{owner} holds a test game already"))
            }
        }
        Found::BeingMade(why) => Err(why),
        Found::Free => {
            let mut claim = created.expect("Free branch created claim");
            let folder = PathBuf::from(&claim.folder);
            if let Err(e) = m.make_folder(&folder) {
                let _ = m.remove_folder(&folder);
                m.locked(|s| s.claims.retain(|c| !(c.owner == owner && c.folder == claim.folder)))?;
                return Err(format!("the test game's folder could not be made, so it is not claimed: {e}"));
            }
            m.locked(|s| {
                if let Some(c) = s.claims.iter_mut().find(|c| c.owner == owner && c.folder == claim.folder) {
                    c.ready = true;
                    if runner.is_some() {
                        c.maker = None;
                    }
                    claim = c.clone();
                }
            })?;
            Ok(claim)
        }
    }
}

/// Removes `claim` from the record and deletes its folder (used when setup
/// fails before a game process is ever launched).
fn discard_claim<M: Machine>(m: &M, claim: &Claim) {
    let _ = m.remove_folder(Path::new(&claim.folder));
    let _ = m.locked(|s| s.claims.retain(|c| !(c.owner == claim.owner && c.folder == claim.folder)));
}

/// Ends the game of a claim being released and keeps its logs.
fn end_and_keep<M: Machine>(m: &M, claim: &Claim) -> Result<(Vec<GameEnd>, Kept)> {
    let folder = Path::new(&claim.folder);
    m.mark_released(folder);
    if let Some(id) = game_of(m, claim) {
        m.end_game(id)?;
    }
    m.stop_following(folder);
    let ends = m.ends(folder);
    let kept = m.keep_and_remove(folder)?;
    Ok((ends, kept))
}

/// Prints the release summary for `claim`.
fn report_release<M: Machine>(m: &M, claim: &Claim, ends: &[GameEnd], kept: Kept) {
    m.say(&format!("released {}'s test game, held since {}", claim.owner, claim.since));
    for end in ends {
        m.say(&format!("  {}", end.describe()));
    }
    let crashed = kept.crashed || ends.iter().any(GameEnd::crashed);
    m.say(if crashed { "  the game crashed" } else { "  the game did not crash" });
    if kept.any || !ends.is_empty() || crashed {
        m.say(&format!("  kept: {}", Path::new(&claim.folder).join("kept").display()));
    }
}

/// The owners of the test games that run or are being started.
fn running<M: Machine>(m: &M, state: &State) -> Vec<String> {
    let runs = |c: &&Claim| game_of(m, c).is_some() || c.starting.is_some_and(|p| m.alive(&p));
    state.claims.iter().filter(runs).map(|c| c.owner.clone()).collect()
}

/// Takes one of the [`AT_ONCE`] places of running test games for `owner`'s
/// start, waiting while the others have them all, until `given_up`.
fn take_place<M: Machine>(m: &M, owner: &str, given_up: &dyn Fn() -> bool) -> Result<()> {
    let me = m.me();
    let mut told = false;
    loop {
        let others = m.locked(|s| {
            let others: Vec<String> = running(m, s).into_iter().filter(|o| o != owner).collect();
            if others.len() < AT_ONCE {
                if let Some(c) = s.of_mut(owner) {
                    c.starting = Some(me);
                }
            }
            others
        })?;
        if others.len() < AT_ONCE {
            return Ok(());
        }
        if given_up() {
            return Err(format!("given up waiting for one of the {AT_ONCE} test games that run at once"));
        }
        if !told {
            m.say(&format!("{AT_ONCE} test games run already ({}); waiting for one of them to end", others.join(", ")));
            told = true;
        }
        m.wait(PLACE_LOOKS_EVERY);
    }
}

enum StartError {
    /// Failed before invoking `start_game` (no game process ran).
    Prepare(String),
    /// Failed during `start_game` (the game may have written logs or crashed).
    Start(String),
}

impl StartError {
    fn into_message(self) -> String {
        match self {
            Self::Prepare(e) | Self::Start(e) => e,
        }
    }
}

/// Claims a test game for `owner`, starts it with `starting`, and attaches
/// `follow.exe` with auto-release so the claim ends when the game ends. Any
/// failure cleans up or releases the claim automatically.
pub fn launch<M: Machine>(m: &M, owner: &str, purpose: &str, game_dir: &Path, starting: &Starting, wait: Duration, given_up: &dyn Fn() -> bool) -> Result<f64> {
    let claim = create_claim(m, owner, purpose, game_dir, None)?;
    if let Err(e) = take_place(m, owner, given_up) {
        discard_claim(m, &claim);
        return Err(e);
    }
    match start_in_place(m, owner, &claim, game_dir, starting, wait, true) {
        Ok(seconds) => {
            let folder = Path::new(&claim.folder);
            m.say(&format!("started test game {owner}: {}", folder.display()));
            m.say(&format!("  ask it with eu4-harmony game --test-game {owner} ..., or with EU4_HARMONY_TEST_GAME={owner}"));
            m.say(&format!("  logs will be kept in {} when the game ends", folder.join("kept").display()));
            Ok(seconds)
        }
        Err(StartError::Prepare(e)) => {
            discard_claim(m, &claim);
            Err(e)
        }
        Err(StartError::Start(e)) => {
            let _ = m.locked(|s| {
                if let Some(c) = s.claims.iter_mut().find(|c| c.owner == owner && c.folder == claim.folder) {
                    c.starting = None;
                    c.releasing = Some(m.me());
                }
            });
            match end_and_keep(m, &claim) {
                Ok((ends, kept)) => {
                    let _ = m.locked(|s| s.claims.retain(|c| !(c.owner == owner && c.folder == claim.folder)));
                    if !ends.is_empty() || kept.any || kept.crashed {
                        report_release(m, &claim, &ends, kept);
                    }
                }
                Err(release_err) => {
                    let _ = m.locked(|s| {
                        if let Some(c) = s.claims.iter_mut().find(|c| c.owner == owner && c.folder == claim.folder) {
                            c.releasing = None;
                        }
                    });
                    return Err(format!("{e}; releasing the test game: {release_err}"));
                }
            }
            Err(e)
        }
    }
}

/// Starts `owner`'s test game inside an already-held run claim (such as the
/// scenario runner's), waiting for a place while [`AT_ONCE`] other test games
/// run, then up to `wait` for its main menu. `follow.exe` records exit codes
/// without auto-releasing, because the run itself releases the claim in
/// [`play_within`].
pub fn start_game<M: Machine>(m: &M, owner: &str, game_dir: &Path, starting: &Starting, wait: Duration, given_up: &dyn Fn() -> bool) -> Result<f64> {
    let claim = held_by(m, owner)?;
    if let Some(id) = game_of(m, &claim) {
        return Err(format!("{owner}'s test game runs already (eu4.exe {id}); cargo xtask game stop ends it"));
    }
    take_place(m, owner, given_up)?;
    let started = start_in_place(m, owner, &claim, game_dir, starting, wait, false).map_err(StartError::into_message);
    m.locked(|s| s.of_mut(owner).map(|c| c.starting = None))?;
    started
}

/// Starts the claim's test game, which has a place to run in.
fn start_in_place<M: Machine>(
    m: &M,
    owner: &str,
    claim: &Claim,
    game_dir: &Path,
    starting: &Starting,
    wait: Duration,
    auto_release: bool,
) -> std::result::Result<f64, StartError> {
    let folder = Path::new(&claim.folder);
    let core = m.prepare_start(folder, game_dir, starting).map_err(StartError::Prepare)?;
    let user = user_dir(claim);
    let log = user.join("eu4-harmony").join("logs").join("core.log");
    let test_game = TestGame { name: owner.to_string(), user_dir: user, core };
    let start = Start { hidden: !starting.visible, mute: !starting.sound, seed: starting.seed, user_dir: None, test_game: Some(test_game) };
    // A game that ends before its main menu is followed by no `follow.exe`,
    // so the start records its end, for the release to tell of.
    let (started, seconds) = m.start_game(game_dir, &log, &start, wait).map_err(|failed| {
        if let Some(ended) = failed.ended {
            m.record_end(folder, Process { id: ended.id, started: ended.started }, ended.code);
        }
        StartError::Start(failed.message)
    })?;
    let game = started.process();
    m.locked(|s| s.of_mut(owner).map(|c| c.game = Some(game))).map_err(StartError::Start)?;
    let pipe = start.pipe().map_err(StartError::Start)?;
    let follower = match m.follow(folder, owner, started, &pipe, auto_release) {
        Ok(follower) => follower,
        Err(e) => {
            m.say(&format!("its end will not be followed: {e}"));
            None
        }
    };
    m.locked(|s| {
        if let Some(c) = s.of_mut(owner) {
            c.follower = follower;
            c.starting = None;
            c.maker = None;
        }
    })
    .map_err(StartError::Start)?;
    Ok(seconds)
}

/// Ends `owner`'s test game without releasing its claim (used by `scenario`
/// and `saves generate` between restarts inside [`play_within`]).
pub fn stop_game<M: Machine>(m: &M, owner: &str) -> Result<()> {
    let claim = held_by(m, owner)?;
    match game_of(m, &claim) {
        Some(id) => {
            m.end_game(id)?;
            m.say("the test game is closed");
        }
        None => m.say("the test game was not running"),
    }
    Ok(())
}

/// Automatically releases a game-instance-bound claim when `follow.exe` sees
/// the game has ended (and is not restarting). Never touches runner-owned
/// claims or claims already being released by another process.
pub fn auto_release<M: Machine>(m: &M, owner: &str, folder: &Path) -> Result<()> {
    let me = m.me();
    let claim = m.locked(|s| {
        let seen = seen(m);
        let c = s.claims.iter_mut().find(|c| c.owner == owner && Path::new(&c.folder) == folder)?;
        if c.runner.is_some() || c.releasing_by_other(&seen) || game_of(m, c).is_some() {
            return None;
        }
        c.releasing = Some(me);
        Some(c.clone())
    })?;
    let Some(claim) = claim else { return Ok(()) };
    match m.keep_and_remove(folder) {
        Ok(_) => {
            m.locked(|s| s.claims.retain(|c| !(c.owner == claim.owner && c.folder == claim.folder)))?;
            Ok(())
        }
        Err(e) => {
            let _ = m.locked(|s| {
                if let Some(c) = s.claims.iter_mut().find(|c| c.owner == claim.owner && c.folder == claim.folder) {
                    c.releasing = None;
                }
            });
            Err(e)
        }
    }
}

/// `cargo xtask game stop --owner <name>`: ends `owner`'s test game (if still
/// running) and releases its claim, keeping logs and crash folders in `kept\`.
pub fn stop_and_release<M: Machine>(m: &M, owner: &str) -> Result<()> {
    reap_stale(m, Some(owner))?;
    let me = m.me();
    loop {
        enum Action {
            Release(Box<Claim>),
            WaitOther(String),
            Missing,
            ManagedByRunner(u32),
        }
        let action = m.locked(|s| {
            let seen = seen(m);
            let Some(c) = s.of_mut(owner) else { return Action::Missing };
            if c.releasing_by_other(&seen) {
                return Action::WaitOther(c.folder.clone());
            }
            if let Some(runner) = c.runner.filter(|p| *p != me && m.alive(p)) {
                return Action::ManagedByRunner(runner.id);
            }
            c.releasing = Some(me);
            Action::Release(Box::new(c.clone()))
        })?;
        match action {
            Action::Missing => return Err(format!("{owner} has no active test game")),
            Action::ManagedByRunner(pid) => {
                return Err(format!("{owner}'s test game is managed by a running task (process {pid}); interrupt that task instead"));
            }
            Action::WaitOther(folder) => {
                let mut gone = false;
                for _ in 0..FINISH_WAIT_STEPS {
                    m.wait(FINISH_POLL);
                    let still_releasing = m.locked(|s| {
                        let seen = seen(m);
                        s.of(owner).map(|c| c.releasing_by_other(&seen))
                    })?;
                    match still_releasing {
                        None => {
                            gone = true;
                            break;
                        }
                        Some(true) => {}
                        Some(false) => break,
                    }
                }
                if gone {
                    m.say(&format!("{owner}'s test game had already ended and was released"));
                    m.say(&format!("  kept: {}", Path::new(&folder).join("kept").display()));
                    return Ok(());
                }
            }
            Action::Release(claim) => {
                let outcome = end_and_keep(m, &claim);
                match outcome {
                    Ok((ends, kept)) => {
                        m.locked(|s| s.claims.retain(|c| !(c.owner == claim.owner && c.folder == claim.folder)))?;
                        report_release(m, &claim, &ends, kept);
                        return Ok(());
                    }
                    Err(e) => {
                        let _ = m.locked(|s| {
                            if let Some(c) = s.claims.iter_mut().find(|c| c.owner == claim.owner && c.folder == claim.folder) {
                                c.releasing = None;
                            }
                        });
                        return Err(e);
                    }
                }
            }
        }
    }
}

/// Releases `owner`'s run-owned claim (called by [`play_within`]): ends its
/// game, keeps its logs, removes the rest of its folder, and only then takes
/// it out of the record.
pub fn release<M: Machine>(m: &M, owner: &str) -> Result<()> {
    let me = m.me();
    let claim = m
        .locked(|s| {
            let c = s.of_mut(owner)?;
            c.releasing = Some(me);
            Some(c.clone())
        })?
        .ok_or_else(|| format!("{owner} has no active test game"))?;
    let (ends, kept) = match end_and_keep(m, &claim) {
        Ok(res) => res,
        Err(e) => {
            let _ = m.locked(|s| {
                if let Some(c) = s.claims.iter_mut().find(|c| c.owner == claim.owner && c.folder == claim.folder) {
                    c.releasing = None;
                }
            });
            return Err(e);
        }
    };
    m.locked(|s| s.claims.retain(|c| !(c.owner == claim.owner && c.folder == claim.folder)))?;
    report_release(m, &claim, &ends, kept);
    Ok(())
}

/// Says which test games are active, which `eu4.exe` are no test game's, and
/// what no claim refers to; cleans up any ended claims left behind first.
pub fn status<M: Machine>(m: &M) -> Result<()> {
    reap_stale(m, None)?;
    let state: State = m.locked(|s| s.clone())?;
    let seen = seen(m);
    m.say(&format!("{} test games active, {} of them running, {AT_ONCE} at most", state.claims.len(), running(m, &state).len()));
    let mut theirs = Vec::new();
    for c in &state.claims {
        m.say(&format!("  {}", c.describe()));
        m.say(&format!("    folder: {}", c.folder));
        match game_of(m, c) {
            Some(id) => {
                m.say(&format!("    eu4.exe {id}, on {}", pipe_of(&c.owner)?));
                theirs.push(id);
            }
            None if !c.ready => m.say("    being set up"),
            None if c.starting.is_some_and(|p| m.alive(&p)) => m.say("    starting"),
            None if c.releasing_by_other(&seen) => m.say("    releasing"),
            None if c.finishing(&seen, false) => m.say("    ending"),
            None if c.maker.is_some_and(|p| m.alive(&p)) => m.say("    waiting for a place"),
            None if c.runner.is_some_and(|p| m.alive(&p)) => m.say("    between runs"),
            None => m.say("    not running"),
        }
    }
    match m.games() {
        Ok(games) => {
            let others: Vec<String> = games.iter().filter(|g| !theirs.contains(g)).map(u32::to_string).collect();
            if !others.is_empty() {
                m.say(&format!("eu4.exe no test game's (the player's, or an older checkout's): {}", others.join(", ")));
            }
        }
        Err(e) => m.say(&format!("the eu4.exe that run cannot be told: {e}")),
    }
    m.leftovers(&state)?.iter().for_each(|line| m.say(line));
    Ok(())
}

/// The claim a run plays in, such as the scenario runner's: one the run
/// made, which it releases when it ends.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub owner: String,
}

/// How often a run looks whether it is interrupted.
const RUN_LOOKS_EVERY: Duration = Duration::from_secs(1);

/// Claims a test game for a run of `owner`'s; one `owner` holds already is
/// another's, and refused.
pub fn claim_for_run<M: Machine>(m: &M, owner: &str, purpose: &str, game_dir: &Path) -> Result<Run> {
    let claim = create_claim(m, owner, purpose, game_dir, Some(m.me()))?;
    m.say(&format!("claimed a test game for {}: {}", claim.owner, claim.folder));
    m.say(&format!("  ask it with eu4-harmony game --test-game {} ..., or with EU4_HARMONY_TEST_GAME={}", claim.owner, claim.owner));
    Ok(Run { owner: owner.into() })
}

/// Ends the run's test game, if it runs.
pub fn end_run_game<M: Machine>(m: &M, run: &Run) {
    if let Ok(claim) = held_by(m, &run.owner) {
        if let Some(id) = game_of(m, &claim) {
            let _ = m.end_game(id);
        }
    }
}

/// Plays `play` within `run`'s claim, while another thread ends the test
/// game once the run is `interrupted`, so that the step waiting on it ends;
/// then, whatever `play`
/// comes to, an error, a panic or `interrupted`, ends the test game and
/// releases the run's claim. An error comes back with the release's
/// own; a panic goes on once the claim is released.
pub fn play_within<M: Machine + Sync, T>(m: &M, run: &Run, interrupted: &(dyn Fn() -> bool + Sync), play: impl FnOnce() -> Result<T>) -> Result<T> {
    let done = AtomicBool::new(false);
    let played = std::thread::scope(|s| {
        s.spawn(|| {
            let mut ended = false;
            while !done.load(Ordering::SeqCst) {
                if interrupted() && !ended {
                    end_run_game(m, run);
                    ended = true;
                }
                m.wait(RUN_LOOKS_EVERY);
            }
        });
        let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(play));
        end_run_game(m, run);
        done.store(true, Ordering::SeqCst);
        played
    });
    let given = release(m, &run.owner);
    given_back(played, given)
}

/// What a run came to, `played`, with what releasing its claim came to,
/// `given`: an error comes back with the release's own, and a panic goes on.
fn given_back<T>(played: std::thread::Result<Result<T>>, given: Result<()>) -> Result<T> {
    match (played, given) {
        (Err(panic), given) => {
            if let Err(e) = given {
                eprintln!("{e}");
            }
            std::panic::resume_unwind(panic)
        }
        (Ok(Err(e)), Err(not_given)) => Err(format!("{e}; releasing the test game: {not_given}")),
        (Ok(_), Err(not_given)) => Err(not_given),
        (Ok(played), Ok(())) => played,
    }
}

#[cfg(test)]
mod tests {
    use super::super::recorded::*;
    use super::*;

    /// `launch` automatically claims before starting, follows with
    /// auto-release, refuses a second start while running, and `stop_and_release`
    /// marks released, ends the game, keeps logs and removes the claim.
    #[test]
    fn launch_claims_starts_and_stop_releases() {
        let m = Recorded::new(State::default());
        launch(&m, "a", "a run", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap();
        assert!(launch(&m, "a", "a run", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap_err().contains("runs already"));
        stop_and_release(&m, "a").unwrap();
        let folder = "C:\\claims\\a-1000".to_string();
        assert_eq!(
            m.did(),
            [
                Did::Wrote("a?".into()),
                Did::MakeFolder(folder.clone()),
                Did::Wrote("a".into()),
                Did::Prepare,
                Did::Start,
                Did::Follow(GAME.id, true),
                Did::MarkReleased,
                Did::End(GAME.id),
                Did::StopFollowing,
                Did::Keep(folder),
                Did::Wrote(String::new()),
            ]
        );
        assert!(m.said().contains("--test-game a"));
        assert!(m.state.lock().unwrap().claims.is_empty());
    }

    /// A folder that cannot be made leaves nothing claimed.
    #[test]
    fn a_folder_that_cannot_be_made_gives_the_test_game_back() {
        let mut m = Recorded::new(State::default());
        m.fail_folder = true;
        assert!(launch(&m, "a", "", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap_err().contains("the disk is full"));
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::RemoveFolder("C:\\claims\\a-1000".into())));
    }

    /// Failure during `prepare_start` discards the claim and folder without
    /// creating a `kept\` directory.
    #[test]
    fn prepare_failure_discards_claim_without_keeping() {
        let mut m = Recorded::new(State::default());
        m.fail_prepare = true;
        assert!(launch(&m, "a", "", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap_err().contains("missing core dll"));
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::RemoveFolder("C:\\claims\\a-1000".into())));
        assert!(!m.did().iter().any(|d| matches!(d, Did::Keep(_))));
    }

    /// No launch while the game folder's proxy is missing or cannot load a test
    /// game's core.
    #[test]
    fn a_missing_or_outdated_proxy_is_refused() {
        let mut m = Recorded::new(State::default());
        m.proxy = ProxyStatus::Missing;
        let err = launch(&m, "a", "", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap_err();
        assert!(err.contains("version.dll is not installed") && err.contains("cargo xtask install"), "{err}");
        m.proxy = ProxyStatus::Outdated;
        let err = launch(&m, "a", "", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap_err();
        assert!(err.contains("cannot load a test game's core") && err.contains("cargo xtask install"), "{err}");
        assert_eq!(m.did(), []);
    }

    /// A game that crashes before its main menu records its end, releases the
    /// claim automatically, keeps logs and reports the crash.
    #[test]
    fn a_crash_before_the_main_menu_auto_releases_and_tells_of_the_crash() {
        let mut m = Recorded::new(State::default());
        m.ends_before_menu = Some(0xc000_0005);
        let error = launch(&m, "a", "a run", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap_err();
        assert!(error.contains("before its main menu"));
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::RecordEnd(0xc000_0005)));
        assert!(m.did().contains(&Did::Keep("C:\\claims\\a-1000".into())));
        assert!(!m.did().iter().any(|d| matches!(d, Did::Follow(_, _))));
        let said = m.said();
        assert!(said.contains("eu4.exe 40 had ended by 10:00:00: an access violation (exit code 0xc0000005)"), "{said}");
        assert!(said.contains("the game crashed"), "{said}");
    }

    /// When a game exits on its own, `follow.exe`'s `auto_release` keeps logs
    /// and removes the claim, while leaving runner-owned claims untouched.
    #[test]
    fn auto_release_cleans_up_ended_game_claim_but_not_runner_claim() {
        let m = Recorded::new(State::default());
        launch(&m, "a", "play", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap();
        let folder = m.state.lock().unwrap().of("a").unwrap().folder.clone();
        // While the game still runs, auto_release does nothing.
        auto_release(&m, "a", Path::new(&folder)).unwrap();
        assert_eq!(m.state.lock().unwrap().claims.len(), 1);
        // Once the game exits, auto_release keeps logs and removes the claim.
        m.serving.lock().unwrap().clear();
        auto_release(&m, "a", Path::new(&folder)).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::Keep(folder)));

        // A runner-owned claim is never auto-released by a follower.
        let run = claim_for_run(&m, "b", "scenario", game_dir()).unwrap();
        let run_folder = m.state.lock().unwrap().of(&run.owner).unwrap().folder.clone();
        auto_release(&m, "b", Path::new(&run_folder)).unwrap();
        assert_eq!(m.state.lock().unwrap().claims.len(), 1);
    }

    /// Orphaned claims (whose game and follower are both dead) are reaped
    /// automatically by `status` and before a new `launch`.
    #[test]
    fn orphaned_claims_are_reaped_by_status_and_launch() {
        let mut stale = held("a");
        stale.runner = None;
        stale.game = Some(Process { id: 99, started: 9 });
        stale.follower = Some(Process { id: 98, started: 8 });
        let m = Recorded::new(State { claims: vec![stale] });
        status(&m).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::Keep("C:\\claims\\a-1".into())));

        // A stale claim for the same owner does not block a fresh `launch`.
        let mut stale2 = held("a");
        stale2.runner = None;
        let m2 = Recorded::new(State { claims: vec![stale2] });
        launch(&m2, "a", "fresh", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap();
        assert_eq!(m2.state.lock().unwrap().claims.len(), 1);
        assert_eq!(m2.state.lock().unwrap().of("a").unwrap().purpose, "fresh");
    }

    /// If a concurrent releaser died before finishing, `stop_and_release` takes
    /// over once it exits and completes the release.
    #[test]
    fn stop_waits_for_concurrent_releaser_and_takes_over_if_it_dies() {
        let mut releasing = held("a");
        releasing.runner = None;
        releasing.releasing = Some(FOLLOWER);
        let m = Recorded::new(State { claims: vec![releasing] });
        m.alive_extra.lock().unwrap().push(FOLLOWER.id);
        m.end_while_waiting.lock().unwrap().push(FOLLOWER.id);
        stop_and_release(&m, "a").unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.did().contains(&Did::Keep("C:\\claims\\a-1".into())));
        assert!(m.state.lock().unwrap().claims.is_empty());
    }

    /// If a previous game just exited and its follower is finishing release,
    /// a new `launch` for the same owner waits briefly and succeeds once done.
    #[test]
    fn launch_waits_for_finishing_follower_of_same_owner() {
        let mut ending = held("a");
        ending.runner = None;
        ending.follower = Some(FOLLOWER);
        let m = Recorded::new(State { claims: vec![ending] });
        m.alive_extra.lock().unwrap().push(FOLLOWER.id);
        m.end_while_waiting.lock().unwrap().push(FOLLOWER.id);
        launch(&m, "a", "again", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert_eq!(m.state.lock().unwrap().of("a").unwrap().purpose, "again");
    }

    /// Only the claim's own game is ended, never another's.
    #[test]
    fn stopping_ends_only_the_claim_s_own_game() {
        let mut a = held("a");
        a.runner = None;
        let mut b = held("b");
        b.runner = None;
        let m = Recorded::new(State { claims: vec![a, b] });
        m.serving.lock().unwrap().extend([(pipe_of("a").unwrap(), 1), (pipe_of("b").unwrap(), 2), (eu4_harmony_remote::PIPE.into(), 3)]);
        stop_and_release(&m, "a").unwrap();
        assert!(m.did().contains(&Did::End(1)) && !m.did().contains(&Did::End(2)) && !m.did().contains(&Did::End(3)));
        assert!(m.state.lock().unwrap().of("a").is_none() && m.state.lock().unwrap().of("b").is_some());
        stop_and_release(&m, "b").unwrap();
        assert!(m.did().contains(&Did::End(2)) && !m.did().contains(&Did::End(3)));
        assert!(m.state.lock().unwrap().claims.is_empty());
    }

    /// The record with four running games.
    fn four_running(ids: [u32; 4]) -> Recorded {
        let owners = ["h0", "h1", "h2", "h3"];
        let claims = owners
            .iter()
            .zip(ids)
            .map(|(o, id)| {
                let mut c = held(o);
                c.runner = None;
                c.game = Some(Process { id, started: 1 });
                c
            })
            .collect();
        let m = Recorded::new(State { claims });
        m.serving.lock().unwrap().extend(owners.iter().zip(ids).map(|(o, id)| (pipe_of(o).unwrap(), id)));
        m
    }

    /// While four other test games run, a start waits, saying for which,
    /// and starts once one of them ends; its place is given up after.
    #[test]
    fn a_start_waits_while_four_test_games_run() {
        let m = four_running([1, 2, 3, 4]);
        m.end_while_waiting.lock().unwrap().push(3);
        launch(&m, "a", "wait", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.said().contains("4 test games run already (h0, h1, h2, h3); waiting"), "{}", m.said());
        assert!(m.state.lock().unwrap().claims.iter().all(|c| c.starting.is_none()));
    }

    /// A launch that gives up waiting cleans up its folder and leaves nothing
    /// claimed.
    #[test]
    fn a_launch_that_gives_up_waiting_cleans_up_claim() {
        let m = four_running([1, 2, 3, 4]);
        let error = launch(&m, "a", "wait", game_dir(), &Starting::default(), Duration::from_secs(300), &|| true).unwrap_err();
        assert!(error.contains("given up waiting"), "{error}");
        assert!(!m.did().contains(&Did::Start));
        assert!(m.state.lock().unwrap().of("a").is_none());
        assert!(m.did().contains(&Did::RemoveFolder("C:\\claims\\a-1000".into())));
    }

    /// A game being started holds its place while the process starting it
    /// runs, and gives it up once that process has ended.
    #[test]
    fn a_game_being_started_holds_its_place_while_its_starter_runs() {
        let m = four_running([1, 2, 3, 4]);
        m.serving.lock().unwrap().retain(|(_, id)| *id != 4);
        m.alive_extra.lock().unwrap().push(99);
        {
            let mut state = m.state.lock().unwrap();
            let h3 = state.of_mut("h3").unwrap();
            h3.game = None;
            h3.starting = Some(Process { id: 99, started: 9 });
        }
        m.end_while_waiting.lock().unwrap().push(99);
        launch(&m, "a", "wait", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.did().contains(&Did::Prepare));
    }

    /// A run releases its claim whatever it came to, starts without
    /// auto-release so restarts stay within the run, and claims no test game
    /// already active.
    #[test]
    fn a_run_releases_its_claim_and_takes_none_held() {
        let m = Recorded::new(State::default());
        let run = claim_for_run(&m, "a", "scenarios", game_dir()).unwrap();
        let failed: Result<()> = play_within(&m, &run, &|| false, || {
            start_game(&m, "a", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false)?;
            assert!(m.did().contains(&Did::Follow(GAME.id, false)));
            stop_game(&m, "a")?;
            assert!(m.state.lock().unwrap().of("a").is_some(), "stop_game keeps the run's claim");
            Err("a check failed".into())
        });
        assert_eq!(failed.unwrap_err(), "a check failed");
        assert!(m.state.lock().unwrap().claims.is_empty());

        let m = Recorded::new(State { claims: vec![held("a")] });
        assert!(claim_for_run(&m, "a", "scenarios", game_dir()).unwrap_err().contains("holds a test game already"));
        assert_eq!(m.state.lock().unwrap().claims.len(), 1);
    }

    /// `--visible` and `--sound` independently control `-harmony_hidden` and
    /// `-harmony_mute` on a test game's start.
    #[test]
    fn visible_and_sound_independently_control_hidden_and_mute() {
        let cases = [(false, false, true, true), (true, false, false, true), (false, true, true, false), (true, true, false, false)];
        for (visible, sound, expected_hidden, expected_mute) in cases {
            let m = Recorded::new(State::default());
            launch(&m, "a", "flags", game_dir(), &Starting { visible, sound, ..Default::default() }, Duration::from_secs(300), &|| false).unwrap();
            let recorded = m.starts.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!((recorded[0].hidden, recorded[0].mute), (expected_hidden, expected_mute), "visible={visible} sound={sound}");
        }
    }
}
