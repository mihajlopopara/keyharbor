#!/usr/bin/env bash
# Sets the app version everywhere and refreshes Cargo.lock.
# Usage: scripts/bump-version.sh 0.2.0
set -euo pipefail
cd "$(dirname "$0")/.."
v="${1:?new version, e.g. 0.2.0}"
[[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "not a semver: $v"; exit 1; }
# First "version" key only (JSON files), and only [workspace.package] in Cargo.toml.
perl -0pi -e "s/\"version\":\s*\"[^\"]+\"/\"version\": \"$v\"/" package.json src-tauri/tauri.conf.json
perl -0pi -e "s/(\[workspace\.package\][^\[]*?\nversion = \")[^\"]+\"/\${1}$v\"/" Cargo.toml
scripts/dev.sh cargo update --workspace --offline >/dev/null 2>&1 || scripts/dev.sh cargo update --workspace
scripts/check-version.sh "$v"
