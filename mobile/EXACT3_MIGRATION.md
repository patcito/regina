# Exact 3 Migration Status (`mobile/regina`)

Audited and started against `expo/exact` `main` (`42fba860f6`, built locally with `rustc 1.100.1`).

## Completed in this Draft PR

1. **Manifest (`mobile/regina/app.json`)**
   - Migrated from Exact 2 `rust.data` to Exact 3 `rust.module.package` (`regina-data`).
   - Added Exact 3 `surfaces` entry (`"terminal": "regina_gpu::Terminal"`).
   - Added Exact 3 `packages` (`@exact/barcode-scanner`, `@exact/notifications`, `@exact/clipboard`), `grants` (`clipboard.write`, `media.camera`, `notifications.deliver`), `permissions` (Android camera + notifications), and `apple.permissions.NSCameraUsageDescription`.
   - Removed Exact 2 `variants` key (unsupported in Exact 3 manifest schema).

2. **Contract Syntax & Static Analysis (`mobile/regina/app.contract`, `mobile/regina/terminal.contract`)**
   - Ran `exact migrate --write` on both `app.contract` and `terminal.contract` (upgraded `shape` to `type`, block colons, boolean operators, `elif`).
   - Replaced Exact 2 `@exact/barcode-detection` + `@exact/media-capture` (`exact-camera`, `getUserMedia`, `stopTrack`, `detectedBarcodes`) with Exact 3 `@exact/barcode-scanner` (`barcode-scanner` view + `getSupportedFormats`).
   - Updated `@exact/notifications` usage to Exact 3 `scheduleLocal`, `setAppBadge(count=...)`, and `clearAppBadge()`.
   - Renamed `input` `key=` attributes to Exact 3 `keydown=` (5 places) and renamed `openFind` action to `openTermFind` to avoid colliding with Exact 3's built-in `openFind()` host command.
   - Resolved all 19 `[analyze-read-after-assign]` static analysis findings across `app.contract` and `terminal.contract`.
   - Resolved all 13 Contract lowering findings (grouped list headers, virtualized `files-list` footer placement, accessible names on text inputs, `button` for pressable rows, and Exact 3 `draggable`/`dataTransfer` restrictions).
   - Removed retired Exact 2 attributes (`showFile`, `scrollZoom`, `-exact-max-zoom`, `swipe`/`swipe-follow` on `link`, `keepsMenuPresented`).

## Current `exact check` Results by Host

- **Host-agnostic parsing, type-checking, static analysis, and lowering**: **0 errors** (reaches per-host admission on all 6 targets).
- **iOS (`exact check ios` / `exact build ios --plan`)**:
  - `exact build ios --plan` succeeds (exit 0), confirming standalone source build is required for custom data sources, GPU surfaces, and `@exact/barcode-scanner` / `@exact/notifications`.
  - iOS format-7 admission currently refuses: `command.copyText` (2), `command.showPicker` (3), `handlers.drop-target` (9), `handlers.event.pointerdown`/`pointermove`/`pointerup`/`pointercancel` (23), `resources.transient` (27), `prop.navigationDetent` (2), `style.caret_color` (1), `value.style.animation` (6).
- **macOS (`exact check macos`)**: Refuses `@exact/barcode-scanner` (needs `by platform` split) and requires `host.macos.store` (`store.rs`) or `app.ts` for Rust data.
- **Android (`exact check android`)**: Refuses SVG image assets (`assets/icons/programs/program.svg`, `assets/icons/spinner.svg`, `assets/regina-logo.svg`) and `@exact/notifications` `badge` slice (`setAppBadge`/`clearAppBadge`).
- **Linux (`exact check linux`)**: Refuses `@exact/barcode-scanner` and `@exact/notifications` `badge` slice; additionally refuses combining `surfaces` with `rust.module` (`Linux live Rust queries also need support for drawing surfaces`).
- **Windows (`exact check windows`)**: Refuses `surfaces` (`Windows does not draw app surfaces yet`), `@exact/barcode-scanner`, and `@exact/notifications`.
- **Web (`exact check web`)**: Only 1 remaining missing `alt` attribute on `app.contract:4902`.

## Remaining App-Side Work

1. **GPU Surface Crate (`mobile/regina/gpu/`)**: Port from Exact 2 `exact-gpu` (`wgpu`) to Exact 3 `exact-gpu-surface` + `exact-gpu-cells`, and create a root `mobile/regina/Cargo.toml` referencing `exact-gpu-surface` / `exact-gpu-cells`. Note: currently blocked on several upstream `exact-gpu-surface` API gaps listed below.
2. **Rust Data Crate (`mobile/regina/data/`)**: Port from Exact 2 `exact-runner` + `exact-data` (`DataSource` with `Native` waker, `Store` secrets, `storage::request`) to Exact 3 `exact-data-seam` / `modules/<slug>/rust/lib.rs` providers once upstream platform support lands.
3. **Platform-Gated Modules (`by platform`)**: Split `@exact/barcode-scanner` (iOS/Android/Web only) and `@exact/notifications` badge calls (iOS/macOS/Web only) into platform-specific Contract files.
4. **Android Assets**: Provide PNG or inline SVG equivalents for the 3 SVG `image` assets.
5. **Contract Tests (`app.test.contract`)**: Update 6 retired Exact 2 test steps (`expect state ... != ...` at lines 877, 3439, 4480; `tap ... contextmenu at X Y` at lines 4792, 4955, 5182) and update `notify.test.contract` / `files.test.contract` for Exact 3 `answer call` / `data/` crate layout.

## Upstream `expo/exact` Blockers Discovered

1. **`exact-gpu-surface` input & argument API gaps for interactive terminals**:
   - `Key` only exposes physical `code: &str` and `down: bool` (missing logical `key`/text for non-US layouts & IME, `modifiers`, and `repeat: bool`).
   - `Pointer` has no `PointerKind` (cannot distinguish mouse vs touch; `contact == 0` is both).
   - `Wheel` has no `modifiers` (cannot detect Ctrl+Wheel zoom or Shift+Wheel scroll).
   - `Arg` only supports `number` and `string` (no `bool`).
   - `Surface` has no `Hidden`/`Visible` lifecycle event (only `Focus(bool)`).
2. **Cross-platform `surfaces` gaps**:
   - **Windows**: `surfaces` refused entirely (`host/windows/api/src/package.rs`).
   - **Linux**: `surfaces` limited to 1 mounted canvas at a time, and cannot be combined with `rust.module` live queries or local Rust modules (`host/linux/api/src/surfaces.rs`).
   - **Android**: `surfaces` fills the whole window behind the page (ignoring `canvas` layout), receives no touch/key input or TalkBack descriptions, `cx.glyphs()` renders boxes only, and is limited to 1 surface at a time.
3. **Cross-platform live Rust data + secrets/waker/storage gap**:
   - Exact 3 `rust.module` live `DataSource` queries only run on Linux and `exact test` (not iOS, Android, macOS, or Windows), and only `query()` is called (no `Native` async waker, no `Store` secrets, no `storage::request`).
4. **iOS host admission gaps**:
   - `exact check ios` refuses built-in `copyText`, `pointerdown`/`pointermove`/`pointerup`/`pointercancel`, `resources.transient`, `showPicker`, `drop-target`, `caret-color`, and `animation`.
5. **`@exact/notifications` regressions from Exact 2**:
   - No immediate `showNotification` with `data` payload, no `notificationclick` event, no `notificationStatus()` / `requestNotificationPermission()` query/mutation.
