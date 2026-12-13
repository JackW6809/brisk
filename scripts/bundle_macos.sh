#!/bin/sh
# Builds Brisk and wraps it as target/release/Brisk.app (macOS).
# Usage: scripts/bundle_macos.sh   (from the project folder)
# BRISK_MANIFEST (default Cargo.toml) and BRISK_BIN (default brisk) pick
# another crate and binary to wrap, for builds that add plugins; the
# executable inside the app is always called brisk. BRISK_TARGETS, a
# space-separated list of Rust targets (such as "aarch64-apple-darwin
# x86_64-apple-darwin"), builds each one and joins them into one universal
# binary; without it the build is for this Mac only.
set -eu
cd "$(dirname "$0")/.."
MANIFEST=${BRISK_MANIFEST:-Cargo.toml}
BIN=${BRISK_BIN:-brisk}
TARGETS=${BRISK_TARGETS:-}
# Built from the manifest's folder, so its .cargo/config.toml applies.
if [ -z "$TARGETS" ]; then
  (cd "$(dirname "$MANIFEST")" && cargo build --release --bin "$BIN")
else
  for t in $TARGETS; do
    (cd "$(dirname "$MANIFEST")" && cargo build --release --bin "$BIN" --target "$t")
  done
fi
# Where cargo put the build: a .cargo/config.toml (such as the shared one
# for worktrees) may move it out of target/. The app itself still goes in
# this folder's target/release.
BUILD_DIR=$(cd "$(dirname "$MANIFEST")" && cargo metadata --format-version 1 --no-deps --offline |
  sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP=target/release/Brisk.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
if [ -z "$TARGETS" ]; then
  cp "${BUILD_DIR:-target}/release/$BIN" "$APP/Contents/MacOS/brisk"
else
  set --
  for t in $TARGETS; do set -- "$@" "${BUILD_DIR:-target}/$t/release/$BIN"; done
  lipo -create "$@" -output "$APP/Contents/MacOS/brisk"
fi
# Finder icon: every size macOS wants, from assets/icon.png.
SET=target/release/brisk.iconset
rm -rf "$SET" && mkdir -p "$SET"
for s in 16 32 128 256 512; do
  sips -z $s $s assets/icon.png --out "$SET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) assets/icon.png --out "$SET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$SET" -o "$APP/Contents/Resources/brisk.icns"
rm -rf "$SET"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Brisk</string>
<key>CFBundleDisplayName</key><string>Brisk</string>
<key>CFBundleIdentifier</key><string>local.brisk</string>
<key>CFBundleExecutable</key><string>brisk</string>
<key>CFBundleIconFile</key><string>brisk</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>$VERSION</string>
<key>CFBundleShortVersionString</key><string>$VERSION</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSLocationUsageDescription</key><string>Brisk shows your location on the map when you press the location button.</string>
<key>NSLocationWhenInUseUsageDescription</key><string>Brisk shows your location on the map when you press the location button.</string>
</dict></plist>
PLIST
# Signed with your Apple Development certificate when you have one, so the
# signature stays the same from build to build: macOS then remembers
# permissions (location) and lets Brisk read its sign-ins in the Keychain
# without asking again after every rebuild. BRISK_SIGN_IDENTITY picks
# another identity; without one the app is signed ad hoc, and macOS asks
# again after each build. A Developer ID identity (named or found by its
# SHA-1 hash) signs for notarisation; see below.
IDENTITY=${BRISK_SIGN_IDENTITY:-$(security find-identity -v -p codesigning 2>/dev/null | awk '/"Apple Development: / { print $2; exit }')}
# A Developer ID identity (for apps given to other people) also turns on the
# hardened runtime and a secure timestamp, which notarisation requires.
if [ -n "$IDENTITY" ] && security find-identity -v -p codesigning 2>/dev/null |
    grep -F "$IDENTITY" | grep -q '"Developer ID Application: '; then
  codesign --force --deep --options runtime --timestamp \
    --entitlements assets/macos/Brisk.entitlements -s "$IDENTITY" "$APP"
elif [ -n "$IDENTITY" ]; then
  codesign --force --deep -s "$IDENTITY" "$APP"
else
  echo "No Apple Development certificate: signing ad hoc (macOS will ask for Keychain access after each build)" >&2
  codesign --force --deep -s - "$APP"
fi
echo "Built $APP"
