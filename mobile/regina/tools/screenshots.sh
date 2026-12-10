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
# The desktop's files (keys.json, settings.json) are a scratch folder's, never the person's own.
export REGINA_APP_HOME="${REGINA_APP_HOME:-$PWD/.exact/app-home-shots}"
export REGINA_SETTINGS_FILE=off
rm -rf "$REGINA_APP_HOME"
mkdir -p "$OUT"
rm -f "$OUT"/*.png

# drive <name> <steps...>: one fresh launch in Demo Mode, then the steps, then
# a screenshot in light and one in dark.
drive() {
  local name="$1"; shift
  bun --no-env-file exact.mjs agent linux --reset-storage --size 390x844 --epoch 2027-01-15T10:00:00Z \
    "clock +1000" "tap empty-demo" "clock +1000" "clock data" "clock +1000" "clock data" \
    "tap open-settings" "clock settle" "tap settings-interface" "clock settle" "tap layout-phone" "back" "clock settle" \
    "$@" "clock settle" "clock data" \
    "prefer prefers-color-scheme light" "clock settle" "screenshot $OUT/$name-light.png" \
    "prefer prefers-color-scheme dark" "clock settle" "screenshot $OUT/$name-dark.png" >/dev/null
  echo "shot $name"
}

# drive_desktop <name> <size> <steps...>: the same, in the desktop layout at a window's size.
drive_desktop() {
  local name="$1" size="$2"; shift 2
  bun --no-env-file exact.mjs agent linux --reset-storage --size "$size" --epoch 2027-01-15T10:00:00Z \
    "clock +1000" "tap empty-demo" "clock +1000" "clock data" "clock +1000" "clock data" \
    "$@" "clock settle" "clock data" \
    "prefer prefers-color-scheme light" "clock settle" "screenshot $OUT/$name-light.png" \
    "prefer prefers-color-scheme dark" "clock settle" "screenshot $OUT/$name-dark.png" >/dev/null
  echo "shot $name"
}

drive home
drive connect "tap home-more" "tap menu-connect"
drive manual "tap home-more" "tap menu-connect" "tap connect-manual" "clock settle" "type manual-address studio.local" "type manual-fingerprint 5c1b" "clock data"
drive terminal "tap row-demostudio~1" "clock settle" "clock +1000" "clock data"
drive terminal-shift-locked "tap row-demostudio~1" "clock settle" "clock +1000" "clock data" "tap key-shift" "clock data" "tap key-shift" "clock data"
drive terminal-menu "tap row-demostudio~2" "clock settle" "clock +1000" "clock data" "tap terminal-more"
drive attach-menu "tap row-demostudio~2" "clock settle" "clock +1000" "clock data" "tap key-attach"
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
# The phone's parity with the desktop: the agents by status (Blocked with its prompt, Working with its activity),
# Go to... as a sheet (open, then filtered), the tab bar's status dots and spinner, and find in the terminal.
drive agents "tap view-agents" "clock settle" "clock +1000" "clock data"
drive goto-phone "tap row-demostudio~1" "clock settle" "clock +1000" "clock data" "tap terminal-goto" "clock settle" "clock +1000" "clock data"
drive goto-phone-filtered "tap row-demostudio~1" "clock settle" "clock +1000" "clock data" "tap terminal-goto" "clock settle" "clock data" "type switcher-input finished" "clock settle" "clock data"
drive terminal-tabs "tap row-demostudio~2" "clock settle" "clock +1000" "clock data"
# The phone's tab bar as the desktop strip (logo, title, status, the open tab's outline and close, + at the right):
# a space of two tabs (one finished, one working), and six tabs that overflow and scroll to the open one.
drive tabs-phone-two "tap row-demostudio~6" "clock settle" "clock +1000" "clock data"
drive tabs-phone-working "tap row-demostudio~1" "clock settle" "clock +1000" "clock data"
drive tabs-phone-many "tap row-demostudio~1" "clock settle" "clock +1000" "clock data" \
  "tap tab-new" "clock settle" "clock +1000" "clock data" "tap tab-new" "clock settle" "clock +1000" "clock data" "clock +1000" "clock settle"
drive find-phone "tap row-demostudio~1" "clock settle" "clock +1000" "clock data" "tap terminal-more" "tap tmenu-find" "clock settle" "type find-input payment" "clock settle" "clock +1000" "clock data"
# The file browser (docs/file-manager.md): a tap on a path the terminal printed opens it over the files of the terminal's
# machine (a folder listed, a file in the viewer), and a long press on an entry offers Copy Path, Open and Share.
files=("tap row-demoair~2" "clock settle" "clock +1000" "clock data" "type terminal-input clear" "type terminal-input key Enter" "clock data"
  "type terminal-input echo ~/code/marketing ~/shots" "type terminal-input key Enter" "clock data"
  "clock +1000" "clock data" "clock +1000" "clock data" "clock +1000" "clock data" "clock +1000" "clock data")
opened=("clock +1000" "clock data" "clock settle" "clock +1000" "clock data")
drive files-browser "${files[@]}" "tap line-demoair~2-1 at 20 8" "${opened[@]}"
drive files-menu "${files[@]}" "tap line-demoair~2-1 at 20 8" "${opened[@]}" "tap files-row-deploy.sh contextmenu"
drive files-viewer "${files[@]}" "tap line-demoair~2-1 at 20 8" "${opened[@]}" "tap files-row-README.md" "${opened[@]}"
drive files-image "${files[@]}" "tap line-demoair~2-1 at 160 8" "${opened[@]}" "tap \"files-row-a b.png\"" "${opened[@]}"
# The desktop's command palette and keys dialog (Ctrl+Shift+P, Ctrl+Shift+/), in a desktop window.
# The desktop sidebar's Agents panel: what each agent does, waits for or finished, its place under it.
drive_desktop agents-sidebar 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data"
drive_desktop palette 1100x720 "type app key Control+Shift+P" "clock settle" "clock data"
drive_desktop file-download 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type app key Control+Shift+P" "clock settle" "tap cmd-terminal.download" "clock settle" "type download-field /srv/app/out.log"
drive_desktop palette-filtered 1100x720 "type app key Control+Shift+P" "clock settle" "clock data" "type palette-input theme" "clock data"
drive_desktop layout-hidden 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type app key Control+Shift+B" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data"
# That drive hid the sidebar: the clicks on the layout are kept in the (scratch) app folder, so they go before the next drive.
rm -rf "$REGINA_APP_HOME/layouts/.state"
drive_desktop settings-layout 1100x720 "tap open-settings" "clock settle" "tap settings-interface" "clock settle" "clock +1000" "clock data"
drive_desktop settings-themes-pair 1100x720 "tap open-settings" "clock settle" "tap settings-themes" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data"
drive_desktop keys 1100x720 "type app key Control+Shift+/" "clock settle" "clock data"
drive_desktop keyboard-desktop 1100x720 "tap open-settings" "clock settle" "tap settings-keyboard" "clock settle"
drive_desktop keyboard-capture 1100x720 "tap open-settings" "clock settle" "tap settings-keyboard" "clock settle" "clock data" "tap sc-app.palette" "clock settle" "type sc-capture key Control+Shift+Y" "clock settle" "clock data"
drive_desktop keyboard-conflict 1100x720 "tap open-settings" "clock settle" "tap settings-keyboard" "clock settle" "clock data" "tap sc-app.zoom_reset" "clock settle" "tap sc-edit-new" "type sc-capture key Control+Shift+N" "clock settle" "clock data"
# Spaces and tabs (desktop): the tab bar of the open terminal's space, a section's menu, the rename dialog, a new space.
# The desktop sidebar (Spaces under each machine over the Agents panel), at two window sizes, with a space's hover menu and a hidden sidebar.
drive_desktop sidebar 1100x720 "clock +1000" "clock data"
drive_desktop sidebar-wide 1400x900 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data"
drive_desktop sidebar-menu 1100x720 "tap section-demostudio~storefront hover" "clock settle" "tap space-more-demostudio~storefront" "clock settle"
drive_desktop sidebar-search 1100x720 "tap toggle-search" "type search code" "clock data"
drive_desktop spaces 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data"
drive_desktop spaces-menu 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "tap section-demostudio~storefront hover" "tap space-more-demostudio~storefront" "clock settle"
# The sidebar's git (branch, ahead/behind, a worktree under its repo) and the agents of every program 0.1.27 lists, with their logos;
# New Worktree and Open Worktree from a space's menu.
drive_desktop sidebar-git 1100x900 "clock +1000" "clock data" "clock +1000" "clock data"
drive_desktop worktree-new 1100x720 "clock +1000" "clock data" "tap space-demostudio~storefront contextmenu" "clock settle" "tap smenu-new-worktree" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data"
drive_desktop worktree-open 1100x720 "clock +1000" "clock data" "tap space-demostaging~api contextmenu" "clock settle" "tap smenu-open-worktree" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data"
drive_desktop spaces-rename 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key F2" "clock settle"
drive_desktop spaces-new 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+T" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+N" "clock settle" "clock +1000" "clock data"
# Panes (desktop): one canvas per pane of the open tab, with the focused one ringed. 1, 2 and 4 panes.
drive_desktop panes-1 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data"
drive_desktop panes-2 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+O" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data"
drive_desktop panes-4 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+O" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+E" "clock settle" "clock +1000" "clock data" "type terminal-input key Alt+h" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+E" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data"
# Find in the terminal (Ctrl+Shift+F): the bar over the terminal, its count, stepped to a match.
drive_desktop find 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+F" "clock settle" "type find-input payment" "clock settle" "clock +1000" "clock data" "type find-input key Enter" "clock settle" "clock +1000" "clock data"
# The terminal's context menu (a secondary click), the title bars of two panes with one named, and the pane rename dialog.
drive_desktop context-menu 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "tap canvas-demostudio~1 contextmenu" "clock settle"
drive_desktop pane-titles 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+O" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data" "tap pane-title-demostudio~1 contextmenu" "clock settle" "tap pmenu-rename" "clock settle" "type pane-rename-field build server" "tap pane-rename-save" "clock settle" "clock +1000" "clock data"
drive_desktop pane-menu 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+O" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data" "tap pane-title-demostudio~1 contextmenu" "clock settle"
drive_desktop terminal-settings-desktop 1100x720 "tap open-settings" "clock settle" "tap settings-terminal" "clock settle"
# Sounds and this computer's core (Settings > General), the machines of a host, and the update notice (desktop).
drive_desktop general-desktop 1100x1100 "tap open-settings" "clock settle" "tap settings-general" "clock settle" "clock +1000" "clock data"
drive_desktop machines 1100x900 "tap open-settings" "clock settle" "tap settings-machines" "clock settle" "clock +1000" "clock data" "clock +5000" "clock data" "tap machine-build-box" "clock settle" "type machine-target me@vps.example.com" "clock settle"
# A pane floated into a window over its tab, and the same window minimized to the strip.
drive_desktop float 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+O" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data" "tap pane-title-demostudio~100 contextmenu" "clock settle" "tap pmenu-float" "clock settle" "clock +1000" "clock data" "clock settle"
drive_desktop float-minimized 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+O" "clock settle" "clock +1000" "clock data" "clock +1000" "clock data" "tap pane-title-demostudio~100 contextmenu" "clock settle" "tap pmenu-float" "clock settle" "clock +1000" "clock data" "tap float-min-demostudio~100" "clock settle" "clock +1000" "clock data"
drive_desktop overview 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+Shift+A" "clock settle" "clock +1000" "clock data" "type overview-grid key ArrowRight" "clock settle"
drive_desktop tab-preview 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "tap tabbox-demostudio~3 hover" "clock +600" "clock data" "clock settle"
drive_desktop machine-pick 1100x720 "tap host-demostudio hover" "tap host-more-demostudio" "clock settle" "clock +1000" "clock data" "clock +5000" "clock data"
drive_desktop machine-space 1100x720 "tap host-demostudio hover" "tap host-more-demostudio" "clock settle" "clock +1000" "clock data" "clock +5000" "clock data" "tap hmenu-new-space-on-studio" "clock settle" "clock +1000" "clock data" "clock settle"
drive_desktop settled 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "tap tab-demostudio~3 contextmenu" "clock settle" "tap tmenu-tab-settle" "clock settle" "clock +1000" "clock data"
drive_desktop settled-menu 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "tap tab-demostudio~3 contextmenu" "clock settle" "tap tmenu-tab-settle" "clock settle" "clock +1000" "clock data" "tap tab-settled" "clock settle"
# The desktop tab strip (no header: Go to..., a tab per terminal with its icon, title, status and close, +), a hovered
# tab's close, many tabs (they shrink, then scroll), and Go to... (Ctrl+K): open, filtered and moved down a row.
drive_desktop tab-strip 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data"
drive_desktop tab-strip-hover 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "tap tabbox-demostudio~3 hover" "clock settle"
drive_desktop tab-strip-many 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" \
  "tap tab-new" "clock settle" "clock +1000" "clock data" "tap tab-new" "clock settle" "clock +1000" "clock data" \
  "tap tab-new" "clock settle" "clock +1000" "clock data" "tap tab-new" "clock settle" "clock +1000" "clock data" \
  "tap tab-new" "clock settle" "clock +1000" "clock data" "tap tab-new" "clock settle" "clock +1000" "clock data"
drive_desktop goto 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+k" "clock settle" "clock data" "clock +1000" "clock data"
drive_desktop goto-filtered 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "tap tab-search" "clock settle" "clock data" "type switcher-input design" "clock settle" "clock data"
drive_desktop goto-moved 1100x720 "tap space-demostudio~storefront" "clock settle" "clock +1000" "clock data" "type terminal-input key Control+k" "clock settle" "clock data" "type switcher-input key ArrowDown" "type switcher-input key ArrowDown" "type switcher-input key ArrowDown" "clock settle"
ls "$OUT" | wc -l
