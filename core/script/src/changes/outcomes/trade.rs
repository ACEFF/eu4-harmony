//! Merchant assignment and travel are distinct from arrival.
use super::*;
use world::envoys::{self, Kind, HAS_MERCHANT, MISSION, MISSION_NODE};
const POLICY: usize = 0xb0;
const TRAVEL: usize = 0x98;
const RETURNING: i32 = 2;

fn missions(m: &Memory, t: Tag) -> Option<Vec<usize>> {
    let mut nodes = Vec::new();
    for e in envoys::all(m, country(m, t)?.addr(), Kind::Merchant).ok()? {
        let task = m.ptr(e + MISSION).ok()?;
        if task != 0 && m.i32(task + TRAVEL).ok()? != RETURNING {
            let node = m.ptr(task + MISSION_NODE).ok()?;
            if node != 0 {
                nodes.push(node);
            }
        }
    }
    Some(nodes)
}
fn assignment(call: &mut Call, sent: bool) {
    if !monitor::watches(Source::Commerce) {
        return;
    }
    let m = call.memory();
    let Some(t) = written(&m, call.arg(0)).and_then(|c| tag(&m, &c, &["country"])) else { return };
    let Some(old) = missions(&m, t) else { return };
    verify(call, move |m, _| {
        let now = missions(m, t)?;
        let (before, after, a) = if sent { (&old, &now, MerchantSent) } else { (&now, &old, MerchantRecalled) };
        after.iter().any(|k| !before.contains(k)).then(|| Event::country(a, t))
    });
}

fn select(call: &mut Call) {
    if !monitor::watches(Source::Commerce) {
        return;
    }
    let m = call.memory();
    // Arrival and automatic node updates use the same setter to
    // initialize a default. Only count an explicit policy selection.
    if call.caller() != m.at(0xc2681usize) {
        return;
    }
    let entry = call.arg(0);
    let Ok(owner) = m.u64(entry + super::super::economy::TRADER).map(Tag) else { return };
    let Ok(old) = m.ptr(entry + POLICY) else { return };
    if !owner.normal() || m.u8(entry + HAS_MERCHANT).ok() != Some(1) {
        return;
    }
    verify(call, move |m, _| {
        let new = m.ptr(entry + POLICY).ok()?;
        (new != 0 && new != old).then(|| Event::country(TradePolicyChanged, owner))
    });
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x25c9c4usize, "89 af 98 00 00 00", "store merchant travel phase").uses(&[TRAVEL]),
        Point::keep(0xc267cusize, "e8 ef b4 a9 00", "apply selected trade policy"),
        Point::keep(0xb5dbd3usize, "48 8b 8b b0 00 00 00", "active merchant policy").uses(&[POLICY]),
        Point::observe(0xb5db70usize, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57", "replace a node trade policy", 3, Some(select), Some(finish)),
        Point::observe(0x274180usize, "48 89 5c 24 10 48 89 74 24 18 57 48 83 ec 20 48", "dispatch a merchant", 1, Some(|c| assignment(c, true)), Some(finish)),
        Point::observe(0x274870usize, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48", "recall a merchant", 1, Some(|c| assignment(c, false)), Some(finish)),
    ]
}
