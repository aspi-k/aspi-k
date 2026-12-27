#!/usr/bin/env bash
# Build a Debian package from a built aspi-k binary.
# Usage: packaging/build-deb.sh <binary> <version> [outdir]
set -euo pipefail

BINARY="${1:?usage: build-deb.sh <binary> <version> [outdir]}"
VERSION="${2:?usage: build-deb.sh <binary> <version> [outdir]}"
OUTDIR="${3:-dist-packages}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

case "$(uname -m)" in
  x86_64|amd64) ARCH=amd64 ;;
  aarch64|arm64) ARCH=arm64 ;;
  *) ARCH="$(dpkg --print-architecture 2>/dev/null || uname -m)" ;;
esac

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

install -Dm755 "$BINARY" "$STAGE/usr/bin/aspi-k"
ln -s aspi-k "$STAGE/usr/bin/buff"
install -Dm644 "$ROOT/packaging/aspi-k.desktop" "$STAGE/usr/share/applications/aspi-k.desktop"
install -Dm644 "$ROOT/packaging/com.aspik.terminal.metainfo.xml" \
  "$STAGE/usr/share/metainfo/com.aspik.terminal.metainfo.xml"
for entry in \
  16:aspi-k-16.png 24:aspi-k-24.png 32:aspi-k-32.png 48:aspi-k-48.png \
  64:aspi-k-64.png 128:aspi-k-128.png 256:aspi-k-256.png \
  512:aspi-k.png 1024:aspi-k-1024.png; do
  size="${entry%%:*}"
  file="${entry#*:}"
  install -Dm644 "$ROOT/packaging/$file" \
    "$STAGE/usr/share/icons/hicolor/${size}x${size}/apps/aspi-k.png"
done
install -Dm644 "$ROOT/README.md" "$STAGE/usr/share/doc/aspi-k/README.md"
install -Dm644 "$ROOT/LICENSE" "$STAGE/usr/share/doc/aspi-k/LICENSE"
install -Dm644 "$ROOT/CHANGELOG.md" "$STAGE/usr/share/doc/aspi-k/CHANGELOG.md"
install -Dm644 "$ROOT/shell/aspi-k.bash" "$STAGE/usr/share/aspi-k/shell/aspi-k.bash"
install -Dm644 "$ROOT/shell/aspi-k.zsh" "$STAGE/usr/share/aspi-k/shell/aspi-k.zsh"
install -Dm644 "$ROOT/shell/aspi-k.fish" "$STAGE/usr/share/aspi-k/shell/aspi-k.fish"
install -Dm644 "$ROOT/shell/aspi-k.ps1" "$STAGE/usr/share/aspi-k/shell/aspi-k.ps1"

INSTALLED_SIZE="$(du -sk "$STAGE/usr" | cut -f1)"
mkdir -p "$STAGE/DEBIAN"
cat > "$STAGE/DEBIAN/control" <<CONTROL
Package: aspi-k
Version: $VERSION
Section: x11
Priority: optional
Architecture: $ARCH
Installed-Size: $INSTALLED_SIZE
Maintainer: Gaurav Singh <hello@aspi-k.com>
Recommends: xdg-utils
Depends: libc6, libfontconfig1, libfreetype6, libwayland-client0, libxkbcommon0, libvulkan1, libegl1, libgl1, libx11-6, libxcursor1, libxi6, libxrandr2, libxcb1, libxcb-render0, libxcb-shape0, libxcb-xfixes0, libxcb-shm0, libxkbcommon-x11-0, libxcb-xkb1, libxcb-image0, libxcb-keysyms1, libxcb-icccm4, libxcb-xinput0, libxcb-cursor0
Description: GPU-accelerated terminal emulator built on GPUI
 aspi-k is a native terminal emulator with tabs, splits, profiles, SSH,
 themes and workspaces, written in Rust with GPU painting via GPUI.
Homepage: https://aspi-k.com
CONTROL

cat > "$STAGE/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
POSTINST
cat > "$STAGE/DEBIAN/postrm" <<'POSTRM'
#!/bin/sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
exit 0
POSTRM
chmod 755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"

mkdir -p "$OUTDIR"
OUT="$OUTDIR/aspi-k_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$STAGE" "$OUT" >/dev/null
echo "$OUT"
