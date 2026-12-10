# Regina server: porting notes

Phase 2 implements the server for Linux (x86_64 and aarch64); Windows
x86_64 is cross-built and macOS (aarch64, x86_64) is built on a Mac, both
listed below. Each item names the COMPAT rule it owes.

## Building where

| what | where | how |
|---|---|---|
| Linux core, Linux app, Arch packages | vm-ft | `scripts/build-release-local.sh` |
| Windows core (zip, setup exe) | vm-ft, cross | `scripts/windows/build.sh` |
| macOS core (aarch64, x86_64) | GitHub `macos-latest` | `scripts/macos/build-core.sh` |
| macOS app (`Regina.app`, aarch64) | GitHub `macos-latest` | `scripts/macos/build-app.sh` |
| Windows app (zip, setup exe) | GitHub `windows-latest` | `scripts/windows/build-app.sh`, `scripts/windows/package-app.sh` |

`.github/workflows/desktop-builds.yml` runs the GitHub half, only when a
release is published (`release: published`, or `workflow_dispatch`, which
`release.yml` uses after it publishes); never on a push or a pull request.
Each job tests what it built on the runner before it uploads it:
`scripts/smoke-core.sh` (the core, natively), `scripts/test-release-installers.sh`
(install.sh and `rgn update` on the Mac), `scripts/macos/smoke-app.sh`
(install.sh `--app`, the app opens and starts the core) and
`scripts/windows/smoke-install.sh` (install.ps1, both setup exes, the
installed app opens and starts the core). With a tag, its last job attaches
what passed to the release, regenerates install.sh / install.ps1 /
regina-core.json for every target and runs `release.yml` again for
SHA256SUMS.txt and the notes. To build and test without attaching anything:
`gh workflow run desktop-builds.yml --ref <branch>`.

The Mac and Windows builds are unsigned for distribution: the macOS app and
core are signed ad hoc and not notarized (notarization needs an Apple
Developer ID certificate), the Windows exes carry no Authenticode signature
(SmartScreen asks once). install.sh and install.ps1 download with curl and
Invoke-WebRequest, which set no quarantine flag or mark of the web.

## macOS

- [x] Autostart as a one-shot launchd job in `gui/<uid>` with label
  `app.regina.core.<pid>.<nanos>` (`AbandonProcessGroup`, stderr to
  core.log), env and rlimits handed over a private socket (JSON, ack 0x01),
  `--regina-launchd <socket>` on the core side, which then execs `serve`
  (H4). A finished job stays loaded (a small record, gone at logout): the
  CLI does not unload it, so nothing it left running (holders, programs) can
  be ended by launchd on its way out. Over SSH, or when
  `launchctl bootstrap` fails, the CLI says so and starts the core with
  `setsid` (`regina-cli/src/autostart.rs`, `launchd`).
- [ ] `--regina-install-bundle <src> <dest>` and the `Regina Core.app` bundle
  layout under `~/.local/share/regina-core/` (H4, H7): needs the signing
  identity; it answers that install.sh is the way. install.sh puts the plain
  binary and the `rgn` link in `~/.local/bin`, as on Linux.
- [x] Process facts (`foreground`, `terminal.process`, `terminal.complete`,
  resume owner checks, scope sweeps) through libproc (`proc_pidinfo`,
  `proc_listchildpids`, `proc_listallpids`) and `sysctl(KERN_PROCARGS2)` for
  argv and environment (A5, T8; `regina-core/src/platform.rs`, `mac`). Only
  this user's processes' argv, cwd and environment are readable; another
  user's program shows its name.
- [x] `terminal.ports` through `lsof -F` (A5).
- [x] The holder waits with `select(2)`: macOS's `poll(2)` and kqueue do not
  report terminal devices reliably.
- [ ] Login records through `utmpx` (T4) are written but untested.
- [x] `host_id` uses the OS machine id (`IOPlatformUUID`, via `ioreg`) (A3).
- The conformance suite runs on the Mac runner (report only). Three tests
  need Linux's loopback /8 and `/proc` (r1-r3 in `regress_direct.rs`) and
  skip elsewhere; the rest pass.
- `server.yml`'s `macos-check` job lints the server for both Apple targets on
  Linux on every change (Zig's macOS headers, nothing linked): the server had
  stopped compiling for Apple targets (`openpty`'s pointer types) without
  anything noticing.

## Windows

Built by cross-compiling on Linux (`scripts/windows/build.sh`): Rust's
`x86_64-pc-windows-gnu` target with Zig 0.16 as C compiler, linker and
dlltool (`scripts/windows/env.sh`), so no Windows machine, MSVC or mingw
install is involved. The runtime is static: `scripts/windows/deploy.py` walks
the PE import tables and fails on any DLL Windows does not ship (none today).
Output: `regina-core-windows-x86_64.zip` (`regina-core.exe`, its copy
`rgn.exe`, `LICENSE`, `THIRD-PARTY-NOTICES`) and
`regina-core-windows-x86_64-setup.exe` (the same binary; double-clicked it
installs per user). CI's `windows` job (`.github/workflows/server.yml`)
cross-builds, runs clippy for the target, tests the release installers with
the zip and runs `scripts/windows/smoke-wine.sh` under a pinned Wine.

- [x] Named-pipe listener at `\\.\pipe\regina-core-<user>-<session>.sock` with
  the DACL / mandatory label of P9, remote clients rejected, first instance
  exclusive; clients check the pipe's server runs as the same user
  (`regina-holder/src/pipe.rs`, `regina-core/src/local.rs`).
- [x] Holders on ConPTY (`conpty\conpty.dll` beside the exe when present, else
  the system's), one job object per terminal (kill on close), pipes for the
  holder protocol (`regina-holder/src/{windows,conpty}.rs`). Holder pipes are
  per user (P5) and recorded in `<state>/holder-pipes` besides the
  `\\.\pipe\` listing (S6).
- [x] `.cmd` shims for `rgn` on PATH (`REGINA_CLI_EXE`, T4) when no `rgn.exe`
  sits beside the core.
- [x] `MachineGuid` as the OS machine id (S2); `core.lock` with `LockFileEx`
  (P8); process tree, parent and names from the Tool Help snapshot (resume
  owner checks, `terminal.process` names, exec timeouts end the tree).
- [x] Zip installs: `install.ps1` and the setup exe (H7), `rgn update` swaps
  by renaming the running binary aside. `rgn machine add --install` to a
  Windows machine (M9) still answers `unsupported`.
- [x] `server status` does not autostart on Windows (C4, quirk 5).
- [x] `rgn attach` on the console: raw VT input and output, UTF-8 code page,
  the size polled (no SIGWINCH).
- Reduced: no signals (SIGNAL 2 types Ctrl+C, any other ends the job),
  FOREGROUND -1, TERMIOS 0, so `terminal.complete` and the foreground facts
  are `unavailable`; process `argv`/`cwd` of other processes are not read (the
  image name only); `terminal.ports` is an empty list; no login records; the
  scope sweep after a lost holder is not needed (the job ends its programs).
- Tested under Wine 11.22 only (headless, `scripts/windows/smoke-wine.sh`):
  autostart over the pipe, a `cmd.exe` program's output and exit code, typed
  input, a planned restart and a crashed core both adopting the held terminal,
  kill, stop, `server status`, the setup into `%LOCALAPPDATA%` and the user
  PATH.
- On a real Windows (GitHub's `windows-latest`, Windows Server 2025,
  `scripts/smoke-core.sh` in `desktop-builds.yml`): the same walk on ConPTY's
  own conhost, the session's and its holder's pipes listed under
  `\\.\pipe\`, the pipe's DACL naming only `NT AUTHORITY\SYSTEM` and the
  user (P9), a planned restart and a killed core both adopting the held
  terminal, and `server status` not starting a core (C4). `install.ps1`, the
  core's setup exe and the app's installer run end to end there too
  (`scripts/windows/smoke-install.sh`). **Still untested**: the mandatory
  label, `rgn attach` in an interactive console (the runner has none), job
  objects breaking away from a parent job, and SmartScreen on the unsigned
  exes.

The desktop app is built on GitHub's `windows-latest`
(`scripts/windows/build-app.sh`): Exact's Windows host
(`mobile/regina/.vendor/exact`, `host/windows/build.mjs`) refuses to build
off Windows, needs the MSVC target, Visual Studio's C++ tools and
redistributable (it copies the Visual C++ runtime found by `vswhere` beside
the exe) and `fxc.exe` from the Windows SDK for its D3D shaders; the runner
image has all of them. libghostty-vt is built by `shared/ghostty-vt`'s
build script with Zig's MSVC target. `scripts/windows/package-app.sh` wraps
the folder in `regina-app-windows-x86_64-setup.exe` (Inno Setup 6,
`packaging/windows/regina-app.iss`: per user, Start menu, uninstaller), which
also runs the release's `regina-core.exe __setup` so the app finds a core.

## Phase 3: the previous tree is gone

- The previous server tree is deleted. What the apps still needed from it
  moved to `shared/`: `shared/regina-wire` (the wire format
  `mobile/crates/regina-client` speaks) and `shared/ghostty-vt` (the safe
  libghostty-vt binding `mobile/crates/regina-vt` links with its `prebuilt`
  feature). Both build from `shared/vendor/ghostty`, the one pinned Ghostty
  checkout. Nothing in the repository depends on the previous tree.
- `server/THIRD-PARTY-NOTICES` lists the libraries built into `regina-core`;
  `scripts/server-notices.sh` regenerates it from `server/Cargo.lock` and
  the texts in `server/notices/`. The release tarball and the Arch packages
  ship it beside `LICENSE`.
