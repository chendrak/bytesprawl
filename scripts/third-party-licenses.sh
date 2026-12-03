#!/usr/bin/env bash
# Writes THIRD-PARTY-LICENSES.txt: the licenses of every crate built into the
# app (crates/bytesprawl-rune) and of the fonts Rune bundles. The packaging scripts copy it into the
# downloads, so run this (and commit the result) whenever Cargo.lock changes.
#
#   cargo install cargo-about --locked --features cli   # once
#   scripts/third-party-licenses.sh
#
# Settings are in about.toml: dev and build dependencies are left out, and the
# crates of every platform Bytesprawl ships on are listed, so one file serves
# all the downloads.
set -euo pipefail

cd "$(dirname "$0")/.."
OUT=THIRD-PARTY-LICENSES.txt
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

# Rune's embedded fonts (its `embedded-fonts` feature): Inter and IBM Plex Mono,
# both OFL, with their notices in the rune crate's assets folder.
RUNE_FONTS=$(cargo metadata --format-version 1 --locked | python3 -c '
import json, os, sys
for p in json.load(sys.stdin)["packages"]:
    if p["name"] == "rune" and p["source"] and p["source"].startswith("git+"):
        print(os.path.join(os.path.dirname(p["manifest_path"]), "assets"))')
[[ -f "$RUNE_FONTS/Inter-LICENSE.txt" ]] || { echo "Rune's font licenses not found; run cargo fetch" >&2; exit 1; }

{
  cat <<HEAD
Bytesprawl $VERSION includes the following third-party software. Bytesprawl
itself is MIT licensed (LICENSE.txt).

Fonts (bundled by Rune, in its assets folder):
  Inter               SIL Open Font License 1.1, below
  IBM Plex Mono       SIL Open Font License 1.1, below

================================================================================
Inter font

$(cat "$RUNE_FONTS/Inter-LICENSE.txt")

================================================================================
IBM Plex Mono font

$(cat "$RUNE_FONTS/IBMPlexMono-LICENSE.txt")

HEAD
  cargo about generate --locked -m crates/bytesprawl-rune/Cargo.toml -c about.toml scripts/licenses/about.hbs
} >"$OUT"
echo "Wrote $OUT ($(du -h "$OUT" | cut -f1))"
