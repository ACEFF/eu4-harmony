//! Input at screen positions. An input is answered once it is taken, and
//! holds back the requests after it, but further input, until the game has
//! had it.
use super::{Hold, Outcome, Poll};
use crate::game;
use eu4_harmony_core_render::input::{self, checks, Action, Taken};
use eu4_harmony_remote::{
    input::{Button, Cursor, InputAnswer, InputRequest, Key, Keys},
    Answer, Error, Request,
};

/// The group's slice of the capability layer.
pub trait Layer {
    /// Takes an input, its positions in a screenshot at `scale` percent.
    fn take(&mut self, action: Action, scale: u32) -> game::GResult<Taken>;
    /// Whether every input up to `taken` has been handed to the game and a
    /// frame has run since.
    fn handled(&mut self, taken: Taken) -> bool;
    fn cursor(&mut self) -> game::GResult<input::Cursor>;
}

impl Layer for super::Live {
    fn take(&mut self, action: Action, scale: u32) -> game::GResult<Taken> {
        input::take(matches!(self.0, game::Caller::Remote(_)), action, scale).map_err(Into::into)
    }

    fn handled(&mut self, taken: Taken) -> bool {
        input::handled(taken)
    }

    fn cursor(&mut self) -> game::GResult<input::Cursor> {
        input::cursor(matches!(self.0, game::Caller::Remote(_))).map_err(Into::into)
    }
}

/// The group's slice is written above by hand, without `layer!`'s lines.
#[cfg(test)]
pub fn bindings() -> super::Bindings {
    super::Bindings::default()
}

fn one(keys: &Keys) -> Result<Key, Error> {
    checks::one_key(&keys.0.iter().map(|k| k.name).collect::<Vec<_>>())?;
    Ok(keys.0[0])
}

fn modifiers(keys: Option<Keys>) -> Vec<Key> {
    keys.map_or_else(Vec::new, |k| k.0)
}

/// Runs a request; an input taken holds back the requests after it.
pub fn run(request: InputRequest, game: &mut (impl Layer + ?Sized)) -> Outcome {
    match taken(request, game) {
        (response, Some(taken)) => Outcome::Held(response.map(Answer::Input), Box::new(Given(taken))),
        (response, None) => Outcome::Done(response.map(Answer::Input)),
    }
}

/// An input taken, which holds back every request after it but those that
/// give input too, until the game has had it: what comes after an input is
/// to see what it did, and inputs given one after another reach the game in
/// the order they were taken.
struct Given(Taken);

impl Hold for Given {
    fn holds(&self, request: &Request) -> bool {
        !matches!(request, Request::Input(r) if !matches!(r, InputRequest::Get {}))
    }

    fn let_go(&mut self, at: &mut Poll<'_>) -> bool {
        at.layer().is_some_and(|game| game.handled(self.0))
    }
}

/// Runs a request, and an input taken, its number.
fn taken(request: InputRequest, game: &mut (impl Layer + ?Sized)) -> (Result<InputAnswer, Error>, Option<Taken>) {
    let left = |b: Option<Button>| b.unwrap_or(Button::Left);
    type Answered = fn(()) -> InputAnswer;
    let (action, scale, answered): (Action, Option<u32>, Answered) = match request {
        InputRequest::Get {} => {
            let cursor = game.cursor().map_err(Error::from).map(|c| {
                InputAnswer::Get(Cursor {
                    x: c.at.map(|a| a.0),
                    y: c.at.map(|a| a.1),
                    buttons: c.buttons,
                    keys: c.keys.iter().map(|k| k.name.to_string()).collect(),
                })
            });
            return (cursor, None);
        }
        InputRequest::Click { x, y, button, count, modifiers: m, scale } => {
            (Action::Click { at: (x, y), button: left(button), count: count.unwrap_or(1), modifiers: modifiers(m) }, scale, InputAnswer::Click)
        }
        InputRequest::Move { x, y, modifiers: m, scale } => (Action::Move { at: (x, y), modifiers: modifiers(m) }, scale, InputAnswer::Move),
        InputRequest::Drag { from_x, from_y, to_x, to_y, button, modifiers: m, scale } => {
            (Action::Drag { from: (from_x, from_y), to: (to_x, to_y), button: left(button), modifiers: modifiers(m) }, scale, InputAnswer::Drag)
        }
        InputRequest::Scroll { x, y, direction, amount, modifiers: m, scale } => {
            (Action::Scroll { at: (x, y), direction, amount: amount.unwrap_or(1), modifiers: modifiers(m) }, scale, InputAnswer::Scroll)
        }
        InputRequest::Key { keys, repeat } => (Action::Keys { keys: keys.0, repeat: repeat.unwrap_or(1) }, None, InputAnswer::Key),
        InputRequest::Type { text } => (Action::Type(text), None, InputAnswer::Type),
        InputRequest::MouseDown { x, y, button, scale } => (Action::MouseDown { at: (x, y), button: left(button) }, scale, InputAnswer::MouseDown),
        InputRequest::MouseUp { x, y, button, scale } => (Action::MouseUp { at: (x, y), button: left(button) }, scale, InputAnswer::MouseUp),
        InputRequest::KeyDown { key } => match one(&key) {
            Ok(k) => (Action::KeyDown(k), None, InputAnswer::KeyDown),
            Err(e) => return (Err(e), None),
        },
        InputRequest::KeyUp { key } => match one(&key) {
            Ok(k) => (Action::KeyUp(k), None, InputAnswer::KeyUp),
            Err(e) => return (Err(e), None),
        },
    };
    match game.take(action, scale.unwrap_or(100)) {
        Ok(taken) => (Ok(answered(())), Some(taken)),
        Err(fail) => (Err(fail.into()), None),
    }
}
