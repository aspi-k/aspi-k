#!/usr/bin/env bash
# Run the development build with an isolated config/session directory so it
# never overwrites the installed app's settings or restores its session.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
XDG_CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
DEV_DIR="${ASPI_DEV_DIR:-$XDG_CONFIG_HOME/aspi-k-dev}"
CONFIG="${ASPI_DEV_CONFIG:-$DEV_DIR/config.toml}"

mkdir -p "$(dirname "$CONFIG")"
cd "$ROOT"
export ASPI_CONFIG="$CONFIG"

# Optional one-time copy of the normal user config; sessions/workspaces stay separate.
if [[ ! -f "$CONFIG" && "${ASPI_DEV_COPY_CONFIG:-0}" == "1" ]]; then
  SRC="$XDG_CONFIG_HOME/aspi-k/config.toml"
  if [[ -f "$SRC" ]]; then
    cp "$SRC" "$CONFIG"
  fi
fi

exec cargo run -p aspi-k -- "$@"
