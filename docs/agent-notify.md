# What agents are doing, and when Regina notifies

Regina shows, for every terminal, what its program says it is doing now,
what it last finished and what it waits for, and raises a desktop
notification when that deserves one. It reads only **structured signals**
that programs already send. It never reads the screen, the scrollback or the
text a program prints: no pattern matching on output, no second pass over it.

## Where the words come from

The core reads these from a terminal's output, in the single pass that
already splits the output for its emulator (`regina-vt` `scan.rs`): the OSC
bodies below are handed over whole, at most 32 between two reads, each at
most 16 KiB. A terminal that sends none of them costs nothing more. They
still reach viewers unchanged.

| Signal | What Regina takes from it |
|---|---|
| OSC 0 / OSC 2 window title | `doing`, without the spinner or status glyph in front (`✳ Fix README typo` gives `Fix README typo`), unless it only names the program (`Claude Code`, `Codex`) or the folder |
| OSC 7501 program status (`state`, `msg`) | the status (Working, Blocked, Done, error); its `msg` is `doing` while working, `waiting` while blocked and `summary` when done |
| OSC 99 kitty notification (`i`, `d`, `p=title/body`, `e`, `a`, `o`, `u`) | a notice: chunks gathered by `i=` until `d=1`, base64 (`e=1`), `a=-focus`, `o=unfocused/invisible`, urgency `u=0/1/2`. `p=?`, `p=close`, `p=alive`, icons and buttons change nothing |
| OSC 9 (iTerm2) | a notice (its text is the body). `OSC 9;<n>;…` is ConEmu's, not a notice |
| OSC 777;notify;title;body | a notice |
| OSC 9;4;state;percent | `progress` (set, error, indeterminate, pause; 0 removes it). Turning to error is a failure notice |
| OSC 133 C and D | a shell command's start and end: one that ran 30 s or more is a `command` notice (with its exit code). The same marks let an agent wait for a command (below) |
| OSC 21337 tab status (`status`, `detail`) | `doing` when it says more than "Working" |
| `rgn agent notify` (hooks) | `doing`, `summary`, `waiting` and a notice of kind done, waiting, error or info |

`doing` takes, in this order, a hook's word, the working status message, the
tab status, the title. Every text is one line without control or bidi
characters, cut at 200 bytes (`doing`, notice title), 300 (`waiting`) or
1000 (`summary`, notice body). Message bodies are never logged.

The record carries this as `activity` (`terminal.get`, `terminal.list`, the
`created` record), and each change is an `activity` event with the whole
object. `activity` and `title` events of one terminal go out at most four
times a second; the newest value always follows. A spinner in a title is a
title event a quarter second at most and no `activity` event at all.
`agent_signals = false` in `config.toml` turns the reading off.

### What Claude Code and Codex send (captured)

Recorded in isolated runs against a fake API (no account, no network), kept
in `docs/rewrite/fixtures/agents/` and replayed by the core's tests:

- **Claude Code 2.1.317** asks `OSC 7501;?` and, answered, reports
  `state=idle|working|done|blocked` with `app=claude-code`; a permission
  prompt is `blocked` with `kind=permission` and
  `msg=approve Bash: <command>`. Its title is `✳ Claude Code`, then the
  session's topic (`Fix README typo`). It sends `OSC 9;4;3` while working and
  `OSC 9;4;0` when done. Its own desktop notification ("Claude needs your
  permission", "Claude is waiting for your input") is OSC 777 in a Regina
  terminal (it sees `TERM_PROGRAM=ghostty`), or OSC 99 with
  `preferredNotifChannel: "kitty"`: title chunk `d=0`, body chunk, then
  `d=1:a=focus` with nothing (Regina keeps one notice). The working and
  done messages (`msg`) are sent only by some builds and settings; the Stop
  hook below always has the last message.
- **Codex 0.166.0** reports `state=working|idle|done` with `app=codex`,
  titles `⠋ <folder>` (a braille spinner, ten a second) and, with
  `[tui] notifications = true`, sends its last message as OSC 9 when a turn
  ends (by default only while its terminal is not focused).

## The hooks (optional)

Nothing needs them: the signals above already fill the sidebar. They add
the agent's own last message as the summary and the prompt as what it works
on. `rgn agent notify --from …` reads the hook's JSON, never starts a core,
waits at most two seconds, prints nothing and always exits 0. Outside a
Regina terminal it does nothing, and a push from a process that does not run
inside the terminal it names is refused.

**Claude Code** (`~/.claude/settings.json`, or a project's `.claude/settings.json`):

```json
{
  "hooks": {
    "Stop": [{ "hooks": [{ "type": "command", "command": "rgn agent notify --from claude", "timeout": 5 }] }],
    "Notification": [{ "hooks": [{ "type": "command", "command": "rgn agent notify --from claude", "timeout": 5 }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "rgn agent notify --from claude", "timeout": 5 }] }]
  }
}
```

`Stop` gives `last_assistant_message` (the summary, a finish), `Notification`
gives `message` and `notification_type` (`permission_prompt`,
`elicitation_dialog`, `elicitation_url_dialog`, `agent_needs_input` and
`worker_permission_prompt` are "waiting", as is a message asking for permission;
`idle_prompt`, "Claude is waiting for your input", is dropped: Claude Code
sends it after about a minute without input even when nothing is asked, and
the Stop hook already told the finish), `UserPromptSubmit` gives the
prompt's first line as what it works on (no notification). Leave out the ones
you do not want. Merge these into the `hooks` you already have (for example
`scripts/agent-resume`'s).

**Codex** (`~/.codex/config.toml`): the reliable way is Codex's own OSC 9
notification, which carries its last message when a turn ends:

```toml
[tui]
notifications = true
notification_condition = "always"
```

Regina reads that as the turn's notice (the sidebar shows it, and the done
notification uses it as its body). Codex's `notify` program
(`notify = ["rgn", "agent", "notify", "--from", "codex"]`, the turn's JSON as
its last argument: `last-assistant-message`, `input-messages`) works only
when it runs inside the terminal: Codex 0.166 runs turns in a shared
app-server daemon, which starts with the environment of whichever terminal
started it first, so its `notify` program runs outside the terminal it is
about. Every hook push names its own process, and the core refuses a push
from a process that does not run inside the terminal it names
(`not_inside`), so a daemon never writes into the wrong row; such a push is
simply dropped. Codex's hooks (`~/.codex/hooks.json`, `[features] hooks =
true`) send Claude Code's JSON shape and take the same `--from claude`
command, with the same rule.

**Anything else**: `rgn agent notify --event done|waiting|error|working|info
[--title T] [--body B] [--doing D] [--summary S] [--id I] [--quiet]` in the
terminal (or `--terminal t7`). A program can also print OSC 99, 9 or 777
itself.

## When a notification is raised

The app decides (`mobile/crates/regina-app/src/notify.rs`), from the core's
status words, turn counter and `activity` only.

| Signal | Notified? | Why |
|---|---|---|
| status working → done (OSC 7501) | yes, **done**, if someone typed into the terminal since its previous finish | the agent finished a turn the person asked for: once per turn (see below) |
| status working → done with nobody typing since the previous finish | no | the agent started that turn on its own (a monitor's wake, a timer): the sidebar shows it |
| status → `error` (OSC 7501) | yes, **error** | it failed |
| status → blocked (OSC 7501) | yes, **waiting** | it needs permission or input: once per blocked spell |
| hook `--event done` / Stop | yes, **done**, unless the terminal reports its status, or nobody typed since its previous finish | then the status already said it; the hook only adds the words |
| hook `--event waiting` / Notification (permission, elicitation, an agent that needs input) | yes, **waiting**, unless the status is blocked and that spell was told | same spell, one notification; without a blocked status (Codex's approval hook) each request is a new one |
| Notification `idle_prompt` ("Claude is waiting for your input") | no | Claude Code's idle reminder, sent after about a minute without input even when nothing is asked; the finish was already told |
| hook `--event error` | yes, **error** | |
| OSC 99 / 9 / 777 while the status is blocked | yes, **waiting** (same spell rule) | the program says why it waits |
| OSC 99 / 9 / 777 while the status is error | yes, **error** | |
| OSC 99 with `u=2` (critical) | yes, **urgent** | the sender marked it critical; even for the terminal in front, unless it also says `o=unfocused` or `o=invisible` |
| OSC 99 with `u=0` (low) | no | the sender said low: the sidebar only |
| any other OSC 99 / 9 / 777 | only if **Other Messages** is on (off by default) | without a kind it is chatter; the sidebar shows it |
| OSC 9;4 progress turning to error | yes, **error** | a failure |
| OSC 9;4 progress set, moving, paused, indeterminate or removed | no | progress churn |
| OSC 133 D after 30 s or more since C | yes, **command** | a long command ended; with its exit code |
| OSC 133 D sooner | no | |
| title changes, spinners (OSC 0/2) | no | churn |
| OSC 21337 tab status | no | churn |
| status → working, idle | no | not a finish, a question or a failure |
| any of the above for the terminal in front of the focused window | no (urgent excepted) | the person is looking at it |
| a kind turned off in Settings, or for this agent from the toast | no | the sidebar still shows it |

Flood limits, whatever the signals: a finish waits 1.5 s (a question 0.7 s)
for the words that follow it, then goes out; one notification per terminal
per 5 s, and what arrives in between merges into it (the most important kind
wins: waiting, error, urgent, done, command, message); at most one a second
and six a minute in all, at most three a minute for one terminal, and the
terminal told least in the last minute goes first, so a noisy program cannot
starve another agent's question; the rest wait and are dropped after two
minutes. A finish is told once per turn, a blocked spell once, a kitty id
once, and the same words of a message, an urgent notice, a failure or a long
command for one terminal once a minute (the same question or the same
summary again is a new one and is told).

Every title and body is one clean line (no control, bidi or invisible
format characters), capped; on Linux the body is escaped for the
notification service's markup, so a program's words never become a link or
an image.

What it says: the title is who and what (`regina finished: Fix README typo`,
`Claude Code in regina needs you`, `regina: command failed (exit 2)`), the
body the agent's own words (its summary, why it waits, the notice's text),
else the folder and host. **Show Message Text** off leaves the body out.

### A finish is told only when the person asked for that turn

An agent driven by a monitor or a timer finishes a turn every few minutes
("restarted the watcher, no action needed") with nothing for the person to
do. So a finish is told only when someone typed into the terminal since its
previous finish. The core keeps that per terminal (saved with it, so a
restart does not lose it):

- **Typing counts**: keys a person's viewer sends (letters, Enter, Escape,
  arrows, a paste, also typed and left without Enter), and `terminal.send`
  and `terminal.keys` (`rgn send`, the app's task for a new agent). Focus
  reports (clicking a notification), mouse reports, the terminal's own
  answers to queries and notes between agents do not.
- **Typed while a turn runs** (the agent was busy, perhaps with a wake of its
  own): what was typed may be queued behind that turn and start the next one,
  so both finishes are told. "Runs" is the status `working`, or, without a
  status, between a hook's `working` (Claude Code's `UserPromptSubmit`) and
  its finish.
- **Not typing**: a timer or a loop inside the agent (Claude Code's `/loop`,
  a monitor's wake), a resumed agent (`scripts/agent-resume`) carrying on by
  itself. Only the turn the person typed is told.
- **A new terminal** counts as asked: its first turn is the person's.
- **A finish** is the status leaving `working` on `done` or `error` (or a
  hook's `--event done` where no status is reported). A pause on `blocked`
  or `idle` is not one: a turn the person started, that waited for
  permission and then ran for an hour, is still told when it ends.
- A finish nobody asked for is marked in the record's
  `activity.unasked_turn` (that turn's number; a hook's notice carries
  `unasked`), and the app does not tell it as **done**. The sidebar still
  shows the summary. A failure, a question (blocked, a permission hook), an
  urgent notice and a long command are told whoever started the turn.

A core from before this rule sends neither field, and the app tells every finish
as before. There is no setting: a finished turn nobody asked for is not
something to be told.

### Turning a kind off for one agent

Clicking a notification opens its terminal and shows, once per agent and
kind, "Turn off notifications about finished turns for Claude Code in
regina?". **Turn Off** stops that kind from that agent only (other agents,
other kinds still notify). The agent is its program and its session's name
(or project): `claude@regina`. The toast goes away after 8 s and comes back
on a later click until answered; closing it answers "keep them". Settings ›
General › Turned Off for One Agent lists these, each with **Re-enable**.

## Waiting for a command in another pane

An agent that types `make test` into a shell in another terminal (a pane
that stays open) can wait for that command, not for the shell, and get its
exit code without reading the screen:

```sh
rgn run --in t3 -- make test          # types it, waits, exits with its $?
rgn run --in t3 --bg -- make test     # prints the run id: t3#4 started
rgn wait t3#4 --exit-code             # waits for it; exits with its $?
rgn wait t3 --command                 # whatever runs in t3 now (else the next one)
```

The result is the usual `rgn wait` JSON with `reason: "command"`,
`finished`, `command` (the id), `exit_code` (`$?`: 128+n after signal n,
130 after Ctrl+C), `duration_ms` and `cmdline` when the shell sends it. A
command that already ended answers at once (the last 16 are remembered),
any number of agents can wait for the same one, and they survive a core
restart. When the shell itself ends first (`exit 3` typed there, the
terminal closed or killed), the wait ends with `reason: "exit"`,
`finished: false` and the shell's own code. At the timeout it says
`reason: "timeout"` with `running` (in flight or not started yet): wait
again. `rgn wait` exits 0 unless `--exit-code` is given (then 124 at the
timeout). Waiting is reading, so a read-only key may wait; `rgn run --in`
types, so it may not.

This needs the shell's OSC 133 marks: C when a command starts, `D;<exit>`
when it ends. bash and zsh do not send them by themselves; fish 4.0 and newer
does (C with the command line, `D;<status>`, A), unless its prompt marking is
turned off. So load
Regina's shell integration in the shell's rc file and open a new shell:

```sh
eval "$(rgn shell-integration bash)"    # ~/.bashrc, bash 4.4 or newer
eval "$(rgn shell-integration zsh)"     # ~/.zshrc
rgn shell-integration fish | source     # ~/.config/fish/config.fish, before fish 4
```

The snippets are in `scripts/shell-integration/`. Other terminals ignore the
marks or use them the same way. Load Regina's snippet after other prompt
tools (bash-preexec, starship) so its prompt hook runs first and sees the
command's `$?`. The marks are program output: a program that prints them
(`cat` of a file holding them) can make a wait report a wrong status for that
terminal, nothing more; `rgn run --in` also checks that the shell itself is in
front before it types, and refuses (`busy`) while its previous line sits at a
continuation prompt or a person has a half-typed line there. A line the shell
does not start (a syntax error) ends its wait with `end: "not_run"`. Without the marks `rgn wait --command` and
`rgn run --in` stop at once with `no_shell_integration` and this hint; there
is no guessing from the prompt, which would report commands that did not end.
