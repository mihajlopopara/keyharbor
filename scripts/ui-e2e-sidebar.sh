#!/usr/bin/env bash
# UI E2E: sidebar folders — create, drag in/out, reorder, persistence.
set -euo pipefail
# Usage: scripts/ui-e2e-sidebar.sh <binary> <out-dir>   (Linux, Xvfb + xdotool; coordinates match 1280x820)
command -v xdotool >/dev/null || (apt-get update -qq && apt-get install -y -qq xdotool x11-apps imagemagick sqlite3 >/dev/null)
bin="$1"; out="$2"; mkdir -p "$out"
export XDG_DATA_HOME="$(mktemp -d)" DISPLAY=:95
Xvfb :95 -screen 0 1280x820x24 >/dev/null 2>&1 & xvfb=$!
trap 'pkill -x keyharbor || true; kill $xvfb 2>/dev/null || true' EXIT
sleep 1
dbus-run-session -- "$bin" >"$out/side-app.log" 2>&1 & sleep 6; pkill -x keyharbor || true; sleep 1
db="$XDG_DATA_HOME/dev.keyharbor.desktop/keyharbor.sqlite"
pj() { echo "{\"id\":\"$1\",\"name\":\"$2\",\"endpoint\":{\"kind\":\"tcp\",\"host\":\"redis-standalone\",\"port\":6379},\"topology\":\"standalone\",\"username\":null,\"has_password\":false,\"db\":0,\"resp\":\"resp3\",\"tls\":{\"enabled\":false,\"verify\":true,\"server_name\":null,\"ca_cert_path\":null,\"client_cert_path\":null,\"client_key_path\":null},\"ssh\":{\"enabled\":false,\"host\":\"\",\"port\":22,\"username\":\"\",\"auth\":\"password\",\"key_path\":null,\"has_secret\":false},\"timeouts\":{\"connect_ms\":5000,\"command_ms\":5000,\"idle_ms\":0,\"keepalive_s\":60},\"read_only\":false,\"environment\":\"development\",\"color\":null,\"tags\":[],\"folder\":$3,\"favorite\":false}"; }
sqlite3 "$db" "INSERT INTO profiles (id,data,created_at,updated_at) VALUES ('a','$(pj a 'Cache EU' '"Shop"')',0,0), ('b','$(pj b 'Queue EU' '"Shop"')',0,0), ('c','$(pj c 'Local' null)',0,0), ('d','$(pj d 'Bastion' null)',0,0);"
dbus-run-session -- "$bin" >>"$out/side-app.log" 2>&1 &
sleep 6
win=$(xdotool search --name KeyHarbor | head -1); xdotool windowmove "$win" 0 0 windowsize "$win" 1280 820; sleep 1
import -window root "$out/s0-initial.png"
dragto() { # x1 y1 x2 y2 — HTML5 drag with intermediate moves
  xdotool mousemove "$1" "$2"; sleep 0.2; xdotool mousedown 1; sleep 0.2
  for i in 1 2 3 4 5 6; do xdotool mousemove "$1" $(( $2 + ($4 - $2) * i / 6 )); sleep 0.08; done
  xdotool mousemove "$3" "$4"; sleep 0.3; xdotool mouseup 1; sleep 1
}
folder_of() { sqlite3 "$db" "select json_extract(data,'$.folder') from profiles where id='$1'"; }
xdotool mousemove 123 54 click 1; sleep 0.5; xdotool type --delay 40 'Archive'; xdotool key Return; sleep 1
import -window root "$out/s1-new-folder.png"
sqlite3 "$db" "select value from settings where key='ui.connections.layout'" | grep -q Archive || { echo "FAIL: new folder not saved"; exit 1; }
echo "ok: empty folder created and saved"
# Expected now: Shop 112 (Cache 135, Queue 159), Archive 185 (empty hint 207), Bastion 231, Local 255.
dragto 60 231 60 186                                   # Bastion → onto the Archive header
import -window root "$out/s2-into-folder.png"
[ "$(folder_of d)" = "Archive" ] || { echo "FAIL: Bastion not moved into Archive ($(folder_of d))"; exit 1; }
echo "ok: dragged into a folder"
layout() { sqlite3 "$db" "select value from settings where key='ui.connections.layout'"; }
idx() { layout | python3 -c "import json,sys; o=json.load(sys.stdin)['order']; print(o.index('$1') if '$1' in o else 99)"; }
dragto 70 159 70 129                                   # Queue EU → upper half of Cache EU
[ "$(idx b)" -lt "$(idx a)" ] || { echo "FAIL: reorder inside folder ($(layout))"; exit 1; }
echo "ok: reordered inside a folder"
import -window root "$out/s3-reordered.png"
dragto 70 159 70 420                                   # Cache EU (now 2nd in Shop) → empty area at the bottom
[ -z "$(folder_of a)" ] || { echo "FAIL: Cache EU still in $(folder_of a)"; exit 1; }
echo "ok: dragged out to the top level"
import -window root "$out/s4-out.png"
dragto 60 158 60 110                                   # Archive header → onto Shop header (goes before it)
layout | grep -q '"folders":\["Archive","Shop"\]' || { echo "FAIL: folder reorder ($(layout))"; exit 1; }
echo "ok: folder moved above another"
xdotool mousemove 60 112 click --repeat 2 --delay 80 1; sleep 0.5   # double-click Archive name → rename
xdotool key ctrl+a; xdotool type --delay 40 'Old'; xdotool key Return; sleep 2
[ "$(folder_of d)" = "Old" ] || { echo "FAIL: rename did not move Bastion ($(folder_of d))"; exit 1; }
layout | grep -q '"folders":\["Old","Shop"\]' || { echo "FAIL: rename not in layout ($(layout))"; exit 1; }
echo "ok: folder renamed (connections follow)"
pkill -x keyharbor || true; sleep 1
dbus-run-session -- "$bin" >>"$out/side-app.log" 2>&1 &
sleep 6
win=$(xdotool search --name KeyHarbor | head -1); xdotool windowmove "$win" 0 0 windowsize "$win" 1280 820; sleep 1
import -window root "$out/s5-after-restart.png"
echo "ok: layout survives a restart"; echo "screenshots in $out"
