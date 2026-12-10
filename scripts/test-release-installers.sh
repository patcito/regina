#!/usr/bin/env bash
# End-to-end test of what a release publishes for installing and updating the
# core (scripts/release-installers.sh): a fake release of the given
# regina-core is laid out as GitHub serves one, served on 127.0.0.1, and
#
#   - install.sh runs exactly as the app's "install core" runs it
#     (curl -fsSL <releases>/latest/download/install.sh | sh), in a scratch
#     HOME: installs, installs again, keeps another rgn, honours
#     REGINA_INSTALL_DIR, refuses a tampered archive and an unbuilt CPU, and
#     sends Windows to install.ps1;
#   - `rgn update` reads the generated regina-core.json: up to date, then
#     --force through the manifest's url and sha256, then a tampered archive;
#   - install.ps1 says Windows is not supported yet (run when pwsh exists);
#   - with a Windows zip (scripts/windows/build.sh): the manifest carries it,
#     the generator refuses a zip whose rgn.exe is another binary, and
#     install.ps1 (run when pwsh exists) downloads it, checks it against
#     SHA256SUMS.txt and refuses it tampered. It stops where it would run the
#     Windows binary: that part is scripts/windows/smoke-wine.sh's.
#
# Usage: scripts/test-release-installers.sh path/to/regina-core [path/to/regina-core-windows-x86_64.zip]
#
# Nothing outside a fresh temp folder is touched: every command runs with
# env -i and its own HOME, XDG folders and REGINA_SESSION, and no core is
# started. PYTHON (default python3) serves the files.
set -euo pipefail

[ "$#" -ge 1 ] && [ "$#" -le 2 ] && [ -x "$1" ] || { echo "usage: $0 path/to/regina-core [path/to/regina-core-windows-x86_64.zip]" >&2; exit 64; }
BIN="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
WINZIP=""
if [ "$#" -eq 2 ]; then
  [ -f "$2" ] || { echo "$0: no such zip: $2" >&2; exit 64; }
  WINZIP="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
fi
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PY=${PYTHON:-python3}
command -v jq >/dev/null || { echo "$0: needs jq" >&2; exit 64; }
jqt() { jq -e "$@" >/dev/null; }
# GNU sha256sum, or macOS's shasum: the same output format.
sha256sum() { if command -v sha256sum >/dev/null 2>&1; then command sha256sum "$@"; else shasum -a 256 "$@"; fi; }

T="$(mktemp -d)"
server_pid=""
cleanup() {
  [ -z "$server_pid" ] || kill "$server_pid" 2>/dev/null || true
  rm -rf "$T"
}
trap cleanup EXIT

# Results go to fd 3, so a check whose command's output is redirected still reports.
exec 3>&1
fails=0
pass() { echo "ok   - $*" >&3; }
fail() { echo "FAIL - $*" >&3; fails=$((fails + 1)); }
check() { local what=$1; shift; if "$@"; then pass "$what"; else fail "$what"; fi; }

VERSION="$("$BIN" --version | awk '{print $2}')"
TAG="v${VERSION}"
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) TARGET=linux-x86_64 ;;
  Linux-aarch64) TARGET=linux-aarch64 ;;
  Darwin-arm64) TARGET=macos-aarch64 ;;
  Darwin-x86_64) TARGET=macos-x86_64 ;;
  *) echo "$0: cannot run here ($(uname -sm))" >&2; exit 64 ;;
esac
ASSET="regina-core-${TARGET}.tar.gz"

# The release, as scripts/build-release-local.sh packages the core.
srv="$T/srv"
port="$($PY -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
URL="http://127.0.0.1:${port}"
good="$srv/good/download/$TAG"
mkdir -p "$good" "$T/pkg"
install -m755 "$BIN" "$T/pkg/regina-core"
ln -s regina-core "$T/pkg/rgn"
cp "$ROOT/LICENSE" "$T/pkg/LICENSE"
tar -C "$T/pkg" -czf "$good/$ASSET" regina-core rgn LICENSE
"$ROOT/scripts/release-installers.sh" "$TAG" "$good" --releases-url "$URL/good"
# SHA256SUMS.txt as release.yml writes it.
(cd "$good" && sha256sum "$ASSET" install.sh install.ps1 regina-core.json > SHA256SUMS.txt)
mkdir -p "$srv/good/latest"
ln -s "../download/$TAG" "$srv/good/latest/download"
# The same release with its archive replaced after the checksums were taken
# (by another valid archive: only the checksum can tell).
mkdir -p "$srv/bad/download" "$srv/bad/latest"
cp -r "$good" "$srv/bad/download/$TAG"
printf 'tampered\n' > "$T/pkg/EXTRA"
tar -C "$T/pkg" -czf "$srv/bad/download/$TAG/$ASSET" regina-core rgn LICENSE EXTRA
sed "s|$URL/good/|$URL/bad/|" "$srv/bad/download/$TAG/regina-core.json" >"$T/bad.json" && mv "$T/bad.json" "$srv/bad/download/$TAG/regina-core.json"
ln -s "../download/$TAG" "$srv/bad/latest/download"

$PY -m http.server --bind 127.0.0.1 --directory "$srv" "$port" >"$T/http.log" 2>&1 &
server_pid=$!
curl -fs --retry 30 --retry-delay 1 --retry-connrefused -o /dev/null "$URL/good/latest/download/regina-core.json" \
  || { cat "$T/http.log" >&2; echo "$0: the file server did not come up" >&2; exit 1; }

# The generated manifest.
m="$good/regina-core.json"
check "manifest: version, generation 1, this target's url and sha256" jqt \
  --arg v "$VERSION" --arg t "$TARGET" --arg u "$URL/good/download/$TAG/$ASSET" --arg s "$(sha256sum "$good/$ASSET" | awk '{print $1}')" \
  '.version == $v and .generation == 1 and .targets[$t].url == $u and .targets[$t].sha256 == $s' "$m"
check "install.ps1 names the release" grep -q "release \$tag has no Windows build" "$good/install.ps1"
check "and has no Windows target to install" grep -q "^    \$windows = @()$" "$good/install.ps1"
check "install.ps1 is this release's" grep -q "^    \$tag = '$TAG'$" "$good/install.ps1"

# A scratch world per run: HOME, XDG folders, session.
world() {
  local w="$T/w/$1"
  mkdir -p "$w/home" "$w/state" "$w/config" "$w/run"
  chmod 700 "$w/run"
  echo "$w"
}
in_world() {
  local w=$1; shift
  env -i HOME="$w/home" PATH="${SHIM:+$SHIM:}/usr/bin:/bin" XDG_STATE_HOME="$w/state" XDG_CONFIG_HOME="$w/config" \
    XDG_RUNTIME_DIR="$w/run" REGINA_SESSION=release-test LANG=C.UTF-8 "$@"
}
# What the app runs (core_local::installer_command).
app_install() {
  local w=$1 base=$2; shift 2
  in_world "$w" REGINA_RELEASES_URL="$base" "$@" sh -c "curl -fsSL $base/latest/download/install.sh | sh"
}

# 1. A fresh install, then the same again.
w="$(world fresh)"
dir="$w/home/.local/bin"
check "install.sh installs into ~/.local/bin" app_install "$w" "$URL/good" >"$T/out1" 2>&1
check "the installed core runs and is this release" test "$("$dir/regina-core" --version)" = "rgn $VERSION"
check "it is the release's binary" cmp -s "$dir/regina-core" "$BIN"
check "rgn links to regina-core" test "$(readlink "$dir/rgn")" = regina-core
check "it says ~/.local/bin is not on PATH" grep -q "is not on your PATH" "$T/out1"
check "install.sh again succeeds" app_install "$w" "$URL/good" >"$T/out2" 2>&1
check "and leaves the same files" test "$(readlink "$dir/rgn")" = regina-core -a "$("$dir/regina-core" --version)" = "rgn $VERSION"
check "no staged file is left" test -z "$(find "$dir" -name '.regina-core.new.*')"

# 2. Another program called rgn stays.
w2="$(world other-rgn)"
mkdir -p "$w2/home/.local/bin"
printf '#!/bin/sh\necho other\n' > "$w2/home/.local/bin/rgn"
chmod 755 "$w2/home/.local/bin/rgn"
check "install.sh with another rgn present" app_install "$w2" "$URL/good" >"$T/out3" 2>&1
check "that rgn is left alone" test "$("$w2/home/.local/bin/rgn")" = other
check "and it says so" grep -q "left .*/rgn as it is" "$T/out3"

# 3. REGINA_INSTALL_DIR.
w3="$(world custom-dir)"
check "REGINA_INSTALL_DIR is where it installs" app_install "$w3" "$URL/good" REGINA_INSTALL_DIR="$w3/opt/bin" >/dev/null 2>&1
check "regina-core is there" test -x "$w3/opt/bin/regina-core" -a ! -e "$w3/home/.local/bin/regina-core"

# 4. A tampered archive installs nothing.
w4="$(world tampered)"
if app_install "$w4" "$URL/bad" >"$T/out4" 2>&1; then fail "a tampered archive is refused"; else pass "a tampered archive is refused"; fi
check "with the checksum named" grep -q "does not match SHA256SUMS.txt" "$T/out4"
check "and nothing installed" test ! -e "$w4/home/.local/bin/regina-core"

# 5. A CPU or OS the release has no build for.
mkdir -p "$T/shim"
real_uname="$(command -v uname)"
printf '#!/bin/sh\ncase "$1" in -m) echo "${FAKE_M:-x86_64}" ;; -s) echo "${FAKE_S:-Linux}" ;; *) exec %s "$@" ;; esac\n' "$real_uname" > "$T/shim/uname"
chmod 755 "$T/shim/uname"
w5="$(world other-cpu)"
other_cpu=aarch64
[ "${TARGET#*-}" = aarch64 ] && other_cpu=x86_64
if SHIM="$T/shim" app_install "$w5" "$URL/good" FAKE_S="$(uname -s)" FAKE_M="$other_cpu" >"$T/out5" 2>&1; then
  fail "a CPU with no build is refused"
else
  pass "a CPU with no build is refused"
fi
check "naming the target" grep -q "has no build for ${TARGET%-*}-$other_cpu" "$T/out5"
if SHIM="$T/shim" app_install "$w5" "$URL/good" FAKE_S=MINGW64_NT-10.0 >"$T/out6" 2>&1; then
  fail "Windows is refused by install.sh"
else
  pass "Windows is refused by install.sh"
fi
check "pointing at install.ps1" grep -q "on Windows, run install.ps1" "$T/out6"
check "nothing installed by either" test ! -e "$w5/home/.local/bin/regina-core"

# 6. rgn update reads the manifest (COMPAT.md H7).
rgn="$dir/rgn"
out="$(in_world "$w" REGINA_RELEASES_URL="$URL/good" "$rgn" update --json)" || true
check "rgn update: up to date with the generated manifest" jqt --arg v "$VERSION" \
  '. == {release: $v, now: ("rgn " + $v), updated: false}' <<<"$out"
out="$(in_world "$w" REGINA_RELEASES_URL="$URL/good" "$rgn" update --force --json)" || true
# The path as the binary knows itself: on macOS /var is /private/var.
real_dir="$(cd "$dir" && pwd -P)"
check "rgn update --force: fetched by the manifest's url, checked by its sha256, swapped in" jqt --arg v "$VERSION" --arg p "$dir/regina-core" --arg q "$real_dir/regina-core" \
  '(.path == $p or .path == $q) and .was == ("rgn " + $v) and .now == ("rgn " + $v) and .release == $v and .restarted == false' <<<"$out"
jq -e '.path' >/dev/null 2>&1 <<<"$out" || echo "  rgn update said: $out" >&3
check "the core still runs after the swap" test "$("$dir/regina-core" --version)" = "rgn $VERSION"
if in_world "$w" REGINA_RELEASES_URL="$URL/bad" "$rgn" update --force --json >"$T/out7" 2>"$T/err7"; then
  fail "rgn update refuses a tampered archive"
else
  pass "rgn update refuses a tampered archive"
fi
check "with the manifest's checksum named" grep -q "checksum does not match the manifest" "$T/err7"
check "no core was started by any of it" test -z "$(find "$w/run" -name '*.sock' 2>/dev/null)"

# 7. install.ps1, as the app runs it on Windows.
if command -v pwsh >/dev/null 2>&1; then
  if pwsh -NoProfile -Command "irm $URL/good/latest/download/install.ps1 | iex" >"$T/out8" 2>&1; then
    fail "install.ps1 fails on Windows"
  else
    pass "install.ps1 fails on Windows"
  fi
  check "saying Windows is not supported yet" grep -q "Windows is not supported yet" "$T/out8"
else
  echo "skip - install.ps1 run (no pwsh here)" >&3
fi

# 8. A release with a Windows build.
if [ -n "$WINZIP" ]; then
  win="$srv/win/download/$TAG"
  mkdir -p "$win" "$srv/win/latest"
  cp "$good/$ASSET" "$win/"
  cp "$WINZIP" "$win/regina-core-windows-x86_64.zip"
  unzip -p "$WINZIP" regina-core.exe > "$win/regina-core-windows-x86_64-setup.exe"
  check "the generator takes the Windows zip and its setup exe" "$ROOT/scripts/release-installers.sh" "$TAG" "$win" --releases-url "$URL/win"
  (cd "$win" && sha256sum "$ASSET" regina-core-windows-x86_64.zip regina-core-windows-x86_64-setup.exe install.sh install.ps1 regina-core.json > SHA256SUMS.txt)
  ln -s "../download/$TAG" "$srv/win/latest/download"
  check "manifest: the windows-x86_64 zip, by url and sha256" jqt \
    --arg u "$URL/win/download/$TAG/regina-core-windows-x86_64.zip" --arg s "$(sha256sum "$WINZIP" | awk '{print $1}')" --arg t "$TARGET" \
    '(.targets | keys) == ([$t, "windows-x86_64"] | sort) and .targets["windows-x86_64"] == {url: $u, sha256: $s}' "$win/regina-core.json"
  check "install.ps1 installs windows-x86_64" grep -q "^    \$windows = @('windows-x86_64')$" "$win/install.ps1"
  # A zip whose rgn.exe is another program is refused.
  odd="$T/odd/download/$TAG"
  mkdir -p "$odd" "$T/oddzip"
  cp "$good/$ASSET" "$odd/"
  (cd "$T/oddzip" && unzip -q "$WINZIP" && printf 'MZ other' > rgn.exe && zip -q -X "$odd/regina-core-windows-x86_64.zip" ./*)
  if "$ROOT/scripts/release-installers.sh" "$TAG" "$odd" >"$T/out9" 2>&1; then
    fail "a zip whose rgn.exe differs is refused"
  else
    pass "a zip whose rgn.exe differs is refused"
  fi
  check "saying so" grep -q "rgn.exe is not the same binary" "$T/out9"
  printf 'x' > "$odd/regina-core-windows-x86_64.msi"
  rm -f "$odd/regina-core-windows-x86_64.zip"
  if "$ROOT/scripts/release-installers.sh" "$TAG" "$odd" >"$T/out10" 2>&1; then
    fail "another kind of Windows file is refused"
  else
    pass "another kind of Windows file is refused"
  fi
  # The same release with its zip replaced after the checksums were taken.
  winbad="$srv/winbad/download/$TAG"
  mkdir -p "$srv/winbad/latest" "$srv/winbad/download"
  cp -r "$win" "$winbad"
  printf 'tampered\n' >> "$winbad/regina-core-windows-x86_64.zip"
  ln -s "../download/$TAG" "$srv/winbad/latest/download"
  if command -v pwsh >/dev/null 2>&1; then
    # pwsh on Linux gets this far: download, SHA256SUMS.txt, unzip; running
    # the Windows binary is where it stops (smoke-wine.sh covers the rest).
    ps() { env -i HOME="$T/w/ps" PATH=/usr/bin:/bin PROCESSOR_ARCHITECTURE=AMD64 REGINA_RELEASES_URL="$1" "$(command -v pwsh)" -NoProfile -Command "irm $1/latest/download/install.ps1 | iex"; }
    mkdir -p "$T/w/ps"
    ps "$URL/win" >"$T/out11" 2>&1 || true
    check "install.ps1 downloads the zip" grep -q "downloading regina-core-windows-x86_64.zip ($TAG)" "$T/out11"
    check "and it matches SHA256SUMS.txt" bash -c "! grep -q 'does not match' '$T/out11'"
    if ps "$URL/winbad" >"$T/out12" 2>&1; then fail "install.ps1 refuses a tampered zip"; else pass "install.ps1 refuses a tampered zip"; fi
    check "with the checksum named" grep -q "does not match SHA256SUMS.txt" "$T/out12"
  else
    echo "skip - install.ps1 run of the Windows release (no pwsh here)" >&3
  fi
fi

if [ "$fails" -gt 0 ]; then
  echo "$fails check(s) failed" >&2
  for f in "$T"/out* "$T"/err*; do echo "--- $f" >&2; cat "$f" >&2; done
  exit 1
fi
echo "all release installer checks passed ($TAG, $TARGET)"
