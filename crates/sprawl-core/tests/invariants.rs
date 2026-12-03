//! Invariants the rest of Bytesprawl relies on without saying so, checked over
//! generated inputs. Each test names the assumption it checks; the bounded
//! proofs of the same assumptions live in `src/proofs.rs` (run with `cargo kani`).
//!
//! Tests for specific past bug fixes are in `tests/regressions.rs`.

use sprawl_core::layout::{self, Rect, Segment, SunburstParams, TreemapParams};
use sprawl_core::query::Query;
use sprawl_core::tree::{NodeId, NodeKind, Tree, TreeBuilder};
use proptest::prelude::*;
use std::collections::HashMap;

// ------------------------------------------------------------------ trees

const NAMES: &[&str] = &[
    "a",
    "b",
    "big.mov",
    "notes.txt",
    "song.mp3",
    "node_modules",
    "Caches",
    "Library",
    "Foo.app",
    "Downloads",
    "README",
    "x.dmg",
    "ΟΔΟΣ",
    "Straße",
];

/// One entry added to a tree: which existing folder it goes in (an index
/// into the folders made so far), its name, and what it is.
#[derive(Clone, Debug)]
enum Add {
    Dir {
        parent: usize,
        name: usize,
    },
    File {
        parent: usize,
        name: usize,
        size: u64,
        modified: u32,
    },
    Hidden {
        parent: usize,
        name: usize,
        size: u64,
    },
}

fn add() -> impl Strategy<Value = Add> {
    let name = 0..NAMES.len();
    // Mostly small sizes so ties and zero-size entries happen, some huge.
    let size = prop_oneof![0u64..4, 0u64..10_000, 0u64..(1u64 << 50)];
    prop_oneof![
        (any::<usize>(), name.clone()).prop_map(|(parent, name)| Add::Dir { parent, name }),
        (
            any::<usize>(),
            name.clone(),
            size.clone(),
            0u32..2_000_000_000
        )
            .prop_map(|(parent, name, size, modified)| Add::File {
                parent,
                name,
                size,
                modified
            }),
        (any::<usize>(), name, size).prop_map(|(parent, name, size)| Add::Hidden {
            parent,
            name,
            size
        }),
    ]
}

fn build(root_path: &str, adds: &[Add]) -> Tree {
    let mut b = TreeBuilder::new("root", root_path, true);
    let mut dirs = vec![TreeBuilder::ROOT];
    for a in adds {
        match *a {
            Add::Dir { parent, name } => {
                let p = dirs[parent % dirs.len()];
                dirs.push(b.add_dir(p, NAMES[name], None));
            }
            Add::File {
                parent,
                name,
                size,
                modified,
            } => {
                let p = dirs[parent % dirs.len()];
                b.add_file(
                    p,
                    NAMES[name],
                    size,
                    (modified > 0).then_some(modified as i64),
                );
            }
            Add::Hidden { parent, name, size } => {
                let p = dirs[parent % dirs.len()];
                b.add_hidden(p, NAMES[name], size);
            }
        }
    }
    b.finish()
}

fn tree() -> impl Strategy<Value = Tree> {
    prop::collection::vec(add(), 0..40).prop_map(|a| build("/r", &a))
}

/// Attached nodes, each once, parents first. Panics if a walk would reach a
/// node twice (the tree isn't a tree) or exceed `len()` steps.
fn attached(t: &Tree) -> Vec<NodeId> {
    let mut seen = vec![false; t.len()];
    let mut out = vec![t.root()];
    seen[t.root() as usize] = true;
    let mut i = 0;
    while i < out.len() {
        for &c in t.children(out[i]) {
            assert!(!seen[c as usize], "node {c} is reachable twice");
            seen[c as usize] = true;
            out.push(c);
        }
        i += 1;
    }
    out
}

/// What every view assumes about a tree:
/// - a folder's size and file count are the sums of its children's;
/// - children are sorted largest first (layouts stop at the first small one);
/// - every child names its parent, and parents have smaller ids;
/// - only folders have children, and a folder's time is at least its children's.
fn check_tree(t: &Tree) {
    for id in attached(t) {
        let n = t.node(id);
        let kids = t.children(id);
        match n.kind {
            NodeKind::Dir => {
                let size: u64 = kids.iter().map(|&c| t.node(c).size).sum();
                let files: u64 = kids.iter().map(|&c| t.node(c).files).sum();
                assert_eq!(n.size, size, "size of {}", t.rel_path(id));
                assert_eq!(n.files, files, "file count of {}", t.rel_path(id));
                for &c in kids {
                    assert!(
                        n.modified >= t.node(c).modified,
                        "{} is older than its child",
                        t.rel_path(id)
                    );
                }
            }
            NodeKind::File(_) => {
                assert!(kids.is_empty());
                assert_eq!(n.files, 1);
            }
            NodeKind::Hidden => {
                assert!(kids.is_empty());
                assert_eq!(n.files, 0);
            }
        }
        assert!(
            kids.windows(2)
                .all(|w| t.node(w[0]).size >= t.node(w[1]).size),
            "children of {} out of order",
            t.rel_path(id)
        );
        for &c in kids {
            assert_eq!(t.node(c).parent, Some(id));
            assert!(c > id, "child {c} has a smaller id than its parent {id}");
            assert!(t.is_attached(c));
        }
    }
}

/// Attached nodes by path, with size and kind: what a user can see.
fn snapshot(t: &Tree) -> Vec<(String, u64, u64, Option<i64>, NodeKind)> {
    let mut v: Vec<_> = attached(t)
        .into_iter()
        .map(|id| {
            let n = t.node(id);
            (t.rel_path(id), n.size, n.files, n.modified, n.kind)
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    v
}

#[derive(Clone, Debug)]
enum Op {
    Remove(usize),
    Shrink(usize, u64),
    Replace(usize, Vec<Add>),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        any::<usize>().prop_map(Op::Remove),
        (any::<usize>(), any::<u64>()).prop_map(|(i, by)| Op::Shrink(i, by)),
        (any::<usize>(), prop::collection::vec(add(), 0..10)).prop_map(|(i, a)| Op::Replace(i, a)),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    /// Every edit keeps the tree consistent, and reports exactly what it
    /// changed at the root.
    #[test]
    fn edits_keep_sizes_summed_and_children_sorted(t in tree(), ops in prop::collection::vec(op(), 0..12)) {
        let mut t = t;
        check_tree(&t);
        for op in ops {
            let live = attached(&t);
            let before = t.node(t.root()).size;
            match op {
                Op::Remove(i) => {
                    let id = live[i % live.len()];
                    let size = t.node(id).size;
                    let got = t.remove(id);
                    if id == t.root() {
                        prop_assert_eq!(got, 0);
                    } else {
                        prop_assert_eq!(got, size);
                        prop_assert!(!t.is_attached(id));
                    }
                    prop_assert_eq!(t.node(t.root()).size, before - got);
                }
                Op::Shrink(i, by) => {
                    let id = live[i % live.len()];
                    let got = t.shrink(id, by);
                    prop_assert!(got <= by);
                    prop_assert_eq!(t.node(t.root()).size, before - got);
                }
                Op::Replace(i, adds) => {
                    let id = live[i % live.len()];
                    let path = t.full_path(id);
                    let sub = build(&path, &adds);
                    let want = t.node(id).is_dir().then(|| sub.node(sub.root()).size);
                    let delta = t.replace_subtree(id, sub);
                    if let Some(size) = want {
                        prop_assert_eq!(t.node(id).size, size);
                    }
                    prop_assert_eq!(t.node(t.root()).size as i64, before as i64 + delta);
                }
            }
            check_tree(&t);
        }
        // Compacting and saving keep exactly what's visible.
        let c = t.compacted();
        check_tree(&c);
        prop_assert_eq!(c.len(), attached(&t).len());
        prop_assert_eq!(snapshot(&c), snapshot(&t));
        let back = Tree::from_bytes(&t.to_bytes()).expect("own output loads");
        prop_assert_eq!(back.to_bytes(), t.to_bytes());
        check_tree(&back);
    }

    /// `full_path` is `root_path` joined with every name below the root, with
    /// the root's own separator, so the Trash gets the path that was shown.
    #[test]
    fn full_path_joins_lineage(adds in prop::collection::vec(add(), 0..30),
                               root in prop::sample::select(vec!["/", "/r", "/r/", "C:\\", "C:\\Users\\me", "/Volumes/USB"])) {
        let t = build(root, &adds);
        let sep = if root.contains('\\') { '\\' } else { '/' };
        for id in attached(&t) {
            let mut want = root.trim_end_matches(sep).to_string();
            for &a in &t.lineage(id)[1..] {
                want.push(sep);
                want.push_str(t.node(a).name);
            }
            if want.is_empty() || (id == t.root()) {
                want = root.to_string();
            }
            prop_assert_eq!(t.full_path(id), want);
        }
    }

    /// `largest_files` (which prunes by folder size) agrees with a full sort.
    #[test]
    fn largest_files_matches_a_full_sort(t in tree(), limit in 0usize..8) {
        let mut files: Vec<u64> = attached(&t)
            .into_iter()
            .filter(|&id| matches!(t.node(id).kind, NodeKind::File(_)))
            .map(|id| t.node(id).size)
            .collect();
        files.sort_unstable_by(|a, b| b.cmp(a));
        files.truncate(limit);
        let got: Vec<u64> = t.largest_files(t.root(), limit).iter().map(|&id| t.node(id).size).collect();
        prop_assert_eq!(got, files);
    }
}

// ------------------------------------------------------------ saved trees

/// A saved tree written field by field, so tests can build ones the app
/// would never write. Mirrors `Tree::to_bytes`.
struct Raw {
    root: u32,
    /// size, files, parent, kind byte, child_start, child_len
    slots: Vec<(u64, u32, u32, u8, u32, u32)>,
    kids: Vec<u32>,
}

impl Raw {
    fn bytes(&self) -> Vec<u8> {
        let mut b = b"SPRAWLT\x01".to_vec();
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(b"/r");
        b.push(1);
        b.extend_from_slice(&self.root.to_le_bytes());
        b.extend_from_slice(&(self.slots.len() as u64).to_le_bytes());
        for &(size, files, parent, kind, cs, cl) in &self.slots {
            b.extend_from_slice(&size.to_le_bytes());
            b.extend_from_slice(&files.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&parent.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&1u16.to_le_bytes());
            b.push(kind);
            b.extend_from_slice(&cs.to_le_bytes());
            b.extend_from_slice(&cl.to_le_bytes());
        }
        b.extend_from_slice(&1u64.to_le_bytes());
        b.push(b'x');
        b.extend_from_slice(&(self.kids.len() as u64).to_le_bytes());
        for k in &self.kids {
            b.extend_from_slice(&k.to_le_bytes());
        }
        b
    }
}

/// Counterexample (fixed): `from_bytes` checked that each listed child names
/// its parent, but not that it's listed only once. A chain of folders that
/// each list the next one twice loaded fine, and every walk then visited the
/// last folder 2^depth times: a 60-node file froze the app.
#[test]
fn a_child_listed_twice_is_refused() {
    let depth = 60u32;
    let mut raw = Raw {
        root: 0,
        slots: Vec::new(),
        kids: Vec::new(),
    };
    for i in 0..=depth {
        let parent = if i == 0 { u32::MAX } else { i - 1 };
        let (cs, cl) = if i < depth { (2 * i, 2) } else { (0, 0) };
        raw.slots.push((0, 0, parent, 0, cs, cl));
        if i < depth {
            raw.kids.extend([i + 1, i + 1]);
        }
    }
    assert!(Tree::from_bytes(&raw.bytes()).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3_000))]

    /// Whatever `from_bytes` accepts is a tree: walks reach each node at most
    /// once (so they end), and every lookup the app makes stays in bounds.
    #[test]
    fn accepted_saved_trees_are_trees(t in tree(), edits in prop::collection::vec((any::<usize>(), any::<u8>(), any::<usize>()), 1..4)) {
        let mut b = t.to_bytes();
        let kids_at = b.len() - 4 * (t.len() - 1);
        for (at, bit, from) in edits {
            if bit % 2 == 0 && t.len() > 2 {
                // Copy one child entry over another.
                let n = t.len() - 1;
                let (i, j) = (from % n, at % n);
                let v: [u8; 4] = b[kids_at + 4 * i..kids_at + 4 * i + 4].try_into().unwrap();
                b[kids_at + 4 * j..kids_at + 4 * j + 4].copy_from_slice(&v);
            } else {
                let at = at % b.len();
                b[at] ^= 1 << (bit % 8);
            }
        }
        if let Ok(t) = Tree::from_bytes(&b) {
            let live = attached(&t);
            prop_assert!(live.len() <= t.len());
            for id in 0..t.len() as NodeId {
                let _ = t.full_path(id);
                let _ = t.is_attached(id);
            }
            let _ = t.largest_files(t.root(), 5);
            let _ = t.search(t.root(), "a", 5);
            let _ = layout::sunburst(&t, t.root(), SunburstParams::default());
            let _ = t.compacted();
        }
    }
}

// ------------------------------------------------------------------ charts

const EPS: f32 = 1e-3;
/// Rounding in f32 pixel coordinates: a twentieth of a pixel.
const SLOP: f32 = 0.05;

/// The parent segment a chart piece is drawn inside.
fn parent_of(t: &Tree, seg: Segment) -> Option<NodeId> {
    match seg {
        Segment::Node(id) => t.node(id).parent,
        Segment::Smaller { parent, .. } => Some(parent),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    /// Sunburst arcs partition their parent's arc: each child lies inside it,
    /// siblings don't overlap, and each sweep is proportional to its size.
    #[test]
    fn sunburst_arcs_partition_their_parent(t in tree(), max_depth in 1u8..8, min_sweep in 0.0f32..0.2) {
        let arcs = layout::sunburst(&t, t.root(), SunburstParams { max_depth, min_sweep });
        let mut span: HashMap<NodeId, (f32, f32, u8)> = HashMap::new();
        span.insert(t.root(), (0.0, std::f32::consts::TAU, 0));
        let mut last_end: HashMap<NodeId, f32> = HashMap::new();
        for a in &arcs {
            let p = parent_of(&t, a.seg).expect("arcs have parents");
            let &(ps, pe, pd) = span.get(&p).expect("parents come first");
            prop_assert_eq!(a.depth, pd + 1);
            prop_assert!(a.start <= a.end);
            prop_assert!(a.start >= ps - EPS && a.end <= pe + EPS, "{a:?} outside {ps}..{pe}");
            let prev = last_end.insert(p, a.end).unwrap_or(ps);
            prop_assert!(a.start >= prev - EPS, "{a:?} overlaps its sibling ending at {prev}");
            let want = (pe - ps) as f64 * a.seg.size(&t) as f64 / t.node(p).size as f64;
            prop_assert!(((a.end - a.start) as f64 - want).abs() < 1e-3, "{a:?} sweep, want {want}");
            if let Segment::Node(id) = a.seg {
                span.insert(id, (a.start, a.end, a.depth));
            }
        }
        // The innermost ring closes the circle unless leftovers were too thin to draw.
        let ring: f32 = arcs.iter().filter(|a| a.depth == 1).map(|a| a.end - a.start).sum();
        if t.node(t.root()).size > 0 && min_sweep == 0.0 {
            prop_assert!((ring - std::f32::consts::TAU).abs() < EPS);
        }
        // A point inside an arc hits that arc.
        for (i, a) in arcs.iter().enumerate() {
            if a.end - a.start > 1e-3 {
                let hit = layout::sunburst_hit(&arcs, a.depth, a.mid()).unwrap();
                prop_assert_eq!(hit, i);
            }
        }
    }

    /// Treemap tiles stay inside their parent's tile and don't overlap.
    #[test]
    fn treemap_tiles_nest_without_overlap(t in tree(), w in 1.0f32..1600.0, h in 1.0f32..1000.0) {
        let p = TreemapParams::default();
        let bounds = Rect::new(10.0, 20.0, w, h);
        let tiles = layout::treemap(&t, t.root(), bounds, p);
        let mut inner: HashMap<NodeId, Rect> = HashMap::new();
        inner.insert(t.root(), bounds);
        let mut by_parent: HashMap<NodeId, Vec<Rect>> = HashMap::new();
        for tile in &tiles {
            let parent = parent_of(&t, tile.seg).unwrap();
            let r = tile.rect;
            let outer = *inner.get(&parent).expect("parents come first");
            prop_assert!(r.w >= 0.0 && r.h >= 0.0);
            prop_assert!(
                r.x >= outer.x - SLOP && r.y >= outer.y - SLOP
                    && r.x + r.w <= outer.x + outer.w + SLOP
                    && r.y + r.h <= outer.y + outer.h + SLOP,
                "{r:?} outside {outer:?}"
            );
            for o in by_parent.get(&parent).into_iter().flatten() {
                let ox = (r.x + r.w).min(o.x + o.w) - r.x.max(o.x);
                let oy = (r.y + r.h).min(o.y + o.h) - r.y.max(o.y);
                prop_assert!(ox <= SLOP || oy <= SLOP, "{r:?} overlaps {o:?}");
            }
            by_parent.entry(parent).or_default().push(r);
            if let Segment::Node(id) = tile.seg {
                inner.insert(id, Rect::new(r.x + p.padding, r.y + p.header, (r.w - 2.0 * p.padding).max(0.0), (r.h - p.header - p.padding).max(0.0)));
            }
        }
    }

    /// `squarify` fills the rectangle exactly: every piece inside, no overlaps,
    /// areas proportional. Holds for unsorted sizes too (the treemap appends
    /// its "smaller items" and leftover pieces after the sorted ones).
    #[test]
    fn squarify_partitions_the_rect(mut sizes in prop::collection::vec(1.0f64..1e9, 1..30), sorted in any::<bool>(),
                                    w in 1.0f32..2000.0, h in 1.0f32..2000.0) {
        if sorted {
            sizes.sort_by(|a, b| b.partial_cmp(a).unwrap());
        }
        let r = Rect::new(5.0, 7.0, w, h);
        let rects = layout::squarify(&sizes, r);
        prop_assert_eq!(rects.len(), sizes.len());
        let total: f64 = sizes.iter().sum();
        let tol = 1e-3 * (w.max(h)) ;
        for (i, (q, &s)) in rects.iter().zip(&sizes).enumerate() {
            prop_assert!(q.x >= r.x - tol && q.y >= r.y - tol && q.x + q.w <= r.x + r.w + tol && q.y + q.h <= r.y + r.h + tol,
                "{q:?} outside {r:?}");
            let want = s / total * (w as f64 * h as f64);
            // f32 edges are good to ~1e-4 px at these sizes.
            let slack = 1e-3 * want + 1e-3 * (q.w + q.h) as f64;
            prop_assert!((q.w as f64 * q.h as f64 - want).abs() <= slack, "area of {i}: {q:?}, want {want}");
            for o in &rects[..i] {
                let ox = (q.x + q.w).min(o.x + o.w) - q.x.max(o.x);
                let oy = (q.y + q.h).min(o.y + o.h) - q.y.max(o.y);
                prop_assert!(ox <= tol || oy <= tol, "{q:?} overlaps {o:?}");
            }
        }
    }
}

// ------------------------------------------------------------------ search

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5_000))]

    /// Typing part of a name, in any case, finds it.
    #[test]
    fn a_name_is_found_by_any_part_of_it(name in "\\PC{1,12}", from in 0usize..12, len in 1usize..12, upper in any::<bool>()) {
        let chars: Vec<char> = name.chars().collect();
        let from = from % chars.len();
        let part: String = chars[from..(from + len).min(chars.len())].iter().collect();
        if part.trim().is_empty() || part.split_whitespace().count() != 1 || part != part.trim() {
            return Ok(());
        }
        let typed = if upper { part.to_uppercase() } else { part.clone() };
        // Upper-casing can change length ("ß" → "SS"); only check what's reversible.
        if upper && typed.to_lowercase() != part.to_lowercase() {
            return Ok(());
        }
        let mut b = TreeBuilder::new("r", "/r", false);
        b.add_file(TreeBuilder::ROOT, &name, 1, None);
        let t = b.finish();
        let q = Query::parse(&typed, 0);
        if q.words.len() != 1 {
            return Ok(()); // a filter like ">1" or "is:file"
        }
        let id = t.children(t.root())[0];
        prop_assert!(q.matches(&t, id), "{typed:?} doesn't find {name:?}");
    }
}

/// Counterexample (fixed): Greek capital sigma lowercases to "ς" at the end of
/// a word and "σ" elsewhere, so searching "Σ" (→ "σ") missed "ΟΔΟΣ" (→ "οδος").
#[test]
fn sigma_finds_a_final_sigma() {
    let mut b = TreeBuilder::new("r", "/r", false);
    b.add_file(TreeBuilder::ROOT, "ΟΔΟΣ", 1, None);
    let t = b.finish();
    let id = t.children(t.root())[0];
    for typed in ["Σ", "σ", "ς", "ΟΔΟΣ", "οδος", "ΔΟΣ"] {
        assert!(Query::parse(typed, 0).matches(&t, id), "{typed}");
    }
}

// ----------------------------------------------------------- the real disk

/// Counterexample (fixed): on Linux a file name is any bytes, but the tree
/// keeps names as UTF-8 and the scanner converted them lossily. A folder
/// named `d\xff` was then walked as `d\u{FFFD}`: if a real folder by that name
/// sat beside it, its contents were counted twice (and the `d\xff` ones never),
/// and moving the `d\xff` folder to the Trash would have moved the other one.
#[cfg(target_os = "linux")]
mod non_utf8_names {
    use sprawl_core::scan::{self, ScanOptions};
    use sprawl_core::tree::Tree;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sprawl-inv-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn find(t: &Tree, rel: &str) -> Option<u32> {
        let mut cur = t.root();
        for part in rel.split('/') {
            cur = *t.children(cur).iter().find(|&&c| t.node(c).name == part)?;
        }
        Some(cur)
    }

    #[test]
    fn are_scanned_where_they_are_and_never_stand_for_another_file() {
        let root = temp_dir("names");
        let bad = root.join(OsStr::from_bytes(b"d\xff"));
        let twin = root.join("d\u{FFFD}");
        std::fs::create_dir(&bad).unwrap();
        std::fs::create_dir(&twin).unwrap();
        std::fs::write(bad.join("in-bad.bin"), vec![1u8; 64 * 1024]).unwrap();
        std::fs::write(twin.join("in-twin.bin"), vec![2u8; 8 * 1024]).unwrap();

        let tree = scan::scan(&ScanOptions::folder(&root), &Default::default()).unwrap();
        // Each folder holds its own file: nothing counted twice, nothing missed.
        let total: u64 = tree
            .children(tree.root())
            .iter()
            .map(|&c| tree.node(c).files)
            .sum();
        assert_eq!(total, 2, "files counted");
        let names: Vec<_> = tree
            .children(tree.root())
            .iter()
            .flat_map(|&c| {
                tree.children(c)
                    .iter()
                    .map(|&f| tree.node(f).name.to_string())
            })
            .collect();
        assert!(names.contains(&"in-bad.bin".into()), "{names:?}");
        assert!(names.contains(&"in-twin.bin".into()), "{names:?}");

        // A path the tree can't spell exactly is never handed to the Trash.
        for &c in tree.children(tree.root()) {
            let p = tree.full_path(c);
            let real = if tree
                .children(c)
                .iter()
                .any(|&f| tree.node(f).name == "in-bad.bin")
            {
                &bad
            } else {
                &twin
            };
            if sprawl_core::scan::path_is_exact(Path::new(&p)) {
                assert_eq!(
                    Path::new(&p),
                    real.as_path(),
                    "the path names a different folder"
                );
            }
        }
        assert!(
            !sprawl_core::scan::path_is_exact(&twin),
            "ambiguous with d\\xff beside it"
        );
        assert!(!sprawl_core::scan::path_is_exact(&twin.join("in-twin.bin")));
        assert!(sprawl_core::scan::path_is_exact(&root));
        let _ = find(&tree, "d\u{FFFD}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}

// -------------------------------------------------------------- duplicates

/// Duplicate groups over random folders of real files (with hard links and
/// files that differ only after the first 16 KiB): every group holds files
/// with identical bytes, each file at most once, hard links of one file count
/// once, the kept file is never also a copy, and every set of two or more
/// identical files (of at least the minimum size) is found, as one group.
#[cfg(unix)]
mod duplicates {
    use sprawl_core::dupes::{self, Progress};
    use sprawl_core::scan::{self, ScanOptions};
    use proptest::prelude::*;
    use std::collections::{HashMap, HashSet};
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    const MIN: u64 = 1024;
    const LENS: [usize; 5] = [0, 100, 5_000, 16 * 1024, 40_000];

    fn contents(kind: u8, len: usize) -> Vec<u8> {
        // Same head for every kind; only the last byte tells them apart.
        let mut v = vec![b'x'; len];
        if let Some(last) = v.last_mut() {
            *last = kind;
        }
        v
    }

    static RUN: AtomicU32 = AtomicU32::new(0);

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        #[test]
        fn groups_hold_exactly_the_identical_files(
            files in prop::collection::vec((0usize..3, 0u8..3, 0usize..LENS.len()), 2..14),
            links in prop::collection::vec(any::<usize>(), 0..3),
        ) {
            let root = std::env::temp_dir().join(format!(
                "sprawl-dupes-{}-{}",
                std::process::id(),
                RUN.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&root);
            let mut paths: Vec<PathBuf> = Vec::new();
            for (i, &(dir, kind, len)) in files.iter().enumerate() {
                let d = root.join(format!("d{dir}"));
                std::fs::create_dir_all(&d).unwrap();
                let p = d.join(format!("f{i}.bin"));
                std::fs::write(&p, contents(kind, LENS[len])).unwrap();
                paths.push(p);
            }
            for (i, &l) in links.iter().enumerate() {
                let target = &paths[l % paths.len()];
                let p = root.join(format!("link{i}.bin"));
                std::fs::hard_link(target, &p).unwrap();
                paths.push(p);
            }

            let tree = scan::scan(&ScanOptions::folder(&root), &Default::default()).unwrap();
            let groups = dupes::find(dupes::candidates(&tree, MIN), MIN, &Progress::default());

            let ino = |p: &PathBuf| std::fs::metadata(p).unwrap().ino();
            let mut seen = HashSet::new();
            for g in &groups {
                let keep = std::fs::read(&g.keep.path).unwrap();
                prop_assert_eq!(keep.len() as u64, g.len);
                prop_assert!(g.len >= MIN);
                let mut inodes = HashSet::new();
                for m in std::iter::once(&g.keep).chain(&g.copies) {
                    prop_assert!(seen.insert(m.id), "{} in two groups", m.path.display());
                    prop_assert!(inodes.insert(ino(&m.path)), "hard links counted twice");
                    prop_assert_eq!(&std::fs::read(&m.path).unwrap(), &keep);
                }
                prop_assert!(g.copies.iter().all(|c| c.id != g.keep.id && c.gain > 0));
            }
            // Completeness: identical contents on 2+ distinct files form one group.
            let mut by_contents: HashMap<Vec<u8>, HashSet<u64>> = HashMap::new();
            for p in &paths {
                let bytes = std::fs::read(p).unwrap();
                if bytes.len() as u64 >= MIN {
                    by_contents.entry(bytes).or_default().insert(ino(p));
                }
            }
            let want = by_contents.values().filter(|s| s.len() > 1).count();
            prop_assert_eq!(groups.len(), want);
            for g in &groups {
                prop_assert_eq!(g.copies.len() + 1, by_contents[&std::fs::read(&g.keep.path).unwrap()].len());
            }
            std::fs::remove_dir_all(&root).unwrap();
        }
    }
}

// ------------------------------------------------------------------ labels

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]

    /// Sizes read as three significant digits under 1000 of their unit:
    /// "999 bytes", "1.23 MB", "45.6 GB", "213 GB", never "1000 MB" or "10.00 KB".
    #[test]
    fn size_labels_have_three_digits_below_a_thousand(
        n in prop_oneof![any::<u64>(), 0u64..10_000_000, (1u64..19).prop_flat_map(|e| {
            // Right at the edges where rounding carries.
            let p = 10u64.pow(e as u32);
            (p - p / 100).min(p - 1)..=p + p / 100
        })]
    ) {
        let s = sprawl_core::format::bytes(n);
        let (num, unit) = s.split_once(' ').unwrap();
        let v: f64 = num.parse().unwrap();
        if unit != "PB" {
            prop_assert!(v < 1000.0, "{n} → {s}");
        }
        if n >= 1000 {
            let digits = num.chars().filter(|c| c.is_ascii_digit()).count();
            prop_assert!(digits == 3 || unit == "PB", "{n} → {s}");
            // And the label is the size, to within rounding.
            let mult = match unit { "KB" => 1e3, "MB" => 1e6, "GB" => 1e9, "TB" => 1e12, _ => 1e15 };
            let rel = (v * mult - n as f64).abs() / n as f64;
            prop_assert!(rel < 0.01, "{n} → {s}");
        }
    }
}
