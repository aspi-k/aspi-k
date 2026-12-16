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

install -m755 "$BINARY" "$VOL/aspi-k"
install -m644 "$ROOT/README.md" "$VOL/README.md"
install -m644 "$ROOT/LICENSE" "$VOL/LICENSE"
install -m644 "$ROOT/CHANGELOG.md" "$VOL/CHANGELOG.md"
ln -s /Applications "$VOL/Applications"

OUT="$OUTDIR/aspi-k-${VERSION}-${ARCH}.dmg"
hdiutil create -volname "aspi-k $VERSION" -srcfolder "$VOL" -ov -format UDZO "$OUT" >/dev/null
echo "$OUT"
