#!/usr/bin/env bash
# Cross-compiles libghostty-vt (the VT engine the mobile apps draw) for the
# Regina mobile targets and installs each one under mobile/libs/<target>/.
#
#   scripts/build-mobile-libs.sh                     # every target it can build
#   scripts/build-mobile-libs.sh --target ios-arm64  # one target
#   scripts/build-mobile-libs.sh --list              # the target names
#   scripts/build-mobile-libs.sh --dry-run           # print the commands only
#   scripts/build-mobile-libs.sh --verify-only       # re-check existing outputs, build nothing
#   scripts/build-mobile-libs.sh --clean             # delete mobile/libs and .build
#   scripts/build-mobile-libs.sh --stage-sdk-only    # copy the Apple SDK into
#                                                    # mobile/.build/ios-sdk and stop
#                                                    # (run this once outside safewrap,
#                                                    # which only sees the repo)
#
# Targets (the names are the Rust target triples the shared crate will use, so
# the same directory serves `cargo` and the app builds):
#
#   android-arm64    aarch64-linux-android     aarch64-linux-android
#   android-x86_64   x86_64-linux-android      x86_64-linux-android   (emulator)
#   ios-arm64        aarch64-ios               aarch64-apple-ios
#   ios-sim-arm64    aarch64-ios-simulator     aarch64-apple-ios-sim
#   macos-arm64      aarch64-macos             aarch64-apple-darwin   (Apple silicon)
#   macos-x86_64     x86_64-macos              x86_64-apple-darwin    (Intel)
#
# Output per target: lib/libghostty-vt.a (the static library the app links),
# lib/libghostty-vt.*.dylib|so (for a host-side smoke test only), include/ghostty
# (the C headers), BUILDINFO.txt (zig version, target, sha256, patch sha).
# When both iOS slices exist the script also assembles
# mobile/libs/libghostty-vt.xcframework, for a Swift module in
# mobile/regina/modules/apple should one ever need the library directly; the
# app itself links the .a through the regina-vt crate (see mobile/README.md).
#
# Android: ghostty's build asks for the NDK (it takes the bionic sysroot from
# it), so the script finds an NDK under $ANDROID_HOME (default
# /usr/local/lib/android-sdk) and exports ANDROID_NDK_HOME. Without one the
# target is reported BLOCKED with the exact paths it looked at.
#
# iOS: on a macOS host ghostty finds the SDK itself (xcrun) and nothing extra is
# needed. On Linux/WSL it needs an Apple SDK, which only comes out of Xcode: an
# xtool / swift-sdk artifact bundle works. Point GHOSTTY_APPLE_SDK (or
# EXACT_APPLE_SDK) at either the .artifactbundle or a plain *.sdk directory and
# the script stages it into mobile/.build/ios-sdk (safewrap only sees the repo)
# and builds with the small patch in mobile/patches/. Without an SDK the iOS
# targets are reported BLOCKED, naming what is missing; they are never faked.
#
# macOS: no Apple SDK, no patch, no NDK. Zig 0.16 cross-compiles
# libghostty-vt for aarch64-macos / x86_64-macos on any host, so the macos
# targets are never BLOCKED, never read GHOSTTY_APPLE_SDK and never stage the
# SDK; the archive is checked to be Mach-O for that architecture with
# LC_BUILD_VERSION platform macos. A macOS slice builds from a SECOND, pristine
# copy of the sources (mobile/.build/ghostty-src-pristine, no patches): the iOS
# cross-SDK patch makes ghostty's apple_sdk addPaths run on a non-Darwin host
# for any Apple target, and a macOS build then stops with "unable to find
# libSystem system library". iOS and Android keep the patched copy.
#
# Exit status: 0 when every requested target that can be built was built and
# verified. A BLOCKED target is not a failure unless --strict is given.
#
# Under safewrap, which only sees the repo and clears the env, stage
# the SDK once outside the sandbox, then build inside it:
#   GHOSTTY_APPLE_SDK=/path/to/darwin.artifactbundle \
#     scripts/build-mobile-libs.sh --stage-sdk-only
#   safewrap env ZIG="$(mise where zig@0.16.0)/zig" scripts/build-mobile-libs.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# GNU sha256sum, or macOS's shasum with the same output.
command -v sha256sum >/dev/null 2>&1 || sha256sum() { shasum -a 256 "$@"; }
OUT_DIR="${OUT_DIR:-$ROOT/mobile/libs}"
WORK_DIR="${WORK_DIR:-$ROOT/mobile/.build}"
GHOSTTY_SRC="${GHOSTTY_SRC:-$ROOT/shared/vendor/ghostty}"
PATCH_DIR="$ROOT/mobile/patches"
ANDROID_API="${ANDROID_API:-29}"

TARGETS=(android-arm64 android-x86_64 ios-arm64 ios-sim-arm64 macos-arm64 macos-x86_64)
# `host` (this Linux machine) is not built by default: it only exists for the
# VT smoke test in mobile/tests, which links libghostty-vt natively.
REQUESTED=()
DRY_RUN=0
KEEP_CACHE=0
STRICT=0
CLEAN=0
STAGE_SDK=0
VERIFY_ONLY=0
JOBS=""

usage() { awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; }

die() { echo "error: $*" >&2; exit 1; }
note() { echo "==> $*"; }
warn() { echo "warning: $*" >&2; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    --target) [ "$#" -ge 2 ] || die "--target needs a name"; IFS=, read -r -a more <<<"$2"; REQUESTED+=("${more[@]}"); shift 2 ;;
    --target=*) IFS=, read -r -a more <<<"${1#*=}"; REQUESTED+=("${more[@]}"); shift ;;
    --list) printf '%s\n' "${TARGETS[@]}"; exit 0 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --keep-cache) KEEP_CACHE=1; shift ;;
    --strict) STRICT=1; shift ;;
    --verify-only) VERIFY_ONLY=1; shift ;;
    --stage-sdk) STAGE_SDK=1; shift ;;
    --stage-sdk-only) STAGE_SDK=2; shift ;;
    --android-api) [ "$#" -ge 2 ] || die "--android-api needs a number"; ANDROID_API="$2"; shift 2 ;;
    --android-api=*) ANDROID_API="${1#*=}"; shift ;;
    --jobs) [ "$#" -ge 2 ] || die "--jobs needs a number"; JOBS="$2"; shift 2 ;;
    --jobs=*) JOBS="${1#*=}"; shift ;;
    --zig) [ "$#" -ge 2 ] || die "--zig needs a path"; ZIG="$2"; shift 2 ;;
    --zig=*) ZIG="${1#*=}"; shift ;;
    --clean)
      CLEAN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (try --help)" ;;
  esac
done

if [ "$CLEAN" = 1 ]; then
  note "removing $OUT_DIR and $WORK_DIR"
  rm -rf -- "$OUT_DIR" "$WORK_DIR"
  exit 0
fi

[ "$#" -eq 0 ] || die "unexpected arguments: $*"
[ -d "$GHOSTTY_SRC" ] || die "no ghostty checkout at $GHOSTTY_SRC (run: git submodule update --init --depth 1 shared/vendor/ghostty)"

if [ "${#REQUESTED[@]}" -eq 0 ]; then
  REQUESTED=("${TARGETS[@]}")
fi

target_zig() {
  case "$1" in
    android-arm64) echo "aarch64-linux-android" ;;
    android-x86_64) echo "x86_64-linux-android" ;;
    ios-arm64) echo "aarch64-ios" ;;
    ios-sim-arm64) echo "aarch64-ios-simulator" ;;
    macos-arm64) echo "aarch64-macos" ;;
    macos-x86_64) echo "x86_64-macos" ;;
    host) case "$(uname -m)" in aarch64|arm64) echo "aarch64-linux-gnu" ;; *) echo "x86_64-linux-gnu" ;; esac ;;
    *) return 1 ;;
  esac
}

target_rust() {
  case "$1" in
    android-arm64) echo "aarch64-linux-android" ;;
    android-x86_64) echo "x86_64-linux-android" ;;
    ios-arm64) echo "aarch64-apple-ios" ;;
    ios-sim-arm64) echo "aarch64-apple-ios-sim" ;;
    macos-arm64) echo "aarch64-apple-darwin" ;;
    macos-x86_64) echo "x86_64-apple-darwin" ;;
    host) case "$(uname -m)" in aarch64|arm64) echo "aarch64-unknown-linux-gnu" ;; *) echo "x86_64-unknown-linux-gnu" ;; esac ;;
    *) return 1 ;;
  esac
}

target_kind() {
  case "$1" in
    android-*) echo android ;;
    ios-*) echo ios ;;
    macos-*) echo macos ;;
    host) echo host ;;
    *) return 1 ;;
  esac
}

for t in "${REQUESTED[@]}"; do
  target_zig "$t" >/dev/null || die "unknown target: $t (try --list)"
done

# ---------------------------------------------------------------- toolchain --

resolve_zig() {
  if [ -n "${ZIG:-}" ] && [ -x "${ZIG}" ]; then return 0; fi
  if command -v mise >/dev/null 2>&1; then
    local dir
    dir="$(mise where zig@0.16.0 2>/dev/null || true)"
    if [ -n "$dir" ] && [ -x "$dir/zig" ]; then ZIG="$dir/zig"; return 0; fi
  fi
  if command -v zig >/dev/null 2>&1; then ZIG="$(command -v zig)"; return 0; fi
  return 1
}

if resolve_zig; then
  ZIG_VERSION="$("$ZIG" version)"
elif [ "$VERIFY_ONLY" = 1 ] || [ "$STAGE_SDK" = 2 ]; then
  ZIG="none"; ZIG_VERSION="(not needed to verify or stage)"
else
  die "Zig not found: set ZIG, install it with 'mise install zig@0.16.0', or put zig on PATH"
fi
case "$ZIG_VERSION" in
  0.16.*|"(not needed"*) ;;
  *) die "Zig 0.16 is required (libghostty-vt pins it); $ZIG is $ZIG_VERSION" ;;
esac

ANDROID_HOME="${ANDROID_HOME:-/usr/local/lib/android-sdk}"
NDK_PATH=""
NDK_MISSING=""
find_ndk() {
  if [ -n "${ANDROID_NDK_HOME:-}" ]; then
    if [ -f "$ANDROID_NDK_HOME/source.properties" ]; then NDK_PATH="$ANDROID_NDK_HOME"; return 0; fi
    NDK_MISSING="ANDROID_NDK_HOME=$ANDROID_NDK_HOME has no source.properties"
    return 1
  fi
  local ndk_dir="$ANDROID_HOME/ndk" best="" name
  if [ ! -d "$ndk_dir" ]; then
    NDK_MISSING="$ndk_dir does not exist (ANDROID_HOME=$ANDROID_HOME; install 'ndk;<version>' with sdkmanager)"
    return 1
  fi
  # Highest version wins, the way ghostty's own findLatestNDK picks it.
  for name in $(ls -1 "$ndk_dir" 2>/dev/null | sort -V); do
    [ -f "$ndk_dir/$name/source.properties" ] && best="$ndk_dir/$name"
  done
  if [ -z "$best" ]; then
    NDK_MISSING="no NDK under $ndk_dir (no <version>/source.properties; install 'ndk;<version>' with sdkmanager)"
    return 1
  fi
  NDK_PATH="$best"
}

NDK_VERSION=""
if find_ndk; then
  NDK_VERSION="$(sed -n 's/^Pkg.Revision[[:space:]]*=[[:space:]]*//p' "$NDK_PATH/source.properties" | head -1)"
fi

# The Apple SDK: an artifact bundle (xtool / swift-sdk), a plain .sdk, or
# nothing. Sets APPLE_SDK_DIR / APPLE_SIM_SDK_DIR or APPLE_SDK_MISSING.
APPLE_SDK_DIR=""
APPLE_SIM_SDK_DIR=""
APPLE_SDK_MISSING=""
APPLE_SDK_SOURCE="${GHOSTTY_APPLE_SDK:-${EXACT_APPLE_SDK:-}}"

sdk_from_root() { # <root> <platform> -> prints the .sdk directory
  local root="$1" platform="$2" candidate
  if [ -f "$root/SDKSettings.json" ] || [ -d "$root/usr" ]; then printf '%s\n' "$root"; return 0; fi
  for candidate in \
    "$root/Developer/Platforms/$platform.platform/Developer/SDKs/$platform.sdk" \
    "$root/Platforms/$platform.platform/Developer/SDKs/$platform.sdk"; do
    if [ -d "$candidate" ]; then printf '%s\n' "$candidate"; return 0; fi
  done
  # An unversioned .sdk beside a versioned one (what Xcode ships).
  local newest
  newest="$(ls -1d "$root/Developer/Platforms/$platform.platform/Developer/SDKs/"*.sdk 2>/dev/null | sort -V | tail -1 || true)"
  [ -n "$newest" ] && printf '%s\n' "$newest"
}

if [ -n "$APPLE_SDK_SOURCE" ]; then
  if [ ! -e "$APPLE_SDK_SOURCE" ]; then
    APPLE_SDK_MISSING="$APPLE_SDK_SOURCE does not exist"
  else
    APPLE_SDK_DIR="$(sdk_from_root "$APPLE_SDK_SOURCE" iPhoneOS || true)"
    APPLE_SIM_SDK_DIR="$(sdk_from_root "$APPLE_SDK_SOURCE" iPhoneSimulator || true)"
    if [ -z "$APPLE_SDK_DIR" ]; then
      APPLE_SDK_MISSING="$APPLE_SDK_SOURCE has no iPhoneOS.platform/Developer/SDKs/*.sdk (it is not an Xcode SDK or a swift-sdk artifact bundle)"
    fi
    if [ -z "$APPLE_SIM_SDK_DIR" ] && [ -n "$APPLE_SDK_DIR" ]; then
      APPLE_SDK_MISSING="$APPLE_SDK_SOURCE has an iPhoneOS SDK but no iPhoneSimulator.platform SDK (ios-sim-arm64 needs it)"
    fi
  fi
else
  if command -v xcrun >/dev/null 2>&1; then
    APPLE_SDK_DIR="$(xcrun --sdk iphoneos --show-sdk-path 2>/dev/null || true)"
    APPLE_SIM_SDK_DIR="$(xcrun --sdk iphonesimulator --show-sdk-path 2>/dev/null || true)"
  fi
  if [ -z "$APPLE_SDK_DIR" ]; then
    APPLE_SDK_MISSING="no Apple SDK: set GHOSTTY_APPLE_SDK (or EXACT_APPLE_SDK) to an Xcode SDK or a swift-sdk artifact bundle (e.g. an Exact checkout's .exact/darwin.artifactbundle). Checked: \$GHOSTTY_APPLE_SDK, \$EXACT_APPLE_SDK, xcrun --sdk iphoneos --show-sdk-path"
  fi
fi

# A staged copy wins: safewrap only sees the repo, so the SDK is copied in once
# by --stage-sdk-only (outside the sandbox) and every later run finds it here.
APPLE_SDK_STAGED=0
if [ -d "$WORK_DIR/ios-sdk/iPhoneOS.sdk" ] && [ -d "$WORK_DIR/ios-sdk/iPhoneSimulator.sdk" ]; then
  staged_from="$(cat "$WORK_DIR/ios-sdk/.source" 2>/dev/null || true)"
  if [ -n "$APPLE_SDK_DIR" ] && [ "$staged_from" != "$APPLE_SDK_DIR" ]; then
    # Another SDK was named than the one staged: never build against the old
    # copy in silence. --stage-sdk-only replaces it; a build stops here.
    if [ "$STAGE_SDK" = 0 ]; then
      die "mobile/.build/ios-sdk was staged from '${staged_from:-an unknown SDK}', not $APPLE_SDK_DIR: run --stage-sdk-only again (or --clean)"
    fi
    rm -rf -- "$WORK_DIR/ios-sdk"
  else
    APPLE_SDK_DIR="$WORK_DIR/ios-sdk/iPhoneOS.sdk"
    APPLE_SIM_SDK_DIR="$WORK_DIR/ios-sdk/iPhoneSimulator.sdk"
    APPLE_SDK_STAGED=1
    APPLE_SDK_MISSING=""
  fi
fi

# ------------------------------------------------------------------ helpers --


llvm_tool() { # <name> -> path, honouring a versioned name
  local name="$1" candidate
  if command -v "$name" >/dev/null 2>&1; then command -v "$name"; return 0; fi
  for candidate in /usr/bin/"$name"-* /usr/lib/llvm-*/bin/"$name"; do
    [ -x "$candidate" ] && { printf '%s\n' "$candidate"; return 0; }
  done
  return 1
}

# llvm-ar x restores each member's stored mode, which Zig writes as 0: every
# extraction below makes its files readable again.
AR_TOOL="$(llvm_tool llvm-ar || llvm_tool ar || true)"
OBJDUMP_TOOL="$(llvm_tool llvm-objdump || true)"

# Every object in the archive is checked, not a sample: a stray host object in
# a mobile archive would only show up at the app's link step otherwise.
# Prints "<count> <description>" per distinct kind and fails on any mismatch.
verify_archive() { # <target> <archive>
  local target="$1" archive="$2" dir f desc want_file want_platform platform n=0 bad=0
  [ -f "$archive" ] || { echo "  FAIL: $archive is missing"; return 1; }
  [ -n "$AR_TOOL" ] || { echo "  FAIL: no llvm-ar/ar to open $archive"; return 1; }
  case "$target" in
    android-arm64) want_file="ELF 64-bit LSB relocatable, ARM aarch64" ;;
    android-x86_64) want_file="ELF 64-bit LSB relocatable, x86-64" ;;
    ios-arm64) want_file="Mach-O 64-bit arm64 object"; want_platform=ios ;;
    ios-sim-arm64) want_file="Mach-O 64-bit arm64 object"; want_platform=iossimulator ;;
    macos-arm64) want_file="Mach-O 64-bit arm64 object"; want_platform=macos ;;
    macos-x86_64) want_file="Mach-O 64-bit x86_64 object"; want_platform=macos ;;
    host) case "$(uname -m)" in aarch64|arm64) want_file="ELF 64-bit LSB relocatable, ARM aarch64" ;; *) want_file="ELF 64-bit LSB relocatable, x86-64" ;; esac ;;
  esac
  dir="$(mktemp -d "$WORK_DIR/verify.XXXXXX")"
  (cd "$dir" && "$AR_TOOL" x "$archive" && chmod -R u+rw .) || { rm -rf -- "$dir"; echo "  FAIL: cannot extract $archive"; return 1; }
  for f in "$dir"/*; do
    [ -f "$f" ] || continue
    n=$((n + 1))
    desc="$(file -b "$f")"
    # GNU file says "Mach-O 64-bit arm64 object", Apple's "Mach-O 64-bit object arm64".
    apple_file=""
    case "$want_file" in
      "Mach-O 64-bit "*" object") apple_file="${want_file#Mach-O 64-bit }"; apple_file="Mach-O 64-bit object ${apple_file% object}" ;;
    esac
    case "$desc" in
      "$want_file"*) ;;
      *)
        if [ -z "$apple_file" ] || [ "${desc#"$apple_file"}" = "$desc" ]; then
          echo "  FAIL: member $(basename "$f") is '$desc', expected '$want_file'"; bad=1; continue
        fi
        ;;
    esac
    if [ -n "${want_platform:-}" ]; then
      if [ -z "$OBJDUMP_TOOL" ]; then
        echo "  FAIL: llvm-objdump not found, cannot prove $(basename "$f") targets $want_platform"; bad=1; continue
      fi
      platform="$("$OBJDUMP_TOOL" --macho --private-headers "$f" 2>/dev/null | awk '/cmd LC_BUILD_VERSION/ { b = 1 } b && $1 == "platform" { print $2; exit }')"
      [ "$platform" = "$want_platform" ] || { echo "  FAIL: member $(basename "$f") targets platform '${platform:-none}', expected '$want_platform'"; bad=1; }
    fi
  done
  rm -rf -- "$dir"
  [ "$n" -gt 0 ] || { echo "  FAIL: $archive has no members"; return 1; }
  echo "  archive: $n members, all '$want_file'${want_platform:+, platform $want_platform}"
  [ "$bad" = 0 ]
}

# Mach-O: the archive bundles Zig's compiler_rt, whose memset Zig emits as a
# strong definition there (weak on ELF), next to ghostty's own strong memset
# (src/quirks_memset.zig). A linker that loads every member, as the iOS and
# macOS app links do, stops with "duplicate symbol: memset". Every symbol
# compiler_rt.o shares with another member is weakened, the ELF semantics
# ghostty relies on, so ghostty's definition wins. Both Darwin targets need it:
# a native aarch64-macos build of libghostty-vt.a has memset defined strongly by
# compiler_rt.o and by libghostty-vt-static_zcu.o, exactly as iOS does.
NM_TOOL="$(llvm_tool llvm-nm || true)"
OBJCOPY_TOOL="$(llvm_tool llvm-objcopy || true)"

# Callers check NM_TOOL first: with no llvm-nm every object would look like it
# defines nothing, and the duplicate check would pass without looking.
strong_defs() { # <object> -> its non-weak external definitions, one per line
  local syms
  syms="$("$NM_TOOL" -m --defined-only "$1")" || return 1
  awk '/\(__/ && / external / && !/ weak / { print $NF }' <<<"$syms" | sort -u
}

weaken_darwin_compiler_rt() { # <archive>
  local archive="$1" dir shared sym args=() f
  [ -n "$NM_TOOL" ] && [ -n "$OBJCOPY_TOOL" ] || { echo "  FAIL: llvm-nm and llvm-objcopy are needed for the Darwin archives"; return 1; }
  dir="$(mktemp -d "$WORK_DIR/weaken.XXXXXX")"
  (cd "$dir" && "$AR_TOOL" x "$archive" && chmod -R u+rw .) || { rm -rf -- "$dir"; return 1; }
  if [ ! -f "$dir/compiler_rt.o" ]; then rm -rf -- "$dir"; return 0; fi
  : >"$dir/others"
  for f in "$dir"/*.o; do
    [ "$(basename "$f")" = compiler_rt.o ] && continue
    strong_defs "$f" >>"$dir/others" || { rm -rf -- "$dir"; return 1; }
  done
  strong_defs "$dir/compiler_rt.o" >"$dir/rt" || { rm -rf -- "$dir"; return 1; }
  shared="$(sort -u "$dir/others" | comm -12 "$dir/rt" -)"
  if [ -n "$shared" ]; then
    for sym in $shared; do args+=("--weaken-symbol=$sym"); done
    note "weakening compiler_rt's ${shared//$'\n'/ } (another member defines it)"
    "$OBJCOPY_TOOL" "${args[@]}" "$dir/compiler_rt.o" "$dir/compiler_rt.weak.o" || { rm -rf -- "$dir"; return 1; }
    mv -f "$dir/compiler_rt.weak.o" "$dir/compiler_rt.o"
    (cd "$dir" && "$AR_TOOL" r "$archive" compiler_rt.o) || { rm -rf -- "$dir"; return 1; }
  fi
  rm -rf -- "$dir"
}

# No symbol may have two strong definitions in one archive (Mach-O targets).
verify_no_duplicates() { # <archive>
  local archive="$1" dir dups f
  [ -n "$NM_TOOL" ] || { echo "  FAIL: llvm-nm not found, cannot check $archive for duplicate symbols"; return 1; }
  dir="$(mktemp -d "$WORK_DIR/dups.XXXXXX")"
  (cd "$dir" && "$AR_TOOL" x "$archive" && chmod -R u+rw .) || { rm -rf -- "$dir"; echo "  FAIL: cannot extract $archive"; return 1; }
  : >"$dir/defs"
  for f in "$dir"/*.o; do
    strong_defs "$f" >>"$dir/defs" || { rm -rf -- "$dir"; echo "  FAIL: llvm-nm cannot read $(basename "$f")"; return 1; }
  done
  dups="$(sort "$dir/defs" | uniq -d)"
  rm -rf -- "$dir"
  if [ -n "$dups" ]; then echo "  FAIL: defined strongly by two members: ${dups//$'\n'/ }"; return 1; fi
  echo "  symbols: no strong definition twice"
}

verify_target() { # <target> <libdir>
  local target="$1" libdir="$2" kind arch so desc
  kind="$(target_kind "$target")"
  case "$target" in
    macos-arm64) arch=arm64 ;;
    macos-x86_64) arch=x86_64 ;;
    *) arch="" ;;
  esac
  verify_archive "$target" "$libdir/libghostty-vt.a" || return 1
  so="$libdir/libghostty-vt.so.0.1.0"
  case "$kind" in
    android|host)
      [ -f "$so" ] || return 0
      desc="$(file -b "$so")"
      echo "  shared: $desc"
      case "$kind" in
        android) case "$desc" in *"for Android"*) ;; *) echo "  FAIL: $so is not an Android object"; return 1 ;; esac ;;
        host) case "$desc" in *"for Android"*) echo "  FAIL: $so is an Android object"; return 1 ;; esac ;;
      esac
      ;;
    macos)
      # The dylib only exists for a host-side smoke test; the app links the .a.
      so="$libdir/libghostty-vt.0.1.0.dylib"
      if [ -f "$so" ]; then
        desc="$(file -b "$so")"
        echo "  shared: $desc"
        case "$desc" in
          # GNU file, then Apple's wording.
          "Mach-O 64-bit $arch dynamically linked shared library"* | "Mach-O 64-bit dynamically linked shared library $arch"*) ;;
          *) echo "  FAIL: $so is not a Mach-O $arch dylib"; return 1 ;;
        esac
      fi
      ;;
  esac
  if [ "$kind" = ios ] || [ "$kind" = macos ]; then
    verify_no_duplicates "$libdir/libghostty-vt.a" || return 1
    if [ -n "$OBJDUMP_TOOL" ]; then
      local one
      one="$(mktemp -d "$WORK_DIR/verify.XXXXXX")"
      (cd "$one" && "$AR_TOOL" x "$libdir/libghostty-vt.a" && chmod -R u+rw .)
      echo "  minos: $("$OBJDUMP_TOOL" --macho --private-headers "$(ls -1 "$one"/* | head -1)" | awk '$1 == "minos" { print $2; exit }')"
      rm -rf -- "$one"
    fi
  fi
}

stage_ghostty() { # [patched|pristine]
  local variant="${1:-patched}" dst stamp
  case "$variant" in
    patched) dst="$WORK_DIR/ghostty-src" ;;
    pristine) dst="$WORK_DIR/ghostty-src-pristine" ;;
    *) die "unknown ghostty source variant: $variant" ;;
  esac
  # The marker records the ghostty commit (and, for the patched copy, the patch
  # set it was staged with), so a new submodule commit or an edited patch
  # restages from scratch. The pristine copy carries no patch, so its stamp is
  # the commit alone.
  stamp="$(git -C "$GHOSTTY_SRC" rev-parse HEAD 2>/dev/null || echo tarball)"
  if [ "$variant" = patched ]; then stamp="$stamp $PATCH_SHA"; fi
  if [ -f "$dst/.regina-staged" ] && [ "$(cat "$dst/.regina-staged")" = "$stamp" ]; then return 0; fi
  if [ "$DRY_RUN" = 1 ]; then
    if [ "$variant" = pristine ]; then
      note "dry-run: would stage pristine ghostty sources into $dst (no patches)"
    else
      note "dry-run: would stage ghostty sources into $dst and apply $PATCH_DIR/*.patch"
    fi
    return 0
  fi
  if [ "$variant" = pristine ]; then
    note "staging pristine ghostty sources into $dst (no patches: the macOS build needs the upstream tree)"
  else
    note "staging ghostty sources into $dst (the patches never touch shared/vendor)"
  fi
  rm -rf -- "$dst"
  mkdir -p "$dst"
  if [ -d "$GHOSTTY_SRC/.git" ]; then
    git -C "$GHOSTTY_SRC" archive --format=tar HEAD | tar -x -C "$dst"
  else
    # A source tarball (no .git): copy everything but build output.
    tar -C "$GHOSTTY_SRC" --exclude=.git --exclude=zig-cache --exclude=.zig-cache --exclude=zig-out -cf - . | tar -x -C "$dst"
  fi
  if [ "$variant" = patched ]; then
    local patch
    for patch in "$PATCH_DIR"/*.patch; do
      [ -e "$patch" ] || continue
      note "applying $(basename "$patch")"
      patch -p1 -d "$dst" --batch --forward --silent -i "$patch" || die "cannot apply $patch to $dst"
    done
  fi
  printf '%s\n' "$stamp" >"$dst/.regina-staged"
}

stage_sdk() {
  # Copies the SDK into the repo once, so a sandboxed (safewrap) build can see it.
  local dst="$WORK_DIR/ios-sdk"
  [ -n "$APPLE_SDK_DIR" ] || return 1
  [ "$APPLE_SDK_STAGED" = 1 ] && return 0
  [ -n "$APPLE_SIM_SDK_DIR" ] || return 1
  note "staging the Apple SDK into $dst"
  rm -rf -- "$dst"
  mkdir -p "$dst"
  # Hard links cost nothing on the same filesystem; elsewhere it is a copy.
  cp -al "$APPLE_SDK_DIR" "$dst/iPhoneOS.sdk" 2>/dev/null || { rm -rf -- "$dst/iPhoneOS.sdk"; cp -a "$APPLE_SDK_DIR" "$dst/iPhoneOS.sdk"; }
  cp -al "$APPLE_SIM_SDK_DIR" "$dst/iPhoneSimulator.sdk" 2>/dev/null || { rm -rf -- "$dst/iPhoneSimulator.sdk"; cp -a "$APPLE_SIM_SDK_DIR" "$dst/iPhoneSimulator.sdk"; }
  printf '%s\n' "$APPLE_SDK_DIR" >"$dst/.source"
  APPLE_SDK_DIR="$dst/iPhoneOS.sdk"
  APPLE_SIM_SDK_DIR="$dst/iPhoneSimulator.sdk"
  APPLE_SDK_STAGED=1
}

# The layout `xcodebuild -create-xcframework -library ... -headers ...` writes:
# <id>/libghostty-vt.a and <id>/Headers, described by one Info.plist at the top.
write_xcframework() {
  local xcf="$OUT_DIR/libghostty-vt.xcframework" slice from id platform variant entries=""
  [ -f "$OUT_DIR/ios-arm64/lib/libghostty-vt.a" ] && [ -f "$OUT_DIR/ios-sim-arm64/lib/libghostty-vt.a" ] || return 0
  note "assembling $xcf (static slices, headers included)"
  rm -rf -- "$xcf"
  for slice in ios-arm64:ios-arm64:ios: ios-sim-arm64:ios-arm64-simulator:ios:simulator; do
    IFS=: read -r from id platform variant <<<"$slice"
    mkdir -p "$xcf/$id/Headers"
    cp -a "$OUT_DIR/$from/lib/libghostty-vt.a" "$xcf/$id/"
    cp -a "$OUT_DIR/$from/include/ghostty" "$xcf/$id/Headers/"
    entries+="    <dict>
      <key>BinaryPath</key><string>libghostty-vt.a</string>
      <key>HeadersPath</key><string>Headers</string>
      <key>LibraryIdentifier</key><string>$id</string>
      <key>LibraryPath</key><string>libghostty-vt.a</string>
      <key>SupportedArchitectures</key><array><string>arm64</string></array>
      <key>SupportedPlatform</key><string>$platform</string>
${variant:+      <key>SupportedPlatformVariant</key><string>$variant</string>
}    </dict>
"
  done
  cat >"$xcf/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>AvailableLibraries</key>
  <array>
${entries}  </array>
  <key>CFBundlePackageType</key><string>XFWK</string>
  <key>XCFrameworkFormatVersion</key><string>1.0</string>
</dict>
</plist>
PLIST
}

# --------------------------------------------------------------------- build --

if [ "$STAGE_SDK" = 2 ]; then
  # Stage and stop, whatever happens: a caller outside the sandbox relies on
  # this never going on to build.
  [ -n "$APPLE_SDK_DIR" ] || die "nothing to stage: ${APPLE_SDK_MISSING:-no Apple SDK found}"
  [ -n "$APPLE_SIM_SDK_DIR" ] || die "nothing to stage: $APPLE_SDK_MISSING"
  if [ "$APPLE_SDK_STAGED" = 0 ]; then
    mkdir -p "$WORK_DIR"
    stage_sdk || die "cannot stage the Apple SDK"
  fi
  echo "staged: $APPLE_SDK_DIR"
  exit 0
fi

# A dry run creates nothing (verification needs the scratch dir for mktemp).
[ "$DRY_RUN" = 1 ] || mkdir -p "$OUT_DIR" "$WORK_DIR"

if [ "$VERIFY_ONLY" = 1 ]; then
  failed=0
  for t in "${REQUESTED[@]}"; do
    note "verifying $t"
    if [ ! -f "$OUT_DIR/$t/lib/libghostty-vt.a" ]; then echo "  missing: $OUT_DIR/$t/lib/libghostty-vt.a"; failed=1; continue; fi
    verify_target "$t" "$OUT_DIR/$t/lib" || failed=1
  done
  exit "$failed"
fi

ZIG_GLOBAL_CACHE="$WORK_DIR/zig-global"
PATCH_SHA="$(cat "$PATCH_DIR"/*.patch 2>/dev/null | sha256sum | cut -d' ' -f1)"

BUILT=()
BLOCKED=()
FAILED=()

echo "zig:      $ZIG ($ZIG_VERSION)"
echo "ghostty:  $GHOSTTY_SRC"
echo "output:   $OUT_DIR"
[ -n "$NDK_PATH" ] && echo "ndk:      $NDK_PATH (r${NDK_VERSION})" || echo "ndk:      none ($NDK_MISSING)"
[ -n "$APPLE_SDK_DIR" ] && echo "ios sdk:  $APPLE_SDK_DIR" || echo "ios sdk:  none ($APPLE_SDK_MISSING)"
echo

need_android=0
need_ios=0
# macos is not in here on purpose: it needs no NDK and no Apple SDK, so it can
# never be blocked.
for t in "${REQUESTED[@]}"; do
  case "$(target_kind "$t")" in
    android) need_android=1 ;;
    ios) need_ios=1 ;;
  esac
done

if [ "$need_android" = 1 ] && [ -z "$NDK_PATH" ]; then
  for t in "${REQUESTED[@]}"; do
    [ "$(target_kind "$t")" = android ] && BLOCKED+=("$t: Android NDK not found. $NDK_MISSING")
  done
fi

if [ "$need_ios" = 1 ]; then
  if [ -z "$APPLE_SDK_DIR" ]; then
    for t in "${REQUESTED[@]}"; do
      [ "$(target_kind "$t")" = ios ] && BLOCKED+=("$t: $APPLE_SDK_MISSING")
    done
  fi
fi

if [ "$STAGE_SDK" = 1 ] && [ "$need_ios" = 1 ] && [ -n "$APPLE_SDK_DIR" ] && [ "$APPLE_SDK_STAGED" = 0 ]; then
  stage_sdk || warn "cannot stage the Apple SDK"
fi

# Stage the sources whenever one requested target can still build: a blocked
# iOS target must not leave an Android build without (or with stale) sources.
# iOS and Android build the patched copy, macOS the pristine one.
if [ "${#BLOCKED[@]}" -lt "${#REQUESTED[@]}" ]; then
  need_patched=0
  need_pristine=0
  for t in "${REQUESTED[@]}"; do
    blocked_target=0
    for b in "${BLOCKED[@]}"; do
      case "$b" in "$t: "*) blocked_target=1 ;; esac
    done
    if [ "$blocked_target" = 1 ]; then continue; fi
    if [ "$(target_kind "$t")" = macos ]; then need_pristine=1; else need_patched=1; fi
  done
  if [ "$need_patched" = 1 ]; then stage_ghostty patched; fi
  if [ "$need_pristine" = 1 ]; then stage_ghostty pristine; fi
fi

for t in "${REQUESTED[@]}"; do
  kind="$(target_kind "$t")"
  triple="$(target_zig "$t")"
  rust="$(target_rust "$t")"
  zig_target="$triple"
  skip=0
  for b in "${BLOCKED[@]}"; do
    case "$b" in "$t: "*) skip=1 ;; esac
  done
  [ "$skip" = 1 ] && continue

  out="$OUT_DIR/$t"
  cache="$WORK_DIR/cache-$t"
  # Which staged source copy this target builds from: iOS and Android need the
  # cross-SDK patch, macOS must not have it.
  if [ "$kind" = macos ]; then
    ghostty_dir="$WORK_DIR/ghostty-src-pristine"
  else
    ghostty_dir="$WORK_DIR/ghostty-src"
  fi

  case "$kind" in
    android)
      zig_target="$triple.$ANDROID_API"
      [ -n "$NDK_PATH" ] || { BLOCKED+=("$t: Android NDK not found. $NDK_MISSING"); continue; }
      ;;
    ios)
      if [ "$t" = ios-arm64 ] && [ -z "$APPLE_SDK_DIR" ]; then BLOCKED+=("$t: $APPLE_SDK_MISSING"); continue; fi
      if [ "$t" = ios-sim-arm64 ] && [ -z "$APPLE_SIM_SDK_DIR" ]; then BLOCKED+=("$t: $APPLE_SDK_MISSING"); continue; fi
      ;;
  esac

  note "$t -> $zig_target (rust: $rust)"

  env_args=("ZIG=$ZIG")
  case "$kind" in
    android) env_args+=("ANDROID_NDK_HOME=$NDK_PATH" "ANDROID_HOME=$ANDROID_HOME") ;;
    ios)
      if [ "$t" = ios-arm64 ]; then env_args+=("GHOSTTY_APPLE_SDK=$APPLE_SDK_DIR")
      else env_args+=("GHOSTTY_APPLE_SDK=$APPLE_SIM_SDK_DIR"); fi
      ;;
    macos) ;; # nothing extra: no SDK, no NDK, no patch for a macOS slice.
  esac

  zig_cmd=("$ZIG" build -Demit-lib-vt -Demit-xcframework=false -Doptimize=ReleaseFast)
  # The staged copy has no .git, so without an explicit version ghostty asks
  # git, finds Regina's checkout and, on a release tag (vX.Y.Z), panics because
  # the tag is not ghostty's version. Give it ghostty's own (build.zig.zon of the sources).
  ghostty_version="$(sed -n 's/^[[:space:]]*\.version = "\([^"]*\)",.*/\1/p' "$GHOSTTY_SRC/build.zig.zon" | head -1)"
  [ -n "$ghostty_version" ] || die "no .version in $GHOSTTY_SRC/build.zig.zon"
  zig_cmd+=("-Dversion-string=$ghostty_version")
  # macOS: baseline CPU, so the archive runs on every Mac of that architecture
  # (this is the cross-compile invocation verified for these targets).
  [ "$kind" = macos ] && zig_cmd+=("-Dcpu=baseline")
  zig_cmd+=("-Dtarget=$zig_target" --prefix "$out" --cache-dir "$cache" --global-cache-dir "$ZIG_GLOBAL_CACHE")
  [ -n "$JOBS" ] && zig_cmd+=("-j$JOBS")

  if [ "$DRY_RUN" = 1 ]; then
    printf '   dry-run: (cd %s &&' "$ghostty_dir"
    printf ' %q' "${env_args[@]}" "${zig_cmd[@]}"
    printf ')\n'
    BUILT+=("$t")
    continue
  fi

  # A dry run never touches existing output; a real build starts clean.
  rm -rf -- "$out"
  mkdir -p "$out"
  if ! ( cd "$ghostty_dir" && env "${env_args[@]}" "${zig_cmd[@]}" ); then
    FAILED+=("$t: zig build failed")
    rm -rf -- "$out"
    continue
  fi

  # Headers: the C ABI the apps compile against.
  mkdir -p "$out/include"
  cp -a "$ghostty_dir/include/ghostty" "$out/include/"
  [ -f "$out/lib/libghostty-vt.a" ] || { FAILED+=("$t: zig build produced no libghostty-vt.a"); continue; }

  echo "  verifying"
  case "$kind" in
    ios|macos)
      if ! weaken_darwin_compiler_rt "$out/lib/libghostty-vt.a"; then
        FAILED+=("$t: cannot adjust compiler_rt in the archive")
        continue
      fi
      ;;
  esac
  if ! verify_target "$t" "$out/lib"; then
    FAILED+=("$t: verification failed (see above)")
    continue
  fi

  {
    echo "target:      $t"
    echo "zig target:  $zig_target"
    echo "rust target: $rust"
    echo "zig:         $ZIG_VERSION"
    [ "$kind" = android ] && echo "ndk:         $NDK_PATH (r$NDK_VERSION)"
    [ "$kind" = ios ] && echo "apple sdk:   $( [ "$t" = ios-arm64 ] && echo "$APPLE_SDK_DIR" || echo "$APPLE_SIM_SDK_DIR" )"
    echo "patches:     $( [ "$kind" = macos ] && echo none || echo "$PATCH_SHA" )"
    echo "archive:     $(sha256sum "$out/lib/libghostty-vt.a" | cut -d' ' -f1)"
    echo "built:       $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  } >"$out/BUILDINFO.txt"

  BUILT+=("$t")
done

if [ "$DRY_RUN" = 0 ] && [ "${#FAILED[@]}" -eq 0 ]; then
  write_xcframework
fi

echo
echo "== summary =="
for t in "${BUILT[@]}"; do
  if [ "$DRY_RUN" = 1 ]; then echo "  would build $t"; else echo "  built   $t"; fi
done
for b in "${BLOCKED[@]}"; do echo "  BLOCKED $b"; done
for f in "${FAILED[@]}"; do echo "  FAILED  $f"; done

if [ "${#FAILED[@]}" -gt 0 ]; then exit 1; fi
if [ "$STRICT" = 1 ] && [ "${#BLOCKED[@]}" -gt 0 ]; then exit 1; fi
if [ "$KEEP_CACHE" = 0 ] && [ "$DRY_RUN" = 0 ]; then
  # The per-target zig caches are the big ones; the staged sources stay (cheap
  # to reuse) unless the caller cleans them.
  for t in "${REQUESTED[@]}"; do rm -rf -- "$WORK_DIR/cache-$t"; done
fi
exit 0
