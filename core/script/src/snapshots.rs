//! Compare stable identities in game order. Object addresses used for
//! equality are never dereferenced in a later frame.
use crate::{
    catalogue::{Action::*, Source},
    monitor::{Enabled, Event},
};
use eu4_harmony_core_native::{
    containers,
    layout::PtrCArray,
    memory::Memory,
    objects::{campaign::classes, CountryDiplomacy, OpinionModifier, UnitType, War},
};
use eu4_harmony_core_world::{self as world, Country, GResult, Tag, World};
use std::collections::{BTreeMap, BTreeSet};
mod countries;
mod provinces;
mod units;
use countries::{Conflict, Nation};
use provinces::Land;
use units::Forces;

#[derive(Default)]
pub(crate) struct OrderHistory {
    pub peace: Vec<(Tag, Tag)>,
    pub changed_advisors: BTreeSet<[u8; 3]>,
    pub dismissed: BTreeSet<u32>,
}

// Rebel armies and occupied provinces carry the special country's tag.
// The tag kind used by rebel factions does not identify that country.
pub(super) fn is_rebel(tag: Tag) -> bool {
    tag.valid() && tag.letters() == *b"REB"
}

const MOST: usize = 32768;
#[derive(Default)]
pub(crate) struct Snapshot {
    host: Option<Tag>,
    discovering: Vec<Tag>,
    institutions: Vec<i32>,
    nations: BTreeMap<i16, Nation>,
    conflicts: Vec<Conflict>,
    land: BTreeMap<u32, Land>,
    forces: Forces,
    pub orders: OrderHistory,
}
impl Snapshot {
    pub fn regiment_owner(&self, id: u64) -> Option<Tag> {
        self.forces.regiment_owner(id)
    }
    pub fn army_owner(&self, id: u64) -> Option<Tag> {
        self.forces.army_owner(id)
    }
    pub fn read(m: &Memory, w: &World, e: &Enabled, living: &[Tag]) -> GResult<Self> {
        let mut s = Self { host: living.first().copied(), ..Self::default() };
        if e.has(ProvinceDiscovered) {
            s.discovering = living.to_vec();
        }
        if e.has(InstitutionSpawned) {
            s.institutions = w.world.institutions().read(m, 1024)?;
        }
        if e.reads(Source::Wars) {
            s.conflicts = Conflict::read(m, w)?;
        }
        let nations = [Source::Politics, Source::Truces, Source::Spies, Source::Trade, Source::Opinions].into_iter().any(|a| e.reads(a));
        let forces =
            e.reads(Source::Units) || e.reads(Source::Locations) || [ArmySplit, ArmyMerged, ArmyDisbanded, RegimentDisbanded].into_iter().any(|a| e.has(a));
        if nations || forces {
            for &t in living {
                let c = world::country(m, w, t)?;
                if nations {
                    s.nations.insert(t.index(), Nation::read(m, c, t, e, living)?);
                }
                if forces {
                    s.forces.read(m, c, t, e)?;
                }
            }
        }
        if [Source::Land, Source::Cores, Source::Discovery].into_iter().any(|a| e.reads(a)) || e.has(SiegeAbandoned) || e.has(ShipCompleted) {
            let provinces = world::province_array(m, w.world)?;
            for i in 0..provinces.count {
                let Some(p) = provinces.get(i) else { continue };
                if e.has(RebelsSpawned) || e.has(RebelsDefeated) {
                    s.forces.rebels(m, p)?;
                }
                let id = p.id(m)?;
                if id > 0 {
                    s.land.insert(id as u32, Land::read(m, p, e, living)?);
                }
            }
        }
        Ok(s)
    }
    pub fn compare(&self, new: &Self, date: i32, out: &mut Vec<Event>) {
        if let Some(host) = new.host {
            for (&a, &b) in self.institutions.iter().zip(&new.institutions) {
                if a == 0 && b != 0 {
                    out.push(Event::country(InstitutionSpawned, host));
                }
            }
        }
        for (id, now) in &new.nations {
            if let Some(old) = self.nations.get(id).filter(|v| v.tag == now.tag) {
                old.compare(now, date, &self.orders, out);
            }
        }
        for old in &self.conflicts {
            old.compare(&new.conflicts, &self.orders, out);
        }
        for (&id, now) in &new.land {
            if let Some(old) = self.land.get(&id) {
                old.compare(now, id, &new.discovering, out);
            }
        }
        self.forces.compare(&new.forces, &self.land, &new.land, out);
    }
}

// Only field battles advance the serialized phase. Siege rolls are observed directly.
const PHASE: usize = 0x40;
const BREACH: usize = 0x60;
const ASSAULT: usize = 0x74;
const PERSONALITIES: usize = 0x80;
const BLOCKADE_SHIFT: usize = 6;
const BLOCKADED: u8 = 1 << BLOCKADE_SHIFT;
const MILITARY_CONSTRUCTION: u32 = 0x28c8;

const TRUCE: usize = 0x45;
const SPY_DATE: usize = 0x40;
pub(super) fn points() -> Vec<eu4_harmony_core_native::points::Point> {
    use eu4_harmony_core_native::points::Point;
    vec![
        Point::keep(0xc42012usize, "0f b6 84 0a 58 09 00 00 c0 e8 06 24 01", "blockaded port flag").uses(&[world::Province::HIDDEN, BLOCKADE_SHIFT]),
        Point::keep_bytes(
            0x20856f8usize,
            &[MILITARY_CONSTRUCTION.to_le_bytes().as_slice(), b"military_construction\0"].concat(),
            "military construction token",
        ),
        Point::keep(0xa4a97cusize, "48 8b 86 88 00 00 00 48 2b 86 80 00 00 00 48 83 f8 08", "personality pointers").uses(&[PERSONALITIES]),
        Point::keep(0xa66d35usize, "41 0f b6 46 45 a8 01 74 4c ba 8c 32 00 00", "relation truce flag").uses(&[TRUCE]),
        Point::keep(0x22a496usize, "8b 5f 40 ba 1b 29 00 00", "battle phase").uses(&[PHASE]),
        Point::keep(0x23c659usize, "8b 5e 60 ba 2a 29 00 00", "siege breach").uses(&[BREACH]),
        Point::keep(0x23c79fusize, "80 7e 74 00 74 75 ba 2c 29 00 00", "siege assault underway").uses(&[ASSAULT]),
        Point::keep(0xa66bcausize, "41 81 7e 40 f8 77 9c 02 49 8d 4e 40", "last spy discovery date").uses(&[SPY_DATE]),
    ]
}
