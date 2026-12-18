#!/usr/bin/env bash
# Build an AppImage from a built aspi-k binary.
# Usage: [APPIMAGETOOL=/path/to/appimagetool] [ARCH=x86_64] packaging/build-appimage.sh <binary> <version> [outdir]
set -euo pipefail

BINARY="${1:?usage: build-appimage.sh <binary> <version> [outdir]}"
VERSION="${2:?usage: build-appimage.sh <binary> <version> [outdir]}"
OUTDIR="${3:-dist-packages}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ARCH="${ARCH:-x86_64}"
APPIMAGETOOL="${APPIMAGETOOL:-appimagetool}"

if ! command -v "$APPIMAGETOOL" >/dev/null 2>&1 && [ ! -x "$APPIMAGETOOL" ]; then
  echo "error: appimagetool not found (set APPIMAGETOOL or install appimagetool)" >&2
  exit 1
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
APPDIR="$STAGE/aspi-k.AppDir"
mkdir -p "$APPDIR/usr/bin" "$OUTDIR"

install -Dm755 "$BINARY" "$APPDIR/usr/bin/aspi-k"
ln -s aspi-k "$APPDIR/usr/bin/buff"
install -Dm644 "$ROOT/packaging/aspi-k.desktop" "$APPDIR/aspi-k.desktop"
install -Dm644 "$ROOT/packaging/com.aspik.terminal.metainfo.xml" \
  "$APPDIR/usr/share/metainfo/com.aspik.terminal.metainfo.xml"
install -Dm644 "$ROOT/packaging/aspi-k.png" "$APPDIR/aspi-k.png"
ln -sf aspi-k.png "$APPDIR/.DirIcon"
for entry in \
  16:aspi-k-16.png 24:aspi-k-24.png 32:aspi-k-32.png 48:aspi-k-48.png \
  64:aspi-k-64.png 128:aspi-k-128.png 256:aspi-k-256.png \
  512:aspi-k.png 1024:aspi-k-1024.png; do
  size="${entry%%:*}"
  file="${entry#*:}"
  install -Dm644 "$ROOT/packaging/$file" \
    "$APPDIR/usr/share/icons/hicolor/${size}x${size}/apps/aspi-k.png"
done
install -Dm644 "$ROOT/README.md" "$APPDIR/usr/share/doc/aspi-k/README.md"
install -Dm644 "$ROOT/LICENSE" "$APPDIR/usr/share/doc/aspi-k/LICENSE"
install -Dm644 "$ROOT/CHANGELOG.md" "$APPDIR/usr/share/doc/aspi-k/CHANGELOG.md"
cat > "$APPDIR/AppRun" <<'APPRUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/aspi-k" "$@"
APPRUN
chmod +x "$APPDIR/AppRun"

OUT="$OUTDIR/aspi-k-${VERSION}-${ARCH}.AppImage"
ARCH="$ARCH" APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGETOOL" --no-appstream "$APPDIR" "$OUT"
echo "$OUT"
