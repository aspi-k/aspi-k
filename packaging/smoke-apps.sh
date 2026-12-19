#!/usr/bin/env bash
# Headless PTY smoke for real terminal applications that are installed.
# Missing programs are skipped so this works on minimal dev/CI hosts.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
CARGO="${CARGO:-cargo}"
if ! command -v "$CARGO" >/dev/null 2>&1 && [[ -x "$HOME/.cargo/bin/cargo" ]]; then
  CARGO="$HOME/.cargo/bin/cargo"
fi

run_app() {
  local app="$1"
  local input="$2"
  shift 2
  if ! command -v "$app" >/dev/null 2>&1; then
    echo "smoke-apps: skip $app (not installed)"
    return 0
  fi
  echo "smoke-apps: $app"
  "$CARGO" run -q -p aspi-k-vt --example conformance --locked -- \
    --timeout-ms 1500 --allow-running --input "$input" -- "$app" "$@"
}

run_app htop $'q'
run_app less $'q'
run_app vi $':q!\r'
run_app vim $':q!\r'
run_app nvim $':q!\r'
run_app nano $'\x18\r'
# tmux without a server command starts a session; timeout kill is expected.
run_app tmux $'exit\r'
run_app fzf $'\x1b'

echo "smoke-apps: OK"
