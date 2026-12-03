//! Cleanup ideas: places that commonly hold space you can get back, found by
//! name and context in one walk of the tree. Nothing here deletes anything;
//! the app offers each group for the collector, where every item is reviewed.
//!
//! What is never suggested, however it's named:
//! - anything in the operating system's own folders (`/System`, `/Library`,
//!   `/private`, `/usr`, `/Applications`…, `C:\Windows`, `Program Files`,
//!   `ProgramData`), which belong to the system or to every user;
//! - anything inside an app, framework or plug-in bundle, or a Time Machine backup.
//!
//! Some items are offered but not ticked: Apple's own caches, iPhone backups and
//! old downloads, which only the user can judge.

use crate::tree::{NodeId, NodeKind, Tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Idea {
    /// node_modules, Rust target/, Xcode DerivedData, Python caches.
    BuildOutput,
    /// ~/Library/Caches and similar app caches.
    AppCaches,
    /// Downloaded packages tools fetch again when needed (pip, npm, NuGet…).
    PackageCaches,
    /// Disk images and installers that have sat around for a month.
    Installers,
    /// Downloads nobody has touched for a year.
    OldDownloads,
    /// iPhone and iPad backups made by Finder or iTunes.
    DeviceBackups,
}

impl Idea {
    pub const ALL: [Idea; 6] = [
        Idea::BuildOutput,
        Idea::AppCaches,
        Idea::PackageCaches,
        Idea::Installers,
        Idea::OldDownloads,
        Idea::DeviceBackups,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Idea::BuildOutput => "Build output and dependencies",
            Idea::AppCaches => "App caches",
            Idea::PackageCaches => "Package caches",
            Idea::Installers => "Old installers and disk images",
            Idea::OldDownloads => "Downloads untouched for a year",
            Idea::DeviceBackups => "iPhone and iPad backups",
        }
    }

    pub fn why(self) -> &'static str {
        match self {
            Idea::BuildOutput => {
                "node_modules, Rust target folders, Xcode DerivedData and device support files, Python caches. Your tools rebuild them when needed (the next build takes longer)."
            }
            Idea::AppCaches => {
                "App caches, temporary files, shader caches and crash dumps. Apps recreate what they need; quit them first."
            }
            Idea::PackageCaches => {
                "Packages that pip, npm, Yarn, Go, NuGet and Cargo downloaded. They're fetched again when a project needs them (needs a connection)."
            }
            Idea::Installers => {
                ".dmg, .pkg, .iso and .msi files older than a month: usually already installed."
            }
            Idea::OldDownloads => "Files in Downloads that haven't changed in a year.",
            Idea::DeviceBackups => {
                "Local backups of iPhones and iPads. Delete only ones you don't need (or if you back up to iCloud)."
            }
        }
    }
}

/// One idea with the items it found, largest first.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub idea: Idea,
    pub items: Vec<NodeId>,
    pub size: u64,
    /// Items offered but not ticked until the user picks them.
    pub unticked: Vec<NodeId>,
}

impl Suggestion {
    /// Whether `id` starts out ticked.
    pub fn ticked(&self, id: NodeId) -> bool {
        !self.unticked.contains(&id)
    }
}

/// Top-level folders of a disk that belong to the operating system (macOS,
/// Linux, Windows). Nothing in them is suggested.
const SYSTEM: &[&str] = &[
    "System",
    "Library",
    "private",
    "usr",
    "bin",
    "sbin",
    "opt",
    "cores",
    "Applications",
    "etc",
    "var",
    "tmp",
    "boot",
    "proc",
    "sys",
    "snap",
    "dev",
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "System Volume Information",
    "$Recycle.Bin",
    "Recovery",
];

/// Whether a folder is a bundle the user sees as one file (an app, a plug-in)
/// or a backup whose insides only its owner should touch.
pub fn is_package(name: &str) -> bool {
    ext_is(
        name,
        &[
            "app",
            "framework",
            "bundle",
            "plugin",
            "kext",
            "appex",
            "xpc",
            "backupdb",
            "sparsebundle",
        ],
    )
}

/// Whether `name`'s extension (after the last dot) is one of `exts` (lowercase),
/// ignoring case. No allocation: this runs for every node of a disk.
fn ext_is(name: &str, exts: &[&str]) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, e)| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// How many folders deep the tree's root sits on its disk ("/" and "C:\" are 0).
fn root_depth(tree: &Tree) -> usize {
    tree.root_path
        .split(['/', '\\'])
        .filter(|c| !c.is_empty() && !c.ends_with(':'))
        .count()
}

const DAY: i64 = 86_400;

/// Ideas for the subtree under `under`, biggest first; empty groups are left out.
/// Matches don't nest: a folder that matches isn't searched further.
pub fn suggestions(tree: &Tree, under: NodeId, now: i64) -> Vec<Suggestion> {
    let base = root_depth(tree);
    let lineage = tree.lineage(under);
    // Inside a system folder or a package, nothing is suggested at all.
    let blocked = |id: NodeId, depth: usize| {
        let name = tree.node(id).name;
        (depth == 1 && tree.on_disk && SYSTEM.contains(&name))
            || (tree.node(id).is_dir() && is_package(name))
    };
    if lineage
        .iter()
        .enumerate()
        .any(|(d, &a)| blocked(a, base + d))
    {
        return Vec::new();
    }
    if tree.node(under).kind == NodeKind::Hidden {
        return Vec::new();
    }
    let under_depth = base + lineage.len() - 1;
    // Each thread collects into its own lists. Returns whether to look inside.
    let parts = tree.par_walk_pruned(
        under,
        || (vec![Vec::new(); Idea::ALL.len()], Vec::new()),
        |(found, unticked): &mut (Vec<Vec<NodeId>>, Vec<NodeId>), id, rel| {
            let depth = under_depth + rel as usize;
            let n = tree.node(id);
            if n.kind == NodeKind::Hidden || blocked(id, depth) {
                return false;
            }
            let Some(idea) = classify(tree, id, now) else {
                return true;
            };
            let slot = &mut found[Idea::ALL.iter().position(|&i| i == idea).expect("listed")];
            // The user's own Library/Caches, one app at a time.
            if idea == Idea::AppCaches && n.name == "Caches" && is_home_library(tree, id) {
                for &c in tree.children(id) {
                    if tree.node(c).kind != NodeKind::Hidden {
                        slot.push(c);
                        if tree.node(c).name.starts_with("com.apple.") {
                            unticked.push(c);
                        }
                    }
                }
                return false;
            }
            // Old downloads and phone backups: only the user knows. Apple's own
            // caches (its apps' containers too) are offered but left alone.
            if matches!(idea, Idea::OldDownloads | Idea::DeviceBackups)
                || (idea == Idea::AppCaches && in_apple_folder(tree, id))
            {
                unticked.push(id);
            }
            slot.push(id);
            false
        },
    );
    let mut found: Vec<Vec<NodeId>> = vec![Vec::new(); Idea::ALL.len()];
    let mut unticked = Vec::new();
    for (f, u) in parts {
        for (all, part) in found.iter_mut().zip(f) {
            all.extend(part);
        }
        unticked.extend(u);
    }
    let mut out: Vec<Suggestion> = Idea::ALL
        .iter()
        .zip(found)
        .filter(|(_, items)| !items.is_empty())
        .map(|(&idea, mut items)| {
            // Biggest first; the walk ran on several threads, so ties go by id.
            items.sort_by_key(|&i| (std::cmp::Reverse(tree.node(i).size), i));
            let size = items.iter().map(|&i| tree.node(i).size).sum();
            let unticked = unticked
                .iter()
                .copied()
                .filter(|u| items.contains(u))
                .collect();
            Suggestion {
                idea,
                items,
                size,
                unticked,
            }
        })
        .filter(|s| s.size > 0)
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.size));
    out
}

/// `<home>/Library/Caches` on a Mac: under `/Users/<name>` (or a scan of the home folder).
fn is_home_library(tree: &Tree, id: NodeId) -> bool {
    let up = |id: Option<NodeId>| id.and_then(|i| tree.node(i).parent);
    let home = up(tree.node(id).parent);
    match up(home) {
        Some(users) => tree.node(users).name == "Users",
        None => home.is_some_and(|h| h == tree.root() && tree.root_path.contains("/Users/")),
    }
}

/// Inside a folder named for an Apple app or service (`com.apple.…`).
fn in_apple_folder(tree: &Tree, id: NodeId) -> bool {
    tree.lineage(id)
        .iter()
        .any(|&a| tree.node(a).name.starts_with("com.apple."))
}

fn classify(tree: &Tree, id: NodeId, now: i64) -> Option<Idea> {
    let n = tree.node(id);
    let parent = n.parent.map(|p| tree.node(p).name).unwrap_or("");
    let grandparent = n
        .parent
        .and_then(|p| tree.node(p).parent)
        .map(|g| tree.node(g).name)
        .unwrap_or("");
    let sibling = |name: &str| {
        n.parent
            .is_some_and(|p| tree.children(p).iter().any(|&s| tree.node(s).name == name))
    };
    let old = |days: i64| n.modified.is_some_and(|m| now - m > days * DAY);
    if n.is_dir() {
        let idea = match n.name {
            "node_modules" | "DerivedData" | "__pycache__" | ".pytest_cache" | ".mypy_cache"
            | ".next" => Some(Idea::BuildOutput),
            "target" if sibling("Cargo.toml") => Some(Idea::BuildOutput),
            "caches" if parent == ".gradle" => Some(Idea::BuildOutput),
            // Xcode copies debug symbols per device OS; it copies them again on the next connect.
            "iOS DeviceSupport" | "watchOS DeviceSupport" | "tvOS DeviceSupport"
                if parent == "Xcode" =>
            {
                Some(Idea::BuildOutput)
            }
            "Caches" if parent == "CoreSimulator" => Some(Idea::AppCaches),
            "Caches" if parent == "Library" => Some(Idea::AppCaches),
            // Windows: %LOCALAPPDATA%\Temp and the browser cache; Linux: ~/.cache.
            "Temp" if parent == "Local" && grandparent == "AppData" => Some(Idea::AppCaches),
            "INetCache" => Some(Idea::AppCaches),
            // Graphics drivers' shader caches and crash dumps (Windows).
            "DXCache" if parent == "NVIDIA" => Some(Idea::AppCaches),
            "D3DSCache" | "CrashDumps" if parent == "Local" => Some(Idea::AppCaches),
            // Package managers' download caches.
            "cache" if parent == "pip" => Some(Idea::PackageCaches),
            "npm-cache" | "go-build" => Some(Idea::PackageCaches),
            "_cacache" if parent == ".npm" => Some(Idea::PackageCaches),
            "packages" if parent == ".nuget" => Some(Idea::PackageCaches),
            "registry" if parent == ".cargo" => Some(Idea::PackageCaches),
            "Cache" if parent == "Yarn" => Some(Idea::PackageCaches),
            ".cache" if grandparent == "home" => Some(Idea::AppCaches),
            "Backup" if parent == "MobileSync" => Some(Idea::DeviceBackups),
            // A folder's time is its newest file's, so this means nothing inside changed.
            _ if parent == "Downloads" && old(365) => Some(Idea::OldDownloads),
            _ => None,
        };
        return idea;
    }
    // Installers an app or the system keeps (in a Library or AppData folder)
    // are its business, not leftovers.
    let in_library = || {
        tree.lineage(id)
            .iter()
            .any(|&a| matches!(tree.node(a).name, "Library" | "AppData"))
    };
    if ext_is(n.name, &["dmg", "pkg", "iso", "msi"]) && old(30) && !in_library() {
        return Some(Idea::Installers);
    }
    if parent == "Downloads" && old(365) {
        return Some(Idea::OldDownloads);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TreeBuilder;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn finds_ideas_without_nesting() {
        let mut b = TreeBuilder::new("r", "/r", true);
        let fresh = Some(NOW - DAY);
        let stale = Some(NOW - 400 * DAY);
        b.add_path("code/web/node_modules/react/index.js", 500, fresh);
        b.add_path("code/web/node_modules/a/node_modules/b/x.js", 100, fresh);
        b.add_path("code/rusty/Cargo.toml", 1, fresh);
        b.add_path(
            "Library/Developer/Xcode/iOS DeviceSupport/17.0/Symbols/x",
            50,
            fresh,
        );
        b.add_path("code/rusty/target/release/app", 9_000, fresh);
        b.add_path("code/other/target/notes.txt", 50, fresh);
        b.add_path("Library/Caches/com.app/blob", 2_000, fresh);
        b.add_path("AppData/Local/Temp/setup.tmp", 300, fresh);
        b.add_path("AppData/Roaming/Temp/keep.txt", 300, fresh);
        b.add_path("home/me/.cache/pip/wheel", 200, fresh);
        b.add_path("AppData/Local/NVIDIA/DXCache/x.bin", 900, fresh);
        b.add_path("AppData/Local/pip/cache/http/y", 700, fresh);
        b.add_path(".nuget/packages/newtonsoft/z.nupkg", 600, fresh);
        b.add_path(".cargo/registry/cache/crate.crate", 500, fresh);
        b.add_path(
            "Library/Application Support/MobileSync/Backup/abc/Manifest.db",
            7_000,
            stale,
        );
        b.add_path("Downloads/Installer.dmg", 3_000, Some(NOW - 40 * DAY));
        b.add_path("Downloads/new.dmg", 3_000, fresh);
        b.add_path("Downloads/old.pdf", 400, stale);
        b.add_path("Downloads/old-project/a.txt", 100, stale);
        b.add_path("Downloads/live-project/a.txt", 100, stale);
        b.add_path("Downloads/live-project/b.txt", 100, fresh);
        b.add_path("Downloads/recent.pdf", 400, fresh);
        let t = b.finish();
        let s = suggestions(&t, t.root(), NOW);
        let summary: Vec<(Idea, u64, usize)> =
            s.iter().map(|s| (s.idea, s.size, s.items.len())).collect();
        assert_eq!(
            summary,
            vec![
                (Idea::BuildOutput, 9_650, 3),
                (Idea::DeviceBackups, 7_000, 1),
                (Idea::AppCaches, 3_400, 4),
                (Idea::Installers, 3_000, 1),
                (Idea::PackageCaches, 1_800, 3),
                (Idea::OldDownloads, 500, 2),
            ]
        );
        // Nested node_modules count once, through the outer folder; a target
        // folder without Cargo.toml next to it isn't build output.
        let names: Vec<String> = s[0].items.iter().map(|&i| t.rel_path(i)).collect();
        assert_eq!(
            names,
            [
                "code/rusty/target",
                "code/web/node_modules",
                "Library/Developer/Xcode/iOS DeviceSupport"
            ]
        );
        // Inside a matched folder, nothing more is suggested.
        let nm = t.search(t.root(), "node_modules", 1)[0];
        assert!(
            suggestions(&t, nm, NOW)
                .iter()
                .all(|s| s.idea == Idea::BuildOutput)
        );
    }

    #[test]
    fn leaves_system_folders_and_bundles_alone() {
        let mut b = TreeBuilder::new("Macintosh HD", "/", true);
        let fresh = Some(NOW - DAY);
        let old = Some(NOW - 60 * DAY);
        b.add_path("Library/Caches/com.apple.x/blob", 900, fresh);
        b.add_path("System/Library/Caches/y", 900, fresh);
        b.add_path("private/var/folders/node_modules/z", 900, fresh);
        b.add_path(
            "Applications/Tool.app/Contents/Resources/node_modules/a.js",
            900,
            fresh,
        );
        b.add_path("Library/Apple/usr/share/rosetta.pkg", 900, old);
        b.add_path(
            "Users/me/Library/Application Support/App/update.dmg",
            900,
            old,
        );
        b.add_path("Users/me/Desktop/Kit.app/Contents/setup.dmg", 900, old);
        b.add_path("Users/me/Desktop/old.dmg", 800, old);
        b.add_path("Users/me/Library/Caches/com.apple.Safari/c", 300, fresh);
        b.add_path("Users/me/Library/Caches/com.spotify.client/c", 500, fresh);
        b.add_path(
            "Users/me/Library/Containers/com.apple.mail/Data/Library/Caches/m",
            200,
            fresh,
        );
        b.add_path(
            "Users/me/Library/Containers/com.tool/Data/Library/Caches/t",
            100,
            fresh,
        );
        b.add_path("Users/me/Downloads/ancient.zip", 50, Some(NOW - 400 * DAY));
        let t = b.finish();
        let s = suggestions(&t, t.root(), NOW);
        let picked = |idea: Idea| -> Vec<(String, bool)> {
            s.iter().find(|s| s.idea == idea).map_or(Vec::new(), |s| {
                s.items
                    .iter()
                    .map(|&i| (t.rel_path(i), s.ticked(i)))
                    .collect()
            })
        };
        assert_eq!(picked(Idea::BuildOutput), vec![]);
        assert_eq!(
            picked(Idea::Installers),
            vec![("Users/me/Desktop/old.dmg".to_string(), true)]
        );
        assert_eq!(
            picked(Idea::AppCaches),
            vec![
                (
                    "Users/me/Library/Caches/com.spotify.client".to_string(),
                    true
                ),
                (
                    "Users/me/Library/Caches/com.apple.Safari".to_string(),
                    false
                ),
                (
                    "Users/me/Library/Containers/com.apple.mail/Data/Library/Caches".to_string(),
                    false
                ),
                (
                    "Users/me/Library/Containers/com.tool/Data/Library/Caches".to_string(),
                    true
                ),
            ]
        );
        assert_eq!(
            picked(Idea::OldDownloads),
            vec![("Users/me/Downloads/ancient.zip".to_string(), false)]
        );
        // Looking at a system folder itself: nothing.
        let lib = t
            .children(t.root())
            .iter()
            .copied()
            .find(|&c| t.node(c).name == "Library")
            .unwrap();
        assert!(suggestions(&t, lib, NOW).is_empty());
    }
}
