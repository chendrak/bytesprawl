//! NTFS fast scan: read the volume's Master File Table directly and build the
//! tree from it, instead of listing every folder. Needs an elevated process
//! (the raw volume can only be opened by administrators); anything else falls
//! back to the normal walk.
//!
//! The MFT is read front to back in large sequential chunks. Each 1 KiB
//! record names one file: its parent folder, its name(s), its flags and the
//! sizes of its data streams. Records that overflow (many hard links, very
//! fragmented files) continue in extension records, which point back at
//! their base record; their attributes are merged into it, so the attribute
//! list itself never has to be followed.

use super::super::{FastScan, Progress, ScanError, ScanOptions};
use super::{Dir, open, verbatim, wide};
use crate::tree::{NodeId, TreeBuilder};
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BEGIN,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    GetVolumeInformationW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING, ReadFile, SetFilePointerEx,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Record number of a volume's root folder.
const ROOT_RECORD: u64 = 5;
/// Records below this are NTFS's own metadata files ($MFT, $LogFile, $Extend…);
/// like the walk, the scan leaves them to "hidden space".
const FIRST_USER_RECORD: u64 = 24;
/// NTFS protects every 512 bytes of a record with the update sequence.
const FIXUP_STRIDE: usize = 512;
const CHUNK_BYTES: usize = 8 << 20;
/// Free records between in-use ones are read through when the gap is at most
/// this long: one longer read beats two short ones. On C: here (free records
/// scattered), 128-256 KB was fastest: 8.5-8.7 s against 9.4 s with no
/// merging (9,908 reads) and 9.7 s for the whole table.
const GAP_BYTES: u64 = 256 << 10;
const NAME_SURROGATE: u32 = 0x2000_0000;

const ATTR_STANDARD_INFORMATION: u32 = 0x10;
const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_BITMAP: u32 = 0xB0;
const ATTR_REPARSE_POINT: u32 = 0xC0;
const ATTR_END: u32 = 0xFFFF_FFFF;

const RECORD_IN_USE: u16 = 0x01;
const RECORD_IS_DIRECTORY: u16 = 0x02;
const NAMESPACE_DOS: u8 = 2;

pub fn fast_scan(path: &Path) -> FastScan {
    match volume_of(path) {
        Some(v) if v.ntfs => {
            if is_elevated() {
                FastScan::Ready
            } else {
                FastScan::NeedsAdmin
            }
        }
        _ => FastScan::Unsupported,
    }
}

pub fn is_elevated() -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo-handle of this process and an out-pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0u32;
    // SAFETY: an open token and a buffer of the stated size.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    // SAFETY: the token opened above.
    unsafe { CloseHandle(token) };
    ok != 0 && elevation.TokenIsElevated != 0
}

struct Volume {
    /// `\\?\Volume{…}` without the trailing backslash: openable as a device.
    device: Vec<u16>,
    ntfs: bool,
}

fn volume_of(path: &Path) -> Option<Volume> {
    let mut mount = [0u16; 1024];
    // SAFETY: NUL-terminated input, output buffer of the stated length.
    if unsafe { GetVolumePathNameW(wide(path).as_ptr(), mount.as_mut_ptr(), mount.len() as u32) }
        == 0
    {
        return None;
    }
    let mut fs_name = [0u16; 64];
    // SAFETY: NUL-terminated root path; unused outputs are null.
    let ok = unsafe {
        GetVolumeInformationW(
            mount.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    let ntfs = ok != 0
        && String::from_utf16_lossy(&fs_name[..fs_name.iter().position(|&c| c == 0).unwrap_or(0)])
            == "NTFS";
    let mut guid = [0u16; 64];
    // SAFETY: NUL-terminated mount point ending in a backslash, output buffer of the stated length.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
    } == 0
    {
        return None;
    }
    let mut device: Vec<u16> = guid[..guid.iter().position(|&c| c == 0)?].to_vec();
    if device.last() == Some(&(b'\\' as u16)) {
        device.pop();
    }
    device.push(0);
    Some(Volume { device, ntfs })
}

/// NTFS file reference of `path`: record number in the low 48 bits.
fn record_of(path: &Path) -> Option<u64> {
    let d: Dir = open(&verbatim(path), FILE_READ_ATTRIBUTES)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: open handle and a writable struct.
    (unsafe { GetFileInformationByHandle(d.0, &mut info) } != 0).then_some(
        ((info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64) & 0xFFFF_FFFF_FFFF,
    )
}

/// Reads the tree under `opts.root` from the MFT. `Ok(None)`: not possible
/// here (the caller walks the folders instead); the reason is logged.
pub fn scan(
    opts: &ScanOptions,
    progress: &Progress,
    root_name: &str,
) -> Result<Option<(TreeBuilder, u64)>, ScanError> {
    let Some(volume) = volume_of(&opts.root).filter(|v| v.ntfs) else {
        return Ok(None);
    };
    if !is_elevated() {
        return Ok(None);
    }
    let Some(root) = record_of(&opts.root) else {
        log::warn!(
            "MFT scan unavailable: couldn't identify {} on its volume; walking the folders instead",
            opts.root.display()
        );
        return Ok(None);
    };
    log::info!(
        "scan start: {} (reading the NTFS file table; elevated)",
        opts.root.display()
    );
    progress.table_read.store(0, Relaxed);
    progress.reading_table.store(true, Relaxed);
    match read(&volume, progress) {
        Ok(Some(table)) => {
            let started = Instant::now();
            let built = table.build(root, opts, progress, root_name);
            log::info!("MFT tree built in {:.1}s", started.elapsed().as_secs_f64());
            built.map(Some)
        }
        Ok(None) => Err(ScanError::Cancelled),
        Err(reason) => {
            progress.reading_table.store(false, Relaxed);
            log::warn!("MFT scan failed: {reason}; walking the folders instead");
            Ok(None)
        }
    }
}

/// What the scan keeps of one MFT record.
#[derive(Clone, Copy, Default)]
struct Rec {
    /// Parent folder's record number and sequence number, from the chosen name.
    parent: u64,
    parent_seq: u16,
    seq: u16,
    /// Name in `Table::names` (byte offset, byte length); len 0 = no name yet.
    name: (u32, u16),
    /// Bytes allocated by all data streams.
    size: u64,
    modified: i64,
    attrs: u32,
    reparse_tag: u32,
    flags: u16,
}

impl Rec {
    fn in_use(&self) -> bool {
        self.flags & RECORD_IN_USE != 0
    }
    fn is_dir(&self) -> bool {
        self.flags & RECORD_IS_DIRECTORY != 0
    }
    /// Symlinks, junctions and volume mount points: not followed, not counted.
    fn is_link(&self) -> bool {
        self.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && self.reparse_tag & NAME_SURROGATE != 0
    }
}

struct Table {
    recs: Vec<Rec>,
    names: String,
}

/// A raw device the MFT is read from: the volume itself, or the disk under it
/// with the partition's offset.
struct Device {
    h: HANDLE,
    base: u64,
    /// Bytes readable from `base` (the partition's length on a disk).
    len: u64,
}

// SAFETY: a plain kernel handle; only the reader thread uses it after opening.
unsafe impl Send for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: a handle this module opened and nothing else closes.
        unsafe { CloseHandle(self.h) };
    }
}

fn open_device(path: &[u16]) -> Result<HANDLE, String> {
    // SAFETY: NUL-terminated device path; read-only, shared with everyone.
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(h)
    }
}

/// The disk under a single-partition volume, positioned at the partition.
fn disk_under(volume: &Device) -> Result<Device, String> {
    let mut ext: VOLUME_DISK_EXTENTS = unsafe { std::mem::zeroed() };
    let mut got = 0u32;
    // SAFETY: open volume handle and an output struct of the stated size.
    let ok = unsafe {
        DeviceIoControl(
            volume.h,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            std::ptr::null(),
            0,
            (&raw mut ext).cast(),
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(format!(
            "couldn't locate the volume on its disk: {}",
            std::io::Error::last_os_error()
        ));
    }
    if ext.NumberOfDiskExtents != 1 {
        return Err(format!(
            "the volume spans {} disk extents",
            ext.NumberOfDiskExtents
        ));
    }
    let e = ext.Extents[0];
    let path: Vec<u16> = format!(r"\\.\PhysicalDrive{}", e.DiskNumber)
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let h =
        open_device(&path).map_err(|err| format!("couldn't open disk {}: {err}", e.DiskNumber))?;
    Ok(Device {
        h,
        base: e.StartingOffset as u64,
        len: e.ExtentLength as u64,
    })
}

impl Device {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), String> {
        if offset + buf.len() as u64 > self.len {
            return Err(format!(
                "read of {} bytes at {offset} is past the end of the volume",
                buf.len()
            ));
        }
        let offset = self.base + offset;
        // SAFETY: open device handle.
        if unsafe { SetFilePointerEx(self.h, offset as i64, std::ptr::null_mut(), FILE_BEGIN) } == 0
        {
            return Err(format!(
                "seek to {offset} failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut done = 0u32;
        // SAFETY: a writable buffer of the stated length; synchronous handle.
        if unsafe {
            ReadFile(
                self.h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut done,
                std::ptr::null_mut(),
            )
        } == 0
            || done as usize != buf.len()
        {
            return Err(format!(
                "read of {} bytes at {offset} failed: {}",
                buf.len(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

/// How a scan of `opts.root` should run on this system.
pub enum Plan {
    /// A whole NTFS volume, elevated: read the file table.
    Mft,
    /// A folder on NTFS, elevated: walk it, and read the file table instead if
    /// the walk is still running after this long.
    WalkFirst(Duration),
    /// Not NTFS, or not elevated.
    Walk,
}

/// Throughput assumed when estimating how long reading the file table takes.
const TABLE_BYTES_PER_SEC: f64 = 300e6;
/// A folder walk gets at most this long before the scan switches to the file table.
const WALK_BUDGET_MAX: Duration = Duration::from_secs(2);

pub fn plan(opts: &ScanOptions) -> Plan {
    let Some(volume) = volume_of(&opts.root).filter(|v| v.ntfs) else {
        return Plan::Walk;
    };
    if !is_elevated() {
        log::info!(
            "not elevated: walking the folders (the NTFS file table needs administrator rights)"
        );
        return Plan::Walk;
    }
    if record_of(&opts.root) == Some(ROOT_RECORD) {
        return Plan::Mft;
    }
    // A folder: small or recently read ones walk faster than the whole table
    // reads, so the walk gets a head start sized by the table's length.
    let Some(table) = open_device(&volume.device)
        .ok()
        .map(|h| Device {
            h,
            base: 0,
            len: u64::MAX,
        })
        .and_then(|d| volume_data(&d).ok())
    else {
        return Plan::Mft;
    };
    let estimate = table.MftValidDataLength as f64 / TABLE_BYTES_PER_SEC;
    let budget = WALK_BUDGET_MAX.min(Duration::from_secs_f64(estimate / 4.0));
    log::info!(
        "folder scan: walking first for up to {:.1}s (reading the {:.0} MB file table would take about {estimate:.0}s)",
        budget.as_secs_f64(),
        table.MftValidDataLength as f64 / 1e6
    );
    Plan::WalkFirst(budget)
}

fn volume_data(vol: &Device) -> Result<NTFS_VOLUME_DATA_BUFFER, String> {
    let mut vd: NTFS_VOLUME_DATA_BUFFER = unsafe { std::mem::zeroed() };
    let mut got = 0u32;
    // SAFETY: open volume handle and an output struct of the stated size.
    let ok = unsafe {
        DeviceIoControl(
            vol.h,
            FSCTL_GET_NTFS_VOLUME_DATA,
            std::ptr::null(),
            0,
            (&raw mut vd).cast(),
            size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(format!(
            "FSCTL_GET_NTFS_VOLUME_DATA failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(vd)
}

/// Reads and parses the whole MFT. `Ok(None)` if the scan was cancelled.
fn read(volume: &Volume, progress: &Progress) -> Result<Option<Table>, String> {
    let h = open_device(&volume.device).map_err(|e| format!("couldn't open the volume: {e}"))?;
    let vol = Device {
        h,
        base: 0,
        len: u64::MAX,
    };
    let vd = volume_data(&vol)?;
    let cluster = vd.BytesPerCluster as u64;
    let rec_size = vd.BytesPerFileRecordSegment as usize;
    let valid = vd.MftValidDataLength as u64;
    // Records must not straddle data runs: a cluster holds whole records, or the other way round.
    let aligned =
        (cluster as usize).is_multiple_of(rec_size) || rec_size.is_multiple_of(cluster as usize);
    if cluster == 0
        || rec_size < 1024
        || !rec_size.is_multiple_of(FIXUP_STRIDE)
        || !aligned
        || valid < rec_size as u64
    {
        return Err(format!(
            "unexpected volume geometry: cluster {cluster}, record {rec_size}, MFT {valid} bytes"
        ));
    }

    // Record 0 is $MFT itself: its data runs say where the rest of the table lives.
    let mut first = vec![0u8; (rec_size as u64).max(cluster) as usize];
    let start = vd.MftStartLcn as u64 * cluster;
    let dev = match vol.read_at(start, &mut first) {
        Ok(()) => vol,
        Err(e) => {
            // Some systems refuse raw reads of a mounted volume (ERROR_NOT_SUPPORTED
            // even for fsutil); the same clusters can still be read from the disk.
            let disk = disk_under(&vol).map_err(|d| format!("{e}; {d}"))?;
            disk.read_at(start, &mut first)
                .map_err(|d| format!("{e}; through the disk: {d}"))?;
            log::info!("MFT: the volume refused raw reads ({e}); reading through its disk instead");
            disk
        }
    };
    let first = &mut first[..rec_size];
    if !fixup(first) {
        return Err(
            "record 0 ($MFT) isn't readable (an encrypted volume reads as noise from the disk)"
                .into(),
        );
    }
    let unit = rec_size.max(cluster as usize) as u64;
    let runs = mft_runs_all(first, valid, cluster, &mut |n, runs| {
        // Record n, read through the runs known so far.
        let off = n * rec_size as u64;
        let start = off - off % unit;
        let &(_, disk, len) = plan_reads(runs, cluster, &[(start, start + unit)], unit).first()?;
        let mut buf = vec![0u8; len as usize];
        dev.read_at(disk, &mut buf).ok()?;
        let mut rec = buf.get((off - start) as usize..)?.get(..rec_size)?.to_vec();
        fixup(&mut rec).then_some(rec)
    })?;

    let count = (valid / rec_size as u64) as usize;
    let mut table = Table {
        recs: vec![Rec::default(); count],
        names: String::with_capacity(count * 16),
    };

    // Only the parts of the table that hold records in use.
    let chunk = (CHUNK_BYTES as u64) - (CHUNK_BYTES as u64) % unit;
    let ranges = match mft_bitmap(first, &dev, cluster) {
        Some(bitmap) => used_ranges(&bitmap, rec_size as u64, unit, valid, GAP_BYTES),
        None => {
            log::info!("MFT: $BITMAP unreadable; reading every record");
            vec![(0, valid)]
        }
    };
    let reads = plan_reads(&runs, cluster, &ranges, chunk);
    let planned: u64 = reads.iter().map(|r| r.2).sum();
    log::info!(
        "MFT: {count} records of {rec_size} B in {} runs; reading {:.0} of {:.0} MB in {} reads (bitmap: {} ranges)",
        runs.len(),
        planned as f64 / 1e6,
        valid as f64 / 1e6,
        reads.len(),
        ranges.len()
    );

    // One thread reads while this one parses the previous chunk.
    let (tx, rx) = sync_channel::<Result<(u64, Vec<u8>), String>>(3);
    let (back_tx, back_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let cancelled = std::thread::scope(|s| {
        s.spawn(move || {
            for (pos, disk, n) in reads {
                if progress.cancel.load(Relaxed) {
                    break;
                }
                // Whole clusters on disk; only `n` bytes are kept.
                let mut buf = back_rx.try_recv().unwrap_or_default();
                buf.resize(n.div_ceil(cluster) as usize * cluster as usize, 0);
                let r = dev.read_at(disk, &mut buf);
                buf.truncate(n as usize);
                let failed = r.is_err();
                if tx.send(r.map(|()| (pos, buf))).is_err() || failed {
                    break;
                }
            }
        });
        let mut read = 0u64;
        for msg in rx {
            let (pos, mut buf) = msg?;
            let first_rec = (pos / rec_size as u64) as usize;
            for (i, rec) in buf.chunks_exact_mut(rec_size).enumerate() {
                table.parse(first_rec + i, rec);
            }
            read += buf.len() as u64;
            let done = (read as f64 / planned.max(1) as f64).min(1.0);
            progress.table_read.store((done * 1000.0) as u32, Relaxed);
            if let Ok(mut cur) = progress.current.try_lock() {
                cur.clear();
                cur.push_str(&format!("Reading the file table… {:.0}%", done * 100.0));
            }
            let _ = back_tx.send(buf);
        }
        Ok::<bool, String>(progress.cancel.load(Relaxed))
    })?;
    Ok((!cancelled).then_some(table))
}

/// Applies a record's update sequence (the last two bytes of every 512 are
/// stored in the header, so torn writes can be detected). False if damaged.
fn fixup(rec: &mut [u8]) -> bool {
    if rec.len() < 48 || &rec[..4] != b"FILE" {
        return false;
    }
    let usa = u16_at(rec, 4) as usize;
    let count = u16_at(rec, 6) as usize;
    if count == 0 || usa + count * 2 > rec.len() || (count - 1) * FIXUP_STRIDE > rec.len() {
        return false;
    }
    let check = [rec[usa], rec[usa + 1]];
    for i in 1..count {
        let end = i * FIXUP_STRIDE;
        if rec[end - 2..end] != check {
            return false;
        }
        rec[end - 2] = rec[usa + 2 * i];
        rec[end - 1] = rec[usa + 2 * i + 1];
    }
    true
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"))
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"))
}

/// One attribute of a record, already bounds-checked.
struct Attr<'a> {
    kind: u32,
    resident: bool,
    named: bool,
    flags: u16,
    /// The attribute's bytes, header included.
    raw: &'a [u8],
}

impl<'a> Attr<'a> {
    /// A resident attribute's value.
    fn value(&self) -> Option<&'a [u8]> {
        if !self.resident || self.raw.len() < 0x18 {
            return None;
        }
        let len = u32_at(self.raw, 0x10) as usize;
        let off = u16_at(self.raw, 0x14) as usize;
        self.raw.get(off..off.checked_add(len)?)
    }
}

/// The attributes of a fixed-up record, stopping at the end marker or at
/// anything malformed.
fn attrs(rec: &[u8]) -> impl Iterator<Item = Attr<'_>> {
    let used = (u32_at(rec, 0x18) as usize).min(rec.len());
    let mut off = u16_at(rec, 0x14) as usize;
    std::iter::from_fn(move || {
        if off + 16 > used {
            return None;
        }
        let kind = u32_at(rec, off);
        let len = u32_at(rec, off + 4) as usize;
        if kind == ATTR_END || len < 16 || off + len > used {
            return None;
        }
        let raw = &rec[off..off + len];
        off += len;
        Some(Attr {
            kind,
            resident: raw[8] == 0,
            named: raw[9] != 0,
            flags: u16_at(raw, 0x0C),
            raw,
        })
    })
}

/// Data runs of record 0's unnamed $DATA: (first cluster, cluster count).
fn mft_runs(rec: &[u8]) -> Option<Vec<(i64, u64)>> {
    runs(&attrs(rec).find(|a| a.kind == ATTR_DATA && !a.named && !a.resident)?)
}

/// A data run: first cluster, cluster count.
type Run = (i64, u64);
/// Reads MFT record n (fixed up) through the runs known so far.
type ReadRecord<'a> = dyn FnMut(u64, &[Run]) -> Option<Vec<u8>> + 'a;

/// $MFT's data runs in VCN order, covering at least `need` bytes. A very
/// fragmented table keeps later runs in extension records, which record 0's
/// $ATTRIBUTE_LIST names; `read_record(n, runs)` reads record n (fixed up)
/// through the runs known so far.
fn mft_runs_all(
    rec0: &[u8],
    need: u64,
    cluster: u64,
    read_record: &mut ReadRecord<'_>,
) -> Result<Vec<(i64, u64)>, String> {
    let mut runs = mft_runs(rec0).ok_or("couldn't read the $MFT data runs")?;
    let clusters = |r: &[(i64, u64)]| r.iter().map(|x| x.1).sum::<u64>();
    if clusters(&runs) * cluster >= need {
        return Ok(runs);
    }
    let fragmented = |runs: &[(i64, u64)], why: &str| {
        format!(
            "$MFT is too fragmented ({} runs cover {} of {need} bytes; {why})",
            runs.len(),
            clusters(runs) * cluster
        )
    };
    let list = attrs(rec0)
        .find(|a| a.kind == ATTR_ATTRIBUTE_LIST)
        .ok_or_else(|| fragmented(&runs, "no attribute list"))?;
    let list = list
        .value()
        .ok_or_else(|| fragmented(&runs, "its attribute list isn't resident"))?;
    // Entries: type, length, name length, …, starting VCN at 8, record reference at 16.
    let mut extents = Vec::new();
    let mut off = 0;
    while off + 0x1A <= list.len() {
        let len = u16_at(list, off + 4) as usize;
        if len < 0x1A {
            break;
        }
        let (vcn, record) = (
            u64_at(list, off + 8),
            u64_at(list, off + 16) & 0xFFFF_FFFF_FFFF,
        );
        if u32_at(list, off) == ATTR_DATA && list[off + 6] == 0 && record != 0 && vcn != 0 {
            extents.push((vcn, record));
        }
        off += len;
    }
    extents.sort_unstable();
    for (vcn, record) in extents {
        // Each extent continues exactly where the runs so far end.
        if vcn != clusters(&runs) {
            return Err(fragmented(&runs, "its extents don't line up"));
        }
        let rec = read_record(record, &runs)
            .ok_or_else(|| fragmented(&runs, "an extension record couldn't be read"))?;
        let data = attrs(&rec)
            .find(|a| {
                a.kind == ATTR_DATA
                    && !a.named
                    && !a.resident
                    && a.raw.len() >= 0x22
                    && u64_at(a.raw, 0x10) == vcn
            })
            .ok_or_else(|| fragmented(&runs, "an extension record lacks its $DATA extent"))?;
        runs.extend(
            self::runs(&data)
                .ok_or_else(|| fragmented(&runs, "bad data runs in an extension record"))?,
        );
    }
    if clusters(&runs) * cluster < need {
        return Err(fragmented(
            &runs,
            "the attribute list doesn't reach the end",
        ));
    }
    Ok(runs)
}

/// $MFT's own $BITMAP: one bit per record, set while the record is in use.
/// `None` if it can't be read whole (the caller then reads every record).
fn mft_bitmap(rec: &[u8], dev: &Device, cluster: u64) -> Option<Vec<u8>> {
    let a = attrs(rec).find(|a| a.kind == ATTR_BITMAP && !a.named)?;
    if a.resident {
        return a.value().map(<[u8]>::to_vec);
    }
    if a.raw.len() < 0x38 || u64_at(a.raw, 0x10) != 0 {
        return None;
    }
    let size = u64_at(a.raw, 0x30);
    let mut out = Vec::with_capacity(size as usize);
    for (lcn, clusters) in runs(&a)? {
        let mut buf = vec![0u8; (clusters * cluster) as usize];
        dev.read_at(lcn as u64 * cluster, &mut buf).ok()?;
        out.extend_from_slice(&buf);
    }
    (out.len() as u64 >= size).then(|| {
        out.truncate(size as usize);
        out
    })
}

/// Byte ranges of the table worth reading: every unit (a cluster, or a record
/// if records are larger) holding an in-use record, with gaps of at most
/// `gap` bytes read through. Records past the bitmap count as in use.
fn used_ranges(bitmap: &[u8], rec_size: u64, unit: u64, valid: u64, gap: u64) -> Vec<(u64, u64)> {
    let per_unit = (unit / rec_size).max(1);
    let in_use = |rec: u64| {
        bitmap
            .get((rec / 8) as usize)
            .is_none_or(|b| b >> (rec % 8) & 1 != 0)
    };
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for u in 0..valid.div_ceil(unit) {
        if !(u * per_unit..(u + 1) * per_unit).any(in_use) {
            continue;
        }
        let (start, end) = (u * unit, ((u + 1) * unit).min(valid));
        match ranges.last_mut() {
            Some(last) if start - last.1 <= gap => last.1 = end,
            _ => ranges.push((start, end)),
        }
    }
    ranges
}

/// Splits table byte ranges into device reads at data-run and chunk
/// boundaries: (table offset, device offset, length).
fn plan_reads(
    runs: &[(i64, u64)],
    cluster: u64,
    ranges: &[(u64, u64)],
    chunk: u64,
) -> Vec<(u64, u64, u64)> {
    let mut extents = Vec::new();
    let mut vcn_start = 0u64;
    for &(lcn, clusters) in runs {
        extents.push((
            vcn_start * cluster,
            (vcn_start + clusters) * cluster,
            lcn as u64 * cluster,
        ));
        vcn_start += clusters;
    }
    let mut reads = Vec::new();
    for &(mut pos, end) in ranges {
        for &(e_start, e_end, disk) in &extents {
            while pos < end && pos >= e_start && pos < e_end {
                let n = (end.min(e_end) - pos).min(chunk);
                reads.push((pos, disk + (pos - e_start), n));
                pos += n;
            }
        }
    }
    reads
}

/// Decodes a non-resident attribute's data runs. `None` for sparse runs or
/// anything malformed.
fn runs(a: &Attr<'_>) -> Option<Vec<(i64, u64)>> {
    let start = u16_at(a.raw, 0x20) as usize;
    let mut p = a.raw.get(start..)?;
    let (mut runs, mut lcn) = (Vec::new(), 0i64);
    while let Some((&head, rest)) = p.split_first() {
        if head == 0 {
            break;
        }
        let (nlen, noff) = ((head & 0x0F) as usize, (head >> 4) as usize);
        if nlen == 0 || nlen > 8 || noff > 8 || rest.len() < nlen + noff {
            return None;
        }
        let mut len = [0u8; 8];
        len[..nlen].copy_from_slice(&rest[..nlen]);
        let clusters = u64::from_le_bytes(len);
        if noff == 0 {
            return None; // Sparse: never the case for $MFT's own streams.
        }
        // Signed, relative to the previous run.
        let mut delta = [if rest[nlen + noff - 1] & 0x80 != 0 {
            0xFF
        } else {
            0
        }; 8];
        delta[..noff].copy_from_slice(&rest[nlen..nlen + noff]);
        lcn += i64::from_le_bytes(delta);
        runs.push((lcn, clusters));
        p = &rest[nlen + noff..];
    }
    Some(runs)
}

impl Table {
    /// Parses record `index`, merging an extension record into its base.
    fn parse(&mut self, index: usize, rec: &mut [u8]) {
        if !fixup(rec) {
            return;
        }
        let flags = u16_at(rec, 0x16);
        if flags & RECORD_IN_USE == 0 {
            return;
        }
        let base = (u64_at(rec, 0x20) & 0xFFFF_FFFF_FFFF) as usize;
        let target = if base != 0 { base } else { index };
        if target >= self.recs.len() {
            return;
        }
        if base == 0 {
            let r = &mut self.recs[target];
            r.flags = flags;
            r.seq = u16_at(rec, 0x10);
        }
        for a in attrs(rec) {
            match a.kind {
                ATTR_STANDARD_INFORMATION => {
                    if let Some(v) = a.value().filter(|v| v.len() >= 0x24) {
                        let r = &mut self.recs[target];
                        r.modified = u64_at(v, 0x08) as i64;
                        r.attrs = u32_at(v, 0x20);
                    }
                }
                ATTR_FILE_NAME => {
                    let Some(v) = a.value().filter(|v| v.len() >= 0x42) else {
                        continue;
                    };
                    let ns = v[0x41];
                    let len = v[0x40] as usize;
                    if ns == NAMESPACE_DOS
                        || v.len() < 0x42 + len * 2
                        || self.recs[target].name.1 != 0
                    {
                        continue;
                    }
                    // The first long name wins: hard links count once, under it.
                    let units = v[0x42..0x42 + len * 2]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&c| u16::from_le_bytes(c));
                    let start = self.names.len();
                    self.names.extend(
                        char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)),
                    );
                    let bytes = (self.names.len() - start).min(u16::MAX as usize) as u16;
                    let parent = u64_at(v, 0);
                    let r = &mut self.recs[target];
                    r.name = (start as u32, bytes);
                    r.parent = parent & 0xFFFF_FFFF_FFFF;
                    r.parent_seq = (parent >> 48) as u16;
                    if r.reparse_tag == 0 {
                        r.reparse_tag = u32_at(v, 0x3C);
                    }
                }
                ATTR_DATA => {
                    // Resident data lives inside the record: nothing extra on disk.
                    // Non-resident: only the first extent (starting VCN 0) carries sizes;
                    // compressed and sparse streams report what they really occupy.
                    if a.resident || a.raw.len() < 0x40 || u64_at(a.raw, 0x10) != 0 {
                        continue;
                    }
                    let packed = a.flags & 0x8001 != 0 && a.raw.len() >= 0x48;
                    let size = if packed {
                        u64_at(a.raw, 0x40)
                    } else {
                        u64_at(a.raw, 0x28)
                    };
                    self.recs[target].size += size;
                }
                ATTR_REPARSE_POINT => {
                    if let Some(v) = a.value().filter(|v| v.len() >= 4) {
                        self.recs[target].reparse_tag = u32_at(v, 0);
                    }
                }
                _ => {}
            }
        }
    }

    fn name(&self, r: &Rec) -> &str {
        &self.names[r.name.0 as usize..r.name.0 as usize + r.name.1 as usize]
    }

    /// Builds the tree under record `root`, parents before children (the
    /// builder needs that, and MFT order isn't parent-first).
    fn build(
        self,
        root: u64,
        opts: &ScanOptions,
        progress: &Progress,
        root_name: &str,
    ) -> Result<(TreeBuilder, u64), ScanError> {
        let n = self.recs.len();
        let root = root as usize;
        if root >= n || !self.recs[root].in_use() {
            return Err(ScanError::Io(std::io::Error::other(
                "the folder's MFT record wasn't found",
            )));
        }
        // Children per parent, as one flat list (counting sort).
        let linked = |i: usize, r: &Rec| {
            r.in_use()
                && r.name.1 != 0
                && i as u64 >= FIRST_USER_RECORD
                && (r.parent as usize) < n
                && r.parent as usize != i
                && self.recs[r.parent as usize].seq == r.parent_seq
        };
        let mut start = vec![0u32; n + 1];
        for (i, r) in self.recs.iter().enumerate() {
            if linked(i, r) {
                start[r.parent as usize + 1] += 1;
            }
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut kids = vec![0u32; start[n] as usize];
        for (i, r) in self.recs.iter().enumerate() {
            if linked(i, r) {
                let p = r.parent as usize;
                kids[fill[p] as usize] = i as u32;
                fill[p] += 1;
            }
        }
        drop(fill);

        let mut b = TreeBuilder::new(root_name, opts.root.to_string_lossy(), true);
        b.reserve(kids.len(), self.names.len());
        let (mut scanned, mut files, mut dirs) = (0u64, 0u64, 1u64);
        let mut queue: std::collections::VecDeque<(usize, NodeId)> =
            [(root, TreeBuilder::ROOT)].into();
        while let Some((dir, node)) = queue.pop_front() {
            if progress.cancel.load(Relaxed) {
                return Err(ScanError::Cancelled);
            }
            for &k in &kids[start[dir] as usize..start[dir + 1] as usize] {
                let r = &self.recs[k as usize];
                if r.is_link() {
                    continue;
                }
                let modified = filetime_to_unix(r.modified);
                if r.is_dir() {
                    queue.push_back((k as usize, b.add_dir(node, self.name(r), modified)));
                    dirs += 1;
                } else {
                    let online_only = r.attrs
                        & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_OFFLINE)
                        != 0;
                    let size = if online_only { 0 } else { r.size };
                    b.add_file(node, self.name(r), size, modified);
                    scanned += size;
                    files += 1;
                }
            }
            progress.files.store(files, Relaxed);
            progress.dirs.store(dirs, Relaxed);
            progress.bytes.store(scanned, Relaxed);
        }
        Ok((b, scanned))
    }
}

fn filetime_to_unix(t: i64) -> Option<i64> {
    (t > 116_444_736_000_000_000).then(|| (t - 116_444_736_000_000_000) / 10_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1 KiB record with the given attributes, update sequence applied.
    fn record(flags: u16, base: u64, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        r[..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes()); // update sequence at 0x30
        r[6..8].copy_from_slice(&3u16.to_le_bytes()); // 1 + 2 sectors
        r[0x10..0x12].copy_from_slice(&7u16.to_le_bytes());
        r[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
        r[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        r[0x20..0x28].copy_from_slice(&base.to_le_bytes());
        let mut off = 0x38;
        for a in attrs {
            r[off..off + a.len()].copy_from_slice(a);
            off += a.len();
        }
        r[off..off + 4].copy_from_slice(&ATTR_END.to_le_bytes());
        r[0x18..0x1C].copy_from_slice(&((off + 8) as u32).to_le_bytes());
        // Protect the sector ends, as NTFS does on write.
        r[0x30..0x32].copy_from_slice(&[0xAB, 0xCD]);
        for i in 1..3 {
            let end = i * 512;
            let (a, b) = (r[end - 2], r[end - 1]);
            r[0x30 + 2 * i] = a;
            r[0x31 + 2 * i] = b;
            r[end - 2..end].copy_from_slice(&[0xAB, 0xCD]);
        }
        r
    }

    fn resident(kind: u32, value: &[u8]) -> Vec<u8> {
        let len = (0x18 + value.len()).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[..4].copy_from_slice(&kind.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[0x14..0x16].copy_from_slice(&0x18u16.to_le_bytes());
        a[0x18..0x18 + value.len()].copy_from_slice(value);
        a
    }

    fn file_name(parent: u64, seq: u16, ns: u8, name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0u8; 0x42 + units.len() * 2];
        v[..8].copy_from_slice(&(parent | (seq as u64) << 48).to_le_bytes());
        v[0x40] = units.len() as u8;
        v[0x41] = ns;
        for (i, u) in units.iter().enumerate() {
            v[0x42 + 2 * i..0x44 + 2 * i].copy_from_slice(&u.to_le_bytes());
        }
        resident(ATTR_FILE_NAME, &v)
    }

    fn data(alloc: u64, compressed: Option<u64>) -> Vec<u8> {
        let mut a = vec![0u8; 0x48];
        a[..4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        a[4..8].copy_from_slice(&0x48u32.to_le_bytes());
        a[8] = 1;
        if compressed.is_some() {
            a[0x0C..0x0E].copy_from_slice(&0x0001u16.to_le_bytes());
        }
        a[0x28..0x30].copy_from_slice(&alloc.to_le_bytes());
        a[0x40..0x48].copy_from_slice(&compressed.unwrap_or(0).to_le_bytes());
        a
    }

    #[test]
    fn parses_records_and_builds_parent_first() {
        let mut t = Table {
            recs: vec![Rec::default(); 40],
            names: String::new(),
        };
        let dir = RECORD_IN_USE | RECORD_IS_DIRECTORY;
        // Root (5), a folder (30) and in it a file (25) that sits *before* its
        // parent in MFT order, with a DOS alias and a compressed stream; a hard
        // link's extension record (33) adds a second name, which is ignored.
        let mut recs = vec![
            (5, record(dir, 0, &[file_name(5, 7, 3, ".")])),
            (
                25,
                record(
                    RECORD_IN_USE,
                    0,
                    &[
                        file_name(30, 7, NAMESPACE_DOS, "REPORT~1.TXT"),
                        file_name(30, 7, 1, "report.txt"),
                        data(8192, Some(4096)),
                    ],
                ),
            ),
            (30, record(dir, 0, &[file_name(5, 7, 1, "docs")])),
            (
                33,
                record(
                    RECORD_IN_USE,
                    25,
                    &[file_name(5, 7, 1, "link.txt"), data(1 << 20, None)],
                ),
            ),
            (
                31,
                record(
                    RECORD_IN_USE,
                    0,
                    &[file_name(5, 7, 1, "big.bin"), data(1 << 20, None)],
                ),
            ),
        ];
        for (i, r) in &mut recs {
            t.parse(*i, r);
        }
        assert_eq!(t.name(&t.recs[25]), "report.txt");
        // The extension record's $DATA (a named stream, say) counts toward the base.
        assert_eq!(t.recs[25].size, 4096 + (1 << 20));
        let (b, scanned) = t
            .build(5, &ScanOptions::folder("C:\\"), &Progress::default(), "C:")
            .unwrap();
        let tree = b.finish();
        let root = tree.node(tree.root());
        assert_eq!(root.files, 2);
        assert_eq!(scanned, 4096 + (1 << 20) + (1 << 20));
        let names: Vec<String> = tree
            .children(tree.root())
            .iter()
            .map(|&c| tree.node(c).name.to_string())
            .collect();
        assert_eq!(names, ["docs", "big.bin"], "largest first");
        let docs = tree.children(tree.root())[0];
        assert_eq!(tree.node(tree.children(docs)[0]).name, "report.txt");
    }

    #[test]
    fn reads_only_used_records_across_runs() {
        // 16 records of 1 KiB, 4 KiB clusters (4 records each); in use: 0-1, 9, 15.
        let bitmap = [0b0000_0011u8, 0b1000_0010];
        let ranges = used_ranges(&bitmap, 1024, 4096, 16 * 1024, 0);
        assert_eq!(
            ranges,
            [(0, 4096), (8192, 16384)],
            "units 0, 2, 3; unit 1 is free"
        );
        assert_eq!(
            used_ranges(&bitmap, 1024, 4096, 16 * 1024, 4096),
            [(0, 16384)],
            "a one-unit gap is read through"
        );
        // Records past the bitmap's end count as in use.
        assert_eq!(
            used_ranges(&[0b0000_0001], 1024, 4096, 16 * 1024, 0),
            [(0, 4096), (8192, 16384)]
        );
        // The table lives in two runs: clusters 100-102 and 500-500.
        let reads = plan_reads(
            &[(100, 3), (500, 1)],
            4096,
            &[(0, 4096), (8192, 16384)],
            1 << 20,
        );
        assert_eq!(
            reads,
            [
                (0, 100 * 4096, 4096),
                (8192, 102 * 4096, 4096),
                (12288, 500 * 4096, 4096)
            ]
        );
        // Chunks split long ranges.
        let reads = plan_reads(&[(10, 4)], 4096, &[(0, 16384)], 8192);
        assert_eq!(reads, [(0, 40960, 8192), (8192, 49152, 8192)]);
    }

    /// A share reports NTFS too, but its file table can't be read from here.
    #[test]
    fn network_paths_never_use_the_file_table() {
        let share = Path::new(r"\\localhost\C$\Windows");
        if !share.exists() {
            eprintln!("skipped: {} isn't reachable here", share.display());
            return;
        }
        assert_eq!(fast_scan(share), FastScan::Unsupported);
        assert!(!matches!(
            plan(&ScanOptions::folder(share)),
            Plan::Mft | Plan::WalkFirst(_)
        ));
    }

    /// A non-resident $DATA extent starting at `vcn` with the given mapping pairs.
    fn data_extent(vcn: u64, pairs: &[u8]) -> Vec<u8> {
        let len = (0x40 + pairs.len() + 1).next_multiple_of(8);
        let mut a = vec![0u8; len];
        a[..4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 1;
        a[0x10..0x18].copy_from_slice(&vcn.to_le_bytes());
        a[0x20..0x22].copy_from_slice(&0x40u16.to_le_bytes());
        a[0x40..0x40 + pairs.len()].copy_from_slice(pairs);
        a
    }

    #[test]
    fn follows_the_attribute_list_of_a_fragmented_mft() {
        // Record 0 maps clusters 100-102 (VCN 0-2); record 17 holds VCN 3-4 at clusters 500-501.
        let mut entry = vec![0u8; 0x20];
        entry[..4].copy_from_slice(&ATTR_DATA.to_le_bytes());
        entry[4..6].copy_from_slice(&0x20u16.to_le_bytes());
        entry[8..16].copy_from_slice(&3u64.to_le_bytes());
        entry[16..24].copy_from_slice(&17u64.to_le_bytes());
        let mut rec0 = record(
            RECORD_IN_USE,
            0,
            &[
                resident(ATTR_ATTRIBUTE_LIST, &entry),
                data_extent(0, &[0x11, 3, 100]),
            ],
        );
        assert!(fixup(&mut rec0));
        let mut ext = record(RECORD_IN_USE, 0, &[data_extent(3, &[0x21, 2, 0xF4, 0x01])]);
        assert!(fixup(&mut ext));
        let mut asked = Vec::new();
        let runs = mft_runs_all(&rec0, 5 * 4096, 4096, &mut |n, _| {
            asked.push(n);
            (n == 17).then(|| ext.clone())
        })
        .unwrap();
        assert_eq!(runs, [(100, 3), (500, 2)]);
        assert_eq!(asked, [17]);
        // Without the extension record the table can't be mapped: fall back.
        assert!(mft_runs_all(&rec0, 5 * 4096, 4096, &mut |_, _| None).is_err());
        // Already complete: no extension records are read.
        assert_eq!(
            mft_runs_all(&rec0, 3 * 4096, 4096, &mut |_, _| panic!("not needed")).unwrap(),
            [(100, 3)]
        );
    }

    #[test]
    fn rejects_torn_records() {
        let mut r = record(RECORD_IN_USE, 0, &[]);
        assert!(fixup(&mut r.clone()));
        r[1022] ^= 0xFF;
        assert!(!fixup(&mut r));
    }
}
