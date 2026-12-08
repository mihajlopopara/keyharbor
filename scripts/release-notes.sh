#!/usr/bin/env bash
# Prints the GitHub Release notes for a version: its CHANGELOG.md section
# followed by the download table (.github/release-downloads.md).
# Fails if CHANGELOG.md has no section for the version.
# Usage: scripts/release-notes.sh 0.6.0
set -euo pipefail
cd "$(dirname "$0")/.."
want="${1:?version, e.g. 0.6.0}"
section=$(awk -v v="$want" '
  /^## \[/ { if (on) exit; if (index($0, "## [" v "]") == 1) { on = 1; next } }
  /^\[[^]]+\]: / { if (on) exit }
  on { print }
' CHANGELOG.md)
if [ -z "$(printf '%s' "$section" | tr -d '[:space:]')" ]; then
  echo "CHANGELOG.md has no entries for $want: add a '## [$want] - YYYY-MM-DD' section" >&2
  exit 1
fi
printf "## What's new in %s\n\n%s\n\n" "$want" "$(printf '%s\n' "$section" | sed -e '/./,$!d')"
cat .github/release-downloads.md
