# Sourced: the environment that cross-builds the server for
# x86_64-pc-windows-gnu on Linux (scripts/windows/build.sh, CI's clippy).
#
#   . scripts/windows/env.sh && cargo clippy --target x86_64-pc-windows-gnu ...
#
# Zig 0.16 is the C compiler (ring, Lua, libghostty-vt), the linker and the
# dlltool (raw-dylib imports of windows-sys): it carries the mingw-w64
# headers and import libraries, so no mingw toolchain is installed.
REGINA_WINDOWS_SCRIPTS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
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
case "$("$ZIG" version)" in 0.16.*) ;; *) echo "error: $ZIG is Zig $("$ZIG" version), not 0.16" >&2; return 1 ;; esac
export ZIG
export CC_x86_64_pc_windows_gnu="${REGINA_WINDOWS_SCRIPTS}/zig-cc"
export AR_x86_64_pc_windows_gnu="${REGINA_WINDOWS_SCRIPTS}/zig-ar"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${REGINA_WINDOWS_SCRIPTS}/zig-cc"
# rustc looks for x86_64-w64-mingw32-dlltool on PATH.
export PATH="${REGINA_WINDOWS_SCRIPTS}/bin:${PATH}"
export ZIG_GLOBAL_CACHE_DIR="${ZIG_GLOBAL_CACHE_DIR:-$(cd "${REGINA_WINDOWS_SCRIPTS}/../.." && pwd)/server/target/zig-global-cache}"
