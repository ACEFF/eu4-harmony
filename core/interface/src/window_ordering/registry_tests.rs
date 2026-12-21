use super::*;
use crate::bound_element::Look;
use eu4_harmony_core_native::objects::{
    gui::{classes, globals},
    GuiElement, GuiTextBox, GuiWindow, MouseInput,
};
use eu4_harmony_core_native::test_image::{Image, Object};

struct Tree {
    image: Image,
    scene: Object,
    _manager: Object,
    _gate: Object,
    roots: Vec<Object>,
    nodes: Vec<Object>,
}

impl Tree {
    fn new(count: usize) -> Self {
        let image = Image::new();
        let m = image.memory();
        let gate = Object::new(0x278).u64(0x270, m.at(0x8f440usize) as u64);
        let roots: Vec<_> = (0..count).map(|_| Object::new(0xa38).u64(0x30, m.at(classes::WINDOW_GUI) as u64).u8(0xf5, 1)).collect();
        let nodes: Vec<_> = roots.iter().map(|root| Object::new(0x180).u64(0, gate.at() as u64).u64(0x118, (root.at() + 0x30) as u64)).collect();
        for (root, node) in roots.iter().zip(&nodes) {
            root.set(0xa30, &(node.at() as u64).to_le_bytes());
        }
        let scene = Object::new(0x500).u64(0x110, gate.at() as u64).vector(0x58, &nodes.iter().map(|node| node.at() as u64).collect::<Vec<_>>());
        let manager = Object::new(0xc8).u64(0xc0, scene.at() as u64);
        image.u64(globals::MANAGER, manager.at() as u64);
        let tree = Self { image, scene, _manager: manager, _gate: gate, roots, nodes };
        tree.link(tree.parent(), &(0..count).map(|n| tree.nodes[n].at()).collect::<Vec<_>>());
        tree
    }

    fn parent(&self) -> usize {
        self.scene.at() + native::ROOT
    }

    fn memory(&self) -> &'static Memory {
        self.image.memory()
    }

    fn link(&self, parent: usize, nodes: &[usize]) {
        Self::link_mem(self.memory(), parent, nodes);
    }

    fn link_mem(m: &Memory, parent: usize, nodes: &[usize]) {
        m.write(parent + 0x100, &nodes.first().copied().unwrap_or(0).to_le_bytes()).unwrap();
        m.write(parent + 0x108, &nodes.last().copied().unwrap_or(0).to_le_bytes()).unwrap();
        for (i, &node) in nodes.iter().enumerate() {
            m.write(node + 0x110, &parent.to_le_bytes()).unwrap();
            m.write(node + 0xf0, &i.checked_sub(1).map_or(0, |i| nodes[i]).to_le_bytes()).unwrap();
            m.write(node + 0xf8, &nodes.get(i + 1).copied().unwrap_or(0).to_le_bytes()).unwrap();
        }
    }

    fn window(&self, index: usize) -> GuiWindow {
        GuiWindow::from_addr(self.roots[index].at()).unwrap()
    }

    fn gui(&self, index: usize) -> GuiElement {
        GuiElement::from_addr(self.roots[index].at() + GuiWindow::GUI).unwrap()
    }

    fn owned(&self, index: usize, appearance: u64) -> Owned {
        Owned { identity: Identity::Window(0, "test".into()), root: self.window(index), appearance }
    }

    fn scope_order(&self) -> Vec<usize> {
        placement::snapshot(self.memory(), self.parent()).unwrap()
    }
}

struct RecordingScene {
    owns_presentation: bool,
    snapshot_calls: usize,
    apply_calls: usize,
    refresh_calls: usize,
    tamper_snapshot_once: bool,
    fail_apply: Option<String>,
    fail_refresh: Option<String>,
}

impl Default for RecordingScene {
    fn default() -> Self {
        Self { owns_presentation: true, snapshot_calls: 0, apply_calls: 0, refresh_calls: 0, tamper_snapshot_once: false, fail_apply: None, fail_refresh: None }
    }
}

impl SceneOps for RecordingScene {
    fn owns_presentation(&self) -> bool {
        self.owns_presentation
    }

    fn snapshot(&self, m: &Memory, parent: usize) -> Result<Vec<usize>> {
        let mut nodes = placement::snapshot(m, parent)?;
        if self.tamper_snapshot_once && nodes.len() >= 2 {
            nodes.swap(0, 1);
        }
        Ok(nodes)
    }

    fn apply(&mut self, m: &Memory, parent: usize, after: &[usize], movable: &BTreeSet<usize>) -> Result<()> {
        self.snapshot_calls += 1;
        self.apply_calls += 1;
        if let Some(error) = self.fail_apply.take() {
            return Err(error);
        }
        let current = placement::snapshot(m, parent)?;
        let fixed_before: Vec<_> = current.iter().copied().filter(|n| !movable.contains(n)).collect();
        let fixed_after: Vec<_> = after.iter().copied().filter(|n| !movable.contains(n)).collect();
        assert_eq!(fixed_before, fixed_after, "fixed siblings must keep their relative order");
        Tree::link_mem(m, parent, after);
        Ok(())
    }

    fn refresh(&mut self, _m: &Memory, _manager: GuiManager, _scene: GuiScene) -> Result<()> {
        self.refresh_calls += 1;
        if let Some(error) = self.fail_refresh.take() {
            return Err(error);
        }
        Ok(())
    }
}

fn mouse_event(kind: u32, button: u32) -> Object {
    let event = Object::new(0x60).u32(MouseInput::DEVICE, MouseInput::MOUSE).u32(MouseInput::KIND, kind).u32(MouseInput::BUTTON, button);
    event.set(native::HANDLED, &0u16.to_le_bytes());
    event
}

fn click_window(orderer: &Orderer, scene: &mut RecordingScene, m: &Memory, gui: GuiElement, handled: bool) {
    let event = mouse_event(MouseInput::PRESSED, 1);
    let input = MouseInput::from_addr(event.at());
    orderer.mouse_before(m, event.at(), scene).unwrap();
    orderer.handler_before(m, Some(gui), input).unwrap();
    if handled {
        event.set(native::HANDLED, &1u16.to_le_bytes());
    }
    orderer.handler_after(m, input, false);
    orderer.event_after(m, false, scene).unwrap();
}

#[test]
fn request_order_and_accepted_original_click_share_the_real_registry() {
    let tree = Tree::new(3);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.bind_owned(tree.memory(), &[tree.owned(1, 1)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[2].at(), tree.nodes[1].at()]);
    assert_eq!(scene.refresh_calls, 1);

    click_window(&orderer, &mut scene, tree.memory(), tree.gui(2), true);
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[1].at(), tree.nodes[2].at()]);
    assert_eq!(scene.refresh_calls, 2);

    // Clicking the already-frontmost window marks clean without walking the scene.
    click_window(&orderer, &mut scene, tree.memory(), tree.gui(2), true);
    assert_eq!(scene.apply_calls, 2);
    assert_eq!(scene.refresh_calls, 2);
    assert!(!orderer.with_registry(|r| r.needs_flush()));

    orderer.visibility_after(tree.memory(), tree.window(2)).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()), "a repeated native show is inert");
    orderer.bind_owned(tree.memory(), &[tree.owned(1, 1)]).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()), "an unchanged open request is inert");
    orderer.bind_owned(tree.memory(), &[tree.owned(1, 2)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[2].at(), tree.nodes[1].at()]);
    assert_eq!(scene.refresh_calls, 3);
}

#[test]
fn reconstruction_retains_order_and_retirement_prevents_reading_the_old_root() {
    let tree = Tree::new(4);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.bind_owned(tree.memory(), &[tree.owned(1, 1)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    click_window(&orderer, &mut scene, tree.memory(), tree.gui(2), true);
    // Node 3 will become the replacement; remove its temporary native identity.
    orderer.retire(tree.window(3));
    orderer.retire(tree.window(1));
    tree.roots[1].set(0x30, &0usize.to_le_bytes());
    tree.link(tree.parent(), &[tree.nodes[0].at(), tree.nodes[2].at(), tree.nodes[3].at()]);
    orderer.visibility_after(tree.memory(), tree.window(2)).unwrap();
    orderer.bind_owned(tree.memory(), &[tree.owned(3, 1)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[3].at(), tree.nodes[2].at()]);
}

#[test]
fn attached_group_stays_after_the_host_background_and_before_the_picker() {
    let tree = Tree::new(4);
    // Host 0 owns a raw background, picker 1, then two attached visual nodes.
    let background = Object::new(0x180);
    let parent = tree.nodes[0].at();
    tree.link(tree.parent(), &[parent]);
    tree.link(parent, &[background.at(), tree.nodes[1].at(), tree.nodes[2].at(), tree.nodes[3].at()]);
    let orderer = Orderer::default();
    orderer.with_registry(|r| r.attached(tree.memory(), tree.window(0), Some(background.at()), &[tree.nodes[2].at(), tree.nodes[3].at()])).unwrap();
    let changes = orderer.with_registry(|r| r.changes(tree.memory())).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].after, [background.at(), tree.nodes[2].at(), tree.nodes[3].at(), tree.nodes[1].at()]);
    assert_eq!(changes[0].movable, [tree.nodes[2].at(), tree.nodes[3].at()].into_iter().collect());
    orderer.retire(tree.window(0));
    // Retiring the host stops observing its attached scope altogether.
    assert!(orderer.with_registry(|r| r.changes(tree.memory())).unwrap().is_empty());
    assert!(orderer.with_registry(|r| r.target(tree.memory(), tree.gui(1))).unwrap().is_none());
}

#[test]
fn rebuilding_a_host_keeps_its_relation_to_an_independent_window() {
    let tree = Tree::new(3);
    tree.link(tree.parent(), &[tree.nodes[0].at(), tree.nodes[1].at()]);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.with_registry(|r| r.host(tree.memory(), 0, tree.window(0))).unwrap();
    orderer.bind_owned(tree.memory(), &[tree.owned(1, 1)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    orderer.retire(tree.window(0));
    tree.roots[0].set(0x30, &0usize.to_le_bytes());
    tree.link(tree.parent(), &[tree.nodes[1].at(), tree.nodes[2].at()]);
    orderer.with_registry(|r| r.host(tree.memory(), 0, tree.window(2))).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(tree.scope_order(), [tree.nodes[2].at(), tree.nodes[1].at()]);
    let hold = orderer.begin_owned(&BTreeSet::new());
    drop(hold);
    let applies_before = scene.apply_calls;
    click_window(&orderer, &mut scene, tree.memory(), tree.gui(2), true);
    assert_eq!(scene.apply_calls, applies_before, "without related framework windows, vanilla ordering is no longer observed");
}

#[test]
fn shared_visibility_methods_ignore_a_derived_window_outside_the_related_scope() {
    let tree = Tree::new(2);
    tree.link(tree.parent(), &[tree.nodes[0].at()]);
    tree.link(tree.nodes[0].at(), &[tree.nodes[1].at()]);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.with_registry(|r| r.attached(tree.memory(), tree.window(0), None, &[tree.nodes[1].at()])).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    // The observed derived class shares root show/hide with ordinary windows.
    // Classification must not read the ordinary node field at root+0xa30.
    let derived = Object::new(0x38).u64(0, (tree.memory().base + 0x1d57768) as u64).u64(0x30, (tree.memory().base + 0x1d57510) as u64);
    let derived_window = GuiWindow::from_addr(derived.at()).unwrap();
    orderer.before_visibility(tree.memory(), derived_window).unwrap();
    orderer.visibility_after(tree.memory(), derived_window).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()));
    let applies = scene.apply_calls;
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(scene.apply_calls, applies);
}

#[test]
fn shared_visibility_methods_still_adopt_a_hidden_ordinary_window() {
    let tree = Tree::new(2);
    tree.link(tree.parent(), &[tree.nodes[0].at()]);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.bind_owned(tree.memory(), &[tree.owned(0, 1)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    tree.roots[1].set(0xf5, &[0]);
    tree.link(tree.parent(), &[tree.nodes[0].at(), tree.nodes[1].at()]);
    orderer.before_visibility(tree.memory(), tree.window(1)).unwrap();
    // Adopting the hidden window makes it an activation target before its show completes.
    assert!(orderer.with_registry(|r| r.target(tree.memory(), tree.gui(1))).unwrap().is_some());
    tree.roots[1].set(0xf5, &[1]);
    orderer.visibility_after(tree.memory(), tree.window(1)).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[1].at()]);
}

#[test]
fn shared_visibility_methods_reject_broken_ordinary_window_ownership() {
    let tree = Tree::new(2);
    let orderer = Orderer::default();
    orderer.bind_owned(tree.memory(), &[tree.owned(0, 1)]).unwrap();
    tree.nodes[1].set(0x118, &0usize.to_le_bytes());
    let error = orderer.before_visibility(tree.memory(), tree.window(1)).unwrap_err();
    assert!(error.contains("window container ownership changed"));
}

#[test]
fn ancestor_gate_visibility_changes_without_changing_the_child_open_byte() {
    let tree = Tree::new(2);
    let gate = Object::new(0x278).u64(0x270, tree.memory().at(0x11483a0usize) as u64);
    tree.nodes[0].set(0, &(gate.at() as u64).to_le_bytes());
    tree.nodes[0].set(0x178, &[1]);
    tree.link(tree.parent(), &[tree.nodes[0].at()]);
    tree.link(tree.nodes[0].at(), &[tree.nodes[1].at()]);
    let child_root = tree.window(1);
    assert!(native::visible(tree.memory(), child_root, tree.parent()).unwrap());
    tree.nodes[0].set(0x178, &[0]);
    assert!(!native::visible(tree.memory(), child_root, tree.parent()).unwrap());
    assert_eq!(tree.memory().u8(tree.roots[1].at() + 0xf5).unwrap(), 1);
    tree.nodes[0].set(0x178, &[1]);
    assert!(native::visible(tree.memory(), child_root, tree.parent()).unwrap());
}

#[test]
fn coordinator_defers_placement_across_holds_nested_walks_and_faults() {
    let tree = Tree::new(3);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    let hold = orderer.begin_owned(&[tree.owned(1, 1).identity].into_iter().collect());
    orderer.bind_owned(tree.memory(), &[tree.owned(1, 1)]).unwrap();
    // Suppressed while Reconciliation guard is held and while presentation is unowned.
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(scene.apply_calls, 0);
    drop(hold);

    scene.owns_presentation = false;
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(scene.apply_calls, 0);

    scene.owns_presentation = true;
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(scene.apply_calls, 1);
    assert_eq!(scene.refresh_calls, 1);

    // A mouse press nested inside a passive walk defers flush until the outer walk returns.
    let key_event = mouse_event(MouseInput::PRESSED, 1);
    let click_ev = mouse_event(MouseInput::PRESSED, 1);
    let click_input = MouseInput::from_addr(click_ev.at());
    orderer.passive_before(tree.memory(), key_event.at(), &mut scene).unwrap();
    orderer.mouse_before(tree.memory(), click_ev.at(), &mut scene).unwrap();
    orderer.handler_before(tree.memory(), Some(tree.gui(2)), click_input).unwrap();
    click_ev.set(native::HANDLED, &1u16.to_le_bytes());
    orderer.handler_after(tree.memory(), click_input, false);
    orderer.event_after(tree.memory(), false, &mut scene).unwrap();
    assert_eq!(scene.apply_calls, 1, "inner walk must not flush inside outer passive walk");
    orderer.event_after(tree.memory(), false, &mut scene).unwrap();
    assert_eq!(scene.apply_calls, 2);
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[1].at(), tree.nodes[2].at()]);

    // A faulted outer walk discards pending activations without reordering.
    let faulted_ev = mouse_event(MouseInput::PRESSED, 1);
    let faulted_input = MouseInput::from_addr(faulted_ev.at());
    orderer.mouse_before(tree.memory(), faulted_ev.at(), &mut scene).unwrap();
    orderer.handler_before(tree.memory(), Some(tree.gui(0)), faulted_input).unwrap();
    faulted_ev.set(native::HANDLED, &1u16.to_le_bytes());
    orderer.handler_after(tree.memory(), faulted_input, false);
    orderer.event_after(tree.memory(), true, &mut scene).unwrap();
    assert_eq!(scene.apply_calls, 2);
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[1].at(), tree.nodes[2].at()]);
}

#[test]
fn failed_snapshot_apply_or_refresh_keeps_dirty_for_retry() {
    let tree = Tree::new(2);
    let orderer = Orderer::default();
    orderer.bind_owned(tree.memory(), &[tree.owned(0, 1)]).unwrap();

    let mut stale = RecordingScene { tamper_snapshot_once: true, ..Default::default() };
    assert!(orderer.flush(tree.memory(), &mut stale).unwrap_err().contains("native order changed before placement"));
    assert!(orderer.with_registry(|r| r.needs_flush()));

    let mut fail_apply = RecordingScene { fail_apply: Some("apply failed".into()), ..Default::default() };
    assert_eq!(orderer.flush(tree.memory(), &mut fail_apply).unwrap_err(), "apply failed");
    assert!(orderer.with_registry(|r| r.needs_flush()));

    let mut fail_refresh = RecordingScene { fail_refresh: Some("refresh failed".into()), ..Default::default() };
    assert_eq!(orderer.flush(tree.memory(), &mut fail_refresh).unwrap_err(), "refresh failed");
    assert!(orderer.with_registry(|r| r.needs_flush()));

    let mut ok = RecordingScene::default();
    orderer.flush(tree.memory(), &mut ok).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()));
    assert_eq!(tree.scope_order(), [tree.nodes[1].at(), tree.nodes[0].at()]);
}

#[test]
fn host_nodes_validates_controls_scrollbars_icons_and_background() {
    let image = Image::new();
    let m = image.memory();
    image.u64(native::SCROLLBAR_CLASS + native::PARENT_SLOT, m.at(native::SCROLLBAR_PARENT) as u64);
    image.u64(native::BASE_ICON_CLASS + native::PARENT_SLOT, m.at(native::ICON_PARENT) as u64);
    image.u64(native::GAME_ICON_CLASS + native::PARENT_SLOT, m.at(native::ICON_PARENT) as u64);

    let host_root = Object::new(0xa38);
    let bg = Object::new(0x180).u64(0, m.at(classes::BACKGROUND) as u64).u64(native::ATTACHED_NODE, 0x9001);
    host_root.set(GuiWindow::BACKGROUND, &(bg.at() as u64).to_le_bytes());

    let frame = Object::new(0xa38).u64(GuiWindow::GUI, m.at(classes::WINDOW_GUI) as u64);
    let frame_node = Object::new(0x180).u64(0x118, (frame.at() + GuiWindow::GUI) as u64);
    frame.set(0xa30, &(frame_node.at() as u64).to_le_bytes());

    let btn = Object::new(0x2a0).u64(0, m.at(classes::BUTTON) as u64).u64(native::BUTTON_NODE, 0x1001).u64(native::BUTTON_EXTRA, 0x1002);

    let scrollbar =
        Object::new(0x540).u64(0, m.at(native::SCROLLBAR_CLASS) as u64).u64(native::SCROLLBAR_CONTAINER, m.at(native::SCROLLBAR_CONTAINER_CLASS) as u64);
    let text_with_bar =
        Object::new(0x1b0).u64(0, m.at(classes::TEXT_BOX) as u64).u64(GuiTextBox::RENDERER, 0x2001).u64(GuiTextBox::SCROLLBAR, scrollbar.at() as u64);
    let text_plain = Object::new(0x1b0).u64(0, m.at(classes::TEXT_BOX) as u64).u64(GuiTextBox::RENDERER, 0x2002);

    let base_icon = Object::new(0x180).u64(0, m.at(native::BASE_ICON_CLASS) as u64).u64(native::ATTACHED_NODE, 0x3001);
    let game_icon = Object::new(0x180).u64(0, m.at(native::GAME_ICON_CLASS) as u64).u64(native::ATTACHED_NODE, 0x3002);

    let host_window = GuiWindow::from_addr(host_root.at()).unwrap();
    let frame_window = GuiWindow::from_addr(frame.at()).unwrap();
    let (floor, nodes) = native::host_nodes(
        m,
        host_window,
        Some(frame_window),
        &[
            (btn.at(), Look::Button),
            (text_with_bar.at(), Look::Text),
            (text_plain.at(), Look::Text),
            (base_icon.at(), Look::Icon),
            (game_icon.at(), Look::Icon),
        ],
    )
    .unwrap();
    assert_eq!(floor, Some(0x9001));
    assert_eq!(nodes, [frame_node.at(), 0x1001, 0x1002, 0x2001, scrollbar.at() + native::SCROLLBAR_CONTAINER, 0x2002, 0x3001, 0x3002]);

    let bad_scrollbar = Object::new(0x540).u64(0, m.at(native::SCROLLBAR_CLASS) as u64);
    let bad_text =
        Object::new(0x1b0).u64(0, m.at(classes::TEXT_BOX) as u64).u64(GuiTextBox::RENDERER, 0x2003).u64(GuiTextBox::SCROLLBAR, bad_scrollbar.at() as u64);
    assert!(native::host_nodes(m, host_window, None, &[(bad_text.at(), Look::Text)]).unwrap_err().contains("scrollbar container"));

    let wrong_class = Object::new(0x40).u64(0, m.at(classes::BUTTON) as u64);
    let err = native::host_nodes(m, host_window, None, &[(wrong_class.at(), Look::Icon)]).unwrap_err();
    assert!(err.contains("unrecognized attached visual node group"));
}

#[test]
fn map_icon_show_prepend_and_click_never_demote_owned_windows() {
    let tree = Tree::new(4);
    // 0: existing visible map icon, 1: newly entering map icon (hidden), 2: vanilla HUD/panel, 3: Harmony panel.
    tree.roots[1].set(0xf5, &[0]);
    tree.link(tree.parent(), &[tree.nodes[0].at(), tree.nodes[2].at(), tree.nodes[1].at(), tree.nodes[3].at()]);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();

    // Pre-existing map icon is recorded when map markers prepends it before any Harmony window opens.
    orderer.map_markers_before();
    orderer.prepend_backdrop(tree.memory(), tree.window(0)).unwrap();
    orderer.map_markers_after();

    orderer.bind_owned(tree.memory(), &[tree.owned(3, 1)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    let applies = scene.apply_calls;
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[2].at(), tree.nodes[1].at(), tree.nodes[3].at()]);

    // Camera pans: map markers shows icon 1 and prepends both visible icons to the front of scene+0x110.
    orderer.map_markers_before();
    orderer.before_visibility(tree.memory(), tree.window(1)).unwrap();
    tree.roots[1].set(0xf5, &[1]);
    orderer.visibility_after(tree.memory(), tree.window(1)).unwrap();
    orderer.prepend_backdrop(tree.memory(), tree.window(0)).unwrap();
    orderer.prepend_backdrop(tree.memory(), tree.window(1)).unwrap();
    tree.link(tree.parent(), &[tree.nodes[1].at(), tree.nodes[0].at(), tree.nodes[2].at(), tree.nodes[3].at()]);
    orderer.map_markers_after();

    assert!(!orderer.with_registry(|r| r.needs_flush()), "map icon visibility changes must not dirty window ordering");
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(scene.apply_calls, applies);
    assert_eq!(tree.scope_order(), [tree.nodes[1].at(), tree.nodes[0].at(), tree.nodes[2].at(), tree.nodes[3].at()]);

    // Clicking a map icon does not activate it or move the Harmony panel beneath it.
    click_window(&orderer, &mut scene, tree.memory(), tree.gui(1), true);
    assert_eq!(scene.apply_calls, applies);
    assert_eq!(tree.scope_order(), [tree.nodes[1].at(), tree.nodes[0].at(), tree.nodes[2].at(), tree.nodes[3].at()]);

    // Clicking a genuine vanilla window (2) demotes the Harmony panel behind 2, but still above both map icons.
    click_window(&orderer, &mut scene, tree.memory(), tree.gui(2), true);
    assert_eq!(tree.scope_order(), [tree.nodes[1].at(), tree.nodes[0].at(), tree.nodes[3].at(), tree.nodes[2].at()]);
}

#[test]
fn hidden_map_icon_and_late_backdrop_classification_keep_ordering_consistent() {
    let tree = Tree::new(4);
    // 0: visible map icon at prefix, 1: vanilla panel, 2: hidden pooled map icon trailing behind, 3: Harmony panel.
    tree.roots[2].set(0xf5, &[0]);
    tree.link(tree.parent(), &[tree.nodes[0].at(), tree.nodes[1].at(), tree.nodes[2].at(), tree.nodes[3].at()]);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();

    orderer.bind_owned(tree.memory(), &[tree.owned(3, 1)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();

    // Even if icon 0 had already been adopted as Original, map markers demotes it to backdrop
    // and clears any pending activation without disturbing the Harmony panel.
    orderer.map_markers_before();
    orderer.prepend_backdrop(tree.memory(), tree.window(0)).unwrap();
    orderer.before_visibility(tree.memory(), tree.window(2)).unwrap();
    orderer.visibility_after(tree.memory(), tree.window(2)).unwrap();
    orderer.map_markers_after();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[1].at(), tree.nodes[2].at(), tree.nodes[3].at()]);

    // A trailing hidden map icon does not block clicking vanilla panel 1 from lowering the Harmony panel behind 1.
    click_window(&orderer, &mut scene, tree.memory(), tree.gui(1), true);
    assert_eq!(tree.scope_order(), [tree.nodes[0].at(), tree.nodes[3].at(), tree.nodes[1].at(), tree.nodes[2].at()]);

    // Retiring a backdrop root clears its classification so a reused address can act as an ordinary window.
    orderer.retire(tree.window(0));
    assert!(orderer.with_registry(|r| r.target(tree.memory(), tree.gui(0))).unwrap().is_none());
    orderer.before_visibility(tree.memory(), tree.window(0)).unwrap();
    assert!(orderer.with_registry(|r| r.target(tree.memory(), tree.gui(0))).unwrap().is_some());
}

#[test]
fn failed_attached_registration_does_not_poison_registry_for_next_flush() {
    let tree = Tree::new(3);
    let mut registry = Registry::default();
    let m = tree.memory();

    // Register node 0 as an owned top-level entry.
    registry.owned(m, &[tree.owned(0, 1)]).unwrap();
    // Attempt to register a duplicate entry reusing node 0 directly through `add`.
    let err = registry.add(tree.parent(), course::Role::Owned, None, vec![tree.nodes[1].at(), tree.nodes[0].at()], true);
    assert!(err.is_err());

    // Failed `add` did not leave node 1 tracked, and subsequent `changes` does not panic.
    assert!(!registry.tracks_node(tree.nodes[1].at()));
    let _changes = registry.changes(m).unwrap();
    assert!(registry.tracks_node(tree.nodes[0].at()));
}

#[test]
fn unrelated_nested_window_visibility_skips_scanning_top_level_entries() {
    let tree = Tree::new(3);
    // 0: Harmony top-level window, 1: vanilla top-level window, 2: nested row inside 1 (e.g. outliner row).
    tree.link(tree.parent(), &[tree.nodes[0].at(), tree.nodes[1].at()]);
    tree.link(tree.nodes[1].at(), &[tree.nodes[2].at()]);
    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.bind_owned(tree.memory(), &[tree.owned(0, 1)]).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();

    // Corrupting unrelated top-level entry 1's node pointer proves visibility_after on
    // nested row 2 does not iterate or inspect top-level entries at all.
    tree.roots[1].set(0xa30, &0usize.to_le_bytes());
    orderer.before_visibility(tree.memory(), tree.window(2)).unwrap();
    tree.roots[2].set(0xf5, &[0]);
    orderer.visibility_after(tree.memory(), tree.window(2)).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()));
}

#[test]
fn ancestor_visibility_change_still_reevaluates_nested_scope_entries() {
    let tree = Tree::new(3);
    // 0: host window with traversal gate, 1: nested picker inside host, 2: attached button inside host.
    let gate = Object::new(0x278).u64(0x270, tree.memory().at(0x11483a0usize) as u64);
    tree.nodes[0].set(0, &(gate.at() as u64).to_le_bytes());
    tree.nodes[0].set(0x178, &[1]);
    tree.link(tree.parent(), &[tree.nodes[0].at()]);
    tree.link(tree.nodes[0].at(), &[tree.nodes[1].at(), tree.nodes[2].at()]);

    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.with_registry(|r| r.attached(tree.memory(), tree.window(0), None, &[tree.nodes[2].at()])).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()));

    // Root-hiding the host clears CHILDREN_SHOWN without changing picker 1's local open byte;
    // visibility_after on host 0 must still detect picker 1's effective visibility transition.
    tree.nodes[0].set(0x178, &[0]);
    orderer.visibility_after(tree.memory(), tree.window(0)).unwrap();
    assert!(orderer.with_registry(|r| r.needs_flush()));
    orderer.flush(tree.memory(), &mut scene).unwrap();

    // Showing host 0 again makes picker 1 effectively visible again.
    tree.nodes[0].set(0x178, &[1]);
    orderer.visibility_after(tree.memory(), tree.window(0)).unwrap();
    assert!(orderer.with_registry(|r| r.needs_flush()));
}

#[test]
fn unrelated_window_skips_scanning_when_nested_host_scope_is_active() {
    let tree = Tree::new(5);
    // 0: Harmony top-level window, 1: host window with nested scope (2: picker, 3: attached button),
    // 4: unrelated top-level/subwindow (e.g. outliner row) outside host 1.
    tree.link(tree.parent(), &[tree.nodes[0].at(), tree.nodes[1].at(), tree.nodes[4].at()]);
    tree.link(tree.nodes[1].at(), &[tree.nodes[2].at(), tree.nodes[3].at()]);

    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.bind_owned(tree.memory(), &[tree.owned(0, 1)]).unwrap();
    orderer.with_registry(|r| r.attached(tree.memory(), tree.window(1), None, &[tree.nodes[3].at()])).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()));

    // Corrupting picker 2's node pointer proves visibility_after on unrelated window 4
    // checks `is_ancestor(host_1, node_4) == false` and skips reevaluating nested scope entries.
    tree.roots[2].set(0xa30, &0usize.to_le_bytes());
    tree.roots[4].set(0xf5, &[0]);
    // 4 was adopted at top-level when flushing owned 0; use a child nested under 4 (not tracked anywhere).
    let child_root = Object::new(0xa38).u64(0x30, tree.memory().at(classes::WINDOW_GUI) as u64).u8(0xf5, 1);
    let child_node = Object::new(0x180).u64(0x118, (child_root.at() + 0x30) as u64);
    child_root.set(0xa30, &(child_node.at() as u64).to_le_bytes());
    tree.link(tree.nodes[4].at(), &[child_node.at()]);

    let child_window = GuiWindow::from_addr(child_root.at()).unwrap();
    orderer.before_visibility(tree.memory(), child_window).unwrap();
    child_root.set(0xf5, &[0]);
    orderer.visibility_after(tree.memory(), child_window).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()));
}

#[test]
fn derived_ancestor_visibility_reevaluates_nested_scope_entries() {
    let tree = Tree::new(3);
    // 0: host window with traversal gate, 1: ordinary picker inside host, 2: attached button.
    let gate = Object::new(0x278).u64(0x270, tree.memory().at(0x11483a0usize) as u64);
    tree.nodes[0].set(0, &(gate.at() as u64).to_le_bytes());
    tree.nodes[0].set(0x178, &[1]);
    tree.link(tree.parent(), &[tree.nodes[0].at()]);
    tree.link(tree.nodes[0].at(), &[tree.nodes[1].at(), tree.nodes[2].at()]);

    let orderer = Orderer::default();
    let mut scene = RecordingScene::default();
    orderer.with_registry(|r| r.attached(tree.memory(), tree.window(0), None, &[tree.nodes[2].at()])).unwrap();
    orderer.flush(tree.memory(), &mut scene).unwrap();
    assert!(!orderer.with_registry(|r| r.needs_flush()));

    // A non-ordinary derived window shares root hide/show without exposing ordinary `root+0xa30`.
    // When it hides an ancestor gate, the conservative nested-scope fallback must detect picker 1 hiding.
    let derived = Object::new(0x38).u64(0, (tree.memory().base + 0x1d57768) as u64).u64(0x30, (tree.memory().base + 0x1d57510) as u64);
    let derived_window = GuiWindow::from_addr(derived.at()).unwrap();
    tree.nodes[0].set(0x178, &[0]);
    orderer.before_visibility(tree.memory(), derived_window).unwrap();
    orderer.visibility_after(tree.memory(), derived_window).unwrap();
    assert!(orderer.with_registry(|r| r.needs_flush()));
}
