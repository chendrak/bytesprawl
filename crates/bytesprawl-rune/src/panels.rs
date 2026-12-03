//! The home screen's cards and recent folders, the sidebar's notes and its Changes and
//! Cleanup tabs, the chart legend, and the dialogs (review before moving, quit warning,
//! keyboard shortcuts).

use crate::state::{App, DUPES_LIST, PreviousState, Tab, Tone};
use crate::style::{self, rgb};
use sprawl_core::layout::Segment;
use sprawl_core::{NodeId, format};
use bytesprawl::platform;
use bytesprawl::theme::{self as dtheme, ColorMode};
use rune::{Color, El, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Dialog, Kit, Progress, Spinner};

fn small(key: impl Into<String>, t: impl Into<String>) -> El {
    text(t.into())
        .key(key.into())
        .font(style::SMALL)
        .color(style::muted())
        .wrap()
}

fn body(key: impl Into<String>, t: impl Into<String>) -> El {
    text(t.into())
        .key(key.into())
        .font(style::BODY)
        .color(style::text())
        .wrap()
}

fn card(key: &str, edge: Color) -> El {
    col()
        .key(key.to_string())
        .w_full()
        .padding(16.0)
        .gap(6.0)
        .radius(12.0)
        .fill(style::raised())
        .border(1.0, edge)
}

/// "1 item" / "12 items".
pub fn items(n: usize) -> String {
    format::counted(n as u64, "item")
}

/// "+1.2 GB" / "−300 MB" / "no change".
fn signed(delta: i64) -> String {
    match delta {
        0 => "no change".into(),
        d if d > 0 => format!("+{}", format::bytes(d as u64)),
        d => format!("−{}", format::bytes(d.unsigned_abs())),
    }
}

// ---------------------------------------------------------------- home

/// macOS, when Full Disk Access is off.
pub fn fda_card(k: &Kit) -> El {
    card("fda", style::warn())
        .child(
            text("Full Disk Access is off")
                .key("title")
                .font(style::LARGE)
                .color(style::warn()),
        )
        .child(body(
            "why",
            "Without it, macOS hides some folders (Mail, Messages, Safari, other apps' data) from Bytesprawl, and may pause a scan to ask about individual folders.",
        ))
        .child(small(
            "how",
            "Turn it on for Bytesprawl, or for the terminal app you started it from. macOS may ask you to reopen Bytesprawl afterwards.",
        ))
        .child(
            row()
                .key("buttons")
                .gap(8.0)
                .mt(4.0)
                .child(
                    Button::new("Open Full Disk Access settings")
                        .variant(ButtonVariant::Submit)
                        .on_press(|_: &mut App| platform::open_full_disk_access_settings())
                        .build(k),
                )
                .child(
                    Button::new("Check again")
                        .on_press(|s: &mut App| s.fda = platform::full_disk_access())
                        .build(k),
                ),
        )
}

const ADMIN_HINT: &str = "Scanning as administrator reads the drive's file table directly: whole-drive scans are faster, and no folder is left unreadable.";

/// Windows, when an NTFS drive would scan much faster elevated.
pub fn admin_card(k: &Kit) -> El {
    card("admin", style::accent())
        .child(
            text("Faster scans as administrator")
                .key("title")
                .font(style::LARGE)
                .color(style::text()),
        )
        .child(body("why", ADMIN_HINT))
        .child(small(
            "else",
            "Without it, Bytesprawl reads every folder one by one, which works but takes longer.",
        ))
        .child(
            el().key("restart-wrap").mt(4.0).child(
                Button::new("Restart as administrator")
                    .variant(ButtonVariant::Submit)
                    .on_press_tx(|s: &mut App, tx: &mut Tx| s.restart_as_admin(tx))
                    .build(k),
            ),
        )
}

/// Recent folder scans: Open (a kept scan), Scan, Pin and forget.
pub fn recent_list(s: &App, k: &Kit) -> Option<El> {
    if s.recent.is_empty() {
        return None;
    }
    let now = s.now();
    let mut list = col()
        .key("recent-list")
        .w_full()
        .padding(8.0)
        .gap(2.0)
        .radius(12.0)
        .fill(style::raised());
    for (i, r) in s.recent.iter().enumerate() {
        let exists = r.path.is_dir();
        let name = r
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| r.path.display().to_string());
        let detail = if exists {
            format!(
                "{} · {} · {} · scanned {}",
                r.path.display(),
                format::bytes(r.size),
                format::counted(r.files, "file"),
                format::age(r.scanned_at, now)
            )
        } else {
            format!("{} · no longer there", r.path.display())
        };
        let saved = s.saved_for(&r.path.to_string_lossy()).cloned();
        let mut buttons = row().key("buttons").gap(6.0).center_y();
        if let Some(m) = saved {
            let when = format::age(m.scanned_at, now);
            buttons = buttons.child(
                Button::new("Open")
                    .help(format!("Open the saved scan from {when}"))
                    .on_press(move |s: &mut App| s.open_saved(m.clone()))
                    .build(k),
            );
        }
        buttons = buttons
            .child(
                Button::new("Scan")
                    .disabled(!exists)
                    .on_press(move |s: &mut App| s.scan_recent(i))
                    .build(k),
            )
            .child(
                Button::new(if r.pinned { "Unpin" } else { "Pin" })
                    .variant(ButtonVariant::Ghost)
                    .help(if r.pinned {
                        "Let this folder drop off the list again"
                    } else {
                        "Keep this folder on the list"
                    })
                    .on_press(move |s: &mut App| s.toggle_pin(i))
                    .build(k),
            )
            .child(
                Button::new("×")
                    .variant(ButtonVariant::Ghost)
                    .help("Forget this folder and its saved scan")
                    .on_press(move |s: &mut App| s.forget_recent(i))
                    .build(k),
            );
        list = list.child(
            row()
                .key(format!("recent-{}", r.path.display()))
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(12.0)
                .center_y()
                .radius(8.0)
                .hover(k.c.hover)
                .child(
                    col()
                        .key("info")
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(3.0)
                        .child(
                            text(if r.pinned {
                                format!("📌 {name}")
                            } else {
                                name
                            })
                            .key("name")
                            .font(style::STRONG)
                            .color(style::text())
                            .truncate(),
                        )
                        .child(
                            text(detail)
                                .key("detail")
                                .font(style::SMALL)
                                .color(style::muted())
                                .truncate(),
                        ),
                )
                .child(buttons),
        );
    }
    Some(
        col()
            .key("recent")
            .w_full()
            .max_w(760.0)
            .gap(6.0)
            .child(
                text("Recent folders")
                    .key("recent-title")
                    .font(style::STRONG)
                    .color(style::muted()),
            )
            .child(list),
    )
}

/// The "Keep scan results" tick and what this session freed.
pub fn home_footer(s: &App, k: &Kit) -> El {
    let mut foot = col().key("footer").gap(10.0).items_center();
    if let Some(dir) = &s.saved_dir {
        let label = match s.saved.len() {
            0 => "Keep scan results so they reopen instantly".to_string(),
            n => format!("Keep scan results so they reopen instantly ({n} kept)"),
        };
        let tip = format!(
            "The last {} scans are kept in {} ({} now). Turning this off deletes them.",
            bytesprawl::saved::KEEP,
            dir.display(),
            format::bytes(bytesprawl::saved::disk_usage(dir))
        );
        foot = foot.child(
            el().key("keep").help(tip).child(
                Checkbox::new(s.keep_scans)
                    .label(label)
                    .on_toggle(|s: &mut App| {
                        let on = !s.keep_scans;
                        s.set_keep_scans(on);
                    })
                    .build(k),
            ),
        );
    }
    if s.freed_total > 0 {
        foot = foot.child(
            text(format!(
                "You've freed {} this session.",
                format::bytes(s.freed_total)
            ))
            .key("freed")
            .font(style::BODY)
            .color(style::success()),
        );
    }
    foot
}

/// While a saved scan is read.
pub fn opening(s: &App, k: &Kit) -> El {
    let label = s
        .opening
        .as_ref()
        .map(|o| o.label.clone())
        .unwrap_or_default();
    col()
        .key("opening")
        .w_full()
        .h_full()
        .center()
        .gap(12.0)
        .child(Spinner::new().size(36.0).build(k).key("spinner"))
        .child(
            text(format!("Opening the saved scan of {label}…"))
                .key("label")
                .font(style::LARGE)
                .color(style::text()),
        )
}

// ---------------------------------------------------------------- sidebar

/// Under the folder's size: free space with purgeable, a saved scan's age, and what's out of
/// this account's reach (Full Disk Access, administrator scans).
pub fn side_notes(s: &App, k: &Kit) -> Vec<El> {
    let Some(r) = &s.report else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let top = r.center == r.tree.root();
    if let (Some(cap), true) = (r.capacity, top) {
        let used = r.tree.node(r.tree.root()).size.min(cap);
        let frac = used as f32 / cap.max(1) as f32;
        let free = cap.saturating_sub(used);
        let line = match r.free {
            Some((strict, with_purgeable)) if with_purgeable > strict + strict / 100 => format!(
                "{} free · {} including purgeable · {} disk",
                format::bytes(strict),
                format::bytes(with_purgeable),
                format::bytes(cap)
            ),
            Some((strict, _)) => {
                format!("{} free of {}", format::bytes(strict), format::bytes(cap))
            }
            None => format!("{} free of {}", format::bytes(free), format::bytes(cap)),
        };
        out.push(style::bar("capacity", frac, 8.0, style::usage(frac)));
        out.push(
            small("cap-free", line).help(
                "Purgeable space holds caches and offloaded files macOS removes automatically when space runs low.",
            ),
        );
    }
    if r.restored && top {
        out.push(small(
            "restored",
            format!(
                "Saved scan from {}. Rescan (Ctrl/⌘+R) for today's sizes.",
                format::age(r.scanned_at, s.now())
            ),
        ));
    }
    if !s.offers_admin() {
        return out;
    }
    if s.fda == Some(false) {
        out.push(
            // Text above, button under it: side by side they crowd the sidebar's edge.
            col()
                .key("fda-note")
                .w_full()
                .gap(6.0)
                .pb(6.0)
                .child(
                    text("Some space is hidden because Bytesprawl doesn't have Full Disk Access.")
                        .key("text")
                        .font(style::SMALL)
                        .color(style::warn())
                        .wrap(),
                )
                .child(
                    row().key("button").child(
                        Button::new("Open settings")
                            .on_press(|_: &mut App| platform::open_full_disk_access_settings())
                            .build(k),
                    ),
                ),
        );
    }
    let action = if platform::HAS_ADMIN_SCAN {
        Some(
            Button::new("Scan as administrator")
                .help("Scans again with administrator rights; macOS asks for your password.")
                .on_press(|s: &mut App| s.scan_as_admin()),
        )
    } else if cfg!(windows) && !sprawl_core::scan::is_elevated() {
        Some(
            Button::new("Restart as administrator")
                .help("Windows asks first; scanning as administrator leaves no folder unreadable.")
                .on_press_tx(|s: &mut App, tx: &mut Tx| s.restart_as_admin(tx)),
        )
    } else {
        None
    };
    if let Some(button) = action {
        out.push(
            col()
                .key("admin-note")
                .w_full()
                .gap(6.0)
                .pb(6.0)
                .child(small(
                    "text",
                    "Some used space is out of this account's reach.",
                ))
                .child(row().key("button").child(button.build(k))),
        );
    }
    out
}

/// Whether the Changes tab is offered: a scan from disk can be compared later.
pub fn has_changes(s: &App) -> bool {
    s.report
        .as_ref()
        .is_some_and(|r| r.tree.on_disk || r.previous_scanned_at().is_some())
}

/// What grew, shrank, appeared or went away in this folder since the previous scan.
pub fn changes(s: &App, k: &Kit) -> (Vec<El>, Option<String>) {
    let r = s.report.as_ref().expect("report");
    let Some(when) = r.previous_scanned_at() else {
        let note = match s.previous {
            PreviousState::Loading | PreviousState::Unknown => "Loading the previous scan…",
            PreviousState::None => {
                "To see changes, tick \"Keep scan results\" on the home screen. The next time you scan this disk or folder, Bytesprawl compares it with the kept scan."
            }
        };
        return (Vec::new(), Some(note.into()));
    };
    let total: i64 = s.changes.iter().map(|c| c.delta()).sum();
    let mut rows = vec![small(
        "changes-head",
        format!(
            "Compared with the scan from {}: {} in this folder.",
            format::age(when, s.now()),
            signed(total)
        ),
    )];
    if s.changes.is_empty() {
        return (rows, Some("Nothing changed here.".into()));
    }
    for (i, c) in s.changes.iter().take(200).enumerate() {
        let tag = match (c.before, c.id) {
            (None, _) => "  new",
            (_, None) => "  gone",
            _ => "",
        };
        let name = format!("{}{}{tag}", c.name, if c.is_dir { "/" } else { "" });
        let tip = match c.before {
            Some(b) => format!("Was {}, now {}", format::bytes(b), format::bytes(c.after)),
            None => format!("New: {}", format::bytes(c.after)),
        };
        let lit = c.id.is_some() && s.hovered == c.id.map(Segment::Node);
        // More space used reads as a warning, space given back as good news.
        let color = if c.delta() > 0 {
            style::warn()
        } else {
            style::success()
        };
        let mut line = row()
            .key(format!("change-{i}-{}", c.name))
            .w_full()
            .px(8.0)
            .py(7.0)
            .gap(10.0)
            .center_y()
            .radius(6.0)
            .fill(if lit {
                k.c.layer_02
            } else {
                Color::TRANSPARENT
            })
            .hover(k.c.hover)
            .help(tip)
            .child(
                text(name)
                    .key("name")
                    .font(style::BODY)
                    .color(if c.id.is_some() {
                        style::text()
                    } else {
                        style::muted()
                    })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                text(signed(c.delta()))
                    .key("delta")
                    .font(style::BODY)
                    .color(color),
            );
        if let Some(id) = c.id {
            line = line.on_hover_change(move |s: &mut App, on, _tx: &mut Tx| hover(s, id, on));
            if c.is_dir {
                line = line
                    .cursor(rune::Cursor::Pointer)
                    .on_press(move |s: &mut App| s.open(id));
            }
        }
        rows.push(line);
    }
    (rows, None)
}

fn hover(s: &mut App, id: NodeId, on: bool) {
    if on {
        s.hovered = Some(Segment::Node(id));
    } else if s.hovered == Some(Segment::Node(id)) {
        s.hovered = None;
    }
}

/// Lights up `ids` in the chart while a card is hovered.
fn spotlight(s: &mut App, ids: Option<Vec<NodeId>>) {
    let Some(r) = &mut s.report else { return };
    r.set_spotlight(ids.as_deref());
    s.spot_key = ids.map(|ids| (ids.len(), ids.first().copied()));
}

/// A tick box for a list: drawn large, outlined when off and filled with the accent when on.
fn tick(key: String, on: bool, toggle: impl Fn(&mut App) + 'static) -> El {
    let mut b = el()
        .key(key)
        .size(18.0, 18.0)
        .radius(5.0)
        .center()
        .cursor(rune::Cursor::Pointer)
        .on_press(toggle);
    b = if on {
        b.fill(style::accent()).child(
            text("✓")
                .key("mark")
                .font(style::STRONG)
                .color(Color::WHITE),
        )
    } else {
        b.border(2.0, style::muted())
    };
    b
}

/// Duplicates and cleanup ideas. Collecting only gathers items; the review comes before
/// anything moves.
pub fn cleanup(s: &App, k: &Kit) -> Vec<El> {
    let mut out = vec![small(
        "cleanup-intro",
        "Common places to get space back in this folder. Collecting only gathers them: nothing moves until you review it.",
    )
    .pb(4.0)];
    if let Some(card) = dupes_card(s, k) {
        out.push(card);
    }
    if s.ideas.is_empty() {
        out.push(
            text("No cleanup ideas here.")
                .key("no-ideas")
                .font(style::BODY)
                .color(style::muted()),
        );
        return out;
    }
    let r = s.report.as_ref().expect("report");
    for idea in &s.ideas {
        let key = idea.idea as u8;
        let ticked = |id: NodeId| r.picks.get(&id).copied().unwrap_or_else(|| idea.ticked(id));
        let chosen: Vec<NodeId> = idea
            .items
            .iter()
            .copied()
            .filter(|&id| ticked(id))
            .collect();
        let size: u64 = chosen.iter().map(|&id| r.tree.node(id).size).sum();
        let label = match (chosen.len(), idea.items.len()) {
            (0, _) => "Nothing ticked".to_string(),
            (n, all) if n == all => format!("Collect {} ({})", items(n), format::bytes(size)),
            (n, all) => format!("Collect {n} of {} ({})", items(all), format::bytes(size)),
        };
        let lit = chosen.clone();
        let collect = chosen.clone();
        let open = s.open_lists.contains(&key);
        let mut c = col()
            .key(format!("idea-{key}"))
            .w_full()
            .padding(10.0)
            .gap(6.0)
            .radius(8.0)
            .fill(style::raised())
            .on_hover_change(move |s: &mut App, on, _tx: &mut Tx| {
                spotlight(s, on.then(|| lit.clone()))
            })
            .child(
                row()
                    .key("head")
                    .w_full()
                    .gap(8.0)
                    .child(
                        text(idea.idea.title())
                            .key("title")
                            .font(style::STRONG)
                            .color(style::text())
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(format::bytes(idea.size))
                            .key("size")
                            .font(style::STRONG)
                            .color(style::text()),
                    ),
            )
            .child(small("why", idea.idea.why()))
            .child(
                row().key("actions").child(
                    Button::new(label)
                        .variant(ButtonVariant::Outline)
                        .disabled(chosen.is_empty())
                        .on_press(move |s: &mut App| s.collect_many(&collect))
                        .build(k),
                ),
            )
            .child({
                let (all_ids, none_ids) = (idea.items.clone(), idea.items.clone());
                links(
                    if open { "Hide items" } else { "Show items" },
                    move |s: &mut App| {
                        if !s.open_lists.remove(&key) {
                            s.open_lists.insert(key);
                        }
                    },
                    open.then_some((
                        Box::new(move |s: &mut App| set_picks(s, &all_ids, true)) as Pick,
                        Box::new(move |s: &mut App| set_picks(s, &none_ids, false)) as Pick,
                    )),
                )
            });
        if !idea.unticked.is_empty() {
            c = c.child(small(
                "unticked",
                format!(
                    "{} not ticked: Apple's own caches, backups and downloads are yours to judge.",
                    items(idea.unticked.len())
                ),
            ));
        }
        if open {
            let depth = r.tree.depth(r.center) + 1;
            let mut list = col().key("items").w_full().gap(2.0);
            for &id in idea.items.iter().take(MAX_ITEMS) {
                let rel = r.tree.lineage(id)[depth..]
                    .iter()
                    .map(|&a| r.tree.node(a).name)
                    .collect::<Vec<_>>()
                    .join(" › ");
                let on = ticked(id);
                list = list.child(
                    row()
                        .key(format!("item-{id}"))
                        .w_full()
                        .py(3.0)
                        .gap(8.0)
                        .center_y()
                        .help(r.tree.full_path(id))
                        .on_hover_change(move |s: &mut App, on, _tx: &mut Tx| hover(s, id, on))
                        .child(tick("tick".into(), on, move |s: &mut App| {
                            if let Some(r) = &mut s.report {
                                r.picks.insert(id, !on);
                            }
                        }))
                        .child(
                            text(rel)
                                .key("name")
                                .font(style::SMALL)
                                .color(if on { style::text() } else { style::muted() })
                                .truncate_head()
                                .grow(1.0)
                                .min_w(0.0)
                                .cursor(rune::Cursor::Pointer)
                                .on_press(move |s: &mut App| {
                                    let parent =
                                        s.report.as_ref().and_then(|r| r.tree.node(id).parent);
                                    if let Some(p) = parent {
                                        s.open(p);
                                    }
                                }),
                        )
                        .child(
                            text(format::bytes(r.tree.node(id).size))
                                .key("size")
                                .font(style::SMALL)
                                .color(style::muted()),
                        ),
                );
            }
            if idea.items.len() > MAX_ITEMS {
                list = list.child(small(
                    "more",
                    format!(
                        "…and {} more",
                        format::count((idea.items.len() - MAX_ITEMS) as u64)
                    ),
                ));
            }
            c = c.child(list);
        }
        out.push(c);
    }
    out
}

type Pick = Box<dyn Fn(&mut App)>;

/// A card's list links: show or hide the list, and while it shows, tick all or none.
fn links(
    toggle: &str,
    on_toggle: impl Fn(&mut App) + 'static,
    all_none: Option<(Pick, Pick)>,
) -> El {
    let link = |key: &str, label: &str| {
        text(label.to_string())
            .key(key.to_string())
            .font(style::SMALL)
            .color(style::accent())
            .cursor(rune::Cursor::Pointer)
    };
    let mut r = row()
        .key("links")
        .gap(14.0)
        .center_y()
        .child(link("toggle", toggle).on_press(on_toggle));
    if let Some((all, none)) = all_none {
        r = r
            .child(link("all", "Tick all").on_press(move |s: &mut App| all(s)))
            .child(link("none", "Tick none").on_press(move |s: &mut App| none(s)));
    }
    r
}

/// Most items a cleanup or duplicate list draws.
const MAX_ITEMS: usize = 200;

fn set_picks(s: &mut App, ids: &[NodeId], on: bool) {
    if let Some(r) = &mut s.report {
        for &id in ids {
            r.picks.insert(id, on);
        }
    }
}

/// The duplicate pass: its progress, what it found (each group tickable), and the button that
/// turns the ticked copies into clones, or collects them where the disk can't clone.
fn dupes_card(s: &App, k: &Kit) -> Option<El> {
    use bytesprawl::dupes::{self, Dupes};
    let r = s.report.as_ref()?;
    let title = |size: Option<u64>| {
        let mut t = row().key("dupes-title").w_full().gap(8.0).child(
            text("Duplicate files")
                .key("name")
                .font(style::STRONG)
                .color(style::text())
                .grow(1.0),
        );
        if let Some(size) = size {
            t = t.child(
                text(format::bytes(size))
                    .key("size")
                    .font(style::STRONG)
                    .color(style::text()),
            );
        }
        t
    };
    let card = col()
        .key("dupes")
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(8.0)
        .fill(style::raised());
    let card = match &r.dupes {
        Dupes::Off => return None,
        Dupes::Finding { .. } | Dupes::Replacing { .. } => {
            let (what, f) = r.dupes.status().unwrap_or(("", 0.0));
            let mut c = card
                .child(title(None))
                .child(small("what", what))
                .child(Progress::new(Some(f)).build(k));
            if matches!(r.dupes, Dupes::Finding { .. }) {
                c = c.child(
                    el().key("stop-wrap").child(
                        Button::new("Stop looking")
                            .control_size(ControlSize::Small)
                            .on_press(|s: &mut App| {
                                if let Some(r) = &s.report {
                                    r.dupes.cancel();
                                }
                            })
                            .build(k),
                    ),
                );
            }
            c
        }
        Dupes::Found { groups, .. } if groups.is_empty() => card
            .child(title(None))
            .child(small("none", "No copies of other files here.")),
        Dupes::Found { groups, can_clone } => {
            let can_clone = *can_clone;
            let off = &r.dupes_off;
            let picked: Vec<_> = groups.iter().filter(|g| !dupes::is_off(g, off)).collect();
            let n: usize = picked.iter().map(|g| g.copies.len()).sum();
            let gain: u64 = picked.iter().map(|g| g.gain()).sum();
            let label = match (n, can_clone) {
                (0, _) => "Nothing ticked".to_string(),
                (n, true) => format!(
                    "Turn {} into clones ({})",
                    dupes::copies(n),
                    format::bytes(gain)
                ),
                (n, false) => format!("Collect {}", dupes::copies(n)),
            };
            let button = Button::new(label)
                .variant(ButtonVariant::Outline)
                .disabled(n == 0)
                .on_press(move |s: &mut App| {
                    if can_clone {
                        if let Some(r) = &mut s.report {
                            r.dupes.replace(&r.tree, &r.dupes_off);
                        }
                    } else {
                        // Keeps one file of each group; the review lists the rest.
                        let ids = s
                            .report
                            .as_ref()
                            .map(|r| r.dupes.copy_ids(&r.dupes_off))
                            .unwrap_or_default();
                        s.collect_many(&ids);
                    }
                });
            let open = s.dupes_open;
            let mut c = card
                .child(title(Some(groups.iter().map(|g| g.gain()).sum())))
                .child(small(
                    "why",
                    if can_clone {
                        dupes::WHY
                    } else {
                        dupes::WHY_NO_CLONES
                    },
                ))
                // The clone button's label is long: the list toggle goes under it.
                .child(row().key("actions").child(button.build(k)))
                .child(links(
                    if open { "Hide copies" } else { "Show copies" },
                    |s: &mut App| s.dupes_open = !s.dupes_open,
                    open.then_some((
                        Box::new(|s: &mut App| set_all_dupes(s, true)) as Pick,
                        Box::new(|s: &mut App| set_all_dupes(s, false)) as Pick,
                    )),
                ));
            if open {
                let mut list = col().key("groups").w_full().gap(2.0);
                for (i, g) in groups.iter().enumerate().take(MAX_ITEMS) {
                    let on = !dupes::is_off(g, off);
                    let keep = g.keep.id;
                    let paths: Vec<String> = std::iter::once(&g.keep)
                        .chain(&g.copies)
                        .map(|m| m.path.display().to_string())
                        .collect();
                    let tip = format!(
                        "Kept as is:\n{}\n\n{}:\n{}",
                        paths[0],
                        if can_clone {
                            "Become clones of it"
                        } else {
                            "Copies"
                        },
                        paths[1..].join("\n")
                    );
                    list = list.child(
                        row()
                            .key(format!("group-{i}"))
                            .w_full()
                            .py(3.0)
                            .gap(8.0)
                            .center_y()
                            .help(tip)
                            .on_hover_change(move |s: &mut App, on, _tx: &mut Tx| {
                                hover(s, keep, on)
                            })
                            .child(tick("tick".into(), on, move |s: &mut App| {
                                set_dupe(s, i, !on)
                            }))
                            .child(
                                text(format!(
                                    "{} × {}",
                                    r.tree.node(keep).name,
                                    g.copies.len() + 1
                                ))
                                .key("name")
                                .font(style::SMALL)
                                .color(if on { style::text() } else { style::muted() })
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0)
                                .cursor(rune::Cursor::Pointer)
                                .on_press(move |s: &mut App| {
                                    let parent =
                                        s.report.as_ref().and_then(|r| r.tree.node(keep).parent);
                                    if let Some(p) = parent {
                                        s.open(p);
                                    }
                                }),
                            )
                            .child(
                                text(format::bytes(g.gain()))
                                    .key("size")
                                    .font(style::SMALL)
                                    .color(style::muted()),
                            ),
                    );
                }
                if groups.len() > MAX_ITEMS {
                    list = list.child(small(
                        "more",
                        format!("…and {} more", groups.len() - MAX_ITEMS),
                    ));
                }
                c = c.child(list);
            }
            // Hovering the card lights up every copy in the chart.
            let all: Vec<NodeId> = groups
                .iter()
                .flat_map(|g| std::iter::once(g.keep.id).chain(g.copies.iter().map(|c| c.id)))
                .collect();
            c.on_hover_change(move |s: &mut App, on, _tx: &mut Tx| {
                spotlight(s, on.then(|| all.clone()))
            })
        }
        Dupes::Done {
            freed,
            replaced,
            failed,
        } => {
            let mut c = card.child(title(Some(*freed))).child(small(
                "done",
                format!("Turned {} into clones.", dupes::copies(*replaced)),
            ));
            if cfg!(target_os = "macos") {
                c = c.child(small(
                    "snapshots",
                    "With local Time Machine snapshots, macOS lists the space as purgeable until they expire.",
                ));
            }
            if !failed.is_empty() {
                c = c.child(small(
                    "failed",
                    format!("{} were left as they were:", dupes::copies(failed.len())),
                ));
                for (i, (path, why)) in failed.iter().take(30).enumerate() {
                    c = c.child(
                        text(format!("{}: {why}", path.display()))
                            .key(format!("failed-{i}"))
                            .font(style::SMALL)
                            .color(style::muted())
                            .truncate_head(),
                    );
                }
            }
            c
        }
    };
    Some(card.key(format!("dupes-{}", DUPES_LIST)))
}

fn set_dupe(s: &mut App, i: usize, on: bool) {
    use bytesprawl::dupes::{self, Dupes};
    if let Some(r) = &mut s.report
        && let Dupes::Found { groups, .. } = &r.dupes
        && let Some(g) = groups.get(i)
    {
        dupes::set_off(g, &mut r.dupes_off, !on);
    }
}

fn set_all_dupes(s: &mut App, on: bool) {
    use bytesprawl::dupes::{self, Dupes};
    if let Some(r) = &mut s.report
        && let Dupes::Found { groups, .. } = &r.dupes
    {
        for g in groups {
            dupes::set_off(g, &mut r.dupes_off, !on);
        }
    }
}

// ---------------------------------------------------------------- chart legend

/// Colour by age or by change: what the colours mean, over the chart's corner.
pub fn legend(s: &App) -> Option<El> {
    let r = s.report.as_ref()?;
    let (title, stops): (&str, Vec<(dtheme::Color32, &str)>) = match s.color {
        ColorMode::Age => (
            "Last modified",
            dtheme::AGE_STOPS.iter().map(|(_, c, l)| (*c, *l)).collect(),
        ),
        ColorMode::Changes if r.previous_scanned_at().is_some() => {
            ("Since the previous scan", dtheme::CHANGE_STOPS.to_vec())
        }
        ColorMode::Changes => {
            return Some(legend_box().child(small(
                "none",
                "No previous scan to compare with yet: scan this disk or folder again later.",
            )));
        }
        _ => return None,
    };
    let mut keys = row().key("keys").gap(10.0).center_y();
    for (c, l) in stops {
        keys = keys.child(
            row()
                .key(format!("k-{l}"))
                .gap(4.0)
                .center_y()
                .child(el().key("dot").size(10.0, 10.0).radius(2.0).fill(rgb(c)))
                .child(
                    text(l.to_string())
                        .key("label")
                        .font(style::SMALL)
                        .color(style::text()),
                ),
        );
    }
    Some(legend_box().child(small("title", title)).child(keys))
}

fn legend_box() -> El {
    col()
        .key("legend")
        .absolute(16.0, 16.0)
        .padding(8.0)
        .gap(4.0)
        .radius(8.0)
        .fill(style::panel().alpha(0.92))
        .inert()
}

// ---------------------------------------------------------------- dialogs

/// The confirmation step: every collected item with its path and size, each tickable.
/// Nothing moves until the user confirms.
pub fn review_dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let (Some(include), Some(r)) = (&s.collector.review, &s.report) else {
        return;
    };
    let to_trash = r.tree.on_disk;
    let trash = platform::TRASH;
    let n = s.collector.items.len();
    let (verb, where_) = if to_trash {
        ("Move", format!("to the {trash}"))
    } else {
        ("Remove", "from the map".to_string())
    };
    let mut list = col().key("review-list").w_full().gap(2.0);
    for (i, &id) in s.collector.items.iter().enumerate().take(MAX_REVIEW) {
        let on = include.get(i).copied().unwrap_or(true);
        let node = r.tree.node(id);
        list = list.child(
            row()
                .key(format!("review-{id}"))
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(10.0)
                .center_y()
                .radius(8.0)
                .hover(k.c.hover)
                .cursor(rune::Cursor::Pointer)
                .on_press(move |s: &mut App| toggle_review(s, i))
                .child(tick("tick".into(), on, move |s: &mut App| {
                    toggle_review(s, i)
                }))
                .child(
                    col()
                        .key("info")
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(node.name.to_string())
                                .key("name")
                                .font(style::BODY)
                                .color(if on { style::text() } else { style::muted() })
                                .truncate(),
                        )
                        .child(
                            text(r.tree.full_path(id))
                                .key("path")
                                .font(style::SMALL)
                                .color(style::muted())
                                .truncate_head(),
                        ),
                )
                .child(
                    text(format::bytes(node.size))
                        .key("size")
                        .font(style::BODY)
                        .color(if on { style::text() } else { style::muted() }),
                ),
        );
    }
    if n > MAX_REVIEW {
        list = list.child(small(
            "more",
            format!(
                "…and {} more, all ticked",
                format::count((n - MAX_REVIEW) as u64)
            ),
        ));
    }
    let picked: Vec<NodeId> = s
        .collector
        .items
        .iter()
        .enumerate()
        .filter(|(i, _)| include.get(*i).copied().unwrap_or(true))
        .map(|(_, &id)| id)
        .collect();
    let total: u64 = picked.iter().map(|&id| r.tree.node(id).size).sum();
    let note = if to_trash {
        format!(
            "They go to the {trash}, so you can restore them. Space comes back when you empty it."
        )
    } else {
        "Files on disk stay unchanged.".into()
    };
    let go = format!(
        "{verb} {} {}",
        items(picked.len()),
        if to_trash {
            format!("to {trash}")
        } else {
            "from map".into()
        }
    );
    Dialog::new("review", format!("{verb} {} {where_}?", items(n)))
        .description("Untick anything you want to keep: it stays in the collector.")
        .open(true)
        .width(560.0)
        .fit()
        .on_close(|s: &mut App| s.collector.review = None)
        .child(sheet(vec![
            list.scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .w_full()
            .max_h(340.0),
            text(format!("Total {}", format::bytes(total)))
                .key("total")
                .font(style::STRONG)
                .color(style::text())
                .mt(8.0),
            small("note", note),
            row()
                .key("review-buttons")
                .w_full()
                .gap(8.0)
                .mt(8.0)
                .justify_end()
                .child(
                    Button::new("Cancel")
                        .on_press(|s: &mut App| s.collector.review = None)
                        .build(k),
                )
                .child(
                    Button::new(go)
                        .variant(ButtonVariant::Danger)
                        .disabled(picked.is_empty())
                        .on_press(|s: &mut App| s.empty_collector())
                        .build(k),
                ),
        ]))
        .build(k, layer);
}

/// Most rows the review draws; the rest stay ticked.
const MAX_REVIEW: usize = 400;

fn toggle_review(s: &mut App, i: usize) {
    if let Some(v) = &mut s.collector.review
        && let Some(on) = v.get_mut(i)
    {
        *on = !*on;
    }
}

/// Asked when the window closes with work that would be lost.
pub fn quit_dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if !s.quit_prompt {
        return;
    }
    let Some(warning) = s.quit_warning() else {
        return;
    };
    let mut parts: Vec<El> = warning
        .lines()
        .enumerate()
        .map(|(i, line)| body(format!("line-{i}"), line.to_string()))
        .collect();
    parts.push(
        row()
            .key("quit-buttons")
            .w_full()
            .gap(8.0)
            .mt(8.0)
            .justify_end()
            .child(
                Button::new("Keep working")
                    .on_press(|s: &mut App| s.quit_prompt = false)
                    .build(k),
            )
            .child(
                Button::new("Quit anyway")
                    .variant(ButtonVariant::Danger)
                    .on_press_tx(|s: &mut App, tx: &mut Tx| {
                        s.quit_prompt = false;
                        tx.quit();
                    })
                    .build(k),
            ),
    );
    Dialog::new("quit", "Quit Bytesprawl?")
        .open(true)
        .width(460.0)
        .fit()
        .on_close(|s: &mut App| s.quit_prompt = false)
        .child(sheet(parts))
        .build(k, layer);
}

/// The keyboard shortcuts (`?`).
pub fn help_dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if !s.show_help {
        return;
    }
    let mut keys: Vec<(&str, &str)> = vec![
        ("Click", "Open a folder"),
        ("Click center / Backspace", "Go up one level"),
        ("Alt + Left / Right", "Back / forward"),
        ("Enter", "Open the hovered (or picked) folder"),
        (
            "Up / Down, Page Up / Down",
            "Pick an item in the current folder",
        ),
        ("Right, Left", "Open the picked folder, go up"),
        (
            "C or Ctrl/⌘ + Backspace",
            "Collect the hovered (or picked) item",
        ),
        ("R", "Reveal the hovered item in your file manager"),
    ];
    if platform::HAS_QUICK_LOOK {
        keys.push(("Space", "Quick Look the hovered item"));
        keys.push(("⌘ I", "Get Info"));
    }
    keys.extend([
        ("Ctrl/⌘ + R or F5", "Rescan the folder you're in"),
        ("/ or Ctrl/⌘ + F", "Search"),
        ("T", "Switch sunburst / treemap"),
        ("1  2  3  4", "Color by folder / file type / age / changes"),
        ("Esc", "Clear search, close a dialog"),
        (
            "Search filters",
            ">1gb  <10mb  *.mov  type:video  older:1y  newer:30d  is:folder",
        ),
        ("?", "Show this help"),
    ]);
    let mut grid = col().key("keys").w_full().gap(6.0);
    for (i, (key, what)) in keys.iter().enumerate() {
        grid = grid.child(
            row()
                .key(format!("key-{i}"))
                .w_full()
                .gap(16.0)
                .child(
                    text(key.to_string())
                        .key("k")
                        .font(style::BODY)
                        .color(style::text())
                        .w(210.0),
                )
                .child(body("what", what.to_string()).grow(1.0).min_w(0.0)),
        );
    }
    Dialog::new("help", "Keyboard shortcuts")
        .description("Press ? any time to see these again.")
        .open(true)
        .width(680.0)
        .click_outside(true)
        .fit()
        .on_close(|s: &mut App| s.show_help = false)
        .child(sheet(vec![
            grid.scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .w_full()
            .max_h(440.0),
            small("version", concat!("Bytesprawl ", env!("CARGO_PKG_VERSION"))),
        ]))
        .build(k, layer);
}

/// A dialog's body, inset like its title.
fn sheet(parts: Vec<El>) -> El {
    col()
        .key("sheet")
        .w_full()
        .px(16.0)
        .pb(16.0)
        .gap(6.0)
        .children(parts)
}

/// The collector's empty state after something was moved: a way to the Trash.
pub fn show_trash(k: &Kit) -> El {
    Button::new(format!("Show in {}", platform::TRASH))
        .variant(ButtonVariant::Ghost)
        .on_press(|_: &mut App| platform::open_trash())
        .build(k)
        .key("show-trash")
}

/// The Tone colours for toasts.
pub fn tone_color(t: Tone) -> Color {
    match t {
        Tone::Good => style::success(),
        Tone::Bad => style::danger(),
        Tone::Warn => style::warn(),
    }
}

pub const TABS: [(Tab, &str); 5] = [
    (Tab::Contents, "Folders"),
    (Tab::Largest, "Largest"),
    (Tab::Types, "Types"),
    (Tab::Changes, "Changes"),
    (Tab::Cleanup, "Cleanup"),
];
