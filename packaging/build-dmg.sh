#!/usr/bin/env bash
# Build a macOS disk image from a built aspi-k binary. Run on macOS (hdiutil).
# Usage: [ARCH=arm64|x86_64] packaging/build-dmg.sh <binary> <version> [outdir]
set -euo pipefail

BINARY="${1:?usage: build-dmg.sh <binary> <version> [outdir]}"
VERSION="${2:?usage: build-dmg.sh <binary> <version> [outdir]}"
OUTDIR="${3:-dist-packages}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="${ARCH:-$(uname -m)}"

if ! command -v hdiutil >/dev/null 2>&1; then
  echo "error: hdiutil not found; DMG creation requires macOS" >&2
  exit 1
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
VOL="$STAGE/aspi-k-$VERSION"
mkdir -p "$VOL" "$OUTDIR"

APP="$VOL/aspi-k.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m755 "$BINARY" "$APP/Contents/MacOS/aspi-k"
ln -s aspi-k "$APP/Contents/MacOS/buff"
ICON_SOURCE="$ROOT/packaging/aspi-k-1024.png"
[ -f "$ICON_SOURCE" ] || ICON_SOURCE="$ROOT/packaging/aspi-k.png"
if command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  ICONSET="$STAGE/aspi-k.iconset"
  mkdir -p "$ICONSET"
  for size in 16 32 128 256 512; do
    if sips -z "$size" "$size" "$ICON_SOURCE" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null 2>&1; then
      sips -z "$((size * 2))" "$((size * 2))" "$ICON_SOURCE" \
        --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null 2>&1 || true
    fi
  done
  iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/aspi-k.icns" >/dev/null 2>&1 || true
fi
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>aspi-k</string>
  <key>CFBundleDisplayName</key><string>aspi-k</string>
  <key>CFBundleIdentifier</key><string>com.aspi-k.terminal</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleExecutable</key><string>aspi-k</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>aspi-k</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST
install -m644 "$ROOT/README.md" "$VOL/README.md"
install -m644 "$ROOT/LICENSE" "$VOL/LICENSE"
install -m644 "$ROOT/CHANGELOG.md" "$VOL/CHANGELOG.md"
ln -s /Applications "$VOL/Applications"
if [ -f "$APP/Contents/Resources/aspi-k.icns" ]; then
  install -m644 "$APP/Contents/Resources/aspi-k.icns" "$VOL/.VolumeIcon.icns"
  if command -v SetFile >/dev/null 2>&1; then
    SetFile -a C "$VOL" >/dev/null 2>&1 || true
  fi
fi

OUT="$OUTDIR/aspi-k-${VERSION}-${ARCH}.dmg"
hdiutil create -volname "aspi-k $VERSION" -srcfolder "$VOL" -ov -format UDZO "$OUT" >/dev/null
echo "$OUT"
