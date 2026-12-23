//! Armies: which an extension or remote control may route and order, and
//! what is not found.
use super::Checked;
use crate::{Code, Error};

/// What of an own land army's state gates routing, moving, or stopping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Condition {
    pub in_battle: bool,
    pub assaulting: bool,
    pub retreating: bool,
    pub movement_locked: bool,
    /// Attached to another army.
    pub attached: bool,
    pub regiments: u32,
}

/// Refuses an army that cannot be routed at all (only one with no regiments).
/// Read-only route queries do not reject armies for battle, siege, retreat,
/// movement lock, attachment, or native missions.
pub fn routable(army: &Condition) -> Checked {
    if army.regiments == 0 {
        return Err(Error::new(Code::Rejected, "army has no regiments"));
    }
    Ok(())
}

/// Refuses a land army the game's right-click move order rejects: in battle,
/// assaulting a fort, retreating, attached to another army, or with no
/// regiments; asked in that order. Movement-locked armies remain movable
/// (EU4 keeps the locked first step and continues from there), and exiled,
/// non-assaulting besieging, and mission-running armies are movable natively.
pub fn movable(army: &Condition) -> Checked {
    for (on, reason) in [
        (army.in_battle, "army is in battle"),
        (army.assaulting, "army is assaulting a fort"),
        (army.retreating, "army is retreating"),
        (army.attached, "army is attached to another army"),
        (army.regiments == 0, "army has no regiments"),
    ] {
        if on {
            return Err(Error::new(Code::Rejected, reason));
        }
    }
    Ok(())
}

/// Refuses a land army the game does not allow stopping: in battle, assaulting
/// a fort, retreating, movement-locked, attached to another army, or with no
/// regiments; asked in that order.
pub fn stoppable(army: &Condition) -> Checked {
    for (on, reason) in [
        (army.in_battle, "army is in battle"),
        (army.assaulting, "army is assaulting a fort"),
        (army.retreating, "army is retreating"),
        (army.movement_locked, "army movement is locked"),
        (army.attached, "army is attached to another army"),
        (army.regiments == 0, "army has no regiments"),
    ] {
        if on {
            return Err(Error::new(Code::Rejected, reason));
        }
    }
    Ok(())
}

/// Defensive refusal when a movement-locked army has no route to keep its
/// locked first step from.
pub fn locked_without_route() -> Error {
    Error::new(Code::Rejected, "army movement is locked without a route")
}

/// The refusal of an extension's order while the game is paused: its orders
/// wait for the game to run.
pub fn paused() -> Error {
    Error::new(Code::NotReady, "game is paused")
}

/// The refusal of a transport when the player has no fleet that may carry
/// the army.
pub fn no_transports() -> Error {
    Error::new(Code::Rejected, "the player has no fleet that may carry this army")
}

/// The refusal of a fleet where a capability takes a land army.
pub fn not_land() -> Error {
    Error::new(Code::InvalidArgument, "not a land army")
}

/// The refusal of an ID that is none of the player's armies and fleets.
pub fn not_own(id: u64) -> Error {
    Error::new(Code::NotFound, format!("no own army {id}"))
}

/// The refusal of the army selected while no single-army panel is open.
pub fn panel_not_open() -> Error {
    Error::new(Code::NotFound, "army panel not open")
}

/// The refusal of the army selected when the open panel shows none of the
/// player's land armies.
pub fn none_selected() -> Error {
    Error::new(Code::NotFound, "no own land army selected")
}

/// The refusal of what reads the armies the player sees while visibility
/// does not reflect the date yet.
pub fn visibility_not_current() -> Error {
    Error::new(Code::NotReady, "visibility is not current yet")
}

/// The refusal of an army the player sees nowhere.
pub fn not_seen(target: u64) -> Error {
    Error::new(Code::NotFound, format!("the player sees no army {target}"))
}

/// The refusal of an army ordered onto a sea zone where the player has no
/// fleet to board.
pub fn no_fleet_to_board(sea: u32) -> Error {
    Error::new(Code::Rejected, format!("the player has no fleet in {sea} to board"))
}

/// The refusal of an army ordered onto a sea zone where none of the player's
/// fleets has room for all its regiments; `room` is the most one of them has.
pub fn no_room_aboard(sea: u32, regiments: u32, room: u32) -> Error {
    Error::new(Code::Rejected, format!("no fleet of the player's in {sea} has room for the army's {regiments} regiments: the most is {room}"))
}

/// The refusal of a goal the game finds no route to.
pub fn no_route(goal: u32) -> Error {
    Error::new(Code::NotFound, format!("no route to {goal}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_move_and_stop_checks_enforce_distinct_rules() {
        let ready = Condition { regiments: 1, ..Default::default() };
        assert_eq!(routable(&ready), Ok(()));
        assert_eq!(movable(&ready), Ok(()));
        assert_eq!(stoppable(&ready), Ok(()));

        let refused = |res: Checked| res.map_err(|r| (r.code, r.message));
        // Read-only routing only requires regiments.
        let locked_in_battle = Condition { in_battle: true, movement_locked: true, attached: true, ..ready };
        assert_eq!(routable(&locked_in_battle), Ok(()));
        assert_eq!(refused(routable(&Condition { regiments: 0, ..ready })), Err((Code::Rejected, "army has no regiments".into())));

        // Moving allows movement_locked (rerouting after the locked step) while refusing battle/assault/retreat/attached.
        let locked = Condition { movement_locked: true, ..ready };
        assert_eq!(movable(&locked), Ok(()));
        assert_eq!(refused(stoppable(&locked)), Err((Code::Rejected, "army movement is locked".into())));

        assert_eq!(refused(movable(&Condition { assaulting: true, regiments: 0, ..ready })), Err((Code::Rejected, "army is assaulting a fort".into())));
        assert_eq!(refused(movable(&Condition { attached: true, ..ready })), Err((Code::Rejected, "army is attached to another army".into())));
        assert_eq!(refused(stoppable(&Condition { in_battle: true, ..ready })), Err((Code::Rejected, "army is in battle".into())));
        assert_eq!(refused(stoppable(&Condition { retreating: true, ..ready })), Err((Code::Rejected, "army is retreating".into())));
    }
}
