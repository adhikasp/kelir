#!/usr/bin/env bash
# Bump kelir's version for a release.
#
# usage: scripts/bump-version.sh X.Y.Z
#
# Sets [package].version in Cargo.toml, updates the lock file, and turns the
# CHANGELOG's "## [Unreleased]" heading into "## [X.Y.Z] - <today>" under a
# fresh, empty Unreleased section. Commit the three files and merge to main:
# the release workflow sees a version with no tag, builds every target and
# publishes the GitHub Release `vX.Y.Z` with SHA256SUMS.
set -euo pipefail
cd "$(dirname "$0")/.."

new="${1:?usage: scripts/bump-version.sh X.Y.Z}"
new="${new#v}"
if ! printf '%s' "$new" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
  echo "bump-version: '$new' is not a semantic version" >&2
  exit 2
fi
old="$(awk -F'"' '/^\[package\]/{p=1} p && /^version[[:space:]]*=/{print $2; exit}' Cargo.toml)"
if [ "$old" = "$new" ]; then
  echo "bump-version: Cargo.toml is already $new" >&2
  exit 2
fi

# Only the first `version =` after [package]: dependency versions stay put.
awk -v new="$new" '
  /^\[package\]/ { p = 1 }
  p && !done && /^version[[:space:]]*=/ { print "version = \"" new "\""; done = 1; next }
  { print }
' Cargo.toml > Cargo.toml.tmp && mv Cargo.toml.tmp Cargo.toml

cargo update --workspace --offline >/dev/null 2>&1 || cargo update --workspace >/dev/null

if grep -q '^## \[Unreleased\]' CHANGELOG.md; then
  today="$(date +%Y-%m-%d)"
  awk -v new="$new" -v today="$today" '
    !done && /^## \[Unreleased\]/ { print; print ""; print "## [" new "] - " today; done = 1; next }
    { print }
  ' CHANGELOG.md > CHANGELOG.md.tmp && mv CHANGELOG.md.tmp CHANGELOG.md
fi

echo "bump-version: $old -> $new (Cargo.toml, Cargo.lock, CHANGELOG.md)"
