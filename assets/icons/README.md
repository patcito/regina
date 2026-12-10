# Regina icons

Every app icon (the Exact app on desktop and mobile, and the README logo) comes from one source and one script. Do not edit the outputs by hand:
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

| File | Used by |
|---|---|
| `../regina-logo.png` | 1024 px, the README |
| `../../mobile/regina/assets/icon.png` | the Exact app: the opaque 1024 square, `"purpose": "any"` (iOS icon) |
| `../../mobile/regina/assets/icon-adaptive.png` | the Exact app: the adaptive foreground, `"purpose": "maskable monochrome"` (Android adaptive and themed icon, iOS tinted icon) |

The Linux package icon is made by `scripts/mobile/package-linux` from the Exact
app's own icon (`share/icons/hicolor/1024x1024/apps/com.patcito.regina.png`).
