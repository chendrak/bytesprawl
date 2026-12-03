//! Scan results kept on disk, so a disk or folder reopens without rescanning.
//! One file per scanned path, newest
//! [`KEEP`] kept.

use sprawl_core::Tree;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"BSSAVED1";
/// Saved scans kept; older ones are deleted. A home folder of 3.3 M files
/// takes ~230 MB, a whole disk about twice that.
pub const KEEP: usize = 4;
const NONE: u64 = u64::MAX;

/// What a saved scan holds, read without loading the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedMeta {
    /// The scanned disk or folder.
    pub path: String,
    /// Seconds since the Unix epoch.
    pub scanned_at: i64,
    pub size: u64,
    /// Disk capacity, for a whole-disk scan.
    pub capacity: Option<u64>,
    /// Free and free-including-purgeable bytes at scan time.
    pub free: Option<(u64, u64)>,
    pub file: PathBuf,
}

/// The folder Bytesprawl keeps scans in: %LOCALAPPDATA% on Windows (these
/// files are big and shouldn't roam with the profile), otherwise next to the
/// settings.
pub fn default_dir() -> Option<PathBuf> {
    crate::platform::local_data_dir()
        .or_else(crate::platform::settings_dir)
        .map(|d| d.join("scans"))
}

/// The form two scanned paths are compared in. Windows paths ignore case and
/// a trailing backslash ("C:\Users\Me\" is "c:\users\me"); drive roots keep theirs.
pub fn path_key(path: &str) -> String {
    if !cfg!(windows) {
        return path.to_string();
    }
    let lower = path.to_lowercase();
    let trimmed = lower.trim_end_matches(['\\', '/']);
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

/// Whether two scanned paths are the same disk or folder.
pub fn same_path(a: &str, b: &str) -> bool {
    path_key(a) == path_key(b)
}

pub fn file_for(dir: &Path, root_path: &str) -> PathBuf {
    // FNV-1a: a stable name per scanned path.
    let hash = path_key(root_path)
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
        });
    dir.join(format!("{hash:016x}.sprawl"))
}

/// A scan serialized for [`save`]. Done on the caller's thread (it reads the
/// tree); writing the file can then happen anywhere.
pub fn encode(
    tree: &Tree,
    scanned_at: i64,
    capacity: Option<u64>,
    free: Option<(u64, u64)>,
) -> Vec<u8> {
    // Rescans and deletions leave detached nodes behind; don't save them.
    let compacted;
    let body = if tree.attached_len() < tree.len() * 9 / 10 {
        compacted = tree.compacted();
        &compacted
    } else {
        tree
    };
    let mut b = Vec::with_capacity(64 + tree.root_path.len() + body.bytes_len());
    b.extend_from_slice(MAGIC);
    b.extend_from_slice(&scanned_at.to_le_bytes());
    b.extend_from_slice(&tree.node(tree.root()).size.to_le_bytes());
    b.extend_from_slice(&capacity.unwrap_or(NONE).to_le_bytes());
    let (f0, f1) = free.unwrap_or((NONE, NONE));
    b.extend_from_slice(&f0.to_le_bytes());
    b.extend_from_slice(&f1.to_le_bytes());
    b.extend_from_slice(&(tree.root_path.len() as u32).to_le_bytes());
    b.extend_from_slice(tree.root_path.as_bytes());
    body.write_bytes(&mut b);
    b
}

/// Writes an encoded scan for `root_path` (atomically: temp file, then
/// rename) and deletes the oldest saved scans beyond [`KEEP`].
pub fn save(dir: &Path, root_path: &str, bytes: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let file = file_for(dir, root_path);
    let tmp = file.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, &file)?;
    let mut all = list(dir);
    all.sort_by_key(|m| std::cmp::Reverse(m.scanned_at));
    for old in all.iter().skip(KEEP) {
        let _ = fs::remove_file(&old.file);
    }
    Ok(())
}

/// File work for saved scans, done in order on one background thread: a
/// save queued before a "keep as previous" or a newer save of the same path
/// always lands first. Failures are logged, never shown.
enum Job {
    Save {
        dir: PathBuf,
        root_path: String,
        bytes: Vec<u8>,
    },
    KeepAsPrevious {
        dir: PathBuf,
        meta: SavedMeta,
    },
    Forget {
        dir: PathBuf,
        root_path: String,
    },
    Flush(std::sync::mpsc::Sender<()>),
}

fn writer() -> &'static std::sync::mpsc::Sender<Job> {
    static WRITER: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    WRITER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("bytesprawl-saved-scans".into())
            .spawn(move || {
                for job in rx {
                    match job {
                        Job::Save {
                            dir,
                            root_path,
                            bytes,
                        } => {
                            let t = std::time::Instant::now();
                            match save(&dir, &root_path, &bytes) {
                                Ok(()) => log::info!(
                                    "saved the scan of {root_path} ({} MB, {:.1}s)",
                                    bytes.len() >> 20,
                                    t.elapsed().as_secs_f64()
                                ),
                                Err(e) => log::warn!("couldn't save the scan of {root_path}: {e}"),
                            }
                        }
                        Job::KeepAsPrevious { dir, meta } => keep_as_previous(&dir, &meta),
                        Job::Forget { dir, root_path } => forget(&dir, &root_path),
                        Job::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })
            .expect("spawn saved-scan writer");
        tx
    })
}

/// Saves in the background, after any file work queued before it.
pub fn queue_save(dir: PathBuf, root_path: String, bytes: Vec<u8>) {
    let _ = writer().send(Job::Save {
        dir,
        root_path,
        bytes,
    });
}

pub fn queue_keep_as_previous(dir: PathBuf, meta: SavedMeta) {
    let _ = writer().send(Job::KeepAsPrevious { dir, meta });
}

pub fn queue_forget(dir: PathBuf, root_path: String) {
    let _ = writer().send(Job::Forget { dir, root_path });
}

/// Waits until everything queued so far is on disk.
pub fn flush() {
    let (tx, rx) = std::sync::mpsc::channel();
    if writer().send(Job::Flush(tx)).is_ok() {
        let _ = rx.recv();
    }
}

/// Every saved scan in `dir`, newest first, read from the file headers only.
pub fn list(dir: &Path) -> Vec<SavedMeta> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<SavedMeta> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "sprawl"))
        .filter_map(|p| read_meta(&p))
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse(m.scanned_at));
    out
}

/// A saved scan's header, without the tree.
pub fn read_meta(file: &Path) -> Option<SavedMeta> {
    let mut head = Vec::with_capacity(4096);
    fs::File::open(file)
        .ok()?
        .take(4096)
        .read_to_end(&mut head)
        .ok()?;
    header(&head, file.to_path_buf()).map(|(m, _)| m)
}

/// Where the scan a fresh scan replaced is kept, for "what changed". Only
/// one: the newest replaced scan.
pub fn previous_file(dir: &Path) -> PathBuf {
    dir.join("previous.prev")
}

/// Keeps `meta`'s scan as the previous one before a fresh scan replaces it.
pub fn keep_as_previous(dir: &Path, meta: &SavedMeta) {
    if let Err(e) = fs::rename(&meta.file, previous_file(dir)) {
        log::warn!("couldn't keep the previous scan of {}: {e}", meta.path);
    }
}

/// The saved scan for `root_path`, if there is one.
#[cfg(test)]
pub fn find(dir: &Path, root_path: &str) -> Option<SavedMeta> {
    let file = file_for(dir, root_path);
    list(dir)
        .into_iter()
        .find(|m| m.file == file && same_path(&m.path, root_path))
}

/// Bytes the saved scans (and the previous one) take on disk.
pub fn disk_usage(dir: &Path) -> u64 {
    let previous = fs::metadata(previous_file(dir)).map_or(0, |m| m.len());
    list(dir)
        .iter()
        .filter_map(|m| fs::metadata(&m.file).ok())
        .map(|m| m.len())
        .sum::<u64>()
        + previous
}

/// Deletes every saved scan, the previous one included.
pub fn forget_all(dir: &Path) {
    for m in list(dir) {
        let _ = fs::remove_file(&m.file);
    }
    let _ = fs::remove_file(previous_file(dir));
}

pub fn forget(dir: &Path, root_path: &str) {
    let _ = fs::remove_file(file_for(dir, root_path));
}

/// Reads a saved scan in full.
pub fn load(file: &Path) -> Result<(Tree, SavedMeta), String> {
    let bytes = fs::read(file).map_err(|e| e.to_string())?;
    let (meta, at) = header(&bytes, file.to_path_buf()).ok_or("not a saved Bytesprawl scan")?;
    let tree = Tree::from_bytes(&bytes[at..])?;
    if !same_path(&tree.root_path, &meta.path) {
        return Err("the saved scan doesn't match its header".into());
    }
    Ok((tree, meta))
}

/// Parses the header; returns it and where the tree starts.
fn header(b: &[u8], file: PathBuf) -> Option<(SavedMeta, usize)> {
    let u64_at = |at: usize| Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?));
    if b.get(..8)? != MAGIC {
        return None;
    }
    let scanned_at = u64_at(8)? as i64;
    let size = u64_at(16)?;
    let capacity = u64_at(24)?;
    let (f0, f1) = (u64_at(32)?, u64_at(40)?);
    let len = u32::from_le_bytes(b.get(48..52)?.try_into().ok()?) as usize;
    let path = std::str::from_utf8(b.get(52..52 + len)?).ok()?.to_string();
    let meta = SavedMeta {
        path,
        scanned_at,
        size,
        capacity: (capacity != NONE).then_some(capacity),
        free: (f0 != NONE).then_some((f0, f1)),
        file,
    };
    Some((meta, 52 + len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sprawl_core::TreeBuilder;

    fn tree(root: &str, size: u64) -> Tree {
        let mut b = TreeBuilder::new("r", root, true);
        b.add_path("a/file.bin", size, Some(5));
        b.finish()
    }

    #[test]
    fn saves_lists_loads_and_prunes() {
        let dir = std::env::temp_dir().join(format!("bytesprawl-saved-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let t = tree("/Volumes/Data", 1234);
        save(
            &dir,
            "/Volumes/Data",
            &encode(&t, 100, Some(9_000), Some((10, 20))),
        )
        .unwrap();
        let m = find(&dir, "/Volumes/Data").expect("saved");
        assert_eq!(
            (m.scanned_at, m.size, m.capacity, m.free),
            (100, 1234, Some(9_000), Some((10, 20)))
        );
        let (back, meta) = load(&m.file).unwrap();
        assert_eq!(meta, m);
        assert_eq!(back.node(back.root()).size, 1234);

        // Saving the same path again replaces it; older scans beyond KEEP go.
        save(
            &dir,
            "/Volumes/Data",
            &encode(&tree("/Volumes/Data", 99), 200, None, None),
        )
        .unwrap();
        assert_eq!(find(&dir, "/Volumes/Data").unwrap().size, 99);
        for i in 0..KEEP + 3 {
            let p = format!("/f{i}");
            save(&dir, &p, &encode(&tree(&p, 1), 300 + i as i64, None, None)).unwrap();
        }
        let all = list(&dir);
        assert_eq!(all.len(), KEEP);
        assert_eq!(all[0].path, format!("/f{}", KEEP + 2), "newest first");
        assert!(find(&dir, "/Volumes/Data").is_none(), "oldest pruned");

        forget(&dir, &all[0].path);
        assert_eq!(list(&dir).len(), KEEP - 1);
        fs::write(dir.join("junk.sprawl"), b"nope").unwrap();
        assert_eq!(list(&dir).len(), KEEP - 1, "foreign files are ignored");
        assert!(load(&dir.join("junk.sprawl")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn queued_file_work_lands_in_order() {
        let dir =
            std::env::temp_dir().join(format!("bytesprawl-saved-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = "/Volumes/Data";
        // An old report saved on close, then a fresh scan of the same path.
        queue_save(
            dir.clone(),
            path.into(),
            encode(&tree(path, 1), 100, None, None),
        );
        let old = SavedMeta {
            path: path.into(),
            scanned_at: 100,
            size: 1,
            capacity: None,
            free: None,
            file: file_for(&dir, path),
        };
        queue_keep_as_previous(dir.clone(), old);
        queue_save(
            dir.clone(),
            path.into(),
            encode(&tree(path, 2), 200, None, None),
        );
        flush();
        assert_eq!(
            find(&dir, path).map(|m| m.scanned_at),
            Some(200),
            "the newest save wins"
        );
        assert_eq!(
            read_meta(&previous_file(&dir)).map(|m| m.scanned_at),
            Some(100),
            "the old one is the previous scan"
        );
        queue_forget(dir.clone(), path.into());
        flush();
        assert!(find(&dir, path).is_none());
        assert!(disk_usage(&dir) > 0, "the previous scan is still there");
        forget_all(&dir);
        assert_eq!(disk_usage(&dir), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn path_keys() {
        assert_eq!(
            path_key("/Users/me"),
            if cfg!(windows) {
                "/users/me"
            } else {
                "/Users/me"
            }
        );
        if cfg!(windows) {
            assert!(same_path("C:\\Users\\Stefan", "c:\\users\\stefan\\"));
            assert_eq!(path_key("C:\\"), "c:\\");
            assert_eq!(path_key("D:"), "d:\\");
        } else {
            assert!(
                !same_path("/Users/me", "/users/me"),
                "case matters outside Windows"
            );
        }
    }
}
