//! Property tests pinned to fixed bugs in the Rune app. Each names the fix it guards and fails
//! on the code from before it.

use crate::chart::{ChartCache, fitted, size_font};
use crate::state::ViewMode;
use sprawl_core::layout::Segment;
use sprawl_core::{Tree, TreeBuilder};
use bytesprawl::report::Report;
use proptest::prelude::*;

const NAMES: &[&str] = &[
    "Users",
    "alex",
    "Library",
    "Movies",
    "src",
    "a",
    "b",
    "c",
    "node_modules",
];

/// A tree of up to 40 files, sizes skewed so some arcs are wide and some merge.
fn tree() -> impl Strategy<Value = Tree> {
    prop::collection::vec(
        (
            prop::collection::vec(prop::sample::select(NAMES), 0..4),
            1u64..1_000_000,
        ),
        1..40,
    )
    .prop_map(|files| {
        let mut b = TreeBuilder::new("disk", "/", false);
        for (i, (dirs, size)) in files.into_iter().enumerate() {
            let mut p = dirs.join("/");
            if !p.is_empty() {
                p.push('/');
            }
            p.push_str(&format!("f{i}.bin"));
            b.add_path(&p, size, None);
        }
        b.finish()
    })
}

fn view() -> impl Strategy<Value = ViewMode> {
    prop_oneof![Just(ViewMode::Sunburst), Just(ViewMode::Treemap)]
}

/// The text the centre disc can show: names, sizes and file counts of every length.
fn label() -> impl Strategy<Value = String> {
    prop_oneof![
        "[A-Za-z0-9 ._-]{0,60}",
        (0u64..u64::MAX).prop_map(sprawl_core::format::bytes),
        (0u64..u64::MAX).prop_map(|n| sprawl_core::format::counted(n, "file")),
    ]
}

fn width(t: &str, font: rune::TextStyle) -> f32 {
    rune::text::measure(t, &[], font, None).0
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    /// Fix "fix a crash opening a second report at the same folder and size". The
    /// chart cache was keyed by folder, generation and size only, so a second report at its
    /// top level and the same window size reused the first tree's arcs, whose node ids don't
    /// exist in the new tree: index out of bounds. Whatever was cached before, the layout for
    /// a newly opened report must be the one a fresh cache computes for it.
    #[test]
    fn a_new_report_never_reuses_the_old_reports_layout(
        first in tree(), second in tree(), v in view(), w in 200.0f32..1600.0, h in 200.0f32..1000.0
    ) {
        let (a, b) = (Report::new(first, None), Report::new(second, None));
        let mut cache = ChartCache::default();
        cache.ensure(1, &a, v, w, h);
        cache.ensure(2, &b, v, w, h);
        let mut fresh = ChartCache::default();
        fresh.ensure(2, &b, v, w, h);
        prop_assert_eq!(&cache.arcs, &fresh.arcs);
        prop_assert_eq!(&cache.tiles, &fresh.tiles);
        let ids = cache.arcs.iter().map(|a| a.seg).chain(cache.tiles.iter().map(|t| t.seg));
        for seg in ids {
            if let Segment::Node(id) = seg {
                prop_assert!((id as usize) < b.tree.len(), "node {} isn't in the new tree", id);
            }
        }
    }

    /// Fix "the sunburst's centre text fits small discs". The name and file-count lines
    /// were shrunk to at least 9 pt and then cut ("Macint…"), and the size figure kept its
    /// 14–26 pt whatever the disc. Now a line is either readable (9 pt or more) and fits the
    /// disc's chord, or left out; the size figure fits whenever 10 pt is enough.
    #[test]
    fn centre_disc_text_fits_or_is_left_out(t in label(), r in 8.0f32..300.0, r0 in 8.0f32..300.0) {
        let room = r * 1.6 - 12.0;
        if let Some(font) = fitted(&t, r) {
            prop_assert!(font.size >= 9.0, "{} pt is too small to read", font.size);
            prop_assert!(width(&t, font) <= room.max(0.0) + 0.5, "{:?} at {} pt is {} wide, room {}", t, font.size, width(&t, font), room);
        }
        let font = size_font(&t, r0, r);
        let room = r * 1.7 - 12.0;
        let at_floor = width(&t, rune::TextStyle::new(10.0, 500.0)) > room;
        prop_assert!(at_floor || width(&t, font) <= room + 0.5, "size figure {:?} at {} pt is {} wide, room {}", t, font.size, width(&t, font), room);
        prop_assert!(font.size >= 10.0);
    }

    /// Fix "Leave collected items out of the sidebar lists" (egui app; the Rune
    /// lists filter on `App::is_collected`). Rows for collected items, and for anything
    /// inside a collected folder, stayed listed, so the same file could be collected twice.
    /// For any tree and any items collected, an item counts as collected exactly when it or
    /// a folder above it is in the collector.
    #[test]
    fn collected_items_and_their_insides_never_list(
        t in tree(), picks in prop::collection::vec(any::<prop::sample::Index>(), 0..6)
    ) {
        let mut app = crate::state::App::new();
        let n = t.len();
        app.open_tree(t);
        for i in &picks {
            app.collect(i.index(n) as sprawl_core::NodeId);
        }
        let r = app.report.as_ref().unwrap();
        for id in 0..n as sprawl_core::NodeId {
            let expected = r.tree.lineage(id).iter().any(|a| app.collector.items.contains(a));
            prop_assert_eq!(app.is_collected(id), expected, "node {}", id);
        }
    }
}
