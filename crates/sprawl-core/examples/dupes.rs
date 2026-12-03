//! Times the duplicate pass the apps run after a scan, and optionally runs the
//! replacement too:
//!
//!   cargo run --release -p sprawl-core --example dupes -- <folder> [--replace]
//!
//! Without `--replace` nothing on disk changes. Run it twice to see cached
//! numbers; for uncached ones run `sudo purge` (macOS) or drop the page cache
//! (Linux) first.

use sprawl_core::dupes::{self, MIN_SIZE};
use sprawl_core::scan::{Progress, ScanOptions, scan};
use std::time::Instant;

fn main() {
    let root = std::env::args()
        .nth(1)
        .expect("usage: dupes <folder> [--replace]");
    let replace = std::env::args().any(|a| a == "--replace");
    if !dupes::supported(root.as_ref()) {
        println!("note: this file system can't share blocks, so nothing here could become a clone");
    }

    let t = Instant::now();
    let tree = scan(&ScanOptions::folder(&root), &Progress::default()).expect("scan");
    let root_node = tree.node(tree.root());
    println!(
        "scan:       {:7.2} s   {} files, {}",
        t.elapsed().as_secs_f64(),
        root_node.files,
        gb(root_node.size)
    );

    let t = Instant::now();
    let candidates = dupes::candidates(&tree, MIN_SIZE);
    let n = candidates.len();
    println!(
        "same size:  {:7.2} s   {n} files",
        t.elapsed().as_secs_f64()
    );

    let t = Instant::now();
    let progress = dupes::Progress::default();
    let groups = dupes::find(candidates, MIN_SIZE, &progress);
    let copies: usize = groups.iter().map(|g| g.copies.len()).sum();
    let gain: u64 = groups.iter().map(|g| g.gain()).sum();
    println!(
        "duplicates: {:7.2} s   {copies} copies in {} groups, {} to give back",
        t.elapsed().as_secs_f64(),
        groups.len(),
        gb(gain)
    );
    for g in groups.iter().take(8) {
        println!(
            "  {} copies x {}  e.g. {}",
            g.copies.len() + 1,
            gb(g.len),
            g.keep.path.display()
        );
    }

    if replace {
        let t = Instant::now();
        let out = dupes::replace(&groups, &progress);
        println!(
            "replaced:   {:7.2} s   {} copies, {} given back, {} failed",
            t.elapsed().as_secs_f64(),
            out.replaced.len(),
            gb(out.freed()),
            out.failed.len()
        );
        for (path, e) in out.failed.iter().take(8) {
            println!("  {}: {e}", path.display());
        }
    }
}

fn gb(b: u64) -> String {
    format!("{:.2} GB", b as f64 / 1e9)
}
