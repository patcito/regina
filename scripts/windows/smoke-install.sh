#!/usr/bin/env bash
# Smoke test of the Windows release on a real Windows (Git Bash), the way a
# person gets it, which Wine cannot show (docs/rewrite/PORTING.md):
#
#   1. install.ps1 end to end in Windows PowerShell: a local copy of the release
#      is served on 127.0.0.1, `irm .../install.ps1 | iex` downloads the core zip,
#      checks SHA256SUMS.txt and runs `__setup`; with REGINA_INSTALL_APP=1 it
#      installs the desktop app and its Start menu shortcut too;
#   2. regina-core-windows-x86_64-setup.exe, the core's own installer;
#   3. regina-app-windows-x86_64-setup.exe /VERYSILENT: the app and, from the
#      regina-core.exe it carries, the core;
#   4. the installed app is opened: it must stay up, own a window and start the
#      core it finds (on Windows `rgn server status` never starts one, C4, so a
#      core that answers was started by the app). A screenshot is taken.
#
#   scripts/windows/smoke-install.sh <core zip> <core setup exe> <app zip> <app setup exe> <out dir>
#
# Installs into this user's %LOCALAPPDATA%\Programs (a throwaway runner's).
# Needs python (serves the files), jq, powershell.
set -euo pipefail

[ "$#" -eq 5 ] || { echo "usage: $0 <core zip> <core setup exe> <app zip> <app setup exe> <out dir>" >&2; exit 64; }
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
abs() { echo "$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"; }
CORE_ZIP="$(abs "$1")"; CORE_SETUP="$(abs "$2")"; APP_ZIP="$(abs "$3")"; APP_SETUP="$(abs "$4")"
mkdir -p "$5"
OUT="$(cd "$5" && pwd)"
export MSYS2_ARG_CONV_EXCL='*'
VERSION="$(grep -m1 '^version = ' "${ROOT}/server/Cargo.toml" | cut -d'"' -f2)"
TAG="v${VERSION}"
PY="$(command -v python3 || command -v python)"
LOCAL="$(cygpath -u "$LOCALAPPDATA")"
CORE_DIR="$LOCAL/Programs/regina-core"
APP_DIR="$LOCAL/Programs/Regina"
ps() { powershell -NoProfile -ExecutionPolicy Bypass -Command "$@" | tr -d '\r'; }

T="$(mktemp -d)"
server_pid=""
fails=0
pass() { echo "ok   - $*"; }
fail() { echo "FAIL - $*"; fails=$((fails + 1)); }
check() { local what=$1; shift; if "$@"; then pass "$what"; else fail "$what"; fi; }
stop_all() {
  ps "Get-Process | Where-Object { \$_.Path -and (\$_.Path -like '$(cygpath -w "$APP_DIR")\\*' -or \$_.Path -like '$(cygpath -w "$CORE_DIR")\\*') } | Stop-Process -Force" >/dev/null 2>&1 || true
}
uninstall() {
  stop_all
  rm -rf "$CORE_DIR" "$APP_DIR"
  rm -f "$(cygpath -u "$APPDATA")/Microsoft/Windows/Start Menu/Programs/Regina.lnk"
}
cleanup() {
  [ -x "$CORE_DIR/rgn.exe" ] && "$CORE_DIR/rgn.exe" server stop >/dev/null 2>&1 </dev/null || true
  stop_all
  [ -z "$server_pid" ] || kill "$server_pid" 2>/dev/null || true
  rm -rf "$T"
}
trap cleanup EXIT
user_path() { ps "[Environment]::GetEnvironmentVariable('Path', 'User')"; }

# --- the local release
rel="$T/srv/download/$TAG"
mkdir -p "$rel"
cp "$CORE_ZIP" "$CORE_SETUP" "$APP_ZIP" "$APP_SETUP" "$rel/"
port="$("$PY" -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
URL="http://127.0.0.1:${port}"
"${ROOT}/scripts/release-installers.sh" "$TAG" "$rel" --releases-url "$URL"
# Plain names: Git Bash's sha256sum marks binary mode with "*", which the
# installers accept, as GitHub's SHA256SUMS.txt from release.yml has none.
(cd "$rel" && sha256sum -- *.zip *.exe install.sh install.ps1 regina-core.json >SHA256SUMS.txt)
cat "$rel/SHA256SUMS.txt"
"$PY" -m http.server --bind 127.0.0.1 --directory "$(cygpath -w "$T/srv")" "$port" >"$T/http.log" 2>&1 &
server_pid=$!
for _ in $(seq 1 50); do curl -fsS "$URL/download/$TAG/SHA256SUMS.txt" >/dev/null 2>&1 && break; sleep 0.2; done
mkdir -p "$T/srv/latest"
cp -r "$rel" "$T/srv/latest/download"

# --- 1. install.ps1 | iex, with the app
uninstall
echo "==> irm $URL/latest/download/install.ps1 | iex (REGINA_INSTALL_APP=1)"
ps "\$env:REGINA_RELEASES_URL = '$URL'; \$env:REGINA_INSTALL_APP = '1'; irm '$URL/latest/download/install.ps1' | iex" | tee "$T/install.log"
check "install.ps1 installs regina-core.exe and rgn.exe" test -f "$CORE_DIR/regina-core.exe" -a -f "$CORE_DIR/rgn.exe"
check "rgn.exe runs: $("$CORE_DIR/rgn.exe" --version </dev/null 2>&1 | head -1)" bash -c "'$CORE_DIR/rgn.exe' --version </dev/null | grep -q '^rgn $VERSION'"
on_user_path() { user_path | grep -qi 'Programs\\regina-core'; }
check "and puts it on the user PATH" on_user_path
app_installed() { ls "$APP_DIR"/*.exe >/dev/null 2>&1; }
check "REGINA_INSTALL_APP=1 installs the app" app_installed
check "with a Start menu shortcut" test -f "$(cygpath -u "$APPDATA")/Microsoft/Windows/Start Menu/Programs/Regina.lnk"
bad="$T/srv/bad/download/$TAG"
mkdir -p "$bad"
cp "$rel"/* "$bad/"
printf x >>"$bad/$(basename "$CORE_ZIP")"
tampered_refused() {
  if ps "\$env:REGINA_RELEASES_URL = '$URL/bad'; & '$(cygpath -w "$bad/install.ps1")'" >"$T/bad.log" 2>&1; then return 1; fi
  grep -q 'does not match SHA256SUMS.txt' "$T/bad.log"
}
check "a tampered download is refused" tampered_refused

# --- 2. the core's setup exe
uninstall
echo "==> $(basename "$CORE_SETUP")"
"$CORE_SETUP" </dev/null | tee "$T/core-setup.log" || true
check "the core setup exe installs regina-core.exe and rgn.exe" test -f "$CORE_DIR/regina-core.exe" -a -f "$CORE_DIR/rgn.exe"
check "and reports it" grep -q "installed regina-core" "$T/core-setup.log"

# --- 3. the app's setup exe, silent, per user
uninstall
echo "==> $(basename "$APP_SETUP") /VERYSILENT /CURRENTUSER"
ps "Start-Process -Wait -FilePath '$(cygpath -w "$APP_SETUP")' -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/CURRENTUSER','/LOG=$(cygpath -w "$OUT/app-setup.log")'"
app_exe=""
for f in "$APP_DIR"/*.exe; do
  case "${f##*/}" in unins*) ;; *) [ -f "$f" ] && { app_exe=$f; break; } ;; esac
done
check "the app setup installs the app in %LOCALAPPDATA%\\Programs\\Regina" test -n "$app_exe"
check "with an uninstaller" bash -c "ls '$APP_DIR'/unins*.exe >/dev/null 2>&1"
check "and the core it carries" test -f "$CORE_DIR/regina-core.exe" -a -f "$CORE_DIR/rgn.exe"

# --- 4. open the installed app
"$CORE_DIR/rgn.exe" server stop </dev/null >/dev/null 2>&1 || true
"$CORE_DIR/rgn.exe" server status --json </dev/null >"$T/before.json" 2>/dev/null || true
check "no core runs before the app opens" bash -c "! jq -e '.pid' <'$T/before.json' >/dev/null 2>&1"
echo "==> opening $app_exe"
ps "
\$env:Path = [Environment]::GetEnvironmentVariable('Path', 'User') + ';' + \$env:Path
\$p = Start-Process -FilePath '$(cygpath -w "$app_exe")' -WorkingDirectory '$(cygpath -w "$APP_DIR")' -PassThru
\$deadline = (Get-Date).AddSeconds(45)
while (\$p.MainWindowHandle -eq 0 -and -not \$p.HasExited -and (Get-Date) -lt \$deadline) { Start-Sleep -Milliseconds 250; \$p.Refresh() }
Start-Sleep -Seconds 10
\$p.Refresh()
\"exited=\$(\$p.HasExited) window=\$(\$p.MainWindowHandle -ne 0) title=\$(\$p.MainWindowTitle) pid=\$(\$p.Id)\"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -Namespace Regina -Name Win -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool SetForegroundWindow(IntPtr w); [DllImport(\"user32.dll\")] public static extern bool ShowWindow(IntPtr w, int c);'
[void][Regina.Win]::ShowWindow(\$p.MainWindowHandle, 3)
[void][Regina.Win]::SetForegroundWindow(\$p.MainWindowHandle)
Start-Sleep -Milliseconds 1500
\$b = [System.Windows.Forms.SystemInformation]::VirtualScreen
\$bmp = New-Object System.Drawing.Bitmap \$b.Width, \$b.Height
\$g = [System.Drawing.Graphics]::FromImage(\$bmp)
\$g.CopyFromScreen(\$b.Left, \$b.Top, 0, 0, \$bmp.Size)
\$bmp.Save('$(cygpath -w "$OUT/windows-app.png")', [System.Drawing.Imaging.ImageFormat]::Png)
" | tee "$T/open.log" || true
check "the app is still running after it opened" grep -q 'exited=False' "$T/open.log"
check "and owns a window" grep -q 'window=True' "$T/open.log"
for _ in $(seq 1 20); do
  "$CORE_DIR/rgn.exe" server status --json </dev/null >"$T/after.json" 2>/dev/null || true
  jq -e '.pid' <"$T/after.json" >/dev/null 2>&1 && break
  sleep 1
done
started_core() { jq -e '.pid' <"$T/after.json" >/dev/null 2>&1; }
check "the app found and started regina-core (server status never starts one on Windows)" started_core

if [ "$fails" -gt 0 ]; then
  echo "$fails check(s) failed" >&2
  exit 1
fi
echo "Windows install and app smoke checks passed"
