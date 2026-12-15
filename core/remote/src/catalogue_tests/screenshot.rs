use super::answer;
use crate::Engine;
use eu4_harmony_core_capabilities::catalogue::Place;
use eu4_harmony_core_capabilities::fake_game::fake::{quiet, Fake};
use eu4_harmony_core_render::screenshot::{Image, Shot};
use eu4_harmony_remote::{screenshot::ScreenshotRequest, Error, Request};

use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

fn take(scale: Option<u32>) -> Request {
    Request::Screenshot(ScreenshotRequest::Take { scale })
}

#[test]
fn a_screenshot_is_answered_once_its_frame_is_taken() {
    let engine = Engine::new(quiet);
    let pending = Shot::new(50);
    let mut game = Fake { shot: Some(pending.clone()), ..Default::default() };
    let reply = engine.submit(take(Some(50)));
    engine.run(&mut game, &Place::Outside(None), Duration::from_secs(10));
    assert_eq!(game.calls, ["screenshot 50"]);
    assert_eq!(answer(&reply), Value::Null);
    engine.run(&mut game, &Place::Outside(None), Duration::from_secs(10));
    assert_eq!(answer(&reply), Value::Null);

    pending.finish(Ok(Image { png: vec![0x89, b'P', b'N', b'G'], width: 960, height: 540, frame_width: 1920, frame_height: 1080 }));
    engine.run(&mut game, &Place::Outside(Some(Error::new(eu4_harmony_remote::Code::NotInGame, "the main menu is open"))), Duration::from_secs(10));
    assert_eq!(
        answer(&reply),
        json!({"ok": true, "result": {
            "image": {"media_type": "image/png", "base64": "iVBORw=="},
            "width": 960, "height": 540, "frame_width": 1920, "frame_height": 1080,
        }})
    );
}

#[test]
fn a_screenshot_that_fails_says_why() {
    let engine = Engine::new(quiet);
    let failed = Shot::new(100);
    failed.finish(Err(Error::new(eu4_harmony_remote::Code::NotReady, "the device is lost")));
    let mut game = Fake { shot: Some(failed), ..Default::default() };
    let reply = engine.submit(take(None));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(game.calls, ["screenshot 100"]);
    assert_eq!(answer(&reply), json!({"ok": false, "error": {"code": "not_ready", "message": "the device is lost"}}));

    let reply = engine.submit(take(Some(0)));
    engine.run(&mut Fake::default(), &Place::Game, Duration::from_secs(10));
    assert_eq!(answer(&reply)["error"]["code"], "invalid_argument");
}

#[test]
fn a_screenshot_given_up_is_no_longer_waited_for() {
    let engine = Engine::new(quiet);
    let pending = Shot::new(100);
    let mut game = Fake { shot: Some(pending.clone()), ..Default::default() };
    let reply = engine.submit(take(None));
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    assert_eq!(Arc::strong_count(&pending), 3, "the test, the fake and the waiting request hold it");
    drop(reply);
    engine.run(&mut game, &Place::Game, Duration::from_secs(10));
    // The capture sees it given up once only it holds the shot.
    assert_eq!(Arc::strong_count(&pending), 2, "the waiting request still holds it");
}
