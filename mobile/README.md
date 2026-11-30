# Regina mobile (iOS and Android)

Status: **phase 1 in progress.** Phase 0 laid the foundation (libghostty-vt
for the phones, the Exact app scaffold, the release pipeline). Phase 1's
terminal lane adds the terminal itself: the model, the GPU canvas, input and
echo prediction shared with the desktop ([The terminal](#the-terminal)).
**Neither app has been launched on a phone, an emulator or a simulator**:
what they show on a device is unverified; everything below that says
"tested" ran on the build machine.

```
mobile/
  regina/            the Exact app (app.json, app.contract, data/ crate, gpu/ module, assets/)
  crates/regina-vt/  libghostty-vt's render state over the shared ghostty-vt binding: VT bytes in, a grid out
  crates/regina-frame/     the frame the canvas draws, its codec, canvas messages, themes, gestures (no libghostty)
  crates/regina-terminal/  one attached terminal: stream in, frame out, keys/touches/pastes back, echo prediction
  crates/regina-render/    a frame as quads over a glyph atlas, the WGSL shader, the same picture on the CPU
  patches/           the patch that lets ghostty's build target iOS from Linux
  EXACT_SDK_PIN      the expo/exact commit every build uses
  DESIGN.md          the UI spec for phase 1 on
  libs/              build output of scripts/build-mobile-libs.sh   (gitignored)
  dist/              build output of scripts/mobile/build-native      (gitignored)
  .build/            scratch: staged sources, SDKs, caches           (gitignored)
scripts/build-mobile-libs.sh   cross-compiles libghostty-vt per target
scripts/mobile/                fetch-exact, preflight, build-native, sign-ios, upload
```

Shared with the desktop and the core, outside `mobile/`:
`core/crates/ghostty-vt` (the one libghostty-vt binding; its `prebuilt`
feature links `mobile/libs`), `app/crates/echo-predict` (crate `regina-echo`,
the desktop's echo prediction, moved there unchanged) and the desktop's fonts
in `app/assets/fonts`. Without the `prebuilt` feature the desktop app and the
daemon build exactly as before, and the desktop's whole test suite passes
unchanged (see [The terminal](#the-terminal), "Tests").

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
  the view's sources (`proofOfLife`, `sampleHost`). Exact compiles it into
  every host binary (the iOS app and the Android app's native library) and
  also boots it on the build machine to bake first-frame answers into the
  plan; a baked answer is not asked again on the device. Only `sampleHost`
  is baked. A baked `proofOfLife` would be the build machine's grid
  (`libs/host`), drawn by a phone that never calls its own libghostty-vt, so
  off Android and iOS the source answers `DeferredAtBake` and the bake
  compiles nothing for it; on the phone it runs the library linked into that
  binary at boot. If that library fails there, the app refuses to boot,
  which is the point of a proof of life.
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

### Talking to herdr-core (phase 1)

herdr-core serves remote clients over QUIC (`core/crates/herdr-core/src/quic`,
`remote.rs`), with a pinned Ed25519 certificate and `quic_auth_token`, and
already has a pinned TLS-over-TCP fallback with the same ALPN (`regina/1`,
`quic/tcp.rs`) that it migrates to when QUIC degrades.

- A shared client crate (working name `regina-client`) is extracted from
  herdr-core's client side: wire format, handshake, certificate pinning,
  attach/detach, input with sequence numbers and ACKs. herdr-core and the
  mobile data crate both depend on it, so the protocol has one
  implementation.
- **Open risk:** Exact's sanctioned network I/O for a Rust source is the host's
  (`Answer::Later` requests: HTTP and WebSocket, `docs/reference.md` "A two-way
  socket"). There is no QUIC or UDP request kind. Options, to be decided at the
  start of phase 1:
  1. the data crate runs its own QUIC client thread (quinn over the OS UDP
     socket, which iOS and Android allow) and pushes grid changes to the view
     through a native watch;
  2. herdr-core also listens on a WebSocket (TLS, same pinning and token) that
     Exact's socket request can use as is;
  3. ask upstream Exact for a datagram/QUIC request kind.
  Option 1 keeps the server untouched (and can reuse the TCP-TLS fallback,
  which a phone network that drops UDP will need); option 2 is the most
  "Exact-native" but is a new server surface to secure.
- Pairing: the connect sheet's QR code carries the address, the certificate
  fingerprint and the token; the token goes to the keychain/keystore through
  a small native module. Nothing in herdr-core prints such a code yet: phase 1
  needs a core command for it (`rc`, with the `hc` alias the CLI rename kept),
  and should prefer a short-lived pairing secret over the long-lived
  `quic_auth_token` in a code that can be photographed.
- Compatibility: the phone will meet cores of several ages. Version lines are
  `rc X` or `hc X` since the CLI rename (both must parse); upstream herdr and
  older cores lack the `regina_echo` feature and never send `PTY_STATE`, so
  the client must work, without prediction, on plain DATA.
- Attach and input need more of libghostty-vt than phase 0's `regina-vt`
  wrapped: snapshots, and keys encoded the way the terminal's modes ask
  (Kitty keyboard, application cursor keys). Phase 1 shares one binding:
  `core/crates/ghostty-vt` gained a `prebuilt` feature (link
  `mobile/libs/<target>/lib/libghostty-vt.a`, no Zig) and the calls a viewer
  needs, and `regina-vt` now wraps `ghostty_vt::Terminal`, declaring only the
  render-state calls that crate does not (no `links` of its own). The
  binding's 24 tests pass against the prebuilt `app/vendor/ghostty` library
  as well as against its own Zig build.

### Echo prediction

The desktop's `app/src/echo_predict.rs` and `terminal_input.rs` moved,
unchanged, into `app/crates/echo-predict` (crate `regina-echo`); the desktop
imports them under their old names (`use regina_echo as echo_predict`), so
every desktop path is the same code, and the mobile terminal
(`regina-terminal`) depends on the same crate: typing on a phone over a slow
link predicts exactly as the desktop does. The predicted keys are cells of
the frame like any other (`Attrs::PREDICTED`), plain text, underlined only
with `echo_prediction_underline` (off by default, as on the desktop). Its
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
  the theme's palette, inverse, faint, concealed, selection, an optional
  minimum contrast), every attribute (bold, italic, five underline styles
  with their colour, strikethrough, overline, blink, wide and combining
  characters, OSC 8 links and URLs found in the text), the cursor (block,
  bar, underline, hollow when unfocused; DECSCUSR blink), the selection's
  handles, the scroll position, the IME's composing text, the modes the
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
- **Touch** (`regina-frame::gesture`): tap (a link opens, a program with the
  mouse gets a click, else the keyboard), double tap a word, triple tap a
  line, long press then drag to select, the selection's handles, one-finger
  drag scrolls the scrollback smoothly (part-rows drawn from overscan rows)
  with momentum, two fingers pinch the font (7 to 36 pt) or scroll; a
  program that asked for the mouse gets drags, right clicks (long press)
  and wheel notches instead, and a full-screen program without the mouse
  gets arrow keys (alternate scroll), as on the desktop. Rotation and
  layout changes re-fit the grid and tell the core.
- **Keys** (`regina-terminal::keys`): every key goes through libghostty's
  key encoder (application cursor keys, keypad mode, modifyOtherKeys, the
  Kitty keyboard protocol with event reporting). The soft keyboard types
  into a field holding a zero-width sentinel (`field.rs`): each edit becomes
  keys (Backspace always has something to delete), an input method's
  composition shows at the cursor and is sent whole on commit. Keys the
  field hears with no text of their own (Enter, arrows, a chord) and a
  hardware keyboard's keys on the canvas are sent as keys. The accessory
  bar (Esc, Tab, sticky Ctrl and Alt: one tap for the next key, two to
  lock; the arrows; `|` `/` `~` `-`; a `+` panel with Home/End/PgUp/PgDn,
  Ins/Del, F1 to F12 and more symbols). Paste goes through libghostty's
  paste encoder: bracketed when the program asked, control bytes made safe.
- **Themes**: the desktop's presets (graphite, ink, moss, paper) and its
  shipped atom-one-dark, checked against `app/src/settings.rs` and
  `app/defaults/themes` by a test; graphite for a dark appearance and paper
  for a light one, as the desktop picks.
- **Until a host attaches a terminal** (`data/src/terminal.rs` `attach`),
  the screen opens a local preview that echoes what is typed, so the whole
  path (field, keys, canvas) works before pairing.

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

**Tests** (`mobile/tests/run.sh terminal render echo app`):

- recorded bash sessions (the desktop's, `regina_echo::recorded`) replayed
  through a whole `TerminalSession`: every key pressed as the phone presses
  it sends exactly the recorded bytes, and every key drawn early is exactly
  what bash then drew;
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
- the desktop: the whole app suite before and after the extraction (749
  passed in `herdr-app` before; 682 in `herdr-app` and 68 in `regina-echo`
  after, the 67 moved and the copied `prediction_char` test; every other
  suite identical).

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

- **QUIC from an Exact app** (above).
- **Keyboard:** soft keyboards differ in what they send (key events or text
  edits); both paths are handled, but only tested on this machine.
- **Exact is pre-1.0** and changes daily; every bump of `EXACT_SDK_PIN` needs a
  rebuild and a look at the diff.
- **The iOS cross-build patch** touches ghostty's build files; a ghostty
  submodule update can conflict with it (the script then fails loudly when
  applying it).
- **No device or simulator here**: nothing has been launched on a phone yet.
  The iOS link and the APK are proven by their contents (symbols, the native
  library), not by running them.

## Phase plan

- **Phase 0 (this):** libghostty-vt for Android and iOS from Linux, verified;
  `regina-vt` with tests against the real library; the Exact app scaffold
  with the five screens' navigation and a proof-of-life terminal; the release
  pipeline (build, sign, upload) without credentials; `DESIGN.md`.
- **Phase 1:** the shared client crate and the transport decision; pairing by
  QR; the terminal as a GPU canvas with live output, scrollback and selection;
  keyboard input and the accessory bar; echo prediction shared with the
  desktop; first TestFlight and Play internal builds.
- **Phase 2:** the home screen and switcher to spec (live thumbnails),
  settings, themes, several hosts, notifications for blocked or finished
  sessions, store release.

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
