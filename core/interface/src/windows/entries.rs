//! Native lifetime and slot layout of extension entry buttons on the panel
//! button strip (`floating_buttons`), behind an internal seam shared by the
//! running game and failure-injecting process tests.
use super::{ElementOps, Entry, Live, STRIP_SLOTS, TEXT_HIDE, TEXT_PLACE, TEXT_PLACE_SLOT, TEXT_SHOW};
use crate::{
    bound_element::{BoundElement, Hears, LiveElements, Look, Shown},
    native_gui,
};
use eu4_harmony_core_base::{pdx, Result};
use eu4_harmony_core_native::{
    game_text,
    layout::NativeObject,
    memory::Memory,
    objects::{
        gui::{classes, functions},
        GuiButton, GuiElement, GuiTextBox, GuiWindow, InGameIdler,
    },
};
use eu4_harmony_lua::windows::ResolvedEntry;
use std::sync::Mutex;

/// Geometry of the panel button strip (`floating_buttons`) extracted from the
/// active `.gui` file loaded by the game (vanilla or a UI overhaul mod).
#[derive(Clone, Debug, PartialEq)]
pub struct StripLayout {
    pub first_button: (i32, i32),
    pub step: (i32, i32),
    pub background_offset: (i32, i32),
    pub number_offset: (i32, i32),
    pub number_size: (i32, i32),
    pub number_font: String,
    pub orientation: String,
    /// Scale for 41x40 mod-supplied entry images when the strip is uniformly
    /// scaled (for example 1.2 in 2K UI or 1.8 in 4K UI).
    pub image_scale: Option<f32>,
}

impl StripLayout {
    pub fn vanilla() -> Self {
        Self {
            first_button: (-360, -58),
            step: (-45, 0),
            background_offset: (-2, 22),
            number_offset: (-4, 40),
            number_size: (50, 32),
            number_font: "vic_18".into(),
            orientation: "LOWER_RIGHT".into(),
            image_scale: None,
        }
    }

    pub fn from_window(text: &str, tokens: &[pdx::Token], window: pdx::Block) -> Self {
        let mut layout = Self::vanilla();
        let button_1 = pdx::find_named_child(text, tokens, window, Some("guiButtonType"), "f_button_1");
        let button_2 = pdx::find_named_child(text, tokens, window, Some("guiButtonType"), "f_button_2");
        let bg_1 = pdx::find_named_child(text, tokens, window, Some("iconType"), "menubar_floating_bg_1");
        let num_1 = pdx::find_named_child(text, tokens, window, Some("instantTextBoxType"), "floating_number_1");

        let pos_1 = button_1.and_then(|b| pdx::block_position(text, tokens, b));
        let pos_2 = button_2.and_then(|b| pdx::block_position(text, tokens, b));
        let bg_pos_1 = bg_1.and_then(|b| pdx::block_position(text, tokens, b));
        let num_pos_1 = num_1.and_then(|b| pdx::block_position(text, tokens, b));

        if let Some(p1) = pos_1 {
            layout.first_button = p1;
            if let Some(p2) = pos_2 {
                let delta = (p2.0 - p1.0, p2.1 - p1.1);
                if delta != (0, 0) && delta.0.abs() <= 250 && delta.1.abs() <= 250 {
                    layout.step = delta;
                }
            }
            if let Some(bg) = bg_pos_1 {
                layout.background_offset = (bg.0 - p1.0, bg.1 - p1.1);
            }
            if let Some(num) = num_pos_1 {
                layout.number_offset = (num.0 - p1.0, num.1 - p1.1);
            }
        }
        if let Some(orient) = button_1.and_then(|b| pdx::direct_value(text, tokens, b, "Orientation")) {
            if !orient.is_empty() {
                layout.orientation = orient.to_string();
            }
        }
        if let Some(num_block) = num_1 {
            if let Some(font) = pdx::direct_value(text, tokens, num_block, "font") {
                if !font.is_empty() {
                    layout.number_font = font.to_string();
                }
            }
            let max_w = pdx::direct_value(text, tokens, num_block, "maxWidth").and_then(|v| v.parse::<i32>().ok()).filter(|&v| v > 0);
            let max_h = pdx::direct_value(text, tokens, num_block, "maxHeight").and_then(|v| v.parse::<i32>().ok()).filter(|&v| v > 0);
            if let (Some(w), Some(h)) = (max_w, max_h) {
                layout.number_size = (w, h);
            }
        }
        layout.image_scale = derive_image_scale(layout.step, layout.background_offset);
        layout
    }

    pub fn button_at(&self, slot: i32) -> (i32, i32) {
        (self.first_button.0 + self.step.0 * slot, self.first_button.1 + self.step.1 * slot)
    }

    pub fn number_at(&self, slot: i32) -> (i32, i32) {
        let (bx, by) = self.button_at(slot);
        (bx + self.number_offset.0, by + self.number_offset.1)
    }

    pub fn background_initial(&self) -> (i32, i32) {
        (self.first_button.0 + self.background_offset.0, self.first_button.1 + self.background_offset.1)
    }
}

/// Derives a uniform scale factor for 41x40 mod-supplied entry images when both
/// the horizontal slot pitch and the vertical background offset scaled together.
fn derive_image_scale(step: (i32, i32), background_offset: (i32, i32)) -> Option<f32> {
    if step.0 == 0 || step.1 != 0 || background_offset.1 <= 0 {
        return None;
    }
    let sx = step.0.abs() as f32 / 45.0;
    let sy = background_offset.1 as f32 / 22.0;
    if !(0.5..=4.0).contains(&sx) || !(0.5..=4.0).contains(&sy) {
        return None;
    }
    if (sx - sy).abs() > 0.15 * sx.max(sy) || (sx - 1.0).abs() < 0.05 {
        return None;
    }
    Some((sx * 100.0).round() / 100.0)
}

#[derive(Default)]
struct RecordedLayout {
    source_path: Option<String>,
    layout: Option<StripLayout>,
}

static STRIP_LAYOUT_STATE: Mutex<RecordedLayout> = Mutex::new(RecordedLayout { source_path: None, layout: None });

/// Records the active strip layout parsed from `path`. The first file defining
/// `floating_buttons` wins (matching EU4's GUI loader); reloads of that same
/// file update the recorded layout.
pub fn record_layout(path: &str, layout: StripLayout) {
    let mut state = STRIP_LAYOUT_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let accept = state.source_path.as_deref().is_none_or(|prev| prev == path);
    if accept {
        state.source_path = Some(path.to_string());
        state.layout = Some(layout);
    }
}

pub(super) fn current_layout() -> StripLayout {
    STRIP_LAYOUT_STATE.lock().unwrap_or_else(|e| e.into_inner()).layout.clone().unwrap_or_else(StripLayout::vanilla)
}

pub struct EntrySpec {
    pub extension: usize,
    pub id: String,
    pub window: String,
    pub resolved: ResolvedEntry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FoundEntry {
    pub button: GuiButton,
    pub background: Option<GuiElement>,
    pub number: GuiTextBox,
}

pub(super) trait StripNative: ElementOps {
    fn strip(&mut self, idler: InGameIdler) -> Result<Option<GuiWindow>>;
    fn vanilla_shown(&mut self, strip: GuiWindow, index: usize) -> Result<bool>;
    fn vanilla_button_placed(&mut self, strip: GuiWindow, index: usize) -> Result<Option<(i32, i32)>>;
    fn find_entry(&mut self, strip: GuiWindow, button_name: &str, background_name: &str) -> Result<Option<FoundEntry>>;
    fn show_number(&mut self, number: GuiTextBox, previous: &mut Option<String>, text: String, at: (i32, i32)) -> Result<()>;
    fn place(&mut self, button: GuiButton, background: Option<GuiElement>, at: (i32, i32), background_offset: (i32, i32)) -> Result<(i32, i32)>;
}

struct GameStrip<'a> {
    m: &'a Memory,
}

impl ElementOps for GameStrip<'_> {
    fn listener(&mut self, object: usize, look: Look) -> Result<BoundElement> {
        LiveElements(self.m, Hears::Windows).listener(object, look)
    }
    fn subscribed(&mut self, element: &BoundElement) -> bool {
        LiveElements(self.m, Hears::Windows).subscribed(element)
    }
    fn link(&mut self, element: &mut BoundElement) -> Result<()> {
        LiveElements(self.m, Hears::Windows).link(element)
    }
    fn unlink(&mut self, element: &mut BoundElement) -> Result<()> {
        LiveElements(self.m, Hears::Windows).unlink(element)
    }
    fn apply(&mut self, element: &mut BoundElement, shown: &Shown) -> Result<()> {
        LiveElements(self.m, Hears::Windows).apply(element, shown)
    }
}

impl StripNative for GameStrip<'_> {
    fn strip(&mut self, idler: InGameIdler) -> Result<Option<GuiWindow>> {
        let Some(strip) = idler.panel_buttons(self.m)? else {
            return Ok(None);
        };
        if !strip.is_class(self.m, classes::WINDOW)? {
            return Ok(None);
        }
        Ok(Some(strip))
    }

    fn vanilla_shown(&mut self, strip: GuiWindow, index: usize) -> Result<bool> {
        let Some(button) = native_gui::lookup(self.m, strip, (GuiWindow::FIND_BUTTON, functions::FIND_BUTTON), &format!("f_button_{index}"))? else {
            return Ok(false);
        };
        button.visible(self.m)
    }

    fn vanilla_button_placed(&mut self, strip: GuiWindow, index: usize) -> Result<Option<(i32, i32)>> {
        let Some(button) = native_gui::lookup(self.m, strip, (GuiWindow::FIND_BUTTON, functions::FIND_BUTTON), &format!("f_button_{index}"))? else {
            return Ok(None);
        };
        if !button.is_class(self.m, classes::BUTTON)? {
            return Ok(None);
        }
        let mut resolved = 0u64;
        functions::PLACED.call(self.m, [button.addr(), &mut resolved as *mut u64 as usize])?;
        Ok(Some(super::unpack(resolved)))
    }

    fn find_entry(&mut self, strip: GuiWindow, button_name: &str, background_name: &str) -> Result<Option<FoundEntry>> {
        let Some(button) = native_gui::lookup(self.m, strip, (GuiWindow::FIND_BUTTON, functions::FIND_BUTTON), button_name)? else {
            return Ok(None);
        };
        if native_gui::element_name(self.m, button)? != button_name.as_bytes() || !button.is_class(self.m, classes::BUTTON)? {
            return Ok(None);
        }
        let background = native_gui::lookup(self.m, strip, (GuiWindow::FIND_ICON, functions::FIND_ICON), background_name)?;
        let number_name = format!("{button_name}_number");
        let Some(number) = native_gui::lookup(self.m, strip, (GuiWindow::FIND_TEXT, functions::FIND_TEXT), &number_name)? else {
            return Err(format!("the entry {button_name} has no independent number"));
        };
        if !number.is_class(self.m, classes::TEXT_BOX)? || native_gui::element_name(self.m, number)? != number_name.as_bytes() {
            return Err(format!("the entry {button_name} has no independent number"));
        }
        Ok(Some(FoundEntry {
            button: GuiButton::from_addr(button.addr()).expect("non-null entry button"),
            background,
            number: GuiTextBox::from_addr(number.addr()).expect("non-null entry number"),
        }))
    }

    fn show_number(&mut self, number: GuiTextBox, previous: &mut Option<String>, text: String, at: (i32, i32)) -> Result<()> {
        let element = GuiElement::from_addr(number.addr()).expect("non-null entry number");
        let visible = !text.is_empty();
        if previous.as_ref() != Some(&text) {
            native_gui::write_text(self.m, number, &game_text::from_str(&text))?;
            *previous = Some(text);
        }
        if element.visible(self.m)? != visible {
            let (slot, function) = if visible { (GuiElement::SHOW, TEXT_SHOW) } else { (GuiElement::HIDE, TEXT_HIDE) };
            if number.vslot(self.m, slot)? != self.m.at(function.rva()) {
                return Err("entry number visibility method changed".into());
            }
            function.call(self.m, [number.addr()])?;
        }
        if visible {
            if number.vslot(self.m, TEXT_PLACE_SLOT)? != self.m.at(TEXT_PLACE.rva()) {
                return Err("entry number position method changed".into());
            }
            let position = [at.0, at.1];
            TEXT_PLACE.call(self.m, [number.addr(), position.as_ptr() as usize])?;
        }
        Ok(())
    }

    fn place(&mut self, button: GuiButton, background: Option<GuiElement>, at: (i32, i32), background_offset: (i32, i32)) -> Result<(i32, i32)> {
        if button.vslot(self.m, GuiElement::PLACE)? != self.m.at(functions::BUTTON_PLACE.rva()) {
            return Err("entry button position method changed".into());
        }
        functions::BUTTON_PLACE.call(self.m, [button.addr(), super::pack(at)])?;
        let mut resolved = 0u64;
        functions::PLACED.call(self.m, [button.addr(), &mut resolved as *mut u64 as usize])?;
        let (x, y) = super::unpack(resolved);
        if let Some(bg) = background {
            let place = bg.vslot(self.m, GuiElement::PLACE)?;
            if !functions::ICON_PLACES.iter().any(|&k| self.m.at(k) == place) {
                return Err("entry background position method changed".into());
            }
            self.m.call(place, &[bg.addr(), super::pack((x + background_offset.0, y + background_offset.1))])?;
        }
        Ok((x, y))
    }
}

pub(super) fn sync(m: &Memory, live: &mut Live, idler: InGameIdler, specs: &[EntrySpec]) {
    let layout = current_layout();
    reconcile_with_layout(&mut GameStrip { m }, live, idler, specs, layout);
}

pub(super) fn retire(m: &Memory, live: &mut Live, gone: impl Fn(&Entry) -> bool) -> Result<()> {
    retire_with(&mut GameStrip { m }, live, gone)
}

#[cfg(test)]
pub(super) fn reconcile(native: &mut impl StripNative, live: &mut Live, idler: InGameIdler, specs: &[EntrySpec]) {
    reconcile_with_layout(native, live, idler, specs, StripLayout::vanilla());
}

pub(super) fn reconcile_with_layout(native: &mut impl StripNative, live: &mut Live, idler: InGameIdler, specs: &[EntrySpec], mut layout: StripLayout) {
    let strip = match native.strip(idler) {
        Ok(Some(strip)) => strip,
        Ok(None) => return,
        Err(e) => {
            live.report(format!("entry buttons: {e}"));
            return;
        }
    };
    let mut used = 0;
    for k in 1..=STRIP_SLOTS {
        match native.vanilla_shown(strip, k) {
            Ok(true) => used = k,
            Ok(false) => break,
            Err(e) => {
                live.report(format!("entry buttons: {e}"));
                return;
            }
        }
    }
    let live_pair = match (native.vanilla_button_placed(strip, 1), native.vanilla_button_placed(strip, 2)) {
        (Ok(Some(p1)), Ok(Some(p2))) => {
            let step = (p2.0 - p1.0, p2.1 - p1.1);
            (step != (0, 0) && step.0.abs() <= 250 && step.1.abs() <= 250).then_some((p1, step))
        }
        _ => None,
    };
    let mut slot = used as i32;
    for spec in specs {
        match place_one(native, live, strip, spec, slot, &mut layout, live_pair) {
            Ok(placed_in_slot) => {
                if placed_in_slot {
                    slot += 1;
                }
            }
            Err(e) => live.report(format!("entry button {}.{}: {e}", spec.id, spec.window)),
        }
    }
}

fn place_one(
    native: &mut impl StripNative,
    live: &mut Live,
    strip: GuiWindow,
    spec: &EntrySpec,
    slot: i32,
    layout: &mut StripLayout,
    live_pair: Option<((i32, i32), (i32, i32))>,
) -> Result<bool> {
    let (button_name, background_name) = super::entry_names(&spec.id, &spec.window);
    let Some(FoundEntry { button, background, number }) = native.find_entry(strip, &button_name, &background_name)? else {
        return Ok(false);
    };
    let known = live.entries.iter().position(|e| e.extension == spec.extension && e.window == spec.window);
    let fresh = match known {
        Some(i) => live.entries[i].strip != strip || live.entries[i].element.object != button.addr() || !native.subscribed(&live.entries[i].element),
        None => true,
    };
    if fresh {
        if let Some(i) = known {
            let mut old = live.entries.remove(i);
            if old.strip == strip && old.element.object == button.addr() {
                let _ = native.unlink(&mut old.element);
            }
            live.retired.extend(old.element.retire());
        }
        let element = native.listener(button.addr(), Look::Button)?;
        // Retain the entry before native `link`, matching `windows::lifecycle`,
        // so a failure after native SUBSCRIBE never frees a live callback.
        live.entries.push(Entry {
            extension: spec.extension,
            window: spec.window.clone(),
            strip,
            element,
            background: background.map(|bg| BoundElement::new(bg.addr(), Look::Icon)),
            number,
            number_text: None,
        });
        let index = live.entries.len() - 1;
        if let Err(e) = native.link(&mut live.entries[index].element) {
            let mut failed = live.entries.pop().expect("entry retained before link");
            let _ = native.unlink(&mut failed.element);
            live.retired.extend(failed.element.retire());
            return Err(e);
        }
    }
    let bound = live.entries.iter_mut().find(|e| e.extension == spec.extension && e.window == spec.window).expect("entry exists");
    let shown = Shown {
        visible: Some(spec.resolved.visible),
        enabled: Some(spec.resolved.enabled),
        frame: Some(spec.resolved.frame),
        tooltip: Some(game_text::from_str(&spec.resolved.tooltip)),
        ..Default::default()
    };
    native.apply(&mut bound.element, &shown)?;
    if let Some(bg) = &mut bound.background {
        native.apply(bg, &Shown { visible: Some(spec.resolved.visible), ..Default::default() })?;
    }
    if !spec.resolved.visible {
        native.show_number(bound.number, &mut bound.number_text, String::new(), layout.number_at(slot))?;
        return Ok(false);
    }
    let mut at = layout.button_at(slot);
    let resolved = native.place(button, background, at, layout.background_offset)?;
    if let Some((live_p1, live_step)) = live_pair {
        // Reconcile against the live `f_button_1`/`f_button_2` resolved places
        // in case a UI mod used `if_resolution` or moved slots dynamically.
        let anchor = (resolved.0 - at.0, resolved.1 - at.1);
        let live_first = (live_p1.0 - anchor.0, live_p1.1 - anchor.1);
        if layout.first_button != live_first || layout.step != live_step {
            layout.first_button = live_first;
            layout.step = live_step;
            at = layout.button_at(slot);
            native.place(button, background, at, layout.background_offset)?;
        }
    }
    native.show_number(bound.number, &mut bound.number_text, spec.resolved.text.clone(), layout.number_at(slot))?;
    Ok(true)
}

pub(super) fn retire_with(native: &mut impl StripNative, live: &mut Live, gone: impl Fn(&Entry) -> bool) -> Result<()> {
    let (old, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut live.entries).into_iter().partition(gone);
    live.entries = kept;
    let mut result = Ok(());
    for mut entry in old {
        result = result.and(native.unlink(&mut entry.element));
        live.retired.extend(entry.element.retire());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct PlacedEntry {
        at: (i32, i32),
        background: Option<GuiElement>,
        background_offset: (i32, i32),
    }

    #[derive(Default)]
    struct RecordingStrip {
        strip: Option<GuiWindow>,
        vanilla_used: usize,
        anchor: (i32, i32),
        live_vanilla_buttons: HashMap<usize, (i32, i32)>,
        missing_number: HashSet<String>,
        objects: HashMap<(GuiWindow, String), FoundEntry>,
        next_object: usize,
        linked: HashSet<usize>,
        applied: HashMap<usize, Shown>,
        numbers: HashMap<GuiTextBox, (String, (i32, i32))>,
        placed: HashMap<GuiButton, PlacedEntry>,
        calls: Vec<&'static str>,
        fail_step: Option<usize>,
    }

    impl RecordingStrip {
        fn new(strip: usize, vanilla_used: usize) -> Self {
            Self { strip: GuiWindow::from_addr(strip), vanilla_used, next_object: 100, ..Default::default() }
        }

        fn step(&mut self, name: &'static str) -> Result<()> {
            self.calls.push(name);
            if self.fail_step == Some(self.calls.len()) {
                self.fail_step = None;
                return Err(format!("injected {name}"));
            }
            Ok(())
        }
    }

    impl ElementOps for RecordingStrip {
        fn listener(&mut self, button: usize, look: Look) -> Result<BoundElement> {
            self.step("listener")?;
            Ok(BoundElement::new(button, look))
        }

        fn subscribed(&mut self, element: &BoundElement) -> bool {
            self.linked.contains(&element.object)
        }

        fn link(&mut self, element: &mut BoundElement) -> Result<()> {
            // Retain subscription before checking failure, modeling native SUBSCRIBE
            // registering the callback prior to a subsequent setter failure.
            self.linked.insert(element.object);
            self.step("link")
        }

        fn unlink(&mut self, element: &mut BoundElement) -> Result<()> {
            self.step("unlink")?;
            self.linked.remove(&element.object);
            Ok(())
        }

        fn apply(&mut self, element: &mut BoundElement, shown: &Shown) -> Result<()> {
            self.step("apply")?;
            element.record_for_test(shown);
            self.applied.insert(element.object, shown.clone());
            Ok(())
        }
    }

    impl StripNative for RecordingStrip {
        fn strip(&mut self, _: InGameIdler) -> Result<Option<GuiWindow>> {
            self.step("strip")?;
            Ok(self.strip)
        }

        fn vanilla_shown(&mut self, _: GuiWindow, index: usize) -> Result<bool> {
            self.step("vanilla")?;
            Ok(index <= self.vanilla_used)
        }

        fn vanilla_button_placed(&mut self, _: GuiWindow, index: usize) -> Result<Option<(i32, i32)>> {
            Ok(self.live_vanilla_buttons.get(&index).copied())
        }

        fn find_entry(&mut self, strip: GuiWindow, button_name: &str, _: &str) -> Result<Option<FoundEntry>> {
            self.step("find")?;
            if self.missing_number.contains(button_name) {
                return Err(format!("the entry {button_name} has no independent number"));
            }
            let entry = *self.objects.entry((strip, button_name.to_string())).or_insert_with(|| {
                let base = self.next_object;
                self.next_object += 3;
                FoundEntry {
                    button: GuiButton::from_addr(base).unwrap(),
                    background: GuiElement::from_addr(base + 1),
                    number: GuiTextBox::from_addr(base + 2).unwrap(),
                }
            });
            Ok(Some(entry))
        }

        fn show_number(&mut self, number: GuiTextBox, previous: &mut Option<String>, text: String, at: (i32, i32)) -> Result<()> {
            self.step("number")?;
            *previous = Some(text.clone());
            self.numbers.insert(number, (text, at));
            Ok(())
        }

        fn place(&mut self, button: GuiButton, background: Option<GuiElement>, at: (i32, i32), background_offset: (i32, i32)) -> Result<(i32, i32)> {
            self.step("place")?;
            self.placed.insert(button, PlacedEntry { at, background, background_offset });
            Ok((self.anchor.0 + at.0, self.anchor.1 + at.1))
        }
    }

    fn spec(extension: usize, id: &str, window: &str, visible: bool, enabled: bool, text: &str, tooltip: &str) -> EntrySpec {
        EntrySpec {
            extension,
            id: id.into(),
            window: window.into(),
            resolved: ResolvedEntry {
                sprite: "GFX_entry".into(),
                visible,
                enabled,
                frame: 1,
                value: (!text.is_empty()).then_some(12.0),
                text: text.into(),
                tooltip: tooltip.into(),
            },
        }
    }

    #[test]
    fn entries_compact_slots_after_vanilla_buttons_and_rebind_cleanly_across_strip_rebuilds() {
        let idler = InGameIdler::from_addr(1).unwrap();
        let mut native = RecordingStrip::new(10, 2);
        let mut live = Live::default();
        let mut specs = vec![spec(0, "alpha", "tools", true, true, "12", "Alpha Tools"), spec(1, "beta", "ledger", true, false, "0", "Beta Disabled")];
        let vanilla = StripLayout::vanilla();
        reconcile(&mut native, &mut live, idler, &specs);
        assert_eq!(live.entries.len(), 2);
        let (first_btn, second_btn) = (live.entries[0].element.object, live.entries[1].element.object);
        let (first_btn_h, second_btn_h) = (GuiButton::from_addr(first_btn).unwrap(), GuiButton::from_addr(second_btn).unwrap());
        assert_eq!(native.placed[&first_btn_h].at, vanilla.button_at(2));
        assert_eq!(native.placed[&second_btn_h].at, vanilla.button_at(3));
        assert_eq!(native.numbers[&live.entries[0].number], ("12".into(), vanilla.number_at(2)));
        assert_eq!(native.applied[&second_btn].enabled, Some(false));
        assert_eq!(live.entries[1].element.tooltip(), Some(b"Beta Disabled".as_slice()));

        // Hiding the first entry closes the gap and suppresses its number and tooltip.
        specs[0].resolved.visible = false;
        native.placed.clear();
        reconcile(&mut native, &mut live, idler, &specs);
        assert!(!native.placed.contains_key(&first_btn_h));
        assert_eq!(live.entries[0].element.tooltip(), None);
        assert_eq!(native.numbers[&live.entries[0].number].0, "");
        assert_eq!(native.placed[&second_btn_h].at, vanilla.button_at(2));

        // Strip destruction unsubscribes only that strip's entries; rebuilding rebinds.
        let strip10 = GuiWindow::from_addr(10).unwrap();
        let strip20 = GuiWindow::from_addr(20).unwrap();
        retire_with(&mut native, &mut live, |e| e.strip == strip10).unwrap();
        assert!(live.entries.is_empty() && native.linked.is_empty());
        native.strip = Some(strip20);
        specs[0].resolved.visible = true;
        reconcile(&mut native, &mut live, idler, &specs);
        assert_eq!(live.entries.len(), 2);
        assert!(live.entries.iter().all(|e| e.strip == strip20));
        retire_with(&mut native, &mut live, |_| true).unwrap();
        assert!(native.linked.is_empty());
    }

    #[test]
    fn strip_layout_parses_2k_and_4k_menubar_and_reconciles_live_if_resolution_slots() {
        let ui_2k = r#"guiTypes = { windowType = { name = "floating_buttons"
            iconType = { name = "menubar_floating_bg_1" position = { x = -435 y = -43 } Orientation = "LOWER_RIGHT" }
            instantTextBoxType = { name = "floating_number_1" position = { x = -437 y = -21 } font = "vic_18" maxWidth = 60 maxHeight = 39 Orientation = "LOWER_RIGHT" }
            guiButtonType = { name = "f_button_1" position = { x = -432 y = -69 } Orientation = "LOWER_RIGHT" }
            guiButtonType = { name = "f_button_2" position = { x = -486 y = -69 } Orientation = "LOWER_RIGHT" }
        } }"#;
        let tokens = pdx::tokenize(ui_2k);
        let block = pdx::find_window(ui_2k, &tokens, "floating_buttons").unwrap();
        let layout_2k = StripLayout::from_window(ui_2k, &tokens, block);
        assert_eq!(layout_2k.first_button, (-432, -69));
        assert_eq!(layout_2k.step, (-54, 0));
        assert_eq!(layout_2k.background_offset, (-3, 26));
        assert_eq!(layout_2k.number_offset, (-5, 48));
        assert_eq!(layout_2k.number_size, (60, 39));
        assert_eq!(layout_2k.image_scale, Some(1.2));
        assert_eq!(layout_2k.button_at(2), (-540, -69));
        assert_eq!(layout_2k.number_at(2), (-545, -21));

        // Wider spacing without vertical scaling keeps image_scale unset.
        let wide_only = r#"guiTypes = { windowType = { name = "floating_buttons"
            iconType = { name = "menubar_floating_bg_1" position = { x = -432 y = -36 } Orientation = "LOWER_RIGHT" }
            guiButtonType = { name = "f_button_1" position = { x = -430 y = -58 } Orientation = "LOWER_RIGHT" }
            guiButtonType = { name = "f_button_2" position = { x = -484 y = -58 } Orientation = "LOWER_RIGHT" }
        } }"#;
        let tokens_w = pdx::tokenize(wide_only);
        let block_w = pdx::find_window(wide_only, &tokens_w, "floating_buttons").unwrap();
        let layout_w = StripLayout::from_window(wide_only, &tokens_w, block_w);
        assert_eq!(layout_w.image_scale, None);

        // Even if parsed layout was vanilla (e.g. due to `if_resolution`), live
        // `f_button_1`/`f_button_2` positions pull entry buttons into exact alignment.
        let mut native = RecordingStrip::new(10, 2);
        native.anchor = (2560, 1440);
        native.live_vanilla_buttons.insert(1, (2560 - 450, 1440 - 69));
        native.live_vanilla_buttons.insert(2, (2560 - 504, 1440 - 69));
        let idler = InGameIdler::from_addr(1).unwrap();
        let mut live = Live::default();
        let specs = vec![spec(0, "conv", "tools", true, true, "7", "Tools")];
        reconcile_with_layout(&mut native, &mut live, idler, &specs, StripLayout::vanilla());
        let btn = GuiButton::from_addr(live.entries[0].element.object).unwrap();
        assert_eq!(native.placed[&btn].at, (-558, -69));
        assert_eq!(native.placed[&btn].background_offset, StripLayout::vanilla().background_offset);
        assert_eq!(native.numbers[&live.entries[0].number].1, (-562, -29));
    }

    #[test]
    fn failed_entry_steps_isolate_other_entries_and_clean_up_partial_subscriptions() {
        let idler = InGameIdler::from_addr(1).unwrap();
        let specs = vec![spec(0, "alpha", "tools", true, true, "5", "Alpha"), spec(1, "beta", "ledger", true, true, "9", "Beta")];
        // A broken first entry does not prevent the second entry from placing in slot 0.
        let mut broken = RecordingStrip::new(10, 0);
        let (bad_btn, _) = super::super::entry_names("alpha", "tools");
        broken.missing_number.insert(bad_btn);
        let mut live = Live::default();
        reconcile(&mut broken, &mut live, idler, &specs);
        assert_eq!(live.entries.len(), 1);
        assert_eq!(live.entries[0].window, "ledger");
        let placed_btn = GuiButton::from_addr(live.entries[0].element.object).unwrap();
        assert_eq!(broken.placed[&placed_btn].at, StripLayout::vanilla().first_button);

        // Inject failure at every step (including `link` after native retention) and verify zero leaked subscriptions.
        let mut baseline = RecordingStrip::new(10, 1);
        reconcile(&mut baseline, &mut Live::default(), idler, &specs[..1]);
        let total = baseline.calls.len();
        for step in 1..=total {
            let mut injected = RecordingStrip::new(10, 1);
            injected.fail_step = Some(step);
            let mut state = Live::default();
            reconcile(&mut injected, &mut state, idler, &specs[..1]);
            retire_with(&mut injected, &mut state, |_| true).unwrap();
            assert!(injected.linked.is_empty(), "subscription leaked after failure at step {step} ({})", baseline.calls[step - 1]);
        }
    }
}
