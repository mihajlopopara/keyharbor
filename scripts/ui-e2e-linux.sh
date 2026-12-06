#!/usr/bin/env bash
# End-to-end checks through the real desktop window (Linux, headless Xvfb +
# xdotool). Results are verified in SQLite / Redis, screenshots go to <out>.
# Coordinates match the 1280x820 window layout; update them with the UI.
#
# Usage: scripts/ui-e2e-linux.sh <binary> <redis-host> <out-dir> [ssh-host]
set -euo pipefail
bin="$1"; host="$2"; out="$3"; ssh_host="${4:-}"
command -v xdotool >/dev/null || (apt-get update -qq && apt-get install -y -qq xdotool x11-apps imagemagick sqlite3 >/dev/null)
mkdir -p "$out"
R="redis-cli -h $host -n 2"
fail() { echo "FAIL: $*"; exit 1; }

# Seed data: one key of every type in db 2.
$R FLUSHDB >/dev/null
$R HSET user:1 name Ana plan premium >/dev/null
$R RPUSH queue:emails a@x.com b@x.com >/dev/null
$R ZADD leaderboard 100 ana 250 bob >/dev/null
$R SADD tags redis rust >/dev/null
$R XADD events '*' type login >/dev/null
$R SET session:abc token EX 3600 >/dev/null
$R SET '{cart:9}:items' 3 >/dev/null                             # Cluster hash tag {cart:9}
$R SET '{cart:9}:total' 42 >/dev/null

export XDG_DATA_HOME="$(mktemp -d)" DISPLAY=:99
db="$XDG_DATA_HOME/dev.keyharbor.desktop/keyharbor.sqlite"
Xvfb :99 -screen 0 1280x820x24 >/dev/null 2>&1 &
xvfb=$!
trap 'pkill -x keyharbor || true; kill $xvfb 2>/dev/null || true' EXIT
sleep 1
start_app() {
  dbus-run-session -- "$bin" >>"$out/app.log" 2>&1 &
  sleep 6
  win=$(xdotool search --name KeyHarbor | head -1)
  xdotool windowmove "$win" 0 0 windowsize "$win" 1280 820
  sleep 1
}
shot() { import -window root "$out/$1.png"; }

# ---- 1. Create a profile: pick the store, then the inline form (URI → Use → Name → Save).
start_app
shot 1-home-empty
xdotool mousemove 520 300 click 1; sleep 1                        # "Redis-compatible" card
xdotool mousemove 810 180 click 1; sleep 0.5
xdotool type --delay 50 "redis://$host:6379/2"; sleep 0.5
xdotool mousemove 1011 180 click 1; sleep 1.5                     # Use
xdotool mousemove 833 211 click 1; sleep 0.3; xdotool key ctrl+a
xdotool type --delay 50 'e2e-local'; sleep 0.5
xdotool key ctrl+s; sleep 2                                       # Save (Ctrl+S)
shot 2-profile-saved
saved=$(sqlite3 "$db" "select data from profiles where data like '%e2e-local%'")
echo "$saved" | grep -q "\"host\":\"$host\"" && echo "$saved" | grep -q '"db":2' || fail "profile not saved as expected: $saved"
echo "ok: profile created through the form"

# ---- 2. Open it, browse keys.
xdotool mousemove 120 112 click --repeat 2 --delay 80 1; sleep 3  # the only connection, at the top level
shot 3-keys                                                       # folders {cart, queue, session, user (collapsed)
xdotool mousemove 150 236 click 1; sleep 1                        # open "user" (4th row)
xdotool mousemove 700 500; sleep 0.5                              # let the folder's tooltip close
xdotool mousemove 150 258 click 1; sleep 2                        # user:1 inside it
shot 4-key-detail
xdotool mousemove 65 146 click 1; sleep 1                         # group by hash tag
sqlite3 "$db" "select value from settings where key='ui.keys.grouping'" | grep -q '"mode":"hashtag"' || fail "hash-tag grouping not selected/remembered"
xdotool mousemove 150 170 click 1; sleep 1                        # open {cart:9}
shot 4b-keys-hashtag
xdotool mousemove 42 146 click 1; sleep 1                         # back to folders
echo "ok: key tree (folders → user:1) and hash-tag groups"

# ---- 2c. Bulk delete of a folder: preview → confirm → report; only that folder's keys go.
xdotool mousemove 150 170 click 3; sleep 1                        # right-click the "{cart" folder
shot 4c-bulk-menu
xdotool mousemove 300 192 click 1; sleep 3                        # "Delete keys…" (right of the folder tooltip)
shot 4d-bulk-preview
$R SET '{cart:9}:late' 1 >/dev/null                               # created after the preview: must survive
xdotool mousemove 890 569 click 1; sleep 3                        # "Delete 2 keys"
shot 4e-bulk-report
[ "$($R EXISTS '{cart:9}:items' '{cart:9}:total')" = 0 ] || fail "bulk delete left previewed keys"
[ "$($R EXISTS '{cart:9}:late' user:1 queue:emails)" = 3 ] || fail "bulk delete touched keys outside the preview"
xdotool key Escape; sleep 1
echo "ok: bulk delete removed exactly the previewed folder keys"

# ---- 3. Console: lowercase input is uppercased; binary + big integers roundtrip.
xdotool key ctrl+2; sleep 3                                       # Console view
xdotool mousemove 700 150 click 1; sleep 0.5
xdotool type --delay 30 'set kh:e2e "a\x00\xffb"'; xdotool key Return
xdotool type --delay 30 'get kh:e2e'; xdotool key Return
xdotool type --delay 30 'incrby kh:e2e:n 9007199254740993'
xdotool key ctrl+Return; sleep 2
shot 5-console
[ "$($R --no-raw GET kh:e2e)" = '"a\x00\xffb"' ] || fail "binary value roundtrip"
[ "$($R GET kh:e2e:n)" = "9007199254740993" ] || fail "big integer"
echo "ok: console wrote exact bytes and a 2^53+1 integer"

# ---- 4. Pub/Sub: pattern subscription receives a message published elsewhere.
xdotool key ctrl+4; sleep 2                                       # Pub/Sub view
xdotool mousemove 130 86 click 1; xdotool type --delay 30 'news.*'; xdotool key Return; sleep 2
redis-cli -h "$host" PUBLISH news.eu "hello from redis-cli" >/dev/null; sleep 2
shot 6-pubsub
grep -q "PSUBSCRIBE" <(redis-cli -h "$host" CLIENT LIST) || redis-cli -h "$host" PUBSUB NUMPAT | grep -q '^[1-9]' || fail "no pattern subscriber"
echo "ok: Pub/Sub pattern subscriber active"

# ---- 4b. Command catalog: syntax help in the console, Commands tab, SQLite cache.
xdotool key ctrl+2; sleep 1                                       # Console view
xdotool mousemove 700 150 click 1; sleep 0.3
xdotool key ctrl+End Return
xdotool type --delay 40 'config get '; sleep 1; xdotool key Escape; sleep 0.5
shot 6b-console-help
xdotool key ctrl+7; sleep 3                                       # Commands view
shot 6c-commands
xdotool mousemove 130 86 click 1; xdotool type --delay 40 'set'; sleep 1
xdotool mousemove 150 146 click 1; sleep 1                        # first match
shot 6d-commands-detail
n=$(sqlite3 "$db" "select count(*) from command_catalog")
[ "$n" -ge 1 ] || fail "command catalog not cached in SQLite"
echo "ok: command catalog loaded and cached ($n entry)"

# ---- 4c. Connection sidebar grouped by tag: a connection appears under each of its tags.
pkill -x keyharbor || true; sleep 1
profile_json() { # id name folder tags-json [db]
  echo "{\"id\":\"$1\",\"name\":\"$2\",\"endpoint\":{\"kind\":\"tcp\",\"host\":\"$host\",\"port\":6379},\"topology\":\"standalone\",\"username\":null,\"has_password\":false,\"db\":${5:-0},\"resp\":\"resp3\",\"tls\":{\"enabled\":false,\"verify\":true,\"server_name\":null,\"ca_cert_path\":null,\"client_cert_path\":null,\"client_key_path\":null},\"ssh\":{\"enabled\":false,\"host\":\"\",\"port\":22,\"username\":\"\",\"auth\":\"password\",\"key_path\":null,\"has_secret\":false},\"timeouts\":{\"connect_ms\":5000,\"command_ms\":5000,\"idle_ms\":0,\"keepalive_s\":60},\"read_only\":false,\"environment\":\"production\",\"color\":null,\"tags\":$4,\"folder\":\"$3\",\"favorite\":false}"
}
sqlite3 "$db" "INSERT INTO profiles (id,data,created_at,updated_at) VALUES ('tag1','$(profile_json tag1 'Cache EU' Shop '["cache","eu"]' 3)',0,0);"
sqlite3 "$db" "INSERT INTO profiles (id,data,created_at,updated_at) VALUES ('tag2','$(profile_json tag2 'Queue EU' Shop '["queue","eu"]')',0,0);"
start_app
xdotool mousemove 211 82 click 1; sleep 1                         # group by tag
shot 6e-sidebar-tags
[ "$(sqlite3 "$db" "select value from settings where key='ui.connections.groupBy'")" = '"tag"' ] || fail "group-by choice not remembered"
xdotool mousemove 189 82 click 1; sleep 1                         # back to folders
echo "ok: connections grouped by tag, choice remembered"

# ---- 4d. Production: a bulk delete needs the typed key count ("Cache EU" is production, db 3).
R3="redis-cli -h $host -n 3"
$R3 FLUSHDB >/dev/null
for i in 1 2 3; do $R3 SET "prod:a:$i" v >/dev/null; done
$R3 SET other v >/dev/null
xdotool mousemove 120 135 click --repeat 2 --delay 80 1; sleep 4   # first pill of "Shop": Cache EU
xdotool mousemove 150 188 click 3; sleep 1                        # right-click folder "prod" (below the PRODUCTION bar)
xdotool mousemove 300 210 click 1; sleep 3                        # "Delete keys…"
shot 7a-bulk-production
xdotool mousemove 890 596 click 1; sleep 2                        # button disabled: nothing may happen
[ "$($R3 EXISTS prod:a:1 prod:a:2 prod:a:3)" = 3 ] || fail "production bulk delete ran without the typed count"
xdotool mousemove 600 552 click 1; xdotool type --delay 40 '2'; sleep 0.5
xdotool mousemove 890 596 click 1; sleep 2                        # wrong number: still nothing
[ "$($R3 EXISTS prod:a:1 prod:a:2 prod:a:3)" = 3 ] || fail "production bulk delete ran with the wrong count"
xdotool mousemove 600 552 click 1; xdotool key ctrl+a BackSpace; xdotool type --delay 40 '3'; sleep 0.5
xdotool mousemove 890 596 click 1; sleep 3
[ "$($R3 EXISTS prod:a:1 prod:a:2 prod:a:3)" = 0 ] || fail "production bulk delete did not run after confirmation"
[ "$($R3 EXISTS other)" = 1 ] || fail "production bulk delete touched a key outside the folder"
xdotool key Escape; sleep 1
echo "ok: production bulk delete needs the typed key count"

# ---- 5. SSH (optional): unknown host → trust → keys through the tunnel.
if [ -n "$ssh_host" ]; then
  pkill -x keyharbor || true; sleep 1
  ssh_json="{\"id\":\"ssh1\",\"name\":\"Via bastion\",\"endpoint\":{\"kind\":\"tcp\",\"host\":\"$host\",\"port\":6379},\"topology\":\"standalone\",\"username\":null,\"has_password\":false,\"db\":2,\"resp\":\"resp3\",\"tls\":{\"enabled\":false,\"verify\":true,\"server_name\":null,\"ca_cert_path\":null,\"client_cert_path\":null,\"client_key_path\":null},\"ssh\":{\"enabled\":true,\"host\":\"$ssh_host\",\"port\":22,\"username\":\"kh\",\"auth\":\"key\",\"key_path\":\"/work/docker/ssh/id_plain\",\"has_secret\":false},\"timeouts\":{\"connect_ms\":5000,\"command_ms\":5000,\"idle_ms\":0,\"keepalive_s\":60},\"read_only\":false,\"environment\":\"staging\",\"color\":\"#2f6fb3\",\"tags\":[],\"folder\":\"AAA Remote\",\"favorite\":false}"
  sqlite3 "$db" "INSERT INTO profiles (id,data,created_at,updated_at) VALUES ('ssh1','$ssh_json',0,0);"
  start_app
  xdotool mousemove 120 135 click --repeat 2 --delay 80 1; sleep 4   # first pill of first group "AAA Remote"
  shot 7-ssh-unknown-host
  xdotool mousemove 1045 489 click 1; sleep 4                         # Trust and connect
  shot 8-ssh-connected
  [ -s "$XDG_DATA_HOME/dev.keyharbor.desktop/known_hosts" ] || fail "host key not remembered"
  echo "ok: SSH host key trusted and stored in KeyHarbor's known_hosts"
fi

echo "screenshots in $out"
