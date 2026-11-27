<p align="center">
  <img src="assets/regina-logo.png" alt="Regina logo" width="180" />
</p>

# Regina

**Open-source Rex based on Herdr** — a native GPU-accelerated terminal workspace manager with **QUIC/UDP transport** and **zero-flash local echo prediction** built for high-latency remote servers (such as Tailscale / Headscale links across continents).

## What Regina Adds

- **QUIC/UDP transport (`core/crates/herdr-core/src/quic/`)**:
  - Built on `quinn` + `rustls` (Ed25519 self-signed cert persisted in the daemon state dir with SHA-256 fingerprint pinning — no CA needed over Tailscale).
  - Tuned for Tailscale / WireGuard (`initial_mtu = 1200`, `min_mtu = 1200`, no PMTU blackholing, 5s keepalive, 30s idle timeout).
  - Dual-plane wire protocol: reliable QUIC stream 0 carries the framed JSON-RPC / scrollback / bulk VT stream, while RFC 9221 QUIC Datagrams carry interactive keystrokes (`KeyDatagram`) and low-latency echo sync frames (`EchoSyncDatagram`) with zero head-of-line blocking, sequence deduplication, and retransmission.
  - Automatic QUIC-first dial with seamless SSH fallback, plus a 4 KiB disconnect input buffer so keystrokes typed during brief drops are flushed on reconnect instead of discarded.
- **Zero-flash local echo prediction (`app/src/echo_predict.rs`)**:
  - The remote PTY holder reports live kernel `termios` (`ECHO`, `ICANON`) and `ack_seq` to the desktop client (`PTY_STATE` / `INPUT_SEQ`).
  - Predicts printable keystrokes and backspace immediately in the GPUI renderer using normal cell colors (no Mosh-style underline flash) and offsets the cursor locally.
  - Automatically suppresses and clears prediction on password prompts (`ECHO` off), vim / alternate screens, mouse tracking, Kitty keyboard mode, scrollback view, or IME composition.
  - Silently reconciles against authoritative server frames when they arrive, rolling back cleanly on any mismatch.
- **Focus-aware priority, network-aware throttling & pinned-TLS TCP (`core/crates/herdr-core/src/{wire.rs,viewers.rs,quic/tcp.rs}`)**:
  - Focused terminals always drain before background streams; under degraded network conditions (sampled live from `quinn` RTT/loss stats), background streams are paced while the focused terminal stays 100% unthrottled.
  - Window-active state is factored into `wire::FOCUS` from the desktop app so inactive OS windows don't keep background panes prioritized.
  - Includes a zero-extra-dependency pinned-TLS direct TCP transport (`TcpTlsServer` / `dial_tcp_tls`, sharing Ed25519 certs + SHA-256 pinning) and `TransportSelector` for QUIC ↔ direct TLS-TCP migration decisions.
- **Remote Kitty graphics interception (`core/crates/herdr-core/src/relay/graphics.rs`)**:
  - Zero-allocation fast-path scan intercepts `\x1b_G` `t=f` (file) and `t=t` (temp file) transfers on remote hosts, reads bounded files (<= 16 MiB, safely unlinking spec temp files), and rewrites them into 4096-byte chunked `t=d` inline base64 frames so Kitty graphics work over remote links.
- **Adaptive thread-to-epoll/kqueue PTY reader (`core/crates/herdr-core/src/{platform/unix.rs,holder.rs}`)**:
  - Active PTYs stream on a dedicated fast-path reader thread; after 2s idle, the PTY fd parks in a single shared `PtyIdleReactor` (`epoll` on Linux, `kqueue` on macOS/BSD) freeing the OS thread until bytes arrive.
- **Opt-in OSC 7577 resume ruleset (`core/crates/herdr-core/src/{config.rs,kept.rs}`)**:
  - Configurable `[[resume_rules]]` in `config.toml` matching `program`, `path`, `cwd_prefix`, and `args_contains` to explicitly allow, deny, or override restart commands across daemon restarts.

## Repository Layout

- `core/` — Regina daemon & CLI (`herdr-core` + `ghostty-vt` + `quic/` transport + `termios` state reporting).
- `app/` — Regina native desktop app (GPUI + `ghostty-sys` + `echo_predict.rs`).

## Quick Start (Tailscale / Headscale)

### 1. Remote server (`core/`)
Add `quic_listen` to your Regina daemon config (for example, bound to your Tailscale IP):
```toml
quic_listen = "100.64.x.x:4433"
```
Start the daemon. On first start it generates an Ed25519 certificate in its state directory and advertises `quic_addr` and `quic_cert_sha256` during `hello` (or pass `--quic-addr` and `--quic-cert-sha256` when adding the machine).

### 2. Building from source
Requires Rust (see `rust-toolchain.toml`) and Zig 0.16 for `libghostty-vt`:
```bash
# Core daemon & tests
cd core
git submodule update --init --depth 1
cargo test -p herdr-core --lib

# Desktop app
cd ../app
git submodule update --init --depth 1
cargo build --release --bin herdr-app
```

## Credits

Regina is a fork of **Herdr** — built directly on top of [`herdrdev/herdr-app`](https://github.com/herdrdev/herdr-app) and [`herdrdev/herdr-core`](https://github.com/herdrdev/herdr-core), licensed under Apache-2.0. All credit for the core terminal runtime, GPUI desktop shell, and Ghostty VT integration belongs to the Herdr and Ghostty authors.

## License

Apache-2.0. See [LICENSE](LICENSE).
