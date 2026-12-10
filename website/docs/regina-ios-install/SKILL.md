---
name: regina-ios-install
description: Compile, sign, and sideload the Regina iOS app from source onto a physical iPhone or iPad, then pair it with Regina Core. Use when installing Regina on iOS without TestFlight or the App Store.
---

1. **Confirm prerequisites on the build Mac.** Building and installing to a physical iPhone requires macOS with Xcode (iOS 17+ SDK) and Command Line Tools (`xcode-select -p`), `bun`, `rustup` with the `aarch64-apple-ios` target (`rustup target add aarch64-apple-ios`), Zig 0.16 (for `libghostty-vt`), and at least 25 GB free disk space. On the iPhone, enable **Developer Mode** (Settings → Privacy & Security → Developer Mode) and connect it over USB.

2. **Clone Regina and fetch build dependencies.**
   ```bash
   git clone https://github.com/patcito/regina.git
   cd regina
   git submodule update --init --depth 1 shared/vendor/ghostty
   scripts/mobile/fetch-exact
   scripts/build-mobile-libs.sh --target host,ios-arm64
   scripts/mobile/preflight --platform ios
   ```
   Fix any `MISSING` item reported by `preflight` before compiling.

3. **Choose the bundle identifier before compiling.**
   - Regina's default bundle ID in `mobile/regina/app.json` (`"id"` and `"app.id"`) is `com.patcito.regina` (or `com.patcito.regina.dev` with `--variant dev`).
   - With a **free Apple ID (Personal Team)** or another Apple Developer Team, `com.patcito.regina` is already claimed: change `"id"` and `"app.id"` in `mobile/regina/app.json` to a unique reverse-DNS identifier you own (for example, `com.<your-handle>.regina`) before building. Free Personal Team signatures expire after 7 days; paid Apple Developer accounts last 1 year.

4. **Compile the unsigned iOS `.ipa`.**
   ```bash
   scripts/mobile/build-native ios
   # Or dev variant:
   # scripts/mobile/build-native ios --variant dev
   ```
   This builds the Exact iOS binary statically linked with `libghostty-vt` and writes `mobile/dist/ios/regina-*.ipa` (plus its `.receipt.json` entitlements summary).

5. **Sign the `.ipa` for your iPhone.**
   - **Option A — `scripts/mobile/sign-ios` (`.p12` + `.mobileprovision`, works on macOS and Linux):**
     Export your Apple Development or Ad Hoc `.p12` certificate, a password file, and a `.mobileprovision` profile covering your bundle ID and device UDID, then run:
     ```bash
     export REGINA_IOS_P12=/path/to/cert.p12
     export REGINA_IOS_P12_PASSWORD_FILE=/path/to/pass.txt
     export REGINA_IOS_PROFILE=/path/to/profile.mobileprovision
     scripts/mobile/sign-ios mobile/dist/ios/regina-*.ipa
     ```
     `sign-ios` embeds the profile, signs with `rcodesign`, and verifies the Mach-O `arm64` binary, `ios` platform header, entitlements, and profile expiry.
   - **Option B — Xcode `codesign` on macOS (including free Personal Team):**
     Create a provisioning profile for your bundle ID and iPhone UDID in Xcode (Settings → Accounts → add Apple ID → create a temporary empty iOS project with the same bundle ID and target your iPhone once so Xcode generates `~/Library/MobileDevice/Provisioning Profiles/*.mobileprovision`). Then unzip the `.ipa`, embed that profile, extract its entitlements, and sign:
     ```bash
     unzip -q mobile/dist/ios/regina-*.ipa -d /tmp/regina-ios
     cp /path/to/your.mobileprovision /tmp/regina-ios/Payload/Regina.app/embedded.mobileprovision
     security cms -D -i /tmp/regina-ios/Payload/Regina.app/embedded.mobileprovision \
       | plutil -extract Entitlements xml1 -o /tmp/regina-ios/entitlements.plist -
     security find-identity -v -p codesigning
     codesign --force --sign "<Apple Development identity>" \
       --entitlements /tmp/regina-ios/entitlements.plist \
       /tmp/regina-ios/Payload/Regina.app
     ```
     Keep signing certificates, `.p12` passwords, and provisioning profiles outside the git repository.

6. **Install on the connected iPhone and trust the developer certificate.**
   ```bash
   xcrun devicectl list devices
   # If you used sign-ios, unzip the signed .ipa first:
   # unzip -q mobile/dist/ios/regina-*-signed.ipa -d /tmp/regina-ios-signed
   xcrun devicectl device install app --device <DEVICE_UDID> /tmp/regina-ios/Payload/Regina.app
   ```
   On the iPhone, open **Settings → General → VPN & Device Management**, tap your Developer App certificate, and tap **Trust**.

7. **Pair with Regina Core and verify a live session.**
   - Connect the iPhone and core host to the same Tailscale/Headscale tailnet or private LAN.
   - Have the user run `rgn pair` privately on the core host (never paste the token or pairing link into logs or chat) and scan the QR code in Regina on the iPhone.
   - Attach to a terminal and run a harmless command (such as `pwd`) to confirm live sync.

See the [mobile guide](https://patcito.github.io/regina/docs/mobile/) and [network guide](https://patcito.github.io/regina/docs/network/) for pairing and transport troubleshooting.
