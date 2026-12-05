#!/usr/bin/env bash
# Cross-builds the Windows regina-core on Linux, with no Windows involved:
#
#   dist/windows/regina-core-windows-x86_64.zip        regina-core.exe, rgn.exe,
#                                                      LICENSE, THIRD-PARTY-NOTICES
#   dist/windows/regina-core-windows-x86_64-setup.exe  the same binary; double-
#                                                      clicked, it installs per user
#
# Rust's x86_64-pc-windows-gnu target with Zig 0.16 as C compiler, linker
# and dlltool (Zig carries the mingw-w64 headers and import libraries, and
# libghostty-vt is built with it anyway), so the only toolchain is rustup's
# target plus the Zig the Linux build already needs. The runtime is linked
# statically: deploy.py walks the PE import tables and fails if anything but
# Windows system DLLs is imported (it would copy one found in --search
# folders: the windeployqt step a Qt app needs, empty here).
#
# Usage: scripts/windows/build.sh [--out DIR] [--debug]
# Under safewrap: safewrap scripts/windows/build.sh (cargo runs inside it).
# Then: scripts/windows/smoke-wine.sh <unzipped folder>, when Wine is here.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
W="${ROOT}/scripts/windows"
OUT="${ROOT}/dist/windows"
PROFILE=release
while [ "$#" -gt 0 ]; do
  case "$1" in
    --out) OUT=$2; shift 2 ;;
    --debug) PROFILE=debug; shift ;;
    *) echo "usage: $0 [--out DIR] [--debug]" >&2; exit 2 ;;
  esac
done
TARGET=x86_64-pc-windows-gnu
NAME=regina-core-windows-x86_64
PY=${PYTHON:-python3}

if command -v rustup >/dev/null 2>&1 && ! rustup target list --installed | grep -qx "$TARGET"; then
  echo "==> Installing Rust target $TARGET"
  rustup target add "$TARGET"
fi
. "${W}/env.sh"

flags=(--locked --target "$TARGET" --manifest-path "${ROOT}/server/Cargo.toml" -p regina)
[ "$PROFILE" = release ] && flags+=(--release)
echo "==> Building regina-core.exe ($PROFILE, $TARGET, Zig $("$ZIG" version))"
cargo build "${flags[@]}"
exe="${ROOT}/server/target/${TARGET}/${PROFILE}/regina-core.exe"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "${stage}/${NAME}" "$OUT"
pkg="${stage}/${NAME}"
cp "$exe" "${pkg}/regina-core.exe"
# rgn.exe is the same program (it reads its subcommand, not its name); a
# copy, since a zip carries no links and `rgn update` refreshes both.
cp "$exe" "${pkg}/rgn.exe"
cp "${ROOT}/LICENSE" "${pkg}/LICENSE"
cp "${ROOT}/server/THIRD-PARTY-NOTICES" "${pkg}/THIRD-PARTY-NOTICES"

echo "==> DLL closure"
search=()
for d in ${WINDOWS_DLL_SEARCH:-}; do search+=(--search "$d"); done
$PY -I "${W}/deploy.py" "$pkg" "${pkg}/regina-core.exe" "${search[@]}"

rm -f "${OUT}/${NAME}.zip"
(cd "$pkg" && zip -q -X -9 "${OUT}/${NAME}.zip" ./*)
cp "$exe" "${OUT}/${NAME}-setup.exe"

echo "==> Built in ${OUT}:"
ls -l "${OUT}/${NAME}.zip" "${OUT}/${NAME}-setup.exe"
(cd "$OUT" && sha256sum "${NAME}.zip" "${NAME}-setup.exe")
unzip -l "${OUT}/${NAME}.zip"
