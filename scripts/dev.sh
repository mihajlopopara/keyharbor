#!/usr/bin/env bash
# Run any command inside the KeyHarbor toolchain container, with all test
# fixtures (standalone, ACL, TLS, SSH, Cluster 3+3, Sentinel, Valkey, Dragonfly, Upstash REST, Memcached) running, e.g.:
#   scripts/dev.sh cargo test -p kh-resp
#   scripts/dev.sh pnpm build
set -euo pipefail
cd "$(dirname "$0")/.."
{ [ -f docker/tls/client.crt ] && [ -f docker/ssh/id_plain ]; } || docker compose run --rm -T dev scripts/gen-test-certs.sh
services="redis-standalone redis-acl redis6 redis-tls redis-ssh valkey dragonfly upstash memcached
  redis-cluster-1 redis-cluster-2 redis-cluster-3 redis-cluster-4 redis-cluster-5 redis-cluster-6
  redis-sentinel-primary redis-sentinel-replica redis-sentinel-1 redis-sentinel-2 redis-sentinel-3"
docker compose --profile cluster --profile sentinel up -d --wait $services >/dev/null
# Forms the cluster on first start; a no-op afterwards.
docker compose --profile cluster run --rm -T redis-cluster-init >/dev/null
tty_flag=""; [ -t 0 ] && [ -t 1 ] || tty_flag="-T"
exec docker compose run --rm $tty_flag ${KH_REQUIRE_INTEGRATION:+-e KH_REQUIRE_INTEGRATION=1} dev "$@"
