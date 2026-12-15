//! The time capabilities driven through the engine, a fake clock behind them.
use super::answer;
use crate::{Engine, Reply};
use eu4_harmony_core_capabilities::catalogue::{process, signals::KEPT, Place};
use eu4_harmony_core_capabilities::fake_game::fake::{ok, quiet, Fake, PLENTY};
use eu4_harmony_core_capabilities::game::{time::Pause, Status};
use eu4_harmony_remote::{
    response_json,
    signals::Signal,
    time::{TimeRequest, MOST_DAYS},
    ArmyId, Code, Date, Error, Request,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const DAY: i32 = 24;
const DAY_SIGNAL_WAIT: Duration = Duration::from_secs(2);

/// 1444.11.11, where the fake clock starts.
const START: i32 = 0x035D_7710;

fn time(request: TimeRequest) -> Request {
    Request::Time(request)
}

fn advance(days: u32, speed: Option<u32>) -> Request {
    time(TimeRequest::Advance { days, speed })
}

fn day_signal(date: i32) -> Signal {
    Signal::Day { date: Date(date) }
}

/// The date `days` days after the start, as JSON writes it.
fn date(days: i32) -> String {
    Date(START + days * DAY).to_string()
}

/// A day passes in the game and is heard, and the engine runs at the frame.
fn next_day(engine: &Engine, game: &mut Fake) {
    game.clock.time.date += DAY;
    engine.record([day_signal(game.clock.time.date)]);
    engine.run(game, &Place::Game, PLENTY);
}

/// Where in the calls the game was asked `call`.
fn position(game: &Fake, call: &str) -> usize {
    game.calls.iter().position(|c| c == call).unwrap_or_else(|| panic!("{call} not in {:#?}", game.calls))
}

#[test]
fn the_clock_is_read_and_set_as_the_player_would() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let read = |engine: &Engine, game: &mut Fake| {
        let reply = engine.submit(time(TimeRequest::Get {}));
        engine.run(game, &Place::Game, PLENTY);
        answer(&reply)
    };
    assert_eq!(read(&engine, &mut game), ok(json!({"date": "1444.11.11", "paused": true, "speed": 2})));
    let replies: Vec<Reply> =
        [TimeRequest::Resume {}, TimeRequest::SetSpeed { speed: 5 }, TimeRequest::SetSpeed { speed: 6 }].into_iter().map(|r| engine.submit(time(r))).collect();
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&replies[0]), ok(Value::Null));
    assert_eq!(answer(&replies[1]), ok(Value::Null));
    assert_eq!(answer(&replies[2])["error"]["code"], "invalid_argument");
    assert_eq!(read(&engine, &mut game), ok(json!({"date": "1444.11.11", "paused": false, "speed": 5})));
    let pause = engine.submit(time(TimeRequest::Pause {}));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&pause), ok(Value::Null));
    assert_eq!(read(&engine, &mut game)["result"]["paused"], true);
}

#[test]
fn an_advance_runs_to_its_date_and_answers_with_the_signals_on_the_way() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    engine.record([Signal::ArmyOrdered { army: ArmyId(7) }]);
    let reply = engine.submit(advance(3, Some(4)));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert!(answer(&reply).is_null());
    // The speed is set and the stop held before time runs.
    assert!(position(&game, "speed 4") < position(&game, &format!("stop at {}", START + 3 * DAY)));
    assert!(position(&game, &format!("stop at {}", START + 3 * DAY)) < position(&game, "resume"));
    assert_eq!(*game.clock.stops.lock().unwrap(), [START + 3 * DAY]);
    assert_eq!((game.clock.time.paused(), game.clock.time.speed), (false, 4));

    next_day(&engine, &mut game);
    next_day(&engine, &mut game);
    assert!(answer(&reply).is_null());
    // On the third day the layer's stop pauses the game, and the day is heard.
    next_day(&engine, &mut game);
    assert_eq!(
        answer(&reply),
        ok(json!({
            "stopped": "date",
            "reason": "the date was reached",
            "date": date(3),
            "process": process(),
            "signals": [
                {"number": 2, "signal": "day", "date": date(1)},
                {"number": 3, "signal": "day", "date": date(2)},
                {"number": 4, "signal": "day", "date": date(3)},
            ],
            "last": 4,
            "missed": false,
        }))
    );
    assert!(game.clock.time.paused());
    assert!(game.clock.stops.lock().unwrap().is_empty(), "the stop is let go once answered");
}

#[test]
fn an_advance_waits_for_its_last_day_s_signal_a_while() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let heard = engine.submit(advance(1, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    // The date comes before visibility reflects it, and its signal after.
    game.clock.time.date += DAY;
    engine.run(&mut game, &Place::Game, PLENTY);
    assert!(answer(&heard).is_null());
    engine.record([day_signal(game.clock.time.date)]);
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&heard)["result"]["stopped"], "date");
    assert_eq!(answer(&heard), Value::Null, "answered once");

    // Without its signal, it answers after a while all the same.
    let unheard = engine.submit(advance(1, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    game.clock.time.date += DAY;
    engine.run(&mut game, &Place::Game, PLENTY);
    assert!(answer(&unheard).is_null());
    engine.run_at(&mut game, &Place::Game, PLENTY, Instant::now() + DAY_SIGNAL_WAIT);
    let got = answer(&unheard);
    assert_eq!((&got["result"]["stopped"], &got["result"]["date"], &got["result"]["signals"]), (&json!("date"), &json!(date(2)), &json!([])));
}

#[test]
fn an_advance_stops_early_and_says_why() {
    type Change = fn(&mut Fake);
    // How the game is left: paused by the player's pause, but after another
    // game was loaded, which the advance leaves alone.
    let cases: [(Change, &str, &str, Pause); 5] = [
        (|g| g.clock.time.pause = Pause::Player, "paused", "by the player", Pause::Player),
        (|g| g.clock.time.pause = Pause::Window, "paused", "a window paused the game", Pause::Player),
        (|g| g.clock.questions = 1, "question", "a question waits", Pause::Player),
        // The game pauses on events: the event's window holds it paused.
        (
            |g| {
                g.clock.questions = 1;
                g.clock.time.pause = Pause::Window;
            },
            "question",
            "a question waits",
            Pause::Player,
        ),
        (|g| g.clock.time.session = 3, "session", "another game", Pause::Running),
    ];
    for (change, stopped, says, left) in cases {
        let engine = Engine::new(quiet);
        let mut game = Fake::default();
        let reply = engine.submit(advance(30, None));
        engine.run(&mut game, &Place::Game, PLENTY);
        next_day(&engine, &mut game);
        change(&mut game);
        engine.run(&mut game, &Place::Game, PLENTY);
        let got = answer(&reply);
        assert_eq!(got["result"]["stopped"], stopped, "{got}");
        assert!(got["result"]["reason"].as_str().unwrap().contains(says), "{got}");
        assert_eq!((&got["result"]["date"], &got["result"]["signals"][0]["date"]), (&json!(date(1)), &json!(date(1))), "{got}");
        assert_eq!(game.clock.time.pause, left, "{stopped}: how the game is left");
        assert!(game.clock.stops.lock().unwrap().is_empty(), "{stopped}: the stop is let go");
    }
}

#[test]
fn an_advance_leaves_the_players_pause_whatever_else_holds_the_game() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    // The game pauses on events, and a question's event window holds it paused
    // already: the advance answers at once, with the player's pause added,
    // so that answering the question does not let time run.
    game.clock.time.pause = Pause::Window;
    game.clock.questions = 1;
    let reply = engine.submit(advance(30, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&reply)["result"]["stopped"], "question");
    assert_eq!(game.clock.time.pause, Pause::Player);

    // A message set to pause the game opens on the date: the game stays
    // paused once it is closed.
    game.clock.questions = 0;
    let reply = engine.submit(advance(1, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(game.clock.time.pause, Pause::Running);
    game.clock.time.date += DAY;
    game.clock.time.pause = Pause::Window;
    engine.record([day_signal(game.clock.time.date)]);
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&reply)["result"]["stopped"], "date");
    assert_eq!(game.clock.time.pause, Pause::Player);
}

#[test]
fn an_advance_does_not_run_past_a_question_waiting_already() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    game.clock.time.pause = Pause::Running;
    game.clock.questions = 1;
    let reply = engine.submit(advance(30, Some(5)));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(
        answer(&reply),
        ok(
            json!({"stopped": "question", "reason": "a question waits for the player's answer", "date": "1444.11.11", "process": process(), "signals": [], "last": 0, "missed": false})
        )
    );
    assert!(game.clock.time.paused());
    assert!(!game.calls.iter().any(|c| c == "resume" || c.starts_with("speed") || c.starts_with("stop at")), "{:#?}", game.calls);
}

#[test]
fn time_does_not_run_once_the_game_is_over() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    // Past the end date, the player not playing on.
    let end = Date::from_ymd(1821, 1, 2).unwrap().0;
    game.clock.time.date = end + DAY;
    game.clock.time.over = Some(end);
    let replies: Vec<Reply> = [time(TimeRequest::Resume {}), advance(30, Some(5))].into_iter().map(|r| engine.submit(r)).collect();
    engine.run(&mut game, &Place::Game, PLENTY);
    for reply in &replies {
        let got = answer(reply);
        assert_eq!(got["error"]["code"], "rejected", "{got}");
        assert!(got["error"]["message"].as_str().unwrap().starts_with("the game is over: it is past its end date, 1821.1.2"), "{got}");
    }
    // The advance changed nothing: no speed, no stop, still paused.
    assert!(game.clock.time.paused());
    assert!(!game.calls.iter().any(|c| c.starts_with("speed") || c.starts_with("stop at")), "{:#?}", game.calls);
    assert!(game.clock.stops.lock().unwrap().is_empty());
}

#[test]
fn an_advance_answers_once_the_game_returned_to_the_main_menu_in_process() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(advance(30, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    next_day(&engine, &mut game);
    // The session is taken down, then the main menu is up, in this process:
    // no game frame comes until another game starts.
    engine.run(&mut game, &Place::Outside(None), PLENTY);
    assert!(answer(&reply).is_null());
    engine.run(&mut game, &Place::Outside(Some(Error::new(Code::NotInGame, "the main menu is open"))), PLENTY);
    let got = answer(&reply);
    assert_eq!(got["result"]["stopped"], "main_menu", "{got}");
    assert_eq!(got["result"]["reason"], "the game returned to the main menu", "{got}");
    assert_eq!(got["result"]["date"], date(1));
    assert_eq!(got["result"]["signals"][0]["date"], date(1));
    assert!(game.clock.stops.lock().unwrap().is_empty(), "the stop is let go");
}

#[test]
fn an_advance_given_up_is_called_off() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(advance(30, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(*game.clock.stops.lock().unwrap(), [START + 30 * DAY]);
    drop(reply);
    engine.run(&mut game, &Place::Game, PLENTY);
    // The layer stops time at the end of the day under way.
    assert_eq!(*game.clock.stops.lock().unwrap(), [i32::MIN]);
}

#[test]
fn an_advance_given_up_once_the_game_paused_lets_its_stop_go() {
    type Change = fn(&mut Fake);
    let cases: [Change; 4] = [
        |g| g.clock.time.pause = Pause::Player,
        |g| g.clock.time.pause = Pause::Window,
        |g| g.clock.questions = 1,
        // The date, reached before its day is heard.
        |g| g.clock.time.date = START + 30 * DAY,
    ];
    for (case, change) in cases.into_iter().enumerate() {
        let engine = Engine::new(quiet);
        let mut game = Fake::default();
        let reply = engine.submit(advance(30, None));
        engine.run(&mut game, &Place::Game, PLENTY);
        next_day(&engine, &mut game);
        // The game pauses, and within the frame, before the safe point where
        // the advance would answer, its client gives it up.
        change(&mut game);
        drop(reply);
        engine.run(&mut game, &Place::Game, PLENTY);
        assert!(game.clock.stops.lock().unwrap().is_empty(), "case {case}: the stop goes, not called off to pause the game later");
        assert_eq!(game.clock.time.pause, Pause::Player, "case {case}");
    }
}

#[test]
fn an_advance_lets_its_stop_go_however_it_fails() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    // The game does not resume: the advance fails, and the stop it held
    // goes, rather than being called off to pause the game later.
    game.clock.failing = Some(("resume", Status::Rejected));
    let reply = engine.submit(advance(30, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&reply)["error"]["code"], "rejected");
    assert!(position(&game, &format!("stop at {}", START + 30 * DAY)) < position(&game, "resume"));
    assert!(game.clock.stops.lock().unwrap().is_empty(), "the stop is let go");

    // The clock cannot be read while the advance runs: a frame that is not
    // ready comes and goes, any other failure answers, and the stop goes.
    game.clock.failing = None;
    let reply = engine.submit(advance(30, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    next_day(&engine, &mut game);
    game.clock.failing = Some(("time", Status::NotReady));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert!(answer(&reply).is_null());
    assert_eq!(*game.clock.stops.lock().unwrap(), [START + 30 * DAY]);
    game.clock.failing = Some(("time", Status::Internal));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&reply)["error"]["code"], "internal");
    assert!(game.clock.stops.lock().unwrap().is_empty(), "the stop is let go");
}

#[test]
fn an_advance_answers_before_the_process_ends() {
    static ENGINE: Engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = ENGINE.submit(advance(30, None));
    ENGINE.run(&mut game, &Place::Game, PLENTY);
    next_day(&ENGINE, &mut game);
    let signals = ENGINE.submit(Request::Signals(eu4_harmony_remote::signals::SignalsRequest::Read {
        since: Some(1),
        wait_ms: Some(60_000),
        process: None,
        kinds: None,
        countries: None,
    }));
    ENGINE.run(&mut game, &Place::Game, PLENTY);
    let client = std::thread::spawn(move || reply.wait(PLENTY).map(|r| response_json(&r)));
    let reader = std::thread::spawn(move || signals.wait(PLENTY).map(|r| response_json(&r)));
    let started = Instant::now();
    ENGINE.end(eu4_harmony_core_capabilities::catalogue::menu::ending(), PLENTY);
    // It returns once the clients are done with the answers, not when its
    // time is up.
    assert!(started.elapsed() < Duration::from_secs(5));
    let got = client.join().unwrap().unwrap();
    assert_eq!(got["result"]["stopped"], "main_menu");
    assert_eq!(got["result"]["date"], date(1));
    assert_eq!(got["result"]["signals"][0]["date"], date(1));
    // What has no answer of its own is told the game starts again.
    assert_eq!(reader.join().unwrap().unwrap()["error"]["code"], "not_ready");
}

#[test]
fn bad_days_and_speeds_are_refused_before_anything_is_asked() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let replies: Vec<Reply> =
        [advance(0, None), advance(MOST_DAYS + 1, None), advance(30, Some(0)), advance(30, Some(6))].into_iter().map(|r| engine.submit(r)).collect();
    engine.run(&mut game, &Place::Game, PLENTY);
    for reply in &replies {
        assert_eq!(answer(reply)["error"]["code"], "invalid_argument");
    }
    assert!(game.calls.is_empty(), "{:#?}", game.calls);
}

#[test]
fn a_wait_answers_the_date_once_the_game_reached_it_and_leaves_the_clock_alone() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(time(TimeRequest::Wait { days: 2 }));
    engine.run(&mut game, &Place::Game, PLENTY);
    // Paused, the date does not move, and the wait goes on.
    engine.run(&mut game, &Place::Game, PLENTY);
    assert!(answer(&reply).is_null());
    next_day(&engine, &mut game);
    assert!(answer(&reply).is_null());
    next_day(&engine, &mut game);
    assert_eq!(answer(&reply), ok(json!(date(2))));
    assert!(game.calls.iter().all(|c| !c.starts_with("resume") && !c.starts_with("pause") && !c.starts_with("stop at")), "{:#?}", game.calls);
}

#[test]
fn a_wait_whose_session_ended_first_is_answered_session_changed() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let other_game = engine.submit(time(TimeRequest::Wait { days: 5 }));
    engine.run(&mut game, &Place::Game, PLENTY);
    game.clock.time.session = 3;
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&other_game)["error"]["code"], "session_changed");
    let main_menu = engine.submit(time(TimeRequest::Wait { days: 5 }));
    engine.run(&mut game, &Place::Game, PLENTY);
    engine.run(&mut game, &Place::Outside(Some(Error::new(Code::NotInGame, "the main menu is open"))), PLENTY);
    assert_eq!(answer(&main_menu)["error"]["code"], "session_changed");
    let replies: Vec<Reply> = [0, MOST_DAYS + 1].into_iter().map(|days| engine.submit(time(TimeRequest::Wait { days }))).collect();
    engine.run(&mut game, &Place::Game, PLENTY);
    for reply in &replies {
        assert_eq!(answer(reply)["error"]["code"], "invalid_argument");
    }
}

#[test]
fn an_advance_past_more_signals_than_are_kept_says_some_were_missed() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(advance(1, None));
    engine.run(&mut game, &Place::Game, PLENTY);
    engine.record((0..KEPT as u64).map(|army| Signal::ArmyOrdered { army: ArmyId(army) }));
    next_day(&engine, &mut game);
    let got = answer(&reply);
    assert_eq!((&got["result"]["stopped"], &got["result"]["missed"], &got["result"]["last"]), (&json!("date"), &json!(true), &json!(KEPT + 1)));
    assert_eq!(got["result"]["signals"].as_array().unwrap().len(), KEPT);
}
