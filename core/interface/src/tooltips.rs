//! One native tooltip presentation seam. The game still picks its element,
//! times delayed text, lays out colors and line breaks, rebuilds only changed
//! text, and places the tooltip within the screen. Framework-owned targets
//! replace the final content (research/panel-entry-text.md), framework UI
//! surfaces suppress the native tooltip while drawing their own, and ellipsized
//! single-line edit boxes and read-only text boxes (including
//! `alwaystransparent = yes` overlays) merge their full text into the main
//! string while keeping any native delayed text and flags intact.
use super::truncated_text::{self, ClientCursor};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::{
    game_string,
    hooks::Call,
    memory::Memory,
    objects::{GuiElement, GuiScene, GuiTextBox, NativeString},
    points::Point,
};
use std::sync::Mutex;

const PRESENT: usize = 0x1415390;
const HIT: usize = 0x14debe0;
const HIT_RETURN: usize = 0x141548f;
const CONTENT: usize = 0x1415bf0;
const ARMY_PANEL_TOOLTIP: usize = 0x1453b70;
const IDLER_TOOLTIP: usize = 0xb81870;
const HIT_ELEMENT: usize = 8;

#[derive(Default)]
struct Presentation {
    target: Option<usize>,
    truncated_text_box: Option<GuiTextBox>,
}

#[derive(Debug, PartialEq, Eq)]
enum Content {
    Suppress,
    Managed { target: usize, truncated_text_box: Option<GuiTextBox> },
}

/// Per-presentation hit tracker scoped to one `0x1415390` call on the main
/// thread. Native hit observers record the target and any ellipsized text box;
/// `0x1415bf0` consumes the resolved action.
struct PresentationTracker {
    active: Option<Presentation>,
}

impl PresentationTracker {
    const fn new() -> Self {
        Self { active: None }
    }

    fn begin(&mut self) {
        self.active = Some(Presentation::default());
    }

    fn end(&mut self) {
        self.active = None;
    }

    fn presenting(&self) -> bool {
        self.active.is_some()
    }

    fn hit(&mut self, target: usize) {
        if let Some(presentation) = &mut self.active {
            presentation.target = Some(target);
        }
    }

    fn hit_truncated(&mut self, text_box: GuiTextBox) {
        if let Some(presentation) = &mut self.active {
            presentation.truncated_text_box = Some(text_box);
        }
    }

    fn resolve(&self, over_framework_ui: bool) -> Option<Content> {
        let presentation = self.active.as_ref()?;
        if over_framework_ui {
            Some(Content::Suppress)
        } else {
            presentation.target.map(|target| Content::Managed { target, truncated_text_box: presentation.truncated_text_box })
        }
    }
}

static TRACKER: Mutex<PresentationTracker> = Mutex::new(PresentationTracker::new());

fn with_tracker<T>(f: impl FnOnce(&mut PresentationTracker) -> T) -> T {
    f(&mut TRACKER.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Records the hovered element hit during tooltip presentation (including the
/// alternative camera path whose scene lookup differs from normal cursor hits).
fn hit(element: usize) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        with_tracker(|tracker| tracker.hit(element));
    }
}

fn army_panel_tooltip_after(call: &mut Call) {
    if call.result() == Some(call.arg(1)) {
        hit(call.arg(2));
    }
}

fn idler_tooltip_after(call: &mut Call) {
    if !call.faulted() {
        hit(call.arg(2));
    }
}

fn hit_truncated(text_box: GuiTextBox) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        with_tracker(|tracker| tracker.hit_truncated(text_box));
    }
}

fn before(_: &mut Call) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        with_tracker(PresentationTracker::begin);
    }
}

fn after(_: &mut Call) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread() {
        with_tracker(PresentationTracker::end);
    }
}

fn hit_after(call: &mut Call) {
    if eu4_harmony_core_base::thread_id() == eu4_harmony_core_base::main_thread()
        && with_tracker(|tracker| tracker.presenting())
        && !call.faulted()
        && call.caller() == call.memory().at(HIT_RETURN)
    {
        let m = call.memory();
        match m.ptr(call.arg(1) + HIT_ELEMENT) {
            Ok(element) => {
                hit(element);
                let cursor_ptr = call.arg(2);
                if cursor_ptr != 0 {
                    if let Some(truncated) = m
                        .i32(cursor_ptr)
                        .and_then(|x| m.i32(cursor_ptr + 4).map(|y| ClientCursor { x, y }))
                        .ok()
                        .and_then(|cursor| truncated_text::find_at(&m, GuiScene::from_addr(call.arg(0)), cursor, GuiElement::from_addr(element)))
                    {
                        hit_truncated(truncated);
                    }
                }
            }
            Err(e) => log_once!("tooltips: cannot read hit element during tooltip presentation: {e}"),
        }
    }
}

fn content_before(call: &mut Call) {
    if eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() || !with_tracker(|tracker| tracker.presenting()) {
        return;
    }
    let over_framework_ui = super::pointer_over_framework_ui();
    let content = with_tracker(|tracker| tracker.resolve(over_framework_ui));
    let m = call.memory();
    let aggregate = call.arg(1);
    let text = match content {
        Some(Content::Suppress) => Some(Vec::new()),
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
    // Some(empty) is a suppressed framework-UI hit or an explicitly empty/hidden managed target.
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
    vec![
        Point::observe(PRESENT, "48 89 5c 24 08 55 56 57 41 54 41 55 41 56 41 57", "native tooltip presentation", 2, Some(before), Some(after)),
        Point::observe(HIT, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55", "native tooltip cursor hit", 3, None, Some(hit_after)),
        Point::keep(0x1415483usize, "48 8b 88 c0 00 00 00 e8 51 97 0c 00 4c 8b 74 24 38", "tooltip uses the scene cursor hit"),
        Point::keep(0x14dedfbusize, "48 8b 46 08 49 89 44 24 08", "tooltip hit element pair").uses(&[HIT_ELEMENT]),
        Point::keep(0x81f4e5usize, "48 8d 73 20 48 8d 6f 20", "tooltip delayed string").uses(&[game_string::OBJECT]),
        Point::observe(CONTENT, "48 89 5c 24 08 48 89 74 24 18 48 89 7c 24 20 55", "native tooltip final content", 2, Some(content_before), None),
        Point::observe(ARMY_PANEL_TOOLTIP, "48 89 5c 24 08 48 89 74 24 10 55 57 41 54 41 56", "army panel tooltip", 3, None, Some(army_panel_tooltip_after)),
        Point::observe(IDLER_TOOLTIP, "48 89 5c 24 08 48 89 54 24 10 55 56 57 41 54 41", "the map manager's tooltip", 3, None, Some(idler_tooltip_after)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_targets_belong_only_to_the_current_presentation_call() {
        let tb = GuiTextBox::from_addr(34).unwrap();
        let mut tracker = PresentationTracker::new();
        tracker.hit(9);
        tracker.hit_truncated(tb);
        assert_eq!(tracker.resolve(false), None);
        assert_eq!(tracker.resolve(true), None);

        tracker.begin();
        assert_eq!(tracker.resolve(false), None);
        tracker.hit(12);
        tracker.hit_truncated(tb);
        // Subsequent provider hit notifications keep the detected truncated text box.
        tracker.hit(12);
        assert_eq!(tracker.resolve(false), Some(Content::Managed { target: 12, truncated_text_box: Some(tb) }));
        // Hovering framework UI always suppresses the native tooltip.
        assert_eq!(tracker.resolve(true), Some(Content::Suppress));

        tracker.end();
        assert!(!tracker.presenting());
        tracker.begin();
        assert_eq!(tracker.resolve(false), None);
        tracker.end();
    }
}
