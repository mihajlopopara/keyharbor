#!/usr/bin/env bash
# UI E2E: snapshots through the real window.
# Capture → library row, the snapshot viewer, compare after a change,
# restore "missing only" of a deleted key, bulk delete → Undo, the Automatic
# filter, key Delete → Undo, production typed counts (restore, mirror), and
# Stop + Keep on a 100,000-key capture.
# Results are verified in SQLite, the snapshot files and redis-cli.
# Export / import open native GTK file dialogs that xdotool cannot drive
# reliably; they are covered by the engine tests (crates/engine/tests/snapshots.rs).
#
# Usage: scripts/ui-e2e-snapshots.sh <binary> <redis-host> <out-dir>   (Linux, Xvfb + xdotool, 1280x820)
# Coordinates match the 1280x820 layout; update them with the UI.
set -euo pipefail
bin="$1"; host="$2"; out="$3"
command -v xdotool >/dev/null || (apt-get update -qq && apt-get install -y -qq xdotool x11-apps imagemagick sqlite3 >/dev/null)
mkdir -p "$out"
R="redis-cli -h $host -n 2"
fail() { echo "FAIL: $*"; shot "zz-fail"; exit 1; }

# Seed: a small mixed dataset in db 2.
$R FLUSHDB >/dev/null
for i in 1 2 3 4 5; do $R HSET "user:$i" name "n$i" plan basic >/dev/null; done
for i in $(seq 1 12); do $R SET "cart:$i" "v$i" >/dev/null; done
$R EXPIRE cart:3 86400 >/dev/null
$R RPUSH queue:emails a@x.com b@x.com >/dev/null
$R SET str:text "hello" >/dev/null
$R EVAL "redis.call('SET', 'bin:' .. string.char(0, 255), 'binary')" 0 >/dev/null   # binary key name

export XDG_DATA_HOME="$(mktemp -d)" DISPLAY=:97
data="$XDG_DATA_HOME/dev.keyharbor.desktop"; db="$data/keyharbor.sqlite"
Xvfb :97 -screen 0 1280x820x24 >/dev/null 2>&1 & xvfb=$!
trap 'pkill -x keyharbor || true; kill $xvfb 2>/dev/null || true' EXIT
sleep 1
shot() { import -window root "$out/$1.png"; }
away() { xdotool mousemove 1270 810; sleep 0.4; }          # tooltips are windows: move away before clicking
click() { away; xdotool mousemove "$1" "$2"; sleep 0.25; xdotool click 1; sleep "${3:-1}"; }
start_app() {
  dbus-run-session -- "$bin" >>"$out/app.log" 2>&1 &
  sleep 6
  win=$(xdotool search --name KeyHarbor | head -1)
  xdotool windowmove "$win" 0 0 windowsize "$win" 1280 820
  sleep 1
}
q() { sqlite3 "$db" "$1"; }
wait_for() { # seconds sql expected
  for _ in $(seq 1 "$1"); do [ "$(q "$2")" = "$3" ] && return 0; sleep 1; done; return 1
}

# First start creates the database; then one development profile on db 2.
dbus-run-session -- "$bin" >"$out/app.log" 2>&1 & sleep 6; pkill -x keyharbor || true; sleep 1
pj="{\"id\":\"snap1\",\"name\":\"Snap E2E\",\"endpoint\":{\"kind\":\"tcp\",\"host\":\"$host\",\"port\":6379},\"topology\":\"standalone\",\"username\":null,\"has_password\":false,\"db\":2,\"resp\":\"resp3\",\"tls\":{\"enabled\":false,\"verify\":true,\"server_name\":null,\"ca_cert_path\":null,\"client_cert_path\":null,\"client_key_path\":null},\"ssh\":{\"enabled\":false,\"host\":\"\",\"port\":22,\"username\":\"\",\"auth\":\"password\",\"key_path\":null,\"has_secret\":false},\"timeouts\":{\"connect_ms\":5000,\"command_ms\":5000,\"idle_ms\":0,\"keepalive_s\":60},\"read_only\":false,\"environment\":\"development\",\"color\":null,\"tags\":[],\"folder\":null,\"favorite\":false}"
q "INSERT INTO profiles (id,data,created_at,updated_at) VALUES ('snap1','$pj',0,0);"
start_app
xdotool mousemove 120 112 click --repeat 2 --delay 80 1; sleep 4     # open the only connection

# ---- U1: Snapshots tab (8th, Ctrl+8) and its empty state; Ctrl+7 still opens Commands.
xdotool key ctrl+7; sleep 2
shot u1a-ctrl7-commands
xdotool key ctrl+8; sleep 2
shot u1b-snapshots-empty
[ "$(q 'select count(*) from snapshots')" = 0 ] || fail "library not empty at start"
echo "ok: Snapshots tab opens with Ctrl+8 (Ctrl+7 still Commands)"

# ---- U2: capture the whole db 2 (Ctrl+Shift+S → Start → Open snapshot).
xdotool key ctrl+shift+s; sleep 2
shot u2a-capture-setup
xdotool key Return                                                  # Start capture
wait_for 20 "select count(*) from snapshots where kind='manual'" 1 || fail "no snapshot row after capture"
sleep 2
shot u2b-capture-result
xdotool key Return; sleep 3                                         # Open snapshot (focused)
shot u2c-library-detail
row=$(q "select data from snapshots where kind='manual'")
dbsize=$($R DBSIZE)
echo "$row" | grep -q '"state":"complete"' || fail "snapshot not complete: $row"
echo "$row" | grep -q "\"key_count\":$dbsize[,.]" || fail "key_count != DBSIZE ($dbsize): $row"
file="$data/snapshots/$(q "select file_name from snapshots where kind='manual'")"
[ "$(stat -c %a "$file")" = 600 ] || fail "snapshot file mode is $(stat -c %a "$file")"
[ "$(sha256sum "$file" | cut -d' ' -f1)" = "$(q "select file_hash from snapshots where kind='manual'")" ] || fail "file hash differs from the index"
echo "ok: whole-db capture → library row (complete, $dbsize keys, mode 600, hash matches)"

# ---- Viewer: search a key in the snapshot and open its value.
click 560 190                                                      # key viewer search box
xdotool type --delay 40 'user:3'; sleep 1.5
click 560 242 2                                                     # first row
shot u3-viewer-value
echo "ok: snapshot viewer (screenshot u3)"

# ---- U6: compare after a change: 1 value, 1 deleted key, 1 added key.
$R HSET user:1 plan premium >/dev/null
$R DEL cart:7 >/dev/null
$R SET cart:new 1 >/dev/null
click 995 87 2                                                      # Compare… in the detail header
click 725 87 4                                                      # Compare
shot u4a-compare
click 220 251 3                                                     # 3rd row: user:1 (value differs)
shot u4b-compare-diff
xdotool key Escape; sleep 1                                         # ‹ Snapshots (no input focused)
echo "ok: compare view (screenshots u4a/u4b)"

# ---- U7 (variant): restore "missing only" brings back the deleted key and leaves the changed one.
click 1100 87 3                                                     # Restore…
shot u5a-restore-target
xdotool key Return; sleep 3                                         # Next › (default target = own connection, db 2)
shot u5b-restore-preview
click 983 692 2                                                     # Continue (n changes) ›
shot u5c-restore-confirm
xdotool key Return; sleep 3                                         # Restore 1 key (focused)
shot u5d-restore-report
[ "$($R EXISTS cart:7)" = 1 ] || fail "missing-only restore did not recreate cart:7"
[ "$($R HGET user:1 plan)" = premium ] || fail "missing-only restore overwrote user:1"
[ "$($R EXISTS cart:new)" = 1 ] || fail "restore touched a key outside the plan"
[ -z "$($R --scan --pattern '*~kh-stage~*')" ] || fail "staging keys left behind"
xdotool key Escape; sleep 1
echo "ok: restore missing-only recreated the deleted key only"

# ---- U12: bulk delete of folder "cart" → Undo from the toast restores every key.
before=$($R --scan --pattern 'cart:*' | sort | tr '\n' ' ')
exp_before=$($R PEXPIRETIME cart:3)
xdotool key ctrl+1; sleep 2
click 700 500 0.5
away; xdotool mousemove 150 192 click 3; sleep 1                    # right-click folder "cart" (2nd row)
shot u6a-folder-menu
click 300 214 3                                                     # Delete keys… (first menu item)
shot u6b-bulk-preview
click 885 618 1                                                     # Delete 13 keys
shot u6c-bulk-saving
sleep 3
shot u6d-bulk-report
[ -z "$($R --scan --pattern 'cart:*')" ] || fail "bulk delete left cart keys"
wait_for 10 "select count(*) from snapshots where kind='automatic'" 1 || fail "no automatic undo copy"
xdotool key Escape; sleep 1.5
shot u6e-undo-toast
click 930 757 5                                                     # Undo in the toast (bottom-right)
shot u6f-undo-preview
click 983 692 2                                                     # Continue
shot u6g-undo-confirm
xdotool key Return; sleep 4                                         # Undo: restore N keys
shot u6h-undo-report
after=$($R --scan --pattern 'cart:*' | sort | tr '\n' ' ')
[ "$after" = "$before" ] || fail "undo did not bring back every cart key: [$after] vs [$before]"
exp_after=$($R PEXPIRETIME cart:3)                                  # original expiry time policy: same absolute expiry
d=$(( exp_after - exp_before )); [ "${d#-}" -le 1000 ] || fail "cart:3 expiry not restored ($exp_before → $exp_after)"
xdotool key Escape; sleep 1
echo "ok: bulk delete → Undo restored every key (TTL kept)"

# ---- U3: folder menu → last item "Snapshot folder…" captures exactly that folder's keys.
xdotool key ctrl+1; sleep 2
click 700 500 0.5
away; xdotool mousemove 150 258 click 3; sleep 1                    # right-click folder "user" (5th row)
shot u7a-folder-menu-snapshot
click 240 384 2                                                     # Snapshot folder… (last item, after the bulk items)
shot u7b-capture-folder
xdotool key Return                                                  # Start capture
wait_for 20 "select count(*) from snapshots where kind='manual'" 2 || fail "no folder snapshot"
sleep 2
row=$(q "select data from snapshots where kind='manual' order by created_ms desc limit 1")
echo "$row" | grep -q '"kind":"pattern"' || fail "folder snapshot scope is not a pattern: $row"
n=$($R --scan --pattern 'user:*' | wc -l)
echo "$row" | grep -q "\"key_count\":$n[,.]" || fail "folder snapshot key_count != $n: $row"
xdotool key Return; sleep 3                                         # Open snapshot
shot u7c-library-two
echo "ok: folder snapshot (pattern user:*, $n keys) from the folder menu's last item"

# ---- U9: library filter "Automatic" lists the undo copy (This connection shows manual snapshots only).
click 325 116 1                                                     # filter select
xdotool key Down Down Return; sleep 1.5                             # This connection → All connections → Automatic
shot u9-automatic-filter
click 325 116 1
xdotool key Up Up Return; sleep 1                                   # back to This connection
echo "ok: Automatic filter (screenshot u9)"

# ---- U10: single-key Delete → Undo from the toast.
xdotool key ctrl+1; sleep 2
click 170 88 0.5
xdotool type --delay 40 'str:text'; sleep 2
click 90 192 2                                                      # the key under the open folder "str"
shot u10a-key-selected
click 106 117 1.5                                                   # Delete (key list toolbar)
shot u10b-delete-confirm
xdotool key Return; sleep 3                                         # Delete (focused accept button)
[ "$($R EXISTS str:text)" = 0 ] || fail "key delete did not run"
wait_for 10 "select count(*) from snapshots where kind='automatic'" 2 || fail "no undo copy for the key delete"
shot u10c-delete-toast
click 930 757 4                                                     # Undo in the toast
shot u10d-undo-preview
click 983 692 2                                                     # Continue
shot u10e-undo-confirm
xdotool key Return; sleep 3                                         # Undo: restore 1 key
shot u10f-undo-report
[ "$($R GET str:text)" = hello ] || fail "undo of the key delete did not restore str:text"
[ -z "$($R --scan --pattern '*~kh-stage~*')" ] || fail "staging keys left behind"
xdotool key Escape; sleep 1
click 170 88 0.5; xdotool key ctrl+a BackSpace; sleep 1
echo "ok: key Delete → Undo restored the key"

# ---- Settings (gear in the app tab strip): screenshot only.
click 1225 18 2
shot u8-settings
xdotool key Escape; sleep 1

# ---- Production: restore needs the typed count; mirror also needs the typed delete count.
pkill -x keyharbor || true; sleep 1
q "UPDATE profiles SET data=replace(data,'\"environment\":\"development\"','\"environment\":\"production\"') WHERE id='snap1';"
start_app
xdotool mousemove 120 112 click --repeat 2 --delay 80 1; sleep 4
xdotool key ctrl+8; sleep 2
$R DEL user:2 >/dev/null
# Production adds an 18 px banner: the workspace moves down by 18 px (dialogs stay centred).
click 200 199 2                                                     # "Whole db 2" (2nd row, older)
click 1100 105 3                                                    # Restore…
xdotool key Return; sleep 3                                         # Next ›
shot p1a-prod-preview
click 983 692 2                                                     # Continue (1 change)
shot p1b-prod-confirm
xdotool key Return; sleep 2                                         # Enter without the typed count: nothing runs
[ "$($R EXISTS user:2)" = 0 ] || fail "production restore ran without the typed count"
xdotool type --delay 60 '2'; xdotool key Return; sleep 2            # wrong count
[ "$($R EXISTS user:2)" = 0 ] || fail "production restore ran with a wrong count"
xdotool key BackSpace; xdotool type --delay 60 '1'; sleep 0.5
shot p1c-prod-typed
xdotool key Return; sleep 3
shot p1d-prod-report
[ "$($R EXISTS user:2)" = 1 ] || fail "production restore did not run after the typed count"
xdotool key Escape; sleep 1
echo "ok: production restore needs the typed key count"

# Mirror ("restore state") on the snapshot's own connection + db: cart:new is not in the
# snapshot (deleted), user:1 differs (overwritten); everything else is identical.
[ "$($R EXISTS cart:new)" = 1 ] || fail "precondition: cart:new"
click 1100 105 3                                                    # Restore…
xdotool key Return; sleep 3
click 501 246 3                                                     # Overwrite different
click 229 279 3                                                     # Also delete keys … not in the snapshot
shot p2a-mirror-preview
click 983 692 2                                                     # Continue
shot p2b-mirror-confirm
xdotool key Return; sleep 2
[ "$($R EXISTS cart:new)" = 1 ] || fail "mirror ran without the typed counts"
xdotool type --delay 60 '2'; xdotool key Tab; sleep 0.3             # production: 1 overwrite + 1 delete
xdotool key Return; sleep 2
[ "$($R EXISTS cart:new)" = 1 ] || fail "mirror ran without the typed delete count"
xdotool type --delay 60 '1'; sleep 0.5                              # mirror: 1 delete
shot p2c-mirror-typed
xdotool key Return; sleep 5                                         # undo copy, then the run
shot p2d-mirror-report
[ "$($R EXISTS cart:new)" = 0 ] || fail "mirror did not delete cart:new"
[ "$($R HGET user:1 plan)" = basic ] || fail "mirror did not overwrite user:1"
[ "$($R EXISTS cart:7 user:2 str:text)" = 3 ] || fail "mirror touched keys it should keep"
[ -z "$($R --scan --pattern '*~kh-stage~*')" ] || fail "staging keys left behind"
xdotool key Escape; sleep 1
echo "ok: mirror on production deleted exactly the previewed key after both typed counts"

# ---- U11: Stop during a ~100,000-key capture (just under the default key limit) → Keep → library shows "Stopped".
# 1 KiB values so the value phase lasts a few seconds (small keys are captured in ~1 s).
$R EVAL "local v=string.rep('x',1024) for i=1,99970 do redis.call('SET', 'big:'..i, v) end" 0 >/dev/null
xdotool key ctrl+shift+s; sleep 2
xdotool key Return; sleep 1.2                                       # Start capture
shot u11-capture-reading
xdotool key space; sleep 4                                          # Stop (focused footer button)
shot u11a-capture-stopped
xdotool key Return; sleep 2                                         # Keep as incomplete snapshot (focused)
shot u11b-capture-kept
wait_for 10 "select count(*) from snapshots where kind='manual' and data like '%\"state\":\"stopped\"%'" 1 || fail "no stopped snapshot kept"
xdotool key Escape; sleep 2
shot u11c-library-stopped
$R EVAL "for i=1,99970 do redis.call('DEL', 'big:'..i) end" 0 >/dev/null
echo "ok: Stop + Keep saved a stopped snapshot"

echo "screenshots in $out"
