#!/usr/bin/env bash
# Builds the macOS desktop app (Exact's native AppKit host, mobile/regina) on a
# Mac and packages it:
#
#   dist/macos-app/regina-app-macos-<arch>.zip   Regina.app (ditto -c -k --keepParent),
#                                                <arch> = this Mac's (aarch64 or x86_64)
#
# The app is signed ad hoc and is not notarized: notarization needs an Apple
# Developer ID certificate, which this build does not have. install.sh
# (REGINA_INSTALL_APP=1) installs it with curl, which sets no quarantine flag;
# a zip downloaded with a browser needs `xattr -dr com.apple.quarantine` or
# right-click > Open the first time.
#
# scripts/mobile/package-macos cross-builds the same app on Linux; this is the
# native build .github/workflows/desktop-builds.yml runs on macos-latest.
#
# Usage: scripts/macos/build-app.sh [--out DIR]
# Needs: Xcode, bash 4+ (brew install bash), bun, rustup, Zig 0.16 on PATH, LLVM's llvm-ar/nm/objdump/objcopy
# on PATH (scripts/build-mobile-libs.sh checks the libghostty-vt archive with
# them), and shared/vendor/ghostty checked out.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${ROOT}/dist/macos-app"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --out) OUT=$2; shift 2 ;;
    *) echo "usage: $0 [--out DIR]" >&2; exit 2 ;;
  esac
done
[ "$(uname -s)" = Darwin ] || { echo "$0: build the macOS app on a Mac" >&2; exit 2; }
# scripts/build-mobile-libs.sh needs bash 4 or newer; macOS's /bin/bash is 3.2.
[ "${BASH_VERSINFO[0]}" -ge 4 ] || { echo "$0: needs bash 4 or newer first on PATH (brew install bash)" >&2; exit 2; }
for tool in git bun rustup zig jq; do command -v "$tool" >/dev/null || { echo "$0: needs $tool" >&2; exit 2; }; done
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
case "$(uname -m)" in arm64) arch=aarch64; libs=macos-arm64 ;; x86_64) arch=x86_64; libs=macos-x86_64 ;; *) echo "$0: $(uname -m)?" >&2; exit 2 ;; esac

APP="${ROOT}/mobile/regina"
VERSION="$(grep -m1 '^version = ' "${ROOT}/server/Cargo.toml" | cut -d'"' -f2)"

echo "==> libghostty-vt for ${libs} (scripts/build-mobile-libs.sh)"
# LLVM_BIN: a folder with llvm-ar, llvm-nm, llvm-objdump, llvm-objcopy (Homebrew's
# llvm), put first on PATH for this step only, so Apple's clang stays the compiler.
PATH="${LLVM_BIN:+$LLVM_BIN:}$PATH" ZIG="$(command -v zig)" "${ROOT}/scripts/build-mobile-libs.sh" --target "$libs"

echo "==> libregina_tsnet for ${libs} (scripts/build-tsnet-libs.sh)"
if ! PATH="${LLVM_BIN:+$LLVM_BIN:}$PATH" "${ROOT}/scripts/build-tsnet-libs.sh" --verify-only --target "$libs" >/dev/null 2>&1; then
  PATH="${LLVM_BIN:+$LLVM_BIN:}$PATH" "${ROOT}/scripts/build-tsnet-libs.sh" --strict --target "$libs"
fi

echo "==> Exact (scripts/mobile/fetch-exact)"
# The SDK first, then the Rust it pins, then its setup (which wants that Rust).
REGINA_NO_SAFEWRAP=1 "${ROOT}/scripts/mobile/fetch-exact" --no-install
TOOLCHAIN="$(grep -m1 '^channel' "${APP}/.vendor/exact/rust-toolchain.toml" | cut -d'"' -f2)"
rustup toolchain list | grep -q "^${TOOLCHAIN}-" || rustup toolchain install "$TOOLCHAIN" --profile minimal
rustup target add --toolchain "$TOOLCHAIN" "${arch}-apple-darwin"
REGINA_NO_SAFEWRAP=1 "${ROOT}/scripts/mobile/fetch-exact"
(cd "$APP" && bun --no-env-file install --frozen-lockfile)

echo "==> exact setup --check --platform macos (what Exact still wants, if anything)"
(cd "$APP" && bun --no-env-file .vendor/exact/scripts/exact.mjs setup --check --platform macos) || true

echo "==> host/apple/build.mjs . --distribution --unsigned --json (Regina ${VERSION}, ${arch})"
json="${OUT}/exact-macos.json"
set +e
(cd "$APP" && EXACT_FEEDBACK=0 REGINA_APP_VERSION="$VERSION" REGINA_GIT_SHA="$(git -C "$ROOT" rev-parse --short=10 HEAD)" \
  bun --no-env-file .vendor/exact/host/apple/build.mjs . --distribution --unsigned --json) | tee "$json"
status=${PIPESTATUS[0]}
set -e
[ "$status" = 0 ] || { echo "$0: exact macos failed ($status)" >&2; exit 1; }
app="$(tail -n 1 "$json" | jq -r '.path // empty')"
case "$app" in /*) ;; *) app="${APP}/${app}" ;; esac
app="${app%/}"
[ -d "$app" ] && [ -f "$app/Contents/Info.plist" ] || { echo "$0: exact reported $app, which is not an .app bundle" >&2; exit 1; }
exe="$app/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")"
file "$exe"
file "$exe" | grep -q "Mach-O 64-bit executable ${arch/aarch64/arm64}" || { echo "$0: $exe is not a ${arch} Mach-O executable" >&2; exit 1; }

# Ad hoc is what this build is; sign it so when Exact left it unsigned.
if ! codesign --verify --deep --strict "$app" 2>/dev/null; then
  echo "==> signing ad hoc (codesign -s -)"
  codesign --force --deep --sign - "$app"
fi
codesign --verify --deep --strict --verbose=2 "$app"
codesign -dv "$app" 2>&1 | grep -E 'Signature|Identifier|flags' || true

stage="$(mktemp -d)"
ditto "$app" "${stage}/Regina.app"
zip="${OUT}/regina-app-macos-${arch}.zip"
rm -f "$zip"
(cd "$stage" && ditto -c -k --sequesterRsrc --keepParent Regina.app "$zip")
rm -rf "$stage"
echo "==> ${zip} ($(wc -c <"$zip" | tr -d ' ') bytes)"
