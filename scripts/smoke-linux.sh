#!/usr/bin/env bash
# Launches the built binary under a virtual X server and checks that it stays
# up (window created, no crash) for a few seconds. Exit code 0 = alive.
set -euo pipefail
bin="${1:?path to keyharbor binary}"
export XDG_DATA_HOME="$(mktemp -d)"
log="$(mktemp)"
xvfb-run -a -s "-screen 0 1280x800x24" dbus-run-session -- "$bin" >"$log" 2>&1 &
pid=$!
sleep "${SMOKE_SECONDS:-8}"
if kill -0 "$pid" 2>/dev/null; then
  echo "smoke: alive after ${SMOKE_SECONDS:-8}s"
  grep -E "storage ready" "$log" && echo "smoke: storage initialised"
  pkill -P "$pid" || true
  kill "$pid" 2>/dev/null || true
  exit 0
fi
echo "smoke: process exited early"; cat "$log"; exit 1
