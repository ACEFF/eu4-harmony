//! Orders can outlive the units they name. Keep an ID lookup only when
//! a script subscribes to one of those orders. No change is inferred here.
use crate::{catalogue::Action::RegimentDisbanded, monitor::Enabled};
use eu4_harmony_core_native::{memory::Memory, objects::campaign::classes};
use eu4_harmony_core_world::{self as world, GResult, Tag, World};
use std::collections::BTreeMap;

// Rebel armies and occupied provinces carry the special country's tag.
// The tag kind used by rebel factions does not identify that country.
pub(super) fn is_rebel(tag: Tag) -> bool {
    tag.valid() && tag.letters() == *b"REB"
}

#[derive(Default)]
pub(crate) struct Snapshot {
    armies: BTreeMap<u64, Tag>,
    regiments: BTreeMap<u64, Tag>,
}
impl Snapshot {
    pub fn regiment_owner(&self, id: u64) -> Option<Tag> {
        self.regiments.get(&id).copied()
    }
    pub fn army_owner(&self, id: u64) -> Option<Tag> {
        self.armies.get(&id).copied()
    }
    pub fn read(m: &Memory, w: &World, e: &Enabled, living: &[Tag]) -> GResult<Self> {
        let mut s = Self::default();
        for &t in living {
            for u in world::country(m, w, t)?.units().read(m, world::MAX_UNITS)? {
                if u.vtable(m)? != m.at(classes::ARMY) {
                    continue;
                }
                s.armies.insert(u.id(m)?, t);
                if e.has(RegimentDisbanded) {
                    for r in u.regiments().read(m, world::MAX_UNITS)? {
                        let id = u64::from(r.number(m)?) << 32 | u64::from(r.id(m)?);
                        s.regiments.insert(id, t);
                    }
                }
            }
        }
        Ok(s)
    }
}
