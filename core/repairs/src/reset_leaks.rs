//! What a world reset leaks: a destructor or a clear that lets an object go
//! without what it owns. A country's array of bytes, a mercenary company's
//! leader, a country's rebel factions and the agents its AI started are let
//! go with them.
use super::teardown::{self, InFlight};
use super::LettingGo;
use eu4_harmony_core_native::{
    hooks::Call,
    layout::NativeObject,
    memory::Memory,
    objects::{
        campaign::{classes, functions},
        AiKing, Country, Leader, MercenaryCompany, RebelFaction,
    },
    points::Point,
};
use std::sync::atomic::{AtomicUsize, Ordering};

/// `(country)`: a country's destructor, which every world reset runs for
/// every country, as the country tags are set up again.
const COUNTRY_DESTRUCTOR: usize = 0x2cbf20;
/// `(faction, flags)`, `(leader, flags)`: the deleting destructors of a rebel
/// faction and of a leader, their vtables' first slots.
const FACTION_DELETE: usize = 0xa94480;
const LEADER_DELETE: usize = 0x860f60;
/// `(company, flags)`: a mercenary company's destructor, which its vtable's
/// first slot is; a country lets the companies it can hire go by it as it
/// changes them, and in its clear.
const COMPANY_DESTRUCTOR: usize = 0x8fdb50;
/// `(agent, flags)`: the deleting destructor of the agent at the top of a
/// country's AI, its vtable's first slot, which the country's AI calls as
/// it goes; and the destructor it calls, which the game also runs alone for
/// agents it makes for a moment on the stack.
const AI_KING_DELETE: usize = 0x148260;

/// What the repair let go since the last world reset, for the log:
/// mercenary companies' leaders, rebel factions and the AI's agents.
static LEADERS: AtomicUsize = AtomicUsize::new(0);
static FACTIONS: AtomicUsize = AtomicUsize::new(0);
static AGENTS: AtomicUsize = AtomicUsize::new(0);

/// The repair as the world reset sees it ([`super::REPAIRS`]).
pub(super) const REPAIR: super::Repair =
    super::Repair { points, since_reset: Some(since_reset), world_clearing: Some(delete_rebel_factions), ..super::Repair::NONE };

/// What the repair let go since the last world reset, for the log; its
/// counts start again.
fn since_reset() -> String {
    format!(
        "{} mercenary companies' leaders, {} rebel factions and {} agents of the AI were deleted with what owned them",
        LEADERS.swap(0, Ordering::Relaxed),
        FACTIONS.swap(0, Ordering::Relaxed),
        AGENTS.swap(0, Ordering::Relaxed)
    )
}

/// The agents of the AI whose top agent is being deleted, by that agent:
/// they are deleted once it is gone.
static AGENTS_LEFT: InFlight<Vec<usize>> = InFlight::new();

/// A country's destructor begins: its array of bytes
/// ([`Country::ENTRY_BYTES`]), which the destructor leaves, is freed.
fn country_going(call: &mut Call) {
    let m = call.memory();
    let country = call.arg(0);
    let freed = (|| {
        let bytes = teardown::take_ptr_field(&m, country, Country::ENTRY_BYTES)?;
        if bytes != 0 {
            let _letting_go = LettingGo::new("country's array of bytes");
            eu4_harmony_core_native::game_heap::delete(&m, bytes, 0)?;
        }
        eu4_harmony_core_base::Result::Ok(())
    })();
    if let Err(e) = freed {
        log!("repair: a country's array of bytes was not freed: {e}");
    }
}

/// A mercenary company's destructor begins: its leader, which the
/// destructor leaves, is deleted, unless it is the game's null leader. The
/// leader's own destructor takes it off its army and its country. Where the
/// game hands a company's leader on, it gives the company the null leader
/// in its place.
fn company_going(call: &mut Call) {
    let m = call.memory();
    let Some(company) = MercenaryCompany::from_addr(call.arg(0)) else { return };
    let deleted = (|| {
        let Some(leader) = company.leader(&m)? else {
            return Ok(());
        };
        if m.call(leader.vslot(&m, Leader::REAL)?, &[leader.addr()])? as u8 == 0 {
            return Ok(());
        }
        company.set_leader(&m, None)?;
        let _letting_go = LettingGo::new("mercenary company's leader");
        m.call(leader.vslot(&m, 0)?, &[leader.addr(), 1])?;
        LEADERS.fetch_add(1, Ordering::Relaxed);
        eu4_harmony_core_base::Result::Ok(())
    })();
    if let Err(e) = deleted {
        log!("repair: a mercenary company's leader was not deleted: {e}");
    }
}

/// As the world's clear begins: every country's rebel factions, whose vector
/// a country's clear (`0x2e1a30`) lets go without them, are deleted first,
/// before any country is cleared. Not as each country is: a country's clear
/// destroys its history, whose records may hold leaders of another country's
/// factions (rebels that went over to it, `0xa9e160`), and a faction's
/// destructor deletes its leaders whoever holds them. A faction's destructor
/// takes it off its countries' vectors and, with the world being cleared,
/// leaves its provinces be.
fn delete_rebel_factions(m: &Memory) {
    let deleted = (|| {
        for country_addr in eu4_harmony_core_native::containers::countries(m)? {
            let Some(country) = Country::from_addr(country_addr) else {
                continue;
            };
            let factions_vec = country.rebel_factions();
            let (begin, end) = factions_vec.bounds(m)?;
            if begin == end {
                continue;
            }
            let factions = (begin..end).step_by(8).map(|at| m.ptr(at)).collect::<eu4_harmony_core_base::Result<Vec<_>>>()?;
            for faction in factions.into_iter().filter_map(RebelFaction::from_addr) {
                let _letting_go = LettingGo::new("rebel faction");
                m.call(faction.vslot(m, 0)?, &[faction.addr(), 1])?;
                FACTIONS.fetch_add(1, Ordering::Relaxed);
            }
            // Each took itself off; clear the vector only if anything remains.
            let cur_begin = factions_vec.begin(m)?;
            if factions_vec.end(m)? != cur_begin {
                factions_vec.set_end(m, cur_begin)?;
            }
        }
        eu4_harmony_core_base::Result::Ok(())
    })();
    if let Err(e) = deleted {
        log!("repair: the rebel factions were not deleted: {e}");
    }
}

/// The items of one of the game's lists.
fn list_items(m: &Memory, header: usize) -> eu4_harmony_core_base::Result<Vec<usize>> {
    eu4_harmony_core_native::containers::items(m, header, eu4_harmony_core_native::containers::MOST)
}

/// The agent at the top of a country's AI is being deleted: the agents it
/// started, and those that retired since its last update, which its
/// destructor leaves, are kept to be deleted once it is gone
/// ([`ai_king_gone`]), when nothing of it can use them any more.
fn ai_king_going(call: &mut Call) {
    let (king_addr, flags) = (call.arg(0), call.arg(1));
    if flags & 1 == 0 {
        return;
    }
    let Some(king) = AiKing::from_addr(king_addr) else { return };
    let m = call.memory();
    let kept = (|| {
        let mut agents = list_items(&m, king.agents_addr())?;
        agents.extend(list_items(&m, king.retired_addr())?);
        agents.retain(|&a| a != 0);
        eu4_harmony_core_base::Result::Ok(agents)
    })();
    match kept {
        Ok(agents) => AGENTS_LEFT.push(king_addr, agents),
        Err(e) => log!("repair: the agents of a country's AI were not read: {e}"),
    }
}

/// The agent at the top of a country's AI is gone: the agents it left are
/// deleted, as its update deletes those that retire.
fn ai_king_gone(call: &mut Call) {
    let Some(agents) = AGENTS_LEFT.take(call.arg(0)) else {
        return;
    };
    let m = call.memory();
    for agent in agents {
        let _letting_go = LettingGo::new("agent of a country's AI");
        match m.vslot(agent, 0).and_then(|delete| m.call(delete, &[agent, 1])) {
            Ok(_) => {
                AGENTS.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => log!("repair: an agent of a country's AI was not deleted: {e}"),
        }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::observe(
            COUNTRY_DESTRUCTOR,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 41 54 41 55 41 56 41 57 48 83 ec 20 48 8b d9",
            "country destructor",
            1,
            Some(country_going),
            None,
        ),
        // The country's deleting destructor.
        Point::keep(0x28651fusize, "e8 fc 59 04 00 f6 c3 01 74 0d ba 78 9b 00 00", "country deleting destructor"),
        // The world's own reset clears every country.
        Point::keep(0x74ad92usize, "48 8b 8e e8 1c 00 00 48 8b 0c c1 e8 8e 6c b9 ff", "world reset country clear"),
        // A rebel faction and a leader go by their first slots; a leader
        // answers that it is one, the game's null leader that it is not.
        Point::method(classes::REBEL_FACTION, 0, FACTION_DELETE, "rebel faction deleting destructor"),
        Point::method(classes::LEADER, 0, LEADER_DELETE, "leader deleting destructor"),
        Point::method(classes::LEADER, Leader::REAL, functions::YES, "a leader is one"),
        Point::method(classes::NULL_LEADER, Leader::REAL, functions::NO, "the null leader is none"),
        // A mercenary company's destructor, which leaves its leader: it only
        // takes the company's ID off and frees it.
        Point::observe(
            COMPANY_DESTRUCTOR,
            "48 89 5c 24 08 57 48 83 ec 20 48 8d 05 77 ee 48 01 8b da 48 89 01",
            "mercenary company destructor",
            2,
            Some(company_going),
            None,
        ),
        Point::keep(0x8fdb69usize, "e8 d2 19 bd 00 f6 c3 01 74 0d ba 68 00 00 00", "mercenary company destructor end"),
        // The deleting destructor of the agent at the top of a country's AI,
        // which leaves its agents; its update deletes those that retire by
        // their first slots.
        Point::observe(
            AI_KING_DELETE,
            "48 89 5c 24 08 57 48 83 ec 20 8b da 48 8b f9 e8 2c 00 00 00 f6 c3 01 74 0d ba 58 0d 00 00",
            "AI king deleting destructor",
            2,
            Some(ai_king_going),
            Some(ai_king_gone),
        ),
        Point::method(classes::AI_KING, 0, AI_KING_DELETE, "AI king deleting destructor method"),
        Point::keep(0x14b2f1usize, "48 8b 0b 48 8b 5b 10 48 85 c9 74 0a 48 8b 01 ba 01 00 00 00 ff 10", "AI retired agents deleted by their first slots"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_let_go_is_said_and_counted_again_from_none() {
        LEADERS.store(3, Ordering::Relaxed);
        FACTIONS.store(2, Ordering::Relaxed);
        AGENTS.store(40, Ordering::Relaxed);
        assert_eq!(since_reset(), "3 mercenary companies' leaders, 2 rebel factions and 40 agents of the AI were deleted with what owned them");
        assert_eq!(since_reset(), "0 mercenary companies' leaders, 0 rebel factions and 0 agents of the AI were deleted with what owned them");
    }
}
