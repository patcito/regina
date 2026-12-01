#!/usr/bin/env bash
# Screenshots of every screen in DESIGN.md, light and dark, drawn headless by
# the Linux host at an iPhone's size (390x844), in Demo Mode, in the phone layout
# (a Linux window is the desktop layout by default: Settings › Interface › Layout). Needs
# `bun exact.mjs linux` first. Writes .exact/shots/<screen>-<scheme>.png.
#
#   tools/screenshots.sh            (from mobile/regina; mobile/tests/run.sh calls it)
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=.exact/shots
mkdir -p "$OUT"
rm -f "$OUT"/*.png

# drive <name> <steps...>: one fresh launch in Demo Mode, then the steps, then
# a screenshot in light and one in dark.
drive() {
  local name="$1"; shift
  bun --no-env-file exact.mjs agent linux --reset-storage --size 390x844 --epoch 2027-01-15T10:00:00Z \
    "clock +1000" "tap empty-demo" "clock +1000" "clock data" "clock +1000" "clock data" \
    "tap open-settings" "clock settle" "tap settings-interface" "clock settle" "tap layout-phone" "back" "clock settle" "back" "clock settle" \
    "$@" "clock settle" "clock data" \
    "prefer prefers-color-scheme light" "clock settle" "screenshot $OUT/$name-light.png" \
    "prefer prefers-color-scheme dark" "clock settle" "screenshot $OUT/$name-dark.png" >/dev/null
  echo "shot $name"
}

drive home
drive connect "tap home-more" "tap menu-connect"
drive manual "tap home-more" "tap menu-connect" "tap connect-manual" "clock settle" "type manual-address studio.local" "type manual-fingerprint 5c1b" "clock data"
drive terminal "tap row-demostudio~1" "clock settle" "clock +1000" "clock data"
drive terminal-menu "tap row-demostudio~2" "clock settle" "clock +1000" "clock data" "tap terminal-more"
drive switcher "tap open-switcher" "clock settle" "clock +1000" "clock data"
drive settings "tap open-settings" "clock settle" "clock +1000" "clock data"
drive settings-search "tap open-settings" "clock settle" "type settings-search dark" "clock data"
drive themes "tap open-settings" "clock settle" "tap settings-themes" "clock settle"
drive terminal-settings "tap open-settings" "clock settle" "tap settings-terminal" "clock settle"
drive keyboard "tap open-settings" "clock settle" "tap settings-keyboard" "clock settle"
drive developer "tap open-settings" "clock settle" "tap settings-developer" "clock settle" "clock +1000" "clock data"
drive hosts "tap open-settings" "clock settle" "tap settings-hosts" "clock settle" "clock +1000" "clock data"
drive host "tap open-settings" "clock settle" "tap settings-hosts" "clock settle" "clock +1000" "clock data" "tap hostrow-demostudio" "clock settle"
drive filter "tap open-filter"
drive search "tap toggle-search" "type search code" "clock data"
drive pair-link "tap home-more" "tap menu-connect" "tap connect-qr" "clock settle"
ls "$OUT" | wc -l
