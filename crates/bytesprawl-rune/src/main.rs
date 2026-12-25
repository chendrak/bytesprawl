//! Bytesprawl with its UI drawn by Rune (https://github.com/anomalyco/rune): the app the
//! releases ship. The scanner, report model, collector rules and OS integrations live in
//! `sprawl-core` and the `bytesprawl` library; this crate only has the screens.
//!
//! `cargo run --release` (from the workspace root) opens the window; `-- --sample` opens the
//! sample disk and `-- <folder>` scans a folder. Rune's headless tooling works too:
//! `bytesprawl-rune --snap out.png --scene sample --size 1200x780`, in a build with this
//! crate's `tooling` feature (`cargo run --features tooling -- --snap ...`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod chart;
mod menus;
mod panels;
mod prefs;
mod state;
mod style;
mod tray;
mod ui;

#[cfg(test)]
mod regressions;
#[cfg(test)]
mod tests;

use sprawl_core::layout::Segment;
use bytesprawl::theme::ColorMode;
use rune::{AppSpec, Key, KeyEvent, MenuItem, RunOptions, Tx, WindowOptions, WindowSpec};
use state::{App, Tab, ViewMode};

/// The main window, so its close hook can bring it back to ask before quitting.
static MAIN: std::sync::OnceLock<rune::AppHandle<App>> = std::sync::OnceLock::new();
/// Whether a tray icon keeps Bytesprawl running with its window closed.
static HAS_TRAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn init() -> App {
    // Screenshots start from a fresh install; the real app from saved settings and scans.
    let mut app = if headless() { App::new() } else { App::load() };
    app.remote = tray::inbox();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--sample") {
        app.open_sample();
    } else if let Some(folder) = args
        .iter()
        .map(std::path::PathBuf::from)
        .find(|p| p.is_dir())
    {
        // `bytesprawl-rune ~/Downloads` (or "Open with") scans that folder.
        app.scan_on_start = Some(folder);
    }
    app
}

/// The window closed. Without a tray icon that quits, unless work would be lost: then the
/// window comes back and asks first (Rune can't refuse a close).
fn on_close(s: &mut App, tx: &mut Tx) {
    use std::sync::atomic::Ordering;
    if rune::quitting() || HAS_TRAY.load(Ordering::Relaxed) {
        return;
    }
    if s.quit_warning().is_some() {
        s.quit_prompt = true;
        if let Some(main) = MAIN.get() {
            main.open();
        }
        return;
    }
    tx.quit();
}

fn on_key(s: &mut App, e: &KeyEvent, tx: &mut Tx) -> bool {
    let m = e.mods;
    // Dialogs and menus first: Esc closes the topmost.
    if e.key == Key::Escape {
        if s.context.is_some() {
            s.context = None;
        } else if s.crumb_menu.is_some() {
            s.crumb_menu = None;
        } else if s.quit_prompt {
            s.quit_prompt = false;
        } else if s.collector.review.is_some() {
            s.collector.review = None;
        } else if s.show_help {
            s.show_help = false;
        } else if s.color_open {
            s.color_open = false;
        } else if s.only_type.is_some() {
            s.only_type = None;
            s.sync();
        } else {
            return false;
        }
        return true;
    }
    if s.quit_prompt || s.collector.review.is_some() {
        return false;
    }
    if let Key::Text(t) = &e.key
        && t == "?"
    {
        s.show_help = !s.show_help;
        return true;
    }
    if s.report.is_none() {
        return false;
    }
    let is_cmd = |c: char| e.key == Key::Command(c);
    // The item under the mouse, else the one picked with the arrow keys.
    let target = s
        .hovered
        .and_then(Segment::node)
        .or_else(|| s.report.as_ref().and_then(|r| r.selection()));
    let center = s.report.as_ref().map(|r| r.center).expect("report");
    if is_cmd('r') || e.key == Key::Function(5) {
        s.rescan(center);
        return true;
    }
    // Finder's habits: ⌘I for Get Info, ⌘⌫ to put an item aside (here: collect it).
    if is_cmd('i') {
        if bytesprawl::platform::HAS_QUICK_LOOK
            && s.on_disk()
            && let Some(id) = target
        {
            s.act(id, "info", tx);
        }
        return true;
    }
    if e.key == Key::Backspace && m.cmd {
        if let Some(id) = target {
            s.collect(id);
        }
        return true;
    }
    let step = |s: &mut App, n: isize, tx: &mut Tx| {
        if let Some(r) = &mut s.report {
            r.select_step(n);
            if let Some(id) = r.selection() {
                tx.scroll_into_view(format!("row-{id}"));
            }
        }
    };
    match &e.key {
        Key::Backspace => s.nav(|r| r.up()),
        Key::Up if m.alt => s.nav(|r| r.up()),
        Key::Left if m.alt || m.cmd => s.nav(|r| r.back()),
        Key::Right if m.alt || m.cmd => s.nav(|r| r.forward()),
        Key::Command('[') => s.nav(|r| r.back()),
        Key::Command(']') => s.nav(|r| r.forward()),
        Key::Down => step(s, 1, tx),
        Key::Up => step(s, -1, tx),
        Key::PageDown => step(s, 10, tx),
        Key::PageUp => step(s, -10, tx),
        Key::Left => {
            // Up a level, keeping the folder we came from picked.
            s.nav(|r| {
                let from = r.center;
                r.up();
                if r.center != from {
                    r.selected = Some(from);
                }
            });
        }
        Key::Right => match s.report.as_ref().and_then(|r| r.selection()) {
            Some(id) => s.open(id),
            None => return false,
        },
        Key::Enter => match target {
            Some(id) => s.open(id),
            None => return false,
        },
        Key::Text(_) if m.cmd || m.ctrl || m.alt => return false,
        Key::Text(t) => match t.to_ascii_lowercase().as_str() {
            " " if bytesprawl::platform::HAS_QUICK_LOOK && s.on_disk() => match target {
                Some(id) => s.act(id, "quicklook", tx),
                None => return false,
            },
            "t" => {
                s.view = if s.view == ViewMode::Sunburst {
                    ViewMode::Treemap
                } else {
                    ViewMode::Sunburst
                };
                s.hovered = None;
            }
            "1" => s.color = ColorMode::Folder,
            "2" => s.color = ColorMode::Kind,
            "3" => s.color = ColorMode::Age,
            "4" => {
                s.color = ColorMode::Changes;
                s.want_previous();
            }
            "c" => match target {
                Some(id) => s.collect(id),
                None => return false,
            },
            "r" if s.on_disk() => match target {
                Some(id) => s.act(id, "reveal", tx),
                None => return false,
            },
            _ => return false,
        },
        _ => return false,
    }
    true
}

// ---------------------------------------------------------------- scenes for headless snapshots

/// A fixed disk list, so home screenshots don't show the machine they ran on.
fn demo_disks(s: &mut App) {
    use bytesprawl::platform::DiskInfo;
    let gb = 1_000_000_000u64;
    let disk =
        |name: &str, mount: &str, kind: &str, total: u64, available: u64, removable: bool| {
            DiskInfo {
                name: name.into(),
                mount: mount.into(),
                total,
                available,
                removable,
                kind: kind.into(),
                free: None,
            }
        };
    s.refresh_disks = false;
    s.disks = vec![
        disk("Macintosh HD", "/", "SSD", 494 * gb, 61 * gb, false),
        disk(
            "Archive",
            "/Volumes/Archive",
            "HDD",
            2000 * gb,
            1240 * gb,
            false,
        ),
        disk(
            "SD Card",
            "/Volumes/SD Card",
            "Disk",
            128 * gb,
            9 * gb,
            true,
        ),
    ];
}

/// The macOS home screen: each disk offers a scan as administrator.
fn home_admin(s: &mut App) {
    demo_disks(s);
    s.frozen_now = Some(sprawl_core::demo::NOW);
    s.admin_scan = true;
}

/// The home screen with recent folders and the Windows administrator card.
fn home_recent(s: &mut App) {
    use bytesprawl::settings::RecentScan;
    demo_disks(s);
    s.frozen_now = Some(sprawl_core::demo::NOW);
    s.admin_hint = true;
    let day = 86_400;
    let gb = 1_000_000_000;
    s.recent = vec![
        RecentScan {
            path: "/usr/share".into(),
            size: 38 * gb,
            files: 4_210,
            scanned_at: sprawl_core::demo::NOW - 2 * day,
            pinned: true,
        },
        RecentScan {
            path: "/usr/lib".into(),
            size: 112 * gb,
            files: 802_311,
            scanned_at: sprawl_core::demo::NOW - 9 * day,
            pinned: false,
        },
    ];
    s.freed_total = 12 * gb;
}

/// A disk scan in progress: walking folders, or (`Some(thousandths)`) reading
/// the NTFS file table, where sizes only arrive at the end.
fn scanning_demo(s: &mut App, table: Option<u32>) {
    use std::sync::atomic::Ordering::Relaxed;
    let gb = 1_000_000_000u64;
    let job =
        bytesprawl::platform::ScanJob::frozen("Local Disk (C:)".into(), Some(400 * gb), |p| {
            if let Some(t) = table {
                p.reading_table.store(true, Relaxed);
                p.table_read.store(t, Relaxed);
            } else {
                p.files.store(812_406, Relaxed);
                p.dirs.store(96_117, Relaxed);
                p.bytes.store(163 * gb, Relaxed);
            }
        });
    s.start_scan(job, Some(512 * gb));
}

fn tree_open(s: &mut App) {
    sample(s);
    let r = s.report.as_ref().expect("sample");
    let kids: Vec<_> = r.tree.children(r.center).iter().take(2).copied().collect();
    let grandkid = r.tree.children(kids[0]).first().copied();
    s.expanded.extend(kids);
    s.expanded.extend(grandkid);
}

fn context_open(s: &mut App) {
    hover_first(s);
    if let Some(Segment::Node(id)) = s.hovered {
        s.context = Some((id, rune::PointerPress { x: 520.0, y: 330.0 }));
    }
}

fn sample(s: &mut App) {
    s.frozen_now = Some(sprawl_core::demo::NOW);
    s.open_sample();
}

/// The Types tab with one file type open.
fn type_open(s: &mut App) {
    sample(s);
    s.tab = Tab::Types;
    s.only_type = Some(sprawl_core::Category::Archive);
    s.sync();
}

fn hover_first(s: &mut App) {
    sample(s);
    let r = s.report.as_ref().expect("sample");
    let first = r.tree.children(r.center)[0];
    s.hovered = Some(Segment::Node(first));
}

/// The sample disk with duplicates found (made up from its largest files).
fn duplicates_found(s: &mut App) {
    use sprawl_core::dupes::{Group, Member};
    sample(s);
    let r = s.report.as_mut().expect("sample");
    let ids = r.tree.largest_files(r.center, 6);
    let member = |r: &bytesprawl::report::Report, id| Member {
        id,
        path: r.tree.full_path(id).into(),
        gain: r.tree.node(id).size,
    };
    let groups = ids
        .chunks(2)
        .map(|p| Group {
            len: r.tree.node(p[0]).size,
            keep: member(r, p[0]),
            copies: vec![member(r, p[1])],
        })
        .collect();
    r.dupes = bytesprawl::dupes::Dupes::Found {
        groups,
        can_clone: true,
    };
}

fn collected(s: &mut App) {
    sample(s);
    let r = s.report.as_ref().expect("sample");
    let ids: Vec<_> = r.tree.largest_files(r.center, 3);
    for id in ids {
        s.collect(id);
    }
}

/// Whether Rune's headless tooling is drawing (no tray icon then).
fn headless() -> bool {
    std::env::args().any(|a| {
        matches!(
            a.as_str(),
            "--snap" | "--tree" | "--trace" | "--script" | "--golden" | "--at"
        )
    })
}

/// Where a crash's message goes: an app started from the Finder or Explorer has nowhere to
/// print it, and macOS keeps no report when a panic ends the app.
fn crash_log() -> Option<std::path::PathBuf> {
    let home = |v: &str| std::env::var_os(v).map(std::path::PathBuf::from);
    if cfg!(target_os = "macos") {
        home("HOME").map(|h| h.join("Library/Logs/Bytesprawl"))
    } else if cfg!(windows) {
        home("LOCALAPPDATA").map(|h| h.join("Bytesprawl"))
    } else {
        home("XDG_STATE_HOME")
            .or_else(|| home("HOME").map(|h| h.join(".local/state")))
            .map(|h| h.join("bytesprawl"))
    }
    .map(|d| d.join("crash.log"))
}

/// Appends every panic, with a backtrace, to `crash_log()` before the default hook prints it.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(path) = crash_log() {
            let trace = std::backtrace::Backtrace::force_capture();
            let when = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let _ = path.parent().map(std::fs::create_dir_all);
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                use std::io::Write;
                let _ = writeln!(
                    f,
                    "--- {} (unix {when}) {info}\n{trace}",
                    env!("CARGO_PKG_VERSION")
                );
            }
        }
        default(info);
    }));
}

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,bytesprawl=info,sprawl_core=info"),
    )
    .init();
    log_panics();
    // Headless scan, the entry point "Scan as administrator" starts elevated (see
    // `bytesprawl::platform::scan_as_admin`).
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--scan-to") {
        let result = bytesprawl::headless::ScanRequest::parse(&args)
            .and_then(|r| bytesprawl::headless::scan_to_file(&r));
        if let Err(e) = result {
            eprintln!("bytesprawl: {e}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }
    // Title bar, taskbar and Alt+Tab use the icon build.rs embeds (resource 1).
    #[cfg(windows)]
    rune::set_app_icon_resource(1);
    let spec = AppSpec::<App> {
        min_size: Some((720.0, 480.0)),
        poll: Some(|s, clock, tx| s.poll(clock, tx)),
        on_key: Some(on_key),
        scenes: &[
            ("home", demo_disks),
            ("sample", sample),
            ("hover", hover_first),
            ("treemap", |s| {
                sample(s);
                s.view = ViewMode::Treemap;
            }),
            ("largest", |s| {
                sample(s);
                s.tab = Tab::Largest;
                s.sync();
            }),
            ("types", |s| {
                sample(s);
                s.color = bytesprawl::theme::ColorMode::Kind;
                s.tab = Tab::Types;
                s.sync();
            }),
            ("type-files", type_open),
            ("type-files-narrow", |s| {
                type_open(s);
                s.window_w = 720.0;
            }),
            ("collector", collected),
            ("review", |s| {
                collected(s);
                s.open_review();
            }),
            ("cleanup", |s| {
                duplicates_found(s);
                s.tab = Tab::Cleanup;
                s.dupes_open = true;
                s.sync();
                if let Some(i) = s.ideas.first() {
                    s.open_lists.insert(i.idea as u8);
                }
            }),
            ("changes", |s| {
                // As a scan from disk: the Changes tab shows, waiting for a kept scan.
                sample(s);
                if let Some(r) = &mut s.report {
                    r.tree.on_disk = true;
                }
                s.tab = Tab::Changes;
                s.previous = state::PreviousState::None;
                s.sync();
            }),
            ("notes", |s| {
                // A disk scan missing Full Disk Access (macOS): the sidebar's notes.
                sample(s);
                if let Some(r) = &mut s.report {
                    r.tree.on_disk = true;
                }
                s.fda = Some(false);
            }),
            ("narrow", |s| {
                // Snapshots draw before the first layout reports the window's width.
                sample(s);
                s.window_w = 760.0;
            }),
            ("help", |s| {
                sample(s);
                s.show_help = true;
            }),
            ("age", |s| {
                sample(s);
                s.color = ColorMode::Age;
            }),
            ("home-recent", home_recent),
            ("home-admin", home_admin),
            ("scanning", |s| scanning_demo(s, None)),
            ("scanning-table", |s| scanning_demo(s, Some(420))),
            ("duplicates", |s| {
                duplicates_found(s);
                s.tab = Tab::Cleanup;
                s.sync();
            }),
            ("tree", tree_open),
            ("context", context_open),
        ],
        ..AppSpec::new("Bytesprawl", (1200.0, 780.0), init, ui::view)
    };
    let has_tray = !headless() && tray::start();
    let mut main_app = menus::menu_bar(rune::App::new(spec).chrome(rune::Chrome {
        full_size_content: true,
        traffic_lights: Some(ui::TRAFFIC_LIGHTS),
        // Only the toolbar (and the strip on screens without one) moves the window, so the
        // toolbar's buttons under the title bar stay clickable.
        drag_regions: true,
    }))
    .menu_item(MenuItem::new("Quick Scan Window", tray::quick_scan_item).menu("File"))
    .menu_item(
        MenuItem::new("Quick Scan", tray::quick_scan_item)
            .id("dock-quick")
            .dock(),
    );
    // With a tray icon, closing the window leaves Bytesprawl in the tray; without one it quits
    // (see `on_close`). Quitting saves settings and the open scan.
    HAS_TRAY.store(has_tray, std::sync::atomic::Ordering::Relaxed);
    main_app = main_app
        .keep_running()
        .on_close(on_close)
        .on_quit(|s, _| s.on_quit());
    let _ = MAIN.set(main_app.handle());
    let mini = rune::App::new(tray::mini_spec()).windowless();
    tray::link(main_app.handle(), mini.handle());
    rune::run_windows_with(RunOptions::default(), move |displays| {
        // The quick-scan window sits in the corner the tray is usually in.
        let (w, h) = tray::MINI_SIZE;
        let position = displays
            .iter()
            .find(|d| d.primary)
            .or(displays.first())
            .map(|d| {
                let (pw, ph) = ((w as f64 * d.scale) as i32, (h as f64 * d.scale) as i32);
                let margin = (12.0 * d.scale) as i32;
                let x = d.position.0 + d.size.0 as i32 - pw - margin;
                let y = if cfg!(windows) {
                    d.position.1 + d.size.1 as i32 - ph - (56.0 * d.scale) as i32
                } else {
                    d.position.1 + (40.0 * d.scale) as i32
                };
                (x, y)
            });
        vec![
            WindowSpec::from_app("main", main_app).boxed(),
            WindowSpec::from_app("quick", mini)
                .options({
                    let o = WindowOptions::default()
                        .borderless(true)
                        .always_on_top(true)
                        .resizable(false)
                        .min_size((w, h))
                        .max_size((w, h));
                    match position {
                        Some(p) => o.position(p),
                        None => o,
                    }
                })
                .on_focus(tray::mini_focus)
                .boxed(),
        ]
    });
}
