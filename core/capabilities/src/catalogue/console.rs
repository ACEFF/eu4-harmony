//! The game console: a command run as the player would type it.
use super::{bound, Game, Outcome, Poll, Wait};
use eu4_harmony_remote::console::ConsoleRequest;
use eu4_harmony_remote::{Answer, Response};

/// Runs the command now and answers at the next safe point: a command of
/// the game console may post the game's own commands, such as `observe`'s,
/// which the game carries out at its next frame, so that the answer comes
/// once they are carried out, and the session its client sends in next is
/// the one they leave, also when they ended the one it ran in.
pub fn run_and_answer_next(request: ConsoleRequest, game: &mut dyn Game) -> Outcome {
    let answer = bound(game, "console", request, eu4_harmony_remote::Request::Console, crate::game::console::run_request, Answer::Console);
    Outcome::Later(Box::new(Ran(Some(answer))))
}

/// A command run, its answer kept for the next safe point.
struct Ran(Option<Response>);

impl Wait for Ran {
    fn poll(&mut self, _: &mut Poll<'_>) -> Option<Response> {
        self.0.take()
    }
}
