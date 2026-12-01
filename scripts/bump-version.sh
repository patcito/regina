#!/usr/bin/env bash
# Sets the Regina release version everywhere it is written down, so the core
# (`rgn --version`) and the packages agree:
#
#   scripts/bump-version.sh 0.1.27
#
# Where versions live (this script edits all of them):
#   core/crates/herdr-core/Cargo.toml        version (rgn --version, API hello)
#   core/Cargo.lock                          the herdr-core entry
#   core/schema/hc.openrpc.json              info.version
#   core/schema/released.openrpc.json        info.version
#   packaging/arch/regina-core/PKGBUILD      pkgver
#   packaging/arch/regina-app/PKGBUILD       pkgver
# The *.src.in / *-bin PKGBUILD.in templates take @@VERSION@@ at publish time.
#
# scripts/build-release-local.sh refuses a tag these files disagree with.
set -euo pipefail

if [ "$#" -ne 1 ] || ! printf '%s' "$1" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
  echo "usage: $0 <version, like 0.1.27>" >&2
  exit 2
fi
v="$1"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# The first `version = ` of a manifest's [package], and the lock entry after `name = "<crate>"`.
sed -i "0,/^version = \".*\"/s//version = \"${v}\"/" core/crates/herdr-core/Cargo.toml
sed -i "/^name = \"herdr-core\"$/{n;s/^version = \".*\"/version = \"${v}\"/}" core/Cargo.lock
# info.version is the last "version" in the schema files.
for f in core/schema/hc.openrpc.json core/schema/released.openrpc.json; do
  line=$(grep -n '^    "version": "' "$f" | tail -1 | cut -d: -f1)
  sed -i "${line}s/\"version\": \".*\"/\"version\": \"${v}\"/" "$f"
done
sed -i "s/^pkgver=.*/pkgver=${v}/" packaging/arch/regina-core/PKGBUILD packaging/arch/regina-app/PKGBUILD

echo "Set ${v}. Review with: git diff --stat"
