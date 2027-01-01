#!/usr/bin/env bash
# Runs every mobile check that works without a device, a signing identity or
# an EAS account. Needs mobile/libs/host (scripts/build-mobile-libs.sh
# --target host); the library checks also cover any other targets present.
#
#   mobile/tests/run.sh            # everything
#   mobile/tests/run.sh scripts    # one group: vt, terminal, render, echo, gpu, libs, scripts, app,
#                                  #   client, netem, contract, screens, tray
#
# The screens group builds the Linux host (bun exact.mjs linux, under
# /tmp/exact-rust-build.lock), runs app.test.contract on it headless and
# takes every screen's screenshot, light and dark, into
# mobile/regina/.exact/shots (tools/screenshots.sh).
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
ONLY="${1:-}"
pass=0
fail=0
mkdir -p "$ROOT/mobile/.build"
T="$(mktemp -d "$ROOT/mobile/.build/tests.XXXXXX")"
trap 'rm -rf -- "$T"' EXIT

group() { [ -z "$ONLY" ] || [ "$ONLY" = "$1" ]; }
ok() { echo "PASS  $*"; pass=$((pass + 1)); }
no() { echo "FAIL  $*"; fail=$((fail + 1)); }
# expect <name> <0|nonzero> <grep pattern or ''> -- cmd...
expect() {
  local name="$1" want="$2" pattern="$3"; shift 4
  local out status
  out="$("$@" 2>&1)"; status=$?
  if { [ "$want" = 0 ] && [ "$status" = 0 ]; } || { [ "$want" != 0 ] && [ "$status" != 0 ]; }; then
    if [ -z "$pattern" ] || grep -qE -- "$pattern" <<<"$out"; then ok "$name"; return; fi
    no "$name: output lacks /$pattern/"; sed 's/^/      /' <<<"$out" | tail -8; return
  fi
  no "$name: exit $status, wanted $want"; sed 's/^/      /' <<<"$out" | tail -8
}

wrap() { # in mobile/, under safewrap when present; the sandbox is started at the
  # repository root and sees the whole checkout (the mobile crates build on
  # shared/regina-wire, shared/ghostty-vt and shared/echo-predict). Rust is the
  # Exact SDK's toolchain (scripts/mobile/lib.sh, exact_rust), not the sandbox's.
  local rust; rust="$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' "$ROOT/mobile/regina/.vendor/exact/rust-toolchain.toml" 2>/dev/null | head -1)"
  local pin=(); [ -n "$rust" ] && pin=(env RUSTUP_TOOLCHAIN="$rust" MISE_RUST_VERSION="$rust")
  if [ -z "${REGINA_NO_SAFEWRAP:-}" ] && command -v safewrap >/dev/null 2>&1; then
    (cd "$ROOT" && safewrap ${pin[@]+"${pin[@]}"} bash -c 'cd mobile && exec "$@"' bash "$@")
  else
    (cd "$ROOT/mobile" && ${pin[@]+"${pin[@]}"} "$@")
  fi
}

if group vt; then
  expect "regina-vt: the FFI mirror matches the linked library's type manifest" 0 "test result: ok. 4 passed" -- \
    wrap cargo test --manifest-path crates/regina-vt/Cargo.toml --lib
  expect "regina-vt: VT feeding through the real libghostty-vt" 0 "test result: ok. 6 passed" -- \
    wrap cargo test --manifest-path crates/regina-vt/Cargo.toml --test proof_of_life
  expect "regina-vt: malformed input, attributes, cursor, threads" 0 "test result: ok. 6 passed" -- \
    wrap cargo test --manifest-path crates/regina-vt/Cargo.toml --test robustness
fi

if group terminal; then
  expect "ghostty-vt: the shared binding's own tests against the prebuilt library" 0 "test result: ok. 25 passed" -- \
    wrap cargo test --locked --manifest-path ../shared/ghostty-vt/Cargo.toml --features prebuilt
  expect "regina-frame: frame codec, canvas messages, themes, metrics, gestures, the canvas's own selection, the viewport over another screen's grid" 0 "test result: ok. 57 passed" -- \
    wrap cargo test --manifest-path crates/regina-frame/Cargo.toml
  expect "regina-terminal: keys, field, selection, history, urls, file paths, search, typing trace" 0 "test result: ok. 81 passed" -- \
    wrap cargo test --manifest-path crates/regina-terminal/Cargo.toml --lib
  expect "regina-terminal: input encoding tables through libghostty's encoders" 0 "test result: ok. 17 passed" -- \
    wrap cargo test --manifest-path crates/regina-terminal/Cargo.toml --test input
  expect "regina-terminal: recorded bash sessions, prediction safety, frames, selection by row id" 0 "test result: ok. 58 passed" -- \
    wrap cargo test --manifest-path crates/regina-terminal/Cargo.toml --test session
  expect "regina-terminal: find over the screen and scrollback, secondary-click links, selection by command" 0 "test result: ok. 8 passed" -- \
    wrap cargo test --manifest-path crates/regina-terminal/Cargo.toml --test find
  expect "regina-terminal: a core-sized grid is drawn, never resized ahead of the core; VIEW (COMPAT W7a)" 0 "test result: ok. 4 passed" -- \
    wrap cargo test --manifest-path crates/regina-terminal/Cargo.toml --test viewer_size
  # Typing never freezes: every key of a long sentence is in the next frame whatever the link and
  # the agent do (stalls, an open redraw, reordered ACKs, large frames, stale echoes, queries).
  expect "regina-terminal: every key typed at an agent's prompt is painted in the next frame, whatever the link does" 0 "test result: ok. 7 passed" -- \
    wrap cargo test --manifest-path crates/regina-terminal/Cargo.toml --test typing_freeze
  # Typing comes first: history put in above the scrollback is rebuilt off the session (output replayed onto
  # it), it and find's rescans wait for typing to pause, a redraw finished in its own chunk keeps no frame.
  expect "regina-terminal: the work that reads the whole scrollback runs off the drawing thread, after typing pauses" 0 "test result: ok. 4 passed" -- \
    wrap cargo test --manifest-path crates/regina-terminal/Cargo.toml --test sync_work
fi

if group tray; then
  # The system tray (a StatusNotifierItem): the menu, the icons and the queue, then the item on a private
  # session bus against a watcher of the test's own (its properties, its dbusmenu, a click coming back).
  expect "regina-tray: the menu, the icons, the queue of choices" 0 "test result: ok. 4 passed" -- \
    wrap cargo test --manifest-path crates/regina-tray/Cargo.toml --lib
  if command -v dbus-run-session >/dev/null 2>&1; then
    expect "regina-tray: registers on a session bus, answers GetLayout and Event, a click comes back" 0 "test result: ok. 2 passed" -- \
      wrap dbus-run-session -- cargo test --manifest-path crates/regina-tray/Cargo.toml --test dbus -- --test-threads=1
  else
    echo "SKIP  tray: dbus-run-session is not installed"
  fi
fi

if group render; then
  expect "regina-render: fonts, atlas, boxes, scene, compositor" 0 "test result: ok. 24 passed" -- \
    wrap cargo test --manifest-path crates/regina-render/Cargo.toml --lib
  expect "regina-render: golden images" 0 "test result: ok. 11 passed" -- \
    wrap cargo test --manifest-path crates/regina-render/Cargo.toml --test golden
fi

if group echo && command -v mise >/dev/null 2>&1; then
  # The desktop's prediction tests, in the crate the app and the phone share.
  expect "regina-echo: the echo prediction tests" 0 "test result: ok. 119 passed" -- \
    wrap env ZIG="$(mise where zig@0.16.0)/zig" cargo test --manifest-path ../shared/Cargo.toml -p regina-echo
fi

if group gpu; then
  # The GPU module (the terminal canvas) lives in Exact's generated workspace:
  # `bun exact.mjs lock` (or any build) writes it first. The data crate's
  # tests, the terminal sources among them, run in the contract group.
  if [ -d "$ROOT/mobile/regina/.exact/gpu" ]; then
    expect "regina-gpu: WGSL validates (the text's and the background image's), the canvas lays out and turns touches into messages" 0 "test result: ok. 6 passed" -- \
      wrap bash -c 'cd regina/gpu && cargo test'
    # Selection is the canvas's own while it is placed: highlighted in the pointer's own event over a simulated
    # 150 ms round trip and a blocked line, wrapped rows, output scrolling, a program with the mouse, handles,
    # a double tap on a URL, a drag past the edge, the menu asked for once per lift and never mid-drag (docs/selection.md).
    expect "regina-gpu: a selection follows the pointer in its own frame, whatever the line to the terminal does" 0 "test result: ok. 10 passed" -- \
      wrap bash -c 'cd regina/gpu && cargo test --lib selection_tests'
    # Another screen's larger grid (a desktop's 190x48 on a phone, docs/viewer-size.md): drawn at a readable cell through a
    # viewport that follows the caret, crops to the content, pans, zooms and maps touches through itself.
    expect "regina-gpu: a desktop's grid on a phone is readable through a viewport that follows the caret, crops, pans and zooms" 0 "test result: ok. 9 passed" -- \
      wrap bash -c 'cd regina/gpu && cargo test --lib viewport_tests'
  else
    echo "SKIP  gpu: run 'bun exact.mjs lock' in mobile/regina first"
  fi
fi

if group libs; then
  B="$ROOT/scripts/build-mobile-libs.sh"
  expect "build-mobile-libs --list" 0 "^ios-sim-arm64$" -- "$B" --list
  expect "build-mobile-libs --help" 0 "verify-only" -- "$B" --help
  expect "build-mobile-libs rejects an unknown target" 1 "unknown target" -- "$B" --target ios-x86_64 --dry-run
  expect "build-mobile-libs --dry-run names the zig targets" 0 "aarch64-linux-android\.29" -- \
    env ANDROID_HOME="${ANDROID_HOME:-/usr/local/lib/android-sdk}" "$B" --dry-run --target android-arm64,android-x86_64
  expect "build-mobile-libs --dry-run creates nothing" 0 "" -- bash -c \
    "ANDROID_HOME='${ANDROID_HOME:-/usr/local/lib/android-sdk}' OUT_DIR='$T/dry-out' WORK_DIR='$T/dry-work' '$B' --dry-run --target android-arm64 >/dev/null && [ ! -e '$T/dry-out' ] && [ ! -e '$T/dry-work' ]"
  # build-native runs --stage-sdk-only outside the sandbox: it must stop there
  # whatever it finds, never go on to build.
  expect "build-mobile-libs --stage-sdk-only stops without an SDK" 1 "nothing to stage" -- \
    env -u GHOSTTY_APPLE_SDK -u EXACT_APPLE_SDK PATH=/usr/bin:/bin WORK_DIR="$T/stage-work" "$B" --stage-sdk-only
  expect "the iOS patch applies to the pinned ghostty" 0 "" -- \
    patch -p1 --dry-run --batch --forward -d "$ROOT/shared/vendor/ghostty" -i "$ROOT/mobile/patches/0001-ios-cross-sdk.patch"
  expect "shared/vendor/ghostty is untouched" 0 "" -- \
    bash -c "[ -z \"\$(git -C '$ROOT/shared/vendor/ghostty' status --porcelain)\" ]"
  for t in host android-arm64 android-x86_64 ios-arm64 ios-sim-arm64 macos-arm64 macos-x86_64; do
    if [ -f "$ROOT/mobile/libs/$t/lib/libghostty-vt.a" ]; then
      expect "libghostty-vt $t: every object has the right architecture" 0 "all '" -- "$B" --verify-only --target "$t"
    else
      echo "SKIP  libghostty-vt $t: not built"
    fi
  done
  # A host archive dressed up as an Android one must be refused.
  if [ -f "$ROOT/mobile/libs/host/lib/libghostty-vt.a" ]; then
    mkdir -p "$T/libs/android-arm64/lib"
    cp "$ROOT/mobile/libs/host/lib/libghostty-vt.a" "$T/libs/android-arm64/lib/"
    expect "verify refuses an x86-64 archive as android-arm64" 1 "expected 'ELF 64-bit LSB relocatable, ARM aarch64'" -- \
      env OUT_DIR="$T/libs" "$B" --verify-only --target android-arm64
  fi
  if [ -f "$ROOT/mobile/libs/ios-arm64/lib/libghostty-vt.a" ]; then
    mkdir -p "$T/libs/ios-sim-arm64/lib"
    cp "$ROOT/mobile/libs/ios-arm64/lib/libghostty-vt.a" "$T/libs/ios-sim-arm64/lib/"
    expect "verify refuses a device archive as the simulator's" 1 "expected 'iossimulator'" -- \
      env OUT_DIR="$T/libs" "$B" --verify-only --target ios-sim-arm64
  fi
  # The Mac slices must be Mach-O of their own architecture, for macOS.
  expect "build-mobile-libs --dry-run builds the Mac slices with no Apple SDK, from unpatched ghostty" 0 "ghostty-src-pristine" -- \
    env -u GHOSTTY_APPLE_SDK -u EXACT_APPLE_SDK "$B" --dry-run --target macos-arm64,macos-x86_64
  if [ -f "$ROOT/mobile/libs/host/lib/libghostty-vt.a" ]; then
    mkdir -p "$T/libs/macos-arm64/lib"
    cp "$ROOT/mobile/libs/host/lib/libghostty-vt.a" "$T/libs/macos-arm64/lib/"
    expect "verify refuses an x86-64 Linux archive as macos-arm64" 1 "expected 'Mach-O 64-bit arm64 object'" -- \
      env OUT_DIR="$T/libs" "$B" --verify-only --target macos-arm64
  fi
  if [ -f "$ROOT/mobile/libs/macos-x86_64/lib/libghostty-vt.a" ]; then
    mkdir -p "$T/libs/macos-arm64/lib"
    cp "$ROOT/mobile/libs/macos-x86_64/lib/libghostty-vt.a" "$T/libs/macos-arm64/lib/"
    expect "verify refuses an Intel Mac archive as macos-arm64" 1 "expected 'Mach-O 64-bit arm64 object'" -- \
      env OUT_DIR="$T/libs" "$B" --verify-only --target macos-arm64
  fi
  # An unweakened iOS archive (compiler_rt and ghostty both defining memset
  # strongly) must be refused: it fails the app's link with a duplicate symbol.
  if [ -f "$ROOT/mobile/libs/ios-arm64/lib/libghostty-vt.a" ]; then
    mkdir -p "$T/dup/ios-arm64/lib" "$T/x"
    cp "$ROOT/mobile/libs/ios-arm64/lib/libghostty-vt.a" "$T/dup/ios-arm64/lib/"
    (cd "$T/x" && llvm-ar x "$T/dup/ios-arm64/lib/libghostty-vt.a" libghostty-vt-static_zcu.o \
      && cp libghostty-vt-static_zcu.o compiler_rt.o && llvm-ar r "$T/dup/ios-arm64/lib/libghostty-vt.a" compiler_rt.o)
    expect "verify refuses an iOS archive with a symbol defined twice" 1 "defined strongly by two members" -- \
      env OUT_DIR="$T/dup" "$B" --verify-only --target ios-arm64
  fi
  X="$ROOT/mobile/libs/libghostty-vt.xcframework"
  if [ -d "$X" ]; then
    expect "xcframework has the xcodebuild layout" 0 "" -- bash -c \
      "for s in ios-arm64 ios-arm64-simulator; do [ -f '$X'/\$s/libghostty-vt.a ] && [ -f '$X'/\$s/Headers/ghostty/vt.h ] || exit 1; done; grep -q '<string>simulator</string>' '$X/Info.plist'"
  fi
fi

if group scripts; then
  S="$ROOT/scripts/mobile"
  # The phone apps are portrait only (README, "Portrait only"): the manifest's
  # `orientation` is the whole lock, so it must be there and say portrait.
  expect "app.json locks the phone apps to portrait" 0 "^portrait$" -- \
    wrap bun --no-env-file -e 'const m = await Bun.file("regina/app.json").json(); console.log(m.orientation ?? "")'
  if command -v shellcheck >/dev/null 2>&1; then SC=(shellcheck); else SC=(uv tool run --from shellcheck-py shellcheck); fi
  expect "shellcheck" 0 "" -- "${SC[@]}" -x -S warning "$ROOT/scripts/build-mobile-libs.sh" "$S/lib.sh" "$S/fetch-exact" "$S/preflight" "$S/build-native" "$S/package-macos" "$S/package-linux" "$S/sign-ios" "$S/upload" "$ROOT/mobile/tests/run.sh"
  expect "fetch-exact --print-pin is the pin file" 0 "^[0-9a-f]{40}$" -- "$S/fetch-exact" --print-pin
  # The macOS app is built on Linux through a patch to the Exact SDK: the patch
  # must be in the checkout (fetch-exact applies it), and the packager must name
  # the cross build and refuse an architecture there is no Mac for.
  if [ -d "$ROOT/mobile/regina/.vendor/exact/.git" ]; then
    expect "the Exact macOS cross patch is applied to the SDK checkout" 0 "" -- \
      git -C "$ROOT/mobile/regina/.vendor/exact" apply --check --reverse "$ROOT/mobile/patches/exact/0001-macos-cross-from-linux.patch"
    # Without it a desktop terminal drew a key's echo only at the next key or
    # timer (typing on a host with no echo prediction, such as a 0.1.19 core).
    expect "the Exact patch that draws a canvas's new screen is applied to the SDK checkout" 0 "" -- \
      git -C "$ROOT/mobile/regina/.vendor/exact" apply --check --reverse "$ROOT/mobile/patches/exact/0003-painted-frame-for-new-canvas-inputs.patch"
    expect "the Exact patch for Linux desktop clipboard and Ctrl+A is applied to the SDK checkout" 0 "" -- \
      git -C "$ROOT/mobile/regina/.vendor/exact" apply --check --reverse "$ROOT/mobile/patches/exact/0005-linux-desktop-text-editing-shortcuts.patch"
    expect "the Exact patch for fast paint visibility lookup is applied to the SDK checkout" 0 "" -- \
      git -C "$ROOT/mobile/regina/.vendor/exact" apply --check --reverse "$ROOT/mobile/patches/exact/0008-painted-fast-visibility-lookup.patch"
  fi
  expect "package-macos --dry-run names the Mac target and the build" 0 "EXACT_MAC_TARGET=aarch64-apple-darwin" -- "$S/package-macos" --dry-run
  expect "package-macos --dry-run names the Apple silicon tarball" 0 "-> .*/regina-exact-macos-[0-9a-f]{8}\.tar\.gz" -- "$S/package-macos" --dry-run
  expect "package-macos --arch x86_64 --dry-run names the Intel tarball" 0 "regina-exact-macos-x86_64-[0-9a-f]{8}\.tar\.gz" -- \
    "$S/package-macos" --arch x86_64 --dry-run
  expect "package-macos refuses an unknown architecture" 1 "unknown architecture: sparc" -- "$S/package-macos" --arch sparc --dry-run
  expect "build-native needs a platform" 1 "android or ios" -- "$S/build-native"
  expect "build-native refuses --bundle for iOS" 1 "Android's" -- "$S/build-native" ios --bundle --dry-run --skip-preflight
  expect "build-native refuses half an upload key" 1 "missing environment: EXACT_KEYSTORE_PASSWORD EXACT_KEY_ALIAS EXACT_KEY_PASSWORD" -- \
    env EXACT_KEYSTORE=/nonexistent "$S/build-native" android --dry-run --skip-preflight
  expect "build-native --bundle needs the upload key" 1 "missing environment: EXACT_KEYSTORE" -- \
    env -u EXACT_KEYSTORE "$S/build-native" android --bundle --dry-run --skip-preflight
  expect "build-native android --dry-run" 0 "regina/exact.mjs android --no-install --json --release" -- \
    "$S/build-native" android --dry-run --skip-preflight
  expect "build-native ios --variant dev --dry-run" 0 "ios --device --release --unsigned --archive dist/ios/regina-dev-" -- \
    "$S/build-native" ios --variant dev --dry-run --skip-preflight
  # Every APK must carry the same certificate and a newer versionCode, or the
  # next one installs only after an uninstall, which deletes the paired hosts.
  expect "build-native android signs an APK with the machine's one local key when no key is given" 0 "sign with this machine's local key $T/k/android-local.keystore" -- \
    env -u EXACT_KEYSTORE REGINA_ANDROID_LOCAL_KEY="$T/k/android-local.keystore" "$S/build-native" android --dry-run --skip-preflight
  expect "build-native android with an upload key does not use the local key" 0 "" -- \
    bash -c "! env EXACT_KEYSTORE=/nonexistent EXACT_KEYSTORE_PASSWORD=x EXACT_KEY_ALIAS=x EXACT_KEY_PASSWORD=x '$S/build-native' android --bundle --dry-run --skip-preflight 2>&1 | grep -q 'local key'"
  if command -v keytool >/dev/null 2>&1 || [ -x "${JAVA_HOME:-/nonexistent}/bin/keytool" ]; then
    expect "the local key is made once, 0600, and read back with the same certificate" 0 "^same [0-9a-f]{64} 600$" -- \
      env -u BASH_ENV REGINA_NO_SAFEWRAP=1 REGINA_ANDROID_LOCAL_KEY="$T/k2/android-local.keystore" bash -c \
      ". '$S/lib.sh' && local_android_key && a=\$(keystore_cert_sha256) && unset EXACT_KEYSTORE_PASSWORD && local_android_key && b=\$(keystore_cert_sha256) && [ \"\$a\" = \"\$b\" ] && echo same \$a \$(stat -c %a \"\$EXACT_KEYSTORE\")"
    # Two first builds at once: without the lock each made a key and the last
    # overwrote the first, so the first build's APK had a certificate of its own.
    expect "builds that start at once on a machine with no key make one key, not one each" 0 "^one [0-9a-f]{64}$" -- \
      env -u BASH_ENV REGINA_NO_SAFEWRAP=1 REGINA_ANDROID_LOCAL_KEY="$T/k3/android-local.keystore" bash -c \
      ". '$S/lib.sh' && for i in 1 2 3 4; do (local_android_key && keystore_cert_sha256) >'$T/k3.cert.'\$i & done; wait; local_android_key && keystore_cert_sha256 >'$T/k3.cert.final' && for f in '$T'/k3.cert.*; do [ -s \"\$f\" ] || exit 1; done && [ \"\$(sort -u '$T'/k3.cert.* | wc -l)\" = 1 ] && ! ls '$T/k3' | grep -q tmp && echo one \$(cat '$T/k3.cert.final')"
    mkdir -p "$T/k4" "$T/k5"
    echo damaged >"$T/k4/android-local.keystore"; echo pw >"$T/k4/android-local.keystore.pass"
    expect "a local key that cannot be read is refused and left as it is, never replaced" 1 "cannot be read with the password" -- \
      env -u BASH_ENV REGINA_NO_SAFEWRAP=1 REGINA_ANDROID_LOCAL_KEY="$T/k4/android-local.keystore" bash -c \
      ". '$S/lib.sh'; (local_android_key); s=\$?; grep -qx damaged '$T/k4/android-local.keystore' || s=0; exit \$s"
    cp "$T/k2/android-local.keystore" "$T/k5/"
    expect "a local key without its password file is refused" 1 "has no password file" -- \
      env -u BASH_ENV REGINA_NO_SAFEWRAP=1 REGINA_ANDROID_LOCAL_KEY="$T/k5/android-local.keystore" bash -c ". '$S/lib.sh' && local_android_key"
    # The certificate check after a build, against a stand-in apksigner.
    mkdir -p "$T/sdk/build-tools/99.0.0"
    cat >"$T/sdk/build-tools/99.0.0/apksigner" <<'FAKE'
#!/bin/sh
[ "$FAKE_DIGEST" = fail ] && { echo "DOES NOT VERIFY" >&2; exit 1; }
echo "Signer #1 certificate SHA-256 digest: $FAKE_DIGEST"
FAKE
    chmod +x "$T/sdk/build-tools/99.0.0/apksigner"
    check=(env -u BASH_ENV REGINA_NO_SAFEWRAP=1 ANDROID_HOME="$T/sdk" REGINA_ANDROID_LOCAL_KEY="$T/k2/android-local.keystore" bash -c)
    expect "an APK signed with the key asked for passes the certificate check and is kept" 0 "^kept [0-9a-f]{64}$" -- \
      "${check[@]}" ". '$S/lib.sh' && local_android_key && echo x >'$T/a.apk' && d=\$(FAKE_DIGEST=\$(keystore_cert_sha256) check_apk_cert '$T/a.apk') && [ -f '$T/a.apk' ] && echo kept \$d"
    expect "an APK signed with another key is refused and removed" 1 "removed $T/b.apk" -- \
      "${check[@]}" ". '$S/lib.sh' && local_android_key && echo x >'$T/b.apk' && (FAKE_DIGEST=$(printf '0%.0s' {1..64}) check_apk_cert '$T/b.apk'); s=\$?; [ -f '$T/b.apk' ] && s=0; exit \$s"
    expect "an APK apksigner cannot verify is refused and removed, not passed as unchecked" 1 "none apksigner could verify.*removed $T/c.apk" -- \
      "${check[@]}" ". '$S/lib.sh' && local_android_key && echo x >'$T/c.apk' && (FAKE_DIGEST=fail check_apk_cert '$T/c.apk'); s=\$?; [ -f '$T/c.apk' ] && s=0; exit \$s"
    expect "an APK is refused when the key asked for cannot be read" 1 "unreadable keystore.*removed $T/d.apk" -- \
      "${check[@]}" ". '$S/lib.sh' && local_android_key && echo x >'$T/d.apk' && d=\$(keystore_cert_sha256) && (EXACT_KEYSTORE_PASSWORD=wrong FAKE_DIGEST=\$d check_apk_cert '$T/d.apk'); s=\$?; [ -f '$T/d.apk' ] && s=0; exit \$s"
  fi
  expect "the default build number grows with time and is never 1" 0 "^ok$" -- \
    env -u EXACT_BUILD_NUMBER bash -c ". '$S/lib.sh' && n=\$(build_number) && [ \"\$n\" -gt 400000 ] && [ \"\$n\" -lt 2100000000 ] && echo ok"
  expect "an explicit build number wins" 0 "^7$" -- \
    env EXACT_BUILD_NUMBER=7 bash -c ". '$S/lib.sh' && build_number"
  # A stand-in safewrap that records its command line and clears the
  # environment like the real one: a password must reach the command, never
  # the command line (the process list is world-readable). BASH_ENV is unset
  # so a login profile cannot put the real safewrap back first on PATH, and
  # the recorded command line must exist, or the check proves nothing.
  mkdir -p "$T/fakebin"
  cat >"$T/fakebin/safewrap" <<'FAKE'
#!/bin/sh
printf '%s\n' "$@" >"$FAKE_ARGV"
exec env -i PATH=/usr/bin:/bin "$@"
FAKE
  chmod +x "$T/fakebin/safewrap"
  expect "in_mobile passes variables to the sandbox, not on its command line" 0 "^seen=hunter2-secret$" -- \
    env -u BASH_ENV PATH="$T/fakebin:$PATH" FAKE_ARGV="$T/argv" EXACT_KEY_PASSWORD=hunter2-secret bash -c \
    ". '$S/lib.sh' && in_mobile EXACT_KEY_PASSWORD -- sh -c 'echo seen=\$EXACT_KEY_PASSWORD' && [ -s '$T/argv' ] && ! grep -q hunter2 '$T/argv' && [ -z \"\$(ls '$ROOT/mobile/.build'/env.* 2>/dev/null)\" ]"
  keystore="$(mktemp)"
  expect "build-native refuses a keystore safewrap cannot see" 1 "must be under" -- \
    env -u BASH_ENV PATH="$T/fakebin:$PATH" EXACT_KEYSTORE="$keystore" EXACT_KEYSTORE_PASSWORD=x EXACT_KEY_ALIAS=x EXACT_KEY_PASSWORD=x \
    "$S/build-native" android --dry-run --skip-preflight
  rm -f -- "$keystore"
  echo fake >"$T/unsigned.ipa"
  expect "sign-ios names every missing variable" 1 "missing environment: REGINA_IOS_P12" -- \
    env -u REGINA_IOS_P12 RCODESIGN=/bin/true "$S/sign-ios" "$T/unsigned.ipa"
  echo x >"$T/cert.p12"; echo x >"$T/pass.txt"; echo x >"$T/app.mobileprovision"
  expect "sign-ios --dry-run with inputs present" 0 "rcodesign|true sign --config-file /dev/null" -- \
    env RCODESIGN=/bin/true REGINA_IOS_P12="$T/cert.p12" REGINA_IOS_P12_PASSWORD_FILE="$T/pass.txt" REGINA_IOS_PROFILE="$T/app.mobileprovision" \
    "$S/sign-ios" "$T/unsigned.ipa" --dry-run
  expect "sign-ios makes a relative --out absolute (zip runs in a scratch dir)" 0 "zip -qry -X $T/rel-signed.ipa Payload" -- \
    bash -c "cd '$T' && RCODESIGN=/bin/true REGINA_IOS_P12='$T/cert.p12' REGINA_IOS_P12_PASSWORD_FILE='$T/pass.txt' REGINA_IOS_PROFILE='$T/app.mobileprovision' '$S/sign-ios' unsigned.ipa --out rel-signed.ipa --dry-run"
  expect "upload names every missing variable" 1 "missing environment: EXPO_TOKEN REGINA_EAS_PROJECT_ID REGINA_EAS_OWNER" -- \
    env -u EXPO_TOKEN -u REGINA_EAS_PROJECT_ID -u REGINA_EAS_OWNER "$S/upload" ios "$T/unsigned.ipa"
  expect "upload refuses an unsigned ipa for TestFlight" 1 "signed .ipa" -- \
    env EXPO_TOKEN=x REGINA_EAS_PROJECT_ID=x REGINA_EAS_OWNER=x "$S/upload" ios "$T/unsigned.ipa" --submit --dry-run
  expect "upload --dry-run targets the regina project" 0 "project someone/regina" -- \
    env EXPO_TOKEN=x REGINA_EAS_PROJECT_ID=p REGINA_EAS_OWNER=someone "$S/upload" ios "$T/unsigned.ipa" --dry-run
  echo fake >"$T/regina-dev-0.1.0-1-abc.ipa"
  expect "upload names the dev variant's own bundle id" 0 "app com\.patcito\.regina\.dev$" -- \
    env EXPO_TOKEN=x REGINA_EAS_PROJECT_ID=p REGINA_EAS_OWNER=someone "$S/upload" ios "$T/regina-dev-0.1.0-1-abc.ipa" --dry-run
  # The Linux package, from a stand-in host: the GPU module must reach the tarball byte for byte (the host
  # refuses a module whose sha256 is not the baked one, and a refused module draws no terminal: 0.1.32 shipped it
  # stripped), the assets the host reads by path must ship, and the launcher must turn the GPU canvases on
  # (Exact's Linux window does not) and point EXACT_ASSETS at the assets.
  if command -v cc >/dev/null 2>&1 && command -v strip >/dev/null 2>&1; then
    mkdir -p "$T/pkg"
    printf 'int regina_gpu_probe(int x) { int y = x * 3; return y + 1; }\n' >"$T/pkg/gpu.c"
    cc -g -shared -fPIC -o "$T/pkg/libregina_gpu.so" "$T/pkg/gpu.c"
    cp "$(type -P true)" "$T/pkg/regina-linux"
    printf '{"embedded":{"gpu":{"name":"libregina_gpu.so","sha256":"%s"}}}' "$(sha256sum "$T/pkg/libregina_gpu.so" | awk '{print $1}')" >>"$T/pkg/regina-linux"
    cp "$T/pkg/libregina_gpu.so" "$T/pkg/stripped.so"; strip --strip-unneeded "$T/pkg/stripped.so" 2>/dev/null || true
    if ! cmp -s "$T/pkg/libregina_gpu.so" "$T/pkg/stripped.so"; then
      expect "package-linux ships the GPU module byte for byte and the assets the host reads" 0 "wrote " -- \
        env REGINA_LINUX_BINARY="$T/pkg/regina-linux" REGINA_APP_CLI="$(type -P true)" REGINA_MIN_FREE_GB=1 "$S/package-linux" --out "$T/pkg/out"
      mkdir -p "$T/pkg/x" && tar -xzf "$T/pkg"/out/regina-exact-linux-*.tar.gz -C "$T/pkg/x" --strip-components=1
      if [ "$(sha256sum <"$T/pkg/x/bin/libregina_gpu.so")" = "$(sha256sum <"$T/pkg/libregina_gpu.so")" ]; then ok "the packaged GPU module is the built one (not stripped)"; else no "the packaged GPU module differs from the built one: the host would refuse it"; fi
      if [ -x "$T/pkg/x/bin/regina-app" ]; then ok "the package carries the regina-app command line"; else no "the package has no bin/regina-app"; fi
      if [ -s "$T/pkg/x/bin/assets/regina-logo.svg" ]; then ok "the package carries assets/regina-logo.svg beside the host"; else no "the package has no assets/regina-logo.svg"; fi
      printf '#!/bin/sh\nenv | grep "^EXACT_" | sort\n' >"$T/pkg/x/bin/regina-linux"; chmod +x "$T/pkg/x/bin/regina-linux"
      expect "the launcher turns the GPU canvases on and points EXACT_ASSETS at the assets" 0 "EXACT_ASSETS=$T/pkg/x/bin" -- \
        env -i PATH=/usr/bin:/bin WAYLAND_DISPLAY=w "$T/pkg/x/bin/regina"
      expect "the launcher sets EXACT_GPU_RENDER=1" 0 "EXACT_GPU_RENDER=1" -- env -i PATH=/usr/bin:/bin WAYLAND_DISPLAY=w "$T/pkg/x/bin/regina"
      # The window opens at the size it had (window.json), a size given in the environment wins, a damaged file is ignored.
      mkdir -p "$T/pkg/home" && printf '{\n  "state": "windowed",\n  "bounds": [0.0, 0.0, 1333.4, 777.0]\n}\n' >"$T/pkg/home/window.json"
      expect "the launcher opens the window at the size window.json keeps" 0 "EXACT_SIZE=1333x777" -- env -i PATH=/usr/bin:/bin WAYLAND_DISPLAY=w REGINA_APP_HOME="$T/pkg/home" "$T/pkg/x/bin/regina"
      expect "a size in the environment wins over window.json" 0 "EXACT_SIZE=900x600" -- env -i PATH=/usr/bin:/bin WAYLAND_DISPLAY=w EXACT_SIZE=900x600 REGINA_APP_HOME="$T/pkg/home" "$T/pkg/x/bin/regina"
      printf '{ nope' >"$T/pkg/home/window.json"
      expect "a window.json that is not JSON leaves the default size" 0 "EXACT_SIZE=1100x720" -- env -i PATH=/usr/bin:/bin WAYLAND_DISPLAY=w REGINA_APP_HOME="$T/pkg/home" "$T/pkg/x/bin/regina"
      # A module that is not the one the host names is refused at packaging, not after the release.
      printf 'x' >>"$T/pkg/libregina_gpu.so"
      expect "package-linux refuses a GPU module the host does not name" 1 "is not the GPU module" -- \
        env REGINA_LINUX_BINARY="$T/pkg/regina-linux" REGINA_APP_CLI="$(type -P true)" REGINA_MIN_FREE_GB=1 "$S/package-linux" --out "$T/pkg/out2"
    else
      echo "SKIP  package-linux GPU module checks: this strip leaves the probe library unchanged"
    fi
  else
    echo "SKIP  package-linux GPU module checks: need cc and strip"
  fi
  expect "upload never prints the token" 0 "EXPO_TOKEN=\*\*\*" -- \
    env EXPO_TOKEN=secret-value REGINA_EAS_PROJECT_ID=p REGINA_EAS_OWNER=someone "$S/upload" ios "$T/unsigned.ipa" --dry-run
  if env EXPO_TOKEN=secret-value REGINA_EAS_PROJECT_ID=p REGINA_EAS_OWNER=someone "$S/upload" ios "$T/unsigned.ipa" --dry-run 2>&1 | grep -q secret-value; then
    no "upload --dry-run printed the token"
  else
    ok "upload --dry-run keeps the token out of its output"
  fi
fi

if group app; then
  expect "regina-app: model, mock and real backends, pairing, keys, themes, settings, the old app's store, file links, the file browser" 0 "test result: ok. 394 passed" -- \
    wrap cargo test --manifest-path crates/regina-app/Cargo.toml --lib
  expect "regina-app: scenarios through AppCore over the mock backend" 0 "test result: ok. 23 passed" -- \
    wrap cargo test --manifest-path crates/regina-app/Cargo.toml --test scenarios
  expect "regina-app: the previous desktop app's machines and settings, from a real fixture on disk" 0 "test result: ok. 14 passed" -- \
    wrap cargo test --manifest-path crates/regina-app/Cargo.toml --test legacy_import
  expect "regina-app: pane trees against the old app's own serializer (0.1.27 fixtures)" 0 "test result: ok. 2 passed" -- \
    wrap cargo test --manifest-path crates/regina-app/Cargo.toml --test panes_old
fi

if group client; then
  # regina-wire (the shared wire format) and regina-client, the client's
  # integration tests against a real regina-core built from this checkout.
  zig="${ZIG:-$(mise where zig@0.16.0 2>/dev/null)/zig}"
  expect "regina-core builds (the integration tests start it)" 0 "" -- \
    wrap env ZIG="$zig" bash -c 'cd .. && cargo build --locked --manifest-path server/Cargo.toml -p regina 2>&1'
  expect "regina-wire: frames, datagrams, auth, pins, hello, pairing codes" 0 "test result: ok. 17 passed" -- \
    wrap bash -c 'cd ../shared && cargo test --locked -p regina-wire 2>&1'
  expect "regina-client: unit tests" 0 "test result: ok. 42 passed" -- \
    wrap cargo test --manifest-path crates/regina-client/Cargo.toml --lib
  expect "regina-client vs regina-core: pair, QUIC, TCP fallback, restart, refusals, port, backpressure, address lists, typed exec" 0 "test result: ok. 15 passed" -- \
    wrap cargo test --manifest-path crates/regina-client/Cargo.toml --test core
  expect "regina-client vs regina-core over its unix socket and the ssh stdio proxy (via command): shell, restart, QUIC then ssh fallback, login refusals" 0 "test result: ok. 6 passed" -- \
    wrap cargo test --manifest-path crates/regina-client/Cargo.toml --test local_ssh
  expect "regina-client vs regina-core: an attach never waits behind slow requests, the latest attach of a terminal wins" 0 "test result: ok. 2 passed" -- \
    wrap cargo test --manifest-path crates/regina-client/Cargo.toml --test lanes
  expect "regina-client vs regina-core: the size is the screen focused last, the phone never narrows the desktop until it is focused, one grid per switch (COMPAT W7a)" 0 "test result: ok. 2 passed" -- \
    wrap cargo test --manifest-path crates/regina-client/Cargo.toml --test viewer_size
  expect "regina-client vs regina-core: two screens drawn by the app's VT session, the second one opening, resizing, focusing, typing and closing never changes the first one's cells until it is focused, then once (COMPAT W7a)" 0 "test result: ok. 1 passed" -- \
    wrap cargo test --manifest-path crates/regina-client/Cargo.toml --test two_screens
  expect "regina-client over a REAL scratch sshd and the real ssh: shell on the core behind it (scratch keys, never the user's)" 0 "test result: ok. 1 passed" -- \
    wrap cargo test --manifest-path crates/regina-client/Cargo.toml --test ssh_real
  # A real older release too (no terminal_complete), when REGINA_OLD_CORE_BIN names one.
  old="${REGINA_OLD_CORE_BIN:-}"
  [ -n "$old" ] && [ -x "$old" ] && oldenv=(REGINA_OLD_CORE_BIN="$old") || { oldenv=(); echo "SKIP  an older released core: set REGINA_OLD_CORE_BIN to one"; }
  expect "regina-client vs older cores (simulated and released) and a lossy UDP path" 0 "test result: ok. 3 passed" -- \
    wrap env "${oldenv[@]}" cargo test --manifest-path crates/regina-client/Cargo.toml --test compat
  if [ -d "$ROOT/mobile/regina/.exact/shells" ]; then
    expect "regina-data: the screens' sources against a real regina-core: pair, connect, create, type, read, resize, close, find, copy, a terminal opened warm or at once" 0 "test result: ok. 10 passed" -- \
      wrap env REGINA_CORE_BIN="$ROOT/server/target/debug/regina-core" bash -c 'cd regina/data && cargo test --test core 2>&1'
    expect "regina-data: the one host store across restarts: a paired host (scanned code or link, cold start included) is listed again with its token and pin, a removed one stays removed, an older build's hosts file loads (real files on disk)" 0 "test result: ok. 4 passed" -- \
      wrap bash -c 'cd regina/data && cargo test --test restart 2>&1'
    expect "regina-data: a space made on another machine lives in that machine's document, restores after a restart and shows in the overview (two real scratch cores)" 0 "test result: ok. 1 passed" -- \
      wrap env REGINA_CORE_BIN="$ROOT/server/target/debug/regina-core" bash -c 'cd regina/data && cargo test --test machine_space 2>&1'
    expect "regina-data: zero config, no pairing: a core with no listener and the old ssh machine both online on a first launch, a shell on each takes typing" 0 "test result: ok. 1 passed" -- \
      wrap env REGINA_CORE_BIN="$ROOT/server/target/debug/regina-core" bash -c 'cd regina/data && cargo test --test local 2>&1'
    expect "regina-data: a file dropped on another machine's terminal is copied there (terminal.put) and its path typed in, a big file there downloads in pieces into Downloads, never over another (real scratch core)" 0 "test result: ok. 1 passed" -- \
      wrap env REGINA_CORE_BIN="$ROOT/server/target/debug/regina-core" bash -c 'cd regina/data && cargo test --test transfer 2>&1'
    expect "regina-data: the control socket against a real core: a script makes, lists, renames and closes a space with a program in it, the view hears its own commands, a refused one is refused" 0 "test result: ok. 1 passed" -- \
      wrap env REGINA_CORE_BIN="$ROOT/server/target/debug/regina-core" bash -c 'cd regina/data && cargo test --test control 2>&1'
  else
    echo "SKIP  regina-data: run scripts/mobile/fetch-exact and (cd mobile/regina && bun exact.mjs lock) first"
  fi
fi

if group netem; then
  # The same integration tests on a loopback with 40 +-10 ms delay and 8%
  # loss (tc netem in an unprivileged network namespace: no root needed).
  core_tests=""
  for f in "$ROOT"/mobile/crates/regina-client/target/debug/deps/core-*; do
    case "$f" in *.d) continue ;; esac
    if [ -x "$f" ] && { [ -z "$core_tests" ] || [ "$f" -nt "$core_tests" ]; }; then core_tests="$f"; fi
  done
  if [ -n "$core_tests" ] && command -v tc >/dev/null && unshare -rn true 2>/dev/null; then
    expect "regina-client vs regina-core under netem (delay 40ms, loss 8%)" 0 "test result: ok. 15 passed" -- \
      unshare -rn bash -c "ip link set lo up && tc qdisc add dev lo root netem delay 40ms 10ms loss 8% && REGINA_CORE_BIN='$ROOT/server/target/debug/regina-core' '$core_tests' --test-threads 2"
  else
    echo "SKIP  netem: needs the client group built first, tc, and unprivileged network namespaces"
  fi
fi

if group contract; then
  if [ -x "$ROOT/mobile/regina/exact.mjs" ]; then
    expect "app.contract compiles with no error" 0 "^\[\]$" -- bash -c \
      "cd '$ROOT/mobile/regina' && EXACT_FEEDBACK=0 bun --no-env-file .vendor/exact/scripts/exact.mjs contract build app.contract --json --errors-only"
    expect "app.contract compiles" 0 "resources" -- bash -c \
      "cd '$ROOT/mobile/regina' && EXACT_FEEDBACK=0 bun --no-env-file .vendor/exact/scripts/exact.mjs contract build app.contract -o '$T/app.plan'"
    # A click on a session row must hand the keyboard back to the terminal and the key typed at once must
    # reach it. Every link that opens a terminal (the desktop sidebar's space and session rows, the Agents
    # panel's rows, the phone list's rows) carries id="row" and pointerup=sideUp, and the terminal route's own
    # heading has an id the focus handler knows (a route's focus lands there after the first focus task).
    # Without them the first keys after a click went nowhere (found in a real window, v0.1.35).
    expect "every terminal link hands the keyboard back (id=row, pointerup=sideUp)" 0 "^0$" -- bash -c \
      "grep -E '^ *link .*href=path\(\"terminal\"' '$ROOT/mobile/regina/app.contract' | grep -v 'card-menu' | grep -v 'id=\"row\" .*pointerup=sideUp' | wc -l"
    expect "the terminal heading has the id the focus handler forwards from" 0 "term-title" -- bash -c \
      "grep -E 'typeToFocus = .*term-title' '$ROOT/mobile/regina/app.contract' && grep -E 'text term.title id=\"term-title\"' '$ROOT/mobile/regina/app.contract' >/dev/null"
    # 0.1.27's look, byte for byte from the GPUI app's tree (8057813d~1: app/assets/fonts and
    # app/defaults/mods/workspace-chrome/spinner.svg): Geist is the desktop's text, Geist Mono a bundled
    # terminal font, and an Agents row that is Working turns 0.1.27's spinner once every 900 ms in nine
    # steps (its 100 ms wake). Exact's own `progress` is one still frame on Linux (Pat, v0.1.35).
    expect "the old app's fonts and spinner are bundled byte for byte" 0 "OK" -- bash -c \
      "cd '$ROOT/mobile' && printf '%s\n' \
        '5c8968eafb98a4c4f47033daf29e38e284a6f2a82eb017d171ab040fe7c4b615  regina/assets/fonts/Geist.ttf' \
        '87c2aff9723544a9adaea19d92e42a33705c9723624801b6e0224c2206a6af0d  assets/fonts/GeistMono-Variable.ttf' \
        '632bed258f849dec44d33b3cd2b0c8399821d530c087ed95ac7131016f7f895f  assets/fonts/GeistMono-Italic-Variable.ttf' \
        '00130fbac061db08cc967fdf2ae1378211a591c57cfb8f9b4018ec823fefea2d  regina/assets/icons/spinner.svg' | sha256sum -c - | grep -vc ': OK\$' | grep -qx 0 && echo OK"
    expect "the desktop's text is Geist, declared from the bundled file" 0 "Geist" -- bash -c \
      "grep -E '^font \"Geist\" = \"assets/fonts/Geist.ttf\"' '$ROOT/mobile/regina/app.contract' && grep -qE 'testId=\"app\" .*font-family=\(desktop \? \"Geist\"' '$ROOT/mobile/regina/app.contract'"
    expect "a Working agent row turns 0.1.27's spinner, not a still progress" 0 "workingSpin" -- bash -c \
      "grep -E 'image \"assets/icons/spinner.svg\" .*animation=\"workingSpin 900ms steps\(9\) infinite\"' '$ROOT/mobile/regina/app.contract' && ! grep -qE 'progress aria-label=\"Working\" width=12' '$ROOT/mobile/regina/app.contract'"
    # A terminal's session attaches when its canvas reports its size, which a canvas does when it is made: the
    # single terminal's canvas is made again for each terminal (a desktop click replaces the route, #93, and a
    # kept canvas left a terminal opened after launch a blank preview whose keys went nowhere).
    expect "the terminal canvas is made again for each terminal" 0 "TerminalCanvas" -- bash -c \
      "grep -A1 -E '^ *for k in \[termKey\] key=k$' '$ROOT/mobile/regina/app.contract' | grep -E 'TerminalCanvas\(terminalKey=k,' && ! grep -qE 'TerminalCanvas\(terminalKey=termKey' '$ROOT/mobile/regina/app.contract'"
    # The app's scheme is the app theme's (ui.scheme, the followScheme task) and nothing else sets it: Appearance used
    # to set the scheme too, so a light theme under Appearance Dark drew dark native controls on a light app.
    expect "the scheme is only ever the app theme's (setScheme(ui.scheme))" 0 "^ok$" -- bash -c \
      "grep -oE 'setScheme\\([^)]*\\)' '$ROOT/mobile/regina/app.contract' | sort -u | tr -d '\\n' | grep -qx 'setScheme(ui.scheme)' && echo ok"
    # The chrome around and over a terminal (the route's ground, a pane's and a float's, their title bars, the find bar,
    # the phone's header) is drawn in the app's colours (ui), so it never takes the ground of a tab's, space's or
    # host's theme: that ground under ui.fg text was unreadable when the scope's theme and the app's differed in
    # lightness. Only the canvases draw the terminal's own background.
    expect "no chrome is grounded in a scoped terminal theme (background-color=term.background)" 0 "^0$" -- bash -c \
      "grep -c 'background-color=term.background' '$ROOT/mobile/regina/app.contract'; true"
    expect "app.contract does not render a 'No saved resume' label" 0 "^0$" -- bash -c \
      "grep -icE 'no saved resume|noSavedResume|no-resume-' '$ROOT/mobile/regina/app.contract'; true"
    # Every dialog an action opens with showModal is presented by Android's
    # painted host only when it is an alert-shaped alertdialog (or a dialog
    # whose author painted its surface); a plain dialog is refused in the
    # journal and nothing opens (host/android/README.md, "The top layer").
    # An alert's rows are text, buttons and one cancel: a dialog holding a
    # field (`input`, `textarea`, `select`) is refused as an alert even with
    # role="alertdialog", so it must be the author's own painted box (that is
    # the bug part 2 had with the connect sheet, and part 4 with Rename
    # Session and Rename Host, which hold a field). A content-height sheet is
    # a navigationPresentation="modal" route.
    cat >"$T/dialog_presentation.awk" <<'AWK'
/^[[:space:]]*dialog id="/ {
  id = $0; sub(/^[[:space:]]*dialog id="/, "", id); sub(/".*/, "", id)
  seen[id] = 1
  at = match($0, /[^ ]/)
  alert[id] = ($0 ~ /role="alertdialog"/)
  painted[id] = ($0 ~ /background-color=/ || $0 ~ /background-image=/)
  open = id
  next
}
open != "" {
  if ($0 ~ /^[[:space:]]*$/) next
  indent = match($0, /[^ ]/)
  if (indent <= at) { open = ""; next }
  if ($0 ~ /^[[:space:]]*(input|textarea|select)([[:space:]]|$)/) field_of[open] = 1
}
/showModal\(/ {
  line = $0
  while (match(line, /showModal\("[^"]+"\)/)) {
    t = substr(line, RSTART, RLENGTH)
    sub(/^showModal\("/, "", t); sub(/"\)$/, "", t)
    line = substr(line, RSTART + RLENGTH)
    wanted[t] = 1
  }
}
END {
  bad = 0
  for (t in wanted) {
    if (!(t in seen)) continue
    if (field_of[t] && !painted[t]) {
      print "a dialog holding a field is no alert: paint its surface (background-color) so Android presents it: dialog \"" t "\""
      bad = 1
    } else if (!alert[t] && !painted[t]) {
      print "for Android a plain dialog is refused, present a route instead: showModal(\"" t "\")"
      bad = 1
    }
  }
  if (!bad) print "ok"
}
AWK
    expect "every dialog showModal opens is one Android's painted host presents, and a field's dialog is author-painted" 0 "^ok$" -- \
      bash -c "cd '$ROOT/mobile/regina' && awk -f '$T/dialog_presentation.awk' app.contract"
    if [ -d "$ROOT/mobile/regina/.exact/shells" ]; then
      expect "regina-data: the data crate's own tests (the screens', the terminal canvas's, the file browser's)" 0 "test result: ok. 82 passed" -- \
        wrap bash -c "cd regina/data && cargo test --lib"
      # Typing comes first (docs/instant-typing.md): the data source driven as the view drives it, a sentence typed
      # while an agent streams full-screen repaints, a history loads, the grid changes and find is open; every key
      # handed to the view within one frame, a frame every vsync, nothing of the stream applied inside an answer.
      expect "regina-data: a key typed while the server streams heavy output is presented within one frame" 0 "test result: ok. 4 passed" -- \
        wrap bash -c "cd regina/data && cargo test --test typing_priority"
    else
      echo "SKIP  regina-data: run 'bun exact.mjs lock' in mobile/regina first"
    fi
  else
    echo "SKIP  app.contract: run scripts/mobile/fetch-exact first"
  fi
fi

files_test_result() { cat "$ROOT/mobile/regina/.exact/app-home-files/settings.json" && grep -q '"zoom": 1.5' "$ROOT/mobile/regina/.exact/app-home-files/settings.json" && grep -q '"theme": "graphite"' "$ROOT/mobile/regina/.exact/app-home-files/settings.json"; }

if group screens; then
  if [ -x "$ROOT/mobile/regina/exact.mjs" ] && [ -f "$ROOT/mobile/libs/host/lib/libghostty-vt.a" ]; then
    # Exact's Rust builds share one lock with the other agents' and builds.
    # Twice: a build that also rebuilds the GPU module (gpu/) leaves the host
    # refused as stale by `exact.mjs test` ("libregina_gpu.so changed since
    # regina-linux was built", Exact 098328b1); the second build, which
    # compiles only the data crate and the shell again, is the one it accepts.
    build_linux() {
      ( flock -w 3600 9 || exit 1
        wrap bash -c 'cd regina && EXACT_FEEDBACK=0 bun --no-env-file exact.mjs linux >/dev/null && EXACT_FEEDBACK=0 bun --no-env-file exact.mjs linux'
      ) 9>"${REGINA_BUILD_LOCK:-/tmp/exact-rust-build.lock}"
    }
    expect "the Linux host builds (headless test host)" 0 "regina-linux" -- build_linux
    # The desktop's files (keys.json, settings.json) live in a scratch folder, never the person's own.
    # app.test.contract runs with settings.json off (every test writes settings: the file would
    # carry one test's choice into the next); files.test.contract runs with it on, on a file an
    # earlier install's shape, and the file is checked after.
    expect "app.test.contract: every screen driven headless" 0 "^138 passed, 0 failed" -- \
      wrap bash -c 'cd regina && rm -rf .exact/app-home-test && REGINA_NO_OLD_IMPORT=1 REGINA_NO_SOUND=1 REGINA_NO_NOTIFY=1 REGINA_NO_UPDATE_CHECK=1 REGINA_NO_OPEN=1 EXACT_FEEDBACK=0 REGINA_APP_HOME=$PWD/.exact/app-home-test REGINA_SETTINGS_FILE=off bun --no-env-file exact.mjs test linux app.test.contract'
    files_test() {
      wrap bash -c 'cd regina && rm -rf .exact/app-home-files && mkdir -p .exact/app-home-files &&
        printf "%s\n" "{\"font_size\": 17, \"echo_prediction\": false, \"zoom\": 1.5, \"theme\": \"graphite\"}" > .exact/app-home-files/settings.json &&
        REGINA_NO_OLD_IMPORT=1 REGINA_NO_SOUND=1 REGINA_NO_NOTIFY=1 REGINA_NO_UPDATE_CHECK=1 EXACT_FEEDBACK=0 REGINA_APP_HOME=$PWD/.exact/app-home-files bun --no-env-file exact.mjs test linux files.test.contract &&
        cat .exact/app-home-files/settings.json'
    }
    expect "files.test.contract: settings.json seeds the app and a change is written back, the other keys kept" 0 '^2 passed, 0 failed' -- files_test
    expect "settings.json after the run: font_size written back, zoom and theme untouched" 0 '"font_size": 18' -- files_test_result
    # A desktop notification's click (every one taken as clicked at once): its terminal opens and a toast
    # offers to turn that kind off for that agent; Settings lists and undoes it.
    expect "notify.test.contract: a notification's click, the turn-off toast, re-enable" 0 '^2 passed, 0 failed' -- \
      wrap bash -c 'cd regina && rm -rf .exact/app-home-notify && REGINA_NOTIFY_CLICKED=1 REGINA_NO_OLD_IMPORT=1 REGINA_NO_SOUND=1 REGINA_NO_NOTIFY=1 REGINA_NO_UPDATE_CHECK=1 EXACT_FEEDBACK=0 REGINA_APP_HOME=$PWD/.exact/app-home-notify REGINA_SETTINGS_FILE=off bun --no-env-file exact.mjs test linux notify.test.contract' 
    expect "screenshots of every screen, light and dark" 0 "^154$" -- \
      wrap bash -c "cd regina && REGINA_NO_OLD_IMPORT=1 REGINA_NO_SOUND=1 REGINA_NO_NOTIFY=1 REGINA_NO_UPDATE_CHECK=1 EXACT_FEEDBACK=0 tools/screenshots.sh"
  else
    echo "SKIP  screens: needs scripts/mobile/fetch-exact and mobile/libs/host"
  fi
fi

echo
echo "$pass passed, $fail failed"
[ "$fail" = 0 ]
