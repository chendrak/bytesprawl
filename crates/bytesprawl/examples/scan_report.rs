//! Scans a disk (default: the system disk) with the real scanner and prints a
//! timing and space report.
//!
//! cargo run -p bytesprawl --example scan_report --release -- [mount]
//!
//! Env: QUIET=1 (no progress), TIMELINE=1 (per-second lines), THREADS=n,
//! WIDE=never (no big-folder splitting, macOS), DUMP=rel/path, SAVE=file
//! (time saving and reopening the result).

use sprawl_core::scan::{Progress, ScanOptions, WideSplit, scan};
use sprawl_core::{NodeKind, format};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

fn main() {
    let default = if std::env::var_os("QUIET").is_some() {
        "warn"
    } else {
        "warn,sprawl_core=info"
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(default)).init();
    let mount = std::env::args().nth(1).unwrap_or_else(|| "/".into());
    let disks = bytesprawl::platform::list_disks();
    let disk = disks.iter().find(|d| d.mount == mount);
    let opts = match disk {
        Some(d) => {
            println!(
                "Disk: {} ({}), {} used of {}",
                d.name,
                d.mount,
                format::bytes(d.used()),
                format::bytes(d.total)
            );
            ScanOptions::volume(&d.mount, d.used()).labeled(&d.name)
        }
        None => {
            println!("Folder: {mount}");
            ScanOptions::folder(&mount)
        }
    };

    let mut opts = opts;
    opts.threads = std::env::var("THREADS").ok().and_then(|t| t.parse().ok());
    if std::env::var("WIDE").as_deref() == Ok("never") {
        opts.wide_split = WideSplit::Never;
    }
    let progress = Arc::new(Progress::default());
    let p = progress.clone();
    let started = Instant::now();
    let handle = std::thread::spawn(move || scan(&opts, &p));
    while !handle.is_finished() {
        std::thread::sleep(Duration::from_millis(
            if std::env::var_os("QUIET").is_some() {
                50
            } else if std::env::var_os("TIMELINE").is_some() {
                1000
            } else {
                5000
            },
        ));
        if std::env::var_os("QUIET").is_some() {
            continue;
        }
        if std::env::var_os("TIMELINE").is_some() {
            let large: Vec<String> = progress
                .large
                .lock()
                .map(|l| {
                    l.iter()
                        .map(|f| {
                            format!(
                                "{}:{}/{}{}",
                                f.path.rsplit(['/', '\\']).next().unwrap_or(""),
                                f.done,
                                f.entries,
                                if f.listed { "" } else { "(listing)" }
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            eprintln!(
                "T {:>6.1} files={} dirs={} building={} large=[{}]",
                started.elapsed().as_secs_f64(),
                progress.files.load(Relaxed),
                progress.dirs.load(Relaxed),
                progress.building.load(Relaxed),
                large.join(", ")
            );
            continue;
        }
        let current = progress
            .current
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default();
        eprintln!(
            "  {:>5.0}s  {} files  {}  {current}",
            started.elapsed().as_secs_f64(),
            format::count(progress.files.load(Relaxed)),
            format::bytes(progress.bytes.load(Relaxed))
        );
    }
    let tree = handle.join().expect("scan thread").expect("scan");
    let secs = started.elapsed().as_secs_f64();
    let root = tree.node(tree.root());
    let files = progress.files.load(Relaxed);
    println!("\nScan time: {secs:.1} s");
    println!(
        "Found: {} in {} files, {} folders ({:.0} files/s)",
        format::bytes(root.size),
        format::count(files),
        format::count(progress.dirs.load(Relaxed)),
        files as f64 / secs
    );
    for (phase, d) in progress.timings.lock().unwrap().iter() {
        println!("  {phase}: {:.1} s", d.as_secs_f64());
    }
    println!(
        "Unreadable folders (permissions): {}",
        format::count(progress.errors.load(Relaxed))
    );

    // SAVE=file times saving and reopening the result (the app's saved scans).
    if let Ok(file) = std::env::var("SAVE") {
        let t = Instant::now();
        let bytes = bytesprawl::saved::encode(&tree, 0, None, None);
        let encode = t.elapsed();
        let dir = std::path::Path::new(&file)
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf();
        std::fs::write(&file, &bytes).expect("write");
        let write = t.elapsed() - encode;
        let t = Instant::now();
        let (back, _) = bytesprawl::saved::load(std::path::Path::new(&file)).expect("load");
        println!(
            "Saved scan: {} MB, encode {:.2} s, write {:.2} s, load {:.2} s ({} nodes, same size: {}) in {}",
            bytes.len() >> 20,
            encode.as_secs_f64(),
            write.as_secs_f64(),
            t.elapsed().as_secs_f64(),
            back.len(),
            back.node(back.root()).size == tree.node(tree.root()).size,
            dir.display()
        );
    }

    println!("\nTop level:");
    for &c in tree.children(tree.root()).iter().take(12) {
        let n = tree.node(c);
        let tag = if n.kind == NodeKind::Hidden {
            "  (used but not reachable by the scan)"
        } else {
            ""
        };
        println!(
            "  {:>9}  {:>5}  {:>10} files  {}{tag}",
            format::bytes(n.size),
            format::percent(n.size, root.size),
            format::count(n.files),
            n.name
        );
    }

    // DUMP=rel/path prints that folder's children with file counts (diagnostics).
    if let Ok(rel) = std::env::var("DUMP") {
        let mut cur = tree.root();
        for part in rel.split('/').filter(|p| !p.is_empty()) {
            if let Some(&c) = tree
                .children(cur)
                .iter()
                .find(|&&c| tree.node(c).name == part)
            {
                cur = c;
            }
        }
        println!("\nChildren of {}:", tree.full_path(cur));
        for &c in tree.children(cur).iter().take(15) {
            let n = tree.node(c);
            println!(
                "  {:>9}  {:>10} files  {}",
                format::bytes(n.size),
                format::count(n.files),
                n.name
            );
        }
    }

    println!("\nBiggest folders two levels into your home folder:");
    // Walk from the scan root down to the home folder, if the scan contains it.
    let root_path = std::path::PathBuf::from(&tree.root_path);
    if let Some(rel) =
        std::env::home_dir().and_then(|h| h.strip_prefix(&root_path).ok().map(|r| r.to_path_buf()))
    {
        let mut cur = tree.root();
        for part in rel.components().filter_map(|c| c.as_os_str().to_str()) {
            match tree
                .children(cur)
                .iter()
                .find(|&&c| tree.node(c).name == part)
            {
                Some(&c) => cur = c,
                None => break,
            }
        }
        let home = tree.full_path(cur);
        let mut rows = Vec::new();
        for &a in tree.children(cur) {
            rows.push(a);
            rows.extend(
                tree.children(a)
                    .iter()
                    .copied()
                    .filter(|&b| tree.node(b).is_dir()),
            );
        }
        rows.sort_by_key(|&id| std::cmp::Reverse(tree.node(id).size));
        rows.dedup();
        for id in rows
            .into_iter()
            .filter(|&id| tree.node(id).is_dir())
            .take(12)
        {
            let full = tree.full_path(id);
            let rel = full
                .strip_prefix(&home)
                .unwrap_or(&full)
                .trim_start_matches(['/', '\\']);
            println!("  {:>9}  ~/{rel}", format::bytes(tree.node(id).size));
        }
    }

    println!("\nFolders with the most direct entries:");
    let mut busiest: Vec<(usize, u32)> = (0..tree.len() as u32)
        .filter(|&i| tree.node(i).is_dir())
        .map(|i| (tree.children(i).len(), i))
        .collect();
    busiest.sort_unstable_by(|a, b| b.cmp(a));
    for (n, id) in busiest.into_iter().take(5) {
        println!("  {:>9}  {}", format::count(n as u64), tree.full_path(id));
    }

    println!("\nLargest files:");
    for id in tree.largest_files(tree.root(), 12) {
        println!(
            "  {:>9}  {}",
            format::bytes(tree.node(id).size),
            tree.full_path(id)
        );
    }

    println!("\nCleanup ideas:");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    for idea in sprawl_core::suggest::suggestions(&tree, tree.root(), now) {
        println!(
            "  {:>9}  {} ({} items)",
            format::bytes(idea.size),
            idea.idea.title(),
            idea.items.len()
        );
        for &id in idea.items.iter().take(3) {
            println!(
                "             {:>9}  {}",
                format::bytes(tree.node(id).size),
                tree.full_path(id)
            );
        }
    }

    println!("\nBy file type:");
    for (c, s) in tree.category_totals(tree.root()) {
        println!("  {:>9}  {}", format::bytes(s), c.label());
    }
}
