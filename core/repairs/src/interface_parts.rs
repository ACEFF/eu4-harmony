//! What of its interface the game leaves as it lets a part of it go, at
//! every interface rebuild in vanilla too: the map modes' window and the bar
//! of the units selected, which it never kills, and the outliner's entries,
//! which it never deletes.
use super::teardown::{self, InFlight};
use super::LettingGo;
use eu4_harmony_core_native::{
    hooks::Call,
    memory::Memory,
    objects::{campaign::classes, list, GuiWindow, InGameIdler, MapModesPanel, Outliner, UnitView},
    points::Point,
};

/// `(unit view, flags)`: the unit view's deleting destructor, its vtable's
/// first slot, which the interface rebuild calls before it makes it again,
/// and the framework as the map manager goes.
const UNIT_VIEW_DELETE: usize = 0x14719b0;
/// Where the unit view, making its selection's bar again, lets the old one
/// go: off the map manager's windows, then killed.
const SELECTION_BAR_MADE_AGAIN: usize = 0x1471540;

/// The window of each map modes' panel currently being let go, keyed by the
/// panel pointer so nested teardowns never overwrite one another.
static MAP_MODES_WINDOW: InFlight<GuiWindow> = InFlight::new();

fn remember_map_modes_window(m: &Memory, panel: MapModesPanel) -> eu4_harmony_core_base::Result<()> {
    if let Some(window) = panel.window(m)? {
        MAP_MODES_WINDOW.push(panel.addr(), window);
    }
    Ok(())
}

fn kill_remembered_map_modes_window(m: &Memory, panel: MapModesPanel) -> eu4_harmony_core_base::Result<bool> {
    let Some(window) = MAP_MODES_WINDOW.take(panel.addr()) else {
        return Ok(false);
    };
    teardown::kill_window(m, "map modes' window", window)?;
    Ok(true)
}

fn detach_unit_view_selection_bar(m: &Memory, view: usize) -> eu4_harmony_core_base::Result<bool> {
    teardown::detach_and_kill_field(m, "unit view's selection bar", view, UnitView::SELECTION_BAR, UnitView::MAP_MANAGER, InGameIdler::TAKE_WINDOW_OFF)
}

fn delete_outliner_entries(m: &Memory, outliner: Outliner) -> eu4_harmony_core_base::Result<usize> {
    let view = outliner.view(m)?;
    if view != 0 {
        m.call(m.vslot(view, Outliner::VIEW_EMPTIED)?, &[view])?;
    }
    let mut deleted = 0;
    for category in 0..Outliner::CATEGORY_COUNT {
        let Some(cat) = outliner.category(category) else {
            continue;
        };
        let entries = cat.entries_addr();
        let mut node = m.ptr(entries + list::HEAD)?;
        while node != 0 {
            let entry = teardown::take_ptr_field(m, node, list::ITEM)?;
            if entry != 0 {
                let _letting_go = LettingGo::new("outliner's entry");
                m.call(m.vslot(entry, 0)?, &[entry, 1])?;
                deleted += 1;
            }
            node = m.ptr(node + list::NEXT)?;
        }
    }
    Ok(deleted)
}

/// The map modes' panel is being let go: its window, which the game hides
/// and takes off the map manager's windows without killing it, would stay in
/// the GUI with the map modes' entries; it is kept to be killed once the
/// panel is gone ([`map_modes_gone`]), as the game kills its other windows.
fn map_modes_going(call: &mut Call) {
    let Some(panel) = MapModesPanel::from_addr(call.arg(0)) else {
        return;
    };
    if let Err(e) = remember_map_modes_window(&call.memory(), panel) {
        log!("repair: the map modes' window was not read: {e}");
    }
}

/// The map modes' panel is gone: its window is killed, and the GUI lets it
/// go with what it holds at its next sweep.
fn map_modes_gone(call: &mut Call) {
    let Some(panel) = MapModesPanel::from_addr(call.arg(0)) else {
        return;
    };
    if let Err(e) = kill_remembered_map_modes_window(&call.memory(), panel) {
        log!("repair: the map modes' window was not killed: {e}");
    }
}

/// The unit view is being deleted: the bar of the units selected, which its
/// destructor leaves, would stay in the GUI, shown in the next session when
/// units were selected; it goes first, as the unit view lets it go when it
/// makes it again: off the map manager's windows, then killed.
fn unit_view_going(call: &mut Call) {
    if let Err(e) = detach_unit_view_selection_bar(&call.memory(), call.arg(0)) {
        log!("repair: the unit view's selection bar was not killed: {e}");
    }
}

/// The outliner is being let go: its categories' entries, which the
/// function letting it go leaves (its headers with their windows among
/// them), are deleted first as its refresh deletes them: what shows them is
/// told first, then each goes by its first slot.
fn outliner_going(call: &mut Call) {
    let Some(outliner) = Outliner::from_addr(call.arg(0)) else {
        return;
    };
    match delete_outliner_entries(&call.memory(), outliner) {
        Ok(n) => log!("repair: {n} entries of the outliner were deleted as it went"),
        Err(e) => log!("repair: the outliner's entries were not deleted: {e}"),
    }
}

/// The repair as the world reset sees it ([`super::REPAIRS`]): it counts
/// nothing.
pub(super) const REPAIR: super::Repair = super::Repair { points, ..super::Repair::NONE };

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::observe(
            InGameIdler::LET_OUTLINER_GO,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b d9 48 8b 89 b0 04 00 00",
            "let the outliner go",
            1,
            Some(outliner_going),
            None,
        ),
        Point::observe(
            InGameIdler::LET_MAP_MODES_GO,
            "40 53 48 83 ec 20 48 8b d9 48 8b 49 08 48 83 c1 30",
            "let the map modes' panel go",
            1,
            Some(map_modes_going),
            Some(map_modes_gone),
        )
        .uses(&[MapModesPanel::WINDOW]),
        Point::observe(
            UNIT_VIEW_DELETE,
            "48 89 5c 24 08 57 48 83 ec 20 48 8d 05 7f 5b 91 00 8b fa 48 89 01 48 8b d9",
            "unit view deleting destructor",
            2,
            Some(unit_view_going),
            None,
        ),
        Point::method(classes::UNIT_VIEW, 0, UNIT_VIEW_DELETE, "unit view deleting destructor method"),
        // The rebuild deletes the unit view by its first slot.
        Point::keep(0x81cdbcusize, "49 8b 8e a0 5b 00 00 48 85 c9 74 0a 48 8b 01 ba 01 00 00 00 ff 10", "unit view deleted by the rebuild"),
        Point::keep(
            SELECTION_BAR_MADE_AGAIN,
            "48 8b 91 a0 01 00 00 48 85 d2 74 18 48 8b cf e8 2c b7 27 ff 48 8b 8b a0 01 00 00 48 8b 01 ff 90 30 01 00 00",
            "selection bar let go",
        )
        .uses(&[GuiWindow::KILL]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::objects::OutlinerCategory;
    use eu4_harmony_core_native::test_image::{Image, Object};
    use std::sync::Mutex;

    static LOG: Mutex<Vec<(&'static str, usize)>> = Mutex::new(Vec::new());
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    extern "C" fn kill_win(win: usize) {
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("kill", win));
    }

    extern "C" fn take_off(mgr: usize, win: usize) {
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("take_off_mgr", mgr));
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("take_off_win", win));
    }

    extern "C" fn view_emptied(view: usize) {
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("view_emptied", view));
    }

    extern "C" fn delete_entry(entry: usize, _flags: usize) {
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(("delete_entry", entry));
    }

    #[test]
    fn map_modes_handoff_handles_nested_panels_without_overwriting() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let image = Image::new();
        let m = image.memory();

        let vtable = Object::new(GuiWindow::KILL + 8).u64(GuiWindow::KILL, kill_win as *const () as usize as u64);
        let win_a = Object::new(0x10).u64(0, vtable.at() as u64);
        let win_b = Object::new(0x10).u64(0, vtable.at() as u64);
        let panel_a = Object::new(MapModesPanel::WINDOW + 8).u64(MapModesPanel::WINDOW, win_a.at() as u64);
        let panel_b = Object::new(MapModesPanel::WINDOW + 8).u64(MapModesPanel::WINDOW, win_b.at() as u64);

        let panel_a_handle = MapModesPanel::from_addr(panel_a.at()).unwrap();
        let panel_b_handle = MapModesPanel::from_addr(panel_b.at()).unwrap();
        remember_map_modes_window(m, panel_a_handle).unwrap();
        remember_map_modes_window(m, panel_b_handle).unwrap();
        assert!(kill_remembered_map_modes_window(m, panel_b_handle).unwrap());
        assert!(kill_remembered_map_modes_window(m, panel_a_handle).unwrap());
        assert!(!kill_remembered_map_modes_window(m, panel_a_handle).unwrap());

        let log = LOG.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(log, vec![("kill", win_b.at()), ("kill", win_a.at())]);
    }

    #[test]
    fn unit_view_and_outliner_teardown_zero_fields_and_delete_entries() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let image = Image::new();
        image.function(InGameIdler::TAKE_WINDOW_OFF.rva(), take_off as *const ());
        let m = image.memory();

        let win_vt = Object::new(GuiWindow::KILL + 8).u64(GuiWindow::KILL, kill_win as *const () as usize as u64);
        let bar = Object::new(0x10).u64(0, win_vt.at() as u64);
        let unit_view = Object::new(UnitView::SELECTION_BAR.max(UnitView::MAP_MANAGER) + 8)
            .u64(UnitView::SELECTION_BAR, bar.at() as u64)
            .u64(UnitView::MAP_MANAGER, 0x7777);

        assert!(detach_unit_view_selection_bar(m, unit_view.at()).unwrap());
        assert_eq!(m.ptr(unit_view.at() + UnitView::SELECTION_BAR).unwrap(), 0);

        let view_vt = Object::new(Outliner::VIEW_EMPTIED + 8).u64(Outliner::VIEW_EMPTIED, view_emptied as *const () as usize as u64);
        let view = Object::new(0x10).u64(0, view_vt.at() as u64);
        let entry_vt = Object::new(8).u64(0, delete_entry as *const () as usize as u64);
        let entry1 = Object::new(0x10).u64(0, entry_vt.at() as u64);
        let entry2 = Object::new(0x10).u64(0, entry_vt.at() as u64);
        let entry1_addr = entry1.at();
        let entry2_addr = entry2.at();

        let outliner_size = Outliner::VIEW.max(Outliner::CATEGORIES + Outliner::CATEGORY_COUNT * OutlinerCategory::SIZE) + 8;
        let outliner_obj = Object::new(outliner_size)
            .u64(Outliner::VIEW, view.at() as u64)
            .list(Outliner::CATEGORIES + OutlinerCategory::ENTRIES, vec![(entry1, false), (entry2, false)]);

        let count = delete_outliner_entries(m, Outliner::from_addr(outliner_obj.at()).unwrap()).unwrap();
        assert_eq!(count, 2);

        let log = LOG.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(
            log,
            vec![
                ("take_off_mgr", 0x7777),
                ("take_off_win", bar.at()),
                ("kill", bar.at()),
                ("view_emptied", view.at()),
                ("delete_entry", entry1_addr),
                ("delete_entry", entry2_addr),
            ]
        );
    }
}
