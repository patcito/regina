# Shared helpers for scripts/mobile/*. Sourced, never run.
# shellcheck shell=bash disable=SC2034  # the paths below are for the scripts that source this

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MOBILE="$ROOT/mobile"
APP_DIR="$MOBILE/regina"
DIST="${REGINA_DIST:-$MOBILE/dist}"
BUILD_LOCK="${REGINA_BUILD_LOCK:-/tmp/exact-rust-build.lock}"
MIN_FREE_GB="${REGINA_MIN_FREE_GB:-25}"
APP_ID="com.patcito.regina"
EAS_SLUG="regina"

# Some machines force ANDROID_HOME from a login profile that every child shell
# re-sources (BASH_ENV), so a plain `ANDROID_HOME=... script` cannot win there.
# REGINA_ANDROID_HOME always does.
if [ -n "${REGINA_ANDROID_HOME:-}" ]; then
  ANDROID_HOME="$REGINA_ANDROID_HOME"
  ANDROID_SDK_ROOT="$REGINA_ANDROID_HOME"
  export ANDROID_HOME ANDROID_SDK_ROOT
fi

die() { echo "${0##*/}: error: $*" >&2; exit 1; }
note() { echo "==> $*" >&2; }

# need_env VAR... : every variable is set and non-empty, or one error naming all
# that are missing (so a release run fails before it builds anything).
need_env() {
  local v missing=()
  for v in "$@"; do [ -n "${!v:-}" ] || missing+=("$v"); done
  [ "${#missing[@]}" -eq 0 ] || die "missing environment: ${missing[*]} (see mobile/README.md, 'Releasing the mobile apps')"
}

# need_file VAR... : each variable names an existing, readable file.
need_file() {
  local v
  for v in "$@"; do
    [ -n "${!v:-}" ] || die "missing environment: $v"
    [ -r "${!v}" ] || die "$v=${!v} is not a readable file"
  done
}

# Runs a command from mobile/ (so a sandbox that only sees the working
# directory still sees mobile/libs and mobile/crates), under safewrap when the
# machine has it unless REGINA_NO_SAFEWRAP=1. safewrap clears the environment,
# so the variables to keep are passed as NAME=value through `env`.
# usage: in_mobile VAR1 VAR2 ... -- cmd args...
in_mobile() {
  local keep=() v
  while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
    v="$1"; shift
    [ -n "${!v:-}" ] && keep+=("$v=${!v}")
  done
  [ "${1:-}" = "--" ] && shift
  if [ -z "${REGINA_NO_SAFEWRAP:-}" ] && command -v safewrap >/dev/null 2>&1; then
    (cd "$MOBILE" && safewrap env "${keep[@]}" "$@")
  else
    (cd "$MOBILE" && env "${keep[@]}" "$@")
  fi
}

app_version() { echo "${EXACT_VERSION:-0.1.0}"; }
build_number() { echo "${EXACT_BUILD_NUMBER:-1}"; }
git_short() { git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo nogit; }

free_gb() { df -Pk "$1" | awk 'NR == 2 { printf "%d", $4 / 1024 / 1024 }'; }
