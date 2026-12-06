<p align="center">
  <img src="assets/regina-logo.png" alt="Regina logo" width="180" />
</p>

# Regina

**Open-source** — a native GPU-accelerated terminal workspace manager with **QUIC/UDP transport** and **local echo prediction** built for high-latency remote servers (such as Tailscale / Headscale links across continents).

## What Regina Adds

- **QUIC/UDP transport (`server/crates/regina-core/src/direct.rs`)**:
  - Built on `quinn` + `rustls` (Ed25519 self-signed cert persisted in the daemon state dir with SHA-256 fingerprint pinning — no CA needed over Tailscale).
  - Requires explicit client authentication (`quic_auth_token`, minimum 16 characters, constant-time verified in a pre-RPC auth preamble on stream 0) before binding `quic_listen` or `tcp_listen` and before any RPC, input, or datagram is dispatched.
  - Tuned for Tailscale / WireGuard (`initial_mtu = 1200`, `min_mtu = 1200`, no PMTU blackholing, 5s keepalive, 30s idle timeout).
  - Direct QUIC clients can opt into ordered keystrokes across stream 0 and datagrams from sequence 1. The framed hello must confirm the offer. The default stream mode accepts increasing legacy offsets and gaps and supports relay attachments. See the [compatibility contract](docs/rewrite/COMPAT.md) (W9, D6).
  - A sequenced handoff that fails while the holder is lost for good closes the affected viewer; during a holder relink the input is parked and the ACK watermark never covers it (mixed mode keeps it for the retry, stream mode lets later keys through). A reconnecting relay keeps up to 4 KiB of whole unsent input frames. Overflow ends the attachment and discards the buffer. Input already sent on a lost line is never replayed automatically.
  - Includes a pinned-TLS direct TCP transport (`tcp_listen`, the same Ed25519 certificate pinning and mandatory `quic_auth_token` auth) for networks that block UDP.
- **Local echo prediction for remote terminals (`shared/echo-predict`, used by the Exact apps)**, mosh style, on by default (`"echo_prediction": false` in the app's `settings.json` turns it off):
  - In a proven run, Regina draws the effect of a key as plain text (set `"echo_prediction_underline": true` in settings.json to underline it until confirmed) and moves the cursor immediately. It runs every incoming byte through a one-row model of the input line, checks the authoritative grid whenever the model settles, and drops predictions on any mismatch. Predicted keys live in a display overlay.
  - Predicted keys: printable characters, and the line-editing keys of readline's emacs mode (bash's default): Backspace and Ctrl+H, Delete and Ctrl+D (not on an empty line), Ctrl+W, Ctrl+U, Ctrl+K, Ctrl+T, Left / Right / Ctrl+B / Ctrl+F, Home / End / Ctrl+A / Ctrl+E, Alt+B / Alt+F, Alt+D and Alt+Backspace, also over text already on the line, and Enter at the end of a line (the cursor moves to the next row, the screen scrolls up one row on the last row; command output is never predicted). In the kernel's own cooked mode (`cat`, `read`) only characters, Backspace, Ctrl+W and Ctrl+U. A key that does nothing at that point (Backspace at the line's start) is expected to ring the bell or print nothing. When the start of the line is not known (prediction resumed in the middle of a line), keys that reach the start of the modelled part (Backspace, Ctrl+W, Ctrl+U, Home, Left, Alt+B, ...) are sent as usual. vi mode or another line editor answers differently: the first unexpected byte hides the prediction and it is dropped.
  - History: Up / Ctrl+P and Down / Ctrl+N recall the lines this terminal saw typed, echoed and submitted since it attached (the newest entries of the shell's history), as readline holds them, including edits made to a recalled entry (until that entry is submitted, which restores it, as readline does). Older entries come from the shell's history file, which the client does not read: Up past the known entries is sent as usual. A line whose text is not known (a password that was never echoed, a paste, an unmodelled key on a recalled entry, a line typed ahead of a predicted Enter), a line bash may record differently (a leading space for `HISTCONTROL=ignorespace`, a history expansion such as `!!` or `^a^b`) or any rollback drops what was learned, so a recall is never guessed. Lines typed to a program in cooked mode (`cat`, `read`) are not the shell's and are not recorded. Secrets never enter it: only echoed lines are recorded.
  - Tab: filename completion of the last word of a simple command in bash, from a listing of the word's directory that the app fetches from the remote core ahead of the Tab (`terminal.complete`, which lists only while a shell is in the foreground, relative to its working directory, and names that shell). The listing is asked for only once something typed on the line has echoed. One match inserts its rest and `/` or a space, several insert their common prefix after the bell, none is a bell. Other shells (zsh, fish, ksh, dash complete differently), the command word, words with quotes, `$`, `~`, `@`, globs, redirections, pipes or assignments, names that readline would escape (or that are not UTF-8), symbolic links and directories with more than 512 matching entries are not predicted. A command whose Tab the shell answers differently (bash-completion's programmable completion, for example `git`) is rolled back and not predicted again in that terminal. Listings are dropped on Enter, and an answer that arrives after Enter is ignored. Cores that do not advertise `terminal_complete` (0.1.19 and older) are never asked; a relay to one is not asked again on that attachment after it refuses.
  - Not predicted, sent as usual: Tab in any other case, Ctrl+R, Ctrl+Y and other yanks, Ctrl+C, Ctrl+L, Ctrl+Z, Escape sequences other than the ones above, anything typed after a predicted Enter until its newline arrives, and in a full-screen program everything but the keys below. History from before the attach needs the shell's history from the remote side and is planned as separate work, and so is an "Enter cache" for read-only commands.
  - First key of a line: when a line typed at a prompt was echoed where predicted and submitted, its prompt is remembered with the termios mode. At a row that starts with a remembered prompt the first key shows at once (and the line's text after the prompt is known, so erasing works there too). Typing keys that are never echoed (a password at sudo's prompt, a masked prompt, also when given up with Ctrl+C), a line submitted after a predicted Enter before its echo, a line running `stty`, a canonical no-echo sample, a first key or Enter that was not echoed as predicted, a lost line, or a new attachment forget every remembered prompt. Until something on such a line has echoed, its keys are dropped once their echo is later than twice the slowest of the last 8 echoes plus 150 ms (at least 300 ms, at most 2 s): a program that prints a remembered prompt in the same mode and reads silently (`read -s -n1`, bash after `stty -echo`) can still show the keys typed within that time.
  - The core supplies termios samples (`PTY_STATE` with `ECHO` and `ICANON`) and an input ACK watermark (`INPUT_SEQ` and `ack_seq`). Regina waits for a positive ACK, a reported mode that allows prediction, and a matching visible key whose sequence is covered by the ACK. Cores without `regina_echo` (0.1.19 and older) keep legacy DATA input and authoritative echo.
  - Full-screen programs (an alternate screen, mouse tracking, Kitty keyboard mode or a hidden cursor, as Claude Code and Codex use at their prompts, or an editor in insert mode): their input line is predicted from the screen rather than from the bytes of the echo, since they redraw it with absolute cursor moves, inside synchronized output, around a caret of their own. Printable characters and Backspace at the caret are drawn at once when the rest of the caret's row is blank (a placeholder or suggestion there, and the key waits for its echo), in raw mode only, under the same epoch proof, ACK watermark and timeouts. Every finished frame (outside synchronized output) is checked: the row left of the typed text must be unchanged and the typed text must read as one of the predicted states, or everything predicted is dropped at once. Enter, Tab, Escape, arrows, control keys and pastes end the run, so the next key waits for an echo again (a key that is a command to the program, as in vim's normal mode or a menu, is never shown), and so does a key typed after erasing back to where the run began (`?` at an empty prompt opens Claude Code's and Codex's shortcuts). A frame that leaves the input row as it was confirms nothing. A program that hides its cursor and draws an inverse cell as its caret (Claude Code) gets the predicted caret drawn the same way; one that hides its cursor and draws no such caret is not drawn early. Measured in the tests with the recorded Claude Code and Codex prompts, a key every 150 ms over a 100 ms round trip: 115 ms from key to display without prediction, 0 ms with it after the first two keys.
  - Known canonical no-echo mode, scrollback, IME composition, a synchronized redraw in progress, resizes, the last column, and unmodelled redraws fall back to remote echo. Control keys and pastes clear the run. An unechoed prediction expires 2 s after sending or 500 ms after its ACK, whichever is earlier.
  - Bash readline, zsh and fish can echo from the application while both termios bits are off. The same mode can also hide or mask passwords. A program can stop echoing after a proven key, and a canonical PTY can turn echo off before its next sample arrives. Either transition can expose subsequent input in the overlay. Set `echo_prediction` to `false` before attaching to a terminal where strict password privacy is required.
- **Focus-aware priority & network-aware throttling (`server/crates/regina-core/src/conn.rs`)**:
  - Focused terminals always drain before background streams; under degraded network conditions (sampled live from `quinn` RTT/loss stats), background streams are paced at 250 ms intervals with an explicit writer deadline timer while the focused terminal stays 100% unthrottled.
  - Window-active state is factored into `wire::FOCUS` from the desktop app, and relayed focus state is restored automatically after remote reattachment.
- **One-loop PTY holder (`server/crates/regina-holder`)**:
  - Programs live in a small holder process (one `poll` loop over every PTY and the core's socket, a 1 MiB output tail per terminal), so they survive core restarts, updates and crashes.
- **Opt-in OSC 7577 resume ruleset (`server/crates/regina-core/src/{config.rs,keep.rs,resume.rs}`)**:
  - Configurable `[[resume_rules]]` in `config.toml` matching `program`, `path`, `cwd_prefix`, and `args_contains` (preserving the last foreground argv on terminal loss). First matching rule wins; unmatched authenticated OSC 7577 records retain legacy allow behavior unless you append a final `{ allow = false }` catch-all rule.
  - Claude Code and Codex resume on their session after a lost terminal through `scripts/agent-resume` (a SessionStart and UserPromptSubmit hook that sends OSC 7577 with `claude --resume <id>` or `codex resume <id>`, keeping only known flags). The record and the terminal's token are saved in `terminals.json`, so they survive a core restart and a reboot. See [scripts/agent-resume/README.md](scripts/agent-resume/README.md).
- **Waiting for a command in a shell that stays open ([docs/agent-notify.md](docs/agent-notify.md#waiting-for-a-command-in-another-pane))**:
  - `rgn run --in t3 -- make test` types the command into another terminal's interactive shell and exits with that command's `$?`; `--bg` prints a run id (`t3#4`) and `rgn wait t3#4 --exit-code` waits for it later. `rgn wait t3 --command` waits for whatever runs there now. The result has `exit_code` (128+n after a signal), `duration_ms` and `finished`.
  - It reads the shell's OSC 133 command marks (`terminal.command`, `terminal.wait {until: "command"}`, feature `wait_command`). Load them with `eval "$(rgn shell-integration bash)"` (also `zsh`, `fish`; the snippets are in `scripts/shell-integration/`). Without them the call says so with that hint.
- **Port forwards that come back (`server/crates/regina-core/src/machines/forward.rs`)**:
  - `rgn forward add --on box 5173` is saved (`forwards.json`, 0600, in the core's private state folder) and listens again on the same local port after a core restart, an update or a reboot; `--no-persist` keeps one only until the core stops. Forwards listen on loopback only.
  - The local listener does not depend on the link: after a Wi-Fi switch the line redials and new connections work again on their own (connections open during the switch end). `rgn forward ls` shows each one as `active`, `waiting` (link down) or `failed` with the reason (its port is taken here; retried until it is free).
- **Agents follow the light or dark theme ([docs/agent-theme.md](docs/agent-theme.md))**:
  - The core answers a program's colour questions (OSC 10/11/12, `CSI ?996n`) from the colours the app draws that terminal in (its tab's, space's or host's theme, else the app's), and tells programs that turned on mode 2031 when they change (`CSI ?997;1n` dark, `;2n` light). With several viewers, the most recently active one's colours count.
  - `agent.theme` (feature `agent_theme`) sets one theme key per installed agent on the core's machine and can put it back: Claude Code `theme: auto`, opencode `theme.mode: system`, Antigravity `colorScheme: adaptive`, Grok's light or dark theme; Codex needs nothing. Only the user's own files, only that key, values the user chose are left alone. The apps ask each host's core from Settings > Themes > Agents (on unless turned off; off puts the values back).

- **Telegram bridge ([docs/telegram-bridge.md](docs/telegram-bridge.md))**:
  - A tab linked to a Telegram chat sends its agent's words (and, optionally, its screen's new lines) there, and types the messages of the Telegram users you allowed into it. The core of the machine where the agent runs does the Telegram traffic (Bot API over HTTPS) and keeps the bot tokens in a 0600 file that no answer shows; secrets are redacted before anything is sent. `telegram = false` in `config.toml` turns it off for good.

## Repository Layout

- `server/` — the Regina server: `regina-core` (the core, its holders and the `rgn` command line), see [docs/rewrite/ARCH.md](docs/rewrite/ARCH.md).
- `mobile/` — the Exact app: the Regina desktop app (Linux, macOS, Windows) and the Android and iOS apps are one code base, see [mobile/README.md](mobile/README.md).
- `shared/` — code the apps share: `regina-echo` (`shared/echo-predict`, local echo prediction), `regina-wire` (the direct-connection wire format the app client speaks), the libghostty-vt bindings (`ghostty-sys`, raw, used by the server; `ghostty-vt`, safe, used by the apps) and the pinned Ghostty checkout they all build from (`shared/vendor/ghostty`).
- `assets/icons/` — the logo's source SVG; `scripts/gen-icons.sh` regenerates the app icons from it, see its [README](assets/icons/README.md). On Linux the app installs as `regina.desktop` with the `regina` icon.

## Quick Start (Tailscale / Headscale)

### 1. Remote server (`server/`)
On the **remote server**, add `quic_listen` and a shared secret `quic_auth_token` (minimum 16 characters, file mode `0600`) to `~/.config/regina-core/config.toml` (for example, bound to your Tailscale IP):
```toml
quic_listen = "100.64.x.x:4433"
quic_auth_token = "replace-with-a-random-32-byte-secret"
```
On the **dial-only client machine**, configure the matching `quic_auth_token` in `~/.config/regina-core/config.toml` (no `quic_listen` is required on a dial-only client).

Start the server (`regina-core` built from `server/`, or `rgn server start`). On first start it generates an Ed25519 certificate in its state directory and advertises `quic_addr` and `quic_cert_sha256` during `hello` (or pass `--quic-addr` and `--quic-cert-sha256` when adding the machine). Run `rgn machine ls --json` to inspect the configured `quic_addr` and `quic_cert_sha256` profile fields; note that if QUIC dialing fails, the supervisor falls back to SSH automatically, so verify live UDP/QUIC traffic (e.g. `ss -u` / firewall counters on your `quic_listen` port) if you need to confirm a live QUIC session rather than SSH fallback.

### Upgrading from 0.1.39 or earlier (one time)
0.1.40 keeps its state in new folders (`~/.local/state/regina-core`, `~/.config/regina-core`), so it starts empty. Your previous server's state directory is still there, and your programs in it keep running. Import it once:
```bash
rgn migrate --auto          # finds your previous server's state directory and imports it
rgn migrate --auto --check  # only says what it would import
rgn migrate --from <dir>    # or name the directory yourself
```
The previous core hands its programs over (they keep running, with their screens), and its terminals, the apps' spaces and tabs, its machines, its identity, its certificate and its `config.toml` move to the new core, so paired phones keep working without pairing again. The previous `config.toml` (in `~/.config/<previous folder>/`, or under `$XDG_CONFIG_HOME`) is copied when this computer has none yet; when it has one, only the direct listener's keys it lacks are added to it (`quic_listen`, `quic_auth_token`, `tcp_listen`, `quic_clients`): its own lines, comments and values are kept, and the file is made private (`0600`). The token is never printed (`quic_auth_token: carried (redacted)`), a token shorter than 16 characters is left out, and a `config.toml` another tool manages (a symlink, a `# managed by` comment, read-only) is left alone: the report gives the lines to add there. Imported before this was done? Run `rgn migrate --auto` again: it adds the missing keys, then `rgn server restart`. Machines added with `--via` are not imported (their command line would run here): add them again with `rgn machine add --via`. The apps also offer it: when the core finds your previous server's state, the home screen shows **Import previous server state**, and `rgn server status` says so too. Every file is checked first: it must be yours, not writable by others, and not a symlink.

### Pairing a phone
On the server, run `rgn pair`: it prints a QR code and a `regina://pair` link for the app to scan. The link holds the core's `quic_auth_token`, so treat it like a password.

`rgn pair` needs a direct listener (`quic_listen` and `quic_auth_token` in `config.toml`, see above). When none is bound it offers to set one up, and asks first:
```bash
rgn pair                                   # at a terminal: explains what it will do, then asks y/N
rgn pair --setup                           # scripts: no question (--yes does the same)
rgn pair --setup --listen 100.64.1.2:4433  # a given address (required for anything not on Tailscale)
rgn pair --dry-run                         # only says what it would change
```
The setup picks this computer's Tailscale address (`100.64.0.0/10` on the `tailscale0` interface, never a carrier-grade NAT address on `eth0` or `wlan0`; with several it asks which) and port 4433 (or the next free one), adds `quic_listen` and a new random 32-byte `quic_auth_token` to `config.toml` (`$XDG_CONFIG_HOME/regina-core/config.toml`, else `~/.config/regina-core/config.toml`) with mode `0600`, keeping every other line, restarts the core (programs keep running), waits for the listener and prints the link. It never binds `0.0.0.0` or a public address unless you name it with `--listen`, never overwrites a value the file has, and never shows the token outside the link. If another tool manages `config.toml` (agent-infra, a symlink, a `# managed by` comment, a read-only file), it writes nothing and prints the lines to add there. Without a terminal and without `--setup`, a missing listener stays an error (exit 5) whose hint says where `config.toml` is.

### 2. Building from source
Requires Rust (see `rust-toolchain.toml`) and Zig 0.16 for `libghostty-vt`:
```bash
# Server and CLI
git submodule update --init --depth 1 shared/vendor/ghostty
cargo build --release --manifest-path server/Cargo.toml -p regina
cargo test --manifest-path server/Cargo.toml
# The app's crates (mobile/crates/*): clippy -D warnings and tests. They are
# checked on the maintainers' build machine, not in GitHub Actions.
scripts/check-mobile.sh
```
GitHub Actions runs the server's Linux checks on pull requests (`server.yml`), and
builds the Windows and macOS apps and the macOS core only when a release is
published (`desktop-builds.yml`, see [docs/rewrite/PORTING.md](docs/rewrite/PORTING.md)).

The desktop app is the Exact app in `mobile/`; build and package it as described in [mobile/README.md](mobile/README.md) (`scripts/mobile/package-linux` for the Linux tarball).

## Credits

Terminal emulation is Ghostty's `libghostty-vt` (MIT); all credit for it belongs to the Ghostty authors.

## License

Apache-2.0. See [LICENSE](LICENSE).
