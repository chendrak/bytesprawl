//! A finished scan plus everything about how the user is looking at it.

use sprawl_core::{NodeId, Tree};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// A file type's list shows at most this many files (the largest).
pub const TYPE_LIMIT: usize = 300;

pub struct Report {
    pub tree: Tree,
    /// Disk capacity when the whole disk was scanned.
    pub capacity: Option<u64>,
    /// Free bytes and free-including-purgeable bytes for a whole-disk scan.
    pub free: Option<(u64, u64)>,
    /// Where the chart is centered.
    pub center: NodeId,
    back: Vec<NodeId>,
    forward: Vec<NodeId>,
    /// Bumped whenever the tree changes, to invalidate caches.
    pub generation: u64,
    /// The one file type to list and light up in the chart, if any.
    pub only_type: Option<sprawl_core::Category>,
    type_key: (Option<sprawl_core::Category>, NodeId, u64),
    type_files: Vec<NodeId>,
    /// Those files plus the folders above them, for chart highlighting: one bit per node.
    type_lit: Vec<u64>,
    largest: Option<(NodeId, u64, Vec<NodeId>)>,
    /// Items to light up in the chart (a hovered cleanup idea); the rest dims.
    spotlight: Option<Spotlight>,
    /// The item picked with the arrow keys, among the center's children.
    pub selected: Option<NodeId>,
    /// The list should bring `selected` into view on the next frame.
    pub scroll_to_selected: bool,
    /// When the scan ran (seconds since the Unix epoch); 0 if unknown.
    pub scanned_at: i64,
    /// Opened from a saved scan rather than scanned just now.
    pub restored: bool,
    /// `generation` when this report was last saved to disk.
    pub saved_generation: Option<u64>,
    /// Files with identical contents, looked for after a fresh scan.
    pub dupes: crate::dupes::Dupes,
    /// Files of duplicate groups the user unticked.
    pub dupes_off: std::collections::HashSet<NodeId>,
    /// Cleanup items the user ticked or unticked, overriding the default.
    pub picks: HashMap<NodeId, bool>,
    /// An earlier scan of the same disk or folder, for the Changes tab.
    previous: Option<Previous>,
    changes: Option<(NodeId, u64, Vec<Change>)>,
    ideas: Option<(NodeId, u64, Vec<sprawl_core::suggest::Suggestion>)>,
    /// Lazily found counterparts in the previous scan, for coloring by change.
    counterparts: RefCell<Counterparts>,
}

#[derive(Default)]
struct Counterparts {
    generation: u64,
    /// Node → the same path in the previous scan (None: it's new).
    of: HashMap<NodeId, Option<NodeId>>,
    /// Previous-scan folder → its children by name.
    index: HashMap<NodeId, HashMap<String, NodeId>>,
}

/// Items lit up in the chart, with the folders above them.
struct Spotlight {
    key: (usize, Option<NodeId>),
    items: HashSet<NodeId>,
    ancestors: HashSet<NodeId>,
}

/// An earlier scan of the same root.
pub struct Previous {
    pub tree: Tree,
    /// When it ran (seconds since the Unix epoch).
    pub scanned_at: i64,
}

/// How one item of the current folder differs from the previous scan.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub name: String,
    /// The item now; `None` if it's gone.
    pub id: Option<NodeId>,
    /// Size in the previous scan; `None` if it's new.
    pub before: Option<u64>,
    pub after: u64,
    pub is_dir: bool,
}

impl Change {
    pub fn delta(&self) -> i64 {
        self.after as i64 - self.before.unwrap_or(0) as i64
    }
}

impl Report {
    pub fn new(tree: Tree, capacity: Option<u64>) -> Self {
        let center = tree.root();
        Self {
            tree,
            capacity,
            free: None,
            center,
            back: Vec::new(),
            forward: Vec::new(),
            generation: 0,
            only_type: None,
            type_key: (None, 0, u64::MAX),
            type_files: Vec::new(),
            type_lit: Vec::new(),
            largest: None,
            spotlight: None,
            selected: None,
            scroll_to_selected: false,
            scanned_at: 0,
            restored: false,
            saved_generation: None,
            dupes: crate::dupes::Dupes::Off,
            previous: None,
            changes: None,
            ideas: None,
            dupes_off: Default::default(),
            picks: Default::default(),
            counterparts: RefCell::default(),
        }
    }

    pub fn open(&mut self, id: NodeId) {
        if id == self.center || !self.tree.node(id).is_dir() {
            return;
        }
        self.back.push(self.center);
        self.forward.clear();
        self.center = id;
    }

    pub fn up(&mut self) {
        if let Some(p) = self.tree.node(self.center).parent {
            self.open(p);
        }
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn back(&mut self) {
        while let Some(id) = self.back.pop() {
            if self.tree.is_attached(id) {
                self.forward.push(self.center);
                self.center = id;
                return;
            }
        }
    }

    pub fn forward(&mut self) {
        while let Some(id) = self.forward.pop() {
            if self.tree.is_attached(id) {
                self.back.push(self.center);
                self.center = id;
                return;
            }
        }
    }

    /// Removes nodes from the tree (after they were trashed) and keeps the
    /// view on something that still exists. Returns bytes removed.
    pub fn remove(&mut self, ids: &[NodeId]) -> u64 {
        let freed = ids.iter().map(|&id| self.tree.remove(id)).sum();
        self.generation += 1;
        self.dupes.prune(&self.tree);
        while !self.tree.is_attached(self.center) {
            self.center = self
                .tree
                .node(self.center)
                .parent
                .unwrap_or(self.tree.root());
        }
        freed
    }

    /// Picks up the duplicate pass's finished work. Copies turned into clones
    /// shrink on the map the way a new scan would count them: macOS counts a
    /// clone family's shared blocks once, Linux and Windows count every file.
    pub fn poll_dupes(&mut self) -> Option<crate::dupes::Event> {
        let Self {
            dupes,
            tree,
            generation,
            ..
        } = self;
        dupes.poll(|id, gain| {
            if cfg!(target_os = "macos") {
                tree.shrink(id, gain);
                *generation += 1;
            }
        })
    }

    /// Swaps in a fresh scan of folder `id`. Returns the change in bytes.
    pub fn replace(&mut self, id: NodeId, fresh: Tree) -> i64 {
        let delta = self.tree.replace_subtree(id, fresh);
        self.generation += 1;
        delta
    }

    fn refresh_type_files(&mut self) {
        let key = (self.only_type, self.center, self.generation);
        if key == self.type_key {
            return;
        }
        self.type_files = match self.only_type {
            Some(c) => {
                let query = sprawl_core::query::Query {
                    category: Some(c),
                    ..Default::default()
                };
                self.tree.search_query(self.center, &query, TYPE_LIMIT)
            }
            None => Vec::new(),
        };
        let lit = &mut self.type_lit;
        lit.clear();
        lit.resize(self.tree.len().div_ceil(64), 0);
        let set = |lit: &mut Vec<u64>, id: NodeId| {
            let (word, bit) = (id as usize / 64, 1u64 << (id % 64));
            let was = lit[word] & bit != 0;
            lit[word] |= bit;
            was
        };
        let mut stack = Vec::new();
        for &h in &self.type_files {
            // The hit and the folders above it; once one is lit, so is the rest.
            let mut cur = Some(h);
            while let Some(a) = cur {
                if set(lit, a) {
                    break;
                }
                cur = self.tree.node(a).parent;
            }
            // Everything inside a matching folder matches too.
            stack.clear();
            stack.push(h);
            let mut budget = 5_000;
            while let Some(n) = stack.pop() {
                budget -= 1;
                if budget == 0 {
                    break;
                }
                set(lit, n);
                stack.extend(self.tree.children(n).iter().copied());
            }
        }
        self.type_key = key;
    }

    /// The largest files of `only_type` in this folder; none when it isn't set.
    pub fn type_files(&mut self) -> &[NodeId] {
        self.refresh_type_files();
        &self.type_files
    }

    /// Whether `id` is one of `type_files`, or a folder above one.
    pub fn type_lit(&self, id: NodeId) -> bool {
        self.type_lit
            .get(id as usize / 64)
            .is_some_and(|w| w & (1 << (id % 64)) != 0)
    }

    pub fn largest_files(&mut self) -> &[NodeId] {
        let stale = self
            .largest
            .as_ref()
            .is_none_or(|(c, g, _)| *c != self.center || *g != self.generation);
        if stale {
            let files = self.tree.largest_files(self.center, 60);
            self.largest = Some((self.center, self.generation, files));
        }
        &self.largest.as_ref().expect("filled above").2
    }
}

impl Report {
    /// Cleanup ideas for the current folder, cached until it or the tree changes.
    pub fn cleanup_ideas(&mut self, now: i64) -> &[sprawl_core::suggest::Suggestion] {
        let stale = self
            .ideas
            .as_ref()
            .is_none_or(|(c, g, _)| *c != self.center || *g != self.generation);
        if stale {
            let list = sprawl_core::suggest::suggestions(&self.tree, self.center, now);
            self.ideas = Some((self.center, self.generation, list));
        }
        &self.ideas.as_ref().expect("filled above").2
    }

    /// Lights up `ids` (and the folders above them) in the chart; `None` clears it.
    pub fn set_spotlight(&mut self, ids: Option<&[NodeId]>) {
        let key = ids.map(|ids| (ids.len(), ids.first().copied()));
        if self.spotlight.as_ref().map(|s| s.key) == key {
            return;
        }
        self.spotlight = ids.map(|ids| {
            let items: HashSet<NodeId> = ids.iter().copied().collect();
            let mut ancestors = HashSet::new();
            for &id in ids {
                let mut cur = self.tree.node(id).parent;
                while let Some(p) = cur {
                    if !ancestors.insert(p) {
                        break;
                    }
                    cur = self.tree.node(p).parent;
                }
            }
            Spotlight {
                key: (ids.len(), ids.first().copied()),
                items,
                ancestors,
            }
        });
    }

    /// `None` without a spotlight; otherwise whether `id` is lit: a spotlighted
    /// item, inside one, or a folder that holds one.
    pub fn spotlit(&self, id: NodeId) -> Option<bool> {
        let s = self.spotlight.as_ref()?;
        if s.ancestors.contains(&id) {
            return Some(true);
        }
        let mut cur = Some(id);
        while let Some(c) = cur {
            if s.items.contains(&c) {
                return Some(true);
            }
            cur = self.tree.node(c).parent;
        }
        Some(false)
    }

    /// The keyboard selection, if it's still a child of the current folder.
    pub fn selection(&self) -> Option<NodeId> {
        self.selected
            .filter(|&s| self.tree.node(s).parent == Some(self.center) && self.tree.is_attached(s))
    }

    /// Moves the keyboard selection by `step` among the current folder's
    /// items (largest first), starting at the top.
    pub fn select_step(&mut self, step: isize) {
        let kids = self.tree.children(self.center);
        if kids.is_empty() {
            return;
        }
        let next = match self
            .selection()
            .and_then(|s| kids.iter().position(|&k| k == s))
        {
            Some(i) => (i as isize + step).clamp(0, kids.len() as isize - 1) as usize,
            None => 0,
        };
        self.selected = Some(kids[next]);
        self.scroll_to_selected = true;
    }

    pub fn set_previous(&mut self, previous: Option<Previous>) {
        self.previous = previous;
        self.changes = None;
        self.counterparts = RefCell::default();
    }

    /// `id`'s size in the previous scan: `None` without a previous scan,
    /// `Some(None)` if it's new since then.
    pub fn size_before(&self, id: NodeId) -> Option<Option<u64>> {
        let prev = self.previous.as_ref()?;
        if self.counterparts.borrow().generation != self.generation {
            *self.counterparts.borrow_mut() = Counterparts {
                generation: self.generation,
                ..Default::default()
            };
        }
        Some(
            self.counterpart(id, &prev.tree)
                .map(|o| prev.tree.node(o).size),
        )
    }

    /// The node at the same path in `old`, found from the parent's counterpart.
    fn counterpart(&self, id: NodeId, old: &Tree) -> Option<NodeId> {
        if id == self.tree.root() {
            return Some(old.root());
        }
        if let Some(&hit) = self.counterparts.borrow().of.get(&id) {
            return hit;
        }
        let parent = self.tree.node(id).parent?;
        let found = self.counterpart(parent, old).and_then(|op| {
            let mut c = self.counterparts.borrow_mut();
            let index = c.index.entry(op).or_insert_with(|| {
                old.children(op)
                    .iter()
                    .map(|&k| (old.node(k).name.to_string(), k))
                    .collect()
            });
            index.get(self.tree.node(id).name).copied()
        });
        self.counterparts.borrow_mut().of.insert(id, found);
        found
    }

    /// When the scan the Changes tab compares against ran.
    pub fn previous_scanned_at(&self) -> Option<i64> {
        self.previous.as_ref().map(|p| p.scanned_at)
    }

    /// Changes in the current folder since the previous scan, biggest first;
    /// unchanged items are left out. Empty without a previous scan.
    pub fn changes(&mut self) -> &[Change] {
        let stale = self
            .changes
            .as_ref()
            .is_none_or(|(c, g, _)| *c != self.center || *g != self.generation);
        if stale {
            let list = self.compute_changes();
            self.changes = Some((self.center, self.generation, list));
        }
        &self.changes.as_ref().expect("filled above").2
    }

    fn compute_changes(&self) -> Vec<Change> {
        let Some(prev) = &self.previous else {
            return Vec::new();
        };
        let (new, old) = (&self.tree, &prev.tree);
        // The same folder in the previous scan, found by name from the root.
        let mut at = Some(old.root());
        for &id in &new.lineage(self.center)[1..] {
            let name = new.node(id).name;
            at = at.and_then(|o| {
                old.children(o)
                    .iter()
                    .copied()
                    .find(|&c| old.node(c).name == name)
            });
        }
        let old_kids: std::collections::HashMap<&str, NodeId> = at
            .map(|o| {
                old.children(o)
                    .iter()
                    .map(|&c| (old.node(c).name, c))
                    .collect()
            })
            .unwrap_or_default();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for &c in new.children(self.center) {
            let n = new.node(c);
            let before = old_kids.get(n.name).map(|&o| old.node(o).size);
            if before.is_some() {
                seen.insert(n.name);
            }
            if before != Some(n.size) {
                out.push(Change {
                    name: n.name.to_string(),
                    id: Some(c),
                    before,
                    after: n.size,
                    is_dir: n.is_dir(),
                });
            }
        }
        for (name, &o) in &old_kids {
            if !seen.contains(name) {
                let n = old.node(o);
                out.push(Change {
                    name: name.to_string(),
                    id: None,
                    before: Some(n.size),
                    after: 0,
                    is_dir: n.is_dir(),
                });
            }
        }
        out.sort_by_key(|c| std::cmp::Reverse(c.delta().unsigned_abs()));
        out
    }

    /// Finds a node by its `/`-separated path relative to the scan root.
    pub fn find(&self, rel: &str) -> Option<NodeId> {
        let mut cur = self.tree.root();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            cur = *self
                .tree
                .children(cur)
                .iter()
                .find(|&&c| self.tree.node(c).name == part)?;
        }
        Some(cur)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sprawl_core::TreeBuilder;

    fn tree(files: &[(&str, u64)]) -> Tree {
        let mut b = TreeBuilder::new("r", "/r", true);
        for &(p, s) in files {
            b.add_path(p, s, None);
        }
        b.finish()
    }

    #[test]
    fn spotlight_lights_items_their_insides_and_their_folders() {
        let mut r = Report::new(tree(&[("a/x/in.bin", 1), ("a/y", 1), ("b", 1)]), None);
        assert_eq!(r.spotlit(r.tree.root()), None, "off by default");
        let x = r.find("a/x").unwrap();
        r.set_spotlight(Some(&[x]));
        assert_eq!(r.spotlit(x), Some(true));
        assert_eq!(
            r.spotlit(r.find("a/x/in.bin").unwrap()),
            Some(true),
            "inside"
        );
        assert_eq!(r.spotlit(r.find("a").unwrap()), Some(true), "holds it");
        assert_eq!(r.spotlit(r.find("a/y").unwrap()), Some(false));
        assert_eq!(r.spotlit(r.find("b").unwrap()), Some(false));
        r.set_spotlight(None);
        assert_eq!(r.spotlit(x), None);
    }

    #[test]
    fn changes_compare_the_current_folder_with_the_previous_scan() {
        let before = tree(&[
            ("a/grows.bin", 100),
            ("a/same.bin", 50),
            ("a/gone.bin", 30),
            ("b/x", 10),
        ]);
        let after = tree(&[
            ("a/grows.bin", 400),
            ("a/same.bin", 50),
            ("a/new/thing", 70),
            ("b/x", 10),
        ]);
        let mut r = Report::new(after, None);
        assert!(r.changes().is_empty(), "no previous scan");
        r.set_previous(Some(Previous {
            tree: before,
            scanned_at: 1,
        }));
        let root: Vec<(String, i64)> = r
            .changes()
            .iter()
            .map(|c| (c.name.clone(), c.delta()))
            .collect();
        assert_eq!(root, vec![("a".to_string(), 340)], "b is unchanged");

        r.open(r.find("a").unwrap());
        let a = r.changes().to_vec();
        let summary: Vec<(&str, Option<u64>, u64)> = a
            .iter()
            .map(|c| (c.name.as_str(), c.before, c.after))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("grows.bin", Some(100), 400),
                ("new", None, 70),
                ("gone.bin", Some(30), 0)
            ]
        );
        assert!(a[1].is_dir && a[1].id.is_some());
        assert!(a[2].id.is_none(), "gone items have no node");

        // A folder that didn't exist before: everything in it is new.
        r.open(r.find("a/new").unwrap());
        assert_eq!(r.changes()[0].before, None);

        // Per-node lookups (for coloring the chart) agree.
        assert_eq!(
            r.size_before(r.find("a/grows.bin").unwrap()),
            Some(Some(100))
        );
        assert_eq!(r.size_before(r.find("a/new/thing").unwrap()), Some(None));
        assert_eq!(r.size_before(r.tree.root()), Some(Some(190)));
        r.set_previous(None);
        assert_eq!(r.size_before(r.tree.root()), None);
    }
}
