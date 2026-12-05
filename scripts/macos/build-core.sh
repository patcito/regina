#!/usr/bin/env bash
# Builds regina-core for macOS on a Mac and packages it the way the Linux
# release does (scripts/build-release-local.sh, package_core):
#
#   dist/macos/regina-core-macos-aarch64.tar.gz   Apple silicon
#   dist/macos/regina-core-macos-x86_64.tar.gz    Intel Macs (cross-built on Apple silicon)
#
# each holding regina-core, the `rgn -> regina-core` link, LICENSE and
# THIRD-PARTY-NOTICES. The binaries are signed ad hoc (`codesign -s -`): there
# is no Developer ID and no notarization, so a quarantined download needs
# `xattr -d com.apple.quarantine`; install.sh downloads with curl, which sets
# no quarantine, so its install runs as is.
#
# Usage: scripts/macos/build-core.sh [--out DIR] [--arch aarch64|x86_64]...
# Needs: Xcode's command line tools, rustup with the apple-darwin targets
# (added here when missing), Zig 0.16 on PATH or in ZIG (libghostty-vt), and
# shared/vendor/ghostty checked out.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${ROOT}/dist/macos"
ARCHES=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --out) OUT=$2; shift 2 ;;
    --arch) ARCHES+=("$2"); shift 2 ;;
    *) echo "usage: $0 [--out DIR] [--arch aarch64|x86_64]..." >&2; exit 2 ;;
  esac
done
[ "${#ARCHES[@]}" -gt 0 ] || ARCHES=(aarch64 x86_64)
[ "$(uname -s)" = Darwin ] || { echo "$0: build macOS binaries on a Mac" >&2; exit 2; }
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

for arch in "${ARCHES[@]}"; do
  case "$arch" in aarch64 | x86_64) ;; *) echo "$0: unknown arch $arch" >&2; exit 2 ;; esac
  target="${arch}-apple-darwin"
  rustup target list --installed | grep -qx "$target" || rustup target add "$target"
  echo "==> Building regina-core ($target)"
  cargo build --release --locked --target "$target" --manifest-path "${ROOT}/server/Cargo.toml" -p regina
  bin="${ROOT}/server/target/${target}/release/regina-core"
  file "$bin" | grep -q "Mach-O 64-bit executable ${arch/aarch64/arm64}" || { echo "$0: $bin is not a ${arch} Mach-O executable: $(file -b "$bin")" >&2; exit 1; }

  stage="$(mktemp -d)"
  install -m755 "$bin" "${stage}/regina-core"
  codesign --force --sign - "${stage}/regina-core"
  ln -s regina-core "${stage}/rgn"
  cp "${ROOT}/LICENSE" "${ROOT}/server/THIRD-PARTY-NOTICES" "${stage}/"
  out="${OUT}/regina-core-macos-${arch}.tar.gz"
  tar -C "$stage" -czf "$out" regina-core rgn LICENSE THIRD-PARTY-NOTICES
  rm -rf "$stage"
  echo "==> ${out} ($(wc -c <"$out" | tr -d ' ') bytes)"
done
