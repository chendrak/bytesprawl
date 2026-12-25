//! The screens: home (disks), scanning, and the report (toolbar, chart, sidebar, collector).

use crate::chart;
use crate::menus;
use crate::panels;
use crate::state::{App, Tab, ViewMode};
use crate::style::{self, rgb};
use sprawl_core::layout::Segment;
use sprawl_core::{NodeId, format};
use bytesprawl::platform;
use bytesprawl::theme::{self as dtheme, ColorMode};
use rune::{Color, Cx, Drag, El, Phase, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Kit, Menu, MenuItem, Progress, SegmentedControl, Select,
    Spinner,
};

/// macOS draws the window's content under a transparent title bar (Rune's default chrome).
pub const MAC_TITLEBAR: bool = cfg!(target_os = "macos");
/// Where the window buttons go (close button's top-left), centred in the 52 pt toolbar.
pub const TRAFFIC_LIGHTS: (f32, f32) = (18.0, 19.0);
/// Toolbar content starts here on macOS: past the three 14 pt buttons on a 23 pt pitch.
const TRAFFIC_LIGHTS_END: f32 = TRAFFIC_LIGHTS.0 + 14.0 + 2.0 * 23.0 + 16.0;

pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let k = style::kit();
    let mut layer = Vec::new();
    let body = if s.report.is_some() {
        report(s, cx, &k, &mut layer)
    } else if s.scan.is_some() {
        scanning(s, &k)
    } else if s.opening.is_some() {
        panels::opening(s, &k)
    } else {
        home(s, &k)
    };
    let mut base = col()
        .key("app")
        .w_full()
        .h_full()
        .fill(style::bg())
        .on_pointer_move(|s: &mut App, p| s.mouse = (p.x, p.y))
        .on_layout(|s: &mut App, rect| s.window_w = rect[2])
        // Drop a folder anywhere to scan it, or one inside the open scan to go there.
        .on_drop_files(|s: &mut App, paths: &[std::path::PathBuf], _tx: &mut Tx| {
            let Some(first) = paths.first() else { return };
            if let Some(id) = s.node_at(first) {
                let r = s.report.as_ref().expect("node_at needs a report");
                let folder = if r.tree.node(id).is_dir() {
                    Some(id)
                } else {
                    r.tree.node(id).parent
                };
                if let Some(f) = folder {
                    s.open(f);
                }
            } else if let Some(dir) = paths.iter().find(|p| p.is_dir()) {
                s.scan_folder(dir.clone());
            }
        })
        .child(body);
    if MAC_TITLEBAR && s.report.is_none() {
        // No toolbar on these screens: a strip under the window buttons moves the window.
        base = base.child(
            el().key("titlebar")
                .absolute(0.0, 0.0)
                .w_full()
                .h(28.0)
                .window_drag(),
        );
    }
    if let Some(anchor) = menus::context_overlay(s, &k, &mut layer) {
        base = base.child(anchor);
    }
    if let (Some(d), Some(r)) = (s.dragging, &s.report) {
        base = base.child(drag_ghost(r, d));
    }
    panels::review_dialog(s, &k, &mut layer);
    panels::quit_dialog(s, &k, &mut layer);
    panels::help_dialog(s, &k, &mut layer);
    if !s.toasts.is_empty() {
        layer.push(toasts(s));
    }
    rune_kit::root(base, layer)
}

// ---------------------------------------------------------------- home

fn home(s: &App, k: &Kit) -> El {
    let mut list = col().key("disks").w_full().max_w(760.0).gap(16.0);
    let now = s.now();
    let ejecting = s.ejecting.as_ref().map(|e| e.0.as_str());
    for (i, d) in s.disks.iter().enumerate() {
        let frac = d.used() as f32 / d.total.max(1) as f32;
        let saved = s.saved_for(&d.mount).cloned();
        let mut buttons = row().key("buttons").gap(8.0).center_y();
        if let Some(m) = &saved {
            let m = m.clone();
            buttons = buttons.child(
                Button::new("Open last")
                    .help("Open the saved scan instantly; rescan any folder later with Ctrl/⌘+R.")
                    .on_press(move |s: &mut App| s.open_saved(m.clone()))
                    .build(k),
            );
        }
        if d.removable {
            let busy = ejecting == Some(d.name.as_str());
            buttons = buttons.child(
                Button::new(if busy { "Ejecting…" } else { "Eject" })
                    .variant(ButtonVariant::Outline)
                    .disabled(ejecting.is_some())
                    .help("Eject this disk so it can be unplugged")
                    .on_press(move |s: &mut App| s.eject(i))
                    .build(k),
            );
        }
        if s.admin_scan {
            buttons = buttons.child(
                Button::new("Scan as administrator")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Large)
                    .help("Reads every folder, including ones this account can't open; macOS asks for your password.")
                    .on_press(move |s: &mut App| s.scan_disk_as_admin(i))
                    .build(k),
            );
        }
        buttons = buttons.child(
            Button::new("Scan")
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Large)
                .on_press(move |s: &mut App| s.scan_disk(i))
                .build(k),
        );
        list = list.child(
            row()
                .key(format!("disk-{}", d.mount))
                .w_full()
                .padding(18.0)
                .gap(16.0)
                .center_y()
                .radius(12.0)
                .fill(style::raised())
                .child(
                    col()
                        .key("info")
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(8.0)
                        .child(
                            row()
                                .key("title")
                                .gap(8.0)
                                .items_end()
                                .child(
                                    text(d.name.clone())
                                        .key("name")
                                        .font(style::LARGE)
                                        .color(style::text()),
                                )
                                .child(
                                    text(format!("{} · {}", d.mount, d.kind))
                                        .key("mount")
                                        .font(style::SMALL)
                                        .color(style::muted())
                                        .truncate(),
                                ),
                        )
                        .child(style::bar("usage", frac, 8.0, style::usage(frac)))
                        .child(
                            text(match &saved {
                                Some(m) => format!(
                                    "{} free of {} · last scanned {}",
                                    format::bytes(d.available),
                                    format::bytes(d.total),
                                    format::age(m.scanned_at, now)
                                ),
                                None => format!(
                                    "{} free of {}",
                                    format::bytes(d.available),
                                    format::bytes(d.total)
                                ),
                            })
                            .key("free")
                            .font(style::SMALL)
                            .color(style::muted()),
                        ),
                )
                .child(buttons),
        );
    }
    if s.disks.is_empty() {
        list = list.child(
            text("No disks found. Scan a folder instead.")
                .key("none")
                .font(style::BODY)
                .color(style::muted()),
        );
    }
    let actions = row()
        .key("actions")
        .gap(12.0)
        .child(
            Button::new("Scan a folder…")
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Large)
                .on_press(|s: &mut App| s.scan_folder_dialog())
                .build(k),
        )
        .children(App::sample_enabled().then(|| {
            Button::new("Explore the sample disk")
                .control_size(ControlSize::Large)
                .on_press(|s: &mut App| s.open_sample())
                .build(k)
        }));
    let tip = if sprawl_core::scan::is_elevated() {
        "Tip: use Scan a folder… (Windows doesn't allow dragging into an administrator window)."
    } else {
        "Tip: drop any folder onto this window to scan it."
    };
    let mut cards = col().key("cards").w_full().max_w(760.0).gap(12.0);
    if s.fda == Some(false) {
        cards = cards.child(panels::fda_card(k));
    }
    if s.admin_hint {
        cards = cards.child(panels::admin_card(k));
    }
    let mut page = col()
        .key("home")
        .w_full()
        .padding(40.0)
        .gap(24.0)
        .items_center()
        .child(
            col()
                .key("hero")
                .gap(6.0)
                .items_center()
                .child(
                    text("Bytesprawl")
                        .key("title")
                        .font(style::HERO)
                        .color(style::text()),
                )
                .child(
                    text("See what fills your disk, then clear it out.")
                        .key("subtitle")
                        .font(style::LARGE)
                        .color(style::muted()),
                ),
        )
        .child(cards)
        .child(list)
        .child(actions)
        .child(
            text(tip)
                .key("tip")
                .font(style::SMALL)
                .color(style::muted()),
        );
    if let Some(recent) = panels::recent_list(s, k) {
        page = page.child(recent);
    }
    page = page.child(panels::home_footer(s, k));
    page.scroll(ScrollSpec {
        stick_bottom: false,
    })
    .w_full()
    .h_full()
}

// ---------------------------------------------------------------- scanning

fn scanning(s: &App, k: &Kit) -> El {
    let active = s.scan.as_ref().expect("scanning");
    let snap = active.job.snapshot();
    let elapsed = s.clock - active.started;
    let mut page = col()
        .key("scanning")
        .w_full()
        .h_full()
        .center()
        .gap(8.0)
        .child(Spinner::new().size(48.0).build(k).key("spinner").mb(12.0))
        .child(
            text(format!(
                "{} {}",
                if active.into.is_some() {
                    "Rescanning"
                } else {
                    "Scanning"
                },
                active.job.label
            ))
            .key("label")
            .font(style::HEADING)
            .color(style::text()),
        );
    if active.job.elevated {
        page = page.child(
            text("With administrator rights. Enter your password if the system asks.")
                .key("elevated")
                .font(style::BODY)
                .color(style::muted()),
        );
    }
    // Size, counts, progress and a clock; nothing about which folder it's in.
    let (frac, status) = scan_progress(&snap, active.job.expected);
    // Reading the NTFS file table finds no sizes until it's done: say so in
    // the size's place instead of a "0 bytes" that looks stuck.
    let (big, small) = if reading_table(&snap) {
        (
            "Reading the file table".to_string(),
            "Sizes appear once the table is read".to_string(),
        )
    } else {
        (
            format::bytes(snap.bytes),
            format!(
                "{} · {}",
                format::counted(snap.files, "file"),
                format::counted(snap.dirs, "folder")
            ),
        )
    };
    page = page
        .child(
            text(big)
                .key("bytes")
                .font(style::DISPLAY)
                .color(style::text()),
        )
        .child(
            text(small)
                .key("counts")
                .font(style::BODY)
                .color(style::muted()),
        );
    if let Some(frac) = frac {
        page = page.child(
            el().key("progress")
                .w(320.0)
                .mt(6.0)
                .child(Progress::new(Some(frac as f32)).build(k)),
        );
    }
    if let Some(status) = status {
        page = page.child(
            text(status)
                .key("percent")
                .font(style::BODY)
                .color(style::muted()),
        );
    }
    page = page.child(
        text(format::clock(elapsed))
            .key("clock")
            .font(style::BODY)
            .color(style::text()),
    );
    let label = if active.job.elevated {
        "Stop waiting"
    } else {
        "Cancel scan"
    };
    page.child(
        el().key("cancel-wrap").mt(14.0).child(
            Button::new(label)
                .on_press(|s: &mut App| s.cancel_scan())
                .build(k),
        ),
    )
}

/// The scan is still reading the NTFS file table (no sizes yet).
fn reading_table(snap: &platform::ScanSnapshot) -> bool {
    !snap.building && snap.table.is_some_and(|t| t < 1.0)
}

/// Share of the bar reading the NTFS file table fills; sizes only arrive in
/// the rest, while the tree is built from it (seconds at most).
const TABLE_SHARE: f64 = 0.9;

/// The scan's bar (0 to 0.99, `None`: nothing to measure against) and the line
/// under it. A folder scan has nothing to compare with, except a rescan (last
/// time's size) or a file table read; a disk scan compares with its used space.
pub(crate) fn scan_progress(
    snap: &platform::ScanSnapshot,
    expected: Option<u64>,
) -> (Option<f64>, Option<String>) {
    let sized = expected
        .filter(|&e| e > 0)
        .map(|e| (snap.bytes as f64 / e as f64).min(1.0));
    let frac = match snap.table {
        Some(t) => Some(TABLE_SHARE * f64::from(t) + (1.0 - TABLE_SHARE) * sized.unwrap_or(0.0)),
        None => sized,
    }
    .map(|f| f.min(0.99));
    let status = if snap.building {
        Some("Assembling the map…".to_string())
    } else {
        frac.map(|f| format!("{:.0}%", f * 100.0))
    };
    (frac, status)
}

// ---------------------------------------------------------------- report

fn report(s: &App, cx: &mut Cx<App>, k: &Kit, layer: &mut Vec<El>) -> El {
    let main = row()
        .key("main")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(
            el().key("chart-pad")
                .grow(1.0)
                .h_full()
                .min_w(0.0)
                .padding(12.0)
                .child(chart::view(s, cx))
                .children(panels::legend(s)),
        )
        .child(
            el().key("sidebar-edge")
                .w(1.0)
                .h_full()
                .fill(style::border()),
        )
        .child(sidebar(s, k));
    col()
        .key("report")
        .w_full()
        .h_full()
        .child(toolbar(s, k, layer))
        .child(
            el().key("toolbar-edge")
                .w_full()
                .h(1.0)
                .fill(style::border()),
        )
        .child(main)
        .child(collector(s, k))
}

fn toolbar(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let r = s.report.as_ref().expect("report");
    let mut bar = row()
        .key("toolbar")
        .w_full()
        .h(52.0)
        .px(12.0)
        // macOS: the toolbar is the title bar. It moves the window, and its buttons start
        // after the window buttons.
        .pl(if MAC_TITLEBAR {
            TRAFFIC_LIGHTS_END
        } else {
            12.0
        })
        .window_drag()
        .gap(6.0)
        .center_y()
        .fill(style::panel())
        .child(
            Button::new("Disks")
                .help("Back to the disk list")
                .on_press(|s: &mut App| s.close_report())
                .build(k),
        )
        .child(
            Button::new("←")
                .disabled(!r.can_back())
                .help("Back")
                .on_press(|s: &mut App| s.nav(|r| r.back()))
                .build(k),
        )
        .child(
            Button::new("→")
                .disabled(!r.can_forward())
                .help("Forward")
                .on_press(|s: &mut App| s.nav(|r| r.forward()))
                .build(k),
        )
        .child(
            Button::new("↑")
                .disabled(r.tree.node(r.center).parent.is_none())
                .help("Up one level (Backspace)")
                .on_press(|s: &mut App| s.nav(|r| r.up()))
                .build(k),
        );

    // Path bar: every ancestor is a button; long paths fold their middle.
    let lineage = r.tree.lineage(r.center);
    let mut path = row()
        .key("path")
        .gap(4.0)
        .center_y()
        .grow(1.0)
        .min_w(0.0)
        .ml(8.0);
    let n = lineage.len();
    let folded = |i: usize| n > 5 && i > 0 && i < n - 3;
    for (i, &id) in lineage.iter().enumerate() {
        if folded(i) {
            if i == 1 {
                // The folders folded out of the path, in a menu (keyed by the top folder,
                // whose own separator this replaces).
                let items: Vec<(NodeId, String)> = (1..n)
                    .filter(|&j| folded(j))
                    .map(|j| (lineage[j], r.tree.node(lineage[j]).name.to_string()))
                    .collect();
                path = path.child(crumb_menu(s, k, layer, lineage[0], "›  …", items, None));
            }
            continue;
        }
        if i > 0 {
            // Each separator lists the subfolders of the folder before it, for a sideways jump.
            let parent = lineage[i - 1];
            let items: Vec<(NodeId, String)> = r
                .tree
                .children(parent)
                .iter()
                .copied()
                .filter(|&c| r.tree.node(c).is_dir())
                .take(30)
                .map(|c| {
                    let node = r.tree.node(c);
                    (c, format!("{}  ·  {}", node.name, format::bytes(node.size)))
                })
                .collect();
            path = path.child(crumb_menu(s, k, layer, parent, "›", items, Some(id)));
        }
        let name = r.tree.node(id).name.to_string();
        if id == r.center {
            path = path.child(
                text(name)
                    .key(format!("crumb-{i}"))
                    .font(style::STRONG)
                    .color(style::text())
                    .truncate()
                    .min_w(0.0),
            );
        } else {
            path = path.child(
                el().key(format!("crumb-{i}"))
                    .px(8.0)
                    .py(4.0)
                    .radius(6.0)
                    .border(1.0, style::border())
                    .hover(k.c.hover)
                    .cursor(rune::Cursor::Pointer)
                    .help(r.tree.full_path(id))
                    .on_press(move |s: &mut App| s.open(id))
                    .child(
                        text(name)
                            .key("name")
                            .font(style::BODY)
                            .color(style::text())
                            .truncate()
                            .max_w(160.0),
                    ),
            );
        }
    }
    bar = bar.child(path);

    // A narrow window gets a second toolbar line for the chart's view and colours,
    // so nothing is pushed off the edge.
    let narrow = s.window_w < NARROW;
    let views = ["Sunburst", "Treemap"];
    let view_i = if s.view == ViewMode::Sunburst { 0 } else { 1 };
    let labels: Vec<&str> = ColorMode::ALL.iter().map(|m| m.label()).collect();
    let color = Select::new("color", &labels)
        .current(Some(s.color.label()))
        .open(s.color_open)
        .width(170.0)
        .on_toggle(|s: &mut App| s.color_open = !s.color_open)
        .on_close(|s: &mut App| s.color_open = false)
        .on_choose(|s: &mut App, v: &str, _tx: &mut Tx| {
            if let Some(m) = ColorMode::ALL.iter().find(|m| m.label() == v) {
                s.color = *m;
            }
            s.color_open = false;
        })
        .build(k, layer);
    let center = r.center;
    let on_disk = r.tree.on_disk;
    let views = SegmentedControl::new(&views, Some(view_i))
        .on_pick(|s: &mut App, i: usize, _tx: &mut Tx| {
            s.view = if i == 0 {
                ViewMode::Sunburst
            } else {
                ViewMode::Treemap
            };
            s.hovered = None;
        })
        .build(k)
        .key("views");
    bar = bar
        .child(
            Button::new("Rescan")
                .disabled(!on_disk || s.scan.is_some())
                .help(if on_disk {
                    "Scan this folder again (Ctrl/⌘+R)"
                } else {
                    "The sample disk can't be rescanned"
                })
                .on_press(move |s: &mut App| s.rescan(center))
                .build(k),
        )
        .child(
            Button::new(if s.exporting.is_some() {
                "Exporting…"
            } else {
                "Export"
            })
            .disabled(s.exporting.is_some())
            .help("Save this folder's files and sizes as a CSV spreadsheet")
            .on_press(move |s: &mut App| s.export_csv(center))
            .build(k),
        );
    let help = Button::new("?")
        .help("Keyboard shortcuts")
        .on_press(|s: &mut App| s.show_help = true)
        .build(k);
    if !narrow {
        // The colour menu's label changes length; a fixed slot keeps the toolbar from shifting.
        return bar
            .child(views)
            .child(el().key("color-slot").w(176.0).child(color))
            .child(help);
    }
    let second = row()
        .key("toolbar-2")
        .w_full()
        .h(44.0)
        .px(12.0)
        .pb(6.0)
        .gap(6.0)
        .center_y()
        .fill(style::panel())
        .child(views)
        .child(color);
    col()
        .key("toolbars")
        .w_full()
        .child(bar.child(help))
        .child(second)
}

/// Below this window width the toolbar takes two lines and the sidebar narrows.
const NARROW: f32 = 1000.0;

/// The sidebar's width for the window's.
fn sidebar_width(s: &App) -> f32 {
    // Wide enough for all five tabs on one line in English.
    if s.window_w < 900.0 { 320.0 } else { 400.0 }
}

/// A path-bar separator that opens a menu of folders to jump to; `current` gets a dot.
fn crumb_menu(
    s: &App,
    k: &Kit,
    layer: &mut Vec<El>,
    owner: NodeId,
    label: &str,
    items: Vec<(NodeId, String)>,
    current: Option<NodeId>,
) -> El {
    let trigger = el()
        .key(format!("crumb-menu-{owner}"))
        .px(4.0)
        .py(4.0)
        .radius(6.0)
        .hover(k.c.hover)
        .cursor(rune::Cursor::Pointer)
        .help("Folders here")
        .on_press(move |s: &mut App| {
            s.crumb_menu = if s.crumb_menu == Some(owner) {
                None
            } else {
                Some(owner)
            };
        })
        .child(
            text(label.to_string())
                .key("glyph")
                .font(style::BODY)
                .color(style::muted()),
        );
    if items.is_empty() {
        return trigger;
    }
    let mut menu = Menu::new(format!("crumb-{owner}"))
        .trigger(trigger)
        .open(s.crumb_menu == Some(owner))
        .min_width(200.0)
        .on_close(|s: &mut App| s.crumb_menu = None);
    for (id, name) in items {
        menu = menu.item(MenuItem::new(name).checked(current == Some(id)).on_select(
            move |s: &mut App| {
                s.crumb_menu = None;
                s.open(id);
            },
        ));
    }
    menu.build(k, layer)
}

// ---------------------------------------------------------------- sidebar

/// The sidebar's tabs, whole titles always: one line when they fit in `width`, else split
/// evenly over as few lines as needed (5 tabs: 3 + 2), each line's tabs the same width.
/// One weight for every tab, picked or not (the pill marks the pick), so a tab's width never
/// depends on which one is picked.
const TAB_FONT: rune::TextStyle = rune::TextStyle::new(14.0, 500.0);

fn tab_bar(s: &App, k: &Kit, tabs: &[(Tab, &'static str)], width: f32) -> El {
    const PAD: f32 = 3.0;
    const GAP: f32 = 2.0;
    // Every tab gets the width of the widest title, plus padding and border, so tabs form a grid.
    let widest = tabs
        .iter()
        .map(|t| rune::text::measure(t.1, &[], TAB_FONT, None).0 + 2.0 * 7.0)
        .fold(0.0_f32, f32::max);
    let need = widest * tabs.len() as f32 + GAP * (tabs.len().saturating_sub(1)) as f32;
    let room = width - 2.0 * PAD;
    let mut lines = (((need + 16.0) / room).ceil() as usize).clamp(1, tabs.len().max(1));
    // Five tabs never share one line: they sit on a 3 + 2 grid.
    if tabs.len() == 5 {
        lines = lines.max(2);
    }
    let per_line = tabs.len().div_ceil(lines);
    let tab_w = (room - GAP * (per_line.saturating_sub(1)) as f32) / per_line.max(1) as f32;
    let mut bar = col()
        .key("tabs")
        .w_full()
        .gap(GAP)
        .padding(PAD)
        .radius(8.0)
        .fill(style::raised());
    for (i, chunk) in tabs.chunks(per_line.max(1)).enumerate() {
        // Split lines form a grid: every tab one width, a short last line starts at the left
        // so its tabs sit under the columns above.
        let mut line = row().key(format!("tabs-{i}")).w_full().gap(GAP);
        for &(tab, label) in chunk {
            let on = tab == s.tab;
            let mut t = el()
                .key(format!("tab-{label}"))
                .px(6.0)
                .py(5.0)
                .center()
                .radius(6.0)
                .fill(if on {
                    style::panel()
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if on {
                        style::border()
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .hover(k.c.hover)
                .cursor(rune::Cursor::Pointer)
                .on_press(move |s: &mut App| {
                    s.tab = tab;
                    // Clicking Types while a type is open goes back to all types.
                    s.only_type = None;
                    if tab == Tab::Changes {
                        s.want_previous();
                    }
                    s.sync();
                })
                .child(text(label).key("label").font(TAB_FONT).color(if on {
                    style::text()
                } else {
                    style::muted()
                }));
            t = t.grow(0.0).min_w(tab_w).max_w(tab_w);
            line = line.child(t);
        }
        bar = bar.child(line);
    }
    bar
}

fn sidebar(s: &App, k: &Kit) -> El {
    let r = s.report.as_ref().expect("report");
    let center = r.tree.node(r.center);
    let mut side = col()
        .key("sidebar")
        .w(sidebar_width(s))
        .h_full()
        .min_h(0.0)
        .padding(16.0)
        .gap(10.0)
        .fill(style::panel())
        .child(
            text(center.name.to_string())
                .key("side-title")
                .font(style::HEADING)
                .color(style::text())
                .truncate(),
        )
        .child(
            row()
                .key("side-size")
                .gap(8.0)
                .items_end()
                .child(
                    text(format::bytes(center.size))
                        .key("bytes")
                        .font(style::LARGE)
                        .color(style::text()),
                )
                .child(
                    text(format!("· {}", format::counted(center.files, "file")))
                        .key("files")
                        .font(style::BODY)
                        .color(style::muted()),
                ),
        );
    side = side.children(panels::side_notes(s, k));

    // Changes only once there is something to compare with (or could be later).
    let tabs: Vec<(Tab, &str)> = panels::TABS
        .into_iter()
        .filter(|(t, _)| *t != Tab::Changes || panels::has_changes(s))
        .collect();
    side = side.child(tab_bar(s, k, &tabs, sidebar_width(s) - 32.0));
    let tab = if tabs.iter().any(|t| t.0 == s.tab) {
        s.tab
    } else {
        Tab::Contents
    };
    // Its own key, so a type's files don't open at the scroll position of the types.
    let mut list_key = "list";
    let (rows, note): (Vec<El>, Option<String>) = match (tab, s.only_type) {
        (Tab::Contents, _) => {
            let kids = r.tree.children(r.center);
            let note = kids.is_empty().then(|| "This folder is empty".to_string());
            (tree_rows(s, k), note)
        }
        (Tab::Largest, _) => (id_rows(s, k, &s.largest, true), None),
        (Tab::Types, Some(c)) => {
            side = side.child(type_header(s, k, c));
            list_key = "type-list";
            let n = s.type_files.len();
            let note = if n == 0 {
                Some("None in this folder".to_string())
            } else if n >= bytesprawl::report::TYPE_LIMIT {
                Some(format!("The {n} largest files"))
            } else {
                None
            };
            (id_rows(s, k, &s.type_files, true), note)
        }
        (Tab::Types, None) => (type_rows(s, k), None),
        (Tab::Changes, _) => panels::changes(s, k),
        (Tab::Cleanup, _) => (panels::cleanup(s, k), None),
    };
    if let Some(note) = note {
        side = side.child(
            text(note)
                .key("list-note")
                .font(style::SMALL)
                .color(style::muted())
                .wrap(),
        );
    }
    let list = col().key(list_key).w_full().gap(2.0).children(rows);
    side.child(
        list.scroll(ScrollSpec {
            stick_bottom: false,
        })
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll_edge_fade(12.0),
    )
}

/// The middle of a list row's first text line, from the row's top padding.
fn line_mid() -> f32 {
    rune::text::measure("Hg", &[], style::BODY, None).1 / 2.0
}

/// A list row's colour dot, centred on the row's first text line.
fn list_dot(color: Color) -> El {
    el().key("dot")
        .size(10.0, 10.0)
        .mt(line_mid() - 5.0)
        .radius(5.0)
        .fill(color)
}

/// Most rows a list draws; past that, a note says how many more there are.
const MAX_ROWS: usize = 400;

fn id_rows(s: &App, k: &Kit, ids: &[NodeId], show_path: bool) -> Vec<El> {
    let r = s.report.as_ref().expect("report");
    let shown: Vec<Row> = ids
        .iter()
        .copied()
        .filter(|&id| r.tree.is_attached(id) && !s.is_collected(id))
        .map(|id| Row { id, depth: None })
        .collect();
    rows(s, k, &shown, show_path)
}

/// A list row: the item, and for the folder tree its depth below the current folder.
struct Row {
    id: NodeId,
    depth: Option<u16>,
}

/// The current folder's contents as a tree: folders open in place with their arrow.
fn tree_rows(s: &App, k: &Kit) -> Vec<El> {
    let r = s.report.as_ref().expect("report");
    let mut out = Vec::new();
    // Depth-first, largest first (the tree keeps children by size), stopping at the row cap.
    let mut stack: Vec<(NodeId, u16)> = r
        .tree
        .children(r.center)
        .iter()
        .rev()
        .map(|&c| (c, 0))
        .collect();
    while let Some((id, depth)) = stack.pop() {
        if !r.tree.is_attached(id) || s.is_collected(id) {
            continue;
        }
        out.push(Row {
            id,
            depth: Some(depth),
        });
        if out.len() > MAX_ROWS {
            break;
        }
        if s.expanded.contains(&id) {
            stack.extend(r.tree.children(id).iter().rev().map(|&c| (c, depth + 1)));
        }
    }
    rows(s, k, &out, false)
}

fn rows(s: &App, k: &Kit, shown: &[Row], show_path: bool) -> Vec<El> {
    let r = s.report.as_ref().expect("report");
    // Bars compare siblings at the top level; nested rows use the same scale, so a folder's
    // pieces read as parts of it.
    let top = shown
        .iter()
        .filter(|row| row.depth.unwrap_or(0) == 0)
        .map(|row| r.tree.node(row.id).size)
        .max()
        .unwrap_or(1)
        .max(1);
    let now = s.now();
    let mut out: Vec<El> = Vec::new();
    for item in shown.iter().take(MAX_ROWS) {
        let id = item.id;
        let n = r.tree.node(id);
        // Same colour as the item's chart segment.
        let dot = rgb(dtheme::segment_color(
            r,
            Segment::Node(id),
            s.color,
            chart::hue_of(r, id),
            item.depth.unwrap_or(0) as u8 + 1,
            now,
        ));
        let lit = s.hovered == Some(Segment::Node(id)) || r.selection() == Some(id);
        let name = if n.is_dir() {
            format!("{}/", n.name)
        } else {
            n.name.to_string()
        };
        let mut info = col().key("info").grow(1.0).min_w(0.0).gap(5.0).child(
            row()
                .key("line")
                .gap(8.0)
                .center_y()
                .child(
                    text(name)
                        .key("name")
                        .font(style::BODY)
                        .color(style::text())
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(format::bytes(n.size))
                        .key("size")
                        .font(style::BODY)
                        .color(style::text()),
                ),
        );
        if show_path {
            let parent = n.parent.map(|p| r.tree.rel_path(p)).unwrap_or_default();
            info = info.child(
                text(format!("in /{parent}"))
                    .key("where")
                    .font(style::SMALL)
                    .color(style::muted())
                    .truncate_head(),
            );
        }
        info = info.child(style::bar("share", n.size as f32 / top as f32, 3.0, dot));
        let mut row_el = row()
            .key(format!("row-{id}"))
            .w_full()
            .px(8.0)
            .py(7.0)
            .gap(10.0)
            // Arrow and dot line up with the name, not the name and bar together.
            .items_start()
            .radius(6.0)
            .fill(if lit {
                k.c.layer_02
            } else {
                Color::TRANSPARENT
            })
            .hover(k.c.hover)
            .cursor(if n.is_dir() {
                rune::Cursor::Pointer
            } else {
                rune::Cursor::Default
            })
            .help(r.tree.full_path(id));
        if let Some(depth) = item.depth {
            // The tree's indent and disclosure arrow; files get the arrow's space.
            let has_kids = n.is_dir() && !r.tree.children(id).is_empty();
            let open = s.expanded.contains(&id);
            let mut arrow = el()
                .key("arrow")
                .size(16.0, 16.0)
                .mt(line_mid() - 8.0)
                .ml(depth as f32 * 14.0)
                .center();
            if has_kids {
                arrow = arrow
                    .radius(4.0)
                    .hover(k.c.hover)
                    .cursor(rune::Cursor::Pointer)
                    .help(if open { "Collapse" } else { "Expand" })
                    .on_press(move |s: &mut App| s.toggle_expanded(id))
                    .child(
                        text(if open { "▾" } else { "▸" })
                            .key("glyph")
                            .font(style::BODY)
                            .color(style::muted()),
                    );
            }
            row_el = row_el.gap(6.0).pl(2.0).child(arrow);
        }
        row_el = row_el
            .child(list_dot(dot))
            .child(info)
            .on_hover_change(move |s: &mut App, on, _tx: &mut Tx| {
                if on {
                    s.hovered = Some(Segment::Node(id));
                } else if s.hovered == Some(Segment::Node(id)) {
                    s.hovered = None;
                }
            })
            .on_press(move |s: &mut App| {
                if !s.drag_moved {
                    s.open(id);
                }
            })
            .on_secondary_press(move |s: &mut App, p, tx: &mut Tx| menus::context(s, id, p, tx))
            .on_drag(move |s: &mut App, d, _tx: &mut Tx| row_drag(s, id, d));
        if r.tree.on_disk {
            // macOS: drag the row out as its file. Elsewhere the drag above runs.
            row_el = row_el
                .drag_out(move |s: &App| chart::drag_item(s, Some(id)))
                .on_drag_end(move |s: &mut App, outcome, _tx: &mut Tx| {
                    chart::drag_out_ended(s, Some(id), outcome)
                });
        }
        out.push(row_el);
    }
    if shown.len() > MAX_ROWS {
        out.push(
            text(format!(
                "…and {} more",
                format::count((shown.len() - MAX_ROWS) as u64)
            ))
            .key("more")
            .font(style::SMALL)
            .color(style::muted())
            .px(8.0),
        );
    }
    out
}

/// A list row dragged toward the collector. Rows know only their travel, so the drag starts
/// where the pointer was when the press began.
fn row_drag(s: &mut App, id: NodeId, d: &mut Drag) {
    match d.phase {
        Phase::Down => {
            s.drag_moved = false;
            s.press_at = s.mouse;
        }
        Phase::Move => {
            if d.dx.abs() + d.dy.abs() > 6.0 {
                s.drag_moved = true;
                s.drag_to(id, s.press_at.0 + d.dx, s.press_at.1 + d.dy, false);
            }
        }
        Phase::Up => {
            if s.drag_moved {
                if d.cancelled() {
                    s.dragging = None;
                } else {
                    s.drag_to(id, s.press_at.0 + d.dx, s.press_at.1 + d.dy, true);
                }
            }
        }
    }
}

/// The open file type: the way back to all types, then its name and size in this folder.
/// One line, so a small window still has room for the files.
fn type_header(s: &App, k: &Kit, c: sprawl_core::Category) -> El {
    let size = s.types.iter().find(|t| t.0 == c).map_or(0, |t| t.1);
    let mut line = row()
        .key("type-header")
        .w_full()
        .pr(8.0)
        .gap(10.0)
        .center_y()
        .child(
            Button::new("‹ All types")
                .control_size(ControlSize::Small)
                .help("Back to all file types (Esc)")
                .on_press(|s: &mut App| {
                    s.only_type = None;
                    s.sync();
                })
                .build(k)
                .key("all-types"),
        )
        .child(
            text(c.label())
                .key("name")
                .font(style::STRONG)
                .color(style::text())
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    // The narrow sidebar only has room for the name.
    if sidebar_width(s) >= 400.0 {
        line = line.child(
            text(format::bytes(size))
                .key("size")
                .font(style::STRONG)
                .color(style::text()),
        );
    }
    line
}

/// File types in this folder; clicking one lists its files.
fn type_rows(s: &App, k: &Kit) -> Vec<El> {
    let all: u64 = s.types.iter().map(|t| t.1).sum::<u64>().max(1);
    let mut out = Vec::new();
    if s.color != ColorMode::Kind {
        out.push(
            el().key("color-by-type").pb(6.0).child(
                Button::new("Color the chart by file type")
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut App| s.color = ColorMode::Kind)
                    .build(k),
            ),
        );
    }
    out.extend(s.types.iter().filter(|t| t.1 > 0).map(|&(c, size)| {
        let color = rgb(dtheme::category_color(c));
        row()
            .key(format!("type-{c:?}"))
            .w_full()
            .px(8.0)
            .py(7.0)
            .gap(10.0)
            .items_start()
            .radius(6.0)
            .hover(k.c.hover)
            .cursor(rune::Cursor::Pointer)
            .help(format!("Show only {}", c.label()))
            .on_press(move |s: &mut App| {
                s.only_type = Some(c);
                s.sync();
            })
            .child(list_dot(color))
            .child(
                col()
                    .key("info")
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(5.0)
                    .child(
                        row()
                            .key("line")
                            .gap(8.0)
                            .center_y()
                            .child(
                                text(c.label())
                                    .key("name")
                                    .font(style::BODY)
                                    .color(style::text())
                                    .grow(1.0),
                            )
                            // A fixed, right-aligned column, so the percentages line up.
                            .child(
                                row().key("pct-col").w(48.0).justify_end().child(
                                    text(format::percent(size, all))
                                        .key("pct")
                                        .font(style::SMALL)
                                        .color(style::muted()),
                                ),
                            )
                            .child(
                                row().key("size-col").w(72.0).justify_end().child(
                                    text(format::bytes(size))
                                        .key("size")
                                        .font(style::BODY)
                                        .color(style::text()),
                                ),
                            ),
                    )
                    .child(style::bar("share", size as f32 / all as f32, 3.0, color)),
            )
    }));
    out
}

// ---------------------------------------------------------------- collector

fn collector(s: &App, k: &Kit) -> El {
    let r = s.report.as_ref().expect("report");
    let c = &s.collector;
    let over = s.dragging.is_some_and(|d| d.over_collector) || s.drop_over_collector;
    let dragging = s.dragging.is_some() || s.drop_over_collector;
    let mut tray = row()
        .key("collector")
        .w_full()
        .min_h(76.0)
        .padding(14.0)
        .gap(14.0)
        .center_y()
        .radius(12.0)
        .fill(if over {
            style::accent().mix(style::raised(), 0.75)
        } else {
            style::raised()
        })
        .border(
            if dragging { 2.0 } else { 1.0 },
            if dragging {
                style::accent()
            } else {
                style::border()
            },
        )
        .on_layout(|s: &mut App, rect| s.collector_rect = rect);
    if r.tree.on_disk {
        // Files dragged in from this scan (rows and segments drag out as files on macOS, and
        // Finder can drop them too) are collected.
        let root = std::path::PathBuf::from(&r.tree.root_path);
        tray = tray
            .accepts_files(move |p| p.starts_with(&root))
            .on_drop_hover(|s: &mut App, over, _tx: &mut Tx| s.drop_over_collector = over)
            .on_drop_files(|s: &mut App, paths: &[std::path::PathBuf], _tx: &mut Tx| {
                s.drop_over_collector = false;
                for p in paths {
                    if let Some(id) = s.node_at(p) {
                        s.collect(id);
                    }
                }
            });
    }
    tray = tray.child(
        el().key("bin")
            .size(48.0, 48.0)
            .radius(24.0)
            .border(2.0, style::muted())
            .center()
            .child(
                text(c.items.len().to_string())
                    .key("count")
                    .font(style::STRONG)
                    .color(style::text()),
            ),
    );
    if let Some(busy) = &c.busy {
        tray = tray
            .child(Spinner::new().size(18.0).build(k).key("busy-spin"))
            .child(
                text(busy.clone())
                    .key("busy")
                    .font(style::BODY)
                    .color(style::text()),
            );
    } else if c.items.is_empty() {
        tray = tray.children((s.freed_total > 0 && r.tree.on_disk).then(|| panels::show_trash(k)));
        tray = tray.child(
            col()
                .key("empty")
                .gap(4.0)
                .child(text("Collector").key("title").font(style::LARGE).color(style::text()))
                .child(
                    text("Drag files or folders here (or right-click one, or press C over it) to gather them for removal")
                        .key("hint")
                        .font(style::BODY)
                        .color(style::muted()),
                ),
        );
    } else {
        let total = c.total(r);
        let mut chips = row().key("chips").gap(6.0).center_y();
        for &id in c.items.iter().take(30) {
            let n = r.tree.node(id);
            chips = chips.child(
                row()
                    .key(format!("chip-{id}"))
                    .px(10.0)
                    .py(5.0)
                    .gap(6.0)
                    .center_y()
                    .radius(999.0)
                    .fill(style::panel())
                    .border(1.0, style::border())
                    .on_hover_change(move |s: &mut App, on, _tx: &mut Tx| {
                        if on {
                            s.hovered = Some(Segment::Node(id));
                        } else if s.hovered == Some(Segment::Node(id)) {
                            s.hovered = None;
                        }
                    })
                    .child(
                        text(n.name.to_string())
                            .key("name")
                            .font(style::SMALL)
                            .color(style::text())
                            .truncate()
                            .max_w(180.0),
                    )
                    .child(
                        text(format::bytes(n.size))
                            .key("size")
                            .font(style::SMALL)
                            .color(style::muted()),
                    )
                    .child(
                        text("×")
                            .key("remove")
                            .font(style::BODY)
                            .color(style::muted())
                            .cursor(rune::Cursor::Pointer)
                            .help("Take it out of the collector")
                            .on_press(move |s: &mut App| s.uncollect(id)),
                    ),
            );
        }
        let n = c.items.len();
        let what = format!(
            "{n} item{} · {}",
            if n == 1 { "" } else { "s" },
            format::bytes(total)
        );
        let action = if !r.tree.on_disk {
            "Remove from the map…".to_string()
        } else {
            format!("Move to the {}…", platform::TRASH)
        };
        tray = tray
            .child(
                col()
                    .key("summary")
                    .gap(2.0)
                    .child(
                        text("Collector")
                            .key("title")
                            .font(style::LARGE)
                            .color(style::text()),
                    )
                    .child(
                        text(what)
                            .key("total")
                            .font(style::BODY)
                            .color(style::muted()),
                    ),
            )
            .child(chips.scroll_x().grow(1.0).min_w(0.0))
            .child(
                Button::new("Clear")
                    .on_press(|s: &mut App| {
                        s.collector.items.clear();
                    })
                    .build(k),
            )
            .child(
                Button::new(action)
                    .variant(ButtonVariant::Danger)
                    .help("Review the items first; nothing moves until you confirm")
                    .on_press(|s: &mut App| s.open_review())
                    .build(k),
            );
    }
    el().key("collector-wrap")
        .w_full()
        .padding(12.0)
        .fill(style::panel())
        .child(tray)
}

fn drag_ghost(r: &bytesprawl::report::Report, d: crate::state::Dragging) -> El {
    let n = r.tree.node(d.id);
    row()
        .key("drag-ghost")
        .absolute(d.x + 14.0, d.y + 10.0)
        .instant_changes()
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .radius(6.0)
        .fill(style::accent().alpha(0.92))
        .shadow(4.0, 12.0, Color::BLACK.alpha(0.35))
        .inert()
        .child(
            text(n.name.to_string())
                .key("name")
                .font(style::BODY)
                .color(Color::WHITE)
                .truncate()
                .max_w(260.0),
        )
        .child(
            text(format::bytes(n.size))
                .key("size")
                .font(style::BODY)
                .color(Color::WHITE.alpha(0.8)),
        )
}

// ---------------------------------------------------------------- toasts

fn toasts(s: &App) -> El {
    let mut stack = col().key("toasts").gap(8.0).items_center();
    for t in &s.toasts {
        let edge = panels::tone_color(t.tone);
        stack = stack.child(
            row()
                .key(format!("toast-{}", t.id))
                .max_w(560.0)
                .px(14.0)
                .py(10.0)
                .gap(10.0)
                .center_y()
                .radius(8.0)
                .fill(style::raised())
                .border(1.0, edge)
                .shadow(6.0, 18.0, Color::BLACK.alpha(0.4))
                .child(el().key("mark").size(8.0, 8.0).radius(4.0).fill(edge))
                .child(
                    text(t.text.clone())
                        .key("text")
                        .font(style::BODY)
                        .color(style::text())
                        .wrap(),
                ),
        );
    }
    // Pinned to the bottom centre, above the collector.
    el().key("toast-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .inert()
        .justify_end()
        .items_center()
        .pb(110.0)
        .child(stack)
}
