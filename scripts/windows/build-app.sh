#!/usr/bin/env bash
# Builds the Windows desktop app (Exact's Windows host, mobile/regina) on a
# Windows machine and packages it:
#
#   dist/windows-app/regina-app-windows-x86_64.zip   a Regina\ folder: the app .exe,
#                                                    its DLLs (GPU module, the Visual
#                                                    C++ runtime), assets, shaders
#   dist/windows-app/Regina/                         the same folder, unpacked
#
# The installer around it is scripts/windows/package-app.sh. Exact refuses
# to build its Windows host anywhere but Windows (host/windows/build.mjs): it
# needs the x86_64-pc-windows-msvc Rust target, Visual Studio's C++ tools and
# redistributable, and fxc.exe from the Windows SDK. GitHub's windows-latest
# image has all three; .github/workflows/desktop-builds.yml runs this there.
#
# Usage (Git Bash): scripts/windows/build-app.sh [--out DIR]
# Needs: git, bun (>= the Exact pin's engines.bun), rustup, Zig 0.16 on PATH
# (libghostty-vt, built by shared/ghostty-vt's build script with Zig's MSVC
# target), jq, 7z, and shared/vendor/ghostty checked out. Visual Studio 2022's
# MSVC (14.4x) is the one that takes Zig 0.16's Clang 21: Visual Studio 18's STL
# (14.5x) refuses any Clang before 22. scripts/windows/ghostty-simdutf-msvc.patch
# keeps simdutf's warnings against MSVC's headers from failing that build; it is
# applied to the ghostty checkout here and nowhere else.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${ROOT}/dist/windows-app"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --out) OUT=$2; shift 2 ;;
    *) echo "usage: $0 [--out DIR]" >&2; exit 2 ;;
  esac
done
case "$(uname -s)" in MINGW* | MSYS* | CYGWIN*) ;; *) echo "$0: build the Windows app on Windows (Git Bash)" >&2; exit 2 ;; esac
for tool in git bun rustup zig jq 7z; do command -v "$tool" >/dev/null || { echo "$0: needs $tool" >&2; exit 2; }; done
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

APP="${ROOT}/mobile/regina"
PIN="$(sed -n 's/^\([0-9a-f]\{40\}\).*/\1/p' "${ROOT}/mobile/EXACT_SDK_PIN" | head -1)"
VERSION="$(grep -m1 '^version = ' "${ROOT}/server/Cargo.toml" | cut -d'"' -f2)"

patch="${ROOT}/scripts/windows/ghostty-simdutf-msvc.patch"
ghostty="${ROOT}/shared/vendor/ghostty"
if git -C "$ghostty" apply --check --reverse "$patch" >/dev/null 2>&1; then
  echo "==> ghostty: $(basename "$patch") already applied"
else
  git -C "$ghostty" apply "$patch"
  echo "==> ghostty: applied $(basename "$patch")"
fi

echo "==> regina_tsnet.dll for windows-x86_64 (scripts/build-tsnet-libs.sh)"
if ! "${ROOT}/scripts/build-tsnet-libs.sh" --verify-only --target windows-x86_64 >/dev/null 2>&1; then
  "${ROOT}/scripts/build-tsnet-libs.sh" --strict --target windows-x86_64
fi

echo "==> Exact ${PIN} (scripts/mobile/fetch-exact)"
# The SDK first, then the Rust it pins, then its setup (which wants that Rust).
REGINA_NO_SAFEWRAP=1 "${ROOT}/scripts/mobile/fetch-exact" --no-install
TOOLCHAIN="$(grep -m1 '^channel' "${APP}/.vendor/exact/rust-toolchain.toml" | cut -d'"' -f2)"
rustup toolchain list | grep -q "^${TOOLCHAIN}-" || rustup toolchain install "$TOOLCHAIN" --profile minimal
rustup target add --toolchain "$TOOLCHAIN" x86_64-pc-windows-msvc
REGINA_NO_SAFEWRAP=1 "${ROOT}/scripts/mobile/fetch-exact"
(cd "$APP" && bun --no-env-file install --frozen-lockfile)

echo "==> exact setup --check --platform windows (what Exact still wants, if anything)"
(cd "$APP" && bun --no-env-file .vendor/exact/scripts/exact.mjs setup --check --platform windows) || true

echo "==> bun regina/exact.mjs windows --release --json (Regina ${VERSION})"
pkg="${OUT}/Regina"
rm -rf "$pkg"
json="${OUT}/exact-windows.json"
set +e
(cd "${ROOT}/mobile" && EXACT_FEEDBACK=0 EXACT_WINDOWS_OUTPUT="$(cygpath -w "$pkg")" REGINA_APP_VERSION="$VERSION" \
  REGINA_GIT_SHA="$(git -C "$ROOT" rev-parse --short=10 HEAD)" bun --no-env-file regina/exact.mjs windows --release --json) | tee "$json"
status=${PIPESTATUS[0]}
set -e
[ "$status" = 0 ] || { echo "$0: exact windows failed ($status)" >&2; exit 1; }
exe="$(tail -n 1 "$json" | jq -r '.path // empty')"
[ -n "$exe" ] || { echo "$0: exact printed no executable path" >&2; exit 1; }
exe="$(cygpath -u "$exe")"
[ -f "$exe" ] || { echo "$0: $exe does not exist" >&2; exit 1; }
[ "$(cd "$(dirname "$exe")" && pwd)" = "$pkg" ] || { echo "$0: the app was packaged into $(dirname "$exe"), not $pkg" >&2; exit 1; }
[ "$(head -c 2 "$exe")" = MZ ] || { echo "$0: $exe is not a Windows executable" >&2; exit 1; }
# Exact's run bookkeeping and its icon cache (the .res is linked into the exe)
# are not part of the app.
rm -rf "$pkg/opened.json" "$pkg/opened.log" "$pkg/windows-icons"
# Bundle regina_tsnet.dll next to Regina.exe so embedded Headscale loads dynamically at runtime.
tsnet_dll="${ROOT}/mobile/libs/windows-x86_64/bin/regina_tsnet.dll"
[ -f "$tsnet_dll" ] || { echo "$0: missing $tsnet_dll (run scripts/build-tsnet-libs.sh --target windows-x86_64)" >&2; exit 1; }
cp -f "$tsnet_dll" "$pkg/regina_tsnet.dll"
basename "$exe" >"${OUT}/app-exe.txt"
echo "==> ${exe} ($(wc -c <"$exe" | tr -d ' ') bytes); the folder:"
(cd "$pkg" && find . -maxdepth 1 | sort)

zip="${OUT}/regina-app-windows-x86_64.zip"
rm -f "$zip"
(cd "$OUT" && 7z a -tzip -mx=9 "$(cygpath -w "$zip")" Regina >/dev/null)
echo "==> ${zip} ($(wc -c <"$zip" | tr -d ' ') bytes)"
