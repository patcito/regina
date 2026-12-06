# Regina changelog

## [Unreleased]

### New
- **Talk to an agent from Telegram.** A tab can be linked to a Telegram group (or a private chat with a bot): what its agent says goes there (a finished turn's summary, what it waits for, errors, its notifications, and the new lines on its screen once it goes quiet, never raw redraws), and what you write there is typed into the agent as if you typed it at the keyboard, then Enter (end a message with `\` to leave Enter out). Each tab uses a bot token of its own or the general one, and two agents can share one group with two bots: mention a bot or reply to its message to talk to that agent only, and turn on **Hear the other agents** to let one agent read what the other says (relayed by the core, with limits so two agents cannot keep each other going on their own). Reply ⛔ to one of the bot's messages (or react 👎; Telegram has no ⛔ reaction) and that kind of message stops for that tab; it can be turned back on. Input is off until you turn it on, and then only messages from the Telegram users you allowed, in the linked chat, are typed: a new sender's message waits until you allow them, edits and forwards are ignored, and there is a switch for the whole machine and `telegram = false` in the core's `config.toml` that no app can undo. Secrets in the output (API keys, tokens, private keys, passwords) are replaced by `[redacted]` before anything leaves the machine. The core where the agent runs does the Telegram traffic and keeps the bot tokens in a private file; no answer, log or command ever shows a token. `rgn telegram` sets it up from a shell. See docs/telegram-bridge.md, including what it cannot protect against (new methods `telegram.*`, feature `telegram_bridge`; installed apps and older cores are unaffected).
- **Telegram in the app.** Right-click a tab for **Telegram…**: link it to a Telegram chat with its own bot or the general one, choose what it sends and whether messages from Telegram are typed into it (after a warning), allow or refuse a new sender, send a test message, turn a kind of message back on, or unlink it. Settings > General > **Telegram** sets the general bot and the switches on the active host's core. A tab whose link types messages shows a small mark. A token you type is sent to the core and never shown again. Needs a core with the Telegram bridge (docs/telegram-bridge.md).
- **Agents switch to light or dark with your theme.** When a terminal is drawn in a light theme, the agents in it can now be light too, and dark in a dark theme. The core answers a program's questions about the terminal's colours with the colours of the theme that terminal is drawn in (its tab's, space's or host's own theme, else the app's), and tells programs that ask to be told (Claude Code, opencode) as soon as they change, so they switch while they run. A terminal open on two screens at once follows the one you used last. For agents that need a setting for this, Regina now sets it for you, on the machine where the agents run (Settings > Themes > **Agents**, **Switch Agents to Light or Dark**, on unless you turn it off; a host's own theme counts for its agents): Claude Code's theme becomes Auto, opencode's colour mode System, Antigravity's colour scheme Adaptive, and Grok gets its light or dark theme (new Grok sessions). Codex needs no change: a Codex started after the switch starts in the right theme. Only that one setting is changed, in your own files, only for agents that are installed; a theme of your own is left alone, and turning the switch off puts the previous value back. See docs/agent-theme.md (new method `agent.theme`, feature `agent_theme`; installed apps and older cores are unaffected).
- **`rgn pair` can set up the direct listener for you.** On a computer with no direct listener, `rgn pair` used to stop with "no direct listener is bound". At a terminal it now offers to set one up and asks first (y/N), saying what it will do: add `quic_listen` (this computer's Tailscale address, never a carrier-grade NAT address on eth0 or wlan0, port 4433 or the next free one) and a new random `quic_auth_token` to config.toml, restart the core (your programs keep running) and open that port. Then it prints the pairing link and QR code as usual. Scripts pass `--setup` (or `--yes`); `--listen IP:PORT` names another address (required for anything that is not a Tailscale address, such as loopback, a LAN or public address, or 0.0.0.0); `--dry-run` only says what would change. It never overwrites a value your config.toml already has, keeps every other line and comment, makes the file private (0600), and never shows the token anywhere but in the pairing link. A config.toml that another tool manages (a symlink, a `# managed by` comment, read-only) is never written: it prints the lines to add there instead. Without a terminal and without `--setup`, it is still the same error (exit 5), now with a hint that says where config.toml is, that a managed setup may own it, and which keys to set.

### Changed
- **Desktop: hosts, spaces, folders and terminals look different in the sidebar.** They used to share nearly the same small grey text, so a folder could not be told from a space, a host or a shell. Now a host is a band across the sidebar with its computer's icon and its name in capitals; a space is a row with its picture or coloured letter and its name; a folder group (terminals no space holds, listed by their folder) is indented with a folder icon, its folder in a typewriter font and a thin line down its left; and each terminal in it is a smaller row under that line, with its program's icon. They differ by shape, icon, size and indent, not only by colour, and they use the theme's colours in light and dark. Clicks, right-click menus, the `+` buttons, the status marks and the selection work as before.
- **Desktop: Next Space and Previous Space no longer skip a terminal in a folder group.** A terminal no space holds is listed under its folder (a grey folder group), and Next Space (Ctrl+Shift+PageDown) went from the host's last space straight on to the next host, passing over it. Each terminal of a folder group is now a stop of its own, in the order the sidebar shows, as a click on its row opens it; Previous Space (Ctrl+Shift+PageUp) walks back the same way. A space is still one stop and opens on the tab you left it on, the walk still goes on across your hosts and wraps round, and a host that is not connected is still passed over.
- **Desktop: a server's terminals are listed once.** When your computer's core is linked to a server that the app is also connected to directly, the server's terminals showed twice in the sidebar: once under the server and again as a folder group under This computer (the copy your computer's core lists through its link). Each one is now listed once, under the server it runs on. The copy is shown again while the app is not connected to that server itself, and a copy is hidden only once the server lists that same terminal itself (not while it is still connecting or loading its list), so no terminal is ever listed nowhere. The same goes for Go to..., the switcher, the waiting count and notifications, which no longer tell the same terminal twice. The app tells a copy by the id of the server's core, which the core reports with its machines; with a core that does not report it, nothing is hidden.

### Fixed
- **`rgn migrate` brings the direct listener along when this computer already has a config.toml.** The previous server's config.toml was copied only when this computer had none; if it had one, its `quic_listen` and `quic_auth_token` stayed behind, so after the import the core bound no listener and `rgn pair` said "no direct listener is bound". Now the keys this computer's config.toml lacks (`quic_listen`, `quic_auth_token`, `tcp_listen`, `quic_clients`) are added to it, every other line and comment kept, the file private (0600), and a key it already has is kept as it is. The same goes for the app's **Import previous server state**. A token the core would refuse (under 16 characters) or an address that is not an IP address and port is left out. The token is never printed: the report says `quic_auth_token: carried (redacted)`, and `--check` says what would be carried. A config.toml another tool manages is not written: the report gives the lines to add there. On a computer imported before this fix, running `rgn migrate --auto` again adds the missing keys (then `rgn server restart`). The previous config.toml is also found in `~/.config` when `XDG_CONFIG_HOME` points elsewhere.

## [0.1.43] - 2026-12-06

### New
- **Desktop app and core for macOS.** The macOS desktop app (`Regina.app` for Apple silicon, signed ad hoc and not notarized: right-click > Open the first time) and the core for macOS (Apple silicon and Intel) come with the release. On a Mac, `install.sh` installs the core like on Linux, and with `REGINA_INSTALL_APP=1` the app too, in `~/Applications`. The core runs fully on macOS: process names, folders and ports, and it starts on login as a launchd job. They were meant for 0.1.42, but its macOS build failed and nothing was attached for macOS (#121, #134).
- **Desktop: Go to... names each tab and shows its key.** A row in Go to... (Ctrl+K) now says what the sidebar says for that terminal (Claude Code, Git, Turborepo, or the name you gave the tab) and, in grey, what the agent is doing, instead of only the tab's number. Typing finds a tab by what it is doing too. Each of the first nine rows ends with the key that opens it while Go to... is open (Ctrl+1 to Ctrl+9 by default, Cmd on a Mac). The keys come from keys.json: a key you set for tab 2 in Settings > Keyboard is shown on the second row and now works there too, and a row without a key shows none. (#139)
- **Desktop: a theme for one tab, one space or one host.** Right-click a tab for **Theme for This Tab…**, **Theme for This Space…** or **Theme for This Host…**, or right-click a space in the sidebar for the last two. Host Settings has a **Theme** section too (on the phone as well). Each opens the Themes list in a picker with a filter: type to narrow it, arrows and Enter to pick, Escape to close. A tab's own theme wins over its space's, which wins over its host's, which wins over the theme in Settings > Themes. **Default** takes a choice away, and the tab then follows the one above it again. Changing a space's or a host's theme changes every tab under it that has no theme of its own. The choices are kept with the app on this computer. Settings > Themes got the same filter. (#140)
- **The whole app takes the theme's colours.** The theme picked in Settings > Themes now colours the whole app, not only the terminals: a light theme makes the app light and a dark one dark, and the sidebar, tab bar, Settings, menus and dialogs use the theme's own background, text and accent colours, adjusted where needed so text stays readable. A theme set for one tab, space or host changes only those terminals. (#141)
- **A background image for each theme.** Settings > Themes can put a picture behind the terminal text of every terminal in the theme shown: choose a PNG or JPEG (or type its path), then set its opacity and whether it fills, fits or stretches. A file that is not a picture or is too big (over 32 MB or 64 megapixels) is refused with the reason. The picture is prepared once and kept on the graphics card, so typing stays as fast as before. **Remove** takes it away. (#142)

### Changed
- **Desktop: Next Space and Previous Space go on to your other hosts.** They stopped at the spaces of the open terminal's host. They now follow the sidebar from top to bottom: after a host's last space, Next Space (Ctrl+Shift+PageDown, Cmd+Alt+] on a Mac) opens the next host's first space, and Previous Space (Ctrl+Shift+PageUp, Cmd+Alt+[) goes from a host's first space to the previous host's last one. After the very last space they start again at the first. A host that is not connected has no spaces and is passed over. Each space still opens on the tab you left it on, with the keyboard in its terminal. The command palette's entries do the same. (#138)

### Fixed
- **No more "needs you" when Claude Code is only idle.** With the Claude Code hooks installed, Claude Code's idle reminder ("Claude is waiting for your input", sent after about a minute without input even when nothing is asked, for example with only a suggestion in the prompt) raised a "needs you" notification for a session that was not waiting for anything. It is now ignored: the finished turn was already told. Permission prompts and Claude Code's questions still notify as before, and so now do the ones whose words do not say "permission": an MCP server's link dialog, a background agent that needs your input, a worker that asks for network access. (#136)
- **No "finished" notification for a turn you did not start.** An agent driven by a monitor or a timer (for example one that restarts a background watcher when it wakes and then says "no action needed") finished a turn every few minutes, and each one raised a "finished" notification with nothing for you to do. A finish is now told only when someone typed into that terminal since its previous finish: keys from the app or the desktop, `rgn send` or `rgn keys`, and a new agent's first task (not a note one agent sends another). If you type while the agent is busy with a turn of its own, that turn and the next are both told, since your prompt may wait behind the running one. A turn you started is still told when it ends, however long it ran or if you left right after typing it, and so are permission requests, questions, failures and long shell commands whoever started them. A turn the agent started on its own still shows in the sidebar. The core marks those turns in the terminal's `activity` (`unasked_turn`, and `unasked` on a hook's finish); with an older core every finish is told as before. (#137)
- **Desktop: the theme files show on the first visit to Themes.** On a fresh install the files the app writes to `themes/` (atom-one-dark, win98) could be missing from Settings > Themes until a restart: the folder was listed just before they were written, and that listing was kept. (#140)

## [0.1.42] - 2026-12-06

### New
- **Desktop app for Windows.** Each release now also carries the Windows desktop app: `regina-app-windows-x86_64-setup.exe`, a per-user installer (no admin) that installs the core too, or the portable `regina-app-windows-x86_64.zip`. In PowerShell, `install.ps1` with `REGINA_INSTALL_APP=1` also installs the app with a Start menu shortcut. It is tested on a real Windows before it is attached to the release. Unsigned: SmartScreen asks once (#121).
- **Typing in Claude Code and Codex feels local over QUIC.** Echo prediction now covers full-screen programs too: a key typed at the end of Claude Code's or Codex's prompt (or another full-screen program's input line) shows at once instead of after a round trip, as at a shell. It is checked against every finished frame the program draws and dropped at once when the program drew anything else, so wrong text never stays on screen. Enter, Tab, Escape, arrows, control keys and pastes still wait for the program, and so does the next key after them. With a 100 ms round trip, keys after the first two showed in 0 ms instead of 115 ms in the tests' replay of real Claude Code and Codex sessions. (#128)
- **Project icons in the sidebar.** A space now shows its project's own icon (its favicon or logo) instead of the coloured letter, and a terminal in a host's folder groups shows it too, unless an agent runs there: then the agent's logo stays. The icon is found where the files are, by the core on that machine (remote machines included), with prettymux's rules: the nearest folder with `.git`, `package.json`, `Cargo.toml`, `go.mod` and the like is the project, and `favicon.ico`, `favicon.png`, `favicon.svg`, `apple-touch-icon.png`, `icon.*` or `logo.*` in it or in `public/`, `assets/`, `static/`, `icons/`, `img/` win. It never reads outside the project, skips anything over 64 KiB and any SVG that could run or load something, and the sidebar never waits for it. A space without one, or a core older than this release, keeps its letter (new method `project.icon`, feature `project_icon`; installed apps and older cores are unaffected). (#129)

### Fixed
- **Claude Code and Codex come back after a reboot, not as a plain shell.** A kept terminal's OSC 7577 resume record (the `claude --resume <id>` or `codex resume <id>` that `scripts/agent-resume` reports) and the terminal's resume token were kept in memory only. After a reboot, or a core restart followed by a reboot, kept terminals came back as plain shells. Both are now saved with the terminal in `terminals.json`, so the next core starts the recorded command in its folder. A program that keeps running through `rgn server restart` can report again with its token. A record from the previous server's state (`rgn migrate --auto`) is read too. (#126)
- **An agent you quit is not brought back.** When the agent that reported a record has exited and its terminal still prints output 2 s later (its shell prompt, what you type), the record is forgotten, so a later reboot gives that terminal a shell. A shutdown that ends the agent just before the rest keeps it. (#126)
- **A resume into a folder that is gone starts a shell.** If the recorded folder no longer exists (a reboot clears `/tmp`), the kept terminal gets a shell in its own folder instead of retrying a start that cannot work. (#126)
- **Phone: a new Android build keeps your paired hosts.** Every APK was signed with a signing key made afresh for that build, so Android refused to install it as an update of the one on the phone: the only way in was to uninstall the app first, and the uninstall deleted the paired hosts. APKs are now signed with one key kept on the build machine, and each build gets a newer version number, so a new build installs over the last and the hosts you paired stay paired. A plain restart of the app already kept them: they are written to the app's own storage, the token and certificate pin to the Android Keystore-encrypted store (the iOS Keychain on an iPhone). A phone with a build signed the old way needs one last uninstall. (#130)
- **`rgn migrate` removes the app's stale "This computer".** After a migration the app could keep a "This computer" host on the previous core's old socket, unreachable, in place of the new core. `rgn migrate` (and `--auto`, and the app's import button) now removes that one host from the app's host list when no core answers on that socket and it is not the new socket. Remote hosts and every other entry stay as they were. Running `rgn migrate --auto` again after an import also removes it. Quit the app first: a running app writes its own list back. (#125)
- **Desktop: Backspace and Enter work after a click in the sidebar.** A click on a space row or a tab left the keyboard on that row. Letters still reached the terminal, but Backspace did nothing and Enter opened the space's first tab instead of submitting the line. Every key that is not a shortcut now goes to the terminal, which takes the keyboard back. (#127)
- **Desktop: Tab goes to the terminal.** Tab and Shift+Tab reach the program (Claude Code accepts a suggestion with Tab, a shell completes) also when the keyboard is on a space row, a tab or the terminal's canvas, instead of moving the keyboard to the next item in the sidebar. Ctrl+Tab still switches tabs, and Tab still moves between fields where no terminal is open. (#131)
- **Desktop: each space reopens on the tab you left it on.** Switching to another space and back (a click on the space, Go to... by number, Next/Previous Space) opened the space's first tab. It now opens the tab that space showed last, kept with the app's state across restarts. If that tab was closed meanwhile, it opens the one shown most recently among those left, else the first. (#132)
- **Desktop: Enter after Ctrl+Tab no longer jumps back to the first tab.** With the keyboard still on a space row, Enter followed the row's link to the space's first tab. The row now leads to the tab the space shows. (#132)

## [0.1.41] - 2026-12-06

### New
- **Notifications that say what happened.** A finished agent's notification now says who finished what (`regina finished: Fix README typo`, `Claude Code in regina needs you`) with the agent's own words as the body, instead of "<session> is done". The core reads them only from standard signals programs already send: kitty notifications (OSC 99), OSC 9, OSC 777, window titles, progress (OSC 9;4), shell command marks (OSC 133), program status (OSC 7501) and optional agent hooks (`rgn agent notify`, see `docs/agent-notify.md` for Claude Code and Codex). It never reads the screen (#119).
- **Only when it matters, never a flood.** Notifications go out for a finished turn, a question (permission or input), an error and a shell command that ran 30 s or more, plus anything the sender marks critical. Titles, spinners and progress never notify, nor does the terminal you are looking at. Each terminal gets one notification per 5 s (a burst merges into the most important), at most six a minute in all and three for one terminal, so a noisy program cannot hide another agent's question (#119).
- **Turn a kind off for one agent.** Clicking a notification opens its terminal and offers, once, to stop that kind of notification from that agent only. Settings › General has a switch per kind, Show Message Text, and the agents you turned off, each with **Re-enable** (#119).
- **The sidebar shows what each terminal is doing.** An agent row's second line is what it works on, what it waits for or what it finished, with the space and host under it (#119).

### Changed
- **Less CPU for spinning titles.** Title and activity updates of one terminal go out at most four times a second (the newest always follows): a spinner that sent thousands of title events a second now sends about four (#119).

### Fixed
- **A removed port forward stops listening.** After `rgn forward rm` (or `forward.rm`) a forward could keep accepting connections. It now stops listening before the command returns (#119).

## [0.1.40] - 2026-12-05

### Read this first (one time)
- **New names and folders.** The core is now one program, `regina-core`, with the `rgn` command beside it. It keeps its state in `~/.local/state/regina-core` and its config in `~/.config/regina-core`, and reads `REGINA_*` environment variables. Your previous server's state directory is left where it was, and the programs running in it keep running.
- **Bring your old state over once.** A fresh 0.1.40 starts empty. Run `rgn migrate --auto` (or `rgn migrate --auto --check` to see what it would do first), or press **Import previous server state** in the app. Your terminals, spaces and tabs, machines, identity and certificate come along, so paired phones keep working without pairing again. See "Upgrading from 0.1.39 or earlier" in the README.

### New
- **A new server, written from scratch.** The core, its holders and the `rgn` command line are a clean rewrite that speaks the same protocol as 0.1.39, so the apps, phones and other machines keep working with it. It starts faster and uses less memory with many terminals open.
- **Install the core with one command, and `rgn update`.** Each release now publishes `install.sh` (`curl -fsSL https://github.com/patcito/regina/releases/latest/download/install.sh | sh`, installs `regina-core` and `rgn` into `~/.local/bin` without sudo, checked against the release's checksums), `install.ps1` and `regina-core.json`, the manifest `rgn update` and the app's "a newer core exists" notice read. Windows and macOS builds of the core are not in this release yet: `install.ps1` says so and changes nothing.
- **Phone: agents by status, Go to..., a real tab bar, find.** Home can list your agents as Blocked, Working, Done and Idle, with what a blocked one waits for, and an amber row names the session that needs you. The terminal gets the desktop's Go to... sheet and the desktop's tab strip (logo, title, status, close), sized for a finger (#111, #114).
- **Import your previous server's state in one step.** 0.1.40 keeps its state in new folders and starts empty. `rgn migrate --auto` finds your previous server's state directory and imports it: its running programs are handed over and keep running with their screens, and its terminals, the apps' spaces and tabs, machines, identity, certificate and config come along, so paired phones keep working. The apps show an **Import previous server state** button when the core finds one, and `rgn server status` mentions it. `rgn migrate --from <dir>` still names a directory. Machines added with `--via` and the saved restart environment are not imported, and every file must be yours and not writable by others.
- **Machines still on 0.1.39 stay reachable.** When a machine has no `regina-core`, the core and the apps fall back to its `rgn`.
- **An import that fails says so.** If importing the previous server's state fails, `rgn server status` shows why (`import_error`) and the apps show the reason with a **Try the import again** button, instead of looking as if it worked. Pressing the button twice starts one import, and a folder that would fail is checked before any core is stopped. While an import replaces a session's state no terminal starts there, and a program the imported state does not know about is left running, never killed. `rgn migrate --auto` asks for `--force` when the session's own identity may already be in use (paired devices pin its certificate, or other cores know it).
- **A child on a 0.1.39 machine tells its parent here when it finished.** The note a 0.1.39 machine sends is read and typed in as 0.1.40's own `<regina from="machine/tN">finished: …</regina>` line (only that: the program's last lines from the other machine are not typed), and work started on a 0.1.39 machine is linked to the terminal that started it.

### Changed
- **Wrong tokens from one network no longer lock out the right one.** A source that presents 10 wrong tokens within a minute (an IPv4 address, or an IPv6 /64) gets one token check a second for 5 minutes instead of being refused: a device with the right token behind the same address still gets in, and its other connections are refused as busy before the handshake, which the apps retry with backoff (they no longer stop as if their own token were refused). Wrong tokens from any number of addresses can no longer fill the core's memory of them and keep new clients out. Under load, a QUIC client first proves its address (a Retry) before it counts against it.
- **Third-party notices ship with the core.** The `regina-core` tarball and the Arch packages carry `THIRD-PARTY-NOTICES` beside `LICENSE`: libghostty-vt and the libraries inside it, musl, Lua, the Rust standard library and every Rust crate built into `regina-core`.
- **Hardened against floods and hostile input.** Connections that have not shown a valid token are capped per address and in total, and a flood of idle handshakes can no longer keep a real client out or fill the core's memory. Oversized or malformed input (huge terminal sizes, endless lines, odd colours, a FIFO or device opened as a file) is bounded or refused instead of stalling or stopping the core. The core's and holders' sockets are private to your user, another machine can only reach the work it started here, and `rgn update` downloads over https only.

### Fixed
- **A restart no longer loses the last output.** On `rgn server restart` the core takes each terminal's last output before it saves the screens, so nothing printed in that moment is lost.
- **Phone: a host no longer sits in "Connecting..." for ever.** Every dial is bounded and retried with its reason shown, a dial that does not move for 60 s starts again, and pairing the same code or host twice pairs once and keeps its connection (#112, #113).

## [0.1.39] - 2026-12-04

### New
- **Tab strip on the desktop terminal.** The terminal header is gone. The strip at the top has a search button, one tab per terminal with the program's logo, its title and its status (a spinner while it works, an amber dot when it needs you, a blue dot when it finished), a close button on the open tab, and `+`. Many tabs shrink and then scroll, and the open tab is kept in view. The host line moved to the tab's hover card (#109).
- **Go to... dialog.** `Ctrl+K`, the strip's search button or the sidebar's head opens a "Go to..." dialog listing every host's spaces and tabs, the active host first. Type to filter by space, host, tab, folder, title or agent, move with the arrow keys, open with Enter or a click, pick with `Alt+1..9` and close with Esc. It replaces the 0.1.38 switcher popover (#109).

### Changed
- **One Claude Code icon.** Claude Code shows the orange creature everywhere: the phone's session list, pane title bars, the switcher, the tab strip, the sidebar and the Agents panel. The white starburst is gone (#107).

### Fixed
- **A Super or Compose key press no longer holds a modifier in the desktop terminal (Linux).** After one Super tap, every later key in that terminal was sent as a Super chord: Backspace deleted the whole line in Claude Code, letters such as k and c did not print, and Enter on a permission prompt did nothing. A Compose key on Right Alt latched Alt the same way. A modifier's own key press from the page now latches nothing (#108).

## [0.1.38] - 2026-12-04

### New
- **Live terminal status in the desktop sidebar.** Sessions are grouped as Blocked, Working, Done and Idle. A blocked session shows what it is waiting for (a permission, an answer or a login) with the prompt itself, and a working one shows its current activity and how long it has been running.
- **Keyboard machine and session switcher.** `Ctrl+K` (`⌘K` on macOS) opens a switcher at the top left of the desktop app. Type to filter hosts, spaces and sessions, move with the arrow keys, open with Enter and close with Esc. Each entry shows its `Alt+1..9` (`⌘1..9`) shortcut, and the footer creates a new session or adds a remote host.

### Fixed
- **Terminals stay exact after more output than the raw ring holds.** A busy terminal that printed past its 4 MiB ring lost its alternate screen, modes and first rows on reattach, and cursor position queries were answered `1;1`. The core now builds the live screen before the ring would drop anything and answers those queries from it (#101).
- **Cursor and device queries are answered in order.** `CSI 6n` and `CSI c` sent together get their replies in the order they were asked, crash recovery no longer replays old cursor queries to new viewers, and each terminal's QUIC stream queue is bounded so one stalled terminal cannot hold up the others (#103).
- **Typing in the desktop terminal after switching tabs.** Returning to a tab, or a late blur, could leave keystrokes dropped until you clicked the terminal (#104).

## [0.1.37] - 2026-12-03

### Changed
- **Faster terminal output and attach on the core.** Each terminal keeps its raw output in a bounded ring (4 MiB by default, `raw_ring_mb`) and attaches, reconnects and slow viewers replay from it. The server only builds a screen when something reads it.
- **One busy terminal no longer holds up the others over QUIC.** Each terminal gets its own stream, and the focused one goes first. Older peers keep working on the shared stream.
- **Slow links are detected on TCP-TLS and SSH too.** A round-trip probe on the control channel turns on background pacing when the link is slow, as QUIC already did.

### Fixed
- **Shifted keys in vi and vim with the Kitty keyboard protocol.** Typing `:` sent `;`, so `:q` did not work. Shifted Alt chords such as Alt+`:` now send the shifted character too.

## [0.1.36] - 2026-12-03

### New
- **Desktop shortcut editor** in Settings > Keyboard. An existing keys.json is read as it is.

### Fixed
- **A desktop terminal opens at once**: warm attaches, attach at the last canvas size, no blank reused canvas.
- **Keys land in the terminal** after a sidebar click, and chords redraw at once and reach new terminals.
- **Typed keys echo at once** on hosts without echo prediction.
- **Remote spaces are no longer duplicated**, and the 0.1.27 fonts and turning spinner are back.

## [0.1.35] - 2026-12-02

### Fixed
- **Typing in a desktop terminal.** The space bar, every Ctrl and Alt chord (Ctrl+W, Ctrl+A and the rest) now reach the program, and the terminal takes focus after you click a session in the sidebar.
- **Right-click and the Menu key on Linux** now open the menu (a patch to the Exact toolkit).

### Changed
- **The desktop sidebar looks like 0.1.27 again**: spaces under their machines, the Agents panel and the old program logos. Worktrees show in it, branch notes are kept, and you can drag the sidebar edge to resize it.
- **Phone**: send a photo or file to the terminal, paste an image, download a file from the terminal's machine, ligatures in Settings > Terminal, and spaces, tabs and machines on the phone (tab bar, space menu, New Space, Machines page).

## [0.1.34] - 2026-12-02

### New
- **Programming ligatures** (`font_ligatures` in `settings.json`, or Settings > Terminal > Ligatures; off by default as before). `=>`, `->`, `!=`, `>=`, `===`, `</>` and the rest of JetBrains Mono's draw as one glyph, except under the cursor and across a selection edge or a colour change.
- **A system tray icon on Linux.** The Regina logo in the panel's tray with a dot while sessions are blocked, and a menu with New Session, the sessions waiting for you, Settings and Quit. `tray` in `settings.json` (on by default). It needs a desktop with a tray (KDE, or GNOME with the AppIndicator extension). Showing and hiding the window from the tray, and closing to the tray, are not possible yet.
- **Tab overview** (Ctrl+Shift+A) and a preview of a tab when you hover it.
- **Spaces on a machine.** A space can live on a machine your host reaches over ssh, in that machine's own document.
- **Settle and unsettle a tab, drag a tab to reorder it, and agent keys** (next, previous, select) on the desktop.
- **Paste an image or files into a terminal, drop files on it, and `terminal.download`.**
- **A control socket and the `regina-app` command line**: `do`, `ls`, `commands`, `status` and `check`.
- **Layout files** and every `layout.*` command.
- **Font family, theme files, a light and dark theme pair, and the window size remembered** between runs.

## [0.1.33] - 2026-12-02

### Fixed
- fix: terminals draw in a real window, logo shows, desktop settings window with Close/Escape

## [0.1.32] - 2026-12-01

### New
- **Pane splits, focus, swap, zoom and resize** on the desktop app.
- **Terminal find, selection settings, links, a context menu and pane titles**, with rename.
- **Floating windows**, `pane.move` and swap by target on the desktop.
- **Attention sounds, a Linux desktop notification and the app badge.** A blocked or finished session plays a sound (the old app's, or a file named in `settings.json`), shows a notification on Linux too, and counts on the badge where the system has one.
- **This computer's core.** A desktop with `regina-core` installed starts it and lists it as "This computer" on its own. With none, the empty state offers to install it, and Settings > General can start and update it.
- **Machines.** Settings > Machines lists, adds, renames and removes the machines a host reaches over ssh.
- **Update notice.** A newer release is announced in the app, with the command to run. Nothing is installed by the app.
- **Scroll speed and a draggable scroll thumb.** `terminal_scroll_speed` in `settings.json`. An `editor` setting opens `file:line` links at their line.

## [0.1.31] - 2026-12-01

### New
- **Regina for macOS.** The Exact desktop app now has a macOS host.
- **First run imports your old desktop app.** Machines and settings from the previous desktop app are brought over on their own.
- **Settings and keys in files.** `settings.json` and `keys.json` configure the app, and there is a command palette.
- **Spaces and tabs.** The desktop app shows the host's spaces and tabs, as in 0.1.27.
- **Local host and ssh machines.** The app talks to the local core over its unix socket and reaches ssh machines with no configuration.

### Changed
- The Regina logo is in the header, and button text is centred. Empty states of the desktop split are centred.
- The old GPUI desktop app source is removed. The Exact app is the desktop app.
