use super::*;
use world::Province;

#[derive(Default)]
pub(super) struct Land {
    looted: i32,
    center: usize,
    blockaded: bool,
    pub ships: Vec<Tag>,
    owner: Tag,
    pub controller: Tag,
    fort: bool,
    mothballed: bool,
    institutions: Vec<i32>,
    cores: Vec<Tag>,
    claims: Vec<Tag>,
    discovery: Vec<u32>,
    modifiers: Modifiers,
}
impl Land {
    pub fn read(m: &Memory, p: Province, e: &Enabled, living: &[Tag]) -> GResult<Self> {
        let mut s = Self::default();
        if e.has(BlockadeStarted) || e.has(BlockadeEnded) {
            s.blockaded = p.hidden(m)? & BLOCKADED != 0;
        }
        if e.has(ShipCompleted) {
            for project in p.constructions().read(m, 4096)? {
                if project.kind(m)? != MILITARY_CONSTRUCTION {
                    continue;
                }
                // The first three military unit kinds are infantry, cavalry and artillery.
                let Some(unit) = UnitType::from_addr(project.makes(m)?) else { continue };
                if unit.is_class(m, classes::UNIT_TYPE)? && (3..Country::UNIT_KINDS as i32).contains(&unit.kind(m)?) {
                    s.ships.push(project.country(m)?);
                }
            }
        }
        if e.has(ProvinceLooted) {
            s.looted = m.i32(p.addr() + LAST_LOOTED)?;
        }
        if e.has(CenterOfReformationCreated) || e.has(CenterOfReformationRemoved) {
            s.center = m.ptr(p.addr() + CENTER)?;
        }
        if e.reads(Source::Control) || e.has(SiegeAbandoned) {
            s.controller = p.controller(m)?;
            s.owner = p.owner(m)?;
        }
        if e.has(FortMothballed) || e.has(FortActivated) {
            s.mothballed = p.is_mothballed(m)?;
            s.fort = p.fort_level(m)? > 0 || s.mothballed;
        }
        if e.has(InstitutionPresent) {
            s.institutions = p.institutions().read(m, 1024)?;
        }
        if e.has(CoreLost) {
            s.cores = p.cores().read(m, MOST)?;
        }
        if e.has(ClaimGained) || e.has(ClaimLost) {
            s.claims = p.claims().read(m, MOST)?;
        }
        if e.has(ProvinceDiscovered) {
            let bits = p.discovered_by(m)?;
            if bits != 0 {
                let last = living.iter().map(|t| t.index() as usize / 32).max().unwrap_or(0);
                for i in 0..=last {
                    s.discovery.push(m.u32(bits + 4 * i)?);
                }
            }
        }
        if e.reads(Source::ProvinceModifiers) {
            s.modifiers = Modifiers::read(m, p.named_modifiers().read(m, MOST)?)?;
        }
        Ok(s)
    }
    pub fn refresh_control(&mut self, m: &Memory, p: Province, id: u32, out: &mut Vec<Event>) -> GResult<()> {
        let now = Self { owner: p.owner(m)?, controller: p.controller(m)?, ..Self::default() };
        self.control(&now, id, out);
        self.owner = now.owner;
        self.controller = now.controller;
        Ok(())
    }
    fn control(&self, n: &Self, id: u32, out: &mut Vec<Event>) {
        let province = |a| Event::province(a, id);
        if self.controller != n.controller {
            let mut control = |a| out.push(province(a).from(self.controller));
            control(ProvinceControllerChanged);
            if is_rebel(n.controller) {
                control(RebelsOccupyProvince);
                return;
            }
            if self.owner == n.owner && n.owner.normal() {
                if n.controller == n.owner {
                    control(ProvinceLiberated);
                } else if n.controller.normal() {
                    if self.controller == self.owner {
                        control(ProvinceOccupied);
                    } else if self.controller.normal() && !is_rebel(self.controller) {
                        control(OccupationTransferred);
                    }
                }
            }
        }
    }
    pub fn compare(&self, n: &Self, id: u32, date: i32, living: &[Tag], out: &mut Vec<Event>) {
        let province = |a| Event::province(a, id);
        if n.looted > self.looted && n.looted > 0x29c77f8 {
            out.push(province(ProvinceLooted));
        }
        if self.center != n.center {
            if self.center != 0 {
                out.push(province(CenterOfReformationRemoved));
            }
            if n.center != 0 {
                out.push(province(CenterOfReformationCreated));
            }
        }
        if n.blockaded != self.blockaded {
            out.push(province(if n.blockaded { BlockadeStarted } else { BlockadeEnded }));
        }
        self.control(n, id, out);
        if self.fort && n.fort && self.mothballed != n.mothballed {
            out.push(province(if n.mothballed { FortMothballed } else { FortActivated }));
        }
        for (&before, &now) in self.institutions.iter().zip(&n.institutions) {
            if before < 100_000 && now >= 100_000 {
                out.push(province(InstitutionPresent));
            }
        }
        for (before, after, a) in [(&self.cores, &n.cores, CoreLost), (&self.claims, &n.claims, ClaimLost), (&n.claims, &self.claims, ClaimGained)] {
            for &t in before {
                if t.normal() && !after.contains(&t) {
                    out.push(province(a).from(t));
                }
            }
        }
        if self.discovery != n.discovery {
            for &t in living {
                let i = t.index() as usize;
                if let (Some(old), Some(now)) = (self.discovery.get(i / 32), n.discovery.get(i / 32)) {
                    if (!old & now) >> (i % 32) & 1 != 0 {
                        out.push(province(ProvinceDiscovered).from(t));
                    }
                }
            }
        }
        self.modifiers.compare(&n.modifiers, date, &mut |a| out.push(province(a)), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(index: u64) -> Tag {
        Tag(1 << 56 | index << 32)
    }
    #[test]
    fn rebels_are_a_special_country_and_do_not_count_as_foreign_occupiers() {
        let rebels = Tag(u64::from_le_bytes([b'R', b'E', b'B', 0, 0, 0, 0, 1]));
        let province = |controller| Land { owner: tag(1), controller, ..Land::default() };
        let mut events = Vec::new();
        province(tag(1)).control(&province(rebels), 149, &mut events);
        province(rebels).control(&province(rebels), 149, &mut events);
        assert_eq!(events, [Event::province(ProvinceControllerChanged, 149).from(tag(1)), Event::province(RebelsOccupyProvince, 149).from(tag(1)),]);
        assert!(!is_rebel(tag(7)));
    }

    #[test]
    fn a_change_of_owner_does_not_count_as_occupation() {
        let province = |owner, controller| Land { owner: tag(owner), controller: tag(controller), ..Land::default() };
        let mut events = Vec::new();
        province(1, 1).control(&province(2, 2), 149, &mut events);
        assert_eq!(events, [Event::province(ProvinceControllerChanged, 149).from(tag(1))]);
        for (old, new, kind) in [(1, 2, ProvinceOccupied), (2, 3, OccupationTransferred), (3, 1, ProvinceLiberated)] {
            events.clear();
            province(1, old).control(&province(1, new), 149, &mut events);
            assert_eq!(events, [Event::province(ProvinceControllerChanged, 149).from(tag(old)), Event::province(kind, 149).from(tag(old))]);
        }
    }
}
