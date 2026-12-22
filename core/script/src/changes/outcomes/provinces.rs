//! A completion also removes a construction. Only treat a removal
//! inside its cancellation path as a cancellation.
use super::*;

const BUILDING: u32 = 0x28c7;
const MISSIONARY: u32 = 0x28c9;
const CORE: u32 = 0x2dfd;
const CULTURE: u32 = 0x2dfe;
const AUTONOMY: usize = 0x428;
const TRADE_PORT: usize = 0x14d0;

fn start(kind: u32) -> Option<Action> {
    Some(match kind {
        BUILDING => BuildingStarted,
        MISSIONARY => ConversionStarted,
        CORE => CoreStarted,
        CULTURE => CultureConversionStarted,
        _ => return None,
    })
}

struct Projects {
    id: u32,
    entries: BTreeMap<usize, u32>,
}
impl Watch for Projects {
    const SOURCE: Source = Source::Projects;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let p = Province::from_addr(address)?;
        let id = p.id(m).ok()?.try_into().ok()?;
        let mut entries = BTreeMap::new();
        for item in p.constructions().read(m, containers::MOST).ok()? {
            entries.insert(item.addr(), item.kind(m).ok()?);
        }
        Some(Self { id, entries })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        for (key, kind) in now.entries {
            if !self.entries.contains_key(&key) {
                if let Some(a) = start(kind) {
                    emit(Event::province(a, self.id));
                }
            }
        }
    }
}

fn target(call: &Call, source: Source) -> Option<(Province, u32)> {
    if !monitor::watches(source) {
        return None;
    }
    let m = call.memory();
    let c = written(&m, call.arg(0))?;
    let id = c.field(&["province"]).or_else(|| c.field(&["location"]))?.parse().ok()?;
    Some((province(&m, id)?, id))
}

fn cancel(call: &mut Call, kind: u32, action: Action) {
    let Some((p, id)) = target(call, Source::Projects) else { return };
    let Some(before) = Projects::read(&call.memory(), p.addr()) else { return };
    if !before.entries.values().any(|&k| k == kind) {
        return;
    }
    verify(call, move |m, _| {
        let now = Projects::read(m, p.addr())?;
        before.entries.iter().any(|(key, &k)| k == kind && !now.entries.contains_key(key)).then(|| Event::province(action, id))
    });
}

fn demolish(call: &mut Call) {
    if !monitor::watches(Source::Projects) {
        return;
    }
    let m = call.memory();
    // The upgrade path clears a slot as well. Only the province's
    // removal routine calls the slot setter from this site.
    if call.caller() != m.at(0xa04a06usize) {
        return;
    }
    let Some(p) = call.arg(0).checked_sub(Province::BUILDINGS).and_then(Province::from_addr) else { return };
    let Some(building) = eu4_harmony_core_native::objects::Building::from_addr(call.arg(1)) else { return };
    let (Ok(id), Ok(index)) = (p.id(&m), building.index(&m)) else { return };
    if id <= 0 || index <= 0 {
        return;
    }
    let current = move |m: &Memory| {
        let slots = p.buildings().read(m, containers::MOST).ok()?;
        let slot = slots.get(index as usize)?;
        Some(slot.building(m).ok()?.map(|b| b.addr()))
    };
    if current(&m) == Some(Some(building.addr())) {
        verify(call, move |m, _| (current(m)? != Some(building.addr())).then(|| Event::province(BuildingDestroyed, id as u32)));
    }
}

#[derive(Default, PartialEq, Debug)]
struct Area {
    state: bool,
    edict: Option<usize>,
}
impl Area {
    fn read(m: &Memory, p: Province) -> Option<Self> {
        let Some(s) = p.state(m).ok()? else { return Some(Self::default()) };
        let edict = match s.edict(m).ok()? {
            Some(e) => Some(e.definition(m).ok()??.addr()),
            None => None,
        };
        Some(Self { state: true, edict })
    }
    fn change(&self, new: &Self) -> Option<Action> {
        if self.state != new.state {
            return Some(if new.state { StateCreated } else { StateRemoved });
        }
        (self.edict != new.edict).then_some(if new.edict.is_some() { EdictEnacted } else { EdictRemoved })
    }
}
fn area(call: &mut Call) {
    let Some((p, id)) = target(call, Source::Administration) else { return };
    let Some(old) = Area::read(&call.memory(), p) else { return };
    verify(call, move |m, _| Some(Event::province(old.change(&Area::read(m, p)?)?, id)));
}

struct Autonomy {
    id: u32,
    value: i32,
}
impl Watch for Autonomy {
    const SOURCE: Source = Source::Administration;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        Some(Self { id: Province::from_addr(address)?.id(m).ok()?.try_into().ok()?, value: m.i32(address + AUTONOMY).ok()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.value != now.value {
            emit(Event::province(if self.value < now.value { AutonomyIncreased } else { AutonomyDecreased }, self.id));
        }
    }
}
struct Port(i32);
impl Watch for Port {
    const SOURCE: Source = Source::Administration;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        Some(Self(m.i32(address + TRADE_PORT).ok()?))
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if now.0 > 0 && now.0 != self.0 {
            emit(Event::province(MainTradePortChanged, now.0 as u32));
        }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        setter::<Projects>(0xa1a010usize, "48 89 5c 24 10 48 89 6c 24 18 56 57 41 56 48 83", "attach construction to province", 4),
        Point::observe(
            0x2715c0usize,
            "40 53 48 83 ec 20 48 8b d9 e8 a2 06 00 00 4c 8b",
            "cancel building construction",
            1,
            Some(|c| cancel(c, BUILDING, BuildingCancelled)),
            Some(finish),
        ),
        Point::observe(
            0x274000usize,
            "48 89 74 24 10 57 48 83 ec 20 48 63 41 58 48 8b",
            "cancel core construction",
            1,
            Some(|c| cancel(c, CORE, CoreCancelled)),
            Some(finish),
        ),
        Point::observe(
            0x273e80usize,
            "48 89 74 24 10 57 48 83 ec 20 48 63 41 58 48 8b",
            "cancel culture conversion",
            1,
            Some(|c| cancel(c, CULTURE, CultureConversionCancelled)),
            Some(finish),
        ),
        Point::observe(
            0xaaa710usize,
            "48 89 5c 24 10 48 89 6c 24 18 56 57 41 54 41 56",
            "recall a missionary",
            1,
            Some(|c| cancel(c, MISSIONARY, ConversionCancelled)),
            Some(finish),
        ),
        Point::keep(0xa049ceusize, "48 81 c1 b0 03 00 00", "building slots on the province").uses(&[Province::BUILDINGS]),
        Point::keep(0xa04a01usize, "e8 5a a9 7e ff", "clear a building during demolition"),
        Point::observe(0x1ef360usize, "48 83 ec 28 4c 8b 01 48 8b 41 08 44 8b 4a 14 49", "clear a building slot", 2, Some(demolish), Some(finish)),
        Point::observe(0x5dc380usize, "40 53 48 83 ec 20 48 63 41 50 4c 69 c0 10 2e 00", "create a state", 1, Some(area), Some(finish)),
        Point::observe(0x5dc600usize, "40 53 48 83 ec 20 48 63 41 50 41 b0 01 48 69 d8", "abandon a state", 1, Some(area), Some(finish)),
        Point::observe(0x2bd1c0usize, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57", "change state edict", 1, Some(area), Some(finish)),
        Point::keep(0xa1a66ausize, "44 89 91 28 04 00 00", "write stored autonomy").uses(&[AUTONOMY]),
        setter::<Autonomy>(0xa1a630usize, "40 56 41 57 48 83 ec 28 44 8b 12 45 0f b6 f8 48", "set local autonomy", 5),
        Point::keep(0x3052bfusize, "89 91 d0 14 00 00", "write trade port").uses(&[TRADE_PORT]),
        setter::<Port>(0x305290usize, "48 89 5c 24 18 89 54 24 10 55 56 57 41 54 41 55", "change trade port", 4),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_state_with_an_edict_still_only_reports_its_removal() {
        let a = Area { state: true, edict: Some(1) };
        assert_eq!(a.change(&a), None);
        assert_eq!(a.change(&Area::default()), Some(StateRemoved));
        assert_eq!(a.change(&Area { state: true, edict: None }), Some(EdictRemoved));
    }
    #[test]
    fn finishing_or_reinserting_a_project_is_not_a_start() {
        let old = Projects { id: 1, entries: [(7, CORE), (8, BUILDING)].into() };
        let new = Projects { id: 1, entries: [(8, BUILDING), (9, MISSIONARY)].into() };
        let mut events = Vec::new();
        old.report(new, |e| events.push(e.action));
        assert_eq!(events, [ConversionStarted]);
    }
}
