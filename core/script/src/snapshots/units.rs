use super::*;

#[derive(Default)]
pub(super) struct Forces {
    regiments: BTreeMap<u64, Tag>,
    rebels: BTreeMap<u64, RebelArmy>,
    units: BTreeMap<u64, UnitState>,
    battles: BTreeSet<usize>,
    sieges: BTreeSet<usize>,
}
#[derive(Default)]
struct RebelArmy {
    province: u32,
    fighting: bool,
}
#[derive(Default)]
struct UnitState {
    members: Vec<u64>,
    owner: Tag,
    land: bool,
    location: u32,
    leader: Option<u32>,
    aboard: bool,
    retreat: bool,
    exiled: bool,
    phase: i32,
    siege_phase: i32,
    breached: bool,
    assault: bool,
    battle: usize,
    siege: usize,
    route: bool,
}
impl Forces {
    pub fn regiment_owner(&self, id: u64) -> Option<Tag> {
        self.regiments.get(&id).copied()
    }
    pub fn rebels(&mut self, m: &Memory, p: world::Province) -> GResult<()> {
        for u in p.units().read(m, world::MAX_UNITS)? {
            if u.vtable(m)? != m.at(classes::ARMY) || !is_rebel(u.owner(m)?) {
                continue;
            }
            let fighting = u.battle(m)?.is_some() || u.retreating().read_array(m)?.into_iter().any(|r| r);
            self.rebels.insert(u.id(m)?, RebelArmy { province: p.id(m)? as u32, fighting });
        }
        Ok(())
    }
    pub fn army_owner(&self, id: u64) -> Option<Tag> {
        self.units.get(&id).filter(|u| u.land).map(|u| u.owner)
    }
    pub fn read(&mut self, m: &Memory, c: Country, owner: Tag, e: &Enabled) -> GResult<()> {
        for u in c.units().read(m, world::MAX_UNITS)? {
            let class = u.vtable(m)?;
            let land = class == m.at(classes::ARMY);
            if !land && class != m.at(classes::FLEET) {
                continue;
            }
            let mut s = UnitState { owner, land, ..UnitState::default() };
            if (land && (e.has(ArmyDestroyed) || e.has(RegimentDisbanded))) || (!land && (e.has(ShipCompleted) || e.has(ShipSunk))) {
                for r in u.regiments().read(m, world::MAX_UNITS)? {
                    let id = u64::from(r.number(m)?) << 32 | u64::from(r.id(m)?);
                    s.members.push(id);
                    self.regiments.insert(id, owner);
                }
                s.battle = u.battle(m)?.map_or(0, |b| b.addr());
                if !land && e.has(ShipCompleted) {
                    if let Some(p) = u.location(m)? {
                        s.location = p.id(m)?.max(0) as u32;
                    }
                }
            }
            if e.has(LeaderAssigned) || e.has(LeaderUnassigned) {
                // An unled unit can point at the game's shared null leader.
                if let Some(leader) = u.leader(m)? {
                    if leader.unit(m)? == Some(u) {
                        s.leader = Some(leader.number(m)?);
                    }
                }
            }
            if land && e.reads(Source::Units) {
                s.aboard = u.fleet(m)?.is_some();
                s.retreat = u.retreating().read_array(m)?.into_iter().any(|r| r);
                s.exiled = u.exiled(m)?;
            }
            if land && e.reads(Source::Locations) {
                if let Some(p) = u.location(m)? {
                    s.location = p.id(m)?.max(0) as u32;
                }
                if e.has(ArmyArrived) {
                    s.route = !u.path().read(m, MOST)?.is_empty();
                }
                s.battle = u.battle(m)?.map_or(0, |b| b.addr());
                s.siege = u.siege(m)?;
                if s.battle != 0 {
                    self.battles.insert(s.battle);
                    if e.has(BattlePhaseChanged) {
                        s.phase = m.i32(s.battle + PHASE)?;
                    }
                }
                if s.siege != 0 {
                    self.sieges.insert(s.siege);
                    if e.has(SiegePhase) {
                        s.siege_phase = m.i32(s.siege + PHASE)?;
                    }
                    if e.has(FortBreached) {
                        s.breached = m.i32(s.siege + BREACH)? > 0;
                    }
                    if e.has(AssaultFailed) {
                        s.assault = m.u8(s.siege + ASSAULT)? != 0;
                    }
                }
            }
            self.units.insert(u.id(m)?, s);
        }
        Ok(())
    }
    pub fn compare(&self, n: &Self, before: &BTreeMap<u32, Land>, after: &BTreeMap<u32, Land>, out: &mut Vec<Event>) {
        for (id, r) in &n.rebels {
            if !self.rebels.contains_key(id) {
                out.push(Event::province(RebelsSpawned, r.province));
            }
        }
        for (id, r) in &self.rebels {
            if r.fighting && !n.rebels.contains_key(id) {
                out.push(Event::province(RebelsDefeated, r.province));
            }
        }
        for (id, u) in &self.units {
            if u.land
                && (u.battle != 0 || u.retreat)
                && !n.units.contains_key(id)
                && !u.members.is_empty()
                && u.members.iter().all(|id| !n.regiments.contains_key(id))
            {
                out.push(Event::country(ArmyDestroyed, u.owner));
            }
            if !u.land && u.battle != 0 {
                for ship in &u.members {
                    if !n.regiments.contains_key(ship) {
                        out.push(Event::country(ShipSunk, u.owner));
                    }
                }
            }
        }
        let mut completed = BTreeMap::new();
        for (&id, port) in before {
            if port.ships.is_empty() {
                continue;
            }
            let Some(now) = after.get(&id) else { continue };
            for &builder in &port.ships {
                let count = |p: &Land| p.ships.iter().filter(|&&c| c == builder).count();
                completed.insert((id, builder.0), count(port).saturating_sub(count(now)));
            }
        }
        for fleet in n.units.values().filter(|u| !u.land) {
            if let Some(count) = completed.get_mut(&(fleet.location, fleet.owner.0)) {
                for ship in &fleet.members {
                    if *count > 0 && !self.regiments.contains_key(ship) {
                        *count -= 1;
                        out.push(Event::country(ShipCompleted, fleet.owner));
                    }
                }
            }
        }
        let mut started = BTreeSet::new();
        let mut besieged = BTreeSet::new();
        let mut abandoned = BTreeSet::new();
        for old in self.units.values() {
            if old.siege != 0 && !n.sieges.contains(&old.siege) && abandoned.insert(old.siege) {
                if let (Some(a), Some(b)) = (before.get(&old.location), after.get(&old.location)) {
                    if a.controller == b.controller {
                        out.push(Event::province(SiegeAbandoned, old.location).from(old.owner));
                    }
                }
            }
        }
        for (id, now) in &n.units {
            let country = |a| Event::country(a, now.owner);
            let local = |a| Event::province(a, now.location).from(now.owner);
            if now.land && now.battle != 0 && !self.battles.contains(&now.battle) && started.insert(now.battle) {
                out.push(local(BattleStarted));
            }
            if now.siege != 0 && !self.sieges.contains(&now.siege) && besieged.insert(now.siege) {
                out.push(local(SiegeStarted));
            }
            let old = self.units.get(id);
            if old.and_then(|u| u.leader) != now.leader {
                if old.is_some_and(|u| u.leader.is_some()) {
                    out.push(country(LeaderUnassigned));
                }
                if now.leader.is_some() {
                    out.push(country(LeaderAssigned));
                }
            }
            if !now.land {
                continue;
            }
            if now.battle != 0 && old.is_none_or(|u| u.battle != now.battle) {
                out.push(local(ArmyJoinedBattle));
            }
            let Some(old) = old else {
                out.push(country(ArmyCreated));
                continue;
            };
            if now.battle != 0 && old.battle == now.battle && old.phase != now.phase && started.insert(now.battle) {
                out.push(local(BattlePhaseChanged));
            }
            if now.siege != 0 && old.siege == now.siege && besieged.insert(now.siege) {
                if old.siege_phase != now.siege_phase {
                    out.push(local(SiegePhase));
                }
                if !old.breached && now.breached {
                    out.push(local(FortBreached));
                }
                if old.assault && !now.assault {
                    out.push(local(AssaultFailed));
                }
            }
            if old.battle != 0 && old.battle != now.battle {
                out.push(Event::province(ArmyLeftBattle, old.location).from(old.owner));
            }
            if old.location != now.location {
                out.push(Event::province(ArmyLeaveProvince, old.location).from(old.owner));
                out.push(local(ArmyEnterProvince));
                if !now.route {
                    out.push(local(ArmyArrived));
                }
            }
            for (a, b, start, end) in [
                (old.aboard, now.aboard, ArmyEmbarked, ArmyDisembarked),
                (old.exiled, now.exiled, ArmyExiled, ArmyReturnedFromExile),
                (old.retreat, now.retreat, ArmyRetreatStarted, ArmyRetreatEnded),
            ] {
                if a != b {
                    out.push(country(if b { start } else { end }));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn armies_share_one_battle_but_join_individually() {
        let mut now = Forces::default();
        for i in 1..=3 {
            now.units.insert(i, UnitState { land: true, battle: 5, location: 99, ..UnitState::default() });
        }
        now.battles.insert(5);
        let mut events = Vec::new();
        let land = BTreeMap::new();
        Forces::default().compare(&now, &land, &land, &mut events);
        assert_eq!(events.iter().filter(|e| e.action == BattleStarted).count(), 1);
        assert_eq!(events.iter().filter(|e| e.action == ArmyJoinedBattle).count(), 3);
        events.clear();
        now.compare(&now, &land, &land, &mut events);
        assert!(events.is_empty());
    }
    #[test]
    fn an_unled_army_only_reports_real_leader_transitions() {
        let mut old = Forces::default();
        let mut events = Vec::new();
        let land = BTreeMap::new();
        for leader in [None, Some(17), None] {
            let mut now = Forces::default();
            now.units.insert(1, UnitState { land: true, leader, ..UnitState::default() });
            old.compare(&now, &land, &land, &mut events);
            old = now;
        }
        assert_eq!(events.iter().map(|e| e.action).collect::<Vec<_>>(), [ArmyCreated, LeaderAssigned, LeaderUnassigned]);
    }

    #[test]
    fn only_an_army_lost_in_combat_or_retreat_counts_as_defeated() {
        let mut old = Forces::default();
        old.rebels.insert(1, RebelArmy { province: 149, fighting: true });
        old.rebels.insert(2, RebelArmy { province: 317, fighting: false });
        let mut events = Vec::new();
        let land = BTreeMap::new();
        Forces::default().compare(&old, &land, &land, &mut events);
        old.compare(&old, &land, &land, &mut events);
        old.compare(&Forces::default(), &land, &land, &mut events);
        assert_eq!(events, [Event::province(RebelsSpawned, 149), Event::province(RebelsSpawned, 317), Event::province(RebelsDefeated, 149)]);
    }

    #[test]
    fn ship_completion_requires_a_new_ship_and_a_matching_port_order() {
        let owner = Tag(1);
        let mut now = Forces::default();
        now.units.insert(1, UnitState { location: 148, owner, members: vec![1, 2], ..UnitState::default() });
        let port = |province, builder| {
            let mut state = Land::default();
            state.ships.push(builder);
            BTreeMap::from([(province, state)])
        };
        let after = BTreeMap::from([(148, Land::default()), (317, Land::default())]);
        let mut events = Vec::new();
        let empty = Forces::default();
        empty.compare(&empty, &port(148, owner), &after, &mut events);
        empty.compare(&now, &port(317, owner), &after, &mut events);
        empty.compare(&now, &port(148, Tag(2)), &after, &mut events);
        assert!(events.is_empty());
        empty.compare(&now, &port(148, owner), &after, &mut events);
        assert_eq!(events, [Event::country(ShipCompleted, owner)]);
    }

    #[test]
    fn ships_captured_in_battle_do_not_sink() {
        let mut old = Forces::default();
        old.units.insert(1, UnitState { battle: 7, members: vec![5, 6], ..UnitState::default() });
        let mut now = Forces::default();
        now.regiments.insert(6, Tag(2));
        let mut events = Vec::new();
        old.compare(&now, &BTreeMap::new(), &BTreeMap::new(), &mut events);
        assert_eq!(events, [Event::country(ShipSunk, Tag::default())]);
    }
}
