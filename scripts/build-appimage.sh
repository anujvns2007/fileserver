#!/bin/sh
# Build a Linux AppImage (run on Linux; uses appimagetool).
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
cargo build --release --bin fileserver --bin deskapp
APPDIR="$ROOT/dist/PhotoSync.AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/photosync"
cp target/release/deskapp "$APPDIR/usr/bin/photosync"
cp target/release/fileserver "$APPDIR/usr/bin/fileserver"
cp -R desktop "$APPDIR/usr/share/photosync/desktop"
cp -R assets "$APPDIR/usr/share/photosync/assets"
[ -d certs ] && cp -R certs "$APPDIR/usr/share/photosync/certs"
mkdir -p "$APPDIR/usr/share/icons/hicolor/512x512/apps" && cp icons/icon-512.png "$APPDIR/usr/share/icons/hicolor/512x512/apps/photosync.png"
cp icons/icon-512.png "$APPDIR/photosync.png"
printf '[Desktop Entry]\nName=Photo Sync\nExec=photosync\nIcon=photosync\nType=Application\nCategories=Utility;\n' > "$APPDIR/photosync.desktop"
printf '#!/bin/sh\nHERE="$(dirname "$(readlink -f "$0")")"\ncd "$HERE/usr/share/photosync" && exec "$HERE/usr/bin/photosync" "$@"\n' > "$APPDIR/AppRun"
chmod +x "$APPDIR/AppRun"
ARCH=$(uname -m)
case "$ARCH" in x86_64) A=x86_64 ;; aarch64|arm64) A=aarch64 ;; *) A=$ARCH ;; esac
appimagetool "$APPDIR" "$ROOT/dist/PhotoSync-$A.AppImage"
echo "Built dist/PhotoSync-$A.AppImage"
