#!/usr/bin/env bash
# Run any command inside the KeyHarbor toolchain container, e.g.:
#   scripts/dev.sh cargo test -p kh-engine
#   scripts/dev.sh pnpm build
set -euo pipefail
cd "$(dirname "$0")/.."
{ [ -f docker/tls/client.crt ] && [ -f docker/ssh/id_plain ]; } || docker compose run --rm -T dev scripts/gen-test-certs.sh
docker compose up -d --wait redis-standalone redis-acl redis6 redis-tls redis-ssh >/dev/null
exec docker compose run --rm dev "$@"
