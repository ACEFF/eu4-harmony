//! The Lua host (ADR extensions-are-lua-in-a-sandbox): runs a mod's extension,
//! its Lua scripts, in a Lua state of its own, in the sandbox, and calls its
//! handlers.
//!
//! An extension's `main.lua` runs once, when it is opened, and returns its
//! handlers. Every handler call runs as a task
//! (ADR handlers-run-as-tasks-that-can-wait), which may wait for an answer and
//! is taken up again by a later [`Extension::poll`]; a task `spawn` starts has
//! a handle, which other tasks await and which cancels it
//! (ADR tasks-are-awaited-like-promises). `game`, the same table for
//! every handler, reaches the capability catalogue through the [`Host`], which
//! is the running game in the core and a fake game in the command line tool, so
//! both run the same host. An error ends the call and is logged, and the
//! extension is called again (ADR an-error-does-not-stop-an-extension); three
//! stretches in a row stopped by the time limit ([`watch`]) stop it. The
//! sensitive capabilities (ADR sensitive-capabilities-are-declared) are `files`
//! and `http.fetch`, with the clock in the sandbox.
pub mod dispatch;
pub mod fetch;
mod files;
pub mod images;
pub mod layout;
pub mod numbers;
mod sandbox;
pub mod text;
mod times;
pub mod values;
mod watch;
pub mod windows;
pub use text::Text;

use eu4_harmony_remote::{Code, Request};
use mlua::{Function, Lua, MultiValue, Table, Thread, ThreadStatus, Value as LuaValue};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};

pub use eu4_harmony_manifest::Permissions;
pub use sandbox::install_require;
pub use times::{Times, SLOW};
pub use watch::{ensure_started as start_watcher, LIMIT};
pub use windows::{Popup, Property, WindowChange};

/// The same error at the same place is written in full this many times in a
/// session, then only counted.
const WRITTEN: u32 = 3;

/// Stretches stopped by the time limit in a row that stop the extension.
const TIMEOUTS: u32 = 3;

// ---------- the host ----------

/// What an extension reaches beyond its Lua state: the game, its interface
/// and map, its texts, the network, its log and the player. The running game
/// in the core, a fake game in the command line tool. `extension` is the
/// index the extension was opened with.
pub trait Host: Send + Sync {
    /// Runs a capability of the catalogue as the extension, optionally acting
    /// as `as_country` (ADR acting-country-and-subject-scope).
    fn run(&self, extension: usize, request: Request, as_country: Option<eu4_harmony_remote::CountryTag>) -> Called;
    /// Sets a property of one of the extension's interface elements.
    fn set_element(&self, extension: usize, element: &str, value: Element) -> Result<(), String>;
    /// Makes a change to one of the extension's windows, checked against
    /// its layout already.
    fn window(&self, extension: usize, change: WindowChange) -> Result<(), String>;
    /// The tooltip content an extension currently owns. A window name selects
    /// a declared window widget; none selects a supported hosted element.
    fn tooltip(&self, extension: usize, window: Option<&str>, widget: &str) -> Result<Text, String>;
    /// Shows a pop-up of the extension's, and gives its number. A button
    /// pressed comes back as a [`dispatch::PopupPressed`], which runs the
    /// button's action; the pop-up stays open until it is closed.
    fn popup(&self, extension: usize, popup: Popup) -> Result<u32, String>;
    /// Closes the extension's pop-up `popup`; nothing when it is not open.
    fn close_popup(&self, extension: usize, popup: u32) -> Result<(), String>;
    /// Paints provinces in the extension's colors, each `[r, g, b, a]`.
    fn paint(&self, extension: usize, colors: &[(u32, [u8; 4])]) -> Result<(), eu4_harmony_remote::Error>;
    /// Gives the map back.
    fn release_map(&self, extension: usize) -> Result<(), eu4_harmony_remote::Error>;
    /// The mod's text for `key` in the player language, its `$NAME$` places
    /// not yet filled.
    fn text(&self, id: &str, key: &str) -> Option<String>;
    /// The player language's Paradox name.
    fn language(&self) -> String;
    /// Sends an HTTP request the manifest allows; its answer comes later.
    fn fetch(&self, request: fetch::Request) -> Box<dyn Pending<fetch::Answer>>;
    /// A line for the mod's own log.
    fn log(&self, id: &str, line: &str);
    /// A counted handler error after its first few written occurrences. Returns
    /// true when the host summarizes repeated counts in its bounded journal so
    /// [`Extension::session_over`] does not emit a duplicate summary line.
    fn repeated_error(&self, _id: &str, _message: &str) -> bool {
        false
    }
    /// Flushes periodic summaries, or all pending counts at a session change.
    fn maintain_logs(&self, _checkpoint: bool) {}
    /// The number of the session the game is in, for counting errors by
    /// session.
    fn session(&self) -> u64;
    /// The extension's first error of a session: what the player is told.
    fn first_error(&self, extension: &Extension, from: &str, message: &str);
    /// The extension was stopped for `reason`, for the rest of the game.
    fn stopped(&self, extension: &Extension, reason: &str);
    /// Clears host-owned UI and map state before a reloaded extension takes over.
    fn reload_reset(&self, _extension: usize, _new: &Extension) {}
}

/// What the old extension gave up and the host reset during an in-place reload.
#[derive(Debug)]
pub struct ReloadOutcome {
    pub saved: Option<Value>,
    pub lost: Option<String>,
}

/// Parameters for an in-place extension reload shared by the running game
/// (`core`) and the fake game (`cli`).
pub struct Reload<'a> {
    pub dir: &'a Path,
    pub id: &'a str,
    pub name: &'a str,
    pub permissions: &'a Permissions,
    pub data: Option<PathBuf>,
    pub in_session: bool,
}

/// Result of a completed in-place extension reload.
pub struct Reloaded {
    pub extension: Arc<Extension>,
    pub saved: Option<Value>,
    pub lost: Option<String>,
    pub loc_problems: Vec<String>,
}

/// Runs the complete in-place extension reload transaction shared by both real
/// `Host` adapters (`core` and `cli`'s fake game):
/// 1. re-reads `manifest.toml` and rejects changed `id`, changed `permissions`,
///    or an unsupported capability catalogue version;
/// 2. reloads localisation through `reload_loc` (rolling back via `restore_loc`
///    if loading the new code fails or entry images changed);
/// 3. opens the replacement extension at `old.index()`;
/// 4. hands off `save_data`, retires `old`'s waiting tasks, and calls
///    `host.reload_reset`;
/// 5. installs the replacement via `commit`, then dispatches `on_session` when
///    `req.in_session` is true.
pub fn reload<B>(
    old: &Extension,
    req: &Reload<'_>,
    host: Arc<dyn Host>,
    reload_loc: impl FnOnce(&Path) -> (Vec<String>, B),
    restore_loc: impl FnOnce(B),
    commit: impl FnOnce(&Arc<Extension>, &ReloadOutcome),
) -> Result<Reloaded, String> {
    let manifest = eu4_harmony_manifest::HarmonyMod::read(req.dir)?.manifest;
    if manifest.id != req.id {
        return Err(format!("the manifest's id is now {:?}; a changed id takes a restart of the game", manifest.id));
    }
    if manifest.permissions != *req.permissions {
        return Err("the manifest's permissions changed; the player saw them as they were, and they change only with a restart of the game".into());
    }
    if let Some(why) = manifest.unsupported(eu4_harmony_remote::API_VERSION) {
        return Err(why);
    }
    let harmony = req.dir.join("eu4-harmony");
    // New texts first: the new code's windows are checked against them.
    let (loc_problems, earlier) = reload_loc(&harmony);
    let opening = Mod { id: req.id, name: req.name, harmony, permissions: req.permissions, data: req.data.clone() };
    let new = match open(old.index(), &opening, host.clone()) {
        Ok(new) => new,
        Err(e) => {
            restore_loc(earlier);
            return Err(format!("the new code did not load, and the old goes on: {e}"));
        }
    };
    if new.images() != old.images() {
        restore_loc(earlier);
        return Err("entry images changed; their native resources take effect at the next start, and the old extension goes on".into());
    }
    let outcome = reload_handoff(old, &new, host.as_ref(), req.in_session);
    commit(&new, &outcome);
    if req.in_session {
        new.handle("on_session", &[Arg::Json(outcome.saved.clone().unwrap_or(Value::Null))]);
    }
    Ok(Reloaded { extension: new, saved: outcome.saved, lost: outcome.lost, loc_problems })
}

/// Transfers a running session's `save_data` from `old` to `new`, retires
/// `old`'s waiting tasks, and resets `host` state for `new`.
fn reload_handoff(old: &Extension, new: &Extension, host: &dyn Host, in_session: bool) -> ReloadOutcome {
    // A stopped extension's code is not run again, save_data included.
    let (saved, lost) = match (in_session, old.stopped()) {
        (false, _) => (None, None),
        (true, Some(reason)) => (None, Some(format!("the old code was stopped ({reason}), so its save_data was not asked"))),
        (true, None) => match old.save_data() {
            Some(Ok(saved)) => (saved, None),
            Some(Err(e)) => (None, Some(format!("save_data failed: {e}"))),
            None => (None, None),
        },
    };
    old.session_over();
    host.reload_reset(new.index(), new);
    ReloadOutcome { saved, lost }
}

/// What running a capability came to.
pub enum Called {
    Done(Answered),
    /// Its answer comes later.
    Later(Box<dyn Pending<Answered>>),
}

/// A capability's output handed from a [`Host`] to the Lua runtime: either a
/// typed catalogue [`Answer`](eu4_harmony_remote::Answer) (serialized directly
/// into Lua values without an intermediate JSON tree) or a pre-built JSON value
/// in Lua's form (used by the CLI's fake game tests).
pub enum Output {
    Answer(eu4_harmony_remote::Answer),
    Json(Value),
}

/// A capability's answer as Lua is to have it, or why it failed.
pub type Answered = Result<Output, eu4_harmony_remote::Error>;

/// An answer still to come, asked for whenever the host polls its
/// extensions.
pub trait Pending<T>: Send {
    fn poll(&mut self) -> Option<T>;
}

/// A property of an interface element, as `game.ui.<element>` sets it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Element {
    Visible(bool),
    Enabled(bool),
    Text(Text),
    Tooltip(Text),
}

/// What a handler gets after `game`.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    /// Any value JSON can hold; an object of year, month and day is a date.
    Json(Value),
    Text(String),
    Click {
        right: bool,
        shift: bool,
        ctrl: bool,
        /// The row of a list a button of an extension window is in, from 1.
        row: Option<u32>,
    },
}

/// The mod an extension is opened for.
pub struct Mod<'a> {
    pub id: &'a str,
    /// Its name, for the player.
    pub name: &'a str,
    /// Its `eu4-harmony/` folder.
    pub harmony: PathBuf,
    pub permissions: &'a Permissions,
    /// Its data folder, for `files`; none where there is no game's user
    /// folder.
    pub data: Option<PathBuf>,
}

// ---------- extensions ----------

/// One extension.
pub struct Extension {
    index: usize,
    /// Unique among every extension this process opens, for telling which
    /// one runs.
    serial: u64,
    id: String,
    name: String,
    host: Arc<dyn Host>,
    lua: Lua,
    /// Its main thread, a `lua_State*`, on which the error of a task the
    /// host runs is written.
    main: usize,
    handlers: Table,
    /// The windows its `main.lua` returns (and any updated via `game.window.define`), laid out.
    /// Kept behind an immutable slice `Arc` so frequent `game.window` property writes read
    /// without cloning layouts or holding the lock across Lua table traversal.
    windows: std::sync::RwLock<Arc<[layout::Window]>>,
    images: Vec<images::Image>,
    /// The `game` every handler gets.
    game: Table,
    /// The prelude's own function that runs a pop-up's button's action.
    press: Function,
    /// The prelude's own function that marks a spawned task's handle
    /// cancelled, for a task dropped with its session.
    dropped: Function,
    /// The prelude's own function that checks a task's private `ended` flag.
    task_ended: Function,
    /// The sentinel a function that waits returns to its Lua wrapper.
    wait: LuaValue,
    /// What its tasks are to wait for, shared with its sandbox.
    waits: Arc<Mutex<Waits>>,
    state: Mutex<State>,
}

/// What changes as the extension runs.
#[derive(Default)]
struct State {
    stopped: Option<String>,
    /// Every stretch since it was loaded, and those of the session going on.
    all: Times,
    session: Times,
    timeouts: u32,
    /// Errors of this session by where and what, and how often.
    errors: HashMap<String, u32>,
    /// Whether the host took over repeated-error summaries for this session.
    host_summarized: bool,
    /// The session whose first error the player was told of.
    told: Option<u64>,
    /// Tasks waiting for an answer.
    tasks: Vec<Task>,
    /// Spawned tasks cancelled while they ran or were being taken up, by
    /// their handle: dropped at their next wait, or forgotten when they end
    /// first (ADR tasks-are-awaited-like-promises).
    cancelling: HashSet<usize>,
}

/// What tasks are to wait for, by number, until their task takes it as it
/// gives up its turn.
#[derive(Default)]
struct Waits {
    by_number: HashMap<u64, Waiting>,
    next: u64,
}

impl Waits {
    /// Keeps `wait`: the wait sentinel and its number, which the running
    /// task gives up its turn with.
    fn keep(waits: &Mutex<Waits>, sentinel: &LuaValue, wait: Waiting) -> MultiValue {
        let mut waits = waits.lock().unwrap_or_else(|e| e.into_inner());
        waits.next += 1;
        let number = waits.next;
        waits.by_number.insert(number, wait);
        MultiValue::from_iter([sentinel.clone(), LuaValue::Integer(number as i64)])
    }
}

/// A task that waits.
struct Task {
    thread: Thread,
    wait: Waiting,
    /// For the log: the handler it came from.
    from: String,
    /// A spawned task's handle, which `spawn` returned; none for a
    /// handler's.
    handle: Option<Table>,
}

impl Task {
    fn key(&self) -> Option<usize> {
        self.handle.as_ref().map(key)
    }
}

/// A spawned task's handle as [`State::cancelling`] keeps it.
fn key(handle: &Table) -> usize {
    handle.to_pointer() as usize
}

/// What a task waits for: a capability's answer, a response from the
/// network by its deadline, or any of some spawned tasks to end.
enum Waiting {
    Capability(Box<dyn Pending<Answered>>),
    Fetch(Box<dyn Pending<fetch::Answer>>, Instant),
    /// The handles of the tasks awaited; the prelude sets `ended` on one
    /// when its task ends.
    Tasks(Vec<Table>),
}

/// The most passes over the waiting tasks one poll makes: a task that ends
/// in a pass wakes those awaiting it in the next, within the same frame.
const PASSES: usize = 16;

static SERIAL: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The extension running on this thread, by serial, and the task it
    /// runs, if any.
    static CURRENT: Cell<Option<u64>> = const { Cell::new(None) };
    static TASK: RefCell<Option<Thread>> = const { RefCell::new(None) };
}

/// Whether the extension `serial` runs on this thread now.
fn running(serial: u64) -> bool {
    CURRENT.with(Cell::get) == Some(serial)
}

/// Whether an extension runs on this thread now, so that what it called is
/// running inside its call: an extension is not to be called again before
/// that call is done.
pub fn calling() -> bool {
    CURRENT.with(Cell::get).is_some()
}

/// The task running now on this thread, for the Lua wrapper of a function
/// that waits.
fn current_task() -> Option<Thread> {
    TASK.with(|t| t.borrow().clone())
}

/// Every Lua file under the `lua/` of the mod's `eu4-harmony/` folder
/// `harmony`, in name order, compiled as [`open`] and `require` load them,
/// without running any; and each that does not compile, or read, with why.
pub fn compile(harmony: &std::path::Path) -> (Vec<PathBuf>, Vec<String>) {
    fn walk(dir: &std::path::Path, found: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for path in entries.flatten().map(|e| e.path()) {
            if path.is_dir() {
                walk(&path, found);
            } else if path.extension().is_some_and(|x| x == "lua") {
                found.push(path);
            }
        }
    }
    let modules = harmony.join("lua");
    let mut scripts = Vec::new();
    walk(&modules, &mut scripts);
    scripts.sort();
    let lua = Lua::new();
    let mut problems = Vec::new();
    for path in &scripts {
        let file = path.strip_prefix(&modules).unwrap_or(path).to_string_lossy().replace('\\', "/");
        match std::fs::read(path) {
            Ok(source) => {
                if let Err(e) = sandbox::chunk(&lua, source, &file).into_function() {
                    problems.push(e.to_string());
                }
            }
            Err(e) => problems.push(format!("{file}: {e}")),
        }
    }
    (scripts, problems)
}

/// Opens the extension of `m` as the `index`th of `host`: its Lua state made
/// in the sandbox and its `main.lua` run.
pub fn open(index: usize, m: &Mod, host: Arc<dyn Host>) -> Result<Arc<Extension>, String> {
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    let waits = Arc::new(Mutex::new(Waits::default()));
    let opened = sandbox::open(&sandbox::Opening { index, serial, m, host: host.clone(), waits: waits.clone() }).map_err(|e| e.to_string())?;
    let main = m.harmony.join(eu4_harmony_manifest::EXTENSION);
    let source = std::fs::read_to_string(&main).map_err(|e| format!("cannot read {}: {e}", main.display()))?;
    // main.lua runs as a plain call: it cannot wait, and the time limit
    // holds for it too.
    let guard = watch::WatchGuard::start(opened.main_state, None);
    let ran = sandbox::chunk(&opened.lua, source, "main.lua").eval::<LuaValue>();
    let stopped = guard.finish();
    let handlers = match ran.map_err(|e| e.to_string())? {
        LuaValue::Table(t) => t,
        other if stopped => return Err(format!("main.lua {}; it returned {}", watch::STOPPED, other.type_name())),
        other => return Err(format!("main.lua returned {} instead of a table of handlers", other.type_name())),
    };
    let mut windows = match handlers.raw_get::<LuaValue>("windows").map_err(|e| e.to_string())? {
        LuaValue::Nil => Vec::new(),
        declared => {
            let declared = values::to_json(&declared).map_err(|e| format!("main.lua's windows: {e}"))?;
            layout::read(&declared, &|key| host.text(m.id, key).is_some()).map_err(|e| format!("main.lua's {e}"))?
        }
    };
    let images = images::load(m.harmony.parent().unwrap_or(&m.harmony), m.id, &mut windows)?;
    let extension = Arc::new(Extension {
        index,
        serial,
        id: m.id.to_string(),
        name: m.name.to_string(),
        host,
        lua: opened.lua,
        main: opened.main_state as usize,
        handlers,
        windows: std::sync::RwLock::new(Arc::from(windows)),
        images,
        game: opened.game,
        press: opened.press,
        dropped: opened.dropped,
        task_ended: opened.task_ended,
        wait: opened.wait,
        waits,
        state: Mutex::new(State::default()),
    });
    // spawn reaches the extension through its state.
    extension.lua.set_app_data(Arc::downgrade(&extension));
    Ok(extension)
}

impl Extension {
    pub fn index(&self) -> usize {
        self.index
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The mod's name, for the player.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Why the extension was stopped, if it was.
    pub fn stopped(&self) -> Option<String> {
        self.state().stopped.clone()
    }

    /// The windows its `main.lua` returns (plus dynamic definitions), laid out.
    pub fn windows(&self) -> Vec<layout::Window> {
        self.windows_snapshot().to_vec()
    }

    /// Cheap immutable snapshot of the extension's current window layouts.
    pub(crate) fn windows_snapshot(&self) -> Arc<[layout::Window]> {
        Arc::clone(&self.windows.read().unwrap_or_else(|e| e.into_inner()))
    }

    pub(crate) fn define_window(&self, window: layout::Window) {
        let mut guard = self.windows.write().unwrap_or_else(|e| e.into_inner());
        let mut updated = guard.to_vec();
        match updated.iter().position(|w| w.name == window.name) {
            Some(at) => updated[at] = window,
            None => updated.push(window),
        }
        *guard = Arc::from(updated);
    }

    /// Validated entry images, kept alive with the extension's declaration.
    pub fn images(&self) -> &[images::Image] {
        &self.images
    }

    /// How many tasks wait.
    pub fn waiting(&self) -> usize {
        self.state().tasks.len()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log(&self, line: &str) {
        self.host.log(&self.id, line);
    }
}

// ---------- capabilities ----------

/// Runs a capability of the catalogue for the extension, from its Lua
/// wrapper: its answer as Lua values; for a game's refusal `nil, err`; for
/// one that waits, the wait sentinel and the number its task waits on.
/// Called wrongly (outside a handler, arguments of the wrong kind) it is an
/// error.
fn call(
    lua: &Lua,
    at: &sandbox::Calling,
    capability: &eu4_harmony_remote::Capability,
    as_country: Option<eu4_harmony_remote::CountryTag>,
    args: MultiValue,
) -> mlua::Result<MultiValue> {
    if !running(at.serial) {
        return Err(mlua::Error::runtime(format!(
            "game.{}: the game is reached only from a handler, at a safe point, not at the top of main.lua",
            capability.name()
        )));
    }
    let request = sandbox::request_direct(capability, args).map_err(|e| mlua::Error::runtime(format!("game.{}: {e}", capability.name())))?;
    match at.host.run(at.index, request, as_country) {
        Called::Done(response) => answer(lua, || capability.name(), response),
        Called::Later(pending) => Ok(Waits::keep(&at.waits, &at.wait, Waiting::Capability(pending))),
    }
}

/// Sends `http.fetch`'s request for the extension, whose manifest lists
/// `hosts`: the wait sentinel and the number its task waits on. A request
/// the manifest does not allow, or written wrongly, is an error.
fn fetch(at: &sandbox::Calling, hosts: &[String], url: &str, options: Option<Table>) -> mlua::Result<MultiValue> {
    let refuse = |e: String| mlua::Error::runtime(format!("http.fetch: {e}"));
    if hosts.is_empty() {
        return Err(sandbox::undeclared("http.fetch", "network", "network = [\"api.example.com\"]"));
    }
    let target = fetch::target(url).map_err(refuse)?;
    if !fetch::listed(&target, hosts) {
        return Err(refuse(format!("{url} goes to a host the manifest's network permission does not list ({})", hosts.join(", "))));
    }
    let request = fetch::request(target, options).map_err(refuse)?;
    if !running(at.serial) {
        return Err(refuse("a request is sent only from a handler or a task".into()));
    }
    let deadline = Instant::now() + request.timeout;
    Ok(Waits::keep(&at.waits, &at.wait, Waiting::Fetch(at.host.fetch(request), deadline)))
}

/// A capability's answer as Lua values: the result (`true` for one with
/// none), or `nil, err` for a refusal; an error for a request the game could
/// not read. `name` is evaluated only on the cold error path.
fn answer(lua: &Lua, name: impl FnOnce() -> String, answered: Answered) -> mlua::Result<MultiValue> {
    match answered {
        Ok(Output::Answer(answer)) => {
            let serialized = eu4_harmony_remote::form::as_lua(|| values::serialize_to_lua(lua, &answer));
            match serialized {
                Ok(LuaValue::Nil) => Ok(MultiValue::from_iter([LuaValue::Boolean(true)])),
                Ok(value) => Ok(MultiValue::from_iter([value])),
                Err(values::SerializeError::Lua(e)) => Err(e),
                Err(values::SerializeError::Custom(e)) => sandbox::failure(lua, Code::Internal.name(), &format!("the answer cannot be written: {e}")),
            }
        }
        Ok(Output::Json(Value::Null)) => Ok(MultiValue::from_iter([LuaValue::Boolean(true)])),
        Ok(Output::Json(json)) => Ok(MultiValue::from_iter([values::to_lua(lua, &json)?])),
        Err(e) if matches!(e.code, Code::BadRequest | Code::Unavailable) => Err(mlua::Error::runtime(format!("game.{}: {}", name(), e.message))),
        Err(e) => sandbox::failure(lua, e.code.name(), &e.message),
    }
}

// ---------- running ----------

/// What a stretch of a task came to.
enum Stretch {
    Done,
    /// It waits for the answer with this number.
    Waits(u64),
    Failed(String),
}

/// RAII guard binding the thread-local active extension serial and task thread
/// for one monitored Lua call, restoring both even on early return or unwind.
struct ExecutionContext {
    previous_serial: Option<u64>,
    previous_task: Option<Thread>,
}

impl ExecutionContext {
    fn enter(serial: u64, task: Option<Thread>) -> Self {
        let previous_serial = CURRENT.with(|c| c.replace(Some(serial)));
        let previous_task = TASK.with(|t| t.replace(task));
        Self { previous_serial, previous_task }
    }
}

impl Drop for ExecutionContext {
    fn drop(&mut self) {
        CURRENT.with(|c| c.set(self.previous_serial));
        TASK.with(|t| t.replace(self.previous_task.take()));
    }
}

impl Extension {
    /// Runs one monitored Lua call under the active extension context and time
    /// limit, records its duration and timeout streak for top-level stretches,
    /// passes the raw call result and timeout flag to `finish` (for error
    /// logging or task queueing), and stops the extension if consecutive
    /// timeouts reached the limit.
    fn run_monitored<R, T>(&self, state: *const std::ffi::c_void, task: Option<Thread>, run: impl FnOnce() -> R, finish: impl FnOnce(R, bool) -> T) -> T {
        let ctx = ExecutionContext::enter(self.serial, task);
        let is_top_level = ctx.previous_serial.is_none();
        // A task `spawn` runs has its error written on the task that spawned
        // it, which is watched already; a top-level task writes errors on main.
        let main = self.main as *const std::ffi::c_void;
        let also = (is_top_level && state != main).then_some(main);
        let guard = watch::WatchGuard::start(state, also);
        let started = Instant::now();
        let ran = run();
        let elapsed = started.elapsed();
        let timed_out = guard.finish();
        drop(ctx);
        // Only top-level stretches update timing totals and consecutive
        // timeout counts: nested `spawn` stretches share the enclosing turn,
        // so counting them would double-count elapsed time, triple-increment
        // a single timeout, or let a trivial `spawn(function() end)` reset
        // `timeouts` to 0 before an infinite loop.
        if is_top_level {
            self.count(elapsed, timed_out);
        }
        let out = finish(ran, timed_out);
        self.stop_if_timed_out();
        out
    }

    /// Runs one stretch of `thread` with `args`, as the running task, then
    /// records its outcome (`after`) and enforces consecutive timeout shutdown.
    fn run_stretch(&self, from: &str, thread: Thread, args: MultiValue, handle: Option<Table>) {
        let state = thread.to_pointer();
        let task = thread.clone();
        self.run_monitored(
            state,
            Some(task),
            move || {
                let result = thread.resume::<MultiValue>(args);
                (thread, result)
            },
            |(thread, result), _timed_out| {
                let outcome = match result {
                    Err(e) => Stretch::Failed(e.to_string()),
                    Ok(_) if thread.status() != ThreadStatus::Resumable => Stretch::Done,
                    Ok(values) => match values.iter().collect::<Vec<_>>().as_slice() {
                        [first, LuaValue::Integer(number)] if **first == self.wait => Stretch::Waits(*number as u64),
                        _ => {
                            Stretch::Failed("yielded outside a coroutine of the mod's own; a handler gives up its turn only by waiting for a capability".into())
                        }
                    },
                };
                self.after(from, thread, outcome, handle);
            },
        );
    }

    /// Times a stretch, and counts stretches stopped in a row.
    fn count(&self, elapsed: Duration, timed_out: bool) {
        let mut state = self.state();
        state.all.add(elapsed);
        state.session.add(elapsed);
        state.timeouts = if timed_out { state.timeouts + 1 } else { 0 };
        drop(state);
        if elapsed > SLOW {
            self.log(&format!("slow stretch: {} ms", elapsed.as_millis()));
        }
    }

    /// Whether it has the handler `name` and is not stopped.
    pub fn has_handler(&self, name: &str) -> bool {
        self.state().stopped.is_none() && matches!(self.handlers.raw_get::<LuaValue>(name), Ok(LuaValue::Function(_)))
    }

    /// Runs the handler `name` as a new task, with `args` after `game`. A
    /// handler the extension does not have, or a stopped extension, is not
    /// called.
    pub fn handle(&self, name: &str, args: &[Arg]) {
        if self.state().stopped.is_some() {
            return;
        }
        let Ok(LuaValue::Function(handler)) = self.handlers.raw_get::<LuaValue>(name) else { return };
        let started = (|| {
            let thread = self.lua.create_thread(handler)?;
            let mut all = MultiValue::from_iter([LuaValue::Table(self.game.clone())]);
            for arg in args {
                all.push_back(self.arg(arg)?);
            }
            Ok::<_, mlua::Error>((thread, all))
        })();
        match started {
            Ok((thread, all)) => self.run_stretch(name, thread, all, None),
            Err(e) => self.error(name, &e.to_string()),
        }
    }

    /// Runs the action of the button `button` (from 1, left to right) of its
    /// pop-up `popup` as a new task, which closes the pop-up after it unless
    /// the action answers `{ close = false }`.
    pub fn press_popup(&self, popup: u32, button: u32) {
        if self.state().stopped.is_some() {
            return;
        }
        const FROM: &str = "a pop-up's button";
        match self.lua.create_thread(self.press.clone()) {
            Ok(thread) => {
                let args = MultiValue::from_iter([LuaValue::Integer(popup.into()), LuaValue::Integer(button.into())]);
                self.run_stretch(FROM, thread, args, None);
            }
            Err(e) => self.error(FROM, &e.to_string()),
        }
    }

    /// One argument as Lua has it.
    fn arg(&self, arg: &Arg) -> mlua::Result<LuaValue> {
        Ok(match arg {
            Arg::Json(json) => values::to_lua(&self.lua, json)?,
            Arg::Text(text) => LuaValue::String(self.lua.create_string(text)?),
            Arg::Click { right, shift, ctrl, row } => {
                let t = self.lua.create_table()?;
                t.set("right", *right)?;
                t.set("shift", *shift)?;
                t.set("ctrl", *ctrl)?;
                t.set("row", *row)?;
                LuaValue::Table(t)
            }
        })
    }

    /// Starts `runner`, the prelude's wrapper of the function `spawn` was
    /// given, as a task of its own whose handle is `handle`.
    fn spawn(&self, handle: Table, runner: Function) -> mlua::Result<()> {
        let thread = self.lua.create_thread(runner)?;
        // spawn is called from a running stretch: the running task's state
        // is put back once the spawned one gives up its turn.
        self.run_stretch("spawn", thread, MultiValue::new(), Some(handle));
        Ok(())
    }

    /// Cancels the spawned task whose handle is `handle`, which the prelude
    /// has marked cancelled already: a task that waits is dropped now; one
    /// that runs, or is being taken up, at its next wait.
    fn cancel(&self, handle: &Table) {
        let key = key(handle);
        let mut state = self.state();
        match state.tasks.iter().position(|t| t.key() == Some(key)) {
            Some(i) => drop(state.tasks.remove(i)),
            None => drop(state.cancelling.insert(key)),
        }
    }

    /// Whether the task was cancelled since it was last taken up; it is
    /// forgotten as cancelled once this has said so.
    fn cancelled(&self, task: &Task) -> bool {
        task.key().is_some_and(|key| self.state().cancelling.remove(&key))
    }

    fn stop_if_timed_out(&self) {
        if self.state().timeouts >= TIMEOUTS {
            self.stop(&format!("its handlers ran past the time limit ({} s) {TIMEOUTS} times in a row", watch::LIMIT.as_secs()));
        }
    }

    /// What follows a stretch: the task kept while it waits, unless it was
    /// cancelled; an error logged; the extension stopped after the time
    /// limit too often.
    fn after(&self, from: &str, thread: Thread, outcome: Stretch, handle: Option<Table>) {
        match outcome {
            Stretch::Done => {
                if let Some(handle) = &handle {
                    self.state().cancelling.remove(&key(handle));
                }
            }
            Stretch::Waits(number) => {
                let wait = self.waits.lock().unwrap_or_else(|e| e.into_inner()).by_number.remove(&number);
                match wait {
                    Some(wait) => {
                        let task = Task { thread, wait, from: from.to_string(), handle };
                        if !self.cancelled(&task) {
                            self.state().tasks.push(task);
                        }
                    }
                    None => self.error(from, "waited for an answer nobody asked for"),
                }
            }
            Stretch::Failed(message) => {
                if let Some(handle) = &handle {
                    self.state().cancelling.remove(&key(handle));
                }
                self.error(from, &message);
            }
        }
    }

    /// Takes up every waiting task whose answer has come, and those
    /// awaiting a task that ended meanwhile, within the same poll.
    pub fn poll(&self) {
        self.poll_at(Instant::now());
    }

    /// [`poll`](Self::poll) with an explicit monotonic time for fetch
    /// deadlines, so tests can trigger timeouts without waiting.
    pub(crate) fn poll_at(&self, now: Instant) {
        for _ in 0..PASSES {
            if !self.pass(now) {
                break;
            }
        }
    }

    /// One pass over the waiting tasks: whether it took any up.
    fn pass(&self, now: Instant) -> bool {
        let tasks = std::mem::take(&mut self.state().tasks);
        let mut still = Vec::new();
        let mut took = false;
        for mut task in tasks {
            if self.state().stopped.is_some() {
                break;
            }
            if self.cancelled(&task) {
                continue;
            }
            let came = match &mut task.wait {
                Waiting::Capability(pending) => pending.poll().map(|response| answer(&self.lua, || task.from.clone(), response)),
                Waiting::Fetch(pending, deadline) => match pending.poll() {
                    Some(response) => Some(fetch::answer(&self.lua, response)),
                    None if now >= *deadline => Some(fetch::answer(&self.lua, Err(fetch::Failure::Timeout))),
                    None => None,
                },
                Waiting::Tasks(handles) => handles.iter().any(|h| self.task_ended.call::<bool>(h.clone()).unwrap_or(false)).then(|| Ok(MultiValue::new())),
            };
            match came {
                None => still.push(task),
                Some(answer) => {
                    took = true;
                    let Task { thread, from, handle, .. } = task;
                    // An answer that cannot be read is the task's error.
                    match answer {
                        Ok(values) => self.run_stretch(&from, thread, values, handle),
                        Err(e) => self.after(&from, thread, Stretch::Failed(e.to_string()), handle),
                    }
                }
            }
        }
        // A task cancelled after it was passed over in this pass goes now.
        still.retain(|task| !self.cancelled(task));
        // Stopped on the way, it keeps no task: they would never run again.
        let mut state = self.state();
        if state.stopped.is_none() {
            still.append(&mut state.tasks);
            state.tasks = still;
        }
        took
    }

    /// An error in a handler: logged, the same one only counted after its
    /// first few, and the player told of the session's first.
    fn error(&self, from: &str, message: &str) {
        let key = format!("{from}: {message}");
        let session = self.host.session();
        let (count, tell) = {
            let mut state = self.state();
            let count = state.errors.entry(key.clone()).or_insert(0);
            *count += 1;
            let count = *count;
            let tell = state.told != Some(session);
            state.told = Some(session);
            (count, tell)
        };
        if count <= WRITTEN {
            self.log(&format!("error in {key}"));
        } else if self.host.repeated_error(self.id(), &key) {
            self.state().host_summarized = true;
        }
        if count == WRITTEN {
            self.log(&format!("(the same error at the same place is counted from now on: {key})"));
        }
        if tell {
            self.host.first_error(self, from, message);
        }
    }

    /// Stops the extension for the rest of the game.
    fn stop(&self, reason: &str) {
        {
            let mut state = self.state();
            if state.stopped.is_some() {
                return;
            }
            state.stopped = Some(reason.to_string());
            state.tasks.clear();
            state.cancelling.clear();
        }
        self.waits.lock().unwrap_or_else(|e| e.into_inner()).by_number.clear();
        self.log(&format!("stopped: {reason}"));
        self.host.stopped(self, reason);
    }

    /// The session ended: its waiting tasks are dropped, a spawned one's
    /// handle marked cancelled, and any error counts not already summarized by
    /// the host's journal go to the log.
    pub fn session_over(&self) {
        let (dropped, counted) = {
            let mut state = self.state();
            let dropped = std::mem::take(&mut state.tasks);
            state.cancelling.clear();
            let host_summarized = std::mem::replace(&mut state.host_summarized, false);
            let counted: Vec<(String, u32)> = state.errors.drain().filter(|(_, n)| !host_summarized && *n > WRITTEN).collect();
            (dropped, counted)
        };
        self.waits.lock().unwrap_or_else(|e| e.into_inner()).by_number.clear();
        if !dropped.is_empty() {
            self.log(&format!("the session ended: {} waiting task(s) dropped", dropped.len()));
        }
        for handle in dropped.into_iter().filter_map(|t| t.handle) {
            if let Err(e) = self.dropped.call::<()>(handle) {
                self.log(&format!("a dropped task's handle: {e}"));
            }
        }
        for (key, n) in counted {
            self.log(&format!("error {n} times this session: {key}"));
        }
    }

    /// The extension's save data, from its `save_data`
    /// (ADR save-data-is-asked-for-by-save-data), as a plain call that cannot
    /// wait: `None` when it has no `save_data` or is stopped; `Some(Ok(None))`
    /// when it keeps nothing; an error when `save_data` fails or returns what
    /// JSON cannot hold, which is logged as other errors.
    pub fn save_data(&self) -> Option<Result<Option<Value>, String>> {
        if self.state().stopped.is_some() {
            return None;
        }
        let Ok(LuaValue::Function(save_data)) = self.handlers.raw_get::<LuaValue>("save_data") else { return None };
        let outcome = self.run_monitored(
            self.main as *const std::ffi::c_void,
            None,
            || save_data.call::<LuaValue>(self.game.clone()),
            |returned, timed_out| {
                let value = if timed_out {
                    Err(returned.err().map_or_else(|| watch::STOPPED.to_string(), |err| err.to_string()))
                } else {
                    returned.map_err(|err| err.to_string()).and_then(|v| values::to_json(&v)).and_then(|v| {
                        eu4_harmony_remote::checks::save_data::size(v.to_string().len()).map_err(|r| r.message)?;
                        Ok(v)
                    })
                };
                match value {
                    Ok(Value::Null) => Ok(None),
                    Ok(v) => Ok(Some(v)),
                    Err(message) => {
                        let message = format!("{message}; no data is kept for the mod");
                        self.error("save_data", &message);
                        Err(message)
                    }
                }
            },
        );
        Some(outcome)
    }

    /// Its stretches, the time spent in them, and whether it was stopped, as
    /// the startup report writes them.
    pub fn timing(&self) -> String {
        let state = self.state();
        let mut line = format!("{}: {}", self.id, state.all.summary());
        if let Some(reason) = &state.stopped {
            line.push_str(&format!("; STOPPED: {reason}"));
        }
        line
    }

    /// The stretches since this was last asked, which the host asks at a
    /// session's start and end.
    pub fn take_session_times(&self) -> Times {
        std::mem::take(&mut self.state().session)
    }
}

/// The extension a Lua state belongs to, for its globals.
fn extension_of(lua: &Lua) -> Option<Arc<Extension>> {
    lua.app_data_ref::<Weak<Extension>>().and_then(|weak| weak.upgrade())
}

#[cfg(test)]
mod tests;
