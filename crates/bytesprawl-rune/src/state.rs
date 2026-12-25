//! The app's state and everything that changes it. Views read it; handlers call these methods.
//!
//! The model lives in the `bytesprawl` library (`report::Report`, `collector::Collector`,
//! `platform`).

use sprawl_core::layout::Segment;
use sprawl_core::{NodeId, Tree, demo, format};
use bytesprawl::collector::Collector;
use bytesprawl::dupes::Dupes;
use bytesprawl::platform::{self, DiskInfo};
use bytesprawl::report::{Previous, Report};
use bytesprawl::saved::{self, SavedMeta};
use bytesprawl::settings::{self, RecentScan};
use bytesprawl::theme::ColorMode;
use rune::{PointerPress, Tx};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use crate::chart::ChartCache;
use crate::prefs::Prefs;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    Sunburst,
    Treemap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tab {
    Contents,
    Largest,
    Types,
    Changes,
    Cleanup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Bad,
    Warn,
}

pub struct Toast {
    pub id: u64,
    pub text: String,
    pub tone: Tone,
    pub until: f64,
}

pub struct ActiveScan {
    pub job: platform::ScanJob,
    pub started: f64,
    pub capacity: Option<u64>,
    /// Free and free-including-purgeable bytes when a whole-disk scan started.
    pub free: Option<(u64, u64)>,
    /// A rescan of this folder of the open report, swapped in when done.
    pub into: Option<NodeId>,
    /// `App::report_serial` when the scan started, so a rescan only lands in its own report.
    pub report: u64,
}

/// Collected items being moved to the Trash on a background thread.
pub struct Trashing {
    /// Which report the items belong to (see `App::report_serial`).
    report: u64,
    items: Vec<NodeId>,
    /// Bytes already taken off the map (items that were gone from disk).
    freed: u64,
    /// Items that changed on disk since the scan; they stay collected.
    changed: Vec<NodeId>,
    rx: Receiver<(Result<(), String>, Vec<bool>)>,
}

/// A saved scan being read on a background thread.
pub struct Opening {
    pub label: String,
    path: String,
    rx: Receiver<Result<(Tree, SavedMeta), String>>,
}

/// Whether there's an earlier scan to compare with, for the Changes tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviousState {
    /// Not looked for yet.
    Unknown,
    Loading,
    /// Looked for: there's none (or it's loaded into the report).
    None,
}

/// A chart segment or list row being dragged towards the collector.
#[derive(Clone, Copy, Debug)]
pub struct Dragging {
    pub id: NodeId,
    /// Pointer in window points.
    pub x: f32,
    pub y: f32,
    pub over_collector: bool,
}

/// A running sunburst zoom between a folder (`outer`) and one of its descendants (`inner`).
#[derive(Clone, Copy, Debug)]
pub struct Zoom {
    pub outer: NodeId,
    pub inner: NodeId,
    pub zoom_in: bool,
    pub start: f64,
}

/// Seconds a sunburst zoom takes.
pub const ZOOM_SECS: f64 = 0.3;

/// What the tray (or the quick-scan window) asks the main window to do.
#[derive(Clone, Debug)]
pub enum Remote {
    ScanDisk(String),
    ScanFolder,
    Home,
}

pub struct App {
    pub disks: Vec<DiskInfo>,
    pub scan: Option<ActiveScan>,
    /// An administrator scan the user stopped waiting for. The root process can't be stopped
    /// from here, so it keeps going; "Scan as administrator" for the same root picks it up.
    /// `bool`: the user was told it finished.
    admin_background: Option<(ActiveScan, String, bool)>,
    pub report: Option<Report>,
    /// Bumped whenever a different report opens, so late results can't touch the wrong tree.
    report_serial: u64,
    pub view: ViewMode,
    pub color: ColorMode,
    pub color_open: bool,
    pub tab: Tab,
    pub collector: Collector,
    pub trashing: Option<Trashing>,
    pub toasts: Vec<Toast>,
    next_toast: u64,
    /// The file type opened in the Types tab: the sidebar lists its files, the chart dims the rest.
    pub only_type: Option<sprawl_core::Category>,
    /// Hovered in the chart, the list or the collector; the others light it up.
    pub hovered: Option<Segment>,
    /// The pointer over the chart, in the chart's own points.
    pub pointer: Option<(f32, f32)>,
    pub chart: RefCell<ChartCache>,
    /// The chart's and collector's rects in window points, for dragging between them.
    pub chart_rect: [f32; 4],
    pub collector_rect: [f32; 4],
    /// The window's width, for layouts that change on narrow windows.
    pub window_w: f32,
    pub dragging: Option<Dragging>,
    /// The item under the press that may turn into a drag, and whether it has moved yet.
    pub press_id: Option<NodeId>,
    pub drag_moved: bool,
    /// Where the press started, in window points (rows know only their travel).
    pub press_at: (f32, f32),
    /// The pointer anywhere in the window, in window points.
    pub mouse: (f32, f32),
    /// Cached lists for the sidebar (Report's caches need `&mut`, views get `&`).
    pub type_files: Vec<NodeId>,
    pub largest: Vec<NodeId>,
    pub types: Vec<(sprawl_core::Category, u64)>,
    /// The Cleanup tab's ideas and the Changes tab's list for the current folder.
    pub ideas: Vec<sprawl_core::suggest::Suggestion>,
    pub changes: Vec<bytesprawl::report::Change>,
    list_key: (Option<sprawl_core::Category>, NodeId, u64, Tab),
    pub last_folder: Option<std::path::PathBuf>,
    /// Seconds on the app clock, from `poll`.
    pub clock: f64,
    /// Fixed "now" for screenshots, so ages don't drift.
    pub frozen_now: Option<i64>,
    disks_rx: Option<Receiver<Vec<DiskInfo>>>,
    disks_checked_at: f64,
    pub refresh_disks: bool,
    /// A folder named on the command line, scanned on the first frame.
    pub scan_on_start: Option<std::path::PathBuf>,
    /// Folders opened in the sidebar's tree.
    pub expanded: HashSet<NodeId>,
    /// The in-app right-click menu, where the platform has no native one.
    pub context: Option<(NodeId, PointerPress)>,
    pub zoom: Option<Zoom>,
    /// Files dragged over the collector from outside.
    pub drop_over_collector: bool,
    /// Requests from the tray and the quick-scan window.
    pub remote: Option<Receiver<Remote>>,
    /// macOS Full Disk Access: `Some(false)` shows the banner. Rechecked every few seconds while
    /// idle unless `fda_autocheck` is off (tests, screenshots).
    pub fda: Option<bool>,
    pub fda_autocheck: bool,
    fda_checked_at: f64,
    /// Windows: some listed drive is NTFS and Bytesprawl isn't elevated.
    pub admin_hint: bool,
    /// Disks offer "Scan as administrator" on the home screen (macOS, when not already root).
    pub admin_scan: bool,
    pub recent: Vec<RecentScan>,
    /// Where scan results are kept; None turns saving off (tests, screenshots).
    pub saved_dir: Option<PathBuf>,
    /// Saved scans on disk, newest first.
    pub saved: Vec<SavedMeta>,
    pub keep_scans: bool,
    pub opening: Option<Opening>,
    /// A CSV export being written: where, and the result.
    pub exporting: Option<(String, Receiver<Result<(), String>>)>,
    /// A disk being ejected: its name and the system's answer.
    pub ejecting: Option<(String, Receiver<Result<(), String>>)>,
    pub previous: PreviousState,
    loading_previous: Option<Receiver<Result<(Tree, SavedMeta), String>>>,
    /// Bytes moved to the Trash this session, for the home screen.
    pub freed_total: u64,
    pub show_help: bool,
    /// The window was closed while there's work to lose: the quit dialog shows.
    pub quit_prompt: bool,
    /// Preferences as last written, so they're saved only when they change.
    stored: Option<Prefs>,
    /// What the chart's spotlight was last set to (a hovered cleanup card), for its memo.
    pub spot_key: Option<(usize, Option<NodeId>)>,
    /// Cleanup cards whose item list is open (by idea), and the duplicate list.
    pub open_lists: HashSet<u8>,
    pub dupes_open: bool,
    /// The path bar's folder menu: the crumb it belongs to.
    pub crumb_menu: Option<NodeId>,
}

/// The Cleanup card id of the duplicate list in `open_lists`.
pub const DUPES_LIST: u8 = u8::MAX;

impl App {
    /// The app as a fresh launch with no saved state: tests and screenshots use this.
    pub fn new() -> Self {
        let disks = platform::list_disks();
        App {
            admin_hint: disks.iter().any(|d| platform::faster_as_admin(&d.mount)),
            admin_scan: platform::HAS_ADMIN_SCAN && !sprawl_core::scan::is_elevated(),
            disks,
            scan: None,
            admin_background: None,
            report: None,
            report_serial: 0,
            view: ViewMode::Sunburst,
            color: ColorMode::Folder,
            color_open: false,
            tab: Tab::Contents,
            collector: Collector::default(),
            trashing: None,
            toasts: Vec::new(),
            next_toast: 0,
            only_type: None,
            hovered: None,
            pointer: None,
            chart: RefCell::default(),
            chart_rect: [0.0; 4],
            collector_rect: [0.0; 4],
            window_w: 1200.0,
            dragging: None,
            press_id: None,
            drag_moved: false,
            press_at: (0.0, 0.0),
            mouse: (0.0, 0.0),
            type_files: Vec::new(),
            largest: Vec::new(),
            types: Vec::new(),
            ideas: Vec::new(),
            changes: Vec::new(),
            list_key: (None, 0, u64::MAX, Tab::Contents),
            last_folder: None,
            clock: 0.0,
            frozen_now: None,
            disks_rx: None,
            disks_checked_at: 0.0,
            refresh_disks: true,
            scan_on_start: None,
            expanded: HashSet::new(),
            context: None,
            zoom: None,
            drop_over_collector: false,
            remote: None,
            fda: None,
            fda_autocheck: false,
            fda_checked_at: 0.0,
            recent: Vec::new(),
            saved_dir: None,
            saved: Vec::new(),
            keep_scans: false,
            opening: None,
            exporting: None,
            ejecting: None,
            previous: PreviousState::Unknown,
            loading_previous: None,
            freed_total: 0,
            show_help: false,
            quit_prompt: false,
            stored: None,
            spot_key: None,
            open_lists: HashSet::new(),
            dupes_open: false,
            crumb_menu: None,
        }
    }

    /// The app as the user left it: preferences, kept scans and the Full Disk Access check.
    pub fn load() -> Self {
        platform::remove_stale_admin_scans();
        let mut app = App::new();
        let p = Prefs::load();
        app.view = p.view;
        app.color = p.color;
        app.tab = p.tab;
        app.last_folder = p.last_folder.clone();
        app.recent = p.recent.clone();
        app.keep_scans = p.keep_scans;
        app.stored = Some(p);
        app.saved_dir = saved::default_dir();
        app.saved = app
            .saved_dir
            .as_deref()
            .map(saved::list)
            .unwrap_or_default();
        app.fda = platform::full_disk_access();
        app.fda_autocheck = true;
        app
    }

    pub fn prefs(&self) -> Prefs {
        Prefs {
            view: self.view,
            color: self.color,
            tab: self.tab,
            last_folder: self.last_folder.clone(),
            recent: self.recent.clone(),
            keep_scans: self.keep_scans,
        }
    }

    /// Writes the preferences when they changed (only for a loaded app, not tests).
    fn store_prefs(&mut self) {
        let Some(stored) = &self.stored else { return };
        let now = self.prefs();
        if *stored != now {
            now.store();
            self.stored = Some(now);
        }
    }

    /// Everything that must survive quitting: the open scan and the preferences.
    pub fn on_quit(&mut self) {
        if let Some(r) = &self.report {
            r.dupes.cancel();
        }
        if let Some(s) = &self.scan
            && !s.job.elevated
        {
            s.job.cancel();
        }
        self.persist_report(false);
        self.store_prefs();
    }

    pub fn now(&self) -> i64 {
        self.frozen_now.unwrap_or_else(platform::now_unix)
    }

    pub fn toast(&mut self, text: impl Into<String>, tone: Tone) {
        self.toast_with(text, tone, false);
    }

    fn toast_with(&mut self, text: impl Into<String>, tone: Tone, show_trash: bool) {
        self.next_toast += 1;
        self.toasts.push(Toast {
            id: self.next_toast,
            text: text.into(),
            tone,
            until: self.clock + if show_trash { 8.0 } else { 5.0 },
        });
    }

    // ------------------------------------------------------------ reports

    /// Whether the sample disk is offered: a developer aid, so only in debug builds or with
    /// BYTESPRAWL_SAMPLE set.
    pub fn sample_enabled() -> bool {
        cfg!(debug_assertions) || std::env::var_os("BYTESPRAWL_SAMPLE").is_some()
    }

    /// Which report is open: bumped each time one opens, so caches keyed by node ids (which
    /// mean nothing in another tree) can tell reports apart.
    pub fn report_serial(&self) -> u64 {
        self.report_serial
    }

    #[cfg(test)]
    pub fn open_tree(&mut self, tree: Tree) {
        self.set_report(tree, None);
    }

    pub fn open_sample(&mut self) {
        self.set_report(demo::sample_disk(), Some(demo::SAMPLE_CAPACITY));
    }

    fn set_report(&mut self, tree: Tree, capacity: Option<u64>) {
        // A fresh scan of the same root supersedes the open report: saving it now could land
        // after (and overwrite) the new scan's save.
        if self
            .report
            .as_ref()
            .is_some_and(|r| r.tree.root_path == tree.root_path)
        {
            self.report = None;
        }
        self.persist_report(true);
        self.report_serial += 1;
        self.report = Some(Report::new(tree, capacity));
        self.previous = PreviousState::Unknown;
        self.loading_previous = None;
        self.spot_key = None;
        self.open_lists.clear();
        self.dupes_open = false;
        self.crumb_menu = None;
        self.collector = Collector::default();
        self.hovered = None;
        self.only_type = None;
        self.expanded.clear();
        self.context = None;
        self.zoom = None;
        self.list_key.2 = u64::MAX;
        self.sync();
    }

    /// Back to the disk list; the report is saved first if it changed.
    pub fn close_report(&mut self) {
        self.persist_report(true);
        self.report = None;
        self.crumb_menu = None;
        self.hovered = None;
        self.dragging = None;
        self.collector = Collector::default();
    }

    /// Navigates the chart and list to folder `id`.
    pub fn open(&mut self, id: NodeId) {
        self.nav(|r| r.open(id));
    }

    pub fn nav(&mut self, f: impl FnOnce(&mut Report)) {
        let Some(r) = &mut self.report else { return };
        let before = r.center;
        f(r);
        let after = r.center;
        self.hovered = None;
        self.context = None;
        // Moving between a folder and one inside it zooms the sunburst.
        self.zoom = if before == after || !r.tree.is_attached(before) {
            self.zoom
        } else if r.tree.is_ancestor(before, after) {
            Some(Zoom {
                outer: before,
                inner: after,
                zoom_in: true,
                start: self.clock,
            })
        } else if r.tree.is_ancestor(after, before) {
            Some(Zoom {
                outer: after,
                inner: before,
                zoom_in: false,
                start: self.clock,
            })
        } else {
            None
        };
        self.sync();
    }

    /// How far the running zoom is, 0 to 1, or None when there is none.
    pub fn zoom_progress(&self) -> Option<(Zoom, f32)> {
        let z = self.zoom?;
        let t = ((self.clock - z.start) / ZOOM_SECS) as f32;
        (t < 1.0).then_some((z, t.max(0.0)))
    }

    /// Opens or closes folder `id` in the sidebar's tree.
    pub fn toggle_expanded(&mut self, id: NodeId) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
    }

    /// The node at an absolute path, when it's inside the report.
    pub fn node_at(&self, path: &Path) -> Option<NodeId> {
        let r = self.report.as_ref()?;
        if !r.tree.on_disk {
            return None;
        }
        let rel = path.strip_prefix(&r.tree.root_path).ok()?;
        let rel: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        r.find(&rel.join("/"))
    }

    // ------------------------------------------------------------ item actions

    pub fn path_of(&self, id: NodeId) -> Option<String> {
        let r = self.report.as_ref()?;
        Some(r.tree.full_path(id))
    }

    pub fn on_disk(&self) -> bool {
        self.report.as_ref().is_some_and(|r| r.tree.on_disk)
    }

    /// Runs a context-menu action on `id`.
    pub fn act(&mut self, id: NodeId, action: &str, tx: &mut Tx) {
        self.context = None;
        let Some(path) = self.path_of(id) else { return };
        let is_dir = self
            .report
            .as_ref()
            .is_some_and(|r| r.tree.node(id).is_dir());
        match action {
            "open" if is_dir => self.open(id),
            "open" => platform::open_item(&path),
            "collect" => self.collect(id),
            "reveal" => platform::reveal(&path),
            "copy" => tx.copy(path),
            "quicklook" => platform::quick_look(&path),
            "info" => platform::get_info(&path),
            "scan" => self.scan_folder(path.into()),
            "rescan" => self.rescan(id),
            "export" => self.export_csv(id),
            _ => {}
        }
    }

    /// Refreshes the sidebar's lists when the folder, tab, file type or tree changed.
    /// Returns whether anything changed.
    pub fn sync(&mut self) -> bool {
        let now = self.now();
        let Some(r) = &mut self.report else {
            return false;
        };
        // A file type is open only inside the Types tab.
        if self.tab != Tab::Types {
            self.only_type = None;
        }
        r.only_type = self.only_type;
        let key = (self.only_type, r.center, r.generation, self.tab);
        if key == self.list_key {
            return false;
        }
        match self.tab {
            Tab::Largest => self.largest = r.largest_files().to_vec(),
            Tab::Types => {
                self.types = r.tree.category_totals(r.center);
                self.type_files = r.type_files().to_vec();
            }
            Tab::Changes => self.changes = r.changes().to_vec(),
            Tab::Cleanup => self.ideas = r.cleanup_ideas(now).to_vec(),
            Tab::Contents => {}
        }
        self.list_key = key;
        true
    }

    // ------------------------------------------------------------ saved scans

    /// Saves the open report if it changed since it was last saved. `background` writes the
    /// file on another thread.
    pub fn persist_report(&mut self, background: bool) {
        let (Some(dir), Some(r)) = (self.saved_dir.clone(), &mut self.report) else {
            return;
        };
        if !self.keep_scans || !r.tree.on_disk || r.saved_generation == Some(r.generation) {
            return;
        }
        r.saved_generation = Some(r.generation);
        let scanned_at = if r.scanned_at > 0 {
            r.scanned_at
        } else {
            platform::now_unix()
        };
        let bytes = saved::encode(&r.tree, scanned_at, r.capacity, r.free);
        let meta = SavedMeta {
            path: r.tree.root_path.clone(),
            scanned_at,
            size: r.tree.node(r.tree.root()).size,
            capacity: r.capacity,
            free: r.free,
            file: saved::file_for(&dir, &r.tree.root_path),
        };
        self.saved
            .retain(|m| !saved::same_path(&m.path, &meta.path));
        self.saved.insert(0, meta.clone());
        self.saved.truncate(saved::KEEP);
        saved::queue_save(dir, meta.path, bytes);
        if !background {
            saved::flush();
        }
    }

    pub fn saved_for(&self, path: &str) -> Option<&SavedMeta> {
        self.saved.iter().find(|m| saved::same_path(&m.path, path))
    }

    /// Reads a saved scan on a background thread; `poll_opening` shows it.
    pub fn open_saved(&mut self, meta: SavedMeta) {
        if self.scan.is_some() || self.opening.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let label = Path::new(&meta.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| meta.path.clone());
        let file = meta.file.clone();
        std::thread::spawn(move || {
            let _ = tx.send(saved::load(&file));
        });
        self.opening = Some(Opening {
            label,
            path: meta.path,
            rx,
        });
    }

    fn poll_opening(&mut self, tx: &mut Tx) -> bool {
        let Some(Opening { path, rx, .. }) = &self.opening else {
            return false;
        };
        let path = path.clone();
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => {
                tx.wake_after(Duration::from_millis(50));
                return false;
            }
            Err(TryRecvError::Disconnected) => Err("the reader stopped".into()),
        };
        self.opening = None;
        match result {
            Ok((tree, meta)) => {
                self.set_report(tree, meta.capacity);
                if let Some(r) = &mut self.report {
                    r.free = meta.free;
                    r.scanned_at = meta.scanned_at;
                    r.restored = true;
                    r.saved_generation = Some(r.generation);
                }
            }
            Err(e) => {
                self.toast(format!("Couldn't open the saved scan: {e}"), Tone::Bad);
                // Unreadable: drop it so the next scan saves a fresh one.
                if let Some(dir) = &self.saved_dir {
                    saved::queue_forget(dir.clone(), path.clone());
                }
                self.saved.retain(|m| !saved::same_path(&m.path, &path));
            }
        }
        true
    }

    /// Deletes the saved scan of `path`.
    pub fn forget_saved(&mut self, path: &str) {
        if let Some(dir) = &self.saved_dir {
            saved::queue_forget(dir.clone(), path.to_string());
        }
        self.saved.retain(|m| !saved::same_path(&m.path, path));
    }

    /// Ticks or unticks "Keep scan results"; unticking deletes them.
    pub fn set_keep_scans(&mut self, on: bool) {
        let was = self.keep_scans;
        self.keep_scans = on;
        if was
            && !on
            && let Some(dir) = &self.saved_dir
        {
            // After any save still in flight, so none comes back.
            self.saved.clear();
            saved::flush();
            saved::forget_all(dir);
        }
    }

    /// Starts reading the previous scan if it belongs to the open report (Changes).
    pub fn want_previous(&mut self) {
        if self.previous != PreviousState::Unknown || self.loading_previous.is_some() {
            return;
        }
        self.previous = PreviousState::None;
        let (Some(dir), Some(r)) = (&self.saved_dir, &self.report) else {
            return;
        };
        // A just-finished scan may still be moving the old one aside.
        saved::flush();
        let file = saved::previous_file(dir);
        let Some(meta) = saved::read_meta(&file) else {
            return;
        };
        if !saved::same_path(&meta.path, &r.tree.root_path) || meta.scanned_at >= r.scanned_at {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(saved::load(&file));
        });
        self.previous = PreviousState::Loading;
        self.loading_previous = Some(rx);
    }

    fn poll_previous(&mut self, tx: &mut Tx) -> bool {
        let Some(rx) = &self.loading_previous else {
            return false;
        };
        let result = match rx.try_recv() {
            Err(TryRecvError::Empty) => {
                tx.wake_after(Duration::from_millis(50));
                return false;
            }
            r => r,
        };
        self.loading_previous = None;
        self.previous = PreviousState::None;
        self.list_key.2 = u64::MAX;
        match result {
            Ok(Ok((tree, meta))) => {
                if let Some(r) = &mut self.report
                    && saved::same_path(&r.tree.root_path, &meta.path)
                {
                    r.set_previous(Some(Previous {
                        tree,
                        scanned_at: meta.scanned_at,
                    }));
                }
            }
            Ok(Err(e)) => log::warn!("couldn't read the previous scan: {e}"),
            Err(_) => {}
        }
        true
    }

    // ------------------------------------------------------------ scanning

    pub fn start_scan(&mut self, job: platform::ScanJob, capacity: Option<u64>) {
        self.scan = Some(ActiveScan {
            job,
            started: self.clock,
            capacity,
            free: None,
            into: None,
            report: self.report_serial,
        });
    }

    fn start_disk_scan(&mut self, d: &DiskInfo) {
        self.start_scan(platform::scan_disk(d), Some(d.total));
        if let Some(a) = &mut self.scan {
            // Measured at scan start, like the "used" figure the scan compares against.
            a.free = d.free.map(|f| (f, d.available.max(f)));
        }
    }

    pub fn scan_disk(&mut self, i: usize) {
        if let Some(d) = self.disks.get(i).cloned() {
            self.start_disk_scan(&d);
        }
    }

    pub fn scan_folder_dialog(&mut self) {
        if let Some(path) = platform::pick_folder(self.last_folder.as_deref()) {
            self.scan_folder(path);
        }
    }

    pub fn scan_folder(&mut self, path: PathBuf) {
        self.last_folder = path
            .parent()
            .map(|p| p.to_path_buf())
            .or_else(|| Some(path.clone()));
        self.close_report();
        self.start_scan(platform::scan_folder(path), None);
    }

    /// Scans recent folder `i` again; last time's size drives the progress bar.
    pub fn scan_recent(&mut self, i: usize) {
        let Some(r) = self.recent.get(i) else { return };
        let mut job = platform::scan_folder(r.path.clone());
        job.expected = Some(r.size);
        self.start_scan(job, None);
    }

    /// Drops recent folder `i` and its saved scan.
    pub fn forget_recent(&mut self, i: usize) {
        if i < self.recent.len() {
            let r = self.recent.remove(i);
            self.forget_saved(&r.path.to_string_lossy());
        }
    }

    pub fn toggle_pin(&mut self, i: usize) {
        settings::toggle_pin(&mut self.recent, i);
    }

    pub fn cancel_scan(&mut self) {
        let Some(a) = &self.scan else { return };
        if a.job.elevated {
            // Can't stop another process; it keeps going in the background.
            let a = self.scan.take().expect("checked");
            let root = self
                .report
                .as_ref()
                .map(|r| r.tree.root_path.clone())
                .unwrap_or_default();
            if a.into.is_none() {
                self.admin_background = Some((a, root, false));
            }
        } else {
            a.job.cancel();
        }
    }

    /// Scans folder `id` again and swaps the result into the open report. The scan root is
    /// rescanned the way it was scanned first (disk or folder).
    pub fn rescan(&mut self, id: NodeId) {
        let Some(r) = &self.report else { return };
        if !r.tree.on_disk || !r.tree.node(id).is_dir() || self.scan.is_some() {
            return;
        }
        let path = PathBuf::from(r.tree.full_path(id));
        if id == r.tree.root() {
            let disk = self
                .disks
                .iter()
                .find(|d| r.capacity.is_some() && d.mount == r.tree.root_path)
                .cloned();
            match disk {
                Some(d) => self.start_disk_scan(&d),
                None => self.start_scan(platform::scan_folder(path), None),
            }
            return;
        }
        let mut job = platform::scan_folder(path);
        job.expected = Some(r.tree.node(id).size);
        self.start_scan(job, None);
        if let Some(a) = &mut self.scan {
            a.into = Some(id);
        }
    }

    /// Whether the open report's root would show more with administrator rights: there's space
    /// this account can't see. Offered at the top of a scan from disk.
    pub fn offers_admin(&self) -> bool {
        let Some(r) = &self.report else { return false };
        r.tree.on_disk
            && r.center == r.tree.root()
            && r.tree.children(r.center).iter().any(|&c| {
                let n = r.tree.node(c);
                n.kind == sprawl_core::NodeKind::Hidden && n.name == sprawl_core::scan::HIDDEN_SPACE
            })
    }

    /// Scans the open report's disk or folder again as root (macOS asks for the password); the
    /// result replaces the report like any fresh scan.
    pub fn scan_as_admin(&mut self) {
        let Some(r) = &self.report else { return };
        if !r.tree.on_disk {
            return;
        }
        let root = r.tree.root_path.clone();
        let disk = r
            .capacity
            .and_then(|_| self.disks.iter().find(|d| d.mount == root))
            .cloned();
        let name = r.tree.node(r.tree.root()).name.to_string();
        self.admin_scan(root, disk, name);
    }

    /// Scans a disk from the home screen as root straight away, without a normal scan first.
    pub fn scan_disk_as_admin(&mut self, i: usize) {
        if let Some(d) = self.disks.get(i).cloned() {
            self.admin_scan(d.mount.clone(), Some(d.clone()), d.name);
        }
    }

    fn admin_scan(&mut self, root: String, disk: Option<DiskInfo>, name: String) {
        if self.scan.is_some() {
            return;
        }
        // One already running (or finished) for this root: back to it.
        if let Some((mut active, of, _)) = self.admin_background.take() {
            if of == root {
                active.report = self.report_serial;
                self.scan = Some(active);
                return;
            }
            self.admin_background = Some((active, of, false));
        }
        let req = bytesprawl::headless::ScanRequest {
            root: root.clone(),
            used: disk.as_ref().map(DiskInfo::used),
            purgeable: disk
                .as_ref()
                .and_then(|d| d.free.map(|f| d.available.saturating_sub(f))),
            capacity: disk.as_ref().map(|d| d.total),
            free: disk
                .as_ref()
                .and_then(|d| d.free.map(|f| (f, d.available.max(f)))),
            label: disk.as_ref().map(|d| d.name.clone()),
            ..Default::default()
        };
        let label = disk.as_ref().map(|d| d.name.clone()).unwrap_or(name);
        let capacity = disk.as_ref().map(|d| d.total);
        let free = req.free;
        self.start_scan(platform::scan_as_admin(req, label), capacity);
        if let Some(a) = &mut self.scan {
            a.free = free;
        }
    }

    /// Tells the user once when an administrator scan they stopped waiting for is done.
    fn poll_admin_background(&mut self, tx: &mut Tx) -> bool {
        let Some((active, _, told)) = &mut self.admin_background else {
            return false;
        };
        if !active.job.is_done() {
            tx.wake_after(Duration::from_secs(1));
            return false;
        }
        if *told {
            return false;
        }
        *told = true;
        let text = format!(
            "The administrator scan of {} finished. Click Scan as administrator to open it.",
            active.job.label
        );
        self.toast(text, Tone::Good);
        true
    }

    /// Windows: starts Bytesprawl again elevated and quits this copy.
    pub fn restart_as_admin(&mut self, tx: &mut Tx) {
        match platform::restart_as_admin() {
            Ok(()) => {
                self.on_quit();
                tx.quit();
            }
            Err(e) => self.toast(format!("Couldn't restart as administrator: {e}"), Tone::Bad),
        }
    }

    fn poll_scan(&mut self) -> bool {
        let Some(active) = &self.scan else {
            return false;
        };
        match active.job.poll() {
            None => false,
            Some(Ok(tree))
                if active.into.is_some()
                    && self.report.is_some()
                    && active.report == self.report_serial =>
            {
                let id = active.into.expect("checked");
                self.scan = None;
                let report = self.report.as_mut().expect("checked");
                // Collected items inside the folder get new ids; find them again by path.
                let collected: Vec<String> = self
                    .collector
                    .items
                    .iter()
                    .map(|&c| report.tree.rel_path(c))
                    .collect();
                let delta = report.replace(id, tree);
                self.collector.items = collected.iter().filter_map(|p| report.find(p)).collect();
                // Node ids inside the folder changed; look again (unless clones are being made).
                if !matches!(report.dupes, Dupes::Off) && !report.dupes.replacing() {
                    report.dupes = Dupes::start(&report.tree);
                    report.dupes_off.clear();
                }
                report.picks.clear();
                let name = report.tree.node(id).name.to_string();
                let change = match delta {
                    0 => "no change".to_string(),
                    d if d > 0 => format!("{} more", format::bytes(d as u64)),
                    d => format!("{} less", format::bytes(d.unsigned_abs())),
                };
                self.expanded.clear();
                self.list_key.2 = u64::MAX;
                self.sync();
                self.toast(format!("Rescanned {name}: {change}"), Tone::Good);
                true
            }
            // A rescan of a folder in a report that has since closed: nothing to update.
            Some(Ok(_)) if active.into.is_some() => {
                self.scan = None;
                true
            }
            Some(Ok(tree)) => {
                let (capacity, free) = (active.capacity, active.free);
                self.scan = None;
                let fresh_scan = tree.on_disk;
                // The saved scan this one replaces becomes the "previous" one for Changes.
                if fresh_scan
                    && self.keep_scans
                    && let (Some(dir), Some(old)) =
                        (&self.saved_dir, self.saved_for(&tree.root_path))
                {
                    saved::queue_keep_as_previous(dir.clone(), old.clone());
                }
                if capacity.is_none() && tree.on_disk {
                    let root = tree.node(tree.root());
                    let scan = RecentScan {
                        path: tree.root_path.clone().into(),
                        size: root.size,
                        files: root.files,
                        scanned_at: self.now(),
                        pinned: false,
                    };
                    settings::remember(&mut self.recent, scan);
                }
                self.set_report(tree, capacity);
                let now = self.now();
                if let Some(r) = &mut self.report {
                    r.free = free;
                    r.scanned_at = now;
                    if fresh_scan {
                        // Files with identical contents, looked for in the background.
                        r.dupes = Dupes::start(&r.tree);
                    }
                }
                if fresh_scan {
                    self.persist_report(true);
                }
                true
            }
            Some(Err(e)) => {
                self.scan = None;
                if e != "scan cancelled" {
                    self.toast(format!("Scan failed: {e}"), Tone::Bad);
                }
                true
            }
        }
    }

    // ------------------------------------------------------------ disks

    /// Ejects a removable disk in the background; `poll_eject` reports.
    pub fn eject(&mut self, i: usize) {
        if self.ejecting.is_some() {
            return;
        }
        let Some(d) = self.disks.get(i) else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let mount = d.mount.clone();
        std::thread::spawn(move || {
            let _ = tx.send(platform::eject(&mount));
        });
        self.ejecting = Some((d.name.clone(), rx));
    }

    fn poll_eject(&mut self, tx: &mut Tx) -> bool {
        let Some((name, rx)) = &self.ejecting else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => {
                tx.wake_after(Duration::from_millis(100));
                return false;
            }
            Err(TryRecvError::Disconnected) => Err("no answer from the system".into()),
        };
        let name = name.clone();
        self.ejecting = None;
        match result {
            Ok(()) => {
                self.toast(
                    format!("{name} was ejected. You can unplug it now."),
                    Tone::Good,
                );
                self.set_disks(platform::list_disks());
            }
            Err(e) => self.toast(format!("Couldn't eject {name}: {e}"), Tone::Bad),
        }
        true
    }

    fn set_disks(&mut self, disks: Vec<DiskInfo>) {
        self.admin_hint = disks.iter().any(|d| platform::faster_as_admin(&d.mount));
        self.disks = disks;
    }

    // ------------------------------------------------------------ export

    /// Asks where to save, then writes folder `under` as CSV in the background (a whole disk
    /// is millions of rows).
    pub fn export_csv(&mut self, under: NodeId) {
        let Some(r) = &self.report else { return };
        if self.exporting.is_some() || !r.tree.node(under).is_dir() {
            return;
        }
        let name = format!(
            "{}.csv",
            r.tree.node(under).name.replace(['/', '\\', ':'], "_")
        );
        let Some(path) = platform::pick_csv_path(&name) else {
            return;
        };
        let tree = r.tree.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let shown = path.display().to_string();
        std::thread::spawn(move || {
            let _ = tx.send(platform::write_csv(&tree, under, &path));
        });
        self.exporting = Some((shown, rx));
    }

    fn poll_export(&mut self, tx: &mut Tx) -> bool {
        let Some((path, rx)) = &self.exporting else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => {
                tx.wake_after(Duration::from_millis(200));
                return false;
            }
            Err(TryRecvError::Disconnected) => Err("the export stopped unexpectedly".into()),
        };
        let path = path.clone();
        self.exporting = None;
        match result {
            Ok(()) => self.toast(format!("Saved {path}"), Tone::Good),
            Err(e) => self.toast(format!("Couldn't save the CSV: {e}"), Tone::Bad),
        }
        true
    }

    // ------------------------------------------------------------ collector

    pub fn collect(&mut self, id: NodeId) {
        let Some(r) = &self.report else { return };
        match self.collector.add(r, id) {
            Ok(()) => {}
            Err(e) => self.toast(e.message(), Tone::Bad),
        }
    }

    /// Adds a group of items (a cleanup idea); refusals are summed up once.
    pub fn collect_many(&mut self, ids: &[NodeId]) {
        let Some(report) = &self.report else { return };
        let refused: Vec<String> = self
            .collector
            .add_many(report, ids)
            .into_iter()
            .map(|e| e.message())
            .collect();
        match refused.len() {
            0 => {}
            1 => self.toast(refused[0].clone(), Tone::Bad),
            n => self.toast(
                format!("{n} items couldn't be collected, e.g.: {}", refused[0]),
                Tone::Bad,
            ),
        }
    }

    pub fn uncollect(&mut self, id: NodeId) {
        self.collector.items.retain(|&c| c != id);
        self.collector.review = None;
        if self.hovered == Some(Segment::Node(id)) {
            self.hovered = None;
        }
    }

    /// Whether `id` is collected, itself or inside a collected folder.
    pub fn is_collected(&self, mut id: NodeId) -> bool {
        let (Some(r), false) = (&self.report, self.collector.items.is_empty()) else {
            return false;
        };
        loop {
            if self.collector.items.contains(&id) {
                return true;
            }
            match r.tree.node(id).parent {
                Some(p) => id = p,
                None => return false,
            }
        }
    }

    /// Opens the review: every collected item, each ticked.
    pub fn open_review(&mut self) {
        if !self.collector.items.is_empty() && self.trashing.is_none() {
            self.collector.review = Some(vec![true; self.collector.items.len()]);
        }
    }

    /// Moves the items ticked in the review (all when there's no review) to the Trash, or off
    /// the map for the sample disk. Unticked ones stay collected.
    pub fn empty_collector(&mut self) {
        if self.trashing.is_some() {
            return;
        }
        let Some(report) = &mut self.report else {
            return;
        };
        let include = self.collector.review.take().unwrap_or_default();
        self.collector.confirmed = false;
        let all = std::mem::take(&mut self.collector.items);
        let (ids, keep): (Vec<_>, Vec<_>) = all
            .iter()
            .enumerate()
            .partition(|(i, _)| include.get(*i).copied().unwrap_or(true));
        let ids: Vec<NodeId> = ids.into_iter().map(|(_, &id)| id).collect();
        self.collector.items = keep.into_iter().map(|(_, &id)| id).collect();
        self.collector.prune(report);
        let ids: Vec<NodeId> = ids
            .into_iter()
            .filter(|&id| report.tree.is_attached(id))
            .collect();
        if ids.is_empty() {
            return;
        }
        if !report.tree.on_disk {
            let freed = report.remove(&ids);
            self.freed_total += freed;
            self.list_key.2 = u64::MAX;
            self.sync();
            self.toast(
                format!(
                    "Removed {} from the map. Nothing on disk was touched.",
                    format::bytes(freed)
                ),
                Tone::Good,
            );
            return;
        }
        let items: Vec<(NodeId, String)> = ids
            .iter()
            .map(|&id| (id, report.tree.full_path(id)))
            .collect();
        // Items deleted elsewhere since the scan only leave the map; one missing path would
        // make Windows refuse the whole batch.
        let (items, gone): (Vec<_>, Vec<_>) =
            items.into_iter().partition(|(_, p)| Path::new(p).exists());
        // A file replaced since the scan (a saved scan can be days old) isn't what the user
        // picked: those stay collected until a rescan.
        let (changed, items): (Vec<_>, Vec<_>) = items
            .into_iter()
            .partition(|(id, p)| changed_on_disk(&report.tree, *id, p));
        let changed: Vec<NodeId> = changed.into_iter().map(|(id, _)| id).collect();
        let gone: Vec<NodeId> = gone.into_iter().map(|(id, _)| id).collect();
        let freed = report.remove(&gone);
        let paths: Vec<String> = items.iter().map(|(_, p)| p.clone()).collect();
        let (tx, rx) = std::sync::mpsc::channel();
        if paths.is_empty() {
            let _ = tx.send((Ok(()), Vec::new()));
        } else {
            // The OS can take a while (or wait on a prompt); keep the window responsive.
            std::thread::spawn(move || {
                let result = platform::move_to_trash(&paths);
                // After a failure some items may have moved anyway: those leave the map too.
                let still = paths
                    .iter()
                    .map(|p| result.is_err() && Path::new(p).exists())
                    .collect();
                let _ = tx.send((result, still));
            });
            let n = items.len();
            self.collector.busy = Some(format!(
                "Moving {n} item{} to the {}…",
                if n == 1 { "" } else { "s" },
                platform::TRASH
            ));
        }
        self.trashing = Some(Trashing {
            report: self.report_serial,
            items: items.into_iter().map(|(id, _)| id).collect(),
            freed,
            changed,
            rx,
        });
    }

    fn poll_trashing(&mut self) -> bool {
        let Some(t) = &self.trashing else {
            return false;
        };
        let (result, still) = match t.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => (
                Err("the move stopped unexpectedly".into()),
                vec![true; t.items.len()],
            ),
        };
        let t = self.trashing.take().expect("checked");
        self.collector.busy = None;
        let ours = t.report == self.report_serial;
        let mut moved = Vec::new();
        let mut left = Vec::new();
        for (i, id) in t.items.into_iter().enumerate() {
            if still.get(i).copied().unwrap_or(false) {
                left.push(id)
            } else {
                moved.push(id)
            }
        }
        let mut freed = t.freed;
        if ours && let Some(r) = &mut self.report {
            freed += r.remove(&moved);
        }
        self.freed_total += freed;
        self.list_key.2 = u64::MAX;
        self.sync();
        let trash = platform::TRASH;
        match result {
            Ok(()) if moved.is_empty() => {
                self.toast("Those items were already gone from the disk.", Tone::Good)
            }
            Ok(()) => self.toast_with(
                format!("Moved {} to the {trash}.", format::bytes(freed)),
                Tone::Good,
                true,
            ),
            Err(e) => {
                let n = left.len();
                let what = if n == 1 {
                    "1 item".to_string()
                } else {
                    format!("{n} items")
                };
                let text = if moved.is_empty() {
                    format!("Couldn't move {what} to the {trash}: {e}.")
                } else {
                    format!(
                        "Moved {} to the {trash}, but {what} couldn't be moved: {e}.",
                        format::bytes(freed)
                    )
                };
                if ours {
                    self.collector.items.extend(left);
                }
                self.toast(text, Tone::Bad);
            }
        }
        if ours && !t.changed.is_empty() {
            let n = t.changed.len();
            let what = if n == 1 {
                "1 item has".to_string()
            } else {
                format!("{n} items have")
            };
            self.collector.items.extend(t.changed);
            self.toast(
                format!("{what} changed on disk since the scan, so they stayed in the collector. Rescan, then try again."),
                Tone::Warn,
            );
        }
        true
    }

    // ------------------------------------------------------------ quitting

    /// What quitting now would throw away, one line each, if anything.
    pub fn quit_warning(&self) -> Option<String> {
        let mut lost = Vec::new();
        if self.trashing.is_some() {
            lost.push(format!(
                "Items are still being moved to the {}; quitting now could leave some behind.",
                platform::TRASH
            ));
        }
        if let Some((path, _)) = &self.exporting {
            lost.push(format!(
                "{path} is still being written and would be left incomplete."
            ));
        }
        if let Some(s) = &self.scan {
            lost.push(format!(
                "The scan of {} is still running and will stop.",
                s.job.label
            ));
        }
        if self.report.as_ref().is_some_and(|r| r.dupes.replacing()) {
            lost.push("Duplicate files are still being turned into clones; the rest will stay as they are.".into());
        }
        let n = self.collector.items.len();
        if n > 0 {
            let size: u64 = self.report.as_ref().map_or(0, |r| self.collector.total(r));
            let things = if n == 1 { "item" } else { "items" };
            let not_yet = if self.on_disk() {
                format!("moved to the {} yet", platform::TRASH)
            } else {
                "removed from the map yet".into()
            };
            lost.push(format!(
                "The collector holds {n} {things} ({}) that you haven't {not_yet}.",
                format::bytes(size)
            ));
        }
        (!lost.is_empty()).then(|| lost.join("\n"))
    }

    // ------------------------------------------------------------ dragging

    pub fn drag_to(&mut self, id: NodeId, x: f32, y: f32, end: bool) {
        let [cx, cy, cw, ch] = self.collector_rect;
        let over = x >= cx && x < cx + cw && y >= cy && y < cy + ch;
        if end {
            self.dragging = None;
            if over {
                self.collect(id);
            }
        } else {
            self.dragging = Some(Dragging {
                id,
                x,
                y,
                over_collector: over,
            });
        }
    }

    // ------------------------------------------------------------ the frame loop

    /// Runs before every frame: background results land here.
    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.clock = clock;
        let mut changed = false;
        if let Some(folder) = self.scan_on_start.take() {
            self.scan_folder(folder);
            changed = true;
        }
        if self.scan.is_some() {
            self.poll_scan();
            // Live counters while the scan runs (and the view after it lands).
            tx.wake_after(Duration::from_millis(100));
            changed = true;
        }
        if self.trashing.is_some() {
            changed |= self.poll_trashing();
            tx.wake_after(Duration::from_millis(100));
        }
        changed |= self.poll_opening(tx);
        changed |= self.poll_previous(tx);
        changed |= self.poll_export(tx);
        changed |= self.poll_eject(tx);
        changed |= self.poll_admin_background(tx);
        changed |= self.poll_fda(tx);
        if self.tab == Tab::Changes || self.color == ColorMode::Changes {
            self.want_previous();
        }
        changed |= self.poll_disks(tx);
        changed |= self.poll_remote();
        changed |= self.poll_dupes(tx);
        if self.zoom.is_some() {
            if self.zoom_progress().is_some() {
                tx.wake_after(Duration::from_millis(16));
            } else {
                self.zoom = None;
            }
            changed = true;
        }
        changed |= self.sync();
        let before = self.toasts.len();
        self.toasts.retain(|t| t.until > clock);
        changed |= self.toasts.len() != before;
        if let Some(next) = self.toasts.iter().map(|t| t.until).reduce(f64::min) {
            tx.wake_after(Duration::from_secs_f64((next - clock).max(0.05)));
        }
        self.store_prefs();
        changed
    }

    /// Rechecks Full Disk Access every few seconds while idle (cheap: one failed open), so
    /// turning it on in System Settings takes effect without a restart.
    fn poll_fda(&mut self, tx: &mut Tx) -> bool {
        if !self.fda_autocheck || self.scan.is_some() || self.fda != Some(false) {
            return false;
        }
        if self.clock - self.fda_checked_at > 3.0 {
            self.fda_checked_at = self.clock;
            self.fda = platform::full_disk_access();
        }
        tx.wake_after(Duration::from_secs(3));
        self.fda != Some(false)
    }

    fn poll_dupes(&mut self, tx: &mut Tx) -> bool {
        use bytesprawl::dupes::{self, Event};
        let Some(r) = &mut self.report else {
            return false;
        };
        let busy = r.dupes.busy();
        let event = r.poll_dupes();
        if busy {
            // Progress, and the result as soon as it lands.
            tx.wake_after(Duration::from_millis(200));
        }
        match &event {
            Some(Event::Found { copies, gain }) if *copies > 0 => self.toast(
                format!(
                    "Found {} in {} of other files. The sidebar can give it back.",
                    format::bytes(*gain),
                    dupes::copies(*copies)
                ),
                Tone::Good,
            ),
            Some(Event::Replaced {
                freed,
                replaced,
                failed,
            }) => {
                let mut text = format!(
                    "Gave back {} by turning {} into clones.",
                    format::bytes(*freed),
                    dupes::copies(*replaced)
                );
                if *failed > 0 {
                    text += &format!(" {} couldn't be changed.", dupes::copies(*failed));
                }
                self.toast(text, if *failed > 0 { Tone::Bad } else { Tone::Good });
            }
            _ => {}
        }
        busy || event.is_some()
    }

    fn poll_remote(&mut self) -> bool {
        let Some(rx) = &self.remote else { return false };
        let mut asks = Vec::new();
        while let Ok(ask) = rx.try_recv() {
            asks.push(ask);
        }
        let changed = !asks.is_empty();
        for ask in asks {
            match ask {
                Remote::ScanDisk(mount) => {
                    if self.scan.is_some() {
                        continue;
                    }
                    if let Some(d) = self.disks.iter().find(|d| d.mount == mount).cloned() {
                        self.close_report();
                        self.start_disk_scan(&d);
                    }
                }
                Remote::ScanFolder => self.scan_folder_dialog(),
                Remote::Home => {}
            }
        }
        changed
    }

    /// Rereads the disk list every few seconds on the home screen, so plugged-in drives show.
    fn poll_disks(&mut self, tx: &mut Tx) -> bool {
        if let Some(rx) = &self.disks_rx {
            return match rx.try_recv() {
                Ok(disks) => {
                    self.disks_rx = None;
                    let key = |d: &DiskInfo| (d.mount.clone(), d.total, d.available);
                    let changed = disks.iter().map(key).ne(self.disks.iter().map(key));
                    if changed {
                        self.set_disks(disks);
                    }
                    changed
                }
                Err(TryRecvError::Empty) => {
                    tx.wake_after(Duration::from_millis(200));
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    self.disks_rx = None;
                    false
                }
            };
        }
        let home = self.report.is_none() && self.scan.is_none() && self.opening.is_none();
        if !self.refresh_disks || !home {
            return false;
        }
        if self.clock - self.disks_checked_at >= 4.0 {
            self.disks_checked_at = self.clock;
            let (tx2, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx2.send(platform::list_disks());
            });
            self.disks_rx = Some(rx);
        }
        tx.wake_after(Duration::from_secs(4));
        false
    }
}

/// True when the item at `path` is no longer what the scan saw: a file with a different
/// modification time, or a file where a folder was (or the reverse).
pub(crate) fn changed_on_disk(tree: &Tree, id: NodeId, path: &str) -> bool {
    // A name the tree can't spell exactly may stand for another file beside it.
    if !sprawl_core::scan::path_is_exact(Path::new(path)) {
        return true;
    }
    let n = tree.node(id);
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if n.is_dir() {
        return !m.is_dir();
    }
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    // The scanner stores whole seconds within u32; times outside that can't be compared.
    let comparable = mtime.is_some_and(|t| t > 1 && t < u32::MAX as i64);
    !m.is_file() || (n.modified.is_some() && comparable && mtime != n.modified)
}
