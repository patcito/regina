#!/usr/bin/env bash
# Lightweight unit tests for scripts/next-release-version.sh,
# scripts/bump-version.sh, and .github/workflows/auto-release.yml.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NEXT_SCRIPT="${ROOT}/scripts/next-release-version.sh"
BUMP_SCRIPT="${ROOT}/scripts/bump-version.sh"
WORKFLOW="${ROOT}/.github/workflows/auto-release.yml"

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

# 1. Cargo.toml matches latest tag
make_fixture "$TMP/t1" "0.1.55" "v0.1.54" "v0.1.55"
assert_eq "cargo == latest tag" "0.1.56" "$("$NEXT_SCRIPT" "$TMP/t1")"

# 2. Git tag is ahead of Cargo.toml
make_fixture "$TMP/t2" "0.1.54" "v0.1.54" "v0.1.55"
assert_eq "tag ahead of cargo" "0.1.56" "$("$NEXT_SCRIPT" "$TMP/t2")"

# 3. Cargo.toml is ahead of git tags
make_fixture "$TMP/t3" "0.2.0" "v0.1.55"
assert_eq "cargo ahead of tag" "0.2.1" "$("$NEXT_SCRIPT" "$TMP/t3")"

# 4. Numeric semver sorting across 9 -> 10 -> 99 -> 100
make_fixture "$TMP/t4" "0.1.9" "v0.1.9" "v0.1.10" "v0.1.99" "v0.1.100"
assert_eq "numeric semver sort" "0.1.101" "$("$NEXT_SCRIPT" "$TMP/t4")"

# 5. Pre-release tags are ignored without breaking clean version parsing
make_fixture "$TMP/t5" "0.1.55" "v0.1.55" "v0.1.56-rc.1"
assert_eq "ignore prerelease tags" "0.1.56" "$("$NEXT_SCRIPT" "$TMP/t5")"

# 6. No git tags at all
make_fixture "$TMP/t6" "0.1.0"
assert_eq "no tags yet" "0.1.1" "$("$NEXT_SCRIPT" "$TMP/t6")"

# 6b. Legacy upstream tags from higher minor series (e.g. v0.9.0) are ignored
make_fixture "$TMP/t6b" "0.1.55" "v0.1.54" "v0.1.55" "v0.8.2" "v0.9.0"
assert_eq "ignore higher-minor legacy tags" "0.1.56" "$("$NEXT_SCRIPT" "$TMP/t6b")"

# 7. bump-version.sh updates all 4 files cleanly on a copy of the fixture
cp -a "$TMP/t1" "$TMP/t7"
mkdir -p "$TMP/t7/scripts"
cp "$BUMP_SCRIPT" "$TMP/t7/scripts/bump-version.sh"
chmod +x "$TMP/t7/scripts/bump-version.sh"
"$TMP/t7/scripts/bump-version.sh" "0.1.56" >/dev/null
assert_eq "bump Cargo.toml" "0.1.56" "$(sed -n 's/^version = "\(.*\)"$/\1/p' "$TMP/t7/server/Cargo.toml" | head -n 1)"
assert_eq "bump regina-core PKGBUILD" "0.1.56" "$(sed -n 's/^pkgver=//p' "$TMP/t7/packaging/arch/regina-core/PKGBUILD")"
assert_eq "bump regina-app PKGBUILD" "0.1.56" "$(sed -n 's/^pkgver=//p' "$TMP/t7/packaging/arch/regina-app/PKGBUILD")"

# 8. Validate auto-release.yml YAML syntax and key safety invariants
python3 - "$WORKFLOW" <<'PY'
import sys, yaml

path = sys.argv[1]
with open(path) as f:
    doc = yaml.safe_load(f)

on_cfg = doc.get("on") or doc.get(True)
assert "push" in on_cfg and "main" in on_cfg["push"]["branches"], "must trigger on push to main"
assert "workflow_dispatch" in on_cfg, "must allow manual workflow_dispatch"

perms = doc.get("permissions", {})
assert perms.get("contents") == "write", "needs contents: write"
assert perms.get("actions") == "write", "needs actions: write"

conc = doc.get("concurrency", {})
assert conc.get("cancel-in-progress") is False, "must serialize merges with cancel-in-progress: false"

job = doc["jobs"]["cut-release"]
cond = job.get("if", "")
assert "github-actions[bot]" in cond, "must guard against bot actor"
assert "chore(release):" in cond, "must guard against release commits"
assert "[skip release]" in cond, "must support [skip release]"

steps_text = "\n".join(s.get("run", "") for s in job["steps"])
assert "git push --atomic" in steps_text, "must push commit and tag atomically"
assert "gh workflow run release.yml" in steps_text, "must dispatch release.yml explicitly"
print("ok   - auto-release.yml YAML & safety invariants")
PY
pass=$((pass + 1))

echo "Summary: ${pass} passed, ${fail} failed"
[ "$fail" -eq 0 ]
