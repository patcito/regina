#!/usr/bin/env bash
# Sets the Regina release version everywhere it is written down, so the core
# (`rgn --version`) and the packages agree:
#
#   scripts/bump-version.sh 0.1.41
#
# Where versions live (this script edits all of them):
#   server/Cargo.toml                        [workspace.package] version (rgn --version,
#                                            API hello, rpc.discover info.version)
#   server/Cargo.lock                        the server's own crates
#   packaging/arch/regina-core/PKGBUILD      pkgver
#   packaging/arch/regina-app/PKGBUILD       pkgver
# The *.src.in / *-bin PKGBUILD.in templates take @@VERSION@@ at publish time.
#
# scripts/build-release-local.sh refuses a tag these files disagree with.
set -euo pipefail

if [ "$#" -ne 1 ] || ! printf '%s' "$1" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
  echo "usage: $0 <version, like 0.1.41>" >&2
  exit 2
fi
v="$1"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# The first `version = ` of the workspace manifest, and the lock entries of the
# server's crates (all `regina` or `regina-*`, all at the workspace version).
sed -i "0,/^version = \".*\"/s//version = \"${v}\"/" server/Cargo.toml
sed -i "/^name = \"regina\(-[a-z]*\)\?\"$/{n;s/^version = \".*\"/version = \"${v}\"/}" server/Cargo.lock
sed -i "s/^pkgver=.*/pkgver=${v}/" packaging/arch/regina-core/PKGBUILD packaging/arch/regina-app/PKGBUILD

echo "Set ${v}. Review with: git diff --stat"
