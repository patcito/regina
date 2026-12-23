//! Static texts: `--help`, per-command help, `--skill`, `--licenses`.

pub fn main_help(prog: &str) -> String {
    format!(
        "{prog} - terminals that keep running, for people and coding agents

Usage: {prog} <command> [options]
       {prog}                    pick a live terminal and attach

Terminals
  run [opts] [--] <cmd...>   start it and wait for it (--bg: return at once)
  ls [--all] [--table]       list terminals
  get [t]                    one terminal (--methods, --process)
  attach [t]                 put this terminal on it (--observe, --history N)
  read [t]                   print its screen (--lines N, --format text|ansi|html)
  kill [t] / rm [t]          end its program / forget a finished one
  label <t> k=v...           set labels (k= removes)
  rename <t> <name>          rename a live terminal
  keep <t> [--off]           give it a new shell after a loss

Talk to programs
  send <t> <text>            paste and press enter (--force, --if, --wait)
  keys <t> <keys...>         press keys: enter, esc, up, ctrl+c, alt+x, f5
  mouse <t> <action> --at r,c
  interrupt [t]              press its stop key and report
  wait [t]                   wait for it (--children any|all, --output X,
                             --command: the command typed in its shell; t3#2)
  agent notify               say what this terminal's agent does or finished (hooks)
  telegram                   link a tab to a Telegram chat (docs/telegram-bridge.md)
  block <subcommand>         custom blocks: types, list, new, attach, call, reload, close
  put <t> <file>             send a file beside it
  ports [t]                  ports its programs listen on (--udp)

No terminal needed
  exec [--on m] [-i] -- <cmd...>     run it, print its output, exit with its code
  file read|write|edit [--on m] <path>
  cp <from> <to>             copy files between machines (m:/path)
  forward add|ls|rm          reach a port on a machine from here (saved: comes back)

More
  templates, events, clients, whoami, schema, call <method> [json]
  script <file.lua> [args]   Lua over the API
  server start|stop|status|restart
  update                     install the latest release
  machine add|ls|login|update|rename|rm
  shell-integration bash|zsh|fish   OSC 133 marks for wait --command (eval in your rc)
  pair                       a QR code and link for the apps (offers to set up the listener)
  connect                    the API on stdin/stdout
  migrate --auto|--from dir  move a previous server's session (its state folder) here,
                             keeping its programs running (--auto finds it)

A terminal <t> is an address (t7, box/t7) or a name.
Output is one JSON line when piped or with --json.
Config: ~/.config/regina-core/config.toml. Agents: {prog} --skill
"
    )
}

pub fn command_help(prog: &str, cmd: &str, sub: Option<&str>) -> String {
    let body = match (cmd, sub) {
        ("run", _) => "run [--name N] [--auto-name] [--cwd D] [--on M] [--label K=V]... [--parent T] [--no-parent]\n    [--no-notify] [--outlive-parent] [--rm] [--keep] [--bg] [--timeout S] [--] [ARGV]...\nrun --in TERMINAL [--bg] [--timeout S] [--] <COMMAND>...\n\nStarts a program (or a template and its task) and waits like a shell:\nits output, then a [rgn] note; exits with its code (124 at the timeout).\n\nWith --in it types the command into that terminal's interactive shell instead (the shell must\nsend OSC 133 marks: rgn shell-integration bash|zsh|fish) and waits for that command, not the\nshell: exits with its $? (128+n after signal n). --bg prints its run id (t3#2) for rgn wait.",
        ("ls", _) => "ls [--all] [--label K=V]... [--table]",
        ("get", _) => "get [TERMINAL] [--methods | --process]",
        ("attach", _) => "attach [TERMINAL] [--observe] [--history N]\n\nThe detach key is config `detach_key` (default ctrl+\\).",
        ("read", _) => "read [TERMINAL] [--lines N] [--format text|ansi|html]",
        ("kill" | "rm", _) => "kill|rm [TERMINAL]",
        ("label", _) => "label <TERMINAL> <K=V>...",
        ("rename", _) => "rename <TERMINAL> <NAME>",
        ("keep", _) => "keep <TERMINAL> [--off]\n\nWith --off the terminal is no longer kept after a loss.",
        ("send", _) => "send <TERMINAL> <TEXT> [--force] [--if idle|working] [--wait] [--timeout S]",
        ("keys", _) => "keys <TERMINAL> <KEYS>...   (enter, esc, tab, up, ctrl+c, alt+x, f5, a:up)",
        ("mouse", _) => "mouse <TERMINAL> <move|down|up|drag|scroll> --at ROW,COL [--button B] [--mods shift,ctrl,alt]",
        ("interrupt", _) => "interrupt [TERMINAL] [--timeout S]",
        ("agent", _) => "agent notify [--from claude|codex|auto] [--event done|waiting|working|info] [--title T] [--body B]\n    [--doing D] [--summary S] [--id I] [--quiet] [--terminal T]\n\nTells Regina what this terminal's agent does, finished or waits for: the record's activity, and a\nnotification when there is a title or body. With --from it reads an agent hook's JSON (Claude Code:\nstdin; Codex notify: the last argument), never starts a core, prints nothing and always exits 0.\nSee docs/agent-notify.md for the hook settings.",
        ("telegram", _) => "telegram [status] [--on M]\ntelegram token [--clear] [--on M]      (the general bot's token, read from stdin)\ntelegram link <TAB> [--chat ID] [--own-token | --general-token] [--output on|off] [--screen on|off]\n    [--input on|off] [--allow ID,ID] [--confirm on|off] [--hear-agents on|off] [--unaddressed one|all|none]\ntelegram unlink|test <TAB>\ntelegram mute <TAB> <KIND> [--off]     (done, waiting, error, urgent, command, message, ended, output)\ntelegram allow <TAB> <USER-ID> [--refuse]\ntelegram on|off [--input] [--on M]\n\nLinks a tab to a Telegram chat: its agent's words (and screen text) go there, and allowed people's\nmessages are typed into it. --own-token reads the tab's own bot token from stdin. No command prints a\ntoken. See docs/telegram-bridge.md, and read its security section before turning input on.",
        ("block", _) => "block types                                 list registered custom block types\nblock list|ls                               list open custom block instances\nblock new <type> [--paradigm tui|gui] [--title T] [--params JSON]\nblock get <id>                              show block instance details and state\nblock draw <id> [--cols N] [--rows N]       render a TUI block frame\nblock render <id>                           fetch a GUI block view tree\nblock attach <id>                           interactively attach to a TUI block (Ctrl+Q to detach)\nblock key <id> <key> [--mods m1,m2]         dispatch a key event to a block\nblock input <id> <text>                     send text input to a block\nblock action <id> <action> [--payload JSON] dispatch a GUI action to a block\nblock call <id> <method> [--params JSON]    invoke a custom method on a block\nblock paradigm <id> <tui|gui>               switch a block between TUI and GUI\nblock register <url>                        register a JSON-over-HTTP block provider\nblock unregister <url>                      unregister a block provider\nblock reload [url]                          hot-reload block provider(s), preserving state\nblock close <id>                            close and destroy a block instance\n\nSee docs/blocks.md for the JSON-over-HTTP Block Protocol, TypeScript SDK, and Lua SDK.",
        ("wait", _) => "wait [TERMINAL] [--children any|all] [--output TEXT] [--timeout S] [--exit-code]\nwait (TERMINAL --command | RUN_ID) [--timeout S] [--exit-code]\n\nExits 0; the reason tells how it ended. --exit-code: exit with the program's (or the command's) code\ninstead, 124 at the timeout.\n\n--command waits for a command typed in that terminal's interactive shell (the one running, else the\nnext one) instead of the shell itself; RUN_ID (t3#2, from rgn run --in --bg) names one, and one that\nalready ended answers at once. The result has finished, exit_code ($?, 128+n after signal n),\nduration_ms and cmdline. It needs the shell's OSC 133 marks: rgn shell-integration bash|zsh|fish.",
        ("shell-integration", _) => "shell-integration bash|zsh|fish\n\nPrints Regina's shell integration (OSC 133 command marks) for your shell's rc file:\n  bash, ~/.bashrc:  eval \"$(rgn shell-integration bash)\"   (bash 4.4 or newer)\n  zsh, ~/.zshrc:    eval \"$(rgn shell-integration zsh)\"\n  fish:             rgn shell-integration fish | source   (fish 4 sends the marks itself)\nThen rgn wait --command and rgn run --in know when a command typed in that shell ends.",
        ("put", _) => "put <TERMINAL> <FILE>",
        ("ports", _) => "ports [TERMINAL] [--udp]",
        ("exec", _) => "exec [--on M] [--cwd D] [--env K=V]... [--timeout S] [-i] [--] <ARGV>...",
        ("file", Some("read")) => "file read [--on M] [--cwd D] [--offset N] [--limit N] [--bytes] <PATH>",
        ("file", Some("write")) => "file write [--on M] [--cwd D] <PATH>   (the content comes on stdin)",
        ("file", Some("edit")) => "file edit [--on M] [--cwd D] --old X --new Y [--old X --new Y]... <PATH>",
        ("file", _) => "file read|write|edit ...",
        ("cp", _) => "cp <FROM> <TO>   (machine:path or a local path; TO ending in / is a folder)",
        ("forward", _) => "forward add --on M <PORT> [--host H] [--local 127.0.0.1|::1|localhost] [--no-persist]\nforward ls\nforward rm <LOCAL>\n\nA forward is saved and listens again on the same local port after a core restart or a reboot\n(--no-persist: only until the core stops). It keeps listening while the machine's link is down;\nnew connections wait for the redial, open ones end. ls shows each one's state: active, waiting\n(link down) or failed (its port is taken here; retried).",
        ("events", _) => "events [--terminal T] [--children-of T] [--label K=V]... [--doc NAME]...",
        ("whoami", _) => "whoami [--on M]",
        ("call", _) => "call <METHOD> [PARAMS-JSON]",
        ("script", _) => "script [-e CODE] [--on M] [FILE [ARGS]...]\n\nGlobals: rgn.call(m, params), rgn.run(cmd, opts), rgn.events(filter), rgn.wait_event(secs), rgn.args, arg.",
        ("server", _) => "server start|stop|status|restart [--fresh]",
        ("update", _) => "update [--version X.Y.Z | --from FILE] [--force]",
        ("machine", Some("add")) => "machine add [--name N] [--session S] [--temp] [--install] [--quic-addr A --quic-cert-sha256 PIN] (<TARGET> | --via CMD --name N)\nmachine add --pair [--name N] [--replace] [--offline]  # reads a regina://pair?... link from stdin (never argv)",
        ("machine", _) => "machine add|ls|login|update|rename|rm ...",
        ("pair", _) => "pair [--host H]... [--no-qr] [--light] [--setup | --yes] [--listen IP:PORT] [--dry-run]\n\nPrints the link (and QR code) an app scans to dial this core directly. The link holds the core's\nquic_auth_token: treat it like a password.\n\nIt needs a direct listener: quic_listen and quic_auth_token in config.toml\n($XDG_CONFIG_HOME/regina-core/config.toml, else ~/.config/regina-core/config.toml).\nWhen none is bound, rgn pair offers to set one up and asks first (y/N). The setup adds\nquic_listen (this computer's Tailscale address, 100.64.0.0/10, port 4433 or the next free\none) and a new random quic_auth_token to config.toml (mode 0600, every other line kept),\nrestarts the core (programs keep running), waits for the listener, then pairs. It never\noverwrites a value config.toml has, never shows the token outside the link, and never writes\na config.toml another tool manages (a symlink, a \"managed by\" comment, read-only): it prints\nthe lines to add there instead.\n\n  --host H         an address to put in the link (repeat for more)\n  --no-qr          the link only\n  --light          a QR code for a light terminal\n  --setup, --yes   set the listener up without asking (scripts); without a terminal and\n                   without this flag, a missing listener is an error\n  --listen IP:PORT the address to bind (required for anything outside 100.64.0.0/10:\n                   loopback, a LAN or public address, 0.0.0.0)\n  --dry-run        say what the setup would change, change nothing",
        ("connect", _) => "connect [--session S]",
        ("migrate", _) => "migrate (--auto | --from <STATE DIR>) [--force] [--check]\n\nThe previous core hands over; its state and running programs move to this session.\n--auto finds your previous server's state directory in this user's state folders; --check only says what it found\nand what would happen to its config.toml.\nThe previous config.toml is copied when this computer has none. When it has one, the direct listener's keys it\nlacks (quic_listen, quic_auth_token, tcp_listen, quic_clients) are added to it, so paired phones keep working;\na key it already has is kept. The token is never printed. Run again after an import, it adds keys still missing.",
        _ => return main_help(prog),
    };
    format!("Usage: {prog} {body}\n\nOptions: --json (JSON output even in a terminal), -h, --help\n")
}

pub const SKILL: &str = "\
# Using rgn as an agent

rgn runs programs in terminals that outlive you, your shell and the core.
Every command prints one JSON line when piped; errors are one JSON line on
stderr with a stable `kind` and an exit code (3 not_found, 5 unavailable,
6 invalid_params, 7 needs_target, 9 blocked).

- Start work: `rgn run --bg --name build -- make test`; wait with
  `rgn wait build` (never sleep), then `rgn read build --lines 200`.
- A command in a shell that stays open (another pane): `rgn run --in <t> --bg
  -- make test` prints a run id (`t3#2`); `rgn wait t3#2 --exit-code` waits
  for that command and exits with its code (needs the shell's OSC 133 marks:
  `rgn shell-integration bash`). `rgn wait <t> --command`: the command
  running there now.
- Short commands: `rgn run -- cargo check` waits and exits with its code.
- Talk to an agent in a terminal: `rgn send <t> \"text\"` (it waits for a
  person's unfinished draft and for quiet), `rgn keys <t> esc`,
  `rgn interrupt <t>`.
- Your helpers: terminals you start are your children; `rgn wait --children any`
  returns on the next news (a turn ended, a block, an exit, a message).
- Files and commands without a terminal: `rgn exec -- git status`,
  `rgn file read path`, `rgn file edit path --old X --new Y`.
- Other machines: `--on <machine>` on run, exec and file; addresses look like
  `box/t7`.
- Status: programs report it with OSC 7501; `rgn ls` shows it.
";

pub const LICENSES: &str = "\
regina-core (rgn) is licensed under the Apache License 2.0.

It includes:
- libghostty-vt (Ghostty's terminal emulator library), MIT License,
  Copyright (c) Mitchell Hashimoto, Ghostty contributors.
- Rust crates under the MIT and/or Apache-2.0 licenses (tokio, serde,
  quinn, rustls, ring, mlua with Lua 5.4 (MIT), qrcodegen (MIT), and
  their dependencies); see THIRD-PARTY-NOTICES in the release archive.
";
