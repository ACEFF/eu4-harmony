use super::answer;
use crate::Engine;
use eu4_harmony_core_capabilities::catalogue::{menu, process, Place};
use eu4_harmony_core_capabilities::fake_game::fake::{ok, Fake, PLENTY};
use eu4_harmony_core_capabilities::game::{
    self,
    buffers::{game_tag, tur},
};
use eu4_harmony_remote::{
    menu::MenuRequest, session::SessionRequest, signals::SignalsRequest, texts::TextRequest, time::TimeRequest, Code, CountryTag, Error, Request,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn error(code: &str) -> impl Fn(&Value) -> bool + '_ {
    move |v: &Value| v["ok"] == false && v["error"]["code"] == code
}

fn remember(_: &str) {}

#[test]
fn a_load_or_start_answers_with_the_session_once_the_game_is_ready() {
    let engine = Engine::new(remember);
    let mut game = Fake::default();
    let menu = Place::Outside(Some(Error::new(Code::NotInGame, "the main menu is open")));
    let load = engine.submit(Request::Menu(MenuRequest::Load { save: "奥斯曼1444_11_11".into() }));
    // Asked for in the main menu; the main menu's frames go by while the
    // game takes it up, then a save loads, with no safe point at all.
    engine.run(&mut game, &menu, PLENTY);
    engine.run(&mut game, &Place::Outside(None), PLENTY);
    assert!(answer(&load).is_null());
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&load), ok(json!({"number": 2, "player": "TUR", "observing": false, "date": "1444.11.11"})));
    assert_eq!(game.calls, ["load 奥斯曼1444_11_11", "session"]);

    // A load that comes to another game than its save's says so.
    let castile = engine.submit(Request::Menu(MenuRequest::Load { save: "Castilla-5".into() }));
    engine.run(&mut game, &menu, PLENTY);
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(
        answer(&castile),
        json!({"ok": false, "error": {"code": "rejected", "message": "the game did not load the save: it began a game of 1444.11.11 as TUR, where the save is of 1470.3.13 as CAS; that game is going on"}})
    );

    // What the game refuses is answered at once, or as soon as it says so.
    let missing = engine.submit(Request::Menu(MenuRequest::Load { save: "missing".into() }));
    let start = engine.submit(Request::Menu(MenuRequest::Start { country: Some(CountryTag(*b"FRA")) }));
    engine.run(&mut game, &menu, PLENTY);
    assert!(error("not_found")(&answer(&missing)));
    assert!(answer(&start).is_null());
    *game.launch.lock().unwrap() = game::menu::Launch::Failed("the single player setup did not take the country".into());
    engine.run(&mut game, &menu, PLENTY);
    assert_eq!(answer(&start), json!({"ok": false, "error": {"code": "rejected", "message": "the single player setup did not take the country"}}));
}

#[test]
fn a_start_in_observe_mode_answers_with_no_country_in_view() {
    // The game puts a country in view at its start; the start takes it
    // out before it answers.
    let engine = Engine::new(remember);
    let observer = game::Tag(game_tag(b"O00", 900).0 | 7 << eu4_harmony_core_native::objects::campaign::tag::KIND);
    let in_view = Some(tur());
    let mut game = Fake { player: Some(game::player::Player::Observes { own: observer, in_view }), ..Fake::default() };
    let start = engine.submit(Request::Menu(MenuRequest::Start { country: None }));
    engine.run(&mut game, &Place::Outside(Some(Error::new(Code::NotInGame, "the main menu is open"))), PLENTY);
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&start), ok(json!({"number": 2, "player": null, "observing": true, "date": "1444.11.11"})));
    assert_eq!(game.calls, ["start observing", "session", "leave view", "session"]);
}

#[test]
fn loading_starting_and_returning_wait_while_it_is_not_known_where_the_game_is() {
    // A frame the game is not ready in, between a game's frames: neither the
    // main menu nor a game is known. Where the game is answers; loading and
    // returning, which do one thing in the main menu and another in a game,
    // wait for a frame that knows which.
    let engine = Engine::new(remember);
    let mut game = Fake::default();
    let state = engine.submit(Request::Menu(MenuRequest::State {}));
    let load = engine.submit(Request::Menu(MenuRequest::Load { save: "奥斯曼1444_11_11".into() }));
    let back = engine.submit(Request::Menu(MenuRequest::Return {}));
    engine.run(&mut game, &Place::Outside(None), PLENTY);
    assert_eq!(answer(&state)["ok"], true);
    assert!(answer(&load).is_null() && answer(&back).is_null());
    assert_eq!(game.calls, ["place"]);
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(game.calls, ["place", "load 奥斯曼1444_11_11", "return"]);
    assert_eq!(answer(&back), ok(json!({"process": process(), "place": "ending"})));
}

#[test]
fn a_load_or_start_whose_game_cannot_be_played_says_so_at_its_first_frame() {
    let engine = Engine::new(remember);
    let mut game = Fake::default();
    let load = engine.submit(Request::Menu(MenuRequest::Load { save: "奥斯曼1444_11_11".into() }));
    let start = engine.submit(Request::Menu(MenuRequest::Start { country: Some(CountryTag(*b"FRA")) }));
    engine.run(&mut game, &Place::Outside(Some(Error::new(Code::NotInGame, "the main menu is open"))), PLENTY);
    // Every frame of the game that came fails: without this answer, they
    // would wait until the process ends.
    let unplayable = Place::Unplayable(Error::new(Code::NotInGame, "no controllable player"));
    let session = engine.submit(Request::Session(SessionRequest::Get {}));
    engine.run(&mut game, &unplayable, PLENTY);
    for got in [answer(&load), answer(&start)] {
        assert_eq!(
            got,
            json!({"ok": false, "error": {"code": "rejected", "message": "the game began, but the player cannot play it (no controllable player): menu says game, and it goes on"}})
        );
    }
    assert_eq!(answer(&session), json!({"ok": false, "error": {"code": "not_in_game", "message": "no controllable player"}}));
    assert_eq!(game.calls, ["load 奥斯曼1444_11_11", "start FRA"]);
}

#[test]
fn a_load_is_compared_with_its_save_as_the_game_read_it() {
    let engine = Engine::new(remember);
    let mut game = Fake::default();
    let load = engine.submit(Request::Menu(MenuRequest::Load { save: "rewritten".into() }));
    engine.run(&mut game, &Place::Outside(Some(Error::new(Code::NotInGame, "the main menu is open"))), PLENTY);
    // The load wrote the save before the game read it, as an in-game load
    // writes the ironman exit save of the session it leaves.
    *game.rewritten.lock().unwrap() = Some(game::menu::Expected { player: *b"TUR", date: Some(0x035D_7710) });
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&load), ok(json!({"number": 2, "player": "TUR", "observing": false, "date": "1444.11.11"})));
}

#[test]
fn a_load_the_game_could_not_read_is_refused_though_a_game_comes() {
    let engine = Engine::new(remember);
    let mut game = Fake::default();
    let load = engine.submit(Request::Menu(MenuRequest::Load { save: "奥斯曼1444_11_11".into() }));
    engine.run(&mut game, &Place::Outside(Some(Error::new(Code::NotInGame, "the main menu is open"))), PLENTY);
    // The game's loader failed, and the game starts from what it read.
    *game.launch.lock().unwrap() = game::menu::Launch::Failed("the game could not read the save".into());
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&load), json!({"ok": false, "error": {"code": "rejected", "message": "the game could not read the save"}}));
    assert_eq!(game.calls, ["load 奥斯曼1444_11_11"]);
}

#[test]
fn returning_to_the_main_menu_is_answered_before_the_process_ends() {
    let engine = Engine::new(remember);
    let mut game = Fake::default();
    let waiting = engine.submit(Request::Signals(SignalsRequest::Read { since: Some(0), wait_ms: Some(10_000), process: None, kinds: None, countries: None }));
    engine.run(&mut game, &Place::Game, PLENTY);
    let back = engine.submit(Request::Menu(MenuRequest::Return {}));
    let after = engine.submit(Request::Time(TimeRequest::Get {}));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&back), ok(json!({"process": process(), "place": "ending"})));
    // Until the game starts eu4.exe again, the process answers as before.
    assert_eq!(answer(&after)["ok"], true);
    // At the restart, whoever asked for the return (the player too), what
    // waits or is queued is told the game starts again, at once, and so is
    // whatever comes later: no safe point comes any more.
    let queued = engine.submit(Request::Session(SessionRequest::Get {}));
    engine.end(menu::ending(), Duration::ZERO);
    let later = engine.submit(Request::Text(TextRequest::Language {}));
    for got in [answer(&waiting), answer(&queued), answer(&later)] {
        assert!(error("not_ready")(&got), "{got}");
        assert!(got["error"]["message"].as_str().unwrap().contains("returning to the main menu"), "{got}");
    }
    assert_eq!(game.calls, ["return", "time"]);
}

#[test]
fn an_in_process_return_is_answered_once_the_main_menu_is_up() {
    let engine = Engine::new(remember);
    let returned = Arc::new(Mutex::new(game::menu::Returned::Waiting));
    let mut game = Fake { returning: Some(returned.clone()), ..Fake::default() };
    let back = engine.submit(Request::Menu(MenuRequest::Return {}));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert!(back.wait(Duration::ZERO).is_none());
    // The main menu's safe points: the same process answers.
    *returned.lock().unwrap() = game::menu::Returned::Done;
    engine.run(&mut game, &Place::Outside(Some(Error::new(Code::NotInGame, "the main menu is open"))), PLENTY);
    assert_eq!(answer(&back), ok(json!({"process": process(), "place": "main_menu"})));
    // One whose ironman exit save failed leaves the session going on.
    *returned.lock().unwrap() = game::menu::Returned::Waiting;
    let again = engine.submit(Request::Menu(MenuRequest::Return {}));
    engine.run(&mut game, &Place::Game, PLENTY);
    *returned.lock().unwrap() = game::menu::Returned::Failed("the game could not write the ironman exit save".into());
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&again), json!({"ok": false, "error": {"code": "rejected", "message": "the game could not write the ironman exit save"}}));
    assert_eq!(game.calls, ["return", "return"]);
}

#[test]
fn a_return_needs_no_player() {
    // Where what needs a game is refused, the layer decides.
    let engine = Engine::new(remember);
    let mut game = Fake::default();
    let observing = Place::Outside(Some(Error::new(Code::NotInGame, "no player")));
    let session = engine.submit(Request::Session(SessionRequest::Get {}));
    let back = engine.submit(Request::Menu(MenuRequest::Return {}));
    engine.run(&mut game, &observing, PLENTY);
    assert!(error("not_in_game")(&answer(&session)));
    assert_eq!(answer(&back), ok(json!({"process": process(), "place": "ending"})));
    assert_eq!(game.calls, ["return"]);
}
