//! OS integrations behind one API surface.

mod native;
pub use native::*;

#[derive(Clone, Debug)]
pub struct DiskInfo {
    pub name: String,
    pub mount: String,
    pub total: u64,
    pub available: u64,
    pub removable: bool,
    pub kind: String,
    /// Strictly free bytes, when known. `available` may also include
    /// purgeable space the OS can reclaim on demand.
    pub free: Option<u64>,
}

impl DiskInfo {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ScanSnapshot {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    /// The walk is done; the map is being assembled.
    pub building: bool,
    /// While the scan reads the NTFS file table (0 to 1): `bytes` stays at 0
    /// until the whole table is read, so this is the progress until then.
    pub table: Option<f32>,
}
