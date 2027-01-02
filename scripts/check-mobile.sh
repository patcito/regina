#!/usr/bin/env bash
# Lints and tests the app's crates (mobile/crates/*), on vm-ft: what CI's
# `mobile` job did before it moved out of GitHub Actions. Each crate is its
# own workspace; regina-vt links the host libghostty-vt that
# scripts/build-mobile-libs.sh builds, and regina-client's tests run a real
# regina-core. mobile/regina/{data,gpu} live in the Exact toolchain's
# generated workspaces and build with the app.
#
#   scripts/check-mobile.sh            the host library (when missing), regina-core,
#                                      then clippy -D warnings and the tests of every crate
#   scripts/check-mobile.sh <crate>... only those crates (regina-vt regina-app ...)
#
# Everything runs inside safewrap when the machine has it (REGINA_NO_SAFEWRAP=1
# runs it directly). Zig 0.16 comes from ZIG, else mise's zig@0.16.0, else PATH.
# Builds go to target-mobile/ (gitignored) at the repository root, as in CI.
# Exit status: 0 only when every crate passed clippy and its tests, and every
# crate under mobile/crates is in the list below.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CRATES=(regina-frame regina-vt regina-terminal regina-render regina-client regina-app regina-tray regina-tsnet)

if [ -z "${REGINA_CHECK_MOBILE_INNER:-}" ] && [ -z "${REGINA_NO_SAFEWRAP:-}" ] && command -v safewrap >/dev/null 2>&1; then
  if [ -z "${ZIG:-}" ] && command -v mise >/dev/null 2>&1 && zig_dir="$(mise where zig@0.16.0 2>/dev/null)" && [ -x "${zig_dir}/zig" ]; then
    ZIG="${zig_dir}/zig"
  fi
  cd "$ROOT"
  exec safewrap env REGINA_CHECK_MOBILE_INNER=1 ${ZIG:+ZIG="$ZIG"} bash scripts/check-mobile.sh "$@"
fi

cd "$ROOT"
if [ -z "${ZIG:-}" ]; then
  if command -v mise >/dev/null 2>&1 && zig_dir="$(mise where zig@0.16.0 2>/dev/null)" && [ -x "${zig_dir}/zig" ]; then
    ZIG="${zig_dir}/zig"
  elif command -v zig >/dev/null 2>&1; then
    ZIG="$(command -v zig)"
  else
    echo "check-mobile: Zig 0.16.0 not found (mise install zig@0.16.0, or set ZIG)" >&2
    exit 2
  fi
fi
export ZIG
export CARGO_TARGET_DIR="${ROOT}/target-mobile"

# A crate added later is linted too, or this fails.
for m in mobile/crates/*/Cargo.toml; do
  c=$(basename "$(dirname "$m")")
  case " ${CRATES[*]} " in
    *" $c "*) ;;
    *) echo "check-mobile: mobile/crates/$c is not in the list of scripts/check-mobile.sh" >&2; exit 1 ;;
  esac
done

selected=("$@")
[ "${#selected[@]}" -gt 0 ] || selected=("${CRATES[@]}")
for c in "${selected[@]}"; do
  [ -f "mobile/crates/$c/Cargo.toml" ] || { echo "check-mobile: no crate mobile/crates/$c" >&2; exit 2; }
done

[ -d shared/vendor/ghostty/src ] || git submodule update --init --depth 1 shared/vendor/ghostty

echo "==> host libghostty-vt (mobile/libs/host)"
if ! scripts/build-mobile-libs.sh --verify-only --target host >/dev/null 2>&1; then
  scripts/build-mobile-libs.sh --target host
fi

echo "==> regina-core for regina-client's tests"
cargo build --manifest-path server/Cargo.toml -p regina --locked
export REGINA_CORE_BIN="${CARGO_TARGET_DIR}/debug/regina-core"

failed=()
for c in "${selected[@]}"; do
  echo "==> $c: clippy -D warnings, tests"
  if cargo clippy --manifest-path "mobile/crates/$c/Cargo.toml" --all-targets --locked -- -D warnings &&
    cargo test --manifest-path "mobile/crates/$c/Cargo.toml" --locked; then
    echo "ok   - $c"
  else
    echo "FAIL - $c"
    failed+=("$c")
  fi
done

if [ "${#failed[@]}" -gt 0 ]; then
  echo "check-mobile: failed: ${failed[*]}" >&2
  exit 1
fi
echo "check-mobile: all ${#selected[@]} crates passed"
