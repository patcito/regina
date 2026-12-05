#!/usr/bin/env bash
# Runs the Regina conformance suite against a server binary.
#
#   docs/rewrite/conformance/run.sh /path/to/server [cargo test args...]
#
# With no binary it tests the legacy build at core/target/debug/herdr-core.
# REGINA_EXPECT_VERSION (default 0.1.39) is the version the binary must report.
# REGINA_CAPTURE=1 rewrites the golden fixtures from the binary (legacy only).
# REGINA_KEEP=1 keeps each test's scratch world under /tmp/rgc-* for debugging.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
if [ $# -gt 0 ] && [ -e "$1" ]; then
  bin=$(readlink -f "$1"); shift
else
  bin="$repo/core/target/debug/herdr-core"
fi
[ -x "$bin" ] || { echo "run.sh: no server binary at $bin" >&2; exit 64; }
cd "$repo"
args=(env REGINA_BIN="$bin" REGINA_EXPECT_VERSION="${REGINA_EXPECT_VERSION:-0.1.39}")
[ -n "${REGINA_CAPTURE:-}" ] && args+=(REGINA_CAPTURE=1)
[ -n "${REGINA_KEEP:-}" ] && args+=(REGINA_KEEP=1)
args+=(cargo test --manifest-path docs/rewrite/conformance/Cargo.toml "$@")
# On the maintainer's machines cargo runs inside the safewrap sandbox.
if command -v safewrap >/dev/null 2>&1; then
  exec safewrap "${args[@]}"
fi
exec "${args[@]}"
