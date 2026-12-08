# Regina mobile (iOS and Android)

Status: **phase 2 in progress (integration, and first runs on an Android
emulator and an iOS simulator).** Phase 0 laid the foundation
(libghostty-vt for the phones, the Exact app scaffold, the release pipeline)
and phase 1 built every screen of `DESIGN.md`, the terminal (model, GPU
canvas, input, echo prediction shared with the desktop) and the client that
pairs with a host and talks to regina-core. Phase 2 binds the screens' backend
and the terminal canvas to that client ([The integration](#the-integration-phase-2)),
keeps one host store, and was run on a real Android 14 emulator (QR-less deep
link pairing, QUIC and the TCP+TLS fallback, a live shell, the grid re-fitting
after a rotation, reconnect after a core restart, screenshots) and on an EAS
iOS simulator (the screens, Demo Mode, Settings). What was not verified is
listed at the end of [The integration](#the-integration-phase-2); the bug
reports from those runs are in the phase 2 report, not here.

The phone apps are portrait only
([The screens](#the-screens-phase-1-lane-c), "Portrait only").

```
mobile/
  regina/            the Exact app (app.json, app.contract, data/ crate, gpu/ module, assets/)
    app.contract       every screen; terminal.contract the terminal canvas
    app.forma          Regina's icon set (assets/icons, drawn by tools/make-icons.mjs)
    assets/icon.png    the app icon, iOS (app.json "icons", "any"); icon-adaptive.png is
                       Android's adaptive and themed icon ("maskable monochrome"); both
                       made by ../scripts/gen-icons.sh from the logo, see assets/icons/README.md
    app.test.contract  the screens' tests, run headless on the Linux host
    tools/             make-icons.mjs, screenshots.sh
  crates/regina-app/ the app's state: the Backend seam, the mock, the regina-client
                     adapter, pairing, settings, themes (no UI, plain cargo test)
  regina/data/src/wire.rs   the screens' client and the canvas's links over regina-client
  crates/regina-vt/  libghostty-vt's render state over the shared ghostty-vt binding: VT bytes in, a grid out
  crates/regina-frame/     the frame the canvas draws, its codec, canvas messages, themes, gestures (no libghostty)
  crates/regina-terminal/  one attached terminal: stream in, frame out, keys/touches/pastes back, echo prediction
  crates/regina-render/    a frame as quads over a glyph atlas, the WGSL shader, the same picture on the CPU
  crates/regina-client/  the regina-core client (QUIC, TCP fallback, pairing, the polled port)
  patches/           the patch that lets ghostty's build target iOS from Linux
  EXACT_SDK_PIN      the expo/exact commit every build uses
  DESIGN.md          the UI spec for phase 1 on
  libs/              build output of scripts/build-mobile-libs.sh   (gitignored)
  dist/              build output of scripts/mobile/build-native      (gitignored)
  .build/            scratch: staged sources, SDKs, caches           (gitignored)
scripts/build-mobile-libs.sh   cross-compiles libghostty-vt per target
scripts/check-mobile.sh        clippy -D warnings and tests of mobile/crates/* (run on vm-ft, not in CI)
scripts/mobile/                fetch-exact, preflight, build-native, sign-ios, upload
```

Phase 0 changed nothing in the core. Phase 1's transport added the
wire-format crate `shared/regina-wire` (the protocol is unchanged), a
stateless `pair` command that prints what is already configured, and a QUIC
close when the core stops. No API method, auth path or state file is added.

Phase 1's terminal lane shares more, outside
`mobile/`: `shared/ghostty-vt` (the one safe libghostty-vt binding; its
`prebuilt` feature links `mobile/libs`), `shared/echo-predict` (crate
`regina-echo`, the echo prediction) and the terminal fonts in
`mobile/assets/fonts`. Without the `prebuilt` feature it builds the library
with Zig (see [The terminal](#the-terminal), "Tests").

## Architecture

### The app framework: Expo Exact, no React Native

The app is an [Exact](https://github.com/expo/exact) app, pinned to the commit
in `EXACT_SDK_PIN` and fetched into the gitignored `regina/.vendor/exact` by
`scripts/mobile/fetch-exact`. Exact draws UIKit views on iOS and its own
hardware-accelerated Material canvas on Android, from one source:

- `regina/app.contract` is the UI, in Exact's Contract language: routes, lists,
  sheets, buttons. It is laid out for the five screens in `DESIGN.md` (home,
  connect sheet, terminal, settings, switcher).
- `regina/data/` is a **Rust data crate** (`app.json` `rust.data`): it answers
  the view's sources from `crates/regina-app` ("The screens" below). Exact
  compiles it into every host binary (the iOS app and the Android app's
  native library) and also boots it on the build machine to bake first-frame
  answers into the plan; a baked answer is not asked again on the device. So
  every live source answers a "not ready" placeholder at the clock's zero
  (the bake's and the first frame's arguments) and reads nothing, and the
  `engine` source (libghostty-vt's proof of life, shown in Settings › About)
  answers `DeferredAtBake` off Android and iOS, so the phone runs the
  library linked into its own binary.
- There is no `app.ts`, so no JavaScript engine ships in the app.

### How the terminal engine gets into the app

libghostty-vt is ghostty's VT engine with a C ABI, the same one the core
uses (the core through `shared/ghostty-sys`, the apps through
`shared/ghostty-vt`). It is built by Zig from the `shared/vendor/ghostty`
submodule.

1. `scripts/build-mobile-libs.sh` cross-compiles it into a **static library**
   per target, `mobile/libs/<target>/lib/libghostty-vt.a`:

   | target | Zig target | Rust target | what uses it |
   |---|---|---|---|
   | `android-arm64` | `aarch64-linux-android.29` | `aarch64-linux-android` | phones |
   | `android-x86_64` | `x86_64-linux-android.29` | `x86_64-linux-android` | the emulator |
   | `ios-arm64` | `aarch64-ios` | `aarch64-apple-ios` | iPhone, iPad |
   | `ios-sim-arm64` | `aarch64-ios-simulator` | `aarch64-apple-ios-sim` | the simulator on Apple silicon |
   | `macos-arm64` | `aarch64-macos` | `aarch64-apple-darwin` | the Mac app, Apple silicon |
   | `macos-x86_64` | `x86_64-macos` | `x86_64-apple-darwin` | the Mac app, Intel |
   | `host` | `x86_64-linux-gnu` | `x86_64-unknown-linux-gnu` | the build-time bake and the tests |

   An x86_64 iOS simulator slice is not built: it only serves Intel Macs, and
   every build here happens on Linux, where no simulator runs anyway.

   Android needs an NDK (found under `ANDROID_HOME`, it gives ghostty the
   bionic sysroot). iOS needs Apple's SDK: on Linux, the iPhoneOS and
   iPhoneSimulator SDKs inside a swift-sdk artifact bundle (the
   `darwin.artifactbundle` Exact's own iOS cross-build uses, named by
   `GHOSTTY_APPLE_SDK` or `EXACT_APPLE_SDK`). Ghostty's build refuses non-macOS
   Apple targets off a Mac (`error.XcodeiOSSDKNotFound`), so the script copies
   the sources into `mobile/.build/ghostty-src` and applies
   `patches/0001-ios-cross-sdk.patch` there; `shared/vendor` is never modified.
   The patch makes two changes: `pkg/apple-sdk/build.zig` takes the SDK from
   `GHOSTTY_APPLE_SDK` as the target's libc (through Zig's Apple compatibility
   headers, which Xcode 27's `math.h` needs) instead of failing, and
   `src/build/GhosttyLibVt.zig` adds the SDK paths for any Apple target rather
   than only when the build machine is a Mac.

   The macOS targets need none of this: Zig bundles the macOS headers, so
   they build with no Apple SDK, and from the **unpatched** submodule
   (`mobile/.build/ghostty-src-pristine`; the iOS patch makes Zig look for a
   libSystem that is not there). The memset step below applies to them too.

   One more Mach-O step: the archive bundles Zig's compiler_rt, which on
   Mach-O defines `memset` strongly next to ghostty's own fast `memset`
   (`src/quirks_memset.zig`; on ELF compiler_rt's is weak). The iOS app link
   loads every member and stopped on `ld64.lld: error: duplicate symbol:
   memset`, so the script weakens, with `llvm-objcopy --weaken-symbol`, each
   symbol compiler_rt.o shares with another member, and the verification
   refuses any iOS archive that still defines a symbol strongly twice.

   Every output is verified before it counts: each object in each archive is
   checked with `file` (ELF aarch64 or x86-64 for Android, Mach-O arm64 for iOS)
   and, for iOS, with `llvm-objdump` that its `LC_BUILD_VERSION` platform is
   `ios` or `iossimulator`. `--verify-only` re-runs those checks. The script
   also assembles `libs/libghostty-vt.xcframework` from the two iOS slices,
   for a Swift module should one ever need the library directly.

2. `crates/regina-vt` links that archive (its `build.rs` maps the Rust target
   to the `libs/` directory) and wraps the render-state API: feed bytes, take a
   `Grid` snapshot of cells with resolved colours, bold/italic/underline, wide
   character spans and the cursor, or ask for styled runs per row. The FFI is
   declared by hand for the handful of calls used, so no bindgen or libclang is
   needed in a mobile toolchain.

3. The data crate depends on `regina-vt`. Because the library is static, it is
   linked into the Rust code of each host: the Android APK's native library
   and the iOS executable. **No `jniLibs`, no `.so` in the APK and no
   xcframework** are involved on this path.

### How an Exact app draws a custom terminal grid

This is the question phase 0 had to answer. What the pinned Exact offers,
from its docs and sources (`docs/reference.md` "Rust data sources",
"Canvas 2D surfaces", "Access hatches"; `docs/recipes/gpu-module.md`,
`native-module.md`, `native-views.md`):

| Way | Language | Hosts | Fit for the terminal |
|---|---|---|---|
| Contract elements: a row of styled `text` runs per terminal row | Contract + Rust data | all | Phase 0 used this. Exact, accessible, selectable; fine for a static grid. Too heavy for a 120x40 grid redrawn at typing speed (one text node per run). |
| `canvas surface=terminal(...)` drawn by a **GPU module** (`gpu/` crate, `exact_gpu::Surface`, wgpu) | Rust | all | **Phase 1 uses this** (`mobile/regina/gpu`). One renderer for iOS and Android in Rust, with a glyph atlas. Exact loads it after first pixel. |
| `canvas` drawn by `app.ts`'s `draw` with the Canvas 2D API | TypeScript | all | Works, but it ships Hermes and moves every frame through JS. |
| Access hatch on iOS: Swift in `modules/apple/*.swift` gets the node's `UIView` | Swift | iOS | Possible (CoreText drawing, link the xcframework), but iOS only. |
| Access hatch on Android: Rust `exact_painted::Hatches` in `modules/android/`, drawing an overlay recording | Rust | Android | Android paints its own pixels, so there is no Android `View` to hand over; the hatch is Rust, not Kotlin. |
| `ExactModule` in `modules/apple` (Swift) / `modules/android/Module.kt` (Kotlin) | Swift / Kotlin | per host | For calls into platform APIs (keychain, camera), not for drawing. |

So the earlier reading that "Android app modules are Kotlin-only, with no
jniLibs hook" is true of `ExactModule` calls, but it is not the path: Android
native code reaches the app as Rust (the data crate, a GPU module, a Rust
hatch), all statically linked into the host library Exact builds.

### Talking to regina-core: regina-client

`crates/regina-client` is the app's client for regina-core. It speaks the
core's own wire format, which lives in one shared crate,
`shared/regina-wire`: frames and their payloads, key and echo-sync
datagrams, the `REGINA-AUTH` preamble, certificate pinning (SHA-256 of the
core's Ed25519 certificate, no CA), the QUIC settings, the direct `hello`
offer, key retransmission, and the pairing code. The server has its own codec
(`server/crates/regina-proto`); both are held to the same bytes by
`docs/rewrite/COMPAT.md`, its fixtures and the conformance suite.

What the client does:

- **One thread per connection**, running one current-thread tokio runtime
  (no multi-thread scheduler on the phone). Calls are non-blocking or bounded
  by a timeout; blocking ones refuse to run on the client's own thread.
- **Every address of the pairing link, raced with short budgets.** `rgn pair`
  writes up to three QUIC and three TCP `host:port` candidates, best first
  (tailnet, then LAN, then the rest); a phone on LTE behind a VPN cannot route
  the first one. The client keeps them all (a host store from an older build
  carries one address per transport and still works) and, per attempt, dials
  each address on each transport, each with a budget of its own: QUIC 3 s (a
  carrier or a VPN black-holing UDP answers nothing at all), TCP+TLS 4 s, TCP
  starting 400 ms behind QUIC and one address 250 ms after the previous one.
  The first handshake that completes (`hello` included) wins and the rest are
  dropped; QUIC stays preferred whenever it answers first, and the address and
  transport that worked last are kept with the host (no secret) and dialled
  first next time. A dead first address costs its own short budget, never the
  whole attempt: a link whose first candidate is unreachable and whose UDP is
  black-holed connects over TCP+TLS in about a second.
- **The connection log** (Settings › Developer) records every dial attempt —
  transport, the `ip:port` actually dialled, how long it took, and why it
  failed (`QUIC handshake with … timed out`, `TCP connect … refused`) — plus
  the attempt that connected, with the time-to-connect. An attempt still in
  flight when another wins keeps its own budget and reports when it ends, so a
  QUIC timeout is logged even though TCP+TLS came up first. No token, ever.
- **QUIC preferred, the pinned TLS-over-TCP fallback** (`tcp_listen`, ALPN
  `regina/1`) always in the race. After two QUIC failures in a row it starts
  with TCP; on TCP it probes QUIC every two minutes and moves back after two
  good probes; a QUIC path with severe loss or RTT for three seconds (the
  core's own thresholds, `quic/tcp.rs`) moves to TCP. The phone uses a 3 s
  keepalive and a 12 s idle timeout, so a dead path is noticed fast; the core
  closes its QUIC endpoint when it stops, so a restart is noticed at once.
- **Reconnects** with exponential backoff and jitter (0.5 s up to 30 s). The
  state carries the last attempt's reason (`Reconnecting (attempt 6): QUIC
  handshake with 100.64.0.7:4433 timed out`), not only a count: the home
  banner and the terminal screen show it. A wrong pin, a refused token (QUIC
  says `unauthorized`; TCP twice in a row), another protocol generation or
  another core id at the address stop it for good (`Failed`) until
  `reconnect()`.
- **Attachments resume** after a reconnect: each is attached again with
  `resumed: true` and its last size. The stream says `Suspended`, then
  `Resumed` (reset the screen, a fresh first paint follows); input numbers
  restart at 1, as the protocol numbers each attachment on its own.
- **Feature-gated** on `hello.features`. With `regina_echo`, typed input is
  `INPUT_SEQ` and `PTY_STATE` reports termios and the ACK watermark; with
  `ordered_key_datagrams` confirmed on QUIC, keystrokes go as datagrams
  (retransmitted every 75 ms, at most 8 times, then sent on the stream with
  the same number), a paste too big for a datagram goes on the stream in
  the same numbering; automatic replies use kind 6 only where the attach
  confirmed `automatic_input`; `terminal.complete` only with
  `terminal_complete`; deferred history with `deferred_history`. An older
  core gets plain DATA and works without the rest. Version lines are read
  whatever the CLI calls itself (`0.1.26`, `rgn 0.1.27`).
- **Flow control**: the core's 256 KiB window per stream; the app gives the
  bytes back as it takes each event (`recv_timeout`/`try_recv`), so a slow
  screen slows the stream rather than growing memory.
- **Lists**: `events.subscribe` keeps the terminal records current (the
  desktop app's own event rules); workspaces are the desktop's spaces (the
  `regina-app` layout document, terminals labelled `regina.space`), then one per
  remaining start folder. Liveness comes from the events heartbeat (15 s):
  45 s of silence drops the line.
- **API** (`regina_client::Remote`, implemented by `Client`): `connect(host)`,
  `state()`, `set_listener`, `terminals()`, `workspaces()`, `history()`,
  `attach(terminal) -> Attachment` (`recv_timeout`, `send_input -> seq`,
  `send_automatic`, `resize`, `focus`, `detach`), `create_terminal`,
  `close_terminal`, `complete`, `call` (any method), `reconnect`,
  `disconnect`. `regina_client::port::Network` is the polled front an app's
  UI loop binds to: many hosts, numbered requests answered as events,
  attach streams pumped off the UI thread, and a wake-up hint (topology or
  terminal) when events are waiting.

The client carries no libghostty-vt of its own (regina-wire and
regina-client link none). What attach and input need from the library is
the terminal lane's one binding: phase 0's `regina-vt` wrapped only the
render state, while snapshots and keys encoded the way the terminal's modes
ask (Kitty keyboard, application cursor keys) need more of it.
`shared/ghostty-vt` gained a `prebuilt` feature (link
`mobile/libs/<target>/lib/libghostty-vt.a`, no Zig) and the calls a viewer
needs, and `regina-vt` now wraps `ghostty_vt::Terminal`, declaring only the
render-state calls that crate does not (no `links` of its own). The
binding's 24 tests pass against the prebuilt `shared/vendor/ghostty` library as
well as against its own Zig build.

### Pairing: `rgn pair`

`pair` (in the core's CLI, whatever it is called: `rgn pair`)
prints a QR code and a `regina://pair?...` link:

```text
regina://pair?v=1&n=<core name>&id=<core id>&q=<quic host:port>...&t=<tcp host:port>...
             &pin=<certificate sha256>&tok=<quic_auth_token>
```

- Every value is percent-encoded (RFC 3986 unreserved characters stay as
  they are); `q` and `t` repeat, best first, and at least one of either is
  there. Readers ignore fields they do not know.
- The addresses are the listeners' (the bound QUIC listener, `tcp_listen`);
  for a listener bound to `0.0.0.0` or `::` the machine's own, tailnet
  first, then the LAN, at most three each; `--host` names them instead. The
  phone keeps **every** candidate and tries them all (see "Talking to
  regina-core: regina-client"): the rank is a hint about which to try first,
  never a promise that the phone can route it.
- `pin` is the SHA-256 of the listeners' certificate, `tok` is the core's
  own `quic_auth_token`, `id` its permanent id. The app connects with them
  as any direct client does (pinned TLS 1.3 on QUIC and on the TCP fallback,
  the REGINA-AUTH token, the core id checked after `hello`).
- `pair` is stateless: it reads `server.status` and config.toml and prints.
  Nothing is issued, stored or added to the core's API or auth. It refuses to
  print when there is no direct listener or no `quic_auth_token`.
- The parser (`regina_wire::pairing`, used by regina-client) refuses a
  malformed code: no version 1, no pin or a pin that is not 64 hex digits,
  no address, a token outside 16..=4096 printable characters, more than 16
  addresses per transport, control or text-direction characters in the
  name, id or addresses, a code over 8 KB, a repeated field, a bad
  %-escape. Nothing is signed: anyone can make a code, and what makes one
  safe to use is the pin and the token the connection proves. `s=` (a
  one-time secret, from a design no core shipped) is refused.
- The QR code is drawn for a dark terminal theme (`--light` for a light one).

**The trade-off (Pat's decision, the simplest design):** the code IS the
token. A photo of the QR code, or the link pasted in a chat or a log, gives
whoever has it what the token gives (everything a direct client can do on
that machine) until the token is changed. `pair` says so every time it
prints. Treat the QR code like a password: show it only to the phone's
camera, and if it was seen, set a new `quic_auth_token` in config.toml,
`rgn server restart`, and pair again (every device paired with the old token
needs the new code). There is no per-device revocation: all devices share the
one token.

### Upgrading from the old desktop app

The previous (GPUI) desktop app is this app now, so an upgrade carries what it
had over on its own: no prompt, no import button, nothing typed again. On
desktop launches (Linux, Windows, macOS; never on a phone) the data crate
looks for the old app's files once, through `regina_app::legacy`, and folds
what this app can reach into its one host store and its settings:

| Old app | Read from | Becomes |
| --- | --- | --- |
| every machine it reached over ssh (including `via` command machines, and a `session`) | `<state>/regina-core/<session>/machines.json`: `target`, `via`, `session` | a host that connects through `ssh <target>` (or the `via` command line) running `regina-core connect` there, with your ssh config, agent and known_hosts: no password is ever asked or stored by the app |
| machines it reached over QUIC | the same file, `quic_addr` + `quic_cert_sha256` | a pinned QUIC host (with the local core's `quic_auth_token`), tried first; its ssh route stays behind it as the fallback |
| this computer's own core | its unix socket (Windows: named pipe): `REGINA_SOCKET`, `socket` in `<config>/regina-core/config.toml`, the path in `<state>/core.lock`, else `$XDG_RUNTIME_DIR/regina-core/<session>.sock` | the host "This computer", over the socket: no pairing, no token, no certificate. Looked for on **every** launch, so a core started later appears; started for you with `regina-core server start` when it is not running, this computer has had a core, and `regina-core` is installed. Removing the host keeps it removed. When no socket answers, its loopback QUIC listener is imported as before (`core.json`, `quic-cert.der`, `config.toml`) |
| look and terminal | `<config>/regina-app/settings.json` (or `$REGINA_APP_HOME`) | theme (its dark presets and the ones both apps ship), appearance, font, font size, echo prediction, prediction underline, Option-as-Alt |

`<state>` is `$XDG_STATE_HOME` else `~/.local/state` (`%LOCALAPPDATA%` on
Windows) plus `regina-core/<session>`, where the session is `$REGINA_SESSION`
(trimmed) else `default`; `<config>` is `$XDG_CONFIG_HOME` else `~/.config`
(`%APPDATA%` on Windows).

What is **not** carried, and why:

- **temporary** machines (sandboxes), and anything the old app could not dial:
  a bad address or a pin that is not a SHA-256 fingerprint.
- an ssh machine that needs a person to log in (a password, a code, a host key not accepted yet, no usable key): the app never asks for a password. The host row says so (run `ssh <target>` once in a terminal) and stops retrying. A Windows remote needs its `regina-core` on PATH.
- this computer's core when it is not running and cannot be started (no `regina-core` installed): nothing is offered until a core answers.
- sounds (this app has haptics and notifications, a different thing), the app
  zoom, `ui_font`, font weights, ligatures, line height, cell width, scroll
  speed, keybindings (this app has no remappable keys), custom colours and
  themes, and mods.

The import **never overwrites or edits a host**: a machine already paired by
its address and port, or one whose core id is already here (it moved, the
person re-paired it), is left exactly as it is. Tokens and pins go to the
platform's secret store (Keychain, Keystore) through the hosts store; no token
is ever written to the app's files, the log, or the diagnostics report. It
runs once per import generation: the hosts file carries `old_import_version` (2 here), so a launch of a build that could not carry the ssh machines and this computer's socket asks once more, and again only when the host list is empty (every host removed). Nothing of the old app
is modified or deleted. `REGINA_NO_OLD_IMPORT=1` turns the whole import off (the
headless screen tests set it, so a developer's own old files never change what
they drive).

### The Exact data crate and the network

`regina/data` puts regina-client in the app. Exact's own network requests are
HTTP and WebSocket only, so the data crate runs the client's threads itself
(UDP and TCP sockets, which iOS and Android allow) and tells the view about
changes with Exact topics announced from those threads (`Native::changed`);
the answers that read them observe the topic (`store.observe_topic`), so
output and connection changes repaint at once, not only on the one-second
tick:

- `data/src/wire.rs` is the screens' `ClientPort` over
  `regina_client::port::Network` (dial, hang up, request, drain) and the
  canvas's `WireLink`s, one per attached terminal; it maps the client's
  records into `regina_app::model`.
- The screens' own sources (`home`, `hosts`, `terminal`, `switcher`,
  `diagnostics`, `logs`, and the mutations `pairPayload`/`pairManual`,
  `newSession`, `closeSession`, `renameSession`, ...) answer from AppCore, so
  a paired host's workspaces, sessions, statuses and metadata come from the
  real client, and Demo Mode from the mock.
- The terminal canvas asks `terminalFrame(key, now)` (topic
  `regina.screen`), which also advances the clock: what the connections
  gathered since the last ask is queued for the sessions and the frame is
  drawn. The queue is applied off the thread that answers the view and draws
  typing (`data/src/terminal/sync.rs`, docs/instant-typing.md "Typing comes
  first"), in bounded units, each announced on `regina.screen` so the view
  asks again; a key's answer never waits for the stream.
- The bake runs on the build machine with no host and no secret store, so the
  frame answers `DeferredAtBake` there and nothing network-shaped is
  compiled into the plan; the device asks at boot. `REGINA_NET_ON_HOST=1`
  lets a desktop development run answer it (the real-core integration test
  runs that way).


Verified here (`mobile/tests/run.sh client`, `netem`): against a real
regina-core built from this checkout and started with scratch state, the
code `pair` prints (and that printing it changes nothing on the core), a shell
over QUIC (sequenced input, ACKs, resize, lists,
workspaces, completion, a 3 KB paste in order with keys), the TCP fallback
when UDP gets nothing, resume after a core restart (the shell's variables
survive), wrong token, wrong pin and wrong core id refused on both
transports (also from an edited pairing code), a UI that stops draining
holding a bounded amount of output, dropping a client mid-dial without
waiting for it, an older core (a relay that hides the
newer features and drops PTY_STATE: no INPUT_SEQ or kind 6 is ever sent),
typing over a UDP path with 15% loss and 40 ms delay each way (every key
exactly once, in order), and the whole suite again under tc netem (40 ±10 ms,
8% loss) in an unprivileged network namespace.

The real-phone failures of phase 2 are tests now: **a link whose first QUIC
address is a black hole, whose second QUIC address is one too and whose first
TCP address accepts and never speaks connects over TCP+TLS on the later
address in under 5 s, and the connection log names the QUIC timeout and the
winner**; **a link where nothing answers reaches `Backoff` with a
`timed out` reason (naming the transport) and its waits grow**; a pairing code
keeps every candidate it names (and a host store written by the older build,
one address per transport, still loads); the address that worked last is kept
with the host and read back on the next launch; the home banner and the
terminal screen say the reason (the regina-app tests assert the text); and an
attach in flight when the line drops no longer leaves "Attaching…" on the
screen. Each of those was mutation-checked: with the phase 2 behaviour put
back (only the first candidate, a full QUIC budget before TCP, the reason
dropped from the state, a pending attach kept while the host is away) the test
fails.

Not verified: a real phone network (cellular handover, NAT rebinding), and
anything on a device. A real Pixel on LTE behind a VPN was the report this
fixes; the budgets above are the reason it should now connect, not a
measurement on that phone.

### Echo prediction

The echo prediction and sequenced input live in `shared/echo-predict` (crate
`regina-echo`, formerly the GPUI desktop app's `echo_predict.rs` and
`terminal_input.rs`); the mobile terminal (`regina-terminal`, which the
Exact desktop host shares) depends on that crate: typing over a slow link
predicts the same on every device. The predicted keys are cells of
the frame like any other (`Attrs::PREDICTED`), plain text, underlined only
with `echo_prediction_underline` (off by default). Its
inputs are more than keys and remote bytes, and the mobile terminal supplies
all of them:

- the wire's echo side channel: the `regina_echo` feature, `PTY_STATE`
  termios samples (`ICANON`/`ECHO`) and the input sequence ACK watermark
  (no ACK, no prediction);
- the directory listing the core sends ahead for Tab prediction;
- the terminal's modes (alternate screen, mouse tracking, Kitty keyboard,
  cursor visibility, scrollback view), which on mobile come from
  libghostty-vt through `regina-vt`.

Its 67 tests moved with it and run against the desktop's own libghostty-vt
build (`ghostty-sys`, a dev-dependency) through a copy of the few `Vt` calls
they read (`src/vt.rs`, with the desktop's `prediction_char` test beside it).
The recorded bash sessions they replay moved to `regina_echo::recorded`, so
the mobile terminal replays the same recordings. `just test` runs the crate.

### The terminal

The data crate (linked into the app) and the GPU module (a separate library
Exact loads after first pixel) share no memory: they meet only through the
plan. So the terminal is split along that line.

```
regina-client attach stream ──StreamEvent──▶ TerminalSession (data crate, regina-terminal)
                                               │ libghostty-vt (regina-vt over ghostty-vt)
                                               │ regina-echo Predictor, selection, history
                                               ▼
                          resource terminalFrame(key) ─ Frame::encode ─▶ canvas surface=terminal(frame, font, padding, focused)
                                                                          │ (gpu/, regina-render: quads + atlas, wgpu)
   send terminalMessage(key, msg) ◀── message=onCanvas ◀── Msg (taps, drags, pinch, size, hardware keys)
   send terminalField / terminalKey / terminalAccessory / terminalPaste ◀── input field, accessory bar
```

- **Model** (`regina-terminal`, `TerminalSession`): fed the attach stream's
  frames (`DATA`, `PTY_STATE`, `READY`/`HISTORY`/`HISTORY_END`, `CLOSE`, a
  loss and a resume) through the `Link` trait regina-client's `Attachment`
  covers. It follows the desktop's terminal: input sequenced (the
  connection's own `INPUT_SEQ` numbers) and buffered across a loss, then
  replayed; deferred history put above the scrollback by rebuilding the
  terminal; viewer replies sent as `AUTOMATIC_INPUT` (the viewer answers as
  the desktop's terminal does, `ghostty_vt::Terminal::viewer_mode`); a
  resize tells the core (`RESIZE`, `FACTS` with the cell size); a
  synchronized redraw (mode 2026) holds the frame from before it and
  predicts nothing until it ends or 1 s passes, as the desktop's render
  hold does.
- **Frame** (`regina-frame`): every colour final (16, 256 and true colour,
  the theme's palette, inverse, faint, concealed, an optional minimum
  contrast; the selection is sent as its range and painted over the cells by
  the canvas), every attribute (bold, italic, five underline styles
  with their colour, strikethrough, overline, blink, wide and combining
  characters, OSC 8 links and URLs found in the text), the cursor (block,
  bar, underline, hollow when unfocused; DECSCUSR blink), the selection's
  range (by row id) and handles, the scroll position, the IME's composing text, the modes the
  canvas needs. One versioned string (about 10 KB for a busy phone screen),
  refused whole when malformed.
- **Canvas** (`mobile/regina/gpu`, `regina-render`): JetBrains Mono (the
  desktop's bundled font; bold is its weight axis, italic its own face),
  the Nerd Font symbols, then the phone's colour emoji and CJK fonts, each
  cluster rasterized once with swash into one RGBA atlas (growing to the
  device's largest texture, at most 4096 x 4096, then starting over); box drawing and
  block elements drawn as rectangles that fill the cell. One instanced draw
  per frame; the atlas uploads only the rows that changed. It draws only
  while something moves (a fling, a pinch, the scroll indicator fading, a
  blinking cursor at 5 fps) and is `opaque`, so Android gives it a
  `SurfaceView` of its own.
- **Touch** (`regina-frame::gesture`): tap (a link opens once no second
  tap follows, a program with the mouse gets a click, else the keyboard),
  double tap a word or a whole URL (every row it wraps over, read as one
  line, the punctuation after it left out; on a link even when the program
  has the mouse) and then the terminal's menu with Copy, triple tap a
  line, long press then drag to select, the selection's handles, one-finger
  drag scrolls the scrollback smoothly (part-rows drawn from overscan rows)
  with momentum, two fingers pinch the font (7 to 36 pt) or scroll; a
  program that asked for the mouse gets drags, right clicks (long press)
  and wheel notches instead, and a full-screen program without the mouse
  gets arrow keys (alternate scroll), as on the desktop. Layout changes
  re-fit the grid and tell the core: a pinch, a window resize, the split view
  on an iPad, and a rotation on an iPad (a phone stays portrait).
- **Keys** (`regina-terminal::keys`): every key goes through libghostty's
  key encoder (application cursor keys, keypad mode, modifyOtherKeys, the
  Kitty keyboard protocol with event reporting). **The terminal has no
  visible input field**: text typed on the soft keyboard goes straight into
  the terminal, as in the desktop app and every native terminal. Exact hands
  Android keys only to a focused field, so one exists — invisible (1x1,
  `opacity=0`, no placeholder, taking no layout row) and focused by a tap on
  the grid or by the keyboard button (below). It holds a **stock of
  zero-width sentinels** between edits (`field.rs`, `STOCK`: U+200B or
  U+2060), so Backspace always has something to delete and is always heard;
  each edit becomes keys, and an input method's composition shows at the
  cursor and is sent whole on commit. Each edit is diffed against what the
  field holds, not against the sentinel: Exact drops the view's write-back
  when the next key arrives first (and on Android it can drop it for the
  whole life of a focus), so the field can still hold typed text. The view
  writes back the stock each answer asks for (`TermFrame.reset`),
  alternating between U+200B and U+2060, so a value says whether the last
  write-back landed; and when the field holds **no** sentinel at all — a
  Backspace deleted the last one — the answer's `restock` has the view write
  the stock back with `setRangeText`, a command, which lands where the value
  write-back does not. Without it an empty field gives the keyboard nothing
  to delete, so it sends no edit and every later Backspace is lost (the
  owner's Pixel: one Backspace worked, then none; the stock is four so a
  burst arriving before the restock still has something to delete). The
  accessory bar's buttons keep the field focused (`retainFocus`). Keys the
  field hears with no text of their own (Enter, arrows, a chord) and a
  hardware keyboard's keys on the canvas are sent as keys. The accessory
  bar (a keyboard button that shows and hides the soft keyboard, drawn
  latched — `AccentColor`, `aria-pressed` — while the keyboard is up from
  `exactViewport().keyboardHeight`; Esc, Tab, sticky Ctrl and Alt: one tap
  for the next key, two to lock; the arrows; `|` `/` `~` `-`; a `+` panel
  with Home/End/PgUp/PgDn, Ins/Del, F1 to F12 and more symbols). Paste goes
  through libghostty's paste encoder: bracketed when the program asked,
  control bytes made safe.
- **Themes**: the presets graphite, ink, moss and paper and the shipped
  atom-one-dark (the colours the former GPUI desktop app used); graphite for a
  dark appearance and paper for a light one.
- **Which session a terminal is.** A terminal the screens' AppCore knows
  (Demo Mode's, or a paired host's once the client is bound) is mirrored
  (`data/src/lib.rs` `sync_terminal`, `terminal.rs` `mirror`): what the
  canvas, the field and the accessory bar send is handed to AppCore
  (`send_input`, `resize`), and AppCore's screen is painted back into the
  session as VT (`screen_vt`: palette colours kept, control characters
  dropped), before and after every terminal source. AppCore carries no
  `PTY_STATE` yet, so echo prediction does not run on a mirrored terminal,
  and the viewer's automatic replies are not passed on. Any other key opens
  a local preview that echoes what is typed. A connection can still take a
  key over with `attach`; nothing calls it yet. Joining regina-client's
  attach stream to it is one adapter: `TermEvent` maps onto `StreamEvent`
  one for one (`Output` to `Data`, `PtyState` through
  `StreamEvent::pty_state`, `Suspended` to `Lost`, `Closed` to `Closed`, the
  rest by name), its `Attachment` has `Link`'s required calls (input with
  its sequence, automatic replies, resize, focus), and echo support is the
  hello's `regina_echo` feature.

**Performance** (`cargo bench --manifest-path mobile/crates/regina-render/Cargo.toml`,
this build machine, a full-screen redraw of a screen with every cell
written and the colour changing every few cells, median / 95th percentile
in ms):

| stage | 48x47 phone portrait | 96x22 landscape | 120x40 tablet |
|---|---|---|---|
| terminal frame (render state to `Frame`) | 0.39 / 0.57 | 0.45 / 0.52 | 1.13 / 4.02 |
| frame encode + decode | 0.16 / 0.25 | 0.19 / 0.23 | 0.49 / 0.58 |
| quads, warm atlas | 0.13 / 0.18 | 0.13 / 0.16 | 0.32 / 2.33 |

About 0.7 ms of CPU work per phone redraw here, before the GPU's one draw
call; a mid phone's cores are a few times slower, which leaves a 16 ms frame
well clear. The GPU's own time was not measured (no GPU on this machine,
no device): measure it on a phone with Exact's `exactCanvasPerformance`.

**Tests** (`mobile/tests/run.sh terminal render echo gpu contract`):

- recorded bash sessions (the desktop's, `regina_echo::recorded`) replayed
  through a whole `TerminalSession`: every key pressed as the phone presses
  it sends exactly the recorded bytes, and every key drawn early is exactly
  what bash then drew;
- the field's sentinels: a typed line and deleted back one Backspace at a
  time is one DEL per character, ten Backspaces on a field whose value
  write-back never lands (the owner's Pixel) are ten DELs, an emptied field
  asks for the restock and the restock itself is no edit;
- prediction safety: a password prompt (`ICANON` without `ECHO`) never
  shows a key, a wrong prediction rolls back to what the remote drew,
  unacknowledged keys are dropped at their deadline, a lost line drops
  everything and buffers input for the resume, an old core never predicts,
  an input method's commit is not predicted (as on the desktop);
- input encoding tables through the real encoders (legacy, application
  cursor, Kitty, the soft keyboard, sticky modifiers, bracketed paste, SGR
  and X10 mouse, alternate scroll), the `GhosttyKey` table against the
  library's own type manifest;
- the frame's colours and attributes from real VT, scrollback, selection
  and its text, deferred history, resize, themes;
- golden images (`regina-render/tests/golden`): screens drawn headless by
  the CPU compositor, which uses the GPU shader's formulas; the shader is
  validated by wgpu's own naga (`gpu/tests/parity.rs`), and compared with the
  compositor pixel for pixel on a machine that has a GPU adapter (this one
  has none, so that test skips, saying so);
- mutation checks: 28 mutations of the terminal, frame and renderer code;
  every one fails a test but one equivalent mutant (prediction requested for
  input the predictor refuses on its own anyway);
- the old desktop app (since removed): its whole suite before and after the
  extraction (749 passed before; 682 and 68 in `regina-echo` after).

**Builds** (`scripts/mobile/build-native android` and `ios`, unsigned): the
APK carries `lib/arm64-v8a/libregina_gpu.so` (the GPU module: the shader
and the bundled font in it) beside `libexactcanvas.so` (the data crate:
the terminal sources, the preview, libghostty-vt's render state); the IPA's
`Regina` executable (Mach-O arm64) carries the data crate and
`Frameworks/ExactGpu.framework` the GPU module.

**Exact modules checked.** For drawing: Contract text runs (phase 0),
Canvas 2D (`draw` in `app.ts`: needs Hermes), access hatches (one platform
each), and GPU modules, used here (`exact-gpu` 0.4: `Surface`, `wants_input`
with `InputEvent` pointers, wheels, keys and messages, `messages()` to the
canvas's `message=` action, `published()` for `exactSurface`, `set_waker`,
`max_fps` and `opaque` for power, `fixture` for headless tests). For text:
Exact's text stack is parley, fontique and swash; the canvas uses swash
directly (the same version, `=0.2.10`, from Exact's lock) because a
terminal needs per-cell glyphs, not paragraph layout. Fonts come from the
desktop's bundled files, not Exact's `fonts/` asset delivery, so the canvas
draws its first frame without waiting for an asset. For input: Contract's
`input` with `input=` (`InputEvent.isComposing`), `key=` (`KeyboardEvent`),
`paste=` (`ClipboardEvent`), `copyText`, `openURL`, popovers for the `+`
panel, `mutation ... queue refreshes` so no keystroke is dropped. Safe
areas: `var(--exact-safe-area-inset-*)`.

**Not verified here:** anything on a device, emulator or simulator; the
shader running on a GPU (validated, not executed); colour emoji from the
phones' own fonts (Noto Color Emoji is tested on this machine; Apple Color
Emoji's `sbix` path is swash's and untested); the soft keyboards' real
event sequences (the field logic is tested against the sequences Exact
documents).

### Open risks

- **QUIC from an Exact app**: the data crate owns its sockets (above); a
  phone that suspends the app also suspends them, and the client reconnects
  and resumes when it runs again. Background keepalive is not attempted.
- **Keyboard:** soft keyboards differ in what they send (key events or text
  edits); both paths are handled, but only tested on this machine. The
  accessory bar and modifier keys also need Exact's key events to carry
  Ctrl/Esc/arrows from a soft keyboard; unproven on device.
- **Exact is pre-1.0** and changes daily; every bump of `EXACT_SDK_PIN` needs a
  rebuild and a look at the diff.
- **The iOS cross-build patch** touches ghostty's build files; a ghostty
  submodule update can conflict with it (the script then fails loudly when
  applying it).
- **No device or simulator here**: nothing has been launched on a phone yet.
  The iOS link and the APK are proven by their contents (symbols, the native
  library), not by running them.

## The screens (phase 1, Lane C)

Every screen of `DESIGN.md` is in `regina/app.contract`; `DESIGN.md` marks
what each section does. They are drawn by Exact's own controls (grouped lists,
sheets, menus, switches, the bar's search) and Regina's own icon set, light
and dark, and are driven end to end by `regina/app.test.contract`.

```
app.contract (view, persisted settings)
   │  sources: home, hosts, terminal, switcher, diagnostics, logs, themes, ...
   ▼
regina/data (DataSource)  ── app storage: app:/data/hosts.json
   │                      ── secret store: regina-hosts (tokens, pins)
   ▼
crates/regina-app AppCore (hosts, alerts, the screens' models)
   │  Backend trait
   ├── MockBackend            Demo Mode: simulated hosts, statuses, a shell
   └── RealBackend<ClientPort>  regina-client, through one adapter
```

- **The clock.** A task ticks once a second (`now`, epoch ms from
  `exactTime()`), and every live source takes it as an argument, so the
  backend advances and the screens redraw from what it gathered. At `now ==
  0`, the bake's and the first frame's state, a live source answers a "not
  ready" placeholder and reads no storage.
- **Persistence.** Settings are root `state … persist` values (UserDefaults on
  iOS, the app's store on Android). The host list (names, addresses, order,
  the TCP fallback address) is `app:/data/hosts.json`; each host's token and
  certificate pin are one secret, `regina-hosts` (`secret.keep`: the iOS
  Keychain, Android Keystore-wrapped files). No token is ever in app storage,
  a log line or the diagnostics report. Load is lenient: one damaged host
  entry is skipped and logged, and the other hosts are kept.
- **Pairing.** The connect sheet's two ways: "Set Up Manually" (address,
  port, name, token, fingerprint, each validated as typed; the fingerprint
  is required, as regina-core and regina-client have no trust on first
  use) and "Pair via QR Code" (the back camera through
  `@exact/media-capture` and the `exact-camera` view,
  `@exact/barcode-detection`'s live `detectedBarcodes`). A `regina://pair?…`
  link (`host.ios.urlSchemes`, `host.android.urlSchemes`) pairs as it opens.
  So does a scanned code: the route shows the summary while it pairs, and the
  error with Try Again when it is refused. Re-pairing an address with another
  certificate asks first.
  The code is `rgn pair`'s (`v`, `n`, `id`, `q`, `t`, `pin`, `tok`: the
  core's long-lived `quic_auth_token`, kept only in the secret store). The
  data crate reads it with `regina_client::pairing::parse` (its
  `WireParser` in the `PayloadParser` seam); `regina_app::pairing::QueryParser`
  applies the same rules without that dependency, for regina-app's tests.
- **Demo Mode** (Settings › Developer, or the empty home's "Try Demo Mode")
  swaps the backend for the mock: Studio, MacBook Air and a flaky staging-1,
  with agents that block and finish on a schedule. A paired address chooses a
  simulated behaviour (`unreachable`, `badtoken`, `badpin`, `udp-blocked`,
  `flaky`; `crates/regina-app/src/mock.rs`).
- **Notifications.** A terminal turning Blocked or Done raises one local
  notification (`@exact/notifications`, tagged by terminal, tapping opens it)
  while the app runs; Settings › General turns them off and asks permission
  when turned on. Notifications while the app is in the background need a
  push from the core (`@exact/push`) and are not built.
- **Accessibility.** Every symbol button has a label; status glyphs carry
  their status as their label; text uses the platform's text styles, so it
  follows Dynamic Type; colours are roles (`-exact-label`,
  `-exact-secondary-label`) except the session tiles, whose glyph is a fixed
  white token (`ink.on-tile` in `app.forma`) on colours chosen for contrast.
- **Tablet.** The home route is a split route (`navigationSplit="split"`): on
  an iPad or a wide window the terminal opens beside the list.
- **The connect sheet is a route, not a `dialog`.** Android's painted host
  presents an alert-shaped `alertdialog`, a menu popover and a `dialog` whose
  author painted its surface, and refuses a plain `dialog` in its journal, so
  a `showModal("connect")` sheet opened on iOS and did nothing at all on
  Android (`host/android/README.md`, "The top layer"). The sheet is instead a
  `navigationPresentation="modal"` route with
  `navigationDetent="fit-content"` (`/connect`, `route-connect`), as the
  manual form, the scanner, the pairing link and Settings are: Material's
  modal bottom sheet on Android, a sheet on iOS. Every way in (the empty
  state's `empty-connect`, the header menus' `menu-connect` and `menu-pair`,
  Settings › Remote Hosts' `hosts-add` and `hosts-connect`) and its own two
  steps are driven headless; `run.sh contract` also refuses any `dialog` only
  `showModal` would present, the shape Android cannot show.
- **The desktop's agent views, phone-shaped.** Home has a segmented control
  (a `radiogroup`: `UISegmentedControl` on iOS, Material's segmented buttons on
  Android) between the sessions by space and the agents by status, grouped as
  the desktop's Agents panel: Blocked (what it waits for and the prompt
  itself), Working (its activity), Done, Idle. An amber row above the sessions
  says which session waits, or how many; a tap opens the one, or shows them.
  The desktop's Ctrl+K "Go to..." is a sheet (`/goto`, `navigationDetent="large"`,
  a route, not a `dialog`, for Android) opened from the terminal's header and
  Home's More menu: every host's spaces as sections, each tab with its status,
  "needs you" or "finished", the agent and where it is; typing filters, a tap or
  Return goes there, nothing matching makes the space. The tab bar shows each
  tab's spinner and dots, and the terminal's menu opens find over the terminal
  and its scrollback (the desktop's Ctrl+Shift+F bar). All of it reads the
  sources the desktop does (`home`, `gotoList`, `terminal`); nothing new in
  the data crate.

### Portrait only

The phone apps never turn sideways. The lock is one line in
`mobile/regina/app.json`, `"orientation": "portrait"`: Exact's manifest key for
the Web App Manifest's default orientation (`scripts/app.schema.json`;
`docs/reference.md`, "Lock the screen orientation"). On an iPhone and on an
Android phone the app keeps the screen's tall shape however the device is
held. An iPad keeps every orientation, because iPadOS runs the app in
multitasking and the system, not the app, picks the orientation there, and
Android 16 ignores the lock on a screen 600 dp wide or wider. The desktop app
is unaffected.

The manifest is the whole lock, so no screen and no element sets Exact's
`orientationlock` attribute: that attribute only narrows what the manifest
allows (an element asking for landscape in a portrait app is refused at bake),
and nothing in this app narrows it further. Two pieces of code existed only
for a landscape phone window and went with it: the terminal screen's one-line
arrangement of the input field and the accessory keys (they stack now, field
then the keys pill), and the canvas's left and right safe-area insets (they
are zero outside landscape). Resizing still works: a pinch on the canvas, the
home screen's split view, an iPad turning or any other layout change re-fit
the grid and tell the core.

### Exact modules checked and used

| Need | Used | Checked, not used (why) |
|---|---|---|
| lists, rows, sections | `list appearance="auto" listStyle="inset-grouped"`, `link` rows, `EmptyState`, `Badge` (`exact:content`) | `virtualized` (lists are short) |
| navigation, sheets | `routes`, `push`/`back`/`replace`, `navigationPresentation="modal"`/`"fullscreen"`, `navigationDetent`, `navigationSplit`, `navigationBar="none"` (terminal, switcher), `dialog` (the alerts) | |
| gestures | long-form swipe actions (`swipeContent`, `swipeTrailing`), `contextmenu` + `contextPopover` menus, `refresh=` pull to refresh, `swipe-follow` on switcher cards | drag to reorder: Exact has no drag-and-drop reordering of rows or cards; reordering is Move Earlier/Later (switcher) and Move Up/Down (hosts, accessory keys) |
| forms, settings | `persist` states, `input` (search, text, password, number), `textarea`, `select`, `input type="range"`, `input type="checkbox" switch`, `radiogroup` segmented controls | |
| the soft keyboard, invisibly | `input` with `opacity=0`, `position="absolute"`, 1x1, no placeholder; `focus(id)`/`blur(id)`; `setRangeText(id, text, start, end, "end")` for the restock; `exactViewport().keyboardHeight` for the keyboard button's latch; `aria-pressed` as the Ctrl latch draws it; the app's own `app.forma` icon `icon.set-keyboard` (SF `keyboard`, its SVG elsewhere) | Exact's symbol roles (`contract vocab symbol`): none is a keyboard, so `symbol:sf/keyboard` would be blank on Android; `canvas`/`wants_input` raw keys (they need the canvas focused, which does not raise the soft keyboard) |
| QR, camera | `@exact/media-capture` (`getUserMedia`, `stopTrack`, `cameraStatus`), `@exact/camera` (`exact-camera` viewfinder), `@exact/barcode-detection` (`getSupportedFormats`, `detectedBarcodes`) | `takePhoto` + `detectBarcodes` on a still (live scanning is there) |
| secure storage | the data source's `Store` under `secret.keep regina-hosts` | `@exact/local-auth` (a Face ID gate on the tokens: not asked for) |
| app storage | `exact_data::storage` (`fs.readFile`, `fs.atomicWriteFile`, `fs.writeFile`) | SQLite (a list of a few hosts) |
| haptics | `haptic("selection" \| "success" \| "impact-light")`, each behind its setting | `-exact-press-haptic` |
| theming | `setScheme` (Interface: Auto, Light, Dark), `app.forma` icons and one token, `color-scheme="dark"` on the terminal and switcher | forma axes (no app-defined modes) |
| notifications | `@exact/notifications` (`showNotification`, `requestNotificationPermission`, `notificationStatus`) | `@exact/push` (needs the core to send pushes), `setAppBadge` |
| clipboard, share | `copyText` (Copy All, the canvas's selection), `share` (screen text, the diagnostics file) | `@exact/clipboard`'s `writeText`/`readText`: data code only (`app.ts`), and this app has none; paste is the field's own |
| deep links | `host.*.urlSchemes: ["regina"]`, a `/pair` route | `protocol_handlers` (needs an `/open` route) |
| copy, permissions | `strings/en.json` purpose strings for `device.camera`, `device.notifications` | |
| terminal drawing | `terminal.contract`: the GPU module (`gpu/`, Lane B's canvas) on a phone, text rows where no frame is drawn | Contract text runs alone (no selection, scrollback or prediction overlay) |

### The integration (phase 2)

- **One host store.** AppCore's: the host list in `app:/data/hosts.json`
  (names, every address the pairing code listed, order, the TCP fallback, the
  core id, and the address and transport that last reached the core — no
  secret in any of it) and tokens and certificate pins in one secret,
  `regina-hosts` (the iOS Keychain, Android's Keystore-wrapped files). A file
  written by a build before this one (one address per transport) still loads.
  The transport's own `regina.hosts` secret, which a build before the
  integration kept, is read once at load, folded in
  (`AppCore::import_legacy`) and forgotten; `data/src/net.rs` and
  `net.contract` are gone.
- **The screens' backend is the real client.** `crates/regina-app/src/real.rs`
  reaches the network through `ClientPort`, whose shape is
  `regina_client::port::Network` exactly: `dial`/`hang_up`/`reconnect`,
  `state`, `workspaces`, `request` (numbered), and `take` (one drain of
  state, lists, replies and every attachment's stream). `data/src/wire.rs`
  implements it over `Network`, maps `Workspace`/`TerminalInfo` into
  `regina_app::model` (`foreground` → program, `Working` → Running,
  `Blocked`/`Done`/`Error` → Blocked/Done/Idle) and builds the canvas's links.
  The UI thread never waits for the core: attach, create, close and rename
  are requests whose outcome arrives as `BackendEvent::Attached`,
  `Created` or `Failed`, and the terminal screen shows "Attaching…" until it
  does. A dial that has not reached the hello is reported as connecting, not
  offline (reporting it offline made the app dial again and restart the
  connection it was waiting on).
- **The terminal canvas is the stream's one consumer.**
  `TerminalCanvas`'s session attaches at the size the canvas reports, never
  at a guess: `data/src/terminal.rs` keeps the session and its link
  (`WireLink`, a `regina-terminal::Link` over the network's requests for that
  attachment), waits for the canvas's first `size` message, and attaches;
  every later `size` is the PTY's resize (a pinch, a layout change, an
  iPad's rotation). The attach stream's `TermEvent`s are the session's
  `StreamEvent`s (`Output` → `Data`,
  `PtyState` through `StreamEvent::pty_state`, `Ready`/`History`/
  `HistoryEnd`, `Resized`, `Suspended` → `Lost`, `Resumed`, `Closed`), so
  echo prediction runs where the core has `regina_echo`, and typing, pastes,
  accessory keys, touches and the viewer's automatic replies go back through
  the same attachment. A Demo Mode terminal is still mirrored from AppCore.
- **Pairing** is the code `rgn pair` prints: the QR scanner, a `regina://pair`
  link and the manual form all end in `regina_client::pairing::parse`
  (`WireParser`), the pin is required, and the token and pin go to the one
  secret.
- **A real phone's network is not the emulator's.** The emulator reached the
  host first time; a Pixel on LTE behind a VPN did not, because the pairing
  link listed a tailnet and a LAN candidate before the one the phone could
  reach and the client dialled only the first. Now every candidate is kept
  and raced with short per-address, per-transport budgets (see "Talking to
  regina-core"), the address that worked last is remembered with the host, and
  Settings › Developer's connection log says which address was tried, how
  long it took, why it failed and which one won.
- **A dial never stays "Connecting…".** Every attempt has a bound of its own
  (its slowest plan plus the lookups); a panic on the network thread fails
  the connection with its reason instead of ending the thread in silence; and
  a dial whose state does not move for 60 s is hung up and dialled afresh,
  the host saying why (`Reconnecting (attempt 2): … did not answer in 60 s`).
  The same lines go to the device log: `adb logcat -s regina` shows the app's
  start (version, git sha), pairing, each host's dial plan, every address
  tried with its transport, time and error, the handshake phases (QUIC/TLS,
  hello sent, hello reply, first frame, subscription), each state change and
  each teardown, numbered per connection. Never a token or a pairing link.
- **What a host looks like when it is away.** A connection that dropped (a
  lost network, a core restart) keeps the terminal screen's last row and
  canvas, with the reason ("Disconnected: showing the last screen." while it
  reconnects) and a **Retry** button; a terminal the core says is gone shows
  "Session Closed". `AppCore` remembers each terminal's last row for that.
  The screen never sits on "Attaching…" for ever: while the host is not
  connected there is no attach to wait for, so it shows why and offers Retry
  (which dials the host again). The home banner shows the same reason
  (`Can’t reach Studio: QUIC handshake with 100.64.0.7:4433 timed out`).
- **The terminal canvas's other gaps.** The canvas's theme is still
  regina-terminal's (graphite), not Settings › Themes; the font family,
  cursor shape and blink, and the echo-prediction settings do not reach the
  session (`terminal::set_settings` is there for them).

### Tests and screenshots

`mobile/tests/run.sh app` runs regina-app's unit and scenario tests (plain
`cargo test`); `contract` compiles the view and runs the data crate's tests
(the screens' and the terminal canvas's); `gpu` the GPU module's;
`screens` builds the Linux host, runs `app.test.contract` on it headless
(every screen and flow, Demo Mode) and writes 110 screenshots (55 screens,
light and dark) to `regina/.exact/shots` with `regina/tools/screenshots.sh`.
The Linux host is also the desktop build ([Desktop](#desktop-the-same-app-on-exacts-linux-and-windows-hosts)); the screens' tests run on it headless, where a drive (`EXACT_AGENT`) gets the text rows instead of the GPU canvas.

Not verified here: anything on a device or a simulator (the camera scanner,
notifications, the keychain and keystore, haptics, UIKit's and Material's
own drawing of these controls); the iOS and Android builds are checked by
building them and reading their contents.

## Desktop: the same app on Exact's Linux, Windows and macOS hosts

The Exact app in `mobile/regina` also builds for Exact's desktop hosts and is the Regina desktop app (the former GPUI app is gone). Same screens, same terminal canvas, same data crate: the host is
chosen by the command (`bun exact.mjs linux`, `bun exact.mjs windows`, and
for the Mac `scripts/mobile/package-macos`, below), and
the few differences are decided at run time from `page.platform` (the view's
`desktop`) or from the input the host sends.

| Host | State | How |
|---|---|---|
| Linux | **works, packaged** | `scripts/mobile/package-linux` builds Exact's Linux host and writes `regina-exact-linux-<sha8>.tar.gz` (+ `.sha256`, + a PKGBUILD with the real sum) to `~/apk-outbox` |
| macOS | **cross-built here, packaged, not launched** | `scripts/mobile/package-macos` builds Exact's native AppKit host on Linux with the Apple cross SDK and writes `regina-exact-macos-<sha8>.tar.gz` (Apple silicon; `--arch x86_64` for Intel) to `~/apk-outbox`. Ad hoc signed, **not notarized**: see "The Mac app" below |
| Windows | code paths in; **not built or run here** | `host.windows` in `app.json` (Cargo.lock has its crates). `bun exact.mjs windows` needs Windows with the MSVC toolchain and Zig (libghostty-vt is built from `shared/vendor/ghostty` there, see `shared/ghostty-vt/build.rs`). From Linux only the pure crates type-check for `x86_64-pc-windows-msvc` (`regina-frame`, `-render`, `-terminal` against a Zig-built `ghostty-vt-static.lib`, `-app`); `regina-client` stops at `ring`'s C build (no MSVC CRT headers or `lib.exe`), which Exact itself reports for its own cross-builds |
| Android phones, tablets, Chromebooks | existing build | the mouse, wheel, Ctrl+Shift+C/V, Ctrl+V and a Desktop layout (Settings › Interface) work the same; not run on a device here |

The layout is chosen by `page.platform` (`desktop` in the view): Linux, Windows
and macOS windows take the Desktop layout, a phone or tablet the Phone one, and
Settings › Interface › Layout (Auto, Phone, Desktop) overrides it, so a tablet
with a keyboard can ask for the Desktop one. The screens' tests run on the
Linux host and pick Phone where they test the phone screens.

What the desktop adds (all of it also harmless on a phone):

- **Mouse** (`regina-frame::gesture::Gesture::mouse`, used when Exact's
  `InputEvent::Pointer` says `PointerKind::Mouse`): left drag selects cells,
  double click a word, triple click a line (a drag after either extends by
  that unit), a click drops the selection, Ctrl+click opens a link. A drag
  past the grid's top or bottom scrolls the scrollback (a row every 50 ms, up
  to 6 the further out it goes) and takes the rows in. A program
  that asked for the mouse gets every button's press, motion and release
  (with Ctrl/Alt/Shift in the report); Shift hands the mouse back to the
  terminal's selection, as in other terminals. Touch keeps its own gestures.
- **Selection is drawn by the canvas** ([docs/selection.md](../docs/selection.md)):
  a drag, a handle, a long press, a double tap or click move the canvas's own
  copy of the selection (`regina-frame::select`) and are painted in the same
  input event's frame, by row ids that stay with the text while output
  scrolls. The terminal's session applies the same messages and takes over
  once its frame says it has (`Frame::sel_ack`); Copy reads its text.
- **Wheel** scrolls the scrollback (or reaches a program with the mouse);
  Ctrl+wheel and Ctrl+plus, Ctrl+minus, Ctrl+0 change the font size.
- **Keys**: every hardware key goes through libghostty's key encoder (the
  existing path); a terminal that opens on the Desktop layout focuses its
  input field at once (a `task` after the route's own focus). The accessory
  bar and the keyboard button are not shown.
- **Clipboard**: Ctrl+Shift+C / Ctrl+Insert copy the selection,
  Ctrl+Shift+V / Shift+Insert paste (Ctrl+C and Ctrl+V stay the program's).
  The Copy and Copy all menu entries go the same way. Exact's Linux host has
  no clipboard of its own at the pinned commit, so on Linux the data crate
  (`regina/data/src/clipboard.rs`) calls `wl-copy`/`wl-paste` (wl-clipboard),
  or `xclip`/`xsel` on X11, and keeps an in-app copy when none is installed.
  Windows, Android and macOS use Exact's own `copyText` and paste event
  (Windows Terminal's habit: Ctrl+C with a selection copies it).
- **Images, files and downloads** (`regina-app::transfer`, `AppCore::put_file` /
  `download_file`, `regina/data/tests/transfer.rs`), 0.1.27's behaviour. A
  terminal whose program runs on this computer (its host has a socket here and
  the terminal is not a machine's, `machine/t7`) reads the clipboard itself, so
  Ctrl+V (`terminal.paste_image`) sends the key. A terminal on another machine
  cannot: Ctrl+V takes the clipboard's image (`wl-paste --type image/png`, or
  xclip; PNG, JPEG, WebP, GIF, BMP up to 32 MiB), sends it beside the terminal
  with the core's `terminal.put` (at most 8 MB, kept in the terminal's own
  folder on that machine) and types the path it landed at, quoted, with a
  trailing space and never Enter. Ctrl+Shift+V / `terminal.paste` pastes copied
  files (a file manager's `text/uri-list`) as if dropped, text as text, and an
  image alone as Ctrl+V does. Files dragged in from the desktop (Exact's `drop`
  gives `doc:` handles, the data crate asks the host for their paths with
  `fs.realpath`, grant `fs.read doc:/`) are typed in as their paths, or copied
  to the other machine first (a folder is refused there, as in 0.1.27).
  `terminal.download [path]` (palette, or `terminal.download:<path>` in
  keys.json) asks for a path (the selection when it is one) and saves that
  file of the terminal's machine into the Downloads folder
  (`XDG_DOWNLOAD_DIR`, else `~/Downloads`) with `file.read_bytes` a piece at a
  time, through the host the terminal is on, never over a file already there
  (`name-2.ext`). A toast says what landed or why not. Where Exact has no
  clipboard reader (Windows, macOS, phones) the image and file clipboard is not
  read: dropping files works on every host that delivers drops.
- **Photos and files from a phone** (the phone layout, `terminalUpload` in
  `regina/data/src/lib.rs`, `transfer::parse_picked`). A phone has no drop and no
  readable clipboard image, so the terminal's `...` menu (Send Photo, Send File)
  and a button at the end of the key bar open Exact's own pickers: an
  `input type="file"` opened with `showPicker`. Android shows the system Photo
  Picker for photos (`accept="image/*,video/*"`) and the document picker for any
  other file; iOS uses its own system pickers (not run here); neither asks for a
  permission, and a chosen file is copied under `app:/tmp/picked/` before
  `change` fires. The contract sends `name<TAB>path` per file to the data crate
  (grant `fs.read app:/tmp/picked`), which reads each (`fs.readFile`), sends it
  beside the terminal with `terminal.put` and types the path it landed at, as a
  dropped file is (at most 8 MB each, a toast says why a file was refused). The
  name is the one the picker reports (Android's Photo Picker names a photo by its
  library id, `1000000016.png`). The key bar scrolls sideways on a narrow phone.
  Not yet on the phone: pasting an image from the clipboard (Exact's
  `@exact/clipboard` read is data-code-only and this app has no `app.ts`),
  `terminal.download` through the share sheet, and receiving a share from another
  app (`share_target`). Checked on an Android 14 x86_64 emulator against a
  scratch regina-core: a gallery photo and a document landed byte for byte in the
  terminal's folder on the host and their paths were typed in.
- **Control socket and command line** (`regina-app::control`, `regina/data/src/ctl.rs`,
  `bin/regina-app`), 0.1.27's `regina-app do / ls / commands / status / check`. The
  window serves `$REGINA_APP_HOME/regina-app.sock` (0600; one JSON line each way, the
  old protocol: `{"do": name, "args": {...}}`, `{"ls": true}`, `{"commands": true}`,
  `{"status": true}`) and the `regina-app` binary beside the launcher is its client:
  `regina-app ls`, `regina-app do space.new --name api --folder /srv/api`,
  `regina-app do tab.select --index 2`, `regina-app commands`, `regina-app status`,
  `regina-app check [file or folder]` (reads keys.json, settings.json, themes/ and
  layouts/ and says what is wrong, never writes), `regina-app --skill` (the agent
  skill, `crates/regina-app/SKILL.md`). `do` takes `--key value` (JSON for lists) or one
  JSON object, and runs the same command table as keys.json and the palette: an unknown
  command, an unknown argument, a missing required one and a command the Exact app does not
  run yet (`ready: false` in `commands`) are refused with the reason before anything runs.
  The commands that name their target (`space.new`, `tab.new` with `name`, `folder`,
  `machine`, `argv`, `task`, `focus`, `space.rename`, `tab.rename`, `space.close`,
  `tab.close`, `terminal.kill`) run on the workspace; the others are the view's (the
  shown space, tab, pane, the palette, the theme): they reach the contract through the
  `controlInbox` poll, run through `runCommand` like a key and are answered by
  `controlAck`, one per poll (a script waits about a second each). `argv` starts the
  program in the new shell with `exec`, `task` is typed 4 seconds later. A view command
  with two arguments, or aimed at another pane (`--pane`, `--terminal`), is refused rather than
  run on the wrong pane. `shot` answers that the Exact window cannot draw itself (use the
  compositor's screenshot). The socket is Unix only; `REGINA_NO_CONTROL=1` turns it off, and a
  second window on the same home leaves it to the first. Not carried over: user JS mods
  (`check <mod folder>`), a second launch raising the first window (the host's).
- **The desktop sidebar** (the desktop derive only; the phone keeps its list). It is 0.1.27's: a head with the
  logo, a search and the sidebar's toggle (`layout.toggle sidebar`; a hidden sidebar leaves a Show Sidebar button in
  the terminal's header); a *Spaces* list with a `+` (a new space on the active host); under it a group per host (the
  old app's machine headers: a small host icon and name, a `+` for a new space there, a status dot, a chevron that
  folds it, a right-click or hover `...` for the host's menu) holding one slim row per space: a rounded-square avatar
  (the first letter or emoji, one of the old app's six hues chosen by a hash of the space key, so it is stable),
  its name, a grey note and, on the right, a red `!n` for terminals blocked, a blue dot for done ones, or the
  terminal count. A click opens the space's first terminal (its tab bar has the rest); a right-click or the hover
  `...` opens the space menu (New Tab, Rename, New Worktree, Open Worktree, Move, Close). Terminals no space holds
  are listed in folder groups, by their folder. Docked below, the *Agents* panel groups the agents of every host Needs you, Done, Working
  and Idle, each row 0.1.27's logo, name, the title after a dot, host, age and a status mark (dot, spinner ring, `!`);
  a click opens the terminal. The footer has Settings, the status Filter, the Tab Overview and the More menu. Built
  from `link`, `scroll`, `progress`, popover menus and the data crate's `Section.letter|tint|note|ahead|behind|tree`.
  - **Four kinds of rows, told apart by shape** (the owner: "there is no way to differentiate a folder from a space from
    a host or a shell"). Each kind differs by icon, indent, weight, size and ground, never by colour alone, and every
    colour is the app's own (`ui`, from the theme, so light, dark and scoped themes keep working):
    a **host** is a band on the raised ground (`ui.raised`, a `ui.border` line round it, 8 px of room above it) with
    its machine's icon in the text colour and its name in bold small capitals (11 px, `text-transform: uppercase`,
    letter-spaced), then the `+`, the status dot and the chevron; a **space** is a 30 px row with its avatar and its
    name in bold (600); a **folder group** is indented 12 px with a thin `ui.border` rule down its left, a folder icon
    (`icon.folder`, SF Symbol `folder` on Apple, `assets/icons/folder.svg` elsewhere) and its folder in monospace (11 px,
    muted), and the `+` for a new terminal there; a **terminal** of a folder group is a lighter 26 px row under that
    rule, regular weight, its program's glyph (or its project's icon) at 13 px, its folder and age in grey, no avatar.
    Selection (`ui.fill`), hover menus, right-click menus, the blocked and done marks and the rows' `testId`s are as
    before.
  - **Next Space and Previous Space** (`space.next`, `space.prev`) walk every row of the sidebar that opens a terminal,
    host after host in the sidebar's order: a space is one stop (opened on the tab it showed last), and each terminal of
    a folder group is a stop of its own, as a click on its row opens it. After the last they start again at the first;
    a host that is not connected has nothing to show and is passed over (`spaceWalk` in `app.contract`; a terminal the
    search hides walks its own host's rows as `AppCore::terminal`'s `space_prev`/`space_next` list them).
  - **One terminal, one row.** A core lists the terminals of every machine it links to as `name/tN` (COMPAT E2, M5),
    so a computer whose core links to a server the app also reaches directly would list that server's terminals a
    second time, as folder groups under the computer. `machine.list` gives each machine's core id (`id`); a terminal
    whose machine's id is the core id of another host the app is connected to (`AppCore::mirror_hosts`) is left out of
    the sidebar, the Agents panel, Go to..., the switcher, the waiting count and notifications, and is listed under
    that host only. While that host is not connected, or does not list that terminal itself (its list not come yet), the copy is listed, so no terminal is listed nowhere. The
    machine list is asked in the background every 30 s for a host whose core lists such terminals (every 4 s while
    the Machines screen is open, as before); a core that sends no machine ids hides nothing. No wire change.
  - **A space's git** (0.1.27's `spaces` mod). Every space the sidebar shows (a folded machine's are not) is read with
    `machine.exec` on the space's own machine (`on`): `git rev-parse --path-format=absolute --show-toplevel
    --git-common-dir --abbrev-ref HEAD` in the folder of its first terminal (one run: top, repo, branch), then
    `git rev-list --left-right --count HEAD...@{upstream}`. When it is first shown, when its folder changes, when one of
    its terminals is opened, and every 45 s after (`regina_app::git::REFRESH_MS`; 0.1.27's was 60 s); at most six per
    host at a time. The runs are asynchronous requests (`Backend::exec`, answered on a later tick; the network decodes
    the output on its worker thread), so the view never waits for git; a run that fails keeps what was shown (only
    git's own "not a git repository" clears it). The note is then the machine, the repo (unless the name says it) and
    the branch (unless the name says it, or it is `main`/`master`), 0.1.27's tail; after it `↑n` (green) and `↓n`
    (red), ahead and behind. A linked worktree whose main checkout has a space on the same machine is drawn under that
    space with 0.1.27's `├─`/`└─`. That is a grouping of the sidebar's rows only: 0.1.27 moved the spaces in the
    document (`space.move`), this app does not, and the phone's list keeps the core's order.
  - **A space's project icon** (prettymux's rule, `regina_app::project_icons`). Every space the sidebar shows, and every
    terminal of a host's folder groups, asks `project.icon {cwd, on}` of its core when the core lists the
    `project_icon` feature: the core finds the project's root and its favicon or logo where the files are (on the
    space's own machine through `on`) and sends a PNG, WebP or SVG of at most 64 KiB (see COMPAT A5). When first shown,
    when its folder changes and every 5 min after (`REFRESH_MS`), at most four per host at a time, never waited for.
    The app checks the bytes against the type, makes it a `data:` URL (`Section.icon`, `Row.projectIcon`) and draws it
    in place of the letter (`SpaceAvatar`); a terminal row draws it in place of its program glyph unless an agent runs
    there, whose logo stays. No icon, an older core or a failed call: the letter, as before.
  - **Agents follow the theme** (Settings > Themes > Agents, `regina_app::agent_theme`, docs/agent-theme.md). A switch,
    on unless turned off (`agentTheme`, kept with the app). Its terminals' colours always reach the programs (FACTS,
    per tab); this switch also asks each connected host's core that lists `agent_theme` to set its agents' theme key
    with `agent.theme {scheme}`: the light or dark of the host's own theme (Theme for This Host), else of the app's.
    Asked once per connection and again when that changes; off asks `{restore: true}` once per connection. A failed call
    is asked again after a minute. The page lists what the active host's core said for each installed agent.
  - **New Worktree / Open Worktree** (0.1.27's `worktree` mod), from the space menu, in a dialog. New: the field starts as
    the space's branch; Create runs `git show-ref --verify --quiet refs/heads/<branch>` in the main checkout, then
    `git worktree add <path> <branch>` (it exists) or `git worktree add -b <branch> <path> HEAD` in the space's
    checkout (600 s), at `<worktrees.directory>/<repo>/<slug(branch)>` (settings.json's `worktrees.directory`, default
    `~/.regina/worktrees`; `~` is that machine's `$HOME`, from its own `sh -c 'printf %s "$HOME"'`, or the host core's
    home for its own spaces), then opens an unnamed space there on the same machine (`space.new`'s path). Open: `git
    worktree list --porcelain` and `git for-each-ref` (the branches' dates), the main checkout first then the newest,
    filtered by the field; a pick opens the space that already shows that checkout (the deepest), else a new space in
    it. What git says (not a repository, a branch another worktree has, a folder that exists) is shown in the dialog.
    The pure parts (slug, the porcelain list, the counts, the paths, the home) are `regina_app::git`; the job is
    `AppCore::worktree_*`; the demo core answers git from its own repos (`mock.rs`, `MockGit`). The typed call is
    `regina_client::exec` (`ExecCall`, `ExecOutput`; `port::Request::Exec`), mirrored by `regina_app::exec`.
  - **Agent logos** are 0.1.27's: `regina-app/defaults/programs.json` is its `app/defaults/programs.json` byte for byte,
    `regina_app::programs::of` its `resolve` (an agent's own OSC 7501 `app` report first, then the foreground argv
    through the shells and interpreters that run it, a `match` alias, the generic `agent` that yields to Cursor's
    `agent`, the `program` glyph for anything else), with its tests ported, and `assets/icons/programs` its 128 icons
    byte for byte. The core's terminal record gives the report (`status.app`) and the argv (`foreground.argv`). A
    one-colour glyph (`tint`) is drawn in the text colour and a picture as it is, as 0.1.27's agents panel did; the
    Agents panel lists a terminal whose program is one of the table's agents (`claude` through `agent`) or that
    reported itself. Demo Mode has one agent of each (staging-1's `agents` space).
  - **Resizing.** The sidebar's right edge drags (200 to 480 px) and the Agents panel's top edge moves the border between
    the two lists (15 % to 85 %). Both follow the pointer on screen alone (Exact's `pan`/`panrelease`, the floating
    windows' way) and are written once on release to the layout's clicks: `layout.resize sidebar px`, and
    `layout.resize agents weight` (beside `spaces`' weight, 1:1 in 0.1.27's `main`); `LayoutView` reads them back
    (`sidebarPx`, `agentsShare`). Exact has no resizable-split primitive (its `navigationSplit` takes a width, not a
    drag); on Linux the host ignores `cursor`, so the edges show no resize cursor there (macOS and the web do).
- **Layout files** (`regina-app::layouts`, 0.1.27's): `layouts/<name>.json` in the app's folder
  (`$REGINA_APP_HOME`) are the old app's files, byte for byte: `main`, `vertical`, `terminals` and
  `win98` are written on first use (never over a file that is there), the person's own are read
  as they are, and the clicks on a layout (hidden, size, a stack's shown child) stay apart in
  `layouts/.state/<name>.json`, the shown layout's name in `shared.json` (`"layout"`). All the
  `layout.*` commands run, from the palette, keys.json (`ctrl-shift-b` is `layout.toggle:sidebar`,
  `ctrl-shift-l` is `layout.switch`) and the control socket: `switch [name]`, `clone name [as]`,
  `set layout`, `toggle|show|hide id`, `resize id px|weight`, `select stack child`, `reset [name]`;
  a shipped layout takes clicks only (`set` on one refuses a structure change, clone it first),
  `reset` keeps the old file as `<name>.json.old`. Settings > Interface lists the layouts.
  The Exact app draws its own window, not the tree, so what it takes from a layout is the
  sidebar (shown or hidden: the home route is the host's split, hidden it is a single column
  and the terminal fills the window, back to the list with Back or Ctrl+Shift+B), and the tab
  bar (shown or hidden; `tabs` with `vertical: true` hides the bar, the tabs are the sidebar's
  lists). The sidebar's width is the layout's (`sidebar` size, 268 by default, as the old app's: the home
  route's `navigationSplit` takes it as pixels, clamped to 200-480; the sidebar's edge drags it, see above). Not drawn, and named in `status`: JavaScript mods (`win98`),
  the side panel (`files`, `changes`), the status bar, floating blocks and a pane's frame look.
  A layout's `theme`, `font_size` and the other look fields are read (`LayoutView`) and not
  applied yet.
- **Font family, theme files, a light/dark pair, window size** (parity with 0.1.27's look settings).
  The font family in Settings > Terminal (and `font` in settings.json) is applied by the terminal
  canvas: the installed font of that name (found with fontconfig's `fc-match`, or by name in the
  font folders) is the upright face, its italic the italic one, bold is the variable weight or an
  embolden as ever, and the bundled Nerd symbols and the system fallbacks stay behind it. A family
  that is not installed, `System Mono` and `JetBrains Mono` keep the bundled JetBrains Mono. The Font
  list shows the installed monospace families (`fc-list`, refreshed every 30 s) plus the one the file
  names. The theme picked (a built-in one, a file of `themes/`, the pair) now reaches the terminal canvas
  itself, which used to draw graphite whatever was picked (the default theme keeps graphite).
  `themes/<name>.json` in the app's folder are 0.1.27's theme files (`background`, `foreground`,
  `selection`, an optional `cursor`, 16 `ansi` colours as `#rrggbb`; the old `colors` table for the
  old chrome is left alone): each is a theme named after the file in the Themes page and for
  `regina_theme`; `atom-one-dark` and `win98` are written on first use (never over a file), and
  0.1.27's `graphite`, `ink`, `moss` and `paper` presets are built in so a settings.json that names one
  still finds it. `theme: {"light": "...", "dark": "..."}` in settings.json (0.1.27's pair, also two
  selects on the Themes page) shows the light theme in the system's light appearance and the dark one
  in its dark: Interface > Appearance picks (`Auto` follows the system, which the data crate asks of
  the freedesktop portal or GNOME's gsettings on Linux, `defaults` on macOS, the registry on Windows,
  every few seconds on a thread of its own; `REGINA_SYSTEM_APPEARANCE=light|dark` overrides). The window
  size is kept in `window.json` (0.1.27's file, same shape) a moment after a resize and the `regina`
  launcher opens the next window at it (`EXACT_SIZE` wins). Exact's hosts take a size and give an app no
  call to place or move its window (a Wayland client cannot place itself, and 0.1.27 centred it there too),
  so the position and the maximized state are not remembered, and macOS and Windows open at app.json's size.
- **A theme per tab, per space or per host** (desktop). A tab's right-click menu has **Theme for This Tab…**,
  **Theme for This Space…** and **Theme for This Host…**; a space's right-click menu in the sidebar has the last
  two; Host Settings has a **Theme** section (a select, and **Browse Themes…** on the desktop). Each opens the
  theme picker: Settings > Themes' own list (the `ThemeSection` component, shared, not a copy) in a modal dialog
  with a filter field (type to narrow by name, Up and Down walk the rows and wrap, Enter sets the row held, a
  click sets a row, Escape or a click beside it closes with no change) and a preview of the row held. Its first
  row, **Default**, takes the scope's own theme away; it names what the scope then falls back to. Settings >
  Themes has the same filter. A terminal is drawn in its tab's theme, else its space's, else its host's, else
  the app's theme (Settings > Themes, or the light/dark pair): resolved every time a terminal is drawn
  (`regina-app`'s `theme_scope.rs`, called by the data crate's `terminal`, `paneFrames`, `overview`,
  `tabPicture` and `switcher` sources), so a new space or host theme reaches every tab under it that has none
  of its own, and a theme file removed from `themes/` is passed over as if unset. Each terminal's canvas
  session takes its own colours (`terminal.rs` `set_key_theme`, set only when it changes). The choices are one
  persisted view state, `themeScopes` (kept with the app on this device, like the settled tabs: nothing is
  written to a host's document and the protocol is unchanged, so another device keeps its own), entries
  `tab|<host>|<space>|<tab id>|<theme>`, `space|<host>|<space>||<theme>` and `host|<host>|||<theme>`, keyed by
  the host's id, the document's space id and tab id (a terminal no tab holds is its own tab, by its terminal
  key). On the phone the Host Settings select works; the tab and space menu items and the picker dialog are
  desktop only (the phone has no right-click, and the picker is a dialog with a field). The app's own colours
  stay those of the app's theme: a scope changes its terminals' colours only.
- **The whole app in the theme's colours** (desktop and phone). The theme of Settings > Themes (the light/dark
  pair's when one is set) colours the app, not only its terminals: a light theme makes the app light and a dark
  one dark (Exact's `setScheme`, so the platform's own controls, menus and sheets follow, and the root's
  `color-scheme`), and its grounds, text, lines and accent are made from the theme's background, foreground and
  palette (`regina-app`'s `chrome.rs`, the data crate's pure source `appColors`): `bg` the theme's background,
  `raised` (dialogs, menus, the Go to... card) and `fill` (hovered and pressed controls, chips) small mixes of the
  foreground into it, `fg` the foreground, `muted` and `faint` mixes of foreground and background, `border`,
  `selected` (a mix with the accent), `accent` the theme's blue (else its next bright hue that stands out) as the
  root's `accent-color`, `onAccent` and `danger`. Each text colour is checked against both grounds with WCAG 2's
  contrast ratio: `fg` and `muted` at 4.5:1, `faint`, `accent` and `danger` at 3:1; a mix that falls short moves
  toward the foreground, and a foreground that falls short toward black or white (a unit test runs every
  built-in theme and the shipped theme files through it). Exact's theme tokens (`app.forma`, a root `theme`
  block) are fixed when the app is built, so the colours reach the view as Exact's own sample apps theme at run
  time: one value (`ui`) the root `provide`s and the components `inject`, written where the view used to name a
  platform role (`-exact-label` is `ui.fg`, `-exact-secondary-label` `ui.muted`, `-exact-tertiary-label`
  `ui.faint`, `-exact-tertiary-fill` `ui.fill`, `-exact-separator` `ui.border`, the backgrounds `ui.bg` and
  `ui.raised`, `-exact-system-red` `ui.danger`). Not themed: a grouped list's cards (Settings' sections, whose
  card colour Exact fixes at build time) and the platform's own controls, which take the scheme and the accent
  only. A tab's, space's or host's theme changes its terminal's colours and leaves the app's: the terminal
  route's ground, a pane's and a floating window's (their title bars, the find bar, the phone's header) are `ui.bg`, and
  only the canvases draw in the scope's theme. Appearance (Light, Dark, Auto) picks which theme of a light/dark pair
  is the app's; it never sets the scheme itself, which is always the app theme's.
- **A background image per theme** (Settings > Themes, for the theme shown). **Choose…** (Exact's file picker) or a
  full path typed in the field (`/…` or `~/…`) and **Use**; **Opacity** (5 to 100 %, 30 % at first, so the text stays
  readable), **Fit** (Fill: covers the terminal, cut at its edges; Fit: whole, bands beside it; Stretch) and
  **Remove**. The data crate (`data/src/background.rs`) reads only the file picked, checks it (a PNG or a JPEG, the
  formats Exact's image code decodes; at most 32 MB and 64 megapixels, the header's size checked before anything is
  decoded) and says why when it refuses one (not a picture, too big, no such file, not a full path); the setting
  then keeps what it had. An accepted picture is scaled to fit 3840 px and written once, as plain RGBA, to
  `backgrounds/` in the app's folder; the setting (`themeBgs`, a persisted view state: `theme|path|opacity|fit|copy`)
  keeps the path as given and that copy. A typed path is read again when the file changes (its size or time); a
  picked file is Exact's temporary copy, so its copy in `backgrounds/` is what is drawn, and a file removed since
  keeps showing that copy. A kept copy is drawn only when it is the module's own (`backgrounds/<16 hex>.rgba`: no other
  folder, no `..`), and each change of `themeBgs` deletes the copies the list no longer draws (`themeBackgroundPrune`,
  a picture removed or replaced; the first list after launch deletes nothing). A path with `|` (the entry's
  separator) is refused. Every terminal drawn in that theme (the app's, or a tab's, space's or host's) gets
  the copy (`Term.bgImage`, `bgOpacity`, `bgFit`, also per pane), and the GPU canvas (`gpu/src/lib.rs`, inputs
  `bg`, `bg_opacity`, `bg_fit`) reads it once into a texture and draws it as one quad over the theme's background
  and under the cells' own backgrounds and the text (the scene's first quad, the whole canvas in the theme's background, is
  left out then: the pass's clear is that colour, and drawn it hid the picture), lets the texture go when the picture
  is taken away (its own small pipeline, `BACKGROUND_SHADER`): nothing is
  decoded while text is drawn. The text rows the headless host and the theme preview draw show no picture. The
  phone has the same section; there the picker is the only way in.
- **Opening a terminal is a view swap** (0.1.27 kept every tab's terminals attached; `regina/data/src/lib.rs`
  `warm_terminals`). The desktop attaches the terminals of every connected host before they are opened, a few
  per request, the most recently active first, at most 24 (about 2 MB each with 1000 lines of history), each at
  the size its program already has and unfocused (the core drains focused streams first): a click shows a screen
  that is already drawn, and only then resizes it to the canvas. A terminal that is not warm attaches at once at
  the size a canvas last reported, not a round trip later when its canvas reports one. An attach never queues
  behind other requests
  (`regina-client`'s port runs attaches on threads of their own and `machine.exec` on its own lane: the sidebar's
  git used to hold a click's attach for seconds on a slow machine). `REGINA_WARM=0` turns warming off, and
  `REGINA_PERF=1` prints the open path's timestamps (attach, stream, frame, the canvas's bind and render) to stderr.
- **Resize**: the canvas re-fits the grid on every window size and tells the
  core (the existing `size` path). `home` is a split route, so a wide window
  shows the session list beside the terminal.
- **Pairing**: no camera on a desktop, so the connect sheet has a field for
  the `regina://pair?...` link `rgn pair` prints (the QR button is hidden);
  Set Up Manually stays.
- **Host store**: Exact's secret store. Linux: a `0600` file under
  `$XDG_DATA_HOME/exact/com.patcito.regina/secrets` (Exact's own Linux store;
  not encrypted, and not libsecret). Windows: Exact keeps secrets in memory
  only at the pinned commit, so a Windows build forgets paired hosts when it
  quits until Exact stores them.

Needs and limits: Exact's Linux host draws in a Wayland window (or on a
DRM/KMS console), not in an X11 window. The terminal canvas is a wgpu surface,
so the machine needs a Vulkan driver (Mesa's `vulkan-swrast` makes a plain VM
work); without one the terminal area stays blank (Exact reports `no suitable
graphics adapter`). The package carries `libregina_gpu.so` beside the host,
where Exact looks for it, byte for byte: the host opens a module only when its
sha256 is the one baked into the host (`GPU module ...: digest mismatch`
otherwise), so the packager never strips it and refuses one the host does not
name. Exact's Linux window also draws the GPU canvases only with
`EXACT_GPU_RENDER=1` (its Windows window sets it itself): the `regina` launcher
sets it, and so does the data crate for a run that did not come through the
launcher. The files the app names by path (the logo) are read from an
`assets/` folder, `EXACT_ASSETS` (the current directory otherwise): the
package ships `bin/assets` and the launcher points `EXACT_ASSETS` at it. 0.1.32
had none of the three, and drew a blank terminal and no logo. Exact has no Linux release profile: the binary is
its `host-dev` build (optimized, development update trust), and the secret
store is a `0600` file. Windows is "early" in Exact and has no `--variant`
builds. Nothing here signs or uploads anything.

Checking it without a window: `bun exact.mjs agent linux` drives the host
headless. A drive gets the text rows for the terminal; with
`REGINA_NET_ON_HOST=1`, `EXACT_GPU_RENDER=1` and a Vulkan driver
(`VK_DRIVER_FILES`) it draws the real canvas, which is how the desktop was
screenshotted against a scratch regina-core (`regina-core pair --host 127.0.0.1`
for the link). The agent's `type` replaces the field's whole value, so only its
first line of typing in a session lands whole.

### Sounds, the badge, this computer's core, machines and updates (desktop)

The desktop derive only: the phone layout shows none of it.

- **Attention sounds** (`sounds.enabled`, `sounds.done`, `sounds.blocked` in settings.json, Settings > General):
  the built-in MP3s of the old app, or a file (absolute, or relative to the app's folder), played by the first of
  `afplay`, `paplay`, `pw-play`, `ffplay`, `mpg123`, `mpv` that works, on a thread of its own
  (`regina-app::attention`). Exact has no sound output on Linux and Windows (`ExactSound` is Apple and Android
  only, and a contract `sound` needs the app to declare its files), so the data crate spawns the player as the old
  app did. `REGINA_NO_SOUND` mutes. Windows has no player wired up yet.
- **Notifications** stay `@exact/notifications` (macOS, iOS, Android). Exact has no notification module on Linux
  or Windows, so on Linux the data crate runs `notify-send` for the same alert (`alertNotify`, `REGINA_NO_NOTIFY`).
- **The system tray** (Linux; `tray` in settings.json, on by default, Settings > General): `crates/regina-tray`
  serves a freedesktop StatusNotifierItem and its dbusmenu from the data crate (`data/src/tray.rs`, ksni on zbus,
  the stack Exact's Linux accessibility already links). Exact's Linux host has no status items (`-exact-menu="status"`
  is Windows only) and cannot hide, minimize or raise its window, so the tray is Regina's own: the Regina logo, a dot on
  it and the item's `NeedsAttention` status while sessions are blocked (the badge Linux has no other way to show), a
  menu of New Session, each waiting session, Settings and Quit, and a click on the icon (which asks for the window,
  best effort). Show/Hide and close-to-tray are **not** offered: they cannot be done without the host (the upstream
  issue text is `exact-issue-tray-window-control.md`). The view says what to show with `trayUpdate`, polls the choices
  with `trayPoll` once a second and settles them with `trayAck`. A desktop with no tray (GNOME without its
  AppIndicator extension) shows nothing and the app is unchanged. `REGINA_NO_TRAY=1` keeps it off. The previous
  desktop app (0.1.27) had no tray.
- **The app icon's badge** is `setAppBadge` of `@exact/notifications`: the number of blocked terminals on every
  connected host, when `notificationStatus().badge` says the host has one (the Dock on a Mac). Linux and Windows
  have none, as the matrix says.
- **This computer's core** (`regina-app::core_local`, `data/src/setup.rs`): a desktop with no host looks for
  `regina-core` (the `core` setting, PATH, the login shell's PATH, `/usr/bin` where the Arch `regina-core` package
  puts it, `~/.local/bin`, Homebrew, mise, Nix, cargo), starts it with `regina-core server start`, and lists it as
  "This computer". With none installed the empty state offers **Install regina-core** (the core's own installer),
  and Settings > General shows its version, **Start**, and **Update** (`regina-core update`, terminals kept; a core
  a package manager owns says which command to run). Only one of these steps runs at a time, on a thread, and the
  screen follows its state.
- **Machines** (Settings > Machines): the active host's `machine.list`, and add, rename and remove through the
  core's own calls (`Backend::rpc`, one generic request that regina-client's port passes through). On this computer
  an add goes through `regina-core machine add` instead, because only the CLI can copy `rgn` to the machine
  (`--install`). Logging in to a machine that asks for a password needs a terminal (`rgn machine login`).
- **Updates**: GitHub's latest release is asked for at launch and every twelve hours; when it is newer than the
  running version a banner and Settings > General say so with the command to run (the AUR helper on Arch, brew
  on a Mac). Nothing is installed by the app. The running version is `REGINA_APP_VERSION` (set at build) or
  pacman's record of `regina-app`; when neither is known there is no notice. `REGINA_NO_UPDATE_CHECK` turns it off.
- **Scroll speed** (`terminal_scroll_speed`) multiplies the wheel, and the scroll thumb can be dragged. The
  terminal opacity setting is not done: Exact's painted hosts have no translucent window. A `file:line` link opens
  at its line when settings.json has an `editor` (for example `code -g {path}:{line}:{column}`): the old app gave the
  line only to its JS link handlers, which Exact cannot run.

### The Mac app

Exact's macOS host is a native AppKit app (Swift, `ExactMac`) around the same
Rust data crate and the same wgpu terminal canvas (`libregina_gpu.dylib`, Metal
underneath). `app.json` declares `host.macos` (a 1100x720 first window,
minimum 480x360, macOS 14) and `deploy.store.macos: "0"` (no update stream:
what is built is what runs).

**It builds on this Linux machine.** Exact's own `bun exact.mjs mac` refuses
to run off a Mac, but the pipeline under it does not need one once the Apple
cross SDK is there (the same `darwin.artifactbundle` the iOS build uses, from
`EXACT_APPLE_SDK`): the Rust crates link through `ld64.lld` against the
SDK's stubs, SwiftPM builds `ExactMac` for `macosx`, `rcodesign` signs ad hoc.
Three small things in Exact assume a Mac, and
`mobile/patches/exact/0001-macos-cross-from-linux.patch` supplies them (the
pin in `EXACT_SDK_PIN` does not move; `scripts/mobile/fetch-exact` applies the
patch to the checkout, once, on Linux only): the Mac target is the build
machine's own architecture there (`rustc -vV`), the app icon comes from
`iconutil`, and the signature check calls `codesign --verify`. The patch gives
the first the Mac triple (`EXACT_MAC_TARGET`, default `aarch64-apple-darwin`)
and the other two portable stand-ins (an `.icns` writer; `rcodesign
print-signature-info`, since `rcodesign verify` documents itself as
unreliable).

```sh
scripts/mobile/fetch-exact                      # SDK at the pin, plus the patch
rustup target add --toolchain 1.100.1 aarch64-apple-darwin x86_64-apple-darwin  # the SDK's rust-toolchain.toml; not under safewrap
scripts/mobile/package-macos                    # Apple silicon -> ~/apk-outbox/regina-exact-macos-<sha8>.tar.gz
scripts/mobile/package-macos --arch x86_64      # Intel Macs     -> regina-exact-macos-x86_64-<sha8>.tar.gz
```

`package-macos` builds the libraries (`macos-<arch>` and `host`), runs
`host/apple/build.mjs --distribution --unsigned` (Exact's "Mac signing input"
build: production trust, an ad hoc signed `.app` that keeps the baked receipt),
checks the bundle (Mach-O of the right architecture, `LC_BUILD_VERSION`
macOS 14, every dylib, the GPU module, the icon, the signatures) and packs
`Regina.app` with a README into the tarball. The `.app` is about 35 MB.
Nothing is signed with a credential and nothing is uploaded.

**What was and was not checked.** The build completes and the bundle verifies
structurally. Nobody launched it: this machine has no macOS, so there is no
screenshot of the Mac window, no Keychain write and no keyboard run. What the
Mac will do with the terminal canvas follows the Linux-host runs (same
crates), and the Cmd shortcuts below are unit-tested, not driven.

**Opening it.** The app is ad hoc signed and not notarized (that needs a
Developer ID certificate and an Apple notary account, which this repository
does not hold and never will), so Gatekeeper refuses the first launch of a
downloaded copy. Right-click (Control-click) `Regina.app`, choose Open and
confirm; or, in Terminal, `xattr -dr com.apple.quarantine /Applications/Regina.app`;
on macOS 15 and later, System Settings, Privacy & Security, Open Anyway after
the first blocked launch. A Developer ID build is `requiresResigning`: Exact's
documented path is to take the same `.app`, embed the profile, sign it inside
out with the hardened runtime and notarize it (`docs/reference.md`, "a native
Mac app for a separate Developer ID signer"); that is for whoever holds the
certificate.

What differs from the other desktops:

- **Keys**: Cmd+C copies the selection and Cmd+V pastes (plain Ctrl+C and
  Ctrl+V stay the program's), Cmd+plus, Cmd+minus and Cmd+0 change the font
  (Cmd+Shift+= works for the plus key), Cmd+click opens a link. Option sends
  Alt (Settings, Keyboard). Exact's macOS host has the paste event and
  `copyText`, so the data crate does not shell out to a clipboard tool there.
- **Mouse and trackpad**: a mouse pointer selects as on the other desktops;
  two-finger scrolling arrives as wheel events and scrolls the scrollback; a
  trackpad pinch arrives as Ctrl+wheel and changes the font.
- **Window**: resizing re-fits the grid and tells the core, and a wide window
  shows the session list beside the terminal (the desktop layout, chosen from
  `page.platform == "macos"`).
- **Pairing and secrets**: paste the `regina://pair?...` link `rgn pair`
  prints (no camera button on a desktop layout). The paired hosts' tokens and
  pins are one secret, `regina-hosts`, kept by Exact's own secret store, which
  on macOS is the Keychain.

## Phase plan

- **Phase 0 (done):** libghostty-vt for Android and iOS from Linux, verified;
  `regina-vt` with tests against the real library; the Exact app scaffold
  with the five screens' navigation and a proof-of-life terminal; the release
  pipeline (build, sign, upload) without credentials; `DESIGN.md`.
- **Phase 1:** the shared client crate and the transport decision; pairing by
  QR; the terminal as a GPU canvas with live output, scrollback and selection;
  keyboard input and the accessory bar; echo prediction shared with the
  desktop; first TestFlight and Play internal builds. Pat moved the rest of
  the UI here too: the home screen and switcher to spec (thumbnails of each
  terminal's screen), settings, themes, several hosts, notifications for
  blocked or finished sessions (built: "The screens").
- **Phase 2:** background notifications through push from the core, store
  release.

## Building

Toolchain once (Linux):

```sh
git submodule update --init --depth 1 shared/vendor/ghostty
mise install zig@0.16.0
scripts/mobile/fetch-exact                       # Exact SDK at the pin + the app's CLI shim
rustup target add aarch64-linux-android aarch64-apple-ios
```

Android also needs `ANDROID_HOME` with an NDK and the SDK platform Exact pins
(`bun mobile/regina/exact.mjs setup --check --platform android` names it) and a
JDK 17+ in `JAVA_HOME`. When the machine's SDK is read-only and lacks that
platform, an SDK of your own that links the rest works: a directory with
symlinks to the shared `build-tools`, `ndk`, `cmdline-tools` and
`platform-tools`, plus `sdkmanager --sdk_root=<it> 'platforms;android-37.2'`;
point `REGINA_ANDROID_HOME` at it (it wins over an `ANDROID_HOME` a login
profile forces on every shell). iOS needs `EXACT_APPLE_SDK` (a `darwin.artifactbundle`;
Exact's `scripts/fetch-sdk.sh` makes one) and rcodesign 0.29.

Libraries, then tests:

```sh
GHOSTTY_APPLE_SDK=$EXACT_APPLE_SDK scripts/build-mobile-libs.sh --stage-sdk-only   # only under safewrap
scripts/build-mobile-libs.sh --target android-arm64,android-x86_64,ios-arm64,ios-sim-arm64,host
mobile/tests/run.sh
```

Where builds run inside the `safewrap` sandbox (it only sees the working
directory and clears the environment), run them from the repository:
`safewrap env ZIG="$(mise where zig@0.16.0)/zig" scripts/build-mobile-libs.sh ...`.
The `scripts/mobile/*` scripts do this themselves when `safewrap` is on PATH
(`REGINA_NO_SAFEWRAP=1` turns it off). They pass the variables a build needs
through a private file the sandbox reads and deletes, never on a command line.
Anything the build must read has to be under `mobile/` then: an Android SDK
of your own (`REGINA_ANDROID_HOME`, e.g. `mobile/.build/android-sdk`) and the
upload keystore (`EXACT_KEYSTORE`); the scripts refuse a path outside it. The
Apple SDK and rcodesign are linked or copied into `mobile/.build` for you.

## Releasing the mobile apps

Regina has its own pipeline and its own identities: app id
`com.patcito.regina` (the `dev` variant installs beside it as
`com.patcito.regina.dev`, "Regina Dev"), its own EAS project (slug `regina`),
its own provisioning profiles. No credential lives in this repository: every
key, profile and token is a path or a value in the environment.

| Step | Command | Needs |
|---|---|---|
| 0. preflight | `scripts/mobile/preflight --platform android\|ios` | toolchain only |
| 1. build | `scripts/mobile/build-native android` (APK) / `android --bundle` (AAB) / `ios` (unsigned IPA); `--variant dev` for the dev app | Android: none for an APK (this machine's local key, below), the upload key for `--bundle`. iOS: none |
| 2. sign (iOS) | `scripts/mobile/sign-ios mobile/dist/ios/<name>.ipa` | `REGINA_IOS_P12`, `REGINA_IOS_P12_PASSWORD_FILE`, `REGINA_IOS_PROFILE` |
| 3. upload | `scripts/mobile/upload ios <name>-signed.ipa` (share link) or `--submit` (TestFlight); `upload android <file>` or `--submit` with an `.aab` (Play internal) | `EXPO_TOKEN`, `REGINA_EAS_PROJECT_ID`, `REGINA_EAS_OWNER`; for `--submit`: `REGINA_ASC_APP_ID` / `REGINA_PLAY_SERVICE_ACCOUNT` |

Android signing (build step): `EXACT_KEYSTORE` (path), `EXACT_KEYSTORE_PASSWORD`,
`EXACT_KEY_ALIAS`, `EXACT_KEY_PASSWORD`, all four or none. With none, an APK is
signed with this machine's local key: one PKCS12 keystore outside every checkout
(`~/.local/share/regina/android-local.keystore`, its random password in
`android-local.keystore.pass` beside it, both `0600`; `REGINA_ANDROID_LOCAL_KEY`
names another), made on the first build and copied into `mobile/.build/signing`
for the sandbox. Every APK built on the machine, from any worktree, carries the
same certificate, so a new one installs over the last as an update and the app
keeps its data (paired hosts, settings). Gradle's own debug key was made afresh
in the sandbox's empty home for every build: no APK could update the previous
one, the only way to install it was to uninstall the app first, and that
deleted the paired hosts. `build-native` checks the APK's certificate against
the key it asked for and refuses one that differs. The phone that has a build
signed the old way needs one last uninstall. Versions: `EXACT_VERSION` (0.1.0)
and `EXACT_BUILD_NUMBER` (the minutes since 2026-01-01 UTC, so each build is
newer than the one installed: Android refuses a lower versionCode, which also
only an uninstall gets past; set it for a store upload).

Every build takes `/tmp/exact-rust-build.lock` and needs 25 GB free
(`REGINA_BUILD_LOCK`, `REGINA_MIN_FREE_GB`); output lands in
`mobile/dist/<platform>/regina[-dev]-<version>-<build>-<sha>.<ext>` with a
`SHA256SUMS`. `sign-ios` writes `<name>-signed.ipa` and refuses to finish
unless the result verifies: Mach-O arm64 for `ios`, the embedded profile is the
given one, the profile's application id matches the bundle id, the signature
carries that application id, and the profile has not expired
(`sign-ios --verify <ipa>` re-checks any IPA). Each script takes `--dry-run`.

Not run yet (they need credentials that do not exist yet): `sign-ios` on a
real certificate and profile, `upload`, `build-native android --bundle`. Those
are first run by a person who holds the keys. Two things to check on that
first run: by default `sign-ios` signs with every entitlement the profile
grants (wildcards such as `keychain-access-groups` included), where the
narrower set Exact asked for is in the build's `.receipt.json`
(`REGINA_IOS_ENTITLEMENTS` takes a plist of exactly those); and a
non-interactive `upload ios --submit` also needs App Store Connect API key
credentials, which EAS reads from its own environment or prompts for.
