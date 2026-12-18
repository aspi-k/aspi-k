#!/usr/bin/env bash
# Smoke-test a built aspi-k binary's CLI, desktop integration and .deb layout.
# Usage: packaging/smoke.sh [path/to/aspi-k]
# Network update checks are only run when ASPI_SMOKE_NETWORK=1.
set -euo pipefail

BINARY="${1:-target/release/aspi-k}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if [[ ! -x "$BINARY" ]]; then
  echo "smoke: binary not found or not executable: $BINARY" >&2
  echo "build it first, e.g. cargo build --release -p aspi-k" >&2
  exit 2
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "$ROOT/packaging/aspi-k.desktop"
fi
if command -v appstreamcli >/dev/null 2>&1; then
  appstreamcli validate --no-net "$ROOT/packaging/com.aspik.terminal.metainfo.xml" >/dev/null
fi

echo "smoke: version"
"$BINARY" --version | grep -q '^aspi-k '

echo "smoke: desktop entry installation"
HOME="$TMP/home" XDG_DATA_HOME="$TMP/data" "$BINARY" --install-desktop >/dev/null
DESKTOP="$TMP/data/applications/aspi-k.desktop"
[[ -s "$DESKTOP" ]]
grep -q '^Exec=' "$DESKTOP"
grep -q '^Icon=aspi-k' "$DESKTOP"
for size in 16 24 32 48 64 128 256 512 1024; do
  [[ -s "$TMP/data/icons/hicolor/${size}x${size}/apps/aspi-k.png" ]]
done

if [[ "$(uname -s)" == Linux ]] && command -v dpkg-deb >/dev/null 2>&1; then
  echo "smoke: .deb layout"
  OUT="$TMP/deb"
  DEB="$(packaging/build-deb.sh "$BINARY" 0.0.0-smoke "$OUT")"
  [[ -s "$DEB" ]]
  dpkg-deb -I "$DEB" | grep -q '^ Package: aspi-k$'
  CONTENTS="$(dpkg-deb -c "$DEB")"
  grep -q '/usr/bin/aspi-k$' <<<"$CONTENTS"
  grep -q '/usr/bin/buff -> aspi-k$' <<<"$CONTENTS"
  grep -q '/usr/share/applications/aspi-k.desktop$' <<<"$CONTENTS"
  grep -q '/usr/share/metainfo/com.aspik.terminal.metainfo.xml$' <<<"$CONTENTS"
  grep -q '/usr/share/icons/hicolor/256x256/apps/aspi-k.png$' <<<"$CONTENTS"
  grep -q '/usr/share/aspi-k/shell/aspi-k.bash$' <<<"$CONTENTS"
fi

if [[ "${ASPI_SMOKE_NETWORK:-0}" == 1 ]]; then
  echo "smoke: live update check"
  "$BINARY" --check-updates
else
  echo "smoke: skipping live update check (set ASPI_SMOKE_NETWORK=1 to run)"
fi

echo "smoke: OK"
