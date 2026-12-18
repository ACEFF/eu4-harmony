//! Defer redundant `CListBox::UpdateLayout` (`0x1531850`) calls inside
//! `COutliner::Update` (`0x128cd30`) and its 15 category update helpers
//! (`docs/game/interface/frame-lifecycle.md`).
//!
//! `COutliner::Update` calls its 15 category update helpers in a short-
//! circuiting `||` chain (`0x128d5d9..0x128d7b7`) and then runs its inline
//! category loop (`0..0x1a`). Whenever a category (such as building
//! constructions in `0x1295780` or the inline loop in `0x128cd30`) adds or
//! removes entries, it re-sorts the category's linked list, removes every
//! existing row from the outliner `CListBox` (`[outliner + 0x4b0]`) via
//! `vslot(+0x40)` (`0x1532830`) with `update = 1`, immediately re-inserts all
//! rows via `0x1298b80` with `update = 0`, and marks the update dirty. At the
//! end of `0x128cd30`, any dirty update resizes the list box (`0x6ed370`),
//! restores the scrollbar position captured before the category updates
//! (`0x12900cf`), and flushes `vslot(+0xd8)` (`0x1531850`) at `0x12900d2`..`0x12900dc`.
//!
//! Passing `update = 1` inside the per-row removal loop triggers `K` full
//! `CListBox::UpdateLayout` passes (`O(K^2)` row layouts, visibility toggles,
//! and scene reattachments) whose results are immediately overwritten by the
//! re-insertion and final layout flush at `0x12900dc`. Rewriting `mov r8b, 1`
//! (`41 b0 01`) to `mov r8b, 0` (`41 b0 00`) at all 16 removal loops turns
//! category re-sorting from `O(K^2)` into `O(K)` with identical final layout
//! and scrollbar state.
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::speed_up::SpeedUp;

const REMOVE_ITEM_UPDATE_GATE: usize = 0x15328f0;
const OUTLINER_FINAL_DIRTY_CHECK: usize = 0x129009f;
const OUTLINER_FINAL_LAYOUT_FLUSH: usize = 0x12900d2;

/// Every `mov r8b, 1` (`41 b0 01`) passing `update = 1` to
/// `CListBox::RemoveItem` (`vslot +0x40`) inside a category re-sort loop
/// immediately followed by `0x1298b80` re-insertion and `0x12900dc` layout.
const REMOVE_LOOP_UPDATES: &[(usize, &str)] = &[
    (0x128feb4, "outliner main-loop category remove update flag"),
    (0x12914b4, "outliner category 0x01 remove update flag"),
    (0x1291c74, "outliner category 0x02 remove update flag"),
    (0x1292464, "outliner category 0x03 remove update flag"),
    (0x1292b44, "outliner category 0x04 remove update flag"),
    (0x1293224, "outliner category 0x0e remove update flag"),
    (0x1293c84, "outliner category 0x05 remove update flag"),
    (0x12946e4, "outliner category 0x06 remove update flag"),
    (0x1294ea4, "outliner category 0x11 remove update flag"),
    (0x1295674, "outliner category 0x07 remove update flag"),
    (0x1296004, "outliner building-construction category remove update flag"),
    (0x12966e4, "outliner category 0x09 remove update flag"),
    (0x1296ec4, "outliner category 0x0a remove update flag"),
    (0x12976a4, "outliner category 0x0b remove update flag"),
    (0x1297e84, "outliner category 0x18 remove update flag"),
    (0x1298824, "outliner category 0x19 remove update flag"),
];

pub const SPEED_UP: SpeedUp = SpeedUp::new("outliner-layout", "frames", points, false);

fn points() -> Vec<Point> {
    let mut out = Vec::with_capacity(REMOVE_LOOP_UPDATES.len() + 3);
    out.push(Point::keep(REMOVE_ITEM_UPDATE_GATE, "40 84 f6 74 0c 48 8b 03 48 8b cb ff 90 d8 00 00 00", "CListBox::RemoveItem layout update gate"));
    out.push(Point::keep(OUTLINER_FINAL_DIRTY_CHECK, "84 db 74 40 49 8b 8f b0 04 00 00", "outliner dirty check before final layout"));
    out.push(Point::keep(OUTLINER_FINAL_LAYOUT_FLUSH, "49 8b 8f b0 04 00 00 48 8b 01 ff 90 d8 00 00 00", "outliner single final CListBox::UpdateLayout flush"));
    for &(rva, name) in REMOVE_LOOP_UPDATES {
        out.push(Point::write(rva, "41 b0 01", name, "41 b0 00"));
    }
    out
}
