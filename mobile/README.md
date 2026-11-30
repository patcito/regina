# Regina mobile (iOS and Android)

Status: **phase 1 in progress.** Every screen of `DESIGN.md` is built
(Lane C, "The screens" below) and driven by tests on Exact's headless Linux
host, over a mock backend (Demo Mode); the network client (Lane A) and the
GPU terminal canvas (Lane B) land beside it. **Neither app has been launched
on a phone, an emulator or a simulator**: what they show on a device is
unverified.

```
mobile/
  regina/            the Exact app (app.json, app.contract, data/ crate, assets/)
    app.contract       every screen; terminal.contract the canvas slot
    app.forma          Regina's icon set (assets/icons, drawn by tools/make-icons.mjs)
    app.test.contract  the screens' tests, run headless on the Linux host
    tools/             make-icons.mjs, screenshots.sh
  crates/regina-app/ the app's state: the Backend seam, the mock, the regina-client
                     adapter, pairing, settings, themes (no UI, plain cargo test)
  crates/regina-vt/  safe Rust wrapper over libghostty-vt: VT bytes in, a grid out
  crates/regina-client/  the herdr-core client (QUIC, TCP fallback, pairing, the polled port)
  regina/net.contract    the network's shapes (hosts, workspaces, sessions, replies)
  patches/           the patch that lets ghostty's build target iOS from Linux
  EXACT_SDK_PIN      the expo/exact commit every build uses
  DESIGN.md          the UI spec for phase 1 on
  libs/              build output of scripts/build-mobile-libs.sh   (gitignored)
  dist/              build output of scripts/mobile/build-native      (gitignored)
  .build/            scratch: staged sources, SDKs, caches           (gitignored)
scripts/build-mobile-libs.sh   cross-compiles libghostty-vt per target
scripts/mobile/                fetch-exact, preflight, build-native, sign-ios, upload
```

Phase 0 changed nothing under `app/` or `core/`. Phase 1's transport adds to
core: the shared wire-format crate `core/crates/regina-wire` (herdr-core
re-exports it, the protocol is unchanged), a stateless `pair` command that
prints what is already configured, and a QUIC close when the core stops. No
API method, auth path or state file is added. The desktop app is
untouched.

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

libghostty-vt is ghostty's VT engine with a C ABI, the same one the desktop
app draws (`app/crates/ghostty-sys`). It is built by Zig from the
`app/vendor/ghostty` submodule.

1. `scripts/build-mobile-libs.sh` cross-compiles it into a **static library**
   per target, `mobile/libs/<target>/lib/libghostty-vt.a`:

   | target | Zig target | Rust target | what uses it |
   |---|---|---|---|
   | `android-arm64` | `aarch64-linux-android.29` | `aarch64-linux-android` | phones |
   | `android-x86_64` | `x86_64-linux-android.29` | `x86_64-linux-android` | the emulator |
   | `ios-arm64` | `aarch64-ios` | `aarch64-apple-ios` | iPhone, iPad |
   | `ios-sim-arm64` | `aarch64-ios-simulator` | `aarch64-apple-ios-sim` | the simulator on Apple silicon |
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
   `patches/0001-ios-cross-sdk.patch` there; `app/vendor` is never modified.
   The patch makes two changes: `pkg/apple-sdk/build.zig` takes the SDK from
   `GHOSTTY_APPLE_SDK` as the target's libc (through Zig's Apple compatibility
   headers, which Xcode 27's `math.h` needs) instead of failing, and
   `src/build/GhosttyLibVt.zig` adds the SDK paths for any Apple target rather
   than only when the build machine is a Mac.

   One more iOS-only step: the archive bundles Zig's compiler_rt, which on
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
| Contract elements: a row of styled `text` runs per terminal row | Contract + Rust data | all | **Phase 0 uses this.** Exact, accessible, selectable; fine for a static grid. Likely too heavy for a 120x40 grid redrawn at typing speed (one text node per run). |
| `canvas surface=terminal(...)` drawn by a **GPU module** (`gpu/` crate, `exact_gpu::Surface`, wgpu) | Rust | all | **Recommended for phase 1.** One renderer for iOS and Android in Rust, which can depend on `regina-vt` and a glyph atlas. Exact loads it after first pixel. |
| `canvas` drawn by `app.ts`'s `draw` with the Canvas 2D API | TypeScript | all | Works, but it ships Hermes and moves every frame through JS. |
| Access hatch on iOS: Swift in `modules/apple/*.swift` gets the node's `UIView` | Swift | iOS | Possible (CoreText drawing, link the xcframework), but iOS only. |
| Access hatch on Android: Rust `exact_painted::Hatches` in `modules/android/`, drawing an overlay recording | Rust | Android | Android paints its own pixels, so there is no Android `View` to hand over; the hatch is Rust, not Kotlin. |
| `ExactModule` in `modules/apple` (Swift) / `modules/android/Module.kt` (Kotlin) | Swift / Kotlin | per host | For calls into platform APIs (keychain, camera), not for drawing. |

So the earlier reading that "Android app modules are Kotlin-only, with no
jniLibs hook" is true of `ExactModule` calls, but it is not the path: Android
native code reaches the app as Rust (the data crate, a GPU module, a Rust
hatch), all statically linked into the host library Exact builds.

### Talking to herdr-core: regina-client

`crates/regina-client` is the app's client for herdr-core. It speaks the
core's own wire format, which lives in one shared crate,
`core/crates/regina-wire`: frames and their payloads, key and echo-sync
datagrams, the `REGINA-AUTH` preamble, certificate pinning (SHA-256 of the
core's Ed25519 certificate, no CA), the QUIC settings, the direct `hello`
offer, key retransmission, and the pairing code. herdr-core re-exports each of
these from where they were (`wire`, `quic::proto`, `quic::cert`,
`quic::client`), so the core and the phone run the same code and the wire
protocol did not change.

What the client does:

- **One thread per connection**, running one current-thread tokio runtime
  (no multi-thread scheduler on the phone). Calls are non-blocking or bounded
  by a timeout; blocking ones refuse to run on the client's own thread.
- **QUIC first**, the pinned TLS-over-TCP fallback (`tcp_listen`, ALPN
  `regina/1`) when UDP does not get through. After two QUIC failures in a row
  it starts with TCP; on TCP it probes QUIC every two minutes and moves back
  after two good probes; a QUIC path with severe loss or RTT for three
  seconds (the core's own thresholds, `quic/tcp.rs`) moves to TCP. The phone
  uses a 3 s keepalive and a 12 s idle timeout, so a dead path is noticed
  fast; the core now closes its QUIC endpoint when it stops, so a restart is
  noticed at once.
- **Reconnects** with exponential backoff and jitter (0.5 s up to 30 s). A
  wrong pin, a refused token (QUIC says `unauthorized`; TCP twice in a row),
  another protocol generation or another core id at the address stop it for
  good (`Failed`) until `reconnect()`.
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
  whatever the CLI calls itself (`0.1.26`, `hc 0.1.26`, `rgn 0.1.27`).
- **Flow control**: the core's 256 KiB window per stream; the app gives the
  bytes back as it takes each event (`recv_timeout`/`try_recv`), so a slow
  screen slows the stream rather than growing memory.
- **Lists**: `events.subscribe` keeps the terminal records current (the
  desktop app's own event rules); workspaces are the desktop's spaces (the
  `herdr-app` layout document, terminals labelled `herdr.space`), then one per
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

### Pairing: `rgn pair`

`pair` (in the core's CLI, whatever it is called: `rgn pair`, `hc pair`)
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
  first, then the LAN, at most three each; `--host` names them instead.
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

### The Exact data crate's network module

`regina/data/src/net.rs` puts regina-client in the app. Exact's own network
requests are HTTP and WebSocket only, so the data crate runs the client's
threads itself (UDP and TCP sockets, which iOS and Android allow) and tells
the view about changes with Exact topics announced from those threads
(`Native::changed`; `store.observe_topic` in the answers that read them):

- `reginaNet()` → `NetState` (net.contract): every paired host with its
  state (`connecting`, `connected`, `reconnecting`, `failed`, ...),
  transport, version, echo support, RTT and its workspaces and sessions
  (title, cwd, foreground program, status, message, last activity, size).
  Watches `regina.net`.
- `reginaScreen(id, cols, rows)` → `Screen`: a live terminal; the first ask
  attaches, a new size resizes, output is fed to libghostty-vt (regina-vt)
  and drawn as styled runs. Watches `regina.screen`.
- Mutations (`NetReply`): `reginaPair(uri)` (reads the code, keeps the
  host, connects), `reginaAddHost`, `reginaForget`,
  `reginaReconnect`, `reginaInput(id, text)` (value: the input sequence),
  `reginaKeys(id, bytes)`, `reginaResize`, `reginaCreate(host, workspace)`,
  `reginaClose`, `reginaRename`.
- Paired hosts (tokens included) are one secret, `regina.hosts`
  (`secret.keep`: Keychain on iOS, Keystore-wrapped files on Android).
- The bake runs on the build machine with no host and no secret store, so
  these sources answer `DeferredAtBake` there: nothing network-shaped is
  compiled into the plan, and the device asks at boot.
  `REGINA_NET_ON_HOST=1` lets a desktop development run answer them.

For the screens (Lane C): `app.contract` uses net.contract's shapes and
declares `resource net = reginaNet()` and `mutation netReply`; a screen reads
`net.hosts` and sends `send netReply = reginaInput(id, text)`. The app state
crate's `ClientPort` maps one to one onto `regina_client::port::Network`
(dial, hang_up, request, drain), and its `Dial` carries a `Host`'s address,
pin and token (add the TCP fallback address to it).

Verified here (`mobile/tests/run.sh client`, `netem`): against a real
herdr-core built from this checkout and started with scratch state, the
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
8% loss) in an unprivileged network namespace. Not verified: a real phone
network (cellular handover, NAT rebinding), and anything on a device.

### Echo prediction

`app/src/echo_predict.rs` (about 3,500 lines) is a pure state machine with no
GPUI dependency (its own header says so). Phase 1 moves it into a crate both
the desktop app and the mobile data crate depend on, so typing on a phone over
a slow link predicts exactly as the desktop does. Its output is the predicted
overlay on the input line, which the terminal renderer draws. Its inputs are
more than keys and remote bytes, and the mobile client has to supply all of
them:

- the wire's echo side channel: the `regina_echo` feature, `PTY_STATE`
  termios samples (`ICANON`/`ECHO`) and the input sequence ACK watermark
  (no ACK, no prediction);
- the directory listing the core sends ahead for Tab prediction;
- the terminal's modes (alternate screen, mouse tracking, Kitty keyboard,
  cursor visibility, scrollback view), which on mobile come from
  libghostty-vt through `regina-vt`.

Its tests build a real terminal with the desktop's `crate::vt::Vt`, so they do
not move "unchanged": the shared crate needs a VT dependency of its own (the
shared binding above).

### Open risks

- **Rendering cost** of the Contract-element grid (phase 1 moves to a GPU module).
- **QUIC from an Exact app**: the data crate owns its sockets (above); a
  phone that suspends the app also suspends them, and the client reconnects
  and resumes when it runs again. Background keepalive is not attempted.
- **Keyboard:** the accessory bar and modifier keys need Exact's key events
  to carry Ctrl/Esc/arrows from a soft keyboard; unproven on device.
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
  a log line or the diagnostics report.
- **Pairing.** The connect sheet's two ways: "Set Up Manually" (address,
  port, name, token, fingerprint, each validated as typed; the fingerprint
  is required, as herdr-core and regina-client have no trust on first
  use) and "Pair via QR Code" (the back camera through
  `@exact/media-capture` and the `exact-camera` view,
  `@exact/barcode-detection`'s live `detectedBarcodes`). A `regina://pair?…`
  link (`host.ios.urlSchemes`, `host.android.urlSchemes`) opens the same
  confirmation. Re-pairing an address with another certificate asks first.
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

### Exact modules checked and used

| Need | Used | Checked, not used (why) |
|---|---|---|
| lists, rows, sections | `list appearance="auto" listStyle="inset-grouped"`, `link` rows, `EmptyState`, `Badge` (`exact:content`) | `virtualized` (lists are short) |
| navigation, sheets | `routes`, `push`/`back`/`replace`, `navigationPresentation="modal"`/`"fullscreen"`, `navigationSplit`, `navigationBar="none"` (terminal, switcher), `dialog` (connect sheet, alerts) | |
| gestures | long-form swipe actions (`swipeContent`, `swipeTrailing`), `contextmenu` + `contextPopover` menus, `refresh=` pull to refresh, `swipe-follow` on switcher cards | drag to reorder: Exact has no drag-and-drop reordering of rows or cards; reordering is Move Earlier/Later (switcher) and Move Up/Down (hosts, accessory keys) |
| forms, settings | `persist` states, `input` (search, text, password, number), `textarea`, `select`, `input type="range"`, `input type="checkbox" switch`, `radiogroup` segmented controls | |
| QR, camera | `@exact/media-capture` (`getUserMedia`, `stopTrack`, `cameraStatus`), `@exact/camera` (`exact-camera` viewfinder), `@exact/barcode-detection` (`getSupportedFormats`, `detectedBarcodes`) | `takePhoto` + `detectBarcodes` on a still (live scanning is there) |
| secure storage | the data source's `Store` under `secret.keep regina-hosts` | `@exact/local-auth` (a Face ID gate on the tokens: not asked for) |
| app storage | `exact_data::storage` (`fs.readFile`, `fs.atomicWriteFile`, `fs.writeFile`) | SQLite (a list of a few hosts) |
| haptics | `haptic("selection" \| "success" \| "impact-light")`, each behind its setting | `-exact-press-haptic` |
| theming | `setScheme` (Interface: Auto, Light, Dark), `app.forma` icons and one token, `color-scheme="dark"` on the terminal and switcher | forma axes (no app-defined modes) |
| notifications | `@exact/notifications` (`showNotification`, `requestNotificationPermission`, `notificationStatus`) | `@exact/push` (needs the core to send pushes), `setAppBadge` |
| clipboard, share | `copyText` (Copy All), `share` (screen text, the diagnostics file) | `@exact/clipboard`'s `writeText`/`readText`: data code only (`app.ts`), and this app has none; paste is the field's own |
| deep links | `host.*.urlSchemes: ["regina"]`, a `/pair` route | `protocol_handlers` (needs an `/open` route) |
| copy, permissions | `strings/en.json` purpose strings for `device.camera`, `device.notifications` | |
| terminal drawing | the slot in `terminal.contract` | a GPU module: Lane B's |

### Integration points

- **regina-client (Lane A).** `crates/regina-app/src/real.rs` reaches the
  client only through `ClientPort` (`open(ClientHost) -> RemotePort`),
  `RemotePort` and `AttachPort`, which mirror `regina_client::Remote`,
  `Attachment`, `Host`, `ConnectionState` and `TermEvent`. Binding it:
  add the crate to `regina/data/Cargo.toml`, write one `impl ClientPort` that
  opens a `Remote` per host and maps `TerminalInfo` (`foreground` → program,
  `status`: `Working` → Running, `Blocked`, `Done`/`Error` → Done, else
  Idle) and `Workspace` into `regina_app::model`, and pass it to
  `AppCore::new` in `Regina::default`. Until then the app links
  `UnboundClient`: a real host fails with "This build has no network
  transport yet", and Demo Mode works. Every `ClientHost` has a `cert_pin`
  and, when the code names one, the `core_id`.
  Not bound in this PR, on purpose: `RemotePort` answers attach, create,
  close and rename synchronously, while `regina_client::port::Network` (what
  the data crate is meant to bind, so the UI thread never waits on the core)
  answers them as numbered replies drained later; and the data crate now
  holds two host stores, AppCore's (`app:/data/hosts.json` plus the
  `regina-hosts` secret) and Lane A's `net.rs` (the `regina.hosts` secret,
  its `regina*` sources, kept compiled and answerable). The integration step
  makes `RemotePort` request/reply over `Network`, keeps one host store, and
  drops the other. `Remote` (`regina_client::Client`) does map field for
  field, but its calls block for up to their timeout.
- **The terminal canvas (Lane B).** `regina/terminal.contract`'s
  `TerminalCanvas` is the slot: its props (terminal key, styled lines,
  colours, cursor, font family, size, line height, cursor shape and blink,
  echo prediction and its underline) are the interface the terminal screen
  and the theme preview use. The body draws the lines as text until Lane B's
  canvas replaces it; the accessory bar's keys go through `regina_app::keys`
  until its input encoder follows the terminal's modes.

### Tests and screenshots

`mobile/tests/run.sh app` runs regina-app's unit and scenario tests (plain
`cargo test`); `contract` compiles the view and runs the data crate's tests;
`screens` builds the Linux host, runs `app.test.contract` on it headless
(every screen and flow, Demo Mode) and writes 34 screenshots (17 screens,
light and dark) to `regina/.exact/shots` with `regina/tools/screenshots.sh`.
The Linux host is in `app.json` for this only; it is not a shipped target.

Not verified here: anything on a device or a simulator (the camera scanner,
notifications, the keychain and keystore, haptics, UIKit's and Material's
own drawing of these controls); the iOS and Android builds are checked by
building them and reading their contents.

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
git submodule update --init --depth 1 app/vendor/ghostty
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
| 1. build | `scripts/mobile/build-native android` (APK) / `android --bundle` (AAB) / `ios` (unsigned IPA); `--variant dev` for the dev app | Android: none for an APK (debug key), the upload key for `--bundle`. iOS: none |
| 2. sign (iOS) | `scripts/mobile/sign-ios mobile/dist/ios/<name>.ipa` | `REGINA_IOS_P12`, `REGINA_IOS_P12_PASSWORD_FILE`, `REGINA_IOS_PROFILE` |
| 3. upload | `scripts/mobile/upload ios <name>-signed.ipa` (share link) or `--submit` (TestFlight); `upload android <file>` or `--submit` with an `.aab` (Play internal) | `EXPO_TOKEN`, `REGINA_EAS_PROJECT_ID`, `REGINA_EAS_OWNER`; for `--submit`: `REGINA_ASC_APP_ID` / `REGINA_PLAY_SERVICE_ACCOUNT` |

Android signing (build step): `EXACT_KEYSTORE` (path), `EXACT_KEYSTORE_PASSWORD`,
`EXACT_KEY_ALIAS`, `EXACT_KEY_PASSWORD`, all four or none. Versions:
`EXACT_VERSION` (0.1.0) and `EXACT_BUILD_NUMBER` (1; raise it for every store
upload).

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
