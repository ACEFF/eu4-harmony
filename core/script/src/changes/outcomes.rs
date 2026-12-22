//! Use the game operation as the lifetime of a check. A command can
//! identify the target, but only a verified change queues an event.
//! Store no native object in the campaign queue.
use super::*;
use crate::catalogue::Action;
use eu4_harmony_core_world::{self as world, commands::Written};
use eu4_harmony_remote::CountryTag;

mod court;
mod military;
mod provinces;
mod trade;
mod treaties;

type Check = Box<dyn FnOnce(&Memory, usize) -> Option<Event>>;

pub(super) fn verify(call: &mut Call, check: impl FnOnce(&Memory, usize) -> Option<Event> + 'static) {
    let check: Check = Box::new(check);
    call.set_state(Box::into_raw(Box::new(check)) as usize);
}

pub(super) fn finish(call: &mut Call) {
    let ptr = call.state() as *mut Check;
    if ptr.is_null() {
        return;
    }
    call.set_state(0);
    // SAFETY: verify hands exactly one check to the paired observer.
    // Drop its captured state even when the game unwinds.
    let check = unsafe { *Box::from_raw(ptr) };
    if let Some(result) = call.result() {
        if let Some(event) = check(&call.memory(), result) {
            monitor::observe(event);
        }
    }
}

fn written(m: &Memory, address: usize) -> Option<Written> {
    Written::parse(&world::commands::text(m, address).ok()?).ok()
}

fn tag(m: &Memory, c: &Written, path: &[&str]) -> Option<Tag> {
    let name = CountryTag(c.field(path)?.as_bytes().try_into().ok()?);
    world::country_named(m, &world::world_context_any(m).ok()?, name).ok()
}

fn country(m: &Memory, t: Tag) -> Option<Country> {
    world::country(m, &world::world_context_any(m).ok()?, t).ok()
}

fn province(m: &Memory, id: u32) -> Option<Province> {
    if id == 0 {
        return None;
    }
    world::province_array(m, World::current(m).ok()??).ok()?.get(id as usize)
}

pub(super) fn points() -> Vec<Point> {
    [court::points(), military::points(), provinces::points(), trade::points(), treaties::points()].into_iter().flatten().collect()
}
