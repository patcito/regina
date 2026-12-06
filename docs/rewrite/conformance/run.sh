#!/usr/bin/env bash
# Runs the Regina conformance suite against a server binary.
#
#   docs/rewrite/conformance/run.sh /path/to/server [cargo test args...]
#
# The binary is required (any build that speaks this contract: the current
# server, or a previous release for comparison).
# REGINA_EXPECT_VERSION (default: server/Cargo.toml's workspace version, which
# scripts/bump-version.sh sets) is the version the binary must report.
# REGINA_CAPTURE=1 rewrites the golden fixtures from the binary.
# REGINA_KEEP=1 keeps each test's scratch world under /tmp/rgc-* for debugging.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
if [ $# -eq 0 ] || [ ! -e "$1" ]; then
  echo "usage: run.sh /path/to/server [cargo test args...]" >&2
  exit 64
fi
bin=$(readlink -f "$1"); shift
[ -x "$bin" ] || { echo "run.sh: $bin is not executable" >&2; exit 64; }
cd "$repo"
want=$(sed -n 's/^version = "\(.*\)"$/\1/p' server/Cargo.toml | head -1)
args=(env REGINA_BIN="$bin" REGINA_EXPECT_VERSION="${REGINA_EXPECT_VERSION:-$want}")
[ -n "${REGINA_CAPTURE:-}" ] && args+=(REGINA_CAPTURE=1)
[ -n "${REGINA_KEEP:-}" ] && args+=(REGINA_KEEP=1)
# A previous release's binary for the live upgrade test (tests/migrate.rs).
[ -n "${REGINA_PREVIOUS_BIN:-}" ] && args+=(REGINA_PREVIOUS_BIN="$(readlink -f "$REGINA_PREVIOUS_BIN")")
args+=(cargo test --manifest-path docs/rewrite/conformance/Cargo.toml "$@")
# On the maintainer's machines cargo runs inside the safewrap sandbox.
if command -v safewrap >/dev/null 2>&1; then
  exec safewrap "${args[@]}"
fi
exec "${args[@]}"
