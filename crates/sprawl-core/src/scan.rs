//! Parallel filesystem scanner (native targets only).
//!
//! A fixed set of workers shares one stack of small jobs: reading a folder,
//! or looking up one batch of a wide folder's entries. No job ever waits for
//! another. Each sends what it found to a single consumer that builds the
//! tree as results arrive, then queues the subfolders it discovered.

use crate::tree::{NodeId, Tree, TreeBuilder};
use std::collections::HashSet;
#[cfg(target_os = "macos")]
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst,
};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

#[cfg(windows)]
mod win;

/// Whether a scan of a path can read the NTFS file table directly (Windows),
/// for the app's "run as administrator" hint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastScan {
    /// NTFS and elevated: scans read the file table.
    Ready,
    /// NTFS, but this process isn't elevated.
    NeedsAdmin,
    /// Not NTFS (FAT, exFAT, ReFS, network…), or not Windows.
    Unsupported,
}

#[cfg(windows)]
pub use win::mft::{fast_scan, is_elevated};

#[cfg(not(windows))]
pub fn fast_scan(_: &Path) -> FastScan {
    FastScan::Unsupported
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

/// Shared between the scanning thread and the UI.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub bytes: AtomicU64,
    pub errors: AtomicU64,
    pub cancel: AtomicBool,
    pub current: Mutex<String>,
    /// Set once the file system walk is done and the map is being assembled.
    pub building: AtomicBool,
    /// Set while the scan reads the NTFS file table instead of walking
    /// folders (Windows, as administrator). Sizes only arrive after the whole
    /// table is read, so `table_read` is the scan's progress until then.
    pub reading_table: AtomicBool,
    /// How much of the file table has been read, in thousandths.
    pub table_read: AtomicU32,
    /// Huge folders currently being read on their own threads.
    pub large: Mutex<Vec<LargeFolder>>,
    /// How long each phase took, for diagnostics.
    pub timings: Mutex<Vec<(&'static str, Duration)>>,
}

/// A folder with tens of thousands of direct entries. Reading one can take
/// many seconds on its own, so the UI shows its progress separately.
#[derive(Clone, Debug)]
pub struct LargeFolder {
    pub path: String,
    pub entries: u64,
    pub done: u64,
    /// Names are listed and per-file lookups have started.
    pub listed: bool,
}

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub root: PathBuf,
    /// Stay on the root's filesystem (don't descend into other mounts), plus
    /// the filesystems of `also_devices_of`.
    pub same_filesystem: bool,
    /// Paths whose filesystems also count as "the same" (macOS firmlinks).
    pub also_devices_of: Vec<PathBuf>,
    /// Absolute paths never descended into.
    pub skip: Vec<PathBuf>,
    /// Directories whose path ends with one of these are never descended into.
    pub skip_suffixes: Vec<String>,
    /// Used bytes reported by the OS for a whole-disk scan. Anything the scan
    /// can't attribute becomes a "Hidden space" node.
    pub expected_used: Option<u64>,
    /// Space the OS counts as used but frees on demand (macOS purgeable:
    /// caches, local snapshots). Shown as its own segment of a disk scan.
    pub purgeable: Option<u64>,
    /// Display name for the root (e.g. the disk's name instead of "/").
    pub label: Option<String>,
    /// Scanning workers; defaults to two per CPU core.
    pub threads: Option<usize>,
    /// Mount points counted by their volume's used space instead of walked.
    /// macOS support volumes (Preboot, VM…) share storage in ways per-file
    /// sizes overcount several times over.
    pub volume_totals: Vec<PathBuf>,
    /// How folders with thousands of entries are read (macOS).
    pub wide_split: WideSplit,
}

/// How a folder with thousands of entries is read (macOS only). Splitting is
/// what makes uncached huge folders fast (a 484k-entry folder: 39 s → 3 s);
/// with everything cached, one bulk listing is ~4% faster over a whole scan.
/// Timing the first read to tell the two apart doesn't work: with more
/// workers than cores, cached reads also spend 3–4× their CPU time waiting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WideSplit {
    /// Above `WIDE_DIR_ENTRIES`, list names first and spread the lookups.
    #[default]
    BigFolders,
    /// Always one bulk listing on one thread (for comparisons).
    Never,
}

impl ScanOptions {
    pub fn folder(root: impl Into<PathBuf>) -> Self {
        let root: PathBuf = root.into();
        // On macOS the data volume is also mounted at /System/Volumes/Data and
        // firmlinked into `/` (/Users, /Applications…). Both report the same
        // device id, so only the path tells the duplicate view apart.
        let data_view = PathBuf::from("/System/Volumes/Data");
        let skip = if cfg!(target_os = "macos") && !root.starts_with(&data_view) {
            vec![data_view]
        } else {
            Vec::new()
        };
        Self {
            root,
            same_filesystem: true,
            also_devices_of: Vec::new(),
            skip,
            skip_suffixes: default_skip_suffixes(),
            expected_used: None,
            purgeable: None,
            label: None,
            volume_totals: Vec::new(),
            threads: None,
            wide_split: WideSplit::BigFolders,
        }
    }

    /// Options for scanning a mounted volume, with platform-specific pseudo
    /// filesystems and duplicate views excluded.
    pub fn labeled(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn volume(mount: impl Into<PathBuf>, used: u64) -> Self {
        let root: PathBuf = mount.into();
        let mut opts = Self {
            expected_used: Some(used),
            ..Self::folder(root.clone())
        };
        if cfg!(target_os = "macos") && root == Path::new("/") {
            // On APFS the user data lives on a separate volume that is firmlinked
            // into `/`. Allow exactly that volume, so network shares, disk images
            // and FUSE mounts nested anywhere are still skipped.
            // The other system volumes (Preboot, VM, Update…) hold real used
            // space: count each by its volume total. Data is the duplicate view.
            opts.also_devices_of = vec![PathBuf::from("/System/Volumes/Data")];
            opts.volume_totals = fs::read_dir("/System/Volumes")
                .map(|r| {
                    r.flatten()
                        .map(|e| e.path())
                        .filter(|p| !p.ends_with("Data"))
                        .collect()
                })
                .unwrap_or_default();
            opts.skip = [
                "/System/Volumes/Data",
                "/Volumes",
                "/dev",
                "/net",
                "/home",
                "/cores",
            ]
            .map(PathBuf::from)
            .to_vec();
        } else if cfg!(target_os = "linux") {
            opts.skip = ["/proc", "/sys", "/dev", "/run"]
                .map(PathBuf::from)
                .to_vec();
        }
        opts
    }
}

/// Cloud-drive folders (iCloud Drive, File Provider apps) are scanned for what
/// they keep on this disk; scan threads never download (see `no_downloads`).
/// Without Full Disk Access, though, opening them waits on a privacy prompt,
/// so they're skipped and their space counts as hidden in a whole-disk scan.
fn default_skip_suffixes() -> Vec<String> {
    if cfg!(target_os = "macos") && full_disk_access() != Some(true) {
        vec![
            "/Library/CloudStorage".into(),
            "/Library/Mobile Documents".into(),
        ]
    } else {
        Vec::new()
    }
}

#[derive(Debug)]
pub enum ScanError {
    Cancelled,
    Io(std::io::Error),
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScanError::Cancelled => write!(f, "scan cancelled"),
            ScanError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// Event lines (huge folders, prompts, slow folders) allowed per scan.
const LOG_EVENT_BUDGET: usize = 300;
/// A folder whose listing takes longer than this is logged.
const SLOW_FOLDER: Duration = Duration::from_secs(2);
const INODE_SHARDS: usize = 64;
/// Folders with more direct entries than this are listed name-first, and
/// their per-entry lookups are spread over all workers in batches.
#[cfg(target_os = "macos")]
const WIDE_DIR_ENTRIES: u32 = 2_048;
/// Entries per lookup job of a wide folder.
#[cfg(target_os = "macos")]
const LOOKUP_BATCH: usize = 1_024;
/// Folders above this size get their own progress line.
#[cfg(target_os = "macos")]
const HUGE_DIR_ENTRIES: u32 = 10_000;

type DirId = u32;

/// One folder's entries, or one batch of a wide folder's, on its way from a
/// worker to the tree builder. Names share one buffer.
#[derive(Default)]
struct Batch {
    dir: DirId,
    names: String,
    files: Vec<FileRec>,
    subdirs: Vec<SubRec>,
    bytes: u64,
}

struct FileRec {
    name: (u32, u16),
    size: u64,
    modified: u32,
}

/// A subfolder, with the id its own job will report under.
struct SubRec {
    name: (u32, u16),
    modified: u32,
    id: DirId,
}

impl Batch {
    fn new(dir: DirId) -> Self {
        Self {
            dir,
            ..Default::default()
        }
    }

    fn intern(&mut self, name: &str) -> (u32, u16) {
        let start = self.names.len() as u32;
        let mut len = name.len().min(u16::MAX as usize);
        while !name.is_char_boundary(len) {
            len -= 1;
        }
        self.names.push_str(&name[..len]);
        (start, len as u16)
    }

    fn name(&self, (start, len): (u32, u16)) -> &str {
        &self.names[start as usize..start as usize + len as usize]
    }
}

enum Job {
    /// Read one folder. `entries` is its size as reported by its parent.
    Dir {
        id: DirId,
        path: PathBuf,
        entries: u32,
    },
    /// Look up one batch of a wide folder's entries.
    #[cfg(target_os = "macos")]
    Lookup {
        wide: Arc<Wide>,
        names: Vec<OsString>,
    },
}

/// A wide folder whose entries are being looked up in batches.
#[cfg(target_os = "macos")]
struct Wide {
    id: DirId,
    path: PathBuf,
    fd: std::os::fd::OwnedFd,
    /// Lookup batches not finished yet, plus one while names are still listed.
    pending: AtomicUsize,
    looked_up: AtomicU64,
    /// Has a progress line in `Progress::large`.
    shown: bool,
    started: Instant,
}

/// The job stack all workers share. Last in, first out: the walk goes depth
/// first (bounded memory), and a wide folder's lookup batches are picked up as
/// soon as they're pushed. `pending` counts queued and running jobs; workers
/// stop when it hits zero. A slow folder (for example one macOS holds for a
/// privacy check) only occupies the worker reading it: no job waits on another.
struct Queue {
    stack: Mutex<Vec<Job>>,
    ready: Condvar,
    pending: AtomicUsize,
}

impl Queue {
    fn push(&self, job: Job) {
        self.pending.fetch_add(1, SeqCst);
        self.stack.lock().expect("job stack").push(job);
        self.ready.notify_one();
    }

    /// Marks one job finished.
    fn finish(&self) {
        if self.pending.fetch_sub(1, SeqCst) == 1 {
            let _stack = self.stack.lock().expect("job stack");
            self.ready.notify_all();
        }
    }

    /// The next job; `None` once all work is done or the walk was stopped.
    fn pop(&self, stop: &dyn Fn() -> bool) -> Option<Job> {
        let mut stack = self.stack.lock().expect("job stack");
        loop {
            if stop() {
                self.ready.notify_all();
                return None;
            }
            if let Some(job) = stack.pop() {
                return Some(job);
            }
            if self.pending.load(SeqCst) == 0 {
                return None;
            }
            stack = self
                .ready
                .wait_timeout(stack, Duration::from_millis(50))
                .expect("job stack")
                .0;
        }
    }

    fn len(&self) -> usize {
        self.stack.lock().map(|s| s.len()).unwrap_or(0)
    }
}

/// State shared by every scanning thread.
struct Shared<'a> {
    opts: &'a ScanOptions,
    progress: &'a Progress,
    /// Filesystems the scan may enter; `None` means any.
    devices: Option<Vec<u64>>,
    /// Files already counted, by (device, inode), in shards so workers rarely
    /// wait on each other (on Windows every file goes through here).
    seen_inodes: Vec<Mutex<HashSet<(u64, u64)>>>,
    /// Clone families whose shared blocks were already counted.
    seen_clones: Mutex<HashSet<u64>>,
    queue: Queue,
    next_id: AtomicU32,
    /// Diagnostics: workers reading a folder, and lookup batches running.
    busy: AtomicUsize,
    lookups: AtomicUsize,
    walk_done: AtomicBool,
    /// Stop the walk at this point (Windows folder scans that may switch to the file table).
    deadline: Option<Instant>,
    /// Set once `deadline` passed; workers then take no new jobs.
    stopped: AtomicBool,
    /// Event log lines left for this scan; heartbeats don't count.
    log_budget: AtomicUsize,
}

impl Shared<'_> {
    /// True the first time a file is seen, false for its other hard links.
    fn first_link(&self, dev: u64, ino: u64) -> bool {
        let shard = (ino ^ ino >> 17).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58;
        self.seen_inodes[shard as usize]
            .lock()
            .expect("inode set")
            .insert((dev, ino))
    }

    /// Logs one diagnostic event unless this scan's budget is spent.
    fn note(&self, msg: impl FnOnce() -> String) {
        match self
            .log_budget
            .try_update(Relaxed, Relaxed, |b| b.checked_sub(1))
        {
            Ok(1) => log::info!(
                "{} (event log budget reached; suppressing further events)",
                msg()
            ),
            Ok(_) => log::info!("{}", msg()),
            Err(_) => {}
        }
    }
}

/// What a worker needs: shared state and its own handle for sending results.
struct Ctx<'env> {
    shared: &'env Shared<'env>,
    tx: Sender<Batch>,
}

impl<'env> std::ops::Deref for Ctx<'env> {
    type Target = Shared<'env>;
    fn deref(&self) -> &Shared<'env> {
        self.shared
    }
}

/// Decrements a counter when dropped, so early returns can't leak it.
struct Busy<'a>(&'a AtomicUsize);

impl<'a> Busy<'a> {
    fn new(c: &'a AtomicUsize) -> Self {
        c.fetch_add(1, Relaxed);
        Busy(c)
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(8, |n| n.get()) * 2
}

/// Whether `path` (a node's [`Tree::full_path`]) names that node's file and
/// no other. The tree keeps names as Unicode, so a name that isn't (any bytes
/// on Linux, an unpaired surrogate on Windows) is kept with U+FFFD in place of
/// the bad part, and its path then spells another name: one that may well
/// exist beside it. A path through such a name, or through a real name that
/// one could be mistaken for, isn't exact and mustn't be handed to the Trash.
/// Only folders holding a name with U+FFFD in it are listed.
pub fn path_is_exact(path: &Path) -> bool {
    let mut dir = PathBuf::new();
    for part in path.components() {
        if let std::path::Component::Normal(name) = part
            && name.to_string_lossy().contains('\u{FFFD}')
        {
            let listed = if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir.as_path()
            };
            let Ok(read) = fs::read_dir(listed) else {
                return false;
            };
            let lossy = name.to_string_lossy();
            for e in read.flatten() {
                let other = e.file_name();
                if other.to_str().is_none() && other.to_string_lossy() == lossy {
                    return false;
                }
            }
        }
        dir.push(part);
    }
    true
}

pub fn scan(opts: &ScanOptions, progress: &Progress) -> Result<Tree, ScanError> {
    let meta = fs::metadata(&opts.root).map_err(ScanError::Io)?;
    let root_name = opts.label.clone().unwrap_or_else(|| {
        opts.root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| opts.root.to_string_lossy().into_owned())
    });
    let started = Instant::now();
    #[cfg(windows)]
    let deadline = match win::mft::plan(opts) {
        win::mft::Plan::Mft => {
            if let Some((b, scanned)) = win::mft::scan(opts, progress, &root_name)? {
                return Ok(finish_scan(
                    opts,
                    progress,
                    b,
                    scanned,
                    "MFT read + build",
                    started,
                ));
            }
            None
        }
        win::mft::Plan::WalkFirst(budget) => Some(started + budget),
        win::mft::Plan::Walk => None,
    };
    #[cfg(not(windows))]
    let deadline = None;
    if let Some((b, scanned)) = walk(opts, progress, &meta, &root_name, deadline)? {
        if deadline.is_some() {
            log::info!(
                "walk won: finished in {:.1}s, within its budget; the file table wasn't needed",
                started.elapsed().as_secs_f64()
            );
        }
        return Ok(finish_scan(
            opts,
            progress,
            b,
            scanned,
            "walk + build",
            started,
        ));
    }
    // Only a walk with a deadline stops early: the folder is big enough that
    // reading the file table is the faster way to finish.
    #[cfg(windows)]
    {
        log::info!(
            "walk still running after {:.1}s: switching to the file table",
            started.elapsed().as_secs_f64()
        );
        reset_counts(progress);
        if let Some((b, scanned)) = win::mft::scan(opts, progress, &root_name)? {
            return Ok(finish_scan(
                opts,
                progress,
                b,
                scanned,
                "walk (stopped) + MFT read + build",
                started,
            ));
        }
        let (b, scanned) = walk(opts, progress, &meta, &root_name, None)?
            .expect("a walk without a deadline completes");
        Ok(finish_scan(
            opts,
            progress,
            b,
            scanned,
            "walk + build",
            started,
        ))
    }
    #[cfg(not(windows))]
    unreachable!("only Windows walks with a deadline")
}

/// Clears the counters a stopped walk left behind.
#[cfg(windows)]
fn reset_counts(p: &Progress) {
    for c in [&p.files, &p.dirs, &p.bytes, &p.errors] {
        c.store(0, Relaxed);
    }
    if let Ok(mut l) = p.large.lock() {
        l.clear();
    }
}

/// Walks the folders under `opts.root`. `Ok(None)`: `deadline` passed first,
/// and the partial tree was dropped.
fn walk(
    opts: &ScanOptions,
    progress: &Progress,
    meta: &Metadata,
    root_name: &str,
    deadline: Option<Instant>,
) -> Result<Option<(TreeBuilder, u64)>, ScanError> {
    let devices = opts.same_filesystem.then(|| {
        let extra = opts
            .also_devices_of
            .iter()
            .filter_map(|p| fs::metadata(p).ok().and_then(|m| device_at(p, &m)));
        let mut d: Vec<u64> = device_at(&opts.root, meta)
            .into_iter()
            .chain(extra)
            .collect();
        d.sort_unstable();
        d.dedup();
        d
    });
    let threads = opts.threads.unwrap_or_else(default_threads).max(1);
    let shared = Shared {
        opts,
        progress,
        devices: devices.filter(|d| !d.is_empty()),
        seen_inodes: (0..INODE_SHARDS)
            .map(|_| Mutex::new(HashSet::new()))
            .collect(),
        seen_clones: Mutex::new(HashSet::new()),
        queue: Queue {
            stack: Mutex::new(Vec::new()),
            ready: Condvar::new(),
            pending: AtomicUsize::new(0),
        },
        next_id: AtomicU32::new(1),
        busy: AtomicUsize::new(0),
        lookups: AtomicUsize::new(0),
        walk_done: AtomicBool::new(false),
        deadline,
        stopped: AtomicBool::new(false),
        log_budget: AtomicUsize::new(LOG_EVENT_BUDGET),
    };
    log::info!(
        "scan start: {} ({threads} workers; full disk access: {})",
        opts.root.display(),
        match full_disk_access() {
            Some(true) => "yes",
            Some(false) => "no",
            None => "n/a",
        }
    );
    let mut b = TreeBuilder::new(root_name, opts.root.to_string_lossy(), true);
    let started = Instant::now();
    let mut scanned = 0u64;
    shared.queue.push(Job::Dir {
        id: 0,
        path: opts.root.clone(),
        entries: 0,
    });
    std::thread::scope(|scope| {
        scope.spawn(|| monitor(&shared, started));
        let (tx, rx) = channel::<Batch>();
        for i in 0..threads {
            let ctx = Ctx {
                shared: &shared,
                tx: tx.clone(),
            };
            std::thread::Builder::new()
                .name(format!("bytesprawl-scan-{i}"))
                .spawn_scoped(scope, move || worker(&ctx))
                .expect("spawn scan worker");
        }
        drop(tx);
        // The tree grows while the walk runs; the loop ends once every worker is done.
        let mut nodes: Vec<NodeId> = vec![TreeBuilder::ROOT];
        for batch in rx {
            scanned += add_batch(&mut b, &mut nodes, batch);
        }
        shared.walk_done.store(true, Relaxed);
    });
    if progress.cancel.load(Relaxed) {
        return Err(ScanError::Cancelled);
    }
    // Stopped at the deadline with folders still queued: incomplete.
    Ok((shared.queue.pending.load(SeqCst) == 0).then_some((b, scanned)))
}

/// Adds hidden space, finishes the tree and logs the phase timings.
/// Names of the segments for space a scan can't attribute to files.
pub const HIDDEN_SPACE: &str = "Hidden space";
pub const PURGEABLE_SPACE: &str = "Purgeable space";

fn finish_scan(
    opts: &ScanOptions,
    progress: &Progress,
    mut b: TreeBuilder,
    scanned: u64,
    phase: &'static str,
    started: Instant,
) -> Tree {
    progress.building.store(true, Relaxed);
    let mut timings = vec![(phase, started.elapsed())];
    let t = Instant::now();
    if let Some(used) = opts.expected_used {
        let missing = used.saturating_sub(scanned);
        if missing > used / 100 {
            b.add_hidden(TreeBuilder::ROOT, HIDDEN_SPACE, missing);
        }
        if let Some(p) = opts.purgeable.filter(|&p| p > used / 200) {
            b.add_hidden(TreeBuilder::ROOT, PURGEABLE_SPACE, p);
        }
    }
    let tree = b.finish();
    timings.push(("finish (types, sizes, sort)", t.elapsed()));
    let phases: Vec<String> = timings
        .iter()
        .map(|(n, d)| format!("{n} {:.1}s", d.as_secs_f64()))
        .collect();
    log::info!(
        "scan done: {} files, {} folders, {} unreadable | {}",
        progress.files.load(Relaxed),
        progress.dirs.load(Relaxed),
        progress.errors.load(Relaxed),
        phases.join(", ")
    );
    *progress.timings.lock().expect("timings") = timings;
    tree
}

/// Adds one batch to the tree. A folder's own node always exists by now: a
/// worker sends a folder's batch before it queues that folder's subfolders.
fn add_batch(b: &mut TreeBuilder, nodes: &mut Vec<NodeId>, batch: Batch) -> u64 {
    let parent = nodes[batch.dir as usize];
    for f in &batch.files {
        b.add_file(parent, batch.name(f.name), f.size, unix(f.modified));
    }
    for s in &batch.subdirs {
        let id = b.add_dir(parent, batch.name(s.name), unix(s.modified));
        let i = s.id as usize;
        if nodes.len() <= i {
            nodes.resize(i + 1, NodeId::MAX);
        }
        nodes[i] = id;
    }
    batch.bytes
}

fn worker(ctx: &Ctx) {
    no_downloads();
    while let Some(job) = ctx
        .queue
        .pop(&|| ctx.progress.cancel.load(Relaxed) || ctx.stopped.load(Relaxed))
    {
        match job {
            Job::Dir { id, path, entries } => read_dir_job(ctx, id, path, entries),
            #[cfg(target_os = "macos")]
            Job::Lookup { wide, names } => lookup_job(ctx, &wide, names),
        }
        ctx.queue.finish();
    }
}

fn read_dir_job(ctx: &Ctx, id: DirId, path: PathBuf, entries: u32) {
    let progress = ctx.progress;
    let _busy = Busy::new(&ctx.busy);
    progress.dirs.fetch_add(1, Relaxed);
    if let Ok(mut cur) = progress.current.try_lock() {
        cur.clear();
        cur.push_str(&path.to_string_lossy());
    }
    #[cfg(target_os = "macos")]
    // The name-first split lists with std (whole paths), so not past PATH_MAX.
    if entries > WIDE_DIR_ENTRIES
        && ctx.opts.wide_split == WideSplit::BigFolders
        && path.as_os_str().len() < 1000
    {
        read_wide(ctx, id, path, entries);
        return;
    }
    let _ = entries;
    let mut batch = Batch::new(id);
    let mut subdirs = Vec::new();
    let t = Instant::now();
    if !list_dir(&path, progress, &mut |e| {
        classify(ctx, &path, e, &mut batch, &mut subdirs)
    }) {
        progress.errors.fetch_add(1, Relaxed);
    }
    if t.elapsed() >= SLOW_FOLDER {
        ctx.note(|| {
            format!(
                "slow folder ({:.1}s to list): {}",
                t.elapsed().as_secs_f64(),
                path.display()
            )
        });
    }
    emit(ctx, batch, subdirs);
}

/// Sends a batch to the tree builder, then queues the subfolders it found
/// (in that order, so a subfolder's node exists before its own batch).
fn emit(ctx: &Ctx, batch: Batch, subdirs: Vec<(DirId, PathBuf, u32)>) {
    ctx.progress
        .files
        .fetch_add(batch.files.len() as u64, Relaxed);
    ctx.progress.bytes.fetch_add(batch.bytes, Relaxed);
    let _ = ctx.tx.send(batch);
    for (id, path, entries) in subdirs {
        ctx.queue.push(Job::Dir { id, path, entries });
    }
}

/// Sorts one entry into the batch: a file, a subfolder to queue, or nothing.
fn classify(
    ctx: &Ctx,
    parent: &Path,
    e: RawEntry<'_>,
    batch: &mut Batch,
    subdirs: &mut Vec<(DirId, PathBuf, u32)>,
) {
    match e.kind {
        RawKind::Dir | RawKind::EmptyDir => {
            let p = parent.join(e.os_name.map_or_else(|| Path::new(e.name), Path::new));
            if ctx.opts.skip.iter().any(|s| s == &p) {
                return;
            }
            let ps = p.to_string_lossy();
            if ctx
                .opts
                .skip_suffixes
                .iter()
                .any(|s| ps.ends_with(s.as_str()))
            {
                return;
            }
            if ctx.opts.volume_totals.iter().any(|v| v == &p) {
                if let Some(size) = volume_used(&p).filter(|&s| s > 0) {
                    let name = batch.intern(e.name);
                    batch.files.push(FileRec {
                        name,
                        size,
                        modified: e.modified,
                    });
                    batch.bytes += size;
                }
                return;
            }
            if let Some(devs) = &ctx.devices {
                let dev = if e.mount_point {
                    fs::metadata(&p).ok().and_then(|m| device(&m))
                } else {
                    e.dev
                };
                if dev.is_some_and(|d| !devs.contains(&d)) {
                    return;
                }
            }
            let id = ctx.next_id.fetch_add(1, Relaxed);
            let name = batch.intern(e.name);
            batch.subdirs.push(SubRec {
                name,
                modified: e.modified,
                id,
            });
            if e.kind == RawKind::Dir {
                subdirs.push((id, p, e.entries));
            }
        }
        RawKind::File => {
            if e.nlink != 1 && !ctx.first_link(e.dev.unwrap_or(0), e.ino) {
                return;
            }
            let size = file_size(&e, ctx);
            let name = batch.intern(e.name);
            batch.files.push(FileRec {
                name,
                size,
                modified: e.modified,
            });
            batch.bytes += size;
        }
        RawKind::Skip => {}
    }
}

/// Lists a wide folder's names on this worker and queues their lookups in
/// batches as they stream in, so every idle worker helps while listing goes on.
/// One-at-a-time lookups leave the disk idle between requests; many in flight
/// finished a 484k-entry folder in ~3 s instead of ~39 s.
#[cfg(target_os = "macos")]
fn read_wide(ctx: &Ctx, id: DirId, path: PathBuf, entries: u32) {
    let (Ok(fd), Ok(read)) = (bulk::open_dir(&path), fs::read_dir(&path)) else {
        ctx.progress.errors.fetch_add(1, Relaxed);
        return;
    };
    let shown = entries > HUGE_DIR_ENTRIES;
    if shown {
        let key = path.to_string_lossy().into_owned();
        ctx.note(|| format!("huge folder found: {key} ({entries} entries)"));
        ctx.progress
            .large
            .lock()
            .expect("large list")
            .push(LargeFolder {
                path: key,
                entries: entries as u64,
                done: 0,
                listed: true,
            });
    }
    let wide = Arc::new(Wide {
        id,
        path,
        fd,
        pending: AtomicUsize::new(1),
        looked_up: AtomicU64::new(0),
        shown,
        started: Instant::now(),
    });
    let mut names = Vec::with_capacity(LOOKUP_BATCH);
    for entry in read.flatten() {
        names.push(entry.file_name());
        if names.len() == LOOKUP_BATCH {
            wide.pending.fetch_add(1, SeqCst);
            let full = std::mem::replace(&mut names, Vec::with_capacity(LOOKUP_BATCH));
            ctx.queue.push(Job::Lookup {
                wide: wide.clone(),
                names: full,
            });
        }
    }
    if !names.is_empty() {
        wide.pending.fetch_add(1, SeqCst);
        ctx.queue.push(Job::Lookup {
            wide: wide.clone(),
            names,
        });
    }
    wide_part_done(ctx, &wide);
}

#[cfg(target_os = "macos")]
fn lookup_job(ctx: &Ctx, wide: &Wide, names: Vec<OsString>) {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let _busy = Busy::new(&ctx.lookups);
    let mut batch = Batch::new(wide.id);
    let mut subdirs = Vec::new();
    let raw = wide.fd.as_raw_fd();
    for n in &names {
        if let Some(st) = bulk::stat_at(raw, n.as_bytes()) {
            let name = n.to_string_lossy();
            classify(ctx, &wide.path, st.entry(&name), &mut batch, &mut subdirs);
        }
    }
    let done = wide.looked_up.fetch_add(names.len() as u64, Relaxed) + names.len() as u64;
    if wide.shown {
        let key = wide.path.to_string_lossy();
        if let Some(l) = ctx
            .progress
            .large
            .lock()
            .expect("large list")
            .iter_mut()
            .find(|l| l.path == key)
        {
            l.done = done;
        }
    }
    emit(ctx, batch, subdirs);
    wide_part_done(ctx, wide);
}

/// Called by the lister and by each lookup batch; the last one closes the folder.
#[cfg(target_os = "macos")]
fn wide_part_done(ctx: &Ctx, wide: &Wide) {
    if wide.pending.fetch_sub(1, SeqCst) == 1 && wide.shown {
        let key = wide.path.to_string_lossy().into_owned();
        ctx.progress
            .large
            .lock()
            .expect("large list")
            .retain(|l| l.path != key);
        ctx.note(|| {
            format!(
                "huge folder done in {:.1}s: {key}",
                wide.started.elapsed().as_secs_f64()
            )
        });
    }
}

/// Bytes a file accounts for. Pure clones share their data: the first file of
/// a clone family counts the shared blocks, the others only what's theirs.
fn file_size(e: &RawEntry, ctx: &Ctx) -> u64 {
    match (e.private, e.clone_id) {
        (Some(private), Some(id)) if private < e.alloc => {
            if ctx.seen_clones.lock().expect("clone set").insert(id) {
                e.alloc
            } else {
                private
            }
        }
        _ => e.alloc,
    }
}

/// Keeps this thread from fetching cloud files: opening a folder or file that
/// iCloud Drive or a File Provider app (Google Drive, Dropbox…) keeps only
/// online then fails at once with `EDEADLK` instead of downloading it.
#[cfg(target_os = "macos")]
fn no_downloads() {
    // From <sys/resource.h>.
    const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: libc::c_int = 3;
    const IOPOL_SCOPE_THREAD: libc::c_int = 1;
    const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: libc::c_int = 1;
    unsafe extern "C" {
        fn setiopolicy_np(
            iotype: libc::c_int,
            scope: libc::c_int,
            policy: libc::c_int,
        ) -> libc::c_int;
    }
    // SAFETY: plain integer arguments; affects only the calling thread.
    if unsafe {
        setiopolicy_np(
            IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
            IOPOL_SCOPE_THREAD,
            IOPOL_MATERIALIZE_DATALESS_FILES_OFF,
        )
    } != 0
    {
        log::warn!(
            "couldn't turn off cloud downloads for a scan thread: {}",
            std::io::Error::last_os_error()
        );
    }
}

#[cfg(not(target_os = "macos"))]
fn no_downloads() {}

/// Lists a directory, calling `f` per entry. Returns false if it couldn't be read.
#[cfg(target_os = "macos")]
fn list_dir(path: &Path, _progress: &Progress, f: &mut dyn FnMut(RawEntry<'_>)) -> bool {
    use std::os::fd::AsRawFd;
    match bulk::open_dir(path) {
        Ok(fd) => bulk::list(fd.as_raw_fd(), f).is_ok(),
        // An online-only cloud folder: nothing of it is on this disk.
        Err(e) => e.raw_os_error() == Some(libc::EDEADLK),
    }
}

#[cfg(windows)]
use win::list_dir;

#[cfg(not(any(target_os = "macos", windows)))]
fn list_dir(path: &Path, progress: &Progress, f: &mut dyn FnMut(RawEntry<'_>)) -> bool {
    let Ok(read) = fs::read_dir(path) else {
        return false;
    };
    for entry in read.flatten() {
        let Ok(meta) = entry.metadata() else {
            progress.errors.fetch_add(1, Relaxed);
            continue;
        };
        let os_name = entry.file_name();
        let name = os_name.to_string_lossy();
        let ft = meta.file_type();
        let kind = if ft.is_dir() {
            RawKind::Dir
        } else if ft.is_file() {
            RawKind::File
        } else {
            RawKind::Skip
        };
        let (ino, nlink) = inode(&meta);
        f(RawEntry {
            name: &name,
            os_name: os_name.to_str().is_none().then_some(os_name.as_os_str()),
            kind,
            alloc: physical_size(&meta),
            private: None,
            clone_id: None,
            modified: mtime(&meta).map_or(0, |m| m.clamp(1, u32::MAX as i64) as u32),
            dev: device(&meta),
            ino,
            nlink,
            mount_point: false,
            entries: 0,
        });
    }
    true
}

/// Logs one heartbeat line every 2 s, and a warning when nothing has moved
/// for 5 s, until the walk is finished.
fn monitor(sh: &Shared, started: Instant) {
    let p = sh.progress;
    let (mut last, mut still_since) = ((0u64, 0u64), Instant::now());
    let mut last_warn = Instant::now() - Duration::from_secs(60);
    loop {
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(100));
            if p.cancel.load(Relaxed) || sh.walk_done.load(Relaxed) {
                return;
            }
            if sh.deadline.is_some_and(|d| Instant::now() >= d) {
                sh.stopped.store(true, Relaxed);
                return;
            }
        }
        let now = (p.files.load(Relaxed), p.dirs.load(Relaxed));
        let large: Vec<String> = p
            .large
            .lock()
            .map(|l| {
                let mut v: Vec<String> = l
                    .iter()
                    .take(3)
                    .map(|f| format!("{} {}/{}", short(&f.path), f.done, f.entries))
                    .collect();
                if l.len() > 3 {
                    v.push(format!("+{} more", l.len() - 3));
                }
                v
            })
            .unwrap_or_default();
        log::info!(
            "{:>6.1}s files {} (+{}/s) dirs {} (+{}/s) | reading {} lookups {} queued {} | huge [{}]",
            started.elapsed().as_secs_f64(),
            now.0,
            (now.0 - last.0) / 2,
            now.1,
            (now.1 - last.1) / 2,
            sh.busy.load(Relaxed),
            sh.lookups.load(Relaxed),
            sh.queue.len(),
            large.join(", "),
        );
        if now != last {
            still_since = Instant::now();
        } else if still_since.elapsed() >= Duration::from_secs(5)
            && last_warn.elapsed() >= Duration::from_secs(5)
        {
            let current = p.current.lock().map(|c| c.clone()).unwrap_or_default();
            log::warn!(
                "no progress for {:.0}s: last folder {current}; reading {}; lookups {}; queued {}; pending {}; huge [{}]",
                still_since.elapsed().as_secs_f64(),
                sh.busy.load(Relaxed),
                sh.lookups.load(Relaxed),
                sh.queue.len(),
                sh.queue.pending.load(SeqCst),
                large.join(", "),
            );
            last_warn = Instant::now();
        }
        last = now;
    }
}

/// The last two path components, for compact log lines.
fn short(path: &str) -> String {
    let parts: Vec<&str> = path.rsplit(['/', '\\']).take(2).collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

fn unix(m: u32) -> Option<i64> {
    (m != 0).then_some(m as i64)
}

/// One directory entry as reported by the platform's lister.
struct RawEntry<'a> {
    name: &'a str,
    /// The name as the file system has it, when that isn't valid Unicode (any
    /// bytes on Linux, an unpaired surrogate on Windows). `name` is then a
    /// lossy stand-in for the tree, and paths on disk are built from this.
    os_name: Option<&'a std::ffi::OsStr>,
    kind: RawKind,
    /// Bytes allocated on disk.
    alloc: u64,
    /// Bytes only this file holds (not shared with clones), when the file
    /// system reports it and the file may share blocks.
    private: Option<u64>,
    /// Identifies a family of pure clones, when the file may share blocks.
    clone_id: Option<u64>,
    /// Seconds since the Unix epoch; 0 = unknown.
    modified: u32,
    dev: Option<u64>,
    ino: u64,
    /// Hard links to the file; 0 when the lister can't tell (every such file
    /// is then checked against the files already counted).
    nlink: u32,
    /// The listed device may be the covering file system's; resolve it.
    mount_point: bool,
    /// Direct entries of a directory, when the file system reports it.
    entries: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RawKind {
    File,
    Dir,
    /// A folder whose contents aren't on this disk (an online-only cloud
    /// folder): shown, empty, and never listed, since listing it would make
    /// the cloud provider fetch its contents.
    #[cfg_attr(not(windows), allow(dead_code))]
    EmptyDir,
    /// Symlinks, sockets, devices: not followed and not counted.
    Skip,
}

/// Bytes used by the volume mounted exactly at `path`. `None` if `path` isn't
/// a mount point. On APFS `statfs` reports the whole shared container, so the
/// per-volume figure comes from `getattrlist(ATTR_VOL_SPACEUSED)`, as `df` does.
#[cfg(target_os = "macos")]
fn volume_used(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid path and an out-pointer to a zeroed statfs.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // SAFETY: f_mntonname is NUL-terminated by the kernel.
    let mount = unsafe { std::ffi::CStr::from_ptr(st.f_mntonname.as_ptr()) };
    if mount.to_bytes() != path.as_os_str().as_bytes() {
        return None;
    }
    let mut req = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_SPACEUSED,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = [0u64; 4];
    // SAFETY: valid path, request and a 32-byte buffer.
    let r = unsafe {
        libc::getattrlist(
            c.as_ptr(),
            (&raw mut req).cast(),
            buf.as_mut_ptr().cast(),
            32,
            0,
        )
    };
    // Layout: u32 length, then the off_t (4-byte aligned).
    (r == 0).then(|| {
        // SAFETY: 32 initialized bytes.
        let b = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), 32) };
        u64::from_ne_bytes(b[4..12].try_into().expect("8 bytes"))
    })
}

#[cfg(not(target_os = "macos"))]
fn volume_used(_: &Path) -> Option<u64> {
    None
}

/// Bytes free for new data on the volume holding `path`. On macOS this is
/// "free space" proper; the OS's own available figure also counts purgeable
/// space (caches it can evict on demand).
#[cfg(unix)]
pub fn volume_free(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid path and an out-pointer to a zeroed statfs.
    (unsafe { libc::statfs(c.as_ptr(), &mut st) } == 0)
        .then(|| st.f_bavail as u64 * st.f_bsize as u64)
}

#[cfg(windows)]
pub fn volume_free(path: &Path) -> Option<u64> {
    win::volume_free(path)
}

#[cfg(not(any(unix, windows)))]
pub fn volume_free(_: &Path) -> Option<u64> {
    None
}

/// Whether this process has macOS Full Disk Access. Reading the privacy
/// database itself requires it, and the check never triggers a prompt.
/// `None` where the question doesn't apply (other platforms, no home folder).
pub fn full_disk_access() -> Option<bool> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let home = std::env::var_os("HOME")?;
    let db = Path::new(&home).join("Library/Application Support/com.apple.TCC/TCC.db");
    match fs::File::open(&db) {
        Ok(_) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Some(false),
        Err(_) => None,
    }
}

#[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
fn mtime(meta: &Metadata) -> Option<i64> {
    meta.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

#[cfg(unix)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn physical_size(meta: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    // Allocated blocks: sparse files and compressed files count what they occupy.
    let blocks = meta.blocks() * 512;
    if blocks == 0 && meta.len() > 0 && meta.len() < 4096 {
        meta.len()
    } else {
        blocks
    }
}

#[cfg(not(unix))]
#[cfg_attr(windows, allow(dead_code))]
fn physical_size(meta: &Metadata) -> u64 {
    meta.len()
}

#[cfg(unix)]
fn device(meta: &Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.dev())
}

#[cfg(not(unix))]
fn device(_: &Metadata) -> Option<u64> {
    None
}

/// File system of `path`, for keeping a scan on one volume. Windows reports
/// the volume serial only through a handle, not through `Metadata`.
fn device_at(path: &Path, meta: &Metadata) -> Option<u64> {
    #[cfg(windows)]
    return win::device_of(path).or_else(|| device(meta));
    #[cfg(not(windows))]
    {
        let _ = path;
        device(meta)
    }
}

#[cfg(unix)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn inode(meta: &Metadata) -> (u64, u32) {
    use std::os::unix::fs::MetadataExt;
    (meta.ino(), meta.nlink() as u32)
}

#[cfg(not(unix))]
#[cfg_attr(windows, allow(dead_code))]
fn inode(_: &Metadata) -> (u64, u32) {
    (0, 1)
}

/// macOS bulk directory listing: one `getattrlistbulk` call returns names,
/// types, sizes and clone info for many entries, instead of a `stat` per file.
#[cfg(target_os = "macos")]
mod bulk {
    use super::{RawEntry, RawKind};
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // From <sys/attr.h> and <sys/vnode.h>; not all are exported by `libc`.
    const ATTR_CMN_ERROR: u32 = 0x2000_0000;
    const ATTR_DIR_ENTRYCOUNT: u32 = 0x0000_0002;
    const ATTR_DIR_MOUNTSTATUS: u32 = 0x0000_0004;
    const DIR_MNTSTATUS_MNTPOINT: u32 = 0x0000_0001;
    const EF_MAY_SHARE_BLOCKS: u64 = 0x1;
    const VREG: u32 = 1;
    const VDIR: u32 = 2;

    pub fn open_dir(path: &Path) -> io::Result<OwnedFd> {
        match open_at(libc::AT_FDCWD, path.as_os_str().as_bytes()) {
            // Paths over PATH_MAX (1,024 bytes): walk down a component at a
            // time, so no single call sees the whole path.
            Err(e) if e.raw_os_error() == Some(libc::ENAMETOOLONG) => {
                use std::os::fd::AsRawFd;
                let mut dir =
                    open_at(libc::AT_FDCWD, if path.is_absolute() { b"/" } else { b"." })?;
                for part in path.components().filter_map(|c| match c {
                    std::path::Component::Normal(p) => Some(p),
                    _ => None,
                }) {
                    dir = open_at(dir.as_raw_fd(), part.as_bytes())?;
                }
                Ok(dir)
            }
            r => r,
        }
    }

    /// Opens the directory `name` relative to `dir` (or the working directory).
    fn open_at(dir: RawFd, name: &[u8]) -> io::Result<OwnedFd> {
        let c = CString::new(name)?;
        // SAFETY: `c` is a valid NUL-terminated name; the fd is owned on success.
        let fd = unsafe {
            libc::openat(
                dir,
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just opened and isn't owned elsewhere.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub fn list(fd: RawFd, f: &mut dyn FnMut(RawEntry<'_>)) -> io::Result<()> {
        let mut req = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS
                | libc::ATTR_CMN_NAME
                | ATTR_CMN_ERROR
                | libc::ATTR_CMN_DEVID
                | libc::ATTR_CMN_OBJTYPE
                | libc::ATTR_CMN_MODTIME
                | libc::ATTR_CMN_FILEID,
            volattr: 0,
            dirattr: ATTR_DIR_ENTRYCOUNT | ATTR_DIR_MOUNTSTATUS,
            fileattr: libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE,
            // With FSOPT_ATTR_CMN_EXTENDED this field selects extended common attributes.
            // Only the "may share blocks" flag here: asking APFS for private size
            // and clone id on every file doubles scan time, and few files are clones.
            forkattr: libc::ATTR_CMNEXT_EXT_FLAGS,
        };
        // u64 backing keeps the buffer 8-byte aligned; 256 KiB holds ~1,500 entries.
        let mut buf = vec![0u64; 32 * 1024];
        let cap = buf.len() * 8;
        loop {
            // SAFETY: `req` and `buf` are valid for the call; sizes match.
            let n = unsafe {
                libc::getattrlistbulk(
                    fd,
                    (&raw mut req).cast(),
                    buf.as_mut_ptr().cast(),
                    cap,
                    libc::FSOPT_ATTR_CMN_EXTENDED as u64,
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            if n == 0 {
                return Ok(());
            }
            // SAFETY: the buffer is `cap` initialized bytes.
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), cap) };
            let mut off = 0;
            for _ in 0..n {
                let Some(len) = u32_at(bytes, off).map(|l| l as usize) else {
                    break;
                };
                let Some(rec) = bytes.get(off..off + len).filter(|_| len >= 24) else {
                    break;
                };
                if let Some(mut e) = parse(rec) {
                    if e.kind == RawKind::File && e.clone_id == Some(0) {
                        (e.private, e.clone_id) = clone_info(fd, e.name).unzip();
                    }
                    f(e);
                }
                off += len;
            }
        }
    }

    /// One entry's attributes, owned, for the parallel lister.
    pub struct Stat {
        kind: RawKind,
        alloc: u64,
        private: Option<u64>,
        clone_id: Option<u64>,
        modified: u32,
        dev: Option<u64>,
        ino: u64,
        nlink: u32,
        mount_point: bool,
        entries: u32,
    }

    impl Stat {
        pub fn entry<'a>(&self, name: &'a str) -> RawEntry<'a> {
            RawEntry {
                name,
                os_name: None,
                kind: self.kind,
                alloc: self.alloc,
                private: self.private,
                clone_id: self.clone_id,
                modified: self.modified,
                dev: self.dev,
                ino: self.ino,
                nlink: self.nlink,
                mount_point: self.mount_point,
                entries: self.entries,
            }
        }
    }

    /// Attributes of `name` inside the directory `dir`, with the same fields
    /// and clone handling as the bulk listing.
    pub fn stat_at(dir: RawFd, name: &[u8]) -> Option<Stat> {
        let c = CString::new(name).ok()?;
        let mut req = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS
                | libc::ATTR_CMN_DEVID
                | libc::ATTR_CMN_OBJTYPE
                | libc::ATTR_CMN_MODTIME
                | libc::ATTR_CMN_FILEID,
            volattr: 0,
            dirattr: ATTR_DIR_ENTRYCOUNT | ATTR_DIR_MOUNTSTATUS,
            fileattr: libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE,
            forkattr: libc::ATTR_CMNEXT_EXT_FLAGS,
        };
        let mut buf = [0u64; 16];
        let opts = (libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW) as libc::c_ulong;
        // SAFETY: valid fd, NUL-terminated name, and a buffer of the stated size.
        let r = unsafe {
            libc::getattrlistat(
                dir,
                c.as_ptr(),
                (&raw mut req).cast(),
                buf.as_mut_ptr().cast(),
                128,
                opts,
            )
        };
        if r != 0 {
            return None;
        }
        // SAFETY: 128 initialized bytes.
        let b = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), 128) };
        let len = (u32_at(b, 0)? as usize).min(128);
        let e = parse(&b[..len])?;
        let (private, clone_id) = if e.kind == RawKind::File && e.clone_id == Some(0) {
            std::str::from_utf8(name)
                .ok()
                .and_then(|n| clone_info(dir, n))
                .unzip()
        } else {
            (None, None)
        };
        Some(Stat {
            kind: e.kind,
            alloc: e.alloc,
            private,
            clone_id,
            modified: e.modified,
            dev: e.dev,
            ino: e.ino,
            nlink: e.nlink,
            mount_point: e.mount_point,
            entries: e.entries,
        })
    }

    /// Private size and clone id of one possibly-cloned file, by name.
    fn clone_info(dir: RawFd, name: &str) -> Option<(u64, u64)> {
        let c = CString::new(name).ok()?;
        let mut req = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: libc::ATTR_CMNEXT_PRIVATESIZE | libc::ATTR_CMNEXT_CLONEID,
        };
        let mut buf = [0u64; 8];
        let opts = (libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW) as libc::c_ulong;
        // SAFETY: valid fd, NUL-terminated name, and a buffer of the stated size.
        let r = unsafe {
            libc::getattrlistat(
                dir,
                c.as_ptr(),
                (&raw mut req).cast(),
                buf.as_mut_ptr().cast(),
                64,
                opts,
            )
        };
        if r != 0 {
            return None;
        }
        // SAFETY: 64 initialized bytes.
        let b = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), 64) };
        let ext = u32_at(b, 20)?;
        let wanted = libc::ATTR_CMNEXT_PRIVATESIZE | libc::ATTR_CMNEXT_CLONEID;
        (ext & wanted == wanted)
            .then(|| Some((u64_at(b, 24)?, u64_at(b, 32)?)))
            .flatten()
    }

    fn u32_at(b: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
    }

    fn u64_at(b: &[u8], at: usize) -> Option<u64> {
        Some(u64::from_ne_bytes(b.get(at..at + 8)?.try_into().ok()?))
    }

    /// Parses one entry. Fields appear in attribute-bit order, but only those
    /// set in the returned-attributes bitmap are present.
    fn parse(rec: &[u8]) -> Option<RawEntry<'_>> {
        let common = u32_at(rec, 4)?;
        let dir = u32_at(rec, 12)?;
        let file = u32_at(rec, 16)?;
        let ext = u32_at(rec, 20)?;
        let mut c = 24;
        if common & ATTR_CMN_ERROR != 0 {
            if u32_at(rec, c)? != 0 {
                return None;
            }
            c += 4;
        }
        let mut name = "";
        if common & libc::ATTR_CMN_NAME != 0 {
            let rel = i32::from_ne_bytes(rec.get(c..c + 4)?.try_into().ok()?);
            let len = u32_at(rec, c + 4)? as usize;
            let start = (c as isize + rel as isize) as usize;
            let raw = rec.get(start..start + len)?;
            name = std::str::from_utf8(raw.strip_suffix(&[0]).unwrap_or(raw)).ok()?;
            c += 8;
        }
        let mut dev = None;
        if common & libc::ATTR_CMN_DEVID != 0 {
            dev = Some(u32_at(rec, c)? as u64);
            c += 4;
        }
        let mut objtype = 0;
        if common & libc::ATTR_CMN_OBJTYPE != 0 {
            objtype = u32_at(rec, c)?;
            c += 4;
        }
        let mut modified = 0;
        if common & libc::ATTR_CMN_MODTIME != 0 {
            let secs = u64_at(rec, c)? as i64;
            modified = secs.clamp(1, u32::MAX as i64) as u32;
            c += 16; // struct timespec
        }
        let mut ino = 0;
        if common & libc::ATTR_CMN_FILEID != 0 {
            ino = u64_at(rec, c)?;
            c += 8;
        }
        let mut entries = 0;
        if dir & ATTR_DIR_ENTRYCOUNT != 0 {
            entries = u32_at(rec, c)?;
            c += 4;
        }
        let mut mount_point = false;
        if dir & ATTR_DIR_MOUNTSTATUS != 0 {
            mount_point = u32_at(rec, c)? & DIR_MNTSTATUS_MNTPOINT != 0;
            c += 4;
        }
        let mut nlink = 1;
        if file & libc::ATTR_FILE_LINKCOUNT != 0 {
            nlink = u32_at(rec, c)?;
            c += 4;
        }
        let mut alloc = 0;
        if file & libc::ATTR_FILE_ALLOCSIZE != 0 {
            alloc = u64_at(rec, c)?;
            c += 8;
        }
        let mut flags = 0;
        if ext & libc::ATTR_CMNEXT_EXT_FLAGS != 0 {
            flags = u64_at(rec, c)?;
        }
        let shares = flags & EF_MAY_SHARE_BLOCKS != 0;
        let kind = match objtype {
            VREG => RawKind::File,
            VDIR => RawKind::Dir,
            _ => RawKind::Skip,
        };
        Some(RawEntry {
            name,
            os_name: None,
            kind,
            alloc,
            private: None,
            // Placeholder: `list` fetches the real clone details for these.
            clone_id: shares.then_some(0),
            modified,
            dev,
            ino,
            nlink,
            mount_point,
            entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows' own compression (compact /exe, CompactOS) hides a file's data
    /// from the folder index, which reports ~0 allocated; the scan counts what
    /// the file really takes.
    #[cfg(windows)]
    #[test]
    fn counts_wof_compressed_files() {
        let dir = std::env::temp_dir().join(format!("sprawl-wof-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("compressible.txt");
        let text = "Bytesprawl compression test line. ".repeat(40) + "\n";
        fs::write(&file, text.repeat(5000)).unwrap();
        let logical = fs::metadata(&file).unwrap().len();
        let ok = std::process::Command::new("compact")
            .args(["/c", "/exe:xpress4k"])
            .arg(&file)
            .output()
            .is_ok_and(|o| o.status.success());
        if !ok {
            eprintln!("skipped: compact /exe isn't available here");
            fs::remove_dir_all(&dir).unwrap();
            return;
        }
        let tree = scan(&ScanOptions::folder(&dir), &Progress::default()).unwrap();
        let size = tree.node(tree.root()).size;
        fs::remove_dir_all(&dir).unwrap();
        assert!(size > 0, "a compressed file still takes space");
        assert!(
            size < logical / 4,
            "{size} bytes counted for a {logical}-byte file that compresses ~13:1"
        );
    }

    /// Files deeper than the classic 260-character limit are found, with sizes.
    #[cfg(windows)]
    #[test]
    fn scans_paths_longer_than_260_characters() {
        let dir = std::env::temp_dir().join(format!("sprawl-long-test-{}", std::process::id()));
        let long = |p: &Path| PathBuf::from(format!(r"\\?\{}", p.display()));
        let _ = fs::remove_dir_all(long(&dir));
        let mut deep = dir.clone();
        let mut written = 0u64;
        for i in 0..8u64 {
            deep.push(format!(
                "a-fairly-long-folder-name-for-testing-long-paths-{i:02}"
            ));
            fs::create_dir_all(long(&deep)).unwrap();
            fs::write(
                long(&deep.join(format!("file{i}.bin"))),
                vec![7u8; 10_000 * (i as usize + 1)],
            )
            .unwrap();
            written += 10_000 * (i + 1);
        }
        let deepest = deep.join("file7.bin");
        assert!(
            deepest.as_os_str().len() > 400,
            "{} chars",
            deepest.as_os_str().len()
        );

        let progress = Progress::default();
        let tree = scan(&ScanOptions::folder(&dir), &progress).unwrap();
        let root = tree.node(tree.root());
        assert_eq!(progress.errors.load(Relaxed), 0, "no folder was unreadable");
        assert_eq!(root.files, 8);
        assert_eq!(tree.len(), 1 + 8 + 8, "root, 8 folders, 8 files");
        assert!(
            root.size >= written,
            "{} allocated for {written} written",
            root.size
        );
        // The deepest file's full path is usable as is.
        let mut id = tree.root();
        while let Some(&c) = tree.children(id).iter().find(|&&c| tree.node(c).is_dir()) {
            id = c;
        }
        let file = tree.children(id)[0];
        assert_eq!(tree.full_path(file), deepest.to_string_lossy());
        assert_eq!(fs::metadata(tree.full_path(file)).unwrap().len(), 80_000);
        fs::remove_dir_all(long(&dir)).unwrap();
    }

    #[test]
    fn scans_a_temp_tree() {
        let dir = std::env::temp_dir().join(format!("sprawl-scan-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub/deeper")).unwrap();
        fs::write(dir.join("a.txt"), vec![0u8; 10_000]).unwrap();
        fs::write(dir.join("sub/deeper/b.bin"), vec![1u8; 50_000]).unwrap();
        #[cfg(any(unix, windows))]
        std::fs::hard_link(dir.join("a.txt"), dir.join("sub/a-link.txt")).unwrap();
        // A junction back to the root must not be followed.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(dir.join("sub").join("loop"))
                .arg(&dir)
                .output()
                .unwrap()
                .status
                .success()
        );

        let progress = Progress::default();
        let tree = scan(&ScanOptions::folder(&dir), &progress).unwrap();
        let root = tree.node(tree.root());
        assert_eq!(root.files, 2, "hard link counted once");
        assert!(root.size >= 60_000);
        assert_eq!(tree.node(tree.children(tree.root())[0]).name, "sub");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sprawl-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The bulk lister must agree with `stat` on names, kinds and allocated sizes.
    #[cfg(target_os = "macos")]
    #[test]
    fn bulk_listing_matches_stat() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let dir = temp_dir("bulk");
        fs::create_dir(dir.join("sub")).unwrap();
        for (i, n) in [1usize, 5_000, 70_000, 1_000_000].iter().enumerate() {
            fs::write(dir.join(format!("f{i}.bin")), vec![7u8; *n]).unwrap();
        }
        std::os::unix::fs::symlink("f0.bin", dir.join("link")).unwrap();
        let fd = bulk::open_dir(&dir).unwrap();
        let mut seen = Vec::new();
        bulk::list(fd.as_raw_fd(), &mut |e| {
            seen.push((
                e.name.to_string(),
                e.kind == RawKind::Dir,
                e.kind == RawKind::Skip,
                e.alloc,
                e.modified,
            ))
        })
        .unwrap();
        seen.sort();
        assert_eq!(seen.len(), 6);
        // The per-file lookup used for huge folders agrees with the bulk listing.
        for (name, ..) in &seen {
            let s = bulk::stat_at(fd.as_raw_fd(), name.as_bytes()).expect("stat_at");
            let e = s.entry(name);
            let m = fs::symlink_metadata(dir.join(name)).unwrap();
            assert_eq!(e.kind == RawKind::Dir, m.is_dir(), "{name}");
            if m.is_file() {
                assert_eq!(e.alloc, m.blocks() * 512, "{name}");
                assert_eq!(e.ino, m.ino(), "{name}");
            }
        }
        for (name, is_dir, skip, alloc, modified) in seen {
            let m = fs::symlink_metadata(dir.join(&name)).unwrap();
            assert_eq!(is_dir, m.is_dir(), "{name}");
            assert_eq!(skip, m.file_type().is_symlink(), "{name}");
            if m.is_file() {
                assert_eq!(alloc, m.blocks() * 512, "{name}");
                assert_eq!(modified as i64, m.mtime(), "{name}");
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Split and unsplit reads of a big folder find the same entries exactly once.
    #[cfg(target_os = "macos")]
    #[test]
    fn big_folder_reads_agree() {
        let dir = temp_dir("big");
        for i in 0..6_000 {
            fs::write(dir.join(format!("f{i:05}")), [1u8]).unwrap();
        }
        for i in 0..3 {
            fs::create_dir(dir.join(format!("d{i}"))).unwrap();
            fs::write(dir.join(format!("d{i}/inner")), [2u8]).unwrap();
        }
        let mut results = Vec::new();
        for mode in [WideSplit::BigFolders, WideSplit::Never] {
            let opts = ScanOptions {
                wide_split: mode,
                ..ScanOptions::folder(&dir)
            };
            let tree = scan(&opts, &Progress::default()).unwrap();
            let root = tree.node(tree.root());
            let mut names: Vec<String> = tree
                .children(tree.root())
                .iter()
                .map(|&c| tree.node(c).name.to_string())
                .collect();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), 6_003, "{mode:?}");
            results.push((root.files, root.size));
        }
        assert_eq!(results[0].0, 6_003);
        assert_eq!(results[0], results[1]);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Folders deeper than PATH_MAX (1,024 bytes) are read like any other.
    #[cfg(target_os = "macos")]
    #[test]
    fn scans_paths_longer_than_path_max() {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let dir = temp_dir("deep");
        // std works with whole paths, so build the tree with *at() calls.
        let mut fd = bulk::open_dir(&dir).unwrap();
        let seg = std::ffi::CString::new("d".repeat(100)).unwrap();
        let file = std::ffi::CString::new("f.bin").unwrap();
        for _ in 0..13 {
            // SAFETY: valid fds and NUL-terminated names; fds are owned below.
            unsafe {
                assert_eq!(libc::mkdirat(fd.as_raw_fd(), seg.as_ptr(), 0o755), 0);
                let next = libc::openat(
                    fd.as_raw_fd(),
                    seg.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY,
                );
                assert!(next >= 0);
                fd = OwnedFd::from_raw_fd(next);
                let f = libc::openat(
                    fd.as_raw_fd(),
                    file.as_ptr(),
                    libc::O_CREAT | libc::O_WRONLY,
                    0o644,
                );
                assert!(f >= 0);
                assert_eq!(libc::write(f, [7u8; 5000].as_ptr().cast(), 5000), 5000);
                libc::close(f);
            }
        }
        let progress = Progress::default();
        let tree = scan(&ScanOptions::folder(&dir), &progress).unwrap();
        assert_eq!(
            tree.node(tree.root()).files,
            13,
            "every level, {} unreadable",
            progress.errors.load(Relaxed)
        );
        assert_eq!(progress.errors.load(Relaxed), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Pure APFS clones share their blocks, so the scan counts them once.
    #[cfg(target_os = "macos")]
    #[test]
    fn clones_are_counted_once() {
        let dir = temp_dir("clones");
        fs::write(dir.join("original.bin"), vec![3u8; 4_000_000]).unwrap();
        for i in 0..3 {
            let ok = std::process::Command::new("cp")
                .arg("-c")
                .arg(dir.join("original.bin"))
                .arg(dir.join(format!("clone{i}.bin")))
                .status()
                .unwrap();
            assert!(ok.success());
        }
        let tree = scan(&ScanOptions::folder(&dir), &Progress::default()).unwrap();
        let total = tree.node(tree.root()).size;
        assert!(
            (4_000_000..5_000_000).contains(&total),
            "4 MB file plus 3 clones counted as {total}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Support volumes are measured per volume, not by APFS container totals.
    #[cfg(target_os = "macos")]
    #[test]
    fn volume_used_is_per_volume() {
        let root = volume_used(Path::new("/")).expect("/ is a mount point");
        assert!(
            root > 1_000_000_000 && root < 100_000_000_000,
            "system volume reported {root} bytes"
        );
        assert_eq!(
            volume_used(&std::env::temp_dir()),
            None,
            "not a mount point"
        );
    }

    #[test]
    fn full_disk_access_check_answers_on_macos() {
        if cfg!(target_os = "macos") {
            assert!(full_disk_access().is_some());
        } else {
            assert_eq!(full_disk_access(), None);
        }
    }

    /// A disk scan shows unattributed and purgeable space as their own segments.
    #[test]
    fn hidden_and_purgeable_segments() {
        let dir = std::env::temp_dir().join(format!("sprawl-hidden-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.bin"), vec![1u8; 100_000]).unwrap();
        let scanned = scan(&ScanOptions::folder(&dir), &Progress::default())
            .unwrap()
            .node(0)
            .size;
        let opts = ScanOptions {
            expected_used: Some(scanned + 50_000_000),
            purgeable: Some(20_000_000),
            ..ScanOptions::folder(&dir)
        };
        let tree = scan(&opts, &Progress::default()).unwrap();
        let seg = |name: &str| {
            tree.children(tree.root())
                .iter()
                .map(|&c| tree.node(c))
                .find(|n| n.name == name)
                .map(|n| (n.kind, n.size))
        };
        assert_eq!(
            seg(HIDDEN_SPACE),
            Some((crate::NodeKind::Hidden, 50_000_000))
        );
        assert_eq!(
            seg(PURGEABLE_SPACE),
            Some((crate::NodeKind::Hidden, 20_000_000))
        );
        // Too small to matter: left out.
        let opts = ScanOptions {
            expected_used: Some(scanned),
            purgeable: Some(1),
            ..ScanOptions::folder(&dir)
        };
        assert_eq!(
            scan(&opts, &Progress::default()).unwrap().children(0).len(),
            1
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancel_stops_scan() {
        let progress = Progress::default();
        progress.cancel.store(true, Relaxed);
        let r = scan(&ScanOptions::folder(std::env::temp_dir()), &progress);
        assert!(matches!(r, Err(ScanError::Cancelled)));
    }
}
