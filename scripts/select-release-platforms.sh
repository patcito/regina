#!/usr/bin/env bash
# Selects which release platforms to build and publish for a commit/range.
#
# Supports:
#   1. Explicit commit-message overrides:
#        [release:linux]
#        [release:aur]              (implies linux + aur)
#        [release:macos]
#        [release:windows]
#        [release:desktop]          (linux + aur + macos + windows)
#        [release:all]              (linux + aur + macos + windows)
#        [release:none]             (skip release)
#        [release:macos,windows]    (comma-separated combinations)
#   2. Automatic path-based classification over changed files since the
#      previous v<major>.<minor>.* tag (or HEAD~1..HEAD when none exists).
#
# Output (key=value lines suitable for $GITHUB_OUTPUT):
#   should_release=true|false
#   build_linux=true|false
#   publish_aur=true|false
#   build_macos=true|false
#   build_windows=true|false
#   reason=<summary>
#
# Usage:
#   scripts/select-release-platforms.sh [--repo DIR] [--base REF] [--head REF]
#                                       [--message TEXT] [--files FILE1,FILE2,...]
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
BASE_REF=""
HEAD_REF="HEAD"
MESSAGE=""
FILES_CSV=""
FILES_PROVIDED=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --repo) REPO="$2"; shift 2 ;;
    --base) BASE_REF="$2"; shift 2 ;;
    --head) HEAD_REF="$2"; shift 2 ;;
    --message) MESSAGE="$2"; shift 2 ;;
    --files) FILES_CSV="$2"; FILES_PROVIDED=1; shift 2 ;;
    *) echo "usage: $0 [--repo DIR] [--base REF] [--head REF] [--message TEXT] [--files CSV]" >&2; exit 2 ;;
  esac
done

build_linux=false
publish_aur=false
build_macos=false
build_windows=false
reason=""

emit() {
  local should=false
  if [ "$build_linux" = true ] || [ "$publish_aur" = true ] || [ "$build_macos" = true ] || [ "$build_windows" = true ]; then
    should=true
  fi
  printf 'should_release=%s\n' "$should"
  printf 'build_linux=%s\n' "$build_linux"
  printf 'publish_aur=%s\n' "$publish_aur"
  printf 'build_macos=%s\n' "$build_macos"
  printf 'build_windows=%s\n' "$build_windows"
  printf 'reason=%s\n' "$reason"
}

# Read commit message from HEAD if not passed explicitly.
if [ -z "$MESSAGE" ] && git -C "$REPO" rev-parse --verify "$HEAD_REF" >/dev/null 2>&1; then
  MESSAGE="$(git -C "$REPO" log -1 --format=%B "$HEAD_REF")"
fi

# 1. Explicit [skip release] / [release skip] check.
if printf '%s' "$MESSAGE" | grep -Eiq '\[(skip release|release skip)\]'; then
  reason="explicit [skip release] in commit message"
  emit
  exit 0
fi

# 2. Explicit [release:...] override in commit message.
override_raw="$(printf '%s' "$MESSAGE" | grep -Eoi '\[release:[a-z0-9_, -]+\]' | tail -n 1 || true)"
if [ -n "$override_raw" ]; then
  spec="${override_raw#[}"
  spec="${spec%]}"
  spec="${spec#*:}"
  spec="$(printf '%s' "$spec" | tr '[:upper:]' '[:lower:]' | tr -d ' ')"

  IFS=',' read -r -a tokens <<< "$spec"
  for tok in "${tokens[@]}"; do
    [ -n "$tok" ] || continue
    case "$tok" in
      none)
        build_linux=false
        publish_aur=false
        build_macos=false
        build_windows=false
        ;;
      linux)
        build_linux=true
        ;;
      aur)
        build_linux=true
        publish_aur=true
        ;;
      macos)
        build_macos=true
        ;;
      windows)
        build_windows=true
        ;;
      desktop|all)
        build_linux=true
        publish_aur=true
        build_macos=true
        build_windows=true
        ;;
      *)
        echo "error: unknown platform token '${tok}' in ${override_raw}" >&2
        exit 2
        ;;
    esac
  done
  reason="commit override ${override_raw}"
  emit
  exit 0
fi

# 3. Collect changed files.
files=()
if [ "$FILES_PROVIDED" = 1 ]; then
  if [ -n "$FILES_CSV" ]; then
    IFS=',' read -r -a files <<< "$FILES_CSV"
  fi
else
  if [ -z "$BASE_REF" ]; then
    # Find the most recent v<major>.<minor>.* tag reachable from HEAD_REF.
    cargo_ver="$(sed -n 's/^version = "\([0-9][0-9]*\.[0-9][0-9]*\)\.[0-9][0-9]*"$/\1/p' "${REPO}/server/Cargo.toml" 2>/dev/null | head -n 1 || true)"
    if [ -n "$cargo_ver" ]; then
      BASE_REF="$(git -C "$REPO" describe --tags --abbrev=0 --match "v${cargo_ver}.*" "$HEAD_REF" 2>/dev/null || true)"
    fi
    if [ -z "$BASE_REF" ] && git -C "$REPO" rev-parse --verify "${HEAD_REF}~1" >/dev/null 2>&1; then
      BASE_REF="${HEAD_REF}~1"
    fi
  fi

  if [ -n "$BASE_REF" ]; then
    while IFS= read -r f; do
      [ -n "$f" ] && files+=("$f")
    done < <(git -C "$REPO" diff --name-only "$BASE_REF" "$HEAD_REF")
  else
    while IFS= read -r f; do
      [ -n "$f" ] && files+=("$f")
    done < <(git -C "$REPO" diff-tree --no-commit-id --name-only -r "$HEAD_REF")
  fi
fi

if [ "${#files[@]}" -eq 0 ]; then
  reason="no changed files"
  emit
  exit 0
fi

# 4. Classify each changed path.
matched_linux=0
matched_aur=0
matched_macos=0
matched_windows=0
matched_mobile_only=0
matched_ignored=0

for path in "${files[@]}"; do
  [ -n "$path" ] || continue
  lower="$(printf '%s' "$path" | tr '[:upper:]' '[:lower:]')"

  # Ignored non-release paths (docs, website, markdown, CI tests/helpers)
  case "$path" in
    docs/*|website/*|verification/*|*.md|*/*.md|.github/workflows/*|scripts/check-website.py|scripts/test-auto-release.sh|scripts/next-release-version.sh|scripts/select-release-platforms.sh|scripts/play-publish.py|scripts/test-play-publish.py)
      matched_ignored=1
      continue
      ;;
  esac

  # Mobile-only paths (Android/iOS only; do not cut desktop/server releases)
  case "$lower" in
    mobile/patches/*ios*|mobile/patches/*android*|mobile/regina/assets/*|mobile/regina/tools/*|mobile/regina/gradle.lockfile|mobile/regina/gradle-verification.xml|scripts/gen-icons.sh|scripts/mobile/sign-ios|scripts/mobile/build-native|scripts/mobile/upload|scripts/mobile/upload-github-apk)
      matched_mobile_only=1
      continue
      ;;
  esac

  # macOS-only paths
  case "$lower" in
    scripts/macos/*|scripts/mobile/package-macos|packaging/macos/*|*macos*|*apple*|*.dmg|*entitlements*)
      build_macos=true
      matched_macos=1
      continue
      ;;
  esac

  # Windows-only paths
  case "$lower" in
    scripts/windows/*|packaging/windows/*|*windows*|*.msi|*.exe|*wix*|*.iss)
      build_windows=true
      matched_windows=1
      continue
      ;;
  esac

  # Linux / Arch / server-only paths
  case "$lower" in
    packaging/arch/*|scripts/mobile/package-linux|mobile/patches/exact/*linux*|scripts/build-release-local.sh|server/*)
      build_linux=true
      publish_aur=true
      matched_linux=1
      matched_aur=1
      continue
      ;;
  esac

  # Cross-platform shared / desktop UI / release plumbing -> all platforms
  case "$lower" in
    shared/*|mobile/regina/*|mobile/crates/*|mobile/exact_sdk_pin|mobile/patches/exact/*|packaging/install/*|scripts/release-installers.sh|scripts/build-mobile-libs.sh|scripts/mobile/fetch-exact|scripts/mobile/lib.sh)
      build_linux=true
      publish_aur=true
      build_macos=true
      build_windows=true
      matched_linux=1
      matched_aur=1
      matched_macos=1
      matched_windows=1
      continue
      ;;
  esac

  # Conservative default for unrecognized code paths: release all platforms
  build_linux=true
  publish_aur=true
  build_macos=true
  build_windows=true
  matched_linux=1
  matched_aur=1
  matched_macos=1
  matched_windows=1
done

parts=()
[ "$matched_linux" = 1 ] && parts+=("linux")
[ "$matched_aur" = 1 ] && parts+=("aur")
[ "$matched_macos" = 1 ] && parts+=("macos")
[ "$matched_windows" = 1 ] && parts+=("windows")

if [ "${#parts[@]}" -eq 0 ]; then
  if [ "$matched_mobile_only" = 1 ]; then
    reason="mobile-only changes (skipping desktop/server release)"
  elif [ "$matched_ignored" = 1 ]; then
    reason="docs/website/ci-only changes"
  else
    reason="no releasable changes"
  fi
else
  reason="paths matched: $(IFS=,; echo "${parts[*]}")"
fi

emit
