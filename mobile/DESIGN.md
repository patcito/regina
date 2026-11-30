# Regina mobile: UI spec

This is the look the iOS and Android apps aim for from phase 1 on. It was
written from a set of reference phone screenshots of a comparable remote
terminal app (kept outside this repo; none of its names, icons or artwork are
used here). Everything below is Regina's own wording. Phase 0 only lays out the
navigation for it (`mobile/regina/app.contract`); no screen is built to spec yet.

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

## Hierarchy the screens show

A paired **host** (a machine running herdr-core) holds **workspaces** (a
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

Pairing data: the QR code carries the herdr-core QUIC address, the pinned
Ed25519 certificate fingerprint and the `quic_auth_token`. The token is kept
in the platform keychain/keystore, never in plain app storage.

## 3. Terminal

- **Always dark,** full bleed, under the status bar.
- **Header:** a round dark-grey back button with a chevron at the left; then
  the session's icon tile, its title and cwd on one line with the workspace
  name in small grey under it; a round `…` button at the right (rename, copy
  all, font size, close session).
- **Grid:** the libghostty-vt grid, monospace, the terminal's own palette
  (diff greens and reds, bold, dim) exactly as the program wrote it. Wide
  characters take two cells. Scrolls into scrollback with one finger;
  selection by long press, extended with handles; two fingers scroll the
  program (mouse reporting) when it asks for the mouse.
- **Input:** a bordered single-line field at the bottom showing the live
  input line, with echo prediction (the desktop's `echo_predict`) so typing
  feels local on a slow link.
- **Accessory bar:** a compact floating pill above the keyboard with the keys
  a phone keyboard lacks: Esc, Tab, Ctrl (sticky), the four arrows, and a `+`
  that opens more (function keys, `|`, `~`, paste, custom snippets).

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

## Navigation (as wired in phase 0)

| Screen | Contract | Presentation |
|---|---|---|
| Home | route `home` at `/` | root |
| Connect | `dialog id="connect"` | content-height sheet |
| Terminal | route `terminal` at `/terminal/:id` | pushed |
| Settings | route `settings` at `/settings` | modal sheet |
| Switcher | route `switcher` at `/switcher` | full screen |

## Tone of copy

Short, plain and confident. Store and onboarding lines in the spirit of: pair
with your own server; sessions, tabs and panes from your desk in your pocket;
a real terminal at your fingertips; make it yours; jump between sessions.
