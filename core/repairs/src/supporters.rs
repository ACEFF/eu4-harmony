//! What a subject relation's end walks, in vanilla too: the subject's list
//! of the countries it shares a support of independence with, which the walk
//! frees under itself (docs/game/diplomacy/dependency-teardown.md).
//!
//! As the relation ends (`0xa61900`), the game walks the subject's
//! `support_independence` list and ends each of those supports, and after
//! each it refreshes the subject's diplomatic caches (`0x93fe30`), which
//! deletes every node of that very list and builds it again. The walk then
//! takes the next node from the one it stood on, which is freed: while the
//! heap leaves that block alone the walk goes on as before; once the refresh
//! has given it to another list, the walk goes on into that list, and a
//! country there that supports nothing of the subject's crashes the game.
//!
//! So while the walk goes on, a refresh of its subject on its thread waits,
//! and the walk's end does it once: the list stays whole under the walk, and
//! the caches end as the game's last refresh in the walk leaves them. Every
//! other refresh, and every other thread's, is the game's.
use super::LettingGo;
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::{
    objects::Country,
    points::{Function, Point},
};
use std::cell::RefCell;

/// `(country, source label)`: a country's refresh of its diplomatic caches,
/// its lists of allies, neighbors, supporters and the like cleared and built
/// again from its relations; the label (`file.cpp:line`) is only logged.
const REFRESH: usize = 0x93fe30;
/// In the subject relation's end `0xa61900`, once it knows the walk is asked
/// for: `mov rbx, [rsi + 0x19a0]; test rbx, rbx; je`, the subject's list
/// (`rsi`, the country) and the jump past the walk when it is empty; the
/// walk's first node; the subject's refresh in the walk; where the walk takes
/// the next node; where it is over; and what follows it.
const WALK: usize = 0xa6196d;
const WALK_FIRST: usize = 0xa6197d;
const SUBJECT_REFRESHED: usize = 0xa61a0a;
const WALK_NEXT: usize = 0xa61ace;
const WALKED: usize = 0xa61b15;
const PAST_WALK: usize = 0xa61b1d;

type Refresh = unsafe extern "C" fn(usize, usize);
static ORIGINAL_REFRESH: Function<Refresh> = Function::new();

/// The repair as the world reset sees it ([`super::REPAIRS`]): it counts
/// nothing.
pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::replace(
            REFRESH,
            "48 89 5c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 8d ac 24 10 fe ff ff",
            "country's diplomatic caches refreshed",
            refresh as Refresh,
            &ORIGINAL_REFRESH,
        ),
        Point::mid_hook(WALK, "48 8b 9e a0 19 00 00 48 85 db 0f 84 a0 01 00 00", "subject relation's end walks the supporters", &WALK_HOOK)
            .uses(&[Country::SUPPORT_INDEPENDENCE]),
        Point::keep(WALK_FIRST, "0f 1f 00 48 8b 03", "subject relation's end at the first supporter"),
        // `mov rax, [r14 + 0x18]` the subject, `lea rdx, [relation.cpp:1248]`,
        // `call 0x93fe30`: the refresh that frees the list.
        Point::keep(
            SUBJECT_REFRESHED,
            "48 8b 15 bf be 8d 01 49 8b 46 18 48 c1 e8 20 48 0f bf c8 48 8b 82 18 01 00 00 48 8d 15 4d bc 27 01 48 8b 0c c8 e8 fc e3 ed ff",
            "subject refreshed in the walk",
        ),
        Point::keep(WALK_NEXT, "48 8b 43 10 48 8b d8 48 85 c0 74 3b", "subject relation's end takes the next supporter"),
        Point::mid_hook(WALKED, "44 0f b6 bd f8 00 00 00", "subject relation's end past the supporters", &WALKED_HOOK),
    ]
}

/// A walk going on: its subject, the countries in its list as the walk
/// began, and the label of the subject's refresh that waits for its end, 0
/// while none does.
struct Walk {
    subject: Country,
    listed: String,
    waiting: usize,
}

/// Per-thread stack of in-progress `support_independence` walks, deferring
/// refreshes for any walked subject until its walk finishes.
#[derive(Default)]
struct WalkStack {
    walks: Vec<Walk>,
}

impl WalkStack {
    fn begin(&mut self, subject: Country, listed: String) {
        self.walks.push(Walk { subject, listed, waiting: 0 });
    }

    /// Returns `true` if `country` is currently being walked and its refresh
    /// was deferred (retaining `label`), `false` if it should run immediately.
    fn defer_refresh(&mut self, country: Country, label: usize) -> bool {
        match self.walks.iter_mut().rev().find(|walk| walk.subject == country) {
            Some(walk) => {
                walk.waiting = label;
                true
            }
            None => false,
        }
    }

    fn end(&mut self) -> Option<Walk> {
        self.walks.pop()
    }
}

thread_local! {
    /// The walks going on on this thread, the innermost last.
    static WALKS: RefCell<WalkStack> = const { RefCell::new(WalkStack { walks: Vec::new() }) };
}

/// A refresh of a country: put off while a walk of that country goes on on
/// this thread, the game's otherwise.
#[called_by_game]
unsafe extern "C" fn refresh(country: usize, label: usize) {
    let waits = Country::from_addr(country).is_some_and(|c| WALKS.with(|walks| walks.borrow_mut().defer_refresh(c, label)));
    if !waits {
        unsafe { ORIGINAL_REFRESH.get()(country, label) };
    }
}

/// The walk of `subject`'s supporters begins. With the developer build's
/// test switch `game-ends-dependencies` its refreshes are the game's, and
/// with the heap census's quarantine on, what the walk frees is kept and
/// filled, so that a walk reading the freed list fails there at once.
fn walk_begins(subject: Country) {
    LettingGo::begin("subject relation's end");
    let listed = listed(subject);
    if game_ends_dependencies() {
        log!("repair: off (game-ends-dependencies): a subject relation's end walks {}'s list ({listed}) as the game does", tag(subject));
    } else {
        WALKS.with(|walks| walks.borrow_mut().begin(subject, listed));
    }
}

/// The walk is over: the subject's refresh that waited is done.
fn walk_ended() {
    LettingGo::end();
    if game_ends_dependencies() {
        return;
    }
    let Some(walk) = WALKS.with(|walks| walks.borrow_mut().end()) else { return };
    log!(
        "repair: a subject relation's end walked {}'s list ({}){}",
        tag(walk.subject),
        walk.listed,
        if walk.waiting != 0 { "; its refresh waited for the walk's end" } else { "" }
    );
    if walk.waiting != 0 {
        unsafe { refresh(walk.subject.addr(), walk.waiting) };
    }
}

/// A country's tag, from its three letters.
fn tag(country: Country) -> String {
    let m = eu4_harmony_core_native::hooked_memory();
    match country.tag(&m) {
        Ok(tag) => String::from_utf8_lossy(&tag.0.to_le_bytes()[..3]).into_owned(),
        Err(_) => "?".into(),
    }
}

/// The tags in a country's `support_independence` list, the first 32.
fn listed(country: Country) -> String {
    let m = eu4_harmony_core_native::hooked_memory();
    let mut tags = Vec::new();
    let mut node = country.support_independence().head(&m).unwrap_or(0);
    while node != 0 && tags.len() < 32 {
        let Ok(tag) = m.u64(node) else { break };
        tags.push(String::from_utf8_lossy(&tag.to_le_bytes()[..3]).into_owned());
        node = m.ptr(node + 0x10).unwrap_or(0);
    }
    tags.join(" ")
}

/// A developer build's test switch `game-ends-dependencies`: a subject
/// relation's end is the game's own, so that the defect can be tried.
fn game_ends_dependencies() -> bool {
    super::config().game_ends_dependencies
}

mid_hook! {
    /// Replaces the start of the walk: the list's first node, and the walk
    /// marked when there is one.
    WALK_HOOK(ctx) -> Empty = PAST_WALK, First = WALK_FIRST => {
        let Some(subject) = Country::from_addr(ctx.rsi) else {
            ctx.rbx = 0;
            return Exit::Empty;
        };
        let head = unsafe { *(subject.support_independence().addr() as *const usize) };
        ctx.rbx = head;
        if head == 0 {
            return Exit::Empty;
        }
        walk_begins(subject);
        Exit::First
    }
}

mid_hook! {
    /// Replaces the first instruction past the walk, `movzx r15d, byte ptr
    /// [rbp + 0xf8]`: the walk ended first.
    WALKED_HOOK(ctx) -> Done = PAST_WALK => {
        walk_ended();
        let flag = unsafe { *(ctx.frame_addr(0xf8) as *const u8) };
        ctx.set_r15d(u32::from(flag));
        Exit::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_stack_defers_subject_refreshes_across_nested_walks_and_passes_other_countries_through() {
        let mut stack = WalkStack::default();
        let a = Country::from_addr(0x100).unwrap();
        let b = Country::from_addr(0x200).unwrap();
        let c = Country::from_addr(0x300).unwrap();
        assert!(!stack.defer_refresh(a, 1), "no walk active");

        // Outer walk on subject A, nested walk on subject B.
        stack.begin(a, "FRA CAS".into());
        assert!(!stack.defer_refresh(c, 99), "unrelated country refreshes immediately");
        assert!(stack.defer_refresh(a, 10));
        assert!(stack.defer_refresh(a, 11), "later label replaces earlier pending refresh");

        stack.begin(b, "HAB".into());
        assert!(stack.defer_refresh(b, 20));
        assert!(stack.defer_refresh(a, 12), "outer subject remains deferred during inner walk");

        // Ending inner walk on B emits only B's pending refresh; ending outer walk emits A's latest label.
        let inner = stack.end().unwrap();
        assert_eq!((inner.subject, inner.waiting), (b, 20));
        assert!(!stack.defer_refresh(b, 21), "inner subject is no longer walked");

        let outer = stack.end().unwrap();
        assert_eq!((outer.subject, outer.waiting), (a, 12));
        assert!(!stack.defer_refresh(a, 13));

        // Nested walk on the same subject holds refresh until the outermost walk finishes.
        stack.begin(a, "FRA".into());
        stack.begin(a, "FRA".into());
        assert!(stack.defer_refresh(a, 30));
        let inner_same = stack.end().unwrap();
        assert_eq!((inner_same.subject, inner_same.waiting), (a, 30));
        // Re-feeding inner's waiting refresh while outer is still active defers it onto outer!
        assert!(stack.defer_refresh(inner_same.subject, inner_same.waiting));
        let outer_same = stack.end().unwrap();
        assert_eq!((outer_same.subject, outer_same.waiting), (a, 30));
    }
}
