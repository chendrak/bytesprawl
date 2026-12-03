//! Recent folders, kept between launches with the other preferences.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A finished folder scan, remembered so it can be run again in one click.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecentScan {
    pub path: PathBuf,
    pub size: u64,
    pub files: u64,
    /// Seconds since the Unix epoch.
    pub scanned_at: i64,
    /// Pinned folders stay listed (first) however many others are scanned.
    #[serde(default)]
    pub pinned: bool,
}

/// How many unpinned recent folder scans the home screen lists.
pub const MAX_RECENT: usize = 6;

/// Puts `scan` first, dropping an older entry for the same folder.
/// Puts `scan` first among the unpinned (keeping a pin it already had),
/// dropping an older entry for the same folder; pinned folders come first.
pub fn remember(recent: &mut Vec<RecentScan>, mut scan: RecentScan) {
    if let Some(old) = recent.iter().find(|r| r.path == scan.path) {
        scan.pinned |= old.pinned;
    }
    recent.retain(|r| r.path != scan.path);
    recent.insert(0, scan);
    tidy(recent);
}

/// Pins or unpins entry `i`.
pub fn toggle_pin(recent: &mut Vec<RecentScan>, i: usize) {
    if let Some(r) = recent.get_mut(i) {
        r.pinned = !r.pinned;
    }
    tidy(recent);
}

/// Pinned first (in order), then the newest unpinned up to [`MAX_RECENT`].
fn tidy(recent: &mut Vec<RecentScan>) {
    let (pinned, mut rest): (Vec<_>, Vec<_>) = recent.drain(..).partition(|r| r.pinned);
    rest.truncate(MAX_RECENT);
    recent.extend(pinned);
    recent.extend(rest);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(path: &str) -> RecentScan {
        RecentScan {
            path: path.into(),
            size: 1,
            files: 1,
            scanned_at: 0,
            pinned: false,
        }
    }

    #[test]
    fn remember_keeps_newest_first_without_duplicates() {
        let mut recent = Vec::new();
        for i in 0..MAX_RECENT + 2 {
            remember(&mut recent, scan(&format!("/f{i}")));
        }
        assert_eq!(recent.len(), MAX_RECENT);
        assert_eq!(
            recent[0].path,
            PathBuf::from(format!("/f{}", MAX_RECENT + 1))
        );
        remember(&mut recent, scan("/f4"));
        assert_eq!(recent[0].path, PathBuf::from("/f4"));
        assert_eq!(
            recent
                .iter()
                .filter(|r| r.path.as_path() == std::path::Path::new("/f4"))
                .count(),
            1
        );
    }

    #[test]
    fn pinned_folders_stay_first_and_never_fall_off() {
        let mut recent = Vec::new();
        remember(&mut recent, scan("/keep"));
        toggle_pin(&mut recent, 0);
        for i in 0..MAX_RECENT + 3 {
            remember(&mut recent, scan(&format!("/f{i}")));
        }
        assert_eq!(recent.len(), MAX_RECENT + 1);
        assert_eq!(recent[0].path, PathBuf::from("/keep"));
        assert!(recent[0].pinned);
        // Scanning it again keeps the pin.
        remember(&mut recent, scan("/keep"));
        assert!(recent[0].pinned && recent[0].path.as_path() == std::path::Path::new("/keep"));
        toggle_pin(&mut recent, 0);
        assert!(recent.iter().all(|r| !r.pinned));
        assert_eq!(recent.len(), MAX_RECENT);
    }
}
