use super::answer;
use crate::Engine;
use eu4_harmony_core_capabilities::catalogue::{menu, Place};
use eu4_harmony_core_capabilities::fake_game::fake::{quiet, Fake};
use eu4_harmony_core_capabilities::game::diplomacy::Answer;
use eu4_harmony_remote::{
    diplomacy::{CallAllies, DiplomacyRequest},
    CountryTag, ProvinceId, Request,
};
use serde_json::{json, Value};
use std::time::Duration;

fn byz() -> CountryTag {
    CountryTag(*b"BYZ")
}

#[test]
fn the_war_goals_offered_are_listed_the_declaration_without_one_as_none() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(Request::Diplomacy(DiplomacyRequest::WarGoals { country: byz() }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(
        answer(&reply),
        json!({"ok": true, "result": [
            {"casus_belli": "cb_claim", "war_goal": "take_claim", "province": 151, "target": null, "name": "Conquer Constantinople"},
            {"casus_belli": "none", "war_goal": "nowargoal", "province": null, "target": null, "name": "No War Goal"},
        ]})
    );
}

#[test]
fn a_declaration_is_answered_once_the_war_began() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    game.answers.push_back(Ok(Answer::Pending));
    game.answers.push_back(Ok(Answer::Declared("Ottoman-Byzantine War".into())));
    let declare = DiplomacyRequest::DeclareWar {
        country: byz(),
        casus_belli: "cb_claim".into(),
        war_goal: None,
        province: Some(ProvinceId(151)),
        target: Some(CountryTag(*b"WAL")),
        call_allies: None,
    };
    let reply = engine.submit(Request::Diplomacy(declare));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&reply), Value::Null);
    // Not while there is no game frame.
    engine.run(&mut game, &Place::Outside(None), Duration::from_secs(10));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&reply), Value::Null);
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(
        answer(&reply),
        json!({"ok": true, "result": {"answer": "declared", "war": "Ottoman-Byzantine War", "called": ["WAL"], "passed_over": [{"country": "TUR", "reasons": ["They would not accept."]}]}})
    );
    assert_eq!(game.calls[..1], ["declare war BYZ \"cb_claim\" None Some(151) Some(\"WAL\") calling All"]);
    assert_eq!(game.calls[1..], ["answer 1", "answer 1"]);

    // Without a casus belli, calling no ally: pending, none called.
    let declare = |engine: &Engine, call_allies: &str| {
        let declare = DiplomacyRequest::DeclareWar {
            country: byz(),
            casus_belli: "none".into(),
            war_goal: None,
            province: None,
            target: None,
            call_allies: Some(CallAllies::parse(call_allies).unwrap()),
        };
        engine.submit(Request::Diplomacy(declare))
    };
    let reply = declare(&engine, "none");
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert!(game.calls.iter().any(|c| c == "declare war BYZ \"none\" None None None calling None"), "{:?}", game.calls);
    engine.end(menu::ending(), Duration::ZERO);
    assert_eq!(answer(&reply), json!({"ok": true, "result": {"answer": "pending", "called": [], "passed_over": []}}));

    // Allies by tag, in either case and with spaces, and a tag of no
    // country. In a process of its own, since the engine above has
    // ended. (A word that is no tag is no request: `bad_request`.)
    let engine = Engine::new(quiet);
    let replies = [declare(&engine, "wal, TUR"), declare(&engine, "WAL,QQQ")];
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    engine.end(menu::ending(), Duration::ZERO);
    assert!(game.calls.iter().any(|c| c.ends_with("calling Only([WAL, TUR])")), "{:?}", game.calls);
    assert_eq!(answer(&replies[0])["result"]["called"], json!(["WAL"]));
    assert_eq!(answer(&replies[1])["error"]["code"], "not_found");
}

#[test]
fn a_call_to_arms_is_answered_with_the_ally_s_answer() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    game.answers.push_back(Ok(Answer::Accepted));
    let reply = engine.submit(Request::Diplomacy(DiplomacyRequest::CallToArms { country: CountryTag(*b"WAL") }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&reply), json!({"ok": true, "result": {"answer": "accepted"}}));
    assert_eq!(game.calls, ["call to arms WAL", "answer 4"]);
}

#[test]
fn a_refusal_comes_at_once_with_the_game_s_reasons() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(Request::Diplomacy(DiplomacyRequest::DeclareWar {
        country: CountryTag(*b"WAL"),
        casus_belli: "none".into(),
        war_goal: None,
        province: None,
        target: None,
        call_allies: None,
    }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&reply), json!({"ok": false, "error": {"code": "rejected", "message": "They are our subject.\nWe have a truce with them."}}));
    let reply = engine.submit(Request::Diplomacy(DiplomacyRequest::ProposeAlliance { country: CountryTag(*b"QQQ") }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&reply)["error"]["code"], "not_found");
}

#[test]
fn a_proposal_is_answered_with_the_other_country_s_answer() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    game.answers.push_back(Ok(Answer::Accepted));
    game.answers.push_back(Ok(Answer::Declined));
    game.answers.push_back(Err(eu4_harmony_core_capabilities::game::Fail {
        status: eu4_harmony_core_capabilities::game::Status::NotInGame,
        message: "the game the diplomatic action was sent in has ended".into(),
    }));
    let alliance = engine.submit(Request::Diplomacy(DiplomacyRequest::ProposeAlliance { country: byz() }));
    let peace = engine.submit(Request::Diplomacy(DiplomacyRequest::OfferPeace { country: byz() }));
    let again = engine.submit(Request::Diplomacy(DiplomacyRequest::OfferPeace { country: byz() }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&alliance), json!({"ok": true, "result": {"answer": "accepted"}}));
    assert_eq!(answer(&peace), json!({"ok": true, "result": {"answer": "declined"}}));
    assert_eq!(answer(&again)["error"]["code"], "not_in_game");
}

#[test]
fn the_panel_s_options_name_each_action_by_its_capability_with_its_acceptance() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(Request::Diplomacy(DiplomacyRequest::Options { country: byz() }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(
        answer(&reply),
        json!({"ok": true, "result": {"country": "BYZ", "actions": [
            {"action": "propose_alliance", "key": "allianceaction", "name": "Offer Alliance", "can": true, "reasons": [], "cost": [],
             "description": ["If a country accepts our Alliance offer it may come to our assistance during wars."],
             "acceptance": {"accepts": false, "total": -12.0, "factors": [{"text": "Base reluctance", "value": -10.0}, {"text": "Relations", "value": -2.0}]}},
            {"action": "warn", "key": "warningaction", "name": "Warn", "can": true, "reasons": [], "cost": [], "description": []},
            {"action": "scripted_action", "key": "sell_indulgence", "name": "Offer Indulgence", "can": false, "reasons": ["Is not the Papal Controller."], "cost": [], "description": []},
        ]}})
    );
}

#[test]
fn a_panel_action_is_sent_and_done_or_refused_with_the_game_s_reason() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    game.answers.push_back(Ok(Answer::Done));
    let warn = engine.submit(Request::Diplomacy(DiplomacyRequest::Warn { country: byz() }));
    let indulgence = engine.submit(Request::Diplomacy(DiplomacyRequest::ScriptedAction { country: byz(), action: "sell_indulgence".into() }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&warn), json!({"ok": true, "result": {"answer": "done"}}));
    assert_eq!(answer(&indulgence), json!({"ok": false, "error": {"code": "rejected", "message": "Is not the Papal Controller."}}));
    assert!(game.calls.iter().any(|c| c == "act BYZ Act(Warn)"), "{:?}", game.calls);
    assert!(game.calls.iter().any(|c| c == "act BYZ Scripted(\"sell_indulgence\")"), "{:?}", game.calls);
    // Annexing, as one more of the panel's acts.
    let annex = engine.submit(Request::Diplomacy(DiplomacyRequest::Annex { country: byz() }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&annex)["error"]["code"], "rejected");
    assert!(game.calls.iter().any(|c| c == "act BYZ Act(Annex)"), "{:?}", game.calls);
}

#[test]
fn an_action_waiting_as_the_game_returns_to_the_main_menu_is_pending() {
    let engine = Engine::new(quiet);
    let mut game = Fake::default();
    let reply = engine.submit(Request::Diplomacy(DiplomacyRequest::ProposeAlliance { country: byz() }));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&reply), Value::Null);
    engine.end(menu::ending(), Duration::ZERO);
    assert_eq!(answer(&reply), json!({"ok": true, "result": {"answer": "pending"}}));
}
