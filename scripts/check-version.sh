#!/usr/bin/env bash
# Fails unless package.json, the Cargo workspace and tauri.conf.json all carry
# the expected version. Usage: scripts/check-version.sh 0.1.0
set -euo pipefail
cd "$(dirname "$0")/.."
want="${1:?expected version, e.g. 0.1.0}"
pkg=$(grep -m1 '"version"' package.json | sed -E 's/.*"version": *"([^"]+)".*/\1/')
tauri=$(grep -m1 '"version"' src-tauri/tauri.conf.json | sed -E 's/.*"version": *"([^"]+)".*/\1/')
cargo=$(sed -n '/^\[workspace.package\]/,/^\[/p' Cargo.toml | grep -m1 '^version' | sed -E 's/.*"([^"]+)".*/\1/')
status=0
for pair in "package.json:$pkg" "tauri.conf.json:$tauri" "Cargo.toml:$cargo"; do
  if [ "${pair#*:}" != "$want" ]; then echo "version mismatch: ${pair%%:*} has ${pair#*:}, tag wants $want"; status=1; fi
done
[ $status -eq 0 ] && echo "all versions are $want"
exit $status
