//! Generic hover tooltip completion for ellipsized read-only `CTextBox`
//! controls (`instantTextBoxType` with `fixedsize = yes`), including
//! `alwaystransparent = yes` overlays such as mercenary company leaders,
//! leader skills, and outliner labels.
//!
//! When `0x15f42c0` fits text through `0x159f510` and appends `"..."`, the
//! engine records `was_truncated = 1` at `GuiTextRenderer::TRUNCATED` (`+0x281`)
//! while keeping the full un-truncated string at `GuiTextBox::TEXT` (`+0x170`).
//! Non-transparent text boxes arrive directly as the scene hit target from
//! `0x14debe0`; `alwaystransparent = yes` text boxes pass clicks through to
//! the underlying button or background, yet still sit in `GuiScene::DRAW_LIST`
//! (`+0x298`) above that hit target in Z-order. Scanning `DRAW_LIST` from top
//! to bottom until the native hit target locates only overlays drawn *above*
//! the hit element, never peeking through an occluding dialog or panel.

use eu4_harmony_core_native::{
    game_string, game_text,
    hooks::Call,
    layout::PtrVec,
    memory::Memory,
    objects::{gui::classes, GuiElement, GuiScene, GuiTextBox, GuiTextRenderer, NativeString},
    points::{GameFunction, Point},
};

/// `CText::SetText(renderer, const std::string* text, bool resize_height)`:
/// copies `text` into `renderer + 0x1b0`, clears `renderer + 0x281`, and lays
/// out / ellipsizes via `0x159f510` when `fixedsize = yes` or `resize_height`.
const SET_TEXT_RENDERER: GameFunction<3> = GameFunction::at(0x15f42c0);

/// Return address of the `0x15f42c0` call in `0x1235060` that lays out a
/// mercenary company entry's `company_leader_skill` text box.
const COMPANY_LEADER_SKILL_SET_TEXT_RETURN: usize = 0x12358dc;

/// Upper bound on scene draw-list length read in a single hover scan, matching
/// the native tooltip filter cap.
const MAX_DRAW_NODES: usize = 16384;

/// Maximum un-truncated byte length merged into a tooltip so unexpectedly long
/// multiline fixedsize boxes cannot flood the screen.
const MAX_TOOLTIP_TEXT_BYTES: usize = 512;

/// Maximum embedded newline count allowed when merging truncated read-only
/// text into a tooltip.
const MAX_TOOLTIP_NEWLINES: usize = 3;

/// Cursor coordinates in client pixels as passed to `0x14debe0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClientCursor {
    pub x: i32,
    pub y: i32,
}

/// Cursor coordinates scaled into GUI units (`client * scene.cursor_scale`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct GuiCursor {
    x: f32,
    y: f32,
}

/// Two-axis scale factor (client -> GUI or GUI -> clip pixels).
#[derive(Clone, Copy, Debug, PartialEq)]
struct GuiScale {
    x: f32,
    y: f32,
}

/// Scissor clip rectangle in clip pixels (`GuiTextRenderer::CLIP_RECT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClipRect {
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

/// Resolved hit-test bounds of a text renderer in GUI units (`0x15f44e0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TextBoxBounds {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

/// Pure orientation resolution matching `0x152dce0`.
fn resolve_orientation(orientation: u32, parent: [i32; 2], pos: [i32; 2]) -> [i32; 2] {
    match orientation {
        0 => pos,
        1 => [parent[0].wrapping_add(pos[0]), pos[1]],
        2 => [pos[0], parent[1].wrapping_add(pos[1])],
        3 => [parent[0].wrapping_add(pos[0]), parent[1].wrapping_add(pos[1])],
        4 => [pos[0], (parent[1] / 2).wrapping_add(pos[1])],
        5 => [parent[0].wrapping_add(pos[0]), (parent[1] / 2).wrapping_add(pos[1])],
        6 => [(parent[0] / 2).wrapping_add(pos[0]), (parent[1] / 2).wrapping_add(pos[1])],
        7 => [(parent[0] / 2).wrapping_add(pos[0]), pos[1]],
        8 => [(parent[0] / 2).wrapping_add(pos[0]), parent[1].wrapping_add(pos[1])],
        _ => [0, 0],
    }
}

/// Computes `CText`'s screen-space GUI hit rectangle as in `0x15f44e0`.
fn resolve_bounds(orientation: u32, parent: [i32; 2], pos: [i32; 2], world_tx: f32, world_ty: f32, width: i32, height: i32) -> Option<TextBoxBounds> {
    if !world_tx.is_finite() || !world_ty.is_finite() || width <= 0 || height <= 0 {
        return None;
    }
    let resolved = resolve_orientation(orientation, parent, pos);
    Some(TextBoxBounds { left: (world_tx as i32).wrapping_add(resolved[0]), top: resolved[1].wrapping_sub(world_ty as i32), width, height })
}

/// Checks whether `cursor` lies inside a node's scissor clip rectangle,
/// matching `0x14dda50` (`0x14ddadd`..`0x14ddb4f`).
fn clip_contains(clip: ClipRect, cursor: GuiCursor, clip_scale: GuiScale) -> bool {
    let sx = cursor.x * clip_scale.x;
    let sy = cursor.y * clip_scale.y;
    (clip.left as f32) <= sx && sx <= (clip.right as f32) && (clip.top as f32) <= sy && sy <= (clip.bottom as f32)
}

/// Checks whether `cursor` lies strictly inside `bounds`, matching `0x15f44e0`
/// (`0x15f4549`..`0x15f4571`).
fn bounds_contain(bounds: TextBoxBounds, cursor: GuiCursor) -> bool {
    if !cursor.x.is_finite() || !cursor.y.is_finite() || cursor.x < 0.0 || cursor.y < 0.0 {
        return false;
    }
    let cx = (cursor.x as i32 as u16) as i32;
    let cy = (cursor.y as i32 as u16) as i32;
    bounds.left < cx && cx < bounds.left.saturating_add(bounds.width) && bounds.top < cy && cy < bounds.top.saturating_add(bounds.height)
}

/// Trims leading and trailing ASCII whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`)
/// without disturbing multibyte UTF-8 or game formatting bytes.
fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(bytes.len());
    let end = bytes.iter().rposition(|b| !b.is_ascii_whitespace()).map_or(start, |i| i + 1);
    &bytes[start..end]
}

/// Filters `full_text` for read-only tooltip merging (trimming surrounding
/// ASCII whitespace and rejecting empty or overly long multiline text).
fn mergeable_text(full_text: &[u8]) -> Option<&[u8]> {
    let trimmed = trim_ascii(full_text);
    if trimmed.is_empty() || trimmed.len() > MAX_TOOLTIP_TEXT_BYTES {
        return None;
    }
    if trimmed.iter().filter(|&&b| b == b'\n').count() > MAX_TOOLTIP_NEWLINES {
        return None;
    }
    Some(trimmed)
}

/// Merges a truncated read-only text box's un-truncated text into the native
/// tooltip's existing main string without touching native delayed text.
/// Returns `None` when no change is needed (empty, color-only, oversized, or
/// already present in `existing_main`).
#[cfg(test)]
fn merge_tooltip(full_text: &[u8], existing_main: &[u8]) -> Option<Vec<u8>> {
    let trimmed = mergeable_text(full_text)?;
    game_text::merge_tooltip(trimmed, existing_main)
}

/// Returns whether `text_box` is a live, visible, non-scrolling `CTextBox`
/// whose renderer is `expected_renderer` (when `Some`) and currently marked
/// truncated (`GuiTextRenderer::TRUNCATED != 0`).
fn is_truncated_text_box(m: &Memory, text_box: GuiTextBox, expected_renderer: Option<GuiTextRenderer>) -> bool {
    let check = || -> eu4_harmony_core_base::Result<bool> {
        let element = GuiElement::from_addr(text_box.addr()).expect("non-null text box");
        if !text_box.is_class(m, classes::TEXT_BOX)? || !element.visible(m)? || element.dead(m)? || text_box.scrollbar(m)? != 0 {
            return Ok(false);
        }
        let Some(renderer) = text_box.renderer(m)? else {
            return Ok(false);
        };
        if expected_renderer.is_some_and(|want| want != renderer) || !renderer.is_class(m, classes::TEXT_RENDERER)? {
            return Ok(false);
        }
        renderer.truncated(m)
    };
    check().unwrap_or(false)
}

/// Checks whether a `TEXT_RENDERER` node is hit by `cursor` (respecting
/// any active scissor clip rectangle).
fn renderer_hit(m: &Memory, node: GuiTextRenderer, cursor: GuiCursor, clip_scale: GuiScale) -> bool {
    let check = || -> eu4_harmony_core_base::Result<bool> {
        if node.clip_enabled(m)? {
            let [left, top, right, bottom] = node.clip_rect().read_array(m)?;
            let clip = ClipRect { left, top, right, bottom };
            if !clip_contains(clip, cursor, clip_scale) {
                return Ok(false);
            }
        }
        let orientation = node.orientation(m)?;
        let pos = node.pos().read_array(m)?;
        let parent = node.parent_size().read_array(m)?;
        let width = node.width(m)?;
        let height = node.height(m)?;
        let world_tx = node.world_tx(m)?;
        let world_ty = node.world_ty(m)?;
        let Some(bounds) = resolve_bounds(orientation, parent, pos, world_tx, world_ty, width, height) else {
            return Ok(false);
        };
        Ok(bounds_contain(bounds, cursor))
    };
    check().unwrap_or(false)
}

/// Finds the topmost truncated read-only `CTextBox` under `client_cursor`:
/// first checking `alwaystransparent = yes` text boxes drawn above `hit_element`
/// in `GuiScene::DRAW_LIST`, then falling back to `hit_element` itself.
pub(crate) fn find_at(m: &Memory, scene: Option<GuiScene>, client_cursor: ClientCursor, hit_element: Option<GuiElement>) -> Option<GuiTextBox> {
    if let Some(scene) = scene {
        let scan = || -> eu4_harmony_core_base::Result<Option<GuiTextBox>> {
            let draw_list = PtrVec::<GuiTextRenderer>::from_addr(scene.draw_list().addr()).expect("non-null draw list");
            let (begin, end) = draw_list.bounds(m)?;
            let elem = std::mem::size_of::<usize>();
            if begin == 0 || end <= begin || !(end - begin).is_multiple_of(elem) {
                return Ok(None);
            }
            let count = (end - begin) / elem;
            if count > MAX_DRAW_NODES {
                return Ok(None);
            }
            let cursor_scale = GuiScale { x: scene.cursor_scale_x(m)?, y: scene.cursor_scale_y(m)? };
            let clip_scale = GuiScale { x: scene.clip_scale_x(m)?, y: scene.clip_scale_y(m)? };
            let cursor = GuiCursor { x: client_cursor.x as f32 * cursor_scale.x, y: client_cursor.y as f32 * cursor_scale.y };
            for idx in (0..count).rev() {
                let Some(node) = GuiTextRenderer::from_addr(m.ptr(begin + idx * elem)?) else {
                    continue;
                };
                let hit_owner = if hit_element.is_some() {
                    let owner = node.owner(m)?;
                    if owner == hit_element {
                        break;
                    }
                    Some(owner)
                } else {
                    None
                };
                if !node.is_class(m, classes::TEXT_RENDERER)? || !node.truncated(m)? || !node.transparent(m)? {
                    continue;
                }
                let owner = match hit_owner {
                    Some(owner) => owner,
                    None => node.owner(m)?,
                };
                let Some(tb) = owner.and_then(|o| GuiTextBox::from_addr(o.addr())) else {
                    continue;
                };
                if is_truncated_text_box(m, tb, Some(node)) && renderer_hit(m, node, cursor, clip_scale) {
                    return Ok(Some(tb));
                }
            }
            Ok(None)
        };
        if let Ok(Some(found)) = scan() {
            return Some(found);
        }
    }
    if let Some(tb) = hit_element.and_then(|el| GuiTextBox::from_addr(el.addr())) {
        if is_truncated_text_box(m, tb, None) {
            return Some(tb);
        }
    }
    None
}

/// Resolves the merged main tooltip string for a truncated read-only `CTextBox`
/// located during the current tooltip presentation call. Returns `None` if the
/// text box is no longer truncated, the native main tooltip cannot be read, or
/// no change is needed.
pub(crate) fn resolve_tooltip(m: &Memory, tb: GuiTextBox, existing: &mut dyn FnMut() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    if !is_truncated_text_box(m, tb, None) {
        return None;
    }
    let full = tb.text().read(m).ok()?;
    let trimmed = mergeable_text(&full)?;
    let existing_main = existing()?;
    game_text::merge_tooltip(trimmed, &existing_main)
}

/// Compacts decorative ASCII spaces around `(`, `/`, and `)` (as well as
/// surrounding ASCII whitespace) in a mercenary general's skill string, e.g.
/// `" ( 4£...£ / 3£...£ / 2£...£ / 1£...£)"` -> `"(4£...£/3£...£/2£...£/1£...£)"`.
/// Returns `None` when the text is empty, oversized, or already compact.
fn compact_leader_skill(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.is_empty() || bytes.len() > MAX_TOOLTIP_TEXT_BYTES {
        return None;
    }
    let trimmed = trim_ascii(bytes);
    if trimmed.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len());
    let mut i = 0;
    while i < trimmed.len() {
        let b = trimmed[i];
        if b == b' ' {
            let prev = out.last().copied();
            let mut next = i;
            while next < trimmed.len() && trimmed[next] == b' ' {
                next += 1;
            }
            let after = trimmed.get(next).copied();
            if matches!(prev, Some(b'(' | b'/')) || matches!(after, Some(b'/' | b')')) {
                i = next;
                continue;
            }
        }
        out.push(b);
        i += 1;
    }
    (out != bytes).then_some(out)
}

/// After `0x1235060` lays out `company_leader_skill` through `0x15f42c0`,
/// retry with a whitespace-compacted temporary string only if the native
/// layout ellipsized (`GuiTextRenderer::TRUNCATED != 0`). Vanilla fonts and UI
/// mods with a wider box stay pixel-identical; the full original string stays
/// in `CTextBox + 0x170` so the generic tooltip fallback still applies if even
/// the compacted text overflows (or if an external re-layout rebuilds from
/// `+0x170` before the next mercenary list refresh).
fn set_text_after(call: &mut Call) {
    if call.faulted() || eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() {
        return;
    }
    let m = call.memory();
    if call.caller() != m.at(COMPANY_LEADER_SKILL_SET_TEXT_RETURN) {
        return;
    }
    let Some(renderer) = GuiTextRenderer::from_addr(call.arg(0)) else {
        return;
    };
    let Some(text) = NativeString::from_addr(call.arg(1)) else {
        return;
    };
    let resize_height = call.arg(2);
    let truncated = match renderer.truncated(&m) {
        Ok(v) => v,
        Err(e) => {
            log_once!("mercenary leader skill: cannot read truncation flag: {e}");
            return;
        }
    };
    if !truncated {
        return;
    }
    let full = match text.read(&m) {
        Ok(s) => s,
        Err(e) => {
            log_once!("mercenary leader skill: cannot read skill text: {e}");
            return;
        }
    };
    let Some(compact) = compact_leader_skill(&full) else {
        return;
    };
    let mut temp = game_string::empty();
    let temp_ptr = temp.as_mut_ptr() as usize;
    if let Err(e) = game_string::append_checked(&m, temp_ptr, &compact) {
        log_once!("mercenary leader skill: cannot build compact string: {e}");
        return;
    }
    // Nested call's return address lies in Harmony rather than 0x12358dc,
    // so set_text_after exits immediately without recursing.
    let result = SET_TEXT_RENDERER.call(&m, [renderer.addr(), temp_ptr, resize_height]);
    if let Err(e) = game_string::destroy_checked(&m, temp_ptr) {
        log_once!("mercenary leader skill: cannot free compact string: {e}");
    }
    if let Err(e) = result {
        log_once!("mercenary leader skill: compact re-layout failed: {e}");
    }
}

pub(crate) fn points() -> Vec<Point> {
    vec![
        Point::observe(
            SET_TEXT_RENDERER,
            "48 89 5c 24 18 48 89 6c 24 20 56 57 41 56 48 81 ec 80 00 00 00",
            "text renderer text layout",
            3,
            None,
            Some(set_text_after),
        ),
        Point::keep(0x1235885usize, "48 8d 15 14 57 b3 00 ff 90 98 00 00 00", "mercenary entry looks up company_leader_skill"),
        Point::keep(0x12358c6usize, "45 33 c0 48 8d 96 70 01 00 00 48 8b 8e 18 01 00 00 e8 e4 e9 3b 00", "mercenary entry lays out company_leader_skill")
            .uses(&[GuiTextBox::TEXT, GuiTextBox::RENDERER]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_resolution_matches_all_native_anchors() {
        let parent = [325, 117];
        assert_eq!(resolve_orientation(0, parent, [20, 61]), [20, 61]);
        assert_eq!(resolve_orientation(1, parent, [-100, 33]), [225, 33]);
        assert_eq!(resolve_orientation(2, parent, [10, -20]), [10, 97]);
        assert_eq!(resolve_orientation(3, parent, [-2, -30]), [323, 87]);
        assert_eq!(resolve_orientation(4, parent, [5, -10]), [5, 48]);
        assert_eq!(resolve_orientation(5, parent, [-5, 10]), [320, 68]);
        assert_eq!(resolve_orientation(6, parent, [-10, -5]), [152, 53]);
        assert_eq!(resolve_orientation(7, parent, [0, 12]), [162, 12]);
        assert_eq!(resolve_orientation(8, parent, [0, -12]), [162, 105]);
        assert_eq!(resolve_orientation(99, parent, [20, 61]), [0, 0]);
    }

    #[test]
    fn bounds_and_scissor_clip_match_native_hit_rules() {
        // Mercenary company_leader_skill at (20, 61) size 170x18 inside an entry translated to (25, 150).
        // Note 0x15f44e0 adds world_tx and subtracts world_ty (parent screen transform uses negative Y).
        let bounds = resolve_bounds(0, [325, 117], [20, 61], 25.0, -150.0, 170, 18).unwrap();
        assert_eq!(bounds, TextBoxBounds { left: 45, top: 211, width: 170, height: 18 });

        assert!(bounds_contain(bounds, GuiCursor { x: 46.0, y: 212.0 }));
        assert!(bounds_contain(bounds, GuiCursor { x: 214.0, y: 228.0 }));
        // Strict inequalities on edges, matching 0x15f44e0.
        assert!(!bounds_contain(bounds, GuiCursor { x: 45.0, y: 220.0 }));
        assert!(!bounds_contain(bounds, GuiCursor { x: 215.0, y: 220.0 }));
        assert!(!bounds_contain(bounds, GuiCursor { x: 100.0, y: 211.0 }));
        assert!(!bounds_contain(bounds, GuiCursor { x: 100.0, y: 229.0 }));
        assert!(!bounds_contain(bounds, GuiCursor { x: -1.0, y: 220.0 }));

        // Scissor clip for a scrolled list box.
        let clip = ClipRect { left: 20, top: 150, right: 400, bottom: 500 };
        let scale = GuiScale { x: 1.5, y: 1.5 };
        assert!(clip_contains(clip, GuiCursor { x: 100.0, y: 220.0 }, scale));
        assert!(!clip_contains(clip, GuiCursor { x: 100.0, y: 400.0 }, scale));
    }

    #[test]
    fn merge_tooltip_prepends_non_destructively_and_respects_color_boundaries() {
        let skill =
            game_text::from_str(" ( 4£military_view_icon_fire£ / 3£military_view_icon_shock£ / 2£military_view_icon_maneuver£ / 1£military_view_icon_siege£)");
        let existing = game_text::from_str("自由佣兵团可供雇佣。");

        // Plain text without color codes gets §Y...§! header above existing main text.
        let merged = merge_tooltip(&skill, &existing).unwrap();
        assert_eq!(
            merged,
            game_text::from_str(
                "§Y( 4£military_view_icon_fire£ / 3£military_view_icon_shock£ / 2£military_view_icon_maneuver£ / 1£military_view_icon_siege£)§!\n自由佣兵团可供雇佣。"
            )
        );

        // Full text already present in the native tooltip is left untouched.
        let company = game_text::from_str("自由佣兵团");
        assert_eq!(merge_tooltip(&company, &existing), None);

        // Empty native tooltip gets the trimmed full text directly without §Y or trailing newline.
        let only = merge_tooltip(&skill, b"").unwrap();
        assert_eq!(
            only,
            game_text::from_str("( 4£military_view_icon_fire£ / 3£military_view_icon_shock£ / 2£military_view_icon_maneuver£ / 1£military_view_icon_siege£)")
        );

        // UTF-8 characters containing byte 0xA7 (e.g. `大` = E5 A4 A7) still get §Y...§!.
        let cjk_0xa7 = game_text::from_str("大明皇家佣兵团");
        assert!(cjk_0xa7.contains(&0xa7));
        assert_eq!(merge_tooltip(&cjk_0xa7, &existing).unwrap(), game_text::from_str("§Y大明皇家佣兵团§!\n自由佣兵团可供雇佣。"));

        // Mixed-color text keeps its own formatting without extra §Y.
        let mixed = game_text::from_str("士气 §G+10%§!");
        assert_eq!(merge_tooltip(&mixed, &existing).unwrap(), game_text::from_str("士气 §G+10%§!\n自由佣兵团可供雇佣。"));

        // Already formatted with closed color keeps its color without extra §Y.
        let leader = game_text::from_str("§G克里斯托弗·冯·华伦斯坦§!");
        assert_eq!(merge_tooltip(&leader, &existing).unwrap(), game_text::from_str("§G克里斯托弗·冯·华伦斯坦§!\n自由佣兵团可供雇佣。"));

        // Unclosed color is automatically closed before both existing text and any delayed text.
        let unclosed = game_text::from_str("§R赤字");
        assert_eq!(merge_tooltip(&unclosed, &existing).unwrap(), game_text::from_str("§R赤字§!\n自由佣兵团可供雇佣。"));
        assert_eq!(merge_tooltip(&unclosed, b"").unwrap(), game_text::from_str("§R赤字§!"));

        // Whitespace-only, color-only, or overly long multiline text is skipped.
        assert_eq!(merge_tooltip(b"   \t\n ", &existing), None);
        assert_eq!(merge_tooltip(b"\xa7G  \xa7!", &existing), None);
        assert_eq!(merge_tooltip(b"a\nb\nc\nd\ne", &existing), None);
        assert_eq!(merge_tooltip(&vec![b'a'; MAX_TOOLTIP_TEXT_BYTES + 1], &existing), None);
    }

    struct FakeTextBox {
        tb: Box<[u8; 0x220]>,
        renderer: Box<[u8; 0x290]>,
    }

    impl FakeTextBox {
        fn new(pos: [i32; 2], size: [i32; 2], transparent: bool, truncated: bool, text: &[u8]) -> Self {
            let mut tb = Box::new([0u8; 0x220]);
            let mut renderer = Box::new([0u8; 0x290]);
            let tb_ptr = tb.as_mut_ptr() as usize;
            let r_ptr = renderer.as_mut_ptr() as usize;
            let write_usize = |buf: &mut [u8], off: usize, v: usize| buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
            let write_i32 = |buf: &mut [u8], off: usize, v: i32| buf[off..off + 4].copy_from_slice(&v.to_le_bytes());

            write_usize(&mut tb[..], 0, classes::TEXT_BOX);
            tb[GuiElement::VISIBLE] = 1;
            tb[GuiElement::DEAD] = 0;
            write_usize(&mut tb[..], GuiTextBox::RENDERER, r_ptr);
            write_usize(&mut tb[..], GuiTextBox::SCROLLBAR, 0);
            // Inline std::string (SSO, len <= 15) for small test strings.
            assert!(text.len() <= 15);
            tb[GuiTextBox::TEXT..GuiTextBox::TEXT + text.len()].copy_from_slice(text);
            write_usize(&mut tb[..], GuiTextBox::TEXT + 0x10, text.len());
            write_usize(&mut tb[..], GuiTextBox::TEXT + 0x18, 15);

            write_usize(&mut renderer[..], 0, classes::TEXT_RENDERER);
            write_usize(&mut renderer[..], GuiTextRenderer::OWNER, tb_ptr);
            write_i32(&mut renderer[..], GuiTextRenderer::POS, pos[0]);
            write_i32(&mut renderer[..], GuiTextRenderer::POS + 4, pos[1]);
            write_i32(&mut renderer[..], GuiTextRenderer::WIDTH, size[0]);
            write_i32(&mut renderer[..], GuiTextRenderer::HEIGHT, size[1]);
            renderer[GuiTextRenderer::TRANSPARENT] = transparent as u8;
            renderer[GuiTextRenderer::TRUNCATED] = truncated as u8;

            Self { tb, renderer }
        }

        fn tb_ptr(&self) -> usize {
            self.tb.as_ptr() as usize
        }

        fn renderer_ptr(&self) -> usize {
            self.renderer.as_ptr() as usize
        }

        fn set_clip(&mut self, clip: ClipRect) {
            self.renderer[GuiTextRenderer::CLIP_ENABLED] = 1;
            self.renderer[GuiTextRenderer::CLIP_RECT..GuiTextRenderer::CLIP_RECT + 2].copy_from_slice(&clip.left.to_le_bytes());
            self.renderer[GuiTextRenderer::CLIP_RECT + 2..GuiTextRenderer::CLIP_RECT + 4].copy_from_slice(&clip.top.to_le_bytes());
            self.renderer[GuiTextRenderer::CLIP_RECT + 4..GuiTextRenderer::CLIP_RECT + 6].copy_from_slice(&clip.right.to_le_bytes());
            self.renderer[GuiTextRenderer::CLIP_RECT + 6..GuiTextRenderer::CLIP_RECT + 8].copy_from_slice(&clip.bottom.to_le_bytes());
        }

        fn set_scrollbar(&mut self, scrollbar: usize) {
            self.tb[GuiTextBox::SCROLLBAR..GuiTextBox::SCROLLBAR + 8].copy_from_slice(&scrollbar.to_le_bytes());
        }
    }

    struct FakeNode {
        buf: Box<[u8; 0x140]>,
    }

    impl FakeNode {
        fn new(owner: usize) -> Self {
            let mut buf = Box::new([0u8; 0x140]);
            buf[GuiTextRenderer::OWNER..GuiTextRenderer::OWNER + 8].copy_from_slice(&owner.to_le_bytes());
            Self { buf }
        }

        fn ptr(&self) -> usize {
            self.buf.as_ptr() as usize
        }
    }

    struct FakeScene {
        buf: Box<[u8; 0x500]>,
        _nodes: Vec<usize>,
    }

    impl FakeScene {
        fn new(nodes: Vec<usize>) -> Self {
            let mut buf = Box::new([0u8; 0x500]);
            let begin = nodes.as_ptr() as usize;
            let end = begin + nodes.len() * size_of::<usize>();
            buf[GuiScene::DRAW_LIST..GuiScene::DRAW_LIST + 8].copy_from_slice(&begin.to_le_bytes());
            buf[GuiScene::DRAW_LIST + 8..GuiScene::DRAW_LIST + 16].copy_from_slice(&end.to_le_bytes());
            buf[GuiScene::DRAW_LIST + 16..GuiScene::DRAW_LIST + 24].copy_from_slice(&end.to_le_bytes());
            for off in [GuiScene::CURSOR_SCALE_X, GuiScene::CURSOR_SCALE_Y, GuiScene::CLIP_SCALE_X, GuiScene::CLIP_SCALE_Y] {
                buf[off..off + 4].copy_from_slice(&1.0f32.to_bits().to_le_bytes());
            }
            Self { buf, _nodes: nodes }
        }

        fn ptr(&self) -> usize {
            self.buf.as_ptr() as usize
        }
    }

    #[test]
    fn find_at_respects_z_order_clip_and_truncation_flags() {
        let m = Memory { base: 0 };
        let button_elem = 0xdead_beefusize;
        let dialog_elem = 0xfeed_faceusize;

        let button_node = FakeNode::new(button_elem);
        let overlay_truncated = FakeTextBox::new([20, 60], [170, 18], true, true, b"4 / 3 / 2 / 1");
        let overlay_clean = FakeTextBox::new([20, 40], [170, 18], true, false, b"Short");
        let mut overlay_clipped = FakeTextBox::new([20, 60], [170, 18], true, true, b"Clipped");
        overlay_clipped.set_clip(ClipRect { left: 0, top: 0, right: 10, bottom: 10 });
        let mut overlay_scrolling = FakeTextBox::new([20, 60], [170, 18], true, true, b"Scrolling");
        overlay_scrolling.set_scrollbar(0x1234);
        let dialog_node = FakeNode::new(dialog_elem);

        // Transparent truncated overlay above the hovered button is found; clipped/scrolling/clean overlays are skipped.
        let scene = FakeScene::new(vec![
            button_node.ptr(),
            overlay_clean.renderer_ptr(),
            overlay_truncated.renderer_ptr(),
            overlay_clipped.renderer_ptr(),
            overlay_scrolling.renderer_ptr(),
        ]);
        let hit = find_at(&m, GuiScene::from_addr(scene.ptr()), ClientCursor { x: 50, y: 70 }, GuiElement::from_addr(button_elem));
        assert_eq!(hit, GuiTextBox::from_addr(overlay_truncated.tb_ptr()));
        let merged = resolve_tooltip(&m, hit.unwrap(), &mut || Some(b"Mercenary".to_vec())).unwrap();
        assert_eq!(merged, b"\xa7Y4 / 3 / 2 / 1\xa7!\nMercenary".to_vec());

        // A failed read of the native main tooltip aborts merging cleanly.
        assert_eq!(resolve_tooltip(&m, hit.unwrap(), &mut || None), None);

        // Moving onto the non-truncated area of the same button yields None.
        assert_eq!(find_at(&m, GuiScene::from_addr(scene.ptr()), ClientCursor { x: 50, y: 45 }, GuiElement::from_addr(button_elem)), None);

        // An occluding dialog drawn above the overlay blocks peeking through to the lower layer.
        let occluded_scene = FakeScene::new(vec![button_node.ptr(), overlay_truncated.renderer_ptr(), dialog_node.ptr()]);
        assert_eq!(find_at(&m, GuiScene::from_addr(occluded_scene.ptr()), ClientCursor { x: 50, y: 70 }, GuiElement::from_addr(dialog_elem)), None);

        // A directly hovered non-transparent truncated text box is also found and merges with its own tooltip.
        let clickable = FakeTextBox::new([10, 10], [80, 18], false, true, b"Direct");
        let direct_scene = FakeScene::new(vec![clickable.renderer_ptr()]);
        let direct_hit = find_at(&m, GuiScene::from_addr(direct_scene.ptr()), ClientCursor { x: 20, y: 20 }, GuiElement::from_addr(clickable.tb_ptr()));
        assert_eq!(direct_hit, GuiTextBox::from_addr(clickable.tb_ptr()));
        let direct_merged = resolve_tooltip(&m, direct_hit.unwrap(), &mut || Some(b"Own details".to_vec())).unwrap();
        assert_eq!(direct_merged, b"\xa7YDirect\xa7!\nOwn details".to_vec());
    }

    #[test]
    fn find_at_handles_zero_hit_element_null_nodes_and_malformed_draw_lists() {
        let m = Memory { base: 0 };
        let overlay = FakeTextBox::new([20, 60], [170, 18], true, true, b"Truncated");
        let direct = FakeTextBox::new([10, 10], [80, 18], false, true, b"Direct");

        // With `hit_element == None`, null entries are skipped and the topmost
        // transparent truncated text box is still found without reading OWNER
        // on non-text nodes.
        let non_text = FakeNode::new(0xbeef);
        let scene = FakeScene::new(vec![0, overlay.renderer_ptr(), non_text.ptr(), 0]);
        assert_eq!(find_at(&m, GuiScene::from_addr(scene.ptr()), ClientCursor { x: 50, y: 70 }, None), GuiTextBox::from_addr(overlay.tb_ptr()));

        let make_bad_scene = |begin: usize, end: usize| {
            let mut buf = Box::new([0u8; 0x500]);
            buf[GuiScene::DRAW_LIST..GuiScene::DRAW_LIST + 8].copy_from_slice(&begin.to_le_bytes());
            buf[GuiScene::DRAW_LIST + 8..GuiScene::DRAW_LIST + 16].copy_from_slice(&end.to_le_bytes());
            for off in [GuiScene::CURSOR_SCALE_X, GuiScene::CURSOR_SCALE_Y, GuiScene::CLIP_SCALE_X, GuiScene::CLIP_SCALE_Y] {
                buf[off..off + 4].copy_from_slice(&1.0f32.to_bits().to_le_bytes());
            }
            buf
        };

        let elem = size_of::<usize>();
        let anchor = overlay.renderer_ptr();
        let bad_ranges = [
            (0usize, 0usize),                               // null begin
            (anchor, anchor),                               // empty
            (anchor + elem, anchor),                        // reversed
            (anchor, anchor + 3),                           // misaligned
            (anchor, anchor + (MAX_DRAW_NODES + 1) * elem), // oversized
        ];
        for (begin, end) in bad_ranges {
            let bad = make_bad_scene(begin, end);
            let scene_handle = GuiScene::from_addr(bad.as_ptr() as usize);
            assert_eq!(find_at(&m, scene_handle, ClientCursor { x: 50, y: 70 }, None), None);
            // Fallback to a directly hovered truncated text box still works.
            assert_eq!(
                find_at(&m, scene_handle, ClientCursor { x: 20, y: 20 }, GuiElement::from_addr(direct.tb_ptr())),
                GuiTextBox::from_addr(direct.tb_ptr())
            );
        }
    }

    #[test]
    fn compact_leader_skill_removes_only_padding_around_delimiters() {
        let vanilla =
            game_text::from_str(" ( 4£military_view_icon_fire£ / 3£military_view_icon_shock£ / 2£military_view_icon_maneuver£ / 1£military_view_icon_siege£)");
        let compact = compact_leader_skill(&vanilla).unwrap();
        assert_eq!(
            compact,
            game_text::from_str("(4£military_view_icon_fire£/3£military_view_icon_shock£/2£military_view_icon_maneuver£/1£military_view_icon_siege£)")
        );

        // Already compact returns None so no redundant re-layout runs.
        assert_eq!(compact_leader_skill(&compact), None);

        // Trailing spaces before `)` and multiple spaces around `/` are also removed,
        // while word-separating spaces outside delimiters stay intact.
        let with_label = game_text::from_str("将领 (  4  /  3 )");
        assert_eq!(compact_leader_skill(&with_label).unwrap(), game_text::from_str("将领 (4/3)"));

        // Empty, whitespace-only, or oversized strings are skipped.
        assert_eq!(compact_leader_skill(b""), None);
        assert_eq!(compact_leader_skill(b"   "), None);
        assert_eq!(compact_leader_skill(&vec![b' '; MAX_TOOLTIP_TEXT_BYTES + 1]), None);
    }
}
