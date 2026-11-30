# Regina icons

Every app icon (desktop, packages, installers, the in-app logo and the mobile
app) comes from one source and one script. Do not edit the outputs by hand:
change the source or the script, then run

```sh
scripts/gen-icons.sh   # from the repo root; needs rsvg-convert and ImageMagick 7
```

and commit what it writes. A rerun on unchanged inputs is byte-identical.

## Source and masters

| File | What |
|---|---|
| `regina-icon-source.svg` | Pat's logo as drawn: 512x512, dark `#11151d` rounded square, green `#52e27d` slice with its crust arc and topping holes, white bar. The mark is small on this canvas. |
| `regina-icon.svg` | The trimmed master: the source's mark, measured by rendering it, fills 87.5% of the icon (its width; `FILL` in the script), centred, on the dark rounded square. |
| `regina-icon-square.svg` | The master with square corners, for iOS (the platform rounds it). |
| `regina-icon-small.svg` | 16 and 32 px only: no topping holes, the slice shrunk so a clear pixel column parts it from the crust, the bar's edges on the 16 px pixel grid. |
| `regina-icon-foreground.svg` | Android's adaptive foreground: transparent, the whole mark inside the maskable safe circle (80% of the image, Android's 66 dp). |

## Outputs

The file names are the ones the build and the packaging already use.

| File | Used by |
|---|---|
| `hicolor/<N>x<N>/herdr-app.png` (16 to 512) | Linux tarball (`icons/`), Arch packages and Linux installers, installed as the `regina` icon; the 128 px one is the X11 window icon (`window_icon` in `src/main.rs`) |
| `herdr-ui-icon-clean.svg` | a copy of `regina-icon.svg`: the tarball's `herdr-app.svg`, installed as `hicolor/scalable/apps/regina.svg`; Windows installer |
| `herdr-ui-icon-clean.png` | 1024 px, the first-run setup window (`src/setup.rs`) |
| `herdr-app.ico` | Windows exe icon (`build.rs`), 16 to 256 px |
| `Herdr.icns` | macOS bundle and DMG icon, 32 to 1024 px |
| `../../defaults/frame/welcome/herdr.png` | 160 px, the in-app logo (welcome, what's new, sidebar) |
| `../../../assets/regina-logo.png` | 1024 px, the README |
| `../../../mobile/regina/assets/icon.png` | mobile: the opaque 1024 square, `"purpose": "any"` (iOS icon) |
| `../../../mobile/regina/assets/icon-adaptive.png` | mobile: the adaptive foreground, `"purpose": "maskable monochrome"` (Android adaptive and themed icon, iOS tinted icon) |

## Linux icon name

The installed icon and desktop entry are both named `regina`, the window's
Wayland `app_id` and X11 `WM_CLASS`: `regina.desktop` with `Icon=regina` and
`StartupWMClass=regina`. Launchers (walker, wofi, rofi, GNOME, KDE), docks and
alt-tab match the window to the entry by that name. Arch's pacman hooks
(`gtk-update-icon-cache`, `update-desktop-database`) refresh the caches after a
package install; the user installers refresh them themselves.
