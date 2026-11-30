# Commands

Generated from the built binary's help. Do not edit by hand.
Run `just docs` to refresh it and `just docs-check` to check it.

[Start here](../README.md) for a short tour.

## rgn

```text
rgn - run programs and coding agents in terminals that stay alive

Usage: rgn <command> [options]
       rgn               pick a terminal and attach (new… on top)

Terminals
  run <cmd|template> [task]   run it and wait like a shell (--bg: don't wait)
  ls                          list live terminals (--all: finished too)
                              --table prints a table even when piped
  get <t>                     show one terminal and who views it
                              (--methods: its API and events,
                              --process: child, foreground, process tree, or its exit)
  attach [t]                  put this terminal on it (ctrl+\ detaches)
  read <t>                    print its screen and history
                              (--format ansi|html: with its colors)
  kill <t>                    end its program
  rm <t>                      remove a finished terminal
  label <t> k=v...            set labels
  rename <t> <name>           rename a live terminal (run --auto-name: made-up name)
  keep <t> [--off]            recover lost terminals in place (also run --keep)
                              signal death recovers too; streams end on loss, reattach

Talk to programs
  send <t> <text>             paste text and press enter
  keys <t> <keys...>          press keys: enter, esc, up, ctrl+c (a:up releases, kitty only)
  mouse <t> <action> --at r,c move|down|up|drag|scroll, if the program enabled mouse
  interrupt <t>               press the stop key, report what happened
  wait <t>                    wait until it stops working (--output X: until it prints X,
                              --children: your helpers). Use it instead of sleep.
  put <t> <file>              send a file beside it, print where it landed
  ports <t>                   ports its programs listen on, with the process (--udp)

No terminal
  exec [--on m] <cmd>         run it, print exactly what it wrote, exit with its code
                              (-i: feed it what is piped in)
  forward add --on m <port> [--local p]   reach a port there on 127.0.0.1 here
  forward ls|rm <local>                    forwards and their connections; stop one
  file read|write|edit [--on m] <path>
                              a file here or there: print it, write what is piped
                              in, or replace exact text (--old X --new Y)
                              (read --bytes: any file, any size: > out)
  cp <from> <to>              copy a file between here and machines (vps:/path)

More
  templates                   list templates
  events                      follow changes live
  clients                     who is connected: app, attach, other cores, events
  script <file.lua> [args]    Lua over the API: rgn.run, rgn.events, rgn.wait_event
                              (-e '<code>'; --on m: calls that take a machine go there)
  server start|stop|status|restart
                              stop parks kept terminals; next start resumes them or opens shells
  update [--version X|--from <file>]   latest release, at least X, or a build
  machine add|ls|login|update|rename|rm   other machines, over ssh or a command
                              (--via 'fly ssh console -a x --pty=false -C')
  pair [ls|rm <name>]         pair the phone app: a QR code it scans (one use, --minutes 10);
                              ls: paired devices, rm: forget one and end its connections
  whoami [--on m]             who you are, the core you reach, and how
  connect                     the API over stdin/stdout (ssh box rgn connect)
  schema                      the API as JSON Schema, for app builders
  call <method> [json]        send any API method, print its result

<t> is an address like t7 or t1b, or a name. In a terminal, attach, read, get,
kill, rm, wait and interrupt pick one when it's left out.
Options: --json (default when piped; run and read print text), -V --version,
--licenses (what rgn includes, and their licenses).
Per command: rgn <command> --help
Settings: ~/.config/herdr-core/config.toml. notes = false: rgn types nothing
on its own (no notes to parent agents, no <hc> tags on messages).
shell = ["nu"] overrides the shell for new terminals and keep recovery.
draft_wait = 60: seconds a draft holds sends and notes after your last key;
0 keeps only the quiet pause. Changes apply to the next delivery.

Examples
  rgn run --on vps "cd app && npm test"     like ssh, in a terminal that stays
  rgn run --bg claude                       Claude Code in a new terminal
  rgn attach t3                             take it over
  rgn run reviewer "review src/x.rs"        a template with a task

Agent? Run: rgn --skill
```

## rgn attach

```text
Put this terminal on a core terminal (detach: ctrl+\)

Usage: rgn attach [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json               JSON output even in a terminal
      --observe            Watch only: never type or resize
      --history <HISTORY>  Scrollback lines to show first (main screen only) [default: 0]
  -h, --help               Print help
```

## rgn call

```text
Send one API call and print its result: rgn call terminal.process '{"terminal":"t1"}'

Usage: rgn call [OPTIONS] <METHOD> [PARAMS]

Arguments:
  <METHOD>  The method, as `rgn schema` names it
  [PARAMS]  Its params as one JSON object (default `{}`)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn clients

```text
Who is connected to the core: the app, `rgn attach`, other cores, event followers

Usage: rgn clients [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn connect

```text
Speak the protocol over stdin/stdout (`ssh box rgn connect`)

Usage: rgn connect [OPTIONS]

Options:
      --json               JSON output even in a terminal
      --session <SESSION>  The rgn session to reach, like HC_SESSION (one command that reads the same in sh, cmd and PowerShell)
  -h, --help               Print help
```

## rgn cp

```text
Copy a file of any kind between here and machines: rgn cp vps:/srv/app.log ./ (a side is machine:path or a path here)

Usage: rgn cp [OPTIONS] <FROM> <TO>

Arguments:
  <FROM>  The file: `machine:path`, or a path here
  <TO>    Where it goes; ending in `/`, a folder that keeps its name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn events

```text
Follow fact changes as they happen (one JSON line each when piped)

Usage: rgn events [OPTIONS]

Options:
      --json                       JSON output even in a terminal
      --terminal <TERMINAL>        Only this terminal
      --children-of <CHILDREN_OF>  Only children of this terminal
      --label <K=V>                Only terminals carrying all of these labels (repeatable)
      --doc <NAME>                 Documents by name (repeatable); a name ending in `*` is a prefix. Naming narrows, so documents alone hear only them — name a terminal for both
  -h, --help                       Print help
```

## rgn exec

```text
Run one program without a terminal, here or on a machine: exactly what it wrote, and its exit code

Usage: rgn exec [OPTIONS] <ARGV>...

Arguments:
  <ARGV>...  Program and arguments, run as given (no shell)

Options:
      --json               JSON output even in a terminal
      --on <MACHINE>       Run it on another machine (see `rgn machine ls`)
      --cwd <CWD>          Working directory (default: where rgn runs; through the API, the core's; with --on, that machine's home)
      --env <K=V>          Set on top of the core's environment, key=value (repeatable)
      --timeout <TIMEOUT>  Seconds before it and everything it started are ended (default 60, at most 600)
  -i, --stdin              Feed what is piped into rgn to its stdin
  -h, --help               Print help
```

## rgn file

```text
Read, write or edit a file here or on a machine: an agent's hands there

Usage: rgn file [OPTIONS] <COMMAND>

Commands:
  read   Print a text file, or lines of it (--offset, --limit)
  write  Write what is piped in as the file, making missing folders
  edit   Replace exact text found once (--old X --new Y, repeatable); all or none
  help   Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn file edit

```text
Replace exact text found once (--old X --new Y, repeatable); all or none

Usage: rgn file edit [OPTIONS] --old <OLD> --new <NEW> <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  On another machine (see `rgn machine ls`)
      --cwd <CWD>     Where a relative path starts (default: where rgn runs; through the API, the core's; with --on, that machine's home)
      --old <OLD>     Exact text found once in the file (repeatable, paired with --new in order)
      --new <NEW>     What replaces it
  -h, --help          Print help
```

## rgn file read

```text
Print a text file, or lines of it (--offset, --limit)

Usage: rgn file read [OPTIONS] <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json             JSON output even in a terminal
      --on <MACHINE>     On another machine (see `rgn machine ls`)
      --cwd <CWD>        Where a relative path starts (default: where rgn runs; through the API, the core's; with --on, that machine's home)
      --offset <OFFSET>  The first line to give, from 1
      --limit <LIMIT>    At most this many lines (default: all, up to 8 MB)
      --bytes            Print it as bytes, any kind and size, in pieces (file.read_bytes): `> out` to download
  -h, --help             Print help
```

## rgn file write

```text
Write what is piped in as the file, making missing folders

Usage: rgn file write [OPTIONS] <PATH>

Arguments:
  <PATH>  The file: absolute, or from `cwd`

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  On another machine (see `rgn machine ls`)
      --cwd <CWD>     Where a relative path starts (default: where rgn runs; through the API, the core's; with --on, that machine's home)
  -h, --help          Print help
```

## rgn forward

```text
Reach a port on a machine from here (add, ls, rm)

Usage: rgn forward [OPTIONS] <COMMAND>

Commands:
  add   Reach --on <machine>'s <port> here on 127.0.0.1 (--local to choose the port); prints the URL
  ls    Forwards: local port, machine:port, connections now
  rm    Stop the forward on this local port
  help  Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn forward add

```text
Reach --on <machine>'s <port> here on 127.0.0.1 (--local to choose the port); prints the URL

Usage: rgn forward add [OPTIONS] --on <MACHINE> <PORT>

Arguments:
  <PORT>  The port there, on its 127.0.0.1 (or ::1)

Options:
      --json             JSON output even in a terminal
      --on <MACHINE>     The machine whose port it is (see `rgn machine ls`)
      --host <LOOPBACK>  Keep this loopback address here and there: `localhost`, `127.0.0.1` or `::1`. The default listens on IPv4 here and accepts either there
      --local <LOCAL>    The port here (default: the same number when free and the machine is not this host, else any free one)
  -h, --help             Print help
```

## rgn forward ls

```text
Forwards: local port, machine:port, connections now

Usage: rgn forward ls [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn forward rm

```text
Stop the forward on this local port

Usage: rgn forward rm [OPTIONS] <LOCAL>

Arguments:
  <LOCAL>  The local port of the forward (see `rgn forward ls`)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn get

```text
Show one terminal (--methods: what it can do; --process: what runs in it)

Usage: rgn get [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json     JSON output even in a terminal
      --methods  Its own API instead: the methods that act on it and the events it emits
      --process  What runs in it instead: child, foreground program, process tree, or how it ended
  -h, --help     Print help
```

## rgn interrupt

```text
Press the stop key and report what happened

Usage: rgn interrupt [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json               JSON output even in a terminal
      --timeout <TIMEOUT>  Seconds to watch for an effect (default 10)
  -h, --help               Print help
```

## rgn keep

```text
Keep a live terminal after loss (--off disables)

Usage: rgn keep [OPTIONS] <TERMINAL>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
      --off   Keep this live terminal after loss. Existing streams end with the loss reason; reattach after `restarted`
  -h, --help  Print help
```

## rgn keys

```text
Press named keys (enter, esc, up, ctrl+c, alt+x, f5, a...)

Usage: rgn keys [OPTIONS] <TERMINAL> <KEYS>...

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <KEYS>...   Key names: enter, esc, tab, up, ctrl+c, alt+x, f5, a, ...; `:up` after one releases it (`a:up`, `ctrl+c:up`), `:repeat` repeats it: only for a program that asked for key events (kitty keyboard flag 2), refused otherwise

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn kill

```text
End a terminal's program (hangup, then escalate)

Usage: rgn kill [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn label

```text
Set labels (key=value; key= removes)

Usage: rgn label [OPTIONS] <TERMINAL> <K=V>...

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <K=V>...    Labels to set, key=value; `key=` removes one

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn ls

```text
List live terminals

Usage: rgn ls [OPTIONS]

Options:
      --all          Include finished terminals
      --json         JSON output even in a terminal
      --label <K=V>  Only terminals carrying all of these labels (repeatable)
      --table        Print a table even when output is piped
  -h, --help         Print help
```

## rgn machine

```text
Other machines, reached over ssh

Usage: rgn machine [OPTIONS] <COMMAND>

Commands:
  add     Add a machine you reach with ssh: rgn machine add vps
  ls      List the machines added here
  login   Log in again (a password or code) after the machine says it needs one. On Windows: reconnect once its SSH keys work
  update  Copy this rgn there and restart rgn there (its terminals keep running)
  rename  Give a machine a new name here
  rm      Forget a machine (its terminals keep running there)
  help    Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn machine add

```text
Add a machine you reach with ssh: rgn machine add vps

Usage: rgn machine add [OPTIONS] [TARGET]

Arguments:
  [TARGET]  How ssh reaches it: `vps`, `can@10.0.0.7`, `can@10.0.0.7:2222`, a Host from ~/.ssh/config

Options:
      --json
          JSON output even in a terminal
      --via <COMMAND>
          Reach it with this command instead of ssh: it is given a shell line to run there as its last argument, like ssh (`ssh -p 2222 -i key user@ip`, `fly ssh console -a app --pty=false -C`). It must pass bytes both ways untouched and ask nothing. Needs --name. On Windows, a program and its arguments (CommandLineToArgvW split, no shell), with the remote line appended as one argument, no console window; Unix stays an sh line. WSL: --via 'wsl.exe -d Ubuntu -e sh -c' --name wsl
      --temp
          Mark it short-lived (a sandbox for a task), so clients can show it apart from machines that stay. rgn treats it like any other; remove it with `rgn machine rm`
      --install
          Copy this rgn there when it has none or one too old, without asking (for scripts; in a terminal you are asked)
      --name <NAME>
          What to call it here (default: the target's host)
      --session <SESSION>
          The rgn session on that machine (default: its default)
      --quic-addr <QUIC_ADDR>
          Optional QUIC UDP address (`host:port`) for low-latency transport
      --quic-cert-sha256 <QUIC_CERT_SHA256>
          Optional SHA-256 fingerprint of the remote QUIC certificate
  -h, --help
          Print help
```

## rgn machine login

```text
Log in again (a password or code) after the machine says it needs one. On Windows: reconnect once its SSH keys work

Usage: rgn machine login [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn machine ls

```text
List the machines added here

Usage: rgn machine ls [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn machine rename

```text
Give a machine a new name here

Usage: rgn machine rename [OPTIONS] <MACHINE> <NEW_NAME>

Arguments:
  <MACHINE>   The machine's name now
  <NEW_NAME>  Its new name. Addresses with the old one stop working

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn machine rm

```text
Forget a machine (its terminals keep running there)

Usage: rgn machine rm [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn machine update

```text
Copy this rgn there and restart rgn there (its terminals keep running)

Usage: rgn machine update [OPTIONS] <MACHINE>

Arguments:
  <MACHINE>  The machine's name

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn mouse

```text
Simulate the mouse: move, down, up, drag or scroll at --at row,col (for programs that enabled mouse reporting)

Usage: rgn mouse [OPTIONS] --at <ROW,COL> <TERMINAL> <ACTION>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <ACTION>    move, down, up, drag (move with the button held) or scroll

Options:
      --at <ROW,COL>     Where: `row,col`, counting from 1 (`1,1` is the top left cell)
      --json             JSON output even in a terminal
      --button <BUTTON>  left (default), right or middle; for scroll: up, down (default), left or right
      --mods <MODS>      Held modifiers: shift, ctrl, alt (comma separated)
  -h, --help             Print help
```

## rgn pair

```text
Pair a device (the phone app) with this core: a QR code and link it scans (ls, rm: paired devices)

Usage: rgn pair [OPTIONS]
       herdr-core pair <COMMAND>

Commands:
  ls    Paired devices
  rm    Forget a paired device: its token stops working and its open connections end
  help  Print this message or the help of the given subcommand(s)

Options:
      --json               JSON output even in a terminal
      --minutes <MINUTES>  Minutes the code works (it also stops working once used) [default: 10]
      --host <HOST>        The host or IP address the device should dial, instead of this machine's own addresses (repeat for more; best first)
      --no-qr              Print the link only, no QR code
      --light              Dark modules on a light background (a terminal with a light theme)
  -h, --help               Print help
```

## rgn pair ls

```text
Paired devices

Usage: rgn pair ls [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn pair rm

```text
Forget a paired device: its token stops working and its open connections end

Usage: rgn pair rm [OPTIONS] <NAME>

Arguments:
  <NAME>  Its name, as `pair ls` shows it

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn ports

```text
The ports a terminal's programs listen on, with the process holding each

Usage: rgn ports [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
      --udp   Also bound UDP sockets that are not connected anywhere
  -h, --help  Print help
```

## rgn put

```text
Send a local file beside a terminal (on its machine); prints where it landed

Usage: rgn put [OPTIONS] <TERMINAL> <FILE>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <FILE>      The file's name, kept so `.png` stays `.png` (CLI: the local file to send)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn read

```text
Print a terminal's screen and history

Usage: rgn read [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json             JSON output even in a terminal
      --lines <LINES>    Lines of history above the screen [default: 0]
      --format <FORMAT>  text (default), ansi (colors and styles as SGR escapes, one line never styling the next) or html (a `<pre>` fragment, all text escaped). A stitched read has no styles: its history is read as text [default: text] [possible values: text, ansi, html]
  -h, --help             Print help
```

## rgn rename

```text
Give a live terminal a new name

Usage: rgn rename [OPTIONS] <TERMINAL> <NAME>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <NAME>      Its new name, unique among live terminals: 1-32 of a-z 0-9 - _ 

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn rm

```text
Remove a finished terminal

Usage: rgn rm [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]  The terminal: `t7`, a name, or `machine/t7`

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn run

```text
Start a program, or a template by name with its task: rgn run reviewer "review src/x.rs"

Usage: rgn run [OPTIONS] [ARGV]...

Arguments:
  [ARGV]...  Program and arguments, or a template name and its task. With neither argv nor line: that machine's own shell

Options:
      --json               JSON output even in a terminal
      --name <NAME>        Name, unique among live terminals: 1-32 of a-z 0-9 - _ 
      --auto-name          Without `name`: make one up (`drifting-cedar`) that no terminal here has
      --cwd <CWD>          Working directory (default: where rgn runs; through the API, the core's; with --on, that machine's home)
      --on <MACHINE>       Run it on another machine (see `rgn machine ls`); its address is `machine/t7`
      --label <K=V>        Labels, key=value (repeatable)
      --parent <PARENT>    Parent terminal (default: the terminal it is started from)
      --no-parent          No parent, even when started from a terminal
      --no-notify          Don't type notes about it into its parent
      --outlive-parent     Keep it running when its parent's program ends (by default it ends too)
      --rm                 Remove it right after it exits (once a waiting parent has the exit code)
      --keep               Recover a lost terminal in place using its OSC 7577 resume command, if available, or a shell
      --bg                 Start it and come back at once (a server, several workers)
      --timeout <TIMEOUT>  Seconds before a wait checks in, leaving it running (default: config `wait_timeout`, else 180)
  -h, --help               Print help
```

## rgn schema

```text
Every API method with its JSON Schema, for app builders

Usage: rgn schema [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn script

```text
Run a Lua 5.4 script over the API: rgn.call, rgn.run, rgn.events, rgn.wait_event (see rgn --skill)

Usage: rgn script [OPTIONS] [FILE [ARGS]]...

Arguments:
  [FILE [ARGS]]...  The script (`-` reads stdin), then its arguments (`arg[1]`, `...`)

Options:
  -e <CODE>           Run this code instead of a file; every positional is then an argument
      --json          JSON output even in a terminal
      --on <MACHINE>  Calls that take a machine go there unless the script names one
  -h, --help          Print help
```

## rgn send

```text
Paste text into a terminal and press Enter (waits for a person's unfinished draft)

Usage: rgn send [OPTIONS] <TERMINAL> <TEXT>

Arguments:
  <TERMINAL>  The terminal: `t7`, a name, or `machine/t7`
  <TEXT>      Pasted, then submitted with Enter

Options:
      --force              Type even if the program is blocked (it may answer its dialog)
      --json               JSON output even in a terminal
      --if <STATUS>        Only type if the status is exactly this [possible values: idle, working]
      --wait               Then wait for the turn this send started
      --timeout <TIMEOUT>  With wait: seconds before it checks in (default: config, else 180)
  -h, --help               Print help
```

## rgn server

```text
Start, stop or inspect the core

Usage: rgn server [OPTIONS] <COMMAND>

Commands:
  start    
  stop     
  status   
  restart  Restart the core (e.g. after an update); programs keep running
  help     Print this message or the help of the given subcommand(s)

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn server restart

```text
Restart the core (e.g. after an update); programs keep running

Usage: rgn server restart [OPTIONS]

Options:
      --fresh  Take this shell's environment for new terminals; run from a terminal outside Herdr
      --json   JSON output even in a terminal
  -h, --help   Print help
```

## rgn server start

```text
Usage: rgn server start [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn server status

```text
Usage: rgn server status [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn server stop

```text
Usage: rgn server stop [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn templates

```text
Templates you can run by name (~/.config/herdr-core/templates)

Usage: rgn templates [OPTIONS]

Options:
      --json  JSON output even in a terminal
  -h, --help  Print help
```

## rgn update

```text
Swap this rgn for another build and restart (terminals keep running)

Usage: rgn update [OPTIONS]

Options:
      --from <FILE>      A herdr-core binary to use (default: download the latest release)
      --json             JSON output even in a terminal
      --version <X.Y.Z>  At least this release (`0.1.4`): nothing changes when this rgn is already that or newer
      --force            Allow an older version (saved state only moves forward), or a release of another protocol generation
  -h, --help             Print help
```

## rgn wait

```text
Wait for your children (--children any) or one terminal; a message to you also ends it

Usage: rgn wait [OPTIONS] [TERMINAL]

Arguments:
  [TERMINAL]
          The terminal; with `children`, whose children (default: the caller)

Options:
      --children <CHILDREN>
          Wait on children instead: all = until none is working, any = next news or a message to you.
          
          `all`: until none of the children is working (one that hasn't reported yet counts as working). `any`: the parent's unseen news (a turn ended, it blocked, it hit an error, it exited), else the next child to stop working; for the parent itself, also a message typed into it while it worked (reason `message`). A child with a sent launch task counts as working until its turn advances past delivery, or it reports done, blocked, error, or exits. Startup idle does not complete that task in either mode. Without a launch task, idle still counts as stopped.
          
          [possible values: any, all]

      --json
          JSON output even in a terminal

      --output <OUTPUT>
          For programs, not agents: end when output printed after the wait started contains this text (plain text, escape sequences stripped). Blocked, error or exit end it too

      --timeout <TIMEOUT>
          Seconds before it checks in (default: config `wait_timeout`, else 180)

  -h, --help
          Print help (see a summary with '-h')
```

## rgn whoami

```text
Who you are, the core you reach, and how (--on: a machine's)

Usage: rgn whoami [OPTIONS]

Options:
      --json          JSON output even in a terminal
      --on <MACHINE>  Ask a machine's core instead (see `rgn machine ls`): who it runs as, and the line this core reached it on
  -h, --help          Print help
```
