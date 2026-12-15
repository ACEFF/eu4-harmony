//! Peace: the peace view. The terms and their evaluation answer at once; a
//! demand or an offer is sent at once and answered as the diplomatic actions
//! are ([`super::diplomacy::waiting`]).
use super::{diplomacy, Outcome as Ran};
use crate::game::{diplomacy::Ticket, peace as layer, GResult};
use eu4_harmony_remote::peace::args;
use eu4_harmony_remote::{
    peace::{Evaluation, PeaceAnswer, PeaceRequest, TermOption},
    Answer as Answered, Error,
};
use std::time::Instant;

layer! {
    fn peace_terms(asked: args::TermOptions) -> Vec<TermOption> = session layer::terms;
    fn evaluate_peace(asked: args::Evaluate) -> Evaluation = session layer::evaluate;
    fn demand_peace(asked: args::Demand) -> Ticket = session layer::demand;
    fn offer_terms(asked: args::Offer) -> Ticket = session layer::offer;
}

pub fn run(request: PeaceRequest, game: &mut (impl Layer + ?Sized), now: Instant) -> Ran {
    let answered = |answer: GResult<PeaceAnswer>| Ran::Done(answer.map(Answered::Peace).map_err(Error::from));
    let sent = match request {
        PeaceRequest::TermOptions { country, offer } => return answered(game.peace_terms(args::TermOptions { country, offer }).map(PeaceAnswer::TermOptions)),
        PeaceRequest::Evaluate { country, terms, offer } => {
            return answered(game.evaluate_peace(args::Evaluate { country, terms, offer }).map(PeaceAnswer::Evaluate))
        }
        PeaceRequest::Demand { country, terms } => {
            game.demand_peace(args::Demand { country, terms }).map(|ticket| (ticket, (|o| Answered::Peace(PeaceAnswer::Demand(o))) as diplomacy::Answers))
        }
        PeaceRequest::Offer { country, terms } => {
            game.offer_terms(args::Offer { country, terms }).map(|ticket| (ticket, (|o| Answered::Peace(PeaceAnswer::Offer(o))) as diplomacy::Answers))
        }
    };
    match sent {
        Ok((ticket, answers)) => diplomacy::waiting(ticket, answers, now),
        Err(fail) => Ran::Done(Err(fail.into())),
    }
}
