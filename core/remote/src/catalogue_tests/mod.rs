//! End-to-end tests driving stateful capability catalogue groups through
//! [`crate::Engine`] backed by `eu4_harmony_core_capabilities::fake_game::fake::Fake`.

mod console;
mod diplomacy;
mod input;
mod menu;
mod peace;
mod screenshot;
mod time;

use eu4_harmony_core_capabilities::{catalogue::Place, fake_game::fake};
use eu4_harmony_remote::{response_json, Answer, CountryTag, Request};
use serde_json::Value;
use std::time::Duration;

/// What came back for a reply, in JSON; null when nothing came yet.
pub(super) fn answer(reply: &crate::Reply) -> Value {
    reply.wait(Duration::ZERO).map_or(Value::Null, |r| response_json(&r))
}

#[test]
fn a_fake_game_can_script_bound_groups_through_the_engine() {
    use eu4_harmony_remote::{
        countries::{CountryAnswer, CountryRequest},
        texts::{TextAnswer, TextRequest},
    };
    let engine = crate::Engine::new(fake::quiet);
    let mut game = fake::Fake {
        scripted: Some(Box::new(|request| match request {
            Request::Country(CountryRequest::Hostile { .. }) => Some(Ok(Answer::Country(CountryAnswer::Hostile(true)))),
            Request::Text(TextRequest::Language {}) => Some(Ok(Answer::Text(TextAnswer::Language("english".into())))),
            _ => None,
        })),
        ..Default::default()
    };
    let hostile = engine.submit(Request::Country(CountryRequest::Hostile { country: CountryTag(*b"TUR"), other: CountryTag(*b"BYZ") }));
    let language = engine.submit(Request::Text(TextRequest::Language {}));
    let unscripted = engine.submit(Request::Session(eu4_harmony_remote::session::SessionRequest::Get {}));
    engine.run(&mut game, &Place::Game, fake::PLENTY);
    assert_eq!(answer(&hostile), fake::ok(serde_json::json!(true)));
    assert_eq!(answer(&language), fake::ok(serde_json::json!("english")));
    assert_eq!(answer(&unscripted)["error"]["code"], "internal");
}
