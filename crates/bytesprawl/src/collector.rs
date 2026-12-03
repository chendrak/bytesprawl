//! The tray where items are gathered before being moved to the Trash.

use crate::report::Report;
use sprawl_core::{NodeId, NodeKind};

#[derive(Default)]
pub struct Collector {
    pub items: Vec<NodeId>,
    /// Open review dialog: one "include" checkbox per item, in `items` order.
    pub review: Option<Vec<bool>>,
    /// Set when the review was confirmed; the app performs the move next.
    pub confirmed: bool,
    /// Shown instead of the tray's contents while items are being moved.
    pub busy: Option<String>,
}

pub enum CollectError {
    Protected(String),
    Hidden,
    Root,
}

impl CollectError {
    pub fn message(&self) -> String {
        match self {
            CollectError::Protected(p) => {
                format!("“{p}” belongs to the operating system and can't be removed.")
            }
            CollectError::Hidden => "Hidden space isn't made of files you can remove.".into(),
            CollectError::Root => "You can't collect the whole scan.".into(),
        }
    }
}

/// Paths the OS needs. Collecting them is refused outright.
const PROTECTED: &[&str] = &[
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    "/private/var/vm",
    "/private/var/db",
    "/Library/Apple",
    "/etc",
    "/boot",
    "/lib",
    "/lib64",
    "/proc",
    "/sys",
    "/dev",
    "C:\\Windows",
    "C:\\Program Files\\WindowsApps",
];

impl Collector {
    pub fn total(&self, report: &Report) -> u64 {
        self.items.iter().map(|&id| report.tree.node(id).size).sum()
    }

    /// Whether `id` may be collected at all.
    fn check(report: &Report, id: NodeId) -> Result<(), CollectError> {
        let tree = &report.tree;
        if id == tree.root() {
            return Err(CollectError::Root);
        }
        if tree.node(id).kind == NodeKind::Hidden {
            return Err(CollectError::Hidden);
        }
        if tree.on_disk {
            let path = tree.full_path(id);
            if PROTECTED.iter().any(|p| {
                path == *p
                    || path.starts_with(&format!("{p}/"))
                    || path.starts_with(&format!("{p}\\"))
            }) {
                return Err(CollectError::Protected(path));
            }
        }
        Ok(())
    }

    /// Adds many items at once (a cleanup idea) in one pass: an item under
    /// another collected one is dropped, as with [`Collector::add`]. Returns
    /// the refusals.
    pub fn add_many(&mut self, report: &Report, ids: &[NodeId]) -> Vec<CollectError> {
        let tree = &report.tree;
        let mut refused = Vec::new();
        let mut all: std::collections::HashSet<NodeId> = self.items.iter().copied().collect();
        let mut order = self.items.clone();
        for &id in ids {
            match Self::check(report, id) {
                Err(e) => refused.push(e),
                Ok(()) if all.insert(id) => order.push(id),
                Ok(()) => {}
            }
        }
        let under_another = |mut id: NodeId| {
            while let Some(p) = tree.node(id).parent {
                if all.contains(&p) {
                    return true;
                }
                id = p;
            }
            false
        };
        self.items = order.into_iter().filter(|&id| !under_another(id)).collect();
        self.review = None;
        refused
    }

    pub fn add(&mut self, report: &Report, id: NodeId) -> Result<(), CollectError> {
        let tree = &report.tree;
        Self::check(report, id)?;
        // Already covered by a collected ancestor: nothing to do.
        if self
            .items
            .iter()
            .any(|&c| c == id || tree.is_ancestor(c, id))
        {
            return Ok(());
        }
        // A collected folder absorbs any of its descendants already in the tray.
        self.items.retain(|&c| !tree.is_ancestor(id, c));
        self.items.push(id);
        self.review = None;
        Ok(())
    }

    pub fn prune(&mut self, report: &Report) {
        self.items.retain(|&id| report.tree.is_attached(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sprawl_core::TreeBuilder;

    #[test]
    fn adding_many_matches_adding_one_by_one() {
        let mut b = TreeBuilder::new("r", "/r", false);
        for p in ["a/x/1", "a/x/2", "a/y/3", "b/4", "c/5"] {
            b.add_path(p, 10, None);
        }
        let report = Report::new(b.finish(), None);
        let f = |p: &str| report.find(p).unwrap();
        // Already collected: a/x/1 (will be absorbed by a), and b.
        let start = vec![f("a/x/1"), f("b")];
        let batch = [
            f("a"),
            f("a/y/3"),
            f("b/4"),
            f("c/5"),
            f("c/5"),
            report.tree.root(),
        ];

        let mut one = Collector {
            items: start.clone(),
            ..Default::default()
        };
        let mut refused_one = 0;
        for &id in &batch {
            refused_one += one.add(&report, id).is_err() as usize;
        }
        let mut many = Collector {
            items: start,
            ..Default::default()
        };
        let refused_many = many.add_many(&report, &batch).len();

        let sorted = |c: &Collector| {
            let mut v = c.items.clone();
            v.sort();
            v
        };
        assert_eq!(sorted(&many), sorted(&one));
        assert_eq!(sorted(&many), {
            let mut v = vec![f("a"), f("b"), f("c/5")];
            v.sort();
            v
        });
        assert_eq!((refused_many, refused_one), (1, 1), "the root is refused");
    }

    /// What the Trash step relies on, over random trees and random sequences
    /// of add / add_many / uncollect / delete-and-prune: items are attached,
    /// never the root or hidden space, never listed twice and never inside one
    /// another (so the total counts each byte once and a folder isn't trashed
    /// after its parent), and everything accepted is covered by an item.
    #[test]
    fn items_never_nest_and_cover_what_was_added() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        for _ in 0..2_000 {
            let mut b = TreeBuilder::new("r", "/r", false);
            let mut dirs = vec![TreeBuilder::ROOT];
            for i in 0..2 + next(25) {
                let p = dirs[next(dirs.len())];
                match next(4) {
                    0 | 1 => dirs.push(b.add_dir(p, &format!("d{i}"), None)),
                    2 => {
                        b.add_file(p, &format!("f{i}"), next(100) as u64, None);
                    }
                    _ => {
                        b.add_hidden(p, &format!("h{i}"), next(100) as u64);
                    }
                }
            }
            let mut report = Report::new(b.finish(), None);
            let mut c = Collector::default();
            let mut accepted: Vec<NodeId> = Vec::new();
            for _ in 0..next(12) {
                let live: Vec<NodeId> = (0..report.tree.len() as NodeId)
                    .filter(|&id| report.tree.is_attached(id))
                    .collect();
                let pick = |k: usize| live[k % live.len()];
                match next(5) {
                    0 | 1 => {
                        let id = pick(next(1000));
                        if c.add(&report, id).is_ok() {
                            accepted.push(id);
                        }
                    }
                    2 => {
                        let ids: Vec<NodeId> = (0..next(6)).map(|_| pick(next(1000))).collect();
                        let refused = c.add_many(&report, &ids).len();
                        let ok: Vec<NodeId> = ids
                            .iter()
                            .copied()
                            .filter(|&id| Collector::check(&report, id).is_ok())
                            .collect();
                        assert_eq!(refused, ids.len() - ok.len());
                        accepted.extend(ok);
                    }
                    3 if !c.items.is_empty() => {
                        let id = c.items[next(c.items.len())];
                        c.items.retain(|&x| x != id);
                        accepted.clear(); // an uncollect uncovers what it absorbed
                    }
                    _ => {
                        let id = pick(next(1000));
                        report.remove(&[id]);
                        c.prune(&report);
                        accepted.retain(|&a| report.tree.is_attached(a));
                    }
                }
                let t = &report.tree;
                for (i, &a) in c.items.iter().enumerate() {
                    assert!(t.is_attached(a));
                    assert!(a != t.root() && t.node(a).kind != NodeKind::Hidden);
                    for &b in &c.items[i + 1..] {
                        assert!(a != b, "listed twice");
                        assert!(!t.is_ancestor(a, b) && !t.is_ancestor(b, a), "nested items");
                    }
                }
                for &a in &accepted {
                    assert!(
                        c.items.iter().any(|&i| i == a || t.is_ancestor(i, a)),
                        "{} was collected but isn't covered",
                        t.rel_path(a)
                    );
                }
            }
        }
    }
}
