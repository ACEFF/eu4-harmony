//! Compare stable identities in game order. Object addresses used for
//! equality are never dereferenced in a later frame.
use crate::{
    catalogue::{
        Action::{self, *},
        Source,
    },
    monitor::{Enabled, Event},
};
use eu4_harmony_core_native::{
    containers,
    layout::PtrCArray,
    memory::Memory,
    objects::{campaign::classes, CountryDiplomacy, IdeaGroup, NamedModifier, OpinionModifier, UnitType, War},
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
fn is_rebel(tag: Tag) -> bool {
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
    // A paused game can change control and undo it before the next day.
    // Revisit just the owner and controller when an input or command ran.
    pub fn refresh_control(&mut self, m: &Memory, w: &World, out: &mut Vec<Event>) -> GResult<()> {
        let provinces = world::province_array(m, w.world)?;
        for i in 0..provinces.count {
            let Some(p) = provinces.get(i) else { continue };
            let id = p.id(m)? as u32;
            if let Some(previous) = self.land.get_mut(&id) {
                previous.refresh_control(m, p, id, out)?;
            }
        }
        Ok(())
    }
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
        let nations = [Source::Politics, Source::Truces, Source::Spies, Source::Trade, Source::Relations, Source::CountryModifiers, Source::Opinions]
            .into_iter()
            .any(|a| e.reads(a));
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
        if [Source::Land, Source::Control, Source::Claims, Source::ProvinceModifiers, Source::Discovery].into_iter().any(|a| e.reads(a))
            || e.has(SiegeAbandoned)
            || e.has(ShipCompleted)
        {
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
                old.compare(now, id, date, &new.discovering, out);
            }
        }
        self.forces.compare(&new.forces, &self.land, &new.land, out);
    }
}

#[derive(Default)]
struct Modifiers(BTreeMap<String, Vec<Option<i32>>>);
impl Modifiers {
    fn read(m: &Memory, items: Vec<NamedModifier>) -> GResult<Self> {
        let mut result = Self::default();
        for item in items {
            let Some(set) = item.set(m)? else { continue };
            let expiry = item.expires(m)?;
            let finite = expiry > NamedModifier::NEVER && !item.permanent(m)?;
            result.0.entry(set.name().key(m)?).or_default().push(finite.then_some(expiry));
        }
        Ok(result)
    }
    fn compare(&self, new: &Self, date: i32, emit: &mut impl FnMut(Action), province: bool) {
        let (added, removed, expired, refreshed) = if province {
            (ProvinceModifierAdded, ProvinceModifierRemoved, ProvinceModifierExpired, ProvinceModifierRefreshed)
        } else {
            (CountryModifierAdded, CountryModifierRemoved, CountryModifierExpired, CountryModifierRefreshed)
        };
        for (key, before) in &self.0 {
            let mut remaining = new.0.get(key).cloned().unwrap_or_default();
            let mut gone = Vec::new();
            for expiry in before {
                if let Some(i) = remaining.iter().position(|x| x == expiry) {
                    remaining.swap_remove(i);
                } else {
                    gone.push(expiry);
                }
            }
            for &end in gone {
                emit(if remaining.pop().is_some() {
                    refreshed
                } else if end.is_some_and(|d| d <= date) {
                    expired
                } else {
                    removed
                });
            }
            for _ in remaining {
                emit(added);
            }
        }
        for (k, v) in &new.0 {
            if !self.0.contains_key(k) {
                for _ in v {
                    emit(added);
                }
            }
        }
    }
}

// The combat writers serialize the phase under the same token on land and
// in sieges. The latter also records breach strength and assault status.
const PHASE: usize = 0x40;
const BREACH: usize = 0x60;
const ASSAULT: usize = 0x74;
const ACTIVE_DISASTERS: usize = 0xc98;
const PROGRESS: usize = 0xcb0;
const PERSONALITIES: usize = 0x80;
const BLOCKADE_SHIFT: usize = 6;
const BLOCKADED: u8 = 1 << BLOCKADE_SHIFT;
const MILITARY_CONSTRUCTION: u32 = 0x28c8;
const COALITION_TARGET: usize = 0x18f8;

const LAST_LOOTED: usize = 0x8cc;
const CENTER: usize = 0x840;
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
        Point::keep(0x2ddf7cusize, "49 8d 8f f8 18 00 00 e8 38 a6 db ff", "country writer checks the coalition target").uses(&[COALITION_TARGET]),
        Point::keep(0x2dfc73usize, "49 8d 8f 98 0c 00 00 e8 91 a3 db ff", "country active disasters").uses(&[ACTIVE_DISASTERS]),
        Point::keep(0x2dfcd0usize, "4d 8d b7 b0 0c 00 00", "country disaster progress vector").uses(&[PROGRESS]),
        Point::keep(0x42152busize, "41 03 00 49 83 c0 04", "sum disaster progress entries"),
        Point::keep(0xa4a97cusize, "48 8b 86 88 00 00 00 48 2b 86 80 00 00 00 48 83 f8 08", "personality pointers").uses(&[PERSONALITIES]),
        Point::keep(0x9d8c34usize, "49 8d 8f cc 08 00 00 81 39 f8 77 9c 02", "province last looted date").uses(&[LAST_LOOTED]),
        Point::keep(0x132f335usize, "4c 8b be 40 08 00 00", "local reformation center").uses(&[CENTER]),
        Point::keep(0xa66d35usize, "41 0f b6 46 45 a8 01 74 4c ba 8c 32 00 00", "relation truce flag").uses(&[TRUCE]),
        Point::keep(0x22a496usize, "8b 5f 40 ba 1b 29 00 00", "battle phase").uses(&[PHASE]),
        Point::keep(0x23c4f2usize, "8b 5e 40 ba 1b 29 00 00", "siege phase").uses(&[PHASE]),
        Point::keep(0x23c659usize, "8b 5e 60 ba 2a 29 00 00", "siege breach").uses(&[BREACH]),
        Point::keep(0x23c79fusize, "80 7e 74 00 74 75 ba 2c 29 00 00", "siege assault underway").uses(&[ASSAULT]),
        Point::keep(0xa66bcausize, "41 81 7e 40 f8 77 9c 02 49 8d 4e 40", "last spy discovery date").uses(&[SPY_DATE]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_modifiers_match_unchanged_expiries_before_refresh() {
        let old = Modifiers(BTreeMap::from([("bonus".into(), vec![Some(10), Some(20)]), ("permanent".into(), vec![None])]));
        let now = Modifiers(BTreeMap::from([("bonus".into(), vec![Some(20), Some(40)])]));
        let mut events = Vec::new();
        old.compare(&now, 9, &mut |a| events.push(a), false);
        assert_eq!(events, [CountryModifierRefreshed, CountryModifierRemoved]);
        events.clear();
        now.compare(&Modifiers::default(), 30, &mut |a| events.push(a), true);
        assert_eq!(events, [ProvinceModifierExpired, ProvinceModifierRemoved]);
    }
}
