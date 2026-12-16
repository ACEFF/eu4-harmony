//! Shared before/after destructor handoff ([`InFlight`]) and `Memory`-level
//! teardown primitives for native repairs.
//!
//! Replaces ad-hoc bare `AtomicUsize` globals (non-reentrant on nested
//! teardowns) and duplicated `Mutex<Vec<(usize, Vec<usize>)>>` owner stacks
//! with one reentrant owner-keyed handoff store, and centralizes in-process
//! field zeroing (`write_in_process`) and quarantine (`LettingGo`) hygiene.
use super::LettingGo;
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::{layout::NativeObject, memory::Memory, objects::GuiWindow, points::GameFunction};
use std::sync::Mutex;

/// Reentrant owner-keyed LIFO handoff store bridging paired `before` and
/// `after` destructor observers without overwriting nested owners.
pub(super) struct InFlight<T> {
    entries: Mutex<Vec<(usize, T)>>,
}

impl<T> InFlight<T> {
    pub(super) const fn new() -> Self {
        Self { entries: Mutex::new(Vec::new()) }
    }

    pub(super) fn push(&self, owner: usize, value: T) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).push((owner, value));
    }

    /// Removes and returns the most recently pushed value for `owner`.
    pub(super) fn take(&self, owner: usize) -> Option<T> {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let at = guard.iter().rposition(|(k, _)| *k == owner)?;
        Some(guard.remove(at).1)
    }

    pub(super) fn take_or_default(&self, owner: usize) -> T
    where
        T: Default,
    {
        self.take(owner).unwrap_or_default()
    }
}

impl<T> InFlight<Vec<T>> {
    /// Appends `items` to the most recent entry for `owner`, or pushes a new entry.
    pub(super) fn extend(&self, owner: usize, items: Vec<T>) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match guard.iter_mut().rfind(|(k, _)| *k == owner) {
            Some((_, existing)) => existing.extend(items),
            None => guard.push((owner, items)),
        }
    }
}

/// Reads the pointer at `owner + field`; when non-zero, zeroes the field in
/// process and returns the pointer.
pub(super) fn take_ptr_field(m: &Memory, owner: usize, field: usize) -> Result<usize> {
    let ptr = m.ptr(owner + field)?;
    if ptr != 0 {
        m.write_in_process(owner + field, &0usize.to_le_bytes())?;
    }
    Ok(ptr)
}

/// Kills a native GUI window through its `GuiWindow::KILL` vtable slot under
/// `LettingGo` quarantine.
pub(super) fn kill_window(m: &Memory, repair: &'static str, window: usize) -> Result<()> {
    let win = GuiWindow::from_addr(window).ok_or_else(|| "null window".to_string())?;
    let _letting_go = LettingGo::new(repair);
    m.call(win.vslot(m, GuiWindow::KILL)?, &[win.addr()])?;
    Ok(())
}

/// Takes the window pointer at `owner + field`, zeroes it, and kills it under
/// `LettingGo` quarantine. Returns `true` when a non-null window was killed.
pub(super) fn kill_window_field(m: &Memory, repair: &'static str, owner: usize, field: usize) -> Result<bool> {
    let window = take_ptr_field(m, owner, field)?;
    if window == 0 {
        return Ok(false);
    }
    kill_window(m, repair, window)?;
    Ok(true)
}

/// Detaches the window at `owner + field` from `*(owner + map_manager_field)`
/// via `take_off` and kills it under `LettingGo` quarantine. Returns `true`
/// when a non-null window was detached and killed.
pub(super) fn detach_and_kill_field(
    m: &Memory,
    repair: &'static str,
    owner: usize,
    field: usize,
    map_manager_field: usize,
    take_off: GameFunction<2>,
) -> Result<bool> {
    let Some(win) = GuiWindow::from_addr(take_ptr_field(m, owner, field)?) else {
        return Ok(false);
    };
    let _letting_go = LettingGo::new(repair);
    take_off.call(m, [m.ptr(owner + map_manager_field)?, win.addr()])?;
    m.call(win.vslot(m, GuiWindow::KILL)?, &[win.addr()])?;
    Ok(true)
}

/// Reads an owned object pointer at `owner + field`, verifies its vtable equals
/// `m.at(expected_vtable_rva)` before zeroing the field in process, and invokes
/// its deleting destructor `delete_fn(obj, 1)` under `LettingGo` quarantine.
pub(super) fn delete_owned_field(
    m: &Memory,
    repair: &'static str,
    owner: usize,
    field: usize,
    expected_vtable_rva: usize,
    expected_name: &str,
    delete_fn: GameFunction<2>,
) -> Result<bool> {
    let obj = m.ptr(owner + field)?;
    if obj == 0 {
        return Ok(false);
    }
    if m.ptr(obj)? != m.at(expected_vtable_rva) {
        return Err(format!("{obj:#x} is not {expected_name}"));
    }
    m.write_in_process(owner + field, &0usize.to_le_bytes())?;
    let _letting_go = LettingGo::new(repair);
    delete_fn.call(m, [obj, 1])?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::test_image::{Image, Object};
    use std::sync::Mutex as StdMutex;

    static CALLS: StdMutex<Vec<(&'static str, usize, usize)>> = StdMutex::new(Vec::new());
    static CALL_TEST_LOCK: StdMutex<()> = StdMutex::new(());

    extern "C" fn fake_kill(win: usize) {
        CALLS.lock().unwrap_or_else(|e| e.into_inner()).push(("kill", win, 0));
    }

    extern "C" fn fake_take_off(manager: usize, win: usize) {
        CALLS.lock().unwrap_or_else(|e| e.into_inner()).push(("take_off", manager, win));
    }

    extern "C" fn fake_delete(obj: usize, flags: usize) {
        CALLS.lock().unwrap_or_else(|e| e.into_inner()).push(("delete", obj, flags));
    }

    #[test]
    fn in_flight_supports_nested_and_interleaved_owners_in_lifo_order() {
        let store: InFlight<usize> = InFlight::new();
        store.push(0x100, 1);
        store.push(0x200, 2);
        store.push(0x100, 3);
        assert_eq!(store.take(0x100), Some(3));
        assert_eq!(store.take(0x200), Some(2));
        assert_eq!(store.take(0x100), Some(1));
        assert_eq!(store.take(0x100), None);

        // Removing an earlier interleaved owner must preserve LIFO order for nested owners.
        store.push(0x200, 10);
        store.push(0x100, 20);
        store.push(0x100, 30);
        assert_eq!(store.take(0x200), Some(10));
        assert_eq!(store.take(0x100), Some(30));
        assert_eq!(store.take(0x100), Some(20));

        // `extend` targets the most recent nested entry for an owner.
        let vec_store: InFlight<Vec<usize>> = InFlight::new();
        vec_store.push(0x300, vec![1]);
        vec_store.push(0x300, vec![10, 20]);
        vec_store.extend(0x300, vec![30]);
        assert_eq!(vec_store.take_or_default(0x300), vec![10, 20, 30]);
        assert_eq!(vec_store.take_or_default(0x300), vec![1]);
        assert!(vec_store.take_or_default(0x300).is_empty());
    }

    #[test]
    fn teardown_primitives_zero_fields_verify_vtables_and_dispatch_calls() {
        let _guard = CALL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().unwrap_or_else(|e| e.into_inner()).clear();

        let image = Image::new();
        let take_off_rva = eu4_harmony_core_native::objects::InGameIdler::TAKE_WINDOW_OFF.rva();
        let delete_rva = crate::WORLD_CLEARING;
        let expected_vtable_rva = crate::WORLD_CLEARING_DONE;
        let wrong_vtable_rva = take_off_rva;
        image.function(take_off_rva, fake_take_off as *const ());
        image.function(delete_rva, fake_delete as *const ());
        let m = image.memory();

        let win_vtable = Object::new(GuiWindow::KILL + 8).u64(GuiWindow::KILL, fake_kill as *const () as usize as u64);
        let win1 = Object::new(0x10).u64(0, win_vtable.at() as u64);
        let win2 = Object::new(0x10).u64(0, win_vtable.at() as u64);
        let good_child = Object::new(0x10).u64(0, m.at(expected_vtable_rva) as u64);
        let bad_child = Object::new(0x10).u64(0, m.at(wrong_vtable_rva) as u64);

        let owner = Object::new(0x40)
            .u64(0x00, win1.at() as u64)
            .u64(0x08, win2.at() as u64)
            .u64(0x10, 0x9999)
            .u64(0x18, good_child.at() as u64)
            .u64(0x20, bad_child.at() as u64);

        assert!(kill_window_field(m, "test", owner.at(), 0x00).unwrap());
        assert_eq!(m.ptr(owner.at()).unwrap(), 0);
        assert!(!kill_window_field(m, "test", owner.at(), 0x00).unwrap());

        assert!(detach_and_kill_field(m, "test", owner.at(), 0x08, 0x10, GameFunction::at(take_off_rva)).unwrap());
        assert_eq!(m.ptr(owner.at() + 0x08).unwrap(), 0);

        assert!(delete_owned_field(m, "test", owner.at(), 0x18, expected_vtable_rva, "a child", GameFunction::at(delete_rva)).unwrap());
        assert_eq!(m.ptr(owner.at() + 0x18).unwrap(), 0);

        // Mismatched vtable returns error and leaves the field intact.
        assert!(delete_owned_field(m, "test", owner.at(), 0x20, expected_vtable_rva, "a child", GameFunction::at(delete_rva)).is_err());
        assert_eq!(m.ptr(owner.at() + 0x20).unwrap(), bad_child.at());

        let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(calls, vec![("kill", win1.at(), 0), ("take_off", 0x9999, win2.at()), ("kill", win2.at(), 0), ("delete", good_child.at(), 1),]);
    }
}
