#!/usr/bin/env bash
# Sets the Regina release version everywhere it is written down, so the core
# (`rgn --version`), the app (`herdr-app --version`) and the packages agree:
#
#   scripts/bump-version.sh 0.1.27
#
# Where versions live (this script edits all of them):
#   core/crates/herdr-core/Cargo.toml        version (rgn --version, API hello)
#   core/Cargo.lock                          the herdr-core entry
#   core/schema/hc.openrpc.json              info.version
#   core/schema/released.openrpc.json        info.version
#   app/Cargo.toml                           version (herdr-app --version)
#   app/Cargo.lock                           the herdr-app entry
#   app/THIRD-PARTY-NOTICES                  "herdr-app X" lines
#   packaging/arch/regina-core/PKGBUILD      pkgver
#   packaging/arch/regina-app/PKGBUILD       pkgver
# The *.src.in / *-bin PKGBUILD.in templates take @@VERSION@@ at publish time.
# app/CHANGELOG.md needs a "## [X] - YYYY-MM-DD" entry on top (the app shows
# it after an update, and a test checks it); this script stops if it is missing.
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

# On top: the app shows the first entry as this version's notes, and a test checks it.
case "$(grep -m1 '^## \[' app/CHANGELOG.md)" in
  "## [${v}] - "*) ;;
  *)
    echo "error: write the app's notes first: app/CHANGELOG.md needs '## [${v}] - YYYY-MM-DD' on top" >&2
    echo "(notes written under an unreleased version go under ${v} instead)" >&2
    exit 1
    ;;
esac

# The first `version = ` of a manifest's [package], and the lock entry after `name = "<crate>"`.
sed -i "0,/^version = \".*\"/s//version = \"${v}\"/" core/crates/herdr-core/Cargo.toml app/Cargo.toml
sed -i "/^name = \"herdr-core\"$/{n;s/^version = \".*\"/version = \"${v}\"/}" core/Cargo.lock
sed -i "/^name = \"herdr-app\"$/{n;s/^version = \".*\"/version = \"${v}\"/}" app/Cargo.lock
# info.version is the last "version" in the schema files.
for f in core/schema/hc.openrpc.json core/schema/released.openrpc.json; do
  line=$(grep -n '^    "version": "' "$f" | tail -1 | cut -d: -f1)
  sed -i "${line}s/\"version\": \".*\"/\"version\": \"${v}\"/" "$f"
done
sed -i -E "s/herdr-app [0-9]+\.[0-9]+\.[0-9]+/herdr-app ${v}/g" app/THIRD-PARTY-NOTICES
sed -i "s/^pkgver=.*/pkgver=${v}/" packaging/arch/regina-core/PKGBUILD packaging/arch/regina-app/PKGBUILD

echo "Set ${v}. Review with: git diff --stat"
