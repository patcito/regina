#!/usr/bin/env bash
# Smoke test of a regina-core build on the machine it runs on, natively:
# macOS, Linux, or Windows from Git Bash (the desktop-builds workflow runs it
# on GitHub's macOS and Windows runners; scripts/windows/smoke-wine.sh is the
# Wine version of the same walk).
#
#   scripts/smoke-core.sh <dir with regina-core and rgn (.exe on Windows)>
#
# Steps, as in smoke-wine.sh: --version; autostart (rgn ls); a program's
# output and exit code; an interactive shell and typed input; a planned
# restart that keeps it (holder adoption, screen restored); a crashed core
# replaced by its holder; kill; server stop. Then per OS:
#   macOS    the core is a launchd job (H4), whose programs outlive it (a crash,
#            the next start), process facts (name, argv, cwd,
#            foreground) and listening ports of a terminal's programs
#   Linux    process facts
#   Windows  server status never autostarts (C4), the session's pipe and its
#            holders are listed under \\.\pipe\, the pipe's DACL names only
#            SYSTEM and this user (P9), the per-user setup and PATH
#
# It uses its own REGINA_SESSION (smoke-<pid>) and stops that session's core
# at the end; the machine's other sessions are not touched. Needs jq, and
# perl for the listening-port check (skipped without it).
set -euo pipefail

[ "$#" -eq 1 ] || { echo "usage: $0 <dir with regina-core and rgn>" >&2; exit 64; }
DIR="$(cd "$1" && pwd)"
case "$(uname -s)" in
  Darwin) OS=macos ;;
  Linux) OS=linux ;;
  MINGW* | MSYS* | CYGWIN*) OS=windows ;;
  *) echo "$0: $(uname -s) is not a platform this test knows" >&2; exit 64 ;;
esac
EXE=""
[ "$OS" = windows ] && EXE=.exe
RGN="$DIR/rgn$EXE"
[ -x "$RGN" ] || [ -f "$RGN" ] || { echo "$0: no $RGN" >&2; exit 64; }
command -v jq >/dev/null || { echo "$0: needs jq" >&2; exit 64; }
# Git Bash rewrites arguments that look like paths (/d, /c): not here.
export MSYS2_ARG_CONV_EXCL='*'
export REGINA_SESSION="smoke-$$"

T="$(mktemp -d)"
fails=0
pass() { echo "ok   - $*"; }
fail() { echo "FAIL - $*"; fails=$((fails + 1)); }
skip() { echo "skip - $*"; }
n=0
rgn() {
  n=$((n + 1))
  out="$T/$n"
  "$RGN" "$@" </dev/null >"$out" 2>"$out.err"
}
# jq reads stdin: on Windows it is a native program that cannot open a /tmp path.
jqt() { jq -e "$@" <"$out" >/dev/null 2>&1; }
check() {
  local what=$1
  shift
  if "$@"; then pass "$what"; else
    fail "$what"
    echo "  output: $(head -c 800 "$out")"
    echo "  stderr: $(head -c 400 "$out.err" 2>/dev/null)"
  fi
}
cleanup() {
  "$RGN" server stop --json </dev/null >/dev/null 2>&1 || true
  rm -rf "$T"
}
trap cleanup EXIT

if [ "$OS" = windows ]; then
  ONESHOT=(cmd.exe /d /c 'echo hello-terminal & exit 7')
  SHELL_PROG=(cmd.exe /d /k 'echo first-line')
else
  ONESHOT=(sh -c 'echo hello-terminal; exit 7')
  SHELL_PROG=(sh -i)
fi

echo "==> $("$RGN" --version) on $OS ($(uname -m)), session $REGINA_SESSION"
rgn --version || true
check "rgn --version runs" grep -q '^rgn ' "$out"

rgn ls --json || true
check "rgn ls starts a core" jqt '.terminals == []'
rgn server status --json || true
core_pid="$(jq -r '.pid // empty' <"$out")"
check "server status names the core's pid" test -n "$core_pid"

if [ "$OS" = macos ]; then
  # H4: started as a one-shot launchd job in gui/<uid>, not as the CLI's child.
  check "the core is a launchd job app.regina.core.*" bash -c "launchctl list | awk -v p='$core_pid' '\$1 == p && \$3 ~ /^app\\.regina\\.core\\./ { f = 1 } END { exit !f }'"
  log="${XDG_STATE_HOME:-$HOME/.local/state}/regina-core/$REGINA_SESSION/core.log"
  check "core.log says launchd started it" grep -q 'started by launchd as app.regina.core.' "$log"
  check "the CLI did not fall back to a plain background process" bash -c "! grep -q 'launchd did not start' '$T'/*.err"
fi

rgn run --timeout 60 --json -- "${ONESHOT[@]}" || true
check "a program in a terminal: its output" jqt '.output | contains("hello-terminal")'
check "and its exit code" jqt '.wait.exit_code == 7'

rgn run --bg --name keep --json -- "${SHELL_PROG[@]}" || true
check "an interactive shell starts" jqt '.state == "live"'
rgn send keep 'echo typed-in' --json || true
for _ in 1 2 3 4 5 6 7 8 9 10; do
  rgn read keep --json || true
  jqt '.text | contains("typed-in\n")' && break
  rgn wait keep --timeout 1 --json || true
done
rgn read keep --json || true
check "typed input reaches it and its echo comes back" jqt '.text | contains("typed-in\n")'

rgn server status --json || true
holder_before="$(jq -r '.holders[0].instance // empty' <"$out")"
check "server status lists the holder" test -n "$holder_before"

if [ "$OS" = windows ]; then
  user="$(powershell -NoProfile -Command '$env:USERNAME' | tr -d '\r' | tr -cd 'A-Za-z0-9')"
  pipes="$T/pipes"
  powershell -NoProfile -Command "[IO.Directory]::GetFiles('\\\\.\\pipe\\') | Where-Object { \$_ -like '*regina-core-*' }" | tr -d '\r' >"$pipes" || true
  out=$pipes
  check "\\\\.\\pipe\\ lists the session's pipe" grep -qF "regina-core-$user-$REGINA_SESSION.sock" "$pipes"
  check "and its holder's pipe" grep -qF "regina-core-$user-$REGINA_SESSION.holder." "$pipes"
  acl="$T/acl"
  # .NET reads a pipe's security descriptor through the Directory API (Get-Acl
  # does not take \\.\pipe\ paths everywhere).
  powershell -NoProfile -Command "[IO.Directory]::GetAccessControl('\\\\.\\pipe\\regina-core-$user-$REGINA_SESSION.sock').Access | ForEach-Object { \$_.IdentityReference.Value }" 2>&1 | tr -d '\r' >"$acl" || true
  echo "  the pipe's DACL: $(tr '\n' ',' <"$acl")"
  out=$acl
  check "the pipe's DACL admits SYSTEM and this user only (P9)" bash -c "grep -q . '$acl' && ! grep -viE '(NT AUTHORITY\\\\SYSTEM|\\\\$user)\$' '$acl'"
fi

rgn server restart --json || true
rgn ls --json || true
check "after a planned restart the terminal is still live" jqt '[.terminals[] | select(.name == "keep" and .state == "live")] | length == 1'
rgn server status --json || true
check "adopted from the same holder" jqt --arg h "$holder_before" '[.holders[].instance] | index($h) != null'
rgn read keep --json || true
check "its screen came back" jqt '.text | contains("typed-in")'
alive_after() { # <marker>: the program still runs: it echoes what is typed now
  rgn send keep "echo $1" --json || true
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    rgn read keep --json || true
    jqt --arg m "$1" '.text | contains($m + "\n")' && return 0
    sleep 1
  done
  return 1
}
sleep 2
check "and the program still runs after the restart" alive_after after-restart

# A crash: the holder starts a new core after its grace (H1), which adopts.
rgn server status --json || true
core_pid="$(jq -r '.pid' <"$out")"
if [ "$OS" = windows ]; then taskkill /F /PID "$core_pid" >/dev/null 2>&1 || true; else kill -9 "$core_pid" 2>/dev/null || true; fi
for _ in $(seq 1 60); do
  # Windows: server status never starts a core itself, so only the holder can.
  rgn server status --json || true
  [ "$(jq -r '.pid // empty' <"$out")" != "" ] && [ "$(jq -r '.pid' <"$out")" != "$core_pid" ] && break
  sleep 1
done
check "a crashed core is replaced" jqt --arg p "$core_pid" '(.pid | tostring) != $p and .live >= 1'
rgn read keep --json || true
check "which adopts the terminal again" jqt '.text | contains("typed-in")'
sleep 2
check "and the program still runs after the crash" alive_after after-crash

if [ "$OS" != windows ]; then
  # Process facts (A5, T8): a program's name, argv and cwd, and the foreground.
  rgn run --bg --name facts --json -- sh -c 'cd /tmp && exec sleep 300' || true
  for _ in $(seq 1 20); do
    rgn get facts --process --json || true
    jqt '.foreground.name == "sleep"' && break
    sleep 0.5
  done
  check "terminal.process names the program" jqt '.child.name == "sleep"'
  check "with its argv" jqt '.child.argv == ["sleep", "300"]'
  check "and its working directory" jqt '.child.cwd | test("/tmp$")'
  check "the foreground is that program" jqt '.foreground.name == "sleep"'
  # macOS reads ports through lsof (new); Linux's /proc reader has the
  # conformance suite.
  if [ "$OS" = macos ] && command -v perl >/dev/null 2>&1; then
    port=$(( 47000 + $$ % 1000 ))
    rgn run --bg --name port --json -- perl -MIO::Socket::INET -e "my \$s = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => $port, Listen => 1, ReuseAddr => 1) or die \$!; sleep 300" || true
    for _ in $(seq 1 20); do
      rgn ports port --json || true
      jqt --argjson p "$port" '[.ports[] | select(.port == $p)] | length == 1' && break
      sleep 0.5
    done
    check "terminal.ports finds the listening socket" jqt --argjson p "$port" '[.ports[] | select(.port == $p and .proto == "tcp" and .address == "127.0.0.1")] | length == 1'
    if ! jqt --argjson p "$port" '[.ports[] | select(.port == $p)] | length == 1'; then
      rgn read port --json || true
      echo "  the program says: $(jq -r '.text' <"$out" | tail -n 3)"
      echo "  lsof sees: $(lsof -nP -iTCP:"$port" -sTCP:LISTEN 2>&1 | tail -n 2)"
    fi
    rgn kill port --json || true
  else
    skip "terminal.ports (macOS only here)"
  fi
  rgn kill facts --json || true
fi

rgn kill keep --json || true
rgn ls --all --json || true
check "kill ends it" jqt '[.terminals[] | select(.name == "keep" and .state == "live")] | length == 0'

rgn server stop --json || true
check "server stop" jqt '.stopped == true'
if [ "$OS" = windows ]; then
  rgn server status --json || true
  check "server status does not start a core on Windows (C4)" bash -c "! jq -e '.pid' <'$out' >/dev/null 2>&1"
fi

if [ "$fails" -gt 0 ]; then
  echo "$fails check(s) failed" >&2
  exit 1
fi
echo "all smoke checks passed on $OS"
