#!/usr/bin/env bash
# End-to-end check through the real desktop window (Linux, headless):
# seeds a profile, launches the app under Xvfb, double-clicks the profile,
# runs commands in the console with xdotool and saves screenshots.
# Usage: scripts/ui-e2e-linux.sh <binary> <redis-host> <out-dir>
set -euo pipefail
bin="$1"; host="$2"; out="$3"
command -v xdotool >/dev/null || (apt-get update -qq && apt-get install -y -qq xdotool x11-apps imagemagick sqlite3 >/dev/null)
mkdir -p "$out"
export XDG_DATA_HOME="$(mktemp -d)"
db="$XDG_DATA_HOME/dev.keyharbor.desktop/keyharbor.sqlite"
export DISPLAY=:99
Xvfb :99 -screen 0 1280x820x24 >/dev/null 2>&1 &
xvfb=$!
sleep 1
start_app() { dbus-run-session -- "$bin" >>"$out/app.log" 2>&1 & app=$!; sleep 6; }
stop_app() { pkill -x keyharbor || true; sleep 1; }

# First launch creates the schema; then seed one profile.
start_app; stop_app
profile=$(cat <<JSON
{"id":"e2e-profile","name":"E2E local","endpoint":{"kind":"tcp","host":"$host","port":6379},"topology":"standalone","username":null,"has_password":false,"db":0,"resp":"resp3","tls":{"enabled":false,"verify":true,"server_name":null,"ca_cert_path":null,"client_cert_path":null,"client_key_path":null},"timeouts":{"connect_ms":5000,"command_ms":5000,"idle_ms":0,"keepalive_s":60},"read_only":false,"environment":"production","color":"#0f766e","tags":["e2e"],"folder":null,"favorite":true}
JSON
)
sqlite3 "$db" "INSERT INTO profiles (id,data,created_at,updated_at) VALUES ('e2e-profile', '$profile', 0, 0);"

start_app
win=$(xdotool search --name KeyHarbor | head -1)
xdotool windowmove "$win" 0 0 windowsize "$win" 1280 820; sleep 1
import -window root "$out/1-start.png"
# Sidebar: first profile row (below the brand bar, header and filter). Update if the layout changes.
xdotool mousemove 120 165 click --repeat 2 --delay 80 1; sleep 3
import -window root "$out/2-connected.png"
# Console textarea, then type commands (binary escape included) and Ctrl+Enter.
xdotool mousemove 700 150 click 1; sleep 0.5
xdotool type --delay 15 'SET kh:e2e "a\x00\xffb"'; xdotool key Return
xdotool type --delay 15 'GET kh:e2e'; xdotool key Return
xdotool type --delay 15 'INCRBY kh:e2e:n 9007199254740993'
xdotool key ctrl+Return; sleep 2
import -window root "$out/3-results.png"
stop_app
kill "$xvfb" 2>/dev/null || true
echo "screenshots in $out"
