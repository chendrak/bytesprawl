#!/usr/bin/env bash
# Builds Bytesprawl.app (release, ad-hoc signed) into dist/, and a zip of it
# for a release (dist/Bytesprawl-<version>-macos-<arch>.zip).
#
#   scripts/bundle-macos.sh            # app for this Mac's architecture
#   scripts/bundle-macos.sh universal  # arm64 + x86_64 (needs both rustup targets)
#   SIGN_IDENTITY="Developer ID Application: ..." scripts/bundle-macos.sh
#                                      # sign with a certificate from the keychain
#
# Why a bundle: Full Disk Access is granted per app. Run from a terminal,
# Bytesprawl inherits the terminal's access; as Bytesprawl.app it can be given
# its own. By default the signature is ad hoc, so macOS ties that access to
# this exact build: after rebuilding, grant it again (remove and re-add the
# app). Signed with a real certificate (SIGN_IDENTITY: a name or SHA-1 from
# `security find-identity -p codesigning`; a self-signed one shows as not
# trusted, which is fine), the grant survives rebuilds.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$(pwd)
NAME=Bytesprawl
BUNDLE_ID=${BUNDLE_ID:-io.github.chendrak.bytesprawl}
SIGN_IDENTITY=${SIGN_IDENTITY:--}
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP="$ROOT/dist/$NAME.app"
PKG=bytesprawl-rune

if [[ "${1:-}" == universal ]]; then
  for t in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --locked --release -p "$PKG" --target "$t"
  done
  BIN=$(mktemp -d)/bytesprawl
  lipo -create -output "$BIN" "target/aarch64-apple-darwin/release/$PKG" "target/x86_64-apple-darwin/release/$PKG"
else
  cargo build --locked --release -p "$PKG"
  BIN="target/release/$PKG"
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/bytesprawl"
cp LICENSE "$APP/Contents/Resources/LICENSE.txt"
cp THIRD-PARTY-LICENSES.txt "$APP/Contents/Resources/"

# Icon: every size iconutil expects, scaled from the 1024 px master.
ICONSET=$(mktemp -d)/$NAME.iconset
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s crates/bytesprawl/assets/icon.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) crates/bytesprawl/assets/icon.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/$NAME.icns"

cat >"$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundleDisplayName</key><string>$NAME</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleExecutable</key><string>bytesprawl</string>
  <key>CFBundleIconFile</key><string>$NAME</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSHumanReadableCopyright</key><string>MIT licensed</string>
</dict>
</plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null

if [[ "$SIGN_IDENTITY" == - ]]; then
  codesign --force --sign - --timestamp=none "$APP"
else
  # Hardened runtime, as notarization will want; Bytesprawl needs no entitlements.
  codesign --force --sign "$SIGN_IDENTITY" --options runtime --timestamp=none "$APP"
fi
codesign --verify --strict "$APP"
echo "Built $APP ($VERSION, $(lipo -archs "$APP/Contents/MacOS/bytesprawl"))"

# ditto keeps the bundle's signature and attributes, which a plain zip can lose.
if [[ "${1:-}" == universal ]]; then ARCH=universal; else ARCH=$(uname -m); fi
ZIP="$ROOT/dist/$NAME-$VERSION-macos-$ARCH.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"
echo "Packed $ZIP ($(du -h "$ZIP" | cut -f1)), SHA-256 $(shasum -a 256 "$ZIP" | cut -d' ' -f1)"
