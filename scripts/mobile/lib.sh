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

# The Rust toolchain the Exact SDK at the pin builds with (its rust-toolchain.toml), empty
# before fetch-exact. A sandbox that sets RUSTUP_TOOLCHAIN to the machine's own pin (safewrap
# does, and a mise shim for bun sets it again) would otherwise win over that file for part of
# Exact's build: since the SDK moved to Rust 1.100, `exact.mjs linux` then fails reading a
# build script's output (`.../build/<crate>-<hash>/run/stdout`), the 1.100 Cargo layout, in
# the layout the older Cargo wrote.
exact_rust() { sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' "$APP_DIR/.vendor/exact/rust-toolchain.toml" 2>/dev/null | head -1; }

# Runs a command from mobile/, under safewrap when the machine has it unless
# REGINA_NO_SAFEWRAP=1. The sandbox is started at the repository root, which is
# all it can see: the mobile crates depend on crates in shared/ (the
# ghostty-vt binding, the wire format, echo prediction) and mobile/assets (the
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
  local rust
  rust="$(exact_rust)"
  if [ -n "$rust" ]; then
    # Both: the mise shim for bun puts its own pin back unless MISE_RUST_VERSION names this one.
    local RUSTUP_TOOLCHAIN="$rust" MISE_RUST_VERSION="$rust"
    keep+=(RUSTUP_TOOLCHAIN MISE_RUST_VERSION)
  fi
  if use_safewrap; then
    mkdir -p "$MOBILE/.build"
    envfile="$(mktemp "$MOBILE/.build/env.XXXXXX")"
    for v in "${keep[@]}"; do printf 'export %s=%q\n' "$v" "${!v}"; done >"$envfile"
    status=0
    # The sandbox sees the whole repository (the mobile crates build on
    # shared/regina-wire) and the command runs in mobile/.
    (cd "$ROOT" && safewrap bash -c 'cd "$1" && . "$2" && rm -f -- "$2" && shift 2 && exec "$@"' bash "$MOBILE" "$envfile" "$@") || status=$?
    rm -f -- "$envfile"
    return "$status"
  else
    # Outside a sandbox the variables are inherited; export them in case one
    # was set but not exported by the caller.
    (cd "$MOBILE" && for v in "${keep[@]}"; do export "${v?}"; done && exec "$@")
  fi
}

# This machine's local Android signing key: one PKCS12 keystore kept outside
# every checkout, so the APKs of every worktree and every build on this machine
# carry the same certificate and install over each other (an update keeps the
# app's data: its paired hosts). Made on first use, with a random password in
# `<keystore>.pass` beside it (both 0600). It signs test and side-loaded builds
# only: a store upload takes the upload key (EXACT_KEYSTORE...), which wins.
# REGINA_ANDROID_LOCAL_KEY names another keystore (its `.pass` beside it).
local_key_path() { echo "${REGINA_ANDROID_LOCAL_KEY:-${XDG_DATA_HOME:-$HOME/.local/share}/regina/android-local.keystore}"; }
LOCAL_KEY_ALIAS="regina-local"

keytool_bin() {
  if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/keytool" ]; then echo "$JAVA_HOME/bin/keytool"; return; fi
  command -v keytool || die "keytool not found (JAVA_HOME or PATH): it makes and reads the local signing key"
}

# Sets EXACT_KEYSTORE, EXACT_KEYSTORE_PASSWORD, EXACT_KEY_ALIAS and
# EXACT_KEY_PASSWORD to the local key, making it first when there is none. A
# sandbox sees only mobile/, so it gets a private copy under mobile/.build/signing
# (gitignored), named in LOCAL_KEY_STAGED for the caller to delete when the
# build is done. The password goes to keytool through the environment, never on
# a command line.
#
# Two builds starting at once on a machine with no key yet make it once: the
# first takes `<keystore>.lock`, writes the key to a temporary file and renames
# it into place, the second waits and reads that key (without the lock both
# made one, the last overwrote the first, and the first build's APK carried a
# certificate no later build had). A keystore that cannot be read with its
# password is refused, never replaced: a new key means one more uninstall.
local_android_key() {
  local ks pass dir keytool staged
  ks="$(local_key_path)"
  pass="$ks.pass"
  keytool="$(keytool_bin)" || exit 1
  if [ ! -s "$ks" ]; then
    dir="$(dirname "$ks")"
    [ -d "$dir" ] || (umask 077 && mkdir -p "$dir") || die "could not make $dir"
    (
      flock -w 600 8 || die "could not take $ks.lock within ten minutes"
      [ ! -s "$ks" ] || exit 0
      umask 077
      if [ ! -s "$pass" ]; then
        od -An -tx1 -N24 /dev/urandom | tr -d ' \n' >"$pass.tmp.$$" && mv -f -- "$pass.tmp.$$" "$pass" ||
          { rm -f -- "$pass.tmp.$$"; die "could not write $pass"; }
      fi
      note "making this machine's Android signing key for local builds: $ks"
      rm -f -- "$ks.tmp.$$"
      REGINA_KS_PASS="$(cat "$pass")" "$keytool" -genkeypair -keystore "$ks.tmp.$$" -storetype PKCS12 \
        -alias "$LOCAL_KEY_ALIAS" -keyalg RSA -keysize 3072 -validity 18250 -dname "CN=Regina local build" \
        -storepass:env REGINA_KS_PASS -keypass:env REGINA_KS_PASS >/dev/null 2>&1 && mv -f -- "$ks.tmp.$$" "$ks" ||
        { rm -f -- "$ks.tmp.$$"; die "keytool could not make $ks"; }
    ) 8>>"$ks.lock" || exit 1
  fi
  [ -s "$pass" ] || die "$ks has no password file ($pass)"
  EXACT_KEYSTORE="$ks"
  EXACT_KEYSTORE_PASSWORD="$(cat "$pass")"
  EXACT_KEY_PASSWORD="$EXACT_KEYSTORE_PASSWORD"
  EXACT_KEY_ALIAS="$LOCAL_KEY_ALIAS"
  [ -n "$(keystore_cert_sha256)" ] ||
    die "$ks cannot be read with the password in $pass (damaged, or not this pair): it is left as it is, since a new key makes the phone uninstall the app once more; move both away to make a new one"
  LOCAL_KEY_STAGED=""
  if use_safewrap && [ "${ks#"$MOBILE"/}" = "$ks" ]; then
    (umask 077 && mkdir -p "$MOBILE/.build/signing") || die "could not make $MOBILE/.build/signing"
    # One copy per build (mktemp: 0600, a name of its own), so a second build
    # never rewrites or deletes the file a first one is signing with.
    staged="$(mktemp "$MOBILE/.build/signing/android-local.XXXXXX")" || die "could not stage the local key"
    cp -f -- "$ks" "$staged" || { rm -f -- "$staged"; die "could not stage the local key"; }
    LOCAL_KEY_STAGED="$staged"
    EXACT_KEYSTORE="$staged"
  fi
  export EXACT_KEYSTORE EXACT_KEYSTORE_PASSWORD EXACT_KEY_ALIAS EXACT_KEY_PASSWORD
}

# The SHA-256 of the certificate in EXACT_KEYSTORE under EXACT_KEY_ALIAS,
# lowercase hex without colons (apksigner's spelling); nothing when keytool
# cannot read it.
keystore_cert_sha256() {
  local keytool out
  keytool="$(keytool_bin)" || return 0
  out="$(REGINA_KS_PASS="$EXACT_KEYSTORE_PASSWORD" "$keytool" -list -v -keystore "$EXACT_KEYSTORE" \
    -alias "$EXACT_KEY_ALIAS" -storepass:env REGINA_KS_PASS 2>/dev/null)" || return 0
  sed -n 's/^[[:space:]]*SHA256:[[:space:]]*//p' <<<"$out" | head -1 | tr -d ':' | tr 'A-F' 'a-f'
}

# The SHA-256 of an APK's signing certificate. Nothing (status 0) when no
# apksigner is found; status 1 when apksigner cannot verify the APK (unsigned,
# damaged) or names no certificate.
apk_cert_sha256() {
  local sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}" apksigner out digest
  apksigner="$(ls -1 "$sdk"/build-tools/*/apksigner 2>/dev/null | sort -V | tail -1)"
  [ -n "$apksigner" ] || apksigner="$(command -v apksigner || true)"
  [ -n "$apksigner" ] || return 0
  out="$("$apksigner" verify --print-certs "$1" 2>/dev/null)" || return 1
  digest="$(sed -n 's/.*certificate SHA-256 digest: //p' <<<"$out" | head -1)"
  [ -n "$digest" ] || return 1
  echo "$digest"
}

# check_apk_cert <apk>: prints the APK's certificate digest when it is the one
# in EXACT_KEYSTORE; deletes the APK and fails when it is another, none, or the
# APK cannot be verified, so a build never leaves an APK that would not install
# over the last one. Without apksigner it says so and prints nothing.
check_apk_cert() {
  local apk="$1" want got status=0
  want="$(keystore_cert_sha256)"
  got="$(apk_cert_sha256 "$apk")" || status=$?
  if [ "$status" = 0 ] && [ -z "$got" ]; then
    note "apksigner not found: the APK's signing certificate was not checked"
    return 0
  fi
  if [ "$status" != 0 ] || [ -z "$want" ] || [ "$got" != "$want" ]; then
    rm -f -- "$apk"
    die "the APK is signed with certificate ${got:+${got:0:16}…}${got:-(none apksigner could verify)}, not the key asked for (${want:+${want:0:16}…}${want:-unreadable keystore}); removed $apk"
  fi
  echo "$got"
}

app_version() { echo "${EXACT_VERSION:-0.1.0}"; }
# The build number (Android versionCode, iOS CFBundleVersion). Unset, it is the
# minutes since 2026-01-01 UTC, so each build is newer than the last one on the
# phone: Android refuses to update an app with a lower versionCode, and the only
# way past that refusal is an uninstall, which deletes the paired hosts. A fixed
# default (it was 1) made a build after one with a raised number a "downgrade".
# Computed once per run, so the file name and the binary agree.
build_number() {
  if [ -z "${EXACT_BUILD_NUMBER:-}" ]; then
    EXACT_BUILD_NUMBER="$(( ($(date -u +%s) - 1767225600) / 60 ))"
    export EXACT_BUILD_NUMBER
  fi
  echo "$EXACT_BUILD_NUMBER"
}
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
# scripts/bump-version.sh writes into server/Cargo.toml, the
# same number as the PKGBUILD pkgver, so a build off Arch (macOS, Windows,
# the tarball) knows what it is. An explicit REGINA_APP_VERSION wins.
regina_version() {
  if [ -n "${REGINA_APP_VERSION:-}" ]; then echo "$REGINA_APP_VERSION"; return; fi
  sed -n '0,/^version = "\(.*\)"/s//\1/p' "$ROOT/server/Cargo.toml" | head -1
}
