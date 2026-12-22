//! Identify personnel changes at the operation itself. A voluntary
//! dismissal suppresses only its own removal, even on a busy day.
use super::*;
use eu4_harmony_core_native::{memory::hooked_memory, objects::campaign::functions};
use eu4_harmony_core_world as world;

const PERSONALITIES: usize = 0x80;

struct Leaders {
    tag: Tag,
    ids: Vec<u32>,
}

impl Watch for Leaders {
    const SOURCE: Source = Source::Politics;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let country = Country::from_addr(address)?;
        let tag = country.tag(m).ok()?;
        if !tag.normal() || is_rebel(tag) {
            return None;
        }
        let leaders = country.leaders().read(m, containers::MOST).ok()?;
        Some(Self { tag, ids: leaders.into_iter().map(|l| l.number(m).ok()).collect::<Option<_>>()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        for id in self.ids {
            if !now.ids.contains(&id) {
                emit(Event::country(LeaderDied, self.tag));
            }
        }
    }
}

fn leader(call: &mut Call) {
    if call.caller() != call.memory().at(0x86d8bdusize) {
        before::<Leaders>(call);
    }
}

struct Seats {
    tag: Tag,
    advisors: Vec<usize>,
}

impl Watch for Seats {
    const SOURCE: Source = Source::Politics;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let country = Country::from_addr(address)?;
        let mut advisors = Vec::new();
        for slot in 0..3 {
            let a = m.ptr(address + Country::ADVISOR_SEATS + slot * 8).ok()?;
            if a != 0 && m.vslot(a, Country::ADVISOR_REAL).ok()? == m.at(functions::YES) {
                advisors.push(a);
            }
        }
        Some(Self { tag: country.tag(m).ok()?, advisors })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        for id in self.advisors {
            if !now.advisors.contains(&id) {
                emit(Event::country(AdvisorDied, self.tag));
            }
        }
    }
}

fn advisor(call: &mut Call) {
    let m = call.memory();
    if ![0x1c5757usize, 0x1c57f6].into_iter().any(|rva| call.caller() == m.at(rva)) {
        before::<Seats>(call);
    }
}

// Resolve the owner only for a new concrete personality. A person may
// belong to multiple crowns. Vacant slots and consorts do not count.
fn gained(m: &Memory, person: usize, trait_ptr: usize) -> Option<()> {
    if trait_ptr == 0 || !monitor::watches(Source::Traits) {
        return None;
    }
    if containers::pointers(m, person + PERSONALITIES, 1024).ok()?.contains(&trait_ptr) {
        return None;
    }
    let w = world::world_context_any(m).ok()?;
    for tag in world::countries(m, &w).ok()? {
        if !tag.normal() {
            continue;
        }
        let Ok(c) = world::country(m, &w, tag) else { continue };
        if c.ruler(m).ok().flatten().is_some_and(|r| r.addr() == person) {
            monitor::observe(Event::country(RulerTraitGained, tag));
        } else if c.heir(m).ok().flatten().is_some_and(|r| r.addr() == person) {
            monitor::observe(Event::country(HeirTraitGained, tag));
        }
    }
    Some(())
}

fn add(call: &mut Call) {
    gained(&call.memory(), call.arg(0), call.arg(1));
}

eu4_harmony_core_native::mid_hook! {
    FILL(ctx) -> Done = 0x2b8c12 => {
        gained(&hooked_memory(), ctx.rbx, ctx.rsi);
        // SAFETY: the command checked the index against the vector length.
        // Replay its store and take the unconditional jump over the append.
        unsafe {
            *((ctx.rcx + ctx.rbp * 8) as *mut usize) = ctx.rsi;
        }
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0xa4a97cusize, "48 8b 86 88 00 00 00 48 2b 86 80 00 00 00 48 83 f8 08", "personality pointers").uses(&[PERSONALITIES]),
        Point::observe(0xa4f890usize, "48 89 5c 24 20 48 89 54 24 10 55 56 57 41 56 41", "add a personality", 2, Some(add), None),
        Point::keep(0x2b8c12usize, "48 8b 0d 8f 74 08 02", "resume after filling a personality slot"),
        Point::mid_hook(0x2b8c01usize, "48 89 34 e9 eb 0b", "fill a personality slot", &FILL),
        Point::keep(0x86d8b8usize, "e8 f3 98 a9 ff", "voluntarily dismiss a leader"),
        Point::observe(0x3071b0usize, "48 89 5c 24 20 48 89 54 24 10 55 56 57 48 83 ec", "remove a leader", 2, Some(leader), Some(after::<Leaders>)),
        Point::keep(0x1c5752usize, "e8 39 11 19 00", "clear an advisor by order"),
        Point::keep(0x1c57f1usize, "e8 9a 10 19 00", "replace an advisor by order"),
        Point::observe(0x356890usize, "48 89 5c 24 08 48 89 74 24 18 55 57 41 54 41 56", "remove an advisor", 3, Some(advisor), Some(after::<Seats>)),
        setter::<Seats>(0x356c00, "48 89 5c 24 08 55 56 57 41 54 41 55 41 56 41 57", "clear occupied advisor seats", 1),
    ]
}
