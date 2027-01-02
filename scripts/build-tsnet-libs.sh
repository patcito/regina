#!/usr/bin/env bash
# Cross-compiles the Go tailscale.com/tsnet Headscale bridge (shared/regina-tsnet)
# for Regina's targets and installs outputs under mobile/libs/<target>/.
#
#   scripts/build-tsnet-libs.sh                       # host target by default
#   scripts/build-tsnet-libs.sh --target all          # every supported target
#   scripts/build-tsnet-libs.sh --target linux-x86_64
#   scripts/build-tsnet-libs.sh --target android-arm64,ios-arm64,macos-arm64,windows-x86_64
#   scripts/build-tsnet-libs.sh --list                # list target names
#   scripts/build-tsnet-libs.sh --verify-only --target linux-x86_64
#   scripts/build-tsnet-libs.sh --dry-run --target all
#
# Targets and outputs:
#   linux-x86_64     mobile/libs/linux-x86_64/lib/libregina_tsnet.a    (c-archive)
#   android-arm64    mobile/libs/android-arm64/lib/libregina_tsnet.so  (c-shared, NDK, 16KB page align)
#   android-x86_64   mobile/libs/android-x86_64/lib/libregina_tsnet.so (c-shared, NDK, 16KB page align)
#   ios-arm64        mobile/libs/ios-arm64/lib/libregina_tsnet.a       (c-archive, iPhoneOS SDK)
#   ios-sim-arm64    mobile/libs/ios-sim-arm64/lib/libregina_tsnet.a   (c-archive, iPhoneSimulator SDK)
#   macos-arm64      mobile/libs/macos-arm64/lib/libregina_tsnet.a     (c-archive, MacOSX SDK)
#   macos-x86_64     mobile/libs/macos-x86_64/lib/libregina_tsnet.a    (c-archive, MacOSX SDK)
#   windows-x86_64   mobile/libs/windows-x86_64/bin/regina_tsnet.dll   (c-shared, zig cc / mingw)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
command -v sha256sum >/dev/null 2>&1 || sha256sum() { shasum -a 256 "$@"; }

GO_SRC="${GO_SRC:-$ROOT/shared/regina-tsnet}"
OUT_DIR="${OUT_DIR:-$ROOT/mobile/libs}"
WORK_DIR="${WORK_DIR:-$ROOT/mobile/.build/tsnet}"
ANDROID_API="${ANDROID_API:-29}"
IOS_MIN_VERSION="${IOS_MIN_VERSION:-16.0}"
MACOS_MIN_VERSION="${MACOS_MIN_VERSION:-13.0}"

# Omit Tailscale logtail telemetry and unneeded server/desktop-only features to
# keep mobile binaries lean and self-hosted Headscale traffic strictly private.
TSNET_BUILD_TAGS="${TSNET_BUILD_TAGS:-ts_omit_logtail,ts_omit_ssh,ts_omit_serve,ts_omit_drive,ts_omit_taildrop,ts_omit_kube,ts_omit_aws,ts_omit_bird,ts_omit_synology,ts_omit_systray,ts_omit_webclient,ts_omit_dbus,ts_omit_resolved,ts_omit_iptables,ts_omit_tpm,ts_omit_wakeonlan,ts_omit_tap,ts_omit_capture,ts_omit_clientupdate,ts_omit_acme,ts_omit_appconnectors,ts_omit_relayserver,ts_omit_cloud,ts_omit_posture,ts_omit_portlist,ts_omit_netlog,ts_omit_doctor}"

ALL_TARGETS=(
  linux-x86_64
  android-arm64
  android-x86_64
  ios-arm64
  ios-sim-arm64
  macos-arm64
  macos-x86_64
  windows-x86_64
)

REQUESTED=()
DRY_RUN=0
STRICT=0
VERIFY_ONLY=0

usage() { awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; }
die() { echo "error: $*" >&2; exit 1; }
note() { echo "==> $*"; }
warn() { echo "warning: $*" >&2; }

default_host_target() {
  case "$(uname -s):$(uname -m)" in
    Linux:x86_64) echo "linux-x86_64" ;;
    Darwin:arm64) echo "macos-arm64" ;;
    Darwin:x86_64) echo "macos-x86_64" ;;
    MINGW*:x86_64|MSYS*:x86_64|CYGWIN*:x86_64) echo "windows-x86_64" ;;
    *) die "unsupported host $(uname -s)/$(uname -m); pass --target explicitly" ;;
  esac
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --target)
      [ "$#" -ge 2 ] || die "--target needs a name"
      IFS=, read -r -a more <<<"$2"
      REQUESTED+=("${more[@]}")
      shift 2
      ;;
    --target=*)
      IFS=, read -r -a more <<<"${1#*=}"
      REQUESTED+=("${more[@]}")
      shift
      ;;
    --list) printf '%s\n' "${ALL_TARGETS[@]}"; exit 0 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --strict) STRICT=1; shift ;;
    --verify-only) VERIFY_ONLY=1; shift ;;
    --android-api)
      [ "$#" -ge 2 ] || die "--android-api needs a number"
      ANDROID_API="$2"
      shift 2
      ;;
    --android-api=*) ANDROID_API="${1#*=}"; shift ;;
    -h|--help) usage; exit 0 ;;
    all|linux-x86_64|android-arm64|android-x86_64|ios-arm64|ios-sim-arm64|macos-arm64|macos-x86_64|windows-x86_64)
      REQUESTED+=("$1")
      shift
      ;;
    *) die "unknown option or target: $1 (try --help)" ;;
  esac
done

if [ "${#REQUESTED[@]}" -eq 0 ]; then
  REQUESTED=("$(default_host_target)")
fi

# Expand "all".
EXPANDED=()
for t in "${REQUESTED[@]}"; do
  if [ "$t" = "all" ]; then
    EXPANDED+=("${ALL_TARGETS[@]}")
  else
    EXPANDED+=("$t")
  fi
done
REQUESTED=("${EXPANDED[@]}")

for t in "${REQUESTED[@]}"; do
  case "$t" in
    linux-x86_64|android-arm64|android-x86_64|ios-arm64|ios-sim-arm64|macos-arm64|macos-x86_64|windows-x86_64) ;;
    *) die "unknown target: $t (try --list)" ;;
  esac
done

[ -f "$GO_SRC/go.mod" ] || die "missing Go module at $GO_SRC"
command -v go >/dev/null 2>&1 || die "go toolchain not found on PATH"
GO_VERSION="$(go version)"

# ---------------------------------------------------------------- toolchains --

llvm_tool() {
  local name="$1" candidate
  if command -v "$name" >/dev/null 2>&1; then command -v "$name"; return 0; fi
  for candidate in /usr/bin/"$name"-* /usr/lib/llvm-*/bin/"$name"; do
    [ -x "$candidate" ] && { printf '%s\n' "$candidate"; return 0; }
  done
  return 1
}

AR_TOOL="$(llvm_tool llvm-ar || llvm_tool ar || true)"
OBJDUMP_TOOL="$(llvm_tool llvm-objdump || true)"
CLANG_TOOL="$(llvm_tool clang || true)"

resolve_zig() {
  if [ -n "${ZIG:-}" ] && [ -x "${ZIG}" ]; then return 0; fi
  if command -v mise >/dev/null 2>&1; then
    local dir
    dir="$(mise where zig@0.16.0 2>/dev/null || mise where zig 2>/dev/null || true)"
    if [ -n "$dir" ] && [ -x "$dir/zig" ]; then ZIG="$dir/zig"; return 0; fi
  fi
  if command -v zig >/dev/null 2>&1; then
    # Verify shim actually executes before trusting it.
    if zig version >/dev/null 2>&1; then
      ZIG="$(command -v zig)"
      return 0
    fi
  fi
  return 1
}
ZIG=""
resolve_zig || true

# Android NDK discovery (mirrors scripts/build-mobile-libs.sh).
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
    NDK_MISSING="$ndk_dir does not exist (set ANDROID_NDK_HOME or ANDROID_HOME)"
    return 1
  fi
  for name in $(ls -1 "$ndk_dir" 2>/dev/null | sort -V); do
    [ -f "$ndk_dir/$name/source.properties" ] && best="$ndk_dir/$name"
  done
  if [ -z "$best" ]; then
    NDK_MISSING="no NDK under $ndk_dir"
    return 1
  fi
  NDK_PATH="$best"
}
find_ndk || true

# Apple SDK discovery (macOS xcrun OR Linux swift-sdk darwin.artifactbundle).
APPLE_BUNDLE=""
for candidate in \
  "${TSNET_APPLE_SDK:-}" \
  "${GHOSTTY_APPLE_SDK:-}" \
  "${EXACT_APPLE_SDK:-}" \
  "$HOME/.swiftpm/swift-sdks/darwin.artifactbundle"; do
  if [ -n "$candidate" ] && [ -e "$candidate" ]; then
    APPLE_BUNDLE="$candidate"
    break
  fi
done

sdk_from_root() {
  local root="$1" platform="$2" candidate newest
  if [ -z "$root" ]; then return 1; fi
  for candidate in \
    "$root/Developer/Platforms/$platform.platform/Developer/SDKs/$platform.sdk" \
    "$root/Platforms/$platform.platform/Developer/SDKs/$platform.sdk"; do
    if [ -d "$candidate" ]; then printf '%s\n' "$candidate"; return 0; fi
  done
  newest="$(ls -1d "$root/Developer/Platforms/$platform.platform/Developer/SDKs/"*.sdk 2>/dev/null | sort -V | tail -1 || true)"
  [ -n "$newest" ] && { printf '%s\n' "$newest"; return 0; }
  return 1
}

IOS_SDK=""
IOS_SIM_SDK=""
MACOS_SDK=""
APPLE_TOOLSET_BIN=""
if [ "$(uname -s)" = "Darwin" ] && command -v xcrun >/dev/null 2>&1; then
  IOS_SDK="$(xcrun --sdk iphoneos --show-sdk-path 2>/dev/null || true)"
  IOS_SIM_SDK="$(xcrun --sdk iphonesimulator --show-sdk-path 2>/dev/null || true)"
  MACOS_SDK="$(xcrun --sdk macosx --show-sdk-path 2>/dev/null || true)"
elif [ -n "$APPLE_BUNDLE" ]; then
  IOS_SDK="$(sdk_from_root "$APPLE_BUNDLE" iPhoneOS || true)"
  IOS_SIM_SDK="$(sdk_from_root "$APPLE_BUNDLE" iPhoneSimulator || true)"
  MACOS_SDK="$(sdk_from_root "$APPLE_BUNDLE" MacOSX || true)"
  if [ -d "$APPLE_BUNDLE/toolset/bin" ]; then
    APPLE_TOOLSET_BIN="$APPLE_BUNDLE/toolset/bin"
  fi
fi

# Helper: write a tiny compiler wrapper in WORK_DIR/cc/<name> so Go's cgo
# sees a single executable path without tripping CGO_LDFLAGS allowlists.
write_wrapper() {
  local path="$1" body="$2"
  mkdir -p "$(dirname "$path")"
  printf '#!/usr/bin/env bash\nset -euo pipefail\n%s\n' "$body" >"$path"
  chmod +x "$path"
}

# -------------------------------------------------------------------- verify --

verify_output() {
  local target="$1" out="$2" archive desc want_file want_platform dir f platform n=0 bad=0
  if [ "$target" = "windows-x86_64" ]; then
    local dll="$out/bin/regina_tsnet.dll"
    [ -f "$dll" ] || { echo "  FAIL: $dll missing"; return 1; }
    desc="$(file -b "$dll")"
    case "$desc" in
      *"PE32+ executable"*"DLL"*"x86-64"*)
        echo "  dll: $desc ($(stat -c%s "$dll" 2>/dev/null || stat -f%z "$dll") bytes)"
        return 0
        ;;
      *)
        echo "  FAIL: $dll is '$desc', expected PE32+ x86-64 DLL"
        return 1
        ;;
    esac
  fi

  if [ "$target" = "android-arm64" ] || [ "$target" = "android-x86_64" ]; then
    local so="$out/lib/libregina_tsnet.so"
    [ -f "$so" ] || { echo "  FAIL: $so missing"; return 1; }
    desc="$(file -b "$so")"
    local want_arch="ARM aarch64"
    [ "$target" = "android-x86_64" ] && want_arch="x86-64"
    case "$desc" in
      *"ELF 64-bit LSB shared object"*"$want_arch"*)
        local sz
        sz="$(stat -c%s "$so" 2>/dev/null || stat -f%z "$so")"
        echo "  shared: $desc ($sz bytes)"
        if command -v readelf >/dev/null 2>&1; then
          local bad_align
          bad_align="$(readelf -lW "$so" | awk '$1 == "LOAD" && strtonum($NF) < 16384 { print $NF }')"
          if [ -n "$bad_align" ]; then
            echo "  FAIL: $so has LOAD segment alignment < 16384 ($bad_align)"
            return 1
          fi
          echo "  align:  16KB LOAD segment alignment verified"
        fi
        return 0
        ;;
      *)
        echo "  FAIL: $so is '$desc', expected ELF 64-bit LSB shared object ($want_arch)"
        return 1
        ;;
    esac
  fi

  archive="$out/lib/libregina_tsnet.a"
  [ -f "$archive" ] || { echo "  FAIL: $archive missing"; return 1; }
  [ -n "$AR_TOOL" ] || { echo "  FAIL: no llvm-ar/ar available to inspect $archive"; return 1; }

  case "$target" in
    linux-x86_64)   want_file="ELF 64-bit LSB relocatable, x86-64" ;;
    android-arm64)  want_file="ELF 64-bit LSB relocatable, ARM aarch64" ;;
    android-x86_64) want_file="ELF 64-bit LSB relocatable, x86-64" ;;
    ios-arm64)      want_file="Mach-O 64-bit arm64 object"; want_platform="ios" ;;
    ios-sim-arm64)  want_file="Mach-O 64-bit arm64 object"; want_platform="iossimulator" ;;
    macos-arm64)    want_file="Mach-O 64-bit arm64 object"; want_platform="macos" ;;
    macos-x86_64)   want_file="Mach-O 64-bit x86_64 object"; want_platform="macos" ;;
  esac

  mkdir -p "$WORK_DIR"
  dir="$(mktemp -d "$WORK_DIR/verify.XXXXXX")"
  (cd "$dir" && "$AR_TOOL" x "$archive" && chmod -R u+rw .) || { rm -rf -- "$dir"; echo "  FAIL: cannot extract $archive"; return 1; }

  for f in "$dir"/*.o "$dir"/*.syso; do
    [ -f "$f" ] || continue
    n=$((n + 1))
    desc="$(file -b "$f")"
    apple_file=""
    case "$want_file" in
      "Mach-O 64-bit "*" object") apple_file="${want_file#Mach-O 64-bit }"; apple_file="Mach-O 64-bit object ${apple_file% object}" ;;
    esac
    case "$desc" in
      "$want_file"*) ;;
      *)
        if [ -z "$apple_file" ] || [ "${desc#"$apple_file"}" = "$desc" ]; then
          echo "  FAIL: member $(basename "$f") is '$desc', expected '$want_file'"
          bad=1
          continue
        fi
        ;;
    esac
    if [ -n "${want_platform:-}" ] && [ -n "$OBJDUMP_TOOL" ]; then
      platform="$("$OBJDUMP_TOOL" --macho --private-headers "$f" 2>/dev/null | awk '/cmd LC_BUILD_VERSION/ { b = 1 } b && $1 == "platform" { print $2; exit }')"
      if [ -n "$platform" ] && [ "$platform" != "$want_platform" ]; then
        echo "  FAIL: member $(basename "$f") targets platform '$platform', expected '$want_platform'"
        bad=1
      fi
    fi
  done
  rm -rf -- "$dir"

  [ "$n" -gt 0 ] || { echo "  FAIL: $archive has no object members"; return 1; }
  local sz
  sz="$(stat -c%s "$archive" 2>/dev/null || stat -f%z "$archive")"
  echo "  archive: $n objects, '$want_file'${want_platform:+, platform $want_platform} ($sz bytes)"
  [ "$bad" = 0 ]
}

# --------------------------------------------------------------------- build --

if [ "$VERIFY_ONLY" = 1 ]; then
  failed=0
  for t in "${REQUESTED[@]}"; do
    note "verifying $t"
    if ! verify_output "$t" "$OUT_DIR/$t"; then
      failed=1
      continue
    fi
    # Check staleness against Go bridge sources and module manifests.
    art="$OUT_DIR/$t/lib/libregina_tsnet.a"
    case "$t" in
      android-*) art="$OUT_DIR/$t/lib/libregina_tsnet.so" ;;
      windows-*) art="$OUT_DIR/$t/bin/regina_tsnet.dll" ;;
    esac
    for src in "$GO_SRC"/*.go "$GO_SRC/go.mod" "$GO_SRC/go.sum"; do
      [ -f "$src" ] || continue
      if [ "$src" -nt "$art" ]; then
        echo "  STALE: $src is newer than $art"
        failed=1
        break
      fi
    done
  done
  exit "$failed"
fi

[ "$DRY_RUN" = 1 ] || mkdir -p "$OUT_DIR" "$WORK_DIR"

echo "go:        $GO_VERSION"
echo "source:    $GO_SRC"
echo "output:    $OUT_DIR"
[ -n "$NDK_PATH" ] && echo "ndk:       $NDK_PATH" || echo "ndk:       none ($NDK_MISSING)"
[ -n "$APPLE_BUNDLE" ] && echo "apple sdk: $APPLE_BUNDLE" || echo "apple sdk: $([ "$(uname -s)" = Darwin ] && echo xcrun || echo none)"
[ -n "$ZIG" ] && echo "zig:       $ZIG" || echo "zig:       none"
echo

BUILT=()
BLOCKED=()
FAILED=()

build_target() {
  local t="$1"
  local out="$OUT_DIR/$t"
  local goos="" goarch="" buildmode="c-archive" out_file="" cc="" cxx="" ar=""
  local cgo_cflags="" cgo_ldflags=""

  case "$t" in
    linux-x86_64)
      goos="linux"; goarch="amd64"
      out_file="$out/lib/libregina_tsnet.a"
      if [ "$(uname -s):$(uname -m)" = "Linux:x86_64" ]; then
        cc="${CC:-$(command -v gcc || command -v clang || true)}"
        [ -n "$cc" ] || { BLOCKED+=("$t: no C compiler found"); return 0; }
      elif [ -n "$ZIG" ]; then
        cc="$WORK_DIR/cc/linux-x86_64-cc"
        write_wrapper "$cc" "exec $(printf '%q' "$ZIG") cc -target x86_64-linux-gnu \"\$@\""
      else
        BLOCKED+=("$t: cross-compiling linux-x86_64 from $(uname -s)/$(uname -m) requires zig")
        return 0
      fi
      ar="${AR_TOOL:-ar}"
      cgo_cflags="-O2"
      ;;

    android-arm64|android-x86_64)
      [ -n "$NDK_PATH" ] || { BLOCKED+=("$t: Android NDK not found ($NDK_MISSING)"); return 0; }
      local host_tag="linux-x86_64"
      [ "$(uname -s)" = "Darwin" ] && host_tag="darwin-x86_64"
      local ndk_bin="$NDK_PATH/toolchains/llvm/prebuilt/$host_tag/bin"
      # Go only supports -buildmode=c-shared (not c-archive) for GOOS=android;
      # GOOS=android is required so Go uses Bionic TLS (TLS_SLOT_APP) and
      # tailscale's Android netmon/CA-cert paths.
      goos="android"; buildmode="c-shared"
      if [ "$t" = "android-arm64" ]; then
        goarch="arm64"
        cc="$ndk_bin/aarch64-linux-android${ANDROID_API}-clang"
        cxx="$ndk_bin/aarch64-linux-android${ANDROID_API}-clang++"
      else
        goarch="amd64"
        cc="$ndk_bin/x86_64-linux-android${ANDROID_API}-clang"
        cxx="$ndk_bin/x86_64-linux-android${ANDROID_API}-clang++"
      fi
      [ -x "$cc" ] || { BLOCKED+=("$t: NDK compiler not found at $cc"); return 0; }
      ar="$ndk_bin/llvm-ar"
      [ -x "$ar" ] || ar="${AR_TOOL:-ar}"
      out_file="$out/lib/libregina_tsnet.so"
      cgo_cflags="-O2 -fPIC"
      cgo_ldflags="-Wl,-z,max-page-size=16384 -Wl,-soname,libregina_tsnet.so"
      ;;

    ios-arm64|ios-sim-arm64)
      goos="ios"; goarch="arm64"
      out_file="$out/lib/libregina_tsnet.a"
      local sdk="" triple=""
      if [ "$t" = "ios-arm64" ]; then
        sdk="$IOS_SDK"
        triple="arm64-apple-ios${IOS_MIN_VERSION}"
      else
        sdk="$IOS_SIM_SDK"
        triple="arm64-apple-ios${IOS_MIN_VERSION}-simulator"
      fi
      [ -n "$sdk" ] || { BLOCKED+=("$t: Apple iOS SDK not found (set TSNET_APPLE_SDK or install darwin.artifactbundle)"); return 0; }
      cc="$WORK_DIR/cc/${t}-cc"
      if [ "$(uname -s)" = "Darwin" ]; then
        local xc_clang
        xc_clang="$(xcrun --sdk "$([ "$t" = ios-arm64 ] && echo iphoneos || echo iphonesimulator)" --find clang)"
        write_wrapper "$cc" "exec $(printf '%q' "$xc_clang") -target $(printf '%q' "$triple") -isysroot $(printf '%q' "$sdk") \"\$@\""
      else
        [ -n "$CLANG_TOOL" ] || { BLOCKED+=("$t: clang not found"); return 0; }
        [ -n "$APPLE_TOOLSET_BIN" ] || { BLOCKED+=("$t: ld64.lld toolset/bin not found in $APPLE_BUNDLE"); return 0; }
        write_wrapper "$cc" "exec $(printf '%q' "$CLANG_TOOL") -Qunused-arguments --target=$(printf '%q' "$triple") -isysroot $(printf '%q' "$sdk") -B$(printf '%q' "$APPLE_TOOLSET_BIN") -fuse-ld=lld \"\$@\""
      fi
      ar="${AR_TOOL:-ar}"
      cgo_cflags="-O2"
      ;;

    macos-arm64|macos-x86_64)
      goos="darwin"
      local triple=""
      if [ "$t" = "macos-arm64" ]; then
        goarch="arm64"
        triple="arm64-apple-macos${MACOS_MIN_VERSION}"
      else
        goarch="amd64"
        triple="x86_64-apple-macos${MACOS_MIN_VERSION}"
      fi
      out_file="$out/lib/libregina_tsnet.a"
      [ -n "$MACOS_SDK" ] || { BLOCKED+=("$t: Apple macOS SDK not found (set TSNET_APPLE_SDK or install darwin.artifactbundle)"); return 0; }
      cc="$WORK_DIR/cc/${t}-cc"
      if [ "$(uname -s)" = "Darwin" ]; then
        local xc_clang
        xc_clang="$(xcrun --sdk macosx --find clang)"
        write_wrapper "$cc" "exec $(printf '%q' "$xc_clang") -target $(printf '%q' "$triple") -isysroot $(printf '%q' "$MACOS_SDK") \"\$@\""
      else
        [ -n "$CLANG_TOOL" ] || { BLOCKED+=("$t: clang not found"); return 0; }
        [ -n "$APPLE_TOOLSET_BIN" ] || { BLOCKED+=("$t: ld64.lld toolset/bin not found in $APPLE_BUNDLE"); return 0; }
        write_wrapper "$cc" "exec $(printf '%q' "$CLANG_TOOL") -Qunused-arguments --target=$(printf '%q' "$triple") -isysroot $(printf '%q' "$MACOS_SDK") -B$(printf '%q' "$APPLE_TOOLSET_BIN") -fuse-ld=lld \"\$@\""
      fi
      ar="${AR_TOOL:-ar}"
      cgo_cflags="-O2"
      ;;

    windows-x86_64)
      goos="windows"; goarch="amd64"; buildmode="c-shared"
      out_file="$out/bin/regina_tsnet.dll"
      case "$(uname -s)" in
        MINGW*|MSYS*|CYGWIN*)
          # Native Windows Go (go.exe) under Git Bash expects Windows paths and
          # cannot execute POSIX #!/usr/bin/env bash wrappers directly.
          if command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
            cc="$(cygpath -w "$(command -v x86_64-w64-mingw32-gcc)")"
            if command -v x86_64-w64-mingw32-g++ >/dev/null 2>&1; then
              cxx="$(cygpath -w "$(command -v x86_64-w64-mingw32-g++)")"
            fi
          elif command -v gcc >/dev/null 2>&1; then
            cc="$(cygpath -w "$(command -v gcc)")"
            if command -v g++ >/dev/null 2>&1; then
              cxx="$(cygpath -w "$(command -v g++)")"
            fi
          elif [ -n "$ZIG" ]; then
            local win_zig
            win_zig="$(cygpath -w "$ZIG")"
            mkdir -p "$WORK_DIR/cc"
            local cc_cmd="$WORK_DIR/cc/windows-x86_64-cc.cmd"
            local cxx_cmd="$WORK_DIR/cc/windows-x86_64-cxx.cmd"
            printf '@echo off\r\n"%s" cc -target x86_64-windows-gnu %%*\r\n' "$win_zig" >"$cc_cmd"
            printf '@echo off\r\n"%s" c++ -target x86_64-windows-gnu %%*\r\n' "$win_zig" >"$cxx_cmd"
            cc="$(cygpath -w "$cc_cmd")"
            cxx="$(cygpath -w "$cxx_cmd")"
          else
            BLOCKED+=("$t: neither x86_64-w64-mingw32-gcc, gcc, nor zig found")
            return 0
          fi
          ;;
        *)
          if command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
            cc="$(command -v x86_64-w64-mingw32-gcc)"
            cxx="$(command -v x86_64-w64-mingw32-g++ || true)"
          elif [ -n "$ZIG" ]; then
            cc="$WORK_DIR/cc/windows-x86_64-cc"
            cxx="$WORK_DIR/cc/windows-x86_64-cxx"
            write_wrapper "$cc" "exec $(printf '%q' "$ZIG") cc -target x86_64-windows-gnu \"\$@\""
            write_wrapper "$cxx" "exec $(printf '%q' "$ZIG") c++ -target x86_64-windows-gnu \"\$@\""
          else
            BLOCKED+=("$t: neither x86_64-w64-mingw32-gcc nor zig found")
            return 0
          fi
          ;;
      esac
      cgo_cflags="-O2"
      ;;
  esac

  note "$t -> GOOS=$goos GOARCH=$goarch buildmode=$buildmode"

  local env_args=(
    "CGO_ENABLED=1"
    "GOOS=$goos"
    "GOARCH=$goarch"
    "CC=$cc"
    "CGO_CFLAGS=$cgo_cflags"
  )
  [ -n "$cxx" ] && env_args+=("CXX=$cxx")
  [ -n "$ar" ] && env_args+=("AR=$ar")
  [ -n "$cgo_ldflags" ] && env_args+=("CGO_LDFLAGS=$cgo_ldflags")

  local go_out_file="$out_file"
  case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*)
      if command -v cygpath >/dev/null 2>&1; then
        go_out_file="$(cygpath -w "$out_file")"
      fi
      ;;
  esac

  local go_cmd=(
    go build
    -trimpath
    "-tags=$TSNET_BUILD_TAGS"
    "-buildmode=$buildmode"
    "-ldflags=-s -w"
    -o "$go_out_file"
    .
  )

  if [ "$DRY_RUN" = 1 ]; then
    printf '  dry-run: (cd %s && env' "$GO_SRC"
    printf ' %q' "${env_args[@]}" "${go_cmd[@]}"
    printf ')\n'
    BUILT+=("$t")
    return 0
  fi

  mkdir -p "$(dirname "$out_file")" "$out/include"
  # Remove only prior tsnet outputs so libghostty-vt in the same target dir stays untouched.
  rm -f "$out/lib/libregina_tsnet.a" "$out/lib/libregina_tsnet.so" "$out/lib/libregina_tsnet.h" \
        "$out/bin/regina_tsnet.dll" "$out/bin/regina_tsnet.h" \
        "$out/include/regina_tsnet.h"

  if ! ( cd "$GO_SRC" && env "${env_args[@]}" "${go_cmd[@]}" ); then
    FAILED+=("$t: go build failed")
    return 0
  fi

  # Move the generated cgo header into include/regina_tsnet.h cleanly.
  local gen_hdr="${out_file%.*}.h"
  if [ -f "$gen_hdr" ]; then
    mv -f "$gen_hdr" "$out/include/regina_tsnet.h"
  fi

  if ! verify_output "$t" "$out"; then
    FAILED+=("$t: verification failed")
    return 0
  fi

  {
    echo "target:     $t"
    echo "goos:       $goos"
    echo "goarch:     $goarch"
    echo "buildmode:  $buildmode"
    echo "go:         $GO_VERSION"
    echo "tags:       $TSNET_BUILD_TAGS"
    echo "artifact:   $(basename "$out_file")"
    echo "sha256:     $(sha256sum "$out_file" | cut -d' ' -f1)"
    echo "size_bytes: $(stat -c%s "$out_file" 2>/dev/null || stat -f%z "$out_file")"
    echo "built:      $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  } >"$out/TSNET_BUILDINFO.txt"

  BUILT+=("$t")
}

for t in "${REQUESTED[@]}"; do
  build_target "$t"
done

echo
echo "== summary =="
for t in "${BUILT[@]}"; do
  if [ "$DRY_RUN" = 1 ]; then echo "  would build $t"; else echo "  built   $t"; fi
done
for b in "${BLOCKED[@]}"; do echo "  BLOCKED $b"; done
for f in "${FAILED[@]}"; do echo "  FAILED  $f"; done

if [ "${#FAILED[@]}" -gt 0 ]; then exit 1; fi
if [ "$STRICT" = 1 ] && [ "${#BLOCKED[@]}" -gt 0 ]; then exit 1; fi
exit 0
