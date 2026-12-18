//! Single-line `CEditBox` presentation: unfocused ellipsis, hover full-text
//! tooltip source, and focused single-line horizontal scrolling
//! (docs/game/interface/text-input.md).
//!
//! Vanilla `CEditBox` wraps text at `inner.width - width("O")` inside
//! `0x1537480`, leaves the caret on the wrapped line, and renders only
//! `lines[caret_line]` in `0x1534bb0`. For a 7–9 character Chinese mercenary
//! name in the 130 px army-panel `unitname` box, line 1 held only the final
//! character (`团`), which is all the box showed.
//!
//! For single-line `CEditBox` instances (excluding password boxes, masked
//! boxes, and tall/multi-line boxes), this module:
//! - disables width wrapping in `0x1537480` so `inner.text` stays intact on
//!   line 0 and `max_lines = 1` never deletes trailing characters;
//! - displays an ellipsized prefix (`...`) when unfocused and wider than the
//!   box (using the full `inner.width`, without the `"O"` margin), exposing
//!   the full text to the native tooltip seam while truncated;
//! - maintains a character-aligned horizontal viewport (`scroll_byte`) while
//!   focused, keeping display text (`0x1534bb0`), caret position (`0x1536060`),
//!   selection highlight (`0x1535eb0`), and click mapping (`0x1534560`) in sync.
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    gui::{classes, functions::EDIT_BOX_BLUR},
    BitmapFont, GuiEditBox, GuiEditor, GuiElement,
};
use eu4_harmony_core_native::points::{Function, GameFunction, Point};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

const SPLIT_LINES: usize = 0x1537480;
const UPDATE_TEXT: usize = 0x1534bb0;
const UPDATE_CARET: GameFunction<1> = GameFunction::at(0x1534250);
const CARET_PIXEL_OFFSET: usize = 0x1536060;
const SELECTION_PIXEL_OFFSET: usize = 0x1535eb0;
const EDIT_BOX_CLICK: usize = 0x1534560;
const EDIT_BOX_FOCUS: usize = 0x1535250;
const EDIT_BOX_DESTROY: usize = 0x1533d90;

/// Small right-edge breathing room (in GUI units) kept for the caret sprite
/// while scrolling horizontally in a focused box.
const CARET_MARGIN: i32 = 4;

type SplitLines = unsafe extern "C" fn(usize, *mut u8, usize);
type UpdateText = unsafe extern "C" fn(usize);
type PixelOffset = unsafe extern "C" fn(usize, *mut u16) -> *mut u16;
type EditBoxClick = unsafe extern "C" fn(usize, *mut [i32; 2]);
type FontGetWidth = unsafe extern "C" fn(usize, *const u8, i32, u8) -> i32;
type SetNodeText = unsafe extern "C" fn(usize, *const u8, usize, usize, u32, u32, u64, u32, u8);

static ORIGINAL_SPLIT_LINES: Function<SplitLines> = Function::new();
static ORIGINAL_UPDATE_TEXT: Function<UpdateText> = Function::new();
static ORIGINAL_CARET_OFFSET: Function<PixelOffset> = Function::new();
static ORIGINAL_SELECTION_OFFSET: Function<PixelOffset> = Function::new();
static ORIGINAL_CLICK: Function<EditBoxClick> = Function::new();

static VIEWS: LazyLock<Mutex<EditBoxViews>> = LazyLock::new(|| Mutex::new(EditBoxViews::default()));

/// Per-box viewport and truncation state tracked across hooks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BoxState {
    scroll_byte: usize,
    visible_end: usize,
    truncated: bool,
}

/// Snapshot of a single-line `CEditBox` read at the start of a refresh.
#[derive(Clone, Copy, Debug)]
struct ViewSnapshot<'a> {
    full_text: &'a [u8],
    focused: bool,
    caret_col: usize,
    box_width: i32,
}

/// Result of refreshing one single-line edit box.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RefreshOutcome {
    displayed: Vec<u8>,
    scroll_changed: bool,
}

/// Pixel position inside an editor's client area, clamped to `u16` GUI units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PixelPos {
    x: u16,
    y: u16,
}

/// Font origin offset (`CBitmapFont::OFFSET_X/Y`) applied to caret and
/// selection pixel positions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FontOffset {
    x: i32,
    y: i32,
}

/// Inputs needed to compute a caret or selection pixel position inside a
/// single-line editor.
#[derive(Clone, Copy, Debug)]
struct PixelOffsetQuery<'a> {
    full_text: &'a [u8],
    col: usize,
    box_width: i32,
    extra_x: i32,
    font_offset: FontOffset,
}

/// Output of ellipsizing an unfocused single-line string, carrying the exact
/// `visible_end` byte offset in `full_text` without re-deriving it from `"..."`.
struct Ellipsized {
    displayed: Vec<u8>,
    visible_end: usize,
    truncated: bool,
}

/// Cohesive state machine for all active single-line `CEditBox` presentations.
///
/// The game hooks lock `VIEWS` only around state reads/writes and run font
/// width callbacks outside the lock so game callbacks can never re-enter a
/// held mutex.
#[derive(Default)]
struct EditBoxViews {
    boxes: HashMap<GuiEditBox, BoxState>,
}

impl EditBoxViews {
    fn get(&self, id: GuiEditBox) -> Option<BoxState> {
        self.boxes.get(&id).copied()
    }

    fn set(&mut self, id: GuiEditBox, state: BoxState) {
        self.boxes.insert(id, state);
    }

    fn on_blur(&mut self, id: GuiEditBox) {
        if let Some(state) = self.boxes.get_mut(&id) {
            state.scroll_byte = 0;
        }
    }

    fn forget(&mut self, id: GuiEditBox) {
        self.boxes.remove(&id);
    }

    fn is_truncated(&self, id: GuiEditBox) -> bool {
        self.boxes.get(&id).is_some_and(|s| s.truncated)
    }

    #[cfg(test)]
    fn refresh(&mut self, id: GuiEditBox, view: &ViewSnapshot<'_>, measure: &mut impl FnMut(&[u8]) -> i32) -> RefreshOutcome {
        let prev = self.get(id);
        let (next, outcome) = compute_refresh(prev, view, measure);
        self.set(id, next);
        outcome
    }

    #[cfg(test)]
    fn pixel_offset(&self, id: GuiEditBox, query: &PixelOffsetQuery<'_>, measure: &mut impl FnMut(&[u8]) -> i32) -> PixelPos {
        compute_pixel_offset(self.get(id), query, measure)
    }

    #[cfg(test)]
    fn click_column(&self, id: GuiEditBox, full_text: &[u8], rel_x: i32, measure: &mut impl FnMut(&[u8]) -> i32) -> usize {
        compute_click_column(self.get(id), full_text, rel_x, measure)
    }

    #[cfg(test)]
    fn tooltip_for(&self, id: GuiEditBox, full_text: &[u8], existing: &mut dyn FnMut() -> Vec<u8>) -> Option<Vec<u8>> {
        if !self.is_truncated(id) || full_text.is_empty() || full_text.contains(&b'\n') {
            return None;
        }
        merge_tooltip(full_text, &existing())
    }
}

/// Character boundary byte offsets of `text`, from `0` through `text.len()`.
fn char_boundaries(text: &[u8]) -> Vec<usize> {
    let mut out = Vec::with_capacity(text.len() + 1);
    out.push(0);
    let mut at = 0;
    while at < text.len() {
        at += game_text::len_at(text, at).max(1);
        out.push(at.min(text.len()));
    }
    out
}

/// Truncates `text` with `"..."` to fit within `max_width` on a `game_text`
/// character boundary, returning both the displayed bytes and the exact
/// `visible_end` offset in `text`.
fn ellipsize(text: &[u8], max_width: i32, measure: &mut impl FnMut(&[u8]) -> i32) -> Ellipsized {
    if text.is_empty() || max_width <= 0 || measure(text) <= max_width {
        return Ellipsized { displayed: text.to_vec(), visible_end: text.len(), truncated: false };
    }
    let ellipsis = b"...";
    let bounds = char_boundaries(text);
    if measure(ellipsis) > max_width {
        let mut lo = 0usize;
        let mut hi = bounds.len() - 1;
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if measure(&text[..bounds[mid]]) <= max_width {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let end = bounds[lo];
        return Ellipsized { displayed: text[..end].to_vec(), visible_end: end, truncated: true };
    }
    let mut lo = 0usize;
    let mut hi = bounds.len() - 2; // full text did not fit
    let mut buf = Vec::with_capacity(text.len() + ellipsis.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        buf.clear();
        buf.extend_from_slice(&text[..bounds[mid]]);
        buf.extend_from_slice(ellipsis);
        if measure(&buf) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let end = bounds[lo];
    buf.clear();
    buf.extend_from_slice(&text[..end]);
    buf.extend_from_slice(ellipsis);
    Ellipsized { displayed: buf, visible_end: end, truncated: true }
}

/// Computes the focused horizontal viewport `(scroll_byte, visible_end)` that
/// keeps `caret` visible within `box_width - caret_margin`, snapping to
/// `game_text` character boundaries and pulling left when trailing text fits.
fn scroll_viewport(text: &[u8], caret: usize, prev_scroll: usize, box_width: i32, caret_margin: i32, measure: &mut impl FnMut(&[u8]) -> i32) -> (usize, usize) {
    if text.is_empty() || box_width <= 0 {
        return (0, text.len());
    }
    let caret = game_text::floor_boundary(text, caret.min(text.len()));
    let mut scroll = game_text::floor_boundary(text, prev_scroll.min(text.len()));
    let usable = (box_width - caret_margin.min(box_width / 4)).max(1);
    if measure(text) <= usable {
        return (0, text.len());
    }
    if caret < scroll {
        scroll = caret;
    }
    while scroll < caret && measure(&text[scroll..caret]) > usable {
        let step = game_text::len_at(text, scroll).max(1);
        scroll = (scroll + step).min(caret);
    }
    // Pull the viewport left if deletions or shortening left spare room at the right.
    while scroll > 0 {
        let prev = scroll.saturating_sub(game_text::previous_len(text, scroll).max(1));
        if measure(&text[prev..]) <= usable {
            scroll = prev;
        } else {
            break;
        }
    }
    let rest = &text[scroll..];
    let bounds = char_boundaries(rest);
    let mut lo = 0usize;
    let mut hi = bounds.len() - 1;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&rest[..bounds[mid]]) <= box_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut visible_end = scroll + bounds[lo];
    if visible_end < caret {
        visible_end = caret;
    }
    (scroll, visible_end)
}

fn clamp_bounds(text: &[u8], state: Option<BoxState>) -> (usize, usize) {
    match state {
        Some(s) => {
            let scroll = game_text::floor_boundary(text, s.scroll_byte.min(text.len()));
            let end = game_text::floor_boundary(text, s.visible_end.min(text.len())).max(scroll);
            (scroll, end)
        }
        None => (0, text.len()),
    }
}

fn compute_refresh(prev: Option<BoxState>, view: &ViewSnapshot<'_>, measure: &mut impl FnMut(&[u8]) -> i32) -> (BoxState, RefreshOutcome) {
    let caret_col = view.caret_col.min(view.full_text.len());
    let (displayed, next) = if view.focused {
        let prev_scroll = prev.map_or(0, |s| s.scroll_byte);
        let (scroll, end) = scroll_viewport(view.full_text, caret_col, prev_scroll, view.box_width, CARET_MARGIN, measure);
        (view.full_text[scroll..end].to_vec(), BoxState { scroll_byte: scroll, visible_end: end, truncated: false })
    } else {
        let ell = ellipsize(view.full_text, view.box_width, measure);
        (ell.displayed, BoxState { scroll_byte: 0, visible_end: ell.visible_end, truncated: ell.truncated })
    };
    let scroll_changed = view.focused && prev.map(|s| s.scroll_byte) != Some(next.scroll_byte);
    (next, RefreshOutcome { displayed, scroll_changed })
}

fn compute_pixel_offset(state: Option<BoxState>, query: &PixelOffsetQuery<'_>, measure: &mut impl FnMut(&[u8]) -> i32) -> PixelPos {
    let (scroll, visible_end) = clamp_bounds(query.full_text, state);
    let col = query.col.min(query.full_text.len());
    let raw_x = if col <= scroll {
        0
    } else {
        let end = col.min(visible_end);
        measure(&query.full_text[scroll..end]).min(query.box_width)
    };
    PixelPos { x: (raw_x + query.extra_x + query.font_offset.x).clamp(0, u16::MAX as i32) as u16, y: query.font_offset.y.clamp(0, u16::MAX as i32) as u16 }
}

fn compute_click_column(state: Option<BoxState>, full_text: &[u8], rel_x: i32, measure: &mut impl FnMut(&[u8]) -> i32) -> usize {
    let (scroll, visible_end) = clamp_bounds(full_text, state);
    let visible = &full_text[scroll..visible_end];
    if rel_x <= 0 || visible.is_empty() {
        return scroll;
    }
    let mut best_off = 0usize;
    let mut best_dist = rel_x;
    let mut at = 0usize;
    while at < visible.len() {
        at = (at + game_text::len_at(visible, at).max(1)).min(visible.len());
        let w = measure(&visible[..at]);
        let dist = (w - rel_x).abs();
        if dist < best_dist {
            best_dist = dist;
            best_off = at;
        } else if w >= rel_x {
            break;
        }
    }
    scroll + best_off
}

/// Merges `full_text` into a tooltip's existing main text without duplicating
/// it. Returns `None` when no change is needed.
fn merge_tooltip(full_text: &[u8], existing_main: &[u8]) -> Option<Vec<u8>> {
    game_text::merge_tooltip(full_text, existing_main)
}

// Game-object adapters and hooks.

#[derive(Clone, Copy)]
enum OffsetSlot {
    Caret,
    Selection,
}

unsafe fn font_line_height(font: BitmapFont) -> i32 {
    let raw = font.line_height_raw();
    let scale = font.scale_raw();
    (raw as f32 * scale) as i32
}

unsafe fn measure_width(font: BitmapFont, bytes: &[u8], formatting: u8) -> i32 {
    if bytes.is_empty() {
        return 0;
    }
    let Some(get_width_ptr) = font.vslot_raw(BitmapFont::GET_WIDTH) else {
        return 0;
    };
    let get_width: FontGetWidth = std::mem::transmute(get_width_ptr);
    get_width(font.addr(), bytes.as_ptr(), bytes.len() as i32, formatting)
}

unsafe fn is_single_line_edit_box(edit_box: GuiEditBox) -> bool {
    let m = eu4_harmony_core_native::hooked_memory();
    if edit_box.vtable_raw() != m.at(classes::EDIT_BOX) {
        return false;
    }
    if edit_box.text_node_raw() == 0 {
        return false;
    }
    if edit_box.password_raw() {
        return false;
    }
    if edit_box.mask_len_raw() != 0 || edit_box.masked_text_len_raw() != 0 {
        return false;
    }
    let editor = edit_box.editor();
    if editor.newline_on_enter_raw() || editor.multiline_raw() {
        return false;
    }
    if editor.max_lines_raw() > 1 {
        return false;
    }
    let width = editor.width_raw() as i32;
    let height = editor.height_raw() as i32;
    let Some(font) = editor.font_raw() else {
        return false;
    };
    if width <= 0 {
        return false;
    }
    let line_height = font_line_height(font);
    if line_height > 0 && height >= line_height * 3 {
        return false;
    }
    let text = editor.text();
    !text.raw_bytes().contains(&b'\n')
}

unsafe fn single_line_box_from_editor(editor: GuiEditor) -> Option<GuiEditBox> {
    let edit_box = editor.addr().checked_sub(GuiEditBox::EDITOR).and_then(GuiEditBox::from_addr)?;
    let m = eu4_harmony_core_native::hooked_memory();
    if editor.vtable_raw() != m.at(classes::EDITOR) {
        return None;
    }
    is_single_line_edit_box(edit_box).then_some(edit_box)
}

unsafe fn set_text_node_display(edit_box: GuiEditBox, bytes: &[u8]) {
    let m = eu4_harmony_core_native::hooked_memory();
    let mut temp = game_string::empty();
    let temp_ptr = temp.as_mut_ptr() as usize;
    if !bytes.is_empty() && game_string::append_checked(&m, temp_ptr, bytes).is_err() {
        let _ = game_string::destroy_checked(&m, temp_ptr);
        return;
    }
    let text_node = edit_box.text_node_raw();
    let vtable = *(text_node as *const *const usize);
    let set_text: SetNodeText = std::mem::transmute(*vtable.add(GuiEditBox::TEXT_NODE_SET_TEXT / 8));
    let border = (edit_box.inset_x_inner_raw() as u32 as u64) | ((edit_box.inset_y_inner_raw() as u32 as u64) << 32);
    let size_x = edit_box.text_size_x_raw() as u32;
    let size_y = edit_box.text_size_y_raw() as u32;
    set_text(text_node, temp_ptr as *const u8, edit_box.texture_name().addr(), edit_box.font_name().addr(), size_x, size_y, border, 0, 0);
    let _ = game_string::destroy_checked(&m, temp_ptr);
}

unsafe fn refresh_single_line(edit_box: GuiEditBox) -> bool {
    let editor = edit_box.editor();
    let text = editor.text();
    let view = ViewSnapshot {
        full_text: text.raw_bytes(),
        focused: edit_box.focused_raw(),
        caret_col: editor.column_raw() as usize,
        box_width: editor.width_raw() as i32,
    };
    let Some(font) = editor.font_raw() else {
        return false;
    };
    let formatting = u8::from(editor.formatting_raw());
    let mut measure = |slice: &[u8]| measure_width(font, slice, formatting);

    let prev = VIEWS.lock().unwrap_or_else(|e| e.into_inner()).get(edit_box);
    let (next, outcome) = compute_refresh(prev, &view, &mut measure);
    VIEWS.lock().unwrap_or_else(|e| e.into_inner()).set(edit_box, next);
    set_text_node_display(edit_box, &outcome.displayed);
    outcome.scroll_changed
}

#[called_by_game]
unsafe extern "C" fn split_lines(inner: usize, text_ptr: *mut u8, out: usize) {
    let original = ORIGINAL_SPLIT_LINES.get();
    if let Some(editor) = GuiEditor::from_addr(inner)
        .filter(|&ed| single_line_box_from_editor(ed).is_some() && !ed.no_wrap_raw() && !game_string::text(text_ptr).contains(&b'\n'))
    {
        editor.set_no_wrap_raw(true);
        original(inner, text_ptr, out);
        editor.set_no_wrap_raw(false);
    } else {
        original(inner, text_ptr, out);
    }
}

#[called_by_game]
unsafe extern "C" fn update_text(edit_box_addr: usize) {
    let Some(edit_box) = GuiEditBox::from_addr(edit_box_addr) else {
        ORIGINAL_UPDATE_TEXT.get()(edit_box_addr);
        return;
    };
    if is_single_line_edit_box(edit_box) {
        let scroll_changed = eu4_harmony_core_base::guarded("edit box display update", || refresh_single_line(edit_box));
        if scroll_changed {
            let m = eu4_harmony_core_native::hooked_memory();
            let _ = UPDATE_CARET.call(&m, [edit_box.addr()]);
        }
    } else {
        VIEWS.lock().unwrap_or_else(|e| e.into_inner()).forget(edit_box);
        ORIGINAL_UPDATE_TEXT.get()(edit_box_addr);
    }
}

unsafe fn single_line_pixel_offset(editor: GuiEditor, edit_box: GuiEditBox, slot: OffsetSlot, extra_x: i32, out: *mut u16) -> *mut u16 {
    let Some(font) = editor.font_raw() else {
        return out;
    };
    let formatting = u8::from(editor.formatting_raw());
    let (col, line) = match slot {
        OffsetSlot::Caret => (editor.column_raw(), editor.line_raw()),
        OffsetSlot::Selection => (editor.selection_column_raw(), editor.selection_line_raw()),
    };
    let text = editor.text();
    let query = PixelOffsetQuery {
        full_text: text.raw_bytes(),
        col: col as usize,
        box_width: editor.width_raw() as i32,
        extra_x,
        font_offset: FontOffset { x: font.offset_x_raw(), y: font.offset_y_raw() },
    };
    let state = VIEWS.lock().unwrap_or_else(|e| e.into_inner()).get(edit_box);
    let mut measure = |slice: &[u8]| measure_width(font, slice, formatting);
    let pos = compute_pixel_offset(state, &query, &mut measure);

    *out = pos.x;
    *out.add(1) = pos.y;
    let packed = (pos.x as u32) | ((pos.y as u32) << 16);
    let cache_key = (col as u32) | ((line as u32) << 16);
    match slot {
        OffsetSlot::Caret => {
            editor.set_caret_offset_cache_raw(packed);
            editor.set_caret_cache_key_raw(cache_key);
        }
        OffsetSlot::Selection => {
            editor.set_selection_offset_cache_raw(packed);
            editor.set_selection_cache_key_raw(cache_key);
        }
    }
    out
}

#[called_by_game]
unsafe extern "C" fn caret_pixel_offset(inner: usize, out: *mut u16) -> *mut u16 {
    if let Some(edit_box) = GuiEditor::from_addr(inner).and_then(|ed| single_line_box_from_editor(ed)) {
        return eu4_harmony_core_base::guarded("edit box caret offset", || single_line_pixel_offset(edit_box.editor(), edit_box, OffsetSlot::Caret, 0, out));
    }
    ORIGINAL_CARET_OFFSET.get()(inner, out)
}

#[called_by_game]
unsafe extern "C" fn selection_pixel_offset(inner: usize, out: *mut u16) -> *mut u16 {
    if let Some(edit_box) = GuiEditor::from_addr(inner).and_then(|ed| single_line_box_from_editor(ed)) {
        return eu4_harmony_core_base::guarded("edit box selection offset", || {
            single_line_pixel_offset(edit_box.editor(), edit_box, OffsetSlot::Selection, 3, out)
        });
    }
    ORIGINAL_SELECTION_OFFSET.get()(inner, out)
}

#[called_by_game]
unsafe extern "C" fn edit_box_click(edit_box_addr: usize, pos: *mut [i32; 2]) {
    let Some(edit_box) = GuiEditBox::from_addr(edit_box_addr).filter(|&eb| is_single_line_edit_box(eb)) else {
        ORIGINAL_CLICK.get()(edit_box_addr, pos);
        return;
    };
    eu4_harmony_core_base::guarded("edit box click", || {
        let m = eu4_harmony_core_native::hooked_memory();
        let mut box_pos = [0i32; 2];
        if edit_box.vslot(&m, GuiEditBox::PLACE).and_then(|place| m.call(place, &[edit_box.addr(), box_pos.as_mut_ptr() as usize])).is_err() {
            return;
        }
        let rel_x = (*pos)[0] - box_pos[0];
        let rel_y = (*pos)[1] - box_pos[1];
        (*pos)[0] = rel_x;
        (*pos)[1] = rel_y;
        if rel_x >= 0 && rel_y >= 0 {
            let editor = edit_box.editor();
            if let Some(font) = editor.font_raw() {
                let text = editor.text();
                let formatting = u8::from(editor.formatting_raw());
                let state = VIEWS.lock().unwrap_or_else(|e| e.into_inner()).get(edit_box);
                let mut measure = |slice: &[u8]| measure_width(font, slice, formatting);
                let col = compute_click_column(state, text.raw_bytes(), rel_x, &mut measure);
                editor.set_line_raw(0);
                editor.set_column_raw(col.min(u16::MAX as usize) as u16);
            }
        }
        refresh_single_line(edit_box);
        let _ = UPDATE_CARET.call(&m, [edit_box.addr()]);
    });
}

fn focus_after(call: &mut Call) {
    if call.faulted() {
        return;
    }
    unsafe {
        if let Some(edit_box) = GuiEditBox::from_addr(call.arg(0)).filter(|&eb| is_single_line_edit_box(eb)) {
            refresh_single_line(edit_box);
            let _ = UPDATE_CARET.call(&call.memory(), [edit_box.addr()]);
        }
    }
}

fn blur_after(call: &mut Call) {
    if call.faulted() {
        return;
    }
    let Some(edit_box) = GuiEditBox::from_addr(call.arg(0)) else {
        return;
    };
    VIEWS.lock().unwrap_or_else(|e| e.into_inner()).on_blur(edit_box);
    unsafe {
        if is_single_line_edit_box(edit_box) {
            refresh_single_line(edit_box);
        }
    }
}

fn destroy_before(call: &mut Call) {
    if let Some(edit_box) = GuiEditBox::from_addr(call.arg(0)) {
        VIEWS.lock().unwrap_or_else(|e| e.into_inner()).forget(edit_box);
    }
}

/// Returns the merged native tooltip text when `target` is a live, visible,
/// unfocused, non-password single-line `CEditBox` whose displayed text is
/// currently ellipsized; `existing` is evaluated only when `target` is
/// truncated, and returning `None` skips the merge so an unreadable native
/// tooltip is never overwritten.
pub fn merged_tooltip(m: &Memory, target: usize, existing: &mut dyn FnMut() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    let edit_box = GuiEditBox::from_addr(target)?;
    if !VIEWS.lock().unwrap_or_else(|e| e.into_inner()).is_truncated(edit_box) {
        return None;
    }
    let elem = GuiElement::from_addr(edit_box.addr())?;
    if !edit_box.is_class(m, classes::EDIT_BOX).ok()? {
        return None;
    }
    if !elem.visible(m).ok()? || edit_box.focused(m).ok()? || edit_box.password(m).ok()? {
        return None;
    }
    let full = edit_box.editor().text().read(m).ok()?;
    if full.is_empty() || full.contains(&b'\n') {
        return None;
    }
    let existing = existing()?;
    merge_tooltip(&full, &existing)
}

pub fn points() -> Vec<Point> {
    vec![
        Point::replace(SPLIT_LINES, "48 89 5c 24 18 48 89 54 24 10 55 56 57 41 54 41", "editor split lines", split_lines as SplitLines, &ORIGINAL_SPLIT_LINES),
        Point::replace(
            UPDATE_TEXT,
            "48 89 5c 24 18 48 89 74 24 20 55 57 41 54 41 56",
            "edit box update displayed text",
            update_text as UpdateText,
            &ORIGINAL_UPDATE_TEXT,
        ),
        Point::keep(UPDATE_CARET, "48 89 5c 24 20 55 56 57 41 56 41 57 48 8b ec 48", "edit box update caret"),
        Point::replace(
            CARET_PIXEL_OFFSET,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48",
            "editor caret pixel offset",
            caret_pixel_offset as PixelOffset,
            &ORIGINAL_CARET_OFFSET,
        ),
        Point::replace(
            SELECTION_PIXEL_OFFSET,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48",
            "editor selection pixel offset",
            selection_pixel_offset as PixelOffset,
            &ORIGINAL_SELECTION_OFFSET,
        ),
        Point::replace(EDIT_BOX_CLICK, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55", "edit box click", edit_box_click as EditBoxClick, &ORIGINAL_CLICK),
        Point::observe(EDIT_BOX_FOCUS, "40 57 48 83 ec 30 80 b9 61 02 00 00 00 48 8b f9", "edit box focus", 1, None, Some(focus_after)),
        Point::observe(EDIT_BOX_BLUR, "48 89 5c 24 10 57 48 83 ec 20 80 b9 70 02 00 00", "edit box blur", 1, None, Some(blur_after)),
        Point::observe(EDIT_BOX_DESTROY, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57", "edit box destroy", 1, Some(destroy_before), None),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic width model: 16 px per CJK/non-ASCII char, 8 px per ASCII char, 4 px per `.`.
    fn mock_width(bytes: &[u8]) -> i32 {
        game_text::chars(bytes)
            .map(|(c, _)| match c {
                '.' => 4,
                c if c.is_ascii() => 8,
                _ => 16,
            })
            .sum()
    }

    #[test]
    fn lifecycle_unfocused_ellipsis_tooltip_focus_scroll_click_blur_and_destroy() {
        let mut views = EditBoxViews::default();
        let id = GuiEditBox::from_addr(0x1000).unwrap();
        let name = game_text::from_str("弗里斯兰自由佣兵团"); // 9 chars, 27 bytes, 144 px

        // 1. Unfocused in a 130 px box: ellipsized at 7 chars (21 bytes) + "..." (124 px <= 130).
        let out = views.refresh(id, &ViewSnapshot { full_text: &name, focused: false, caret_col: 27, box_width: 130 }, &mut mock_width);
        assert_eq!(game_text::to_utf8(&out.displayed), "弗里斯兰自由佣...");
        assert!(!out.scroll_changed);
        assert!(views.is_truncated(id));

        // 2. While unfocused and truncated, tooltip merges without duplicating existing text.
        let native_tip = game_text::from_str("点击重命名军队");
        let merged = views.tooltip_for(id, &name, &mut || native_tip.clone()).unwrap();
        assert_eq!(game_text::to_utf8(&merged), "§Y弗里斯兰自由佣兵团§!\n点击重命名军队");
        assert_eq!(views.tooltip_for(id, &name, &mut || game_text::from_str("§G弗里斯兰自由佣兵团§!（佣兵）")), None);

        // 3. Focusing scrolls to keep caret at end (27) visible and reports scroll_changed.
        let out = views.refresh(id, &ViewSnapshot { full_text: &name, focused: true, caret_col: 27, box_width: 130 }, &mut mock_width);
        assert_eq!(game_text::to_utf8(&out.displayed), "斯兰自由佣兵团");
        assert!(out.scroll_changed);
        assert!(!views.is_truncated(id));
        // Focused box suppresses truncated tooltip without even evaluating `existing`.
        let mut evaluated = false;
        assert_eq!(
            views.tooltip_for(id, &name, &mut || {
                evaluated = true;
                Vec::new()
            }),
            None
        );
        assert!(!evaluated);

        // 4. Click mapping uses the active scroll offset (byte 6 = "斯").
        assert_eq!(views.click_column(id, &name, 0, &mut mock_width), 6);
        assert_eq!(views.click_column(id, &name, 7, &mut mock_width), 6);
        assert_eq!(views.click_column(id, &name, 9, &mut mock_width), 9);
        assert_eq!(views.click_column(id, &name, 200, &mut mock_width), 27);

        // 5. Pixel offsets for caret and selection reflect scroll, extra_x, and font origin.
        let caret_pos = views.pixel_offset(
            id,
            &PixelOffsetQuery { full_text: &name, col: 9, box_width: 130, extra_x: 0, font_offset: FontOffset { x: 2, y: 5 } },
            &mut mock_width,
        );
        assert_eq!(caret_pos, PixelPos { x: 18, y: 5 }); // "斯" = 16 + font_x 2
        let sel_pos = views.pixel_offset(
            id,
            &PixelOffsetQuery { full_text: &name, col: 27, box_width: 130, extra_x: 3, font_offset: FontOffset { x: 1, y: 2 } },
            &mut mock_width,
        );
        assert_eq!(sel_pos, PixelPos { x: 116, y: 2 }); // 7 * 16 = 112 + extra 3 + font_x 1

        // 6. Moving caret inside viewport keeps scroll stable (`scroll_changed == false`).
        let out = views.refresh(id, &ViewSnapshot { full_text: &name, focused: true, caret_col: 9, box_width: 130 }, &mut mock_width);
        assert!(!out.scroll_changed);
        assert_eq!(game_text::to_utf8(&out.displayed), "斯兰自由佣兵团");

        // 7. Moving caret to 0 scrolls back to start and clips the right edge cleanly.
        let out = views.refresh(id, &ViewSnapshot { full_text: &name, focused: true, caret_col: 0, box_width: 130 }, &mut mock_width);
        assert!(out.scroll_changed);
        assert_eq!(game_text::to_utf8(&out.displayed), "弗里斯兰自由佣兵");

        // 8. Deleting trailing chars pulls a scrolled viewport back to 0 when text fits.
        views.refresh(id, &ViewSnapshot { full_text: &name, focused: true, caret_col: 27, box_width: 130 }, &mut mock_width);
        let shorter = game_text::from_str("弗里斯兰自由佣"); // 7 * 16 = 112 <= 126
        let out = views.refresh(id, &ViewSnapshot { full_text: &shorter, focused: true, caret_col: shorter.len(), box_width: 130 }, &mut mock_width);
        assert!(out.scroll_changed);
        assert_eq!(out.displayed, shorter);

        // 9. Blur resets scroll and restores unfocused ellipsis; destroy clears tracked state.
        views.refresh(id, &ViewSnapshot { full_text: &name, focused: true, caret_col: 27, box_width: 130 }, &mut mock_width);
        views.on_blur(id);
        let out = views.refresh(id, &ViewSnapshot { full_text: &name, focused: false, caret_col: 27, box_width: 130 }, &mut mock_width);
        assert_eq!(game_text::to_utf8(&out.displayed), "弗里斯兰自由佣...");
        assert!(views.is_truncated(id));

        views.forget(id);
        assert!(!views.is_truncated(id));
        assert_eq!(views.tooltip_for(id, &name, &mut || native_tip.clone()), None);
    }

    #[test]
    fn exact_fit_ultra_narrow_box_stale_bounds_and_formatted_tooltip() {
        let mut views = EditBoxViews::default();
        let id = GuiEditBox::from_addr(0x2000).unwrap();
        let name = game_text::from_str("弗里斯兰自由佣兵团"); // 144 px

        // Exact 144 px fit does not truncate (no vanilla "O" margin subtracted).
        let out = views.refresh(id, &ViewSnapshot { full_text: &name, focused: false, caret_col: 0, box_width: 144 }, &mut mock_width);
        assert_eq!(out.displayed, name);
        assert!(!views.is_truncated(id));

        // Ultra-narrow box smaller than "..." (12 px) truncates without ellipsis and tracks exact visible_end.
        let out = views.refresh(id, &ViewSnapshot { full_text: b"abcdef", focused: false, caret_col: 0, box_width: 10 }, &mut mock_width);
        assert_eq!(out.displayed, b"a");
        assert!(views.is_truncated(id));
        assert_eq!(views.get(id), Some(BoxState { scroll_byte: 0, visible_end: 1, truncated: true }));

        // Text that naturally ends with "..." keeps exact visible_end instead of guessing from suffix.
        let dotted = b"ab..."; // 2*8 + 3*4 = 28 px
        let out = views.refresh(id, &ViewSnapshot { full_text: dotted, focused: false, caret_col: 0, box_width: 24 }, &mut mock_width);
        assert_eq!(out.displayed, b"a...");
        assert_eq!(views.get(id).unwrap().visible_end, 1);

        // Pixel offset and click safely clamp when text shrinks underneath stale state.
        views.refresh(id, &ViewSnapshot { full_text: &name, focused: true, caret_col: 27, box_width: 130 }, &mut mock_width);
        let tiny = b"xy";
        assert_eq!(views.click_column(id, tiny, 50, &mut mock_width), 2);
        assert_eq!(
            views.pixel_offset(
                id,
                &PixelOffsetQuery { full_text: tiny, col: 2, box_width: 130, extra_x: 0, font_offset: FontOffset::default() },
                &mut mock_width
            ),
            PixelPos { x: 0, y: 0 }
        );

        // Tooltip with existing formatting avoids double `§Y...§!` wrapping, and empty existing uses full text directly.
        let formatted = game_text::from_str("§R特殊§!名称");
        views.refresh(id, &ViewSnapshot { full_text: &formatted, focused: false, caret_col: 0, box_width: 40 }, &mut mock_width);
        let native = game_text::from_str("说明");
        let merged = views.tooltip_for(id, &formatted, &mut || native.clone()).unwrap();
        assert_eq!(game_text::to_utf8(&merged), "§R特殊§!名称\n说明");
        assert_eq!(views.tooltip_for(id, &formatted, &mut Vec::new), Some(formatted));

        // Mixed-color text keeps its own formatting without prepending `§Y`.
        let mixed = game_text::from_str("士气 §G+10%§!");
        let merged_mixed = merge_tooltip(&mixed, &native).unwrap();
        assert_eq!(game_text::to_utf8(&merged_mixed), "士气 §G+10%§!\n说明");

        // UTF-8 characters containing raw byte `0xA7` (such as `大` = `E5 A4 A7`)
        // are not mistaken for `§` color codes and still get the `§Y...§!` wrapper.
        let cjk_0xa7 = game_text::from_str("大明第一军团");
        assert!(cjk_0xa7.contains(&0xa7));
        let merged_cjk = merge_tooltip(&cjk_0xa7, &native).unwrap();
        assert_eq!(game_text::to_utf8(&merged_cjk), "§Y大明第一军团§!\n说明");

        // Unclosed color codes are closed before both existing text and any
        // native delayed text that follows an empty main string.
        let unclosed = game_text::from_str("§R赤字");
        let merged_unclosed = merge_tooltip(&unclosed, &native).unwrap();
        assert_eq!(game_text::to_utf8(&merged_unclosed), "§R赤字§!\n说明");
        let empty_unclosed = merge_tooltip(&unclosed, b"").unwrap();
        assert_eq!(game_text::to_utf8(&empty_unclosed), "§R赤字§!");

        // A dangling trailing `§` is trimmed so it cannot swallow `§!` or `\n`.
        let dangling = merge_tooltip(b"\xa7Rfoo\xa7", &native).unwrap();
        assert_eq!(game_text::to_utf8(&dangling), "§Rfoo§!\n说明");
        let plain_dangling = merge_tooltip(b"foo\xa7", &native).unwrap();
        assert_eq!(game_text::to_utf8(&plain_dangling), "§Yfoo§!\n说明");
        assert_eq!(merge_tooltip(b"foo\xa7", b""), Some(b"foo".to_vec()));
        assert_eq!(merge_tooltip(b"foo\xa7", b"foo"), None);
        assert_eq!(merge_tooltip(b"\xa7", &native), None);

        // Color-only text has no visible content and must not prepend a blank line
        // or populate an otherwise empty tooltip with invisible color escapes.
        for invisible in [b"\xa7R".as_slice(), b"\xa7!", b"\xa7R\xa7!", b"\xa7R\xa7"] {
            assert_eq!(merge_tooltip(invisible, &native), None);
            assert_eq!(merge_tooltip(invisible, b""), None);
        }
    }
}
