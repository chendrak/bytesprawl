# Bytesprawl

A disk-usage map for macOS, Windows and Linux, written in Rust. It's a
straightforward workflow: scan a disk or folder, explore a
sunburst or treemap, drag what you don't need into the collector, review it,
and move it to the Trash / Recycle Bin.

![Sunburst of a sample disk](docs/screenshots/sample.png)

| | |
|---|---|
| ![Home screen](docs/screenshots/home.png) | ![Cleanup ideas and duplicate files](docs/screenshots/cleanup.png) |
| Disks and recent folders on the home screen | *Cleanup* ideas and duplicate files, collected in one click and reviewed before anything moves |
| ![Treemap](docs/screenshots/treemap.png) | ![Review before moving to the Trash](docs/screenshots/review.png) |
| Treemap view | Every item is reviewed before it moves |

## Install

Downloads for macOS (universal: Apple silicon and Intel), Windows (x64) and
Linux (x86_64) are on the [Releases](https://github.com/chendrak/bytesprawl/releases)
page, with a `SHA256SUMS.txt` to check them against. None of them is signed by
a paid developer certificate yet, so each OS asks once before the first start.

**macOS 11 or later.** Unzip `Bytesprawl-<version>-macos-universal.zip` and move
`Bytesprawl.app` to Applications. The app isn't notarized, so the first time
it's opened macOS says it can't check it for malware. Click **Done**, then open
System Settings → **Privacy & Security**, scroll to *Security* and click
**Open Anyway** next to the Bytesprawl message, and confirm with your password.
(On macOS 14 and earlier you can instead Control-click the app and choose
**Open**.) From a terminal, `xattr -dr com.apple.quarantine
/Applications/Bytesprawl.app` does the same. To scan everything, give Bytesprawl
**Full Disk Access** (System Settings → Privacy & Security → Full Disk Access);
the app shows a button that opens that page when it can't read a folder.

**Windows 10 or 11 (x64).** Unzip anywhere and run `Bytesprawl.exe`. There's no
installer, and it doesn't need the Visual C++ runtime. SmartScreen warns about
an unknown publisher (the exe isn't signed): choose **More info → Run anyway**.
Run it as administrator for much faster whole-drive scans (see
[Windows](#windows)).

**Linux (x86_64, glibc 2.35 or newer, e.g. Ubuntu 22.04+).** Unpack the
tarball and run `./bytesprawl`. It needs a Vulkan or OpenGL driver and X11 or
Wayland, which desktop installs already have; `libxkbcommon` and the
X11/Wayland libraries are loaded at run time. Linux hasn't been tried on a
real desktop yet, so reports are welcome.

## Features

- **Sunburst and treemap** views with zoom animation, hover highlighting in
  both chart and list, a clickable path bar with sub-folder menus, back/forward
  history and search with filters: `>1gb`, `<10mb`, `*.mov`, `type:video`,
  `older:1y`, `newer:30d`, `is:folder` (combine freely with name words).
- **Color by folder, file type or age**, plus *Largest* (files) and *Types*
  tabs in the sidebar; click a type to list its largest files.
- **Collector**: drag items (or press `C`) to collect them (they dim in the
  chart), then review every
  item with a checkbox before anything moves. Items go to the Trash / Recycle
  Bin, so they can be restored, on a background thread so the window stays
  responsive. If some can't be moved (open in another program, no permission),
  the rest still go and the error says why. Anything that changed on disk
  since the scan stays collected until you rescan. On Windows nothing is ever
  deleted outright where there's no Recycle Bin, and on Linux nothing is copied
  into your home folder's Trash from a disk without a Trash you can use.
- **Rescan in place**: rescan the folder you're in (`Ctrl`/`⌘`+`R`, `F5`, the
  toolbar or a right-click) and the fresh result replaces just that part of the
  map, with a progress bar based on its last size.
- **Saved scans** (opt-in): tick *Keep scan results* on the home screen and
  finished scans are kept (the newest 4, a few hundred MB each), so a disk or
  folder reopens in a fraction of a second with **Open last**. Unticking it
  deletes them.
- **Changes**: scan a disk or folder again and the *Changes* tab shows what grew,
  shrank, appeared or went away since the previous scan, folder by folder;
  *Color: Changes* paints the chart the same way.
- **Cleanup ideas**: the *Cleanup* tab lists places that usually hold space you
  can get back (build output like `node_modules` and Rust `target`, app caches,
  package caches, old installers, year-old downloads, device backups), each
  with a reason and a one-click *Collect* (hover an idea to see its items in
  the chart). Collected items still go through the review.
- **Recent folders** on the home screen, one click to scan again; **pin** the
  ones you check often so they stay (like favorites).
- **Quick Look** (`Space`) and **Get Info** on macOS; *Open*, *Copy path* and
  *Reveal* in every right-click menu; **Eject** for removable disks; drives
  plugged in later appear on the home screen by themselves.
- **Asks before quitting** while a scan runs or the collector holds items.
- **Remembers settings**: view, color mode, sidebar tab, the last folder picked,
  and the window size and position.
- **Hidden and purgeable space**: on a whole-disk scan, space the OS reports as
  used but the scan can't reach (other users' files, system data) is one
  segment, and space macOS frees on demand (caches, local snapshots) another.
  On macOS, **Scan as administrator** (offered next to hidden space) rescans
  with root rights after the system's password prompt.
- **Export to CSV**: the toolbar's *Export* saves the folder you're looking at
  (the whole scan at the top) with paths, kinds, sizes, file counts and dates.

### Scanning

The scanner (`crates/sprawl-core/src/scan.rs`) runs a pool of workers (2 per CPU
core) on a shared last-in-first-out job stack, so the walk goes deep first and
no worker waits on another. Sizes are allocated bytes on disk; hard links count once.

| | How it reads the disk |
|---|---|
| **macOS** | `getattrlistbulk` returns names, sizes, dates and inode numbers for ~1,500 entries per call. APFS clones count once (private size and clone id are fetched only for files flagged as possibly shared). Folders with more than 2,048 entries are listed name-first and their lookups are spread over all workers. System support volumes are measured per volume. Cloud folders (iCloud Drive, Google Drive and other File Provider apps) are scanned for what they keep on disk; scan threads never trigger a download. Without **Full Disk Access** some folders can't be read: the app shows a banner with a button that opens the right settings page, and cloud folders are skipped (they would wait on a consent prompt). |
| **Windows** | Run as **administrator** on an NTFS drive and Bytesprawl reads the drive's file table (MFT) directly: a full `C:` takes seconds. Without admin rights it walks folders with `GetFileInformationByHandleEx`, and the home screen offers to restart elevated. Online-only cloud files count as 0 bytes; paths longer than 260 characters are handled. |
| **Linux** | A portable `std::fs` walk that stays on one file system and skips `/proc`, `/sys`, `/dev` and `/run`. Clippy and every test (including the rendered UI tests) pass on Linux in Docker, but it hasn't been tried on a real Linux desktop yet. |

## Build from source

You need a current stable Rust from [rustup](https://rustup.rs) (the code uses
the 2024 edition) and git; Cargo fetches the UI library,
[Rune](https://github.com/anomalyco/rune), from GitHub at a pinned commit.
Per OS:

- **macOS:** the Xcode command line tools (`xcode-select --install`).
- **Windows:** the MSVC toolchain (rustup's default there), which needs the
  Visual Studio C++ build tools.
- **Linux:** a C toolchain, `pkg-config`, `libxkbcommon-dev` and
  `libwayland-dev` (Debian/Ubuntu names; `libxkbcommon-devel` and
  `wayland-devel` on Fedora).

Then:

```bash
cargo run --release
```

```bash
cargo run --release -- --sample
```

The second command opens a built-in sample disk, handy for trying the UI. A
folder given on the command line (`… --release -- ~/Downloads`) is scanned
straight away.

### macOS app bundle

```bash
scripts/bundle-macos.sh
```

This builds `dist/Bytesprawl.app` (ad-hoc signed, with its icon)
and a zip of it, `dist/Bytesprawl-<version>-macos-<arch>.zip`; pass `universal`
for an arm64 + x86_64 build. Run as an app, Bytesprawl can be given
**Full Disk Access** of its own (System Settings → Privacy & Security → Full
Disk Access) instead of borrowing the terminal's. Because the signature is ad
hoc, macOS ties that permission to the exact build: after rebuilding, remove
and re-add the app there. The icon is drawn by
`cargo run -p bytesprawl --example make_icon --release`.

A copy you built yourself isn't quarantined, so it opens without the
**Open Anyway** step that a downloaded one needs (see [Install](#install)).

### Windows

To build the release zip:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1
```

It writes `dist\Bytesprawl-<version>-windows-x64.zip` (the exe, a short
README.txt and the license).

**Faster scans as administrator.** Started normally, Bytesprawl walks folders.
Run it as administrator (right-click → **Run as administrator**) and whole-drive
scans read the NTFS file table directly instead (C:\ with 1.9 M files: about 9 s
instead of about 26 s, and nothing is unreadable). Folder scans walk first and
switch to the file table only if the walk takes more than about 2 s.

Moving items to the bin uses the Windows **Recycle Bin**, so everything can be
restored from there.

### Logs

Scan diagnostics go to stderr: a heartbeat every 2 s, stall warnings and huge
folders, capped at a few hundred lines per scan. `RUST_LOG` overrides the default
filter (`warn,bytesprawl=info,sprawl_core=info`). On Windows, release builds have
no console window; use a debug build to see the log.

### Keyboard shortcuts

| Key | Action |
|---|---|
| Click / `Enter` | Open a folder |
| Click the center / `Backspace` | Go up one level |
| `↑` `↓`, `Page Up` / `Page Down` | Pick an item in the current folder (list and chart follow) |
| `→` / `←` | Open the picked folder / go up, keeping your place |
| `Alt` + `←` / `→` | Back / forward |
| `C` | Collect the hovered (or picked) item |
| `R` | Reveal the hovered item in Finder / Explorer |
| `Space` | Quick Look the hovered item (macOS) |
| `⌘` + `I` | Get Info (macOS) |
| `Ctrl`/`⌘` + `Backspace` | Collect the hovered (or picked) item |
| `Ctrl`/`⌘` + `R`, `F5` | Rescan the folder you're in |
| `/` or `Ctrl`/`⌘` + `F` | Search |
| `T` | Switch sunburst / treemap |
| `1` `2` `3` `4` | Color by folder / file type / age / changes |
| `Esc` | Clear search, close a dialog |
| `?` | Show all shortcuts |

## Test

```bash
cargo test --workspace --release
```

```bash
cargo clippy --workspace --all-targets --release
```

The UI tests in `crates/bytesprawl-rune/src/tests.rs` drive the app through
Rune's headless runtime with simulated input. There's no CI; clippy and the tests have been run on
macOS, Windows and Linux. `scripts/check-linux.sh` runs the Linux check in
Docker (software Vulkan for the UI tests); `scripts/check-linux.sh clean`
removes its image and cache volumes afterwards. Windows-only tests that use the real Recycle Bin are
marked `#[ignore]`; run them with `cargo test --release -- --ignored` on Windows.
On Linux, the one ignored Trash test needs a disk whose root the user can't
write to; `crates/bytesprawl/tests/linux_trash.rs` says how to set one up.

## Screenshots

```bash
cargo run --features tooling -- --snap docs/screenshots/sample.png --scene sample --size 1200x780 --scale 2
```

A build with the `tooling` feature renders any of the app's scenes headless: `home`, `sample`,
`hover`, `treemap`, `largest`, `types`, `collector`, `review`, `cleanup`,
`changes` and more (see `scenes` in `crates/bytesprawl-rune/src/main.rs`).

## Benchmark a scan

```bash
cargo run -p bytesprawl --example scan_report --release -- ~
```

Pass a mount point (`/`, `C:\`) to scan a whole disk, or any folder. The
report shows the scan time, files per second, phase timings, the biggest
folders, the folders with the most entries and the largest files. Environment
variables: `QUIET=1` (no progress lines), `TIMELINE=1` (one line per second),
`THREADS=n` (worker count), `WIDE=never` (no big-folder splitting, macOS),
`DUMP=rel/path` (list that folder's children), `SAVE=file` (time saving and
reopening the result).

## Layout

- `crates/sprawl-core`: the tree model (a compact arena), the scanner
  (`scan.rs`, with `scan/win.rs` and `scan/win/mft.rs` for Windows), sunburst
  and treemap layouts, formatting, and the sample disk.
- `crates/bytesprawl-rune`: the app, its UI drawn with
  [Rune](https://github.com/anomalyco/rune). Screens only; everything else
  comes from `crates/bytesprawl`.
- `crates/bytesprawl`: the app's model (report, collector rules, duplicates,
  saved scans, colors) and OS
  integrations (disk list, Trash, reveal, folder picker, Full Disk Access,
  admin restart) live in `src/platform/native.rs`.
- `docs/screenshots`: the screenshots in this README.

## Releasing

There's no CI. The one GitHub Actions workflow,
[`release.yml`](.github/workflows/release.yml), only builds the downloads when
a version tag is pushed:

1. Set the version in the workspace `Cargo.toml` and move the *Unreleased*
   notes in `CHANGELOG.md` under a `## <version>` heading (the release notes
   are taken from that section).
2. Run clippy and the tests on macOS and Windows, and `scripts/check-linux.sh`
   for Linux (see [Test](#test)). On Windows also run the `--ignored` tests.
3. Refresh the third-party license notices: `scripts/third-party-licenses.sh`
   (needs `cargo install cargo-about --locked --features cli` once) rewrites
   `THIRD-PARTY-LICENSES.txt` from `Cargo.lock`. Commit it if it changed.
4. Tag the commit and push the tag: `git tag v<version> && git push origin
   v<version>`. The workflow checks the tag matches `Cargo.toml`, builds the
   macOS zip (universal), the Windows zip and a Linux tarball (x86_64, built
   on Ubuntu 22.04), and attaches them with `SHA256SUMS.txt` to a **draft**
   release.
5. Look over the draft on the Releases page and publish it.

Without GitHub Actions, steps 4 and 5 can run on a Mac instead: push the commit (no tag), then `scripts/release-local.sh`.
It builds the same three downloads (macOS signed with the code-signing
identity named in `SIGN_IDENTITY`; Windows cross-built with cargo-xwin; Linux in an Ubuntu
22.04 x86_64 Docker container), writes `SHA256SUMS.txt`, and makes or updates
a draft release with the `CHANGELOG.md` notes. Publishing the draft creates the
tag. `--no-upload` only builds, into `dist/release/v<version>/`; the script's
header lists the one-time setup.

The same scripts build the downloads by hand: `scripts/bundle-macos.sh
universal` on a Mac, `scripts\package-windows.ps1` on Windows and
`scripts/package-linux.sh` on Linux. Each prints its download's SHA-256 and
puts `THIRD-PARTY-LICENSES.txt` in it (inside the app's `Contents/Resources`
on macOS). Running the workflow by hand (Actions → Release → Run workflow)
builds all three as workflow artifacts without making a release.

## License

MIT, see [LICENSE](LICENSE). The crates and fonts built into the app are
listed with their licenses in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).
