#!/usr/bin/env bash
# Smoke-test the interactive app over IPC with isolated config/session dirs.
# Requires a running display (X11 or Wayland). Usage: packaging/smoke-gui.sh [binary]
set -euo pipefail

BINARY="${1:-target/release/aspi-k}"
if [[ ! -x "$BINARY" ]]; then
  echo "smoke-gui: binary not found or not executable: $BINARY" >&2
  exit 2
fi
if [[ -z "${DISPLAY:-}" && -z "${WAYLAND_DISPLAY:-}" ]]; then
  echo "smoke-gui: needs DISPLAY or WAYLAND_DISPLAY" >&2
  exit 2
fi
BINARY="$(cd "$(dirname "$BINARY")" && pwd)/$(basename "$BINARY")"

TMP="$(mktemp -d)"
APP_PID=""
cleanup() {
  if [[ -n "$APP_PID" ]]; then
    kill "$APP_PID" 2>/dev/null || true
    wait "$APP_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

export HOME="$TMP/home"
export XDG_CONFIG_HOME="$TMP/config"
export XDG_DATA_HOME="$TMP/data"
export ASPI_NO_UPDATE_CHECK=1
mkdir -p "$HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME"
SOCKET="$XDG_CONFIG_HOME/aspi-k/aspi-k.sock"
SESSION="$XDG_CONFIG_HOME/aspi-k/session"

wait_for_socket() {
  for _ in $(seq 1 100); do
    [[ -S "$SOCKET" ]] && return 0
    if [[ -n "$APP_PID" ]] && ! kill -0 "$APP_PID" 2>/dev/null; then
      echo "smoke-gui: app exited before creating socket" >&2
      cat "$TMP/app.err" >&2 || true
      return 1
    fi
    sleep 0.1
  done
  echo "smoke-gui: timed out waiting for $SOCKET" >&2
  cat "$TMP/app.err" >&2 || true
  return 1
}

start_app() {
  "$BINARY" "$@" >"$TMP/app.out" 2>"$TMP/app.err" &
  APP_PID=$!
  wait_for_socket
}

stop_app() {
  "$BINARY" --close-window >/dev/null
  for _ in $(seq 1 60); do
    kill -0 "$APP_PID" 2>/dev/null || { wait "$APP_PID" 2>/dev/null || true; APP_PID=""; return 0; }
    sleep 0.1
  done
  echo "smoke-gui: app did not exit after --close-window" >&2
  return 1
}

echo "smoke-gui: launch + IPC tab lifecycle"
start_app -e sleep 60
"$BINARY" --list-tabs | grep -q $'^active\t0$'
"$BINARY" --list-tabs | grep -q $'^tab\t0\tsleep$'
"$BINARY" --new-tab >/dev/null
"$BINARY" --list-tabs | grep -q $'^tab\t1\t'
"$BINARY" --focus-tab 2 >/dev/null
"$BINARY" --list-tabs | grep -q $'^active\t1$'
"$BINARY" --send-text 'echo smoke-ipc'$'\r' >/dev/null
"$BINARY" --focus-tab 1 >/dev/null
"$BINARY" --close-tab 2 >/dev/null
"$BINARY" --list-tabs | grep -q $'^active\t0$'
if "$BINARY" --focus-tab 99 >/dev/null 2>&1; then
  echo "smoke-gui: invalid focus-tab unexpectedly succeeded" >&2
  exit 1
fi
stop_app

echo "smoke-gui: session persistence + restore"
[[ -s "$SESSION" ]]
grep -q '^tab (' "$SESSION"
start_app
"$BINARY" --list-tabs | grep -q $'^active\t0$'
"$BINARY" --list-tabs | grep -q $'^tab\t0\t'
"$BINARY" --toggle >/dev/null
stop_app

echo "smoke-gui: OK"
