//! Headless interaction tests: Rune's runtime without a window or GPU.

use crate::state::App;
use crate::{sample, ui};
use sprawl_core::layout::Segment;
use rune::{Env, Runtime};

fn open_sample() -> Runtime<App> {
    let mut app = App::new();
    sample(&mut app);
    let mut rt = Runtime::new(
        app,
        ui::view,
        (1200.0, 780.0),
        Env {
            system_dark: true,
            scale: 1.0,
        },
    );
    // The chart lays out at the size the first frame gave it.
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

/// A point on the innermost ring, right of the center disc: the sample's "Users" folder.
fn users_point(rt: &Runtime<App>) -> (f32, f32) {
    let (cx, cy) = rt.find("center").expect("center disc");
    (cx + 100.0, cy)
}

#[test]
fn clicking_a_folder_ring_opens_it_and_the_disc_goes_back_up() {
    let mut rt = open_sample();
    let root = rt.state.report.as_ref().unwrap().center;
    let (x, y) = users_point(&rt);
    rt.pointer_move(x, y);
    settle(&mut rt);
    let users = match rt.state.hovered {
        Some(Segment::Node(id)) => id,
        other => panic!("hovering the ring should name a folder, got {other:?}"),
    };
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(rt.state.report.as_ref().unwrap().center, users);

    let (cx, cy) = rt.find("center").unwrap();
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    settle(&mut rt);
    assert_eq!(rt.state.report.as_ref().unwrap().center, root);
}

#[test]
fn dragging_a_segment_onto_the_collector_collects_it() {
    let mut rt = open_sample();
    let (x, y) = users_point(&rt);
    let (bx, by) = rt.find("collector").expect("collector");
    rt.pointer_move(x, y);
    settle(&mut rt);
    rt.pointer_down(x, y);
    for i in 1..=10 {
        let t = i as f32 / 10.0;
        rt.pointer_move(x + (bx - x) * t, y + (by - y) * t);
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.state.dragging.is_some_and(|d| d.over_collector),
        "the ghost is over the collector"
    );
    rt.pointer_up(bx, by);
    settle(&mut rt);
    assert_eq!(rt.state.collector.items.len(), 1);
    assert!(rt.state.dragging.is_none());
    // A drag isn't a click: the chart stayed where it was.
    let r = rt.state.report.as_ref().unwrap();
    assert_eq!(r.center, r.tree.root());
}

#[test]
fn opening_a_folder_zooms_the_sunburst() {
    let mut rt = open_sample();
    let (x, y) = users_point(&rt);
    rt.pointer_move(x, y);
    settle(&mut rt);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    let z = rt.state.zoom.expect("a zoom starts");
    assert!(z.zoom_in);
    assert!(rt.find("zoom").is_some(), "the zoom frame draws");
}

#[test]
fn the_folder_tree_opens_in_place() {
    let mut rt = open_sample();
    let users = {
        let r = rt.state.report.as_ref().unwrap();
        r.tree.children(r.center)[0]
    };
    let child = {
        let r = rt.state.report.as_ref().unwrap();
        r.tree.children(users)[0]
    };
    assert!(rt.find(&format!("row-{child}")).is_none());
    let (ax, ay) = rt
        .find(&format!("row-{users}/arrow"))
        .or_else(|| rt.find("arrow"))
        .expect("arrow");
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    settle(&mut rt);
    assert!(rt.state.expanded.contains(&users));
    assert!(
        rt.find(&format!("row-{child}")).is_some(),
        "children show under it"
    );
    // The arrow opens the tree; it doesn't navigate the chart.
    let r = rt.state.report.as_ref().unwrap();
    assert_eq!(r.center, r.tree.root());
}

#[test]
fn right_click_opens_a_menu_whose_collect_item_collects() {
    let mut rt = open_sample();
    let (x, y) = users_point(&rt);
    rt.pointer_move(x, y);
    settle(&mut rt);
    rt.update(|s, tx| {
        let Some(Segment::Node(id)) = s.hovered else {
            panic!("hovering Users")
        };
        crate::menus::context(s, id, rune::PointerPress { x, y }, tx);
    });
    settle(&mut rt);
    let (id, _) = rt.state.context.expect("the drawn menu is open off macOS");
    let (mx, my) = rt.find("context-item2").expect("Add to Collector");
    rt.pointer_move(mx, my);
    rt.pointer_down(mx, my);
    rt.pointer_up(mx, my);
    settle(&mut rt);
    assert_eq!(rt.state.collector.items, vec![id]);
    assert!(rt.state.context.is_none());
}

fn click(rt: &mut Runtime<App>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn key(rt: &mut Runtime<App>, key: rune::Key) -> bool {
    let e = rune::KeyEvent {
        key,
        mods: rune::Mods::default(),
    };
    let mut handled = false;
    rt.update(|s, tx| handled = crate::on_key(s, &e, tx));
    settle(rt);
    handled
}

#[test]
fn the_collector_asks_first_and_moves_only_what_stays_ticked() {
    let mut rt = open_sample();
    let ids = {
        let r = rt.state.report.as_ref().unwrap();
        r.tree.largest_files(r.center, 2)
    };
    rt.update(|s, _tx| s.collect_many(&ids));
    settle(&mut rt);
    rt.update(|s, _tx| s.open_review());
    settle(&mut rt);
    assert!(rt.find("review-list").is_some(), "the review lists them");
    // Untick the first one, then confirm.
    click(&mut rt, &format!("review-{}/tick", ids[0]));
    assert_eq!(rt.state.collector.review, Some(vec![false, true]));
    rt.update(|s, _tx| s.empty_collector());
    settle(&mut rt);
    let r = rt.state.report.as_ref().unwrap();
    assert!(r.tree.is_attached(ids[0]), "the unticked one stays");
    assert!(
        !r.tree.is_attached(ids[1]),
        "the ticked one is gone from the map"
    );
    assert_eq!(rt.state.collector.items, vec![ids[0]]);
    assert!(rt.state.collector.review.is_none());
}

#[test]
fn the_cleanup_tab_shows_ideas_that_collect_their_ticked_items() {
    let mut rt = open_sample();
    rt.update(|s, _tx| {
        s.tab = crate::state::Tab::Cleanup;
        s.sync();
    });
    settle(&mut rt);
    let idea = rt
        .state
        .ideas
        .first()
        .cloned()
        .expect("the sample has ideas");
    assert!(rt.find(&format!("idea-{}", idea.idea as u8)).is_some());
    let ticked: Vec<_> = idea
        .items
        .iter()
        .copied()
        .filter(|&id| idea.ticked(id))
        .collect();
    rt.update(|s, _tx| s.collect_many(&ticked));
    assert_eq!(rt.state.collector.items.len(), ticked.len());
}

#[test]
fn keys_switch_views_pick_items_and_open_help() {
    let mut rt = open_sample();
    assert!(key(&mut rt, rune::Key::Text("t".into())));
    assert_eq!(rt.state.view, crate::state::ViewMode::Treemap);
    assert!(key(&mut rt, rune::Key::Text("3".into())));
    assert_eq!(rt.state.color, bytesprawl::theme::ColorMode::Age);
    assert!(rt.find("legend").is_some(), "colour by age explains itself");
    // Down picks the largest item; Right opens it.
    assert!(key(&mut rt, rune::Key::Down));
    let first = {
        let r = rt.state.report.as_ref().unwrap();
        r.tree.children(r.center)[0]
    };
    assert_eq!(rt.state.report.as_ref().unwrap().selection(), Some(first));
    assert!(key(&mut rt, rune::Key::Right));
    assert_eq!(rt.state.report.as_ref().unwrap().center, first);
    assert!(key(&mut rt, rune::Key::Text("?".into())));
    assert!(rt.find("keys").is_some(), "the shortcuts dialog shows");
    assert!(key(&mut rt, rune::Key::Escape));
    assert!(!rt.state.show_help);
}

#[test]
fn preferences_survive_a_round_trip() {
    let mut app = App::new();
    app.view = crate::state::ViewMode::Treemap;
    app.color = bytesprawl::theme::ColorMode::Kind;
    app.keep_scans = true;
    let p = app.prefs();
    let text = serde_json::to_string(&p).unwrap();
    let back: crate::prefs::Prefs = serde_json::from_str(&text).unwrap();
    assert_eq!(back, p);
    // Missing fields (an older file) fall back to defaults.
    let old: crate::prefs::Prefs = serde_json::from_str(r#"{"keep_scans":true}"#).unwrap();
    assert!(old.keep_scans);
    assert_eq!(old.view, crate::state::ViewMode::Sunburst);
}

#[test]
fn a_narrow_window_puts_the_views_on_a_second_toolbar_line() {
    let mut app = App::new();
    sample(&mut app);
    let mut rt = Runtime::new(
        app,
        ui::view,
        (760.0, 560.0),
        Env {
            system_dark: true,
            scale: 1.0,
        },
    );
    settle(&mut rt);
    assert_eq!(rt.state.window_w, 760.0);
    assert!(rt.find("toolbar-2").is_some());
}

/// A real (large) scan, back to the disks, then the sample disk: nothing from the first
/// report may reach the second.
#[cfg(unix)]
#[test]
fn sample_after_a_real_scan() {
    use crate::state::Tab;
    use bytesprawl::theme::ColorMode;
    let opts = sprawl_core::scan::ScanOptions::folder("/usr");
    let progress = sprawl_core::scan::Progress::default();
    let big = sprawl_core::scan::scan(&opts, &progress).expect("scan /usr");
    for tab in [
        Tab::Contents,
        Tab::Largest,
        Tab::Types,
        Tab::Changes,
        Tab::Cleanup,
    ] {
        for color in [
            ColorMode::Folder,
            ColorMode::Kind,
            ColorMode::Age,
            ColorMode::Changes,
        ] {
            let mut rt = Runtime::new(
                App::new(),
                ui::view,
                (1200.0, 780.0),
                Env {
                    system_dark: true,
                    scale: 1.0,
                },
            );
            settle(&mut rt);
            let mut t = big.clone();
            t.on_disk = true;
            rt.update(|s, _| {
                s.open_tree(t);
                s.tab = tab;
                s.color = color;
                s.sync();
            });
            settle(&mut rt);
            // Hover the chart at the top level (the sample opens there too), then back to the
            // disks. The chart's cached rings hold node ids of this tree.
            assert!(rt.state.chart_rect[2] > 20.0, "the chart laid out");
            rt.update(|s, _| {
                let r = s.report.as_ref().unwrap();
                let last = *r.tree.children(r.tree.root()).last().unwrap();
                s.expanded.insert(last);
            });
            settle(&mut rt);
            if let Some((x, y)) = rt.find("center") {
                rt.pointer_move(x + 120.0, y);
            }
            settle(&mut rt);
            rt.update(|s, _| s.close_report());
            settle(&mut rt);
            rt.update(|s, _| s.open_sample());
            settle(&mut rt);
            if let Some((x, y)) = rt.find("center") {
                rt.pointer_move(x + 60.0, y + 30.0);
            }
            settle(&mut rt);
        }
    }
}

/// A big synthetic tree: one 110k-entry folder (a browser cache) and a deep,
/// bushy project tree of ~600k files.
fn big_tree() -> sprawl_core::Tree {
    let mut b = sprawl_core::TreeBuilder::new("Bench", "/bench", true);
    for i in 0..110_000u64 {
        b.add_path(
            &format!("cache/Cache_Data/f{i:06}"),
            4096 + (i % 97) * 1024,
            Some(1_700_000_000),
        );
    }
    for a in 0..12 {
        for c in 0..12 {
            for d in 0..12 {
                for f in 0..350u64 {
                    let size = 1000
                        + (a * 7919 + c * 104_729 + d * 31 + f as usize * 13) as u64 % 9_000_000;
                    b.add_path(
                        &format!("projects/p{a}/m{c}/s{d}/file{f}.bin"),
                        size,
                        Some(1_600_000_000 + f as i64),
                    );
                }
            }
        }
    }
    b.finish()
}

/// Frame times of the real view on a big tree, headless (view, layout and
/// scene building; no GPU). `cargo test -p bytesprawl-rune --release frame_times -- --ignored --nocapture`
#[test]
#[ignore]
fn frame_times() {
    use crate::state::{Tab, ViewMode};
    use std::time::Instant;
    let tree = big_tree();
    let wide = tree
        .children(tree.root())
        .iter()
        .copied()
        .find(|&c| tree.node(c).name == "cache")
        .unwrap();
    let wide = tree.children(wide)[0];
    let ms = |t: Instant, n: usize| t.elapsed().as_secs_f64() * 1000.0 / n as f64;
    let only = std::env::var("ONLY").unwrap_or_default();
    for view in [ViewMode::Sunburst, ViewMode::Treemap] {
        for tab in [Tab::Contents, Tab::Largest, Tab::Types, Tab::Cleanup] {
            if !format!("{view:?} {tab:?}").contains(&only) {
                continue;
            }
            let mut rt = Runtime::new(
                App::new(),
                ui::view,
                (1200.0, 780.0),
                Env {
                    system_dark: true,
                    scale: 1.0,
                },
            );
            settle(&mut rt);
            let t = tree.clone();
            let open = Instant::now();
            rt.update(move |s, _| {
                s.open_tree(t);
                s.view = view;
                s.tab = tab;
                s.sync();
            });
            rt.frame(1.0 / 60.0);
            let open = ms(open, 1);
            settle(&mut rt);
            let t = Instant::now();
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
            }
            let idle = ms(t, 30);
            let (cx, cy) = rt.find("center").unwrap_or((600.0, 400.0));
            let t = Instant::now();
            for i in 0..30 {
                rt.pointer_move(cx + 80.0 + i as f32 * 3.0, cy + 10.0);
                rt.frame(1.0 / 60.0);
            }
            let hover = ms(t, 30);
            let t = Instant::now();
            rt.update(move |s, _| {
                s.open(wide);
                s.sync();
            });
            for _ in 0..40 {
                rt.frame(1.0 / 60.0);
            }
            let zoom = ms(t, 40);
            // The headless runtime doesn't advance the app clock: end the zoom by hand.
            rt.update(|s, _| s.zoom = None);
            rt.frame(1.0 / 60.0);
            let t = Instant::now();
            for i in 0..30 {
                rt.pointer_move(cx + 80.0 + i as f32 * 3.0, cy + 10.0);
                rt.frame(1.0 / 60.0);
            }
            if std::env::var_os("HOVER_WIDE").is_some() {
                for i in 0..600 {
                    rt.pointer_move(cx + 80.0 + (i % 50) as f32 * 3.0, cy + 10.0);
                    rt.frame(1.0 / 60.0);
                }
            }
            let hover_wide = ms(t, 30);
            let t = Instant::now();
            for c in &sprawl_core::Category::ALL[..5] {
                rt.update(move |s, _| {
                    s.tab = Tab::Types;
                    s.only_type = Some(*c);
                    s.sync();
                });
                rt.frame(1.0 / 60.0);
            }
            let types = ms(t, 5);
            println!(
                "{view:?} {tab:?}: open {open:.1} ms, idle {idle:.2}, hover {hover:.2}, open wide (40 frames) {zoom:.2}, hover wide {hover_wide:.2}, open type {types:.1} ms/frame"
            );
        }
    }
}

// ---------------------------------------------------------------- ported from the egui app's tests

/// A runtime that polls like the real app (scans, saving, moving to the Trash land).
fn live(app: App) -> Runtime<App> {
    let mut rt = Runtime::new(
        app,
        ui::view,
        (1280.0, 800.0),
        Env {
            system_dark: true,
            scale: 1.0,
        },
    );
    rt.poll = Some(|s, clock, tx| s.poll(clock, tx));
    settle(&mut rt);
    rt
}

/// A fresh app with no disks listed, so what the home screen shows doesn't depend on the machine.
fn bare() -> App {
    let mut app = App::new();
    app.disks.clear();
    app.refresh_disks = false;
    app
}

fn wait(rt: &mut Runtime<App>, what: &str, done: impl Fn(&App) -> bool) {
    for _ in 0..1000 {
        rt.frame(1.0 / 60.0);
        if done(&rt.state) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

fn tmp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("bytesprawl-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every text and label drawn in the last frame.
fn shown(rt: &Runtime<App>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .flat_map(|e| [e.text, e.label])
        .flatten()
        .collect()
}

fn shows(rt: &Runtime<App>, part: &str) -> bool {
    shown(rt).iter().any(|t| t.contains(part))
}

/// Clicks the element showing `part` (a button's label, say).
fn click_text(rt: &mut Runtime<App>, part: &str) {
    let e = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(part)))
        .unwrap_or_else(|| panic!("{part:?} is on screen"));
    let (x, y) = (e.rect[0] + e.rect[2] / 2.0, e.rect[1] + e.rect[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

fn toasted(s: &App, part: &str) -> bool {
    s.toasts.iter().any(|t| t.text.contains(part))
}

fn recent(path: &std::path::Path) -> bytesprawl::settings::RecentScan {
    bytesprawl::settings::RecentScan {
        path: path.to_path_buf(),
        size: 0,
        files: 0,
        scanned_at: 0,
        pinned: false,
    }
}

fn cmd(rt: &mut Runtime<App>, key: rune::Key) -> bool {
    let e = rune::KeyEvent {
        key,
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    };
    let mut handled = false;
    rt.update(|s, tx| handled = crate::on_key(s, &e, tx));
    settle(rt);
    handled
}

#[test]
fn closing_with_nothing_to_lose_just_quits() {
    let mut rt = open_sample();
    assert!(rt.state.quit_warning().is_none());
    rt.update(crate::on_close);
    assert!(!rt.state.quit_prompt);
}

#[test]
fn closing_with_a_full_collector_asks_first() {
    let mut rt = open_sample();
    let id = rt
        .state
        .report
        .as_ref()
        .unwrap()
        .find("Users/alex")
        .unwrap();
    rt.update(|s, _| s.collect(id));
    let warning = rt.state.quit_warning().expect("work would be lost");
    assert!(
        warning.contains("haven't removed from the map"),
        "{warning}"
    );
    assert!(
        warning.contains("1 item ("),
        "one item is singular: {warning}"
    );
    rt.update(crate::on_close);
    settle(&mut rt);
    assert!(
        rt.state.quit_prompt,
        "the close is held and the window asks"
    );
    assert!(shows(&rt, "Quit anyway"));
    // Esc is "keep working": nothing is lost.
    assert!(key(&mut rt, rune::Key::Escape));
    assert!(!rt.state.quit_prompt);
    assert_eq!(rt.state.collector.items, vec![id]);
}

#[test]
fn rescanning_a_folder_updates_it_in_place() {
    use sprawl_core::scan::{Progress, ScanOptions, scan};
    let dir = tmp_dir("rescan");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/a.bin"), vec![1u8; 10_000]).unwrap();
    std::fs::write(dir.join("other.bin"), vec![2u8; 10_000]).unwrap();
    let tree = scan(&ScanOptions::folder(&dir), &Progress::default()).unwrap();
    let mut rt = live(bare());
    rt.update(|s, _| {
        s.open_tree(tree);
        let r = s.report.as_ref().unwrap();
        let (sub, a) = (r.find("sub").unwrap(), r.find("sub/a.bin").unwrap());
        s.open(sub);
        s.collect(a);
    });
    settle(&mut rt);
    let (sub, before) = {
        let r = rt.state.report.as_ref().unwrap();
        (r.center, r.tree.node(r.tree.root()).size)
    };

    std::fs::write(dir.join("sub/b.bin"), vec![3u8; 200_000]).unwrap();
    assert!(cmd(&mut rt, rune::Key::Command('r')));
    wait(&mut rt, "the rescan", |s| {
        s.scan.is_none() && s.report.as_ref().unwrap().tree.node(sub).files == 2
    });
    let r = rt.state.report.as_ref().unwrap();
    assert_eq!(r.center, sub, "still looking at the same folder");
    assert!(r.tree.node(r.tree.root()).size >= before + 200_000);
    assert_eq!(r.tree.node(r.tree.root()).files, 3);
    let collected = &rt.state.collector.items;
    assert_eq!(collected.len(), 1, "collected items survive the rescan");
    assert!(r.tree.is_attached(collected[0]));
    assert_eq!(r.tree.rel_path(collected[0]), "sub/a.bin");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A finished scan is saved; a new session reopens it from the recent list without
/// scanning, marked as a saved scan.
#[test]
fn scans_are_saved_and_reopen_without_scanning() {
    let tmp = tmp_dir("saved-ui");
    let (folder, store) = (tmp.join("folder"), tmp.join("store"));
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    std::fs::write(folder.join("sub/a.bin"), vec![1u8; 30_000]).unwrap();
    let app = || {
        let mut app = bare();
        app.saved_dir = Some(store.clone());
        app.saved = bytesprawl::saved::list(&store);
        app.keep_scans = true;
        app.recent = vec![recent(&folder)];
        app
    };

    let mut rt = live(app());
    rt.update(|s, _| s.scan_recent(0));
    wait(&mut rt, "the scan", |s| {
        s.report.is_some() && s.scan.is_none()
    });
    let size = {
        let r = rt.state.report.as_ref().unwrap();
        r.tree.node(r.tree.root()).size
    };
    assert!(size >= 30_000);
    bytesprawl::saved::flush();
    assert_eq!(bytesprawl::saved::list(&store).len(), 1);
    drop(rt);

    // The folder changes on disk; the saved scan still shows the old state.
    std::fs::write(folder.join("sub/b.bin"), vec![2u8; 50_000]).unwrap();
    let mut rt = live(app());
    assert!(
        shows(&rt, "Open"),
        "the recent folder offers its saved scan"
    );
    let meta = rt
        .state
        .saved_for(&folder.to_string_lossy())
        .cloned()
        .expect("saved");
    rt.update(|s, _| s.open_saved(meta));
    wait(&mut rt, "the saved scan", |s| s.report.is_some());
    let r = rt.state.report.as_ref().unwrap();
    assert!(r.restored);
    assert_eq!(
        r.tree.node(r.tree.root()).size,
        size,
        "opened as saved, not rescanned"
    );
    std::fs::remove_dir_all(&tmp).unwrap();
}

/// Scanning a folder again keeps the replaced scan, and the Changes tab shows what grew
/// since then.
#[test]
fn changes_tab_compares_with_the_previous_scan() {
    let tmp = tmp_dir("changes-ui");
    let (folder, store) = (tmp.join("folder"), tmp.join("store"));
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    std::fs::write(folder.join("sub/a.bin"), vec![1u8; 30_000]).unwrap();
    std::fs::write(folder.join("same.bin"), vec![1u8; 30_000]).unwrap();
    let mut app = bare();
    app.saved_dir = Some(store.clone());
    app.keep_scans = true;
    app.recent = vec![recent(&folder)];
    let mut rt = live(app);
    rt.update(|s, _| s.scan_recent(0));
    wait(&mut rt, "the first scan", |s| {
        s.report.is_some() && s.scan.is_none()
    });
    bytesprawl::saved::flush();
    assert_eq!(bytesprawl::saved::list(&store).len(), 1);
    // The scan timestamps are in seconds; make sure the second one is later.
    std::thread::sleep(std::time::Duration::from_millis(1100));

    std::fs::write(folder.join("sub/b.bin"), vec![2u8; 200_000]).unwrap();
    rt.update(|s, _| {
        s.close_report();
        s.scan_recent(0);
    });
    wait(&mut rt, "the second scan", |s| {
        s.scan.is_none()
            && s.report
                .as_ref()
                .is_some_and(|r| r.tree.node(r.tree.root()).files == 3)
    });
    bytesprawl::saved::flush();
    assert!(
        bytesprawl::saved::previous_file(&store).exists(),
        "the replaced scan is kept"
    );

    rt.update(|s, _| {
        s.tab = crate::state::Tab::Changes;
        s.sync();
    });
    wait(&mut rt, "the previous scan", |s| !s.changes.is_empty());
    let changes = &rt.state.changes;
    assert_eq!(changes.len(), 1, "same.bin didn't change: {changes:?}");
    assert_eq!(changes[0].name, "sub");
    assert!(changes[0].delta() >= 200_000);
    std::fs::remove_dir_all(&tmp).unwrap();
}

/// A file replaced since the scan isn't moved to the Trash from the old map.
#[test]
fn items_changed_since_the_scan_stay_collected() {
    use sprawl_core::scan::{Progress, ScanOptions, scan};
    let dir = tmp_dir("changed");
    let file = dir.join("video.mov");
    std::fs::write(&file, vec![1u8; 20_000]).unwrap();
    let tree = scan(&ScanOptions::folder(&dir), &Progress::default()).unwrap();
    // Replaced afterwards by a different file with the same name.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();

    let mut rt = live(bare());
    rt.update(|s, _| {
        s.open_tree(tree);
        let id = s.report.as_ref().unwrap().find("video.mov").unwrap();
        s.collect(id);
        s.open_review();
        s.empty_collector();
    });
    wait(&mut rt, "the move", |s| s.trashing.is_none());
    assert!(file.exists(), "the newer file was left alone");
    assert_eq!(rt.state.collector.items.len(), 1, "and stays collected");
    assert!(toasted(&rt.state, "changed on disk since the scan"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn untouched_items_are_not_reported_as_changed() {
    use sprawl_core::scan::{Progress, ScanOptions, scan};
    let dir = tmp_dir("unchanged");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("a.bin"), vec![1u8; 5_000]).unwrap();
    std::fs::write(dir.join("sub/b.txt"), b"hello").unwrap();
    let tree = scan(&ScanOptions::folder(&dir), &Progress::default()).unwrap();
    let changed = |id| crate::state::changed_on_disk(&tree, id, &tree.full_path(id));
    let mut ids = vec![tree.root()];
    while let Some(id) = ids.pop() {
        assert!(!changed(id), "{}", tree.full_path(id));
        ids.extend(tree.children(id));
    }
    // A folder replaced by a file is a change.
    let sub = *tree
        .children(tree.root())
        .iter()
        .find(|&&c| tree.node(c).name == "sub")
        .unwrap();
    std::fs::remove_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub"), b"now a file").unwrap();
    assert!(changed(sub));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn arrow_keys_pick_open_and_go_back_up() {
    let mut rt = open_sample();
    let (root, kids) = {
        let r = rt.state.report.as_ref().unwrap();
        (r.center, r.tree.children(r.center).to_vec())
    };
    let picked = |rt: &Runtime<App>| rt.state.report.as_ref().unwrap().selection();
    key(&mut rt, rune::Key::Down);
    assert_eq!(picked(&rt), Some(kids[0]), "first item");
    key(&mut rt, rune::Key::Down);
    key(&mut rt, rune::Key::Down);
    key(&mut rt, rune::Key::Up);
    assert_eq!(picked(&rt), Some(kids[1]));
    key(&mut rt, rune::Key::Up);
    key(&mut rt, rune::Key::Up);
    assert_eq!(picked(&rt), Some(kids[0]), "stops at the top");

    // Right opens the picked folder, Left comes back with it still picked.
    key(&mut rt, rune::Key::Right);
    assert_eq!(rt.state.report.as_ref().unwrap().center, kids[0]);
    assert_eq!(picked(&rt), None, "nothing picked inside yet");
    key(&mut rt, rune::Key::Left);
    assert_eq!(rt.state.report.as_ref().unwrap().center, root);
    assert_eq!(picked(&rt), Some(kids[0]));

    // C collects the picked item when the mouse isn't over anything.
    rt.pointer_move(2.0, 2.0);
    settle(&mut rt);
    assert!(key(&mut rt, rune::Key::Text("c".into())));
    assert_eq!(rt.state.collector.items, vec![kids[0]]);
}

#[test]
fn command_backspace_collects_the_picked_item() {
    let mut rt = open_sample();
    rt.pointer_move(2.0, 2.0);
    settle(&mut rt);
    key(&mut rt, rune::Key::Down);
    let (picked, center) = {
        let r = rt.state.report.as_ref().unwrap();
        (r.selection().unwrap(), r.center)
    };
    assert!(cmd(&mut rt, rune::Key::Backspace));
    assert_eq!(rt.state.collector.items, vec![picked]);
    assert_eq!(
        rt.state.report.as_ref().unwrap().center,
        center,
        "didn't go up a level"
    );
}

#[test]
fn an_unticked_cleanup_item_is_left_out() {
    let mut rt = open_sample();
    rt.update(|s, _| {
        s.tab = crate::state::Tab::Cleanup;
        s.sync();
    });
    settle(&mut rt);
    let idea = rt
        .state
        .ideas
        .iter()
        .find(|i| i.items.iter().filter(|&&id| i.ticked(id)).count() > 1)
        .cloned()
        .expect("the sample has a cleanup idea with several ticked items");
    let ticked: Vec<_> = idea
        .items
        .iter()
        .copied()
        .filter(|&id| idea.ticked(id))
        .collect();
    let skipped = ticked[0];
    rt.update(|s, _| {
        s.report.as_mut().unwrap().picks.insert(skipped, false);
        s.sync();
    });
    settle(&mut rt);
    click(&mut rt, &format!("idea-{}/actions", idea.idea as u8));
    let collected = &rt.state.collector.items;
    assert_eq!(collected.len(), ticked.len() - 1);
    assert!(!collected.contains(&skipped));
}

/// A damaged saved scan fails to open with a message, and is forgotten.
#[test]
fn a_damaged_saved_scan_is_reported_and_forgotten() {
    let tmp = tmp_dir("damaged");
    let (folder, store) = (tmp.join("folder"), tmp.join("store"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.bin"), vec![1u8; 10_000]).unwrap();
    // A valid saved scan, then cut in half on disk.
    let tree = sprawl_core::scan::scan(
        &sprawl_core::scan::ScanOptions::folder(&folder),
        &sprawl_core::scan::Progress::default(),
    )
    .unwrap();
    let path = folder.display().to_string();
    bytesprawl::saved::save(
        &store,
        &path,
        &bytesprawl::saved::encode(&tree, 100, None, None),
    )
    .unwrap();
    let file = bytesprawl::saved::file_for(&store, &path);
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();

    let mut app = bare();
    app.saved_dir = Some(store.clone());
    app.saved = bytesprawl::saved::list(&store);
    app.recent = vec![recent(&folder)];
    let mut rt = live(app);
    let meta = rt.state.saved_for(&path).cloned().expect("listed");
    rt.update(|s, _| s.open_saved(meta));
    wait(&mut rt, "the failure", |s| {
        toasted(s, "Couldn't open the saved scan")
    });
    assert!(rt.state.report.is_none());
    bytesprawl::saved::flush();
    assert!(!file.exists(), "the damaged file is gone");
    assert!(
        rt.state.saved_for(&path).is_none(),
        "no Open button for it any more"
    );
    std::fs::remove_dir_all(&tmp).unwrap();
}

/// Empty folders and zero-byte files draw without panicking in every view.
#[test]
fn empty_and_zero_byte_trees_render() {
    use crate::state::{Tab, ViewMode};
    let empty = sprawl_core::TreeBuilder::new("Empty", "/empty", true).finish();
    let mut b = sprawl_core::TreeBuilder::new("Zeros", "/zeros", true);
    for p in ["a/one", "a/two", "b/three", "four"] {
        b.add_path(p, 0, None);
    }
    for tree in [empty, b.finish()] {
        let mut rt = live(bare());
        rt.update(|s, _| s.open_tree(tree));
        for view in [ViewMode::Sunburst, ViewMode::Treemap] {
            for color in bytesprawl::theme::ColorMode::ALL {
                for tab in [Tab::Contents, Tab::Largest, Tab::Types, Tab::Cleanup] {
                    rt.update(|s, _| {
                        (s.view, s.color, s.tab) = (view, color, tab);
                        s.sync();
                    });
                    rt.pointer_move(560.0, 300.0);
                    rt.frame(1.0 / 60.0);
                    rt.frame(1.0 / 60.0);
                }
            }
        }
        key(&mut rt, rune::Key::Down);
        key(&mut rt, rune::Key::Right);
    }
}

#[test]
fn a_folder_given_at_start_is_scanned() {
    let dir = tmp_dir("start");
    std::fs::write(dir.join("a.bin"), vec![1u8; 10_000]).unwrap();
    let mut app = bare();
    app.scan_on_start = Some(dir.clone());
    let mut rt = live(app);
    wait(&mut rt, "the scan", |s| s.report.is_some());
    let r = rt.state.report.as_ref().unwrap();
    assert_eq!(r.tree.node(r.tree.root()).files, 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pinning_a_recent_folder() {
    let tmp = std::env::temp_dir();
    let mut app = bare();
    app.recent = (0..2)
        .map(|i| bytesprawl::settings::RecentScan {
            size: 1,
            files: 1,
            ..recent(&tmp.join(format!("f{i}")))
        })
        .collect();
    let mut rt = live(app);
    assert!(!shows(&rt, "Unpin"));
    rt.update(|s, _| s.toggle_pin(1));
    settle(&mut rt);
    let r = &rt.state.recent;
    assert!(r[0].pinned, "pinned moves to the top");
    assert_eq!(r[0].path, tmp.join("f1"));
    assert!(shows(&rt, "Unpin"));
}

#[test]
fn clicking_a_file_type_lists_its_files() {
    let mut rt = open_sample();
    rt.update(|s, _| {
        s.tab = crate::state::Tab::Types;
        s.sync();
    });
    settle(&mut rt);
    click(&mut rt, "type-Video");
    let video = sprawl_core::NodeKind::File(sprawl_core::Category::Video);
    let r = rt.state.report.as_ref().unwrap();
    let files = &rt.state.type_files;
    assert!(!files.is_empty());
    assert!(files.iter().all(|&id| r.tree.node(id).kind == video));
    // The chart lights the listed files up and dims the rest.
    assert!(r.type_lit(files[0]));
    assert!(
        r.tree
            .largest_files(r.center, 60)
            .iter()
            .any(|&id| !r.type_lit(id))
    );
}

/// Every way out of an open file type: its button, Esc, the Types tab and any other tab.
#[test]
fn leaving_a_file_type() {
    let mut rt = open_sample();
    type Leave = fn(&mut Runtime<App>);
    let ways: [(&str, Leave); 4] = [
        ("button", |rt| click(rt, "all-types")),
        ("Esc", |rt| assert!(key(rt, rune::Key::Escape))),
        ("Types tab", |rt| click(rt, "tab-Types")),
        ("Largest tab", |rt| click(rt, "tab-Largest")),
    ];
    for (way, leave) in ways {
        rt.update(|s, _| {
            s.tab = crate::state::Tab::Types;
            s.sync();
        });
        settle(&mut rt);
        click(&mut rt, "type-Video");
        assert!(rt.state.only_type.is_some(), "{way}: opened");
        assert!(rt.find("tabs").is_some(), "{way}: tabs stay");
        leave(&mut rt);
        settle(&mut rt);
        assert_eq!(rt.state.only_type, None, "{way}");
        let r = rt.state.report.as_ref().unwrap();
        assert_eq!(r.only_type, None, "{way}: the chart is whole again");
        assert!(rt.find("type-header").is_none(), "{way}");
    }
}

#[test]
fn collected_items_leave_the_list() {
    let mut rt = open_sample();
    let (users, others) = {
        let r = rt.state.report.as_ref().unwrap();
        let kids = r.tree.children(r.center).to_vec();
        (kids[0], kids[1..].to_vec())
    };
    assert!(rt.find(&format!("row-{users}")).is_some());
    rt.update(|s, _| s.collect(users));
    settle(&mut rt);
    assert!(
        rt.find(&format!("row-{users}")).is_none(),
        "a collected folder leaves the list"
    );
    assert!(
        rt.find(&format!("row-{}", others[0])).is_some(),
        "the rest stay"
    );
}

#[test]
fn one_collected_item_is_singular() {
    let mut rt = open_sample();
    let id = rt
        .state
        .report
        .as_ref()
        .unwrap()
        .find("Users/alex")
        .unwrap();
    rt.update(|s, _| {
        s.collect(id);
        s.open_review();
    });
    settle(&mut rt);
    assert!(shows(&rt, "1 item"));
    assert!(!shows(&rt, "1 items"));
}

/// After a scan, duplicates are looked for on their own; on a copy-on-write file system
/// (set `BYTESPRAWL_COW_DIR` to a folder on one) the Cleanup card turns them into clones.
/// Elsewhere the copies can go to the collector, one of each kept.
#[test]
fn duplicate_files_become_clones() {
    use bytesprawl::dupes::Dupes;
    let base = std::env::var_os("BYTESPRAWL_COW_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("bytesprawl-dupes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Backup")).unwrap();
    let data: Vec<u8> = (0..2_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(5 * 86_400);
    for name in ["Movie.mov", "Backup/Movie.mov", "Backup/Movie copy.mov"] {
        std::fs::write(dir.join(name), &data).unwrap();
        std::fs::File::options()
            .write(true)
            .open(dir.join(name))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let mut app = bare();
    app.scan_on_start = Some(dir.clone());
    app.tab = crate::state::Tab::Cleanup;
    let mut rt = live(app);
    wait(&mut rt, "the duplicates", |s| {
        s.report
            .as_ref()
            .is_some_and(|r| !r.dupes.busy() && !matches!(r.dupes, Dupes::Off))
    });
    settle(&mut rt);
    let (keep, can_clone) = match &rt.state.report.as_ref().unwrap().dupes {
        Dupes::Found { groups, can_clone } => (groups[0].keep.id, *can_clone),
        other => panic!("found nothing: {}", matches!(other, Dupes::Off)),
    };
    // Unticking the only group leaves nothing to do.
    rt.update(|s, _| {
        s.report.as_mut().unwrap().dupes_off.insert(keep);
    });
    settle(&mut rt);
    assert!(shows(&rt, "Nothing ticked"));
    rt.update(|s, _| s.report.as_mut().unwrap().dupes_off.clear());
    settle(&mut rt);
    if !can_clone {
        click_text(&mut rt, "Collect 2 copies");
        assert_eq!(rt.state.collector.items.len(), 2);
        assert!(
            !rt.state.collector.items.contains(&keep),
            "one of each is kept"
        );
        std::fs::remove_dir_all(&dir).unwrap();
        return;
    }
    click_text(&mut rt, "Turn 2 copies into clones");
    wait(&mut rt, "the clones", |s| {
        matches!(s.report.as_ref().unwrap().dupes, Dupes::Done { .. })
    });
    let Dupes::Done {
        replaced,
        failed,
        freed,
    } = &rt.state.report.as_ref().unwrap().dupes
    else {
        unreachable!()
    };
    assert_eq!((*replaced, failed.len()), (2, 0), "{failed:?}");
    assert!(*freed >= 4_000_000);
    for name in ["Movie.mov", "Backup/Movie.mov", "Backup/Movie copy.mov"] {
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), data);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// One locked item in a batch: the others go to the Recycle Bin, the locked one stays on the
/// map and in the collector, and the toast says what happened. Uses the real Recycle Bin (the
/// moved items are restored), so it's ignored by default.
#[cfg(windows)]
#[test]
#[ignore = "uses the real Recycle Bin"]
fn a_partly_failed_move_updates_the_map_and_says_so() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tmp_dir("trash-partial");
    for (name, bytes) in [("a.bin", 4096), ("b.bin", 8192), ("locked.bin", 12288)] {
        std::fs::write(dir.join(name), vec![0u8; bytes]).unwrap();
    }
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(dir.join("locked.bin"))
        .unwrap();
    let tree = sprawl_core::scan::scan(
        &sprawl_core::scan::ScanOptions::folder(&dir),
        &sprawl_core::scan::Progress::default(),
    )
    .unwrap();
    let ids: Vec<_> = tree.children(tree.root()).to_vec();
    assert_eq!(ids.len(), 3);

    let mut rt = live(bare());
    rt.update(|s, _| {
        s.open_tree(tree);
        s.collect_many(&ids);
        s.open_review();
        s.empty_collector();
    });
    wait(&mut rt, "the move", |s| s.trashing.is_none());
    assert!(toasted(
        &rt.state,
        "but 1 item couldn't be moved: an item is open in another program"
    ));
    let r = rt.state.report.as_ref().unwrap();
    let left: Vec<String> = r
        .tree
        .children(r.tree.root())
        .iter()
        .map(|&c| r.tree.node(c).name.to_string())
        .collect();
    assert_eq!(left, ["locked.bin"], "moved items left the map");
    assert_eq!(
        rt.state.collector.items.len(),
        1,
        "the locked item stays collected"
    );
    drop(held);

    let binned: Vec<_> = trash::os_limited::list()
        .unwrap()
        .into_iter()
        .filter(|i| {
            ["a.bin", "b.bin"]
                .iter()
                .any(|n| i.original_path() == dir.join(n))
        })
        .collect();
    assert_eq!(binned.len(), 2);
    trash::os_limited::restore_all(binned).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The scan screen's bar while the NTFS file table is read (sizes are still 0
/// then): it follows the table, not the bytes, so it doesn't sit at 0%.
#[test]
fn reading_the_file_table_moves_the_progress_bar() {
    use bytesprawl::platform::ScanSnapshot;
    let gb = 1_000_000_000;
    let snap = |bytes, table, building| ScanSnapshot {
        bytes,
        table,
        building,
        ..Default::default()
    };
    // A folder walk: bytes against the disk's used space.
    let (f, line) = ui::scan_progress(&snap(100 * gb, None, false), Some(400 * gb));
    assert_eq!(f, Some(0.25));
    assert_eq!(line.as_deref(), Some("25%"));
    // Halfway through the table, no sizes yet.
    let (f, line) = ui::scan_progress(&snap(0, Some(0.5), false), Some(400 * gb));
    assert_eq!(f, Some(0.45));
    assert_eq!(line.as_deref(), Some("45%"));
    // Table read, the tree is being built from it: sizes fill the rest.
    let (f, line) = ui::scan_progress(&snap(200 * gb, Some(1.0), false), Some(400 * gb));
    assert!((f.unwrap() - 0.95).abs() < 1e-9);
    assert_eq!(line.as_deref(), Some("95%"));
    // A folder scan through the table has no size to compare, but still a bar.
    let (f, _) = ui::scan_progress(&snap(0, Some(0.2), false), None);
    assert!((f.unwrap() - 0.18).abs() < 1e-6);
    // Never shows 100% before the result lands.
    let (f, line) = ui::scan_progress(&snap(500 * gb, None, true), Some(400 * gb));
    assert_eq!(f, Some(0.99));
    assert_eq!(line.as_deref(), Some("Assembling the map…"));
    // A first folder scan: nothing to measure against.
    assert_eq!(
        ui::scan_progress(&snap(5 * gb, None, false), None),
        (None, None)
    );
}
