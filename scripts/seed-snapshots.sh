#!/usr/bin/env bash
# SEED-A: the shared snapshot test dataset.
# Writes ONLY to the server and database given with -u / -n. Run it inside the
# toolchain container (it needs redis-cli), e.g.:
#   scripts/dev.sh scripts/seed-snapshots.sh -u redis://redis-standalone:6379 -n 2 --flush
#
# Options:
#   -u URI      redis-cli URI (redis://[user:pass@]host:port); required
#   -n DB       database (default 0; Cluster: 0)
#   --flush     FLUSHDB that database first (refused with --cluster)
#   --lite      leave out the big keys (str:50mib, h:200k, l:100k) for quick runs
#   --bulk      add bulk:* (100,000 keys of at most 1 KiB) for the performance targets
#   --cluster   Cluster target: redis-cli -c, no multi-key scripts, plus {tag}a / {tag}b
#               and keys spread over all slots
#   --prefix P  put P in front of every key name (keeps tests apart on shared servers)
#   --no-modules  leave out j:doc, bf:filter, ts:series even if the modules are loaded
set -euo pipefail

uri=""; db=0; flush=0; lite=0; bulk=0; cluster=0; prefix=""; modules=1
while [ $# -gt 0 ]; do
  case "$1" in
    -u) uri="$2"; shift 2 ;;
    -n) db="$2"; shift 2 ;;
    --flush) flush=1; shift ;;
    --lite) lite=1; shift ;;
    --bulk) bulk=1; shift ;;
    --cluster) cluster=1; shift ;;
    --prefix) prefix="$2"; shift 2 ;;
    --no-modules) modules=0; shift ;;
    -h|--help) sed -n '2,18p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done
[ -n "$uri" ] || { echo "-u <redis-uri> is required" >&2; exit 2; }
[[ "$db" =~ ^[0-9]+$ ]] || { echo "-n must be a number" >&2; exit 2; }
if [ "$cluster" = 1 ]; then
  [ "$db" = 0 ] || { echo "Cluster has database 0 only" >&2; exit 2; }
  [ "$flush" = 0 ] || { echo "--flush is refused on Cluster (it would empty every test's data); use --prefix" >&2; exit 2; }
fi

cli=(redis-cli --no-auth-warning -u "$uri" -n "$db")
[ "$cluster" = 1 ] && cli=(redis-cli --no-auth-warning -c -u "$uri")
P="$prefix"
# Key names inside redis-cli command lines: double-quoted, with \xNN escapes.
q() { printf '"%s"' "$P$1"; }

# Runs command lines from stdin; fails on any error reply.
run() {
  local out
  out=$("${cli[@]}" 2>&1) || { echo "$out" | tail -5 >&2; exit 1; }
  if echo "$out" | grep -Eq '^(ERR|WRONGTYPE|NOPERM|NOSCRIPT|CROSSSLOT|MOVED|\(error\))'; then
    echo "$out" | grep -E '^(ERR|WRONGTYPE|NOPERM|NOSCRIPT|CROSSSLOT|MOVED|\(error\))' | head -5 >&2
    exit 1
  fi
}
# One single-key script (Cluster-safe: routed by KEYS[1]).
lua() { local key="$1"; shift; "${cli[@]}" EVAL "$@" 1 "$P$key" >/dev/null; }

version=$("${cli[@]}" INFO server 2>/dev/null | tr -d '\r' | sed -n 's/^redis_version://p')
major=${version%%.*}; rest=${version#*.}; minor=${rest%%.*}
field_ttls=0
{ [ "${major:-0}" -gt 7 ] || { [ "${major:-0}" -eq 7 ] && [ "${minor:-0}" -ge 4 ]; }; } && field_ttls=1
mods=$("${cli[@]}" MODULE LIST 2>/dev/null | tr -d '\r' || true)

if [ "$flush" = 1 ]; then
  "${cli[@]}" FLUSHDB >/dev/null
fi

# ---- strings, binary names, glob characters
{
  echo "SET $(q str:empty) \"\""
  echo "SET $(q str:text) \"UTF-8 text: h\xc3\xa9llo w\xc3\xb6rld \xf0\x9f\xa5\x99\""
  echo "SET $(q '\x00\xff\r\n') \"binary name\""
  echo "SET $(q 'user:[x]') \"bracket\""
  echo "SET $(q 'user:a*b') \"star\""
  echo "HSET $(q h:small) f1 v1 f2 v2 f3 v3 f4 v4 f5 v5 f6 v6 f7 v7 f8 v8 f9 v9 f10 v10"
  echo "RPUSH $(q l:dups) a a \"\" b \"\" a"
  echo "SADD $(q s:bin) \"\x00\x01\" \"\xff\xfe\" plain \"\""
  echo "ZADD $(q z:scores) inf pinf -inf ninf 0 zero -0 negzero 1e-300 tiny 9007199254740993 big 0.1 tenth"
} | run
lua str:bin "local t={} for i=0,255 do t[#t+1]=string.char(i) end redis.call('SET', KEYS[1], table.concat(t))"
lua str:1mib "redis.call('SET', KEYS[1], string.rep('a', 1048576))"

if [ "$field_ttls" = 1 ]; then
  {
    echo "HSET $(q h:fttl) a 1 b 2 c 3 d 4 e 5"
    echo "HPEXPIRE $(q h:fttl) 3600000 FIELDS 1 a"
    echo "HPEXPIRE $(q h:fttl) 7200000 FIELDS 1 b"
    echo "HPEXPIRE $(q h:fttl) 86400123 FIELDS 1 c"
  } | run
fi

# ---- stream: 1,000 entries, 3 deleted, 3 groups, one with 10 pending entries and 2 consumers
lua x:groups "for i=1,1000 do redis.call('XADD', KEYS[1], i..'-1', 'n', i, 'n', 'dup') end"
{
  echo "XDEL $(q x:groups) 10-1 500-1 1000-1"
  echo "XGROUP CREATE $(q x:groups) g1 0"
  echo "XGROUP CREATE $(q x:groups) g2 \$"
  echo "XGROUP CREATE $(q x:groups) g3 300-1"
  echo "XREADGROUP GROUP g1 c1 COUNT 6 STREAMS $(q x:groups) >"
  echo "XREADGROUP GROUP g1 c2 COUNT 4 STREAMS $(q x:groups) >"
} | run

# ---- ttl:*: 1,000 with TTLs from 2 s to 30 days (ms precision), 1,000 without
{
  for i in $(seq 0 999); do
    ms=$(( 2000 + i * 2594 * 1000 + i ))
    echo "PSETEX $(q "ttl:$i") $ms v$i"
    echo "SET $(q "ttl:none:$i") v$i"
  done
} | run

# ---- user:* / cart:* / app:*: small keys of mixed types
mixed() { # name count
  local name="$1" n="$2" i k
  for i in $(seq 1 "$n"); do
    k=$(q "$name:$i")
    case $(( i % 5 )) in
      0) echo "SET $k v$i" ;;
      1) echo "HSET $k name n$i plan p$(( i % 3 ))" ;;
      2) echo "RPUSH $k a$i b$i" ;;
      3) echo "SADD $k m$i n$i" ;;
      4) echo "ZADD $k $i m$i 0.5 n$i" ;;
    esac
  done
}
{ mixed user 10000; mixed cart 1000; mixed app 1000; } | run

# ---- big keys
if [ "$lite" = 0 ]; then
  lua str:50mib "redis.call('SET', KEYS[1], string.rep('b', 52428800))"
  lua h:200k "for i=1,200000,1000 do local a={} for j=i,i+999 do a[#a+1]='f'..j a[#a+1]='v'..j end redis.call('HSET', KEYS[1], unpack(a)) end"
  lua l:100k "for i=1,100000,1000 do local a={} for j=i,i+999 do a[#a+1]='e'..j end redis.call('RPUSH', KEYS[1], unpack(a)) end"
fi

# ---- module types (Redis 8 with the modules loaded)
if [ "$modules" = 1 ]; then
  {
    if echo "$mods" | grep -qx ReJSON; then echo "JSON.SET $(q j:doc) \$ '{\"a\":1,\"b\":[1,2,3],\"c\":\"x\"}'"; fi
    if echo "$mods" | grep -qx bf; then echo "BF.ADD $(q bf:filter) item1"; fi
    if echo "$mods" | grep -qx timeseries; then
      echo "TS.CREATE $(q ts:series)"
      echo "TS.ADD $(q ts:series) 1000 1.5"
      echo "TS.ADD $(q ts:series) 2000 2.5"
    fi
  } | run
fi

# ---- Cluster: one hash tag, keys over all slots
if [ "$cluster" = 1 ]; then
  {
    echo "SET $(q '{tag}a') a"
    echo "SET $(q '{tag}b') b"
    for i in $(seq 0 299); do echo "SET $(q "slot:$i") v$i"; done
  } | run
fi

# ---- performance set
if [ "$bulk" = 1 ]; then
  if [ "$cluster" = 1 ]; then
    pad=$(printf 'x%.0s' $(seq 1 64))
    { for i in $(seq 1 100000); do echo "SET $(q "bulk:$i") $pad$i"; done; } | run
  else
    "${cli[@]}" EVAL "for i=1,100000 do redis.call('SET', ARGV[1]..'bulk:'..i, string.rep('x', 64)..i) end" 0 "$P" >/dev/null
  fi
fi

if [ "$cluster" = 0 ]; then
  echo "seeded db $db: $("${cli[@]}" DBSIZE) keys (redis $version, field TTLs: $field_ttls)"
else
  echo "seeded cluster with prefix '$P' (redis $version)"
fi
