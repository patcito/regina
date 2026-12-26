<p align="center">
  <img src="assets/regina-logo.png" alt="Regina logo" width="140" />
</p>

<h1 align="center">Regina</h1>

<p align="center">
  <strong>The open-source, zero-latency terminal workspace for remote machines and coding agents.</strong>
</p>

<p align="center">
  <a href="https://patcito.github.io/regina/">Website</a> ·
  <a href="https://patcito.github.io/regina/docs/">Documentation</a> ·
  <a href="https://patcito.github.io/regina/docs/cli/">rgn CLI</a> ·
  <a href="https://patcito.github.io/regina/docs/network/">Tailscale &amp; Headscale</a> ·
  <a href="https://github.com/patcito/regina/releases/latest">Releases</a>
</p>

---

Regina is written from scratch: a Rust terminal multiplexer and server (`regina-core`) paired with native desktop and mobile apps built in one codebase with **Exact** (Linux, macOS, Windows, Android, and iOS).

Run shells and coding agents on any machine, pick up the exact same session from your desk or your phone, and type over cross-continental links with 0ms local echo.

## Highlights

- **Zero-latency local echo over QUIC** — `regina-core` (`quinn` + `rustls`, Ed25519 certificate pinning, constant-time `quic_auth_token` auth) is tuned for Tailscale and Headscale (`initial_mtu = 1200`, 5s keepalive, focus-aware stream priority, plus pinned-TLS TCP and SSH fallback). Mosh-style local echo prediction (`shared/echo-predict`) renders keystrokes immediately in shells and agent prompts (Claude Code, Codex, Gemini, opencode, and more).
- **Written from scratch with Exact & `libghostty-vt`** — GPU-accelerated terminal rendering powered by Ghostty's `libghostty-vt`, with Linux, macOS, Windows, Android, and iOS apps sharing one Exact codebase. Each viewer lays out its own screen cleanly without reflowing the other device's grid ([docs/viewer-size.md](docs/viewer-size.md)).
- **Persistent PTY holder** — Sessions run inside a lightweight single-loop holder (`regina-holder`), surviving core restarts, upgrades, and network drops.
- **Host-aware remote files** — Regina always knows which host each pane belongs to. Ctrl/Cmd-click any printed path on desktop to open it locally without manual `scp`, or tap paths on mobile to browse and view files directly on the remote host ([docs/file-links.md](docs/file-links.md), [docs/file-manager.md](docs/file-manager.md)).
- **Agents sidebar (`Working` · `Blocked` · `Done`)** — Track coding agents across every machine in one sidebar, surface approval prompts immediately, follow light/dark themes automatically ([docs/agent-theme.md](docs/agent-theme.md)), and resume lost agent sessions via OSC 7577 rules ([scripts/agent-resume/README.md](scripts/agent-resume/README.md)).
- **Scriptable `rgn` CLI & Agent Skills** — Start named background jobs, read screens and scrollback as JSON, send keystrokes, wait on command exit codes via OSC 133, manage persistent port forwards (`rgn forward`), and hand agents `rgn --skill` or the hosted [Setup](https://patcito.github.io/regina/docs/regina-setup/SKILL.md) and [Operator](https://patcito.github.io/regina/docs/regina-operator/SKILL.md) skills.
- **Telegram bridge & open-source event stream** — Link any tab to a Telegram chat to receive status updates, errors, and approval prompts (with automatic secret redaction), and reply straight back into the session ([docs/telegram-bridge.md](docs/telegram-bridge.md)).

## Install

Install **Regina Core** (server + `rgn` CLI) on each machine that runs terminals, and the **Regina app** on the devices you use to view and control them.

### Arch Linux (AUR)

```bash
# Prebuilt binaries
yay -S regina-core-bin regina-app-bin

# Or build from source
yay -S regina-core regina-app
```

### Linux & macOS

```bash
curl -fL https://github.com/patcito/regina/releases/latest/download/install.sh -o install-regina.sh
sh install-regina.sh
```

- **Linux desktop app (x86_64):** download `regina-exact-linux-x86_64.tar.gz` from [Releases](https://github.com/patcito/regina/releases/latest), unpack it, and run `./install.sh`.
- **macOS desktop app:** set `REGINA_INSTALL_APP=1` when running `install-regina.sh`.

### Windows

```powershell
irm https://github.com/patcito/regina/releases/latest/download/install.ps1 | iex
```

Or download the Windows core and desktop installers directly from [GitHub Releases](https://github.com/patcito/regina/releases/latest).

### Android & iOS

- **Android (APK sideload):** [Download the APK](https://github.com/patcito/regina/releases/latest) (`regina-<version>-android.apk` and `regina-<version>-android.apk.sha256`). Verify the file checksum and signing certificate before installing:

  ```bash
  sha256sum -c regina-<version>-android.apk.sha256
  apksigner verify --print-certs regina-<version>-android.apk
  ```

  Expected SHA-256 signing certificate fingerprint:

  ```text
  37:49:B7:6D:F2:38:25:10:E3:BE:EA:3D:28:D0:EE:3B:F6:6D:2A:E9:37:00:72:95:A1:D5:A2:FE:D2:0E:9E:F6
  ```

  Play Store and GitHub builds are signed with different keys, so pick one source (switching requires uninstalling and pairing again).

- **iOS:** Install a signed build (see [mobile/README.md](mobile/README.md)), or compile and sideload Regina onto an iPhone from source using the [iOS Install Agent Skill](https://patcito.github.io/regina/docs/regina-ios-install/SKILL.md), then pair your phone to any running core with `rgn pair`.

## Quick Start

### Start a local session

```bash
rgn server start
rgn run --name workspace --bg -- bash
rgn attach workspace
```

### Connect over Tailscale / Headscale (QUIC)

On your remote host, configure `~/.config/regina-core/config.toml` (mode `0600`):

```toml
quic_listen = "100.64.x.x:4433"
quic_auth_token = "replace-with-a-random-32-byte-secret"
```

Start `regina-core` (`rgn server start`), then pair your phone or add the machine from desktop/CLI:

```bash
# Pair Android / iOS via QR code (can also auto-configure Tailscale QUIC)
rgn pair --setup

# Add a remote machine from another host
rgn machine add --name buildbox user@buildbox
rgn run --on buildbox --name tests --bg -- cargo test
```

See the full guides on the website:
- [Quick start & installation](https://patcito.github.io/regina/docs/)
- [Desktop guide](https://patcito.github.io/regina/docs/desktop/)
- [Mobile guide](https://patcito.github.io/regina/docs/mobile/)
- [CLI & Agent Skills](https://patcito.github.io/regina/docs/cli/)
- [Tailscale & Headscale networking](https://patcito.github.io/regina/docs/network/)

## Repository Layout

- `server/` — Rust `regina-core` daemon, `regina-holder` PTY holder, and `rgn` CLI ([docs/rewrite/ARCH.md](docs/rewrite/ARCH.md)).
- `mobile/` — Native Linux, macOS, Windows, Android, and iOS apps built with Exact ([mobile/README.md](mobile/README.md)).
- `shared/` — Shared Rust crates: `regina-echo` (`shared/echo-predict`), `regina-wire`, and `libghostty-vt` bindings (`ghostty-sys`, `ghostty-vt`) backed by `shared/vendor/ghostty`.
- `website/` — Static website, interactive demos, documentation, and agent skills deployed to [patcito.github.io/regina](https://patcito.github.io/regina/).
- `docs/` — Architecture, protocol compatibility, local echo, file links, and integration specs.

## Building from Source

Requires Rust (see `rust-toolchain.toml`) and Zig 0.16 for `libghostty-vt`:

```bash
git submodule update --init --depth 1 shared/vendor/ghostty
cargo build --release --manifest-path server/Cargo.toml -p regina
cargo test --manifest-path server/Cargo.toml
scripts/check-mobile.sh
```

See [mobile/README.md](mobile/README.md) for building and packaging the Exact desktop and mobile apps (`scripts/mobile/package-linux` for the Linux tarball).

## Credits

Terminal emulation is powered by Ghostty's `libghostty-vt` (MIT); all credit for it belongs to the Ghostty authors.

## License

Apache-2.0. See [LICENSE](LICENSE).

See `docs/` for architecture and build notes.
