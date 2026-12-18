//! What a world reset leaves of a session, which vanilla never meets
//! outside a load, whose save sets it again: put back as a new start has it.
use eu4_harmony_core_native::{
    memory::Memory,
    objects::{Achievements, Religion, ReligionDatabase, World},
    points::{GameFunction, Point},
};
use std::sync::Mutex;

/// Clears the three process-wide Nation Designer containers (`0x2357cc8`
/// design map, `0x2357cd8` owner map, `0x2357ce8` country-index vector).
/// Vanilla calls this when starting a session (`0x4684f0`) or being kicked
/// from a multiplayer lobby (`0x111d7d5`), never during `ResetGame`
/// (`0x210000`), because leaving single-player setup restarts the process.
const CLEAR_CUSTOM_NATIONS: GameFunction<0> = GameFunction::at(0x468430);
const CUSTOM_NATION_DESIGNS_SIZE: usize = 0x2357cd0;
const CUSTOM_NATION_OWNERS_SIZE: usize = 0x2357ce0;
const CUSTOM_NATION_INDICES: usize = 0x2357ce8;

/// The Empire's religion and heretic religion the game's definitions give,
/// as the religions have them at the first main menu of the process, before
/// any session.
static DEFINED_RELIGIONS: Mutex<Option<(Religion, Religion)>> = Mutex::new(None);

/// The repair as the sessions see it ([`super::REPAIRS`]).
pub(super) const REPAIR: super::Repair =
    super::Repair { points, main_menu_shown: Some(main_menu_shown), world_reset: Some(world_reset), after_history: Some(after_history), ..super::Repair::NONE };

/// After every world reset, of the world `world`: what it leaves of the
/// session is put back as a new start has it ([`as_a_new_start`]). A load
/// sets it again from its save.
fn world_reset(m: &Memory, world: usize) {
    let fixed = World::from_addr(world).ok_or_else(|| "no world".to_string()).and_then(|w| as_a_new_start(m, w, true));
    match fixed {
        Ok(found) if found.is_empty() => {}
        Ok(found) => log!("repair: the world reset left {found}; put back as a new start has them"),
        Err(e) => log!("repair: what the world reset leaves was not put back: {e}"),
    }
}

/// The main menu showed: the first time, the Empire's religions as the
/// definitions give them are kept, for [`as_a_new_start`].
fn main_menu_shown(m: &Memory) {
    let mut defined = DEFINED_RELIGIONS.lock().unwrap_or_else(|e| e.into_inner());
    if defined.is_some() {
        return;
    }
    let read = (|| -> eu4_harmony_core_base::Result<_> {
        let manager = ReligionDatabase::current(m)?.ok_or_else(|| "no religions yet".to_string())?;
        Ok((manager.original_hre(m)?, manager.original_hre_heretic(m)?))
    })();
    match read {
        Ok((Some(hre), Some(heretic))) => *defined = Some((hre, heretic)),
        Ok((hre, heretic)) => log_once!(
            "repair: main menu showed null HRE religions (hre={:#x}, heretic={:#x}); HRE religion restore skipped",
            hre.map_or(0, Religion::addr),
            heretic.map_or(0, Religion::addr)
        ),
        Err(e) => log_once!("repair: cannot capture HRE religions at main menu: {e}"),
    }
}

/// Puts back what a world reset leaves of a session as a new start has it:
/// the Empire's religious status and its religions; and, when `achievements`,
/// the campaign's achievements. Answers what it found otherwise.
pub(super) fn as_a_new_start(m: &Memory, world: World, with_achievements: bool) -> eu4_harmony_core_base::Result<String> {
    let mut found = Vec::new();
    let status = world.hre_religion_status(m)?;
    if status != 0 {
        world.set_hre_religion_status(m, 0)?;
        found.push(format!("the Empire's religious status {status}"));
    }
    if with_achievements && world.cloud_ironman(m)? {
        world.set_cloud_ironman(m, false)?;
        found.push("the cloud ironman flag".to_string());
    }
    let defined = *DEFINED_RELIGIONS.lock().unwrap_or_else(|e| e.into_inner());
    if let (Some((hre, heretic)), Some(manager)) = (defined, ReligionDatabase::current(m)?) {
        if manager.hre(m)? != Some(hre) {
            manager.set_hre(m, Some(hre))?;
            found.push(format!("the Empire's religion at {:#x}", ReligionDatabase::HRE));
        }
        if manager.original_hre(m)? != Some(hre) {
            manager.set_original_hre(m, Some(hre))?;
            found.push(format!("the Empire's religion at {:#x}", ReligionDatabase::ORIGINAL_HRE));
        }
        if manager.hre_heretic(m)? != Some(heretic) {
            manager.set_hre_heretic(m, Some(heretic))?;
            found.push(format!("the Empire's religion at {:#x}", ReligionDatabase::HRE_HERETIC));
        }
        if manager.original_hre_heretic(m)? != Some(heretic) {
            manager.set_original_hre_heretic(m, Some(heretic))?;
            found.push(format!("the Empire's religion at {:#x}", ReligionDatabase::ORIGINAL_HRE_HERETIC));
        }
    }
    if with_achievements {
        if let Some(manager) = Achievements::current(m)? {
            let mut cleared = 0;
            for list in [manager.when_possible(), manager.when_not(), manager.completed()] {
                let (begin, end) = list.bounds(m)?;
                cleared += end.saturating_sub(begin) / 2;
                list.set_end(m, begin)?;
            }
            if cleared != 0 {
                found.push(format!("{cleared} achievement(s)"));
            }
        }
    }
    if with_achievements {
        let designs = m.u64(m.at(CUSTOM_NATION_DESIGNS_SIZE))? as usize;
        let owners = m.u64(m.at(CUSTOM_NATION_OWNERS_SIZE))? as usize;
        let indices_at = m.at(CUSTOM_NATION_INDICES);
        let (begin, end) = (m.ptr(indices_at)?, m.ptr(indices_at + 8)?);
        let indices = end.saturating_sub(begin) / 4;
        if designs != 0 || owners != 0 || indices != 0 {
            let _letting_go = super::LettingGo::new("new_start");
            CLEAR_CUSTOM_NATIONS.call(m, [])?;
            found.push(format!("{designs} custom nation design(s), {owners} owner(s), {indices} index entry(s)"));
        }
    }
    Ok(found.join(", "))
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(
            CLEAR_CUSTOM_NATIONS,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b 1d 87 f8 ee 01 48 8d 15 80 f8 ee 01 48 8d 0d 79 f8 ee 01 4c 8b 43 08",
            "clear custom nation designer globals",
        ),
        Point::keep(0x46846ausize, "48 c7 05 5b f8 ee 01 00 00 00 00", "custom nation design map size").uses(&[CUSTOM_NATION_DESIGNS_SIZE]),
        Point::keep(0x468484usize, "f3 0f 7f 05 5c f8 ee 01", "custom nation country index vector").uses(&[CUSTOM_NATION_INDICES]),
        Point::keep(0x4684deusize, "48 c7 05 f7 f7 ee 01 00 00 00 00", "custom nation owner map size").uses(&[CUSTOM_NATION_OWNERS_SIZE]),
    ]
}

/// Resets the achievements' expected player tag (`achievements+0x80`) back to
/// `---` (`EMPTY_PLAYER_TAG`), as a fresh process has it at the main menu.
///
/// This runs only after a history reset (in-process return or leaving single
/// player setup), never inside `world_reset`, because main-menu save selection
/// (`0x10ef410` / `0x1130bb0`) writes the save's player tag into
/// `achievements+0x80` before calling the save loader's world reset.
fn clear_achievement_player_tag(m: &Memory) -> eu4_harmony_core_base::Result<bool> {
    let Some(manager) = Achievements::current(m)? else {
        return Ok(false);
    };
    if manager.player_tag(m)?.0 != Achievements::EMPTY_PLAYER_TAG {
        manager.set_player_tag(m, eu4_harmony_core_native::objects::campaign::Tag(Achievements::EMPTY_PLAYER_TAG))?;
        return Ok(true);
    }
    Ok(false)
}

/// After a world reset that read the game's history: the Empire's history
/// sets its emperors on countries that still have the old session's
/// religions, and the game then takes the Empire's religious status and
/// religions as changed. They are put back as a new start has them, and any
/// expected achievement player tag from the previous session or setup save is
/// cleared back to `---` so the main menu starts from the same state as a
/// fresh process even when `continue_game.json` is absent or unreadable.
fn after_history(m: &Memory) {
    let fixed = World::current(m).and_then(|world| match world {
        Some(w) => as_a_new_start(m, w, false),
        None => Err("no world".to_string()),
    });
    match fixed {
        Ok(found) if found.is_empty() => {}
        Ok(found) => log!("repair: the history left {found}; put back as a new start has them"),
        Err(e) => log!("repair: what the history leaves was not put back: {e}"),
    }
    match clear_achievement_player_tag(m) {
        Ok(true) => log!("repair: cleared the expected achievement player tag after history reset"),
        Ok(false) => {}
        Err(e) => log!("repair: the expected achievement player tag was not cleared: {e}"),
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use eu4_harmony_core_native::objects::campaign::globals;
    use eu4_harmony_core_native::test_image::{Image, Object};

    #[test]
    fn clear_achievement_player_tag_resets_stale_tag_and_skips_empty() {
        let mut spa_bytes = [0u8; 8];
        spa_bytes[0..3].copy_from_slice(b"SPA");
        spa_bytes[4..6].copy_from_slice(&99u16.to_le_bytes());
        spa_bytes[7] = 1;
        let spa = u64::from_le_bytes(spa_bytes);

        let ach = Object::new(Achievements::PLAYER_TAG + 8).u64(Achievements::PLAYER_TAG, spa);
        let image = Image::new();
        image.u64(globals::ACHIEVEMENTS, ach.at() as u64);
        let m = image.memory();

        assert!(clear_achievement_player_tag(m).unwrap());
        assert_eq!(Achievements::from_addr(ach.at()).unwrap().player_tag(m).unwrap().0, Achievements::EMPTY_PLAYER_TAG);
        assert!(!clear_achievement_player_tag(m).unwrap());

        let no_ach = Image::new();
        no_ach.u64(globals::ACHIEVEMENTS, 0);
        assert!(!clear_achievement_player_tag(no_ach.memory()).unwrap());
    }
}
