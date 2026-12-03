//! Compact arena-backed file tree with sizes aggregated bottom-up.
//!
//! A whole disk easily holds millions of entries, so nodes are fixed-size
//! records: names live in one shared string buffer and every directory's
//! children are a contiguous range of one shared index array.

use crate::category::Category;
use std::collections::HashSet;

pub type NodeId = u32;

const NONE: u32 = u32::MAX;
/// Subtrees with fewer files are walked on the calling thread.
#[cfg(not(test))]
const PAR_MIN_FILES: usize = 200_000;
#[cfg(test)]
const PAR_MIN_FILES: usize = 1_000;

/// Threads for walking big subtrees: every core.
#[cfg(not(test))]
fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

// Tests compare one thread against many on the same tree.
#[cfg(test)]
thread_local! {
    pub(crate) static THREADS: std::cell::Cell<usize> = const { std::cell::Cell::new(4) };
}
#[cfg(test)]
fn threads() -> usize {
    THREADS.with(|t| t.get())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File(Category),
    /// Space on a scanned disk that the scanner could not attribute to any file
    /// (unreadable folders, other users, system metadata). Never deletable.
    Hidden,
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    size: u64,
    files: u32,
    /// Seconds since the Unix epoch; 0 = unknown.
    modified: u32,
    parent: u32,
    name_start: u32,
    name_len: u16,
    kind: NodeKind,
    child_start: u32,
    child_len: u32,
}

/// A read-only view of one node.
#[derive(Clone, Copy, Debug)]
pub struct Node<'a> {
    pub name: &'a str,
    pub size: u64,
    /// Number of files at or below this node.
    pub files: u64,
    /// Seconds since the Unix epoch; for directories, the newest descendant
    /// (or the folder's own time, if newer) as scanned. Removing the newest
    /// file doesn't lower it, so a folder can read newer than what's left.
    pub modified: Option<i64>,
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
}

impl Node<'_> {
    pub fn is_dir(&self) -> bool {
        self.kind == NodeKind::Dir
    }
}

#[derive(Clone, Debug)]
pub struct Tree {
    slots: Vec<Slot>,
    names: String,
    kids: Vec<NodeId>,
    root: NodeId,
    /// Nodes that left their parent's child list (removed, or the old contents
    /// of a rescanned folder). Their own children still list them, so this
    /// holds only the top of each detached piece; usually it's empty.
    detached: HashSet<NodeId>,
    /// Absolute path of the root on disk, or a label for virtual trees.
    pub root_path: String,
    /// Whether node paths map to real files that can be trashed.
    pub on_disk: bool,
}

impl Tree {
    pub fn root(&self) -> NodeId {
        self.root
    }

    pub fn node(&self, id: NodeId) -> Node<'_> {
        let s = &self.slots[id as usize];
        Node {
            name: &self.names[s.name_start as usize..s.name_start as usize + s.name_len as usize],
            size: s.size,
            files: s.files as u64,
            modified: (s.modified != 0).then_some(s.modified as i64),
            kind: s.kind,
            parent: (s.parent != NONE).then_some(s.parent),
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Approximate heap bytes held by the tree.
    pub fn heap_bytes(&self) -> usize {
        self.slots.capacity() * std::mem::size_of::<Slot>()
            + self.names.capacity()
            + self.kids.capacity() * 4
    }

    /// Children sorted by size, largest first.
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        let s = &self.slots[id as usize];
        &self.kids[s.child_start as usize..(s.child_start + s.child_len) as usize]
    }

    /// False once a node (or one of its ancestors) has been removed.
    /// Walks up once (no child lists are searched), so it stays cheap in huge folders.
    pub fn is_attached(&self, mut id: NodeId) -> bool {
        loop {
            if id == self.root {
                return true;
            }
            let parent = self.slots[id as usize].parent;
            if parent == NONE || (!self.detached.is_empty() && self.detached.contains(&id)) {
                return false;
            }
            id = parent;
        }
    }

    /// Ancestors from the root down to and including `id`.
    pub fn lineage(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = vec![id];
        let mut cur = id;
        while let Some(p) = self.node(cur).parent {
            out.push(p);
            cur = p;
        }
        out.reverse();
        out
    }

    pub fn is_ancestor(&self, ancestor: NodeId, mut id: NodeId) -> bool {
        while let Some(p) = self.node(id).parent {
            if p == ancestor {
                return true;
            }
            id = p;
        }
        false
    }

    pub fn depth(&self, id: NodeId) -> usize {
        self.lineage(id).len() - 1
    }

    /// Path relative to the root, joined with `/`.
    pub fn rel_path(&self, id: NodeId) -> String {
        let mut out = String::new();
        self.push_rel(id, '/', &mut out);
        out
    }

    /// Appends the names from below the root down to `id`, joined with `sep`,
    /// in one allocation (paths are built for every candidate file of the
    /// duplicate pass, so this runs millions of times).
    fn push_rel(&self, id: NodeId, sep: char, out: &mut String) {
        let mut chain: Vec<NodeId> = Vec::with_capacity(16);
        let mut cur = id;
        while cur != self.root {
            let parent = self.slots[cur as usize].parent;
            if parent == NONE {
                break;
            }
            chain.push(cur);
            cur = parent;
        }
        let len: usize = chain
            .iter()
            .map(|&c| self.slots[c as usize].name_len as usize + 1)
            .sum();
        out.reserve(len);
        for (i, &c) in chain.iter().rev().enumerate() {
            if i > 0 {
                out.push(sep);
            }
            let name = self.node(c).name;
            if sep == '/' {
                out.push_str(name);
            } else {
                out.extend(name.chars().map(|ch| if ch == '/' { sep } else { ch }));
            }
        }
    }

    /// Absolute path on disk.
    pub fn full_path(&self, id: NodeId) -> String {
        if id == self.root {
            return self.root_path.clone();
        }
        let sep = if self.root_path.contains('\\') && !self.root_path.contains('/') {
            '\\'
        } else {
            '/'
        };
        let mut out = String::with_capacity(self.root_path.len() + 64);
        out.push_str(&self.root_path);
        if !self.root_path.ends_with(sep) {
            out.push(sep);
        }
        let base = out.len();
        self.push_rel(id, sep, &mut out);
        if out.len() == base {
            return self.root_path.clone();
        }
        out
    }

    /// [`Tree::full_path`] of each of `ids`, in order. Files of one folder
    /// share the folder's path, built once, and big lists are split over all
    /// cores, so millions of paths cost little more than copying them.
    pub fn full_paths(&self, ids: &[NodeId]) -> Vec<String> {
        let mut order: Vec<(u32, u32)> = ids
            .iter()
            .enumerate()
            .map(|(i, &id)| (self.slots[id as usize].parent, i as u32))
            .collect();
        order.sort_unstable();
        let threads = if ids.len() < 50_000 {
            1
        } else {
            std::thread::available_parallelism().map_or(4, |n| n.get())
        };
        let chunk = order.len().div_ceil(threads).max(1);
        let parts: Vec<Vec<(u32, String)>> = std::thread::scope(|s| {
            let jobs: Vec<_> = order
                .chunks(chunk)
                .map(|part| s.spawn(move || self.paths_in_order(ids, part)))
                .collect();
            jobs.into_iter()
                .map(|j| j.join().expect("path worker"))
                .collect()
        });
        let mut out = vec![String::new(); ids.len()];
        for (i, path) in parts.into_iter().flatten() {
            out[i as usize] = path;
        }
        out
    }

    /// Paths for `(parent, index into ids)` pairs sorted by parent.
    fn paths_in_order(&self, ids: &[NodeId], part: &[(u32, u32)]) -> Vec<(u32, String)> {
        let sep = if self.root_path.contains('\\') && !self.root_path.contains('/') {
            '\\'
        } else {
            '/'
        };
        let mut out = Vec::with_capacity(part.len());
        let mut cached: Option<(u32, String)> = None;
        for &(parent, i) in part {
            let id = ids[i as usize];
            if id == self.root || parent == NONE || (sep != '/' && self.node(id).name.contains('/'))
            {
                out.push((i, self.full_path(id)));
                continue;
            }
            if cached.as_ref().is_none_or(|c| c.0 != parent) {
                let mut dir = self.full_path(parent);
                if !dir.ends_with(sep) {
                    dir.push(sep);
                }
                cached = Some((parent, dir));
            }
            let dir = &cached.as_ref().expect("set above").1;
            let name = self.node(id).name;
            let mut path = String::with_capacity(dir.len() + name.len());
            path.push_str(dir);
            path.push_str(name);
            out.push((i, path));
        }
        out
    }

    /// Renames the root (e.g. "/" → "Macintosh HD"). The on-disk path is unchanged.
    pub fn set_root_name(&mut self, name: &str) {
        let start = self.names.len() as u32;
        self.names.push_str(name);
        let root = &mut self.slots[self.root as usize];
        root.name_start = start;
        root.name_len = name.len().min(u16::MAX as usize) as u16;
    }

    /// Detaches `id` from the tree and subtracts its size and file count from
    /// every ancestor. Returns the number of bytes removed.
    pub fn remove(&mut self, id: NodeId) -> u64 {
        if id == self.root || !self.is_attached(id) {
            return 0;
        }
        let (size, files) = (self.slots[id as usize].size, self.slots[id as usize].files);
        let parent = self.slots[id as usize].parent;
        let p = self.slots[parent as usize];
        let range = p.child_start as usize..(p.child_start + p.child_len) as usize;
        if let Some(pos) = self.kids[range.clone()].iter().position(|&c| c == id) {
            self.kids
                .copy_within(range.start + pos + 1..range.end, range.start + pos);
            self.slots[parent as usize].child_len -= 1;
        }
        self.detached.insert(id);
        let mut cur = parent;
        while cur != NONE {
            let s = &mut self.slots[cur as usize];
            s.size = s.size.saturating_sub(size);
            s.files = s.files.saturating_sub(files);
            cur = s.parent;
        }
        // Ancestors shrank, so their position among siblings may have changed.
        let mut cur = self.slots[parent as usize].parent;
        while cur != NONE {
            self.sort_children(cur);
            cur = self.slots[cur as usize].parent;
        }
        size
    }

    /// Takes `by` bytes off file `id` and its ancestors (a file that now
    /// shares its blocks with a clone). Returns the bytes taken off.
    pub fn shrink(&mut self, id: NodeId, by: u64) -> u64 {
        if !self.is_attached(id) || self.node(id).is_dir() {
            return 0;
        }
        let by = by.min(self.slots[id as usize].size);
        let mut cur = id;
        while cur != NONE {
            let s = &mut self.slots[cur as usize];
            s.size -= by.min(s.size);
            cur = s.parent;
        }
        let mut cur = self.slots[id as usize].parent;
        while cur != NONE {
            self.sort_children(cur);
            cur = self.slots[cur as usize].parent;
        }
        by
    }

    /// Replaces the contents of folder `id` with a fresh scan of it (`sub`,
    /// whose root is that folder) and updates every ancestor. `id` keeps its
    /// id, so views and history pointing at it stay valid; the old contents
    /// are detached (their slots stay allocated until the next full scan).
    /// Returns the change in bytes.
    pub fn replace_subtree(&mut self, id: NodeId, sub: Tree) -> i64 {
        if !self.node(id).is_dir() || !self.is_attached(id) {
            return 0;
        }
        let base = self.slots.len() as u32;
        let names_base = self.names.len() as u32;
        let kids_base = self.kids.len() as u32;
        // Sub node i (> 0) becomes base + i - 1; the sub root becomes `id`.
        let map = |i: NodeId| if i == sub.root { id } else { base + i - 1 };
        self.names.push_str(&sub.names);
        self.kids.extend(sub.kids.iter().map(|&k| map(k)));
        for (i, s) in sub.slots.iter().enumerate() {
            if i as NodeId == sub.root {
                continue;
            }
            self.slots.push(Slot {
                parent: map(s.parent),
                name_start: s.name_start + names_base,
                child_start: s.child_start + kids_base,
                ..*s
            });
        }
        let new = sub.slots[sub.root as usize];
        let old = self.slots[id as usize];
        let old_kids = old.child_start as usize..(old.child_start + old.child_len) as usize;
        self.detached.extend(&self.kids[old_kids]);
        let slot = &mut self.slots[id as usize];
        slot.child_start = new.child_start + kids_base;
        slot.child_len = new.child_len;
        slot.size = new.size;
        slot.files = new.files;
        slot.modified = new.modified;
        let delta = new.size as i64 - old.size as i64;
        let files = new.files as i64 - old.files as i64;
        let mut cur = old.parent;
        while cur != NONE {
            let s = &mut self.slots[cur as usize];
            s.size = s.size.saturating_add_signed(delta);
            s.files = (s.files as i64 + files).clamp(0, u32::MAX as i64) as u32;
            s.modified = s.modified.max(new.modified);
            cur = s.parent;
        }
        let mut cur = old.parent;
        while cur != NONE {
            self.sort_children(cur);
            cur = self.slots[cur as usize].parent;
        }
        delta
    }

    /// Nodes reachable from the root (removed and replaced ones aren't).
    pub fn attached_len(&self) -> usize {
        // Nothing was detached and every node but the root has a parent (with
        // a smaller id, so each chain ends at the root): all are reachable.
        let root = self.root as usize;
        if self.detached.is_empty()
            && self
                .slots
                .iter()
                .enumerate()
                .all(|(i, s)| (s.parent != NONE) != (i == root))
        {
            return self.slots.len();
        }
        let (mut n, mut stack) = (0, vec![self.root]);
        while let Some(id) = stack.pop() {
            n += 1;
            stack.extend(self.children(id));
        }
        n
    }

    /// A copy without detached nodes. Node ids change (breadth-first from
    /// the root, so parents still come first); sizes, names and order don't.
    pub fn compacted(&self) -> Tree {
        let mut order = vec![self.root];
        let mut map = vec![NONE; self.slots.len()];
        map[self.root as usize] = 0;
        let mut i = 0;
        while i < order.len() {
            for &c in self.children(order[i]) {
                map[c as usize] = order.len() as u32;
                order.push(c);
            }
            i += 1;
        }
        let mut slots = Vec::with_capacity(order.len());
        let mut names = String::new();
        let mut kids = Vec::with_capacity(order.len().saturating_sub(1));
        for &old in &order {
            let s = self.slots[old as usize];
            let name =
                &self.names[s.name_start as usize..s.name_start as usize + s.name_len as usize];
            let child_start = kids.len() as u32;
            kids.extend(self.children(old).iter().map(|&c| map[c as usize]));
            slots.push(Slot {
                parent: if s.parent == NONE {
                    NONE
                } else {
                    map[s.parent as usize]
                },
                name_start: names.len() as u32,
                child_start,
                ..s
            });
            names.push_str(name);
        }
        Tree {
            slots,
            names,
            kids,
            root: 0,
            detached: HashSet::new(),
            root_path: self.root_path.clone(),
            on_disk: self.on_disk,
        }
    }

    fn sort_children(&mut self, id: NodeId) {
        let s = self.slots[id as usize];
        let range = s.child_start as usize..(s.child_start + s.child_len) as usize;
        let slots = &self.slots;
        let kids = &mut self.kids[range];
        kids.sort_unstable_by(|&a, &b| slots[b as usize].size.cmp(&slots[a as usize].size));
    }

    /// The `limit` largest files at or below `under`, largest first.
    pub fn largest_files(&self, under: NodeId, limit: usize) -> Vec<NodeId> {
        if limit == 0 {
            return Vec::new();
        }
        if let NodeKind::File(_) = self.node(under).kind {
            return vec![under];
        }
        // Each thread keeps its own top `limit` (largest first, then by id, so
        // ties come out the same however the walk is split). Children are
        // size-sorted, so skipping anything smaller than the smallest kept
        // file leaves little to walk.
        // Threads share the biggest of their lists' smallest sizes: nothing
        // below it can make the top `limit`.
        let key = |id: NodeId| (std::cmp::Reverse(self.slots[id as usize].size), id);
        let floor = std::sync::atomic::AtomicU64::new(0);
        let parts = self.par_walk_pruned(
            under,
            || Vec::with_capacity(limit + 1),
            |best: &mut Vec<NodeId>, id, _| {
                let s = &self.slots[id as usize];
                if s.size < floor.load(std::sync::atomic::Ordering::Relaxed) {
                    return false;
                }
                match s.kind {
                    NodeKind::File(_) => {
                        let pos = best.partition_point(|&b| key(b) < key(id));
                        if pos < limit {
                            best.insert(pos, id);
                            best.truncate(limit);
                            if best.len() == limit {
                                let last = self.slots[best[limit - 1] as usize].size;
                                floor.fetch_max(last, std::sync::atomic::Ordering::Relaxed);
                            }
                        }
                        false
                    }
                    NodeKind::Dir => true,
                    NodeKind::Hidden => false,
                }
            },
        );
        let mut best: Vec<NodeId> = parts.into_iter().flatten().collect();
        best.sort_unstable_by_key(|&b| key(b));
        best.truncate(limit);
        best
    }

    /// Case-insensitive substring search on names, largest matches first.
    pub fn search(&self, under: NodeId, query: &str, limit: usize) -> Vec<NodeId> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let query = crate::query::Query {
            words: vec![q],
            ..Default::default()
        };
        self.search_query(under, &query, limit)
    }

    /// Nodes below `under` matching `query`, largest first.
    pub fn search_query(
        &self,
        under: NodeId,
        query: &crate::query::Query,
        limit: usize,
    ) -> Vec<NodeId> {
        if query.is_empty() {
            return Vec::new();
        }
        let parts = self.par_walk(under, Vec::new, |hits: &mut Vec<NodeId>, id| {
            if query.matches(self, id) {
                hits.push(id);
            }
        });
        let mut hits: Vec<NodeId> = parts.into_iter().flatten().collect();
        // The first letters typed match most of the disk: pick the largest
        // `limit` first, then sort only those.
        let larger = |a: &NodeId, b: &NodeId| {
            let (sa, sb) = (self.slots[*a as usize].size, self.slots[*b as usize].size);
            sb.cmp(&sa).then(a.cmp(b))
        };
        if hits.len() > limit && limit > 0 {
            hits.select_nth_unstable_by(limit - 1, larger);
        }
        hits.truncate(limit);
        hits.sort_unstable_by(larger);
        hits
    }

    /// Calls `visit` on every node below `under` (not `under` itself), on all
    /// cores when the subtree is big. Each thread folds into its own `A`
    /// (from `init`); the parts come back in no particular order, and so do
    /// the nodes within each.
    pub(crate) fn par_walk<A: Send>(
        &self,
        under: NodeId,
        init: impl Fn() -> A + Sync,
        visit: impl Fn(&mut A, NodeId) + Sync,
    ) -> Vec<A> {
        self.par_walk_pruned(under, init, |acc, id, _| {
            visit(acc, id);
            true
        })
    }

    /// [`Tree::par_walk`] where `visit` also gets the node's depth below
    /// `under` (its children are 1) and says whether to go inside the node.
    pub(crate) fn par_walk_pruned<A: Send>(
        &self,
        under: NodeId,
        init: impl Fn() -> A + Sync,
        visit: impl Fn(&mut A, NodeId, u16) -> bool + Sync,
    ) -> Vec<A> {
        let visit = &visit;
        let walk = |acc: &mut A, top: NodeId, depth: u16, stack: &mut Vec<(NodeId, u16)>| {
            stack.clear();
            stack.push((top, depth));
            while let Some((id, depth)) = stack.pop() {
                let s = &self.slots[id as usize];
                if visit(acc, id, depth) && s.child_len > 0 {
                    let start = s.child_start as usize;
                    stack.extend(
                        self.kids[start..start + s.child_len as usize]
                            .iter()
                            .map(|&c| (c, depth + 1)),
                    );
                }
            }
        };
        let threads = threads();
        let files = self.slots[under as usize].files as usize;
        if threads == 1 || files < PAR_MIN_FILES {
            let (mut acc, mut stack) = (init(), Vec::new());
            for &c in self.children(under) {
                walk(&mut acc, c, 1, &mut stack);
            }
            return vec![acc];
        }
        // Split into enough pieces that idle threads can always take one. A
        // piece is a run of siblings (a slice of `kids`) at one depth; the
        // biggest is halved, or, when it's one folder, opened (the folder
        // itself visited here), until each holds at most a small share of the files.
        let share = files / (threads * 16);
        let files_in = |start: u32, len: u32| -> u64 {
            self.kids[start as usize..(start + len) as usize]
                .iter()
                .map(|&c| self.slots[c as usize].files.max(1) as u64)
                .sum()
        };
        let u = &self.slots[under as usize];
        let mut heap = std::collections::BinaryHeap::from([(
            files_in(u.child_start, u.child_len),
            u.child_start,
            u.child_len,
            1u16,
        )]);
        let mut opened = init();
        let mut pieces = Vec::new();
        while let Some((f, start, len, depth)) = heap.pop() {
            if f as usize <= share || heap.len() + pieces.len() > threads * 64 {
                pieces.push((f, start, len, depth));
                pieces.extend(heap.drain());
                break;
            }
            if len > 1 {
                let half = len / 2;
                heap.push((files_in(start, half), start, half, depth));
                heap.push((
                    files_in(start + half, len - half),
                    start + half,
                    len - half,
                    depth,
                ));
                continue;
            }
            let id = self.kids[start as usize];
            let s = &self.slots[id as usize];
            if s.child_len == 0 {
                pieces.push((f, start, len, depth));
            } else if visit(&mut opened, id, depth) {
                let f = files_in(s.child_start, s.child_len);
                heap.push((f, s.child_start, s.child_len, depth + 1));
            }
        }
        // Biggest first.
        pieces.sort_unstable_by(|a, b| b.cmp(a));
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut parts: Vec<A> = std::thread::scope(|s| {
            let jobs: Vec<_> = (0..threads)
                .map(|_| {
                    let (init, walk, pieces, next) = (&init, &walk, &pieces, &next);
                    s.spawn(move || {
                        let (mut acc, mut stack) = (init(), Vec::new());
                        loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(&(_, start, len, depth)) = pieces.get(i) else {
                                break;
                            };
                            for &top in &self.kids[start as usize..(start + len) as usize] {
                                walk(&mut acc, top, depth, &mut stack);
                            }
                        }
                        acc
                    })
                })
                .collect();
            jobs.into_iter()
                .map(|j| j.join().expect("tree walker"))
                .collect()
        });
        parts.push(opened);
        parts
    }

    /// Bytes per file category at or below `under`.
    pub fn category_totals(&self, under: NodeId) -> Vec<(Category, u64)> {
        let mut totals = [0u64; Category::ALL.len()];
        if let NodeKind::File(c) = self.node(under).kind {
            totals[c as usize] += self.node(under).size;
        }
        let parts = self.par_walk(
            under,
            || [0u64; Category::ALL.len()],
            |t, id| {
                let s = &self.slots[id as usize];
                if let NodeKind::File(c) = s.kind {
                    t[c as usize] += s.size;
                }
            },
        );
        for part in parts {
            for (t, p) in totals.iter_mut().zip(part) {
                *t += p;
            }
        }
        let mut out: Vec<_> = Category::ALL
            .iter()
            .map(|&c| (c, totals[c as usize]))
            .filter(|&(_, s)| s > 0)
            .collect();
        out.sort_by_key(|&(_, s)| std::cmp::Reverse(s));
        out
    }

    /// RFC 4180 CSV of every attached node: path, kind, size, files, modified.
    pub fn to_csv(&self) -> String {
        let mut out = Vec::new();
        self.write_csv(self.root, &mut out)
            .expect("writing to memory");
        String::from_utf8(out).expect("names are UTF-8")
    }

    /// Writes `under` and everything below it as CSV (path, kind, size,
    /// files, modified), parents before children. Paths are built while
    /// walking down, so millions of rows stream out without a lookup each.
    pub fn write_csv(&self, under: NodeId, w: &mut impl std::io::Write) -> std::io::Result<()> {
        writeln!(w, "path,kind,size_bytes,files,modified_unix")?;
        let base = self.full_path(under);
        let sep = if self.root_path.contains('\\') && !self.root_path.contains('/') {
            '\\'
        } else {
            '/'
        };
        let base = base.strip_suffix(sep).unwrap_or(&base).to_string();
        // Each entry: node and how many names below `under` its path has.
        let mut stack = vec![(under, 0usize)];
        let mut parts: Vec<&str> = Vec::new();
        let mut path = String::new();
        while let Some((id, depth)) = stack.pop() {
            let n = self.node(id);
            parts.truncate(depth.saturating_sub(1));
            if depth > 0 {
                parts.push(n.name);
            }
            path.clear();
            path.push_str(&base);
            for p in &parts {
                path.push(sep);
                path.push_str(p);
            }
            if depth == 0 && path.is_empty() {
                path.push(sep);
            }
            let kind = match n.kind {
                NodeKind::Dir => "dir",
                NodeKind::File(_) => "file",
                NodeKind::Hidden => "hidden",
            };
            let modified = n.modified.map(|m| m.to_string()).unwrap_or_default();
            writeln!(
                w,
                "\"{}\",{kind},{},{},{modified}",
                path.replace('"', "\"\""),
                n.size,
                n.files
            )?;
            stack.extend(self.children(id).iter().rev().map(|&c| (c, depth + 1)));
        }
        Ok(())
    }
}

/// Start of a saved tree: format name and version.
const MAGIC: &[u8; 8] = b"SPRAWLT\x01";
/// Bytes per saved node.
const SLOT_BYTES: usize = 8 + 4 + 4 + 4 + 4 + 2 + 1 + 4 + 4;

impl Tree {
    /// The tree in a compact binary form, for saving a scan to disk.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(self.bytes_len());
        self.write_bytes(&mut b);
        debug_assert_eq!(b.len(), self.bytes_len());
        b
    }

    /// Length of [`Tree::to_bytes`].
    pub fn bytes_len(&self) -> usize {
        8 + 4
            + self.root_path.len()
            + 1
            + 4
            + 8
            + self.slots.len() * SLOT_BYTES
            + 8
            + self.names.len()
            + 8
            + self.kids.len() * 4
    }

    /// Appends [`Tree::to_bytes`] to `b` (a save writes its header first,
    /// and a whole disk's tree is hundreds of megabytes: one buffer, no copy).
    pub fn write_bytes(&self, b: &mut Vec<u8>) {
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&(self.root_path.len() as u32).to_le_bytes());
        b.extend_from_slice(self.root_path.as_bytes());
        b.push(self.on_disk as u8);
        b.extend_from_slice(&self.root.to_le_bytes());
        b.extend_from_slice(&(self.slots.len() as u64).to_le_bytes());
        // Fixed-size records written in place: millions of nodes save in a blink.
        let at = b.len();
        b.resize(at + self.slots.len() * SLOT_BYTES, 0);
        for (s, out) in self.slots.iter().zip(b[at..].chunks_exact_mut(SLOT_BYTES)) {
            out[0..8].copy_from_slice(&s.size.to_le_bytes());
            out[8..12].copy_from_slice(&s.files.to_le_bytes());
            out[12..16].copy_from_slice(&s.modified.to_le_bytes());
            out[16..20].copy_from_slice(&s.parent.to_le_bytes());
            out[20..24].copy_from_slice(&s.name_start.to_le_bytes());
            out[24..26].copy_from_slice(&s.name_len.to_le_bytes());
            out[26] = match s.kind {
                NodeKind::Dir => 0,
                NodeKind::Hidden => 1,
                NodeKind::File(c) => 2 + c as u8,
            };
            out[27..31].copy_from_slice(&s.child_start.to_le_bytes());
            out[31..35].copy_from_slice(&s.child_len.to_le_bytes());
        }
        b.extend_from_slice(&(self.names.len() as u64).to_le_bytes());
        b.extend_from_slice(self.names.as_bytes());
        b.extend_from_slice(&(self.kids.len() as u64).to_le_bytes());
        let at = b.len();
        b.resize(at + self.kids.len() * 4, 0);
        for (k, out) in self.kids.iter().zip(b[at..].chunks_exact_mut(4)) {
            out.copy_from_slice(&k.to_le_bytes());
        }
    }

    /// Reads a tree written by [`Tree::to_bytes`], checking every index so a
    /// damaged or foreign file is an error, never a panic later.
    pub fn from_bytes(b: &[u8]) -> Result<Tree, String> {
        let mut r = Reader { b, at: 0 };
        if r.take(8)? != MAGIC {
            return Err("not a saved Bytesprawl scan (or an older format)".into());
        }
        let len = r.u32()? as usize;
        let root_path = std::str::from_utf8(r.take(len)?)
            .map_err(|_| "bad root path")?
            .to_string();
        let on_disk = r.u8()? != 0;
        let root = r.u32()?;
        let n = r.count(SLOT_BYTES)?;
        let raw = r.take(n * SLOT_BYTES)?;
        let u32_at =
            |c: &[u8], at: usize| u32::from_le_bytes(c[at..at + 4].try_into().expect("4 bytes"));
        let mut slots = Vec::with_capacity(n);
        for c in raw.chunks_exact(SLOT_BYTES) {
            let kind = match c[26] {
                0 => NodeKind::Dir,
                1 => NodeKind::Hidden,
                k => NodeKind::File(*Category::ALL.get(k as usize - 2).ok_or("bad file type")?),
            };
            slots.push(Slot {
                size: u64::from_le_bytes(c[0..8].try_into().expect("8 bytes")),
                files: u32_at(c, 8),
                modified: u32_at(c, 12),
                parent: u32_at(c, 16),
                name_start: u32_at(c, 20),
                name_len: u16::from_le_bytes(c[24..26].try_into().expect("2 bytes")),
                kind,
                child_start: u32_at(c, 27),
                child_len: u32_at(c, 31),
            });
        }
        let names_len = r.count(1)?;
        let names = std::str::from_utf8(r.take(names_len)?)
            .map_err(|_| "bad names")?
            .to_string();
        let kid_count = r.count(4)?;
        let kids: Vec<NodeId> = r
            .take(kid_count * 4)?
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().expect("4 bytes")))
            .collect();
        if r.at != b.len() {
            return Err("trailing data".into());
        }
        if root as usize >= n {
            return Err("bad root".into());
        }
        for (i, s) in slots.iter().enumerate() {
            let names_ok = names
                .get(s.name_start as usize..s.name_start as usize + s.name_len as usize)
                .is_some();
            let kids_ok = (s.child_start as u64 + s.child_len as u64) <= kids.len() as u64;
            // Parents always have smaller ids, which also rules out cycles.
            let parent_ok = if i as u32 == root {
                s.parent == NONE
            } else {
                s.parent == NONE || (s.parent as usize) < i
            };
            if !names_ok || !kids_ok || !parent_ok {
                return Err(format!("bad node {i}"));
            }
        }
        if kids.iter().any(|&k| k as usize >= n) {
            return Err("bad child index".into());
        }
        // Every listed child must name this node as its parent (and so come
        // after it), and be listed only once: no node is reachable twice, and
        // walks can't loop. (A child listed twice in one folder, and that
        // folder's child listed twice, and so on, made walks take 2^depth steps.)
        let mut listed = vec![false; n];
        for (i, s) in slots.iter().enumerate() {
            let range = s.child_start as usize..(s.child_start + s.child_len) as usize;
            for &k in &kids[range] {
                if slots[k as usize].parent != i as u32 || listed[k as usize] {
                    return Err(format!("bad children of node {i}"));
                }
                listed[k as usize] = true;
            }
        }
        // Saved with detached nodes (a removed item, a rescanned folder's old contents).
        let detached = (0..n as u32)
            .filter(|&i| i != root && slots[i as usize].parent != NONE && !listed[i as usize])
            .collect();
        Ok(Tree {
            slots,
            names,
            kids,
            root,
            detached,
            root_path,
            on_disk,
        })
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or("file is cut short")?;
        let out = &self.b[self.at..end];
        self.at = end;
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }
    /// An element count, checked against the bytes left so a bad count can't
    /// make us allocate gigabytes.
    fn count(&mut self, elem: usize) -> Result<usize, String> {
        let n = self.u64()?;
        let left = (self.b.len() - self.at) as u64;
        if n.saturating_mul(elem as u64) > left {
            return Err("file is cut short".into());
        }
        Ok(n as usize)
    }
}

/// Incrementally builds a [`Tree`]; call [`TreeBuilder::finish`] to aggregate.
pub struct TreeBuilder {
    slots: Vec<Slot>,
    names: String,
    root_path: String,
    on_disk: bool,
    /// Directory lookup for [`TreeBuilder::add_path`]; made on first use.
    dir_index: Option<std::collections::HashMap<(NodeId, Box<str>), NodeId>>,
}

impl TreeBuilder {
    pub fn new(root_name: &str, root_path: impl Into<String>, on_disk: bool) -> Self {
        let mut b = Self {
            slots: Vec::new(),
            names: String::new(),
            root_path: root_path.into(),
            on_disk,
            dir_index: None,
        };
        b.push(NONE, root_name, 0, None, NodeKind::Dir);
        b
    }

    pub const ROOT: NodeId = 0;

    /// Reserve room for roughly `nodes` entries with `name_bytes` of names.
    pub fn reserve(&mut self, nodes: usize, name_bytes: usize) {
        self.slots.reserve(nodes);
        self.names.reserve(name_bytes);
    }

    pub fn add_dir(&mut self, parent: NodeId, name: &str, modified: Option<i64>) -> NodeId {
        self.push(parent, name, 0, modified, NodeKind::Dir)
    }

    pub fn add_file(
        &mut self,
        parent: NodeId,
        name: &str,
        size: u64,
        modified: Option<i64>,
    ) -> NodeId {
        self.push(
            parent,
            name,
            size,
            modified,
            NodeKind::File(Category::from_name(name)),
        )
    }

    pub fn add_hidden(&mut self, parent: NodeId, name: &str, size: u64) -> NodeId {
        self.push(parent, name, size, None, NodeKind::Hidden)
    }

    /// Find or create the directory `name` under `parent`.
    pub fn dir_child(&mut self, parent: NodeId, name: &str) -> NodeId {
        let key = (parent, Box::<str>::from(name));
        if let Some(&id) = self.dir_index.as_ref().and_then(|d| d.get(&key)) {
            return id;
        }
        let id = self.add_dir(parent, name, None);
        self.dir_index.get_or_insert_default().insert(key, id);
        id
    }

    /// Adds a file at a `/`-separated path relative to the root, creating
    /// directories as needed.
    pub fn add_path(&mut self, rel_path: &str, size: u64, modified: Option<i64>) {
        let mut parts: Vec<&str> = rel_path
            .split(['/', '\\'])
            .filter(|p| !p.is_empty())
            .collect();
        let Some(file) = parts.pop() else { return };
        let mut cur = Self::ROOT;
        for p in parts {
            cur = self.dir_child(cur, p);
        }
        self.add_file(cur, file, size, modified);
    }

    fn push(
        &mut self,
        parent: NodeId,
        name: &str,
        size: u64,
        modified: Option<i64>,
        kind: NodeKind,
    ) -> NodeId {
        let id = self.slots.len() as NodeId;
        // Names longer than u16::MAX bytes don't exist on real filesystems; clip safely.
        let mut len = name.len().min(u16::MAX as usize);
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        let name_start = self.names.len() as u32;
        self.names.push_str(&name[..len]);
        self.slots.push(Slot {
            size,
            files: u32::from(matches!(kind, NodeKind::File(_))),
            modified: modified.map_or(0, |m| m.clamp(1, u32::MAX as i64) as u32),
            parent,
            name_start,
            name_len: len as u16,
            kind,
            child_start: 0,
            child_len: 0,
        });
        id
    }

    pub fn finish(mut self) -> Tree {
        let n = self.slots.len();
        // Files without an extension get their type from where they live
        // (inside an app bundle, a git store, a cache…). Parents always have
        // smaller ids than children, so one forward pass propagates hints.
        let mut hint: Vec<Option<Category>> = vec![None; n];
        for i in 0..n {
            let s = self.slots[i];
            let name =
                &self.names[s.name_start as usize..s.name_start as usize + s.name_len as usize];
            let inherited = if s.parent == NONE {
                None
            } else {
                hint[s.parent as usize]
            };
            match s.kind {
                NodeKind::Dir => hint[i] = Category::from_folder(name).or(inherited),
                NodeKind::File(Category::Other) => {
                    if let Some(c) = inherited {
                        self.slots[i].kind = NodeKind::File(c);
                    }
                }
                _ => {}
            }
        }
        drop(hint);

        // Aggregate bottom-up with a reverse sweep (children have larger ids).
        for i in (1..n).rev() {
            let s = self.slots[i];
            let p = &mut self.slots[s.parent as usize];
            if p.kind == NodeKind::Dir {
                p.size += s.size;
                p.files += s.files;
                p.modified = p.modified.max(s.modified);
            }
        }

        // Lay out every directory's children contiguously (counting sort by parent).
        let mut counts = vec![0u32; n];
        for s in &self.slots[1..] {
            counts[s.parent as usize] += 1;
        }
        let mut start = 0u32;
        for (i, c) in counts.iter().enumerate() {
            self.slots[i].child_start = start;
            start += c;
        }
        let mut kids = vec![0 as NodeId; n.saturating_sub(1)];
        for i in 1..n {
            let p = self.slots[i].parent as usize;
            let pos = self.slots[p].child_start + self.slots[p].child_len;
            kids[pos as usize] = i as NodeId;
            self.slots[p].child_len += 1;
        }

        let mut tree = Tree {
            slots: self.slots,
            names: self.names,
            kids,
            root: 0,
            detached: HashSet::new(),
            root_path: self.root_path,
            on_disk: self.on_disk,
        };
        tree.slots.shrink_to_fit();
        tree.names.shrink_to_fit();
        for i in 0..n {
            if tree.slots[i].child_len > 1 {
                tree.sort_children(i as NodeId);
            }
        }
        tree
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Tree {
        let mut b = TreeBuilder::new("root", "/r", true);
        b.add_path("a/big.mov", 500, Some(10));
        b.add_path("a/small.txt", 5, Some(20));
        b.add_path("b/c/song.mp3", 100, Some(5));
        b.add_path("top.zip", 50, None);
        b.finish()
    }

    #[test]
    fn replace_subtree_swaps_contents_and_updates_ancestors() {
        let mut t = sample();
        let b = t
            .children(t.root())
            .iter()
            .copied()
            .find(|&c| t.node(c).name == "b")
            .unwrap();
        let c = t.children(b)[0];
        let mut fresh = TreeBuilder::new("c", "/r/b/c", true);
        fresh.add_path("song.mp3", 100, Some(5));
        fresh.add_path("new/video.mp4", 900, Some(30));
        let delta = t.replace_subtree(c, fresh.finish());
        assert_eq!(delta, 900);
        assert_eq!(t.node(c).size, 1000);
        assert_eq!(t.node(c).files, 2);
        assert_eq!(t.node(b).size, 1000);
        assert_eq!(t.node(t.root()).size, 1555);
        assert_eq!(t.node(t.root()).files, 5);
        assert_eq!(t.node(t.root()).modified, Some(30));
        // b grew past a, so the root's children are re-sorted.
        assert_eq!(t.node(t.children(t.root())[0]).name, "b");
        let video = t.search(t.root(), "video", 10)[0];
        assert_eq!(t.full_path(video), "/r/b/c/new/video.mp4");
        assert!(t.is_attached(video));
        assert!(
            t.lineage(video).iter().all(|&a| a <= video),
            "parents keep smaller ids"
        );

        // Shrinking works too, and the old contents are gone.
        let empty = TreeBuilder::new("c", "/r/b/c", true).finish();
        assert_eq!(t.replace_subtree(c, empty), -1000);
        assert_eq!(t.node(t.root()).size, 555);
        assert_eq!(t.node(t.root()).files, 3);
        assert!(!t.is_attached(video));
        assert!(t.search(t.root(), "song", 10).is_empty());
    }

    #[test]
    fn compacting_drops_detached_nodes_only() {
        let mut t = sample();
        let a = t.children(t.root())[0];
        t.remove(t.children(a)[1]);
        let b = t
            .children(t.root())
            .iter()
            .copied()
            .find(|&c| t.node(c).name == "b")
            .unwrap();
        let mut fresh = TreeBuilder::new("b", "/r/b", true);
        fresh.add_path("c/song.mp3", 100, Some(5));
        fresh.add_path("d/new.bin", 7, None);
        t.replace_subtree(b, fresh.finish());
        let live = t.attached_len();
        assert!(live < t.len());
        let c = t.compacted();
        assert_eq!(c.len(), live);
        assert_eq!(c.attached_len(), live);
        let paths = |t: &Tree| {
            let mut v: Vec<(String, u64)> = (0..t.len() as u32)
                .filter(|&i| t.is_attached(i))
                .map(|i| (t.full_path(i), t.node(i).size))
                .collect();
            v.sort();
            v
        };
        assert_eq!(paths(&c), paths(&t));
        assert!(
            (0..c.len() as u32).all(|i| c.node(i).parent.is_none_or(|p| p < i)),
            "parents first"
        );
        assert_eq!(
            Tree::from_bytes(&c.to_bytes()).unwrap().attached_len(),
            live
        );
    }

    /// Flipping bytes anywhere in a saved tree gives an error or a tree whose
    /// walks terminate, never a panic or a hang.
    #[test]
    fn damaged_saved_trees_never_panic_or_loop() {
        let mut b = TreeBuilder::new("root", "/r", true);
        for i in 0..40 {
            b.add_path(
                &format!("d{}/e{}/f{i}.bin", i % 5, i % 3),
                100 + i,
                Some(i as i64),
            );
        }
        let good = b.finish().to_bytes();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..3_000 {
            let mut bad = good.clone();
            for _ in 0..1 + next() % 3 {
                let at = (next() % bad.len() as u64) as usize;
                bad[at] ^= 1 << (next() % 8);
            }
            if let Ok(t) = Tree::from_bytes(&bad) {
                // Walks finish: every node is reached at most once.
                assert!(t.attached_len() <= t.len());
                let _ = t.search(t.root(), "f", 10);
                let _ = t.largest_files(t.root(), 5);
                let _ = t.compacted();
                for id in 0..t.len() as u32 {
                    let _ = t.full_path(id);
                }
            }
        }
    }

    #[test]
    fn saved_trees_round_trip() {
        let mut t = sample();
        let a = t.children(t.root())[0];
        t.remove(t.children(a)[1]);
        t.set_root_name("Disk");
        let b = t.to_bytes();
        let back = Tree::from_bytes(&b).unwrap();
        assert_eq!(back.to_bytes(), b);
        assert_eq!(back.node(back.root()).size, t.node(t.root()).size);
        assert_eq!(back.node(back.root()).name, "Disk");
        assert_eq!(back.root_path, "/r");
        assert!(back.on_disk);
        let mov = back.search(back.root(), "big.mov", 1)[0];
        assert_eq!(back.node(mov).kind, NodeKind::File(Category::Video));
        assert_eq!(back.full_path(mov), "/r/a/big.mov");
        assert!(
            back.search(back.root(), "small", 1).is_empty(),
            "removed nodes stay removed"
        );

        // Damaged files are errors, never panics.
        for cut in [0, 7, 8, 20, b.len() / 2, b.len() - 1] {
            assert!(Tree::from_bytes(&b[..cut]).is_err(), "cut at {cut}");
        }
        let mut bad = b.clone();
        bad.push(0);
        assert!(Tree::from_bytes(&bad).is_err());
        let mut bad = b.clone();
        let last = bad.len() - 4;
        bad[last..].copy_from_slice(&999u32.to_le_bytes());
        assert!(Tree::from_bytes(&bad).is_err(), "child index out of range");
    }

    #[test]
    fn aggregates_sizes_and_sorts() {
        let t = sample();
        let root = t.node(t.root());
        assert_eq!(root.size, 655);
        assert_eq!(root.files, 4);
        assert_eq!(root.modified, Some(20));
        let names: Vec<_> = t
            .children(t.root())
            .iter()
            .map(|&c| t.node(c).name)
            .collect();
        assert_eq!(names, ["a", "b", "top.zip"]);
    }

    #[test]
    fn remove_updates_ancestors_and_order() {
        let mut t = sample();
        let a = t.children(t.root())[0];
        let big = t.children(a)[0];
        assert_eq!(t.remove(big), 500);
        assert_eq!(t.node(t.root()).size, 155);
        assert!(!t.is_attached(big));
        let names: Vec<_> = t
            .children(t.root())
            .iter()
            .map(|&c| t.node(c).name)
            .collect();
        assert_eq!(names, ["b", "top.zip", "a"]);
    }

    #[test]
    fn largest_files_and_search() {
        let t = sample();
        let top: Vec<_> = t
            .largest_files(t.root(), 2)
            .iter()
            .map(|&c| t.node(c).size)
            .collect();
        assert_eq!(top, [500, 100]);
        let hits = t.search(t.root(), "SONG", 10);
        assert_eq!(t.full_path(hits[0]), "/r/b/c/song.mp3");
    }

    #[test]
    fn csv_quotes_paths() {
        let mut b = TreeBuilder::new("r", "/r", true);
        b.add_path("we\"ird.txt", 1, None);
        let csv = b.finish().to_csv();
        assert!(csv.contains("\"/r/we\"\"ird.txt\",file,1,1,"));
    }

    /// Streamed paths match full_path for every row, from the root or a folder.
    #[test]
    fn csv_paths_match_full_paths() {
        let t = sample();
        for under in [t.root(), t.children(t.root())[0]] {
            let mut out = Vec::new();
            t.write_csv(under, &mut out).unwrap();
            let text = String::from_utf8(out).unwrap();
            let mut rows: Vec<&str> = text
                .lines()
                .skip(1)
                .map(|l| l.split('"').nth(1).unwrap())
                .collect();
            let mut want = vec![t.full_path(under)];
            let mut stack = vec![under];
            while let Some(id) = stack.pop() {
                for &c in t.children(id) {
                    want.push(t.full_path(c));
                    stack.push(c);
                }
            }
            rows.sort();
            want.sort();
            assert_eq!(rows, want);
        }
        let mut b = TreeBuilder::new("C:", "C:\\", true);
        b.add_path("Users/me.txt", 1, None);
        let csv = b.finish().to_csv();
        assert!(csv.contains("\"C:\\Users\\me.txt\""), "{csv}");
    }

    #[test]
    fn extensionless_files_inherit_folder_type() {
        let mut b = TreeBuilder::new("r", "/r", true);
        b.add_path("Foo.app/Contents/MacOS/Foo", 10, None);
        b.add_path("repo/.git/objects/ab/cdef0123", 10, None);
        b.add_path("README", 10, None);
        let t = b.finish();
        let kind = |p: &str| {
            let mut cur = t.root();
            for part in p.split('/') {
                cur = *t
                    .children(cur)
                    .iter()
                    .find(|&&c| t.node(c).name == part)
                    .unwrap();
            }
            t.node(cur).kind
        };
        assert_eq!(
            kind("Foo.app/Contents/MacOS/Foo"),
            NodeKind::File(Category::App)
        );
        assert_eq!(
            kind("repo/.git/objects/ab/cdef0123"),
            NodeKind::File(Category::Code)
        );
        assert_eq!(kind("README"), NodeKind::File(Category::Other));
    }

    #[test]
    fn rename_root_keeps_path() {
        let mut t = sample();
        t.set_root_name("Macintosh HD");
        assert_eq!(t.node(t.root()).name, "Macintosh HD");
        assert_eq!(t.full_path(t.children(t.root())[2]), "/r/top.zip");
    }

    /// The old `is_attached`: every step up checks the parent's child list.
    fn attached_by_search(t: &Tree, mut id: NodeId) -> bool {
        loop {
            if id == t.root() {
                return true;
            }
            let Some(p) = t.node(id).parent else {
                return false;
            };
            if !t.children(p).contains(&id) {
                return false;
            }
            id = p;
        }
    }

    #[test]
    fn attachment_survives_removes_rescans_and_saving() {
        let mut b = TreeBuilder::new("r", "/r", true);
        for i in 0..40u64 {
            b.add_path(&format!("d{}/e{}/f{i}", i % 3, i % 5), 10 + i, None);
        }
        let mut t = b.finish();
        let check = |t: &Tree| {
            for id in 0..t.len() as NodeId {
                assert_eq!(t.is_attached(id), attached_by_search(t, id), "node {id}");
            }
            let reachable = (0..t.len() as NodeId)
                .filter(|&i| attached_by_search(t, i))
                .count();
            assert_eq!(t.attached_len(), reachable);
        };
        check(&t);
        let d0 = t.search(t.root(), "d0", 1)[0];
        let e1 = t.children(d0)[0];
        let f = t.children(t.children(t.root())[1])[0];
        t.remove(f);
        t.remove(t.children(e1)[0]);
        check(&t);
        let mut sub = TreeBuilder::new("d0", "/r/d0", true);
        sub.add_path("new/x", 7, None);
        t.replace_subtree(d0, sub.finish());
        check(&t);
        let back = Tree::from_bytes(&t.to_bytes()).unwrap();
        check(&back);
        assert_eq!(t.to_bytes().len(), t.bytes_len());
        assert!(!back.is_attached(e1));
        check(&back.compacted());
    }

    /// A tree big enough for the walks to split over threads.
    fn wide_tree() -> Tree {
        let mut b = TreeBuilder::new("r", "/r", true);
        let exts = ["mov", "txt", "dmg", "rs", ""];
        let cache = b.dir_child(TreeBuilder::ROOT, "cache");
        for i in 0..120_000u64 {
            b.add_file(
                cache,
                &format!("c{i}.{}", exts[i as usize % 5]),
                4096 * (1 + i % 7),
                Some(1_000_000 + i as i64),
            );
        }
        for i in 0..150_000u64 {
            b.add_path(
                &format!(
                    "p{}/node_modules/m{}/Downloads/f{i}.{}",
                    i % 7,
                    i % 11,
                    exts[i as usize % 5]
                ),
                (i * 7919) % 100_000,
                Some(1_000 + (i % 1000) as i64),
            );
        }
        b.finish()
    }

    #[test]
    fn walks_on_many_threads_match_one_thread() {
        let t = wide_tree();
        let q = crate::query::Query::parse("c1 *.mov", 0);
        let under = [t.root(), t.children(t.root())[0], t.children(t.root())[1]];
        let run = |n: usize| {
            THREADS.with(|c| c.set(n));
            under
                .iter()
                .map(|&u| {
                    (
                        t.search_query(u, &q, 300),
                        t.search(u, "f1", 50),
                        t.category_totals(u),
                        t.largest_files(u, 60),
                        crate::suggest::suggestions(&t, u, 1_800_000_000)
                            .into_iter()
                            .map(|s| (s.idea, s.items, s.size, s.unticked))
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let one = run(1);
        for n in [4, 7] {
            let many = run(n);
            for (u, (a, b)) in one.iter().zip(&many).enumerate() {
                assert!(a.0 == b.0, "search, {n} threads, under #{u}");
                assert!(a.1 == b.1, "name search, {n} threads, under #{u}");
                assert!(a.2 == b.2, "types, {n} threads, under #{u}");
                assert!(a.3 == b.3, "largest, {n} threads, under #{u}");
                assert!(a.4 == b.4, "cleanup, {n} threads, under #{u}");
            }
        }
        THREADS.with(|c| c.set(4));
        // And against plain definitions.
        let all: Vec<NodeId> = (1..t.len() as NodeId).collect();
        let mut files: Vec<NodeId> = all
            .iter()
            .copied()
            .filter(|&i| !t.node(i).is_dir())
            .collect();
        files.sort_by_key(|&i| (std::cmp::Reverse(t.node(i).size), i));
        assert_eq!(one[0].3, files[..60]);
        let mut hits: Vec<NodeId> = all.iter().copied().filter(|&i| q.matches(&t, i)).collect();
        hits.sort_by_key(|&i| (std::cmp::Reverse(t.node(i).size), i));
        hits.truncate(300);
        assert_eq!(one[0].0, hits);
        let total: u64 = one[0].2.iter().map(|c| c.1).sum();
        assert_eq!(total, t.node(t.root()).size);
    }

    #[test]
    fn full_paths_match_full_path() {
        let t = wide_tree();
        let ids: Vec<NodeId> = (0..t.len() as NodeId).rev().step_by(3).collect();
        let paths = t.full_paths(&ids);
        for (&id, p) in ids.iter().zip(&paths) {
            assert_eq!(*p, t.full_path(id));
        }
        let mut b = TreeBuilder::new("C:", "C:\\", true);
        b.add_path("Users/a b/x.txt", 1, None);
        let w = b.finish();
        let ids: Vec<NodeId> = (0..w.len() as NodeId).collect();
        assert_eq!(w.full_path(ids[3]), "C:\\Users\\a b\\x.txt");
        for (&id, p) in ids.iter().zip(w.full_paths(&ids)) {
            assert_eq!(p, w.full_path(id));
        }
    }

    #[test]
    fn nodes_stay_small() {
        assert!(std::mem::size_of::<Slot>() <= 40);
    }
}
