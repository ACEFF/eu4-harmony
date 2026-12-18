//! One native tooltip presentation seam. The game still picks its element,
//! times delayed text, lays out colors and line breaks, rebuilds only changed
//! text, and places the tooltip within the screen. Framework-owned targets
//! replace the final content (research/panel-entry-text.md), while ellipsized
//! single-line edit boxes and ellipsized read-only text boxes (including
//! `alwaystransparent = yes` overlays) merge their full text into the main
//! string while keeping any native delayed text and flags intact.
use super::tooltip_state::{self, with_handoff, Content, Handoff};
use super::truncated_text::{self, ClientCursor};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::{
    game_string,
    hooks::Call,
    memory::Memory,
    objects::{GuiElement, GuiScene, NativeString},
    points::Point,
};
pub use tooltip_state::{clear, discard_late, draw_late};

const PRESENT: usize = 0x1415390;
const HIT: usize = 0x14debe0;
const HIT_RETURN: usize = 0x141548f;
const CONTENT: usize = 0x1415bf0;
const HIT_ELEMENT: usize = 8;

fn before(_: &mut Call) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        with_handoff(Handoff::begin);
    }
}

fn after(call: &mut Call) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        with_handoff(|handoff| handoff.end(call.faulted()));
    }
}

fn hit_after(call: &mut Call) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread()
        && with_handoff(|handoff| handoff.presenting())
        && !call.faulted()
        && call.caller() == call.memory().at(HIT_RETURN)
    {
        let m = call.memory();
        match m.ptr(call.arg(1) + HIT_ELEMENT) {
            Ok(element) => {
                tooltip_state::hit(element);
                let cursor_ptr = call.arg(2);
                if cursor_ptr != 0 {
                    if let Some(truncated) = m
                        .i32(cursor_ptr)
                        .and_then(|x| m.i32(cursor_ptr + 4).map(|y| ClientCursor { x, y }))
                        .ok()
                        .and_then(|cursor| truncated_text::find_at(&m, GuiScene::from_addr(call.arg(0)), cursor, GuiElement::from_addr(element)))
                    {
                        tooltip_state::hit_truncated(truncated);
                    }
                }
            }
            Err(e) => log_once!("tooltips: cannot read hit element during tooltip presentation: {e}"),
        }
    }
}

fn content_before(call: &mut Call) {
    if eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() || !with_handoff(|handoff| handoff.presenting()) {
        return;
    }
    let framework = super::framework_tooltip_at();
    let content = with_handoff(|handoff| handoff.content(framework));
    let m = call.memory();
    let aggregate = call.arg(1);
    let text = match content {
        Some(Content::Framework(text)) => {
            if let Err(e) = tooltip_state::showing(&m, call.arg(0), &text) {
                tooltip_state::clear();
                log!("native self-drawn tooltip binding: {e}");
            }
            Some(text)
        }
        Some(Content::Managed { target, truncated_text_box }) => {
            let managed = crate::windows::managed_tooltip(target).or_else(|| crate::ui::managed_tooltip(target)).or_else(|| super::multiplayer_tooltip(target));
            if managed.is_none() {
                let mut read_main =
                    || match NativeString::from_addr(aggregate).ok_or_else(|| format!("invalid game string at {aggregate:#x}")).and_then(|s| s.read(&m)) {
                        Ok(text) => Some(text),
                        Err(e) => {
                            log_once!("tooltip merge: failed to read native main string: {e}");
                            None
                        }
                    };
                if let Some(merged) = super::edit_box_tooltip(&m, target, &mut read_main)
                    .or_else(|| truncated_text_box.and_then(|tb| truncated_text::resolve_tooltip(&m, tb, &mut read_main)))
                {
                    if let Err(e) = replace_main(&m, aggregate, &merged) {
                        log!("tooltip merge failed: {e}");
                    }
                }
                return;
            }
            managed
        }
        None => None,
    };
    // None is an unmanaged hit: preserve both native strings and every flag.
    // Some(empty) is an explicitly empty or hidden managed target.
    let Some(text) = text else { return };
    if let Err(e) = replace(&m, aggregate, &text) {
        log!("tooltip content replacement failed: {e}");
    }
}

fn replace_main(m: &Memory, aggregate: usize, text: &[u8]) -> Result<()> {
    let empty = game_string::empty().map(usize::to_le_bytes);
    game_string::destroy_checked(m, aggregate)?;
    m.write(aggregate, empty.as_flattened())?;
    if !text.is_empty() {
        game_string::append_checked(m, aggregate, text)?;
    }
    Ok(())
}

fn replace(m: &Memory, aggregate: usize, text: &[u8]) -> Result<()> {
    let empty = game_string::empty().map(usize::to_le_bytes);
    for offset in [0, game_string::OBJECT] {
        let string = aggregate + offset;
        game_string::destroy_checked(m, string)?;
        m.write(string, empty.as_flattened())?;
    }
    if !text.is_empty() {
        game_string::append_checked(m, aggregate, text)?;
    }
    Ok(())
}

pub fn points() -> Vec<Point> {
    let mut points = vec![
        Point::observe(PRESENT, "48 89 5c 24 08 55 56 57 41 54 41 55 41 56 41 57", "native tooltip presentation", 2, Some(before), Some(after)),
        Point::observe(HIT, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55", "native tooltip cursor hit", 3, None, Some(hit_after)),
        Point::keep(0x1415483usize, "48 8b 88 c0 00 00 00 e8 51 97 0c 00 4c 8b 74 24 38", "tooltip uses the scene cursor hit"),
        Point::keep(0x14dedfbusize, "48 8b 46 08 49 89 44 24 08", "tooltip hit element pair").uses(&[HIT_ELEMENT]),
        Point::keep(0x81f4e5usize, "48 8d 73 20 48 8d 6f 20", "tooltip delayed string").uses(&[game_string::OBJECT]),
        Point::observe(CONTENT, "48 89 5c 24 08 48 89 74 24 18 48 89 7c 24 20 55", "native tooltip final content", 2, Some(content_before), None),
    ];
    points.extend(tooltip_state::points());
    points
}
