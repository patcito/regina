#!/usr/bin/env bash
# Smoke test of a cross-built Windows regina-core under Wine, before any real
# Windows: autostart over the named pipe, a program on ConPTY with its output
# and exit code, an interactive cmd.exe, a planned restart that keeps it
# (holder adoption), kill, and server stop.
#
# Usage: scripts/windows/smoke-wine.sh <dir with regina-core.exe and rgn.exe>
#
# Needs `wine` (WINE=/path/to/wine to pick one; a headless prefix is fine,
# nothing here opens a window). Everything runs in a fresh WINEPREFIX and
# HOME under a temp folder, removed at the end with every Wine process of
# that prefix. Wine is not Windows: a pass here says the port works, not that
# it works on every Windows (see docs/rewrite/PORTING.md).
#
# Steps: --version; autostart (rgn ls); a cmd.exe program's output and exit
# code; an interactive cmd.exe and typed input; a planned restart (holder
# adoption, screen restored); a crashed core replaced by its holder; kill;
# server stop; server status not starting a core; the per-user setup.
set -euo pipefail

[ "$#" -eq 1 ] && [ -f "$1/regina-core.exe" ] || { echo "usage: $0 <dir with regina-core.exe>" >&2; exit 64; }
DIR="$(cd "$1" && pwd)"
WINE=${WINE:-$(command -v wine || true)}
[ -n "$WINE" ] && [ -x "$WINE" ] || { echo "$0: no wine (set WINE=/path/to/wine)" >&2; exit 64; }
WINESERVER="$(dirname "$WINE")/wineserver"
command -v jq >/dev/null || { echo "$0: needs jq" >&2; exit 64; }

T="$(mktemp -d)"
mkdir -p "$T/home" "$T/out"
in_wine() {
  env -i HOME="$T/home" PATH="$(dirname "$WINE"):/usr/bin:/bin" WINEPREFIX="$T/prefix" WINEDEBUG=-all DISPLAY= \
    LANG=C.UTF-8 REGINA_SESSION=smoke "$@"
}
cleanup() {
  in_wine "$WINESERVER" -k 2>/dev/null || true
  rm -rf "$T"
}
trap cleanup EXIT

fails=0
pass() { echo "ok   - $*"; }
fail() { echo "FAIL - $*"; fails=$((fails + 1)); }
n=0
# rgn <args>: output in $out (a file, never a pipe: Wine's child processes
# keep the Unix side of a pipe open, and the core outlives the call).
rgn() {
  n=$((n + 1))
  out="$T/out/$n"
  timeout 120 bash -c 'exec "$@" </dev/null >"$0" 2>"$0.err"' "$out" env -i HOME="$T/home" \
    PATH="$(dirname "$WINE"):/usr/bin:/bin" WINEPREFIX="$T/prefix" WINEDEBUG=-all DISPLAY= LANG=C.UTF-8 \
    REGINA_SESSION=smoke "$WINE" "$DIR/rgn.exe" "$@"
}
jqt() { jq -e "$@" "$out" >/dev/null 2>&1; }
check() { local what=$1; shift; if "$@"; then pass "$what"; else fail "$what"; echo "  output: $(head -c 600 "$out")"; fi; }

echo "==> Wine $("$WINE" --version) in $T/prefix"
in_wine "$WINE" wineboot -i >/dev/null 2>&1 || true

rgn --version || true
check "rgn.exe --version runs" grep -q '^rgn ' "$out"

rgn ls --json || true
check "rgn ls starts a core over the pipe" jqt '.terminals == []'

rgn run --timeout 60 --json -- cmd.exe /d /c 'echo hello-conpty & exit 7' || true
check "a program on ConPTY: its output" jqt '.output | contains("hello-conpty")'
check "and its exit code" jqt '.wait.exit_code == 7'

rgn run --bg --name keep --json -- cmd.exe /d /k 'echo first-line' || true
check "an interactive cmd.exe starts" jqt '.state == "live"'
rgn send keep 'echo typed-in' --json || true
for _ in 1 2 3 4 5 6 7 8 9 10; do
  rgn read keep --json || true
  jqt '.text | contains("typed-in\n")' && break
  rgn wait keep --timeout 1 --json || true
done
rgn read keep --json || true
check "typed input reaches it and its echo comes back" jqt '.text | contains("typed-in\n")'

rgn server status --json || true
holder_before="$(jq -r '.holders[0].instance // empty' "$out")"
check "server status lists the holder" test -n "$holder_before"

rgn server restart --json || true
rgn ls --json || true
check "after a planned restart the terminal is still live" jqt '[.terminals[] | select(.name == "keep" and .state == "live")] | length == 1'
rgn server status --json || true
check "adopted from the same holder" jqt --arg h "$holder_before" '[.holders[].instance] | index($h) != null'
rgn read keep --json || true
check "its screen came back" jqt '.text | contains("typed-in")'

# A crash: the holder starts a new core after its grace (H1), which adopts.
rgn server status --json || true
core_pid="$(jq -r '.pid' "$out")"
in_wine "$WINE" taskkill /F /PID "$core_pid" >/dev/null 2>&1 || true
# Only `server status` here: on Windows it never starts a core itself.
for _ in $(seq 1 60); do
  rgn server status --json || true
  [ "$(jq -r '.pid // empty' "$out")" != "" ] && [ "$(jq -r '.pid' "$out")" != "$core_pid" ] && break
  sleep 1
done
check "a crashed core is replaced by one its holder starts" jqt --arg p "$core_pid" '(.pid | tostring) != $p and .live == 1'
rgn read keep --json || true
check "which adopts the terminal again" jqt '.text | contains("typed-in")'

rgn kill keep --json || true
rgn ls --all --json || true
check "kill ends it" jqt '[.terminals[] | select(.name == "keep" and .state == "live")] | length == 0'

rgn server stop --json || true
check "server stop" jqt '.stopped == true'
rgn server status --json || true
check "server status does not start a core on Windows (C4)" bash -c "! jq -e '.pid' '$out' >/dev/null 2>&1"

# The per-user install (what regina-core-setup.exe and install.ps1 run).
rgn __setup || true
check "setup reports the install" grep -q "installed regina-core" "$out"
prog="$(find "$T/prefix/drive_c/users" -path '*AppData/Local/Programs/regina-core' -type d | head -1)"
check "it puts regina-core.exe and rgn.exe in %LOCALAPPDATA%\\Programs\\regina-core" test -f "$prog/regina-core.exe" -a -f "$prog/rgn.exe"
in_wine "$WINE" reg query 'HKCU\Environment' /v Path >"$T/out/path" 2>&1 || true
check "and on the user PATH" grep -qi 'Programs\\regina-core' "$T/out/path"
rgn __setup || true
check "running it again changes nothing it should not" grep -q "installed regina-core" "$out"
check "the PATH entry is not repeated" test "$(in_wine "$WINE" reg query 'HKCU\Environment' /v Path 2>/dev/null | grep -oi 'Programs\\regina-core' | wc -l)" -le 1

if [ "$fails" -gt 0 ]; then
  echo "$fails check(s) failed" >&2
  exit 1
fi
echo "all Wine smoke checks passed"
