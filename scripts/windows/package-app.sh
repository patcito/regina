#!/usr/bin/env bash
# Wraps the Windows app folder (scripts/windows/build-app.sh) in its installer,
# regina-app-windows-x86_64-setup.exe, with Inno Setup 6
# (packaging/windows/regina-app.iss): per user, no admin, Start menu entry,
# uninstaller. Given the release's regina-core.exe it installs the core too
# (`regina-core.exe __setup`), so the app finds a core on first start.
#
# Usage (Git Bash on Windows):
#   scripts/windows/package-app.sh <app folder> <app exe name> <out dir> [regina-core.exe]
# Needs ISCC.exe (Inno Setup 6) on PATH or in its default folder.
set -euo pipefail

[ "$#" -ge 3 ] && [ "$#" -le 4 ] || { echo "usage: $0 <app folder> <app exe name> <out dir> [regina-core.exe]" >&2; exit 2; }
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
APP_DIR="$(cd "$1" && pwd)"
APP_EXE=$2
mkdir -p "$3"
OUT="$(cd "$3" && pwd)"
CORE="${4:-}"
[ -f "${APP_DIR}/${APP_EXE}" ] || { echo "$0: no ${APP_EXE} in ${APP_DIR}" >&2; exit 2; }
[ -z "$CORE" ] || [ -f "$CORE" ] || { echo "$0: no $CORE" >&2; exit 2; }
if [ ! -f "${APP_DIR}/regina_tsnet.dll" ] && [ -f "${ROOT}/mobile/libs/windows-x86_64/bin/regina_tsnet.dll" ]; then
  cp -f "${ROOT}/mobile/libs/windows-x86_64/bin/regina_tsnet.dll" "${APP_DIR}/regina_tsnet.dll"
fi
[ -f "${APP_DIR}/regina_tsnet.dll" ] || echo "$0: warning: regina_tsnet.dll not found in ${APP_DIR}; embedded Headscale will be unavailable" >&2

ISCC="$(command -v iscc || command -v ISCC || true)"
for c in "/c/Program Files (x86)/Inno Setup 6/ISCC.exe" "/c/Program Files/Inno Setup 6/ISCC.exe"; do
  [ -n "$ISCC" ] || { [ -x "$c" ] && ISCC=$c; }
done
[ -n "$ISCC" ] || { echo "$0: Inno Setup 6 (ISCC.exe) not found: choco install innosetup" >&2; exit 2; }

VERSION="$(grep -m1 '^version = ' "${ROOT}/server/Cargo.toml" | cut -d'"' -f2)"
win() { cygpath -w "$1"; }
export REGINA_APP_DIR REGINA_APP_EXE REGINA_APP_VERSION REGINA_CORE_EXE REGINA_OUT_DIR
REGINA_APP_DIR="$(win "$APP_DIR")"
REGINA_APP_EXE="$APP_EXE"
REGINA_APP_VERSION="$VERSION"
REGINA_CORE_EXE="$([ -n "$CORE" ] && win "$(cd "$(dirname "$CORE")" && pwd)/$(basename "$CORE")" || true)"
REGINA_OUT_DIR="$(win "$OUT")"
# Git Bash would rewrite /Q as a path; the script path is a Windows one already.
MSYS2_ARG_CONV_EXCL='*' "$ISCC" /Q "$(win "${ROOT}/packaging/windows/regina-app.iss")"
setup="${OUT}/regina-app-windows-x86_64-setup.exe"
[ -f "$setup" ] || { echo "$0: ISCC wrote no $setup" >&2; exit 1; }
echo "==> ${setup} ($(wc -c <"$setup" | tr -d ' ') bytes)${CORE:+, with regina-core.exe}"
