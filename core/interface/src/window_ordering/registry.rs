//! Logical identities and native incarnations, confined to related scopes.
//! No native function is called while the registry is borrowed.
use super::{
    course::{Course, Key, Role, Token},
    native, placement,
};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::{
    memory::Memory,
    objects::{gui::classes, GuiWindow},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Identity {
    Window(usize, String),
    Popup(u32),
}

pub struct Owned {
    pub identity: Identity,
    pub root: usize,
    pub appearance: u64,
}

struct Entry {
    scope: usize,
    role: Role,
    root: Option<usize>,
    nodes: Vec<usize>,
    token: Option<Token>,
    appearance: u64,
}

struct Scope {
    /// The host's special background and anything before it stay fixed.
    floor: Option<usize>,
    host: Option<usize>,
}

pub(super) struct Change {
    pub parent: usize,
    pub before: Vec<usize>,
    pub after: Vec<usize>,
    pub movable: BTreeSet<usize>,
    tokens: Vec<Token>,
    plan: Option<super::course::Plan>,
}

#[derive(Default)]
pub(super) struct Registry {
    course: Course,
    next: u64,
    entries: BTreeMap<Key, Entry>,
    roots: BTreeMap<usize, Key>,
    owned: BTreeMap<Identity, Key>,
    scopes: BTreeMap<usize, Scope>,
    nodes: BTreeMap<usize, Key>,
    hosts: BTreeMap<usize, Key>,
    host_roots: BTreeMap<usize, usize>,
    /// Top-level native backdrop windows (such as map icons) kept below
    /// ordinary HUD and panel windows: maps root -> container node.
    backdrop_roots: BTreeMap<usize, usize>,
    backdrop_nodes: BTreeSet<usize>,
    dirty: bool,
    held: usize,
}

impl Registry {
    pub fn needs_flush(&self) -> bool {
        self.dirty && self.held == 0
    }

    pub fn release_hold(&mut self) {
        self.held -= 1;
    }

    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }

    fn key(&mut self) -> Key {
        self.next = self.next.checked_add(1).expect("window identity exhausted");
        self.next
    }

    fn remove(&mut self, key: Key) {
        if let Some(entry) = self.entries.remove(&key) {
            if let Some(root) = entry.root {
                if self.roots.get(&root) == Some(&key) {
                    self.roots.remove(&root);
                }
            }
            for node in entry.nodes {
                self.nodes.remove(&node);
            }
            self.course.remove(key);
            self.dirty = true;
        }
    }

    fn unbind(&mut self, key: Key) {
        if let Some(entry) = self.entries.get_mut(&key) {
            if let Some(token) = entry.token.take() {
                self.course.unbind(token);
            }
            for node in entry.nodes.drain(..) {
                self.nodes.remove(&node);
            }
            if let Some(root) = entry.root.take() {
                if self.roots.get(&root) == Some(&key) {
                    self.roots.remove(&root);
                }
            }
            self.dirty = true;
        }
    }

    pub(super) fn add(&mut self, scope: usize, role: Role, root: Option<usize>, nodes: Vec<usize>, shown: bool) -> Result<Key> {
        if root.is_some_and(|root| self.roots.contains_key(&root)) {
            return Err("a window root belongs to two ordering entries".into());
        }
        let mut seen = BTreeSet::new();
        for &node in &nodes {
            if !seen.insert(node) || self.nodes.contains_key(&node) {
                return Err("a scene node belongs to two ordering entries".into());
            }
        }
        let key = self.key();
        self.course.register(key, scope as u64, role, shown)?;
        let token = match self.course.bind(key) {
            Ok(token) => token,
            Err(e) => {
                self.course.remove(key);
                return Err(e.into());
            }
        };
        for &node in &nodes {
            self.nodes.insert(node, key);
        }
        if let Some(root) = root {
            self.roots.insert(root, key);
        }
        self.entries.insert(key, Entry { scope, role, root, nodes, token: Some(token), appearance: 0 });
        self.dirty = true;
        Ok(key)
    }

    #[cfg(test)]
    pub(super) fn tracks_node(&self, node: usize) -> bool {
        self.nodes.contains_key(&node)
    }

    /// Close intent retires logical identities before their native teardown.
    /// Surviving identities remain through definition-generation rebuilds.
    pub fn prepare_owned(&mut self, wanted: &BTreeSet<Identity>) {
        let gone: Vec<_> = self.owned.keys().filter(|id| !wanted.contains(*id)).cloned().collect();
        for identity in gone {
            let key = self.owned.remove(&identity).expect("known owned window");
            self.remove(key);
        }
        let unused: Vec<_> = self
            .scopes
            .iter()
            .filter_map(|(&parent, scope)| {
                (scope.host.is_none() && !self.entries.values().any(|entry| entry.scope == parent && entry.role == Role::Owned)).then_some(parent)
            })
            .collect();
        for parent in unused {
            self.retire_scope(parent);
        }
        self.held += 1;
    }

    /// Bind in request order, not the construction order of the Lua maps.
    pub fn owned(&mut self, m: &Memory, seen: &[Owned]) -> Result<()> {
        let Some((_, scene)) = native::scene(m)? else {
            return Ok(());
        };
        let mut ordered: Vec<_> = seen.iter().collect();
        ordered.sort_by_key(|item| item.appearance);
        for item in ordered {
            let root = GuiWindow::from_addr(item.root).ok_or("ordering requires a non-null window")?;
            let node = native::window_node(m, root)?;
            let parent = m.ptr(node + native::PARENT)?;
            if parent != scene.addr() + native::ROOT {
                return Err("an independent window changed its native scope".into());
            }
            self.scopes.entry(parent).or_insert(Scope { floor: None, host: None });
            let key = if let Some(&key) = self.owned.get(&item.identity) {
                key
            } else {
                // A show observer may have adopted it before reconciliation
                // supplied its logical identity. Forget that temporary entry.
                if let Some(&temporary) = self.nodes.get(&node) {
                    self.remove(temporary);
                }
                let key = self.add(parent, Role::Owned, None, Vec::new(), false)?;
                self.owned.insert(item.identity.clone(), key);
                key
            };
            if self.entries[&key].scope != parent {
                return Err("an owned window changed scope across reconstruction".into());
            }
            if self.entries[&key].nodes != [node] {
                if let Some(&temporary) = self.nodes.get(&node) {
                    if temporary != key {
                        self.remove(temporary);
                    }
                }
                self.unbind(key);
                let token = self.course.bind(key)?;
                let entry = self.entries.get_mut(&key).expect("owned entry");
                entry.nodes = vec![node];
                entry.root = Some(item.root);
                entry.token = Some(token);
                self.roots.insert(item.root, key);
                self.nodes.insert(node, key);
            }
            let shown = native::visible(m, root, scene.addr() + native::ROOT)?;
            if self.entries[&key].appearance != item.appearance {
                self.course.visible(key, false)?;
                self.entries.get_mut(&key).expect("owned entry").appearance = item.appearance;
            }
            self.dirty |= self.course.visible(key, shown)?;
        }
        Ok(())
    }

    /// Bind the original host's logical identity across native reconstruction.
    /// It participates at top level only while an owned window needs that scope.
    pub fn host(&mut self, m: &Memory, identity: usize, root: usize) -> Result<()> {
        self.host_roots.insert(identity, root);
        let window = GuiWindow::from_addr(root).ok_or("ordering requires a non-null host window")?;
        let node = native::window_node(m, window)?;
        let parent = m.ptr(node + native::PARENT)?;
        if !self.scopes.contains_key(&parent) {
            return Ok(());
        }
        let Some((_, scene)) = native::scene(m)? else {
            return Ok(());
        };
        let key = self.hosts.get(&identity).copied().filter(|key| self.entries.contains_key(key));
        if let Some(key) = key {
            if self.entries[&key].scope != parent {
                return Err("a host changed its containing scope during reconstruction".into());
            }
            if self.entries[&key].nodes != [node] {
                if let Some(&temporary) = self.nodes.get(&node) {
                    if temporary != key {
                        self.remove(temporary);
                    }
                }
                self.unbind(key);
                let token = self.course.bind(key)?;
                let entry = self.entries.get_mut(&key).expect("host entry");
                entry.root = Some(root);
                entry.nodes = vec![node];
                entry.token = Some(token);
                self.roots.insert(root, key);
                self.nodes.insert(node, key);
            }
            // Rebinding is not an appearance. A later native display
            // transition is observed separately through the shared methods.
        } else {
            let key = match self.nodes.get(&node).copied() {
                Some(key) => key,
                None => self.add(parent, Role::Original, Some(root), vec![node], native::visible(m, window, scene.addr() + native::ROOT)?)?,
            };
            self.hosts.insert(identity, key);
        }
        Ok(())
    }

    /// Register a complete attached group. The caller supplies all visual
    /// nodes, including a button's optional second node, in native order.
    pub fn attached(&mut self, m: &Memory, host: usize, floor: Option<usize>, nodes: &[usize]) -> Result<()> {
        let host_window = GuiWindow::from_addr(host).ok_or("ordering requires a non-null host window")?;
        let parent = native::window_node(m, host_window)?;
        self.retire_scope(parent);
        if nodes.is_empty() {
            return Ok(());
        }
        let full = placement::snapshot(m, parent)?;
        let requested: BTreeSet<_> = nodes.iter().copied().collect();
        if requested.len() != nodes.len() || !requested.iter().all(|node| full.contains(node)) {
            return Err("attached content has missing or repeated scene nodes".into());
        }
        if floor.is_some_and(|node| requested.contains(&node) || !full.contains(&node)) {
            return Err("the host background is not a fixed scene anchor".into());
        }
        let ordered: Vec<_> = full.into_iter().filter(|node| requested.contains(node)).collect();
        self.scopes.insert(parent, Scope { floor, host: Some(host) });
        if let Err(e) = self.add(parent, Role::Attached, None, ordered, true) {
            self.scopes.remove(&parent);
            return Err(e);
        }
        Ok(())
    }

    fn retire_scope(&mut self, parent: usize) {
        if self.scopes.remove(&parent).is_none() {
            return;
        }
        let gone: Vec<_> = self.entries.iter().filter_map(|(&key, entry)| (entry.scope == parent).then_some(key)).collect();
        for key in gone {
            self.remove(key);
        }
    }

    pub fn detach_host(&mut self, root: usize) {
        let gone: Vec<_> = self.scopes.iter().filter_map(|(&parent, scope)| (scope.host == Some(root)).then_some(parent)).collect();
        for parent in gone {
            self.retire_scope(parent);
        }
    }

    /// Called before Kill/destruction, never after its memory was released.
    /// Framework-owned logical order survives a native incarnation's death.
    pub fn retire(&mut self, root: usize) {
        if let Some(node) = self.backdrop_roots.remove(&root) {
            self.backdrop_nodes.remove(&node);
            if let Some(&key) = self.nodes.get(&node) {
                if self.entries[&key].role == Role::Original {
                    self.remove(key);
                }
            }
        }
        self.detach_host(root);
        let gone: Vec<_> = self.entries.iter().filter_map(|(&key, entry)| (entry.root == Some(root)).then_some((key, entry.role))).collect();
        for (key, role) in gone {
            if role == Role::Owned || self.hosts.values().any(|host| *host == key) {
                self.unbind(key);
            } else {
                self.remove(key);
            }
        }
        self.host_roots.retain(|_, old| *old != root);
    }

    /// Marks an ordinary top-level native window as a backdrop window (such as
    /// a map icon). Backdrop windows never activate above framework windows,
    /// and a leading backdrop prefix forms the top-level scope's floor.
    pub fn mark_backdrop(&mut self, m: &Memory, root: usize) -> Result<()> {
        if self.backdrop_roots.contains_key(&root) {
            return Ok(());
        }
        let Some(window) = GuiWindow::from_addr(root) else {
            return Ok(());
        };
        if m.ptr(window.gui_addr())? != m.at(classes::WINDOW_GUI) {
            return Ok(());
        }
        let Some((_, scene)) = native::scene(m)? else {
            return Ok(());
        };
        let node = native::window_node(m, window)?;
        if m.ptr(node + native::PARENT)? != scene.addr() + native::ROOT {
            return Ok(());
        }
        if let Some(&key) = self.nodes.get(&node) {
            match self.entries[&key].role {
                Role::Owned | Role::Attached => return Ok(()),
                Role::Original => {
                    if let Some(old_root) = self.entries.get_mut(&key).expect("registered original").root.take() {
                        if self.roots.get(&old_root) == Some(&key) {
                            self.roots.remove(&old_root);
                        }
                    }
                    self.course.cancel_pending(key);
                }
            }
        }
        self.backdrop_roots.insert(root, node);
        self.backdrop_nodes.insert(node);
        Ok(())
    }

    fn scope_prefix(&self, parent: usize, full: &[usize]) -> Result<usize> {
        match self.scopes[&parent].floor {
            Some(floor) => Ok(full.iter().position(|&node| node == floor).ok_or("host background disappeared")? + 1),
            None => Ok(full.iter().take_while(|node| self.backdrop_nodes.contains(node)).count()),
        }
    }

    /// Refresh only registered scopes. Other scene trees remain outside policy.
    fn adopt(&mut self, m: &Memory, parent: usize, first_root: usize) -> Result<Vec<usize>> {
        let full = placement::snapshot(m, parent)?;
        let prefix = self.scope_prefix(parent, &full)?;
        let included = &full[prefix..];
        let absent: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(&key, entry)| {
                (entry.scope == parent && entry.role == Role::Original && entry.nodes.iter().any(|node| !included.contains(node))).then_some(key)
            })
            .collect();
        for key in absent {
            self.remove(key);
        }
        for &node in included {
            if self.nodes.contains_key(&node) {
                continue;
            }
            let root = if self.backdrop_nodes.contains(&node) { None } else { native::window_of(m, node)? };
            let shown = root.and_then(GuiWindow::from_addr).map(|w| native::visible(m, w, first_root)).transpose()?.unwrap_or(false);
            let key = self.add(parent, Role::Original, root, vec![node], shown)?;
            if let Some(root) = root {
                for (&identity, &host_root) in &self.host_roots {
                    if host_root == root {
                        self.hosts.insert(identity, key);
                    }
                }
            }
        }
        // Missing owned nodes are a failed lifetime contract, never an excuse
        // to dereference their old root or reattach a detached native object.
        for entry in self.entries.values().filter(|entry| entry.scope == parent && entry.token.is_some()) {
            if !entry.nodes.iter().all(|node| included.contains(node)) {
                return Err("registered window nodes disappeared without retirement".into());
            }
        }
        Ok(full)
    }

    /// Before a display operation, adopt its still-hidden ordinary window if
    /// it belongs to an already-related scope. No tree mutation happens here.
    pub fn before_visibility(&mut self, m: &Memory, root: usize) -> Result<()> {
        if self.scopes.is_empty() || self.backdrop_roots.contains_key(&root) || self.roots.contains_key(&root) {
            return Ok(());
        }
        let Some(window) = GuiWindow::from_addr(root) else {
            return Ok(());
        };
        // Derived windows also enter the shared display methods. Only an
        // ordinary GUI interface permits adopting its container into a scope.
        if m.ptr(window.gui_addr())? != m.at(classes::WINDOW_GUI) {
            return Ok(());
        }
        let node = native::window_node(m, window)?;
        let parent = m.ptr(node + native::PARENT)?;
        if self.scopes.contains_key(&parent) && !self.nodes.contains_key(&node) {
            let Some((_, scene)) = native::scene(m)? else {
                return Ok(());
            };
            self.adopt(m, parent, scene.addr() + native::ROOT)?;
        }
        Ok(())
    }

    /// Reevaluates only registered windows whose effective visibility could have
    /// changed when `root`'s display method returned: `root` itself if tracked,
    /// plus entries inside any nested host scope that has `root` as an ancestor
    /// (covering parent root-hide/show without scanning unrelated windows such
    /// as outliner or list-box rows).
    pub fn visibility(&mut self, m: &Memory, root: usize) -> Result<()> {
        if self.scopes.is_empty() || self.backdrop_roots.contains_key(&root) {
            return Ok(());
        }
        let direct_key = self.roots.get(&root).copied();
        let has_nested = self.scopes.values().any(|scope| scope.host.is_some());
        if direct_key.is_none() && !has_nested {
            return Ok(());
        }
        let Some((_, scene)) = native::scene(m)? else {
            return Ok(());
        };
        let first_root = scene.addr() + native::ROOT;
        if let Some(key) = direct_key {
            if let Some(entry) = self.entries.get(&key) {
                if !(entry.role == Role::Owned && self.held != 0) {
                    if let Some(entry_root) = entry.root.and_then(GuiWindow::from_addr) {
                        self.dirty |= self.course.visible(key, native::visible(m, entry_root, first_root)?)?;
                    }
                }
            }
        }
        if !has_nested {
            return Ok(());
        }
        let toggled_node = match GuiWindow::from_addr(root) {
            Some(window) if m.ptr(window.gui_addr())? == m.at(classes::WINDOW_GUI) => Some(native::window_node(m, window)?),
            _ => None,
        };
        let mut affected_scopes = Vec::new();
        for (&scope_parent, scope) in &self.scopes {
            if scope.host.is_none() {
                continue;
            }
            let affected = match toggled_node {
                Some(node) => native::is_ancestor(m, scope_parent, node, first_root)?,
                None => true,
            };
            if affected {
                affected_scopes.push(scope_parent);
            }
        }
        if affected_scopes.is_empty() {
            return Ok(());
        }
        for (&key, entry) in &self.entries {
            if Some(key) == direct_key || !affected_scopes.contains(&entry.scope) {
                continue;
            }
            if entry.role == Role::Owned && self.held != 0 {
                continue;
            }
            if let Some(entry_root) = entry.root.and_then(GuiWindow::from_addr) {
                self.dirty |= self.course.visible(key, native::visible(m, entry_root, first_root)?)?;
            }
        }
        Ok(())
    }

    pub fn target(&self, m: &Memory, gui: usize) -> Result<Option<Token>> {
        if self.scopes.is_empty() {
            return Ok(None);
        }
        let Some((_, scene)) = native::scene(m)? else {
            return Ok(None);
        };
        let Some(mut node) = native::target_node(m, scene, gui)? else {
            return Ok(None);
        };
        let mut visited = BTreeSet::new();
        while node != 0 && visited.len() < 1024 && visited.insert(node) {
            if self.backdrop_nodes.contains(&node) {
                return Ok(None);
            }
            if let Some(entry) = self.nodes.get(&node).and_then(|key| self.entries.get(key)) {
                if entry.root.is_some() {
                    return Ok(entry.token);
                }
            }
            if node == scene.addr() + native::ROOT {
                return Ok(None);
            }
            node = m.ptr(node + native::PARENT)?;
        }
        if node == 0 {
            Ok(None)
        } else {
            Err("input target ancestor chain loops or exceeds its bound".into())
        }
    }

    pub fn activate(&mut self, token: Token) {
        self.dirty |= self.course.activate(token);
    }

    pub fn changes(&mut self, m: &Memory) -> Result<Vec<Change>> {
        if !self.dirty || self.held != 0 {
            return Ok(Vec::new());
        }
        let Some((_, scene)) = native::scene(m)? else {
            return Ok(Vec::new());
        };
        let mut changes = Vec::new();
        for parent in self.scopes.keys().copied().collect::<Vec<_>>() {
            let full = self.adopt(m, parent, scene.addr() + native::ROOT)?;
            let mut keys = BTreeSet::new();
            let tokens = full
                .iter()
                .filter_map(|node| {
                    let key = *self.nodes.get(node)?;
                    if self.entries[&key].scope != parent || !keys.insert(key) {
                        return None;
                    }
                    self.entries[&key].token
                })
                .collect::<Vec<_>>();
            let plan = self.course.plan(parent as u64, &tokens)?;
            let order = plan.as_ref().map_or(tokens.as_slice(), |plan| plan.after.as_slice());
            let prefix = self.scope_prefix(parent, &full)?;
            let mut after = full[..prefix].to_vec();
            let mut movable = BTreeSet::new();
            for token in order {
                let entry = &self.entries[&token.key];
                after.extend(&entry.nodes);
                if entry.role != Role::Original {
                    movable.extend(&entry.nodes);
                }
            }
            if full != after {
                changes.push(Change { parent, before: full, after, movable, tokens, plan });
            }
        }
        Ok(changes)
    }

    pub fn current(&self, change: &Change) -> bool {
        change.plan.as_ref().is_none_or(|plan| self.course.is_current(plan, &change.tokens))
            && change.tokens.iter().all(|token| self.entries.get(&token.key).is_some_and(|entry| entry.token == Some(*token)))
    }

    pub fn clear(&mut self) {
        self.course.clear();
        self.entries.clear();
        self.roots.clear();
        self.owned.clear();
        self.scopes.clear();
        self.nodes.clear();
        self.hosts.clear();
        self.host_roots.clear();
        self.backdrop_roots.clear();
        self.backdrop_nodes.clear();
        self.dirty = false;
    }
}
