#!/usr/bin/env bash
# Writes the files a release publishes beside its core archives, from those
# archives:
#
#   install.sh        what the app's "install core" runs on Linux and macOS
#                     (curl -fsSL <releases>/latest/download/install.sh | sh);
#                     with REGINA_INSTALL_APP=1 on a Mac it also installs
#                     Regina.app from the release's regina-app-macos-<arch>.zip
#   install.ps1       the same on Windows (irm ... | iex): installs the
#                     regina-core-windows-<arch>.zip of the release, or says
#                     Windows is not supported yet when the release has none;
#                     with REGINA_INSTALL_APP=1 also the desktop app from its
#                     regina-app-windows-<arch>.zip
#   regina-core.json  the manifest `rgn update` reads (COMPAT.md H7):
#                     {version, generation, targets{"<os>-<arch>": {url, sha256}}}
#
# Usage:
#   scripts/release-installers.sh <tag> <dir> [--releases-url URL]
#
# <dir> holds the release's regina-core-<os>-<arch>.tar.gz archives and its
# regina-core-windows-<arch>.zip (the output of scripts/build-release-local.sh,
# scripts/windows/build.sh and scripts/macos/build-core.sh), and may hold the
# desktop apps (regina-app-windows-<arch>.zip, regina-app-macos-<arch>.zip, from
# .github/workflows/desktop-builds.yml): install.ps1 lists the Windows ones. The manifest points at
# <releases-url>/download/<tag>/<archive>; the default releases URL is the
# GitHub one, a test passes a local server's.
set -euo pipefail

die() { echo "release-installers: $*" >&2; exit 1; }

[ "$#" -ge 2 ] || die "usage: $0 <tag> <dir> [--releases-url URL]"
TAG=$1
DIR=$2
shift 2
BASE=https://github.com/patcito/regina/releases
while [ "$#" -gt 0 ]; do
  case "$1" in
    --releases-url) [ "$#" -ge 2 ] || die "--releases-url needs a URL"; BASE=$2; shift 2 ;;
    *) die "unknown option: $1" ;;
  esac
done
BASE=${BASE%/}

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
[[ "$TAG" =~ ^v[0-9]+(\.[0-9]+)+(-[0-9A-Za-z.]+)?$ ]] || die "$TAG is not a release tag (v<X.Y.Z>)"
VERSION=${TAG#v}
[ -d "$DIR" ] || die "$DIR is not a folder"

# The protocol generation this core speaks; `rgn update` refuses a manifest
# of another one without --force.
GENERATION="$(sed -n 's/^pub const GENERATION: u64 = \([0-9][0-9]*\);$/\1/p' "${ROOT}/server/crates/regina-proto/src/lib.rs")"
[ -n "$GENERATION" ] || die "cannot read GENERATION from server/crates/regina-proto/src/lib.rs"

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print $1}'; else shasum -a 256 "$1" | awk '{print $1}'; fi
}

host_target() {
  local os arch
  case "$(uname -s)" in Linux) os=linux ;; Darwin) os=macos ;; *) os=other ;; esac
  case "$(uname -m)" in x86_64 | amd64) arch=x86_64 ;; aarch64 | arm64) arch=aarch64 ;; *) arch=other ;; esac
  echo "${os}-${arch}"
}

shopt -s nullglob
for f in "$DIR"/regina-core-windows-*; do
  case "${f##*/}" in
    regina-core-windows-*.zip | regina-core-windows-*-setup.exe) ;;
    *) die "${f##*/}: a Windows build is a regina-core-windows-<arch>.zip (and its -setup.exe), nothing else" ;;
  esac
done
archives=("$DIR"/regina-core-*.tar.gz)
zips=("$DIR"/regina-core-windows-*.zip)
[ "$(( ${#archives[@]} + ${#zips[@]} ))" -gt 0 ] || die "no regina-core-<os>-<arch>.tar.gz or regina-core-windows-<arch>.zip in $DIR"
app_targets=()
for f in "$DIR"/regina-app-*; do
  name=${f##*/}
  case "$name" in
    regina-app-windows-x86_64.zip | regina-app-windows-x86_64-setup.exe | regina-app-macos-aarch64.zip | regina-app-macos-x86_64.zip) ;;
    *) die "$name: a desktop app is regina-app-windows-x86_64.zip (and its -setup.exe) or regina-app-macos-<aarch64|x86_64>.zip" ;;
  esac
  case "$name" in
    regina-app-windows-*.zip)
      command -v unzip >/dev/null 2>&1 || die "needs unzip to check $name"
      unzip -Z1 "$f" | grep -iE '^Regina/[^/]+\.exe$' >/dev/null || die "$name holds no Regina/<app>.exe"
      t=${name#regina-app-}
      app_targets+=("'${t%.zip}'")
      ;;
    regina-app-macos-*.zip)
      command -v unzip >/dev/null 2>&1 || die "needs unzip to check $name"
      unzip -Z1 "$f" | grep -x 'Regina.app/Contents/Info.plist' >/dev/null || die "$name holds no Regina.app"
      ;;
  esac
done

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

entries=()
targets=()
for archive in "${archives[@]}"; do
  name=${archive##*/}
  target=${name#regina-core-}
  target=${target%.tar.gz}
  [[ "$target" =~ ^(linux|macos)-(x86_64|aarch64)$ ]] || die "$name: not a regina-core-<os>-<arch>.tar.gz archive"
  # grep without -q: an early exit would fail tar with SIGPIPE under pipefail.
  tar -tzf "$archive" | grep -x 'regina-core' >/dev/null || die "$name holds no regina-core"
  tar -tvzf "$archive" rgn | grep -- '-> regina-core' >/dev/null || die "$name has no rgn -> regina-core link"
  # The archive this machine can run must be this release.
  if [ "$target" = "$(host_target)" ]; then
    mkdir "${stage}/${target}"
    tar -xzf "$archive" -C "${stage}/${target}" regina-core
    got="$("${stage}/${target}/regina-core" --version)"
    [ "$got" = "rgn ${VERSION}" ] || die "$name: regina-core --version says '$got', not 'rgn ${VERSION}'"
  fi
  entries+=("$(printf '    "%s": {\n      "url": "%s/download/%s/%s",\n      "sha256": "%s"\n    }' "$target" "$BASE" "$TAG" "$name" "$(sha256 "$archive")")")
  targets+=("$target")
done

# Windows: a zip (COMPAT H7) with regina-core.exe and its rgn.exe copy.
windows_targets=()
for archive in "${zips[@]}"; do
  name=${archive##*/}
  target=${name#regina-core-}
  target=${target%.zip}
  [[ "$target" =~ ^windows-(x86_64|aarch64)$ ]] || die "$name: not a regina-core-windows-<arch>.zip archive"
  command -v unzip >/dev/null 2>&1 || die "needs unzip to check $name"
  listing="$(unzip -Z1 "$archive")" || die "$name is not a zip"
  for f in regina-core.exe rgn.exe LICENSE; do
    grep -qx "$f" <<<"$listing" || die "$name holds no $f"
  done
  # Both are the same program: rgn.exe must not be some other build.
  unzip -p "$archive" regina-core.exe >"${stage}/core.exe" && unzip -p "$archive" rgn.exe >"${stage}/rgn.exe"
  cmp -s "${stage}/core.exe" "${stage}/rgn.exe" || die "$name: rgn.exe is not the same binary as regina-core.exe"
  [ "$(head -c 2 "${stage}/core.exe")" = "MZ" ] || die "$name: regina-core.exe is not a Windows executable"
  setup="${archive%.zip}-setup.exe"
  if [ -f "$setup" ]; then
    cmp -s "$setup" "${stage}/core.exe" || die "${setup##*/} is not the zip's regina-core.exe"
  fi
  # The version is in the binary; this machine cannot run it.
  grep -aqF "$VERSION" "${stage}/core.exe" || die "$name: regina-core.exe does not carry version ${VERSION}"
  entries+=("$(printf '    "%s": {\n      "url": "%s/download/%s/%s",\n      "sha256": "%s"\n    }' "$target" "$BASE" "$TAG" "$name" "$(sha256 "$archive")")")
  targets+=("$target")
  windows_targets+=("'$target'")
done

{
  printf '{\n  "version": "%s",\n  "generation": %s,\n  "targets": {\n' "$VERSION" "$GENERATION"
  for i in "${!entries[@]}"; do
    if [ "$i" -gt 0 ]; then printf ',\n'; fi
    printf '%s' "${entries[$i]}"
  done
  printf '\n  }\n}\n'
} > "${DIR}/regina-core.json"

sed "s/@@TAG@@/${TAG}/g" "${ROOT}/packaging/install/install.sh.in" > "${DIR}/install.sh"
list="$(IFS=,; echo "${targets[*]}")"
wlist="$(IFS=,; echo "${windows_targets[*]}")"
alist="$(IFS=,; echo "${app_targets[*]}")"
sed -e "s/@@TAG@@/${TAG}/g" -e "s/@@TARGETS@@/${list//,/, }/g" -e "s/@@WINDOWS_TARGETS@@/${wlist//,/, }/g" \
  -e "s/@@WINDOWS_APP_TARGETS@@/${alist//,/, }/g" "${ROOT}/packaging/install/install.ps1.in" > "${DIR}/install.ps1"
for f in install.sh install.ps1; do
  ! grep -q '@@' "${DIR}/${f}" || die "${f}: a placeholder is left"
done
sh -n "${DIR}/install.sh" || die "install.sh does not parse"
if command -v jq >/dev/null 2>&1; then
  jq -e --arg v "$VERSION" '.version == $v and (.targets | length > 0)' <"${DIR}/regina-core.json" >/dev/null \
    || die "regina-core.json is not the manifest it should be"
fi

echo "==> wrote install.sh, install.ps1 and regina-core.json for ${TAG} (${list}) in ${DIR}"
