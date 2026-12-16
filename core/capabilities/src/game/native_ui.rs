//! Read-only native EU4 GUI window and control inspection for developer builds
//! (`dev` feature). Walks the in-game idler's window list (`map_manager + 0x90`)
//! and reads `GuiWindow::OPEN`, `GuiElement::VISIBLE`, and `GuiEditBox::FOCUSED`
//! directly without modifying UI state.
use super::{map_manager, GResult, WorldSession};
use eu4_harmony_core_native::{
    game_string,
    memory::Memory,
    objects::{
        gui::{classes, functions},
        GuiEditBox, GuiElement, GuiWindow, InGameIdler, SubwindowEntry,
    },
    points::Point,
};
use eu4_harmony_remote::native_ui::{args, NativeControlState, NativeWindowState};
use std::ffi::CString;

/// Bound on the idler window list walk to guard against corrupted links.
const MAX_WINDOWS: usize = 4096;

/// Bound on a window's subwindow vector walk.
const MAX_SUBWINDOWS: usize = 1024;

/// The group's dependency points: all offsets come from `objects::gui` and
/// `objects::InGameIdler`.
pub fn points() -> Vec<Point> {
    Vec::new()
}

crate::catalogue::bind! {
    eu4_harmony_remote::native_ui: NativeUiRequest => NativeUiAnswer;
    Window => window;
}

fn find_root_window(m: &Memory, idler: usize, target: &str) -> eu4_harmony_core_base::Result<Option<usize>> {
    let mut node = m.ptr(idler + InGameIdler::WINDOWS)?;
    for _ in 0..MAX_WINDOWS {
        if node == 0 {
            break;
        }
        let next = m.ptr(node + 0x10)?;
        let pending_remove = m.u8(node + 0x18)? != 0;
        if !pending_remove {
            let win = m.ptr(node)?;
            if win != 0 && m.ptr(win)? == m.at(classes::WINDOW) {
                let gui = win + GuiWindow::GUI;
                if m.ptr(gui)? == m.at(classes::WINDOW_GUI) && m.vslot(gui, GuiElement::NAME)? == m.at(functions::WINDOW_NAME) {
                    let name_ptr = functions::WINDOW_NAME.call(m, [gui])?;
                    if name_ptr != 0 && game_string::read(m, name_ptr)? == target.as_bytes() {
                        return Ok(Some(win));
                    }
                }
            }
        }
        node = next;
    }
    Ok(None)
}

fn find_subwindow(m: &Memory, root: usize, target: &str) -> eu4_harmony_core_base::Result<Option<usize>> {
    let begin = m.ptr(root + GuiWindow::SUBWINDOWS)?;
    let end = m.ptr(root + GuiWindow::SUBWINDOWS_END)?;
    if begin == 0 || end < begin || (end - begin) % SubwindowEntry::SIZE != 0 {
        return Ok(None);
    }
    let count = ((end - begin) / SubwindowEntry::SIZE).min(MAX_SUBWINDOWS);
    for i in 0..count {
        let entry = begin + i * SubwindowEntry::SIZE;
        if game_string::read(m, entry)? == target.as_bytes() {
            let sub = m.ptr(entry + SubwindowEntry::WINDOW)?;
            if sub != 0 && m.ptr(sub)? == m.at(classes::WINDOW) {
                return Ok(Some(sub));
            }
        }
    }
    Ok(None)
}

fn matches_element_name(m: &Memory, elem: usize, target: &str) -> eu4_harmony_core_base::Result<bool> {
    if m.vslot(elem, GuiElement::NAME)? != m.at(functions::ELEMENT_NAME) {
        return Ok(false);
    }
    let name_ptr = functions::ELEMENT_NAME.call(m, [elem])?;
    Ok(name_ptr != 0 && game_string::read(m, name_ptr)? == target.as_bytes())
}

fn inspect_control(m: &Memory, win: usize, name: &str) -> eu4_harmony_core_base::Result<NativeControlState> {
    let Ok(c_name) = CString::new(name) else {
        return Ok(NativeControlState { name: name.into(), kind: "missing".into(), visible: false, dead: false, focused: None });
    };
    let probes: [(&str, usize, Option<usize>); 4] = [
        ("edit_box", GuiWindow::FIND_EDIT_BOX, Some(classes::EDIT_BOX)),
        ("text_box", GuiWindow::FIND_TEXT, Some(classes::TEXT_BOX)),
        ("button", GuiWindow::FIND_BUTTON, Some(classes::BUTTON)),
        ("icon", GuiWindow::FIND_ICON, None),
    ];
    for (kind, slot, expected_class) in probes {
        let find = m.vslot(win, slot)?;
        let elem = m.call(find, &[win, c_name.as_ptr() as usize])?;
        if elem == 0 {
            continue;
        }
        if let Some(class) = expected_class {
            if m.ptr(elem)? != m.at(class) {
                continue;
            }
        }
        // Lookup misses on EU4 windows can return shared dummy fallback
        // objects, so require the element's own name to match `name`.
        if !matches_element_name(m, elem, name)? {
            continue;
        }
        let visible = m.u8(elem + GuiElement::VISIBLE)? != 0;
        let dead = m.u8(elem + GuiElement::DEAD)? != 0;
        let focused = if kind == "edit_box" { Some(m.u8(elem + GuiEditBox::FOCUSED)? != 0) } else { None };
        return Ok(NativeControlState { name: name.into(), kind: kind.into(), visible, dead, focused });
    }
    Ok(NativeControlState { name: name.into(), kind: "missing".into(), visible: false, dead: false, focused: None })
}

/// Inspects a live native window (or subwindow) and optional named child controls.
pub fn window(WorldSession { m, world, .. }: WorldSession, args::Window { window, subwindow, controls }: args::Window) -> GResult<NativeWindowState> {
    let idler = map_manager(m, &world)?;
    let Some(root) = find_root_window(m, idler, &window)? else {
        return Ok(NativeWindowState { found: false, open: false, dead: false, controls: Vec::new() });
    };
    let target = match subwindow.as_deref() {
        Some(sub) => match find_subwindow(m, root, sub)? {
            Some(w) => w,
            None => return Ok(NativeWindowState { found: false, open: false, dead: false, controls: Vec::new() }),
        },
        None => root,
    };
    let open = m.u8(target + GuiWindow::OPEN)? != 0;
    let dead = m.u8(target + GuiWindow::DEAD)? != 0;
    let mut out = Vec::new();
    if let Some(list) = controls {
        for raw in list.split(',') {
            let name = raw.trim();
            if !name.is_empty() {
                out.push(inspect_control(m, target, name)?);
            }
        }
    }
    Ok(NativeWindowState { found: true, open, dead, controls: out })
}
