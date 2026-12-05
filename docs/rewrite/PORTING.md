# Regina server: porting notes

Phase 2 implements the server for Linux (x86_64 and aarch64). macOS and
Windows keep compiling: their code paths are behind `cfg` in
`server/crates/regina-core/src/platform.rs`, `paths.rs`, `store.rs`,
`resume.rs`, `regina-holder` and `regina-cli`, and do the reduced thing
listed here. Each item names the COMPAT rule it owes.

## macOS

- [ ] Autostart as a one-shot launchd job in `gui/<uid>` with label
  `app.regina.core.<pid>.<nanos>`, env and rlimits handed over a private
  socket, `--regina-launchd` on the core side (H4). Today: plain `setsid`.
- [ ] `--regina-install-bundle <src> <dest>` and the `Regina Core.app` bundle
  layout under `~/.local/share/regina-core/` (H4, H7). Today: a stub.
- [ ] Process facts (`foreground`, `terminal.process`, `terminal.complete`,
  resume owner checks) through libproc / `proc_pidinfo` instead of `/proc`
  (A5, T8). Today: no foreground, so `complete` is `unavailable`.
- [ ] `terminal.ports` through `lsof` (A5). Today: an empty list.
- [ ] Login records through `utmpx` (T4) are written but untested.
- [ ] `host_id` uses the OS machine id (`IOPlatformUUID`, via `ioreg`) (A3).

## Windows

- [ ] Named-pipe listener at `\\.\pipe\regina-core-<user>-<session>.sock` with
  the DACL / mandatory label of P9; the core's accept loop is Unix-socket only.
- [ ] Holders on ConPTY (`conpty\conpty.dll` beside the exe when present), one
  job object per terminal, pipe sockets for the holder protocol (H1, H4).
- [ ] `.cmd` shims for `rgn` on PATH (`REGINA_CLI_EXE`, T4).
- [ ] `MachineGuid` as the OS machine id (S2).
- [ ] Zip installs and `install.ps1` for `rgn update` and `machine add
  --install` (H7, M9). Today: `unsupported`, and the release's `install.ps1`
  (`packaging/install/install.ps1.in`) only says Windows is not supported yet;
  `scripts/release-installers.sh` refuses a `regina-core-windows-*` archive
  until a real one is written.
- [ ] `server status` must not autostart on Windows (C4, quirk 5).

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
