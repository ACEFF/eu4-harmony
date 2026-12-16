//! What of the session's interface the game never lets go, which vanilla
//! never meets, as it restarts instead: the popups its message windows
//! hold, let go before an in-process return takes the interface down, and
//! what the map manager's destructor leaves, let go as it goes. The returns
//! it is gone after pass for what its interface may show until then
//! ([`super::waiting`]).
use super::teardown::{self, InFlight};
use super::LettingGo;
use eu4_harmony_core_native::{
    containers,
    hooks::Call,
    layout::NativeObject,
    memory::Memory,
    objects::{campaign::classes, GuiWindow, InGameIdler, MessageWindow, World},
    points::{GameFunction, Point},
};
use std::sync::atomic::{AtomicUsize, Ordering};

/// `(map manager)`: the map manager's destructor, which its deleting
/// destructor (its vtable's first slot) calls as the application's idler
/// switch lets it go.
const MAP_MANAGER_DESTRUCTOR: usize = 0x80b570;
/// `(message icon holder)`: empties it of its icons.
const EMPTY_MESSAGE_ICONS: GameFunction<1> = GameFunction::at(0xdffca0);
/// `(message icon holder)`: its destructor, which the idler switch calls
/// before it frees it.
const MESSAGE_ICON_HOLDER_DESTRUCTOR: GameFunction<1> = GameFunction::at(0xdf5180);
/// `(map manager)`: the build of its interface, which an in-game load calls
/// again.
const INTERFACE_BUILD: usize = 0x81af10;
/// `(message window, free)`: `CMessageInterfaceListItem` scalar deleting
/// destructor (`vtable 0x1d6b528`, slot `+0x0`). Clicking a message icon
/// (`0x123ffb0`) moves its `CMessagePopup*` at `+0x130` to `map_manager + 0x78`
/// (`POPUPS`) and zeroes `+0x130`, but expiry (`0x8147f5`), right-click
/// dismissal (`0x1240020`), and in-game loads leave `+0x130` non-null and
/// `0x123ff50` never deletes it — leaking the entire popup GUI subtree (with
/// child elements left `shown == 1`) into process-lifetime `CGui + 0x110`.
const MESSAGE_WINDOW_DESTRUCTOR: usize = 0x123ff50;
/// `CMessagePopup` vtable RVA (`0x8c1fcb`).
const MESSAGE_POPUP_CLASS: usize = 0x1cc1df8;
/// Owning `CInGameIdler` (`map_manager`) stored on `CMessagePopup` (`0x10a0607`).
const POPUP_IDLER: usize = 0x10;
/// `CMessageType*` stored on `CMessagePopup` (`0x8cc1ec`).
const POPUP_MESSAGE_TYPE: usize = 0x1c8;
/// Message popup kind `i32` on `CMessageType` (`0x8cc1f3`): kinds `3..=6`
/// (`NewColony*`, `NewColonialCountryPopup`, `NewClientVassalPopup`,
/// `NameHeirDialog`) post rename/name-heir commands in `~CMessagePopup`; kind
/// `1` (`EndOfLandCombatPopup`) hides the shared 3D combat preview entities.
const MESSAGE_TYPE_KIND: usize = 0x58;
const LAND_COMBAT_POPUP_KIND: i32 = 1;
const COMMAND_POSTING_POPUP_KINDS: std::ops::RangeInclusive<i32> = 3..=6;

static RECLAIMED_POPUPS: AtomicUsize = AtomicUsize::new(0);
/// The session's interface the map manager's destructor leaves, as an
/// in-process return takes the session down
/// (ADR return-to-the-main-menu-in-process).
struct SessionInterface {
    manager: InGameIdler,
    /// Those of the session's windows open as popups, the end-of-game
    /// summary the player left from say, which the world reset lets go.
    popups: Vec<GuiWindow>,
}

/// The map manager an in-process return lets go at the idler switch.
static LEAVING: InFlight<()> = InFlight::new();
/// The map manager currently tearing down from that return ([`map_manager_gone`]).
static GOING: InFlight<()> = InFlight::new();

/// Whether a `CMessagePopup` of `kind` (`[popup + 0x1c8] + 0x58`) can be
/// safely deleted when its owning message list item goes, without posting
/// gameplay rename commands or hiding an actively open 3D combat preview.
fn popup_safe_to_delete(kind: i32, has_open_land_combat_popup: bool) -> bool {
    if COMMAND_POSTING_POPUP_KINDS.contains(&kind) {
        return false;
    }
    if kind == LAND_COMBAT_POPUP_KIND && has_open_land_combat_popup {
        return false;
    }
    true
}

/// Reads a `CMessagePopup`'s message kind (`[popup + 0x1c8] + 0x58`) after
/// checking its vtable is `MESSAGE_POPUP_CLASS`.
fn message_popup_kind(m: &Memory, popup: GuiWindow) -> eu4_harmony_core_base::Result<Option<i32>> {
    if popup.vtable(m)? != m.at(MESSAGE_POPUP_CLASS) {
        return Ok(None);
    }
    let msg_type = m.ptr(popup.addr() + POPUP_MESSAGE_TYPE)?;
    if msg_type == 0 {
        return Ok(None);
    }
    Ok(Some(m.i32(msg_type + MESSAGE_TYPE_KIND)?))
}

/// Deletes an unowned `CMessagePopup` still held at `window + POPUP` when
/// `window` is destroyed or torn down before an in-process reset.
fn release_message_window_popup(
    m: &Memory,
    window: MessageWindow,
    manager: InGameIdler,
    popups: &[GuiWindow],
    protect_open_land_combat: bool,
) -> eu4_harmony_core_base::Result<bool> {
    let Some(popup) = window.popup(m)? else {
        return Ok(false);
    };
    if popups.contains(&popup) {
        return Ok(false);
    }
    let Some(kind) = message_popup_kind(m, popup)? else {
        return Ok(false);
    };
    if m.ptr(popup.addr() + POPUP_IDLER)? != manager.addr() {
        return Ok(false);
    }
    let has_open_land_combat = protect_open_land_combat
        && kind == LAND_COMBAT_POPUP_KIND
        && popups.iter().any(|&open| message_popup_kind(m, open).ok().flatten() == Some(LAND_COMBAT_POPUP_KIND));
    if !popup_safe_to_delete(kind, has_open_land_combat) {
        return Ok(false);
    }
    window.set_popup(m, None)?;
    let _letting_go = LettingGo::new("message window's popup");
    m.call(popup.vslot(m, 0)?, &[popup.addr(), 1])?;
    RECLAIMED_POPUPS.fetch_add(1, Ordering::Relaxed);
    Ok(true)
}

/// As a message list item (`0x123f800`) is destroyed (`0x123ff50`) on 90-day
/// expiry, right-click dismissal, or in-game load, delete the hidden
/// `CMessagePopup` it still owns at `+0x130` (unless clicked open into
/// `POPUPS`, which zeroes `+0x130` in `0x123ffb0`).
fn message_window_going(call: &mut Call) {
    let Some(window) = MessageWindow::from_addr(call.arg(0)) else {
        return;
    };
    let m = call.memory();
    let result = (|| -> eu4_harmony_core_base::Result<()> {
        if window.popup(&m)?.is_none() {
            return Ok(());
        }
        let Some(world) = World::current(&m)? else {
            return Ok(());
        };
        let Some(manager) = world.map_manager(&m)? else {
            return Ok(());
        };
        if !manager.is_class(&m, classes::MAP_MANAGER)? {
            return Ok(());
        }
        let popups = manager.popups().read(&m, containers::MOST)?;
        let _ = release_message_window_popup(&m, window, manager, &popups, true)?;
        Ok(())
    })();
    if let Err(e) = result {
        log_once!("repair: a message window's popup was not let go on destruction: {e}");
    }
}

fn since_reset() -> String {
    let n = RECLAIMED_POPUPS.swap(0, Ordering::Relaxed);
    format!("{n} message windows' popups were deleted with them")
}

impl SessionInterface {
    /// Before an in-process return takes the session's interface down. A
    /// message window holds the popup it was made with and never lets it go,
    /// nor does anything else: the popup, its window and the sprites it
    /// shows, which keep counting as shown, would stay for the process. So
    /// every message window's still-owned hidden popup (including items
    /// right-click-dismissed with `CLOSING = 1` before the next frame swept
    /// them) goes first, unless open in `POPUPS`, which go with the other
    /// popups. All open `POPUPS` are about to be torn down before another
    /// frame draws, so protecting an open land-combat 3D preview is
    /// unnecessary here.
    fn before_reset(m: &Memory, manager: InGameIdler) -> eu4_harmony_core_base::Result<Self> {
        let popups = manager.popups().read(m, containers::MOST)?;
        for window in manager.message_windows().read(m, containers::MOST)? {
            let _ = release_message_window_popup(m, window, manager, &popups, false)?;
        }
        Ok(Self { manager, popups })
    }

    /// After that reset: the interface is let go as the map manager goes
    /// ([`let_session_interface_go`]), but for the popups the reset let go.
    fn let_go_with_map_manager(self, m: &Memory) -> eu4_harmony_core_base::Result<()> {
        for field in InGameIdler::SESSION_WINDOWS {
            if let Some(window) = GuiWindow::from_addr(m.ptr(self.manager.addr() + field)?) {
                if self.popups.contains(&window) {
                    log!("repair: the reset let the popup at {field:#x} go");
                    m.write_in_process(self.manager.addr() + field, &0usize.to_le_bytes())?;
                }
            }
        }
        LEAVING.push(self.manager.addr(), ());
        Ok(())
    }
}

/// Brackets an in-process return's teardown and world reset: releases
/// message-window popups and snapshots open popups before `reset` runs, then
/// clears reset-freed popup pointers and arms the map manager destructor
/// repair once `reset` succeeds.
pub fn around_in_process_reset(m: &Memory, manager: usize, reset: &mut dyn FnMut() -> eu4_harmony_core_base::Result<()>) -> eu4_harmony_core_base::Result<()> {
    let manager = InGameIdler::from_addr(manager).ok_or_else(|| "null map manager".to_string())?;
    let interface = SessionInterface::before_reset(m, manager)?;
    reset()?;
    interface.let_go_with_map_manager(m)
}

/// The map manager's destructor begins: after an in-process return, what
/// it never lets go of the session's interface goes first
/// ([`let_session_interface_go`]). Not before: until the idler switch has
/// switched the map manager out, it uses that interface.
fn map_manager_going(call: &mut Call) {
    let manager_addr = call.arg(0);
    if LEAVING.take(manager_addr).is_none() {
        return;
    }
    let Some(manager) = InGameIdler::from_addr(manager_addr) else {
        return;
    };
    let m = call.memory();
    match let_session_interface_go(&m, manager) {
        Ok(gone) => log!("repair: {gone} parts of the session's interface the map manager leaves were let go"),
        Err(e) => log!("repair: the session's interface was not let go: {e}"),
    }
    super::map_manager_going(&m, manager_addr);
    GOING.push(manager_addr, ());
}

/// The map manager that return lets go is gone, and its interface with it:
/// a return has passed for what waits for one ([`super::waiting`]).
///
/// Killing the windows its builds made that nothing killed, which stay in the
/// GUI, was tried (2026-11-06) and taken out: one of the GUI's objects keeps
/// windows of them in its lists, and its destructor, at a later return, called
/// into one the GUI's sweep had freed (a pure call), about once in ten rounds
/// (docs/research/interface-evidence.md).
fn map_manager_gone(call: &mut Call) {
    if GOING.take(call.arg(0)).is_some() {
        super::waiting::Moment::Return.passed();
    }
}

/// The map manager lets some of the session's interface go as it goes, and
/// the rest stays in the game's GUI, drawn, updated and under the mouse in
/// the main menu, its buttons calling into the map manager that went: what
/// it never lets go is let go first, the last made first, as the game lets
/// its windows go.
fn let_session_interface_go(m: &Memory, manager: InGameIdler) -> eu4_harmony_core_base::Result<usize> {
    let _letting_go = LettingGo::new("session's interface");
    let mut gone = 0;
    let mut take = |field: usize| -> eu4_harmony_core_base::Result<usize> {
        let object = teardown::take_ptr_field(m, manager.addr(), field)?;
        if object != 0 {
            gone += 1;
        }
        Ok(object)
    };
    let icons = take(InGameIdler::MESSAGE_ICON_HOLDER)?;
    if icons != 0 {
        let_message_icons_go(m, icons)?;
    }
    for field in InGameIdler::SESSION_WINDOWS.iter().rev() {
        if let Some(window) = GuiWindow::from_addr(take(*field)?) {
            m.call(window.vslot(m, 0)?, &[window.addr(), 1])?;
        }
    }
    for (field, let_go) in InGameIdler::SESSION_OBJECTS.iter().rev() {
        let object = take(*field)?;
        if object != 0 {
            let_go.call(m, [object])?;
        }
    }
    // Its minimap, which its destructor leaves too.
    if let Some(minimap) = GuiWindow::from_addr(take(InGameIdler::MINIMAP)?) {
        m.call(minimap.vslot(m, 0)?, &[minimap.addr(), 1])?;
    }
    Ok(gone)
}

/// A message icon holder goes as the idler switch lets it go: emptied of its
/// icons, then destroyed, which lets its alerts' texts go, then freed.
fn let_message_icons_go(m: &Memory, holder: usize) -> eu4_harmony_core_base::Result<()> {
    EMPTY_MESSAGE_ICONS.call(m, [holder])?;
    MESSAGE_ICON_HOLDER_DESTRUCTOR.call(m, [holder])?;
    eu4_harmony_core_native::game_heap::delete(m, holder, InGameIdler::MESSAGE_ICON_HOLDER_SIZE)
}

/// The map manager's interface is built again, at an in-game load: the
/// build empties the message icon holder it made before and makes another
/// in its place, and the one before stayed, about 10 KB with its alerts. So
/// it goes first, and the build, finding none, makes the new one.
fn interface_building(call: &mut Call) {
    let manager = call.arg(0);
    let m = call.memory();
    let let_go = (|| {
        let holder = teardown::take_ptr_field(&m, manager, InGameIdler::MESSAGE_ICON_HOLDER)?;
        if holder == 0 {
            return Ok(());
        }
        let _letting_go = LettingGo::new("message icon holder");
        let_message_icons_go(&m, holder)
    })();
    if let Err(e) = let_go {
        log!("repair: the message icon holder the build before made was not let go: {e}");
    }
}

/// The repair as the world reset sees it ([`super::REPAIRS`]).
pub(super) const REPAIR: super::Repair = super::Repair { points, since_reset: Some(since_reset), ..super::Repair::NONE };

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::observe(
            MESSAGE_WINDOW_DESTRUCTOR,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b f9 8b da",
            "message list item deleting destructor",
            2,
            Some(message_window_going),
            None,
        ),
        Point::keep(0x8c1fcbusize, "48 8d 05 26 fe 3f 01 48 89 06", "message popup class vtable").uses(&[MESSAGE_POPUP_CLASS]),
        Point::keep(0x10a0607usize, "48 8b 49 10 48 8b 01 ff 90 00 01 00 00", "message popup owning idler").uses(&[POPUP_IDLER]),
        Point::keep(0x8cc1ecusize, "48 8b 83 c8 01 00 00 8b 48 58 83 e9 03 83 f9 02", "message popup type and kind check")
            .uses(&[POPUP_MESSAGE_TYPE, MESSAGE_TYPE_KIND]),
        Point::observe(
            MAP_MANAGER_DESTRUCTOR,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 41 54 41 55 41 56 41 57 48 83 ec 40 48 8b d9",
            "map manager destructor",
            1,
            Some(map_manager_going),
            Some(map_manager_gone),
        ),
        // Its deleting destructor, which the idler switch calls.
        Point::keep(0x80b42fusize, "e8 3c 01 00 00 f6 c3 01 74 0d ba c8 5b 00 00", "map manager deleting destructor"),
        Point::keep(EMPTY_MESSAGE_ICONS, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48 8b f1 48 8d 59 40", "empty message icons"),
        // The rebuild empties the message icons, then makes a holder of this size.
        Point::keep(0x81d542usize, "e8 59 27 5e 00 b9 00 70 00 00", "message icon holder size"),
        Point::keep(
            MESSAGE_ICON_HOLDER_DESTRUCTOR,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 41 56 41 57 48 83 ec 40",
            "message icon holder destructor",
        ),
        // The idler switch destroys the holder, then frees it.
        Point::keep(0x81ec3eusize, "48 8b bb 00 14 00 00 48 85 ff 74 15 48 8b cf e8 2e 65 5d 00", "map manager's message icon holder destroyed")
            .uses(&[InGameIdler::MESSAGE_ICON_HOLDER]),
        Point::observe(
            INTERFACE_BUILD,
            "48 89 5c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 8d ac 24 c0 fa ff ff",
            "map manager interface build",
            1,
            Some(interface_building),
            None,
        ),
        // The build empties the holder there is, if any (MESSAGE_ICON_HOLDER).
        Point::keep(0x81d536usize, "49 8b 8e 00 14 00 00 48 85 c9 74 05", "map manager interface build's message icon holder")
            .uses(&[InGameIdler::MESSAGE_ICON_HOLDER]),
    ]
}

#[cfg(test)]
mod tests {
    use super::popup_safe_to_delete;

    #[test]
    fn popup_delete_guard_skips_command_posting_and_active_land_combat_kinds() {
        assert!(popup_safe_to_delete(0, false));
        assert!(popup_safe_to_delete(0, true));
        assert!(popup_safe_to_delete(1, false));
        assert!(!popup_safe_to_delete(1, true));
        assert!(popup_safe_to_delete(2, true));
        assert!(!popup_safe_to_delete(3, false));
        assert!(!popup_safe_to_delete(4, false));
        assert!(!popup_safe_to_delete(5, false));
        assert!(!popup_safe_to_delete(6, false));
        assert!(popup_safe_to_delete(7, false));
    }
}
