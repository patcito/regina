# Regina server: compatibility contract (COMPAT)

Status: phase 1 of the clean-room rewrite. Describes the observable behaviour of
the legacy server, release 0.1.39 of this server, as read from
its sources and observed by running it. It is the only input the phase 2
implementer gets besides `ARCH.md`, `fixtures/` and the conformance suite.

## 0. How to read this

- **MUST**: an app, a script, a program inside a terminal, an older core on the
  other end of a line, an installed system or existing on-disk state depends on
  it. Change it only with a new protocol generation.
- **SHOULD**: observable and relied on loosely (logs people grep, tunables tests
  set). Keep unless there is a reason.
- **MAY**: internal. Free to change or drop.
- **[Q-n]**: depends on an open question for Pat (section 17).
- **[T: name]**: the conformance test that checks it (`conformance/tests/*.rs`).
- Integers on the wire are little-endian. "KiB" and "MiB" are 1024-based.
  JSON object key order is never significant (the legacy server emits keys
  sorted; clients must not care).
- Normative attachments:
  - `fixtures/openrpc.json`: the whole request/response API as OpenRPC (every
    method, param, result and error type). It is what `rpc.discover` returns
    and is the authority for field names and types. The API only grows (A12).
  - `fixtures/wire/*.json`: golden reply shapes (keys and JSON types, plus a
    normalized example). `*.hex`: exact frame bytes.
  - `fixtures/state/`: a state directory written by the legacy server (S11).
- Run the suite: `docs/rewrite/conformance/run.sh /path/to/new/binary`.
  It passes against the legacy binary (70 tests, plus an opt-in perf baseline).

Legend of names used below: `<state>` is the session state directory (P2),
`<session>` the session name (P1), `tN` a terminal id (T1).

---

## 1. Binary and versions (B)

| # | Rule | Level |
|---|---|---|
| B1 | One executable, `regina-core` (`regina-core.exe` on Windows). Installs put links `rgn` beside it (symlinks on Unix; on Windows a copy `rgn.exe`, which `rgn update` and the setup refresh with it, or `.cmd` shims). Other cores, the apps and the SSH dial line look for **`regina-core`** by that name. | MUST |
| B2 | `-V` / `--version` prints exactly one line `rgn <version>\n` on stdout, exit 0. Parsers accept `rgn ` followed by a digit. [T: c1_version_line_and_argv0] | MUST |
| B3 | Version string of this release: `0.1.39`. It is `hello.version`, `server.status.version`, `rpc.discover.info.version`. The new server continues the numbering (next release 0.1.40 or later); clients never gate on it numerically. | MUST |
| B4 | Protocol **generation 1**. `hello` with another `generation` fails with kind `unsupported_generation` (message `protocol generation G not supported`, hint `this core speaks generation 1`). A missing `generation` is accepted. | MUST |
| B5 | Hidden argv the binary must accept: `serve` (run the core in the foreground of a detached process), `hold --socket <path>` (run a holder, H1), `__resume <file> [--first]` (kept-terminal resume helper, run by shells of kept terminals; returns its own exit code). macOS only: `--regina-launchd [<socket>]`, `--regina-install-bundle <src> <dest>`. `--help`/`-h`/`help`, `--skill` (prints the agent manual), `--licenses` print static text, exit 0, never start a core. | MUST (serve, hold, __resume, help); MAY (`--skill`, `--licenses` text) |
| B6 | `--json` is a global flag accepted before or after the subcommand. | MUST |

---

## 2. Paths and endpoints (P)

| # | Rule | Level |
|---|---|---|
| P1 | Session: `REGINA_SESSION`, trimmed; empty or unset means `default`. Refused with kind `usage` (exit 2): `.`, `..`, any control character, any of `/ \ : * ? " < > \|`. [T: c3_bad_session_and_bad_config] | MUST |
| P2 | State dir: `<state_home>/regina-core/<session>`. `state_home` = `$XDG_STATE_HOME` if non-empty (all OSes), else Unix `$HOME/.local/state`, Windows `%LOCALAPPDATA%` (else `%USERPROFILE%\AppData\Local`). | MUST |
| P3 | Config file: `<config_home>/regina-core/config.toml`, `config_home` = `$XDG_CONFIG_HOME` if non-empty, else `$HOME/.config` (Windows `%APPDATA%`). Shared by all sessions. Never written by the server. Templates: `<config_home>/regina-core/templates/`. | MUST |
| P4 | Client socket, first match wins: `$REGINA_SOCKET` (not trimmed); `socket` key in config.toml (ignored if the file does not parse); `$XDG_RUNTIME_DIR/regina-core/<session>.sock`; `/run/user/<uid>/regina-core/<session>.sock` if `/run/user/<uid>` is a directory; else `<state>/<session>.sock` (no `regina-core` subfolder). Windows: named pipe `\\.\pipe\regina-core-<USERNAME with only ASCII alphanumerics>-<session>.sock`. A custom socket does not move the state dir. | MUST |
| P5 | Holder sockets live beside the client socket. Base `<dir>/<session>.holder.sock` (with `REGINA_SOCKET`/`socket`: the socket path with its last extension replaced by `holder.sock`). Each holder listens on `<base without .sock>.<8 lowercase hex>.sock` (older holders: 32 hex; the bare base also existed). Windows: pipes, and since pipe names are machine-wide the default base is the client pipe's name with `.sock` replaced by `.holder.sock` (`\\.\pipe\regina-core-<user>-<session>.holder.sock`); the core finds them by listing `\\.\pipe\` and in `<state>/holder-pipes` (S6). | MUST (for holder adoption, H2) |
| P6 | Path length: if the client socket, or the holder base plus 9 bytes, exceeds the OS limit (Linux 107, macOS 103, Windows 256) every command fails with kind `usage`: `the socket path for session "S" is too long here (N bytes; this system allows M)`, hint `use a shorter REGINA_SESSION (or socket in the config)`. | MUST |
| P7 | Directories the server creates (state dir, socket dir, every missing ancestor) get mode 0700. Existing directories are never re-moded. | MUST |
| P8 | `<state>/core.lock`: opened without truncation, exclusive non-blocking `flock` held for the core's life. A `serve` that cannot take it exits 0 silently. If something already answers on the socket, `serve` fails "another core already listens at <path>". The winner truncates the file and writes the socket path's raw bytes, **no trailing newline**. Clients and the desktop app read it (trimmed) as "where the core listens". | MUST |
| P9 | Socket mode: the Unix socket is created inside the 0700 directory (legacy: umask, `srwxr-xr-x`); 0.1.40 sets the core's and the holders' sockets to 0600 and accepts only peers of the same uid (`SO_PEERCRED`, `getpeereid`). Windows pipes: DACL `D:P(A;;GA;;;SY)(A;;GA;;;<user SID>)`, mandatory label ME (HI when elevated), remote clients rejected. | MUST (Windows ACL), MAY (Unix mode) |

---

## 3. Local API (A)

### A1. Connection modes

- A connection (local socket, `rgn connect` stdio, or a direct connection after
  its auth preamble, D4) starts in **plain mode**: JSON-RPC 2.0, one message per
  line (`\n`; a trailing `\r` is tolerated by JSON parsing; blank lines are
  skipped). Replies go back one per line, compact JSON. MUST.
- No handshake is required: any method can be the first line. MUST
  [T: a1_hello_says_who_and_what].
- `hello` with `"framed": true` (and a successful reply) switches the connection
  to **framed mode** after the reply line (W1). MUST.
- `events.subscribe` on a plain connection turns it into a one-way notification
  stream after the reply: further input lines are read and ignored; the stream
  ends when the client closes. MUST [T: a8, a10].
- Plain mode handles one call at a time, in order; framed mode runs channel-0
  calls concurrently (a slow `terminal.wait` never holds up other calls)
  [T: w1_framed_hello_then_calls_on_channel_0]. MUST.
- Plain-mode `machine.exec` and `terminal.send` are cancelled when the client
  closes its side; `terminal.put` finishes only once its reply cannot be
  delivered (so `printf … | rgn connect` still gets the path). MUST.
- A plain-mode line longer than 16 MiB (the frame payload limit) is refused
  with `invalid_request` "line too long" and the connection ends. MAY (bound).

### A2. Messages and errors

- Request: `{"jsonrpc":"2.0","id":<any JSON>,"method":"m","params":{...}}`.
  `params` may be absent (means `{}`). The `id` is echoed verbatim whatever its
  type (number, string, object) [T: a3_ids_echo_and_notifications_get_no_reply]. MUST.
- A message without `id` is a notification: it is executed, **no reply**. MUST.
- Reply: `{"jsonrpc":"2.0","id":..,"result":..}` or
  `{"jsonrpc":"2.0","id":..,"error":{"code":C,"message":"..","data":{"kind":"..","hint":".."}}}`.
  `hint` is always a string (may be empty). MUST [fixtures/wire/api.error.json].
- Codes [T: a2_errors_have_codes_and_stable_kinds]: MUST

| code | kind | when |
|---|---|---|
| -32700 | `parse_error` | line is not JSON; reply `id` is `null`; hint ``see `rgn schema` `` |
| -32600 | `invalid_request` | no `method` |
| -32601 | `unknown_method` | message ``unknown method "m"``, hint ``see `rgn schema` `` |
| -32602 | `invalid_params` | params do not fit the method's schema, or a value is out of range |
| -32603 | `internal` | unexpected failure |
| -32000 | every other kind | see the list below |

- Kinds (stable, MUST; the CLI maps them to exit codes, C3): `usage`, `not_found`,
  `machine_unknown`, `unavailable`, `invalid_params`, `needs_target`, `config`,
  `blocked`, `status_mismatch`, `finished`, `cancelled`, `internal`, `refused`,
  `needs_framed`, `needs_login`, `needs_update`, `core_missing`, `incompatible`,
  `unsupported_generation`, `unreachable`, `forbidden`, `denied`, `conflict`,
  `name_taken`, `already_added`, `taken`, `live`, `too_big`, `changed`, `edit_failed` (file.edit: an old text not found once), `io`,
  `spawn_failed`, `install_failed`, `invalid_template`, `unsupported`, `script`.
  Apps branch only on `conflict` (doc.set) and `unsupported_generation`; tools
  match a few message substrings (A3 notes).
- `$/cancelRequest` notification `{"id": <id of an earlier request>}` (framed
  mode, and plain-mode lines on the same connection): aborts a running
  `machine.exec`, `terminal.put`, `terminal.attach` with that id and cancels a
  `terminal.send` still waiting on a person's draft (error kind `cancelled`,
  `send cancelled before typing`). MUST (used by other cores).

### A3. `hello`

Params (all optional): `generation`, `framed`, `client` (free string: `app`,
`cli`, `regina-mobile`, ...; shown in `server.clients`), `core` ({`id`,`name`}:
another core dialing in, M6), `calls_you`, `features` (strings the caller
offers). MUST.

Result (schema `HelloResult`, [fixtures/wire/api.hello.json]):
`generation` (1), `version`, `core` {`id`,`name`}, `framed` (bool), `methods`
(every method name), `features`, `host_id`, `keeps_running_after_logout`
(bool|null), `logout_linger_user` (string|null), optional `login_session`
(macOS), `quic_addr` and `quic_cert_sha256` (only when this core serves QUIC),
`client` {`name`,`read_only`} (only on a direct connection authenticated with a
named key, D7). MUST.

- `host_id`: first 12 bytes (24 lowercase hex) of SHA-256 of
  `"regina-host:" + identity`, identity = Linux `<boot_id>:<readlink /proc/self/ns/net>`,
  elsewhere the OS machine id. Two cores with equal `host_id` share loopback
  (used to refuse a forward onto itself). SHOULD keep the derivation.
- `features` of 0.1.39, in this order (MUST all be present; order MAY change)
  [T: a1]:

| feature | meaning (clients gate on it) |
|---|---|
| `framed` | framed mode exists |
| `attach` | `terminal.attach` |
| `events` | `events.subscribe` |
| `status` | OSC 7501 status |
| `shell` | `terminal.run` with no argv/line starts the machine's shell (relays need it) |
| `resize_notifications` | observers can opt into RESIZE-before-paint (W8) |
| `automatic_input` | frame kind 6 accepted (W6) |
| `restart_environment` | `server.restart {environment}` (H5) |
| `put_chunks` | `terminal.put_begin/_chunk/_finish/_abort` |
| `regina_echo` | INPUT_SEQ + PTY_STATE ack (W9); apps enable echo prediction on it |
| `regina_seq_v2` | advertised only; nothing reads it (keep advertising) |
| `deferred_history` | READY/HISTORY/HISTORY_END (W10) |
| `terminal_complete` | `terminal.complete` (apps never call it without the feature) |
| `forward_loopback_host` | `forward.add` / `tunnel.open` accept `host` |
| `project_icon` | `project.icon` (added after 0.1.41; apps never call it without the feature) |
| `agent_theme` | `agent.theme` (added after 0.1.43; apps never call it without the feature) |
| `telegram_bridge` | `telegram.*` (added after 0.1.43; apps never call them without the feature) |
| `wait_command` | `terminal.command` and `terminal.wait {until: "command", command}` (added after 0.1.43; clients never send them without the feature) |
| `forward_persist` | `forward.add {persist}`, saved forwards made again at start, and the `persist`, `state`, `reason` fields of forwards (added after 0.1.43) |
| `size_policy` | the viewer size policy (W7a): attach `size_policy`/`view`, frame VIEW (added after 0.1.43; apps never send VIEW without the feature) |
| `terminal_paths` | `terminal.paths` (added after 0.1.47; apps never call it without the feature) |
| `file_list` | `file.list` (added after 0.1.48; apps never call it without the feature) |

- On a **direct QUIC** connection whose framed hello has no `core` and offers
  `ordered_key_datagrams` (without `stream_input_only`) the reply's `features`
  additionally contains `ordered_key_datagrams`; if it offers
  `per_channel_streams` the reply contains `per_channel_streams`. Never on TCP,
  local or core-to-core lines. MUST [T: d6, d7, d5].

### A4. Method list

The 51 methods of 0.1.39 (full params/results in `fixtures/openrpc.json`):
`hello`, `server.status`, `server.whoami`, `server.clients`, `server.stop`,
`server.restart`, `terminal.run`, `templates.list`, `terminal.list`,
`terminal.get`, `terminal.describe`, `terminal.process`, `terminal.kill`,
`terminal.rm`, `terminal.keep`, `terminal.label`, `terminal.rename`,
`terminal.read`, `terminal.attach`, `terminal.send`, `terminal.wait`,
`terminal.keys`, `terminal.mouse`, `terminal.interrupt`, `terminal.put`,
`terminal.put_begin`, `terminal.put_chunk`, `terminal.put_finish`,
`terminal.put_abort`, `terminal.complete`, `terminal.ports`, `machine.exec`,
`file.read`, `file.read_bytes`, `file.write_bytes`, `file.copy`, `file.write`,
`file.edit`, `doc.get`, `doc.set`, `events.subscribe`, `machine.add`,
`machine.list`, `machine.connect`, `machine.rename`, `machine.rm`,
`forward.add`, `forward.list`, `forward.rm`, `tunnel.open`, `rpc.discover`.
MUST [T: a1, a11, c9]. 0.1.40 adds one: `server.import_previous` (H9).

Added in 0.1.41, additive (older clients never call it): `terminal.notify`,
an agent's hook saying what its program does, finished or waits for (the
record's `activity`, T8; `rgn agent notify`, `docs/agent-notify.md`).

Added after 0.1.41, additive (feature `project_icon`; the apps never call it
on a core that does not list it, and a client that does not know the feature
ignores it: the ALPN `regina/1`, the hello and every other method are
unchanged): `project.icon`, the icon of the project a folder is in, for the
desktop sidebar (A5).

Added after 0.1.43, additive (feature `agent_theme`, the same rules): `agent.theme`,
which lets the coding agents installed on the core's machine follow a light or
dark terminal theme (A5, `docs/agent-theme.md`).

Added after 0.1.43, additive (feature `telegram_bridge`, the same rules):
`telegram.status`, `telegram.general.set`, `telegram.link.get`,
`telegram.link.set`, `telegram.link.clear`, `telegram.link.mute`,
`telegram.link.approve`, `telegram.link.test`: a tab linked to a Telegram chat,
its agent's words sent there and allowed people's messages typed into it
(A5, `docs/telegram-bridge.md`).
Added after 0.1.43, additive (feature `wait_command`, the same rules):
`terminal.command`, which types one command line into an interactive shell
and returns the id `terminal.wait {command}` waits on (A5). `terminal.wait`
gains the optional params `until` and `command`; without them it is unchanged.
Added after 0.1.47, additive (feature `terminal_paths`, the same rules):
`terminal.paths`, which says whether file paths a terminal printed exist on
its machine, so the desktop app links only real ones (A5, `docs/file-links.md`).
Added after 0.1.48, additive (feature `file_list`, the same rules):
`file.list`, one page of a folder of the core's machine (or a machine's, with
`on`), for the phone app's file browser (A5, `docs/file-manager.md`).

Which methods the apps actually call (desktop and phone, one code base,
`client: "regina-mobile"`): `hello`, `events.subscribe {}`, `doc.get`/`doc.set`
(`regina-app`, also with `on`), `project.icon` (also with `on`, only when the
core lists `project_icon`), `agent.theme` (only when the core lists `agent_theme`), `telegram.*` (only when the core
lists `telegram_bridge`), `terminal.paths` (only when the core lists
`terminal_paths`), `file.list` (also with `on`, only when the core lists `file_list`), `terminal.attach`, `terminal.run`,
`terminal.kill`, `terminal.rename`, `terminal.send` (`force:true`),
`terminal.put` (up to 8 MiB raw), `file.read_bytes` (`limit` 1 MiB),
`machine.exec` (git queries, `$HOME`), `machine.list/add/rename/rm`, and from
0.1.40 `server.status` / `server.import_previous` for the one-time import (H9). The apps
never send FACTS, SCHED_FOCUS, PING, `display`, `caller` or `observe`; the
server must not require them. MUST.

### A5. Method behaviour (beyond the schema)

Terminal addressing: every `terminal` param accepts `tN`, a name, or
`machine/tN` / `machine/name` (M5). An id-shaped string is looked up as an id
only; a name resolves to the live terminal with that name, else the finished
one with that name and the highest id; else `not_found` ``no terminal "x"``,
hint ``see `rgn ls --all` ``. MUST [T: c3, a2].

- **terminal.run**: exactly one of `argv` (program and args, or a template name
  plus task words) or `line` (run by `sh -c`; Windows `%COMSPEC% /d /s /c`);
  neither: the machine's shell (config `shell`, else `$SHELL`, else `/bin/sh`;
  macOS adds `-l`; argv0 never gets a `-` prefix). Both: invalid_params "give
  argv or line, not both". `size` {cols, rows} both ≥ 1, default config
  `headless` (`200x120`). `cwd` joined onto the core's cwd (or `$HOME` when the
  caller is on another machine); absolute replaces; no `~` expansion; a bad
  path surfaces as `spawn_failed` "cannot start ...". `name` must be unique
  among live terminals (`name_taken` ``a live terminal is already named "x"``).
  `labels` with empty values are dropped. `wait:true` makes the call wait like
  `terminal.wait` and adds `PAGER=cat`, `GIT_PAGER=cat`, `GH_PAGER=cat`; the
  result then has `wait` and `output`. Reply is the `Terminal` record
  (plus `first_message`, `wait`, `output` when relevant). Spawn answer timeout
  10 s: a non-kept terminal is removed; a kept one stays live with
  `reason:"spawn_pending"`. MUST [T: a5_terminal_lifecycle, c5, c6].
- **terminal.list** `{all?, labels?}` → `{terminals, hidden_finished, machines}`;
  machines' terminals included (3 s cap per machine, slow ones left out). MUST.
- **terminal.get** → `Terminal` plus `viewers` (`ViewerView`: client, channel,
  kind, mode `attach|observe`, relay, size, owns_size, input, focused, since_ms).
  MUST [T: w4, d8].
- **terminal.kill** → hangup, 500 ms, TERM, 500 ms, KILL, 2 s; each signal to the
  session leader's group and the foreground group. Returns the observed record
  (`state:"finished"`, `reason:"killed"`). MUST [T: a5].
- **terminal.rm** on a live terminal: kind `live`, "tN is still running". Ids are
  never reused (T1). MUST.
- **terminal.read** `{terminal, lines?, format?: text|ansi|html}` →
  `{text, format, how: screen|history|stitched, complete, why?}`. `text`: soft
  wraps joined, trailing spaces trimmed, trailing blank lines removed, last
  `rows+lines` logical lines. `ansi`: same lines as SGR text, each starting
  `\x1b[0m`. `html`: `<pre style="font-family:monospace;white-space:pre">` with
  spans. Finished terminals read their saved screen, `lines` capped at 1000.
  On an alternate screen with `lines>0`, while the program is idle and has
  mouse wheel reporting on, the core scrolls it with wheel events to stitch
  history (MAY; up to 15 s, aborted by a person's key). MUST (fields, formats).
- **terminal.send** `{terminal, text, force?, if?, wait?, timeout?}`: types the
  text (wrapped in bracketed paste `ESC[200~ … ESC[201~` when the program
  enabled mode 2004; any `ESC[201~` inside is removed), pauses (template
  `paste_gap_ms`, else 200 ms), then presses the template `submit` key or `\r`.
  Gating (T9): waits for a person's draft (up to `draft_wait`, default 60 s) or
  ~3 s of quiet; during a terminal's first 10 s waits for output to settle
  (800 ms quiet, max 5 s; else `unavailable` "... is still starting"). Refuses
  `blocked` unless `force`; `status_mismatch` when `if` does not match. Result
  `{status, turn, started, wait?}`. MUST [T: c11].
- **terminal.keys** `{terminal, keys[]}`: key grammar
  `[mod+]*name[:up|:release|:repeat|:down|:press]`, case-insensitive; modifiers
  `shift`, `ctrl`/`control`, `alt`/`meta`/`opt`, `super`/`cmd`; names a-z 0-9,
  punctuation, `backslash backspace enter return space tab delete del end home
  insert pageup pgup pagedown pgdn up down left right esc escape f1..f12`.
  Encoded for the program's current keyboard modes (legacy: enter `\r`, esc
  `\x1b`, tab `\t`, backspace `\x7f`, arrows `\x1b[A-D` or `\x1bOA` with DECCKM,
  home/end `\x1b[H`/`\x1b[F`, ins/del `\x1b[2~`/`\x1b[3~`, pgup/pgdn
  `\x1b[5~`/`\x1b[6~`, F1-F4 `\x1bOP..S`, F5-F12 `\x1b[15/17/18/19/20/21/23/24~`,
  ctrl+letter = letter & 0x1f, alt+x = `\x1bx`, modified: `CSI 1;m X` or
  `CSI n;m ~`, shift+enter `\x1b[27;2;13~`, kitty mode esc `\x1b[27u`). 30 ms
  between keys, after ~3 s of human quiet. `:up` without kitty flag 2:
  `refused`. Unknown key: invalid_params. MUST [T: c11].
- **terminal.mouse**: encoded for the program's mouse mode; refused when no mode
  is on or the mode does not report the action. MUST.
- **terminal.interrupt**: presses the template `stop` key, else `esc` if the
  program ever reported status, else `ctrl+c`; waits (default 10 s) for the
  status to leave `working` or the foreground to return to the root process;
  outcome `stopped|exited|still_working|unknown`. Never escalates. MUST.
- **terminal.wait** `{terminal?, children?: any|all, output?, timeout?}` →
  `{terminal, ended, reason, status, turn, exit_code, signal, children, from?}`;
  reasons `exit`, `status`, `output` (escape-stripped output after the call
  began contains the text; 64 KiB window), `message` (someone sent to the
  caller), `timeout` (`ended:false`), `not_started`. Default timeout config
  `wait_timeout`, else 180 s. Ends on `lost` as on `finished`. MUST
  [T: a6_exit_code_and_wait, w1].
  - `until: "command"` and/or `command: N` (feature `wait_command`): waits for
    one command of an interactive shell, from its OSC 133 marks (C starts a
    command, `D;<exit>` ends it, a prompt `A` without a D ends it with no
    code; marks are read even with `agent_signals` off), not for the
    terminal. Without `command`: the command in flight, else the next one
    started. Ids are 1, 2, ... per terminal in the order the shell started
    them and survive a core restart; the last 16 ended ones are remembered.
    Result: the WaitResult fields plus `finished`, `command`, `exit_code`
    (`$?` as the shell reported it: 128+n after signal n; null when it ended
    with a prompt and no D), `duration_ms` (C to D, the core's clock),
    `cmdline` (from `133;C;cmdline=` or `cmdline_url=`, else null; never
    written to disk, so null after a core restart) and `end`
    (`exit`|`prompt`|`not_run`: a line `terminal.command` typed that the
    shell gave the prompt back on without starting, such as a syntax error;
    `finished:false`, `exit_code` the shell's `$?` then); reason `command`. An id that already ended answers at
    once, to any number of waiters. The shell itself ending first (`exit`,
    killed, closed, lost): reason `exit`, `finished:false`, `exit_code` and
    `signal` the shell's. Timeout: reason `timeout`, `ended:false`,
    `finished:false`, `running` (the command is in flight). Errors:
    `no_shell_integration` when the shell has sent no marks since it started
    (hint: `rgn shell-integration`), `not_found` for an id not started yet
    (beyond the next) or no longer remembered, `invalid_params` for `until`
    other than `exit`|`command`, `command: 0`, `output` or `children` with
    it, or the caller's own terminal. Allowed for read-only keys (D8).
    [T: a20, a21, d8]
- **terminal.command** `{terminal, command, caller?}` → `{terminal, command}`
  (feature `wait_command`): types `command` (one line, no control characters,
  tab included) and Enter into an interactive shell that sends OSC 133 marks,
  through the same typing gates as `terminal.send` (T9), and returns the id it
  will have (the shell's next command; a command someone else starts at the
  same instant takes it). Refused: `no_shell_integration` (no marks since it
  started), `busy` (a command runs there, hint names its id; the line typed
  before has not been answered by a C, a D or a prompt yet, e.g. it sits at a
  continuation prompt; another process group than the shell is in front of
  the terminal, where the platform tells; a person's unfinished line at the
  prompt), `finished`, `forbidden` for read-only keys. Marks are output and
  any program can print them: a forged mark can make a wait report a wrong
  status or id for that terminal, never more, and the foreground check keeps
  a forged "idle" from typing into another program. The client going away
  before the line is typed cancels it (as `terminal.send`). Routed to machines like every terminal
  method. Records gain `shell_marks: true` once marks were seen,
  `running_command` and `last_command` (`ShellCommand`: `id`, `cmdline`,
  `started_ms`, `finished_ms`, `exit_code`, `duration_ms`, `end`), each
  absent until it applies. MUST. [T: a20, d8]
- **terminal.keep / label / rename**: emit `keep` / `labels` / `name` events;
  rename only live terminals, same-name rename is a no-op. Label keys non-empty
  without `=`; empty value deletes. MUST.
- **terminal.put** `{terminal, name, data(base64)}` ≤ 8 MiB (8 388 608 bytes
  exactly accepted) → `{path, bytes}`; lands at `<state>/files/tN/<name>` where
  name is the basename after the last `/` or `\`, characters outside
  `[A-Za-z0-9._-]` become `_`, leading dots stripped, empty → `file`; never
  replaces: `stem-2.ext`, `stem-3.ext`, .... Folder removed with the terminal.
  Chunked form (framed only, bound to the connection): `put_begin {terminal,
  name, bytes, transfer(16-64 hex)}`, `put_chunk {transfer, offset, data}`
  (offset must equal bytes received so far; ≤ 1 MiB per piece), `put_finish
  {transfer}`, `put_abort {transfer}` (notification). Max 16 transfers per
  core; "too many puts at once here" is `unavailable`. More than 64 aborts of
  never-begun puts ends the connection. MUST.
- **terminal.complete** `{terminal, word}` → `{cwd, shell, dir, entries[{name,
  kind: file|dir|link}], truncated}`. Only while the foreground process is
  named exactly `bash`, `sh`, `dash`, `zsh`, `fish`, `ksh` or `mksh`; uses its
  cwd; refuses words starting with `~` or containing `$`; prefix match on the
  part after the last `/`, case-sensitive, hidden files included, never `.`
  `..`; at most 512 matches (65 536 entries scanned), byte-wise sorted; all
  errors `unavailable`; at most 4 listings at once. MUST.
- **terminal.paths** `{terminal, paths: [string]}` → `{cwd, user, host,
  entries[{path, abs, exists, kind: dir|file|other|""}]}` (feature
  `terminal_paths`), one entry per path asked, in order. `~` and `~/…` resolve
  against the core user's home (`~user` is not expanded: `abs` `""`), an
  absolute path stays as it is, anything else resolves against the working
  directory of the terminal's foreground process now (else the last one seen,
  else the terminal's `cwd`); `.` and `..` are cleaned lexically. Only
  existence and kind are answered (`stat`, following links, as the core's user:
  a path it cannot reach is `exists: false`); no content, listing, owner or
  size. 1 to 64 paths, each 1 to 4096 bytes without NUL, else
  `invalid_params`; at most 2 calls at once and 20 a second per core, else
  `unavailable`; the `stat`s of one call are waited for at most 1.5 s, else
  `unavailable` (a hung mount never holds the call; a `stat` still stuck keeps
  its slot); an answer is reused for 2 s (at most 4096 kept). `user` is the
  account the core runs as, `host` its machine's host name. A `machine/tN`
  terminal is answered by that machine's core. Not callable with a read-only
  key. SHOULD [T: a22].
- **terminal.ports** `{terminal, udp?}` → `{ports[{proto,address,port,pid,process}]}`
  for processes carrying the terminal's `REGINA_SCOPE`, the root pid and their
  descendants (Linux `/proc/<pid>/net/tcp{,6}` LISTEN; macOS `lsof`; Windows
  `unsupported`). MUST.
- **terminal.describe / terminal.process**: the methods taking a terminal and the
  event types (W/E), and `{child, foreground, tree | exit}`. MUST (shape).
- **machine.exec** `{argv | line, on?, cwd?, env?, timeout? (0<t≤600, default 60),
  input? (base64)}` → `{code, signal, stdout, stderr (base64), truncated,
  timed_out, ms}`. stdout capped 8 MiB, stderr 1 MiB. A nonzero exit is a
  result, not an error. Max 16 at once. Children get the core env minus
  terminal identity vars plus a fresh `REGINA_SCOPE`. On timeout: TERM to the
  group, sweep, KILL. MUST [T: a13, c7].
- **file.read** `{path, on?, cwd?, offset? (1-based line), limit?}` → `{text,
  first, last, lines, ...}` (≤ 8 MB); **file.read_bytes** `{path, on?, cwd?,
  offset, limit? ≤ 1 MiB}` → `{data(base64), eof, size, modified_ms}`;
  **file.write** `{path, data(base64), on?, cwd?}` swapped in whole, makes
  folders; **file.write_bytes** pieces ≤ 1 MiB under a caller `transfer` name;
  **file.edit** `{path, edits[{old,new}]}` each `old` exactly once, all or
  nothing; **file.copy** `{from{path,on,cwd}, to{...}}` ≤ 4 GB in pieces.
  Relative paths without `cwd` from another machine resolve against `$HOME`.
  MUST [T: a13, c10].
- **file.list** `{path, cursor?, limit?, on?}` → `{path, parent, entries[{name,
  kind: dir|file|symlink|other, target, size, mtime_ms, mode, exec, lossy}],
  next, total, truncated}` (feature `file_list`). `path` is absolute, or `~` and
  `~/…` against the core user's home, cleaned of `.` and `..` lexically; a
  relative path is `invalid_params`. Each entry is `lstat` as the core's user;
  a `symlink` carries the kind of what it points to in `target` (`""` when it
  leads nowhere) and that file's size and time, never the link's text. `size`
  is 0 for a folder, `mtime_ms` the last change, `mode` the permission bits as
  `ls` writes them, `exec` a regular file with an execute bit, `lossy` a name
  that is not UTF-8 (shown with replacement characters). No file is opened and
  no sub-folder entered. Folders first (a link to one counts as one), then the
  name case-folded, then byte-wise. A page is at most 500 entries (`limit`,
  default 200, larger taken as 500, 0 `invalid_params`) and continues after the
  entry the previous page's `next` names (`d/<name>` or `f/<name>`, `null`
  after the last), so entries added or removed meanwhile never shift a page.
  At most 20 000 entries are read from one folder (`truncated` past that,
  `total` the number read). A missing folder is `not_found`, a file
  `invalid_params`, one the core's user cannot read `denied`. 1 to 4096 bytes
  without NUL, else `invalid_params`; at most 2 calls at once and 20 a second
  per core, else `unavailable`; a folder that does not answer within 1.5 s is
  `unavailable` (a hung mount never holds the call; a read still stuck keeps
  its slot). Not callable with a read-only key. SHOULD [T: a23, d8].
- **doc.get / doc.set**: see W/E docs section (E3). MUST [T: a7].
- **project.icon** `{cwd, on?}` → `{root, icon}` (feature `project_icon`).
  `cwd` is absolute or `~/...`. `root` is the project's folder: the nearest
  folder up from `cwd` with a project marker (`.git`, `.hg`, `.svn`,
  `package.json`, lock files, `pyproject.toml`, `Cargo.toml`, `go.mod`,
  `composer.json`, `mix.exs`, `deno.json(c)`), else the nearest that looks like
  it holds icons, else `cwd`; never the home folder, a folder above it, `/` or
  a system top folder (then `root` and `icon` are null). `icon` is null or
  `{mime, data (base64), name, bytes}`: the best-ranked favicon or logo under
  the root (prettymux's heuristic, see `server/crates/regina-core/src/project_icon.rs`),
  `image/png`, `image/webp` or `image/svg+xml`, at most 64 KiB raw; an `.ico`
  is sent as its best PNG entry, or its bitmap entry decoded and scaled to at
  most 64 px as PNG. Only regular files inside the root are read (no link
  out, no FIFO), at most 1 MiB each; the walk stops after 3 s or 20 000
  entries; an SVG with scripts, event handlers, entities, foreign objects or
  references outside itself is skipped. Two searches at a time; an answer is
  kept 2 min per folder. Not callable with a read-only key. SHOULD [T: a16].
- **agent.theme** `{scheme: "light"|"dark", on?}` or `{restore: true, on?}` →
  `{agents: [{agent, file, status, value, live, note}]}` (feature `agent_theme`),
  one entry for each of `claude`, `codex`, `opencode`, `agy`, `grok` in that order.
  It changes at most one theme key per agent (Claude Code `theme` → `auto`, or a
  `-daltonized`/`-ansi` theme to its light or dark form; opencode `theme.mode`
  `dark`/`light` → `system`; Antigravity `colorScheme` → `adaptive`; Grok `theme`
  → its light or dark theme; Codex is never written), only in the user's own
  files of an agent that is installed (its folder exists): regular files inside the
  home folder (or the folder its variable names) with links resolved, owned by the
  user, every other byte kept; a write keeps the file's mode and is renamed into
  place only if the file still holds what was read. A value Regina does not know, or one the user changed after
  Regina wrote it, is left alone (`kept`). What was replaced is kept in
  `agent-theme.json` in the state folder; `restore` puts back every value still as
  Regina left it and removes a file Regina made. `status`: `set`, `already`,
  `follows`, `kept`, `restored`, `unchanged`, `absent`, `error`; `live`: running
  sessions switch too. Runs on the core where the agents are (`on`). Not callable
  with a read-only key. SHOULD [T: a19, m5].
- **telegram.\*** (feature `telegram_bridge`, `docs/telegram-bridge.md`): the
  core of the machine a tab runs on does all of its Telegram traffic (Bot API
  over HTTPS, `getUpdates` long polls, one per bot token); the app only sets it
  up. `telegram.status {on?}` and `telegram.general.set {token?, enabled?,
  input?, redact_defaults?, redact?, on?}` route by `on`; the `telegram.link.*`
  methods name a `terminal` and route by its prefix (M5). A token given to
  `telegram.general.set` or `telegram.link.set` is checked with Telegram's
  `getMe` first (`refused` when Telegram does not accept it, `unavailable` when
  it cannot be reached; the message names the bot by its id, never the token),
  kept in `telegram-tokens.json` (S6) and never given back: answers say
  `token: "own"|"general"|"none"` and the bot's `@username`. A link's input is
  typed (as `terminal.send` types, T9) only from a new `message` in the linked
  chat, sent by a user id in its `allow` list (not forwarded, not via a bot, not
  on behalf of a chat), text only, at most 20 a minute; edits are ignored. Not
  callable with a read-only key (`forbidden`); `telegram = false` in
  config.toml makes every one answer `disabled`. SHOULD [T: tg1, tg2, tg3, d8].
- **server.status** → `{core, version, pid, uptime_ms, live, finished, holder,
  holders[{current, instance, pid, terminals}], installed_by,
  keeps_running_after_logout, logout_linger_user, quic_addr?,
  quic_cert_sha256?}`. MUST [T: c2, a4, d1].
- **server.whoami** → `{core, version, pid, host, session, user{name,uid},
  route[{kind: local|quic|tls|ssh|via|core, addr, ...}]}`. MUST [T: a4, d4, d5].
- **server.clients** → every connected client (its hello `client`, transport,
  viewers, event subscriptions); a dialing core shows as `core`. MUST (shape).
- **server.stop** → `{"stopped":true}` then the stop (H6). **server.restart**
  `{environment?}` → `{"stopped":true}` then the handover (H5). MUST.
- **rpc.discover** → the OpenRPC document (`fixtures/openrpc.json`). MUST.

Read-only clients (D7) may call only: `hello`, `server.status`,
`templates.list`, `terminal.list`, `terminal.get`, `terminal.read`,
`terminal.attach` (forced `observe:true`), `terminal.wait`, `doc.get`,
`events.subscribe`, `machine.list`, `rpc.discover`, `$/cancelRequest`.
Anything else: kind `forbidden`, message `<method>: this client's key is
read-only`. MUST [T: d8].

---

## 4. Framed mode and the stream protocol (W)

### W1. Switching and framing

- After a successful `hello {"framed": true}` the server writes its reply as a
  plain line, then both directions speak frames. Bytes the client sends right
  after its hello line are already frames. A client must accept frames that
  arrive in the same read as the hello reply. MUST [T: w1].
- Frame: `[channel u32][kind u8][len u32][payload]`, header 9 bytes, payload at
  most 16 MiB (16 777 216). A larger `len` is a protocol error: the connection
  is dropped. MUST [fixtures/wire/framed.pong.hex].
- Channel 0 carries JSON-RPC both ways: one complete JSON message per DATA frame
  (requests, replies, notifications). Other channels are streams (attach,
  events, tunnels). Unknown kinds and frames for unknown channels are ignored
  silently. MUST [T: w3_unknown_kinds_and_channels_are_ignored].
- A JSON message on channel 0 without `method` is a reply to a call the server
  made (core-to-core lines, M3), not a request. MUST.

### W2. Frame kinds

| kind | name | direction | payload | credit |
|---|---|---|---|---|
| 0 | DATA | both | channel 0: one JSON-RPC message; stream: bytes | stream bytes use credit |
| 1 | CREDIT | both | u32: bytes the receiver consumed | - |
| 2 | CLOSE | both | from a viewer: empty; from the server: empty (answering a viewer CLOSE) or JSON reason (W12) | none |
| 3 | RESIZE | viewer→server; server→confirmed observer or size-policy viewer (W7a) | u16 cols, u16 rows | none |
| 4 | FOCUS | viewer→server | 1 byte: 1 gained, 0 lost | - |
| 5 | FACTS | viewer→server | JSON `Display` {fg, bg, cursor: `#rrggbb`|null, cell: [w,h]|null}, partial updates allowed | - |
| 6 | AUTOMATIC_INPUT | viewer→server | bytes generated by the viewer's terminal (query answers) | - |
| 7 | PTY_STATE | server→viewer | exactly 9 bytes: u8 flags (bit0 ECHO, bit1 ICANON), u64 cumulative input ACK | none |
| 8 | INPUT_SEQ | viewer→server | u64 seq, then the input bytes (payload < 8 bytes ignored) | - |
| 9 | SCHED_FOCUS | viewer→server | 1 byte 0/1: scheduling priority only | - |
| 10 | READY | server→viewer | u16 cols, u16 rows, u32 history lines to follow | none |
| 11 | HISTORY | server→viewer | u32 lines, u16 cols, VT bytes | uses credit (whole payload) |
| 12 | HISTORY_END | server→viewer | u32 history lines sent in all | none |
| 13 | PING | both, channel 0 | 8 bytes (nonce) | - |
| 14 | PONG | both, channel 0 | the same 8 bytes | - |
| 15 | VIEW | viewer→server (size-policy attaches, W7a) | 1 byte: 0 hidden, 1 visible, 2 focused | - |

All of the above MUST. Kinds 13/14 are not in the legacy schema README but are
on the wire and the apps answer them. Kind 15 is newer than 0.1.39: a server
that lists `size_policy` MUST accept it; an older one ignores it (W3).

### W3. Keepalive (PING/PONG)

- The server answers every 8-byte PING on channel 0 with a PONG carrying the
  same 8 bytes, immediately. MUST [T: w2_ping_pong_on_local_framed].
- On framed connections that are **not QUIC** (local socket, `rgn connect`/SSH,
  TLS-over-TCP) the server itself sends a PING every 2 s
  (`REGINA_PING_INTERVAL_MS`, minimum 10 ms), starting after one full interval (so
  short-lived framed requests never see an unsolicited PING first). It uses the
  PONG round trip to judge the link (W14). Clients answer; the apps and the CLI
  answer every 8-byte PING. The server never pings on QUIC (it reads QUIC's own
  RTT). MUST (answering; not sending before one interval), SHOULD (2 s).
- A client that stops reading so that its queued control replies pass 64 MiB is
  disconnected (log `core: a client stopped reading its replies: disconnected`).
  MAY (the bound).

### W4. Attach

`terminal.attach` params (all MUST): `terminal`, `cols`, `rows` (required),
`history` (scrollback lines to include, main screen only), `observe`,
`resize_notifications`, `deferred_history`, `focused` (restores scheduling
priority without claiming size), `resumed` (back after a dropped line: sets
size only once active again), `display` (Display), `caller`, and with the
`size_policy` feature `size_policy` (bool) and `view` (`hidden`, `visible`
or `focused`, default `visible`; another word is `invalid_params`) (W7a).

Reply (`AttachResult`, [fixtures/wire/framed.attach_reply.json]): `channel`
(u32, never 0), `terminal` (the record), `resize_notifications`,
`automatic_input`, `deferred_history` (each true only when confirmed for the
whole path), and `size_policy` only when the attach asked for it (true when
confirmed for the whole path; false for an observer or across a hop without
the feature), so a legacy reply keeps its shape. MUST.

- `terminal.attach` on a plain connection: kind `needs_framed`, hint
  `send hello with framed: true first, or use `rgn attach``. Unknown terminal:
  `not_found`; finished terminal: an error. MUST [T: w16, w5].
- Order on the stream (the reply always precedes every stream frame, including
  across relays and reconnects) [T: w17_attach_stream_order_is_reply_paint_state_ready]:
  1. RESIZE (only to an observer with confirmed `resize_notifications`, or a
     viewer with confirmed `size_policy`), the terminal's current grid;
  2. DATA: the first paint (W5);
  3. PTY_STATE `(flags, 0)` if the termios flags are known;
  4. READY (only with confirmed `deferred_history`);
  5. live output DATA, with HISTORY chunks interleaved (W10).

  MUST. The paint, PTY_STATE and READY are taken while output is held, so no
  output byte falls between the screen and the history starting point. MUST.
- An `attached` event follows; a `detached` event on detach. MUST.

### W5. The first paint

The first paint is a byte stream that, fed to a fresh VT emulator of the
attach size, reproduces the terminal: screen contents with colours, cursor,
modes (mouse, keyboard/kitty flags, bracketed paste, application cursor...),
title, plus:

- it **starts with CAN (0x18)** (cancels any half-received sequence in the
  viewer) [T: w17]; MUST.
- it contains `CSI ?9001h` or `CSI ?9001l`: whether the program asked for
  win32-input-mode (ConPTY does at start). The server never encodes keys; a
  viewer honouring 9001 sends key events in that format itself
  [T: w4_attach_round_trip_resize_close]; MUST.
- it re-emits every stored OSC 7501 status (root first, then child records in
  key order) as `ESC ] 7501 ; state=S[:id=…][:kind=…][:progress=N][:app=…][:title=B64][:msg=B64] ESC \`
  (standard padded base64, fields in that order); MUST.
- it contains the title as `ESC ] 2 ; <title> ESC \`; MUST.
- with `history: N` and no `deferred_history`, the last N scrollback lines come
  before the screen (main screen only) [T: w10]; MUST.
- Terminal queries the server already answered (T7) are removed from what
  viewers receive. MUST.

The legacy paint begins with a long reset prefix (`ESC[!p ESC[?2026l ESC[?9l
ESC[?1000l … ESC[=0;1u ESC[?1049l ESC[?1047l ESC[?47l ESC[H ESC[2J`) and,
for terminals that never needed an emulator, replays the raw output since
start instead of a formatted screen. Exact bytes are MAY; the reproduction
property and the items above are MUST. See ARCH.md for the recommended single
mode [Q-4].

### W6. Input frames

- DATA on a stream channel: human input, written to the program unchanged.
  Ignored from observers and read-only clients. MUST.
- AUTOMATIC_INPUT (6): written unchanged (duplicates from several viewers
  included), but does not count as activity (no size ownership, does not reset
  the human quiet period). Clients send it only when `hello.features` has
  `automatic_input` **and** the attach reply confirmed it; a server that lists
  the feature must accept it. Never inspect the bytes; splits anywhere are
  valid. Same serialization as DATA. MUST [T: w13].
- While an agent call (`send`, `keys`, `mouse`, `interrupt`, notes) is typing,
  viewer DATA and AUTOMATIC_INPUT are held and written right after it. MUST.

### W7. Size ownership, RESIZE, FOCUS, FACTS

- (Legacy attaches. A `size_policy` attach follows W7a; both rules share one
  activity counter.) The size is set by the **last active** non-observe viewer. Active = attached
  (not `resumed`), typed (DATA, INPUT_SEQ), sent RESIZE, or FOCUS=1.
  AUTOMATIC_INPUT, FACTS, FOCUS=0 and SCHED_FOCUS are not activity. With no
  non-observe viewer the terminal takes the headless size (config `headless`,
  default 200x120). A size change (both values non-zero, different) resizes
  the PTY, emits a `size` event. MUST [T: w4, w15_last_active_viewer_owns_the_size].
- Grid sizes from RESIZE, `terminal.attach` and `terminal.run` are clamped to
  1024 columns by 512 rows, attach `history` to 100 000 lines, FACTS `cell`
  to 1..1024 px (others ignored); out-of-range values are clamped, never
  refused beyond the 1-65535 check above, so existing clients keep working.
  MAY (the bounds).
- FOCUS: 1 is activity; the server types `ESC[I` / `ESC[O` into the program only
  for a non-observer and only while the program enabled DEC mode 1004. Also
  sets scheduling priority. MUST [T: w13].
- SCHED_FOCUS: priority only, no size claim, no focus event to the program. MUST
  (accept), MAY (scheduling effect).
- FACTS: the viewer's colours and cell size, used to answer display queries
  (T7), taken only from the size owner. MUST (accept and use).

### W7a. The viewer size policy (`size_policy`)

A PTY has one size, and the program in it lays itself out for that size. Under
W7 every viewer that attaches, resizes or focuses takes it, so a phone opening
a terminal to read it narrowed the desktop's to the phone's width. With
`size_policy` the size is the screen's focused last (0.1.48; 0.1.47 kept it
with the screen that laid the terminal out while it showed it): focusing a
screen on the terminal gives it the size, and nothing else does (opening,
resizing, losing the focus, being covered or put in the background), and
every other viewer draws the PTY's grid at its own scale. Opt-in per attach; a legacy attach keeps W7 exactly, and both
kinds can view one terminal.

- A size-policy viewer has a **view state**: `hidden` (not on any screen: the
  app in the background, another terminal shown, a headless bridge),
  `visible` (on screen, not where the person works: an unfocused pane or
  window) or `focused` (on screen in the focused window or app). It starts
  with the attach's `view` and changes with VIEW (kind 15). MUST.
- A **focus** makes a viewer the newest (the shared activity counter of W7):
  VIEW `focused` (sent again on a press in the terminal: a tap is a focus),
  human input from a viewer that is not `hidden` (DATA, INPUT_SEQ, a key
  datagram; input also makes a `visible` viewer `focused`; a `hidden` viewer,
  a headless bridge, typing is not a focus), and an attach with
  `view: focused` (not `resumed`). Attaching otherwise, reattaching after a
  reconnect, RESIZE, FOCUS, FACTS, AUTOMATIC_INPUT, SCHED_FOCUS and VIEW
  `visible`/`hidden` are not. A VIEW `focused` followed within the settle
  (below) by a VIEW `visible` or `hidden` from the same viewer is undone (the
  viewer goes back to its place before it): a focus that did not last, on
  every viewer that flapped within that settle; input from the viewer in
  between confirms the focus (it is not undone). MUST
  [T: w7a_a_second_screen_never_changes_the_first_ones_grid,
  w7a_flaps_are_undone_on_every_screen_and_a_key_confirms_a_focus].
- **The size owner** is the newest viewer that is not an observer and was
  ever focused (size-policy) or active (legacy, W7), wherever it is now:
  losing the focus, VIEW `visible` or `hidden` (a window covered, an app in
  the background) never hands the size over. When it detaches, the newest of
  the others owns it. A viewer never focused owns nothing. The PTY takes the
  owner's last size. With no owner the size stays as it is (a viewer only
  looking never sets it); with no non-observer at all the headless rule of
  W7 applies. MUST
  [T: w7a_a_viewer_that_only_looks_never_sets_the_size,
  w7a_the_last_screen_focused_has_the_size, w7a_attaching_is_not_a_focus].
- When it applies: input and an attach at once, the owner's own RESIZE at once
  (a window drag, a phone keyboard, a rotation: it never hands the size
  over), a detach at once (the next owner), except while a VIEW change is
  settling: then the settle decides, with the owner's latest size; a VIEW
  change after **200 ms** without a newer VIEW for that terminal, so focus
  bouncing between windows or a phone woken and locked again (even one that
  reported its size meanwhile) never reflows the program, and a real focus
  change resizes it once. MUST (the rules), SHOULD (200 ms)
  [T: w7a_a_focus_bounce_moves_nothing, w7a_attaching_is_not_a_focus].
- `size_away` (S1), which 0.1.47 used for how long a hidden holder kept the
  size, is accepted in the configuration and no longer used. MAY.
- **Told the grid**: a size-policy viewer gets RESIZE with the grid before its
  first paint (W4), and on every later grid change RESIZE then an
  authoritative repaint, as a confirmed observer (W8): the owner too, which
  resizes its own screen only when the core says so. It draws the grid with the
  cells' own proportions (fitted to its area, scaled, centred, letterboxed;
  or, when that would be too small to read, through a readable viewport it
  moves itself, docs/viewer-size.md), never reflowing it and never changing
  its own size for it. MUST.
- FOCUS from a size-policy viewer is the program's focus event (DEC 1004) and
  scheduling only. FACTS count from the owner (T7), as in W7. MUST.
- `terminal.get` lists size-policy viewers with `size_policy: true` and
  `view`; `owns_size` names the owner. MUST.
- Legacy viewers next to size-policy ones keep W7: they claim on attach,
  RESIZE, FOCUS=1 and input, and get no RESIZE. An old app on the phone can
  still narrow the desktop; a new one does only when it is focused. MUST
  [T: w7a_legacy_viewers_keep_the_last_active_rule, w15].
- After a reconnect a viewer reattaches `resumed` with its current `view`; it
  owns nothing until it is focused again (a reconnect is not a focus), and
  the size stays meanwhile (kept terminals keep their size across core
  restarts the same way). MUST. A client then sends VIEW only for what the
  core has not heard: a state that changed while the line was down, or a
  focus that happened then (a tap, the app back in front). It never repeats
  an unchanged `focused` after a reattach, which the core would take as a
  focus. MUST (client; apps before 0.1.48 repeated it, so their reconnect
  while focused is a focus).

### W8. Observers and resize notifications

- `observe: true`: watch only. Input, RESIZE, FOCUS from an observer never reach
  the program or the size. MUST [T: w7_observers_never_type_or_resize].
- `resize_notifications: true` (observers): the reply confirms it only when every
  core on the path supports it. Confirmed observers get RESIZE with the actual
  grid before their first paint; on each later grid change their unsent output
  is superseded by RESIZE followed by an authoritative repaint (starting with
  CAN). Unsent intermediate grids coalesce; RESIZE uses no credit; the paint
  waits for credit. Without the opt-in: no extra RESIZE or paints. MUST
  [T: w8_resize_notifications_for_observers].

### W9. Sequenced input and PTY_STATE (`regina_echo`)

- INPUT_SEQ `[seq u64][bytes]`: human input with a per-attachment sequence
  number. Seq 0 is never valid; empty bytes ignored. MUST [T: w11, w12].
- **Stream-only contract** (every connection except a confirmed mixed QUIC one):
  any seq greater than the highest seen is accepted (gaps and offsets allowed);
  others are dropped; key datagrams are ignored. MUST.
- **Mixed contract** (direct QUIC, `ordered_key_datagrams` confirmed, D6):
  KeyDatagrams and stream INPUT_SEQ share one numbering starting at 1,
  consecutive. Frames arriving early wait for lower numbers; at most 64 waiting
  frames and 4 MiB in total, else the viewer is closed with
  `{"reason":"input reorder buffer full; reattach to continue"}`. A retry of the
  same number and bytes is delivered once. Mixed connections cannot attach
  relayed (`machine/…`) terminals: `refused` "relayed terminals require
  stream-only input". MUST.
- ACK watermark: advances when the whole frame is accepted into the server's
  input handling (including being held by an agent's input gate) or enqueued
  to the PTY writer; not when written or echoed. A handoff that fails because
  the holder is gone for good closes the stream with
  `{"reason":"input handoff failed; check terminal before reattaching"}`;
  during a holder relink the input is parked (mixed: kept for the retry;
  stream-only: later frames flow but the watermark never passes the lost one).
  MUST.
- PTY_STATE carries `(flags, ack)`: after the first paint with ack 0; after an
  output chunk when the ack is > 0 and (flags, ack) changed; on every termios
  change to all viewers. It is queued in order behind earlier DATA, uses no
  credit, and the newest survives a backlog drop. Flags are sampled from the
  PTY (ECHO, ICANON) on every input write and output read; Windows always 0.
  A program that never prints and never changes termios never acks stream
  input (known limitation). MUST [T: w11, w12].
- Unsequenced DATA never moves the watermark. Old servers without
  `regina_echo` get DATA from clients. MUST.

### W10. Deferred history

Opt-in `deferred_history: true` on attach, server lists the feature in hello,
reply confirms it (false/absent: history in the first paint, no kinds 10-12).
Confirmed stream [T: w9_deferred_history, w17]:

1. the first paint without history;
2. READY `[cols][rows][lines]`: the grid the paint was made for and
   `min(history, available)` lines (with a full-screen app running: the hidden
   main screen's). If the paint is replaced before it went out, READY waits and
   carries the replacement's grid;
3. live output, and between its DATA frames HISTORY chunks, **newest first**:
   each chunk holds the lines just above those sent before. Payload
   `[lines u32][cols u16][VT]`, `lines` rows oldest first, CRLF between rows
   and none after the last, SGR reset (`ESC[0m`) at both ends, colours and
   styles kept, no cursor or mode changes; a wrapped line is one row per
   screen row; roughly 32 KiB of cells per chunk (`clamp(32768/cols, 16,
   4096)` rows). Live output has priority; they take turns;
4. HISTORY_END `[lines u32]`: total history lines sent (may be fewer than
   READY announced if rows went meanwhile).

Rows that scroll into history after the attach arrive as live output, never as
HISTORY. CLOSE can come before HISTORY_END. MUST. Apps drop a chunk with more
than 4096 lines or 1 Mi cells.

### W11. Flow control

- Every stream starts with 256 KiB (262 144) of credit. DATA payload bytes and
  HISTORY payloads consume it; CREDIT `u32` returns it. A server never sends
  more stream bytes than the credit allows (HISTORY may overdraw by one chunk,
  repaid from later credit) [T: w6_credit_window_bounds_unacknowledged_output].
  MUST.
- A viewer that falls more than 4 MiB behind (unsent DATA backlog) gets its
  unsent output DATA dropped and a fresh repaint instead (starting with CAN).
  Only output is dropped: the newest PTY_STATE and RESIZE, READY, unsent
  HISTORY chunks, HISTORY_END and CLOSE are kept in order, so a deferred
  history stream always completes. MUST (the apps rely on it when
  backgrounded).
- A stalled stream never blocks channel 0 or other streams. MUST.
- The apps return credit per DATA payload length, and for HISTORY the payload
  length plus 6. A server must accept credit beyond what it sent (credit is a
  bound, never an error). MUST.
- Max DATA payload per frame: 16 KiB in legacy. MAY.

### W12. Close

- Viewer CLOSE: the server drops that viewer's queued output and answers with an
  empty CLOSE. The program keeps running. MUST [T: w4].
- Program end: queued output first, then CLOSE with JSON
  `{"reason": "...", "exit_code": n|null, "signal": n|null, "finished_ms": n}`
  (`reason` as in the terminal record: `exited`, `killed`, `server_stop`, ...).
  Kept-terminal loss closes with the loss reason; clients reattach after
  `restarted`. Other server-side reasons are free text (`reattach attempts
  exhausted; attach again`, `input reorder buffer full; reattach to continue`,
  ...). Apps read `reason` (default "closed" when empty/non-JSON) and
  `exit_code`. MUST [T: w5, fixtures/wire/framed.close_exited.json].

### W13. Events on a framed connection

`events.subscribe` in framed mode replies `{seq, terminals, channel, ...}`; the
notifications then arrive as DATA on that channel: newline-delimited JSON-RPC
notification objects (`\n` after each), split across frames anywhere. Credit
applies (apps grant an extra 1 MiB at start). A subscriber whose unsent queue
would pass 4 MiB gets the backlog cut at a line boundary and a `missed`. The
15 s heartbeat goes only into an empty queue. MUST [T: w14].

### W14. Scheduling and pacing

Control frames first, focused streams before unfocused, round robin otherwise.
When the link is degraded (RTT ≥ 150 ms, or QUIC loss ≥ 2%), unfocused streams
are paced to one frame per 250 ms; the focused one is never throttled. MAY
(behaviour), SHOULD (focused first).

---

## 5. Direct connections: QUIC and TLS over TCP (D)

### D1. Listeners

- Config `quic_listen` and `tcp_listen`: a socket address **IP literal and port**
  (no host names). They bind only when a valid shared `quic_auth_token` (≥ 16
  characters, ≤ 4096 bytes, not blank) or at least one valid `quic_clients`
  entry exists; otherwise nothing binds and core.log gets
  `core: refusing to bind quic_listen "<v>": quic_auth_token (at least 16 chars) or quic_clients must be configured`
  [T: d10_no_listener_without_a_valid_token]. Read once at start. MUST.
- `server.status` and `hello` then carry `quic_addr` (the bound address) and
  `quic_cert_sha256`. MUST [T: d1].
- On stop the QUIC endpoint closes every connection with application code 0,
  reason `core stopping`, and waits up to 300 ms, so clients reconnect at once
  [T: d11]. MUST.

### D2. TLS identity

- Self-signed X.509, Ed25519 key (PKCS#8 v2), SAN DNS `regina.local`, subject CN
  `regina`, not a CA, validity 1975-01-01 to 4096-01-01. Stored as raw DER in
  `<state>/quic-cert.der` and `<state>/quic-key.der` (mode 0600, atomic
  writes). Generated lazily when a listener first binds; reused while both
  files exist and are non-empty (never regenerated otherwise: a new certificate
  breaks every stored pin). Shared by QUIC and TCP. MUST [T: d1].
- Pin: lowercase hex SHA-256 of the certificate DER. Clients accept `sha256:`
  prefix and colons. The desktop app reads `quic-cert.der` directly. MUST.
- TLS 1.3 only. ALPN exactly `regina/1` on both transports; a client offering
  another ALPN fails the handshake. Clients send SNI `regina.local` and verify
  only the pin (no CA, no name, no expiry check). MUST [T: d2].

### D3. QUIC transport parameters

Server: initial and minimum MTU 1200, no PMTU discovery, keep-alive 5 s, idle
timeout 30 s (the effective idle timeout is the smaller of both ends: the apps
use 3 s keep-alive and 12 s idle), datagram receive buffer 64 KiB. Stream
priorities: control stream 10, focused channel 5, background 0. MUST (MTU 1200,
datagrams on), SHOULD (timers).

Server limits (SHOULD; clients never reach them): a client may open one
bidirectional stream (stream 0) and no unidirectional stream; stream receive
window 4 MiB; connection receive window 64 KiB until the token checks out,
then 6 MiB. A **source** is an IPv4 address, or the /64 of an IPv6 address
(IPv4-mapped IPv6 is the IPv4 address). At most 128 connections per transport
may be handshaking or authenticating at once (16 per source); when all are
taken, the oldest that has had 250 ms gives way (from the source holding the
most). What cannot be admitted is refused as **busy** (D4) before any crypto.
A QUIC source address counts only once it is proven: below 32 pending
connections an unproven one shares one bucket (no per-source cap); from 32 on,
or when it claims a throttled source, it gets a stateless Retry first and
counts once it comes back with the Retry token. A source that presents 10
wrong tokens (bad preamble, bad length, unknown token, datagram before auth)
within 60 s is **throttled** for 5 min: one of its connections per second
still has its token checked (the right token gets in: another device behind
the same address is not locked out, and authenticated connections never count
as failures), its other connections are refused as busy, and a wrong token
checked is still `unauthorized`. The core remembers failures of at most 16384
sources and throttles at most 4096: the oldest record gives way, so wrong
tokens from any number of addresses never refuse a source the core has not
seen. A failed `accept` (out of descriptors) is retried after 100 ms, not in a
busy loop.

### D4. Authentication preamble

- Client opens one bidirectional stream (QUIC) or completes TLS (TCP), then
  writes `REGINA-AUTH\n` (12 bytes), u32 token length, token bytes; then the
  plain-mode protocol (A1) starts on the same stream. Clients write preamble
  and hello in one write. MUST.
- Server: within 10 s of accepting, reads the 12-byte magic (constant-time
  compare), the length (0 or > 4096 refused), the token; verifies against the
  shared token (constant time) and every `quic_clients` SHA-256 (constant
  time; a named key wins over the shared token). MUST.
- Refusals, as the apps detect them (MUST, byte-exact reasons):
  - QUIC wrong token or bad preamble: close the **connection** with application
    code 1, reason `unauthorized` [T: d3_quic_wrong_token_closes_unauthorized];
  - QUIC no preamble within 10 s: code 1, reason `auth timeout`;
  - QUIC datagram before authentication: connection closed (code 1,
    `unauthorized`) [T: d3_quic_datagram_before_auth_closes];
  - TCP: shut the TLS stream before any reply (the client sees EOF)
    [T: d5_tcp_framed_route_ping_and_refusal].
- Busy (D3: too many connections authenticating, or a throttled source whose
  check is not due), before anything else (MUST, so clients can tell it from
  a refused token):
  - QUIC: the Initial is answered with transport error CONNECTION_REFUSED
    (0x2), no handshake, no application close;
  - TCP: the connection is closed before the TLS handshake.
  Clients retry it with backoff; a busy refusal is never "this device's token
  was refused". 0.1.39 apps already do (checked black-box against the 0.1.39
  release's client: the QUIC refusal is a failed handshake, which it retries;
  only a close with reason `unauthorized` after the handshake stops it).
  [T: r2_wrong_tokens_slow_an_address_down_but_the_right_token_gets_in,
  r3_one_wrong_token_from_each_of_many_addresses_locks_nobody_out]
- Tokens are never logged. MUST.

### D5. After authentication

- Plain or framed mode exactly as on the local socket (A1, W). `server.whoami`
  reports the route kind `quic` or `tls` with the peer address [T: d4, d5].
  MUST.
- QUIC: everything (control and, by default, every stream channel) is on that
  one bidirectional stream ("stream 0"). TCP: one TLS stream; never datagrams
  or per-channel streams; the server sends PINGs (W3). MUST.

### D6. Key datagrams (`ordered_key_datagrams`)

- Offer: direct QUIC framed hello with `features` containing
  `ordered_key_datagrams` and not `stream_input_only`, and no `core`. The reply
  confirms by listing it (A3). Plain direct clients add `stream_input_only`
  (receivers that predate positive opt-in may otherwise assume mixed mode).
  MUST.
- KeyDatagram (client→server): `[1][channel u32][seq u64][bytes]`, total ≤ 1150
  bytes. EchoSyncDatagram (server→client): `[2][channel u32][ack u64][flags
  u8][payload]`, payload empty today. Each accepted KeyDatagram (duplicates
  included) is answered at once with an EchoSync carrying the current
  `(ack, flags)`. Undecodable datagrams ignored. Datagrams from read-only
  clients ignored. MUST [T: d6_ordered_key_datagrams].
- Clients resend an unacked key every 75 ms, up to 8 sends, then send the same
  number on the stream as INPUT_SEQ; the server must deliver each number once,
  in order, whichever path wins (W9). MUST.

### D7. Per-channel streams (`per_channel_streams`)

- Offer: direct QUIC framed hello (no `core`) with `per_channel_streams`; reply
  confirms. Then channel 0 stays on the bidirectional stream; for each other
  channel the server opens a **unidirectional** stream lazily on that
  channel's first frame and writes ordinary complete frames on it (no extra
  header; the frame's channel field routes it). A channel's CLOSE is written on
  its stream, then the stream is finished. Its priority follows focus. Replies
  on stream 0 and frames on a uni stream are not ordered relative to each
  other: clients buffer early frames for a pending attach reply (apps buffer up
  to 256 per channel). Event channels may also use a uni stream. MUST
  [T: d7_per_channel_streams_carry_whole_frames].

### D8. Named and read-only keys (`quic_clients`)

- Config array of tables `{name, token_sha256, read_only?}`; `token_sha256` is
  the SHA-256 of the raw token (64 hex, `sha256:` prefix and colons allowed,
  case-insensitive). Entries with an empty name, a repeated name, a bad digest
  or a repeated digest, and entries of the wrong shape (no `name` or
  `token_sha256`, a value of the wrong type), are left out with core.log
  `core: quic_clients[i] <why>: left out`; the other entries and the shared
  token still work. MUST.
- If config.toml is owned by another uid or is writable by group/others
  (`mode & 0o022`), all `quic_clients` are ignored (shared token unaffected):
  `core: ignoring quic_clients: config.toml is writable by others (mode 6xx)` /
  `... is owned by uid N`. Windows skips the check. MUST [T: d9].
- A named key: `hello.client = {"name", "read_only"}`; core.log line
  `core: quic client "<name>" connected from <ip:port>` (QUIC) or
  `core: tcp-tls client "<name>" connected from <ip:port>` (TCP); the name is
  Debug-quoted (`"`, `\\`, `\n` escaped). Other tools grep these. MUST
  [T: d8_named_and_read_only_keys].
- Read-only: only the A5 read-only method list; `terminal.attach` forced to
  observe; on stream channels only CREDIT and CLOSE are honoured; datagrams
  ignored; `hello` with `core` refused `forbidden` "a read-only key cannot dial
  in as a core". MUST [T: d8].

---

## 6. Pairing (R)

- Link: `regina://pair?v=1&n=<name>&id=<core id>&q=<host:port>…&t=<host:port>…&pin=<64 lowercase hex>&tok=<token>`.
  Values percent-encoded, keeping only `A-Za-z0-9-._~`. `q` (QUIC) and `t`
  (TLS-TCP) repeat, best first, at least one in total, at most 16 each. `tok`
  is the core's own `quic_auth_token` (nothing issued or stored). Readers:
  `+` decodes to space; `v`, `n`, `id`, `pin`, `tok` at most once; unknown keys
  ignored; `s` refused ("one-time pairing codes are not supported: run `rgn
  pair` on the server again"); `v` must be 1; name and id ≤ 256 characters
  without control or bidi characters; addresses 1-256 without whitespace;
  token 16-4096 bytes, printable, no whitespace; whole link ≤ 8 KiB. MUST
  [T: c12_pair_prints_the_link].
- `rgn pair [--host H]... [--no-qr] [--light] [--json]`: calls `server.status`
  (autostarts); needs a bound QUIC listener (`quic_cert_sha256` present) else
  `unavailable` "no direct listener is bound" (exit 5; the hint names the
  resolved config.toml path, says a managed setup may own that file, and the
  keys `quic_listen`, `quic_auth_token`, `tcp_listen`, then `rgn server
  restart` or `rgn pair --setup`) [T: c13]; reads `quic_auth_token` and
  `tcp_listen` from config.toml itself. Candidates: with `--host`, each host
  with the listener's port (IPv6 in brackets); a specific bound IP: that; a
  wildcard bind: interface addresses minus loopback/link-local, ranked tailnet
  (100.64/10, fd7a:115c:a1e0::/48), private v4, ULA, other v4, other v6, at
  most 3. JSON output `{uri, quic[], tcp[], core, warning}` (the warning says
  to treat it like a password). Human output: a QR code (EC level L, dense
  half blocks, inverted unless `--light`), the link, the dial list, the
  warning, and a loopback-only note. With a listener bound it writes
  nothing. MUST.
- No listener bound: `rgn pair` offers to set one up, only after an
  explicit yes: a `y/N` question when stdin and stdout are terminals (and not
  `--json`), or `--setup` / `--yes`; otherwise it stays the error above. The
  question says it writes config.toml, restarts the core and binds a UDP port.
  The setup never overwrites a value config.toml has: `quic_listen` is added
  when absent (`--listen IP[:port]`, else this computer's Tailscale address,
  100.64.0.0/10 on the `tailscale*` interface, else on a `utun*` tunnel or a
  nameless Windows adapter, never on another interface since that range is
  also carrier-grade NAT; a choice asked when there are several; port 4433 or the next free of 4433-4442; anything outside
  100.64.0.0/10 must be named with `--listen`, an IP literal), and
  `quic_auth_token` (32 bytes from the OS CSPRNG, hex) when absent; an
  existing token under 16 characters or a `quic_listen` that is not an
  IP:port is an error to fix by hand. The keys go in before the first table
  (every other line and comment kept, the result checked to parse to the same
  settings plus the new keys), the file is replaced atomically (a 0600
  temporary file, fsynced, renamed, the folder fsynced; removed when the
  write fails), mode 0600, its folder created 0700 (on Windows it keeps the
  permissions of the user profile it is in). Then the core restarts (`server.restart`, programs
  keep running), `rgn pair` waits up to 15 s for the listener and prints as
  usual. A config.toml that is a symlink (or in a symlinked folder), carries a
  `managed by` / `do not edit` comment, is read-only, another user's, or in a
  folder that is not writable is never written: the error's hint gives the
  lines to add (the token as a placeholder). `--dry-run` prints what would
  change (`{dry_run, config, changes, restart, quic_addr, note}`, the token
  `(redacted)`). The token is never printed except inside the link, where
  `rgn pair` always put it. SHOULD [T: c14, c15, c16, c17].
- After connecting, apps compare `hello.core.id` with the pairing `id`; a
  different id is a permanent "wrong core" error. MUST (stable core id, S2).

---

## 7. Events and documents (E)

### E1. Subscription

`events.subscribe {terminal?, children_of?, labels?, docs?}` → snapshot
`{seq, terminals[], channel? (framed)}` [fixtures/wire/api.events_subscribe.json].
Then notifications (no `id`) [T: a8, a9, a10, w14]:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":42,"type":"status","terminal":"t7","data":{...}}}
{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":42}}
{"jsonrpc":"2.0","method":"missed","params":{"seq":57,"terminals":[...]}}
```

- `seq` rises by exactly one per event, in order, per core process; restarts with
  the process. MUST.
- `heartbeat` every 15 s (`REGINA_HEARTBEAT_MS`) with the current `seq`, only when
  nothing is queued. The apps declare a line dead after 45 s of silence and on
  non-QUIC lines this is the only keepalive they get, so it MUST be well under
  45 s. MUST [T: a10].
- `missed`: a subscriber that fell behind (plain: 1024 queued events; framed:
  4 MiB) gets a fresh snapshot; drop events whose seq is not above it. A plain
  subscriber blocked on writes for 30 s is dropped. MUST.
- Filters narrow: `terminal`, `children_of`, `labels` (all must match), `docs`
  (names, `prefix*`). Naming only documents gives an empty terminal snapshot.
  Terminal, parent and label filters exclude doc events. MUST [T: a9].

### E2. Event types

| type | data | apply |
|---|---|---|
| `created` | whole `Terminal` record | add |
| `lost` | `{reason, exit_code, signal, finished_ms: null}` | kept terminal stays `live`; set these, clear `pid`, drop `foreground` |
| `restarted` | whole record | replace; reattach |
| `keep` | `{keep}` | set |
| `finished` | `{reason, exit_code, signal, finished_ms}` | `state:"finished"`, set these, drop `foreground`; a `status` clear comes just before |
| `removed` | `{}` | drop |
| `status` | `{status, records, reported}` | replace all three |
| `turn` | `{turn, state}` | set `turn` |
| `title` | `{title}` (at most four a second per terminal, T7) | set |
| `activity` | `{activity}` (0.1.41, at most four a second per terminal, T8) | set `activity` |
| `labels` | `{labels}` (+ `record` when it newly matches a label filter) | replace labels; add record |
| `name` | `{name}` | set |
| `size` | `{cols, rows}` | set |
| `foreground` | `{pid, name, argv, cwd}` or null (polled ~every 500 ms) | set |
| `command` | `{state: started\|finished, command}` (`ShellCommand`, from OSC 133 marks; added with `wait_command`) | set `running_command` / `last_command` |
| `ports` | `{ports, added, removed}` (polled ~2 s, only while someone subscribes) | nothing |
| `attached` / `detached` | `{viewer}` (ViewerView) | nothing |
| `forward` | `{change: added|removed|connections|state, local, url, machine, port, connections}` (+ `persist`, `state`, `reason` with `forward_persist`), no `terminal`; only for unfiltered subscribers | keep a forward list |
| `doc` | `{name, version}`, no `terminal`; `machine` when it comes from an added machine | re-read with `doc.get` |

All MUST (apps apply created, restarted, labels, removed, finished, lost,
status, turn, title, name, keep, size, foreground, doc; they ignore unknown
types). Terminals on added machines appear in the same stream addressed
`machine/tN`; a machine's line coming back re-sends changed ones as `created`
and gone ones as `removed`; forgetting a machine removes its terminals. A
machine's `missed` or (re)subscription is reported locally as `missed` to
unfiltered and document subscribers. MUST [fixtures/wire/api.event_*.json].

### E3. Documents

- `doc.get {name, on?}` → `{value, version}`; never written: `{value: null,
  version: 0}`. `doc.set {name, value, version, on?}` writes only if `version`
  matches and returns `{version}` (+1); a stale write fails kind `conflict`,
  the current version in the message, document unchanged. `value: null`
  deletes the value but keeps (and bumps) the version. MUST [T: a7].
- Names follow the terminal name rules (T2); each value ≤ 1 MiB of serialized
  JSON (larger: error). Values are opaque and returned exactly (unknown keys
  round-trip). The apps store their layout in `regina-app`. MUST.
- Persisted atomically in `<state>/docs.json` (S6), survive restart; a broken
  file is renamed `docs.json.bad` and the core starts with no documents. MUST
  [T: s6].
- Unfiltered subscribers get a `doc` event per change. MUST [T: a8].

---

## 8. Terminal semantics (T)

### T1. Ids

Address `t` + a digit 1-9 + symbols from the 30-symbol alphabet
`0123456789bcdfghjkmnpqrstvwxyz`, counting grouped by length: 1..9 → t1..t9,
10 → t10, 20 → t1b, 39 → t1z, 40 → t20, 279 → t9z, 280 → t100, 8380 → t1000.
Treat as opaque. "Id-shaped" = `t[1-9][alphabet]*` (`t14`, `t440s` yes; `t0`,
`t01`, `t1a`, `t1l`, `tmp` no). A persisted counter `next_id` (the next number
to hand out) means ids are **never reused**, across `rm`, pruning and restarts;
exhausted: `unavailable` "this core has used every terminal id". MUST
[T: a5, s7].

### T2. Names and labels

Names (terminals, documents, machines, cores): 1-32 of `a-z 0-9 - _ .`,
starting with a letter or digit, not id-shaped; error invalid_params
``bad name "X": use 1-32 of a-z 0-9 - _ . starting with a letter or digit, not shaped like an id (t7)``.
Unique among live terminals. `auto_name` makes `adjective-noun` not held by any
terminal (then `-N`). Labels: free `key=value`, never interpreted; the apps use
`regina.space`, `regina.tab`. MUST [T: a5].

### T3. States and reasons

`state`: `live` | `finished`. `screen`: `exact` | `inexact`. `reason`: null,
`spawn_pending`, `exited`, `killed`, `server_stop`, `host_shutdown`,
`holder_lost`, `stopped_by_restart`, `signaled`. End reason: kill in progress
→ `killed`; core stopping → `server_stop`; OS shutdown → `host_shutdown`; else
`exited`. A kept terminal whose program died by a signal without exit code is
`signaled` (a loss). While a live record has no pid but a reason, send, keys,
interrupt and attach fail `unavailable` "tN is lost, waiting for its new
shell", hint "retry after the restarted event". MUST.

### T4. Environment of programs

Built from the core's own environment (UTF-8 entries), then:
- removed: `SSH_CONNECTION`, `SSH_CLIENT`, `SSH_TTY`, systemd service variables
  (`INVOCATION_ID RUNTIME_DIRECTORY JOURNAL_STREAM SYSTEMD_EXEC_PID MANAGERPID
  MANAGERPIDFDID MEMORY_PRESSURE_* NOTIFY_SOCKET WATCHDOG_* LISTEN_*`), dead
  `DISPLAY`/`XAUTHORITY`/`WAYLAND_DISPLAY`, macOS `XPC_FLAGS`, and the core's
  own `TERM TERM_PROGRAM TERM_PROGRAM_VERSION COLORTERM REGINA_TERMINAL_ID
  REGINA_SCOPE REGINA_RUNTIME`; Linux: session variables refreshed from the systemd
  user manager;
- set: `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=ghostty`,
  `TERM_PROGRAM_VERSION=<vendored ghostty version, 1.3.2-dev>` unless given;
  then the caller's `env` (overrides anything except `OSC7577_TOKEN`, always
  stripped); `REGINA_SESSION=<core's>`
  if the core has it; `REGINA_TERMINAL_ID=tN`; `REGINA_TERMINAL_SOCKET=<core socket>`;
  `REGINA_SCOPE=<clock>-<32 hex>` (process sweep token, new per program);
  `PWD=<cwd as requested>`; `OSC7577_TOKEN=<32 hex>` when resume is available;
  `PATH` prefixed with a folder holding `rgn` (the binary's own folder
  if it already has both, else `<state>/bin/` with links; Windows `.cmd`
  shims containing `@setlocal DisableDelayedExpansion\r\n@"%REGINA_CLI_EXE%" %*\r\n`
  and `REGINA_CLI_EXE=<exe>`); macOS `LANG` when no locale is set.
- the record's `identity` is `"$TERM_PROGRAM $TERM_PROGRAM_VERSION"`.

Programs, agents and the CLI inside terminals rely on `REGINA_TERMINAL_ID` and
`REGINA_TERMINAL_SOCKET` (the CLI uses them as `caller` only when the socket
matches). MUST. Login records (utmp/wtmp) per config `login_records`
(`remote` default: only terminals another machine started; `all`; `off`),
written directly when allowed, else through the setgid `utempter` helper;
reported in the record's `login`. SHOULD [Q-6].

### T5. Keep, loss and recovery

`keep: true` (run `--keep`, `terminal.keep`): on a loss (`holder_lost`,
`stopped_by_restart`, `server_stop`, `host_shutdown`, `signaled`) the record
stays `live` without a program, `lost` is emitted, streams close with the
reason. A replacement shell starts after 1.5, 3, 6, 12, 30, then 60 s forever;
a replacement that ran ≥ 10 s resets the ladder to 1.5 s. Replacement: the
configured shell, unless `resume_rules` (first match on `program`, `path`,
`cwd_prefix`, `args_contains`) deny it, give a `command`, or allow an
authenticated OSC 7577 record (T8, kept on disk, so also after a reboot).
Its cwd: the last observed folder, else the start folder, else home, else
`/`. `restarted` is emitted with the whole record. An exit with a code and
an explicit kill are final. Server stop parks kept terminals; the next start
gives them fresh shells (or their recorded OSC 7577 command)
[T: s5_stop_ends_programs_but_parks_kept_terminals]. `restore_screen=true`
replays the old screen above the new shell with a dim separator line. MUST.

### T6. Retention

Finished records are kept 24 h (`REGINA_RETAIN_MS`) or while a live parent has not
seen their news; at most 500 finished; `rm: true` removes right after exit
unless a waiting parent still needs the code. `hidden_finished` counts the ones
`terminal.list` hides without `all`. MUST.

### T7. Queries the server answers

The server answers terminal queries for its programs so they work with no
viewer attached, and strips the answered queries from what viewers get
(MUST: a viewer must never get a query the server already answered, or the
program gets two answers). Answers:

| query | answer |
|---|---|
| DA1 `CSI c`, `CSI 0c` | `ESC[?62;22c` |
| DA2 `CSI >c` | `ESC[>1;10;0c` |
| XTVERSION `CSI >q` | `ESC P >\| <identity> ESC \` |
| DSR `CSI 5n` | `ESC[0n` |
| CPR `CSI 6n` / DECXCPR | the cursor position |
| colour scheme `CSI ?996n` | `ESC[?997;1n` dark, `;2n` light (from the viewer's bg luma (299r+587g+114b)/1000 < 128; none reported: dark) |
| `CSI 16t` / `CSI 18t` | cell size in pixels from FACTS (default cell 10x20 [Q-4]) / `ESC[8;rows;cols t` |
| kitty keyboard `CSI ?u` | the program's current flags |
| DECRQM `CSI ?n$p` | the mode's state |
| OSC 10/11/12 `?` | `ESC]1X;rgb:RRRR/GGGG/BBBB` + the query's own terminator; defaults fg `#ffffff`, bg `#282c34`, cursor `#ffffff`, else the size owner's FACTS |
| `OSC 7501;?` | `ESC]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth` |
| XTGETTCAP, DECRQSS, DA3, OSC 4 | as a VT would |

- Mode 2048 in-band resize reports are not generated by the server (viewers
  send their own as AUTOMATIC_INPUT). With mode 2031 on, a viewer colour change
  types `ESC[?997;1n`/`2n` into the program. MUST. Only the size owner's colours
  count (the most recently active viewer, W7): another viewer's FACTS wait until
  it is active again, and becoming the owner with other colours is a change. As
  in ghostty and the colour-palette-update spec, turning the mode on sends no
  report: the program asks with `CSI ?996n` or OSC 11. [T: w19]
- Kitty graphics (APC `G`) go to viewers; the server's own replies are dropped;
  for an image that expects an answer, DA1 replies following it wait until a
  non-observe viewer answered (or 100 ms). Duplicate kitty answers from several
  viewers are removed. SHOULD. `kitty_file_rewrite_roots` is parsed but has no
  effect in 0.1.39 (file rewriting never active) [Q-7]. MAY.
- Title from OSC 0/2 (`title` event when it changes, at most four a second per
  terminal: a change inside 250 ms of the last event is sent when the 250 ms
  are over, with the newest title; the record always has the newest). OSC 7
  and 52 are not interpreted (cwd comes from process inspection); OSC 9, 99,
  777, 9;4, 133 and 21337 feed `activity` (T8); OSC 133 also feeds the
  shell's commands (`terminal.wait {until: "command"}`, A5), with
  `agent_signals` on or off. MUST.

### T8. OSC 7501 status and OSC 7577 resume

- **OSC 7501** `ESC ] 7501 ; k=v[:k=v…] (BEL|ST)`: keys `state` (required:
  `idle working done blocked error clear`), `id`, `kind` (`permission question
  auth`, kept only when blocked), `progress` 0-100 (working/blocked), `app`
  (≤ 32 of `[A-Za-z0-9_.+-]`), `title` / `msg` (base64, ≤ 192 / 2048 decoded
  bytes, UTF-8 without controls). Whole sequence ≤ 4096 bytes, key ≤ 16
  chars, id ≤ 128 with ≤ 8 `/` segments of ≤ 32; violations drop the report.
  No id = root. `clear` without id clears all; with id removes it and its
  `id/…` children. ≤ 255 child records (a new one evicts the lexicographically
  smallest). `reported` true after any report. `turn` +1 each time the root
  leaves `working` (also on clear and exit). Events `status {status, records,
  reported}`, `turn {turn, state}`. Status comes **only** from OSC 7501: no
  screen heuristics. MUST [Q-4 for the legacy raw-mode leniency].
- **OSC 7577** resume records (`ESC ] 7577 ; body`, ≤ 8192 bytes, authenticated
  with `:mac=<64 hex>` = SHA-256 of `body_before_mac + ":" + OSC7577_TOKEN`,
  `time=` within ±60 s, owner process alive, same user, descendant of the root)
  name the command to resume a kept terminal (`argv` base64 list, `cwd`).
  Never shown in any reply; passes through to viewers unchanged.
  The newest record and the token are saved with the terminal (S3): they
  survive a core restart and a reboot, and a record is used once (the
  resumed program reports again). A record whose reporting process is gone
  while the terminal still prints output 2 s later is forgotten; a record
  whose folder is gone at resume time gives a shell [T: s9, s10, s11].
  `scripts/agent-resume` (Claude Code / Codex hooks) emits them. MUST [Q-5].
  The MAC stays SHA-256 over body and token (not HMAC): it is the Program
  Resume Protocol other terminals and the shell hook speak, a token-suffixed
  SHA-256 is not open to length extension, and the record is also bound to
  a live descendant process of the same user within 60 s. Accepted.
- **activity** (0.1.41, additive): the record's optional `activity`
  (`doing`, `doing_from`, `summary`, `waiting`, `notice`, `progress`; schema
  `Activity` in openrpc.json) is what the program says it does, finished or
  waits for, read only from structured signals: titles (spinner glyphs
  dropped), the OSC 7501 `msg`, OSC 99/9/777 notifications, OSC 9;4
  progress, OSC 133 C/D (a command of 30 s or more), OSC 21337, and
  `terminal.notify`. Never from screen text. Texts are one clean line,
  capped; bounded buffers. Event `activity {activity}`, at most four a second
  per terminal (the newest follows). `notice.seq` grows with each new notice;
  `notice.kind` is `done`, `waiting`, `error`, `command` or empty. Config
  `agent_signals = false` turns it off. Matrix and hooks:
  `docs/agent-notify.md`. SHOULD. Additive since: `activity.unasked_turn` (the
  last turn that finished with nobody typing into the terminal since the
  finish before: viewer keys, `terminal.send` and `terminal.keys` count,
  and input while a turn runs counts for the next turn too; focus and mouse
  reports and notes between agents do not) and `notice.unasked` (the same for a
  hook's `done` where no status is reported). A client does not tell such a
  finish; absent means asked. MAY.

### T9. Agent typing gates

- A person's draft: printable bytes +1, BS/DEL −1; CR, ^C, ^U (and the CSI-u /
  win32 forms) end it; bracketed paste CR, ESC CR, key releases and automatic
  input do not count. With an unfinished draft a `send` waits until the last
  key is `max(3 s, draft_wait)` old (default 60 s, 0 disables); after an
  ended draft 200 ms; otherwise 3 s of quiet (`notes_quiet`). MUST.
- Notes and tags: with config `notes` on (default), a send between two terminals
  that both report status is wrapped `<regina from="tN[ name]">TEXT</regina>`, and a
  child's end types a note into its parent. MUST (agents parse the tag).

### T10. Parking

A terminal with no output for `park_after` (60 s) may have its screen moved out
of memory (legacy: encrypted with a per-process key under `<state>/parked/`,
wiped at start). MAY: any memory-saving scheme; must be invisible to clients.

---

## 9. Core to core (M)

### M1. Dialing a machine

- Machine record (`machines.json`, S7): `name`, `target`, `via`, `temporary`,
  `session`, `id` (remote core id: the routing key), `host`, `version`,
  `keeps_running_after_logout`, `logout_linger_user`, optional `quic_addr`,
  `quic_cert_sha256`. MUST.
- ssh argv: `ssh [-S <ctlpath> -o ControlMaster=no] -o BatchMode=yes -o
  ConnectTimeout=10 -o ServerAliveInterval=15 -o ServerAliveCountMax=4 -T
  <target> <remote line>`; `user@host:PORT` is rewritten `ssh://user@host:PORT`.
  `rgn machine login` runs an interactive `ssh -o BatchMode=no -o
  ControlPersist=600 <target> exit` that later dials reuse. `--via CMD`: Unix
  `sh -c '<CMD> "$1"' sh '<remote line>'`; Windows CMD split
  CommandLineToArgvW-style plus the line as one argument. MUST.
- Remote line, byte-exact (MUST; the apps use the same for their SSH fallback):
  `sh -c 'p=$(command -v regina-core) || p=$HOME/.local/bin/regina-core; [ -x "$p" ] || p=$(command -v rgn) || p=$HOME/.local/bin/rgn; [ -x "$p" ] || { echo "regina-core is not installed here" >&2; exit 127; }; [REGINA_SESSION=<s> ]exec "$p" connect'`
  When no `regina-core` is found the line tries `rgn` (on PATH, then in
  `~/.local/bin`), so a machine still on the previous release answers through
  its `rgn` link.
  On Windows targets
  `cmd /d /c "if exist .\AppData\Local\Programs\regina-core\regina-core.exe (.\AppData\Local\Programs\regina-core\regina-core.exe connect[ --session <s>]) else (echo regina-core is not installed here 1>&2 & exit /b 127)"`.
- The dialer writes `{"jsonrpc":"2.0","id":1,"method":"hello","params":{"generation":1,"framed":true,"core":{"id","name"},"calls_you":"<its name for the remote>","features":[its feature list]}}`
  and takes the first stdout line that is JSON with `"id":1` (skipping banner
  lines; 20 s limit). Failures: exit 127 or `regina-core is not installed here`
  → `core_missing`; ssh auth messages → `needs_login`; `unsupported_generation`
  → `incompatible`; else `unreachable` with the last stderr line. MUST
  [T: m1 via a `--via` line].
- QUIC first: when the machine has `quic_addr` and `quic_cert_sha256` (learned
  from its hello on first connect, never updated) and the local config has a
  valid `quic_auth_token`, the dialer tries QUIC (D2-D4, hello with `core`,
  stream-only) and falls back to ssh/via silently. MUST.
  Accepted risk: the dialer presents its **own** `quic_auth_token` to the
  address the remote advertised, so a remote core (or whoever holds that
  address and the pinned certificate's key) learns the dialer's shared token.
  The certificate pin limits this to the machine first reached over ssh/via;
  setups that do not trust their machines that much use `quic_clients` named
  keys on the dialer instead of a shared token, or leave the remote without
  `quic_listen`.
- The remote `core.id` must equal the saved `id` (else "a different core answers
  there (<id>)"). `version` is refreshed on change. MUST.

### M2. Line protocol

Framed mode (W) on the dial stream. The far core PINGs every 2 s; the dialer
answers. The dialer gives the line up after `machine_timeout + 15 s` (45 s) of
total silence. Call ids from the dialer: 1 the hello, then even ids for
ordinary calls and odd ids for calls whose reply opens a stream (a late odd
reply carrying a `channel` nobody waits for is answered with CLOSE). On a
call's deadline or caller loss the dialer sends `$/cancelRequest`. MUST
(the far side must accept any ids; the parity rule is the dialer's own).
On connect the dialer flushes queued messages, reattaches relayed viewers and
sends `events.subscribe {}` for its mirror. MUST.

### M3. Feature gates on a line

| missing on the remote | dialer behaviour |
|---|---|
| `shell` | `terminal.run` without argv/line → `needs_update` |
| `put_chunks` | one whole `terminal.put`, bounded by `machine_timeout` |
| `deferred_history` / `resize_notifications` | the opt-in forced to false |
| `size_policy` | the opt-in forced to false (the far core keeps W7 for that viewer), `view` dropped, VIEW not forwarded |
| `automatic_input` | reply says false; losing it on reattach closes the stream |
| `regina_echo` | INPUT_SEQ forwarded as DATA |
| `forward_loopback_host` | `forward.add` with `host` → `needs_update` |

An `unknown_method` reply becomes `needs_update` "<m>'s rgn is older and has no
<method>", hint `rgn machine update <m>`. `terminal.run` across a hop always
sends `die_with_parent = !outlive_parent`. MUST.

### M4. Backoff and states

States: `connecting`, `connected`, `needs_login`, `needs_update`,
`unreachable` (`machine.list` adds `since_ms`, `why`). Plain failures back off
from 250 ms doubling to 30 s; `needs_login` waits 2, 5, then 10 min forever;
success resets; a dropped line that had been up redials immediately. Calls
during `connecting` wait up to `machine_timeout` (30 s), then fail
`unavailable` with "needs a login typed by a person" / "is unreachable: <why>"
/ "still connecting to <m>", or `needs_update`. A line lost mid-call:
`unavailable` "lost the line to <m> during the call"; a deadline miss
`unavailable` "<m> didn't answer within N s". MUST.

### M5. Routing and addresses

- Methods with `on` (`terminal.run`, `machine.exec`, `file.read`, `file.write`,
  `file.edit`, `file.read_bytes`, `file.write_bytes`, `doc.get`, `doc.set`,
  `project.icon`, `agent.theme`, `telegram.status`, `telegram.general.set`)
  route by `on` (removed before forwarding). Terminal methods route by the
  prefix before the first `/` of `terminal`: this core's id or name → local; a
  machine's name or id → that machine (the rest is forwarded, so `b/c/t1`
  sends `c/t1` to `b`); a peer's id or name → that peer; else
  `machine_unknown` ``unknown machine "x"``. MUST [T: m1].
- Reply addresses (`address`, `parent`, `terminal`, `from`, `removed`, recursively)
  are localized: `t7` from machine `box` becomes `box/t7`; `<our id or
  name>/x` becomes `x`; `<machine id>/x` becomes `<name>/x`. `doc.*` replies
  untouched. MUST [T: m1, m2].
- Deadlines: default `machine_timeout`; waits add their timeout; `machine.exec`
  adds its timeout + 5 s; a forwarded `terminal.send` has none. A waiting call
  survives a dropped line (a `terminal.run` is stamped with label
  `regina.run=<32 hex>` to find it again). MUST.

### M6. Peers (cores that dialed in)

- A framed hello with `core {id, name}` registers a peer, persisted in
  `peers.json` `{<core id>: {name, calls_me, outbox}}`. Its name is
  `clean_name(core.name)` unless it clashes (then the id). MUST.
- A peer sees only local terminals (`terminal.list` without machines;
  `events.subscribe` without mirrored terminals or core events), so two cores
  that added each other never echo. Its relative paths resolve from `$HOME`.
  It cannot add forwards (`denied`). `caller` from it is rewritten to
  `<peer name>/tN`. MUST.
- Calls back from the far core to `peer/tN` are limited to `terminal.send`,
  `terminal.get`, `terminal.read`, `terminal.wait`, and only for terminals that
  started work there (`afar` set); others `denied`. Notes to a parent on the
  dialer are `{"method":"notes","params":{"parent":"tN","text":…}}`; parent
  finished → `{"method":"$/orphaned","params":{"parent":"<dialer id>/tN"}}`
  (accepted only from a peer; kills `die_with_parent` children). MUST.
- Both come from another core, so both are checked (0.1.40): `notes` needs a
  parent with `afar` naming that core, is dropped when config `notes` is off,
  and carries only `<regina from="name/tN">finished: exited N | ended by
  signal N | reason</regina>` (rebuilt locally with the peer's name; anything
  else is `invalid_params`). `$/orphaned` reaches only children whose parent
  is one of that peer's own terminals (`<peer name>/tN`). MUST.
- A 0.1.39 machine sends its own notes instead: one or more joined by `\n`,
  each `<hc>name/tN[ label] exited (exit N | signal N | reason). [Last
  lines:\n…\n]Read: rgn read name/tN</hc>`, or a blocked or error note
  (`… See: rgn read …`). Each exit note becomes the sentence above, rebuilt
  from its checked parts (`tN`, how it ended; at most 64 per call); its label
  and the program's last lines are never typed, and blocked and error notes
  are dropped. The same checks apply (parent with `afar`, `notes` on). The
  parse does bounded work whatever the text: an address is looked for in the
  256 bytes after `<hc>`, a note's end in the 64 KiB after it (0.1.39 sends at
  most 20 last lines of 300 characters), and at most 256 openings are tried
  per call. MUST
  [T: m4_a_previous_release_machine_tells_a_parent_here_its_child_finished,
  with `REGINA_PREVIOUS_BIN`].
- The dialer sends a local `caller` as `<its core id>/tN` (as 0.1.39 does: a
  0.1.39 machine takes a bare `tN` for one of its own terminals); the far core
  strips that prefix (a bare `tN` is accepted too) and names the parent
  `<peer name>/tN`. MUST.

### M7. Relayed attach

- The relay negotiates the attach options against the line's features, opens
  the local channel paused, forwards the remote reply with the local channel
  and localized addresses. DATA, READY, HISTORY, HISTORY_END, RESIZE,
  PTY_STATE (ack translated) and CLOSE pass downstream in order; CREDIT,
  FOCUS, SCHED_FOCUS, RESIZE, FACTS, AUTOMATIC_INPUT, DATA, VIEW (only when
  `size_policy` was confirmed) and CLOSE pass upstream. Credit is end to end (the relay never grants on its own). MUST
  [T: m2_relayed_attach_and_events, m7a_viewer_size_policy_through_the_relay].
- Sequence translation: a relay renumbers INPUT_SEQ 1, 2, 3… per upstream
  attachment and maps acks back to the client's numbers (map ≤ 1024 entries);
  a hop without `regina_echo` gets DATA and the ack freezes. Each downstream
  seq forwarded at most once. MUST.
- Line lost: the relay sends READY(saved grid, 0) if missing and HISTORY_END
  (lines received) if history was open, `PTY_STATE(0,0)`, then DATA
  `\x18\r\n[line to <m> lost; reconnecting...]\r\n` (+ `[recent unconfirmed
  input may or may not have been delivered; not replayed automatically]\r\n`
  when relevant). The viewer stays open. MUST (the CAN prefix and staying
  open), SHOULD (the text).
- Reattach after reconnect: per terminal in parallel, viewers of one terminal in
  ascending activity order; params as saved plus `history:0, resumed:true,
  deferred_history:false, focused:<snapshot>`, and the viewer's latest VIEW
  state as `view`; transient errors retried 13
  times (50 ms doubling to 1 s); permanent errors (`finished`, `not_found`,
  `refused`, `invalid_params`) close; exhausted retries close with
  `{"reason":"reattach attempts exhausted; attach again"}`. Then resend RESIZE
  / FACTS if changed, SCHED_FOCUS for focus changes, flush buffered input.
  Input typed while disconnected: up to 4 KiB of whole frames; a chunk
  containing 0x03 clears the buffer; overflow closes with
  `{"reason":"disconnected input exceeded 4 KiB; buffered input discarded"}`.
  Input sent on a lost line is never replayed. MUST.

### M8. Puts, tunnels, forwards

- Puts to a machine: `put_begin/_chunk/_finish` (A5) with pieces sized to the
  link (4 KiB up to 1 MiB, ~350 ms each), one piece at a time per line; old
  cores get one `terminal.put`. MUST (protocol), MAY (sizing).
- `tunnel.open {port, host?, channel}` → `{channel, from}`: tunnel channels have
  bit 31 set, chosen by the dialer. The far side connects to its loopback
  (127.0.0.1 then ::1, 5 s each; `host` one of `127.0.0.1`, `::1`, `[::1]`).
  DATA both ways (≤ 16 KiB per read), 256 KiB credit each way, CREDIT after
  writing to the socket; empty DATA from the dialer or CLOSE `eof` from the far
  side half-closes; other CLOSE ends. Nothing listening: `refused` "nothing
  answers on port P here: …". MUST.
- `forward.add {on, port, host?, local?}` → `{local, url, machine, port, host?,
  connections, created}`; idempotent per (machine, port, host); listens on
  127.0.0.1 (or [::1]; `localhost` both) at the same port number when free and
  the machine is not this host, else an OS port; URL `http://127.0.0.1:L` /
  `http://[::1]:L` / `http://localhost:L`; refuses a forward onto itself
  (same `host_id`). `forward` events on change. MUST.
- Saved forwards (feature `forward_persist`, additive): `forward.add` takes
  `persist` (bool, default true; anything else is `invalid_params`). A saved
  forward is kept in `<state>/forwards.json` (S6) and made again when the core
  starts, on the same local address and port, before the machine's line is
  up. `persist:false`, and every forward to a `temporary` machine, lives only
  until the core stops. Asking again for an existing forward with `persist`
  true saves it. At most 64 forwards per core (`too_many`).
  - Each forward view gains `persist`, `state` and `reason`: `active`
    (listening, the line is up), `waiting` (listening, the line is down:
    `reason` "link down"; a new connection waits for the redial up to
    `machine_timeout`) or `failed` (its local port cannot be listened on, for
    example "port P is in use here"; retried 1 s, 2 s, ... up to 30 s apart
    until it binds or is removed; a `forward` event with change `state` when
    that changes).
  - The listener is not tied to the line: a line that drops (a network
    change) and redials (M4) leaves it bound, and new connections work again
    after the redial with no action. A connection open when the line drops is
    closed (EOF or reset); it does not survive (no resumable stream).
  - Loading: the file must be a regular file (not a link), owned by the
    core's user and writable by no one else, else it is ignored with a
    `core.log` warning. A file that does not parse is set aside as
    `forwards.json.bad`. Entries whose local address is not `127.0.0.1`,
    `::1` or `localhost`, whose `host` is not loopback, whose machine is gone
    (found by its id; by name only for an entry written without an id, so a
    machine added later under a removed one's name does not inherit its
    forwards), past the first 64, or that repeat one are dropped with a log
    line. Removing a machine drops its saved forwards; renaming it keeps
    them. A new forward does not take a local port a saved one still waits
    to bind again. Loopback is shared by every local user: any of them can
    connect to a forward's port, and one can bind a saved forward's port
    first while the core is down (the forward then shows `failed`). That is
    no different from a forward made by hand. MUST [T: m6].

### M9. Install and update over the line

`machine add --install` / `machine update`: probe `uname -sm`; copy this binary
when OS and CPU match, else download this version's release for that target;
upload with `head -c N` to `$HOME/.local/bin/.regina-core.new.$$`, check size
(exit 3) and `--version` (exit 4), `mv` over `regina-core`, add `rgn`
links only where no such command exists, run `[REGINA_SESSION=s] regina-core server
restart` (a planned handover there), print `--version`. Windows: scp the zip
and `install.ps1`, run `powershell -NoProfile -ExecutionPolicy Bypass -File
regina-install.ps1 regina-install.zip [session]`. MUST (the remote must end up with
`~/.local/bin/regina-core`), MAY (mechanics).

---

## 10. Command line (C)

### C1. Output and modes

- JSON output when stdout is not a terminal or `--json` was given (and no
  `--table`): exactly one compact JSON line on success, exit 0. Otherwise human
  text. Exceptions that print raw output even when piped: `run` (waiting),
  `read` (text), `exec`, `file read`. MUST [T: c2, c5].
- Errors: JSON mode prints one line on stderr `{"error":{"kind","message","hint"}}`;
  human mode `error: <message>` and, if non-empty, `hint: <hint>`. `cancelled`
  prints nothing. Argument parse errors are clap's own (exit 2) unless stdout is
  piped or the word `--json` appears anywhere in argv: then the JSON form with
  kind `usage`, hint ``see `rgn --help` ``. The app parses `/error/message`
  and `/error/hint`. MUST [T: c3].
- Short terminal row (`ls --json`, `run --bg`): `address`, `name`, `template`,
  `parent`, `state`, `turn`, `exit_code`, `signal`, `reason`, `cwd` (launch cwd)
  when non-null; `status` (the word); `agent` always (status app, else argv[0]
  basename, possibly ""); `where` (label `where`). `ls --json` is
  `{"terminals":[rows], "hidden_finished":N}` plus `machines` when any.
  MUST [fixtures/wire/cli.*.json].

### C2. Exit codes (MUST)

| code | when |
|---|---|
| 0 | success; every `wait` result (timeout too); `send --wait`; attach ending (detach, finished, core lost); `events`/`connect` ending; `server stop` with no core; help/version; `run` ending blocked/idle; `run --json`, `exec --json` whatever the child did |
| 1 | any other error kind (`internal`, `refused`, `unknown_method`, `forbidden`, `needs_login`, ...); `run`/`exec` child ended with neither code nor signal |
| 2 | `usage` (incl. parse errors) |
| 3 | `not_found` |
| 4 | `machine_unknown` |
| 5 | `unavailable` (cannot start/reach the core, lost) |
| 6 | `invalid_params` |
| 7 | `needs_target` (no terminal given and none can be picked) |
| 8 | `config` (bad config.toml, bad `detach_key`) |
| 9 | `blocked` |
| 10 | `status_mismatch` |
| 11 | `finished` |
| 124 | `run` (waiting) still running at its timeout; `exec` timed out |
| 128+N | `run`/`exec` child killed by signal N |
| c | `run`/`exec` child exit code c (without `--json`) |
| 130 | `cancelled` (picker) |

[T: c3, c6, c7, c12]

Observed on release 0.1.39 and kept: a waiting `run` prints no note on exit 0,
`[rgn] tN exited (exit n)` on exit n, `[rgn] tN ended by signal N` (exit
128+N), and on its timeout `[rgn] still running as tN: rgn wait tN, rgn read tN`
(exit 124); `run --json` prints the short row plus `output` and `wait`, exit 0.
With no terminal given and none to pick, `needs_target` says `which terminal?
t2 t5` (the live ones) or `no terminal given, and none are live`, hint `pass an
address like t7 or a name`.

### C3. Commands

| command | API | notes (all MUST unless said) |
|---|---|---|
| bare `rgn` | `terminal.list` | piped: the list plus `"commands":[…]`; tty: picker, then attach (MAY) |
| `run --in <t> [--bg] [--timeout S] [--] cmd…` | `terminal.command` + `terminal.wait {command}` | types the command (argv words shell-quoted, one word as is) into that shell; waits for it and exits with its `$?` (124 at the timeout); `--bg` prints the run id `t#N` (piped: `{"run","terminal","command"}`); the other run flags are usage errors |
| `run [opts] [--] argv…` | `terminal.run` | `--name --auto-name --cwd --on --label K=V --parent --no-parent --no-notify --outlive-parent --rm --keep --bg --timeout S`; one argv word with spaces or shell signs is sent as `line`; relative `--cwd` made absolute (logical `$PWD`); `caller` = `$REGINA_TERMINAL_ID` (when `REGINA_TERMINAL_SOCKET` matches) else `ppid:<pid>`. Waiting (default): prints the output, then `[rgn] <note>` lines; exit per C2. Template trailing `--flags` after the task are lifted out. [T: c5, c6] |
| `ls [--all] [--label] [--table]` | `terminal.list` | [T: c5] |
| `get [t] [--methods\|--process]` | `terminal.get` / `describe` / `process` | |
| `attach [t] [--observe] [--history N]` | framed `terminal.attach` | raw tty; detach key config `detach_key` (default `ctrl+\`); prints `[detached from t]`, `[t finished: reason]` or `[lost the core; it keeps t running: rgn attach t]` on stderr; exit 0; no tty and no `--observe`: usage. Answers PING. Rewrites `ESC[?1004l`→`h`, strips `?9001`. |
| `read [t] [--lines N] [--format]` | `terminal.read` | text to stdout + `\n[rgn] <note>` |
| `kill`, `rm`, `label`, `rename`, `keep [--off]` | same-named methods | |
| `send <t> <text> [--force] [--if] [--wait]` | `terminal.send` | [T: c11] |
| `keys <t> <keys…>`, `mouse`, `interrupt` | same | [T: c11] |
| `wait [t] [--children any\|all] [--output X] [--timeout S] [--exit-code]` | `terminal.wait` | exit 0; `--exit-code`: the program's code as `run` (C2), 124 at the timeout |
| `wait (<t> --command \| <t#N>) [--timeout S] [--exit-code]` | `terminal.wait {until: "command", command?}` | `--exit-code`: the command's `$?` (1 when it ended with no code), the shell's own code when the shell ended first, 124 at the timeout |
| `shell-integration bash\|zsh\|fish` | local | prints `scripts/shell-integration/regina.<shell>` (OSC 133 marks) for the shell's rc file |
| `put <t> <file>` | `terminal.put` | prints the landing path |
| `ports [t] [--udp]` | `terminal.ports` | |
| `exec [--on] [--cwd] [--env] [--timeout] [-i] argv…` | `machine.exec` | prints stdout/stderr exactly, exits with the code; `-i` sends stdin (≤ 8 MiB) [T: c7] |
| `file read\|write\|edit`, `cp a b` | `file.*` | `--bytes` streams `file.read_bytes`; `m:path` sides [T: c10] |
| `forward add\|ls\|rm` | `forward.*` | `add --on M <port> [--host H] [--local 127.0.0.1\|::1\|localhost] [--no-persist]`; `ls` shows each forward's state and reason |
| `templates`, `events`, `clients`, `whoami`, `schema`, `call <m> [json]` | the API | `events` piped: first line the subscribe result, then each notification line verbatim (NDJSON) [T: c9] |
| `script <file.lua> [args]` | client-side Lua 5.4 over the API | MAY [Q-8] |
| `server start\|stop\|status\|restart [--fresh]` | `server.*` | start idempotent; stop never autostarts and with no core prints `{"stopped":false}`; restart waits up to 30 s then status (autostarts); `--fresh` sends the caller's environment (needs `restart_environment`) [T: c2] |
| `update [--version X] [--from F] [--force]` | local | the app runs `update --json [--version X]` and reads `now` (H8) |
| `machine add\|ls\|login\|update\|rename\|rm` | `machine.*` | the app runs `machine add --json [--install] [--name N] (--via CMD \| -- TARGET)` and reads `name` [T: m1] |
| `pair [--host H] [--no-qr] [--light] [--setup\|--yes] [--listen IP:PORT] [--dry-run]` | R | [T: c12-c17] |
| `connect [--session S]` | stdio | (C5) [T: c8] |
| `whoami [--on m]` | `server.whoami` | adds the caller's user/host/ssh facts |

### C4. Autostart

Every command that calls the API starts a core when none answers, except
`server stop`, `--help`/`--version`, `update` when already current, and
(Windows) `server status`. Procedure: try to connect; if `core.lock` names
another socket that answers: `unavailable` "the core listens at X, but this
shell looks at Y"; create dirs (0700); spin on `core.lock` (10 ms steps, 15 s)
until it is free; spawn `<this exe> serve` detached (env minus `REGINA_SCOPE` and
`OSC7577_TOKEN`, plus `REGINA_RUNTIME=1`; stderr appended to `<state>/core.log`;
Linux with a systemd user manager: a transient `systemd-run --user` unit, H3;
macOS: a one-shot launchd job; else `setsid`); poll the socket every 10 ms up to
15 s ("core did not start within 15 s"). The desktop app runs `server start`
and gives it 8 s. MUST [T: c4_autostart_from_any_call].

### C5. `rgn connect`

Connects (autostarting) and copies bytes both ways unchanged, stdout
unbuffered. Counts plain replies owed: blank lines and notifications get none,
everything else (invalid JSON included) one. After `events.subscribe` or a
framed `hello` it pumps raw. On stdin EOF it half-closes and keeps relaying
until the core closes (Windows: until owed replies arrived). Exit 0; connect
errors exit 5. `--session S` sets `REGINA_SESSION`. MUST [T: c8, m1].

---

## 11. On-disk state and config (S)

General: every state file is written atomically (`<name>.tmp` beside it,
`O_NOFOLLOW`, mode 0600, fsync, rename). JSON files carry **no version
field**; readers ignore unknown fields; missing optional fields take defaults.
A corrupt state file is renamed `<name>.bad`, logged, and the core starts
without it (release 0.1.39 refused to start on most of them) [Q-3].
Rule for the new server: it MUST read every file below as written by 0.1.39
and SHOULD write files 0.1.39 can read back (keep every field 0.1.39
requires), so a downgrade keeps working [Q-2].

### S1. config.toml (TOML 1.1; never written by the server)

The core never writes it. Two commands may add keys it lacks, never changing
a value it has: `rgn pair --setup` (R) and `rgn migrate` (H9), mode 0600.


Unknown keys are ignored; any type or syntax error makes the whole file invalid
(kind `config`, message `<path>: invalid configuration at line L, column C`,
never quoting content; hint `fix ~/.config/regina-core/config.toml`). A broken
file: `terminal.run` returns the error; listeners do not bind; other settings
fall back to defaults. MUST [T: c3_bad_session_and_bad_config].

| key | type | default | effect | level |
|---|---|---|---|---|
| `shell` | string[] | `$SHELL` or `/bin/sh` (+`-l` on macOS) | new shells and kept replacements; empty is an error | MUST |
| `detach_key` | string | `ctrl+\` | `ctrl+<a-z@[\]^_>`, CLI attach | MUST |
| `wait_timeout` | seconds | 180 | default wait timeout | MUST |
| `notes` | bool | true | notes to parents and `<regina from>` tags | MUST |
| `notes_quiet` | seconds | 3 (`REGINA_QUIET_MS`) | quiet before typing | MUST |
| `agent_signals` | bool | true | read agent signals (OSC 9, 99, 777, 9;4, 133, 21337) into `activity` (T8); titles and statuses are read either way | SHOULD |
| `telegram` | bool | true | the Telegram bridge (`docs/telegram-bridge.md`); `false`: no bot is polled and every `telegram.*` method answers `disabled` | SHOULD |
| `draft_wait` | seconds | 60 (`REGINA_DRAFT_MS`) | draft hold; 0 off | MUST |
| `headless` | `"COLSxROWS"` | `200x120` | size with no viewer | MUST |
| `size_away` | seconds | 300 (`REGINA_SIZE_AWAY_MS`) | accepted and unused since 0.1.48 (0.1.47: how long a `hidden` size-policy holder kept the size, W7a) | MAY |
| `history_mb` | float | 5 | scrollback per terminal (MiB) | MUST |
| `raw_ring_mb` | float | max(4, history_mb) | legacy raw output ring | MAY |
| `park_after` | seconds | 60 | idle before parking; 0 off | MAY |
| `restore_screen` | bool | false | replay old screen above a kept terminal's new shell | MUST |
| `socket` | string | P4 | client socket override | MUST |
| `machine_timeout` | seconds | 30 | call and line-silence timeout for machines | MUST |
| `quic_listen`, `tcp_listen` | `"IP:port"` | none | D1; read at start | MUST |
| `quic_auth_token` | string | none | D4; also the token this core presents when dialing a machine's QUIC address and the one `rgn pair` embeds | MUST |
| `quic_clients` | array of `{name, token_sha256, read_only?}` | [] | D8; `name` and `token_sha256` required: an entry missing one, or with a value of the wrong type, is left out on its own (D8 log line), the rest of the file stays valid; a `quic_clients` that is not an array breaks the file | MUST |
| `login_records` | `remote`\|`all`\|`off` | `remote` | T4 | MUST |
| `resume_rules` | array of `{program?, path?, cwd_prefix?, args_contains?, allow?, command?}` | [] | T5 | MUST |
| `kitty_file_rewrite_roots` | string[] | [] | parsed, no effect in 0.1.39 | MAY |

The desktop app reads top-level `quic_listen`, `tcp_listen`, `quic_auth_token`
and `socket` with a minimal line parser (`key = "basic string"`, stops at the
first `[table]`): keep them top-level. MUST.

### S2. `core.json` (identity)

Pretty JSON `{"id": "<32 lowercase hex>", "name": "<name>", "machine_id": "<os machine id>"}`
(`machine_id` omitted when unknown). Created on first start (`id` = 16 random
bytes; `name` = hostname's first label lowercased, characters outside
`[a-z0-9-_.]` → `-`, leading non-alphanumerics trimmed, ≤ 32, `local` if still
invalid). Never renamed on hostname change. If the saved `machine_id` differs
from the current one (cloned disk): log `core: this disk came from another
machine: a new identity, its terminals forgotten`, delete `terminals.json`,
`peers.json`, `screens/`, `files/`, `execs/`, write a new id (keep
`machines.json`, `docs.json`, the QUIC key). A file without `machine_id`
adopts the current one and keeps its id. The desktop app reads `id` and
`name`. MUST [T: s1, s2, s7]. OS machine id: Linux `/etc/machine-id`, macOS
`IOPlatformUUID`, Windows `MachineGuid`.

### S3. `terminals.json` (registry)

Compact JSON `{"next_id": u32, "holder": string|null, "terminals": {"<decimal
id>": record}, "drafts"?: {...}, "replies"?: {...}}`. Record fields (see
`fixtures/state/terminals.json` for a real one): required `address`, `labels`,
`argv`, `cwd`, `state`, `created_ms`, `screen`, `cols`, `rows`; nullable
`name`, `pid`, `exit_code`, `signal`, `reason`, `finished_ms`; defaulted
`keep`, `restart_after_ms`, `restart_delay_ms`, `program_started_ms`,
`identity`, `status`, `status_ms`, `turn`, `reported`, `title`, `parent`,
`notify`, `die_with_parent`, `rm`, `news`, `seen`, `noted`, `seen_ms`,
`template`, and (omitted when empty) `last_cwd`, `last_foreground_argv`,
`restart_env`, `records`, `first_task_turn`, `told_parent`, `printed`,
`full_screen`, `win32_input`, `scope` (sweep token), `resume` (OSC 7577 state
`{token, argv?, cwd?, pid?}`: the token the running program was given and its
last verified record, kept so a core restart and a reboot both still resume
it; never in an API reply. The legacy server wrote
`{token, user, root, words, launch, rearmed}`: its latest outermost
`words[].record` is read as the record), `first_message`, `holder`
(holder instance), `submit`, `stop`, `paste_gap_ms`, `foreground`, `afar`
(machine ids), `login`. `drafts`/`replies` are only written for a planned
handover. Saved within 2 s of a change; acknowledged API mutations wait for
the flush (up to 10 s). MUST (read all; preserve ids, finished records,
`next_id`) [T: s7]. Exact private-field semantics are MAY for the new server
except where H2 adoption needs them [Q-1].

### S4. `docs.json`

Compact JSON `{"<name>": {"value": <any>, "version": u64}}`; written
synchronously on every `doc.set`. Corrupt: renamed `docs.json.bad` (overwriting),
log `core: cannot load documents, starting empty: <e>`. MUST [T: a7, s6, s7].

### S5. `screens/<address>.snap`

The last screen of a finished terminal (served by `terminal.read`) and, at a
planned handover, every live screen. Format: a libghostty-vt snapshot
(`GHOSTSNP` + u16 version 1, then `[tag u16][len u32][crc32c u32][payload]`
records; spec in the vendored Ghostty `src/terminal/snapshot/snapshot.ksy`),
decodable only by the same Ghostty version; undecodable means "no screen".
[Q-1] decides whether the new server reads/writes this format
[T: s8_reads_a_legacy_saved_screen].

### S6. Other files

| path | content | level |
|---|---|---|
| `core.lock` | P8 | MUST |
| `core.log`, `holder.log` | stderr of core and holders, appended, no rotation, no timestamps | MUST (location), S9 |
| `machines.json` | pretty JSON array of machine records (M1); read by the desktop app (`name, target, via, temporary, session, id, quic_addr, quic_cert_sha256`) | MUST [T: m1, s7] |
| `peers.json` | `{<core id>: {name, calls_me, outbox[]}}` | MUST |
| `forwards.json` | `{version: 1, forwards: [{machine, machine_id, port, host, local_addr, local, created_ms}]}`, mode 0600, written atomically: the saved forwards (M8) | MUST with `forward_persist` [T: m6] |
| `quic-cert.der`, `quic-key.der` | D2 | MUST |
| `telegram.json`, `telegram-tokens.json` | the Telegram bridge (A5): its switches, links by terminal address, each bot's update offset, sent message ids, held messages; and the bot tokens, apart. Both mode 0600, written atomically, read only when owned by the user | SHOULD |
| `restart-env.json` | H5 | MUST for cross-version restart [Q-1] |
| `resume-<id>-<32hex>.json` / `.claim` | `{argv, cwd, shell}` ≤ 128 KiB, mode 0600, for `__resume` | MUST if kept terminals must resume across a swap |
| `files/tN/` | uploads (A5 `terminal.put`); part files `.rgn-put-<hex>` swept at start | MUST (paths returned to clients) |
| `holder-pipes` | Windows: the holder pipes this session's cores started, one per line, pruned at adoption (a second source besides listing `\\.\pipe\`, which not every Windows-compatible system supports) | MAY |
| `file-copies/`, `execs/`, `parked/`, `bin/` | internal (copies in flight, exec sweep tokens, parked screens, CLI links for PATH) | MAY |

### S7. Templates

`<config dir>/templates/<name>.md`, read fresh on each use. Must start with
`---\n`; frontmatter until `\n---`; lines `key: value` (first colon; no YAML,
quotes literal). Keys: `command` (required, run as `sh -c`), `description`,
`ready` (`quiet` = wait for quiet; else wait for a status report, 60 s
`REGINA_READY_MS`), `submit`, `stop`, `paste_gap_ms`; others ignored. Body = the
first message, joined with the task by a blank line. Errors: kind
`invalid_template`. `templates.list` → `{templates[{name, description, command}]}`
(a broken one is listed with its error). MUST [T: a12].

### S8. Logs other tools parse

Exact lines (MUST): `core: quic client "<name>" connected from <addr>`,
`core: tcp-tls client "<name>" connected from <addr>` (D8). Everything in
core.log is prefixed `core: ` (holder.log: `holder: `). Other lines worth
keeping verbatim (SHOULD): `core: ignoring quic_clients: config.toml <why>`,
`core: refusing to bind quic_listen|tcp_listen "<v>": …`, `core: cannot bind
quic_listen "<v>": <e>`, `core: this disk came from another machine: …`,
`core: cannot load documents, starting empty: <e>`, `core: a client stopped
reading its replies: disconnected`, `core: <m> sent nothing for N s: line
given up` [T: d8, d9, d10, s2].

---

## 12. Process model, services, upgrade (H)

### H1. Processes

- One core per session (`serve`), holding `core.lock`. Programs are children of
  **holder** processes (`hold --socket <path>`), not of the core, so a core
  restart or update never ends them. A holder owns many PTYs; one "current"
  holder per core takes new terminals; holders of another build are told to
  drain and exit when empty. A holder with terminals and no core for 3 s
  (`REGINA_HOLDER_GRACE_MS`) starts `<its exe path> serve` (backoff 3 s doubling to
  60 s); with no terminals it exits. MUST (the property: programs survive core
  restarts and core crashes) [T: s3, s4].
- `server.status.holders[]` lists `{instance (32 hex), pid, terminals,
  current}`. MUST (shape).

### H2. Holder protocol (cross-version adoption) [Q-1]

Needed only if a new core must adopt the programs of a running 0.1.39 holder
(an in-place upgrade without killing terminals) or a 0.1.39 core must adopt
new holders (downgrade). Stream socket (P5), frames
`[kind u8][terminal u32][len u32][payload]`, ≤ 16 MiB, unknown kinds ignored,
control payloads compact JSON, I/O payloads raw.

| core→holder | | holder→core | |
|---|---|---|---|
| 1 HELLO | `{"version":1,"tail_offsets":true}` | 101 WELCOME | `{version, instance, pid, build, login_session?, draining, previous: none\|handover\|crash, terminals[{id, pid, cols, rows, exit (null if running), raw_offset, saved_offset, termios_flags?}]}` |
| 2 SPAWN | `{argv, env, cwd, cols, rows, login?}` | 102 TAIL | raw tail (≤ 1 MiB) per WELCOME terminal, in order |
| 3 INPUT | bytes | 103 OUTPUT | PTY bytes |
| 4 RESIZE | `{cols, rows}` | 104 SPAWNED | `{pid, login?}` (SPAWN of a known id answers SPAWNED again) |
| 5 SIGNAL | `{signal}` (Unix numbers) | 105 SPAWN_FAILED | `{error}` |
| 6 RELEASE | forget the terminal, hang up leftovers | 106 EXITED | `{code, signal}` after output drained |
| 7 GOODBYE | `"handover"` or `"shutdown"` | 107 BYE | |
| 8 FOREGROUND | ask foreground pgid | 108 FOREGROUND_IS | `{pgid}` (-1 none) |
| 9 DRAIN | take no new terminals | 109 TERMIOS | 1 byte flags (bit0 ECHO, bit1 ICANON), on change |

The newest HELLO owns the holder (an older connection is cut). GOODBYE
handover: the holder records `saved_offset`, sends BYE, keeps programs. GOODBYE
shutdown: SIGKILL every program group, BYE, flush ≤ 5 s, exit. The adopting
core: lists holder sockets, HELLO each, reads WELCOME and TAILs, keeps
terminals the registry says are live with `holder == instance`, kills and
releases the rest, finishes registry terminals no holder has
(`stopped_by_restart`, or pending if kept), rebuilds each screen from
`screens/<a>.snap` plus the tail after `saved_offset` (`exact`) or from the
whole tail (`inexact`, plus a rows-1-and-back resize nudge to make programs
redraw), and DRAINs holders whose `build` differs from its own.

### H3. Linux service integration

No unit files are installed or enabled; nothing starts at boot. When the
runtime dir is `/run/user/<uid>` and `/run/user/<uid>/systemd/private` exists,
cores and holders are started as transient user units:
`systemd-run --user --quiet --collect --service-type=exec (simple before 240)
--unit regina-serve-<8hex>|regina-hold-<8hex> -p EnvironmentFile=/run/user/<uid>/<unit>/environment
-p RuntimeDirectory=<unit> -p RuntimeDirectoryMode=0700 -p RuntimeDirectoryPreserve=restart
-p WorkingDirectory=<cwd or /> -p KillMode=process -p StandardOutput=null
-p StandardError=append:<state>/core.log|holder.log -p OOMPolicy=continue (≥243)
-p UnsetEnvironment=…`, with a per-state-dir ordering guard unit
`regina-shutdown-<FNV-1a-64 of the state path, 16 hex>.service` (cores `After=`,
holders `Before=`) so at shutdown the core hands over before holders stop.
Each holder is its own unit (killing the core's unit never touches programs).
The core runs `loginctl --no-ask-password enable-linger -- <user>` once if no
linger file exists, and reports `keeps_running_after_logout` /
`logout_linger_user` (true if `/var/lib/systemd/linger/<user>` exists; false
only when logind's `UserStopDelayUSec` is finite; else null; null until the
first check; rechecked every 60 s). Without a user manager: plain `setsid`
spawn and the stderr note `rgn: no systemd user manager here: the core ends
with whatever started it`. MUST (KillMode=process semantics: programs outlive
the core's unit; linger fields), SHOULD (unit names).

### H4. macOS and Windows

- macOS: the core is started as a one-shot launchd job in `gui/<uid>`
  (label `app.regina.core.<pid>.<nanos>`, `ProgramArguments [exe, --regina-launchd]`,
  `AbandonProcessGroup`, stderr to core.log), handing over env and rlimits
  through a private socket (JSON `{env:[[k,v]…], limits:[[res,soft,hard]…]}`,
  ack byte 0x01), unless started over SSH. Bundle `Regina Core.app`, bundle id
  `app.regina.core`, installed under `~/.local/share/regina-core/` (`current`,
  `active/`, `versions/`), entry links in `~/.local/bin/`. Codesign team
  `2W9652Q7QR`. MUST for installed Macs [Q-9].
- Windows: no service, scheduled task or Run key; started on demand. Named pipes
  (P4, P9), ConPTY (`conpty\conpty.dll` beside the exe if present), one job
  object per terminal (programs die with their holder on Windows), installed
  to `%LOCALAPPDATA%\Programs\regina-core`. `server status` never autostarts.
  MUST. Cores and holders start with no console window, in their own process
  group and, when the job they run in allows it, outside that job. A client
  talks only to a pipe whose server process runs as the same user. With no
  signals, a holder types Ctrl+C for SIGNAL 2 and ends the terminal's job for
  every other number (EXITED then says `{code: null, signal: N}`); FOREGROUND
  answers -1; TERMIOS is always 0; no login records. The default shell is
  `$SHELL`, else `%COMSPEC%`, else `cmd.exe`. `machine.exec` at its timeout
  ends the child's process tree. `server.whoami`'s caller `uid` is null.

### H5. Restart and handover

`server.restart {environment?}` (and SIGTERM to the core) is a planned
handover: GOODBYE handover to every holder, save every screen and the registry,
exit 0; programs keep running; the next core (started by the CLI's follow-up
`server.status`, any autostart, or a holder after 3 s) adopts them with
`screen:"exact"` [T: s3, s4]. `restart-env.json` `{machine_id, boot_id,
written_ms, vars: [[{"Unix":[bytes]}, {"Unix":[bytes]}], …], fresh}` passes the
environment to the next core (valid 3 min, same machine and boot; local keys
`HOME XDG_* REGINA_SESSION REGINA_SOCKET …` come from the new launcher). `environment`
requires `PATH` (else invalid_params). MUST (programs and screens survive a
restart), [Q-1] for the file formats.

### H6. Stop and signals

`server.stop`: refused `unavailable` "the core is restarting" during a restart;
kills every live terminal (HUP, 500 ms, TERM, 500 ms, KILL, 2 s), GOODBYE
shutdown to holders, finishes non-kept terminals as `server_stop`, parks kept
ones, replies `{"stopped":true}`, removes the socket, flushes, exits 0
[T: c2, s5]. SIGTERM = handover (above). SIGHUP/SIGINT to the core are not
handled (holders see a crash and restart a core; screens come back `inexact`).
The holder installs no handlers. After a holder is lost the core sweeps
processes carrying its terminals' `REGINA_SCOPE` (HUP, TERM, KILL), skipping any with
`REGINA_RUNTIME=1`. MUST.

### H7. Updates and packaging

- `rgn update [--version X] [--from F] [--force]`: manifest
  `$REGINA_RELEASES_URL` (default `https://github.com/patcito/regina/releases`) +
  `/latest/download/regina-core.json` or `/download/v<X.Y.Z>/regina-core.json`, schema `{version,
  generation, notes?, targets{"<os>-<arch>": {url, sha256}}}`; archives
  `regina-core-<target>.tar.gz` (Windows `.zip`) containing `regina-core`, `rgn`
  link, `LICENSE`, `THIRD-PARTY-NOTICES` (macOS also the app bundle;
  Windows `regina-core.exe` and a copy `rgn.exe`, plus `conpty/` when shipped).
  On Windows the running binary cannot be replaced, only renamed: the swap moves
  `regina-core.exe` and `rgn.exe` aside to `.regina-core.old.<pid>.<name>`
  (deleted by the next update) and copies the new one over both. Generation ≠ 1 refused without `--force`. Refused when a
  package manager owns the binary (`/Cellar/`, `/nix/store/`, `/mise/installs/`,
  or an unwritable folder: `installed_by` in `server.status`). Swap: copy to
  `.regina-core.new.<pid>`, check `--version`, rename over, restart a running
  core. JSON output `{path, was, now, restarted, pid, release?}` or up to date
  `{release, now, updated:false}`; `now` is `rgn <version>`. MUST (the app
  parses `now`) [Q-10 for the release URL].
- Each release also publishes `regina-core.json` (above), `install.sh` and
  `install.ps1`, all listed in `SHA256SUMS.txt` and written from the core
  archives by `scripts/release-installers.sh`. The app's "install core" runs
  `curl -fsSL $REGINA_RELEASES_URL/latest/download/install.sh | sh` (Windows:
  `irm …/install.ps1 | iex`); `install.sh` picks `regina-core-<os>-<arch>.tar.gz`,
  checks it against `SHA256SUMS.txt`, and puts `regina-core` and an `rgn` link
  in `$REGINA_INSTALL_DIR` (default `~/.local/bin`, no sudo), leaving another
  program called `rgn` alone; on Windows it says to run `install.ps1`.
  `install.ps1` takes `regina-core-windows-<arch>.zip` (x86_64 on Arm when that
  is all there is), checks it against `SHA256SUMS.txt` and runs
  `regina-core.exe __setup` from it: copy to `%LOCALAPPDATA%\Programs\regina-core`
  (or `$REGINA_INSTALL_DIR`) as `regina-core.exe` and `rgn.exe`, append that
  folder to `HKCU\Environment\Path` once, restart a running core. The release
  also carries `regina-core-windows-<arch>-setup.exe`, the same binary, which
  does the same when double-clicked. A release without a Windows zip gets an
  `install.ps1` that fails saying Windows is not supported yet. The app's "a newer core exists"
  check reads `version` from the same `latest/download/regina-core.json`.
  SHOULD (names and URLs MUST: the app requests them).
- Arch packages (`packaging/arch`): `regina-core` installs `/usr/bin/regina-core`
  with `rgn` symlinks and the licenses; no units, completions or man
  page. MUST (names, links).

---

## 13. Environment variables (V)

Read by server or CLI (MUST): `REGINA_SESSION`, `REGINA_SOCKET`, `XDG_STATE_HOME`,
`XDG_CONFIG_HOME`, `XDG_RUNTIME_DIR`, `HOME` (Windows `USERPROFILE`,
`LOCALAPPDATA`, `APPDATA`, `USERNAME`), `SHELL`, `REGINA_TERMINAL_ID`,
`REGINA_TERMINAL_SOCKET`, `PWD`, `SSH_CONNECTION`/`SSH_CLIENT`/`SSH_TTY` (an SSH
login: Linux captures the login shell's environment with `$SHELL -l -c` for a
new core; stripped from programs), `REGINA_RUNTIME` (marks core/holder processes:
never swept), `REGINA_RELEASES_URL`.

Set for programs (MUST): T4.

Tunables (SHOULD keep names and defaults; tests and docs use them; values in
ms): `REGINA_HEARTBEAT_MS` 15000, `REGINA_PING_INTERVAL_MS` 2000, `REGINA_RECONNECT_MS`
30000, `REGINA_SPAWN_MS` 10000, `REGINA_READY_MS` 60000, `REGINA_FOREGROUND_MS` 500,
`REGINA_PORTS_MS` 2000, `REGINA_STITCH_MS` 15000, `REGINA_HOLDER_GRACE_MS` 3000,
`REGINA_IMAGE_ANSWER_MS` 100, `REGINA_SETTLE_MS` 800, `REGINA_STARTED_MS` 5000,
`REGINA_QUIET_MS` 3000, `REGINA_DRAFT_MS` 60000, `REGINA_RETAIN_MS` 86400000.

Test-only (MAY): `REGINA_TEST_TMPDIR`, `REGINA_SSH` (fake ssh), `REGINA_LOGIN_FILES`,
`REGINA_LOGIN_CAPTURE`, macOS `REGINA_LAUNCHD_*`, `_REGINA_RESPONSIBLE_PID`,
`REGINA_INSTALL_DIR`, `REGINA_CLI_EXE`.

---

## 14. Versioning rules

- The API only grows within generation 1: no removed method, param or result
  field, no new required input, no input accepting less, no answer carrying a
  new kind of value. `fixtures/openrpc.json` is the 0.1.39 baseline
  [T: a11_rpc_discover_only_grows, c9]. A break needs generation 2, decided on
  purpose. MUST.
- New capabilities are announced as `hello.features` strings; clients use only
  what both sides list. Unknown frame kinds, unknown JSON fields and unknown
  event types are ignored by every party. MUST.

---

## 15. Legacy quirks: keep or fix

Each is observable. "Keep" means the suite or a client depends on it.

1. `wait` always exits 0, even on timeout; `run` exits 124 or the child's code.
   Keep.
2. `--json` turns off exit-code passthrough for `run` and `exec`. Keep.
3. Parse errors switch to JSON when any argv word is literally `--json`. Keep.
4. `keep --off` help text reads inverted; behaviour (`--off` = false) wins. Fix the text.
5. `server status` autostarts on Unix, not on Windows. Keep.
6. `regina_seq_v2` is advertised but unused. Keep advertising.
7. Raw-mode vs emulator-mode differences in query answers (cell size 8x16 vs
   10x20, DECRQM 0 vs real, short vs long `7501;?`, lax vs strict 7501 parsing,
   first attach replaying all raw output). Fix: one emulator mode [Q-4].
8. A late spawn failure of a `spawn_pending` kept terminal finishes it
   (`holder_lost`) although the README says it retries. Either; document.
9. `terminal.complete` truncates before sorting. Fix (sort then cut) is allowed.
10. Status records past 255 evict the lexicographically smallest id. Either.
11. Detaching the last typing viewer resizes to the headless 200x120. Keep
    (programs see it; apps expect a resize on reattach).
12. `rgn events` may lose an event arriving in the same read as its first line.
    Fix.
13. Machine QUIC pins are trust-on-first-use, never refreshed. Keep (security).
14. `pair` builds TCP candidates from config text, not from the bound address.
    Either.
15. Credit: apps return `len+6` for HISTORY frames. Accept extra credit silently.

---

## 16. What this spec does not pin down

Deliberately left to the implementer (MAY), with the property that must hold:

- Exact first-paint bytes (W5): any stream that reproduces the screen, modes,
  title and statuses in a fresh emulator, starting with CAN.
- Scheduling, pacing thresholds, DATA chunk size (W14, W11).
- Parking scheme, raw ring, internal caches (T10).
- The `terminal.read` stitching algorithm (A5): legacy scrolls full-screen
  programs with wheel events; a new server may return the visible screen with
  `complete:false` instead, as long as the fields stay.
- Internal registry fields of `terminals.json` that only the legacy core reads
  (S3) beyond what H2 adoption needs [Q-1].
- The Lua scripting API of `rgn script` [Q-8].
- Agent note wording typed into parent terminals (only the `<regina from="…">` tag
  is a contract).

Specified here but **not covered by the suite** (phase 2 must check these by
reading the spec, or add tests): Windows and macOS behaviour (H4), real ssh
dialing and `machine login`/`install`/`update` (M1, M9), `rgn update` (H7),
login records (T4), OSC 7501 parsing limits and status events (T8), OSC 7577
resume and `resume_rules` (T5, T8), kitty graphics handling (T7), query
answering (T7, only exercised indirectly), `terminal.mouse`,
`terminal.interrupt`, `terminal.ports`, `terminal.process`, `file.copy`,
`file.write_bytes`, `tunnel.open` directly, `missed` on overflow, the 4 MiB
repaint rule, `$/cancelRequest`, holder adoption across versions (H2), the
macOS launchd handshake, systemd unit properties (H3), `rgn script`, `rgn
events`, the 10 s QUIC auth timeout, peers' restricted view (M6), relay
reattach after a line loss (M7), `server.restart --fresh`.

---

## 17. Decisions (phase 1 questions, answered for 0.1.40)

- **Q-1 Upgrade in place.** Adopt the previous release's holders so running
  programs survive the first switch, accepting `screen:"inexact"` once where a
  saved screen does not decode. Done by `rgn migrate --auto` or
  `rgn migrate --from <dir>` (H9). The server finds a previous install's
  state folder by its layout only (never by a product name) and only offers it.
- **Q-2 Downgrade.** Not required. The new server still writes every field the
  previous release's files had, but nothing tests a downgrade.
- **Q-3 Corrupt state.** A corrupt state file is renamed `<name>.bad`, logged,
  and the core starts without it (`core.json` included: a new identity).
- **Q-4 Emulator.** libghostty-vt (MIT), one mode: every terminal has an
  emulator from its first byte. Built from `shared/vendor/ghostty` through
  `shared/ghostty-sys`.
- **Q-5, Q-6, Q-8, Q-13.** OSC 7577 resume, login records, `rgn script` and
  every agent feature are kept (MUST as written above).
- **Q-7 Kitty file rewriting.** Dropped: the key is parsed and ignored, the
  claim is gone from the docs.
- **Q-9, Q-10, Q-11 Names.** One product name throughout: binary
  `regina-core`, CLI `rgn` (no other alias), `REGINA_*` variables,
  `regina-core` folders, `app.regina.core` / `Regina Core.app` on macOS,
  releases from GitHub (`REGINA_RELEASES_URL`, default
  `https://github.com/patcito/regina/releases`). What clients already speak on
  the wire stays: ALPN `regina/1`, `REGINA-AUTH`, `regina://pair`, frames,
  features, methods.
- **Q-12 Platforms.** Linux (x86_64, aarch64) first; macOS and Windows keep
  compiling, their gaps are listed in `PORTING.md`.
- **Q-14 Version.** 0.1.40.

### H9. Migrating from a previous install

`rgn migrate --from <dir>` takes a previous server's state directory;
`rgn migrate --auto` finds it. `--auto` looks in this user's state homes
(`$XDG_STATE_HOME`, `~/.local/state`) for `<folder>/<session>` with the
layout of a core's state folder: a `core.json` whose `id` is 32 lowercase hex,
and a `terminals.json` registry or a `core.lock` (this server's own
`regina-core` folder is skipped). None found: `not_found`; more than one:
`usage`, listing them (pick one with `--from`). `--check` prints
`{"previous_state": PreviousState|null}` and changes nothing.

Every file read from that folder must be a regular file (opened with
`O_NOFOLLOW`, never a FIFO or device), owned by this user and not writable by
group or others, within a size cap (64 KiB for `core.json`, the certificate,
the key and `core.lock`, 64 MiB for the registry, documents, machines, peers
and each screen); the folder itself the same (a real folder, this user's).
The import:

1. A core of this session that has live terminals is never replaced. One that
   never had a terminal (a fresh install whose core already started) is
   replaced without `--force`; any other state needs `--force`. While the
   import runs, `<state>/importing.pid` holds the importer's pid and a core
   that starts there exits at once (`a previous server's state is being
   imported here`).
2. The previous core (the socket in its `core.lock`, when it is a socket of
   this user whose peer runs as this user, SO_PEERCRED) is asked for a planned
   handover (`server.restart`); the import waits until its socket stops
   answering and its `core.lock` flock is released (its screens are saved).
3. Copied: `core.json`, `quic-cert.der`, `quic-key.der` (paired apps keep
   their pin and core id), `terminals.json`, `docs.json`, `peers.json` (names
   checked), `machines.json` (a machine with an invalid name or a target that
   is not a plain ssh host is left out; a `via` machine is always left out:
   its command line would run here; a QUIC address without a valid pin loses
   both) and `screens/*.snap`. `restart-env.json` is never imported (the new
   core takes the environment of the shell that runs the import).
4. The app keys the current apps renamed are rewritten by shape: the layout
   document `<prefix>-app` becomes `regina-app`, terminal labels
   `<prefix>.space` / `<prefix>.tab` become `regina.space` / `regina.tab`
   (never over an existing key). The prefix is the previous folder's name
   without `-core`, else the one `*-app` document that is not `regina-app`,
   else the one label prefix seen.
5. The previous core's `config.toml` (`<config home>/<folder>/config.toml`,
   else `~/.config/<folder>/config.toml`; same checks, and it must parse) is
   copied when this computer has none, so the direct listener,
   `quic_auth_token` and `quic_clients` keep paired phones working (a
   `quic_listen`/`tcp_listen` that is not an IP:port or a token under 16
   characters is left out of the copy). When this computer has one
   (`config: "kept"`), the direct-listener keys it lacks are added to it
   (`quic_listen`, `quic_auth_token`, `tcp_listen`, and `[[quic_clients]]`
   when it has none), as `rgn pair --setup` adds them (R: before the first
   table, everything else kept, mode 0600, never over a value it has, never
   into a managed file: then `left_out` gives the lines with the token as a
   placeholder). `migrated.listener` says per key `carried` (`carried
   (redacted)` for the token, `carried (N)` for clients), `kept existing`,
   `left out: <why>` or `not carried (see left_out)`; `--check` adds
   `{config, listener, left_out}` with `would be carried`. No output, error or
   log line ever holds the token. Run again after an import from the same
   folder, the refusal adds the keys still missing and its hint says so
   (`rgn server restart` binds them). [T: h9o, h9p, h9q, h9r] The
   previous app's folder (`<config home>/<prefix>-app`) gives its files to
   `<config home>/regina-app` where that has none yet (not with
   `REGINA_APP_HOME`).
6. The app's host list (`$XDG_DATA_HOME/exact/com.patcito.regina/data/hosts.json`,
   `~/.local/share` when unset; same trust checks) loses the host for the
   previous core at its old socket, once the import is recorded: an entry
   with an absolute `local_socket` and no other route (address, ssh, or
   candidates), whose socket is the one the previous `core.lock` named or is
   `<run dir>/<prefix>-core/<session>.sock` (the run dir this session's socket
   is in), is not this session's socket (symlinked folders resolved), and has
   no core answering (the socket is gone or refuses; any other connect error
   keeps it). Every other entry and field is kept, and a file with no such
   entry is not rewritten. Run again after an import from the same folder
   (which still refuses to import), it removes that host too and says so in
   the error's hint.
7. `<state>/adopt.json` `{"holders": [socket paths beside the old socket]}` and
   `<state>/imported.json` `{"from", "ms"}` are written, and a core starts at
   once. The output is the `server.status` result plus `migrated` `{from,
   holders, screens, layout_renamed, labels_renamed, config:
   copied|kept|skipped|none, app_files, left_out: [reasons],
   stale_hosts_removed: ["<name> (<socket>)"]}`.

The core reads and deletes `adopt.json` at start and adopts those holders with
the H2 protocol, within their 3 s grace; an entry that is not an absolute path
to a socket owned by this user is logged (`adopt.json: not adopting …`) and
skipped, and every holder it connects to must run as this user (SO_PEERCRED).

The core itself never imports. When its registry is empty, no
`imported.json` exists and exactly one previous state folder is found, it logs
`a previous server's state is at <dir> …` once at start and `server.status`
carries `previous_state` `{path, terminals, live, command: "rgn migrate
--auto"}` (absent otherwise; it goes once the core has a terminal). The scan
runs before the core accepts its first client, so the first `server.status`
already carries it (apps ask once per connection) [T: h9f].
`server.import_previous {}` (additive) starts `rgn migrate --from <that dir>
--force` beside the core and answers `{"importing": true, "from"}`: the core
hands over to the one that starts on the imported state. It refuses
`not_found` when nothing is offered and `refused` when the core has terminals.
One import at a time: while one runs (this core's, or an `rgn migrate` holding
`importing.pid`), another call answers the same `{"importing": true, "from"}`
and starts nothing [T: h9g]. `importing.pid` is created only when absent
(atomically, with its content: a hard link, which fails like `O_EXCL`); a
second `rgn migrate` fails `busy` and records nothing.

Failure (0.1.40, additive): every failure of an import once it started
(after `importing.pid`; for `server.import_previous` also one before, such as
a folder that changed since it was offered) is written to
`<state>/import-error.json` `{kind, message, hint, from, ms}` and
`server.status` carries it as `import_error` until an import starts again or
one succeeds; `server.status.importing` `{from}` says one this core started
still runs. The folder is read and checked before any core is asked to hand
over, so a folder that would fail leaves the asking core up. The apps show
the reason with a button that tries again, and ask `server.status` every 2 s
while an import they started runs [T: h9h].

Replacing this session's state (0.1.40): `rgn migrate` asks this session's
core `server.restart {"for_import": true}` (additive): the core refuses
`refused` when it has live terminals, else from that answer on starts no
terminal (`terminal.run` answers `unavailable` "a previous server's state is
being imported into this session", as it does while `importing.pid` names a
live importer), checked and promised in one step [T: h9i]. On the first start
on an imported state (`adopt.json` present), a program a holder runs that the
imported registry does not list is logged (`… does not list: left running`)
and left running, never killed or released [T: h9j]; its id is never given
to a new terminal (a holder answers a SPAWN of an id it holds with the
program it runs) [T: h9l]. Without `--force`,
`--auto` replaces a session only when nothing can depend on its identity: no
terminals, no earlier import, no `quic-cert.der` (paired devices pin it), no
`peers.json` or `machines.json`; otherwise `usage` naming which [T: h9k].

## 18. Conformance suite map

`docs/rewrite/conformance` is a standalone Cargo crate (no dependency on any
server crate; its wire codec is written from this document). Each test starts
its own server in a scratch world (`/tmp/rgc-*`: own HOME, XDG dirs, runtime
dir, session `c`; the binary under test first on PATH under every name) and
stops it, killing only the pids that server reported. Run:

```
docs/rewrite/conformance/run.sh [/path/to/server] [cargo test args]
```

| file | sections | tests |
|---|---|---|
| `tests/cli.rs` | B, C, P, R | 19 |
| `tests/api.rs` | A, E, S7 | 15 |
| `tests/framed.rs` | W | 18 |
| `tests/direct.rs` | D | 13 |
| `tests/machines.rs` | M (the 0.1.39 notes test needs `REGINA_PREVIOUS_BIN`) | 4 |
| `tests/state.rs` | S, H | 8 |
| `tests/regress.rs` | review regressions: hostile input, handover, peers, sockets, files | 7 |
| `tests/regress_direct.rs` | review regressions: unauthenticated floods, wrong-token throttling, many-address floods | 3 |
| `tests/migrate.rs` | H9 (the live upgrade test needs `REGINA_PREVIOUS_BIN`) | 18 |
| `tests/perf.rs` | ARCH §2 (ignored by default; prints numbers) | 1 |

Golden fixtures: `REGINA_CAPTURE=1 run.sh` rewrites them from the legacy binary
(do not run it against the new binary). `fixtures/openrpc.json` is the 0.1.39
API baseline (`rpc.discover`); `fixtures/state/` a legacy state directory;
`fixtures/wire/*.json` shapes with normalized examples; `*.hex` exact frames;
`fixtures/previous/` a state folder written by the 0.1.39 release (the
previous app's prefix replaced by `prev`; `machines.json` written by hand).
