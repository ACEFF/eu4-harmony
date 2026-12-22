//! The Lua host with a mod written to a temporary folder and a host that
//! records what the extension does: the sandbox, handlers and tasks, errors
//! and the time limit, and capabilities answering as they do outside a game.
use super::*;
use eu4_harmony_remote::Error;

/// Where a test puts a request's answer.
type Answered = Arc<Mutex<Option<fetch::Answer>>>;

/// A host with no game: capabilities answer `not_in_game`, requests wait
/// until a test answers them, and the rest is recorded.
#[derive(Default)]
struct TestHost {
    log: Mutex<Vec<String>>,
    elements: Mutex<Vec<(String, Element)>>,
    requests: Mutex<Vec<(fetch::Request, Answered)>>,
    told: Mutex<Vec<String>>,
    /// For each capability run, whether it ran inside an extension's call.
    inside: Mutex<Vec<bool>>,
    /// Recorded `(capability_name, as_country)` for each capability call.
    called: Mutex<Vec<(String, Option<eu4_harmony_remote::CountryTag>)>>,
    /// The mod's texts by key.
    texts: Vec<(&'static str, &'static str)>,
    windows: Mutex<Vec<WindowChange>>,
    /// The pop-ups shown, each with the slot its answer is put in.
    /// The pop-ups shown, by number, and those closed.
    popups: Mutex<Vec<(u32, Popup)>>,
    closed: Mutex<Vec<u32>>,
}

/// A request's answer, once a test gives it.
struct Slot(Answered);

impl Pending<fetch::Answer> for Slot {
    fn poll(&mut self) -> Option<fetch::Answer> {
        self.0.lock().unwrap().take()
    }
}

impl Host for TestHost {
    fn run(&self, _: usize, request: Request, as_country: Option<eu4_harmony_remote::CountryTag>) -> Called {
        self.inside.lock().unwrap().push(calling());
        self.called.lock().unwrap().push((request.name(), as_country));
        Called::Done(Err(Error::new(Code::NotInGame, "no game in a test")))
    }
    fn set_element(&self, _: usize, element: &str, value: Element) -> Result<(), String> {
        self.elements.lock().unwrap().push((element.to_string(), value));
        Ok(())
    }
    fn window(&self, _: usize, change: WindowChange) -> Result<(), String> {
        self.windows.lock().unwrap().push(change);
        Ok(())
    }
    fn tooltip(&self, _: usize, window: Option<&str>, widget: &str) -> Result<Text, String> {
        if let Some(window) = window {
            return Ok(self
                .windows
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find_map(|change| match change {
                    WindowChange::Set { window: w, widget: name, value: Property::Tooltip(text) } if w == window && name == widget => Some(text.clone()),
                    _ => None,
                })
                .unwrap_or_default());
        }
        Ok(self
            .elements
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|(name, value)| match value {
                Element::Tooltip(text) if name == widget => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default())
    }
    fn popup(&self, _: usize, popup: Popup) -> Result<u32, String> {
        let mut popups = self.popups.lock().unwrap();
        let number = popups.len() as u32 + 1;
        popups.push((number, popup));
        Ok(number)
    }
    fn close_popup(&self, _: usize, popup: u32) -> Result<(), String> {
        self.closed.lock().unwrap().push(popup);
        Ok(())
    }
    fn paint(&self, _: usize, _: &[(u32, [u8; 4])]) -> Result<(), Error> {
        Ok(())
    }
    fn release_map(&self, _: usize) -> Result<(), Error> {
        Ok(())
    }
    fn text(&self, _: &str, key: &str) -> Option<String> {
        self.texts.iter().find(|(k, _)| *k == key).map(|(_, t)| t.to_string())
    }
    fn language(&self) -> String {
        "english".into()
    }
    fn fetch(&self, request: fetch::Request) -> Box<dyn Pending<fetch::Answer>> {
        let slot = Arc::new(Mutex::new(None));
        self.requests.lock().unwrap().push((request, slot.clone()));
        Box::new(Slot(slot))
    }
    fn log(&self, _: &str, line: &str) {
        self.log.lock().unwrap().push(line.to_string());
    }
    fn session(&self) -> u64 {
        1
    }
    fn first_error(&self, extension: &Extension, from: &str, _: &str) {
        self.told.lock().unwrap().push(format!("{}: {from}", extension.id()));
    }
    fn stopped(&self, extension: &Extension, reason: &str) {
        self.told.lock().unwrap().push(format!("{} stopped: {reason}", extension.id()));
    }
}

/// A mod in its own folder, with `main.lua` and the other files given, and
/// its data folder beside it.
fn write_mod(name: &str, main: &str, others: &[(&str, &str)]) -> (PathBuf, eu4_harmony_manifest::Manifest) {
    let dir = std::env::temp_dir().join(format!("eu4h-lua-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (file, text) in [("eu4-harmony/lua/main.lua", main)].iter().chain(others) {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let manifest_text = others.iter().find(|(f, _)| *f == "eu4-harmony/manifest.toml").map_or("id = \"t\"\napi_version = \"0.3\"", |(_, t)| *t);
    (dir, eu4_harmony_manifest::Manifest::parse(manifest_text).unwrap())
}

/// The mod's extension, opened on a host of its own.
fn load_with(name: &str, main: &str, others: &[(&str, &str)]) -> Result<(Arc<Extension>, Arc<TestHost>), String> {
    let (dir, manifest) = write_mod(name, main, others);
    let host = Arc::new(TestHost::default());
    let m = Mod { id: &manifest.id, name: "T", harmony: dir.join("eu4-harmony"), permissions: &manifest.permissions, data: Some(dir.join("data")) };
    open(0, &m, host.clone()).map(|e| (e, host))
}

fn load_one(name: &str, main: &str, others: &[(&str, &str)]) -> Result<Arc<Extension>, String> {
    load_with(name, main, others).map(|(e, _)| e)
}

/// The value of the global `name` once `handler` ran.
fn after(e: &Extension, handler: &str, name: &str) -> LuaValue {
    e.handle(handler, &[]);
    e.lua.globals().get(name).unwrap()
}

fn text(value: LuaValue) -> String {
    match value {
        LuaValue::String(s) => s.to_str().unwrap().to_string(),
        other => format!("{other:?}"),
    }
}

fn errors(e: &Extension) -> Vec<String> {
    let mut keys: Vec<String> = e.state().errors.keys().cloned().collect();
    keys.sort();
    keys
}

#[test]
fn the_sandbox_has_lua_s_own_libraries_and_nothing_of_the_system() {
    let e = load_one(
        "sandbox",
        r#"
        local seen = {}
        for _, name in ipairs({ "io", "debug", "package", "dofile", "loadfile", "collectgarbage" }) do
          seen[#seen + 1] = name .. "=" .. type(_G[name])
        end
        seen[#seen + 1] = "string.dump=" .. type(string.dump)
        seen[#seen + 1] = "os.clock=" .. type(os.clock) .. " os.time=" .. type(os.time) .. " os.execute=" .. type(os.execute)
        seen[#seen + 1] = "bytecode=" .. tostring((load("\27Lua", "x")))
        -- Text loaded without an environment sees the globals; with one, only it.
        seen[#seen + 1] = "text=" .. load("return type(string)")() .. "," .. tostring(load("return x", "x", "t", { x = 1 })())
        SEEN = table.concat(seen, " ")
        return {}
        "#,
        &[],
    )
    .unwrap();
    assert_eq!(
        text(e.lua.globals().get("SEEN").unwrap()),
        "io=nil debug=nil package=nil dofile=nil loadfile=nil collectgarbage=function string.dump=nil os.clock=function os.time=function os.execute=nil bytecode=nil text=table,1"
    );
}

#[test]
fn the_clock_tells_the_time_only_when_declared() {
    let manifest = "id = \"t\"\napi_version = \"0.3\"\npermissions = { clock = true }";
    let e = load_one("clock", "TIME = math.type(os.time()) .. ' ' .. os.date('%Y'):len() return {}", &[("eu4-harmony/manifest.toml", manifest)]).unwrap();
    assert_eq!(text(e.lua.globals().get("TIME").unwrap()), "integer 4");
    let undeclared =
        load_one("no-clock", "WHY = tostring(select(2, pcall(os.time))) .. ' | ' .. tostring(select(2, pcall(os.date, '%Y'))) return {}", &[]).unwrap();
    let why = text(undeclared.lua.globals().get("WHY").unwrap());
    assert!(why.contains("os.time: the manifest does not declare the clock permission (permissions = { clock = true }"), "{why}");
    assert!(why.contains("os.date: the manifest does not declare the clock permission"), "{why}");
}

struct RemoveDirOnDrop(PathBuf);

impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn files_keep_the_extension_s_data_in_its_own_folder() {
    let _cleanup = RemoveDirOnDrop(std::env::temp_dir().join(format!("eu4h-lua-data-{}", std::process::id())));
    let _cleanup_no_data = RemoveDirOnDrop(std::env::temp_dir().join(format!("eu4h-lua-no-data-{}", std::process::id())));
    let manifest = "id = \"keeper\"\napi_version = \"0.3\"\npermissions = { files = true }";
    // Keep one read-only `files.list()` at top level to verify load-time access,
    // and split disk mutations across short handlers so parallel Windows test
    // I/O cannot push a single Lua stretch past the 1 s wall-clock time limit.
    let e = load_one(
        "data",
        r#"
        local seen = {}
        seen[#seen + 1] = table.concat(files.list(), ",")
        return {
          step1 = function()
            local missing, err = files.read("cache/routes.json")
            seen[#seen + 1] = tostring(missing) .. " " .. err.code
            seen[#seen + 1] = tostring(files.write("cache/routes.json", json.encode({ 151, 152 })))
            files.write("cache/routes.json", "[151]")
            files.write("notes.txt", "x")
          end,
          step2 = function()
            seen[#seen + 1] = files.read("cache/routes.json")
            seen[#seen + 1] = table.concat(files.list(), ",") .. " " .. table.concat(files.list("cache"), ",")
            seen[#seen + 1] = tostring(files.remove("cache/routes.json")) .. " " .. select(2, files.remove("cache/routes.json")).code
            seen[#seen + 1] = tostring(files.remove("cache")) .. " " .. table.concat(files.list(), ",")
          end,
          step3 = function()
            seen[#seen + 1] = tostring(select(2, pcall(files.write, "../escape.txt", "x")))
            seen[#seen + 1] = tostring(select(2, pcall(files.read, "nul")))
            SEEN = table.concat(seen, " | ")
          end,
        }
        "#,
        &[("eu4-harmony/manifest.toml", manifest)],
    )
    .unwrap();
    e.handle("step1", &[]);
    e.handle("step2", &[]);
    let seen = text(after(&e, "step3", "SEEN"));
    assert!(errors(&e).is_empty(), "unexpected handler errors: {:?}", errors(&e));
    let folder = _cleanup.0.join("data");
    let parts: Vec<&str> = seen.split(" | ").collect();
    assert_eq!(parts[..7], ["", "nil not_found", "true", "[151]", "cache/,notes.txt routes.json", "true not_found", "true notes.txt"], "{seen}");
    assert!(parts[7].contains("not a relative path of file names") && parts[8].contains("not a relative path of file names"), "{seen}");
    assert_eq!(std::fs::read_to_string(folder.join("notes.txt")).unwrap(), "x");

    let undeclared = load_one("no-data", "WHY = select(2, pcall(files.read, 'x')) return {}", &[]).unwrap();
    let why = text(undeclared.lua.globals().get("WHY").unwrap());
    assert!(why.contains("files.read: the manifest does not declare the files permission (permissions = { files = true }"), "{why}");
}

#[test]
fn a_request_waits_for_its_response_and_the_task_goes_on() {
    let manifest = "id = \"t\"\napi_version = \"0.3\"\npermissions = { network = [\"api.example.com\"] }";
    let main = r#"
        return {
          on_frame = function(game)
            local response, err = http.fetch("https://api.example.com/score?x=1", {
              method = "post", headers = { ["Content-Type"] = "application/json" }, body = '{"a":1}', timeout = 5,
            })
            GOT = response.status .. " " .. response.headers["x-rank"] .. " " .. response.body
          end,
        }
        "#;
    let (e, host) = load_with("fetch", main, &[("eu4-harmony/manifest.toml", manifest)]).unwrap();
    e.handle("on_frame", &[]);
    assert_eq!(e.waiting(), 1, "{:?}", errors(&e));
    let (request, slot) = host.requests.lock().unwrap().pop().unwrap();
    assert_eq!(
        (request.target.url(), request.method.as_str(), request.body.as_slice()),
        ("https://api.example.com:443/score?x=1".to_string(), "POST", &b"{\"a\":1}"[..])
    );
    assert_eq!(request.headers, [("Content-Type".to_string(), "application/json".to_string())]);
    // Until its answer comes, the task waits.
    e.poll();
    assert_eq!(e.waiting(), 1);
    *slot.lock().unwrap() = Some(Ok(fetch::Response { status: 201, headers: vec![("x-rank".into(), "3".into())], body: b"hello".to_vec() }));
    e.poll();
    assert_eq!(text(e.lua.globals().get("GOT").unwrap()), "201 3 hello", "{:?}", errors(&e));
    assert_eq!(e.waiting(), 0);
}

#[test]
fn a_request_with_no_answer_in_time_fails_with_timeout() {
    let manifest = "id = \"t\"\napi_version = \"0.3\"\npermissions = { network = [\"api.example.com\"] }";
    let main =
        "return { on_frame = function(game) local r, err = http.fetch('https://api.example.com/', { timeout = 60 }) GOT = tostring(r) .. ' ' .. err.code end }";
    let e = load_one("fetch-timeout", main, &[("eu4-harmony/manifest.toml", manifest)]).unwrap();
    e.handle("on_frame", &[]);
    e.poll();
    assert_eq!(e.waiting(), 1);
    assert!(e.lua.globals().get::<LuaValue>("GOT").unwrap().is_nil());
    e.poll_at(Instant::now() + Duration::from_secs(61));
    assert_eq!(text(e.lua.globals().get("GOT").unwrap()), "nil timeout");
    assert_eq!(e.waiting(), 0);
}

#[test]
fn a_request_the_manifest_does_not_allow_is_an_error() {
    let manifest = "id = \"t\"\napi_version = \"0.3\"\npermissions = { network = [\"api.example.com\"] }";
    let e = load_one(
        "fetch-refused",
        r#"
        TOP = select(2, pcall(http.fetch, "https://api.example.com/"))
        return {
          on_frame = function(game)
            local seen = {}
            for _, call in ipairs({
              { "https://example.com/" }, { "https://api.example.com:8443/" }, { "ftp://api.example.com/" },
              { "https://api.example.com/", { timeout = 301 } }, { "https://api.example.com/", { retries = 2 } },
            }) do
              seen[#seen + 1] = tostring(select(2, pcall(http.fetch, call[1], call[2])))
            end
            SEEN = table.concat(seen, " | ")
          end,
        }
        "#,
        &[("eu4-harmony/manifest.toml", manifest)],
    )
    .unwrap();
    assert!(text(e.lua.globals().get("TOP").unwrap()).contains("http.fetch waits for its answer, which it cannot do here"));
    let seen = text(after(&e, "on_frame", "SEEN"));
    let parts: Vec<&str> = seen.split(" | ").collect();
    assert!(parts[0].contains("does not list (api.example.com)") && parts[1].contains("does not list"), "{seen}");
    assert!(parts[2].contains("begins with http:// or https://"), "{seen}");
    assert!(parts[3].contains("timeout is more than 0 and at most 300 seconds") && parts[4].contains("has no option retries"), "{seen}");
    assert!(e.state().tasks.is_empty() && e.waits.lock().unwrap().by_number.is_empty());

    let undeclared = load_one("no-network", "return { on_frame = function(game) WHY = select(2, pcall(http.fetch, 'https://x.com/')) end }", &[]).unwrap();
    let why = text(after(&undeclared, "on_frame", "WHY"));
    assert!(why.contains("http.fetch: the manifest does not declare the network permission"), "{why}");
}

#[test]
fn require_loads_the_mod_s_own_modules_once() {
    let e = load_one(
        "require",
        r#"
        local a = require("range.bfs")
        local b = require("range.bfs")
        SAME = a == b and a.depth == 5
        BAD = select(2, pcall(require, "../main"))
        return {}
        "#,
        &[("eu4-harmony/lua/range/bfs.lua", "LOADS = (LOADS or 0) + 1 return { depth = 5 }")],
    )
    .unwrap();
    let globals = e.lua.globals();
    assert_eq!((globals.get::<bool>("SAME").unwrap(), globals.get::<i64>("LOADS").unwrap()), (true, 1));
    assert!(text(globals.get("BAD").unwrap()).contains("words of letters, digits and _ between dots"));
}

#[test]
fn mod_files_and_json_read_what_the_mod_ships() {
    let e = load_one(
        "files",
        r#"
        local units = json.decode(mod_files.read("data/units.json"))
        UNITS = units.infantry .. " " .. json.encode({ ids = { 545460846646 } })
        local missing, err = mod_files.read("data/none.json")
        MISSING = tostring(missing) .. " " .. err.code
        ESCAPE = select(2, pcall(mod_files.read, "../manifest.toml"))
        return {}
        "#,
        &[("eu4-harmony/data/units.json", r#"{"infantry": 12}"#)],
    )
    .unwrap();
    let globals = e.lua.globals();
    assert_eq!(text(globals.get("UNITS").unwrap()), r#"12 {"ids":[545460846646]}"#);
    assert_eq!(text(globals.get("MISSING").unwrap()), "nil not_found");
    assert!(text(globals.get("ESCAPE").unwrap()).contains("not a relative path"));
}

#[test]
fn main_lua_returns_its_handlers_and_reaches_no_game() {
    assert!(load_one("nothing", "return 5", &[]).err().unwrap().contains("returned integer instead of a table of handlers"));
    assert!(load_one("broken", "return {", &[]).err().unwrap().contains("main.lua"));
    let e = load_one("top", "OK, WHY = pcall(function() return game end) return {}", &[]).unwrap();
    assert_eq!(e.lua.globals().get::<LuaValue>("WHY").unwrap(), LuaValue::Nil);
    let top = load_one("top-call", "return { on_frame = function(game) GAME = game end }", &[]).unwrap();
    let game: Table = after(&top, "on_frame", "GAME").as_table().cloned().unwrap();
    // Called from outside a handler, a capability is an error.
    let session: Table = game.get("session").unwrap();
    let get: Function = session.get("get").unwrap();
    assert!(get.call::<LuaValue>(()).unwrap_err().to_string().contains("only from a handler"));
}

#[test]
fn a_capability_outside_a_game_answers_nil_and_why() {
    let e = load_one(
        "capability",
        r#"
        return {
          on_frame = function(game)
            local session, err = game.session.get()
            ANSWER = tostring(session) .. " " .. err.code
            WRONG = select(2, pcall(game.army.move, 1, "x"))
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    // Off the game thread, with no game: refused, never an error.
    let answer = text(after(&e, "on_frame", "ANSWER"));
    assert!(answer == "nil not_in_game" || answer == "nil internal", "{answer}");
    assert!(text(e.lua.globals().get("WRONG").unwrap()).contains("province: a province such as 151, not a string"));
}

#[test]
fn a_capability_runs_inside_its_extension_s_call() {
    // The host is told so, as what the capability makes happen (a console
    // command loading a save, say) must not call extensions again within.
    let (e, host) = load_with("inside", "return { on_frame = function(game) game.session.get() end }", &[]).unwrap();
    assert!(!calling());
    e.handle("on_frame", &[]);
    assert!(!calling());
    assert_eq!(*host.inside.lock().unwrap(), [true]);
}

#[test]
fn an_error_ends_the_call_and_the_next_signal_calls_again() {
    let e = load_one("errors", "return { on_frame = function(game) CALLS = (CALLS or 0) + 1 error('boom') end }", &[]).unwrap();
    for _ in 0..5 {
        e.handle("on_frame", &[]);
    }
    assert_eq!(e.lua.globals().get::<i64>("CALLS").unwrap(), 5);
    let keys = errors(&e);
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert!(keys[0].starts_with("on_frame: ") && keys[0].contains("boom"), "{keys:?}");
    assert_eq!(e.state().errors[&keys[0]], 5);
    assert!(e.state().stopped.is_none());
    e.session_over();
    assert!(e.state().errors.is_empty());
}

#[test]
fn spawn_starts_a_task_only_from_a_handler() {
    let e = load_one(
        "spawn",
        r#"
        TOP = select(2, pcall(spawn, function() end))
        return { on_frame = function(game) spawn(function() SPAWNED = true end) AFTER = SPAWNED end }
        "#,
        &[],
    )
    .unwrap();
    assert!(text(e.lua.globals().get("TOP").unwrap()).contains("only from a handler"));
    // From a handler, the function runs at once.
    assert_eq!(after(&e, "on_frame", "AFTER"), LuaValue::Boolean(true), "{:?}", errors(&e));
}

const NETWORK: &str = "id = \"t\"\napi_version = \"0.3\"\npermissions = { network = [\"api.example.com\"] }";

/// Answers the waiting requests whose path is `path` with `status`.
fn respond(host: &TestHost, path: &str, status: u32) {
    for (request, slot) in host.requests.lock().unwrap().iter() {
        if request.target.url().ends_with(path) {
            *slot.lock().unwrap() = Some(Ok(fetch::Response { status, headers: vec![], body: vec![] }));
        }
    }
}

#[test]
fn a_spawned_task_is_awaited_for_what_its_function_returned() {
    let main = r#"
        return {
          on_frame = function(game)
            local t = spawn(function(a, b)
              local r = http.fetch("https://api.example.com/a")
              return a + b, r.status
            end, 1, 2)
            local before = t:done()
            local sum, status = t:await()
            GOT = sum .. " " .. status .. " " .. tostring(before) .. " " .. tostring(t:done())
          end,
        }
        "#;
    let (e, host) = load_with("await", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_frame", &[]);
    // The spawned task waits for its response, the handler for the task.
    assert_eq!(e.waiting(), 2, "{:?}", errors(&e));
    e.poll();
    assert_eq!(e.waiting(), 2);
    respond(&host, "/a", 200);
    // Both are taken up in the same poll.
    e.poll();
    assert_eq!(text(e.lua.globals().get("GOT").unwrap()), "3 200 false true", "{:?}", errors(&e));
    assert_eq!(e.waiting(), 0);
}

#[test]
fn await_raises_a_task_s_error_again_and_a_cancelled_task_s() {
    let main = r#"
        return {
          on_frame = function(game)
            local failing = spawn(function() http.fetch("https://api.example.com/f") error("boom") end)
            local ok, err = pcall(failing.await, failing)
            FAILED = tostring(ok) .. " " .. tostring(err)
          end,
          on_day = function(game)
            local waiting = spawn(function() http.fetch("https://api.example.com/w") LEAKED = true end)
            waiting:cancel()
            waiting:cancel()
            local ok, err = pcall(waiting.await, waiting)
            CANCELLED = tostring(ok) .. " " .. err.code .. " " .. tostring(err) .. " " .. tostring(waiting:done())
          end,
        }
        "#;
    let (e, host) = load_with("await-errors", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_frame", &[]);
    respond(&host, "/f", 200);
    e.poll();
    let failed = text(e.lua.globals().get("FAILED").unwrap());
    assert!(failed.starts_with("false ") && failed.contains("boom"), "{failed}");
    // The task's own error is logged as any task's.
    assert!(errors(&e).iter().any(|k| k.starts_with("spawn: ") && k.contains("boom")), "{:?}", errors(&e));
    // A cancelled task waits no more, and its answer is dropped.
    e.handle("on_day", &[]);
    assert_eq!(text(e.lua.globals().get("CANCELLED").unwrap()), "false cancelled cancelled: the task was cancelled true", "{:?}", errors(&e));
    assert_eq!(e.waiting(), 0);
    respond(&host, "/w", 200);
    e.poll();
    assert!(e.lua.globals().get::<LuaValue>("LEAKED").unwrap().is_nil());
}

#[test]
fn await_all_waits_for_every_task_and_await_any_for_the_first() {
    let main = r#"
        return {
          on_frame = function(game)
            local a = spawn(function() return http.fetch("https://api.example.com/a").status end)
            local b = spawn(function() return http.fetch("https://api.example.com/b").status end)
            local first, status = await_any({ a, b })
            ANY = first .. " " .. status
            local all = await_all({ a, b })
            ALL = all[1] .. " " .. all[2]
          end,
          on_day = function(game)
            local ok = spawn(function() return http.fetch("https://api.example.com/c").status end)
            local bad = spawn(function() http.fetch("https://api.example.com/d") error("bad") end)
            local caught, err = pcall(await_all, { ok, bad })
            ALL_FAILED = tostring(caught) .. " " .. tostring(err)
            local caught_any, any_err = pcall(await_any, {})
            EMPTY = tostring(caught_any) .. " " .. any_err
            local wrong, wrong_err = pcall(await_all, { 1 })
            NOT_TASK = tostring(wrong) .. " " .. wrong_err
          end,
        }
        "#;
    let (e, host) = load_with("await-all", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_frame", &[]);
    respond(&host, "/b", 202);
    e.poll();
    assert_eq!(text(e.lua.globals().get("ANY").unwrap()), "2 202", "{:?}", errors(&e));
    assert!(e.lua.globals().get::<LuaValue>("ALL").unwrap().is_nil());
    respond(&host, "/a", 201);
    e.poll();
    assert_eq!(text(e.lua.globals().get("ALL").unwrap()), "201 202", "{:?}", errors(&e));
    // The first task found failed raises its error, though another runs on.
    e.handle("on_day", &[]);
    respond(&host, "/d", 200);
    e.poll();
    let failed = text(e.lua.globals().get("ALL_FAILED").unwrap());
    assert!(failed.starts_with("false ") && failed.contains("bad"), "{failed}");
    assert!(text(e.lua.globals().get("EMPTY").unwrap()).contains("await_any takes at least one task"));
    assert!(text(e.lua.globals().get("NOT_TASK").unwrap()).contains("await_all takes tasks, as spawn and async functions return them, not a number"));
}

#[test]
fn an_async_function_starts_a_task_at_each_call() {
    let main = r#"
        local double = async(function(x) return x * 2 end)
        return {
          on_frame = function(game)
            local a, b = double(21), double(4)
            ASYNC = a:await() + b:await()
            SAME = a ~= b
          end,
        }
        "#;
    let e = load_one("async", main, &[]).unwrap();
    assert_eq!(after(&e, "on_frame", "ASYNC"), LuaValue::Integer(50), "{:?}", errors(&e));
    assert_eq!(e.lua.globals().get::<LuaValue>("SAME").unwrap(), LuaValue::Boolean(true));
}

#[test]
fn awaiting_waits_only_in_a_task_and_never_for_itself() {
    let main = r#"
        return {
          on_frame = function(game)
            ME = spawn(function()
              http.fetch("https://api.example.com/me")
              local ok, err = pcall(ME.await, ME)
              SELF = tostring(err)
            end)
          end,
          on_day = function(game)
            local t = spawn(function() http.fetch("https://api.example.com/x") end)
            local co = coroutine.wrap(function() return pcall(t.await, t) end)
            local ok, err = co()
            OWN = tostring(err)
          end,
        }
        "#;
    let (e, host) = load_with("await-self", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_frame", &[]);
    respond(&host, "/me", 200);
    e.poll();
    assert!(text(e.lua.globals().get("SELF").unwrap()).contains("a task cannot await itself"), "{:?}", errors(&e));
    e.handle("on_day", &[]);
    assert!(text(e.lua.globals().get("OWN").unwrap()).contains("await waits for its answer, which it cannot do here"), "{:?}", errors(&e));
}

#[test]
fn a_task_cancelled_while_it_runs_or_is_taken_up_is_dropped_at_its_wait() {
    let main = r#"
        return {
          on_frame = function(game)
            ME = spawn(function()
              http.fetch("https://api.example.com/one")
              ME:cancel()
              http.fetch("https://api.example.com/two")
              PAST_SELF = true
            end)
          end,
          on_day = function(game)
            spawn(function() http.fetch("https://api.example.com/first") OTHER:cancel() end)
            OTHER = spawn(function() http.fetch("https://api.example.com/second") PAST_OTHER = true end)
          end,
        }
        "#;
    let (e, host) = load_with("cancel-running", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_frame", &[]);
    respond(&host, "/one", 200);
    e.poll();
    // It cancelled itself, and went at its next wait.
    assert_eq!(e.waiting(), 0, "{:?}", errors(&e));
    respond(&host, "/two", 200);
    e.poll();
    assert!(e.lua.globals().get::<LuaValue>("PAST_SELF").unwrap().is_nil());
    // A task cancelled by one taken up before it in the same poll is not
    // taken up, though its answer came.
    e.handle("on_day", &[]);
    respond(&host, "/first", 200);
    respond(&host, "/second", 200);
    e.poll();
    assert!(e.lua.globals().get::<LuaValue>("PAST_OTHER").unwrap().is_nil(), "{:?}", errors(&e));
    assert_eq!(e.waiting(), 0);
    assert!(e.state().cancelling.is_empty());
}

#[test]
fn a_task_dropped_with_its_session_is_cancelled_for_whoever_awaits_it_later() {
    let main = r#"
        return {
          on_frame = function(game) KEPT = spawn(function() http.fetch("https://api.example.com/never") end) end,
          on_day = function(game)
            local ok, err = pcall(KEPT.await, KEPT)
            LATER = err.code
          end,
        }
        "#;
    let e = load_one("session-dropped", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_frame", &[]);
    assert_eq!(e.waiting(), 1);
    e.session_over();
    assert_eq!(e.waiting(), 0);
    assert_eq!(after(&e, "on_day", "LATER"), LuaValue::String(e.lua.create_string("cancelled").unwrap()), "{:?}", errors(&e));
}

#[test]
fn one_text_description_reaches_window_row_host_and_popup_fields_without_aliasing() {
    let main = r#"
        local initial = {key="COUNT", values={N=3}}
        return {
          windows = { tools = { size={400,400}, title=initial, items={
            {type="text",name="result",size={200,20},text=initial,tooltip=initial},
            {type="button",name="button",text=initial},
            {type="list",name="rows",size={200,100},row={size={200,30},items={
              {type="text",name="cell",size={200,20},text=initial,tooltip=initial}
            }}}
          }}},
          on_frame = function(game)
            local content = {key="COUNT",values={N=3}}
            game.window.tools.result.text = content
            game.window.tools.result.tooltip = content
            game.ui.label.text = content
            game.ui.label.tooltip = content
            game.window.tools.rows.rows = {{cell={text=content,tooltip=content}},{cell=content}}
            game.popup{title=content,text={text="COUNT"},buttons={{text=content}}}
            content.values.N = 99
            local copy = game.window.tools.result.tooltip
            copy.values.N = 42
            assert(game.window.tools.result.tooltip.values.N == "3")
          end,
          on_day = function(game)
            game.window.tools.result.text = nil
            game.window.tools.result.tooltip = nil
            game.ui.label.text = nil
            game.ui.label.tooltip = nil
          end,
          on_button = function(game)
            game.ui.label.text = text.get("COUNT",{N=7})
            game.window.tools.result.text = "COUNT"
          end,
        }
    "#;
    let (e, host) = load_texts("shared-visible-text", main, &[("COUNT", "§YCount $N$§!\nReady")]).unwrap();
    let expected = Text::declaration(&serde_json::json!({"key":"COUNT","values":{"N":3}}), &|_| true).unwrap();
    let windows = e.windows();
    let window = &windows[0];
    assert_eq!(window.title.as_ref(), Some(&expected));
    assert!(matches!(&window.widgets[0].kind, layout::Kind::Text { text: Some(text), .. } if text == &expected));
    assert!(matches!(&window.widgets[1].kind, layout::Kind::Button { text: Some(text), .. } if text == &expected));
    e.handle("on_frame", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(host.elements.lock().unwrap()[0].1, Element::Text(expected.clone()));
    let changes = host.windows.lock().unwrap();
    assert!(matches!(&changes[0], WindowChange::Set { value: Property::Text(text), .. } if text == &expected));
    let WindowChange::Rows { rows, .. } = &changes[2] else { panic!("missing rows") };
    assert!(rows.iter().all(|row| row.iter().any(|(_, property)| property == &Property::Text(expected.clone()))));
    drop(changes);
    let popups = host.popups.lock().unwrap();
    assert_eq!(popups[0].1.title, "§YCount 3§!\nReady");
    assert_eq!(popups[0].1.text, "COUNT", "literal text is not looked up again");
    assert_eq!(popups[0].1.buttons, ["§YCount 3§!\nReady"]);
    drop(popups);
    e.handle("on_day", &[]);
    assert!(matches!(&host.windows.lock().unwrap()[3], WindowChange::Set { value: Property::Text(text), .. } if text == &Text::default()));
    assert_eq!(host.elements.lock().unwrap()[2].1, Element::Text(Text::default()));
    e.handle("on_button", &[]);
    assert_eq!(host.elements.lock().unwrap().last().unwrap().1, Element::Text("§YCount 7§!\nReady".into()));
    assert!(matches!(host.windows.lock().unwrap().last().unwrap(), WindowChange::Set { value: Property::Text(text), .. } if text == &Text::from("COUNT")));
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
}

#[test]
fn tooltips_are_readable_descriptions_and_reading_does_not_expose_mutable_state() {
    let main = r#"
        return {
          windows = { tools = { size = {300,200}, items = {
            {type="text", name="result", size={200,20}}
          }}},
          on_frame = function(game)
            local source = {key="COUNT", values={N=0}}
            game.window.tools.result.tooltip = source
            game.ui.button.tooltip = source
            source.values.N = 99
            assert(game.window.tools.result.tooltip.values.N == "0")
            local copy = game.ui.button.tooltip
            copy.values.N = 42
            assert(game.ui.button.tooltip.values.N == "0")
            game.window.tools.result.tooltip = nil
            game.ui.button.tooltip = {text="§YReady§!\\nNext"}
            assert(game.window.tools.result.tooltip.text == "")
            assert(game.ui.button.tooltip.text == "§YReady§!\\nNext")
          end,
        }
    "#;
    let (e, _) = load_texts("tooltip-content", main, &[("COUNT", "$N$")]).unwrap();
    e.handle("on_frame", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
}

#[test]
fn an_element_is_set_and_never_read() {
    let e = load_one("element", "return { on_frame = function(game) local _ = game.ui.button.visible end }", &[]).unwrap();
    e.handle("on_frame", &[]);
    assert!(errors(&e).iter().any(|k| k.contains("game.ui.button.visible is set, not read")), "{:?}", errors(&e));
}

#[test]
fn the_time_limit_stops_a_handler_and_three_in_a_row_the_extension() {
    let e = load_one("forever", "return { on_frame = function(game) while true do end end }", &[]).unwrap();
    let started = Instant::now();
    e.handle("on_frame", &[]);
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert!(errors(&e).iter().any(|k| k.contains(watch::STOPPED)), "{:?}", errors(&e));
    assert_eq!(e.state().timeouts, 1);
    e.handle("on_frame", &[]);
    e.handle("on_frame", &[]);
    assert!(e.state().stopped.as_deref().is_some_and(|r| r.contains("time limit")));
    // A stopped extension is not called again.
    let before = e.state().all.count;
    e.handle("on_frame", &[]);
    assert_eq!(e.state().all.count, before);
}

/// Whether `e`'s handler `name`, run on a thread of its own, returns within
/// a few seconds: a handler the time limit does not stop runs on there
/// instead of hanging the tests.
fn returns_in_time(e: &Arc<Extension>, name: &str) -> bool {
    let (e, name, (returned, came)) = (e.clone(), name.to_string(), std::sync::mpsc::channel());
    std::thread::spawn(move || {
        e.handle(&name, &[]);
        let _ = returned.send(());
    });
    came.recv_timeout(Duration::from_secs(5)).is_ok()
}

#[test]
fn running_out_of_the_extension_s_memory_is_an_error() {
    let e = load_one(
        "memory",
        r#"
        return {
          on_big = function(game) BIG = #string.rep("x", 300 * 1024 * 1024) end,
          on_grow = function(game)
            local kept = {}
            for i = 1, 1e6 do kept[i] = string.rep("x", 1024 * 1024) end
          end,
          on_day = function(game) DAY = #string.rep("x", 1024 * 1024) end,
        }
        "#,
        &[],
    )
    .unwrap();
    let out_of_memory = |handler: &str| errors(&e).iter().any(|k| k.starts_with(handler) && k.contains("not enough memory"));
    e.handle("on_big", &[]);
    assert!(out_of_memory("on_big"), "{:?}", errors(&e));
    assert_eq!(e.lua.globals().get::<LuaValue>("BIG").unwrap(), LuaValue::Nil);
    // Growing to the limit a little at a time, under a lower limit to be
    // quick: the memory a test fills is new to the process, and slow.
    assert_eq!(e.lua.set_memory_limit(32 * 1024 * 1024).unwrap(), sandbox::MEMORY);
    e.handle("on_grow", &[]);
    assert!(out_of_memory("on_grow"), "{:?}", errors(&e));
    assert!(e.lua.used_memory() <= 32 * 1024 * 1024, "{}", e.lua.used_memory());
    // Once what held it is gone, the memory is the extension's again.
    assert_eq!(after(&e, "on_day", "DAY"), LuaValue::Integer(1024 * 1024), "{:?}", errors(&e));
    assert!(e.state().stopped.is_none());
}

#[test]
fn a_stopped_extension_keeps_no_waiting_tasks() {
    let manifest = "id = \"t\"\napi_version = \"0.3\"\npermissions = { network = [\"api.example.com\"] }";
    let main = r#"
        return {
          on_wait = function(game) http.fetch("https://api.example.com/never") end,
          on_spin = function(game) http.fetch("https://api.example.com/spin") while true do end end,
        }
        "#;
    let (e, host) = load_with("stopped-tasks", main, &[("eu4-harmony/manifest.toml", manifest)]).unwrap();
    e.handle("on_wait", &[]);
    for _ in 0..TIMEOUTS {
        e.handle("on_spin", &[]);
    }
    assert_eq!(e.waiting(), 1 + TIMEOUTS as usize, "{:?}", errors(&e));
    for (request, slot) in host.requests.lock().unwrap().iter() {
        if request.target.url().ends_with("/spin") {
            *slot.lock().unwrap() = Some(Ok(fetch::Response { status: 200, headers: vec![], body: vec![] }));
        }
    }
    // The task still waiting is looked at before the ones whose answers
    // came, which run past the time limit until the extension is stopped.
    e.poll();
    assert!(e.state().stopped.is_some());
    assert_eq!(e.waiting(), 0);
}

#[test]
fn the_time_limit_is_not_caught_by_pcall() {
    let e = load_one(
        "pcall-forever",
        r#"
        return {
          on_frame = function(game) while true do pcall(function() while true do end end) end end,
          on_day = function(game) DAY = true end,
        }
        "#,
        &[],
    )
    .unwrap();
    assert!(returns_in_time(&e, "on_frame"));
    assert!(errors(&e).iter().any(|k| k.contains(watch::STOPPED)), "{:?}", errors(&e));
    assert_eq!(e.state().timeouts, 1);
    // Once the stretch has ended, the next one runs as before.
    assert_eq!(after(&e, "on_day", "DAY"), LuaValue::Boolean(true), "{:?}", errors(&e));
}

#[test]
fn the_time_limit_holds_in_a_coroutine_of_the_mod_s_own() {
    let e = load_one(
        "coroutine-forever",
        r#"
        local spin = coroutine.create(function() coroutine.yield() while true do end end)
        return {
          on_wrap = function(game) coroutine.wrap(function() while true do end end)() end,
          on_resume = function(game) coroutine.resume(spin) coroutine.resume(spin) end,
          -- The error the coroutine ends with is caught, and the task goes on.
          on_caught = function(game)
            coroutine.resume(coroutine.create(function() while true do end end))
            while true do end
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    for handler in ["on_wrap", "on_resume", "on_caught"] {
        assert!(returns_in_time(&e, handler), "{handler}");
        assert!(errors(&e).iter().any(|k| k.starts_with(handler) && k.contains(watch::STOPPED)), "{handler}: {:?}", errors(&e));
    }
    assert!(e.state().stopped.is_some());
}

#[test]
fn the_time_limit_holds_while_a_task_s_error_is_written() {
    let e = load_one(
        "tostring-forever",
        "return { on_frame = function(game) error(setmetatable({}, { __tostring = function() while true do end end })) end }",
        &[],
    )
    .unwrap();
    assert!(returns_in_time(&e, "on_frame"));
    assert!(errors(&e).iter().any(|k| k.contains(watch::STOPPED)), "{:?}", errors(&e));
}

#[test]
fn coroutines_of_the_mod_s_own_yield_resume_and_fail_as_lua_s_do() {
    let e = load_one(
        "coroutine-lua",
        r##"
        return {
          on_frame = function(game)
            local co = coroutine.wrap(function(a) local b = coroutine.yield(a + 1) return b * 2 end)
            local seen = { co(1), co(10) }
            local c = coroutine.create(function(...) coroutine.yield(select("#", ...)) error({ code = 7 }) end)
            seen[#seen + 1] = select(2, coroutine.resume(c, nil, nil))
            local ok, err = coroutine.resume(c)
            seen[#seen + 1] = tostring(ok) .. " " .. err.code .. " " .. coroutine.status(c)
            seen[#seen + 1] = select(2, coroutine.resume(c))
            seen[#seen + 1] = select(2, pcall(coroutine.wrap(function() error("boom") end)))
            seen[#seen + 1] = select(2, pcall(coroutine.resume, 5))
            SEEN = table.concat(seen, " | ")
          end,
        }
        "##,
        &[],
    )
    .unwrap();
    let seen = text(after(&e, "on_frame", "SEEN"));
    let parts: Vec<&str> = seen.split(" | ").collect();
    assert_eq!(parts[..5], ["2", "20", "2", "false 7 dead", "cannot resume dead coroutine"], "{seen}");
    assert!(parts[5].ends_with("boom") && parts[5].contains("main.lua"), "{seen}");
    assert!(parts[6].contains("bad argument #1") && parts[6].contains("thread expected, got number"), "{seen}");
}

#[test]
fn a_yield_of_the_mod_s_own_outside_its_coroutines_is_an_error() {
    let e = load_one("yield", "return { on_frame = function(game) coroutine.yield(1) end }", &[]).unwrap();
    e.handle("on_frame", &[]);
    assert!(errors(&e).iter().any(|k| k.contains("yielded outside a coroutine")), "{:?}", errors(&e));
    // Its own coroutines yield as Lua's do.
    let own =
        load_one("own-coroutine", "return { on_frame = function(game) local c = coroutine.wrap(function() coroutine.yield(7) end) SEVEN = c() end }", &[])
            .unwrap();
    assert_eq!(after(&own, "on_frame", "SEVEN"), LuaValue::Integer(7));
}

#[test]
fn the_sandbox_has_every_global_the_catalogue_describes_and_no_other() {
    use eu4_harmony_remote::lua::{FUNCTIONS, GLOBALS};
    use std::collections::BTreeSet;
    const LUA_S_OWN: &[&str] = &[
        "_G",
        "_VERSION",
        "assert",
        "collectgarbage",
        "error",
        "getmetatable",
        "ipairs",
        "load",
        "next",
        "pairs",
        "pcall",
        "rawequal",
        "rawget",
        "rawlen",
        "rawset",
        "select",
        "setmetatable",
        "tonumber",
        "tostring",
        "type",
        "warn",
        "xpcall",
        "string",
        "table",
        "math",
        "utf8",
        "coroutine",
        "os",
    ];
    let e = load_one("described", "return { on_frame = function(game) GAME = game end }", &[]).unwrap();
    let keys = |t: &Table| -> BTreeSet<String> { t.pairs::<String, LuaValue>().map(|p| p.unwrap().0).collect() };
    let globals: BTreeSet<String> = keys(&e.lua.globals()).into_iter().filter(|k| !LUA_S_OWN.contains(&k.as_str()) && k != "GAME").collect();
    assert_eq!(globals, GLOBALS.iter().map(|g| g.to_string()).collect::<BTreeSet<_>>());
    // Each global table holds the functions described under it.
    let under = |table: &str| -> BTreeSet<String> {
        FUNCTIONS.iter().filter_map(|f| f.name.strip_prefix(&format!("{table}.")).filter(|rest| !rest.contains('.')).map(String::from)).collect()
    };
    for table in GLOBALS {
        if let Ok(t) = e.lua.globals().get::<Table>(*table) {
            assert_eq!(keys(&t), under(table), "{table}");
        }
    }
    let os: Table = e.lua.globals().get("os").unwrap();
    assert_eq!(keys(&os), under("os"));
    let game: Table = after(&e, "on_frame", "GAME").as_table().cloned().unwrap();
    assert_eq!(keys(&game.get::<Table>("map").unwrap()), under("game.map"));
}

/// A feed that records when it is asked, and gives one mod save data.
#[derive(Default)]
struct TestFeed {
    asked: Vec<String>,
    lost: Vec<usize>,
    clicks: Vec<dispatch::Click>,
    windows: Vec<dispatch::WindowSeen>,
}

impl dispatch::Feed for TestFeed {
    fn session_begins(&mut self, session: u64) {
        self.asked.push(format!("session {session}"));
    }
    fn saved(&mut self, id: &str) -> Option<Value> {
        (id == "first").then(|| serde_json::json!({ "n": 7 }))
    }
    fn map_lost(&mut self) -> Vec<usize> {
        self.asked.push("map_lost".into());
        std::mem::take(&mut self.lost)
    }
    fn clicks(&mut self) -> Vec<dispatch::Click> {
        self.asked.push("clicks".into());
        std::mem::take(&mut self.clicks)
    }
    fn windows(&mut self) -> Vec<dispatch::WindowSeen> {
        self.asked.push("windows".into());
        std::mem::take(&mut self.windows)
    }
    fn popups_pressed(&mut self) -> Vec<dispatch::PopupPressed> {
        self.asked.push("popups_pressed".into());
        Vec::new()
    }
}

#[test]
fn a_frame_reaches_every_extension_in_its_order() {
    let main = r#"
        local function say(...) log(table.concat({ ... }, " ")) end
        return {
          on_session = function(game, saved) say(ID, "session", tostring(saved and saved.n)) end,
          on_day = function(game, date) say(ID, "day", date.year .. "." .. date.month .. "." .. date.day) end,
          on_month = function(game, date) say(ID, "month", date.month) end,
          on_army_ordered = function(game, army) say(ID, "ordered", math.type(army), army) end,
          on_battle = function(game, battle) say(ID, "battle", battle.winner, #battle.attackers) end,
          on_session_ended = function(game, reason) say(ID, "ended", reason) end,
          on_map_lost = function(game) say(ID, "map_lost") end,
          on_button = function(game, name, click) say(ID, "button", name, tostring(click.right), tostring(click.row)) end,
          on_window = function(game, name, open) say(ID, "window", name, tostring(open)) end,
          on_frame = function(game) say(ID, "frame") end,
        }
    "#;
    let host = Arc::new(TestHost::default());
    let mut opened = Vec::new();
    for (index, id) in ["first", "second"].into_iter().enumerate() {
        let (dir, manifest) = write_mod(&format!("dispatch-{id}"), &format!("ID = {id:?}\n{main}"), &[]);
        let m = Mod { id, name: id, harmony: dir.join("eu4-harmony"), permissions: &manifest.permissions, data: None };
        opened.push(open(index, &m, host.clone()).unwrap());
    }
    use eu4_harmony_remote::{signals::*, ArmyId, CountryTag, Date, ProvinceId};
    let date = Date::parse("1444.12.1").unwrap();
    let tag = |t: &str| serde_json::from_value::<CountryTag>(serde_json::json!(t)).unwrap();
    let heard: Vec<dispatch::Heard> = [
        Signal::Session { session: 3 },
        Signal::ArmyOrdered { army: ArmyId(4294967377) },
        Signal::Battle {
            province: ProvinceId(151),
            naval: false,
            attackers: vec![tag("TUR")],
            defenders: vec![tag("BYZ")],
            winner: Winner::Attackers,
            attacker_losses: 100,
            defender_losses: 900,
        },
        Signal::Day { date },
        Signal::Month { date },
    ]
    .iter()
    .map(dispatch::Heard::of)
    .collect();
    let mut feed = TestFeed {
        lost: vec![1],
        clicks: vec![dispatch::Click { extension: 0, button: "go".into(), right: true, shift: false, ctrl: false, row: None }],
        windows: vec![dispatch::WindowSeen { extension: 1, window: "reforms".into(), open: true }],
        ..Default::default()
    };
    dispatch::frame(&opened, &heard, &mut feed);
    dispatch::hear(&opened, &dispatch::Heard::of(&Signal::SessionEnded { reason: SessionEnd::Load }), &mut feed);
    let log: Vec<String> = host.log.lock().unwrap().iter().filter(|l| !l.starts_with("slow stretch:")).cloned().collect();
    assert_eq!(
        log,
        [
            "first session 7",
            "second session nil",
            "first ordered integer 4294967377",
            "second ordered integer 4294967377",
            "first battle attackers 1",
            "second battle attackers 1",
            "first day 1444.12.1",
            "second day 1444.12.1",
            "first month 12",
            "second month 12",
            "second map_lost",
            "first button go true nil",
            "second window reforms true",
            "first frame",
            "second frame",
            "first ended load",
            "second ended load",
        ]
    );
    // The map and the clicks are asked for when their turn comes, after
    // what was heard.
    assert_eq!(feed.asked, ["session 3", "map_lost", "clicks", "windows", "popups_pressed"]);
    let listened: Vec<&str> = dispatch::listened(&opened).iter().map(|k| k.name()).collect();
    assert_eq!(listened, ["session", "session_ended", "day", "month", "army_ordered", "battle"]);
}

#[test]
fn an_signal_a_test_raises_is_held_to_its_shape() {
    use eu4_harmony_remote::signals::Kind;
    use serde_json::json;
    let heard = dispatch::Heard::new(Kind::WarDeclared, json!({ "war": "The War", "attacker": "FRA", "defender": "ENG" })).unwrap();
    assert_eq!(heard.field("attacker"), Some(&json!("FRA")));
    // An optional field may be left out; one the signal requires may not.
    assert!(dispatch::Heard::new(Kind::ProvinceOwnerChanged, json!({ "province": 1 })).is_ok());
    let missing = dispatch::Heard::new(Kind::WarDeclared, json!({ "war": "The War" })).unwrap_err();
    assert!(missing.contains("attacker, defender"), "{missing}");
    let wrong = dispatch::Heard::new(Kind::Day, json!({ "date": "1444.11.11" })).unwrap_err();
    assert!(wrong.contains("a date"), "{wrong}");
    let unknown = dispatch::Heard::new(Kind::ArmyDefeated, json!({ "army": 1, "fleet": 2 })).unwrap_err();
    assert!(unknown.contains("fleet is no field"), "{unknown}");
    assert!(dispatch::Heard::new(Kind::Day, json!([1])).is_err());
}

/// A mod's extension with windows, on a host that has the texts given.
fn load_texts(name: &str, main: &str, texts: &[(&'static str, &'static str)]) -> Result<(Arc<Extension>, Arc<TestHost>), String> {
    let (dir, manifest) = write_mod(name, main, &[]);
    let host = Arc::new(TestHost { texts: texts.to_vec(), ..TestHost::default() });
    let m = Mod { id: &manifest.id, name: "T", harmony: dir.join("eu4-harmony"), permissions: &manifest.permissions, data: None };
    open(0, &m, host.clone()).map(|e| (e, host))
}

#[test]
fn an_extension_sets_its_windows_and_a_popup_s_buttons_run_their_actions() {
    let main = r#"
        return {
          windows = {
            reforms = { size = { 300, 200 }, title = "TITLE", items = {
              { type = "text", name = "status", size = { 200, 20 } },
            }},
          },
          on_frame = function(game)
            game.window.open("reforms")
            game.window.reforms.status.text = "Ready"
            local popup = game.popup { title = "TITLE", text = "ASK", values = { N = 2 }, buttons = {
              { text = "NO", action = function(game, popup) log("looked " .. popup.number); return { close = false } end },
              { text = "YES", action = function(game, popup) log("agreed") end },
            }}
            log("shown " .. popup.number)
          end,
          on_day = function(game)
            game.window.reforms.status.frame = 2
          end,
        }
    "#;
    let texts = [("TITLE", "Reforms"), ("ASK", "Take $N$?"), ("YES", "Yes"), ("NO", "No")];
    let (e, host) = load_texts("windows", main, &texts).unwrap();
    assert_eq!(e.windows().len(), 1);
    e.handle("on_frame", &[]);
    assert_eq!(
        *host.windows.lock().unwrap(),
        [WindowChange::Open("reforms".into()), WindowChange::Set { window: "reforms".into(), widget: "status".into(), value: Property::Text("Ready".into()) },]
    );
    assert_eq!(
        host.popups.lock().unwrap()[0],
        (1, Popup { header: None, title: "Reforms".into(), text: "Take 2?".into(), buttons: vec!["No".into(), "Yes".into()], shields: [None, None] })
    );
    assert_eq!(e.waiting(), 0, "a pop-up waits for nothing");
    let logged = |line: &str| host.log.lock().unwrap().iter().any(|l| l == line);
    assert!(logged("shown 1"));
    // The left button's action keeps it open; the right one's closes it.
    e.press_popup(1, 1);
    assert!(logged("looked 1") && host.closed.lock().unwrap().is_empty(), "{:?}", host.log.lock().unwrap());
    e.press_popup(1, 2);
    assert!(logged("agreed") && *host.closed.lock().unwrap() == [1]);
    // Pressed again, it has no action left, and closes, as a button with
    // none does.
    e.press_popup(1, 2);
    assert_eq!(*host.closed.lock().unwrap(), [1, 1]);
    // A property the game widget does not have is the handler's error.
    e.handle("on_day", &[]);
    let errors = errors(&e);
    assert!(errors.len() == 1 && errors[0].starts_with("on_day: runtime error: game.window.reforms.status.frame: a text has visible, text"), "{errors:?}");
    // A layout that is wrong, or a text the mod lacks, keeps it from loading.
    let wrong = load_texts("windows-wrong", "return { windows = { w = { size = { 100, 100 }, title = \"NONE\" } } }", &texts).err().unwrap();
    assert!(wrong.contains("main.lua's windows.w: title: the mod has no text \"NONE\""), "{wrong}");
}

#[test]
fn reload_handoff_skips_save_data_when_old_was_stopped() {
    let main = r#"
        return {
          save_data = function()
            log("save_data should not run")
            return { n = 1 }
          end,
        }
    "#;
    let (old, host) = load_with("handoff-stopped", main, &[]).unwrap();
    let (new, _) = load_with("handoff-new", "return {}", &[]).unwrap();
    old.stop("timed out");
    let outcome = reload_handoff(&old, &new, host.as_ref(), true);
    assert!(outcome.saved.is_none());
    assert!(outcome.lost.as_deref().is_some_and(|l| l.contains("timed out")), "{:?}", outcome.lost);
    assert!(!host.log.lock().unwrap().iter().any(|l| l.contains("save_data should not run")));
}

#[test]
fn coroutine_resume_error_unregisters_watcher_before_gc() {
    let main = r#"
        return {
          on_day = function()
            for i = 1, 8 do
              local co = coroutine.create(function()
                -- Return enough values to stress stack/return path and also test normal error return.
                if i % 2 == 0 then error("boom") end
                return 1, 2, 3
              end)
              pcall(coroutine.resume, co)
            end
            collectgarbage("collect")
            collectgarbage("collect")
          end,
        }
    "#;
    let (e, host) = load_with("co-watch-gc", main, &[]).unwrap();
    e.handle("on_day", &[]);
    assert!(errors(&e).is_empty(), "{:?}", host.log.lock().unwrap());
    // Watch stack has no dangling coroutine entries left for this thread.
    assert!(!watch::end());
}

#[test]
fn handlers_lookup_and_task_drop_ignore_metamethods() {
    let main = r#"
        local mt = {
          __index = function()
            while true do end
          end,
        }
        return setmetatable({
          on_day = function(game)
            local h = spawn(function()
              http.fetch("https://api.example.com/never")
            end)
            -- Task metatable is locked against tampering.
            local ok = pcall(setmetatable, h, { __index = function() while true do end end, __newindex = function() while true do end end })
            assert(not ok, "task metatable should be protected")
            assert(type(getmetatable(h)) == "string")
          end,
        }, mt)
    "#;
    let e = load_one("meta-handlers", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    assert!(!e.has_handler("on_frame"));
    assert!(e.has_handler("on_day"));
    assert!(e.save_data().is_none());
    e.handle("on_frame", &[]);
    e.handle("on_day", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(e.waiting(), 1);
    e.session_over();
    assert_eq!(e.waiting(), 0);
}

#[test]
fn nested_spawn_and_self_resume_cannot_clear_active_watch_hook() {
    let e = load_one(
        "watch-bypass",
        r#"
        return {
          on_spawn_resume = function()
            local outer = coroutine.running()
            local t0 = os.clock()
            while os.clock() - t0 < 0.6 do end
            spawn(function()
              local t1 = os.clock()
              while os.clock() - t1 < 0.6 do end
              coroutine.resume(outer)
            end)
            while true do end
          end,
          on_self_resume = function()
            local me = coroutine.running()
            while true do
              coroutine.resume(me)
            end
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    for handler in ["on_spawn_resume", "on_self_resume"] {
        assert!(returns_in_time(&e, handler), "{handler}");
        assert!(errors(&e).iter().any(|k| k.starts_with(handler) && k.contains(watch::STOPPED)), "{handler}: {:?}", errors(&e));
    }
}

#[test]
fn save_data_stops_extension_after_repeated_timeouts() {
    let e = load_one("save-data-timeout", "return { save_data = function() while true do end end }", &[]).unwrap();
    for i in 0..TIMEOUTS {
        let res = e.save_data();
        assert!(res.as_ref().is_some_and(|r| r.is_err()), "attempt {i}: {res:?}");
    }
    assert!(e.state().stopped.is_some());
    assert!(e.save_data().is_none());
}

#[test]
fn task_handle_field_writes_cannot_desynchronize_private_task_state() {
    let main = r#"
        return {
          on_day = function()
            local h = spawn(function()
              local res = http.fetch("https://api.example.com/value")
              return res.body
            end)
            -- Direct writes fail on read-only handles, and even rawset of internal-looking
            -- names on the public handle must not affect scheduler state.
            assert(not pcall(function() h.ended = true end))
            rawset(h, "ended", true)
            rawset(h, "results", { "forged" })
            rawset(h, "error", "forged-error")
            assert(not h:done(), "rawset h.ended must not mark task done")
            local got = h:await()
            assert(h:done())
            GOT = got
          end,
        }
    "#;
    let (e, host) = load_with("task-private-state", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_day", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    // Polling before the fetch completes must not wake the awaiter despite rawset(h, "ended", true).
    e.poll();
    assert_eq!(e.waiting(), 2);
    // Complete the fetch and verify the real result flows through untouched.
    let answer = fetch::Response { status: 200, headers: Vec::new(), body: "real-body".into() };
    *host.requests.lock().unwrap()[0].1.lock().unwrap() = Some(Ok(answer));
    e.poll();
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(e.waiting(), 0);
    assert_eq!(text(e.lua.globals().get("GOT").unwrap()), "real-body");
}

#[test]
fn await_all_and_await_any_snapshot_task_list_and_survive_tampering_gc_and_session_drop() {
    let main = r#"
        return {
          on_day = function()
            local h1 = spawn(function()
              return http.fetch("https://api.example.com/1").body
            end)
            local h2 = spawn(function()
              return http.fetch("https://api.example.com/2").body
            end)
            -- Rawset on the public tables and run GC before awaiting.
            rawset(h1, "ended", true)
            rawset(h2, "ended", true)
            collectgarbage("collect")
            local list = { h1, h2 }
            local waiter = spawn(function()
              local all = await_all(list)
              ALL_GOT = all[1] .. "," .. all[2]
            end)
            local any_waiter = spawn(function()
              local idx, val = await_any(list)
              ANY_GOT = idx .. ":" .. val
            end)
            -- Mutating the caller's list after await_all/await_any suspended must not break them.
            list[1] = "corrupted"
            list[2] = {}
            WAITERS = { waiter, any_waiter }
          end,
          on_drop = function()
            local h = spawn(function()
              return http.fetch("https://api.example.com/drop").body
            end)
            rawset(h, "ended", true)
            DROPPED = h
          end,
          on_check_drop = function()
            local ok, err = pcall(function() return DROPPED:await() end)
            DROP_STATUS = tostring(ok) .. ":" .. tostring(err.code)
          end,
        }
    "#;
    let (e, host) = load_with("task-list-snapshot", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_day", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    e.poll();
    assert_eq!(e.waiting(), 4);

    // Complete request 2 first, then request 1.
    let ans2 = fetch::Response { status: 200, headers: Vec::new(), body: "two".into() };
    *host.requests.lock().unwrap()[1].1.lock().unwrap() = Some(Ok(ans2));
    e.poll();
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(text(e.lua.globals().get("ANY_GOT").unwrap()), "2:two");

    let ans1 = fetch::Response { status: 200, headers: Vec::new(), body: "one".into() };
    *host.requests.lock().unwrap()[0].1.lock().unwrap() = Some(Ok(ans1));
    e.poll();
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(e.waiting(), 0);
    assert_eq!(text(e.lua.globals().get("ALL_GOT").unwrap()), "one,two");

    // Verify session_over cancels a handle even when the script wrote rawset(h, "ended", true).
    e.handle("on_drop", &[]);
    assert_eq!(e.waiting(), 1);
    e.session_over();
    assert_eq!(e.waiting(), 0);
    e.handle("on_check_drop", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(text(e.lua.globals().get("DROP_STATUS").unwrap()), "false:cancelled");
}

#[test]
fn adversarial_task_lists_with_custom_metamethods_and_spoofed_handles_are_rejected() {
    let main = r#"
        return {
          on_day = function()
            local real = spawn(function()
              return http.fetch("https://api.example.com/ok").body
            end)
            -- Spoofed handle carrying a fake Task-like table and metatable.
            local spoof = setmetatable({ ended = true, results = { "forged" } }, { __name = "eu4.Task" })
            assert(not pcall(real.await, spoof))
            assert(not pcall(real.done, spoof))
            assert(not pcall(real.cancel, spoof))
            assert(not pcall(await_all, { spoof }))
            assert(not pcall(await_any, { spoof }))
            assert(not pcall(await_all, 123))
            assert(not pcall(await_any, "bad"))

            -- Table whose __len disagrees with its array slot must not trigger internal @prelude errors.
            local zero_len = setmetatable({ "not-a-task" }, { __len = function() return 0 end })
            local empty_res = await_all(zero_len)
            assert(#empty_res == 0)
            local ok_any, err_any = pcall(await_any, zero_len)
            assert(not ok_any and tostring(err_any):find("at least one task", 1, true))

            -- Table whose __len claims more slots than valid tasks is cleanly rejected.
            local hole_len = setmetatable({ real }, { __len = function() return 2 end })
            local ok_hole, err_hole = pcall(await_all, hole_len)
            assert(not ok_hole and tostring(err_hole):find("not a nil", 1, true))

            -- Stateful __index that returns a real task on first read and garbage later:
            -- task_list snapshots the element once, so awaiting succeeds cleanly.
            local reads = 0
            local shifting = setmetatable({}, {
              __len = function() return 1 end,
              __index = function()
                reads = reads + 1
                if reads == 1 then return real end
                return "corrupted"
              end,
            })
            local vals = await_all(shifting)
            assert(reads == 1, "task_list should read each index exactly once")
            ADV_OK = vals[1]
          end,
        }
    "#;
    let (e, host) = load_with("adv-task-lists", main, &[("eu4-harmony/manifest.toml", NETWORK)]).unwrap();
    e.handle("on_day", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    let ans = fetch::Response { status: 200, headers: Vec::new(), body: "clean".into() };
    *host.requests.lock().unwrap()[0].1.lock().unwrap() = Some(Ok(ans));
    e.poll();
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(e.waiting(), 0);
    assert_eq!(text(e.lua.globals().get("ADV_OK").unwrap()), "clean");
}

#[test]
fn adversarial_popup_handle_tampering_and_spec_mutation_cannot_redirect_close_or_actions() {
    let main = r#"
        return {
          on_day = function(game)
            local spec = {
              title = "TITLE",
              text = "ASK",
              buttons = {
                { text = "OK", action = function() log("original-action"); return { close = false } end },
              },
            }
            local p = game.popup(spec)
            -- Mutating the spec after game.popup returns must not alter registered actions.
            spec.buttons[1].action = function() log("mutated-action") end
            -- Tampering with p.number or calling p.close on a fake table must still close popup 1.
            p.number = 999
            assert(not pcall(setmetatable, p, {}))
            POPUP = p
          end,
          on_close = function()
            POPUP:close()
            POPUP.close({ number = 777 })
          end,
        }
    "#;
    let (e, host) = load_texts("adv-popup", main, &[("TITLE", "Title"), ("ASK", "Ask"), ("OK", "Ok")]).unwrap();
    e.handle("on_day", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    e.press_popup(1, 1);
    assert!(host.log.lock().unwrap().iter().any(|l| l == "original-action"));
    assert!(!host.log.lock().unwrap().iter().any(|l| l == "mutated-action"));
    e.handle("on_close", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(*host.closed.lock().unwrap(), vec![1, 1]);
}

#[test]
fn adversarial_save_data_and_hostile_error_objects_fail_cleanly_without_panicking() {
    let main = r#"
        MODE = "cycle"
        return {
          save_data = function()
            if MODE == "cycle" then
              local t = {}
              t.self = t
              return t
            elseif MODE == "nan" then
              return { n = 0 / 0 }
            elseif MODE == "fn" then
              return { f = function() end }
            end
            return { ok = true }
          end,
          on_day = function()
            -- Raising a table whose __tostring throws must be caught cleanly.
            error(setmetatable({}, {
              __tostring = function() error("tostring exploded") end,
            }))
          end,
        }
    "#;
    let e = load_one("adv-save-err", main, &[]).unwrap();
    for mode in ["cycle", "nan", "fn"] {
        e.lua.globals().set("MODE", mode).unwrap();
        let res = e.save_data();
        assert!(res.as_ref().is_some_and(|r| r.is_err()), "mode {mode}: {res:?}");
    }
    // After bad save_data attempts, a valid save_data still succeeds.
    e.lua.globals().set("MODE", "ok").unwrap();
    assert_eq!(e.save_data(), Some(Ok(Some(serde_json::json!({ "ok": true })))));

    // Hostile __tostring error is recorded without panicking or stopping the extension.
    e.handle("on_day", &[]);
    assert!(e.stopped().is_none());
    assert!(!errors(&e).is_empty());
}

#[test]
fn adversarial_bytecode_load_and_coroutine_error_churn_keep_sandbox_and_watcher_clean() {
    let main = r#"
        return {
          on_day = function()
            -- Attempting to override load's text-only mode with "b" or "bt" must still reject bytecode.
            local f1, e1 = load("\27Lua\84\0", "x", "b")
            local f2, e2 = load("\27Lua\84\0", "x", "bt")
            assert(f1 == nil and type(e1) == "string")
            assert(f2 == nil and type(e2) == "string")

            -- Rapidly creating failing wrapped coroutines and GC'ing them must not leak watch entries.
            for i = 1, 16 do
              local w = coroutine.wrap(function()
                coroutine.yield(i)
                error("coro-fail-" .. i)
              end)
              assert(w() == i)
              assert(not pcall(w))
            end
            collectgarbage("collect")
            SANDBOX_OK = true
          end,
        }
    "#;
    let e = load_one("adv-sandbox-coro", main, &[]).unwrap();
    e.handle("on_day", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));
    assert_eq!(e.lua.globals().get::<LuaValue>("SANDBOX_OK").unwrap(), LuaValue::Boolean(true));
    assert_eq!(e.waiting(), 0);
    assert!(!watch::end());
}

#[test]
fn xpcall_and_coroutine_close_respect_timeout_watch() {
    let e = load_one(
        "watch-xpcall-close",
        r#"
        local dead_timed_out
        return {
          on_xpcall_timeout = function()
            xpcall(
              function() while true do end end,
              function() while true do end end
            )
          end,
          on_xpcall_ok = function()
            local ok, v = xpcall(function(x) return x + 1 end, function(e) return "handled:" .. tostring(e) end, 41)
            assert(ok and v == 42)
            local ok2, v2 = xpcall(function() error("boom", 0) end, function(e) return "handled:" .. e end)
            assert(not ok2 and v2 == "handled:boom")
          end,
          on_close_loop = function()
            local co = coroutine.create(function()
              local x <close> = setmetatable({}, { __close = function() while true do end end })
              coroutine.yield()
            end)
            coroutine.resume(co)
            coroutine.close(co)
          end,
          on_wrap_close_loop = function()
            coroutine.wrap(function()
              local x <close> = setmetatable({}, { __close = function() while true do end end })
              error("boom")
            end)()
          end,
          on_kill_coro = function()
            dead_timed_out = coroutine.create(function()
              local x <close> = setmetatable({}, { __close = function() while true do end end })
              while true do end
            end)
            coroutine.resume(dead_timed_out)
          end,
          on_close_killed_coro = function()
            local ok, err = coroutine.close(dead_timed_out)
            assert(not ok and tostring(err):find("time limit", 1, true), tostring(err))
          end,
        }
        "#,
        &[],
    )
    .unwrap();

    e.handle("on_xpcall_ok", &[]);
    assert!(errors(&e).is_empty(), "{:?}", errors(&e));

    assert!(returns_in_time(&e, "on_xpcall_timeout"));
    assert!(errors(&e).iter().any(|k| k.starts_with("on_xpcall_timeout") && k.contains(watch::STOPPED)), "{:?}", errors(&e));

    let e2 = load_one(
        "watch-close-only",
        r#"
        return {
          on_close_loop = function()
            local co = coroutine.create(function()
              local x <close> = setmetatable({}, { __close = function() while true do end end })
              coroutine.yield()
            end)
            coroutine.resume(co)
            coroutine.close(co)
          end,
          on_wrap_close_loop = function()
            coroutine.wrap(function()
              local x <close> = setmetatable({}, { __close = function() while true do end end })
              error("boom")
            end)()
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    assert!(returns_in_time(&e2, "on_close_loop"));
    assert!(errors(&e2).iter().any(|k| k.starts_with("on_close_loop") && k.contains(watch::STOPPED)));
    assert!(returns_in_time(&e2, "on_wrap_close_loop"));
    assert!(errors(&e2).iter().any(|k| k.starts_with("on_wrap_close_loop") && k.contains(watch::STOPPED)));

    // Two-frame attack: coroutine dies from timeout on frame 1 (allowhook == 0),
    // frame 2 calls coroutine.close(co) and must be refused instead of hanging.
    let e3 = load_one(
        "watch-dead-coro-close",
        r#"
        local dead_co
        return {
          on_kill = function()
            dead_co = coroutine.create(function()
              local x <close> = setmetatable({}, { __close = function() while true do end end })
              while true do end
            end)
            coroutine.resume(dead_co)
          end,
          on_close_dead = function()
            local ok, err = coroutine.close(dead_co)
            assert(not ok and tostring(err):find("time limit", 1, true), tostring(err))
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    assert!(returns_in_time(&e3, "on_kill"));
    assert!(returns_in_time(&e3, "on_close_dead"));
    assert!(errors(&e3).iter().all(|k| !k.starts_with("on_close_dead")), "{:?}", errors(&e3));
}

#[test]
fn nested_spawn_timeout_counting_task_immutability_and_save_data_pcall() {
    // 1. Single timeout inside two nested spawns increments `timeouts` only once.
    let nested = load_one(
        "nested-spawn-count",
        r#"
        return {
          on_frame = function()
            spawn(function()
              spawn(function()
                while true do end
              end)
            end)
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    assert!(returns_in_time(&nested, "on_frame"));
    assert_eq!(nested.state().timeouts, 1);
    assert!(nested.state().stopped.is_none());

    // 2. A fast `spawn(function() end)` before an infinite loop cannot reset
    //    `timeouts` to evade stopping after `TIMEOUTS` consecutive timeouts.
    let evader = load_one(
        "spawn-reset-evade",
        r#"
        return {
          on_frame = function()
            spawn(function() end)
            while true do end
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    for _ in 0..TIMEOUTS {
        assert!(returns_in_time(&evader, "on_frame"));
    }
    assert!(evader.state().stopped.is_some());

    // 3. Task handles are read-only and ignore `rawset(h, "ended", false)` so
    //    `State::cancelling` cannot be leaked.
    let immutable = load_one(
        "task-immutable",
        r#"
        return {
          on_frame = function()
            local h = spawn(function() return 1 end)
            assert(h:done())
            local ok = pcall(function() h.ended = false end)
            assert(not ok, "task handle writes must fail")
            rawset(h, "ended", false)
            assert(h:done(), "rawset must not affect private task state")
            h:cancel()
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    immutable.handle("on_frame", &[]);
    assert!(errors(&immutable).is_empty(), "{:?}", errors(&immutable));
    assert!(immutable.state().cancelling.is_empty(), "cancelling set must stay empty");

    // 4. Tail-call `pcall` inside `save_data` cannot turn a timeout into `Ok(Some(Bool(false)))`.
    let save_pcall = load_one(
        "save-data-pcall-timeout",
        r#"
        return {
          save_data = function()
            return pcall(function() while true do end end)
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    let res = save_pcall.save_data();
    assert!(res.as_ref().is_some_and(|r| r.is_err()), "{res:?}");
}

#[test]
fn game_as_scopes_supported_country_capabilities_and_validates_tags() {
    let (ext, host) = load_with(
        "game-as",
        r#"
        return {
          on_frame = function(game)
            -- Existing calls stay backward compatible with nil as_country.
            game.monument.list()
            game.monument.all()
            -- Scoped calls pass normalized country tag across audited country groups.
            local fra = game.as("fra")
            -- Repeated calls reuse the cached proxy and group subtables, and stay read-only.
            assert(game.as("FRA") == fra, "game.as must cache proxy per normalized tag")
            assert(fra.monument == fra.monument, "group subtable must be cached")
            local ok_mut_root = pcall(function() fra.extra = 1 end)
            assert(not ok_mut_root, "game.as root proxy must be read-only")
            local ok_mut_group = pcall(function() fra.monument.list = nil end)
            assert(not ok_mut_group, "game.as group proxy must be read-only")
            fra.monument.list({ include_subjects = true })
            fra.institution.list()
            fra.army.list()
            -- World and player-UI-only capabilities are not exposed on the scoped proxy.
            assert(fra.monument.all == nil, "world capabilities must not be on game.as proxy")
            assert(fra.army.selected == nil, "player-UI army.selected must not be on game.as proxy")
            assert(fra.building.panel == nil, "player-UI building.panel must not be on game.as proxy")
            assert(fra.siege.bombard == nil, "player-fog siege.bombard must not be on game.as proxy")
            assert(fra.offer == nil, "player-only groups must not be on game.as proxy")
            assert(fra.question == nil, "player-only groups must not be on game.as proxy")
            assert(fra.session == nil, "world groups must not be on game.as proxy")
            -- Invalid tags raise immediately.
            local ok_bad = pcall(function() game.as("FRANCE") end)
            assert(not ok_bad, "invalid tag must raise")
            local ok_type = pcall(function() game.as(123) end)
            assert(not ok_type, "non-string tag must raise")
          end,
        }
        "#,
        &[],
    )
    .unwrap();
    ext.handle("on_frame", &[]);
    assert!(errors(&ext).is_empty(), "{:?}", errors(&ext));
    let called = host.called.lock().unwrap().clone();
    let fra = Some(eu4_harmony_remote::CountryTag(*b"FRA"));
    assert_eq!(
        called,
        vec![
            ("monument.list".to_string(), None),
            ("monument.all".to_string(), None),
            ("monument.list".to_string(), fra),
            ("institution.list".to_string(), fra),
            ("army.list".to_string(), fra),
        ]
    );
}
