# Regina server rewrite: proposed architecture (ARCH)

Companion to `COMPAT.md` (the contract) and the conformance suite. This is a
proposal for phase 2: it says what to build, in what shape, how fast it must
be, and what of the legacy design to leave behind. Where it conflicts with
COMPAT, COMPAT wins.

## 1. Goals

1. **100% compatible**: `docs/rewrite/conformance/run.sh <new binary>` passes,
   every MUST in COMPAT holds, the apps and 0.1.x cores on the other end of a
   line cannot tell the difference.
2. **Clean room and open**: no code, structure or names copied from the legacy
   sources of the previous server beyond what COMPAT fixes as a wire or file contract.
3. **Simpler**: one emulator mode, one input path, one output scheduler, one
   state writer; fewer threads and processes; a small number of crates with
   pure (I/O-free) protocol code that tests without processes.
4. **Faster and leaner**: the numbers in section 2.

## 2. Performance goals

Legacy baseline measured with `tests/perf.rs` against a release build of
0.1.39 (local socket). Targets are for the same test on the same machine.

| metric | legacy 0.1.39 (release) | target |
|---|---|---|
| `server start` until the socket answers (no terminals) | 12-13 ms | ≤ 10 ms |
| idle RSS, core (no terminals) | 7.9 MiB | ≤ 6 MiB |
| RSS with 50 idle 120x40 shells, core + holders | 9.2 + 9.3 = 18.5 MiB | ≤ 14 MiB |
| extra RSS for 10 000 lines of 120-column history | +2.4 MiB core, +0.7 MiB holder | ≤ +1.5 MiB in all |
| attach to first DATA, 10k history (history in paint / deferred) | 5.1-5.3 ms / 4.5-4.6 ms | ≤ 3 ms / ≤ 1 ms |
| keystroke echo round trip through `cat`, local framed, p50 / p99 / max | 72-76 µs / 109-115 µs / ~270 µs | ≤ 60 µs / ≤ 100 µs / ≤ 250 µs |
| `server restart` handover with 51 terminals | 26 ms | ≤ 20 ms |
| idle CPU with 50 terminals and no subscriber | foreground polled every 500 ms per terminal | no periodic wake-ups for idle terminals nobody watches |

The legacy server is already fast; the rewrite must **not regress any row**
(that is the hard requirement) and should reach the targets. Measure with the
same test on the same machine; the numbers above come from two runs of
`tests/perf.rs` on the phase 1 VM (debug builds are ~2-5x slower and not
comparable).

Latency rule: a keystroke never waits behind output, history, another
terminal's work or the state writer. The input path is: socket read → decode
→ terminal actor → holder write, with no allocation on the hot path and no lock
shared with output.

## 3. Process model

Keep the three-role model, because it is what makes programs survive core
restarts and crashes (COMPAT H1):

```
   apps / rgn CLI / other cores
        |  (unix socket | QUIC | TLS-TCP | ssh stdio via `rgn connect`)
   +----v-------------------------------+
   | core  (regina-core serve)           |   one per session, holds core.lock
   |  transports -> connections -> api  |
   |  terminal actors (emulator, viewers)|
   |  registry + state writer, events   |
   +----+-------------------------------+
        | holder protocol (unix socket / pipe)
   +----v-----------+   +---------------+
   | holder (hold)  |   | older holder  |  draining, adopted at start
   | PTYs, programs |   | (H2)          |
   +----------------+   +---------------+
```

- **Holder**: a small, boring process: one epoll/kqueue loop over its PTYs and
  its core socket, a 1 MiB tail per terminal, termios sampling, spawn, signal,
  resize. No threads per PTY (legacy runs a thread per active PTY plus an idle
  reactor; drop that). It speaks the H2 protocol; if Pat picks Q-1 (a) or (b)
  it must interoperate with 0.1.39 holders and cores exactly as H2 describes.
- **Core**: one tokio runtime. Multi-threaded is fine but not required; the
  design below avoids a global lock either way.

## 4. Core internals

### 4.1 Actors instead of one big lock

Legacy keeps all state behind one mutex and wakes connection writers through
it. Proposed:

- **Terminal actor** (one task per terminal): owns the emulator, status
  records, viewers of that terminal and their outboxes, the input gate (drafts,
  agent typing), the INPUT_SEQ watermark. Receives: holder output, viewer
  frames, API commands. Emits: frames into viewer outboxes, events.
- **Connection task** (one per client connection): decodes frames, routes
  channel-0 calls to the API (each call its own task, so slow calls never block),
  routes stream frames to the owning terminal actor by channel. A writer
  half drains its outboxes by priority (control, focused, others) and credit.
- **Registry**: an index (id, name → actor handle) plus the persistent records,
  owned by one task; reads served from a snapshot (`Arc` swap) so `terminal.list`
  never waits on a busy terminal.
- **Event bus**: a broadcast of `(seq, event)` with per-subscriber bounded
  queues; overflow turns into `missed` (COMPAT E1).
- **State writer**: one task, coalesces writes per file (2 s), atomic rename,
  `doc.set` and acknowledged mutations await their flush.
- **Machine lines**: one task per added machine (dial, supervise, mirror,
  relay); relayed viewers are ordinary outbox consumers.

### 4.2 Output path

Holder OUTPUT → terminal actor: feed the emulator (always on, see 4.3), run the
query answerer (answers go back to the holder as INPUT before anything else),
strip answered queries, then append the bytes to each viewer outbox as a shared
`Bytes` (no copy per viewer). Each outbox tracks credit, a 4 MiB behind-limit
(on overflow: drop and schedule a repaint), pending PTY_STATE and RESIZE
markers, and deferred-history state. The connection writer pulls frames.

### 4.3 One emulator mode

Every terminal has a libghostty-vt emulator from its first byte (subject to
Q-4). This removes the legacy "raw ring" mode and every behaviour difference
it causes (COMPAT quirk 7), and makes paints, `terminal.read`, query answers,
deferred history and parking uniform. Memory is kept down by storing history
compactly (the emulator's own compressed pages, or our own run-length rows if
the emulator cannot), not by avoiding the emulator.

### 4.4 Input path

One function handles DATA, AUTOMATIC_INPUT, INPUT_SEQ and KeyDatagrams: a
per-attachment sequencer (stream-only or mixed contract, COMPAT W9) feeding
the terminal actor's input gate, which writes to the holder. The ACK watermark
is advanced right after the gate accepts. EchoSync datagrams and PTY_STATE are
emitted from the same watermark.

### 4.5 Transports

All four transports produce the same `Connection` (a byte reader, a byte writer,
plus for QUIC an optional datagram sender and a uni-stream opener). The plain /
framed protocol code is transport-agnostic. QUIC with quinn, TLS-TCP with
tokio-rustls, both rustls ring, TLS 1.3, ALPN `regina/1`, pinned self-signed
Ed25519 certificate (COMPAT D).

## 5. Crate and module layout

One binary `regina-core` (plus the `rgn` link). Workspace `server/` (new tree,
no dependency on the previous server):

| crate | content | I/O |
|---|---|---|
| `regina-proto` | frame and datagram codecs, auth preamble, pairing links, hello negotiation, JSON-RPC envelopes and error kinds, the OpenRPC document (`fixtures/openrpc.json` embedded and served by `rpc.discover`), API param/result types | none |
| `regina-vt` | the emulator wrapper: feed, paint, history chunks, query answers, OSC 7501 / 7577 scanners, key and mouse encoders | none |
| `regina-holder` | holder protocol codec (H2) and the holder process (PTY spawn, epoll loop, tails) | PTY, socket |
| `regina-core` | paths, config, state files, registry, terminal actors, viewers/outboxes, events, docs, input gating, transports, machine lines, relays, forwards, platform glue (systemd-run, launchd, Windows) | yes |
| `regina-cli` | argument parsing, autostart, `connect`, `attach` (tty), human/JSON output, `pair`, `update`, `machine add/login/update` | yes |
| `regina` (package; bin `regina-core`) | `main`: dispatch argv to cli / `serve` / `hold` / `__resume` | |

Rules: protocol and decision code stays in the I/O-free crates and is unit
tested there; platform `cfg` only in a `platform` module of `regina-core`;
files under ~800 lines.

## 6. What to drop or simplify

Each item is MAY in COMPAT (internal or dead), so dropping it changes nothing
a client can see:

- The raw-ring output mode and its separate query scanner (one emulator mode).
- Thread-per-PTY readers and the idle reactor in holders (one event loop).
- Encrypted parking of idle screens (`parked/`, ChaCha20-Poly1305 with a
  per-process key): replace with compact in-memory history; revisit only if
  memory targets fail.
- `kitty_file_rewrite_roots` file rewriting code (never active in 0.1.39), unless
  Q-7 says implement.
- Client-side library pieces that lived in the server crate (`TransportSelector`,
  `DatagramClient`, `dial_tcp_tls` helpers): clients have their own.
- Foreground and port polling for terminals nobody watches: poll only while a
  subscriber or a waiting call needs it (legacy already gates ports; extend to
  foreground, keeping `foreground` correct when asked for by `terminal.get`).
- systemd < 240 fallbacks (`--service-type=simple`, `journal` stderr wrapper)
  only if Pat confirms no target runs systemd < 240.
- `terminal.read` stitching by injecting wheel events (keep the fields; Q-13).
- `rgn script` (Lua) if Q-8 says so.
- Legacy-only migrations that no longer exist on disk anywhere: 32-hex holder
  socket names and the bare `<session>.holder.sock` (keep reading them only if
  Q-1 requires adoption).

Keep, even though they look odd, because COMPAT fixes them: the `rgn` version
prefix, the byte-exact SSH dial line, `regina-core` paths and names,
`regina_seq_v2` in features, PING on non-QUIC lines only, CAN at the start of
every paint, `{"stopped":true}` replies, exit codes.

## 7. Phase 2 plan (suggested order)

1. `regina-proto` + the conformance codec cross-checked (frame bytes in
   `fixtures/wire/*.hex`).
2. Paths, config, `serve` with `core.lock`, plain JSON-RPC, `hello`,
   `server.*`, `rpc.discover`, CLI skeleton with autostart and exit codes
   → `tests/cli.rs` C1-C4, `tests/api.rs` A1-A4.
3. Holder + terminal actors + `terminal.run/list/get/read/kill/rm`, events,
   docs → rest of `api.rs`.
4. Framed mode, attach, outboxes, credit, history, INPUT_SEQ → `framed.rs`.
5. QUIC and TLS-TCP, keys, datagrams, uni streams, pairing → `direct.rs`,
   `cli.rs` C12.
6. State compatibility, restart handover, kept terminals → `state.rs`
   (and H2 adoption per Q-1).
7. Machines: dial, mirror, relay, puts, tunnels → `machines.rs`.
8. Agent features (send gating, notes, templates, wait children, interrupt),
   update/install, macOS and Windows per Q-12/Q-13.
9. `tests/perf.rs` against the targets in section 2.

## 8. Risks

- **Emulator fidelity**: paints and query answers must match what apps expect;
  keeping libghostty-vt (the same emulator the apps use) removes most of the
  risk (Q-4).
- **Cross-version adoption** (Q-1): the snapshot format ties exact screens to
  one Ghostty version; recommend accepting `inexact` once.
- **Relay edge cases** (M7) are the least tested part of the suite; port the
  scenarios from COMPAT M7 into tests early.
- **Windows** (pipes ACLs, ConPTY, job objects) is untested by the suite.

## 9. Reproducing the baseline

```
cargo build --release --manifest-path server/Cargo.toml -p regina      # needs Zig 0.16
docs/rewrite/conformance/run.sh server/target/release/regina-core \
    --release --test perf -- --ignored --nocapture --test-threads=1
```

The same command with a previous release's binary gives the baseline. Raw output
of the phase 1 runs (two runs, release 0.1.39):

```
PERF idle_rss_kib core=7944 holders=0
PERF rss_50_idle_shells_kib core=9320 holders=9304
PERF rss_with_10k_history_kib core=11752 holders=10024
PERF attach_10k_history deferred=false first_data_ms=5.07
PERF attach_10k_history deferred=true first_data_ms=4.62 ready_ms=4.62
PERF echo_rtt_local_us p50=72 p99=115 max=275
PERF restart_51_terminals_ms 26
---
PERF idle_rss_kib core=7864 holders=0
PERF rss_50_idle_shells_kib core=9220 holders=9484
PERF rss_with_10k_history_kib core=11672 holders=10200
PERF attach_10k_history deferred=false first_data_ms=5.32
PERF attach_10k_history deferred=true first_data_ms=4.49 ready_ms=4.49
PERF echo_rtt_local_us p50=76 p99=109 max=269
PERF restart_51_terminals_ms 26
start (server start, 5 runs): 13 13 12 12 12 ms
```
