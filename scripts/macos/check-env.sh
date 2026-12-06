# Sourced: the environment that type-checks the server for the Apple targets
# on Linux (CI's `macos-check` job), so a change that breaks the macOS build
# is caught on every pull request without a Mac:
#
#   . scripts/macos/check-env.sh && cargo clippy --target aarch64-apple-darwin ...
#
# Only checking: Zig 0.16 compiles the C dependencies (ring, Lua) against its
# own macOS libc headers, and bindgen reads those headers too. Nothing is
# linked, so no Apple SDK is involved. The binaries are built on a Mac
# (scripts/macos/build-core.sh, .github/workflows/desktop-builds.yml).
# shellcheck shell=bash
REGINA_MACOS_SCRIPTS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [ -z "${ZIG:-}" ]; then
  if command -v mise >/dev/null 2>&1 && zig_dir="$(mise where zig@0.16.0 2>/dev/null)" && [ -x "${zig_dir}/zig" ]; then
    ZIG="${zig_dir}/zig"
  elif command -v zig >/dev/null 2>&1; then
    ZIG="$(command -v zig)"
  else
    echo "error: Zig 0.16.0 not found (mise install zig@0.16.0, or set ZIG)" >&2
    return 1
  fi
fi
export ZIG
zig_lib="$("$ZIG" env | sed -n 's/.*[."]lib_dir"\{0,1\} *[=:] *"\([^"]*\)".*/\1/p')"
[ -n "$zig_lib" ] || zig_lib="$(cd "$(dirname "$ZIG")" && pwd)/lib"
export CC_aarch64_apple_darwin="${REGINA_MACOS_SCRIPTS}/zig-cc"
export CC_x86_64_apple_darwin="${REGINA_MACOS_SCRIPTS}/zig-cc"
export AR_aarch64_apple_darwin="${REGINA_WINDOWS_SCRIPTS:-${REGINA_MACOS_SCRIPTS}/../windows}/zig-ar"
export AR_x86_64_apple_darwin="$AR_aarch64_apple_darwin"
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_apple_darwin="-nostdlibinc -isystem ${zig_lib}/libc/include/any-darwin-any"
export BINDGEN_EXTRA_CLANG_ARGS_x86_64_apple_darwin="$BINDGEN_EXTRA_CLANG_ARGS_aarch64_apple_darwin"
