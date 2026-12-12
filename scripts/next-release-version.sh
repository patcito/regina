#!/usr/bin/env bash
# Computes the next patch release version (X.Y.(Z+1)) for Regina.
#
# Reads the active major.minor.patch from server/Cargo.toml ([workspace.package]
# version), checks all git tags in the same major.minor series (vX.Y.*), takes
# the highest patch number across both, and increments patch by 1.
#
# Scoping tag lookup to the active major.minor series prevents legacy upstream
# tags from other series (e.g. v0.9.0) from jumping the version.
#
# Usage:
#   scripts/next-release-version.sh [repo-dir]
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"
CARGO_TOML="${ROOT}/server/Cargo.toml"

if [ ! -f "$CARGO_TOML" ]; then
  echo "error: ${CARGO_TOML} not found" >&2
  exit 1
fi

cargo_ver="$(sed -n 's/^version = "\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)"$/\1/p' "$CARGO_TOML" | head -n 1)"
if [ -z "$cargo_ver" ]; then
  echo "error: could not parse X.Y.Z version from ${CARGO_TOML}" >&2
  exit 1
fi

IFS=. read -r major minor cargo_patch <<< "$cargo_ver"
max_patch=$((10#$cargo_patch))

if git -C "$ROOT" rev-parse --git-dir >/dev/null 2>&1; then
  while IFS= read -r tag; do
    [ -n "$tag" ] || continue
    patch_str="${tag#v${major}.${minor}.}"
    if printf '%s\n' "$patch_str" | grep -Eq '^[0-9]+$'; then
      tag_patch=$((10#$patch_str))
      if [ "$tag_patch" -gt "$max_patch" ]; then
        max_patch="$tag_patch"
      fi
    fi
  done < <(git -C "$ROOT" tag -l "v${major}.${minor}.*")
fi

next_patch=$((max_patch + 1))
next="${major}.${minor}.${next_patch}"

if git -C "$ROOT" rev-parse --git-dir >/dev/null 2>&1; then
  while git -C "$ROOT" rev-parse -q --verify "refs/tags/v${next}" >/dev/null 2>&1; do
    next_patch=$((next_patch + 1))
    next="${major}.${minor}.${next_patch}"
  done
fi

printf '%s\n' "$next"
