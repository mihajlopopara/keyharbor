#!/usr/bin/env bash
# Sets the app version everywhere, refreshes Cargo.lock and turns the
# Unreleased section of CHANGELOG.md into the new version's section.
# Usage: scripts/bump-version.sh 0.2.0
set -euo pipefail
cd "$(dirname "$0")/.."
v="${1:?new version, e.g. 0.2.0}"
[[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || { echo "not a semver: $v"; exit 1; }
# First "version" key only (JSON files), and only [workspace.package] in Cargo.toml.
perl -0pi -e "s/\"version\":\s*\"[^\"]+\"/\"version\": \"$v\"/" package.json src-tauri/tauri.conf.json
perl -0pi -e "s/(\[workspace\.package\][^\[]*?\nversion = \")[^\"]+\"/\${1}$v\"/" Cargo.toml
scripts/dev.sh cargo update --workspace --offline >/dev/null 2>&1 || scripts/dev.sh cargo update --workspace
# CHANGELOG.md: "## [Unreleased]" -> a new "## [v] - today" under an empty Unreleased,
# and the comparison links follow.
if ! grep -q "^## \[$v\]" CHANGELOG.md; then
  prev=$(grep -m1 -oE '^## \[[0-9][^]]*\]' CHANGELOG.md | sed -E 's/## \[(.*)\]/\1/')
  V="$v" D="$(date +%F)" P="$prev" perl -0pi -e '
    s/^## \[Unreleased\]\n/## [Unreleased]\n\n## [$ENV{V}] - $ENV{D}\n/m;
    s{^\[Unreleased\]: (\S+)/compare/v\S+\.\.\.HEAD$}{[Unreleased]: $1/compare/v$ENV{V}...HEAD\n[$ENV{V}]: $1/compare/v$ENV{P}...v$ENV{V}}m;
  ' CHANGELOG.md
fi
scripts/check-version.sh "$v"
scripts/release-notes.sh "$v" >/dev/null
