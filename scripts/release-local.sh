#!/usr/bin/env bash
# Builds every release download on a Mac and puts them in a draft GitHub
# release: the same files, names and notes as the release workflow
# (.github/workflows/release.yml), without GitHub Actions minutes.
#
#   scripts/release-local.sh             # build all three, then make/update the draft
#   scripts/release-local.sh --no-upload # build only, into dist/release/v<version>/
#   scripts/release-local.sh --only mac,windows   # a subset (with --no-upload)
#
# What it builds, from the current commit:
#   Bytesprawl-<v>-macos-universal.zip  scripts/bundle-macos.sh universal, signed
#                                      with SIGN_IDENTITY (required: a code-signing
#                                      identity's name or SHA-1 in your keychain)
#   Bytesprawl-<v>-windows-x64.zip      cross-built with cargo-xwin (MSVC target,
#                                      C runtime linked in, icon and manifest embedded)
#   Bytesprawl-<v>-linux-x86_64.tar.gz  scripts/package-linux.sh in an Ubuntu 22.04
#                                      x86_64 container (Docker, emulated on Apple silicon)
#   SHA256SUMS.txt
#
# The draft is titled "Bytesprawl <v>", its notes are the "## <v>" section of
# CHANGELOG.md, and it targets the current commit. No tag is pushed: GitHub
# creates the tag v<v> when the draft is published. Running again replaces the
# draft's files and notes; a published release is never touched.
#
# Needs, once:
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-msvc
#   brew install llvm lld gh && cargo install --locked cargo-xwin
#   Docker Desktop, running (for Linux), and `gh auth login`.
# cargo-xwin downloads Microsoft's CRT and Windows SDK headers on first use
# (~/Library/Caches/cargo-xwin), which accepts Microsoft's license for them.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$(pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
TAG="v$VERSION"
OUT="$ROOT/dist/release/$TAG"
SIGN_IDENTITY=${SIGN_IDENTITY:-}
LINUX_IMAGE=ubuntu:22.04

UPLOAD=1
ONLY=mac,windows,linux
while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-upload) UPLOAD=0 ;;
    --only) ONLY=$2; shift ;;
    -h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option $1 (see --help)" >&2; exit 2 ;;
  esac
  shift
done
want() { [[ ",$ONLY," == *",$1,"* ]]; }
die() { echo "error: $*" >&2; exit 1; }
step() { printf '\n==> %s\n' "$*"; }

# ---------------------------------------------------------------- checks first
[[ $(uname -s) == Darwin ]] || die "run this on a Mac"
if ((UPLOAD)); then
  [[ $ONLY == mac,windows,linux ]] || die "--only needs --no-upload: a release gets all three downloads"
  [[ -z $(git status --porcelain) ]] || die "uncommitted changes; a release is built from a pushed commit"
  git fetch -q origin
  [[ -n $(git branch -r --contains HEAD) ]] || die "HEAD isn't on GitHub yet; push it first"
  # Notes from CHANGELOG.md: the section under "## <version>", up to the next "## ".
  NOTES=$(awk -v v="$VERSION" '/^## / { if (found) exit; if ($2 == v) { found = 1; next } } found' CHANGELOG.md)
  [[ -n ${NOTES//[[:space:]]/} ]] || die "no '## $VERSION' section in CHANGELOG.md for the release notes"
  command -v gh >/dev/null || die "gh missing: brew install gh"
  gh auth status >/dev/null 2>&1 || die "gh isn't signed in: gh auth login"
  if STATE=$(gh release view "$TAG" --json isDraft --jq .isDraft 2>/dev/null); then
    [[ $STATE == true ]] || die "release $TAG is already published; bump the version"
  fi
fi
if want mac; then
  # No -v: a self-signed identity is listed as
  # CSSMERR_TP_NOT_TRUSTED and hidden by -v, but codesign signs with it fine.
  [[ -n "$SIGN_IDENTITY" ]] || die "set SIGN_IDENTITY to your code-signing identity (name or SHA-1)"
  security find-identity -p codesigning | grep -qF "$SIGN_IDENTITY" \
    || die "no codesigning identity '$SIGN_IDENTITY' in the keychain (set SIGN_IDENTITY)"
fi
if want windows; then
  command -v cargo-xwin >/dev/null || die "cargo-xwin missing: cargo install --locked cargo-xwin"
  # Homebrew's llvm is keg-only: clang-cl and llvm-rc aren't on PATH by default.
  # lld-link is in its own formula, lld (llvm no longer ships it).
  if ! command -v llvm-rc >/dev/null && command -v brew >/dev/null; then
    PATH="$(brew --prefix llvm)/bin:$PATH"
  fi
  for t in clang-cl llvm-rc llvm-readobj; do
    command -v $t >/dev/null || die "$t missing: brew install llvm"
  done
  command -v lld-link >/dev/null || die "lld-link missing: brew install lld"
fi
if want linux; then
  docker info >/dev/null 2>&1 || die "Docker isn't running (needed for the Linux build)"
fi
TARGETS=()
want mac && TARGETS+=(aarch64-apple-darwin x86_64-apple-darwin)
want windows && TARGETS+=(x86_64-pc-windows-msvc)
if ((${#TARGETS[@]})); then
  installed=$(rustup target list --installed)
  for t in "${TARGETS[@]}"; do
    grep -qx "$t" <<<"$installed" || die "Rust target $t missing: rustup target add $t"
  done
fi

rm -rf "$OUT"
mkdir -p "$OUT"
echo "Building Bytesprawl $VERSION from $(git rev-parse --short HEAD) into $OUT"

# ----------------------------------------------------------------------- macOS
if want mac; then
  step "macOS (universal, signed with '$SIGN_IDENTITY')"
  SIGN_IDENTITY="$SIGN_IDENTITY" scripts/bundle-macos.sh universal
  mv "dist/Bytesprawl-$VERSION-macos-universal.zip" "$OUT/"
fi

# --------------------------------------------------------------------- Windows
if want windows; then
  step "Windows (x64, cross-built with cargo-xwin)"
  # As in package-windows.ps1: C runtime linked in, its own target folder.
  WTARGET="$ROOT/target/xwin"
  LOG=$(mktemp)
  RUSTFLAGS='-C target-feature=+crt-static' cargo xwin build --locked --release \
    -p bytesprawl-rune --target x86_64-pc-windows-msvc --target-dir "$WTARGET" 2>&1 | tee "$LOG"
  # build.rs only warns when it can't embed the icon and manifest off Windows;
  # a release needs them (long paths, DPI awareness, the icon).
  if grep -q "Windows resources .* not embedded" "$LOG"; then
    die "the icon and manifest weren't embedded in Bytesprawl.exe (see the warning above)"
  fi
  EXE="$WTARGET/x86_64-pc-windows-msvc/release/bytesprawl-rune.exe"
  RES=$(llvm-readobj --coff-resources "$EXE")
  grep -q "Type: MANIFEST" <<<"$RES" || die "Bytesprawl.exe has no manifest resource"
  grep -q "Type: ICON" <<<"$RES" || die "Bytesprawl.exe has no icon resource"
  if llvm-readobj --coff-imports "$EXE" | grep -iqE 'Name: (vcruntime|msvcp|api-ms-win-crt)'; then
    die "Bytesprawl.exe still depends on the Visual C++ runtime"
  fi

  NAME="Bytesprawl-$VERSION-windows-x64"
  STAGE="$ROOT/dist/$NAME"
  rm -rf "$STAGE"
  mkdir -p "$STAGE"
  cp "$EXE" "$STAGE/Bytesprawl.exe"
  cp LICENSE "$STAGE/LICENSE.txt"
  cp THIRD-PARTY-LICENSES.txt "$STAGE/"
  # The README package-windows.ps1 writes, with Windows line endings.
  sed "s/@VERSION@/$VERSION/" scripts/windows-readme.txt | perl -pe 's/\n/\r\n/' >"$STAGE/README.txt"
  # Like Compress-Archive: the files at the top of the zip, no folder.
  (cd "$STAGE" && zip -q -X -r "$OUT/$NAME.zip" .)
fi

# ----------------------------------------------------------------------- Linux
if want linux; then
  step "Linux (x86_64, Ubuntu 22.04 in Docker)"
  # The source is mounted read-write so package-linux.sh can write dist/, but
  # target/ and the Rust install live in volumes, apart from the Mac's builds.
  docker run --rm --platform linux/amd64 \
    -v "$ROOT":/src \
    -v bytesprawl-release-linux-target:/src/target \
    -v bytesprawl-release-linux-rustup:/root/.rustup \
    -v bytesprawl-release-linux-cargo:/root/.cargo \
    -w /src "$LINUX_IMAGE" bash -c '
      set -euo pipefail
      export DEBIAN_FRONTEND=noninteractive PATH=/root/.cargo/bin:$PATH
      apt-get update -qq >/dev/null
      apt-get install -y -qq curl ca-certificates build-essential pkg-config git \
        libxkbcommon-dev libwayland-dev >/dev/null
      if ! command -v rustup >/dev/null; then
        curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain stable
      fi
      rustup update stable --no-self-update >/dev/null 2>&1 && rustup default stable >/dev/null
      rustc --version
      scripts/package-linux.sh
    '
  mv "dist/Bytesprawl-$VERSION-linux-x86_64.tar.gz" "$OUT/"
fi

# ------------------------------------------------------------------- checksums
step "Checksums"
(cd "$OUT" && shasum -a 256 Bytesprawl-* | tee SHA256SUMS.txt)

if ((!UPLOAD)); then
  echo
  echo "Built into $OUT (not uploaded)."
  exit 0
fi

# ------------------------------------------------------------- draft release
step "Draft release $TAG"
NOTES_FILE="$OUT/../notes-$TAG.md"
printf '%s\n' "$NOTES" >"$NOTES_FILE"
SHA=$(git rev-parse HEAD)
if gh release view "$TAG" >/dev/null 2>&1; then
  gh release edit "$TAG" --draft --target "$SHA" --title "Bytesprawl $VERSION" --notes-file "$NOTES_FILE"
  gh release upload "$TAG" "$OUT"/* --clobber
else
  gh release create "$TAG" "$OUT"/* --draft --target "$SHA" \
    --title "Bytesprawl $VERSION" --notes-file "$NOTES_FILE"
fi
echo
echo "Draft: $(gh release view "$TAG" --json url --jq .url)"
echo "Look it over on GitHub and publish it there; publishing creates the tag $TAG at $(git rev-parse --short HEAD)."
