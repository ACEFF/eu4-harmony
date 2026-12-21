use super::*;
use world::Province;

#[derive(Default)]
pub(super) struct Land {
    blockaded: bool,
    pub ships: Vec<Tag>,
    pub controller: Tag,
    institutions: Vec<i32>,
    cores: Vec<Tag>,
    discovery: Vec<u32>,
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
        if e.has(SiegeAbandoned) {
            s.controller = p.controller(m)?;
        }
        if e.has(InstitutionPresent) {
            s.institutions = p.institutions().read(m, 1024)?;
        }
        if e.has(CoreLost) {
            s.cores = p.cores().read(m, MOST)?;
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
        Ok(s)
    }
    pub fn compare(&self, n: &Self, id: u32, living: &[Tag], out: &mut Vec<Event>) {
        let province = |a| Event::province(a, id);
        if n.blockaded != self.blockaded {
            out.push(province(if n.blockaded { BlockadeStarted } else { BlockadeEnded }));
        }
        for (&before, &now) in self.institutions.iter().zip(&n.institutions) {
            if before < 100_000 && now >= 100_000 {
                out.push(province(InstitutionPresent));
            }
        }
        for &t in &self.cores {
            if t.normal() && !n.cores.contains(&t) {
                out.push(province(CoreLost).from(t));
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
    }
}
