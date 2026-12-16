//! Offers (GLOSSARY): what other countries proposed to the player that waits
//! for an answer, read from the diplomacy dialogs the game holds for the
//! player, and answered as the player does, with the dialog's accept or
//! decline button. The evidence is in docs/game/diplomacy/questions-and-offers.md.
use super::{map_manager, Ctx, GResult, Session, Status};
use eu4_harmony_core_native::containers;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    gui::{classes as gui_classes, functions as gui_functions},
    DiplomacyDialog, DiplomaticAction, GuiDialog, GuiElement, GuiTextBox, GuiWindow, InGameIdler, MessageIcon,
};
use eu4_harmony_remote::{
    offers::{args, Offer},
    CountryTag, Date,
};

/// The offers waiting for the player's answer, those shown as icons first.
pub fn offers(Session { m, ctx, .. }: Session) -> GResult<Vec<Offer>> {
    listed(m, &ctx)?.iter().map(|h| read(m, h)).collect()
}

/// Accepts an offer, as its dialog's accept button does ([`answer`]).
pub fn accept(session: Session, args::Accept { offer }: args::Accept) -> GResult<()> {
    answer(session, offer, true)
}

/// Declines an offer, as its dialog's decline button does ([`answer`]).
pub fn decline(session: Session, args::Decline { offer }: args::Decline) -> GResult<()> {
    answer(session, offer, false)
}

/// Accepts or declines an offer, as the player does with the buttons of its
/// dialog: the game has the answer once this returns, and applies it a
/// moment later; the dialog, or the icon holding it, goes, so the offer is no
/// longer listed.
///
/// First the dialog's own check ([`GuiDialog::VALID`]) is asked, as the game
/// asks it every frame and as soon as the player opens the dialog: when the
/// game no longer takes an answer (the offer was made more than two months
/// ago, or what it offers is no longer possible), the check lets the offer
/// go, mostly declining it, and the answer is refused. An icon does not ask
/// it while it flashes, the last days before it times out, so the player can
/// see an offer the game would decline at once; such an offer is not listed
/// ([`in_time`]).
pub fn answer(Session { m, ctx, .. }: Session, id: u32, accept: bool) -> GResult<()> {
    let Some(w) = held(m, &ctx)?.into_iter().find(|w| w.id == id) else {
        return Err(checks::not_found(id));
    };
    let open = w.dialog.is_valid(m)?;
    if open {
        w.dialog.answer(m, accept)?;
    } else {
        // The check let the offer go: the dialog must not be asked again, as
        // the game asks one not done every frame.
        w.dialog.set_done(m, true)?;
    }
    // An icon whose dialog was answered would stay, and its dialog could be
    // answered again: it goes as when it times out.
    if let Some(icon) = w.icon {
        icon.set_done(m, true)?;
    }
    if !open {
        return super::fail(Status::Rejected, format!("the game no longer takes an answer to offer {id}, and has let it go"));
    }
    Ok(())
}

/// Whether the game still takes an answer, on `today`, to an offer made on
/// `made`: until [`DiplomacyDialog::ANSWER_MONTHS`] after it, as 0x1066b10 decides,
/// the check every diplomacy dialog about an action ends with.
fn in_time(made: i32, today: i32) -> bool {
    Date(made).months_later(DiplomacyDialog::ANSWER_MONTHS as u32).is_none_or(|until| until.0 >= today)
}

/// A diplomacy dialog waiting for the player's answer, and the icon holding
/// it, if it is not open.
struct Held {
    dialog: GuiDialog,
    icon: Option<MessageIcon>,
    action: DiplomaticAction,
    id: u32,
    /// When its action was made.
    made: i32,
}

/// The offers the game still takes an answer to, as [`held`] has them.
fn listed(m: &Memory, ctx: &Ctx) -> GResult<Vec<Held>> {
    Ok(held(m, ctx)?.into_iter().filter(|w| in_time(w.made, ctx.date)).collect())
}

/// The diplomacy dialogs whose actions, made to the player, wait for an
/// answer: those the message icons hold, then those open; also those the
/// game no longer takes an answer to but has not let go yet.
fn held(m: &Memory, ctx: &Ctx) -> GResult<Vec<Held>> {
    let Some(manager) = InGameIdler::from_addr(map_manager(m, ctx)?) else {
        return Err("unexpected map manager".to_string().into());
    };
    let mut dialogs: Vec<(GuiDialog, Option<MessageIcon>)> = Vec::new();
    if let Some(holder) = manager.message_icon_holder(m)? {
        for icon in holder.icons().read(m, containers::MOST)? {
            let dialog = icon.dialog(m)?;
            if !icon.done(m)? {
                if let Some(dialog) = dialog {
                    dialogs.push((dialog, Some(icon)));
                }
            }
        }
    }
    dialogs.extend(manager.open_dialogs().read(m, containers::MOST)?.into_iter().map(|dialog| (dialog, None)));
    let mut out: Vec<Held> = Vec::new();
    for (dialog, icon) in dialogs {
        if dialog.done(m)? {
            continue;
        }
        let Some(diplomacy) = as_action_dialog(m, dialog)? else {
            continue;
        };
        let Some(action) = diplomacy.action(m)? else {
            continue;
        };
        if action.state(m)? != DiplomaticAction::UNANSWERED || action.to(m)?.index() != ctx.player.index() {
            continue;
        }
        let id = action.id(m)?;
        if !out.iter().any(|w| w.id == id) {
            out.push(Held { dialog, icon, action, id, made: action.made(m)? });
        }
    }
    Ok(out)
}

/// Whether the dialog is a diplomacy dialog, by the mark its constructor
/// leaves, about a diplomatic action, by its accept method.
fn as_action_dialog(m: &Memory, dialog: GuiDialog) -> GResult<Option<DiplomacyDialog>> {
    let Some(dip) = DiplomacyDialog::from_addr(dialog.addr()) else {
        return Ok(None);
    };
    let matches = dip.mark(m)? == m.at(gui_classes::CALLBACK)
        && dip.mark_context(m)? == dialog.addr()
        && dip.mark_function(m)? == m.at(gui_functions::DIPLOMACY_POPUP)
        && dialog.vslot(m, GuiDialog::ACCEPT)? == m.at(gui_functions::ACTION_DIALOG_ACCEPT);
    Ok(matches.then_some(dip))
}

fn read(m: &Memory, w: &Held) -> GResult<Offer> {
    let window = w.dialog.window(m)?;
    Ok(Offer {
        id: w.id,
        from: CountryTag(w.action.from(m)?.letters()),
        date: Date(w.made),

        title: text(m, window, "Title")?,
        description: text(m, window, "Description")?,
    })
}

/// The text of the dialog window's text box `name`, as the player sees it;
/// empty when it has none.
fn text(m: &Memory, window: Option<GuiWindow>, name: &str) -> GResult<String> {
    let Some(window) = window else {
        return Err("a dialog window with an unexpected lookup method".to_string().into());
    };
    if window.vslot(m, GuiWindow::FIND_TEXT)? != m.at(gui_functions::FIND_TEXT) {
        return Err("a dialog window with an unexpected lookup method".to_string().into());
    }
    let c = format!("{name}\0");
    let Some(found) = GuiTextBox::from_addr(gui_functions::FIND_TEXT.call(m, [window.addr(), c.as_ptr() as usize])?) else {
        return Ok(String::new());
    };
    // A miss can come back as a shared fallback object: only a text box of
    // this name is it.
    if !found.is_class(m, gui_classes::TEXT_BOX)? || found.vslot(m, GuiElement::NAME)? != m.at(gui_functions::ELEMENT_NAME) {
        return Ok(String::new());
    }
    if game_string::read(m, gui_functions::ELEMENT_NAME.call(m, [found.addr()])?)? != name.as_bytes() {
        return Ok(String::new());
    }
    Ok(found.text().shown(m)?)
}

/// The refusals the framework words itself of an offer.
mod checks {
    use crate::game::{Fail, Status};

    /// The refusal of a number that names no offer waiting.
    pub fn not_found(offer: u32) -> Fail {
        Fail::new(Status::NotFound, format!("no offer {offer}"))
    }
}

/// The group's dependency points: none of its own.
pub fn points() -> Vec<eu4_harmony_core_native::points::Point> {
    Vec::new()
}

crate::catalogue::bind! {
    eu4_harmony_remote::offers: OfferRequest => OfferAnswer;
    List => offers;
    Accept => accept;
    Decline => decline;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{As, Tag};

    /// A date as the game keeps it, at midnight.
    fn date(year: i32, month: u32, day: u32) -> i32 {
        Date::from_ymd(year, month, day).unwrap().0
    }

    /// The game takes an answer up to the day two months on and declines the
    /// offer after it; so an offer is listed until then, and left out after.
    #[test]
    fn an_offer_is_in_time_until_two_months_after_it_was_made() {
        let made = date(1470, 10, 15);
        assert!(in_time(made, made));
        assert!(in_time(made, date(1470, 12, 15)));
        assert!(!in_time(made, date(1470, 12, 16)));
        assert!(in_time(date(1470, 12, 31), date(1471, 2, 28)));
        assert!(!in_time(date(1470, 12, 31), date(1471, 3, 1)));
    }

    use crate::game::{
        buffers::{self, Image, Object},
        Caller, Fail,
    };
    use eu4_harmony_core_native::objects::{campaign::classes, MessageIconHolder, World};
    use std::cell::RefCell;

    /// A dialog the game's own check no longer lets be answered, in a byte
    /// it does not use, read by the check below.
    const STALE: usize = 8;

    thread_local! {
        /// The dialogs answered, each with whether it was accepted.
        static ANSWERED: RefCell<Vec<(usize, bool)>> = const { RefCell::new(Vec::new()) };
    }

    extern "C" fn valid(dialog: usize) -> usize {
        (unsafe { *((dialog + STALE) as *const u8) } == 0).into()
    }

    extern "C" fn accepted(dialog: usize) -> usize {
        ANSWERED.with(|a| a.borrow_mut().push((dialog, true)));
        0
    }

    extern "C" fn declined(dialog: usize) -> usize {
        ANSWERED.with(|a| a.borrow_mut().push((dialog, false)));
        0
    }

    /// Byzantium, to which the Ottomans' offers 7, open in its dialog, and
    /// 8, held by a message icon, wait for an answer, and 9 the game no
    /// longer takes; offer 10 was made to Venice.
    struct Byzantium {
        _image: Image,
        _objects: Vec<Object>,
        session: Session,
        dialogs: Vec<usize>,
        icon: usize,
    }

    fn byzantium() -> Byzantium {
        use crate::fake_game::buffers::{byz, tur};
        let image = Image::new();
        let m = image.memory();
        image.function(gui_functions::ACTION_DIALOG_ACCEPT, accepted as *const ());
        let vtable = Object::new(GuiDialog::VALID + 8)
            .u64(GuiDialog::ACCEPT, m.at(gui_functions::ACTION_DIALOG_ACCEPT) as u64)
            .u64(GuiDialog::DECLINE, declined as *const () as u64)
            .u64(GuiDialog::VALID, valid as *const () as u64);
        let ven = Tag(u64::from_le_bytes(*b"VEN\0\0\0\0\0"));
        let dialog = |id: u32, to: Tag, stale: bool| {
            let action =
                Object::new(DiplomaticAction::ID + 4).u64(DiplomaticAction::FROM, tur().0).u64(DiplomaticAction::TO, to.0).u32(DiplomaticAction::ID, id);
            let dialog = Object::new(DiplomacyDialog::ACTION + 8).u64(0, vtable.at() as u64).u8(STALE, stale.into());
            let at = dialog.at() as u64;
            dialog
                .u64(DiplomacyDialog::MARK, m.at(gui_classes::CALLBACK) as u64)
                .u64(DiplomacyDialog::MARK_CONTEXT, at)
                .u64(DiplomacyDialog::MARK_FUNCTION, m.at(gui_functions::DIPLOMACY_POPUP) as u64)
                .points_to(DiplomacyDialog::ACTION, action)
        };
        let (open, held, stale, elsewhere) = (dialog(7, byz(), false), dialog(8, byz(), false), dialog(9, byz(), true), dialog(10, ven, false));
        let dialogs = vec![open.at(), held.at(), stale.at()];
        let icon = Object::new(MessageIcon::DONE + 8).points_to(MessageIcon::DIALOG, held);
        let icon_at = icon.at();
        let holder = Object::new(MessageIconHolder::ICONS + 0x18).list(MessageIconHolder::ICONS, vec![(icon, false)]);
        let manager = Object::new(InGameIdler::MESSAGE_ICON_HOLDER + 8)
            .u64(0, m.at(classes::MAP_MANAGER) as u64)
            .points_to(InGameIdler::MESSAGE_ICON_HOLDER, holder)
            .list(InGameIdler::OPEN_DIALOGS, vec![(open, false), (stale, false), (elsewhere, false)]);
        let world = Object::new(World::MAP_MANAGER + 8).points_to(World::MAP_MANAGER, manager);
        let country = Object::country(byz(), 0);
        let countries = Object::countries(&[&country]);
        let session = buffers::session(m, world.at(), byz(), country.at(), countries.at(), Caller::Remote(As::Player));
        Byzantium { _image: image, _objects: vec![vtable, world, country, countries], session, dialogs, icon: icon_at }
    }

    fn refused(result: GResult<()>) -> (Status, String) {
        let Err(Fail { status, message }) = result else { panic!("the offer was answered") };
        (status, message)
    }

    #[test]
    fn an_offer_is_answered_with_its_dialog_s_buttons_and_its_icon_goes() {
        let byzantium = byzantium();
        answer(byzantium.session, 7, true).unwrap();
        answer(byzantium.session, 8, false).unwrap();
        assert_eq!(ANSWERED.with(|a| a.take()), [(byzantium.dialogs[0], true), (byzantium.dialogs[1], false)]);
        assert_eq!(unsafe { *((byzantium.icon + MessageIcon::DONE) as *const u8) }, 1);
    }

    #[test]
    fn an_offer_the_game_no_longer_takes_or_not_to_the_player_is_refused() {
        let byzantium = byzantium();
        assert_eq!(refused(answer(byzantium.session, 9, true)), (Status::Rejected, "the game no longer takes an answer to offer 9, and has let it go".into()));
        // The game's check let it go: its dialog is not asked again.
        assert_eq!(unsafe { *((byzantium.dialogs[2] + GuiDialog::DONE) as *const u8) }, 1);
        assert_eq!(refused(answer(byzantium.session, 9, true)), (Status::NotFound, "no offer 9".into()));
        assert_eq!(refused(answer(byzantium.session, 10, true)), (Status::NotFound, "no offer 10".into()));
        assert!(ANSWERED.with(|a| a.take()).is_empty());
    }
}
