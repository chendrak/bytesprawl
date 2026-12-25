//! Times every step a user waits on, from a real scan of a folder to the
//! sidebar lists and chart layouts of the report that comes out of it.
//!
//! cargo run -p bytesprawl --example hotpaths --release -- <folder> [runs]
//!
//! Each step runs `runs` times (default 5) and the best and median are shown.
//! The scan is warm-cache (the folder is scanned once before timing). Steps
//! after the scan use the same tree; nothing is cached between runs.

use sprawl_core::scan::{Progress, ScanOptions, scan};
use sprawl_core::{NodeId, NodeKind, Tree, TreeBuilder, layout};
use bytesprawl::report::Report;
use std::time::Instant;

fn time<T>(name: &str, runs: usize, mut f: impl FnMut() -> T) -> T {
    let mut times = Vec::new();
    let mut out = None;
    for _ in 0..runs {
        // The last result is dropped before timing starts: freeing it isn't part of the step.
        drop(out.take());
        let t = Instant::now();
        let r = std::hint::black_box(f());
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        out = Some(r);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{name:<44} best {:>9.2} ms   median {:>9.2} ms",
        times[0],
        times[times.len() / 2]
    );
    out.expect("ran at least once")
}

/// The folder with the most direct children.
fn widest(tree: &Tree) -> NodeId {
    let (mut best, mut stack) = (tree.root(), vec![tree.root()]);
    while let Some(id) = stack.pop() {
        if tree.children(id).len() > tree.children(best).len() {
            best = id;
        }
        stack.extend(
            tree.children(id)
                .iter()
                .filter(|&&c| tree.node(c).kind == NodeKind::Dir),
        );
    }
    best
}

/// About `files` files in a disk-like shape: 100-file folders four levels
/// deep, a few huge folders (caches, a game's imported assets), and names
/// with extensions.
fn synthetic(files: u64) -> Tree {
    let mut b = sprawl_core::TreeBuilder::new("Disk", "/", true);
    let exts = [
        "js", "png", "json", "rs", "o", "mp4", "txt", "h", "dylib", "",
    ];
    let mut left = files;
    for (huge, n) in [
        ("Library/Caches/Browser/Cache_Data", 300_000u64),
        ("Projects/game/.godot/imported", 480_000),
    ] {
        let mut dir = TreeBuilder::ROOT;
        for part in huge.split('/') {
            dir = b.dir_child(dir, part);
        }
        for i in 0..n.min(left) {
            b.add_file(
                dir,
                &format!("f{i:07}.{}", exts[i as usize % 10]),
                4096 * (1 + i % 50),
                Some(1_700_000_000),
            );
        }
        left -= n.min(left);
    }
    let mut i = 0u64;
    'top: for a in 0.. {
        let da = b.dir_child(TreeBuilder::ROOT, &format!("Users{a}"));
        for c in 0..30 {
            let dc = b.add_dir(da, &format!("Library{c}"), None);
            for d in 0..30 {
                let dd = b.add_dir(dc, &format!("node_modules_{d}"), None);
                for e in 0..10 {
                    let de = b.add_dir(dd, &format!("src{e}"), None);
                    for f in 0..100u64 {
                        if i >= left {
                            break 'top;
                        }
                        // Allocated sizes (whole 4 KiB blocks), as a disk scan reports them:
                        // about 70% under 16 KiB, the rest spread up to ~100 MB.
                        let r = i.wrapping_mul(2_654_435_761) % 1000;
                        let size = if r < 700 {
                            4096 * (1 + r % 3)
                        } else {
                            4096 * (4 + (i.wrapping_mul(40_503) % 1000).pow(3) / 40_000)
                        };
                        b.add_file(
                            de,
                            &format!("file{f}_{a}{c}.{}", exts[(i % 10) as usize]),
                            size,
                            Some(1_500_000_000 + (i % 300_000_000) as i64),
                        );
                        i += 1;
                    }
                }
            }
        }
    }
    b.finish()
}

fn main() {
    let root = std::env::args().nth(1).expect("folder to scan");
    let runs: usize = std::env::args()
        .nth(2)
        .and_then(|r| r.parse().ok())
        .unwrap_or(5);
    let now = 1_800_000_000;

    let tree = if let Some(millions) = root.strip_prefix("synthetic:") {
        // No disk needed: a whole-disk-sized tree (the duplicate pass finds nothing).
        let files = (millions
            .parse::<f64>()
            .expect("synthetic:<millions of files>")
            * 1e6) as u64;
        time("build synthetic tree", 1, || synthetic(files))
    } else {
        let opts = ScanOptions::folder(&root);
        let _ = scan(&opts, &Progress::default());
        time("scan (warm cache)", runs, || {
            scan(&opts, &Progress::default()).expect("scan")
        })
    };
    println!(
        "  {} nodes, {} files",
        tree.len(),
        tree.node(tree.root()).files
    );

    let bytes = time("save: encode", runs, || {
        bytesprawl::saved::encode(&tree, now, None, None)
    });
    let mut path = std::env::temp_dir();
    path.push("hotpaths.sprawl");
    std::fs::write(&path, &bytes).expect("write");
    time("open saved scan: load + decode", runs, || {
        bytesprawl::saved::load(&path).expect("load")
    });

    let center = tree.root();
    let wide = widest(&tree);
    time("Largest tab (root)", runs, || {
        tree.largest_files(center, 60)
    });
    time("Types tab (root)", runs, || tree.category_totals(center));
    time("Cleanup tab (root)", runs, || {
        sprawl_core::suggest::suggestions(&tree, center, now)
    });
    for q in ["file12", ">5mb", "*.bin file3"] {
        let query = sprawl_core::query::Query::parse(q, now);
        time(&format!("search {q:?} (root)"), runs, || {
            tree.search_query(center, &query, 300)
        });
    }
    let mut report = Report::new(tree.clone(), None);
    report.only_type = Some(sprawl_core::Category::Video);
    time("type files + highlight set (Report, root)", runs, || {
        report.generation += 1;
        report.type_files().len()
    });

    let params = layout::SunburstParams::default();
    time("sunburst layout (root)", runs, || {
        layout::sunburst(&tree, center, params)
    });
    time("sunburst layout (widest folder)", runs, || {
        layout::sunburst(&tree, wide, params)
    });
    let r = layout::Rect::new(0.0, 0.0, 1200.0, 800.0);
    let tp = layout::TreemapParams::default();
    time("treemap layout (root)", runs, || {
        layout::treemap(&tree, center, r, tp)
    });
    time("treemap layout (widest folder)", runs, || {
        layout::treemap(&tree, wide, r, tp)
    });

    time("duplicates: candidates (UI thread)", runs, || {
        sprawl_core::dupes::candidates(&tree, sprawl_core::dupes::MIN_SIZE)
    });
    if root.starts_with("synthetic:") {
        return;
    }
    let groups = time("duplicates: whole pass", runs, || {
        let c = sprawl_core::dupes::candidates(&tree, sprawl_core::dupes::MIN_SIZE);
        sprawl_core::dupes::find(
            c,
            sprawl_core::dupes::MIN_SIZE,
            &sprawl_core::dupes::Progress::default(),
        )
    });
    println!(
        "  {} groups, {} bytes to gain",
        groups.len(),
        groups.iter().map(|g| g.gain()).sum::<u64>()
    );
}
