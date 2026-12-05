#!/bin/sh
# Regenerates server/THIRD-PARTY-NOTICES: the licence texts of everything built
# into regina-core. Every registry package in server/Cargo.lock (target-specific
# and build dependencies included, so the file covers every platform) with the
# LICENSE/COPYING/NOTICE files from its downloaded sources, plus the checked-in
# texts in server/notices/ for what Cargo does not list (libghostty-vt and the
# libraries inside it, Zig's compiler_rt, musl, Lua, the Rust standard library).
#
# Needs cargo and jq. It fails when a package ships no licence file and
# server/notices/crates/<name>-<version>.txt does not stand in for it.
#   scripts/server-notices.sh           write the file
#   scripts/server-notices.sh --check   fail if the file is out of date
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
server="$root/server"
notices="$server/notices"
out="$server/THIRD-PARTY-NOTICES"
work=$(mktemp -d "${TMPDIR:-/tmp}/regina-notices.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM

cargo fetch --locked --manifest-path "$server/Cargo.toml" >/dev/null
cargo metadata --format-version 1 --locked --manifest-path "$server/Cargo.toml" >"$work/metadata"
jq -r '.packages[] | select(.source != null) | "\(.name) \(.version)\t\(.license)\t\(.manifest_path)"' \
    "$work/metadata" | LC_ALL=C sort >"$work/crates"

{
    echo "regina-core (rgn) is licensed under the Apache License 2.0 (LICENSE)."
    echo "It includes the software below. Not every component is used on every platform."
    echo "Regenerate with scripts/server-notices.sh; server/notices/README.md lists the sources."
    for part in \
        ghostty:"Ghostty's libghostty-vt (MIT)" \
        simdutf:"simdutf, in libghostty-vt (MIT, or Apache-2.0)" \
        highway:"Highway, in libghostty-vt (BSD-3-Clause, or Apache-2.0)" \
        wuffs:"Wuffs, in libghostty-vt (MIT, or Apache-2.0)" \
        uucode:"uucode, in libghostty-vt (MIT), 9d55524551411b493cca41ca06363625d90aff1e" \
        uucode-unicode:"uucode Unicode data (Unicode-3.0)" \
        uucode-utf8:"uucode UTF-8 decoder (MIT)" \
        zig:"Zig's compiler_rt (MIT)" \
        musl:"musl, statically linked into the Linux release (MIT and BSD)" \
        lua:"Lua, in rgn script (MIT)" \
        rust:"Rust standard library and compiler runtime"; do
        printf '\n==== %s\n\n' "${part#*:}"
        tr -d '\r' <"$notices/${part%%:*}.txt"
    done
    while IFS="$(printf '\t')" read -r crate license manifest; do
        dir=$(dirname "$manifest")
        printf '\n==== %s (%s)\n\n' "$crate" "$license"
        find "$dir" -maxdepth 1 -type f \( -iname 'license*' -o -iname 'notice*' -o -iname 'copying*' \) \
            | LC_ALL=C sort >"$work/licenses"
        if [ ! -s "$work/licenses" ]; then
            override="$notices/crates/$(printf '%s' "$crate" | tr ' ' '-').txt"
            if [ -f "$override" ]; then
                printf '%s\n' "$override" >"$work/licenses"
            else
                echo "missing licence text for $crate ($license) in $dir: add a reviewed server/notices/crates/$(printf '%s' "$crate" | tr ' ' '-').txt" >&2
                exit 1
            fi
        fi
        while IFS= read -r file; do
            printf '\n--- %s\n\n' "$(basename "$file")"
            tr -d '\r' <"$file"
        done <"$work/licenses"
    done <"$work/crates"
} >"$work/notices"

if [ "${1:-}" = "--check" ]; then
    cmp -s "$work/notices" "$out" || { echo "$out is out of date: run scripts/server-notices.sh" >&2; exit 1; }
    echo "$out is up to date"
else
    cp "$work/notices" "$out"
    echo "wrote $out ($(wc -l <"$out") lines, $(wc -c <"$out") bytes)"
fi
