//! Deterministic sample disk used by `--sample`, screenshots and tests.
#![allow(clippy::identity_op)] // `1 * GB` reads better than `GB` next to `4 * GB`.

use crate::tree::{NodeId, Tree, TreeBuilder};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64: tiny, fast and good enough for synthetic data.
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo).max(1)
    }

    /// Log-uniform size between `lo` and `hi`, which mimics real file-size spread.
    fn size(&mut self, lo: u64, hi: u64) -> u64 {
        let (l, h) = ((lo.max(1) as f64).ln(), (hi.max(2) as f64).ln());
        let t = (self.next() % 10_000) as f64 / 10_000.0;
        (l + (h - l) * t).exp() as u64
    }
}

/// "Now" for the sample data (2026-10-14), so ages render deterministically.
pub const NOW: i64 = 1_791_936_000;
const DAY: i64 = 86_400;

struct Gen {
    b: TreeBuilder,
    rng: Rng,
}

impl Gen {
    fn when(&mut self, max_days: u64) -> Option<i64> {
        Some(NOW - self.rng.range(0, max_days) as i64 * DAY)
    }

    fn dir(&mut self, parent: NodeId, name: &str) -> NodeId {
        let m = self.when(400);
        self.b.add_dir(parent, name, m)
    }

    fn file(&mut self, parent: NodeId, name: &str, size: u64, max_days: u64) {
        let m = self.when(max_days);
        self.b.add_file(parent, name, size, m);
    }

    /// `n` files named `{stem}{i}.{ext}` with log-uniform sizes.
    #[allow(clippy::too_many_arguments)]
    fn files(
        &mut self,
        parent: NodeId,
        stem: &str,
        ext: &str,
        n: u32,
        lo: u64,
        hi: u64,
        max_days: u64,
    ) {
        for i in 0..n {
            let s = self.rng.size(lo, hi);
            self.file(parent, &format!("{stem}{i:03}.{ext}"), s, max_days);
        }
    }
}

const KB: u64 = 1_000;
const MB: u64 = 1_000_000;
const GB: u64 = 1_000_000_000;

/// A ~400 GB laptop disk with the usual suspects: photo library, videos,
/// developer caches, forgotten installers and VM images.
pub fn sample_disk() -> Tree {
    let mut g = Gen {
        b: TreeBuilder::new("Macintosh HD", "/", false),
        rng: Rng(0xD15C_B100),
    };
    let root = TreeBuilder::ROOT;

    let users = g.dir(root, "Users");
    let home = g.dir(users, "alex");

    let movies = g.dir(home, "Movies");
    g.files(
        movies,
        "Screen Recording ",
        "mov",
        14,
        300 * MB,
        4 * GB,
        900,
    );
    let fcp = g.dir(movies, "Final Cut Projects");
    for name in ["Trip to Lisbon", "Wedding Edit", "Product Demo"] {
        let lib = g.dir(fcp, &format!("{name}.fcpbundle"));
        let media = g.dir(lib, "Original Media");
        g.files(media, "C", "braw", 18, 400 * MB, 3 * GB, 700);
        let renders = g.dir(lib, "Render Files");
        g.files(renders, "render-", "mov", 30, 50 * MB, 600 * MB, 700);
    }

    let pictures = g.dir(home, "Pictures");
    let photos = g.dir(pictures, "Photos Library.photoslibrary");
    let originals = g.dir(photos, "originals");
    for d in 0..16 {
        let sub = g.dir(originals, &format!("{d:X}"));
        g.files(sub, "IMG_", "heic", 70, 1 * MB, 9 * MB, 2000);
        g.files(sub, "VID_", "mov", 6, 20 * MB, 900 * MB, 2000);
    }
    let derivatives = g.dir(photos, "resources");
    g.files(derivatives, "thumb-", "jpg", 400, 20 * KB, 600 * KB, 2000);
    let shots = g.dir(pictures, "Screenshots");
    g.files(shots, "Screenshot ", "png", 160, 200 * KB, 4 * MB, 500);

    let music = g.dir(home, "Music");
    let library = g.dir(music, "Music Library");
    for artist in [
        "Aurora Lane",
        "The Cartographers",
        "Midnight Static",
        "Juniper Hall",
        "Velvet Orbit",
    ] {
        let a = g.dir(library, artist);
        g.files(a, "Track ", "m4a", 24, 4 * MB, 14 * MB, 3000);
    }
    let logic = g.dir(music, "Logic");
    g.files(logic, "Session ", "logicx", 9, 200 * MB, 2 * GB, 800);

    let downloads = g.dir(home, "Downloads");
    g.file(downloads, "Xcode_17.xip", 9 * GB, 420);
    g.file(downloads, "ubuntu-26.04-desktop-arm64.iso", 6 * GB, 180);
    g.file(downloads, "Install macOS Installer.dmg", 14 * GB, 760);
    g.file(downloads, "Archive (old laptop).zip", 22 * GB, 1100);
    g.files(downloads, "invoice-", "pdf", 40, 80 * KB, 2 * MB, 900);
    g.files(downloads, "setup-", "pkg", 8, 30 * MB, 900 * MB, 600);

    let documents = g.dir(home, "Documents");
    for name in ["Taxes", "Contracts", "Research", "Manuals"] {
        let d = g.dir(documents, name);
        g.files(d, "doc-", "pdf", 50, 100 * KB, 30 * MB, 1500);
        g.files(d, "sheet-", "xlsx", 12, 30 * KB, 8 * MB, 1500);
    }

    let dev = g.dir(home, "Developer");
    for project in [
        "bytesprawl",
        "weather-api",
        "portfolio-site",
        "ml-experiments",
    ] {
        let p = g.dir(dev, project);
        let target = g.dir(
            p,
            if project == "portfolio-site" {
                "node_modules"
            } else {
                "target"
            },
        );
        g.files(target, "artifact-", "rlib", 120, 200 * KB, 90 * MB, 60);
        let src = g.dir(p, "src");
        g.files(src, "module_", "rs", 40, 2 * KB, 60 * KB, 60);
    }
    let datasets = g.dir(dev, "datasets");
    g.files(datasets, "shard-", "bin", 12, 1 * GB, 4 * GB, 300);

    let lib = g.dir(home, "Library");
    let caches = g.dir(lib, "Caches");
    for app in [
        "com.apple.Safari",
        "com.spotify.client",
        "Google",
        "com.microsoft.VSCode",
        "Homebrew",
    ] {
        let c = g.dir(caches, app);
        g.files(c, "blob-", "cache", 60, 50 * KB, 120 * MB, 30);
    }
    let dev_lib = g.dir(lib, "Developer");
    let xcode = g.dir(dev_lib, "Xcode");
    let derived = g.dir(xcode, "DerivedData");
    for p in ["App-abcd", "Widget-efgh", "Tests-ijkl"] {
        let d = g.dir(derived, p);
        g.files(d, "obj-", "o", 200, 100 * KB, 40 * MB, 200);
    }
    let sims = g.dir(dev_lib, "CoreSimulator");
    let devices = g.dir(sims, "Devices");
    for i in 0..9 {
        let d = g.dir(devices, &format!("SIM-{i:02}"));
        g.files(d, "data-", "img", 4, 300 * MB, 3 * GB, 900);
    }
    let containers = g.dir(lib, "Containers");
    let docker = g.dir(containers, "com.docker.docker");
    g.file(docker, "Docker.raw", 48 * GB, 20);
    let support = g.dir(lib, "Application Support");
    for app in ["Slack", "Discord", "Steam", "MobileSync"] {
        let a = g.dir(support, app);
        g.files(a, "store-", "db", 25, 1 * MB, 600 * MB, 400);
    }
    let mail = g.dir(lib, "Mail");
    g.files(mail, "mbox-", "db", 30, 5 * MB, 300 * MB, 1200);

    let shared = g.dir(users, "Shared");
    g.files(shared, "shared-", "dat", 10, 10 * MB, 400 * MB, 2000);

    let apps = g.dir(root, "Applications");
    for (app, lo, hi) in [
        ("Xcode.app", 3 * GB, 6 * GB),
        ("Logic Pro.app", 1 * GB, 2 * GB),
        ("Final Cut Pro.app", 800 * MB, 2 * GB),
        ("Docker.app", 400 * MB, 900 * MB),
        ("Photoshop.app", 800 * MB, 2 * GB),
        ("Slack.app", 100 * MB, 300 * MB),
        ("Visual Studio Code.app", 100 * MB, 300 * MB),
        ("Steam.app", 100 * MB, 300 * MB),
    ] {
        let a = g.dir(apps, app);
        let contents = g.dir(a, "Contents");
        g.files(contents, "Framework-", "dylib", 8, lo / 8, hi / 8, 300);
    }

    let library_root = g.dir(root, "Library");
    let audio = g.dir(library_root, "Application Support");
    let sounds = g.dir(audio, "Logic Sound Library");
    g.files(sounds, "Instrument-", "caf", 60, 50 * MB, 500 * MB, 1500);

    let system = g.dir(root, "System");
    let sys_lib = g.dir(system, "Library");
    g.files(sys_lib, "component-", "dylib", 120, 2 * MB, 200 * MB, 200);

    let private = g.dir(root, "private");
    let var = g.dir(private, "var");
    let vm = g.dir(var, "vm");
    g.file(vm, "sleepimage", 2 * GB, 2);
    g.files(vm, "swapfile", "", 3, 1 * GB, 2 * GB, 1);
    let logs = g.dir(var, "log");
    g.files(logs, "system-", "log", 40, 1 * MB, 90 * MB, 60);

    g.b.add_hidden(root, "Hidden space", 18 * GB);
    g.b.finish()
}

/// Total capacity reported for the sample disk.
pub const SAMPLE_CAPACITY: u64 = 494_384_795_648;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_is_deterministic_and_large() {
        let a = sample_disk();
        let b = sample_disk();
        assert_eq!(a.node(a.root()).size, b.node(b.root()).size);
        assert!(a.node(a.root()).size > 200 * GB);
        assert!(a.node(a.root()).size < SAMPLE_CAPACITY);
        assert!(a.len() > 3000);
    }
}
