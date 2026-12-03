#!/usr/bin/env bash
# Builds Bytesprawl for Linux and packs it into
# dist/Bytesprawl-<version>-linux-<arch>.tar.gz: the binary, a short README.txt,
# LICENSE.txt and THIRD-PARTY-LICENSES.txt.
#
#   scripts/package-linux.sh
#
# The binary links glibc dynamically, so it runs on distributions with the
# same or a newer glibc than the build machine (the release workflow builds on
# Ubuntu 22.04). Building needs libxkbcommon-dev and libwayland-dev; X11,
# Wayland, xkbcommon and Vulkan/GL libraries are loaded at run time.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$(pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
NAME="Bytesprawl-$VERSION-linux-$(uname -m)"
STAGE="$ROOT/dist/$NAME"

# The app the releases ship: the Rune one (crates/bytesprawl-rune), packed as `bytesprawl`.
cargo build --locked --release -p bytesprawl-rune

rm -rf "$STAGE"
mkdir -p "$STAGE"
cp target/release/bytesprawl-rune "$STAGE/bytesprawl"
strip "$STAGE/bytesprawl" 2>/dev/null || true
cp LICENSE "$STAGE/LICENSE.txt"
cp THIRD-PARTY-LICENSES.txt "$STAGE/"
cat >"$STAGE/README.txt" <<TXT
Bytesprawl $VERSION for Linux ($(uname -m))

See what fills your disk, then clear it out.

Run ./bytesprawl (from a file manager or a terminal). It needs an X11 or
Wayland desktop and a Vulkan or OpenGL driver, which desktop distributions
have. There's nothing to install.

- Pick a disk, a folder (Scan a folder, or drop one onto the window), or the
  sample disk. Pass a folder on the command line to scan it straight away.
- Drag what you want gone into the collector at the bottom, review, and move
  it to the Trash, where everything can be restored from.
TXT

TAR="$ROOT/dist/$NAME.tar.gz"
tar -C "$ROOT/dist" -czf "$TAR" "$NAME"
echo "Packed $TAR ($(du -h "$TAR" | cut -f1)), SHA-256 $(sha256sum "$TAR" | cut -d' ' -f1)"
