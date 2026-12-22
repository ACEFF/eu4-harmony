//! Resolve the selected army before execution. Only look at its owner's
//! roster on return. Disbanded objects may already have been destroyed.
use super::*;
use eu4_harmony_core_native::objects::army_rva::FIND_ID;

#[derive(Debug, PartialEq)]
struct Roster {
    armies: usize,
    selected: Option<usize>,
}
impl Roster {
    fn read(m: &Memory, t: Tag, id: u64) -> Option<Self> {
        let mut s = Self { armies: 0, selected: None };
        for u in country(m, t)?.units().read(m, world::MAX_UNITS).ok()? {
            if u.vtable(m).ok()? == m.at(classes::ARMY) {
                s.armies += 1;
                if u.id(m).ok()? == id {
                    s.selected = Some(u.regiments().read(m, world::MAX_UNITS).ok()?.len());
                }
            }
        }
        Some(s)
    }
    fn confirms(&self, a: Action, new: &Self) -> bool {
        let Some(old) = self.selected else { return false };
        match a {
            ArmySplit => new.armies > self.armies && new.selected.is_some_and(|n| n < old),
            ArmyMerged => new.armies < self.armies && new.selected.is_none_or(|n| n > old),
            ArmyDisbanded => new.selected.is_none(),
            _ => false,
        }
    }
}

fn army(call: &mut Call, a: Action) {
    if !monitor::watches(Source::ArmyResults) {
        return;
    }
    let m = call.memory();
    let Some(c) = written(&m, call.arg(0)) else { return };
    let Some(number) = c.field(&["unit", "id"]).and_then(|n| n.parse::<u32>().ok()) else { return };
    let Some(kind) = c.field(&["unit", "type"]).and_then(|n| n.parse::<u32>().ok()) else { return };
    let id = u64::from(number) << 32 | u64::from(kind);
    let Ok(holder) = FIND_ID.call(&m, [&id as *const u64 as usize]) else { return };
    let Some(u) = holder.checked_sub(Unit::ID_HOLDER).and_then(Unit::from_addr) else { return };
    if u.vtable(&m).ok() != Some(m.at(classes::ARMY)) || u.id(&m).ok() != Some(id) {
        return;
    }
    let Ok(owner) = u.owner(&m) else { return };
    let Some(old) = Roster::read(&m, owner, id) else { return };
    verify(call, move |m, _| old.confirms(a, &Roster::read(m, owner, id)?).then(|| Event::country(a, owner)));
}

fn regiment(call: &mut Call) {
    if !monitor::watches(Source::ArmyResults) {
        return;
    }
    let m = call.memory();
    if call.caller() != m.at(0xd5fc52usize) {
        return;
    }
    let Some(u) = Unit::from_addr(call.arg(0)) else { return };
    if u.vtable(&m).ok() != Some(m.at(classes::ARMY)) {
        return;
    }
    let target = call.arg(1);
    let Ok(owner) = u.owner(&m) else { return };
    let contains = move |m: &Memory| Some(u.regiments().read(m, world::MAX_UNITS).ok()?.iter().any(|r| r.addr() == target));
    if contains(&m) == Some(true) {
        verify(call, move |m, _| (!contains(m)?).then(|| Event::country(RegimentDisbanded, owner)));
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::observe(0xd63b90usize, "48 89 5c 24 10 48 89 6c 24 18 56 57 41 54 41 56", "split an army", 1, Some(|c| army(c, ArmySplit)), Some(finish)),
        Point::observe(0xd60020usize, "40 53 55 56 57 41 54 41 55 41 56 41 57 48 81 ec", "merge armies", 1, Some(|c| army(c, ArmyMerged)), Some(finish)),
        Point::observe(0xd5f1b0usize, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55", "disband a unit", 1, Some(|c| army(c, ArmyDisbanded)), Some(finish)),
        Point::keep(0xd5fc4dusize, "e8 5e fb fd ff", "disband an individual regiment"),
        Point::observe(0xd3f7b0usize, "48 89 5c 24 20 48 89 54 24 10 55 56 57 41 56 41", "detach a regiment from a unit", 2, Some(regiment), Some(finish)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_transfer_alone_is_neither_a_split_nor_a_merge() {
        let old = Roster { armies: 2, selected: Some(6) };
        let mut now = Roster { armies: 2, selected: Some(3) };
        assert!(!old.confirms(ArmySplit, &now));
        now.armies = 3;
        assert!(old.confirms(ArmySplit, &now));
        assert!(now.confirms(ArmyMerged, &old));
        assert!(!now.confirms(ArmyDisbanded, &old));
        assert!(old.confirms(ArmyDisbanded, &Roster { armies: 1, selected: None }));
    }
}
