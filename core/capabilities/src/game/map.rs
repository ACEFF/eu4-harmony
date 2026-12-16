//! Province coloring on the map. The core switches to a native map mode whose
//! color pass it can observe (mode 12, option 26) and overwrites the colors of
//! the requested provinces; clearing restores the mode that was active before.
//! Ported from eu4-regional-combat's range preview (docs/game/provinces/map-modes.md).
use crate::game::{self, fail, Caller, GResult, Session, Status};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{campaign::classes, InGameIdler, Map, Province};
use eu4_harmony_core_native::points::Point;
use std::{cell::RefCell, collections::BTreeMap, sync::Mutex};

const COLORING: &str = "map coloring";

/// The color of one province on the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapColor {
    pub province: u32,
    /// Bytes R, G, B, A.
    pub rgba: [u8; 4],
}

const FILL: usize = 0x12fd9b0;
const SECONDARY: usize = 0x12fdcb0;
pub(crate) use eu4_harmony_core_native::objects::map_rva::{REFRESH, RENDERER};
const POLITICAL_MODE: i32 = 1;
const PAINT_MODE: i32 = 12;
const PAINT_OPTION: u32 = 26;

/// Whether `mode` is one of the 54 regular in-game map modes registered for
/// `mapmode_more_window` (`0x12459c0` -> `0x2358318`), excluding temporary
/// panel/dialog modes (such as timeline `0x25` and macrobuilder `0x30`),
/// frontend DLC preview modes (`0x50`..=`0x53`), and debug modes.
fn is_restorable_mode(mode: i32) -> bool {
    matches!(mode, 0x00..=0x0c | 0x0e..=0x24 | 0x34..=0x38 | 0x3d..=0x40 | 0x43 | 0x45..=0x46 | 0x4a..=0x4f)
}

/// Chooses the map mode to restore after an in-game load: the player's mode
/// saved before extension coloring (when coloring is active), otherwise the
/// current mode, otherwise the previous mode, falling back to political (`1`)
/// when none is a regular in-game map mode.
fn choose_restored_mode(current: i32, previous: i32, painted_saved: Option<i32>) -> i32 {
    let candidates = [painted_saved.filter(|_| current == PAINT_MODE), Some(current), Some(previous)];
    candidates.into_iter().flatten().find(|&mode| is_restorable_mode(mode)).unwrap_or(POLITICAL_MODE)
}

/// Proof collected by the hooks during one refresh.
#[derive(Clone, Default)]
struct Ticket {
    mode: i32,
    validated: bool,
    rendered: bool,
    applied: bool,
    error: Option<String>,
}

/// Who colors the map and how, apart from the game: the extension whose
/// coloring shows, the provinces' colors, and the extensions whose
/// coloring another replaced, to be told.
#[derive(Default)]
struct Coloring {
    owner: Option<usize>,
    /// province -> bytes in memory order (B, G, R, A)
    colors: BTreeMap<u32, [u8; 4]>,
    lost: Vec<usize>,
}

impl Coloring {
    /// `extension`'s coloring replaces whichever showed; the extension it
    /// replaces, another, is to be told.
    fn paint(&mut self, extension: usize, colors: &[MapColor]) {
        if let Some(previous) = self.owner.filter(|&p| p != extension) {
            self.lost.push(previous);
        }
        self.owner = Some(extension);
        self.colors = colors.iter().map(|c| (c.province, [c.rgba[2], c.rgba[1], c.rgba[0], c.rgba[3]])).collect();
    }

    /// No coloring shows any more.
    fn clear(&mut self) {
        self.colors.clear();
        self.owner = None;
    }

    /// Whether `extension`'s coloring shows.
    fn shows(&self, extension: usize) -> bool {
        self.owner == Some(extension)
    }

    /// The extensions whose coloring another replaced since the last time.
    fn take_lost(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.lost)
    }
}

#[derive(Default)]
struct State {
    coloring: Coloring,
    /// (manager, mode) to restore
    saved: Option<(InGameIdler, i32)>,
    ticket: Option<Ticket>,
}

#[derive(Clone, Copy)]
struct Fill {
    data: usize,
    capacity: usize,
    mode: i32,
    option: u32,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
thread_local! { static FILLS: RefCell<Vec<Option<Fill>>> = const { RefCell::new(Vec::new()) }; }

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(State::default))
}

fn fill_before(call: &mut Call) {
    let m = &call.memory();
    let a = [call.arg(0), call.arg(1), call.arg(2)];
    let fill = (|| -> Result<Fill> {
        let d0 = m.i32(a[0] + 8)?;
        let d1 = m.i32(a[0] + 12)?;
        let capacity = d0 as i64 * d1 as i64;
        if d0 <= 0 || d1 <= 0 || capacity > 1_000_000 {
            return Err("color buffer size".into());
        }
        Ok(Fill { data: m.ptr(a[0])?, capacity: capacity as usize, mode: a[1] as i32, option: a[2] as u32 })
    })();
    FILLS.with(|s| s.borrow_mut().push(fill.ok()));
}

fn fill_after(call: &mut Call) {
    FILLS.with(|s| s.borrow_mut().pop());
    if call.faulted() {
        with_state(|s| {
            if let Some(t) = s.ticket.as_mut() {
                t.error = Some("color fill unwound".into());
            }
        });
    }
}

/// After the game's secondary color pass for the paint mode, overwrite our provinces.
fn secondary_after(call: &mut Call) {
    let m = &call.memory();
    let Ok(mut guard) = STATE.try_lock() else { return };
    let Some(s) = guard.as_mut() else { return };
    if s.ticket.is_none() && s.coloring.colors.is_empty() {
        return;
    }
    let result = (|| -> Result<()> {
        if call.faulted() {
            return Err("secondary color pass unwound".into());
        }
        let fill = FILLS.with(|f| f.borrow().last().copied().flatten()).ok_or("no enclosing color fill")?;
        if fill.option != call.arg(1) as u32 || fill.data.checked_add(fill.capacity * 4) != Some(call.arg(0)) {
            return Err("secondary buffer does not follow the fill buffer".into());
        }
        let Some(map) = Map::current(m)? else {
            return Err("province vector exceeds color capacity".into());
        };
        let (first, end) = map.provinces().bounds(m)?;
        let bytes = end.checked_sub(first).ok_or("reversed province vector")?;
        if first == 0 || !bytes.is_multiple_of(Province::SIZE) || bytes / Province::SIZE > fill.capacity {
            return Err("province vector exceeds color capacity".into());
        }
        if let Some(t) = s.ticket.as_mut() {
            if t.mode == fill.mode {
                t.validated = true;
            }
        }
        if fill.mode != PAINT_MODE || fill.option != PAINT_OPTION || s.coloring.colors.is_empty() {
            return Ok(());
        }
        let count = bytes / Province::SIZE;
        for (&id, color) in &s.coloring.colors {
            let province = (id as usize)
                .lt(&count)
                .then(|| Province::at_index(first, id as usize))
                .flatten()
                .ok_or_else(|| format!("province {id} not in the color vector"))?;
            if province.id(m)? != id as i32 {
                return Err(format!("province {id} not in the color vector"));
            }
            m.write(call.arg(0) + id as usize * 4, color)?;
        }
        if let Some(t) = s.ticket.as_mut() {
            t.applied = true;
        }
        Ok(())
    })();
    if let Err(e) = result {
        match s.ticket.as_mut() {
            Some(t) => t.error = Some(e),
            None => log!("map: {e}"),
        }
    }
}

fn renderer_after(call: &mut Call) {
    let Ok(mut guard) = STATE.try_lock() else { return };
    if let Some(t) = guard.as_mut().and_then(|s| s.ticket.as_mut()) {
        if call.faulted() {
            t.error = Some("renderer unwound".into());
        } else if t.mode == call.arg_as::<i32>(1) {
            t.rendered = true;
        }
    }
}

/// The color pass the core observes, and the refresh it calls.
pub fn points() -> Vec<Point> {
    vec![
        Point::observe(FILL, "48 89 5c 24 08 48 89 6c 24 18 56 57 41 54 41 56", "map color fill", 3, Some(fill_before), Some(fill_after)),
        Point::observe(SECONDARY, "48 8b c4 89 50 10 55 53 56 57 41 54 41 55 41 56", "map secondary colors", 2, None, Some(secondary_after)),
        Point::observe(RENDERER, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "map renderer", 3, None, Some(renderer_after)),
        Point::keep(REFRESH, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "map mode refresh"),
        Point::method(classes::MAP_MANAGER, InGameIdler::REFRESH, REFRESH.rva(), "map mode refresh method"),
    ]
}

fn manager(m: &Memory, ctx: &game::Ctx) -> GResult<InGameIdler> {
    let Some(object) = InGameIdler::from_addr(game::map_manager(m, ctx)?) else {
        return Err("unexpected map manager".to_string().into());
    };
    if object.vslot(m, InGameIdler::REFRESH)? != m.at(REFRESH) {
        return Err("unexpected map manager".to_string().into());
    }
    Ok(object)
}

/// Switches the map mode and confirms the hooks saw the full color pass.
fn refresh(m: &Memory, manager: InGameIdler, mode: i32, require_color: bool) -> GResult<()> {
    with_state(|s| s.ticket = Some(Ticket { mode, ..Default::default() }));
    let call = REFRESH.call(m, [manager.addr(), mode as usize, 0, 1]);
    let ticket = with_state(|s| s.ticket.take()).unwrap_or_default();
    call?;
    if manager.mode(m)? != mode || !ticket.validated || !ticket.rendered || (require_color && !ticket.applied) || ticket.error.is_some() {
        return Err(format!(
            "map refresh not confirmed: validated={} rendered={} applied={} error={:?}",
            ticket.validated, ticket.rendered, ticket.applied, ticket.error
        )
        .into());
    }
    Ok(())
}

/// Colors provinces, replacing the caller's previous coloring. Another
/// extension painting later takes over the map. Only extensions color the map.
pub fn paint(caller: Caller, colors: &[MapColor]) -> GResult<()> {
    let extension = caller.extension(COLORING)?;
    let Session { m, ctx, .. } = Session::open(caller)?;
    paint_extension(m, &ctx, extension, colors)
}

/// Removes the caller's coloring and restores the map mode from before.
pub fn clear(caller: Caller) -> GResult<()> {
    let extension = caller.extension(COLORING)?;
    let Session { m, ctx, .. } = Session::open(caller)?;
    clear_extension(m, &ctx, extension)
}

/// Upper bound of known game map modes (including `0x4d` scorched earth,
/// `0x4e` expand infrastructure, and `0x4f` parliament seats).
const MAX_KNOWN_MODE: i32 = 0x4f;

fn is_known_mode(mode: i32) -> bool {
    (0..=MAX_KNOWN_MODE).contains(&mode)
}

/// Replaces `extension`'s coloring (memory order B, G, R, A per province).
fn paint_extension(m: &Memory, ctx: &game::Ctx, extension: usize, colors: &[MapColor]) -> GResult<()> {
    if colors.is_empty() || colors.len() > game::MAX_PROVINCES {
        return fail(Status::InvalidArgument, "color list is empty or too long");
    }
    let manager = manager(m, ctx)?;
    with_state(|s| -> GResult<()> {
        if let Some((old, _)) = s.saved {
            if old != manager {
                return Err("map manager changed during coloring".to_string().into());
            }
        } else {
            let mode = manager.mode(m)?;
            if !is_known_mode(mode) {
                return Err(format!("unexpected map mode {mode}").into());
            }
            s.saved = Some((manager, mode));
        }
        s.coloring.paint(extension, colors);
        Ok(())
    })?;
    if let Err(e) = refresh(m, manager, PAINT_MODE, true) {
        let restored = restore(m, ctx);
        return Err(format!("{}; restore: {:?}", e.message, restored.err().map(|r| r.message)).into());
    }
    Ok(())
}

fn restore(m: &Memory, ctx: &game::Ctx) -> GResult<()> {
    let saved = with_state(|s| {
        s.coloring.clear();
        s.saved
    });
    if let Some((object, mode)) = saved {
        if manager(m, ctx)? != object {
            with_state(|s| s.saved = None);
            return Err("map manager changed before restoring".to_string().into());
        }
        refresh(m, object, mode, false)?;
        with_state(|s| s.saved = None);
    }
    Ok(())
}

fn clear_extension(m: &Memory, ctx: &game::Ctx, extension: usize) -> GResult<()> {
    if !with_state(|s| s.coloring.shows(extension)) {
        return Ok(());
    }
    restore(m, ctx)
}

/// Drops coloring state at a session change, restoring the mode when the
/// same map is still there. Told by the sessions (`eu4_harmony_core_session::sessions`) at the
/// new session's first frame.
pub fn reset_session() {
    let saved = with_state(|s| {
        s.coloring = Coloring::default();
        s.saved.take()
    });
    let Some(m) = eu4_harmony_core_native::memory() else { return };
    let Some((old, old_mode)) = saved else { return };
    let ctx = match game::context(m) {
        Ok(ctx) => ctx,
        Err(e) => {
            log!("map: cannot restore map mode after session change (context unavailable): {}", e.message);
            return;
        }
    };
    let current = match manager(m, &ctx) {
        Ok(current) => current,
        Err(e) => {
            log!("map: cannot restore map mode after session change (manager unavailable): {}", e.message);
            return;
        }
    };
    let current_mode = match current.mode(m) {
        Ok(mode) => mode,
        Err(e) => {
            log!("map: cannot read current map mode after session change: {e}");
            return;
        }
    };
    let target = if current == old && current_mode == PAINT_MODE { old_mode } else { current_mode };
    if is_known_mode(target) {
        if let Err(e) = refresh(m, current, target, false) {
            log!("map: restoring after session change failed: {}", e.message);
        }
    } else {
        log!("map: cannot restore unknown map mode {target} after session change");
    }
}

/// Extensions whose coloring another extension replaced since the last call.
pub fn take_lost() -> Vec<usize> {
    with_state(|s| s.coloring.take_lost())
}

/// Releases a stopped extension's coloring.
pub fn release(extension: usize) {
    let Some(m) = eu4_harmony_core_native::memory() else {
        return;
    };
    if let Ok(ctx) = game::context(m) {
        if let Err(e) = clear_extension(m, &ctx, extension) {
            log!("map: release failed: {}", e.message);
        }
    }
}

/// Captures the player's regular map mode before an in-game load resets it to
/// terrain (`0x5d05ce`). When an extension is temporarily painting the map in
/// unrest mode, returns the player's saved mode instead.
pub fn mode_before_load(m: &Memory, manager: usize) -> Option<i32> {
    let manager = InGameIdler::from_addr(manager)?;
    if manager.vslot(m, InGameIdler::REFRESH).ok() != Some(m.at(REFRESH)) {
        return None;
    }
    let current = manager.mode(m).ok()?;
    let previous = manager.previous_mode(m).ok().unwrap_or(POLITICAL_MODE);
    let painted_saved = with_state(|s| s.saved.filter(|&(old, _)| old == manager).map(|(_, mode)| mode));
    Some(choose_restored_mode(current, previous, painted_saved))
}

/// Restores `mode` on `manager` after an in-game load has rebuilt the session
/// interface (`0x81af10` skips its own refresh while `+0x460` is set). Forces
/// a full refresh so map names, province colors, and rebuilt map mode button
/// highlights all match.
pub fn restore_after_load(m: &Memory, manager: usize, mode: i32) {
    let Some(manager) = InGameIdler::from_addr(manager) else {
        return;
    };
    if !is_restorable_mode(mode) || manager.vslot(m, InGameIdler::REFRESH).ok() != Some(m.at(REFRESH)) {
        return;
    }
    match REFRESH.call(m, [manager.addr(), mode as usize, 0, 1]) {
        Ok(_) => log!("map: restored map mode {mode} after in-game load"),
        Err(e) => log!("map: restoring map mode {mode} after in-game load failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(province: u32) -> MapColor {
        MapColor { province, rgba: [1, 2, 3, 4] }
    }

    #[test]
    fn the_last_extension_to_color_the_map_shows_and_the_one_it_replaced_is_told() {
        let mut coloring = Coloring::default();
        coloring.paint(1, &[color(151)]);
        assert!(coloring.shows(1));
        assert_eq!(coloring.colors.get(&151), Some(&[3, 2, 1, 4]), "kept in memory order, B, G, R, A");
        coloring.paint(1, &[color(152)]);
        assert!(coloring.take_lost().is_empty(), "an extension replacing its own coloring loses nothing");
        assert_eq!(coloring.colors.keys().collect::<Vec<_>>(), [&152]);
        coloring.paint(2, &[color(151)]);
        assert!(coloring.shows(2) && !coloring.shows(1));
        assert_eq!(coloring.take_lost(), [1]);
        assert!(coloring.take_lost().is_empty());
        coloring.clear();
        assert!(!coloring.shows(2) && coloring.colors.is_empty());
    }

    #[test]
    fn restorable_modes_match_the_54_regular_in_game_map_modes() {
        let count = (0..=0x54).filter(|&mode| is_restorable_mode(mode)).count();
        assert_eq!(count, 54);
        // Regular modes, including terrain (0), political (1), diplomacy (5), and parliament seats (0x4f).
        for mode in [0, 1, 2, 3, 4, 5, 12, 0x24, 0x36, 0x45, 0x4a, 0x4f] {
            assert!(is_restorable_mode(mode), "mode {mode:#x} should be restorable");
        }
        // Temporary, frontend preview, invalid, and debug modes are excluded.
        for mode in [-1, 0x0d, 0x25, 0x26, 0x28, 0x30, 0x31, 0x32, 0x49, 0x50, 0x51, 0x52, 0x53, 0x54, 0x55] {
            assert!(!is_restorable_mode(mode), "mode {mode:#x} should not be restorable");
        }
    }

    #[test]
    fn restored_mode_keeps_regular_modes_and_falls_back_from_temporary_ones() {
        // Keeps the player's regular mode, including terrain (0) and diplomacy (5).
        assert_eq!(choose_restored_mode(0, 1, None), 0);
        assert_eq!(choose_restored_mode(5, 1, None), 5);
        // Temporary panel modes (timeline 0x25, macrobuilder 0x30) fall back to the previous regular mode.
        assert_eq!(choose_restored_mode(0x25, 4, None), 4);
        assert_eq!(choose_restored_mode(0x30, 5, None), 5);
        // When both current and previous are temporary or invalid, falls back to political (1).
        assert_eq!(choose_restored_mode(0x25, 0x30, None), POLITICAL_MODE);
        assert_eq!(choose_restored_mode(0x49, -1, None), POLITICAL_MODE);
        // Extension coloring in unrest mode (12) restores the player's saved mode instead.
        assert_eq!(choose_restored_mode(PAINT_MODE, 1, Some(4)), 4);
        // Saved mode is ignored when the player already switched away from unrest mode.
        assert_eq!(choose_restored_mode(5, 1, Some(4)), 5);
    }

    #[test]
    fn known_modes_cover_up_to_parliament_seats_and_keep_macrobuilder() {
        for mode in [0, 1, 0x30, 0x4c, 0x4d, 0x4e, 0x4f] {
            assert!(is_known_mode(mode), "mode {mode:#x} should be accepted");
        }
        for mode in [-1, 0x50, 0x55] {
            assert!(!is_known_mode(mode), "mode {mode:#x} should be rejected");
        }
    }
}
