//! Successful changes to country institutions and personnel.
use super::*;
use eu4_harmony_core_native::{memory::hooked_memory, objects::EstateEntry};

const LEAGUE: usize = 0x628;
const COMPLETED: usize = 0x9998;
const SET_SIZE: usize = 0x10;
const POLICIES: usize = 0x140;
const LISTS: usize = 0x10;
// At 0x958b02 the game triples the index, doubles it, then scales by eight.
const STRIDE: usize = 6 * size_of::<usize>();
const DEFINITION: usize = 0x10;
const PROMOTING_COUNTRY: isize = 0xf0;
const CATEGORY: usize = 0x10;

fn league(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let addr = call.arg(0) + LEAGUE;
    let member = Tag(call.arg(1) as u64);
    let contains = move |m: &Memory| -> Option<bool> {
        let entries = containers::entries(m, addr, 8, containers::MOST).ok()?;
        Some(entries.into_iter().any(|p| m.u64(p).ok() == Some(member.0)))
    };
    if member.normal() && contains(&call.memory()) == Some(false) {
        verify(call, move |m, _| contains(m)?.then(|| Event::country(ReligiousLeagueJoined, member)));
    }
}

fn mission(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let m = call.memory();
    // The same set implementation serves unrelated databases. Restrict
    // observation to the mission reward and scripted completion paths.
    if ![0x8d7cd6usize, 0x6b9476].into_iter().any(|rva| call.caller() == m.at(rva)) {
        return;
    }
    let set = call.arg(0);
    let Some(c) = set.checked_sub(COMPLETED).and_then(Country::from_addr) else { return };
    let (Ok(owner), Ok(n)) = (c.tag(&m), m.ptr(set + SET_SIZE)) else { return };
    verify(call, move |m, _| (m.ptr(set + SET_SIZE).ok()? > n).then(|| Event::country(MissionCompleted, owner)));
}

fn privilege(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let Some(entry) = EstateEntry::from_addr(call.arg(0)) else { return };
    let key = call.arg(1);
    let owner = Tag(call.arg(2) as u64);
    if !owner.normal() || key == 0 {
        return;
    }
    let has = move |m: &Memory| Some(entry.granted().ptr_values(m, containers::MOST).ok()?.contains(&key));
    let Some(old) = has(&call.memory()) else { return };
    verify(call, move |m, _| {
        let now = has(m)?;
        (old != now).then(|| Event::country(if now { EstatePrivilegeGranted } else { EstatePrivilegeRevoked }, owner))
    });
}

fn policy(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let lists = call.arg(0);
    let key = call.arg(1);
    let Some(c) = lists.checked_sub(POLICIES).and_then(Country::from_addr) else { return };
    let Ok(owner) = c.tag(&call.memory()) else { return };
    let has = move |m: &Memory| -> Option<bool> {
        for i in 0..3 {
            let base = lists + LISTS + i * STRIDE - containers::ARRAY_DATA;
            for item in containers::array(m, base, containers::MOST).ok()? {
                if m.ptr(item + DEFINITION).ok()? == key {
                    return Some(true);
                }
            }
        }
        Some(false)
    };
    let Some(old) = has(&call.memory()) else { return };
    verify(call, move |m, _| {
        let now = has(m)?;
        (old != now).then(|| Event::country(if now { PolicyEnacted } else { PolicyRemoved }, owner))
    });
}

// Both writes are inline. The game already resolved the advisor ID and
// the paying country. The notification must follow the skill increment.
eu4_harmony_core_native::mid_hook! {
    PROMOTED(ctx) -> Done = 0x1c68ff => {
        // SAFETY: replay the epilogue's restore of the saved register.
        ctx.rbx = unsafe { *(ctx.stack_addr(0x1f8) as *const usize) };
        if monitor::watches(Source::Court) {
            if let Ok(owner) = hooked_memory().u64(ctx.frame_addr(PROMOTING_COUNTRY)).map(Tag) {
                monitor::observe(Event::country(AdvisorPromoted,owner));
            }
        }
        Exit::Done
    }
}

// The treasury credit and clamped corruption store have both run. A mod
// can change the corruption cost without changing the debasement itself.
eu4_harmony_core_native::mid_hook! {
    DEBASED(ctx) -> Done = 0x5d4d94 => {
        // SAFETY: restore the local pointer used to update the cooldown.
        ctx.rax = unsafe { *(ctx.frame_addr(0x180) as *const usize) };
        if monitor::watches(Source::Court) {
            if let Some(owner) = Country::from_addr(ctx.rsi).and_then(|c| c.tag(&hooked_memory()).ok()) {
                monitor::observe(Event::country(CurrencyDebased,owner));
            }
        }
        Exit::Done
    }
}

fn abdicate(call: &mut Call) {
    let m = call.memory();
    if !monitor::watches(Source::Court) || call.caller() != m.at(0x2bc942usize) {
        return;
    }
    let Some(c) = Country::from_addr(call.arg(0)) else { return };
    let (Ok(owner), Ok(Some(old))) = (c.tag(&m), c.ruler(&m)) else { return };
    verify(call, move |m, _| (c.ruler(m).ok()?.map(|r| r.addr()) != Some(old.addr())).then(|| Event::country(Abdication, owner)));
}
fn factions(m: &Memory, c: Country) -> Option<BTreeMap<u64, i32>> {
    c.rebel_factions().read(m, containers::MOST).ok()?.into_iter().map(|r| Some((r.id(m).ok()?, r.progress(m).ok()?))).collect()
}

fn spending(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let m = call.memory();
    let Ok(kind) = m.i32(call.arg(0) + CATEGORY) else { return };
    if !matches!(kind, 15 | 21) {
        return;
    }
    let t = Tag(call.arg(1) as u64);
    let Some(c) = country(&m, t) else { return };
    if kind == 15 {
        let Ok(old) = c.inflation(&m) else { return };
        verify(call, move |m, _| (c.inflation(m).ok()? < old).then(|| Event::country(InflationReduced, t)));
    } else {
        let Some(old) = factions(&m, c) else { return };
        verify(call, move |m, _| {
            let now = factions(m, c)?;
            old.iter().any(|(k, v)| now.get(k).is_some_and(|n| n < v)).then(|| Event::country(HarshTreatment, t))
        });
    }
}

fn effect(address: usize, a: Action) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let m = hooked_memory();
    if let Some(owner) = written(&m, address).and_then(|c| tag(&m, &c, &["scope", "country"])) {
        monitor::observe(Event::country(a, owner));
    }
}

// Only reached after running the decision effect. Missing decisions
// return without ever reaching this continuation.
const DECISIONS: usize = 0x1d48;
eu4_harmony_core_native::mid_hook! {
    DECIDED(ctx) -> Done = 0x48a222 => {
        // SAFETY: replay the load of the world's decision list.
        ctx.rdx = unsafe { *((ctx.rcx + DECISIONS) as *const usize) };
        effect(ctx.r15, DecisionTaken);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    ACCEPTED(ctx) -> Done = 0xaa9ab3 => {
        // SAFETY: restore the local list after the faction's effects.
        ctx.rbx = unsafe { *(ctx.stack_addr(0x50) as *const usize) };
        effect(ctx.r13, RebelDemandsAccepted);
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0xa7f34dusize, "48 81 c1 28 06 00 00", "league member vector").uses(&[LEAGUE]),
        Point::observe(0xa7f340usize, "48 89 54 24 10 53 48 83 ec 20 48 8b d9 48 81 c1", "add country to religious league", 2, Some(league), Some(finish)),
        Point::keep(0x8d7cc2usize, "48 81 c1 98 99 00 00", "completed mission set").uses(&[COMPLETED]),
        Point::keep(0x8d7cd1usize, "e8 fa 1d b5 ff", "register a mission after its reward"),
        Point::keep(0x6b945eusize, "48 81 c1 98 99 00 00", "script completion set").uses(&[COMPLETED]),
        Point::keep(0x6b9471usize, "e8 5a 06 d7 ff", "script marks a mission complete"),
        Point::keep(0x429d5cusize, "48 89 45 10", "store new set size").uses(&[SET_SIZE]),
        Point::observe(0x429ad0usize, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "insert completed mission", 3, Some(mission), Some(finish)),
        Point::keep(0x48a211usize, "ff 50 78", "apply a decision effect"),
        Point::mid_hook(0x48a21busize, "48 8b 91 48 1d 00 00", "decision effect returned", &DECIDED).uses(&[DECISIONS]),
        Point::keep(0xaa9aa9usize, "e8 62 97 ff ff", "accept faction demands"),
        Point::mid_hook(0xaa9aaeusize, "48 8b 5c 24 50", "faction demands took effect", &ACCEPTED),
        Point::observe(0x71fb10usize, "4c 89 44 24 18 48 89 54 24 10 55 53 56 57 41 54", "grant estate privilege", 3, Some(privilege), Some(finish)),
        Point::observe(0x71ff80usize, "48 89 5c 24 08 48 89 74 24 20 4c 89 44 24 18 55", "remove estate privilege", 3, Some(privilege), Some(finish)),
        Point::keep(0x48a965usize, "48 81 c1 40 01 00 00", "country policies").uses(&[POLICIES]),
        Point::keep(0x958b20usize, "4e 8b 5c d9 10", "active policy lists").uses(&[LISTS]),
        Point::keep(0x958b02usize, "4c 8d 1c 40 4d 03 db 45 33 e4 45 8b c4 4e 8d 34 d9 4d 63 56 1c", "index a policy category by six pointer widths"),
        Point::keep(0x958b38usize, "48 39 73 10", "policy definition in active record").uses(&[DEFINITION]),
        Point::observe(0x958780usize, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55", "activate policy", 2, Some(policy), Some(finish)),
        Point::observe(0x958ad0usize, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c", "deactivate policy", 2, Some(policy), Some(finish)),
        Point::keep(0x1c658busize, "4c 89 9d f0 00 00 00", "save the promoting country").uses(&[PROMOTING_COUNTRY as usize]),
        Point::keep(0x1c68f4usize, "ff 40 40", "increment the resolved advisor's skill"),
        Point::mid_hook(0x1c68f7usize, "48 8b 9c 24 f8 01 00 00", "advisor skill increased", &PROMOTED),
        Point::keep(0x2bc93dusize, "e8 2e e8 04 00", "abdication calls ruler replacement"),
        Point::observe(0x30b170usize, "88 54 24 10 55 53 56 57 41 54 41 55 41 56 41 57", "replace ruler by abdication", 2, Some(abdicate), Some(finish)),
        Point::keep(0x5d4d87usize, "89 8e d0 0e 00 00", "commit debasement corruption"),
        Point::mid_hook(0x5d4d8dusize, "48 8b 85 80 01 00 00", "currency debased", &DEBASED),
        Point::keep(0x94f1b1usize, "4c 63 46 10", "power spending category").uses(&[CATEGORY]),
        Point::observe(0x94f140usize, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 30 48", "apply power spending", 2, Some(spending), Some(finish)),
    ]
}
