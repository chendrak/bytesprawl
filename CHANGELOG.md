# Changelog

## Unreleased (0.1.0, the first release)

The first release of Bytesprawl, a disk-usage map for macOS, Windows and
Linux.

The downloads are the **Rune app** (`crates/bytesprawl-rune`, its UI drawn with
Rune). Everything below is in the egui app (`cargo run -p bytesprawl`); the
Rune app doesn't have the Changes tab, Cleanup ideas, saved scans, rescan in
place, Export to CSV, recent and pinned folders, Scan / Restart as
administrator, the per-item review, remembered settings or the quit warning yet.

- **Scan** a disk or any folder. macOS reads folders in bulk
  (`getattrlistbulk`), counts APFS clones and hard links once, and shows hidden
  and purgeable space. Windows reads the NTFS file table directly when run as
  administrator (a full `C:` in seconds) and walks folders otherwise. Linux
  walks one file system with `std::fs`.
- **Explore** a sunburst or treemap with zoom, a clickable path bar,
  back/forward, keyboard navigation and color by folder, file type, age or
  changes. The Types tab opens one type at a time; *All types* or `Esc` goes
  back.
- **Clean up**: drag items into the collector, review every one, and move them
  to the Trash / Recycle Bin on a background thread. Items that changed since
  the scan stay collected; on Windows, drives without a Recycle Bin are refused.
  Collected items leave the sidebar lists (they stay dimmed on the map) and
  come back if taken out of the collector.
- **Duplicate files become clones.** After every scan, files with identical
  contents are found in the background (same size, then the first 16 KiB, then
  every byte). On APFS, Btrfs, XFS (reflink) and ReFS / Dev Drive, one click
  turns the extra copies into copy-on-write clones: the space comes back, every
  path keeps its contents, dates and permissions, and bytes are compared again
  right before each change. On other file systems (NTFS, ext4, HFS+, exFAT)
  the copies are listed and can be collected for removal, one of each kept.
  Each group can be ticked or unticked; files inside apps and other bundles
  are left alone.
- **Cleanup ideas** (build output, app and package caches, old installers,
  year-old downloads, device backups), with every item ticked or unticked on
  its own. Nothing in the system's folders (`/System`, `/Library`, `/private`,
  `/Applications`, `C:\Windows`, `Program Files`…) or inside an app bundle is
  suggested; Apple's own caches, device backups and old downloads are offered
  but start unticked.
- **Rescan in place**, opt-in **saved scans** with *Open last*, and a
  **Changes** tab comparing with the previous scan.
- **Recent and pinned folders**, Quick Look and Get Info (macOS), Eject,
  Export to CSV, a quit warning, remembered settings.
- **The Rune app is the default**: `cargo run`, `scripts/bundle-macos.sh`
  (`UI=egui` for the egui app) and the release downloads build it; on Windows
  it carries the same icon, manifest and version info as the egui exe.
- **Packaging**: `scripts/bundle-macos.sh` (ad-hoc signed `.app` and zip) and
  `scripts/package-windows.ps1` (a zip that needs no Visual C++ runtime).
  Both downloads include `THIRD-PARTY-LICENSES.txt`, the licenses of the
  bundled crates and fonts (`scripts/third-party-licenses.sh`, cargo-about).
- **Release builds**: pushing a `v<version>` tag builds the macOS, Windows
  and Linux downloads in GitHub Actions and attaches them to a draft release
  (`.github/workflows/release.yml`, `scripts/package-linux.sh`).
- Counts read "1 file" and "1 folder" everywhere (the chart's centre disc,
  sidebar header, scanning screen and recent folders said "1 files").
- **Property tests for past bug fixes** (`proptest`): each one
  fails on the code from before its fix.

### Known limitations

- Neither download is signed by a known publisher: macOS asks you to allow the
  app in Privacy & Security, and Windows SmartScreen asks for *Run anyway*.
- Linux has passed clippy and the tests in Docker but hasn't been tried on a
  real desktop, and there's no Linux package yet.
- No Windows on ARM build yet.
