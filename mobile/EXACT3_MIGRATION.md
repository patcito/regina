# Exact 3 Migration Status (`mobile/regina`)

Updated against `expo/exact` `main` HEAD `8d24f2aeaffd5a65132188aad715047112f0b04b` (built with `rustc 1.100.1`), after merging `origin/main` (including PR #253 and PR #254).

## Completed in this PR

1. **SDK Pin & Tooling (`mobile/EXACT_SDK_PIN`, `scripts/mobile/fetch-exact`)**
   - Pinned `expo/exact` to `8d24f2aeaffd5a65132188aad715047112f0b04b`.
   - Removed all 10 obsolete Exact 2 patches under `mobile/patches/exact/` (their Exact 2 files no longer exist in Exact 3).
   - Updated `scripts/mobile/fetch-exact` to build Exact 3's Rust `exact-cli` and `exact-web-bake` binaries instead of invoking the deleted Exact 2 `scripts/exact.mjs` shim.

2. **GPU Surface Crate (`mobile/regina/Cargo.toml`, `mobile/regina/gpu/`)**
   - Ported `regina-gpu` from Exact 2 `exact-gpu` (`wgpu`) to Exact 3 `exact-gpu-surface` + `exact-gpu-device`.
   - Added root `mobile/regina/Cargo.toml` (`regina-surfaces`, `gpu/bridge.rs`) for Exact 3 surface discovery (`app.json` `"surfaces": { "terminal": "regina_gpu::Terminal" }`).
   - Extracted WGSL shaders into `mobile/regina/gpu/src/terminal.wgsl` and `mobile/regina/gpu/src/background.wgsl`.
   - Wired Exact 3 terminal input & IME: `Input::Edit` (`Edit::Compose`, `Edit::Commit`, `Edit::Delete`), `waker.set_text_cursor(...)`, `key.text()`, `PointerKind`, `Wheel.modifiers`, `Pinch`, `Input::Focus`, `Input::Visibility`, `gpu.describe(Rows)`, and `Next::Frame` / `Next::At` / `Next::Rest` pacing with clock resync on wake from rest.
   - Added `inputmode="text"` to all `canvas id="term-canvas"` mounts in `mobile/regina/terminal.contract`.
   - Added `TerminalPreview` component in `mobile/regina/terminal.contract` so theme previews in modal sheets/dialogs never mount a GPU surface.

3. **Live Rust Data & Logic Crates (`mobile/regina/data/`, `mobile/regina/logic/`)**
   - Ported `regina-data` from Exact 2 `exact-runner` / `exact-data` to Exact 3 `exact-data-seam`.
   - Updated `data/build.rs` to generate `OUT_DIR/shapes.rs` using `contract::compile_path_for_rust` + `contract::rust`.
   - Updated all `storage::request` calls to Exact 3's `(&str, &[(&str, &str)])` API (base64 binary writes via `exact_data_seam::encoding::base64`).
   - Updated `DataSource::grants()` to Exact 3's single static string literal format.
   - Added `mobile/regina/logic/` (`regina-logic`, `cdylib`, `exact_logic_abi::export!(regina_data::Regina, regina_data::Regina::default())`) and pointed `mobile/regina/app.json` `"rust": { "module": { "package": "regina-logic" } }`.

4. **Contract & Host Admission (`mobile/regina/app.contract`, `mobile/regina/app.forma`, `mobile/regina/app.json`)**
   - Wired `@exact/clipboard` (`readText` / `readImage`), `@exact/notifications` (`scheduleLocal` with `tapUrl`, `setAppBadge` / `clearAppBadge`), platform-gated `@exact/barcode-scanner` (`QrScanner` component), and macOS/Windows system tray (`-exact-menu="status"` + `tray-menu`).
   - Added filled-path `assets/icons/spinner-filled.svg` and mapped `icon.spinner` and `icon.program` in `app.forma` for Android/Windows template icon compliance.
   - Updated `app.contract` for Exact 3 host admission across iOS, macOS, Android, and Linux (declarative `modal`/`fullscreen` routes, UIKit popover/menu placement, literal `color-scheme`, platform-gated `paste`/`pan`/`share`/`video`/`showPopover`).
   - Migrated retired Exact 2 test syntax in `mobile/regina/app.test.contract` (`expect state ... !=`, `tap ... contextmenu at X Y`, `expect drag`).

## Verification Matrix (at `expo/exact` `8d24f2ae`)

| Check | Result | Notes |
|---|---|---|
| `exact check ios` | PASS (exit 0) | 0 errors |
| `exact check macos` | PASS (exit 0) | 0 errors |
| `exact check android` | PASS (exit 0) | 0 errors (warns gradle not on PATH) |
| `exact build ios --plan` | PASS (exit 0) | Standalone plan prepared |
| `exact build macos --plan` | PASS (exit 0) | Standalone plan prepared |
| `exact build android --plan` | PASS (exit 0) | Standalone plan prepared |
| `cargo test` (`regina-gpu`) | PASS | 45 unit tests + 6 Stage/WGSL parity tests (51/51) |
| `cargo test` (`regina-data`) | PASS | 85 unit + `control` (1) + `machine_space` (1) + `restart` (4) + `typing_priority` (4) |
| `cargo check` (`regina-logic`, `regina-surfaces`) | PASS | 0 errors, 0 warnings |
| `mobile/crates/*` (`regina-frame`, `regina-vt`, `regina-terminal`, `regina-render`, `regina-client`, `regina-tray`) | PASS | All clippy (`-D warnings`) and unit/integration tests pass (`regina-tray` under `dbus-run-session`) |
| `exact check linux` | BLOCKED (upstream) | See upstream Linux findings below |
| `exact check windows` | BLOCKED (upstream) | See upstream Windows findings below |
| `exact check web` | BLOCKED (expected) | Static web bake refuses live Rust sources with runtime args (`web.rust-bake-carrier`) |

## Remaining Upstream `expo/exact` Limitations (at `8d24f2ae`)

1. **Linux (`exact check linux`)**:
   - **Dynamic image URLs from Rust `DataSource` (`host/linux/api/src/images.rs:414`)**: When a Linux app uses `rust.module.package` with no HTTP `fetch` origin and no `@exact/clipboard` `readImage()` call, `images.rs` refuses dynamic `image` sources returned from Rust (`h.symbol`, `f.icon`, `r.projectIcon`, `fv.image`, `mv.image`, `SessionIcon`, `SpaceAvatar`) with `"Linux needs a declared data origin for dynamic image URLs"`.
   - **`Payload::Providers` + `exactTime()` (`host/linux/api/src/remote.rs:139-153`)**: Conversely, when `@exact/clipboard` `readImage()` is included alongside `rust.module.package`, Linux selects `Payload::Providers` where `provider.query_window()` is `false` and `clock(app, plan)` requires `app.payload.is_none()`, leaving `exactTime()` unhandled (`"Linux needs a declared URL for every remote source"`).
   - **`@exact/notifications` + `rust.module.package` (`cli/src/ops/linux/providers.rs:323-332`)**: Refuses `scheduleLocal`, `cancelLocal`, and `setAppBadge` on Linux when `rust.module.package` or kept secrets are present.
   - **Drag/drop + Rust queries (`host/linux/api/src/transfers.rs:24-26`)**: Refuses `drop=` targets on Linux in apps with Rust queries.
2. **Windows (`exact check windows`)**:
   - Exact 3 Windows host does not yet admit `@exact/clipboard` `readText`, `NavigationSplit`, `Pan`/`Panrelease`, `Refresh`, `Paste`, `Scroll`, `share`, `haptic`, `showPopover`, `blur`, or `video` inside conditional routes.
3. **Contract Test Runner (`exact test`)**:
   - Compiles and runs the live `regina-logic` carrier against `app.test.contract`, `files.test.contract`, and `notify.test.contract`. Existing Exact 2 test files still need Exact 3 `answer call "setAppBadge" {}` / `answer call "clearAppBadge" {}` / `answer call "scheduleLocal" {}` test doubles and `stored layout "desktop"` where desktop layout is assumed (since `exact test` defaults `page.platform` to `"web"`).
