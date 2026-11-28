<p align="center">
  <img src="assets/regina-logo.png" alt="Regina logo" width="180" />
</p>

# Regina

**Open-source Rex based on Herdr** — a native GPU-accelerated terminal workspace manager with **QUIC/UDP transport** and **zero-flash local echo prediction** built for high-latency remote servers (such as Tailscale / Headscale links across continents).

## What Regina Adds

- **QUIC/UDP transport (`core/crates/herdr-core/src/quic/`)**:
  - Built on `quinn` + `rustls` (Ed25519 self-signed cert persisted in the daemon state dir with SHA-256 fingerprint pinning — no CA needed over Tailscale).
  - Requires explicit client authentication (`quic_auth_token`, minimum 16 characters, constant-time verified in a pre-RPC auth preamble on stream 0) before binding `quic_listen` or `tcp_listen` and before any RPC, input, or datagram is dispatched.
  - Tuned for Tailscale / WireGuard (`initial_mtu = 1200`, `min_mtu = 1200`, no PMTU blackholing, 5s keepalive, 30s idle timeout).
  - Ordered input sequence ledger (`SeqLedger`) deduplicates retried keystrokes and enforces contiguous ordering for `KeyDatagram` / mixed datagram-stream sessions while accepting monotonically increasing `INPUT_SEQ` frames on pure reliable streams for rolling-upgrade compatibility; if a holder write fails delivery, cumulative `ack_seq` stops advancing so ACKs never silently retire discarded input. Mixed-version hops automatically downgrade `INPUT_SEQ` to legacy `DATA` when the peer does not advertise `regina_echo`.
  - Automatic QUIC-first dial with seamless SSH fallback, prompt line retirement on writer failure, and a 4 KiB disconnect input buffer that retains sequence identity across reconnects.
  - Includes a zero-extra-dependency pinned-TLS direct TCP transport (`tcp_listen` / `TcpTlsServer` / `dial_tcp_tls`, sharing the same Ed25519 cert pinning and mandatory `quic_auth_token` auth) plus `DatagramClient` and `TransportSelector` library primitives. Stock remote sessions currently use QUIC stream 0 (or SSH fallback) for ordered input and receive `PTY_STATE` over the stream; `tcp_listen` serves separately integrated clients using `dial_tcp_tls` / `TransportSelector`.
- **Zero-flash local echo prediction (`app/src/echo_predict.rs`)**:
  - The remote PTY holder reports live kernel `termios` (`ECHO`, `ICANON`) on attach/handover and state changes, plus cumulative `ack_seq` (confirming daemon/holder-queue acceptance, not PTY write completion or application execution) to the desktop client (`PTY_STATE` / `INPUT_SEQ`).
  - Requires positive first-character echo proof per line after attach, reconnect, Enter/control keys, or unsolicited server output before predicting subsequent printable keystrokes and backspace in the GPUI renderer using normal cell colors (no Mosh-style underline flash); keeps predicted cells visible until matching server output paints (never vanishing early on ACK before paint). Note: a silent mid-line `ECHO`-off transition that occurs after first-character proof and before the next termios sample is an inherent latency-window limitation of client-side prediction.
  - Automatically suppresses and clears prediction on password prompts (`ECHO` off), vim / alternate screens, mouse tracking, Kitty keyboard mode, scrollback view, or IME composition.
  - Silently reconciles against authoritative server frames when they arrive, rolling back cleanly on any mismatch.
- **Focus-aware priority & network-aware throttling (`core/crates/herdr-core/src/{wire.rs,viewers.rs,server.rs}`)**:
  - Focused terminals always drain before background streams; under degraded network conditions (sampled live from `quinn` RTT/loss stats), background streams are paced at 250 ms intervals with an explicit writer deadline timer while the focused terminal stays 100% unthrottled.
  - Window-active state is factored into `wire::FOCUS` from the desktop app, and relayed focus state is restored automatically after remote reattachment.
- **Remote Kitty graphics interception (`core/crates/herdr-core/src/relay/graphics.rs`)**:
  - Disabled by default for security; operators opt in by configuring explicit `kitty_file_rewrite_roots = ["/path/to/allowed"]` in `config.toml`.
  - Zero-allocation fast-path scan intercepts `\x1b_G` `t=f` (file) and `t=t` (temp file) transfers strictly inside authorized canonical roots (capped at 2 MiB raw so rewritten chunks fit inside the 4 MiB viewer queue; `t=t` temp files are verified non-symlink regular files under `temp_dir` with `tty-graphics-protocol` before unlinking) and rewrites them into 4096-byte chunked `t=d` inline base64 frames.
- **Adaptive thread-to-epoll/kqueue PTY reader (`core/crates/herdr-core/src/{platform/unix.rs,holder.rs}`)**:
  - Active PTYs stream on a dedicated fast-path reader thread; after 2s idle, the PTY fd parks in a single shared `PtyIdleReactor` (`epoll` on Linux, `kqueue` on macOS/BSD) freeing the OS thread until bytes arrive. Failed handoffs preserve `PtyIo` ownership and fall back cleanly to active streaming reads.
- **Opt-in OSC 7577 resume ruleset (`core/crates/herdr-core/src/{config.rs,kept.rs,terminals.rs}`)**:
  - Configurable `[[resume_rules]]` in `config.toml` matching `program`, `path`, `cwd_prefix`, and `args_contains` (preserving the last foreground argv on terminal loss). First matching rule wins; unmatched authenticated OSC 7577 records retain legacy allow behavior unless you append a final `{ allow = false }` catch-all rule.

## Repository Layout

- `core/` — Regina daemon & CLI (`herdr-core` + `ghostty-vt` + `quic/` transport + `termios` state reporting).
- `app/` — Regina native desktop app (GPUI + `ghostty-sys` + `echo_predict.rs`).

## Quick Start (Tailscale / Headscale)

### 1. Remote server (`core/`)
On the **remote server**, add `quic_listen` and a shared secret `quic_auth_token` (minimum 16 characters, file mode `0600`) to `~/.config/herdr-core/config.toml` (for example, bound to your Tailscale IP):
```toml
quic_listen = "100.64.x.x:4433"
quic_auth_token = "replace-with-a-random-32-byte-secret"
```
On the **dial-only client machine**, configure the matching `quic_auth_token` in `~/.config/herdr-core/config.toml` (no `quic_listen` is required on a dial-only client).

Start the server daemon (`herdr-core` built from `core/`). On first start it generates an Ed25519 certificate in its state directory and advertises `quic_addr` and `quic_cert_sha256` during `hello` (or pass `--quic-addr` and `--quic-cert-sha256` when adding the machine). Run `hc machine ls --json` to inspect the configured `quic_addr` and `quic_cert_sha256` profile fields; note that if QUIC dialing fails, the supervisor falls back to SSH automatically, so verify live UDP/QUIC traffic (e.g. `ss -u` / firewall counters on your `quic_listen` port) if you need to confirm a live QUIC session rather than SSH fallback.

### 2. Building from source
Requires Rust (see `rust-toolchain.toml`) and Zig 0.16 for `libghostty-vt`:
```bash
# Core daemon & CLI (build this first so the desktop app uses Regina's core)
cd core
git submodule update --init --depth 1
cargo build --release --bin herdr-core
cargo test -p herdr-core --lib

# Desktop app
cd ../app
git submodule update --init --depth 1
cargo build --release --bin herdr-app
```
Point the desktop app at your Regina `herdr-core` binary by adding `"core": "/absolute/path/to/regina/core/target/release/herdr-core"` to the JSON object in `~/.config/herdr-app/settings.json` (on Linux; otherwise first-run setup downloads the upstream Herdr core without `regina_echo` / QUIC).

## Credits

Regina is a fork of **Herdr** — built directly on top of [`herdrdev/herdr-app`](https://github.com/herdrdev/herdr-app) and [`herdrdev/herdr-core`](https://github.com/herdrdev/herdr-core), licensed under Apache-2.0. All credit for the core terminal runtime, GPUI desktop shell, and Ghostty VT integration belongs to the Herdr and Ghostty authors.

## License

Apache-2.0. See [LICENSE](LICENSE).
