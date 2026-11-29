# Regina mobile (iOS and Android)

Status: **phase 0**, a foundation. The apps build, link the real terminal
engine and show a proof-of-life grid; they do not connect to a server yet.

```
mobile/
  regina/            the Exact app (app.json, app.contract, data/ crate, assets/)
  crates/regina-vt/  safe Rust wrapper over libghostty-vt: VT bytes in, a grid out
  patches/           the patch that lets ghostty's build target iOS from Linux
  EXACT_SDK_PIN      the expo/exact commit every build uses
  DESIGN.md          the UI spec for phase 1 on
  libs/              build output of scripts/build-mobile-libs.sh   (gitignored)
  dist/              build output of scripts/mobile/build-native      (gitignored)
  .build/            scratch: staged sources, SDKs, caches           (gitignored)
scripts/build-mobile-libs.sh   cross-compiles libghostty-vt per target
scripts/mobile/                fetch-exact, preflight, build-native, sign-ios, upload
```

Nothing under `app/` or `core/` changed for this: the desktop app and the
daemon build exactly as before.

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
  also runs it on the build machine to bake first-frame answers.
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

### Talking to herdr-core (phase 1)

herdr-core serves remote clients over QUIC (`core/crates/herdr-core/src/quic`,
`remote.rs`), with a pinned Ed25519 certificate and `quic_auth_token`.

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
  Option 1 keeps the server untouched; option 2 is the most "Exact-native".
- Pairing: the connect sheet's QR code carries the address, the certificate
  fingerprint and the token; the token goes to the keychain/keystore through
  a small native module.

### Echo prediction

`app/src/echo_predict.rs` is a pure state machine with no GPUI dependency (its
own header says so). Phase 1 moves it, unchanged and with its tests, into a
crate both the desktop app and the mobile data crate depend on, so typing on a
phone over a slow link predicts exactly as the desktop does. Its inputs are the
key events and the remote bytes; its output is the predicted overlay on the
input line, which the terminal renderer draws.

### Open risks

- **Rendering cost** of the Contract-element grid (phase 1 moves to a GPU module).
- **QUIC from an Exact app** (above).
- **Keyboard:** the accessory bar and modifier keys need Exact's key events
  to carry Ctrl/Esc/arrows from a soft keyboard; unproven on device.
- **Exact is pre-1.0** and changes daily; every bump of `EXACT_SDK_PIN` needs a
  rebuild and a look at the diff.
- **The iOS cross-build patch** touches ghostty's build files; a ghostty
  submodule update can conflict with it (the script then fails loudly when
  applying it).
- **No device or simulator here**: nothing has been launched on a phone yet.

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

On vm-ft run the builds through `safewrap` from the repository (it only sees
the working directory and clears the environment): `safewrap env
ZIG="$(mise where zig@0.16.0)/zig" scripts/build-mobile-libs.sh ...`. The
`scripts/mobile/*` scripts do this themselves when `safewrap` is on PATH
(`REGINA_NO_SAFEWRAP=1` turns it off).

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
are first run by a person who holds the keys.
