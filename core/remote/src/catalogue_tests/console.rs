use super::answer;
use crate::Engine;
use eu4_harmony_core_capabilities::catalogue::Place;
use eu4_harmony_core_capabilities::fake_game::fake::{quiet, Fake};
use eu4_harmony_remote::{console::ConsoleRequest, Request};
use std::time::Duration;

#[test]
fn a_command_is_answered_at_the_next_safe_point() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(Request::Console(ConsoleRequest::Run { command: "observe".into() }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert!(answer(&reply).is_null(), "answered at the safe point it ran at");
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert!(!answer(&reply).is_null());
}
