//! Menus: the app's menu bar (macOS), and the right-click menu on chart segments and list rows,
//! native on macOS and drawn by rune-kit elsewhere.

use crate::state::{App, ViewMode};
use sprawl_core::NodeId;
use bytesprawl::platform;
use rune::{El, MenuItem, PointerPress, PopupItem, PopupMenu, Tx, el};
use rune_kit::{Kit, Menu, MenuItem as KitItem};

/// One right-click choice: its action id (`App::act`), title and whether it's enabled.
/// `None` is a separator.
type Entry = Option<(&'static str, String, bool)>;

fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Show in Finder"
    } else if cfg!(windows) {
        "Show in Explorer"
    } else {
        "Show in File Manager"
    }
}

/// What the menu offers for `id`, in order.
pub fn entries(s: &App, id: NodeId) -> Vec<Entry> {
    let Some(r) = &s.report else {
        return Vec::new();
    };
    let n = r.tree.node(id);
    let disk = r.tree.on_disk;
    let mac = platform::HAS_QUICK_LOOK;
    let mut out: Vec<Entry> = Vec::new();
    if n.is_dir() {
        out.push(Some(("open", "Open".into(), true)));
    } else if disk {
        out.push(Some(("open", "Open with Default App".into(), true)));
    }
    out.push(Some((
        "collect",
        "Add to Collector".into(),
        !s.is_collected(id),
    )));
    out.push(None);
    if disk {
        out.push(Some(("reveal", reveal_label().into(), true)));
        if mac {
            out.push(Some(("quicklook", "Quick Look".into(), true)));
            out.push(Some(("info", "Get Info".into(), true)));
        }
    }
    out.push(Some(("copy", "Copy Path".into(), true)));
    if disk && n.is_dir() {
        out.push(None);
        out.push(Some(("rescan", "Rescan".into(), s.scan.is_none())));
        if n.parent.is_some() {
            out.push(Some(("scan", "Scan Only This Folder".into(), true)));
        }
    }
    if n.is_dir() {
        out.push(Some((
            "export",
            "Export as CSV…".into(),
            s.exporting.is_none(),
        )));
    }
    out
}

/// Opens the right-click menu for `id` at a window point.
pub fn context(s: &mut App, id: NodeId, at: PointerPress, tx: &mut Tx) {
    if !rune::popup_menu_supported() {
        s.context = Some((id, at));
        return;
    }
    let mut menu = PopupMenu::new();
    for e in entries(s, id) {
        menu = match e {
            Some((action, title, enabled)) => {
                menu.item(PopupItem::new(action, title).enabled(enabled))
            }
            None => menu.separator(),
        };
    }
    tx.popup_menu(
        menu,
        at,
        move |s: &mut App, picked: Option<&str>, tx: &mut Tx| {
            if let Some(action) = picked {
                s.act(id, action, tx);
            }
        },
    );
}

/// The drawn menu, where there's no native one. Returns its (empty) anchor for the tree.
pub fn context_overlay(s: &App, k: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let (id, at) = s.context?;
    let r = s.report.as_ref()?;
    if !r.tree.is_attached(id) {
        return None;
    }
    let mut menu = Menu::new("context")
        .trigger(el().key("context-anchor"))
        .open(true)
        .at(at.x, at.y)
        .min_width(200.0)
        .on_close(|s: &mut App| s.context = None)
        .group_label(r.tree.node(id).name.to_string());
    let mut last_sep = true;
    for e in entries(s, id) {
        match e {
            Some((action, title, enabled)) => {
                last_sep = false;
                menu = menu.item(
                    KitItem::new(title)
                        .disabled(!enabled)
                        .on_select_tx(move |s: &mut App, tx: &mut Tx| s.act(id, action, tx)),
                );
            }
            None if !last_sep => {
                last_sep = true;
                menu = menu.separator();
            }
            None => {}
        }
    }
    Some(menu.build(k, layer))
}

// ---------------------------------------------------------------- the menu bar (macOS)

fn scan_folder(s: &mut App, _tx: &mut Tx) {
    if s.scan.is_none() {
        s.scan_folder_dialog();
    }
}
fn show_disks(s: &mut App, _tx: &mut Tx) {
    s.close_report();
}
fn open_sample(s: &mut App, _tx: &mut Tx) {
    if s.scan.is_none() {
        s.open_sample();
    }
}
fn sunburst(s: &mut App, _tx: &mut Tx) {
    s.view = ViewMode::Sunburst;
    s.hovered = None;
}
fn treemap(s: &mut App, _tx: &mut Tx) {
    s.view = ViewMode::Treemap;
    s.hovered = None;
}
fn back(s: &mut App, _tx: &mut Tx) {
    s.nav(|r| r.back());
}
fn forward(s: &mut App, _tx: &mut Tx) {
    s.nav(|r| r.forward());
}
fn up(s: &mut App, _tx: &mut Tx) {
    s.nav(|r| r.up());
}
fn top(s: &mut App, _tx: &mut Tx) {
    s.nav(|r| {
        let root = r.tree.root();
        r.open(root)
    });
}
fn empty_collector(s: &mut App, _tx: &mut Tx) {
    // Same as the button: the review comes first.
    s.open_review();
}
fn clear_collector(s: &mut App, _tx: &mut Tx) {
    s.collector.items.clear();
}
fn rescan(s: &mut App, _tx: &mut Tx) {
    if let Some(center) = s.report.as_ref().map(|r| r.center) {
        s.rescan(center);
    }
}
fn export(s: &mut App, _tx: &mut Tx) {
    if let Some(center) = s.report.as_ref().map(|r| r.center) {
        s.export_csv(center);
    }
}
fn help(s: &mut App, _tx: &mut Tx) {
    s.show_help = true;
}
fn open_trash(_s: &mut App, _tx: &mut Tx) {
    platform::open_trash();
}

fn item(title: &str, f: fn(&mut App, &mut Tx), id: &str, menu: &str, keys: &str) -> MenuItem<App> {
    let item = MenuItem::new(title, f).id(id).menu(menu);
    match keys.parse() {
        Ok(k) if !keys.is_empty() => item.key_equivalent(k),
        _ => item,
    }
}

/// The app's menu bar items. They show on macOS; elsewhere Rune ignores them and the toolbar
/// and keys do the same things.
pub fn menu_bar(app: rune::App<App>) -> rune::App<App> {
    let trash = platform::TRASH;
    [
        item(
            "Scan a Folder…",
            scan_folder,
            "scan-folder",
            "File",
            "cmd+o",
        ),
        item("Show Disks", show_disks, "disks", "File", "cmd+shift+d"),
        item("Rescan", rescan, "rescan", "File", "cmd+r"),
        item("Export as CSV…", export, "export", "File", "cmd+e"),
        MenuItem::separator().menu("File"),
        item(
            &format!("Open the {trash}"),
            open_trash,
            "open-trash",
            "File",
            "",
        ),
        item("Sunburst", sunburst, "sunburst", "View", "cmd+1"),
        item("Treemap", treemap, "treemap", "View", "cmd+2"),
        item("Back", back, "back", "Go", "cmd+["),
        item("Forward", forward, "forward", "Go", "cmd+]"),
        item("Enclosing Folder", up, "up", "Go", "cmd+up"),
        item("Top Level", top, "top", "Go", "cmd+shift+up"),
        item(
            &format!("Move Collected Items to the {trash}…"),
            empty_collector,
            "empty",
            "Collector",
            "",
        ),
        item(
            "Clear the Collector",
            clear_collector,
            "clear",
            "Collector",
            "",
        ),
    ]
    .into_iter()
    // A developer aid, so not in release builds unless BYTESPRAWL_SAMPLE is set.
    .chain(
        App::sample_enabled()
            .then(|| item("Open the Sample Disk", open_sample, "sample", "File", "")),
    )
    .chain([item("Keyboard Shortcuts", help, "help", "Help", "")])
    .fold(app, |app, i| app.menu_item(i))
    .standard_menus()
}
