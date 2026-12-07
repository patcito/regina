# Regina mobile: UI spec

This is the look the iOS and Android apps aim for from phase 1 on. It was
written from a set of reference phone screenshots of a comparable remote
terminal app (kept outside this repo; none of its names, icons or artwork are
used here). Everything below is Regina's own wording.

**Implementation (phase 1, Lane C):** every screen below is built in
`mobile/regina/app.contract`, light and dark, with Regina's own icon set
(`mobile/regina/assets/icons`). Each section ends with a **Built:** note
saying what is implemented and what differs; `mobile/README.md`, "The
screens", has the architecture. Seen only on Exact's headless Linux host
(`regina/tools/screenshots.sh`), never on a phone yet.

## App icon

The Regina logo (green slice with its crust and a white bar on `#11151d`), the
same one the desktop app and the Linux packages use. iOS takes the opaque,
trimmed 1024 px square `regina/assets/icon.png` (the platform rounds it);
Android takes `regina/assets/icon-adaptive.png` as an adaptive icon: the mark
inside the 66 dp safe zone on a `#11151d` background, and the same glyph as
the themed (monochrome) icon. Both come from `scripts/gen-icons.sh`
(`assets/icons/README.md`); there is no splash picture and About shows no
logo.

## Principles

- **Two surfaces.** Everything that is a list (home, settings, the connect
  sheet) uses the platform's grouped-list look and follows the system light or
  dark mode. Everything that shows a terminal (the terminal screen, the
  switcher) is always dark and full bleed, whatever the system mode, so a
  terminal never flips colour when the phone does.
- **Platform first.** Bars, sheets, lists, buttons, switches and the search
  field are the platform's own controls (UIKit on iOS, Material on Android)
  through Exact's Contract elements. Regina draws only the terminal grid and
  the session icons.
- **One accent.** The system blue is the only accent: the primary button, the
  round action button and selection. Status is said with small grey chips,
  not colour.
- **Density.** Rows are compact (one bold title line, one grey detail line),
  so a phone shows two or three workspaces at once.
- **Portrait only.** An iPhone and an Android phone never turn the app
  sideways: the manifest's `orientation` is `portrait`
  (`mobile/regina/app.json`), which Exact applies on both phones. An iPad
  keeps every orientation, because iPadOS runs it in multitasking where the
  system picks the orientation, and Android 16 ignores the lock on a screen
  600 dp wide or wider. No element sets `orientationlock`: the manifest is the
  whole lock.

## Hierarchy the screens show

A paired **host** (a machine running regina-core) holds **workspaces** (a
project directory), which hold **sessions** (a terminal, often running an
agent or a tool). Home lists them in that order; the switcher pages through
them.

## 1. Home: sessions

- **Top bar:** the active host's name with a small computer icon at the left
  (tapping it switches host), a `…` menu at the right (pair a host, rename,
  sort).
- **Host blocks:** each host is a block with its own header row (icon, name,
  `…`). The active host comes first; other paired hosts follow below, dimmed
  when offline.
- **Workspace sections:** inside a host, each workspace is a collapsible
  section. Its header is small grey text (the directory name) with a status
  or settings glyph and a chevron at the right that folds the section.
- **Session rows:** inset grouped rows on a light grey page (near-black page
  and dark grey cards in dark mode). Each row has:
  - a rounded-square icon on a coloured tile for what runs in it (a shell,
    an editor, git, a build tool, an agent), from Regina's own icon set;
  - a bold title (the program) followed by the cwd in grey on the same line,
    and an optional second grey line with what it is doing now (the last
    title the program set);
  - at the right, a small grey status chip when it needs attention
    (`Blocked`, `Done`, `Waiting`), a relative time (`1m`, `12m`) and a
    chevron.
- **Bottom toolbar:** a round grey settings button at the left; search and
  filter glyphs towards the right; a round filled blue button at the far right
  that opens the switcher.
- **Empty state:** with no host paired, home is an empty state whose one
  action opens the connect sheet.

**Built:** all of the above. The host's `…` menu (show first,
connect/disconnect, new session, host settings) and the bar's `…` (connect,
reconnect all, manage hosts) replace "rename, sort"; the computer icon opens
a host menu that puts the chosen host first (kept across launches). Session
icons are Regina's for Claude Code, Codex, Gemini, Git, Neovim, shells and
anything else. The chip shows Blocked, Done or Running (Idle shows none). A
row swipes to Rename or Close and long-presses for the same menu; a
section's `+` opens a new shell in that workspace. Search (the toolbar's
glyph shows the bar's search field) matches title, cwd, the program's own
title and the workspace; the filter menu narrows by status and host, and
"No Matching Sessions" offers to clear them. Pull to refresh reconnects
hosts. A banner under the bar says when the active host is connecting,
reconnecting, offline or failed, with Retry. A second empty-state action
turns on Demo Mode.

## 2. Connect to a remote host (sheet)

A content-height sheet over the dimmed home screen, rounded top corners:

- a centred bold title, "Connect to Remote Host";
- one centred grey line under it: enter the server's address, or scan the
  pairing code it shows;
- a full-width secondary pill button, "Set Up Manually" (white in light mode,
  dark grey in dark mode), which pushes a form: address, port, certificate
  fingerprint, token;
- a full-width filled blue pill button with a QR glyph, "Pair via QR Code",
  which opens the camera scanner.

Pairing data: the QR code carries the regina-core QUIC address, the pinned
Ed25519 certificate fingerprint and the `quic_auth_token`. The token is kept
in the platform keychain/keystore, never in plain app storage.

**Built:** the sheet, the manual form (address, port, name, token,
fingerprint; each field says what is wrong as it is typed; Pair is disabled
until the form is valid; the fingerprint is required: no trust on first
use) and the scanner (the back camera in a rounded viewfinder; a scanned
code pairs as it is read, showing its name, address and fingerprint while it
pairs, and Try Again if it is refused). A `regina://pair?…` link pairs as it
opens. Pairing an address again with another certificate asks before
replacing it. The code is
`rgn pair`'s format, carrying the core's token, read by regina-client's parser.
Hosts are managed in Settings › Remote Hosts: rename, move up and down,
connect or disconnect, the pinned fingerprint and how it was pinned, remove.

## 3. Terminal

- **Always dark,** full bleed, under the status bar.
- **Header:** a round dark-grey back button with a chevron at the left; then
  the session's icon tile, its title and cwd on one line with the workspace
  name in small grey under it; a round `…` button at the right (rename, copy
  all, font size, close session).
- **Grid:** the libghostty-vt grid, monospace, the terminal's own palette
  (diff greens and reds, bold, dim) exactly as the program wrote it. Wide
  characters take two cells. Scrolls into scrollback with one finger;
  selection by long press, extended with handles; a double tap selects a
  word, or a whole URL across its wrapped rows, and opens the menu with Copy; two fingers scroll the
  program (mouse reporting) when it asks for the mouse.
- **Input:** there is **no visible input field**: text goes straight into
  the grid, as in the desktop app and every native terminal. The soft
  keyboard is captured by an invisible field (Exact hands Android keys only
  to a focused field): 1x1, `opacity=0`, no placeholder, no layout row. A tap
  on the grid focuses it and shows the keyboard, and the accessory bar's
  keyboard button shows and hides the keyboard (drawn latched while it is
  up). Echo prediction (`shared/echo-predict`) draws what is typed
  before the host answers, so typing feels local on a slow link.
- **Accessory bar:** a compact floating pill above the keyboard with the keys
  a phone keyboard lacks: the keyboard toggle, Esc, Tab, Shift and Ctrl (sticky), the
  four arrows, and a `+` that opens more (function keys, `|`, `~`, paste,
  custom snippets).

**Built:** the screen around the grid: the header (back, icon tile, title
and cwd, workspace and host under them, `…` with Rename, Copy All, Share,
Larger and Smaller Text, Close Session), the invisible input field and the
accessory bar (its keys and their order are Settings › Keyboard's; Ctrl and
Alt arm for the next key; `+` holds Home, End, PgUp, PgDn, `|`, `~`, `/`, `-`
and F1 to F12). Paste is the field's own. The grid reaches the bar: the field
takes no row at all, and the keys pill sits under the grid, centred, with the
keyboard button leading it; the app is portrait only, so there is no
side-by-side arrangement for a landscape window. The grid itself is Lane B's
canvas: until it lands, `regina/terminal.contract` draws the screen's
styled lines as text with the same props.

## 4. Settings (sheet)

A large sheet with a centred "Settings" title and a round close (X) button at
the top right. An inset grouped list, every row with a small coloured
rounded-square icon, a label, an optional grey value and a chevron:

| Section | Rows (grey value) |
|---|---|
| 1 | General · Remote Hosts (count of paired hosts) |
| 2 | Interface (Auto / Light / Dark) · Themes (the terminal theme's name) |
| 3 | Terminal (font, size, cursor, scrollback) · Keyboard (accessory keys, modifiers) |
| 4 | Developer (logs, connection details) |
| 5 | About (version) |

A "Search Settings" field is pinned at the bottom of the sheet. Light and dark
follow the system, independent of the terminal theme.

**Built:** the sheet, its search (it lists matching settings, each opening
its page) and every page. General: haptics, notifications, reconnect,
confirm before closing. Remote Hosts (the count): the host list and each
host's page. Interface: Auto, Light, Dark. Themes: a live preview and ten
terminal themes, dark and light. Terminal: font, size, line height, cursor
shape and blink, scrollback, bell haptic, echo prediction and its
underline. Keyboard: which accessory keys show and their order, Ctrl
releasing after one key, Option as Alt, key haptics. Developer: Demo Mode,
each host's connection (transport, the QUIC-then-TCP fallback and why, round
trip, traffic, the core's version and features, whether echo prediction is
available), the connection log, Export Diagnostics (a text file to share,
with no token in it). About: version, terminal engine, backend, licenses.
Every setting is kept across launches.

## 5. Switcher (multitask)

- **Always dark.** A round close (X) button at the top left, the current
  session's icon and title in the middle, the same `…` menu at the top right.
- **Grid:** two columns of live terminal thumbnails (each a scaled render of
  the session's current grid), rounded corners, the active session outlined
  in white. Under each card, a small icon and the title, truncated.
- **Bottom:** a pill naming the host with an up/down selector to switch hosts,
  the workspace name under it, and page dots when a workspace has more
  sessions than fit.
- Tapping a card opens that terminal; a long press offers close and rename.

**Built:** all of the above. The thumbnails are each terminal's current
screen in its theme, scaled (the bottom of the screen, where the prompt
is); the active card is the last one aimed at. Each card has a close (X) and
swipes left to close; its long-press menu also moves it earlier or later
(the order is kept). Page dots appear past six cards. The `…` menu opens a
new session or returns to the list.

## 6. Desktop keys, command palette and files (desktop host only)

A desktop window (the `desktop` derive) has a hardware keyboard and keeps two files in the folder the
earlier desktop app used: `$REGINA_APP_HOME`, else `$XDG_CONFIG_HOME/regina-app`, else `~/.config/regina-app`.
An earlier install's files keep working, and a hand edit is followed within a second.

- **keys.json** is the old app's keymap, same format and same defaults (0.1.27: `ctrl-shift-p` palette,
  `ctrl-shift-t` new tab, `ctrl-,` settings, `ctrl-left` word left ...). Written from the defaults when
  missing, upgraded when it is a byte-for-byte shipped older default (v0.1.4 to v0.1.18), otherwise read as
  it is. Sections `global` and `terminal`; an action is a command (`tab.select:1`, or an object with
  `args`), `send:<text>` (bytes to the program) or `terminal` (the program keeps the key). A key is
  taken only when the app runs its command: every other key goes on to the terminal as before. The table
  is regina-app's `keymap.rs` and `commands.rs` (every 0.1.27 command, listed with its text); the window
  looks a key up through `keycapture` on the root. **Ready** commands today: `app.help`, `app.palette`,
  `app.settings`, `app.theme`, `app.zoom_in/out/reset` (the terminal font), `app.reset`,
  `terminal.copy/paste`, `tab.new`/`space.new` (a new session), `tab.close`/`pane.close` (the open
  terminal). The spaces, tabs, panes, floats, search and selection commands keep their entries, so a
  keys.json that binds them loads, and start running with those features.
- **Command palette** (`/palette`, `ctrl-shift-p`): a modal route with a search field and the ready
  commands by name, their text and their keys; Up/Down and Enter, Escape closes; one row per theme for
  `app.theme`.
- **Keys dialog** (`/keys`, `ctrl-?`): the live keymap, global and terminal.
- **settings.json** holds the preferences the Exact app has, under the old file's names where it had one
  (`font`, `font_size`, `appearance`, `option_as_alt`, `echo_prediction`, `echo_prediction_underline`,
  `cursor_shape`, `cursor_blink`, `scrollback_lines`, `notifications`, `reconnect`, `confirm_close`,
  `regina_theme`). A key the file holds overwrites the app's own setting; a change in the app is written
  back, only what differs, and every other key of the file (`zoom`, `theme`, `colors`, `sounds` ...)
  is left as it was. A file that is not valid JSON is never overwritten and Settings says why.
  `REGINA_SETTINGS_FILE=off` leaves it alone (the screens' test run).

## Navigation

| Screen | Contract | Presentation |
|---|---|---|
| Home | route `home` at `/` | root; a split view on an iPad or a wide window |
| Connect | route `connect` at `/connect` | content-height sheet (`navigationDetent="fit-content"`) |
| Manual pairing | route `manual` at `/connect/manual` | modal sheet |
| QR scanner | route `scan` at `/connect/scan` | modal sheet |
| Pairing link | route `pair` at `/pair` (`regina://pair?…`) | modal sheet |
| Terminal | route `terminal` at `/terminal/:id` (`host~terminal`) | pushed, no system bar |
| Settings | route `settings` at `/settings` | modal sheet |
| Settings page | route `page` at `/settings/:page` | pushed |
| Host | route `host` at `/settings/host/:id` | pushed |
| Switcher | route `switcher` at `/switcher` | full screen |
| Command palette | route `palette` at `/palette` (desktop) | modal sheet |
| Keys | route `keys` at `/keys` (desktop) | modal sheet |

## Tone of copy

Short, plain and confident. Store and onboarding lines in the spirit of: pair
with your own server; sessions, tabs and panes from your desk in your pocket;
a real terminal at your fingertips; make it yours; jump between sessions.
