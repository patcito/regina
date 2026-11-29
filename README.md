<p align="center">
  <img src="assets/regina-logo.png" alt="Regina logo" width="180" />
</p>

# Regina

**Open-source Rex based on Herdr** — a native GPU-accelerated terminal workspace manager with **QUIC/UDP transport** and **local echo prediction** built for high-latency remote servers (such as Tailscale / Headscale links across continents).

## What Regina Adds

- **QUIC/UDP transport (`core/crates/herdr-core/src/quic/`)**:
  - Built on `quinn` + `rustls` (Ed25519 self-signed cert persisted in the daemon state dir with SHA-256 fingerprint pinning — no CA needed over Tailscale).
  - Requires explicit client authentication (`quic_auth_token`, minimum 16 characters, constant-time verified in a pre-RPC auth preamble on stream 0) before binding `quic_listen` or `tcp_listen` and before any RPC, input, or datagram is dispatched.
  - Tuned for Tailscale / WireGuard (`initial_mtu = 1200`, `min_mtu = 1200`, no PMTU blackholing, 5s keepalive, 30s idle timeout).
  - Direct QUIC clients can opt into ordered keystrokes across stream 0 and datagrams from sequence 1. The framed hello must confirm the offer. The default stream mode accepts increasing legacy offsets and gaps and supports relay attachments. See the [attach protocol](core/schema/README.md#sequenced-input).
  - A sequenced handoff that fails while the holder is lost for good closes the affected viewer; during a holder relink the input is parked and the ACK watermark never covers it (mixed mode keeps it for the retry, stream mode lets later keys through). A reconnecting relay keeps up to 4 KiB of whole unsent input frames. Overflow ends the attachment and discards the buffer. Input already sent on a lost line is never replayed automatically.
  - Includes a zero-extra-dependency pinned-TLS direct TCP transport (`tcp_listen` / `TcpTlsServer` / `dial_tcp_tls`, sharing the same Ed25519 cert pinning and mandatory `quic_auth_token` auth) plus `DatagramClient` and `TransportSelector` library primitives. Stock remote sessions currently use QUIC stream 0 (or SSH fallback) for ordered input and receive `PTY_STATE` over the stream; `tcp_listen` serves separately integrated clients using `dial_tcp_tls` / `TransportSelector`.
- **Local echo prediction for remote terminals (`app/src/echo_predict.rs`)**, mosh style, on by default (`"echo_prediction": false` in the app's `settings.json` turns it off):
  - Printable keys and backspace typed into a terminal on another machine are drawn at once, **underlined**, with the cursor moved past them, instead of after a round trip. The remote output stays authoritative: each frame is compared with the predictions, the remote echo replaces them, and any mismatch drops them all (rollback). The terminal grid itself never holds a predicted key.
  - It uses the core's termios reporting (`PTY_STATE`: `ECHO`, `ICANON`) and the input ACK watermark (`INPUT_SEQ` / `ack_seq`). Nothing is predicted while the remote PTY is in the no-echo state (cooked mode with `ECHO` off: sudo, ssh, passwd, `read -s`, getpass), while its termios state is unknown or invalidated, before the first positive ACK of an attachment, or on a core or relay hop without `regina_echo` (herdr 0.1.19 and other older cores keep plain DATA and no prediction).
  - Line editors (bash readline, zsh, fish) switch `ECHO` and `ICANON` off and echo keys themselves. That is predicted too, under the same rule as everything else: after Enter, Tab, Escape, arrows, control keys, pastes, a mismatch, a mode change or unsolicited output, the next keys are tracked but hidden until the remote echoes one of them exactly where it was predicted. A prompt that echoes nothing or `*` never shows a key. A run also waits until the ACK covers every key sent while nothing was tracked.
  - It falls back to plain remote echo on the alternate screen, with mouse tracking, Kitty keyboard mode, a hidden cursor (TUIs that draw their own, such as Claude Code's input box), scrollback view, IME composition, a resize, at the line's last column, and on any redraw it cannot model (the cursor leaving the row). An unechoed prediction is dropped 2 s after its key was sent, or 500 ms after its ACK.
  - Limit, as in mosh: a program that switches echo off in the middle of a proven line, without any key or output in between, can show the keys typed before the next frame arrives. The OS input method's preedit stays off the terminal canvas.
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
