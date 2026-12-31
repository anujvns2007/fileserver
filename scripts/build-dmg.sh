#!/bin/sh
# Build PhotoSync.app (macOS) and package it as a .dmg.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release --bin fileserver --bin deskapp
APP="$ROOT/dist/PhotoSync.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
[ -f icons/PhotoSync.icns ] && cp icons/PhotoSync.icns "$APP/Contents/Resources/PhotoSync.icns"
cp target/release/deskapp "$APP/Contents/MacOS/PhotoSync"
cp target/release/fileserver "$APP/Contents/MacOS/fileserver"
cp -R desktop "$APP/Contents/Resources/desktop"
cp -R assets "$APP/Contents/Resources/assets"
[ -d certs ] && cp -R certs "$APP/Contents/Resources/certs"
mkdir -p "$APP/Contents/Resources/scripts" && cp scripts/renew-cert.sh "$APP/Contents/Resources/scripts/"
cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>PhotoSync</string>
  <key>CFBundleIdentifier</key><string>local.photosync.desktop</string>
  <key>CFBundleVersion</key><string>0.1.0</string>
  <key>CFBundleExecutable</key><string>PhotoSync</string>
  <key>CFBundleIconFile</key><string>PhotoSync</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Photo Sync uses the microphone for voice search.</string>
</dict></plist>
PLIST
mkdir -p dist
rm -f dist/PhotoSync.dmg
hdiutil create -volname PhotoSync -srcfolder "$APP" -ov -format UDZO dist/PhotoSync.dmg >/dev/null
echo "Built $ROOT/dist/PhotoSync.dmg"
