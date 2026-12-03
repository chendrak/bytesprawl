//! Files with identical contents, and turning the extra copies into clones.
//!
//! Copy-on-write file systems (APFS, Btrfs, XFS with reflink, bcachefs, ReFS)
//! let two files share the same blocks on disk. Replacing a duplicate with a
//! clone of another copy gives its space back while both paths still read the
//! same bytes, and a later write to either one only changes that one.
//!
//! Finding works in narrowing stages, so most files are never read:
//! 1. same size (from the scanned tree, plus one `stat` per candidate),
//! 2. same first 16 KiB,
//! 3. same contents (every byte, hashed).
//!
//! Hashes only decide what to show. Before a copy is replaced its bytes are
//! compared with the kept file's: by the kernel itself on Linux, by us under an
//! exclusive lock on Windows, and against a fresh clone on macOS.

use crate::{NodeId, NodeKind, Tree};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Smaller files give back at most a few blocks each.
pub const MIN_SIZE: u64 = 16 * 1024;
const HEAD: usize = 16 * 1024;
/// Readers for the small head reads; SSDs like many requests in flight.
/// On Windows every file opened is also scanned by the antivirus (Defender
/// reads far more than our 16 KiB), so fewer are opened at once there: many
/// at a time kept every core busy and the window stuttered.
#[cfg(not(windows))]
const HEAD_THREADS: usize = 16;
#[cfg(windows)]
const HEAD_THREADS: usize = 4;
#[cfg(not(windows))]
const READ_THREADS: usize = 6;
#[cfg(windows)]
const READ_THREADS: usize = 2;

/// Lowers the calling thread's CPU (and, where the system has one, disk)
/// priority, so the duplicate pass yields to the window and to other apps.
fn background_priority() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        // SAFETY: the pseudo-handle of the calling thread; affects only it.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
    #[cfg(target_os = "macos")]
    // SAFETY: plain enum and integer arguments; affects only the calling thread.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: plain integers; on Linux a thread id given to setpriority names just that thread.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 10);
    }
}

/// What the background pass is doing, for a progress display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    Sizes = 0,
    Heads = 1,
    Contents = 2,
    Replacing = 3,
}

/// Shared between the pass and the UI.
#[derive(Default)]
pub struct Progress {
    stage: AtomicU8,
    /// Bytes (finding) or files (replacing) done so far, out of `total`.
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn stage(&self) -> Stage {
        match self.stage.load(Relaxed) {
            1 => Stage::Heads,
            2 => Stage::Contents,
            3 => Stage::Replacing,
            _ => Stage::Sizes,
        }
    }

    fn start(&self, stage: Stage, total: u64) {
        self.stage.store(stage as u8, Relaxed);
        self.done.store(0, Relaxed);
        self.total.store(total, Relaxed);
    }

    /// 0–1 for the current stage.
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Relaxed);
        if total == 0 {
            0.0
        } else {
            (self.done.load(Relaxed) as f64 / total as f64).min(1.0) as f32
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
}

/// A file that may have a twin: one per file sharing its size with another.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub id: NodeId,
    pub path: PathBuf,
}

/// One file of a duplicate group.
#[derive(Clone, Debug)]
pub struct Member {
    pub id: NodeId,
    pub path: PathBuf,
    /// Bytes replacing this copy with a clone would give back.
    pub gain: u64,
}

/// Files with identical contents. `keep` stays as it is; each of `copies`
/// becomes a clone of it.
#[derive(Clone, Debug)]
pub struct Group {
    pub len: u64,
    pub keep: Member,
    pub copies: Vec<Member>,
}

impl Group {
    pub fn gain(&self) -> u64 {
        self.copies.iter().map(|c| c.gain).sum()
    }
}

/// Whether files under `path` can share blocks (and so be turned into clones).
pub fn supported(path: &Path) -> bool {
    sys::supported(path)
}

/// Files that share their size with at least one other, grouped by that
/// size, as [`candidates`] finds them. Holds each folder's path once and the
/// file names in one buffer; the per-file paths are only built by
/// [`Candidates::into_groups`] (or [`find`]), on whichever thread calls it.
#[derive(Clone, Debug, Default)]
pub struct Candidates {
    /// Folder paths, each ending in a separator.
    dirs: Vec<String>,
    names: String,
    /// Folder (index into `dirs`), name (start, length in `names`) and node.
    files: Vec<(u32, u32, u32, NodeId)>,
    /// Where each group ends in `files`.
    ends: Vec<usize>,
}

impl Candidates {
    /// Number of candidate files.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The groups with a full path per file.
    pub fn into_groups(self) -> Vec<Vec<Candidate>> {
        let mut start = 0;
        self.ends
            .iter()
            .map(|&end| {
                let group = self.files[start..end]
                    .iter()
                    .map(|&(dir, name, len, id)| {
                        let (dir, name) = (
                            &self.dirs[dir as usize],
                            &self.names[name as usize..(name + len) as usize],
                        );
                        let mut path = String::with_capacity(dir.len() + name.len());
                        path.push_str(dir);
                        path.push_str(name);
                        Candidate {
                            id,
                            path: PathBuf::from(path),
                        }
                    })
                    .collect();
                start = end;
                group
            })
            .collect()
    }
}

impl From<Candidates> for Vec<Vec<Candidate>> {
    fn from(c: Candidates) -> Self {
        c.into_groups()
    }
}

/// A candidate file: its size, when the walk found it, and its node.
type SizedFile = (u64, u32, NodeId);

/// Files in the tree that share their size with at least one other, grouped
/// by that size. Cheap: no file is touched, and no per-file path is built
/// (a whole disk has millions of candidates). Run it where the tree lives and
/// hand the result to [`find`] on another thread.
pub fn candidates(tree: &Tree, min_size: u64) -> Candidates {
    if !tree.on_disk {
        return Candidates::default();
    }
    // (size, order seen, file): sorting brings files of one size together and
    // keeps them in the order the walk found them.
    let mut files: Vec<SizedFile> = Vec::new();
    let mut stack = vec![tree.root()];
    while let Some(id) = stack.pop() {
        let n = tree.node(id);
        match n.kind {
            // The scanner counts the 2nd+ member of an APFS clone family by its
            // private bytes, so files that are already clones rarely get here.
            NodeKind::File(_) if n.size >= min_size => files.push((n.size, files.len() as u32, id)),
            // Apps and other bundles are signed as a whole and replaced by their
            // updater; files inside them are left as they are.
            NodeKind::Dir if id == tree.root() || !crate::suggest::is_package(n.name) => {
                stack.extend(tree.children(id))
            }
            _ => {}
        }
    }
    files.sort_unstable();
    let groups: Vec<&[SizedFile]> = files
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|g| g.len() > 1)
        .collect();
    // Reading names and folders jumps all over the tree, so it's split over
    // all cores (whole groups per part), and the parts are joined after.
    let total: usize = groups.iter().map(|g| g.len()).sum();
    let threads = if total < 50_000 {
        1
    } else {
        std::thread::available_parallelism().map_or(4, |n| n.get())
    };
    let mut parts: Vec<&[&[SizedFile]]> = Vec::new();
    let (mut from, mut acc) = (0, 0);
    for (i, g) in groups.iter().enumerate() {
        acc += g.len();
        if acc >= total.div_ceil(threads) {
            parts.push(&groups[from..=i]);
            (from, acc) = (i + 1, 0);
        }
    }
    if from < groups.len() {
        parts.push(&groups[from..]);
    }
    let built: Vec<Candidates> = std::thread::scope(|s| {
        let jobs: Vec<_> = parts
            .iter()
            .map(|&part| s.spawn(move || candidate_part(tree, part)))
            .collect();
        jobs.into_iter()
            .map(|j| j.join().expect("candidate worker"))
            .collect()
    });
    let mut out = Candidates::default();
    for p in built {
        let (dirs, names, files) = (
            out.dirs.len() as u32,
            out.names.len() as u32,
            out.files.len(),
        );
        out.dirs.extend(p.dirs);
        out.names.push_str(&p.names);
        out.files.extend(
            p.files
                .iter()
                .map(|&(d, n, l, id)| (d + dirs, n + names, l, id)),
        );
        out.ends.extend(p.ends.iter().map(|&e| e + files));
    }
    out
}

/// Paths and names for some groups of [`candidates`].
fn candidate_part(tree: &Tree, groups: &[&[SizedFile]]) -> Candidates {
    let mut out = Candidates::default();
    let mut dir_of: HashMap<NodeId, u32> = HashMap::new();
    let sep = if tree.root_path.contains('\\') && !tree.root_path.contains('/') {
        '\\'
    } else {
        '/'
    };
    for group in groups {
        for &(_, _, id) in *group {
            let n = tree.node(id);
            let parent = n.parent.expect("a file has a folder");
            // Windows names can't hold '/', but keep `full_path`'s behaviour if one does.
            if sep != '/' && n.name.contains('/') {
                let full = tree.full_path(id);
                let cut = full.len() - n.name.len();
                out.dirs.push(full[..cut].to_string());
                out.files.push((
                    out.dirs.len() as u32 - 1,
                    out.names.len() as u32,
                    n.name.len() as u32,
                    id,
                ));
                out.names.push_str(&full[cut..]);
                continue;
            }
            let dir = *dir_of.entry(parent).or_insert_with(|| {
                let mut path = tree.full_path(parent);
                if !path.ends_with(sep) {
                    path.push(sep);
                }
                out.dirs.push(path);
                out.dirs.len() as u32 - 1
            });
            out.files
                .push((dir, out.names.len() as u32, n.name.len() as u32, id));
            out.names.push_str(n.name);
        }
        out.ends.push(out.files.len());
    }
    out
}

/// Files with identical contents among `groups` (from [`candidates`]), the
/// groups that give back the most first. Empty if cancelled.
pub fn find(
    groups: impl Into<Vec<Vec<Candidate>>>,
    min_size: u64,
    progress: &Progress,
) -> Vec<Group> {
    let groups: Vec<Vec<Candidate>> = groups.into();
    // Stage 1: exact length and identity. Hard links of one file count once.
    let all: Vec<Candidate> = groups.into_iter().flatten().collect();
    progress.start(Stage::Sizes, all.len() as u64);
    let stats = par_map(&all, HEAD_THREADS, progress, |c| {
        progress.done.fetch_add(1, Relaxed);
        sys::stat(&c.path)
    });
    let mut seen = std::collections::HashSet::new();
    let mut keyed = Vec::new();
    for (c, s) in all.into_iter().zip(stats) {
        let Some(Some(s)) = s else { continue };
        if s.len >= min_size && seen.insert((s.dev, s.ino)) {
            keyed.push(((s.dev, s.len, 0u128), c));
        }
    }
    let groups = regroup(keyed);
    if progress.cancelled() {
        return Vec::new();
    }

    // Stage 2: the first 16 KiB.
    let files: Vec<(u64, u64, Candidate)> = groups
        .into_iter()
        .flat_map(|(k, g)| g.into_iter().map(move |c| (k.0, k.1, c)))
        .collect();
    progress.start(
        Stage::Heads,
        files.iter().map(|f| f.1.min(HEAD as u64)).sum(),
    );
    let heads = par_map(&files, HEAD_THREADS, progress, |(_, len, c)| {
        let n = (*len).min(HEAD as u64) as usize;
        let mut buf = vec![0u8; n];
        let ok = File::open(&c.path)
            .and_then(|mut f| f.read_exact(&mut buf))
            .is_ok();
        progress.done.fetch_add(n as u64, Relaxed);
        ok.then(|| xxhash_rust::xxh3::xxh3_128(&buf))
    });
    let keyed = files
        .into_iter()
        .zip(heads)
        .filter_map(|((dev, len, c), h)| Some(((dev, len, h??), c)))
        .collect();
    let groups = regroup(keyed);
    if progress.cancelled() {
        return Vec::new();
    }

    // Stage 3: everything (a file no longer than its head is settled already).
    let files: Vec<((u64, u64, u128), Candidate)> = groups
        .into_iter()
        .flat_map(|(k, g)| g.into_iter().map(move |c| (k, c)))
        .collect();
    progress.start(
        Stage::Contents,
        files
            .iter()
            .map(|(k, _)| if k.1 > HEAD as u64 { k.1 } else { 0 })
            .sum(),
    );
    let hashes = par_map(&files, READ_THREADS, progress, |((_, len, head), c)| {
        if *len <= HEAD as u64 {
            Some(*head)
        } else {
            full_hash(&c.path, progress)
        }
    });
    let keyed = files
        .into_iter()
        .zip(hashes)
        .filter_map(|(((dev, len, _), c), h)| Some(((dev, len, h??), c)))
        .collect();
    let groups = regroup(keyed);
    if progress.cancelled() {
        return Vec::new();
    }

    // What each copy would give back, and which file to keep.
    let mut out: Vec<Group> = groups
        .into_iter()
        .filter_map(|((_, len, _), members)| {
            let sharing: Vec<Sharing> =
                members.iter().map(|c| sys::sharing(&c.path, len)).collect();
            // Keep the file whose clone family is largest, so the fewest copies change.
            let family = |s: &Sharing| {
                s.clone_id.map_or(1, |id| {
                    sharing.iter().filter(|o| o.clone_id == Some(id)).count()
                })
            };
            let keep = (0..members.len()).max_by_key(|&i| {
                (
                    family(&sharing[i]),
                    std::cmp::Reverse(sharing[i].private),
                    std::cmp::Reverse(i),
                )
            })?;
            let mut copies = Vec::new();
            let mut kept = None;
            for (i, (c, s)) in members.into_iter().zip(&sharing).enumerate() {
                if i == keep {
                    kept = Some(Member {
                        id: c.id,
                        path: c.path,
                        gain: 0,
                    });
                } else if s.clone_id.is_none() || s.clone_id != sharing[keep].clone_id {
                    let gain = s.private;
                    if gain > 0 {
                        copies.push(Member {
                            id: c.id,
                            path: c.path,
                            gain,
                        });
                    }
                }
            }
            (!copies.is_empty()).then(|| Group {
                len,
                keep: kept.expect("keep is a member"),
                copies,
            })
        })
        .collect();
    out.sort_by_key(|g| std::cmp::Reverse(g.gain()));
    out
}

/// The result of [`replace`].
#[derive(Debug, Default)]
pub struct Outcome {
    /// Copies now cloned, with the bytes each gave back.
    pub replaced: Vec<(NodeId, u64)>,
    pub failed: Vec<(PathBuf, String)>,
    pub cancelled: bool,
}

impl Outcome {
    pub fn freed(&self) -> u64 {
        self.replaced.iter().map(|r| r.1).sum()
    }
}

/// Replaces every copy in `groups` with a clone of its group's kept file,
/// keeping the copy's own metadata (permissions, owner, dates, extended
/// attributes). A copy whose bytes no longer match is left alone.
pub fn replace(groups: &[Group], progress: &Progress) -> Outcome {
    let jobs: Vec<(&Member, &Member)> = groups
        .iter()
        .flat_map(|g| g.copies.iter().map(move |c| (&g.keep, c)))
        .collect();
    progress.start(Stage::Replacing, jobs.len() as u64);
    let results = par_map(&jobs, 4, progress, |(keep, copy)| {
        let r = sys::replace(&keep.path, &copy.path);
        progress.done.fetch_add(1, Relaxed);
        r
    });
    let mut out = Outcome {
        cancelled: progress.cancelled(),
        ..Outcome::default()
    };
    for ((_, copy), r) in jobs.into_iter().zip(results) {
        match r {
            Some(Ok(())) => out.replaced.push((copy.id, copy.gain)),
            Some(Err(e)) => {
                log::warn!("couldn't clone {}: {e}", copy.path.display());
                out.failed.push((copy.path.clone(), e));
            }
            None => {}
        }
    }
    out
}

/// What a file shares with others on disk.
#[derive(Clone, Copy, Debug)]
struct Sharing {
    /// Bytes only this file holds: what turning it into a clone gives back.
    private: u64,
    /// Files with the same id are clones of each other already (APFS, ReFS).
    clone_id: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct Stat {
    len: u64,
    dev: u64,
    ino: u64,
}

type Key = (u64, u64, u128);

fn regroup(items: Vec<(Key, Candidate)>) -> Vec<(Key, Vec<Candidate>)> {
    let mut map: HashMap<Key, Vec<Candidate>> = HashMap::new();
    for (k, c) in items {
        map.entry(k).or_default().push(c);
    }
    map.into_iter().filter(|(_, g)| g.len() > 1).collect()
}

fn full_hash(path: &Path, progress: &Progress) -> Option<u128> {
    let mut f = File::open(path).ok()?;
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if progress.cancelled() {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            return Some(h.digest128());
        }
        progress.done.fetch_add(n as u64, Relaxed);
        h.update(&buf[..n]);
    }
}

/// Whether two open files hold the same bytes from where they are now.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn same_bytes(a: &mut impl Read, b: &mut impl Read) -> std::io::Result<bool> {
    let (mut x, mut y) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let n = read_full(a, &mut x)?;
        let m = read_full(b, &mut y)?;
        if n != m || x[..n] != y[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn read_full(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// `f` over `items` on `threads` threads, in order. `None` for items skipped
/// after a cancel.
fn par_map<T: Sync, R: Send>(
    items: &[T],
    threads: usize,
    progress: &Progress,
    f: impl Fn(&T) -> R + Sync,
) -> Vec<Option<R>> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<R>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..threads.min(items.len()).max(1) {
            s.spawn(|| {
                background_priority();
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= items.len() || progress.cancelled() {
                        break;
                    }
                    let r = f(&items[i]);
                    out.lock().expect("results")[i] = Some(r);
                }
            });
        }
    });
    out.into_inner().expect("results")
}

/// Rounds up to whole 4 KiB blocks: a file's footprint when the file system
/// can't say what it shares.
fn blocks(len: u64) -> u64 {
    len.div_ceil(4096) * 4096
}

#[cfg(target_os = "macos")]
mod sys {
    //! APFS: `clonefile` to a temporary name beside the copy, give it the
    //! copy's metadata, check the bytes, then rename it over the copy.

    use super::{Sharing, Stat, blocks};
    use std::ffi::{CStr, CString};
    use std::fs::File;
    use std::os::macos::fs::MetadataExt as _;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    // <sys/stat.h>, <sys/clonefile.h>, <copyfile.h>; not all are in `libc`.
    const SF_DATALESS: u32 = 0x4000_0000;
    const NO_TOUCH: u32 =
        libc::UF_IMMUTABLE | libc::SF_IMMUTABLE | libc::UF_APPEND | libc::SF_APPEND;
    const CLONE_NOFOLLOW: u32 = 0x1;
    const CLONE_NOOWNERCOPY: u32 = 0x2;
    /// Files changed this recently may still be open for writing.
    const SETTLED_SECS: i64 = 3600;

    fn c(path: &Path) -> Option<CString> {
        CString::new(path.as_os_str().as_bytes()).ok()
    }

    pub fn supported(path: &Path) -> bool {
        let Some(p) = c(path) else { return false };
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: NUL-terminated path and a zeroed out-struct.
        if unsafe { libc::statfs(p.as_ptr(), &mut st) } != 0 {
            return false;
        }
        // SAFETY: f_fstypename is a NUL-terminated C string.
        let name = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) };
        name.to_bytes() == b"apfs"
    }

    pub fn stat(path: &Path) -> Option<Stat> {
        let m = std::fs::symlink_metadata(path).ok()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        // SAFETY: no arguments.
        let me = unsafe { libc::getuid() };
        let ok = m.file_type().is_file()
            && m.nlink() == 1
            && m.st_flags() & (SF_DATALESS | NO_TOUCH) == 0
            && (me == 0 || m.uid() == me)
            && now - m.mtime() > SETTLED_SECS
            // Cloud folders would upload the "new" file again.
            && !path.to_string_lossy().contains("/Library/Mobile Documents/")
            && !path.to_string_lossy().contains("/Library/CloudStorage/");
        ok.then(|| Stat {
            len: m.len(),
            dev: m.dev(),
            ino: m.ino(),
        })
    }

    pub fn sharing(path: &Path, len: u64) -> Sharing {
        let fallback = Sharing {
            private: std::fs::symlink_metadata(path).map_or(blocks(len), |m| m.blocks() * 512),
            clone_id: None,
        };
        let Some(p) = c(path) else { return fallback };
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
        let opts = (libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW) as libc::c_uint;
        // SAFETY: NUL-terminated path and a buffer of the stated size.
        if unsafe {
            libc::getattrlist(
                p.as_ptr(),
                (&raw mut req).cast(),
                buf.as_mut_ptr().cast(),
                64,
                opts,
            )
        } != 0
        {
            return fallback;
        }
        // Layout: u32 length, attribute_set_t (5 × u32), then the values in bit order.
        let b: &[u8] = bytemuck(&buf);
        let ext = u32::from_ne_bytes(b[20..24].try_into().expect("4 bytes"));
        let wanted = libc::ATTR_CMNEXT_PRIVATESIZE | libc::ATTR_CMNEXT_CLONEID;
        if ext & wanted != wanted {
            return fallback;
        }
        let private = u64::from_ne_bytes(b[24..32].try_into().expect("8 bytes"));
        let id = u64::from_ne_bytes(b[32..40].try_into().expect("8 bytes"));
        Sharing {
            private,
            clone_id: (id != 0).then_some(id),
        }
    }

    fn bytemuck(buf: &[u64; 8]) -> &[u8] {
        // SAFETY: 64 initialized bytes, any bit pattern is a valid u8.
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), 64) }
    }

    pub fn replace(keep: &Path, copy: &Path) -> Result<(), String> {
        let name = copy.file_name().ok_or("no file name")?;
        let tmp = copy.with_file_name(format!(".{}.bytesprawl-clone", name.to_string_lossy()));
        let (src, dst, cp) = (
            c(keep).ok_or("bad path")?,
            c(&tmp).ok_or("bad path")?,
            c(copy).ok_or("bad path")?,
        );
        let _ = std::fs::remove_file(&tmp);
        // SAFETY: NUL-terminated paths.
        if unsafe {
            libc::clonefile(
                src.as_ptr(),
                dst.as_ptr(),
                CLONE_NOFOLLOW | CLONE_NOOWNERCOPY,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let result = finish(&tmp, &dst, copy, &cp);
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    fn finish(tmp: &Path, dst: &CString, copy: &Path, cp: &CString) -> Result<(), String> {
        let before = std::fs::symlink_metadata(copy).map_err(|e| e.to_string())?;
        let same = super::same_bytes(
            &mut File::open(tmp).map_err(|e| e.to_string())?,
            &mut File::open(copy).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        if !same {
            return Err("its contents changed since the scan".into());
        }
        // The clone carries the kept file's extended attributes; the copy's replace them.
        let f = File::open(tmp).map_err(|e| e.to_string())?;
        for xattr in list_xattrs(&f) {
            // SAFETY: valid fd and NUL-terminated name.
            unsafe { libc::fremovexattr(std::os::fd::AsRawFd::as_raw_fd(&f), xattr.as_ptr(), 0) };
        }
        drop(f);
        // ACL, mode, owner, flags, dates and extended attributes.
        // SAFETY: NUL-terminated paths; a null state is allowed.
        if unsafe {
            libc::copyfile(
                cp.as_ptr(),
                dst.as_ptr(),
                std::ptr::null_mut(),
                libc::COPYFILE_METADATA,
            )
        } != 0
        {
            return Err(format!(
                "couldn't copy its metadata: {}",
                std::io::Error::last_os_error()
            ));
        }
        copy_dates(cp, dst);
        let after = std::fs::symlink_metadata(copy).map_err(|e| e.to_string())?;
        if (after.len(), after.mtime(), after.mtime_nsec(), after.ino())
            != (
                before.len(),
                before.mtime(),
                before.mtime_nsec(),
                before.ino(),
            )
        {
            return Err("it changed while being compared".into());
        }
        std::fs::rename(tmp, copy).map_err(|e| e.to_string())
    }

    fn list_xattrs(f: &File) -> Vec<CString> {
        use std::os::fd::AsRawFd;
        let fd = f.as_raw_fd();
        // SAFETY: a null buffer asks for the size.
        let n = unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0, 0) };
        if n <= 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; n as usize];
        // SAFETY: buffer of the stated size.
        let n = unsafe { libc::flistxattr(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n <= 0 {
            return Vec::new();
        }
        buf[..n as usize]
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .filter_map(|s| CString::new(s).ok())
            .collect()
    }

    /// Creation date, date added, and the modification and access dates again
    /// (after the attribute changes above).
    fn copy_dates(from: &CString, to: &CString) {
        let mut req = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS
                | libc::ATTR_CMN_CRTIME
                | libc::ATTR_CMN_MODTIME
                | libc::ATTR_CMN_ACCTIME
                | libc::ATTR_CMN_ADDEDTIME,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        let mut buf = [0u64; 16];
        // SAFETY: NUL-terminated path and a buffer of the stated size.
        if unsafe {
            libc::getattrlist(
                from.as_ptr(),
                (&raw mut req).cast(),
                buf.as_mut_ptr().cast(),
                128,
                libc::FSOPT_NOFOLLOW as libc::c_uint,
            )
        } != 0
        {
            return;
        }
        // SAFETY: 128 initialized bytes.
        let b = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), 128) };
        let returned = u32::from_ne_bytes(b[4..8].try_into().expect("4 bytes"));
        // The values follow the 4-byte length and the 20-byte attribute set,
        // each a 16-byte timespec, in bit order: CRTIME, MODTIME, ACCTIME, ADDEDTIME.
        let values = &b[24..];
        let order = [
            libc::ATTR_CMN_CRTIME,
            libc::ATTR_CMN_MODTIME,
            libc::ATTR_CMN_ACCTIME,
            libc::ATTR_CMN_ADDEDTIME,
        ];
        let mut set = 0;
        let mut out = Vec::new();
        let mut at = 0;
        for bit in order {
            if returned & bit != 0 {
                out.extend_from_slice(&values[at..at + 16]);
                set |= bit;
                at += 16;
            }
        }
        req.commonattr = set;
        // SAFETY: NUL-terminated path; `out` holds one timespec per set bit, in bit order.
        let r = unsafe {
            libc::setattrlist(
                to.as_ptr(),
                (&raw mut req).cast(),
                out.as_mut_ptr().cast(),
                out.len(),
                libc::FSOPT_NOFOLLOW as libc::c_uint,
            )
        };
        if r != 0 && set & libc::ATTR_CMN_ADDEDTIME != 0 {
            // Some volumes refuse the date added; set the rest.
            let without: Vec<u8> = out[..out.len() - 16].to_vec();
            req.commonattr = set & !libc::ATTR_CMN_ADDEDTIME;
            let mut without = without;
            // SAFETY: as above, minus the last value.
            unsafe {
                libc::setattrlist(
                    to.as_ptr(),
                    (&raw mut req).cast(),
                    without.as_mut_ptr().cast(),
                    without.len(),
                    libc::FSOPT_NOFOLLOW as libc::c_uint,
                )
            };
        }
    }
}

#[cfg(target_os = "linux")]
mod sys {
    //! Btrfs, XFS (with reflink) and bcachefs: `FIDEDUPERANGE` asks the kernel
    //! to compare the bytes and share the blocks in place. The copy keeps its
    //! inode and every bit of metadata, and a copy that changed in between is
    //! left alone.

    use super::{Sharing, Stat, blocks};
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    const BCACHEFS_SUPER_MAGIC: i64 = 0xca45_1a4e;
    // _IOWR(0x94, 54, struct file_dedupe_range) and _IOWR('f', 11, struct fiemap).
    const FIDEDUPERANGE: libc::c_ulong = 0xC018_9436;
    const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
    const FIEMAP_EXTENT_LAST: u32 = 0x1;
    const FIEMAP_EXTENT_SHARED: u32 = 0x2000;
    const FILE_DEDUPE_RANGE_DIFFERS: i32 = 1;
    /// Btrfs dedupes at most 16 MiB per call.
    const CHUNK: u64 = 16 << 20;

    // f_type and the magic numbers are i64 on some targets, u32 on others.
    #[allow(clippy::unnecessary_cast)]
    pub fn supported(path: &Path) -> bool {
        let Ok(p) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: NUL-terminated path and a zeroed out-struct.
        if unsafe { libc::statfs(p.as_ptr(), &mut st) } != 0 {
            return false;
        }
        let t = st.f_type as i64;
        t == libc::BTRFS_SUPER_MAGIC as i64
            || t == libc::XFS_SUPER_MAGIC as i64
            || t == BCACHEFS_SUPER_MAGIC
    }

    pub fn stat(path: &Path) -> Option<Stat> {
        let m = std::fs::symlink_metadata(path).ok()?;
        m.file_type().is_file().then(|| Stat {
            len: m.len(),
            dev: m.dev(),
            ino: m.ino(),
        })
    }

    #[repr(C)]
    struct Fiemap {
        start: u64,
        length: u64,
        flags: u32,
        mapped: u32,
        count: u32,
        reserved: u32,
        extents: [Extent; 64],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Extent {
        logical: u64,
        physical: u64,
        length: u64,
        reserved64: [u64; 2],
        flags: u32,
        reserved: [u32; 3],
    }

    /// Bytes in extents nothing else shares (with clones or snapshots).
    pub fn sharing(path: &Path, len: u64) -> Sharing {
        let unknown = Sharing {
            private: blocks(len),
            clone_id: None,
        };
        let Ok(f) = File::open(path) else {
            return unknown;
        };
        let mut private = 0;
        let mut start = 0u64;
        loop {
            // SAFETY: plain integers; all-zero is valid.
            let mut map: Box<Fiemap> = Box::new(unsafe { std::mem::zeroed() });
            map.start = start;
            map.length = u64::MAX - start;
            map.count = 64;
            // SAFETY: valid fd and a fiemap with room for `count` extents.
            if unsafe { libc::ioctl(f.as_raw_fd(), FS_IOC_FIEMAP as _, &mut *map) } != 0 {
                return unknown;
            }
            let extents = &map.extents[..map.mapped as usize];
            for e in extents {
                if e.flags & FIEMAP_EXTENT_SHARED == 0 {
                    private += e.length;
                }
            }
            match extents.last() {
                Some(e) if e.flags & FIEMAP_EXTENT_LAST == 0 => start = e.logical + e.length,
                _ => {
                    return Sharing {
                        private,
                        clone_id: None,
                    };
                }
            }
        }
    }

    #[repr(C)]
    struct DedupeRange {
        src_offset: u64,
        src_length: u64,
        dest_count: u16,
        reserved1: u16,
        reserved2: u32,
        info: [DedupeInfo; 1],
    }

    #[repr(C)]
    struct DedupeInfo {
        dest_fd: i64,
        dest_offset: u64,
        bytes_deduped: u64,
        status: i32,
        reserved: u32,
    }

    pub fn replace(keep: &Path, copy: &Path) -> Result<(), String> {
        let src = File::open(keep).map_err(|e| e.to_string())?;
        let len = src.metadata().map_err(|e| e.to_string())?.len();
        // Read-only works for files the user owns; others need write access.
        let dst = File::open(copy).map_err(|e| e.to_string())?;
        match dedupe(&src, &dst, len) {
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(libc::EPERM | libc::EACCES | libc::EBADF | libc::EINVAL)
                ) =>
            {
                let dst = OpenOptions::new()
                    .write(true)
                    .open(copy)
                    .map_err(|e| e.to_string())?;
                dedupe(&src, &dst, len).map_err(|e| e.to_string())?
            }
            r => r.map_err(|e| e.to_string())?,
        }
        Ok(())
    }

    fn dedupe(src: &File, dst: &File, len: u64) -> std::io::Result<()> {
        if dst.metadata()?.len() != len {
            return Err(std::io::Error::other("its size changed since the scan"));
        }
        let mut at = 0;
        while at < len {
            let mut r = DedupeRange {
                src_offset: at,
                src_length: CHUNK.min(len - at),
                dest_count: 1,
                reserved1: 0,
                reserved2: 0,
                info: [DedupeInfo {
                    dest_fd: dst.as_raw_fd() as i64,
                    dest_offset: at,
                    bytes_deduped: 0,
                    status: 0,
                    reserved: 0,
                }],
            };
            // SAFETY: valid fds and a file_dedupe_range with one destination.
            if unsafe { libc::ioctl(src.as_raw_fd(), FIDEDUPERANGE as _, &mut r) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let info = &r.info[0];
            if info.status == FILE_DEDUPE_RANGE_DIFFERS {
                return Err(std::io::Error::other("its contents changed since the scan"));
            }
            if info.status < 0 {
                return Err(std::io::Error::from_raw_os_error(-info.status));
            }
            if info.bytes_deduped == 0 {
                return Err(std::io::Error::other("the file system shared nothing"));
            }
            at += info.bytes_deduped;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod sys {
    //! ReFS (and Dev Drive): with the copy opened exclusively, compare its
    //! bytes, then point its clusters at the kept file's with
    //! `FSCTL_DUPLICATE_EXTENTS_TO_FILE`. The copy keeps its file id and
    //! attributes; its dates are put back afterwards. NTFS can't do this.

    use super::{Sharing, Stat, blocks};
    use std::fs::{File, OpenOptions};
    use std::io::{Seek, SeekFrom};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, GetLastError, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_OFFLINE,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FILE_FLAG_BACKUP_SEMANTICS,
        GetDiskFreeSpaceW, GetVolumeInformationByHandleW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DUPLICATE_EXTENTS_DATA, FSCTL_DUPLICATE_EXTENTS_TO_FILE, FSCTL_GET_RETRIEVAL_POINTERS,
    };

    /// From winnt.h (`Win32_System_SystemServices` isn't otherwise needed).
    const FILE_SUPPORTS_BLOCK_REFCOUNTING: u32 = 0x0800_0000;
    const SKIP: u32 = FILE_ATTRIBUTE_COMPRESSED
        | FILE_ATTRIBUTE_ENCRYPTED
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_SPARSE_FILE;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_READ: u32 = 0x1;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn supported(path: &Path) -> bool {
        let Ok(dir) = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        else {
            return false;
        };
        let mut flags = 0u32;
        // SAFETY: valid handle; null buffers with zero sizes are allowed.
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                dir.as_raw_handle() as HANDLE,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            )
        };
        ok != 0 && flags & FILE_SUPPORTS_BLOCK_REFCOUNTING != 0
    }

    pub fn stat(path: &Path) -> Option<Stat> {
        let m = std::fs::symlink_metadata(path).ok()?;
        // Hard links were counted once by the scan; one volume per scan.
        (m.file_type().is_file() && m.file_attributes() & SKIP == 0).then(|| Stat {
            len: m.len(),
            dev: 0,
            ino: hash_path(path),
        })
    }

    fn hash_path(path: &Path) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        path.to_string_lossy().to_lowercase().hash(&mut h);
        h.finish()
    }

    /// Two files whose clusters are the very same already share everything;
    /// the first cluster stands in for the file as its "clone id".
    pub fn sharing(path: &Path, len: u64) -> Sharing {
        let unknown = Sharing {
            private: blocks(len),
            clone_id: None,
        };
        let Ok(f) = File::open(path) else {
            return unknown;
        };
        let start = 0i64;
        let mut buf = [0i64; 8];
        let mut got = 0u32;
        // SAFETY: valid handle; in: STARTING_VCN_INPUT_BUFFER (one i64), out: buffer of the stated size.
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle() as HANDLE,
                FSCTL_GET_RETRIEVAL_POINTERS,
                (&raw const start).cast(),
                8,
                buf.as_mut_ptr().cast(),
                64,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        // RETRIEVAL_POINTERS_BUFFER: ExtentCount (u32, padded), StartingVcn, then {NextVcn, Lcn} pairs.
        let more = ok == 0 && unsafe { GetLastError() } == ERROR_MORE_DATA;
        if (ok != 0 || more) && got >= 32 && buf[0] as u32 > 0 {
            return Sharing {
                private: blocks(len),
                clone_id: Some(buf[3] as u64),
            };
        }
        unknown
    }

    pub fn replace(keep: &Path, copy: &Path) -> Result<(), String> {
        let err = |e: std::io::Error| e.to_string();
        let mut src = OpenOptions::new()
            .access_mode(GENERIC_READ)
            .share_mode(FILE_SHARE_READ)
            .open(keep)
            .map_err(err)?;
        // Nobody else may have the copy open while it changes.
        let mut dst = OpenOptions::new()
            .access_mode(GENERIC_READ | GENERIC_WRITE)
            .share_mode(0)
            .open(copy)
            .map_err(err)?;
        let meta = dst.metadata().map_err(err)?;
        let len = meta.len();
        if src.metadata().map_err(err)?.len() != len {
            return Err("its size changed since the scan".into());
        }
        if !super::same_bytes(&mut src, &mut dst).map_err(err)? {
            return Err("its contents changed since the scan".into());
        }
        src.seek(SeekFrom::Start(0)).map_err(err)?;
        let cluster = cluster_size(copy).ok_or("couldn't read the volume's cluster size")?;
        // Whole clusters: the last one runs past the end of both files, which ReFS allows.
        let total = len.div_ceil(cluster) * cluster;
        let mut at = 0u64;
        while at < total {
            let n = (total - at).min(1 << 30);
            let data = DUPLICATE_EXTENTS_DATA {
                FileHandle: src.as_raw_handle() as HANDLE,
                SourceFileOffset: at as i64,
                TargetFileOffset: at as i64,
                ByteCount: n as i64,
            };
            let mut got = 0u32;
            // SAFETY: valid handles and a DUPLICATE_EXTENTS_DATA input.
            let ok = unsafe {
                DeviceIoControl(
                    dst.as_raw_handle() as HANDLE,
                    FSCTL_DUPLICATE_EXTENTS_TO_FILE,
                    (&raw const data).cast(),
                    size_of::<DUPLICATE_EXTENTS_DATA>() as u32,
                    std::ptr::null_mut(),
                    0,
                    &mut got,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            at += n;
        }
        // Cloning counts as a write; put the dates back.
        let mut times = std::fs::FileTimes::new();
        if let Ok(t) = meta.modified() {
            times = times.set_modified(t);
        }
        if let Ok(t) = meta.accessed() {
            times = times.set_accessed(t);
        }
        if let Ok(t) = meta.created() {
            times = times.set_created(t);
        }
        let _ = dst.set_times(times);
        Ok(())
    }

    fn cluster_size(path: &Path) -> Option<u64> {
        let mut root = [0u16; 1024];
        // SAFETY: NUL-terminated path and a buffer of the stated length.
        if unsafe { GetVolumePathNameW(wide(path).as_ptr(), root.as_mut_ptr(), root.len() as u32) }
            == 0
        {
            return None;
        }
        let (mut spc, mut bps, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
        // SAFETY: NUL-terminated root path and out-pointers.
        if unsafe { GetDiskFreeSpaceW(root.as_ptr(), &mut spc, &mut bps, &mut free, &mut total) }
            == 0
        {
            return None;
        }
        Some(spc as u64 * bps as u64).filter(|&c| c > 0)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod sys {
    use super::{Sharing, Stat};
    use std::path::Path;

    pub fn supported(_: &Path) -> bool {
        false
    }
    pub fn stat(_: &Path) -> Option<Stat> {
        None
    }
    pub fn sharing(_: &Path, len: u64) -> Sharing {
        Sharing {
            private: super::blocks(len),
            clone_id: None,
        }
    }
    pub fn replace(_: &Path, _: &Path) -> Result<(), String> {
        Err("not supported here".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Progress as ScanProgress, ScanOptions, scan};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sprawl-dupes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn candidates_match_grouping_every_file_by_size() {
        let mut b = crate::TreeBuilder::new("r", "/r", true);
        for i in 0..90_000u64 {
            let dir = if i % 9 == 0 {
                "Tool.app/Contents".to_string()
            } else {
                format!("d{}/e{}", i % 13, i % 4)
            };
            b.add_path(
                &format!("{dir}/f{i}"),
                MIN_SIZE - 4096 + 4096 * (i % 300),
                None,
            );
        }
        let tree = b.finish();
        // The old way: a map of sizes, one path at a time.
        let mut by_size: HashMap<u64, Vec<NodeId>> = HashMap::new();
        let mut stack = vec![tree.root()];
        while let Some(id) = stack.pop() {
            let n = tree.node(id);
            match n.kind {
                NodeKind::File(_) if n.size >= MIN_SIZE => {
                    by_size.entry(n.size).or_default().push(id)
                }
                NodeKind::Dir if id == tree.root() || !crate::suggest::is_package(n.name) => {
                    stack.extend(tree.children(id))
                }
                _ => {}
            }
        }
        let mut want: Vec<Vec<(NodeId, String)>> = by_size
            .into_values()
            .filter(|g| g.len() > 1)
            .map(|g| g.into_iter().map(|id| (id, tree.full_path(id))).collect())
            .collect();
        let c = candidates(&tree, MIN_SIZE);
        let mut got: Vec<Vec<(NodeId, String)>> = c
            .into_groups()
            .into_iter()
            .map(|g| {
                g.into_iter()
                    .map(|m| (m.id, m.path.to_string_lossy().into_owned()))
                    .collect()
            })
            .collect();
        want.sort();
        got.sort();
        assert!(!want.is_empty());
        assert!(
            want == got,
            "same groups, same order within each, same paths"
        );
    }

    /// macOS leaves files changed in the last hour alone.
    fn write_old(path: &Path, data: &[u8]) {
        std::fs::write(path, data).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(5 * 86_400);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    fn bytes(seed: u8, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| {
                (i as u32)
                    .wrapping_mul(2_654_435_761)
                    .wrapping_add(seed as u32) as u8
                    ^ (i >> 12) as u8
            })
            .collect()
    }

    #[test]
    fn finds_identical_files_only() {
        let dir = temp_dir("find");
        let a = bytes(1, 300_000);
        let mut tail = a.clone();
        *tail.last_mut().unwrap() ^= 1; // same size and head, different end
        let mut head = a.clone();
        head[0] ^= 1; // same size, different head
        std::fs::create_dir(dir.join("sub")).unwrap();
        // A copy inside an app bundle stays out of it.
        std::fs::create_dir_all(dir.join("Tool.app/Contents")).unwrap();
        for (name, data) in [
            ("a1", &a),
            ("sub/a2", &a),
            ("a3", &a),
            ("tail", &tail),
            ("head", &head),
            ("Tool.app/Contents/a4", &a),
        ] {
            write_old(&dir.join(name), data);
        }
        // Small twins are ignored; a hard link isn't a copy.
        std::fs::write(dir.join("small1"), bytes(2, 1000)).unwrap();
        std::fs::write(dir.join("small2"), bytes(2, 1000)).unwrap();
        let b = bytes(3, 100_000);
        write_old(&dir.join("b"), &b);
        std::fs::hard_link(dir.join("b"), dir.join("b-link")).unwrap();

        let tree = scan(&ScanOptions::folder(&dir), &ScanProgress::default()).unwrap();
        let groups = find(candidates(&tree, MIN_SIZE), MIN_SIZE, &Progress::default());
        assert_eq!(groups.len(), 1, "{groups:#?}");
        let g = &groups[0];
        assert_eq!(g.len, 300_000);
        let mut names: Vec<String> = std::iter::once(&g.keep)
            .chain(&g.copies)
            .map(|m| m.path.file_name().unwrap().to_string_lossy().into())
            .collect();
        names.sort();
        assert_eq!(names, ["a1", "a2", "a3"]);
        assert_eq!(g.copies.len(), 2);
        assert!(g.gain() >= 2 * 300_000, "gain {}", g.gain());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_found_in_a_virtual_tree() {
        assert!(candidates(&crate::demo::sample_disk(), MIN_SIZE).is_empty());
    }

    /// Needs a copy-on-write file system: set `BYTESPRAWL_COW_DIR` to a folder
    /// on one (Btrfs, XFS with reflink, APFS, ReFS) to run it.
    #[test]
    fn replaces_copies_with_clones() {
        let Some(base) = std::env::var_os("BYTESPRAWL_COW_DIR").map(PathBuf::from) else {
            eprintln!("skipped: BYTESPRAWL_COW_DIR isn't set");
            return;
        };
        assert!(
            supported(&base),
            "{} isn't on a copy-on-write file system",
            base.display()
        );
        let dir = base.join(format!("sprawl-dupes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data = bytes(7, 5_000_000);
        std::fs::write(dir.join("one"), &data).unwrap();
        std::fs::write(dir.join("two"), &data).unwrap();
        std::fs::write(dir.join("three"), &data).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("two"), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(5 * 86_400);
        for name in ["one", "two", "three"] {
            File::options()
                .write(true)
                .open(dir.join(name))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        let tree = scan(&ScanOptions::folder(&dir), &ScanProgress::default()).unwrap();
        let groups = find(candidates(&tree, MIN_SIZE), MIN_SIZE, &Progress::default());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].copies.len(), 2);
        let out = replace(&groups, &Progress::default());
        assert!(out.failed.is_empty(), "{:?}", out.failed);
        assert_eq!(out.replaced.len(), 2);
        for name in ["one", "two", "three"] {
            let p = dir.join(name);
            assert_eq!(std::fs::read(&p).unwrap(), data, "{name}");
            let m = std::fs::metadata(&p).unwrap();
            assert_eq!(m.modified().unwrap(), old, "{name} keeps its date");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir.join("two"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        // A second look finds nothing left to give back.
        let tree = scan(&ScanOptions::folder(&dir), &ScanProgress::default()).unwrap();
        let again = find(candidates(&tree, MIN_SIZE), MIN_SIZE, &Progress::default());
        assert!(again.is_empty(), "{again:#?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
