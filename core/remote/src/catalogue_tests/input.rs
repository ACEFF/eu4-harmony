use super::answer;
use crate::Engine;
use eu4_harmony_core_capabilities::catalogue::Place;
use eu4_harmony_core_capabilities::fake_game::fake::{ok, quiet, Fake, PLENTY};
use eu4_harmony_core_render::input::Action;
use eu4_harmony_remote::{input::Button, request_from_json, time::TimeRequest, Request};
use serde_json::{json, Value};

fn request(json: Value) -> Request {
    request_from_json(&json.to_string()).unwrap()
}

#[test]
fn an_input_is_answered_once_taken_with_its_defaults_filled_in() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let click = engine.submit(request(json!({"capability": "input.click", "x": 10, "y": 20})));
    let keys = engine.submit(request(json!({"capability": "input.key", "keys": "Control+S"})));
    engine.run(&mut game, &Place::Outside(None), PLENTY);
    assert_eq!((answer(&click), answer(&keys)), (ok(Value::Null), ok(Value::Null)));
    let ctrl_s = eu4_harmony_remote::input::Keys::parse("ctrl+s").unwrap().0;
    assert_eq!(game.inputs, [Action::Click { at: (10, 20), button: Button::Left, count: 1, modifiers: vec![] }, Action::Keys { keys: ctrl_s, repeat: 1 }]);
    assert_eq!(game.calls[0], format!("input {:?} at scale 100", game.inputs[0]));
}

#[test]
fn a_request_after_an_input_waits_until_the_game_has_had_it() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let click = engine.submit(request(json!({"capability": "input.click", "x": 1, "y": 2})));
    let time = engine.submit(Request::Time(TimeRequest::Get {}));
    let typed = engine.submit(request(json!({"capability": "input.type", "text": "中"})));
    engine.run(&mut game, &Place::Game, PLENTY);
    // The time read waits for the click, and the text, sent after it, for the read.
    assert_eq!((answer(&click), answer(&time), answer(&typed)), (ok(Value::Null), Value::Null, Value::Null));
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&time), Value::Null);
    game.inputs_handled = 1;
    engine.run(&mut game, &Place::Game, PLENTY);
    assert_eq!(answer(&time)["ok"], json!(true));
    assert_eq!(answer(&typed), ok(Value::Null));
    // Inputs one after another do not wait for each other.
    let first = engine.submit(request(json!({"capability": "input.key", "keys": "f1"})));
    let second = engine.submit(request(json!({"capability": "input.key", "keys": "f2"})));
    let cursor = engine.submit(request(json!({"capability": "input.get"})));
    engine.run(&mut game, &Place::Outside(None), PLENTY);
    assert_eq!((answer(&first), answer(&second), answer(&cursor)), (ok(Value::Null), ok(Value::Null), Value::Null));
    game.inputs_handled = 4;
    engine.run(&mut game, &Place::Outside(None), PLENTY);
    assert_eq!(answer(&cursor), ok(json!({"x": 10, "y": 20, "buttons": [], "keys": []})));
}

#[test]
fn a_key_held_is_one_key_and_a_key_is_one_the_table_names() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let held = engine.submit(request(json!({"capability": "input.key_down", "key": "ctrl+s"})));
    engine.run(&mut game, &Place::Outside(None), PLENTY);
    assert_eq!(answer(&held)["error"], json!({"code": "invalid_argument", "message": "one key, not ctrl+s"}));
    assert!(game.inputs.is_empty());
    let unknown = request_from_json(&json!({"capability": "input.key", "keys": "ctrl+banana"}).to_string()).unwrap_err();
    assert!(unknown.message.contains("\"banana\" is no key"), "{}", unknown.message);
}
