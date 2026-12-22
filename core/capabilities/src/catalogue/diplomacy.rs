//! Diplomacy: the player's diplomatic actions. The capability layer sends
//! one at once; the answer comes at a later safe point, once the game has
//! carried it out and the other country has answered, or as `pending` after
//! [`WAITED`] or when the game returns to the main menu first.
use super::{signals, Outcome as Ran, Poll, Wait};
use crate::game::{
    diplomacy::{self as layer, Act, Answer, Declaration, Ticket},
    GResult,
};
use eu4_harmony_remote::diplomacy::args;
use eu4_harmony_remote::{
    diplomacy::{AnswerKind, DiplomacyAnswer, DiplomacyRequest, Options, Outcome, PassedOver, WarGoal},
    Answer as Answered, CountryTag, Error, Response,
};
use std::time::{Duration, Instant};

/// How long an action waits for what comes of it before it answers
/// `pending`. A single player game carries an action out and has the
/// other country answer within a few frames.
pub const WAITED: Duration = Duration::from_secs(5);

layer! {
    fn war_goals(asked: args::WarGoals) -> Vec<WarGoal> = session layer::war_goals;
    fn declare_war(asked: args::DeclareWar) -> Declaration = session layer::declare_war;
    fn offer_peace(asked: args::OfferPeace) -> Ticket = session crate::game::peace::offer_white_peace;
    fn propose_alliance(asked: args::ProposeAlliance) -> Ticket = session layer::propose_alliance;
    fn options(asked: args::Options) -> Options = session layer::options;
    fn panel_action(request: DiplomacyRequest) -> (Ticket, Act) = session layer::panel_action;
    fn scripted_action(asked: args::ScriptedAction) -> Ticket = session layer::scripted;
    fn call_to_arms(asked: args::CallToArms) -> Ticket = session layer::call_to_arms;
    fn answer(ticket: Ticket) -> Answer = acting layer::answer;
    fn add_rival(asked: args::AddRival) -> () = session layer::add_rival;
    fn remove_rival(asked: args::RemoveRival) -> () = session layer::remove_rival;
}

pub fn run(request: DiplomacyRequest, game: &mut (impl Layer + ?Sized), now: Instant) -> Ran {
    let sent = match request {
        DiplomacyRequest::WarGoals { country } => return done(game.war_goals(args::WarGoals { country }).map(DiplomacyAnswer::WarGoals)),
        DiplomacyRequest::Options { country } => return done(game.options(args::Options { country }).map(DiplomacyAnswer::Options)),
        DiplomacyRequest::AddRival { country } => return done(game.add_rival(args::AddRival { country }).map(DiplomacyAnswer::AddRival)),
        DiplomacyRequest::RemoveRival { country } => return done(game.remove_rival(args::RemoveRival { country }).map(DiplomacyAnswer::RemoveRival)),
        DiplomacyRequest::DeclareWar { country, casus_belli, war_goal, province, target, call_allies } => game
            .declare_war(args::DeclareWar { country, casus_belli, war_goal, province, target, call_allies })
            .map(|declared| (declared.ticket, Answering::Act(Act::DeclareWar), Some((declared.called, declared.passed_over)))),
        DiplomacyRequest::OfferPeace { country } => game.offer_peace(args::OfferPeace { country }).map(|ticket| (ticket, Answering::Act(Act::OfferPeace), None)),
        DiplomacyRequest::ProposeAlliance { country } => {
            game.propose_alliance(args::ProposeAlliance { country }).map(|ticket| (ticket, Answering::Act(Act::ProposeAlliance), None))
        }
        DiplomacyRequest::CallToArms { country } => game.call_to_arms(args::CallToArms { country }).map(|ticket| (ticket, Answering::Act(Act::CallToArms), None)),
        DiplomacyRequest::ScriptedAction { country, action } => {
            let answers = (|o| Answered::Diplomacy(DiplomacyAnswer::ScriptedAction(o))) as Answers;
            game.scripted_action(args::ScriptedAction { country, action }).map(|ticket| (ticket, Answering::With(answers), None))
        }
        request => game.panel_action(request).map(|(ticket, act)| (ticket, Answering::Act(act), None)),
    };
    match sent {
        Ok((ticket, answers, called)) => Ran::Later(Box::new(Waiting { ticket, answers, called, until: now + WAITED })),
        Err(fail) => Ran::Done(Err(fail.into())),
    }
}

/// A request answered at once.
fn done(answer: GResult<DiplomacyAnswer>) -> Ran {
    Ran::Done(answer.map(Answered::Diplomacy).map_err(Error::from))
}

/// Waits for what comes of a proposal sent with `ticket`, as the
/// diplomatic actions do, answering it through `answers`.
pub fn waiting(ticket: Ticket, answers: Answers, now: Instant) -> Ran {
    Ran::Later(Box::new(Waiting { ticket, answers: Answering::With(answers), called: None, until: now + WAITED }))
}

// The answer of the capability that sent the action, around what came of it.
pub type Answers = fn(Outcome) -> Answered;

/// How the capability that sent the action answers: as its act's, or
/// through its own answer.
enum Answering {
    Act(Act),
    With(Answers),
}

/// An action sent, waiting for what comes of it.
struct Waiting {
    ticket: Ticket,
    answers: Answering,
    /// The allies a declaration called, and those it passed over.
    called: Option<(Vec<CountryTag>, Vec<PassedOver>)>,
    until: Instant,
}

impl Waiting {
    fn pending(&self) -> Response {
        self.respond(AnswerKind::Pending, None)
    }

    fn respond(&self, answer: AnswerKind, war: Option<String>) -> Response {
        let (called, passed_over) = match self.called.clone() {
            Some((called, passed_over)) => (Some(called), Some(passed_over)),
            None => (None, None),
        };
        let outcome = Outcome { answer, war, called, passed_over };
        Ok(match self.answers {
            Answering::Act(act) => Answered::Diplomacy(act.answer(outcome)),
            Answering::With(answers) => answers(outcome),
        })
    }
}

impl Wait for Waiting {
    fn poll(&mut self, at: &mut Poll<'_>) -> Option<Response> {
        let now = at.now;
        let Some(game) = at.game() else {
            return (now >= self.until).then(|| self.pending());
        };
        let (answer, war) = match game.answer(self.ticket) {
            Ok(Answer::Pending) if now < self.until => return None,
            Ok(Answer::Pending) => (AnswerKind::Pending, None),
            Ok(Answer::Done) => (AnswerKind::Done, None),
            Ok(Answer::Accepted) => (AnswerKind::Accepted, None),
            Ok(Answer::Declined) => (AnswerKind::Declined, None),
            Ok(Answer::Declared(war)) => (AnswerKind::Declared, Some(war)),
            Err(fail) => return Some(Err(Error::from(fail))),
        };
        Some(self.respond(answer, war))
    }

    /// The game is returning to the main menu, which starts `eu4.exe` again:
    /// the action was sent, and what comes of it can no longer be seen.
    fn ending(&mut self, _: &signals::Buffer) -> Option<Response> {
        Some(self.pending())
    }
}

#[cfg(test)]
mod tests {
    use super::super::Place;
    use super::*;
    use crate::fake_game::fake::Fake;
    use eu4_harmony_remote::response_json;
    use serde_json::json;

    /// Each capability answering with what came of an action is one of the
    /// panel's acts, sent by its name with its arguments as the details its
    /// act's row names, but `declare_war`, whose arguments choose a war goal,
    /// and `scripted_action`, which names the action it sends. One without
    /// its act's row, or with arguments the row does not name, fails here,
    /// not in the game.
    #[test]
    fn each_capability_answering_with_an_outcome_sends_its_act_with_its_details() {
        use eu4_harmony_remote::{diplomacy as remote, shape::Shaped};
        let shapes = remote::result_shapes();
        let mut acts = 0;
        for capability in remote::CAPABILITIES {
            let name = capability.name();
            let shape = shapes.iter().find(|(n, _)| *n == name).map(|(_, s)| s.clone());
            if shape != Some(Outcome::shape()) || capability.action == "scripted_action" {
                continue;
            }
            let act = Act::named(capability.action).unwrap_or_else(|| panic!("{name} is none of the panel's acts"));
            acts += 1;
            if matches!(capability.action, "declare_war" | "offer_peace" | "propose_alliance" | "call_to_arms") {
                continue;
            }
            let details: Vec<&str> = capability.args.iter().map(|a| a.name).filter(|&a| a != "country").collect();
            assert_eq!(details, act.details(), "{name}");
            // Given every argument, it is mapped at compile time to its act.
            let mut request = serde_json::Map::new();
            request.insert("capability".into(), capability.action.into());
            for argument in capability.args {
                request.insert(argument.name.into(), argument.kind.json(argument.kind.example()).unwrap());
            }
            let request: DiplomacyRequest = serde_json::from_value(request.into()).unwrap();
            let (_, mapped_act) = layer::panel_target_and_act(request).expect("panel action");
            assert_eq!(mapped_act, act, "{name}");
        }
        assert!(acts > 100, "{acts} acts");
    }

    #[test]
    fn an_action_with_nothing_come_of_it_in_time_is_pending() {
        let mut game = Fake::default();
        let now = Instant::now();
        let mut waiting = Waiting { ticket: Ticket(3), answers: Answering::Act(Act::ProposeAlliance), called: None, until: now + WAITED };
        let (in_game, outside) = (Place::Game, Place::Outside(None));
        let mut poll = |place, now| waiting.poll(&mut super::super::Poll::new(None, now, place, Some(&mut game)));
        assert_eq!(poll(&in_game, now), None);
        assert_eq!(poll(&outside, now), None);
        let late = poll(&outside, now + WAITED).map(|r| response_json(&r));
        assert_eq!(late, Some(json!({"ok": true, "result": {"answer": "pending"}})));
        let late = poll(&in_game, now + WAITED).map(|r| response_json(&r));
        assert_eq!(late, Some(json!({"ok": true, "result": {"answer": "pending"}})));
    }
}
