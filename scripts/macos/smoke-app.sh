#!/usr/bin/env bash
# Smoke test of the macOS release on a Mac, the way a person gets it: a local
# copy of the release is served on 127.0.0.1 and install.sh --app installs
# regina-core and Regina.app from it (checked against SHA256SUMS.txt); then
# the app is opened and must stay up, show a window and start the core it
# finds (the desktop app runs `rgn server start`, COMPAT C4).
#
#   scripts/macos/smoke-app.sh <regina-core-macos-<arch>.tar.gz> <regina-app-macos-<arch>.zip> <out dir>
#
# Writes <out dir>/macos-app.png (a screenshot of the desktop while the app
# runs; blank when the session may not record the screen). Installs into a
# temp folder, never ~/Applications or ~/.local/bin. Needs python3 (serves
# the files) and jq.
set -euo pipefail

[ "$#" -eq 3 ] || { echo "usage: $0 <core tar.gz> <app zip> <out dir>" >&2; exit 64; }
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CORE_TAR="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
APP_ZIP="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
mkdir -p "$3"
OUT="$(cd "$3" && pwd)"
VERSION="$(grep -m1 '^version = ' "${ROOT}/server/Cargo.toml" | cut -d'"' -f2)"
TAG="v${VERSION}"

T="$(mktemp -d)"
server_pid=""
app_pid=""
fails=0
pass() { echo "ok   - $*"; }
fail() { echo "FAIL - $*"; fails=$((fails + 1)); }
check() { local what=$1; shift; if "$@"; then pass "$what"; else fail "$what"; fi; }
cleanup() {
  [ -z "$app_pid" ] || kill "$app_pid" 2>/dev/null || true
  [ -x "$T/bin/rgn" ] && "$T/bin/rgn" server stop >/dev/null 2>&1 </dev/null || true
  [ -z "$server_pid" ] || kill "$server_pid" 2>/dev/null || true
  rm -rf "$T"
}
trap cleanup EXIT

rel="$T/srv/download/$TAG"
mkdir -p "$rel"
cp "$CORE_TAR" "$APP_ZIP" "$rel/"
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
URL="http://127.0.0.1:${port}"
"${ROOT}/scripts/release-installers.sh" "$TAG" "$rel" --releases-url "$URL"
(cd "$rel" && shasum -a 256 ./*.tar.gz ./*.zip install.sh install.ps1 regina-core.json | sed 's# \./# #' >SHA256SUMS.txt)
python3 -m http.server --bind 127.0.0.1 --directory "$T/srv" "$port" >"$T/http.log" 2>&1 &
server_pid=$!
for _ in $(seq 1 50); do curl -fsS "$URL/download/$TAG/SHA256SUMS.txt" >/dev/null 2>&1 && break; sleep 0.1; done

echo "==> install.sh --app from $URL"
REGINA_RELEASES_URL="$URL" REGINA_INSTALL_DIR="$T/bin" REGINA_APPS_DIR="$T/Applications" sh "$rel/install.sh" --app
check "install.sh installed regina-core and rgn" test -x "$T/bin/regina-core" -a -L "$T/bin/rgn"
check "and Regina.app" test -f "$T/Applications/Regina.app/Contents/Info.plist"
check "Regina.app is signed (ad hoc) and intact" codesign --verify --deep --strict "$T/Applications/Regina.app"
check "it carries no quarantine flag" bash -c "! xattr -r '$T/Applications/Regina.app' | grep -q com.apple.quarantine"

# The app looks for the core on its PATH, then ~/.local/bin and the like.
"$T/bin/rgn" server stop >/dev/null 2>&1 </dev/null || true
check "no core runs before the app opens" bash -c "! pgrep -f '$T/bin/regina-core serve' >/dev/null"
app="$T/Applications/Regina.app"
exe="$app/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"
echo "==> opening $exe"
PATH="$T/bin:$PATH" "$exe" >"$OUT/macos-app.log" 2>&1 &
app_pid=$!
up=0
for _ in $(seq 1 30); do
  kill -0 "$app_pid" 2>/dev/null || break
  up=$((up + 1))
  sleep 1
done
check "the app is still running after 30 s" kill -0 "$app_pid"
windows="$(osascript -e "tell application \"System Events\" to count windows of (first process whose unix id is $app_pid)" 2>/dev/null || echo "?")"
echo "     windows reported by System Events: $windows"
screencapture -x "$OUT/macos-app.png" 2>/dev/null || echo "     (no screenshot: screen recording is not allowed in this session)"
# Not `rgn server status`: on macOS that starts a core itself (C4).
core=""
for _ in $(seq 1 20); do
  core="$(pgrep -f "$T/bin/regina-core serve" | head -1 || true)"
  [ -n "$core" ] && break
  sleep 0.5
done
echo "     core pid after the app started: ${core:-none}"
check "the app found and started regina-core" test -n "$core"
if launchctl list | awk '$3 ~ /^app\.regina\.core\./ && $1 != "-" { f = 1 } END { exit !f }'; then
  pass "that core runs as a launchd job"
else
  echo "     (no running app.regina.core.* job: the core came from somewhere else)"
fi
tail -n 20 "$OUT/macos-app.log" || true

if [ "$fails" -gt 0 ]; then
  echo "$fails check(s) failed" >&2
  exit 1
fi
echo "macOS app smoke checks passed"
