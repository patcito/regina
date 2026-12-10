#!/usr/bin/env bash
# Linux proof gate. Run inside the same sandbox used for Rust builds.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

mode=${1:-check}
if [[ $# -gt 1 || ( $mode != check && $mode != --refresh-generated ) ]]; then
    echo "Usage: scripts/verify.sh [--refresh-generated]" >&2
    exit 2
fi

project=verification
backend=/usr/local/share/aeneas/backends/lean
mkdir -p "$project/.lake"
run=$(mktemp -d "$PWD/$project/.lake/check.XXXXXXXX")
trap 'rm -rf -- "$run"' EXIT
mkdir -m 700 "$run/home" "$run/runtime"
export RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
export ELAN_HOME=${ELAN_HOME:-/usr/local/share/elan}
export HOME="$run/home"
export XDG_CONFIG_HOME="$HOME/config" XDG_DATA_HOME="$HOME/data" XDG_CACHE_HOME="$HOME/cache" XDG_RUNTIME_DIR="$run/runtime"
export RUSTUP_TOOLCHAIN=nightly-2026-09-17 RUSTUP_AUTO_INSTALL=0
export LAKE_NO_CACHE=1
unset LEAN_PATH LEAN_SRC_PATH

expect() {
    local actual=$1 expected=$2
    if [[ $actual != "$expected" ]]; then
        printf 'Expected %s\nFound %s\n' "$expected" "$actual" >&2
        exit 1
    fi
}
expect "$(lean --version)" 'Lean (version 4.36.0, x86_64-unknown-linux-gnu, commit 611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9, Release)'
expect "$(lake --version)" 'Lake version 5.0.0-src+611c117 (Lean version 4.36.0)'
expect "$(aeneas -version)" 'aeneas nightly-2026.11.22-2e3d448'
expect "$(charon version)" '0.1.322 (9e193f0317dacc822cc864c1798b117c70dcf7df)'
expect "$(cat "$backend/.lake/packages/mathlib/lean-toolchain")" 'leanprover/lean4:v4.36.0'
expect "$(git -C "$backend/.lake/packages/mathlib" rev-parse HEAD)" fc4f59e577feb1a4956671bc04ac18aaaf8cd842
expect "$(rustc --version | head -n 1)" 'rustc 1.100.0-nightly (923c95cdf 2026-09-16)'

mkdir "$run/extracted" "$run/lib" "$run/lib/ReginaVerify"
roots=(
    wire_header::encode_header wire_header::header_fields wire_header::payload_end wire_header::read_frame
    frame_bounds::field_end frame_bounds::history_rows_per_chunk ids::in_block
    scanner::escape_byte scanner::string_ends scanner::hold_string
    admission::decide budget::global_room budget::terminal_room settings::clamp_scrollback
    duration::integer_millis
)
starts=()
for root in "${roots[@]}"; do
    starts+=(--start-from "regina_verify::$root")
done
flock "$PWD/$project/.lake/rust.lock" nice -n 19 ionice -c 3 \
    charon rustc --sysroot default --preset aeneas "${starts[@]}" \
    --dest-file "$run/extracted/ReginaVerify.llbc" -- \
    --edition 2021 --crate-name regina_verify --crate-type lib -A dead_code "$project/Roots.rs"
aeneas -backend lean -split-files -filter-trait-methods -no-progress-bar \
    -dest "$run/extracted" "$run/extracted/ReginaVerify.llbc"

if [[ -e "$run/extracted/FunsExternal_Template.lean" || -e "$run/extracted/TypesExternal_Template.lean" ]]; then
    echo 'Extraction introduced unreviewed external declarations' >&2
    exit 1
fi

for source in Types Funs; do
    generated="$run/extracted/$source.lean"
    baseline="$project/ReginaVerify/$source.lean"
    if [[ $mode == --refresh-generated ]]; then
        mkdir -p "$project/ReginaVerify"
        cp "$generated" "$baseline"
    else
        diff -u "$baseline" "$generated"
    fi
done

modules=(ReginaVerify/Types ReginaVerify/Funs ReginaVerify/Extracted ReginaVerify/Models Audit)
diff -u <(printf '%s.lean\n' lakefile "${modules[@]}" | LC_ALL=C sort) \
    <(cd "$project" && find . -path './.lake' -prune -o -name '*.lean' -printf '%P\n' | LC_ALL=C sort)
if (cd "$project" && grep -nE '\b(sorry|admit|sorryAx|axiom)\b' lakefile.lean "${modules[@]/%/.lean}"); then
    echo 'Found a forbidden proof placeholder or declaration' >&2
    exit 1
fi
sha256sum --strict --check "$project/model-sources.sha256"

# A complete pinned manifest allows Lake to resolve paths without updating dependencies.
cp "$project/"{lakefile.lean,lake-manifest.json,lean-toolchain} "$run/"
deps=$(cd "$run" && lake env printenv LEAN_PATH)
deps=${deps#"$run/.lake/build/lib/lean:"}
export LEAN_PATH="$run/lib:$deps"
for module in "${modules[@]}"; do
    lean -M 3072 -j 1 --root="$PWD/$project" -o "$run/lib/$module.olean" "$project/$module.lean" \
        | tee "$run/$(basename "$module").log"
done
diff -u "$project/headline-axioms.txt" "$run/Audit.log"
