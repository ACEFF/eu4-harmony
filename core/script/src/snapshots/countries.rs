use super::*;

#[derive(Default)]
pub(super) struct Nation {
    pub tag: Tag,
    spies: Vec<(Tag, i32)>,
    merchants: Vec<usize>,
    truces: Vec<Tag>,
    ruler: Traits,
    heir: Traits,
    agenda: Option<Agenda>,
    active: Vec<usize>,
    progress: Vec<bool>,
    leaders: Vec<u32>,
    advisors: Vec<usize>,
    stability: i32,
    school: usize,
    factions: Vec<u64>,
    loans: Vec<Debt>,
    ideas: BTreeMap<u32, Ideas>,
    rivals: Vec<Tag>,
    coalition_target: Option<Tag>,
    modifiers: Modifiers,
    opinions: BTreeMap<u64, Vec<String>>,
}
#[derive(PartialEq, Eq)]
struct Debt {
    lender: Tag,
    amount: i32,
    due: i32,
}
struct Ideas {
    count: i32,
    total: i32,
}
#[derive(Default)]
struct Traits {
    identity: usize,
    values: Vec<usize>,
}
impl Traits {
    fn read(m: &Memory, p: Option<eu4_harmony_core_native::objects::Person>) -> GResult<Self> {
        let Some(p) = p else { return Ok(Self::default()) };
        Ok(Self { identity: p.addr(), values: containers::pointers(m, p.addr() + PERSONALITIES, 1024)? })
    }
}
#[derive(PartialEq, Eq)]
struct Agenda {
    id: usize,
    expires: i32,
}

impl Nation {
    pub fn read(m: &Memory, c: Country, tag: Tag, e: &Enabled, living: &[Tag]) -> GResult<Self> {
        let mut s = Self { tag, ..Self::default() };
        if e.reads(Source::Politics) {
            if e.has(RulerTraitGained) {
                s.ruler = Traits::read(m, c.ruler(m)?)?;
            }
            if e.has(HeirTraitGained) {
                s.heir = Traits::read(m, c.heir(m)?)?;
            }
            if e.has(DisasterStarted) || e.has(DisasterEnded) {
                s.active = containers::pointers(m, c.addr() + ACTIVE_DISASTERS, MOST)?;
            }
            if e.has(DisasterProgressStarted) {
                for item in containers::entries(m, c.addr() + PROGRESS, 4, MOST)? {
                    s.progress.push(m.i32(item)? > 0);
                }
            }
            if e.has(EstateAgendaStarted) || e.has(EstateAgendaCompleted) || e.has(EstateAgendaFailed) {
                let agenda = m.ptr(c.addr() + Country::ACTIVE_AGENDA)?;
                if agenda != 0 {
                    s.agenda = Some(Agenda { id: m.ptr(agenda)?, expires: m.i32(agenda + Country::AGENDA_EXPIRES)? });
                }
            }
            if e.has(LeaderDied) {
                for leader in c.leaders().read(m, MOST)? {
                    s.leaders.push(leader.number(m)?);
                }
            }
            if e.has(AdvisorDied) {
                for slot in 0..3 {
                    let a = m.ptr(c.addr() + Country::ADVISOR_SEATS + slot * 8)?;
                    if a != 0 && m.vslot(a, Country::ADVISOR_REAL)? == m.at(eu4_harmony_core_native::objects::campaign::functions::YES) {
                        s.advisors.push(a);
                    }
                }
            }
            s.stability = c.stability(m)?;
            s.school = c.school(m)?;
            if e.has(RebelFactionCreated) || e.has(RebelFactionRemoved) {
                for f in c.rebel_factions().read(m, MOST)? {
                    s.factions.push(f.id(m)?);
                }
            }
            if e.has(LoanTaken) || e.has(LoanExtended) {
                for l in c.loans().read(m, MOST)? {
                    s.loans.push(Debt { lender: l.lender(m)?, amount: l.amount(m)?, due: l.due(m)? });
                }
            }
            if [IdeaTaken, IdeaGroupSelected, IdeaGroupCompleted, IdeaGroupAbandoned].into_iter().any(|a| e.has(a)) {
                for entry in c.idea_groups().read(m, MOST)? {
                    let Some(g) = entry.group(m)? else { continue };
                    if g.free(m)? {
                        continue;
                    }
                    let total = containers::pointers(m, g.addr() + IdeaGroup::IDEAS, containers::MOST)?.len() as i32;
                    s.ideas.insert(g.token(m)?, Ideas { count: entry.count(m)?, total });
                }
            }
        }
        if e.reads(Source::Relations) {
            for node in containers::chain(m, c.rivals(m)?, Country::RIVAL_NEXT, MOST)? {
                let t = Tag(m.u64(node + Country::RIVAL_TAG)?);
                if t.normal() {
                    s.rivals.push(t);
                }
            }
            // Read the member's coalition_target. The nearby preferred target and
            // its reverse list track AI preferences even after a member leaves.
            let target = Tag(m.u64(c.addr() + COALITION_TARGET)?);
            s.coalition_target = target.normal().then_some(target);
        }
        if e.reads(Source::CountryModifiers) {
            s.modifiers = Modifiers::read(m, c.named_modifiers().read(m, MOST)?)?;
        }
        if e.has(MerchantArrived) {
            s.merchants = world::envoys::active_merchants(m, c.addr(), tag)?;
        }
        if e.has(SpyDiscovered) || e.reads(Source::Truces) {
            for &other in living {
                if other == tag {
                    continue;
                }
                if let Some(record) = c.relations().get(m, other.index() as usize, MOST)? {
                    if e.reads(Source::Truces) && m.u8(record.addr() + TRUCE)? & 1 != 0 {
                        s.truces.push(other);
                    }
                    if !e.has(SpyDiscovered) {
                        continue;
                    }
                    let date = m.i32(record.addr() + SPY_DATE)?;
                    if date > 0x29c77f8 {
                        s.spies.push((other, date));
                    }
                }
            }
        }
        if e.reads(Source::Opinions) {
            // Diplomacy stores one bucket per tag, shared by all records.
            if let Some(record) = c.relations().get(m, tag.index() as usize, MOST)? {
                if let Some(d) = record.diplomacy(m)? {
                    let base = d.opinions(m)?;
                    let count = d.opinions_items(m)?;
                    if !(0..=32767).contains(&count) {
                        return Err("opinion bucket count".to_string().into());
                    }
                    for &other in living {
                        if other == tag || i32::from(other.index()) >= count || base == 0 {
                            continue;
                        }
                        let at = base + other.index() as usize * CountryDiplomacy::OPINIONS_SIZE;
                        let Some(bucket) = PtrCArray::<OpinionModifier>::from_addr(at) else { continue };
                        if bucket.count(m)? == 0 {
                            continue;
                        }
                        for item in bucket.slots(m, 4096)?.into_iter().flatten() {
                            if let Some(kind) = item.r#type(m)? {
                                s.opinions.entry(other.0).or_default().push(kind.key().key(m)?);
                            }
                        }
                    }
                }
            }
        }
        Ok(s)
    }
    pub fn compare(&self, n: &Self, date: i32, orders: &OrderHistory, out: &mut Vec<Event>) {
        let t = n.tag;
        for (before, after, a) in [(&self.truces, &n.truces, TruceStarted), (&n.truces, &self.truces, TruceExpired)] {
            for &other in after {
                if !before.contains(&other) {
                    out.push(Event::country(a, t).from(other));
                }
            }
        }
        for &(other, when) in &n.spies {
            if !self.spies.contains(&(other, when)) {
                out.push(Event::country(SpyDiscovered, t).from(other));
            }
        }
        for node in &n.merchants {
            if !self.merchants.contains(node) {
                out.push(Event::country(MerchantArrived, t));
            }
        }
        let mut emit = |a| out.push(Event::country(a, t));
        if self.agenda != n.agenda {
            if let Some(old) = &self.agenda {
                emit(if old.expires <= date { EstateAgendaFailed } else { EstateAgendaCompleted });
            }
            if n.agenda.is_some() {
                emit(EstateAgendaStarted);
            }
        }
        for (before, after, a) in [(&self.ruler, &n.ruler, RulerTraitGained), (&self.heir, &n.heir, HeirTraitGained)] {
            if before.identity == after.identity {
                for item in &after.values {
                    if !before.values.contains(item) {
                        emit(a);
                    }
                }
            }
        }
        for (before, after, a) in [(&self.active, &n.active, DisasterStarted), (&n.active, &self.active, DisasterEnded)] {
            for item in after {
                if !before.contains(item) {
                    emit(a);
                }
            }
        }
        for (i, &active) in n.progress.iter().enumerate() {
            if active && !self.progress.get(i).copied().unwrap_or(false) {
                emit(DisasterProgressStarted);
            }
        }
        for id in &self.leaders {
            if !n.leaders.contains(id) && !orders.dismissed.contains(id) {
                emit(LeaderDied);
            }
        }
        if !orders.changed_advisors.contains(&t.letters()) {
            for id in &self.advisors {
                if !n.advisors.contains(id) {
                    emit(AdvisorDied);
                }
            }
        }
        if self.stability != n.stability {
            emit(if n.stability > self.stability { StabilityIncreased } else { StabilityDecreased });
        }
        if self.school != n.school {
            emit(ReligiousSchoolChanged);
        }
        for id in &n.factions {
            if !self.factions.contains(id) {
                emit(RebelFactionCreated);
            }
        }
        for id in &self.factions {
            if !n.factions.contains(id) {
                emit(RebelFactionRemoved);
            }
        }
        let mut gone: Vec<_> = self.loans.iter().collect();
        let mut added = Vec::new();
        for now in &n.loans {
            if let Some(i) = gone.iter().position(|old| *old == now) {
                gone.swap_remove(i);
            } else {
                added.push(now);
            }
        }
        for now in added {
            if let Some(i) = gone.iter().position(|old| old.amount == now.amount && old.lender == now.lender && old.due <= date && now.due > date) {
                gone.swap_remove(i);
                emit(LoanExtended);
            } else {
                emit(LoanTaken);
            }
        }
        for (id, group) in &n.ideas {
            let old = self.ideas.get(id);
            if old.is_none() {
                emit(IdeaGroupSelected);
            }
            let before = old.map_or(0, |g| g.count);
            for _ in before.max(0)..group.count.min(group.total) {
                emit(IdeaTaken);
            }
            if before < group.total && group.count == group.total {
                emit(IdeaGroupCompleted);
            }
        }
        for id in self.ideas.keys() {
            if !n.ideas.contains_key(id) {
                emit(IdeaGroupAbandoned);
            }
        }
        self.modifiers.compare(&n.modifiers, date, &mut emit, false);
        for (before, after, action) in [(&self.rivals, &n.rivals, RivalSet), (&n.rivals, &self.rivals, RivalRemoved)] {
            for &other in after {
                if !before.contains(&other) {
                    out.push(Event::country(action, t).from(other));
                }
            }
        }
        if self.coalition_target != n.coalition_target {
            if let Some(target) = self.coalition_target {
                out.push(Event::country(CoalitionLeft, t).from(target));
            }
            if let Some(target) = n.coalition_target {
                out.push(Event::country(CoalitionJoined, t).from(target));
            }
        }
        for (old, new, action) in [(&self.opinions, &n.opinions, OpinionModifierAdded), (&n.opinions, &self.opinions, OpinionModifierRemoved)] {
            for (&other, keys) in new {
                let mut before = old.get(&other).into_iter().flatten().collect::<Vec<_>>();
                for key in keys {
                    if let Some(i) = before.iter().position(|k| *k == key) {
                        before.swap_remove(i);
                    } else {
                        out.push(Event::country(action, t).from(Tag(other)));
                    }
                }
            }
        }
    }
}

pub(super) struct Conflict {
    identity: usize,
    name: String,
    attackers: Vec<Tag>,
    defenders: Vec<Tag>,
}
impl Conflict {
    pub fn read(m: &Memory, w: &World) -> GResult<Vec<Self>> {
        let count = w.world.war_count(m)?;
        if !(0..=10000).contains(&count) {
            return Err("war count out of bounds".to_string().into());
        }
        let data = w.world.wars(m)?;
        let mut out = Vec::new();
        for i in 0..count as usize {
            let Some(war) = War::from_addr(m.ptr(data + i * 8)?) else { continue };
            if war.vtable(m)? != m.at(classes::WAR) {
                continue;
            }
            let normal = |tags: Vec<Tag>| tags.into_iter().filter(|tag| tag.normal()).collect();
            out.push(Self {
                identity: war.addr(),
                name: war.name().shown(m)?,
                attackers: normal(war.attackers().read(m, MOST)?),
                defenders: normal(war.defenders().read(m, MOST)?),
            });
        }
        Ok(out)
    }
    pub fn compare(&self, now: &[Self], orders: &OrderHistory, out: &mut Vec<Event>) {
        let new = now.iter().find(|w| w.identity == self.identity && w.name == self.name);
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
                            && orders.peace.iter().any(|&(a, b)| (a == tag && b == opponent) || (b == tag && a == opponent))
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coalition_changes_keep_the_member_as_root() {
        let member = Tag(1);
        let first = Tag(2);
        let second = Tag(3);
        let nation = |coalition_target| Nation { tag: member, coalition_target, ..Nation::default() };
        let mut events = Vec::new();
        for (before, after) in [(None, Some(first)), (Some(first), Some(first)), (Some(first), Some(second)), (Some(second), None)] {
            nation(before).compare(&nation(after), 0, &OrderHistory::default(), &mut events);
        }
        assert_eq!(
            events,
            [
                Event::country(CoalitionJoined, member).from(first),
                Event::country(CoalitionLeft, member).from(first),
                Event::country(CoalitionJoined, member).from(second),
                Event::country(CoalitionLeft, member).from(second),
            ]
        );
    }

    #[test]
    fn separate_peace_requires_an_answer_and_a_continuing_war() {
        let leader = Tag(1 << 56);
        let ally = Tag(2 << 56);
        let enemy = Tag(3 << 56);
        let war = |attackers| Conflict { identity: 1, name: "war".into(), attackers, defenders: vec![enemy] };
        let old = war(vec![leader, ally]);
        let now = [war(vec![leader])];
        let mut events = Vec::new();
        old.compare(&now, &OrderHistory::default(), &mut events);
        assert_eq!(events, [Event::country(WarLeft, ally).from(enemy)]);
        events.clear();
        let orders = OrderHistory { peace: vec![(enemy, ally)], ..OrderHistory::default() };
        old.compare(&now, &orders, &mut events);
        assert_eq!(events, [Event::country(WarLeft, ally).from(enemy), Event::country(SeparatePeace, ally).from(enemy)]);
        events.clear();
        old.compare(&[], &orders, &mut events);
        assert!(events.iter().all(|e| e.action == WarLeft));
    }

    #[test]
    fn a_new_ruler_and_voluntary_dismissals_are_not_trait_gains_or_deaths() {
        let old = Nation { leaders: vec![4], advisors: vec![8], ..Nation::default() };
        let now = Nation { ruler: Traits { identity: 1, values: vec![1] }, ..Nation::default() };
        let mut orders = OrderHistory::default();
        orders.changed_advisors.insert(old.tag.letters());
        orders.dismissed.insert(4);
        let mut events = Vec::new();
        old.compare(&now, 10, &orders, &mut events);
        assert!(events.is_empty());
    }
}
