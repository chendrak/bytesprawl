//! Property tests pinned to bugs that were fixed. Each test names the fix it guards and
//! fails on the code from before that fix.
//!
//! General invariants (tree sums, layout partitioning, query semantics…) live in
//! `tests/invariants.rs`; this file only holds properties tied to a past bug.

use sprawl_core::query::Query;
use sprawl_core::suggest::{self, Idea};
use sprawl_core::{NodeId, NodeKind, Tree, TreeBuilder, dupes};
use proptest::prelude::*;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

/// Folder and file names that steer the code under test: system folders, packages, cache
/// and build folders, installers, Downloads, Library/AppData.
const DIRS: &[&str] = &[
    "System",
    "Library",
    "Applications",
    "Windows",
    "Program Files",
    "usr",
    "Users",
    "alex",
    "Caches",
    "CoreSimulator",
    "Downloads",
    "AppData",
    "Local",
    "Temp",
    "node_modules",
    "DerivedData",
    "__pycache__",
    "pip",
    "cache",
    ".npm",
    "_cacache",
    "Xcode",
    "iOS DeviceSupport",
    "MobileSync",
    "Backup",
    "Safari.app",
    "Kit.framework",
    "x.plugin",
    "Backups.backupdb",
    "com.apple.Music",
    "work",
    "src",
    "a",
    "b",
];
const FILES: &[&str] = &[
    "setup.dmg",
    "tool.pkg",
    "disk.iso",
    "app.msi",
    "movie.mov",
    "notes.txt",
    "lib.so",
    "Info.plist",
    "Cargo.toml",
    "x.bin",
];

/// A file somewhere in a small disk: its folders, name, size and age in days.
fn entry() -> impl Strategy<Value = (Vec<&'static str>, &'static str, u64, i64)> {
    (
        prop::collection::vec(prop::sample::select(DIRS), 0..5),
        prop::sample::select(FILES),
        prop_oneof![Just(0u64), 1u64..5_000, Just(4096u64), Just(1 << 20)],
        0i64..2_000,
    )
}

/// A tree of up to 60 files. `root_path` "/" makes the root's children a disk's top level.
fn tree(root_path: &'static str, on_disk: bool) -> impl Strategy<Value = Tree> {
    prop::collection::vec(entry(), 1..60).prop_map(move |files| {
        let mut b = TreeBuilder::new("disk", root_path, on_disk);
        for (dirs, name, size, days) in files {
            let mut path = dirs.join("/");
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(name);
            b.add_path(&path, size, Some(NOW - days * DAY));
        }
        b.finish()
    })
}

/// Bundles the user sees as one file, and backups only their owner should touch. Spelled
/// out here so the test doesn't take the code under test's word for it.
fn is_bundle(name: &str) -> bool {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "app"
            | "framework"
            | "bundle"
            | "plugin"
            | "kext"
            | "appex"
            | "xpc"
            | "backupdb"
            | "sparsebundle"
    )
}

fn ancestors(t: &Tree, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    std::iter::successors(t.node(id).parent, |&p| t.node(p).parent)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// Fix "Search filters: huge ages don't overflow". `older:`/`newer:` multiplied
    /// the number by the unit unchecked, so `older:99999999999999999y` panicked (debug) or
    /// wrapped to a date in the future (release).
    #[test]
    fn age_filters_never_overflow(n in prop_oneof![0u64..10_000, any::<u64>()],
                                  unit in prop::sample::select(&["", "h", "d", "w", "m", "y"][..]),
                                  now in 0i64..4_000_000_000) {
        let q = Query::parse(&format!("older:{n}{unit} newer:{n}{unit}"), now);
        // Parsed or taken as a word, a filter never points past `now`.
        prop_assert!(q.modified_before.is_none_or(|t| t <= now));
        prop_assert!(q.modified_after.is_none_or(|t| t <= now));
    }

    /// Fix "Saved trees: reject child lists that don't match parents". A damaged
    /// file could list a node under a folder that isn't its parent (an ancestor, say), so
    /// walks revisited nodes or looped. Rewriting any child entry must give an error or a
    /// tree whose child lists all agree with the parent links.
    #[test]
    fn accepted_saved_trees_have_matching_child_lists(
        t in tree("/r", true), at in any::<prop::sample::Index>(), to in any::<prop::sample::Index>()
    ) {
        let mut bytes = t.to_bytes();
        let kids: usize = (0..t.len() as NodeId).map(|i| t.children(i).len()).sum();
        prop_assume!(kids > 0);
        // The child index array is the file's tail: one little-endian u32 per entry.
        let start = bytes.len() - 4 * kids;
        let slot = start + 4 * at.index(kids);
        let new = to.index(t.len()) as u32;
        bytes[slot..slot + 4].copy_from_slice(&new.to_le_bytes());
        if let Ok(back) = Tree::from_bytes(&bytes) {
            for p in 0..back.len() as NodeId {
                for &c in back.children(p) {
                    prop_assert_eq!(back.node(c).parent, Some(p), "child {} listed under {}", c, p);
                }
            }
        }
    }

    /// Fix "Cleanup: leave system folders and app bundles alone". Ideas looked inside
    /// /System, /Library, C:\Windows… and inside .app/.framework bundles, so a cleanup could
    /// offer an app's own caches or node_modules. Also from that fix: installers kept in a
    /// Library or AppData folder are the app's, not leftovers.
    #[test]
    fn cleanup_ideas_stay_out_of_system_folders_and_bundles(t in tree("/", true)) {
        const SYSTEM: &[&str] = &["System", "Library", "Applications", "Windows", "Program Files", "usr"];
        for s in suggest::suggestions(&t, t.root(), NOW) {
            for &id in &s.items {
                let up: Vec<NodeId> = ancestors(&t, id).collect();
                // The topmost folder below the disk's root.
                let top = up.iter().rev().nth(1).copied().or((id != t.root()).then_some(id));
                prop_assert!(
                    top.is_none_or(|top| !SYSTEM.contains(&t.node(top).name)),
                    "{:?} suggests {} inside a system folder", s.idea, t.full_path(id)
                );
                prop_assert!(
                    !up.iter().any(|&a| is_bundle(t.node(a).name)),
                    "{:?} suggests {} inside a bundle", s.idea, t.full_path(id)
                );
                if s.idea == Idea::Installers {
                    prop_assert!(
                        !up.iter().any(|&a| matches!(t.node(a).name, "Library" | "AppData")),
                        "installer {} kept in a Library/AppData folder", t.full_path(id)
                    );
                }
            }
        }
    }

    /// Fix for the duplicates half: "Duplicates skip files inside bundles". Turning a file
    /// inside a signed .app into a clone (or collecting it) breaks the bundle.
    #[test]
    fn duplicate_candidates_skip_files_inside_bundles(t in tree("/", true)) {
        for group in dupes::candidates(&t, 1).into_groups() {
            for c in group {
                prop_assert!(
                    !ancestors(&t, c.id).any(|a| is_bundle(t.node(a).name)),
                    "{} is inside a bundle", t.full_path(c.id)
                );
            }
        }
    }

    /// Fix "Collector says '1 item', not '1 items'". The same slip was still in the
    /// chart's centre disc, the sidebar header, the scan screen and the recent list ("1 files",
    /// "1 folders"); they all go through `format::counted` now, and
    /// `crates/bytesprawl/tests/regressions.rs` keeps hand-made plurals out of the UI code.
    #[test]
    fn counts_read_singular_only_for_one(n in prop_oneof![0u64..3, any::<u64>()],
                                         noun in prop::sample::select(&["file", "folder", "item"][..])) {
        let s = sprawl_core::format::counted(n, noun);
        let (num, word) = s.split_once(' ').unwrap();
        prop_assert_eq!(num.replace(',', "").parse::<u64>().unwrap(), n);
        prop_assert_eq!(word == noun, n == 1, "{}", s);
        prop_assert!(word == noun || word == format!("{noun}s"), "{}", s);
    }
}

/// Sanity check for the generator: it reaches the folders the properties are about.
#[test]
fn generator_reaches_guarded_folders() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let (mut system, mut bundle) = (false, false);
    for _ in 0..200 {
        let t = tree("/", true).new_tree(&mut runner).unwrap().current();
        for id in 0..t.len() as NodeId {
            let n = t.node(id);
            system |= n.kind == NodeKind::Dir && n.name == "Library" && n.parent == Some(t.root());
            bundle |= n.kind == NodeKind::Dir && is_bundle(n.name);
        }
    }
    assert!(system && bundle);
}
