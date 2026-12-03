//! Windows directory listing: one `GetFileInformationByHandleEx` call returns
//! names, attributes, allocated sizes and file ids for many entries, straight
//! from the folder's index (no per-file open).

pub mod mft;

use super::{Progress, RawEntry, RawKind};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdBothDirectoryInfo, GetCompressedFileSizeW,
    GetDiskFreeSpaceExW, GetFileInformationByHandle, GetFileInformationByHandleEx, OPEN_EXISTING,
};

/// Reparse tags with this bit stand for another file (symlinks, junctions,
/// volume mount points). Others (cloud placeholders, dedup, app links) are
/// the file itself.
const NAME_SURROGATE: u32 = 0x2000_0000;
/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
const BUF_BYTES: usize = 64 * 1024;

/// Directory handle, closed on drop.
struct Dir(HANDLE);

impl Drop for Dir {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened and nothing else closes.
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// `path` in the `\\?\` form, NUL-terminated, for opening handles. Plain
/// paths stop at 260 characters unless the executable declares itself
/// long-path aware *and* the system enables long paths; verbatim ones don't.
fn verbatim(path: &Path) -> Vec<u16> {
    let s = path.as_os_str().to_string_lossy();
    if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        return wide(path);
    }
    // Verbatim paths are taken literally: make it absolute, with `..` and `/` resolved first.
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let abs = abs.as_os_str().to_string_lossy();
    let prefixed = match abs.strip_prefix(r"\\") {
        Some(unc) => format!(r"\\?\UNC\{unc}"),
        None => format!(r"\\?\{abs}"),
    };
    prefixed.encode_utf16().chain(Some(0)).collect()
}

fn open(path: &[u16], access: u32) -> Option<Dir> {
    // SAFETY: NUL-terminated path; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    (h != INVALID_HANDLE_VALUE).then_some(Dir(h))
}

fn open_dir(path: &[u16]) -> Option<Dir> {
    open(path, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
}

fn volume_serial(d: &Dir) -> Option<u64> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: open handle and a writable struct.
    (unsafe { GetFileInformationByHandle(d.0, &mut info) } != 0)
        .then_some(info.dwVolumeSerialNumber as u64)
}

/// Serial number of the volume holding `path`.
pub(super) fn device_of(path: &Path) -> Option<u64> {
    volume_serial(&open(&verbatim(path), FILE_READ_ATTRIBUTES)?)
}

pub(super) fn list_dir(path: &Path, _progress: &Progress, f: &mut dyn FnMut(RawEntry<'_>)) -> bool {
    let Some(dir) = open_dir(&verbatim(path)) else {
        return false;
    };
    let dev = volume_serial(&dir);
    let mut buf = vec![0u64; BUF_BYTES / 8];
    let mut name = String::new();
    loop {
        // SAFETY: open directory handle and a buffer of the stated size, 8-byte aligned.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.0,
                FileIdBothDirectoryInfo,
                buf.as_mut_ptr().cast(),
                BUF_BYTES as u32,
            )
        };
        if ok == 0 {
            // ERROR_NO_MORE_FILES ends the listing; anything else is a read error.
            return unsafe { GetLastError() } == ERROR_NO_MORE_FILES;
        }
        let base = buf.as_ptr().cast::<u8>();
        let mut off = 0usize;
        loop {
            // SAFETY: the call filled the buffer with a chain of records; each
            // offset comes from the previous record and stays inside it.
            let rec = unsafe { &*base.add(off).cast::<FILE_ID_BOTH_DIR_INFO>() };
            let len = rec.FileNameLength as usize / 2;
            // SAFETY: FileNameLength bytes of UTF-16 follow FileName's offset.
            let units = unsafe { std::slice::from_raw_parts(rec.FileName.as_ptr(), len) };
            if units != [b'.' as u16] && units != [b'.' as u16, b'.' as u16] {
                name.clear();
                let mut lossy = false;
                name.extend(char::decode_utf16(units.iter().copied()).map(|c| {
                    c.unwrap_or_else(|_| {
                        lossy = true;
                        char::REPLACEMENT_CHARACTER
                    })
                }));
                // A name with an unpaired surrogate: paths need the real one.
                let os_name = lossy.then(|| {
                    use std::os::windows::ffi::OsStringExt;
                    std::ffi::OsString::from_wide(units)
                });
                let mut e = entry(rec, &name, dev);
                e.os_name = os_name.as_deref();
                if hides_its_data(rec) {
                    let p = match &os_name {
                        Some(n) => path.join(n),
                        None => path.join(&name),
                    };
                    e.alloc = on_disk(&p).unwrap_or(e.alloc);
                }
                f(e);
            }
            if rec.NextEntryOffset == 0 {
                break;
            }
            off += rec.NextEntryOffset as usize;
        }
    }
}

/// A file whose data lives somewhere the folder index doesn't count: Windows'
/// own compression (WOF: `compact /exe`, CompactOS) keeps it in a hidden stream
/// and the index reports next to nothing allocated. A plain file never has less
/// allocated than its length, except tiny ones stored inside the MFT record,
/// so only such odd entries pay for the extra lookup.
fn hides_its_data(rec: &FILE_ID_BOTH_DIR_INFO) -> bool {
    let explained = FILE_ATTRIBUTE_DIRECTORY
        | FILE_ATTRIBUTE_SPARSE_FILE
        | FILE_ATTRIBUTE_COMPRESSED
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    rec.FileAttributes & explained == 0
        && rec.EndOfFile > 1024
        && rec.AllocationSize < rec.EndOfFile
}

/// Bytes a file really takes on disk, compressed or not.
fn on_disk(path: &Path) -> Option<u64> {
    let mut high = 0u32;
    // SAFETY: NUL-terminated path and an out-pointer for the high half.
    let low = unsafe { GetCompressedFileSizeW(verbatim(path).as_ptr(), &mut high) };
    // u32::MAX is also a valid low half; only an error code makes it a failure.
    if low == u32::MAX && unsafe { GetLastError() } != 0 {
        return None;
    }
    Some((high as u64) << 32 | low as u64)
}

fn entry<'a>(rec: &FILE_ID_BOTH_DIR_INFO, name: &'a str, dev: Option<u64>) -> RawEntry<'a> {
    let attrs = rec.FileAttributes;
    // For reparse points, EaSize holds the reparse tag.
    let link = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && rec.EaSize & NAME_SURROGATE != 0;
    let kind = if link {
        RawKind::Skip
    } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 && attrs & FILE_ATTRIBUTE_RECALL_ON_OPEN != 0 {
        // A cloud folder that isn't on this disk yet (OneDrive, Dropbox…): listing
        // it would have the provider fetch its contents, or wait on the provider.
        RawKind::EmptyDir
    } else if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        RawKind::Dir
    } else {
        RawKind::File
    };
    // Online-only cloud files take no space here, whatever they report.
    let online_only = attrs & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_OFFLINE) != 0;
    let alloc = if online_only {
        0
    } else {
        rec.AllocationSize.max(0) as u64
    };
    let modified = ((rec.LastWriteTime - EPOCH_DIFF) / 10_000_000).clamp(1, u32::MAX as i64) as u32;
    RawEntry {
        name,
        os_name: None,
        kind,
        alloc,
        private: None,
        clone_id: None,
        modified,
        dev,
        // Hard links share a file id; the folder index has no link count.
        ino: rec.FileId as u64,
        nlink: 0,
        mount_point: false,
        entries: 0,
    }
}

/// Bytes free for new data on the volume holding `path` (what this user may
/// still write, after quotas).
pub(super) fn volume_free(path: &Path) -> Option<u64> {
    let mut free = 0u64;
    // SAFETY: NUL-terminated path; the totals we don't need may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide(path).as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(w: Vec<u16>) -> String {
        String::from_utf16(&w[..w.len() - 1]).unwrap()
    }

    fn listed(attrs: u32, alloc: i64) -> (bool, bool, bool, u64) {
        let mut rec: FILE_ID_BOTH_DIR_INFO = unsafe { std::mem::zeroed() };
        rec.FileAttributes = attrs;
        rec.AllocationSize = alloc;
        let e = entry(&rec, "x", None);
        (
            e.kind == RawKind::Dir,
            e.kind == RawKind::EmptyDir,
            e.kind == RawKind::File,
            e.alloc,
        )
    }

    #[test]
    fn cloud_placeholders_are_never_fetched_or_counted() {
        const DIR: u32 = FILE_ATTRIBUTE_DIRECTORY;
        assert_eq!(
            listed(DIR, 0),
            (true, false, false, 0),
            "a local folder is read"
        );
        assert_eq!(
            listed(DIR | FILE_ATTRIBUTE_RECALL_ON_OPEN, 0),
            (false, true, false, 0),
            "an online-only folder isn't"
        );
        assert_eq!(
            listed(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, 4096),
            (false, false, true, 0),
            "online-only file"
        );
        assert_eq!(
            listed(FILE_ATTRIBUTE_OFFLINE, 4096),
            (false, false, true, 0)
        );
        assert_eq!(listed(0, 4096), (false, false, true, 4096));
    }

    #[test]
    fn verbatim_paths() {
        assert_eq!(
            text(verbatim(Path::new(r"C:\Users\a b\c"))),
            r"\\?\C:\Users\a b\c"
        );
        assert_eq!(
            text(verbatim(Path::new(r"C:/Users/x/../y"))),
            r"\\?\C:\Users\y"
        );
        assert_eq!(
            text(verbatim(Path::new(r"\\server\share\dir"))),
            r"\\?\UNC\server\share\dir"
        );
        assert_eq!(
            text(verbatim(Path::new(r"\\?\D:\already"))),
            r"\\?\D:\already"
        );
        let rel = text(verbatim(Path::new("relative")));
        assert!(
            rel.starts_with(r"\\?\") && rel.ends_with(r"\relative"),
            "{rel}"
        );
    }
}
