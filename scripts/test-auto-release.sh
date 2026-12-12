#!/usr/bin/env bash
# Lightweight unit tests for scripts/next-release-version.sh,
# scripts/select-release-platforms.sh, scripts/bump-version.sh,
# and the auto-release / release / desktop-builds workflows.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NEXT_SCRIPT="${ROOT}/scripts/next-release-version.sh"
SELECT_SCRIPT="${ROOT}/scripts/select-release-platforms.sh"
BUMP_SCRIPT="${ROOT}/scripts/bump-version.sh"
AUTO_WORKFLOW="${ROOT}/.github/workflows/auto-release.yml"
RELEASE_WORKFLOW="${ROOT}/.github/workflows/release.yml"
DESKTOP_WORKFLOW="${ROOT}/.github/workflows/desktop-builds.yml"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

pass=0
fail=0

assert_eq() {
  local name="$1" want="$2" got="$3"
  if [ "$want" = "$got" ]; then
    echo "ok   - ${name} (${got})"
    pass=$((pass + 1))
  else
    echo "FAIL - ${name}: want '${want}', got '${got}'" >&2
    fail=$((fail + 1))
  fi
}

assert_platforms() {
  local name="$1" want="$2"
  shift 2
  local out should l a m w got
  out="$("$SELECT_SCRIPT" "$@")"
  should="$(printf '%s\n' "$out" | sed -n 's/^should_release=//p')"
  l="$(printf '%s\n' "$out" | sed -n 's/^build_linux=//p')"
  a="$(printf '%s\n' "$out" | sed -n 's/^publish_aur=//p')"
  m="$(printf '%s\n' "$out" | sed -n 's/^build_macos=//p')"
  w="$(printf '%s\n' "$out" | sed -n 's/^build_windows=//p')"
  got="rel=${should},linux=${l},aur=${a},macos=${m},windows=${w}"
  assert_eq "$name" "$want" "$got"
}

make_fixture() {
  local dir="$1" cargo_ver="$2"
  shift 2
  mkdir -p "$dir/server" "$dir/packaging/arch/regina-core" "$dir/packaging/arch/regina-app"
  cat > "$dir/server/Cargo.toml" <<EOF
[workspace]
members = ["crates/*"]

[workspace.package]
version = "${cargo_ver}"
edition = "2024"
EOF
  cat > "$dir/server/Cargo.lock" <<EOF
[[package]]
name = "regina"
version = "${cargo_ver}"

[[package]]
name = "regina-core"
version = "${cargo_ver}"
EOF
  printf 'pkgname=regina-core\npkgver=%s\npkgrel=1\n' "$cargo_ver" > "$dir/packaging/arch/regina-core/PKGBUILD"
  printf 'pkgname=regina-app\npkgver=%s\npkgrel=1\n' "$cargo_ver" > "$dir/packaging/arch/regina-app/PKGBUILD"

  git -C "$dir" init -q
  git -C "$dir" config user.name "Test"
  git -C "$dir" config user.email "test@example.com"
  git -C "$dir" add -A
  git -C "$dir" commit -q -m "init"

  local tag
  for tag in "$@"; do
    git -C "$dir" tag "$tag"
  done
}

# --- next-release-version.sh tests ---
make_fixture "$TMP/t1" "0.1.55" "v0.1.54" "v0.1.55"
assert_eq "cargo == latest tag" "0.1.56" "$("$NEXT_SCRIPT" "$TMP/t1")"

make_fixture "$TMP/t2" "0.1.54" "v0.1.54" "v0.1.55"
assert_eq "tag ahead of cargo" "0.1.56" "$("$NEXT_SCRIPT" "$TMP/t2")"

make_fixture "$TMP/t3" "0.2.0" "v0.1.55"
assert_eq "cargo ahead of tag" "0.2.1" "$("$NEXT_SCRIPT" "$TMP/t3")"

make_fixture "$TMP/t4" "0.1.9" "v0.1.9" "v0.1.10" "v0.1.99" "v0.1.100"
assert_eq "numeric semver sort" "0.1.101" "$("$NEXT_SCRIPT" "$TMP/t4")"

make_fixture "$TMP/t5" "0.1.55" "v0.1.55" "v0.1.56-rc.1"
assert_eq "ignore prerelease tags" "0.1.56" "$("$NEXT_SCRIPT" "$TMP/t5")"

make_fixture "$TMP/t6" "0.1.0"
assert_eq "no tags yet" "0.1.1" "$("$NEXT_SCRIPT" "$TMP/t6")"

make_fixture "$TMP/t6b" "0.1.55" "v0.1.54" "v0.1.55" "v0.8.2" "v0.9.0"
assert_eq "ignore higher-minor legacy tags" "0.1.56" "$("$NEXT_SCRIPT" "$TMP/t6b")"

# --- bump-version.sh tests ---
cp -a "$TMP/t1" "$TMP/t7"
mkdir -p "$TMP/t7/scripts"
cp "$BUMP_SCRIPT" "$TMP/t7/scripts/bump-version.sh"
chmod +x "$TMP/t7/scripts/bump-version.sh"
"$TMP/t7/scripts/bump-version.sh" "0.1.56" >/dev/null
assert_eq "bump Cargo.toml" "0.1.56" "$(sed -n 's/^version = "\(.*\)"$/\1/p' "$TMP/t7/server/Cargo.toml" | head -n 1)"
assert_eq "bump regina-core PKGBUILD" "0.1.56" "$(sed -n 's/^pkgver=//p' "$TMP/t7/packaging/arch/regina-core/PKGBUILD")"
assert_eq "bump regina-app PKGBUILD" "0.1.56" "$(sed -n 's/^pkgver=//p' "$TMP/t7/packaging/arch/regina-app/PKGBUILD")"

# --- select-release-platforms.sh path tests ---
assert_platforms "linux/arch-only" \
  "rel=true,linux=true,aur=true,macos=false,windows=false" \
  --message "fix(arch): desktop entry" --files "packaging/arch/regina-app/regina.desktop,scripts/mobile/package-linux"

assert_platforms "linux-exact-patch-only" \
  "rel=true,linux=true,aur=true,macos=false,windows=false" \
  --message "fix(linux): shortcuts" --files "mobile/patches/exact/0005-linux-desktop-text-editing-shortcuts.patch"

assert_platforms "server-only" \
  "rel=true,linux=true,aur=true,macos=false,windows=false" \
  --message "fix(core): trust root config" --files "server/crates/regina-core/src/config.rs"

assert_platforms "macos-only" \
  "rel=true,linux=false,aur=false,macos=true,windows=false" \
  --message "fix(macos): smoke test" --files "scripts/macos/smoke-app.sh,packaging/macos/Regina.entitlements"

assert_platforms "windows-only" \
  "rel=true,linux=false,aur=false,macos=false,windows=true" \
  --message "fix(windows): installer" --files "scripts/windows/package-app.sh,packaging/windows/regina.iss"

assert_platforms "macos+windows-only" \
  "rel=true,linux=false,aur=false,macos=true,windows=true" \
  --message "fix(desktop): mac+win packaging" --files "scripts/macos/build-app.sh,scripts/windows/build-app.sh"

assert_platforms "mobile-only (#213 shape)" \
  "rel=false,linux=false,aur=false,macos=false,windows=false" \
  --message "fix(ios): strip alpha from icon" --files "mobile/patches/exact/0006-ios-opaque-app-icon.patch,mobile/regina/assets/icon.png,scripts/gen-icons.sh,mobile/regina/tools/check.py,mobile/regina/gradle.lockfile"

assert_platforms "docs+website+ci-only" \
  "rel=false,linux=false,aur=false,macos=false,windows=false" \
  --message "docs: update readme" --files "README.md,docs/guide.md,website/index.html,.github/workflows/auto-release.yml"

assert_platforms "shared-crate -> all platforms" \
  "rel=true,linux=true,aur=true,macos=true,windows=true" \
  --message "fix(vt): resize" --files "shared/ghostty-sys/src/lib.rs"

assert_platforms "shared desktop UI (app.contract) -> all platforms" \
  "rel=true,linux=true,aur=true,macos=true,windows=true" \
  --message "feat(ui): drag tabs" --files "mobile/regina/app.contract"

# --- select-release-platforms.sh explicit override tests ---
assert_platforms "override [release:linux]" \
  "rel=true,linux=true,aur=false,macos=false,windows=false" \
  --message "fix: linux tarball only [release:linux]" --files "mobile/regina/app.contract"

assert_platforms "override [release:aur]" \
  "rel=true,linux=true,aur=true,macos=false,windows=false" \
  --message "fix: aur pkg [release:aur]" --files "README.md"

assert_platforms "override [release:macos]" \
  "rel=true,linux=false,aur=false,macos=true,windows=false" \
  --message "fix: macos only [release:macos]" --files "mobile/regina/assets/icon.png"

assert_platforms "override [release:windows]" \
  "rel=true,linux=false,aur=false,macos=false,windows=true" \
  --message "fix: win only [release:windows]" --files "server/crates/regina-core/src/lib.rs"

assert_platforms "override [release:macos,windows]" \
  "rel=true,linux=false,aur=false,macos=true,windows=true" \
  --message "fix: desktop [release:macos,windows]" --files "server/crates/regina-core/src/lib.rs"

assert_platforms "override [release:all]" \
  "rel=true,linux=true,aur=true,macos=true,windows=true" \
  --message "chore: full cut [release:all]" --files "README.md"

assert_platforms "override [release:none]" \
  "rel=false,linux=false,aur=false,macos=false,windows=false" \
  --message "feat: wip [release:none]" --files "shared/ghostty-sys/src/lib.rs"

assert_platforms "override [skip release]" \
  "rel=false,linux=false,aur=false,macos=false,windows=false" \
  --message "chore: refactor [skip release]" --files "shared/ghostty-sys/src/lib.rs"

if "$SELECT_SCRIPT" --message "bad [release:bogus]" --files "README.md" >/dev/null 2>&1; then
  echo "FAIL - unknown release token should fail" >&2
  fail=$((fail + 1))
else
  echo "ok   - unknown release token rejected"
  pass=$((pass + 1))
fi

# --- git-range auto-detection test ---
cp -a "$TMP/t1" "$TMP/t_git"
mkdir -p "$TMP/t_git/scripts/macos"
echo "#!/bin/sh" > "$TMP/t_git/scripts/macos/test.sh"
git -C "$TMP/t_git" add -A
git -C "$TMP/t_git" commit -q -m "fix(macos): adjust helper"
assert_platforms "git-range detects macos-only since v0.1.55" \
  "rel=true,linux=false,aur=false,macos=true,windows=false" \
  --repo "$TMP/t_git" --head HEAD

# --- Validate all 3 workflows' YAML syntax and key safety invariants ---
python3 - "$AUTO_WORKFLOW" "$RELEASE_WORKFLOW" "$DESKTOP_WORKFLOW" <<'PY'
import sys, yaml

auto_p, rel_p, desk_p = sys.argv[1:4]

with open(auto_p) as f:
    auto = yaml.safe_load(f)
on_cfg = auto.get("on") or auto.get(True)
assert "push" in on_cfg and "main" in on_cfg["push"]["branches"]
wd_inputs = on_cfg["workflow_dispatch"]["inputs"]
for k in ("dry_run", "build_linux", "publish_aur", "build_macos", "build_windows"):
    assert k in wd_inputs, f"auto-release.yml missing workflow_dispatch input {k}"
perms = auto.get("permissions", {})
assert perms.get("contents") == "write" and perms.get("actions") == "write"
assert auto.get("concurrency", {}).get("cancel-in-progress") is False
job = auto["jobs"]["cut-release"]
cond = job.get("if", "")
assert "github-actions[bot]" in cond and "chore(release):" in cond and "[skip release]" in cond
steps_text = "\n".join(s.get("run", "") for s in job["steps"])
assert "select-release-platforms.sh" in steps_text
assert "git push --atomic" in steps_text
assert "gh workflow run release.yml" in steps_text
assert "-f build_macos=" in steps_text and "-f build_windows=" in steps_text

with open(rel_p) as f:
    rel = yaml.safe_load(f)
rel_inputs = (rel.get("on") or rel.get(True))["workflow_dispatch"]["inputs"]
for k in ("tag", "build_linux", "publish_aur", "build_macos", "build_windows", "desktop"):
    assert k in rel_inputs, f"release.yml missing input {k}"
rel_steps = "\n".join(s.get("run", "") for s in rel["jobs"]["publish-release"]["steps"])
assert "gh workflow run desktop-builds.yml" in rel_steps
assert "-f build_macos=" in rel_steps and "-f build_windows=" in rel_steps

with open(desk_p) as f:
    desk = yaml.safe_load(f)
desk_inputs = (desk.get("on") or desk.get(True))["workflow_dispatch"]["inputs"]
for k in ("tag", "build_macos", "build_windows"):
    assert k in desk_inputs, f"desktop-builds.yml missing input {k}"
assert "inputs.build_macos" in desk["jobs"]["macos"]["if"]
for j in ("windows-core", "windows-app", "windows-smoke"):
    assert "inputs.build_windows" in desk["jobs"][j]["if"]

print("ok   - auto-release.yml, release.yml, desktop-builds.yml YAML & invariants")
PY
pass=$((pass + 1))

echo "Summary: ${pass} passed, ${fail} failed"
[ "$fail" -eq 0 ]
