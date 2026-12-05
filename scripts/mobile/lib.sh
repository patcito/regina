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

use_safewrap() { [ -z "${REGINA_NO_SAFEWRAP:-}" ] && command -v safewrap >/dev/null 2>&1; }

# Runs a command from mobile/, under safewrap when the machine has it unless
# REGINA_NO_SAFEWRAP=1. The sandbox is started at the repository root, which is
# all it can see: the mobile crates depend on crates beside them in core/ (the
# shared ghostty-vt binding, the wire format) and shared/ (echo prediction) and mobile/assets (the
# terminal fonts). safewrap clears the environment, so the variables to keep go
# through a private (0600) file under mobile/.build that the sandboxed shell
# sources and deletes: never through the command line, where any local user
# could read a password in the process list.
# usage: in_mobile VAR1 VAR2 ... -- cmd args...
in_mobile() {
  local keep=() v envfile status
  while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do
    v="$1"; shift
    if [ -n "${!v:-}" ]; then keep+=("$v"); fi
  done
  if [ "${1:-}" = "--" ]; then shift; fi
  if use_safewrap; then
    mkdir -p "$MOBILE/.build"
    envfile="$(mktemp "$MOBILE/.build/env.XXXXXX")"
    for v in "${keep[@]}"; do printf 'export %s=%q\n' "$v" "${!v}"; done >"$envfile"
    status=0
    # The sandbox sees the whole repository (the mobile crates build on
    # core/crates/regina-wire) and the command runs in mobile/.
    (cd "$ROOT" && safewrap bash -c 'cd "$1" && . "$2" && rm -f -- "$2" && shift 2 && exec "$@"' bash "$MOBILE" "$envfile" "$@") || status=$?
    rm -f -- "$envfile"
    return "$status"
  else
    # Outside a sandbox the variables are inherited; export them in case one
    # was set but not exported by the caller.
    (cd "$MOBILE" && for v in "${keep[@]}"; do export "${v?}"; done && exec "$@")
  fi
}

app_version() { echo "${EXACT_VERSION:-0.1.0}"; }
build_number() { echo "${EXACT_BUILD_NUMBER:-1}"; }
git_short() { git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo nogit; }

# The commit baked into the app (REGINA_GIT_SHA, the device log's first line:
# `regina start: version …, git …`). The data crate's build.rs asks git itself,
# but under safewrap a worktree's .git points outside the sandbox and git
# answers nothing, so p11 logged `git unknown`: the scripts ask here, outside,
# and pass it in. `-dirty` when tracked files differ. An explicit one wins.
regina_git_sha() {
  if [ -n "${REGINA_GIT_SHA:-}" ]; then echo "$REGINA_GIT_SHA"; return; fi
  local sha
  sha="$(git -C "$ROOT" rev-parse --short=10 HEAD 2>/dev/null)" || return 0
  if [ -n "$(git -C "$ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ]; then sha="$sha-dirty"; fi
  echo "$sha"
}

free_gb() { df -Pk "$1" | awk 'NR == 2 { printf "%d", $4 / 1024 / 1024 }'; }

# The release version baked into the Exact binary (REGINA_APP_VERSION, read at
# compile time by the update notice in regina-data). One source: the version
# scripts/bump-version.sh writes into core/crates/herdr-core/Cargo.toml, the
# same number as the PKGBUILD pkgver, so a build off Arch (macOS, Windows,
# the tarball) knows what it is. An explicit REGINA_APP_VERSION wins.
regina_version() {
  if [ -n "${REGINA_APP_VERSION:-}" ]; then echo "$REGINA_APP_VERSION"; return; fi
  sed -n '0,/^version = "\(.*\)"/s//\1/p' "$ROOT/core/crates/herdr-core/Cargo.toml" | head -1
}
