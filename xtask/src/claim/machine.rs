//! What the claim reaches of the computer, as one seam: the record under the
//! mutex that guards it, the games' processes and pipes, the claims'
//! folders, the clock, processes by their identity, and what the claim says.
//! [`ThisComputer`] is the real one; the claim's course (`course.rs`) is
//! tested over a recorded one.
//!
//! The record is `%LOCALAPPDATA%\eu4-harmony-dev\claims.json`; the named
//! mutex the claims of the whole game used, which keeps its name so that
//! checkouts a little behind share it still, guards every read and write of
//! it. Each claim has a folder under `claims\`
//! (docs/dev-tools.md#test-games): `user\`, a pure synthetic user folder
//! with clean settings, an empty playset and a private `mod` folder; `core\`,
//! the core and `dev.toml` its start copied; `follow.exe`, which follows its
//! games to their ends into `game-ends.tsv`; and `kept\` after the release.
use super::course::Starting;
use super::record::{GameEnd, Process, State};
use super::workspace::{self, TestGameFolder, WorkspaceSources, FOLLOWING, RELEASED};
use crate::{built, repo, Result};
use eu4_harmony_client::game::{self, Game};
use eu4_harmony_client::start::{Failed, Start};
use eu4_harmony_folders::UserFolder;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// An owned handle to a newly started test game, carrying its identity and, on
/// a real machine, holding the OS process open until `follow.exe` takes over.
pub trait StartedGame {
    fn process(&self) -> Process;
}

impl StartedGame for Game {
    fn process(&self) -> Process {
        Process { id: self.id(), started: self.started() }
    }
}

impl StartedGame for Process {
    fn process(&self) -> Process {
        *self
    }
}

/// Result of archiving a released claim's logs and removing its runtime files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    /// Whether any logs, crash folders or exit records were copied into `kept\`.
    pub any: bool,
    /// Whether the claim's user folder contained any game crash folders.
    pub crashed: bool,
}

/// State of `version.dll` in the game folder before claiming a test game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyStatus {
    Ready,
    Missing,
    Outdated,
}

/// The computer, as the claim reaches it.
pub trait Machine {
    type Started: StartedGame;

    /// Runs `action` on the record, holding the mutex that guards it, and
    /// writes back what it changed.
    fn locked<T>(&self, action: impl FnOnce(&mut State) -> T) -> Result<T>;
    /// The folder that holds the claims' folders.
    fn claims(&self) -> Result<PathBuf>;

    /// The local date and time: `yyyy-MM-dd HH:mm`, and `yyyyMMdd-HHmmss`
    /// for a folder's name.
    fn stamps(&self) -> (String, String);
    /// Waits before looking again.
    fn wait(&self, time: Duration);

    /// This process.
    fn me(&self) -> Process;
    /// Whether `p` runs still. One that cannot be looked at for another
    /// reason than its being gone runs, as far as the claim goes.
    fn alive(&self, p: &Process) -> bool;
    /// The ids of the `eu4.exe` that run; an error when they cannot be told.
    fn games(&self) -> Result<Vec<u32>>;
    /// The `eu4.exe` serving the pipe `name`, if any.
    fn serving(&self, name: &str) -> Option<u32>;
    /// Ends the game `id` and waits for it to end, a minute at most.
    fn end_game(&self, id: u32) -> Result<()>;

    /// State of the framework proxy in `game_dir`.
    fn proxy_status(&self, game_dir: &Path) -> ProxyStatus;
    /// Makes the test game's pure synthetic user folder in the claim's
    /// `folder`; removes the `kept\` of claims released long ago.
    fn make_folder(&self, folder: &Path) -> Result<()>;
    /// Copies this checkout's built core and `dev.toml`, or the options
    /// `starting` gives in its place, into the claim's `folder`, optionally
    /// copies the player's game settings, framework settings and playset from
    /// `game_dir`'s user folder, copies the saves it names from explicit paths
    /// or `%LOCALAPPDATA%\eu4-harmony-dev\saves\`, and places any `--mod` test
    /// mods; returns the core's path.
    fn prepare_start(&self, folder: &Path, game_dir: &Path, starting: &Starting) -> Result<PathBuf>;
    /// Starts the game from `game_dir` as `start` says, waiting up to `wait`
    /// for its main menu, `log` being the framework's log: its owned game
    /// handle and the seconds it took. A test game that does not reach it is ended.
    fn start_game(&self, game_dir: &Path, log: &Path, start: &Start, wait: Duration) -> std::result::Result<(Self::Started, f64), Failed>;
    /// Starts the claim's `follow.exe`, holding `started` open until the
    /// follower holds the process too, so concurrent scenario starts never
    /// clobber one another's handle or lose an early exit code. When
    /// `auto_release` is set, the follower releases the claim automatically
    /// once the game (and any vanilla restart it spawns) ends.
    fn follow(&self, folder: &Path, owner: &str, started: Self::Started, pipe: &str, auto_release: bool) -> Result<Option<Process>>;
    /// Marks the claim's folder as being released so `follow.exe` stops
    /// waiting for restarts and skips auto-release when the game exits.
    fn mark_released(&self, folder: &Path);
    /// Tells the claim's `follow.exe` that the claim is released, and waits
    /// for it to end, a few seconds at most.
    fn stop_following(&self, folder: &Path);
    /// How the claim's games ended, as its folder records them.
    fn ends(&self, folder: &Path) -> Vec<GameEnd>;
    /// Records in the claim's `folder` that `game` ended with `code`, seen
    /// now: a game that ended before its main menu, which no `follow.exe`
    /// followed.
    fn record_end(&self, folder: &Path, game: Process, code: u32);
    /// Keeps the test game's logs and crash folders in the claim's `kept\`
    /// and removes the rest of its folder, the junction first; removes the
    /// whole folder if nothing was kept.
    fn keep_and_remove(&self, folder: &Path) -> Result<Kept>;
    /// Removes a claim's folder, if it is there, the junction first.
    fn remove_folder(&self, folder: &Path) -> Result<()>;
    /// The claims' folders no claim in `state` refers to that still have a
    /// test game's files, a line each.
    fn leftovers(&self, state: &State) -> Result<Vec<String>>;

    /// Says `line` to whoever runs the command.
    fn say(&self, line: &str);
}

/// How long `follow.exe` looks for a replacement `eu4.exe` after a clean
/// exit (code 0). Vanilla restarts spawn their replacement `eu4.exe` before
/// the old process exits, so a real restart is spotted immediately while a
/// normal quit auto-releases promptly.
const RESTART_WAIT: Duration = Duration::from_secs(3);
/// How long a start waits for `follow.exe` to hold the game.
const TAKING_OVER: Duration = Duration::from_secs(10);

/// This computer.
pub struct ThisComputer;

impl Machine for ThisComputer {
    type Started = Game;
    fn locked<T>(&self, action: impl FnOnce(&mut State) -> T) -> Result<T> {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0},
            System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject, INFINITE},
        };
        let base = crate::dev_dir()?;
        let name: Vec<u16> = "Global\\eu4-harmony-dev-game-lock\0".encode_utf16().collect();
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if mutex.is_null() {
            return Err("cannot open the claims' mutex".into());
        }
        let waited = unsafe { WaitForSingleObject(mutex, INFINITE) };
        if waited != WAIT_OBJECT_0 && waited != WAIT_ABANDONED {
            unsafe { CloseHandle(mutex) };
            return Err("cannot take the claims' mutex".into());
        }
        let result = (|| {
            let record = base.join("claims.json");
            let mut state = read_json(&record).as_ref().map(State::from_json).unwrap_or_default();
            let before = state.clone();
            let value = action(&mut state);
            if state != before {
                write_json(&record, &state.to_json())?;
            }
            Ok(value)
        })();
        unsafe {
            ReleaseMutex(mutex);
            CloseHandle(mutex);
        }
        result
    }

    fn claims(&self) -> Result<PathBuf> {
        Ok(crate::dev_dir()?.join("claims"))
    }

    fn stamps(&self) -> (String, String) {
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        let t = unsafe {
            let mut t = std::mem::zeroed();
            GetLocalTime(&mut t);
            t
        };
        (
            format!("{:04}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute),
            format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond),
        )
    }

    fn wait(&self, time: Duration) {
        std::thread::sleep(time);
    }

    fn me(&self) -> Process {
        process(std::process::id()).unwrap_or(Process { id: std::process::id(), started: 0 })
    }

    fn alive(&self, p: &Process) -> bool {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, FILETIME},
            System::Threading::{GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        };
        const STILL_ACTIVE: u32 = 259;
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, p.id);
            if handle.is_null() {
                return GetLastError() != ERROR_INVALID_PARAMETER;
            }
            let mut times: [FILETIME; 4] = std::mem::zeroed();
            let [created, exited, kernel, user] = &mut times;
            let mut code = 0;
            let alive = if GetProcessTimes(handle, created, exited, kernel, user) == 0 || GetExitCodeProcess(handle, &mut code) == 0 {
                true
            } else {
                let started = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
                started == p.started && code == STILL_ACTIVE
            };
            CloseHandle(handle);
            alive
        }
    }

    fn games(&self) -> Result<Vec<u32>> {
        eu4_harmony_client::game::processes()
    }

    fn serving(&self, name: &str) -> Option<u32> {
        serving(name)
    }

    fn end_game(&self, id: u32) -> Result<()> {
        game::end_game(id)
    }

    fn proxy_status(&self, game_dir: &Path) -> ProxyStatus {
        let proxy = game_dir.join("version.dll");
        if !proxy.is_file() {
            ProxyStatus::Missing
        } else if eu4_harmony_client::start::knows(&proxy, "-harmony_core") {
            ProxyStatus::Ready
        } else {
            ProxyStatus::Outdated
        }
    }

    fn make_folder(&self, folder: &Path) -> Result<()> {
        TestGameFolder::new(folder).init_synthetic(Some(&self.claims()?))
    }

    fn prepare_start(&self, folder: &Path, game_dir: &Path, starting: &Starting) -> Result<PathBuf> {
        let need_player = starting.player_settings || starting.player_framework_settings || (starting.player_playset && !starting.preserve_dlc_load);
        let sources = WorkspaceSources {
            built: built(),
            fonts: crate::files::fonts_dir(),
            repo_dev_toml: repo().join("dev.toml"),
            dev_saves: crate::saves::saves_dir()?,
            player_user: if need_player { Some(UserFolder::of(game_dir)?) } else { None },
        };
        TestGameFolder::new(folder).prepare_start(&sources, starting, |line| self.say(line))
    }

    fn start_game(&self, game_dir: &Path, log: &Path, start: &Start, wait: Duration) -> std::result::Result<(Game, f64), Failed> {
        let began = std::time::Instant::now();
        let game = eu4_harmony_client::start::start(game_dir, log, start, wait)?;
        Ok((game, began.elapsed().as_secs_f64()))
    }

    fn follow(&self, folder: &Path, owner: &str, started: Game, pipe: &str, auto_release: bool) -> Result<Option<Process>> {
        let id = started.id();
        // One follower a claim: the one of a game that ended may still be
        // looking for the game a restart starts, and would follow this one
        // too.
        self.stop_following(folder);
        let follower = folder.join("follow.exe");
        let _ = fs::remove_file(folder.join(RELEASED));
        let me = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
        let same_binary = match (fs::metadata(&follower), fs::metadata(&me)) {
            (Ok(f), Ok(m)) => f.len() == m.len() && f.modified().ok() == m.modified().ok(),
            _ => false,
        };
        if !same_binary {
            workspace::copy(&me, &follower)?;
        }
        let _ = fs::remove_file(folder.join(FOLLOWING));
        let mode = if auto_release { "auto" } else { "keep" };
        let words = ["game".to_string(), "follow".into(), folder.display().to_string(), id.to_string(), pipe.to_string(), owner.to_string(), mode.into()];
        let follower_proc = spawn_detached(&follower, &words)?;
        // Hold this start's `Game` handle locally until `follow.exe` holds the
        // process too, without sharing a process-wide slot across workers.
        let began = std::time::Instant::now();
        while began.elapsed() < TAKING_OVER && !folder.join(FOLLOWING).exists() {
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(started);
        Ok(Some(follower_proc))
    }

    fn mark_released(&self, folder: &Path) {
        TestGameFolder::new(folder).mark_released();
    }

    fn stop_following(&self, folder: &Path) {
        self.mark_released(folder);
        let follower = folder.join("follow.exe");
        for _ in 0..30 {
            // A program that runs cannot be removed.
            if !follower.exists() || fs::remove_file(&follower).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn ends(&self, folder: &Path) -> Vec<GameEnd> {
        TestGameFolder::new(folder).ends()
    }

    fn record_end(&self, folder: &Path, game: Process, code: u32) {
        TestGameFolder::new(folder).record_end(game, local_time(), code);
    }

    fn keep_and_remove(&self, folder: &Path) -> Result<Kept> {
        TestGameFolder::new(folder).keep_and_remove()
    }

    fn remove_folder(&self, folder: &Path) -> Result<()> {
        TestGameFolder::new(folder).remove_all()
    }

    fn leftovers(&self, state: &State) -> Result<Vec<String>> {
        workspace::leftovers(&self.claims()?, state)
    }

    fn say(&self, line: &str) {
        println!("{line}");
    }
}

/// The process `id` is now, with when it started.
fn process(id: u32) -> Option<Process> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if handle.is_null() {
            return None;
        }
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [created, exited, kernel, user] = &mut times;
        let read = GetProcessTimes(handle, created, exited, kernel, user) != 0;
        CloseHandle(handle);
        read.then(|| Process { id, started: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime) })
    }
}

/// The `eu4.exe` serving the pipe `name`, if any.
fn serving(name: &str) -> Option<u32> {
    use eu4_harmony_client::pipe;
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    pipe::connect(name, pipe::GAME, deadline).ok()?.process().ok()
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn write_json(path: &Path, value: &serde_json::Value) -> Result<()> {
    fs::write(path, serde_json::to_string_pretty(value).expect("JSON")).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Starts `program` with `words`, with no console and none of this
/// process's handles: a handle of a pipe this command's output goes to would
/// keep whoever reads it waiting until the program ends.
fn spawn_detached(program: &Path, words: &[String]) -> Result<Process> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::Threading::{CreateProcessW, GetProcessTimes, DETACHED_PROCESS, PROCESS_INFORMATION, STARTUPINFOW},
    };
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let quoted = std::iter::once(program.display().to_string()).chain(words.iter().cloned()).map(|w| format!("\"{w}\"")).collect::<Vec<_>>().join(" ");
    let (mut line, exe) = (wide(&quoted), wide(&program.display().to_string()));
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let made = unsafe {
        CreateProcessW(
            exe.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            DETACHED_PROCESS,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut info,
        )
    };
    if made == 0 {
        return Err(format!("cannot start {}: {}", program.display(), std::io::Error::last_os_error()));
    }
    let started = unsafe {
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [created, exited, kernel, user] = &mut times;
        let read = GetProcessTimes(info.hProcess, created, exited, kernel, user) != 0;
        CloseHandle(info.hThread);
        CloseHandle(info.hProcess);
        if read {
            (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
        } else {
            0
        }
    };
    Ok(Process { id: info.dwProcessId, started })
}

/// Finds a live `eu4.exe` spawned directly by `previous` (as vanilla's
/// return-to-main-menu restart does via `CreateProcessA` before exiting).
fn child_eu4(previous: Process) -> Option<u32> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
    };
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot as isize == -1 {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                if entry.th32ParentProcessID == previous.id && entry.th32ProcessID != previous.id {
                    let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                    if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case(game::EXE)
                        && process(entry.th32ProcessID).is_some_and(|child| child.started >= previous.started)
                    {
                        found = Some(entry.th32ProcessID);
                        break;
                    }
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        found
    }
}

/// The local time, `HH:MM:SS`.
fn local_time() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

trait FollowEnv {
    type Handle;
    fn open(&mut self, id: u32) -> Option<(Self::Handle, u64)>;
    fn note_following(&mut self, id: u32, started: u64);
    fn wait_exit(&mut self, handle: Self::Handle) -> Option<u32>;
    fn record_end(&mut self, game: Process, code: u32);
    fn next_restarted(&mut self, previous: Process) -> Option<u32>;
    fn was_released(&self) -> bool;
    fn auto_release(&mut self);
}

struct FolderFollow<'a> {
    folder: &'a Path,
    pipe: &'a str,
    owner: Option<&'a str>,
    auto_release: bool,
    first_pid: u32,
}

impl FollowEnv for FolderFollow<'_> {
    type Handle = Game;

    fn open(&mut self, id: u32) -> Option<(Game, u64)> {
        let held = Game::open(id)?;
        let started = held.started();
        Some((held, started))
    }

    fn note_following(&mut self, id: u32, started: u64) {
        let _ = fs::write(self.folder.join(FOLLOWING), id.to_string());
        if id != self.first_pid {
            if let Some(owner) = self.owner {
                let _ = ThisComputer.locked(|s| {
                    if let Some(c) = s.claims.iter_mut().find(|c| c.owner == owner && Path::new(&c.folder) == self.folder) {
                        c.game = Some(Process { id, started });
                    }
                });
            }
        }
    }

    fn wait_exit(&mut self, handle: Game) -> Option<u32> {
        handle.wait()
    }

    fn record_end(&mut self, game: Process, code: u32) {
        TestGameFolder::new(self.folder).record_end(game, local_time(), code);
    }

    fn next_restarted(&mut self, previous: Process) -> Option<u32> {
        let began = std::time::Instant::now();
        loop {
            if self.was_released() {
                return None;
            }
            if let Some(child) = child_eu4(previous) {
                return Some(child);
            }
            if let Some(again) = serving(self.pipe).filter(|&again| again != previous.id) {
                return Some(again);
            }
            if began.elapsed() >= RESTART_WAIT {
                return None;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn was_released(&self) -> bool {
        self.folder.join(RELEASED).exists()
    }

    fn auto_release(&mut self) {
        if self.auto_release {
            if let Some(owner) = self.owner {
                let _ = super::course::auto_release(&ThisComputer, owner, self.folder);
            }
        }
    }
}

fn run_follower<E: FollowEnv>(env: &mut E, first: u32) {
    let mut next = Some(first);
    while let Some(id) = next.take() {
        let Some((held, started)) = env.open(id) else { break };
        env.note_following(id, started);
        let Some(code) = env.wait_exit(held) else { break };
        let game = Process { id, started };
        env.record_end(game, code);
        // A restart ends the game with 0; one ended by these commands, or a
        // crash, starts nothing in its place.
        if code == 0 && !env.was_released() {
            next = env.next_restarted(game);
        }
    }
    if !env.was_released() {
        env.auto_release();
    }
}

/// `follow.exe`'s work, `cargo xtask game follow <folder> <id> <pipe> [<owner> <auto|keep>]`:
/// follows the game `id` to its end and writes how it ended into the
/// claim's `game-ends.tsv`; when it ended with 0, as a vanilla restart does,
/// and unless the claim is already being released, follows the replacement
/// `eu4.exe`. Once no replacement starts and `auto_release` is set, releases
/// the claim automatically (keeping logs and crash folders in `kept\`).
pub fn follow_games(folder: &Path, first: u32, pipe: &str, owner: Option<&str>, auto_release: bool) -> Result<()> {
    run_follower(&mut FolderFollow { folder, pipe, owner, auto_release, first_pid: first }, first);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follower_records_restart_chains_and_auto_releases_when_not_explicitly_released() {
        #[derive(Default)]
        struct Scripted {
            runs: std::collections::VecDeque<(u32, u64, u32)>,
            restarts: std::collections::VecDeque<Option<u32>>,
            following: Vec<u32>,
            recorded: Vec<(Process, u32)>,
            released: bool,
            auto_released: usize,
        }
        impl FollowEnv for Scripted {
            type Handle = u32;
            fn open(&mut self, id: u32) -> Option<(u32, u64)> {
                let &(expected, started, _) = self.runs.front()?;
                (expected == id).then_some((id, started))
            }
            fn note_following(&mut self, id: u32, _started: u64) {
                self.following.push(id);
            }
            fn wait_exit(&mut self, id: u32) -> Option<u32> {
                let (expected, _, code) = self.runs.pop_front()?;
                (expected == id).then_some(code)
            }
            fn record_end(&mut self, game: Process, code: u32) {
                self.recorded.push((game, code));
            }
            fn next_restarted(&mut self, previous: Process) -> Option<u32> {
                while let Some(candidate) = self.restarts.pop_front() {
                    let id = candidate?;
                    if id != previous.id {
                        return Some(id);
                    }
                }
                None
            }
            fn was_released(&self) -> bool {
                self.released
            }
            fn auto_release(&mut self) {
                self.auto_released += 1;
            }
        }

        // Restart (0) -> same PID ignored -> new PID (200) -> crash (0xc0000005) -> auto-releases once.
        let mut env = Scripted {
            runs: [(100, 10, 0), (200, 20, 0xc000_0005), (300, 30, 1)].into(),
            restarts: [Some(100), Some(200), Some(300)].into(),
            ..Default::default()
        };
        run_follower(&mut env, 100);
        assert_eq!(env.following, [100, 200]);
        assert_eq!(env.recorded, [(Process { id: 100, started: 10 }, 0), (Process { id: 200, started: 20 }, 0xc000_0005)]);
        assert_eq!(env.auto_released, 1);

        // Normal quit (0) with no restart auto-releases once.
        let mut quit = Scripted { runs: [(100, 10, 0)].into(), restarts: [None].into(), ..Default::default() };
        run_follower(&mut quit, 100);
        assert_eq!(quit.recorded, [(Process { id: 100, started: 10 }, 0)]);
        assert_eq!(quit.auto_released, 1);

        // Explicitly stopped/released before exit skips restart wait and auto-release.
        let mut stopped = Scripted { runs: [(100, 10, 1)].into(), released: true, ..Default::default() };
        run_follower(&mut stopped, 100);
        assert_eq!(stopped.recorded, [(Process { id: 100, started: 10 }, 1)]);
        assert_eq!(stopped.auto_released, 0);
    }
}
