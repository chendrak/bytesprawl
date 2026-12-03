//! Desktop integrations: disk list, background scanning, Trash, file dialogs.

use super::{DiskInfo, ScanSnapshot};
use sprawl_core::Tree;
use sprawl_core::scan::{self, FastScan, Progress, ScanError, ScanOptions};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

pub fn list_disks() -> Vec<DiskInfo> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let mut out: Vec<DiskInfo> = disks
        .iter()
        .filter_map(|d| {
            let mount = d.mount_point().to_string_lossy().into_owned();
            // Skip pseudo and duplicate system mounts nobody wants to scan.
            let hidden = [
                "/System/Volumes",
                "/private/var/vm",
                "/dev",
                "/boot/efi",
                "/snap/",
            ]
            .iter()
            .any(|p| mount.starts_with(p))
                || d.total_space() == 0;
            if hidden {
                return None;
            }
            let name = match d.name().to_string_lossy().into_owned() {
                n if n.is_empty() || n.starts_with("/dev/") => {
                    if mount == "/" {
                        "System disk".to_string()
                    } else {
                        mount
                            .rsplit(['/', '\\'])
                            .find(|s| !s.is_empty())
                            .unwrap_or(&mount)
                            .to_string()
                    }
                }
                n => n,
            };
            let kind = match d.kind() {
                sysinfo::DiskKind::SSD => "SSD",
                sysinfo::DiskKind::HDD => "HDD",
                _ => "Disk",
            };
            Some(DiskInfo {
                name,
                mount,
                total: d.total_space(),
                available: d.available_space(),
                removable: d.is_removable(),
                kind: kind.into(),
                free: sprawl_core::scan::volume_free(d.mount_point()),
            })
        })
        .collect();
    // The system drive first ("/" or %SystemDrive%), then fixed before removable.
    let system = std::env::var("SystemDrive")
        .map(|d| format!("{d}\\"))
        .unwrap_or_else(|_| "/".into());
    out.sort_by_key(|d| {
        (
            !d.mount.eq_ignore_ascii_case(&system),
            d.removable,
            d.mount.len(),
            d.mount.clone(),
        )
    });
    out.dedup_by(|a, b| a.mount == b.mount);
    out
}

pub struct ScanJob {
    progress: Arc<Progress>,
    /// Set when the result is waiting in `rx`.
    done: Arc<std::sync::atomic::AtomicBool>,
    rx: Receiver<Result<Tree, ScanError>>,
    pub label: String,
    pub expected: Option<u64>,
    /// Runs in another (elevated) process, so there's no live progress.
    pub elevated: bool,
}

impl ScanJob {
    pub fn start(opts: ScanOptions, label: String) -> Self {
        let progress = Arc::new(Progress::default());
        let (tx, rx) = channel();
        let p = progress.clone();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d = done.clone();
        let expected = opts.expected_used;
        std::thread::Builder::new()
            .name("bytesprawl-scan".into())
            .spawn(move || {
                let r = scan::scan(&opts, &p);
                d.store(true, Relaxed);
                let _ = tx.send(r);
            })
            .expect("spawn scan thread");
        Self {
            progress,
            done,
            rx,
            label,
            expected,
            elevated: false,
        }
    }

    /// A scan done by another process; `run` returns its result.
    /// `run` gets the progress to fill in from what the other process reports.
    fn external(
        label: String,
        expected: Option<u64>,
        run: impl FnOnce(&Progress) -> Result<Tree, ScanError> + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        let progress = Arc::new(Progress::default());
        let p = progress.clone();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d = done.clone();
        std::thread::Builder::new()
            .name("bytesprawl-elevated-scan".into())
            .spawn(move || {
                let r = run(&p);
                d.store(true, Relaxed);
                let _ = tx.send(r);
            })
            .expect("spawn scan thread");
        Self {
            progress,
            done,
            rx,
            label,
            expected,
            elevated: true,
        }
    }

    /// The scan has finished; `poll` returns its result.
    pub fn is_done(&self) -> bool {
        self.done.load(Relaxed)
    }

    pub fn snapshot(&self) -> ScanSnapshot {
        ScanSnapshot {
            files: self.progress.files.load(Relaxed),
            dirs: self.progress.dirs.load(Relaxed),
            bytes: self.progress.bytes.load(Relaxed),
            building: self.progress.building.load(Relaxed),
            table: self
                .progress
                .reading_table
                .load(Relaxed)
                .then(|| self.progress.table_read.load(Relaxed).min(1000) as f32 / 1000.0),
        }
    }

    /// A scan that never finishes, showing `fill`'s counts (screenshots and tests).
    #[doc(hidden)]
    pub fn frozen(label: String, expected: Option<u64>, fill: impl FnOnce(&Progress)) -> Self {
        let progress = Arc::new(Progress::default());
        fill(&progress);
        let (tx, rx) = channel();
        // Kept open, so `poll` keeps saying "still running".
        std::mem::forget(tx);
        Self {
            progress,
            done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            rx,
            label,
            expected,
            elevated: false,
        }
    }

    pub fn cancel(&self) {
        self.progress.cancel.store(true, Relaxed);
    }

    /// `Some` once the scan finished; `Err` carries a user-facing message.
    pub fn poll(&self) -> Option<Result<Tree, String>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r.map_err(|e| e.to_string())),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("the scanner stopped unexpectedly".into())),
        }
    }
}

pub fn scan_disk(disk: &DiskInfo) -> ScanJob {
    let used = disk.total.saturating_sub(disk.available);
    let mut opts = ScanOptions::volume(&disk.mount, used).labeled(&disk.name);
    // "Available" includes space the OS frees on demand; strictly free doesn't.
    opts.purgeable = disk.free.map(|f| disk.available.saturating_sub(f));
    ScanJob::start(opts, disk.name.clone())
}

pub fn scan_folder(path: PathBuf) -> ScanJob {
    let label = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    ScanJob::start(ScanOptions::folder(path), label)
}

pub fn pick_folder(start: Option<&std::path::Path>) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().set_title("Choose a folder to scan");
    match start.filter(|p| p.is_dir()) {
        Some(dir) => dialog.set_directory(dir),
        None => dialog,
    }
    .pick_folder()
}

/// True for NTFS drives while Bytesprawl isn't elevated: an elevated scan reads
/// the drive's file table directly, which is much faster than walking it.
pub fn faster_as_admin(path: &str) -> bool {
    scan::fast_scan(std::path::Path::new(path)) == FastScan::NeedsAdmin
}

/// Starts Bytesprawl again with administrator rights (Windows asks first);
/// the caller closes this instance once that worked.
#[cfg(windows)]
pub fn restart_as_admin() -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let args: Vec<String> = std::env::args()
        .skip(1)
        .map(|a| format!("\"{a}\""))
        .collect();
    let (verb, file, params) = (
        wide("runas".as_ref()),
        wide(exe.as_os_str()),
        wide(args.join(" ").as_ref()),
    );
    let dir = std::env::current_dir()
        .map(|d| wide(d.as_os_str()))
        .unwrap_or_else(|_| vec![0]);
    // SAFETY: NUL-terminated strings that outlive the call; no owner window.
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            dir.as_ptr(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean success; declining the prompt is an error too.
    if r as isize > 32 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(not(windows))]
pub fn restart_as_admin() -> Result<(), String> {
    Err("not available on this system".into())
}

/// The folder settings are kept in, where eframe kept the egui app's (so they stay put):
/// `~/Library/Application Support/Bytesprawl` on macOS, `%APPDATA%\Bytesprawl\data` on
/// Windows, `$XDG_DATA_HOME/bytesprawl` (else `~/.local/share/bytesprawl`) elsewhere.
pub fn settings_dir() -> Option<std::path::PathBuf> {
    use std::env::{home_dir, var_os};
    use std::path::PathBuf;
    if cfg!(windows) {
        var_os("APPDATA").map(|d| PathBuf::from(d).join("Bytesprawl").join("data"))
    } else if cfg!(target_os = "macos") {
        home_dir().map(|h| h.join("Library/Application Support/Bytesprawl"))
    } else {
        var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home_dir().map(|h| h.join(".local/share")))
            .map(|d| d.join("bytesprawl"))
    }
}

/// Where large, machine-local data (saved scans) belongs, when the platform
/// separates it from settings: `%LOCALAPPDATA%\Bytesprawl` on Windows, so it
/// isn't copied around with a roaming profile. `None` elsewhere.
pub fn local_data_dir() -> Option<std::path::PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Bytesprawl"))
    } else {
        None
    }
}

/// What the OS calls the place deleted files go.
pub const TRASH: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};

/// Moves files to the OS Trash / Recycle Bin, so mistakes can be undone there.
/// On failure some items may have moved already; the error is a short,
/// readable reason.
pub fn move_to_trash(paths: &[String]) -> Result<(), String> {
    #[cfg(windows)]
    for p in paths {
        has_recycle_bin(p)?;
    }
    #[cfg(target_os = "linux")]
    linux_trash::check(paths)?;
    trash::delete_all(paths).map_err(|e| trash_error(&e))
}

/// The freedesktop Trash on Linux. An item goes to the Trash of its own disk
/// (`$topdir/.Trash/$uid` or `$topdir/.Trash-$uid`), or to the home Trash if
/// it's on the home folder's disk. When its disk has no Trash the user can
/// write to, the `trash` crate falls back to the home Trash and moves the item
/// there by copying it across file systems and then deleting the original.
/// For a disk-space tool that's backwards: it fills the home disk, it's slow,
/// and a named pipe inside a folder makes the copy wait forever. Such items
/// are refused before anything is moved, as GNOME's own Trash does.
#[cfg(target_os = "linux")]
mod linux_trash {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    pub(super) fn check(paths: &[String]) -> Result<(), String> {
        let Some(home_trash) = home_trash() else {
            return Ok(());
        };
        let mounts = mount_points();
        // SAFETY: getuid has no preconditions and can't fail.
        let uid = unsafe { libc::getuid() };
        for p in paths {
            check_one(Path::new(p), &mounts, &home_trash, uid, writable)?;
        }
        Ok(())
    }

    /// Where `item` would go, and whether that's a rename on one file system.
    /// Problems the `trash` crate reports itself (a missing item, no home
    /// folder) pass, so its error is the one shown.
    pub(super) fn check_one(
        item: &Path,
        mounts: &[PathBuf],
        home_trash: &Path,
        uid: u32,
        writable: impl Fn(&Path) -> bool,
    ) -> Result<(), String> {
        let Ok(meta) = fs::symlink_metadata(item) else {
            return Ok(());
        };
        // Like the crate: the parent is resolved, the item itself isn't followed.
        let (Some(parent), Some(name)) = (item.parent(), item.file_name()) else {
            return Ok(());
        };
        let Ok(parent) = parent.canonicalize() else {
            return Ok(());
        };
        let item_path = parent.join(name);
        let home_trash = canonicalize_existing(home_trash);
        let topdir = topdir(&item_path, mounts);
        let trash = if topdir == self::topdir(&home_trash, mounts) {
            home_trash
        } else {
            match volume_trash(topdir, uid, writable) {
                Some(t) => t,
                None => {
                    return Err(format!(
                        "{} has no Trash you can use, and Bytesprawl doesn't copy items into the Trash in your home folder",
                        topdir.display()
                    ));
                }
            }
        };
        // Same mount point, different file system: a btrfs subvolume, say.
        let trash_dev = trash
            .ancestors()
            .find_map(|a| fs::metadata(a).ok())
            .map(|m| m.dev());
        if trash_dev.is_some_and(|d| d != meta.dev()) {
            return Err(format!(
                "{} is on a different file system from its Trash ({}), and Bytesprawl doesn't copy items into the Trash",
                item.display(),
                trash.display()
            ));
        }
        Ok(())
    }

    /// The disk's own Trash for this user, as the spec (and the crate) picks it:
    /// an administrator-made `.Trash` (sticky, not a symlink) with a folder for
    /// this user, else `.Trash-$uid`, which is created when missing.
    fn volume_trash(topdir: &Path, uid: u32, writable: impl Fn(&Path) -> bool) -> Option<PathBuf> {
        let shared = topdir.join(".Trash");
        let shared_ok = fs::symlink_metadata(&shared)
            .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o1000 != 0);
        if shared_ok && shared.join(uid.to_string()).is_dir() {
            return Some(shared.join(uid.to_string()));
        }
        let own = topdir.join(format!(".Trash-{uid}"));
        (own.is_dir() || writable(topdir)).then_some(own)
    }

    fn writable(dir: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: a NUL-terminated path.
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    }

    /// `$XDG_DATA_HOME/Trash`, else `~/.local/share/Trash`.
    fn home_trash() -> Option<PathBuf> {
        let non_empty = |v: &str| {
            std::env::var_os(v)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        };
        non_empty("XDG_DATA_HOME")
            .map(|d| d.join("Trash"))
            .or_else(|| non_empty("HOME").map(|h| h.join(".local/share/Trash")))
    }

    /// The canonical form of a path that may not exist yet: its deepest
    /// existing ancestor resolved, the rest appended.
    fn canonicalize_existing(path: &Path) -> PathBuf {
        for a in path.ancestors() {
            if let Ok(c) = a.canonicalize() {
                return c.join(path.strip_prefix(a).unwrap_or(Path::new("")));
            }
        }
        path.to_path_buf()
    }

    /// The mount point holding `path`: the longest one it starts with.
    fn topdir<'a>(path: &Path, mounts: &'a [PathBuf]) -> &'a Path {
        mounts
            .iter()
            .filter(|m| path.starts_with(m))
            .max_by_key(|m| m.as_os_str().len())
            .map_or(Path::new("/"), |m| m.as_path())
    }

    fn mount_points() -> Vec<PathBuf> {
        let text = fs::read_to_string("/proc/mounts")
            .or_else(|_| fs::read_to_string("/etc/mtab"))
            .unwrap_or_default();
        parse_mounts(&text)
    }

    /// Mount points from `/proc/mounts`, where spaces, tabs, newlines and
    /// backslashes in paths are written as octal escapes (`\040`).
    pub(super) fn parse_mounts(text: &str) -> Vec<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        text.lines()
            .filter_map(|line| line.split(' ').nth(1))
            .filter(|dir| !dir.is_empty())
            .map(|dir| {
                let b = dir.as_bytes();
                let mut out = Vec::with_capacity(b.len());
                let mut i = 0;
                while i < b.len() {
                    let octal = b
                        .get(i + 1..i + 4)
                        .filter(|d| b[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)));
                    match octal {
                        Some(d) => {
                            out.push(
                                d.iter()
                                    .fold(0u8, |n, c| n.wrapping_mul(8).wrapping_add(c - b'0')),
                            );
                            i += 4;
                        }
                        None => {
                            out.push(b[i]);
                            i += 1;
                        }
                    }
                }
                PathBuf::from(std::ffi::OsString::from_vec(out))
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::ffi::OsStringExt;

        fn temp_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("bytesprawl-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            dir.canonicalize().unwrap()
        }

        #[test]
        fn reads_mount_points() {
            let text = "/dev/vda / ext4 rw 0 0\n/dev/sdb1 /media/me/My\\040Disk vfat rw 0 0\nnone /back\\134slash tmpfs rw 0 0\n";
            let mounts = parse_mounts(text);
            assert_eq!(
                mounts,
                [
                    PathBuf::from("/"),
                    PathBuf::from("/media/me/My Disk"),
                    PathBuf::from("/back\\slash")
                ]
            );
            assert_eq!(
                topdir(Path::new("/media/me/My Disk/a/b"), &mounts),
                Path::new("/media/me/My Disk")
            );
            assert_eq!(
                topdir(Path::new("/media/me/My Diskette"), &mounts),
                Path::new("/")
            );
            assert_eq!(topdir(Path::new("/home/me"), &[]), Path::new("/"));
        }

        /// A temp folder stands in for a second disk: mount points are only
        /// compared as paths, and both "disks" share one file system.
        #[test]
        fn picks_the_disks_own_trash_or_refuses() {
            let root = temp_dir("trash-pick");
            let (home, vol) = (root.join("home"), root.join("vol"));
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(vol.join("data")).unwrap();
            let item = vol.join("data/big.bin");
            fs::write(&item, b"x").unwrap();
            let home_trash = home.join(".local/share/Trash");
            let mounts = vec![PathBuf::from("/"), home.clone(), vol.clone()];
            let yes = |_: &Path| true;
            let no = |_: &Path| false;

            // Writable disk root: `.Trash-$uid` will be made there.
            assert_eq!(check_one(&item, &mounts, &home_trash, 1000, yes), Ok(()));
            // Root-owned disk root, no Trash: the crate would copy into the home Trash.
            let err = check_one(&item, &mounts, &home_trash, 1000, no).unwrap_err();
            assert!(
                err.starts_with(&format!("{} has no Trash you can use", vol.display())),
                "{err}"
            );
            // Trash folders the user already has there are used.
            fs::create_dir(vol.join(".Trash-1000")).unwrap();
            assert_eq!(check_one(&item, &mounts, &home_trash, 1000, no), Ok(()));
            assert!(check_one(&item, &mounts, &home_trash, 1001, no).is_err());
            // An administrator's `.Trash` counts only when it's sticky.
            fs::create_dir_all(vol.join(".Trash/1001")).unwrap();
            fs::set_permissions(vol.join(".Trash"), fs::Permissions::from_mode(0o777)).unwrap();
            assert!(check_one(&item, &mounts, &home_trash, 1001, no).is_err());
            fs::set_permissions(vol.join(".Trash"), fs::Permissions::from_mode(0o1777)).unwrap();
            assert_eq!(check_one(&item, &mounts, &home_trash, 1001, no), Ok(()));
            // On the home folder's disk, the home Trash is used whatever the disk root allows.
            let mine = home.join("notes.txt");
            fs::write(&mine, b"x").unwrap();
            assert_eq!(check_one(&mine, &mounts, &home_trash, 1002, no), Ok(()));
            // Missing items are left to the crate, which names them.
            assert_eq!(
                check_one(&vol.join("gone"), &mounts, &home_trash, 1002, no),
                Ok(())
            );
            fs::remove_dir_all(&root).unwrap();
        }

        /// `/proc/mounts` as the kernel writes it: space, tab, newline and backslash as octal.
        fn escape(p: &[u8]) -> String {
            p.iter()
                .map(|&c| match c {
                    b' ' | b'\t' | b'\n' | b'\\' => format!("\\{c:03o}"),
                    c => (c as char).to_string(),
                })
                .collect()
        }

        proptest::proptest! {
            #![proptest_config(proptest::prelude::ProptestConfig { cases: 64, ..Default::default() })]

            /// Fix "Linux: refuse to trash items that would be copied into the home
            /// Trash": the `trash` crate copied items on a disk without a usable
            /// Trash into the home Trash, then deleted them (and hung on named pipes). For any
            /// mix of Trash folders and root permissions on a second disk, the item is let
            /// through exactly when the disk has a Trash of its own the user can use.
            #[test]
            fn items_on_a_disk_without_a_usable_trash_are_refused(
                own in proptest::bool::ANY, shared in proptest::bool::ANY, sticky in proptest::bool::ANY,
                shared_mine in proptest::bool::ANY, root_writable in proptest::bool::ANY,
                uid in 1000u32..1003, case in 0u32..1_000_000,
            ) {
                let root = temp_dir(&format!("trash-prop-{case}"));
                let vol = root.join("vol");
                fs::create_dir_all(vol.join("data")).unwrap();
                let item = vol.join("data/big.bin");
                fs::write(&item, b"x").unwrap();
                if own {
                    fs::create_dir(vol.join(format!(".Trash-{uid}"))).unwrap();
                }
                if shared {
                    fs::create_dir(vol.join(".Trash")).unwrap();
                    if shared_mine {
                        fs::create_dir(vol.join(format!(".Trash/{uid}"))).unwrap();
                    }
                    let mode = if sticky { 0o1777 } else { 0o777 };
                    fs::set_permissions(vol.join(".Trash"), fs::Permissions::from_mode(mode)).unwrap();
                }
                let mounts = vec![PathBuf::from("/"), root.join("home"), vol.clone()];
                let home_trash = root.join("home/.local/share/Trash");
                let got = check_one(&item, &mounts, &home_trash, uid, |_| root_writable);
                fs::remove_dir_all(&root).unwrap();
                let usable = own || root_writable || (shared && sticky && shared_mine);
                proptest::prop_assert_eq!(got.is_ok(), usable, "{:?}", got);
            }

            /// Same fix: the Trash is picked by the mount point holding the item, read from
            /// `/proc/mounts`, so escaped paths must read back as written and the longest
            /// mount point that holds the path (whole components, not "My Disk" for
            /// "My Diskette") must win.
            #[test]
            fn mount_points_read_back_and_the_longest_holding_one_wins(
                dirs in proptest::collection::vec(
                    proptest::collection::vec(proptest::collection::vec(
                        proptest::sample::select(&b"ab \t\n\\xy"[..]), 1..4), 1..4),
                    1..6),
                pick in proptest::prelude::any::<proptest::sample::Index>(),
                tail in "[a-z ]{0,6}",
            ) {
                let mounts: Vec<Vec<u8>> = dirs.iter().map(|comps| {
                    comps.iter().flat_map(|c| std::iter::once(b'/').chain(c.iter().copied())).collect()
                }).collect();
                let text: String = mounts.iter()
                    .map(|m| format!("dev {} ext4 rw 0 0\n", escape(m)))
                    .collect();
                let parsed = parse_mounts(&text);
                let want: Vec<PathBuf> = mounts.iter()
                    .map(|m| PathBuf::from(std::ffi::OsString::from_vec(m.clone())))
                    .collect();
                proptest::prop_assert_eq!(&parsed, &want);
                let base = &want[pick.index(want.len())];
                let path = base.join(&tail);
                let top = topdir(&path, &parsed);
                proptest::prop_assert!(path.starts_with(top));
                for m in &parsed {
                    if path.starts_with(m) {
                        proptest::prop_assert!(m.as_os_str().len() <= top.as_os_str().len());
                    }
                }
            }
        }

        /// /dev/shm is its own file system (tmpfs) on Linux desktops and in
        /// Docker. Listed as no mount point, it looks like part of `/`, as an
        /// unmounted btrfs subvolume would: same Trash, different file system.
        #[test]
        fn refuses_a_trash_on_another_file_system() {
            let shm = Path::new("/dev/shm");
            let root = temp_dir("trash-dev");
            let same_fs = fs::metadata(shm).map(|m| m.dev()).ok()
                == fs::metadata(&root).map(|m| m.dev()).ok();
            if !shm.is_dir() || same_fs || !writable(shm) {
                eprintln!("skipped: no writable /dev/shm on its own file system");
                return;
            }
            let item = shm.join(format!("bytesprawl-trash-dev-{}", std::process::id()));
            fs::write(&item, b"x").unwrap();
            let home_trash = root.join(".local/share/Trash");
            let result = check_one(&item, &[PathBuf::from("/")], &home_trash, 1000, |_| true);
            fs::remove_file(&item).unwrap();
            fs::remove_dir_all(&root).unwrap();
            let err = result.unwrap_err();
            assert!(
                err.contains("is on a different file system from its Trash"),
                "{err}"
            );
        }
    }
}

/// Windows deletes outright whatever it can't recycle, without asking when
/// the shell's dialogs are off: anything on a network share, on most
/// removable drives, or on a drive set to "Don't move files to the Recycle
/// Bin". Such items are refused before anything is moved.
#[cfg(windows)]
fn has_recycle_bin(path: &str) -> Result<(), String> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
    use windows_sys::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let text = |w: &[u16]| {
        String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
    };
    // The root of the item's volume (a drive, a share, or a folder a volume is mounted on).
    let mut root = [0u16; 1024];
    // SAFETY: NUL-terminated input; output buffer of the stated length.
    let found = |p: &str, root: &mut [u16; 1024]| unsafe { GetVolumePathNameW(wide(p).as_ptr(), root.as_mut_ptr(), root.len() as u32) } != 0;
    let verbatim = match path.strip_prefix(r"\\") {
        Some(unc) => format!(r"\\?\UNC\{unc}"),
        None => format!(r"\\?\{path}"),
    };
    if !found(path, &mut root) && !found(&verbatim, &mut root) {
        return Err(format!("{path} can't be found"));
    }
    let shown = text(&root);
    let shown = shown
        .strip_prefix(r"\\?\UNC\")
        .map(|s| format!(r"\\{s}"))
        .unwrap_or_else(|| shown.trim_start_matches(r"\\?\").to_string());
    let root = wide(&shown);
    // SAFETY: NUL-terminated root path.
    let fixed = unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED;
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        i64Size: 0,
        i64NumItems: 0,
    };
    // SAFETY: NUL-terminated root path and a sized output struct.
    let bin = fixed && unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut info) } >= 0;
    let mut guid = [0u16; 64];
    // SAFETY: NUL-terminated root path; output buffer of the stated length.
    let volume = (unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
    } != 0)
        .then(|| text(&guid));
    if !bin || volume.is_some_and(|v| nuke_on_delete(&v)) {
        return Err(format!(
            "{shown} has no Recycle Bin, and Bytesprawl doesn't delete anything outright"
        ));
    }
    Ok(())
}

/// The per-drive "Don't move files to the Recycle Bin" setting, for a volume
/// named `\\?\Volume{…}\`.
#[cfg(windows)]
fn nuke_on_delete(volume: &str) -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let Some(id) = volume
        .find('{')
        .and_then(|a| volume[a..].find('}').map(|b| &volume[a..=a + b]))
    else {
        return false;
    };
    let key: Vec<u16> =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{id}")
            .encode_utf16()
            .chain(Some(0))
            .collect();
    let name: Vec<u16> = "NukeOnDelete".encode_utf16().chain(Some(0)).collect();
    let (mut value, mut len) = (0u32, 4u32);
    // SAFETY: NUL-terminated key and value names; a 4-byte output for a DWORD.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut len,
        )
    };
    r == 0 && value != 0
}

fn trash_error(e: &trash::Error) -> String {
    match e {
        // Windows' file operation reports only that it stopped, typically for an
        // item another program holds open.
        trash::Error::Unknown { description } if description.contains("aborted") => {
            "an item is open in another program, or you don't have permission to move it".into()
        }
        // COPYENGINE_E_USER_CANCELLED: with every other dialog off, the one Windows
        // still shows is "This file is too big to recycle. Permanently delete it?",
        // and the answer was No.
        trash::Error::Os { code, .. } if *code as u32 == 0x8027_0000 => {
            "it's too big for the Recycle Bin, and you chose not to delete it permanently".into()
        }
        trash::Error::Os { description, .. } => description
            .trim_start_matches("windows error: ")
            .to_string(),
        trash::Error::CanonicalizePath { original } => {
            format!("{} can't be found", original.display())
        }
        trash::Error::CouldNotAccess { target } => format!("{target} can't be accessed"),
        trash::Error::TargetedRoot => "a whole drive can't be moved".into(),
        other => other.to_string(),
    }
}

pub fn reveal(path: &str) {
    #[cfg(not(target_os = "windows"))]
    let p = std::path::Path::new(path);
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(p).spawn();
    #[cfg(target_os = "windows")]
    if !select_in_explorer(path) {
        // `explorer /select,` wants the path quoted on its own; it can't take long paths.
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{path}\""))
            .spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = open::that(p.parent().unwrap_or(p));
}

/// Opens the item's folder in Explorer with the item selected, through the
/// shell itself: no command line to quote, and paths past 260 characters work.
#[cfg(windows)]
fn select_in_explorer(path: &str) -> bool {
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName};
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // SAFETY: COM is initialized for this call (balanced when this call did it);
    // the item list from SHParseDisplayName is freed once Explorer has it.
    unsafe {
        let init = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let mut pidl = std::ptr::null_mut();
        let mut ok = SHParseDisplayName(
            wide.as_ptr(),
            std::ptr::null_mut(),
            &mut pidl,
            0,
            std::ptr::null_mut(),
        ) >= 0;
        if ok {
            ok = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0) >= 0;
            ILFree(pidl);
        }
        if init >= 0 {
            CoUninitialize();
        }
        ok
    }
}

/// Opens the system Trash / Recycle Bin.
pub fn open_trash() {
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        let _ = std::process::Command::new("open")
            .arg(std::path::Path::new(&home).join(".Trash"))
            .spawn();
    }
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer")
        .arg("shell:RecycleBinFolder")
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = open::that("trash:///");
}

/// Ejects the removable disk mounted at `mount` (the whole device, like the
/// Finder). Blocks until the system answers; call it off the UI thread.
pub fn eject(mount: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let out = std::process::Command::new("diskutil")
        .arg("eject")
        .arg(mount)
        .output();
    #[cfg(all(unix, not(target_os = "macos")))]
    let out = std::process::Command::new("gio")
        .args(["mount", "-e"])
        .arg(mount)
        .output();
    #[cfg(windows)]
    return windows_eject::eject(mount);
    #[cfg(not(windows))]
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let msg = String::from_utf8_lossy(if o.stderr.is_empty() {
                &o.stdout
            } else {
                &o.stderr
            })
            .trim()
            .to_string();
            Err(if msg.is_empty() {
                format!("the system refused ({})", o.status)
            } else {
                msg
            })
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Ejecting on Windows. Only removable media and USB/SD/MMC/FireWire disks
/// qualify; the system drive, the disk holding it, and internal disks are
/// refused before anything happens.
#[cfg(windows)]
#[allow(non_upper_case_globals)] // windows-sys constants used as match patterns
mod windows_eject {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_Parent, CM_Request_Device_EjectW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        PNP_VETO_TYPE, PNP_VetoOutstandingOpen, PNP_VetoPendingClose, PNP_VetoTypeUnknown,
        PNP_VetoWindowsApp, PNP_VetoWindowsService, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BusType1394, BusTypeMmc, BusTypeSd, BusTypeUsb, CreateFileW, FILE_DEVICE_CD_ROM,
        FILE_DEVICE_DVD, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, GUID_DEVINTERFACE_CDROM, GUID_DEVINTERFACE_DISK,
        IOCTL_STORAGE_EJECT_MEDIA, IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_GET_HOTPLUG_INFO,
        IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR,
        STORAGE_DEVICE_NUMBER, STORAGE_HOTPLUG_INFO, STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_CDROM, DRIVE_REMOVABLE};

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: a handle opened here and closed only here.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn open(path: &str, access: u32) -> Option<Handle> {
        // SAFETY: NUL-terminated path; no security attributes or template.
        let h = unsafe {
            CreateFileW(
                wide(path).as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        (h != INVALID_HANDLE_VALUE).then_some(Handle(h))
    }

    /// Runs an IOCTL with no input into a value of type T.
    fn query<T: Copy>(h: &Handle, code: u32, input: &[u8]) -> Option<T> {
        let mut out = std::mem::MaybeUninit::<T>::zeroed();
        let mut got = 0u32;
        // SAFETY: open handle; input and output buffers of the stated sizes.
        let ok = unsafe {
            DeviceIoControl(
                h.0,
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                out.as_mut_ptr().cast(),
                size_of::<T>() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: zero-initialized plain-data struct, filled by the call.
        (ok != 0).then(|| unsafe { out.assume_init() })
    }

    fn control(h: &Handle, code: u32) -> bool {
        let mut got = 0u32;
        // SAFETY: open handle; no buffers.
        unsafe {
            DeviceIoControl(
                h.0,
                code,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut got,
                std::ptr::null_mut(),
            ) != 0
        }
    }

    /// The drive letter of a mount like `E:\`, `e:` or `E:/`.
    pub(super) fn drive_letter(mount: &str) -> Option<char> {
        let mut c = mount.chars();
        let letter = c.next()?.to_ascii_uppercase();
        let rest: String = c.collect();
        (letter.is_ascii_alphabetic() && matches!(rest.as_str(), ":" | ":\\" | ":/"))
            .then_some(letter)
    }

    fn system_letter() -> Option<char> {
        let mut buf = [0u16; 260];
        // SAFETY: output buffer of the stated length.
        let n = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase())
    }

    fn device_number(letter: char) -> Option<STORAGE_DEVICE_NUMBER> {
        query(
            &open(&format!(r"\\.\{letter}:"), 0)?,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            &[],
        )
    }

    pub(super) fn eject(mount: &str) -> Result<(), String> {
        let letter = drive_letter(mount)
            .ok_or_else(|| format!("{mount} isn't a drive, so it can't be ejected"))?;
        let system = system_letter();
        if system == Some(letter) {
            return Err(format!("{letter}: is the system drive"));
        }
        let root = wide(&format!("{letter}:\\"));
        // SAFETY: NUL-terminated root path.
        let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        let volume = open(&format!(r"\\.\{letter}:"), 0)
            .ok_or_else(|| format!("{letter}: can't be found"))?;
        let number: STORAGE_DEVICE_NUMBER = query(&volume, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[])
            .ok_or_else(|| format!("{letter}: isn't a disk"))?;
        let sys_disk = system.and_then(device_number);
        if sys_disk.is_some_and(|s| {
            s.DeviceType == number.DeviceType && s.DeviceNumber == number.DeviceNumber
        }) {
            return Err(format!("{letter}: is on the same disk as the system drive"));
        }
        let hotplug: Option<STORAGE_HOTPLUG_INFO> =
            query(&volume, IOCTL_STORAGE_GET_HOTPLUG_INFO, &[]);
        let mut q = [0u8; size_of::<STORAGE_PROPERTY_QUERY>()];
        q[..4].copy_from_slice(&StorageDeviceProperty.to_le_bytes());
        q[4..8].copy_from_slice(&PropertyStandardQuery.to_le_bytes());
        let desc: Option<STORAGE_DEVICE_DESCRIPTOR> =
            query(&volume, IOCTL_STORAGE_QUERY_PROPERTY, &q);
        drop(volume);
        let external = desc.is_some_and(|d| {
            matches!(d.BusType, BusTypeUsb | BusTypeSd | BusTypeMmc | BusType1394)
        });
        let optical = kind == DRIVE_CDROM
            || matches!(number.DeviceType, FILE_DEVICE_CD_ROM | FILE_DEVICE_DVD);
        if !(kind == DRIVE_REMOVABLE || optical || external) {
            return Err(format!("{letter}: is a fixed disk, not a removable one"));
        }
        let device_hotplug = hotplug.is_some_and(|h| h.DeviceHotplug);
        if device_hotplug && external && !optical {
            eject_device(&number, optical)
        } else {
            eject_media(letter)
        }
    }

    /// Safely removes the USB/SD device holding the disk, like the taskbar's
    /// "Safely Remove Hardware".
    fn eject_device(number: &STORAGE_DEVICE_NUMBER, optical: bool) -> Result<(), String> {
        let devinst =
            device_instance(number, optical).ok_or("the drive's device can't be found")?;
        let mut parent = 0u32;
        // SAFETY: out-pointer for the parent's device instance.
        if unsafe { CM_Get_Parent(&mut parent, devinst, 0) } != CR_SUCCESS {
            return Err("the drive's device can't be found".into());
        }
        let mut last: (PNP_VETO_TYPE, String) = (PNP_VetoTypeUnknown, String::new());
        for _ in 0..3 {
            let mut veto: PNP_VETO_TYPE = PNP_VetoTypeUnknown;
            let mut name = [0u16; 260];
            // SAFETY: device instance from CM_Get_Parent; veto outputs of the stated sizes.
            let r = unsafe {
                CM_Request_Device_EjectW(parent, &mut veto, name.as_mut_ptr(), name.len() as u32, 0)
            };
            if r == CR_SUCCESS && veto == PNP_VetoTypeUnknown {
                return Ok(());
            }
            let n = name.iter().position(|&c| c == 0).unwrap_or(0);
            last = (veto, String::from_utf16_lossy(&name[..n]));
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        Err(veto_reason(last.0, &last.1))
    }

    pub(super) fn veto_reason(veto: PNP_VETO_TYPE, name: &str) -> String {
        let who = if name.is_empty() {
            String::new()
        } else {
            format!(" ({name})")
        };
        match veto {
            PNP_VetoOutstandingOpen | PNP_VetoPendingClose => {
                "files on it are open in another program".into()
            }
            PNP_VetoWindowsApp => format!("a program is using it{who}"),
            PNP_VetoWindowsService => format!("a Windows service is using it{who}"),
            _ => format!("Windows refused to eject it (reason {veto}){who}"),
        }
    }

    /// The device instance of the disk (or optical drive) with this device number.
    fn device_instance(number: &STORAGE_DEVICE_NUMBER, optical: bool) -> Option<u32> {
        let guid = if optical {
            GUID_DEVINTERFACE_CDROM
        } else {
            GUID_DEVINTERFACE_DISK
        };
        // SAFETY: all present devices with that interface class.
        let set = unsafe {
            SetupDiGetClassDevsW(
                &guid,
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if set as isize == -1 {
            return None;
        }
        let mut found = None;
        for index in 0.. {
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..unsafe { std::mem::zeroed() }
            };
            // SAFETY: the set from SetupDiGetClassDevsW; a sized output struct.
            if unsafe {
                SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, index, &mut iface)
            } == 0
            {
                break;
            }
            // The interface's path, in an 8-byte aligned buffer with cbSize set for the fixed part.
            let mut buf = vec![0u64; 512];
            let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            // SAFETY: the buffer is large and aligned enough for the struct header.
            unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
            let mut info = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..unsafe { std::mem::zeroed() }
            };
            // SAFETY: the set and interface from above; output buffers of the stated sizes.
            let ok = unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    set,
                    &iface,
                    detail,
                    (buf.len() * 8) as u32,
                    std::ptr::null_mut(),
                    &mut info,
                )
            };
            if ok == 0 {
                continue;
            }
            // SAFETY: DevicePath is NUL-terminated inside the buffer.
            let path = unsafe {
                let p = (*detail).DevicePath.as_ptr();
                let n = (0..2040).take_while(|&i| *p.add(i) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
            };
            let matches = open(&path, 0)
                .and_then(|h| {
                    query::<STORAGE_DEVICE_NUMBER>(&h, IOCTL_STORAGE_GET_DEVICE_NUMBER, &[])
                })
                .is_some_and(|n| {
                    n.DeviceType == number.DeviceType && n.DeviceNumber == number.DeviceNumber
                });
            if matches {
                found = Some(info.DevInst);
                break;
            }
        }
        // SAFETY: the set from SetupDiGetClassDevsW.
        unsafe { SetupDiDestroyDeviceInfoList(set) };
        found
    }

    /// Ejects the medium (a card, a disc) from a drive that stays: lock and
    /// dismount the volume so nothing is cached, then eject.
    fn eject_media(letter: char) -> Result<(), String> {
        let volume = open(&format!(r"\\.\{letter}:"), GENERIC_READ | GENERIC_WRITE)
            .or_else(|| open(&format!(r"\\.\{letter}:"), GENERIC_READ))
            .ok_or_else(|| format!("{letter}: can't be opened for ejecting"))?;
        let mut locked = false;
        for _ in 0..10 {
            if control(&volume, FSCTL_LOCK_VOLUME) {
                locked = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if !locked {
            return Err("files on it are open in another program".into());
        }
        let _ = control(&volume, FSCTL_DISMOUNT_VOLUME);
        if !control(&volume, IOCTL_STORAGE_EJECT_MEDIA) {
            return Err(format!(
                "Windows refused to eject it: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_drive_letters() {
            assert_eq!(drive_letter(r"E:\"), Some('E'));
            assert_eq!(drive_letter("e:"), Some('E'));
            assert_eq!(drive_letter("F:/"), Some('F'));
            assert_eq!(drive_letter(r"E:\folder"), None);
            assert_eq!(drive_letter(r"\\server\share"), None);
            assert_eq!(drive_letter("1:"), None);
        }

        #[test]
        fn trash_errors_read_plainly() {
            let cancelled = trash::Error::Os {
                code: 0x8027_0000u32 as i32,
                description: "windows error: 0x80270000".into(),
            };
            assert_eq!(
                super::super::trash_error(&cancelled),
                "it's too big for the Recycle Bin, and you chose not to delete it permanently"
            );
            let missing = trash::Error::Os {
                code: 0x8007_0002u32 as i32,
                description:
                    "windows error: The system cannot find the file specified. (0x80070002)".into(),
            };
            assert_eq!(
                super::super::trash_error(&missing),
                "The system cannot find the file specified. (0x80070002)"
            );
        }

        #[test]
        fn veto_reasons_read_plainly() {
            assert_eq!(
                veto_reason(PNP_VetoOutstandingOpen, ""),
                "files on it are open in another program"
            );
            assert_eq!(
                veto_reason(PNP_VetoWindowsApp, "explorer.exe"),
                "a program is using it (explorer.exe)"
            );
        }
    }
}

/// macOS can rescan with administrator rights (after the system's password prompt).
pub const HAS_ADMIN_SCAN: bool = cfg!(target_os = "macos");

/// Runs `bytesprawl --scan-to …` as root via the system's password prompt and
/// loads what it wrote. The elevated process only scans; this one shows it.
pub fn scan_as_admin(mut req: crate::headless::ScanRequest, label: String) -> ScanJob {
    static RUNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = RUNS.fetch_add(1, Relaxed);
    let out =
        std::env::temp_dir().join(format!("bytesprawl-admin-{}-{n}.sprawl", std::process::id()));
    req.out = out.display().to_string();
    let expected = req.used;
    ScanJob::external(label, expected, move |progress| {
        let fail = |msg: String| ScanError::Io(std::io::Error::other(msg));
        let exe = std::env::current_exe().map_err(|e| fail(e.to_string()))?;
        // Every argument goes through `quoted form of`, so paths with spaces or
        // quotes reach the shell intact.
        const SCRIPT: &str = "on run argv\n\
            set cmd to quoted form of (item 1 of argv)\n\
            repeat with i from 2 to count of argv\n\
            set cmd to cmd & \" \" & quoted form of (item i of argv)\n\
            end repeat\n\
            do shell script cmd with administrator privileges\n\
            end run";
        let mut child = std::process::Command::new("osascript")
            .arg("-e")
            .arg(SCRIPT)
            .arg(&exe)
            .args(req.to_args())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| fail(e.to_string()))?;
        // The elevated scan writes its counts beside the result; show them here.
        let out_str = out.display().to_string();
        while child.try_wait().map_err(|e| fail(e.to_string()))?.is_none() {
            if let Some((files, dirs, bytes)) = crate::headless::read_progress(&out_str) {
                progress.files.store(files, Relaxed);
                progress.dirs.store(dirs, Relaxed);
                progress.bytes.store(bytes, Relaxed);
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let output = child.wait_with_output().map_err(|e| fail(e.to_string()))?;
        let _ = std::fs::remove_file(crate::headless::progress_path(&out_str));
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            // -128: the user closed the password prompt.
            return Err(if err.contains("-128") {
                ScanError::Cancelled
            } else {
                fail(err.trim().to_string())
            });
        }
        let loaded = crate::saved::load(&out).map(|(tree, _)| tree).map_err(fail);
        let _ = std::fs::remove_file(&out);
        loaded
    })
}

/// Deletes results of administrator scans whose app quit before reading them
/// (an hour old or more). They're owned by root but sit in this user's temp
/// folder, so this user may remove them. Each holds a whole-disk scan.
pub fn remove_stale_admin_scans() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let ours = name.starts_with("bytesprawl-admin-")
            && [".sprawl", ".sprawl.part", ".sprawl.progress"]
                .iter()
                .any(|x| name.ends_with(x));
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t < hour_ago);
        if ours && old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Shows the macOS Quick Look preview of a file or folder.
pub fn quick_look(path: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("qlmanage")
        .arg("-p")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    #[cfg(not(target_os = "macos"))]
    let _ = path;
}

pub const HAS_QUICK_LOOK: bool = cfg!(target_os = "macos");

/// Opens the Finder's Get Info window for a file or folder (macOS).
pub fn get_info(path: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("osascript")
        .arg("-e")
        .arg("on run argv\ntell application \"Finder\"\nactivate\nopen information window of (POSIX file (item 1 of argv) as alias)\nend tell\nend run")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    #[cfg(not(target_os = "macos"))]
    let _ = path;
}

pub fn open_item(path: &str) {
    let _ = open::that(path);
}

/// Asks where to save a CSV export (`name` suggested).
pub fn pick_csv_path(name: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_file_name(name)
        .add_filter("CSV", &["csv"])
        .save_file()
}

/// Writes `under` (and everything below) of `tree` as CSV to `path`.
pub fn write_csv(
    tree: &Tree,
    under: sprawl_core::NodeId,
    path: &std::path::Path,
) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
    tree.write_csv(under, &mut w).map_err(|e| e.to_string())?;
    std::io::Write::flush(&mut w).map_err(|e| e.to_string())
}

/// `Some(false)` when Bytesprawl runs on macOS without Full Disk Access.
pub fn full_disk_access() -> Option<bool> {
    scan::full_disk_access()
}

/// Opens System Settings at Privacy & Security → Full Disk Access.
pub fn open_full_disk_access_settings() {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
        .spawn();
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
