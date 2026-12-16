#!/usr/bin/env bash
# Builds all Regina release artifacts locally on vm-ft (core static musl
# tarball, the Windows core zip and setup exe cross-built by
# scripts/windows/build.sh, their install.sh / install.ps1 / regina-core.json,
# Exact desktop app tarball, and Arch .pkg.tar.zst packages), uploads them
# to the GitHub Release for <tag>, and optionally triggers the publishing-only
# GitHub Actions workflow (`release.yml`) to write SHA256SUMS.txt, release
# notes, and publish the 4 AUR packages.
#
# Usage:
#   scripts/build-release-local.sh v0.1.25 [--upload] [--publish] [--package-only] [--linux-only]
#
# Under safewrap: the cargo builds run fine (set ZIG to the Zig 0.16.0 binary),
# but makepkg cannot (safewrap hides /etc/makepkg.conf) and neither can docker,
# so the script stops after the tarballs with a clear error. Then run it again
# OUTSIDE safewrap with --package-only, which reuses the tarballs in dist/<tag>/
# and only builds the Arch packages, uploads and publishes:
#   safewrap env ZIG="$(mise where zig@0.16.0)/zig" scripts/build-release-local.sh v0.1.25
#   scripts/build-release-local.sh v0.1.25 --package-only --publish
#
# The draft release is pinned to this checkout's HEAD (--target), so a later
# merge to main cannot move the tag.
set -euo pipefail

if [ "$#" -lt 1 ]; then
  echo "usage: $0 <tag> [--upload] [--publish]" >&2
  exit 2
fi

TAG="$1"
shift
UPLOAD=0
PUBLISH=0
PACKAGE_ONLY=0
LINUX_ONLY=0
for arg in "$@"; do
  case "$arg" in
    --upload) UPLOAD=1 ;;
    --publish) UPLOAD=1; PUBLISH=1 ;;
    --package-only) PACKAGE_ONLY=1 ;;
    --linux-only) LINUX_ONLY=1 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(printf '%s' "${TAG#v}" | tr '-' '_')"
OUT_DIR="${ROOT}/dist/${TAG}"
mkdir -p "$OUT_DIR"

# The version is written in several files (scripts/bump-version.sh sets them
# all): the core and the packages must all say this tag.
check_versions() {
  local want="${TAG#v}" bad=0 got f
  for f in server/Cargo.toml; do
    got="$(sed -n 's/^version = "\(.*\)"$/\1/p' "${ROOT}/${f}" | head -1)"
    [ "$got" = "$want" ] || { echo "${f} says ${got}, not ${want}" >&2; bad=1; }
  done
  for f in packaging/arch/regina-core/PKGBUILD packaging/arch/regina-app/PKGBUILD; do
    got="$(sed -n 's/^pkgver=//p' "${ROOT}/${f}")"
    [ "$got" = "$VERSION" ] || { echo "${f} says pkgver=${got}, not ${VERSION}" >&2; bad=1; }
  done
  [ "$bad" = 0 ] || { echo "error: run scripts/bump-version.sh ${want} first" >&2; exit 1; }
}
check_versions

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE" 2>/dev/null || true' EXIT

# Tools default TMPDIR to /var/tmp, which does not exist inside safewrap.
# Fall back to our own stage dir.
if [ -z "${TMPDIR:-}" ] && ! { [ -d /var/tmp ] && [ -w /var/tmp ]; }; then
  export TMPDIR="$STAGE"
fi

# Builds the core tarball into OUT_DIR (skipped with --package-only).
# The core tarball: regina-core, the `rgn` link, the licence (and the
# third-party notices when the server tree carries them).
package_core() {
  local bin="$1" out="$2" stage
  stage="$(mktemp -d)"
  install -m755 "$bin" "${stage}/regina-core"
  ln -s regina-core "${stage}/rgn"
  cp "${ROOT}/LICENSE" "${stage}/LICENSE"
  local files=(regina-core rgn LICENSE)
  if [ -f "${ROOT}/server/THIRD-PARTY-NOTICES" ]; then
    cp "${ROOT}/server/THIRD-PARTY-NOTICES" "${stage}/THIRD-PARTY-NOTICES"
    files+=(THIRD-PARTY-NOTICES)
  fi
  tar -C "$stage" -czf "$out" "${files[@]}"
  rm -rf "$stage"
}

build_tarballs() {
# Resolve Zig 0.16.0 (needed by ghostty-vt; mise on vm-ft has
# no global zig shim default).
if [ -z "${ZIG:-}" ]; then
  if command -v mise >/dev/null 2>&1 && zig_dir="$(mise where zig@0.16.0 2>/dev/null)" && [ -x "${zig_dir}/zig" ]; then
    export ZIG="${zig_dir}/zig"
    export PATH="${zig_dir}:${PATH}"
  elif command -v mise >/dev/null 2>&1 && zig_dir="$(mise where zig@0.16.0 2>/dev/null)" && [ -x "${zig_dir}/bin/zig" ]; then
    export ZIG="${zig_dir}/bin/zig"
    export PATH="${zig_dir}/bin:${PATH}"
  elif command -v zig >/dev/null 2>&1 && zig version >/dev/null 2>&1; then
    export ZIG="$(command -v zig)"
  else
    echo "error: Zig 0.16.0 not found (install with 'mise install zig@0.16.0' or set ZIG)" >&2
    exit 1
  fi
fi

# Ensure the x86_64-unknown-linux-musl Rust target is installed.
if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed | grep -qx 'x86_64-unknown-linux-musl'; then
    echo "==> Installing Rust target x86_64-unknown-linux-musl"
    rustup target add x86_64-unknown-linux-musl
  fi
fi

# Pick a C compiler for x86_64-unknown-linux-musl (musl-gcc if installed,
# otherwise a thin wrapper around `zig cc -target x86_64-linux-musl`).
MUSL_CC="${CC_x86_64_unknown_linux_musl:-}"
if [ -z "$MUSL_CC" ]; then
  if command -v musl-gcc >/dev/null 2>&1; then
    MUSL_CC="musl-gcc"
  else
    MUSL_CC="${STAGE}/zig-musl-cc"
    cat > "$MUSL_CC" <<EOF
#!/usr/bin/env bash
args=()
for a in "\$@"; do
  case "\$a" in
    --target=*) ;;
    *) args+=("\$a") ;;
  esac
done
exec "${ZIG}" cc -target x86_64-linux-musl "\${args[@]}"
EOF
    chmod +x "$MUSL_CC"
  fi
fi

echo "==> Building static regina-core (${TAG}, x86_64-unknown-linux-musl, CC=${MUSL_CC})"
(
  cd "${ROOT}"
  CC_x86_64_unknown_linux_musl="$MUSL_CC" \
    RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C force-frame-pointers=yes" \
    cargo build --release --locked --target x86_64-unknown-linux-musl --manifest-path server/Cargo.toml -p regina
  bin="server/target/x86_64-unknown-linux-musl/release/regina-core"
  "$bin" --version
  file "$bin" | grep -q 'static' || { file "$bin"; echo "regina-core is not statically linked" >&2; exit 1; }
  package_core "$bin" "${OUT_DIR}/regina-core-linux-x86_64.tar.gz"
  # The CLI ships as a link beside regina-core.
  for name in rgn; do
    tar -tvzf "${OUT_DIR}/regina-core-linux-x86_64.tar.gz" "$name" | grep -q -- "-> regina-core" \
      || { echo "the core tarball has no $name -> regina-core link" >&2; exit 1; }
  done
)

if [ "$LINUX_ONLY" != 1 ]; then
  echo "==> Cross-building the Windows core (${TAG}, x86_64-pc-windows-gnu)"
  "${ROOT}/scripts/windows/build.sh" --out "$OUT_DIR"
fi

}

if [ "$PACKAGE_ONLY" = 1 ]; then
  required=(regina-core-linux-x86_64.tar.gz regina-exact-linux-x86_64.tar.gz)
  if [ "$LINUX_ONLY" != 1 ]; then
    required+=(regina-core-windows-x86_64.zip regina-core-windows-x86_64-setup.exe)
  fi
  for f in "${required[@]}"; do
    test -s "${OUT_DIR}/${f}" || { echo "error: --package-only needs ${OUT_DIR}/${f} (build it first)" >&2; exit 1; }
  done
  echo "==> --package-only: reusing tarballs in ${OUT_DIR}"
else
  build_tarballs
  test -s "${OUT_DIR}/regina-exact-linux-x86_64.tar.gz" || { echo "error: the desktop app is the Exact Linux tarball: build it with scripts/mobile/package-linux, copy it to ${OUT_DIR}/regina-exact-linux-x86_64.tar.gz, then rerun with --package-only" >&2; exit 1; }
fi
( cd "$OUT_DIR" && sha256sum regina-exact-linux-x86_64.tar.gz > regina-exact-linux-x86_64.tar.gz.sha256 )

# What the app's "install core" (install.sh, install.ps1) and `rgn update`
# (regina-core.json) download, written from the core archives above.
echo "==> Writing install.sh, install.ps1 and regina-core.json"
"${ROOT}/scripts/release-installers.sh" "$TAG" "$OUT_DIR"

echo "==> Building Arch packages (regina-core, regina-app)"
core_sha="$(sha256sum "${OUT_DIR}/regina-core-linux-x86_64.tar.gz" | awk '{print $1}')"
app_sha="$(sha256sum "${OUT_DIR}/regina-exact-linux-x86_64.tar.gz" | awk '{print $1}')"
desktop_sha="$(sha256sum "${ROOT}/packaging/arch/regina-app/regina.desktop" | awk '{print $1}')"

mkdir -p "${STAGE}/regina-core" "${STAGE}/regina-app"
cp "${ROOT}/packaging/arch/regina-core/PKGBUILD" "${STAGE}/regina-core/PKGBUILD"
cp "${OUT_DIR}/regina-core-linux-x86_64.tar.gz" "${STAGE}/regina-core/"
sed -i "s/^pkgver=.*/pkgver=${VERSION}/" "${STAGE}/regina-core/PKGBUILD"
sed -i "s/^sha256sums=.*/sha256sums=('${core_sha}')/" "${STAGE}/regina-core/PKGBUILD"

cp "${ROOT}/packaging/arch/regina-app/PKGBUILD" "${ROOT}/packaging/arch/regina-app/regina.desktop" "${STAGE}/regina-app/"
cp "${OUT_DIR}/regina-exact-linux-x86_64.tar.gz" "${STAGE}/regina-app/"
sed -i "s/^pkgver=.*/pkgver=${VERSION}/" "${STAGE}/regina-app/PKGBUILD"
sed -i "/^sha256sums=(/,/^)/c\\sha256sums=(\n  '${app_sha}'\n  '${desktop_sha}'\n)" "${STAGE}/regina-app/PKGBUILD"
grep -q "^  '${app_sha}'$" "${STAGE}/regina-app/PKGBUILD" || { echo "failed to replace sha256sums in regina-app PKGBUILD" >&2; exit 1; }

if command -v makepkg >/dev/null 2>&1 && [ -r /etc/makepkg.conf ]; then
  for pkg in regina-core regina-app; do
    (cd "${STAGE}/${pkg}" && makepkg -f --noconfirm --nodeps)
    cp "${STAGE}/${pkg}"/*.pkg.tar.zst "${OUT_DIR}/"
  done
elif ! docker info >/dev/null 2>&1; then
  echo "error: cannot build Arch packages here: makepkg needs /etc/makepkg.conf and docker is unavailable." >&2
  echo "Under safewrap this is expected: rerun outside safewrap with: $0 ${TAG} --package-only [--upload|--publish]" >&2
  exit 1
else
  docker run --rm \
    -e "HOST_UID=$(id -u)" \
    -e "HOST_GID=$(id -g)" \
    -v "${STAGE}:/work/stage" \
    -v "${OUT_DIR}:/work/out" \
    archlinux:latest \
    bash -euo pipefail -c '
      trap "chown -R \"\${HOST_UID}:\${HOST_GID}\" /work/stage /work/out" EXIT
      pacman -Syu --noconfirm base-devel zstd
      useradd -m builder
      chown -R builder:builder /work/stage /work/out
      for pkg in regina-core regina-app; do
        su - builder -c "cd /work/stage/${pkg} && makepkg -f --noconfirm --nodeps"
        cp /work/stage/${pkg}/*.pkg.tar.zst /work/out/
      done
    '
fi

echo "==> Built assets in ${OUT_DIR}:"
ls -lh "${OUT_DIR}"

if [ "$UPLOAD" = 1 ]; then
  echo "==> Uploading assets to GitHub Release ${TAG}"
  assets=(
    "${OUT_DIR}/regina-core-linux-x86_64.tar.gz"
    "${OUT_DIR}/install.sh"
    "${OUT_DIR}/install.ps1"
    "${OUT_DIR}/regina-core.json"
    "${OUT_DIR}/regina-exact-linux-x86_64.tar.gz"
    "${OUT_DIR}/regina-exact-linux-x86_64.tar.gz.sha256"
    "${OUT_DIR}/regina-core-${VERSION}-1-x86_64.pkg.tar.zst"
    "${OUT_DIR}/regina-app-${VERSION}-1-x86_64.pkg.tar.zst"
  )
  if [ -s "${OUT_DIR}/regina-exact-linux-x86_64-debug.tar.gz" ]; then
    assets+=("${OUT_DIR}/regina-exact-linux-x86_64-debug.tar.gz")
  fi
  if [ "$LINUX_ONLY" != 1 ]; then
    assets+=(
      "${OUT_DIR}/regina-core-windows-x86_64.zip"
      "${OUT_DIR}/regina-core-windows-x86_64-setup.exe"
    )
  fi
  (
    cd "$ROOT"
    export GH_REPO="${GH_REPO:-patcito/regina}"
    if gh release view "$TAG" >/dev/null 2>&1; then
      gh release upload "$TAG" "${assets[@]}" --clobber
    else
      gh release create "$TAG" "${assets[@]}" --draft --target "$(git rev-parse HEAD)" --title "Regina ${TAG}" --notes "Built on vm-ft; pending release.yml publish."
    fi
  )
fi

if [ "$PUBLISH" = 1 ]; then
  echo "==> Triggering publishing-only release.yml for ${TAG}"
  (cd "$ROOT" && GH_REPO="${GH_REPO:-patcito/regina}" gh workflow run release.yml -f tag="$TAG" -f publish_aur=true)
fi
