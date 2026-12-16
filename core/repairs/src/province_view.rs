//! Province-view header text hidden behind `state_window`
//! (docs/game/provinces/province-view.md).
//!
//! `provinceview` keeps both tab buttons (`province_tab_button`,
//! `states_tab_button`) and `close_button` inside `top_section_window`, so
//! switching to the state tab (`0x1353580`) leaves `top_section_window` open
//! and draws `state_window` on top of it instead of hiding the province header
//! text (`provincename`, `capitalname`, `area_name`, `region_name`).
//!
//! In `interface/provinceview.gui`, `provincename` (`vic_22s`) starts its text
//! at `y = -68` (`y = 21` in low-res), while `states_view_bg`'s opaque green
//! banner starts at `y = -66` (`y = 22` in low-res) because the top rows of
//! `provinceview_bg_large_state.dds` (`y = 0..=14`) and
//! `provinceview_bg_state.dds` (`y = 0..=9`) are transparent. Vanilla `vic_22s`
//! bitmap glyphs only stayed hidden thanks to 3 px BMFont top padding; system
//! fonts (especially CJK, localization-mod fonts with smaller line heights, or
//! scaled heading fonts) have strokes right at the top of the line, so the top
//! 1–2 pixels of `provincename` (and `area_name` at larger heading scales) peek
//! out above the green state banner, and mouse events pass through
//! `states_view_bg`'s transparent margin (`transparencecheck = yes`).
//!
//! Observing `state_window` show (`0x1353580`), hide (`0x1353670`), and
//! `CProvinceView::Update` (`0x13468d0`) hides those four unconditional header
//! text elements whenever `state_window` is open (blurring focused edit boxes
//! first) and restores them when returning to the province tab.
use super::panels::PROVINCE_VIEW;
use eu4_harmony_core_native::{
    hooks::Call,
    layout::NativeObject,
    memory::Memory,
    objects::{gui::classes, GuiEditBox, GuiElement, GuiWindow},
    points::{GameFunction, Point},
};
use std::ffi::CStr;

/// `CProvinceView` update slot (`+0x50`) and window pointers.
const PROVINCE_VIEW_UPDATE_SLOT: usize = 0x50;
const PROVINCE_WINDOW: usize = 0xa0;
const TOP_SECTION_WINDOW: usize = 0xa8;

/// `CProvinceView` state-tab show, hide, update, and `state_window` lookup.
const SHOW_STATE_VIEW: usize = 0x1353580;
const HIDE_STATE_VIEW: usize = 0x1353670;
const UPDATE_PROVINCE_VIEW: usize = 0x13468d0;
const GET_STATE_WINDOW: GameFunction<1> = GameFunction::at(0x1353790);

struct HeaderControl {
    name: &'static CStr,
    find_slot: usize,
    expected_class: usize,
    is_edit_box: bool,
}

/// Unconditional province-header edit boxes and text boxes in `top_section_window`
/// that lie behind `state_window`.
const HEADER_CONTROLS: [HeaderControl; 4] = [
    HeaderControl { name: c"provincename", find_slot: GuiWindow::FIND_EDIT_BOX, expected_class: classes::EDIT_BOX, is_edit_box: true },
    HeaderControl { name: c"capitalname", find_slot: GuiWindow::FIND_EDIT_BOX, expected_class: classes::EDIT_BOX, is_edit_box: true },
    HeaderControl { name: c"area_name", find_slot: GuiWindow::FIND_TEXT, expected_class: classes::TEXT_BOX, is_edit_box: false },
    HeaderControl { name: c"region_name", find_slot: GuiWindow::FIND_TEXT, expected_class: classes::TEXT_BOX, is_edit_box: false },
];

/// The repair as the world reset sees it ([`super::REPAIRS`]): it counts
/// nothing.
pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

/// Desired visibility transition for a single header element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisibilityAction {
    None,
    Hide,
    Show,
}

fn decide_action(state_open: bool, top_section_open: bool, visible: bool) -> VisibilityAction {
    if state_open {
        if visible {
            VisibilityAction::Hide
        } else {
            VisibilityAction::None
        }
    } else if top_section_open && !visible {
        VisibilityAction::Show
    } else {
        VisibilityAction::None
    }
}

fn sync_control(m: &Memory, top_section: GuiWindow, control: &HeaderControl, state_open: bool, top_open: bool) -> eu4_harmony_core_base::Result<()> {
    let find = top_section.vslot(m, control.find_slot)?;
    let Some(elem) = GuiElement::from_addr(m.call(find, &[top_section.addr(), control.name.as_ptr() as usize])?) else {
        return Ok(());
    };
    if !elem.is_class(m, control.expected_class)? {
        return Ok(());
    }
    let visible = elem.visible(m)?;
    match decide_action(state_open, top_open, visible) {
        VisibilityAction::Hide => {
            if control.is_edit_box {
                if let Some(edit_box) = GuiEditBox::from_addr(elem.addr()) {
                    if edit_box.focused(m)? {
                        let blur = edit_box.vslot(m, GuiEditBox::BLUR)?;
                        m.call(blur, &[edit_box.addr()])?;
                    }
                }
            }
            let hide = elem.vslot(m, GuiElement::HIDE)?;
            m.call(hide, &[elem.addr()])?;
        }
        VisibilityAction::Show => {
            let show = elem.vslot(m, GuiElement::SHOW)?;
            m.call(show, &[elem.addr()])?;
        }
        VisibilityAction::None => {}
    }
    Ok(())
}

fn sync_header_text(m: &Memory, view: usize, state_open: bool) -> eu4_harmony_core_base::Result<()> {
    if view == 0 || m.ptr(view)? != m.at(PROVINCE_VIEW) {
        return Ok(());
    }
    let Some(top_section) = GuiWindow::from_addr(m.ptr(view + TOP_SECTION_WINDOW)?) else {
        return Ok(());
    };
    if !top_section.is_class(m, classes::WINDOW)? {
        return Ok(());
    }
    let top_open = top_section.open(m)?;
    for control in &HEADER_CONTROLS {
        sync_control(m, top_section, control, state_open, top_open)?;
    }
    Ok(())
}

fn state_view_shown(call: &mut Call) {
    if call.faulted() {
        return;
    }
    let view = call.arg(0);
    if let Err(e) = sync_header_text(&call.memory(), view, true) {
        log_once!("repair: province view state-tab header hide failed: {e}");
    }
}

fn state_view_hidden(call: &mut Call) {
    if call.faulted() {
        return;
    }
    let view = call.arg(0);
    if let Err(e) = sync_header_text(&call.memory(), view, false) {
        log_once!("repair: province view state-tab header show failed: {e}");
    }
}

fn province_view_updated(call: &mut Call) {
    if call.faulted() {
        return;
    }
    let view = call.arg(0);
    let m = call.memory();
    let res = (|| -> eu4_harmony_core_base::Result<()> {
        if view == 0 || m.ptr(view)? != m.at(PROVINCE_VIEW) {
            return Ok(());
        }
        let Some(province_window) = GuiWindow::from_addr(m.ptr(view + PROVINCE_WINDOW)?) else {
            return Ok(());
        };
        if !province_window.is_class(&m, classes::WINDOW)? || !province_window.open(&m)? {
            return Ok(());
        }
        let Some(state_window) = GuiWindow::from_addr(GET_STATE_WINDOW.call(&m, [view])?) else {
            return Ok(());
        };
        if !state_window.is_class(&m, classes::WINDOW)? {
            return Ok(());
        }
        let state_open = state_window.open(&m)?;
        sync_header_text(&m, view, state_open)
    })();
    if let Err(e) = res {
        log_once!("repair: province view update header sync failed: {e}");
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::method(PROVINCE_VIEW, PROVINCE_VIEW_UPDATE_SLOT, UPDATE_PROVINCE_VIEW, "province view update method"),
        Point::observe(
            SHOW_STATE_VIEW,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b f9 e8 ae 2d ff ff 0f b6 90 f5 00 00 00",
            "province view show state tab",
            1,
            None,
            Some(state_view_shown),
        ),
        Point::observe(
            HIDE_STATE_VIEW,
            "40 53 48 83 ec 20 48 8b d9 e8 12 01 00 00 48 8d 48 30 48 8b 40 30 ff 90 90 00 00 00",
            "province view hide state tab",
            1,
            None,
            Some(state_view_hidden),
        ),
        Point::observe(
            UPDATE_PROVINCE_VIEW,
            "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c 89 64 24 20 55 41 56 41 57",
            "province view update",
            1,
            None,
            Some(province_view_updated),
        ),
        Point::keep(GET_STATE_WINDOW, "40 53 48 83 ec 40 48 8b 89 a0 00 00 00 48 8b 01 4c 8b 88 c0 01 00 00", "province view state window lookup")
            .uses(&[PROVINCE_WINDOW, GuiWindow::FIND_WINDOW]),
        Point::keep(0x134690busize, "0f b6 90 f5 00 00 00 48 8b 8e a8 00 00 00 48 8b 01 4c 8b 40", "province view top section window and state open check")
            .uses(&[GuiWindow::OPEN, TOP_SECTION_WINDOW]),
        Point::keep(0x1347596usize, "48 8b 8b a8 00 00 00 48 8b 01 48 8d 15 b9 0c a3 00 ff 90 b8 00 00 00", "province view provincename edit box lookup")
            .uses(&[TOP_SECTION_WINDOW, GuiWindow::FIND_EDIT_BOX]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_action_hides_when_state_open_and_restores_only_when_top_section_open() {
        assert_eq!(decide_action(true, true, true), VisibilityAction::Hide);
        assert_eq!(decide_action(true, false, true), VisibilityAction::Hide);
        assert_eq!(decide_action(true, true, false), VisibilityAction::None);

        assert_eq!(decide_action(false, true, false), VisibilityAction::Show);
        assert_eq!(decide_action(false, true, true), VisibilityAction::None);
        assert_eq!(decide_action(false, false, false), VisibilityAction::None);
        assert_eq!(decide_action(false, false, true), VisibilityAction::None);
    }
}
