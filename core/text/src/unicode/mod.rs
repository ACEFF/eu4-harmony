//! The Unicode module (GLOSSARY, ADR built-in-unicode-module): the game keeps,
//! draws and takes input of text as UTF-8. Its dependency points install with
//! the rest of the framework, all or none
//! (ADR framework-succeeds-or-fails-as-a-whole).
mod achievements;
mod breaks;
mod buttons;
mod costs;
mod distance;
mod edit_box;
pub mod edit_box_view;
mod fill;
mod fitted_text;
mod floating_text;
mod font_load;
mod framework_fonts;
mod glyphs;
mod ingest;
mod input;
mod main_text;
mod map_field;
mod map_names;
mod outline;
mod pages;
mod pinyin;
mod pixels;
mod search;
mod strings;
mod text_height;
mod text_loops;
mod text_width;

use eu4_harmony_core_native::{physfs::File, points::Point, splice::Plan};

/// Framework font files mounted into the game's file system at startup.
pub fn files() -> Vec<File> {
    framework_fonts::files()
}

/// Adds Unicode module splices (framework fonts and map distance-field shader)
/// to the startup file-splice plan.
pub fn plan(plan: &mut Plan) {
    framework_fonts::plan(plan);
    map_field::plan(plan);
}

/// Grows any font pages that asked for room, called on the main thread before Present.
pub fn grow_pages() {
    fill::grow_pages();
}

/// Drains deferred shared-page growth and Windows-1252 own-glyph backfills on
/// the main thread before post-loading UI widgets build cached button textures.
pub fn drain_pending_own_pages() {
    fill::drain_pending_own_pages();
}

/// Wires the predicate checked before button/tooltip layout grows a committed
/// system font page inline on the OS main thread.
pub fn set_can_grow_inline(f: fn() -> bool) {
    fill::set_can_grow_inline(f);
}

/// Clears cached D3D9 text-texture metadata before a device reset.
pub fn on_device_reset() {
    pixels::clear_caches();
}

/// Drops any font pages and Direct3D 9 COM references still retained at
/// shutdown before the game releases its Direct3D 9 device.
pub fn release_d3d9() -> usize {
    fill::release_d3d9()
}

/// Installs pre-parsed above-0xFF glyphs for `font` from `.fnt` virtual `path`
/// and updates startup glyph counts.
pub fn install_preparsed_font_glyphs(font: usize, path: &str, entries: &[glyphs::HighGlyph], duplicates: u64) {
    font_load::record_loaded(entries.len() as u64, duplicates);
    glyphs::install_preparsed(font, path, entries);
}

/// Checks whether the above-0xFF glyphs loaded natively for `font` match the
/// pre-parsed `entries` (for `font-parse` checked mode).
pub fn verify_preparsed_font_glyphs(font: usize, entries: &[glyphs::HighGlyph]) -> bool {
    glyphs::matches_preparsed(font, entries)
}
/// Logs Unicode text-rendering timing costs when the reporting interval elapses.
pub fn log_costs_when_due() {
    costs::log_when_due();
}

/// Forces every font page to request growth on the next main-thread Present (dev switch).
#[cfg(feature = "dev")]
pub fn want_room_everywhere() {
    fill::want_room_everywhere();
}

pub fn points() -> Vec<Point> {
    let mut points = font_load::points();
    points.extend(fill::points());
    points.extend(ingest::points());
    points.extend(main_text::points());
    points.extend(fitted_text::points());
    points.extend(buttons::points());
    points.extend(floating_text::points());
    points.extend(text_height::points());
    points.extend(strings::points());
    points.extend(achievements::points());
    points.extend(map_names::points());
    points.extend(map_field::points());
    points.extend(text_width::points());
    points.extend(input::points());
    points.extend(edit_box::points());
    points.extend(edit_box_view::points());
    points.extend(pixels::points());
    points.extend(search::points());
    points
}

/// Logs what the module did while the game loaded, once, from the main menu.
pub fn log_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let (kept, legacy, left, bomless) = ingest::localisation_counts();
        let (decoded, normalized, bom_skipped) = ingest::token_counts();
        let (loaded, duplicates) = font_load::loaded();
        let (sets, shared) = glyphs::shared_sets();
        log!("unicode: {kept} localisation entries kept ({legacy} with legacy escapes, {bomless} BOM-less UTF-8 files, {left} left to the game); {loaded} font glyphs above 0xFF ({duplicates} duplicates), kept as {sets} shared sets of {shared} in all; {bom_skipped} script UTF-8 BOMs skipped, {decoded} tokens with legacy escapes, {normalized} UTF-8 tokens normalized");
        costs::log_now();
        log!("memory at the main menu: {}", eu4_harmony_core_base::heap::summary());
    });
}
