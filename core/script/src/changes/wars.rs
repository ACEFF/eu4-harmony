//! Compare one war around a participant operation. The game recursively
//! removes dependents. The outer operation sees the whole side change.
use super::*;
use eu4_harmony_core_native::objects::War;
use std::cell::Cell;
thread_local! {
    static CHANGING: Cell<usize> = const { Cell::new(0) };
    static DECLARING: Cell<u32> = const { Cell::new(0) };
}

fn declaration(_: &mut Call) {
    DECLARING.set(DECLARING.get() + 1);
}

fn declared(_: &mut Call) {
    DECLARING.set(DECLARING.get() - 1);
}

struct Operation {
    parent: usize,
    before: Conflict,
}

fn join(call: &mut Call) {
    if DECLARING.get() == 0 {
        begin(call);
    }
}

fn begin(call: &mut Call) {
    if !monitor::watches(Source::Wars) || CHANGING.get() == call.arg(0) {
        return;
    }
    let Some(before) = Conflict::read(&call.memory(), call.arg(0)) else { return };
    if !before.ongoing() {
        return;
    }
    let parent = CHANGING.replace(call.arg(0));
    call.set_state(Box::into_raw(Box::new(Operation { parent, before })) as usize);
}

fn end(call: &mut Call) {
    let ptr = call.state() as *mut Operation;
    if ptr.is_null() {
        return;
    }
    call.set_state(0);
    // SAFETY: each successful begin owns one snapshot, including on unwind.
    let op = unsafe { *Box::from_raw(ptr) };
    CHANGING.set(op.parent);
    if call.result().is_none() {
        return;
    }
    let m = call.memory();
    // Removal can also end the war. Never follow an address no longer in
    // the world's war list. Keep no native pointer after this call.
    let Some(after) = active(&m, call.arg(0)) else { return };
    monitor::war_change(Change { before: op.before, after });
}

fn active(m: &Memory, address: usize) -> Option<Option<Conflict>> {
    let w = World::current(m).ok()??;
    let count = w.war_count(m).ok()?;
    if !(0..=10000).contains(&count) {
        return None;
    }
    let data = w.wars(m).ok()?;
    for i in 0..count as usize {
        if m.ptr(data + 8 * i).ok()? == address {
            // On full peace the game empties one side before unlinking
            // the war. A read failure must still suppress this observation.
            return Some(Conflict::read(m, address)?.continuing());
        }
    }
    Some(None)
}

pub(crate) struct Change {
    before: Conflict,
    after: Option<Conflict>,
}

impl Change {
    pub(crate) fn emit(&self, peace: &[(Tag, Tag)], out: &mut Vec<Event>) {
        self.before.compare(self.after.as_ref(), peace, out);
    }
}

struct Conflict {
    attackers: Vec<Tag>,
    defenders: Vec<Tag>,
}

impl Conflict {
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let war = War::from_addr(address)?;
        if war.vtable(m).ok()? != m.at(classes::WAR) {
            return None;
        }
        let normal = |v: Vec<Tag>| v.into_iter().filter(|t| t.normal()).collect::<Vec<_>>();
        let attackers = normal(war.attackers().read(m, containers::MOST).ok()?);
        let defenders = normal(war.defenders().read(m, containers::MOST).ok()?);
        Some(Self { attackers, defenders })
    }

    fn ongoing(&self) -> bool {
        !self.attackers.is_empty() && !self.defenders.is_empty()
    }

    fn continuing(self) -> Option<Self> {
        self.ongoing().then_some(self)
    }
    fn compare(&self, new: Option<&Self>, peace: &[(Tag, Tag)], out: &mut Vec<Event>) {
        for (before, enemy, after, opposing) in [
            (&self.attackers, &self.defenders, new.map(|w| &w.attackers), new.map(|w| &w.defenders)),
            (&self.defenders, &self.attackers, new.map(|w| &w.defenders), new.map(|w| &w.attackers)),
        ] {
            if let Some(&opponent) = enemy.first() {
                for &tag in before {
                    if !after.is_some_and(|s| s.contains(&tag)) {
                        out.push(Event::country(WarLeft, tag).from(opponent));
                        if after.is_some()
                            && before.first() != Some(&tag)
                            && peace.iter().any(|&(a, b)| (a == tag && b == opponent) || (b == tag && a == opponent))
                        {
                            out.push(Event::country(SeparatePeace, tag).from(opponent));
                        }
                    }
                }
            }
            let Some(after) = after else { continue };
            if let (Some(&old), Some(&leader)) = (before.first(), after.first()) {
                if old != leader {
                    out.push(Event::country(WarLeaderChanged, leader).from(old));
                }
            }
            if let Some(&opponent) = opposing.and_then(|s| s.first()) {
                for &tag in after {
                    if !before.contains(&tag) {
                        out.push(Event::country(WarJoined, tag).from(opponent));
                    }
                }
            }
        }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::observe(
            0x501290usize,
            "48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41",
            "exclude initial war participants",
            1,
            Some(declaration),
            Some(declared),
        ),
        Point::observe(0xd89cd0usize, "48 89 5c 24 20 44 88 44 24 18 48 89 54 24 10 55", "add a war attacker", 10, Some(join), Some(end)),
        Point::observe(0xd8caf0usize, "48 89 5c 24 20 44 88 44 24 18 48 89 54 24 10 55", "add a war defender", 10, Some(join), Some(end)),
        Point::observe(0xd8ba80usize, "44 89 4c 24 20 44 88 44 24 18 48 89 54 24 10 55", "remove a war attacker", 5, Some(begin), Some(end)),
        Point::observe(0xd8e6b0usize, "44 89 4c 24 20 44 88 44 24 18 48 89 54 24 10 48", "remove a war defender", 5, Some(begin), Some(end)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_empty_side_ends_the_war_even_before_unlinking() {
        let attacker = Tag(1 << 56);
        let defender = Tag(2 << 56);
        let ally = Tag(3 << 56);
        let war = Conflict { attackers: vec![attacker], defenders: vec![defender, ally] };
        let empty = Conflict { attackers: vec![], defenders: vec![defender, ally] };
        let mut events = Vec::new();
        war.compare(empty.continuing().as_ref(), &[(attacker, defender)], &mut events);
        assert_eq!(
            events,
            [Event::country(WarLeft, attacker).from(defender), Event::country(WarLeft, defender).from(attacker), Event::country(WarLeft, ally).from(attacker),]
        );
    }

    #[test]
    fn separate_peace_requires_an_answer_and_a_continuing_war() {
        let leader = Tag(1 << 56);
        let ally = Tag(2 << 56);
        let enemy = Tag(3 << 56);
        let war = |attackers| Conflict { attackers, defenders: vec![enemy] };
        let old = war(vec![leader, ally]);
        let now = war(vec![leader]);
        let mut events = Vec::new();
        old.compare(Some(&now), &[], &mut events);
        assert_eq!(events, [Event::country(WarLeft, ally).from(enemy)]);
        events.clear();
        let orders = [(enemy, ally)];
        old.compare(Some(&now), &orders, &mut events);
        assert_eq!(events, [Event::country(WarLeft, ally).from(enemy), Event::country(SeparatePeace, ally).from(enemy)]);
        events.clear();
        old.compare(None, &orders, &mut events);
        assert!(events.iter().all(|e| e.action == WarLeft));
    }
}
