# Resume coding agents after a lost terminal

Regina brings back a kept terminal (`rgn keep <t>`, `rgn run --keep`, kept app
panes) after its program was lost: a reboot, a holder crash, `rgn server stop`.
A program that told the terminal how to resume it
([OSC 7577](https://www.superlogical.com/rex/docs/build/program-resume)) starts
again there, in its folder. Regina also detects interactive `kimi`, `opencode`,
`antigravity` (`agy`), and `dsh-tui` (`deesh`) sessions automatically.
Everything else gets a fresh shell.

Claude Code and Codex do not send OSC 7577 themselves. `agent-resume-hook`
sends it for them from their hooks, so a lost `claude` comes back as
`claude ... --resume <session id>` and a lost `codex` as
`codex resume ... <session id>`, in the folder it ran in.

## Automatic setup (on by default)

Installing or updating Regina (`install.sh`, `install.ps1`, Windows setup,
`rgn update`) and starting `regina-core` automatically installs and updates the
Claude Code and Codex resume hooks when those agents are present, including
agents installed after Regina. Existing user settings in `~/.claude/settings.json`,
`~/.codex/hooks.json`, and `~/.codex/config.toml` are preserved and backed up
first as `<file>.bak-agent-resume-<time>`. `[features] hooks = true` is enabled
in `~/.codex/config.toml` automatically.

Codex still requires trusting a new or changed hook once: open Codex and run
`/hooks`. Regina surfaces this notice in the app UI and `rgn server status`
until Codex reports a session or `bypass_hook_trust = true` is configured.

To opt out explicitly:

- Set `REGINA_NO_AUTO_HOOKS=1` in the environment, or
- Set `auto_resume_hooks = false` in `~/.config/regina-core/config.toml`.

A planned core restart (`rgn server restart`, `rgn update`, a restart that
only restarts the core and the app) and a core crash do not stop the programs
at all: the holder keeps them running, so there is nothing to resume. The
saved record and the terminal's token are kept in the core's `terminals.json`,
so the running agent can report again after such a restart, and a reboot
later still resumes it.

## Install

```sh
scripts/agent-resume/install.sh            # Claude Code and Codex
scripts/agent-resume/install.sh claude     # one of them
scripts/agent-resume/install.sh --uninstall
```

It copies the hook to `~/.local/share/regina/agent-resume-hook` and adds it
as a `SessionStart` and a `UserPromptSubmit` hook to `~/.claude/settings.json`
and `~/.codex/hooks.json`. It needs `jq`, keeps every other setting, is
idempotent, and backs each file up first as `<file>.bak-agent-resume-<time>`.
`CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `AGENT_RESUME_DEST` move the paths.

Codex also needs hooks switched on in `~/.codex/config.toml`, and runs a new or
changed hook only after you trust it (`/hooks` in Codex):

```toml
[features]
hooks = true
```

Running agents pick the hook up when they next start or resume a session.

By hand, the Claude Code part of `settings.json` is:

```json
{
  "hooks": {
    "SessionStart": [
      { "hooks": [{ "type": "command", "command": "'/home/you/.local/share/regina/agent-resume-hook' claude", "timeout": 10 }] }
    ],
    "UserPromptSubmit": [
      { "hooks": [{ "type": "command", "command": "'/home/you/.local/share/regina/agent-resume-hook' claude", "timeout": 10 }] }
    ]
  }
}
```

and `~/.codex/hooks.json` is the same with `codex` as the argument.

## What it reports

- **Session:** `--resume <session_id>` once the session exists (after the
  first prompt, on a resume or compaction, or once its transcript file is
  there). Before that the agent has nothing saved to resume, so the report is
  the same command without the resume part, and a fresh agent starts in that
  folder.
- **Flags:** only flags from a fixed list are copied from the agent's own
  command line (Claude Code: `--dangerously-skip-permissions`, `--model`,
  `--permission-mode`, `--settings`, `--setting-sources`, `--add-dir`,
  `--mcp-config`, `--allowedTools`, `--disallowedTools` and a few more; Codex:
  `-c`, `-m`, `-p`, `-s`, `-a`, `--add-dir`, `--dangerously-bypass-approvals-and-sandbox`
  and a few more). The first prompt, `--resume`/`--continue`, `-i` images and
  anything unknown are dropped, so a resume never gets more permissions than
  the original run. Codex's `--full-auto` and `--yolo` are spelled out as the
  flags they stand for. `AGENT_RESUME_FLAGS=0` reports the bare command.
- **Not reported:** `claude -p`, `codex exec` and the other non-interactive
  runs, anything outside a terminal that sets `OSC7577_TOKEN`.
- **Folder:** the agent process's working directory. If that folder is gone at
  resume time, the terminal starts a shell instead.

The hook prints nothing and always exits 0. Agents run hooks without a
controlling terminal, so it writes the report to the agent's own terminal (the
pts on the agent's stdin, stdout or stderr). The report names the agent's pid:
Regina accepts it only from a process of that terminal and forgets it once the
agent has exited and the terminal still prints output 2 seconds later (its
shell prompt, what you type). The token never reaches anything
the hook starts, and the MAC is computed with the `printf` builtin, so the
token is not on any command line.

## Limiting what can resume

Every authenticated report is accepted by default. To allow only Claude Code
and Codex, add to `~/.config/regina-core/config.toml` (the first rule that
matches wins, and `allow` defaults to `false`):

```toml
[[resume_rules]]
program = "claude"
allow = true

[[resume_rules]]
program = "codex"
allow = true

[[resume_rules]]
allow = false
```

A rule with a `command` replaces the reported command. Leave `command` out of
the `claude` and `codex` rules, or the hook's session id is not used.

## Checking it

In a kept terminal running an agent, after one prompt:

```sh
jq '.terminals[].resume | select(.argv) | {argv, cwd}' \
  "${XDG_STATE_HOME:-$HOME/.local/state}/regina-core/default/terminals.json"
```

shows the saved command. After the terminal is lost and comes back, the screen
says `-- the program above ended; starting it again --` (with
`restore_screen = true`) and the agent shows its previous conversation.

A resumed program that is lost again within 10 seconds gets a shell instead,
so a program that cannot start does not loop.
