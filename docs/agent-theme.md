# Agents follow the light or dark theme

When a terminal is drawn in a light theme, the coding agents running in it
should draw themselves light too, and dark in a dark theme, without anyone
opening each agent's settings. Regina does this in two layers:

1. **The terminal tells the program its colours** (layer A). This is what
   terminals already do, and agents that listen switch at once, while they
   run.
2. **Regina sets one theme key in an agent's configuration** (layer B), for
   agents that only listen when their own setting says so, or that only read a
   theme from their configuration file.

## Layer A: the terminal's colours

The theme of a terminal lives in the app: Settings > Themes, or a theme for
one tab, one space or one host, resolved for each terminal (a tab's own theme,
else its space's, else its host's, else the app's). The program runs on the
core. The app tells the core the colours it draws a terminal in with the
attachment's `FACTS` frame (`{"fg", "bg", "cursor", "cell"}`, COMPAT W2/W7),
when it attaches, whenever the terminal's theme changes, and after a resize.
A terminal on a remote machine reached through another core gets the same
frame: the relay passes it on as it comes.

The core answers the program's questions from those colours, so they work
even with no viewer attached (COMPAT T7):

| Program asks | Core answers |
|---|---|
| `OSC 10 ; ?`, `OSC 11 ; ?`, `OSC 12 ; ?` | the foreground, background, cursor colour as `rgb:RRRR/GGGG/BBBB` |
| `CSI ? 996 n` | `CSI ? 997 ; 1 n` (dark) or `CSI ? 997 ; 2 n` (light): dark when the background's luma (299r+587g+114b)/1000 is below 128 |
| sets `CSI ? 2031 h` | from then on, every change of those colours types `CSI ? 997 ; 1 n` or `; 2 n` into the program ([colour palette update notifications](https://contour-terminal.org/vt-extensions/color-palette-update-notifications/)) |

As in ghostty, turning mode 2031 on sends no report by itself: a program asks
with `CSI ? 996 n` or OSC 11 when it starts (all five agents below do).

**Several viewers.** One terminal can be open on the desktop and on a phone
at once, in different themes. The colours that count are those of the
terminal's size owner: the viewer that was active last (attached, typed,
resized or focused). The other viewer's colours wait until it is active
again; becoming the owner with other colours is a change, so a program with
mode 2031 hears it. Tested in the conformance suite
(`w19_the_owners_colours_reach_the_program`).

## Layer B: `agent.theme`

Some agents follow the terminal only in one of their own modes, and Grok
never reads the terminal while it runs. The core of each machine can set those
keys for the agents installed there (method `agent.theme`, feature
`agent_theme`, COMPAT A5). The app calls it on the core where the agents run
(`on` routes it to a remote machine's core): the app never edits a remote
machine's files itself.

`{"scheme": "light"}` or `{"scheme": "dark"}` sets the keys below,
`{"restore": true}` puts them back. The answer lists every agent with what
happened (`set`, `already`, `follows`, `kept`, `restored`, `unchanged`,
`absent`, `error`), the value now and whether running sessions switch too
(`live`).

| Agent | File | Key | Regina writes | Running sessions |
|---|---|---|---|---|
| Claude Code | `$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json` | `theme` | `auto` once, from `dark`, `light` or no value. A `-daltonized` or `-ansi` theme is switched between its light and dark form instead | `auto`: yes, at once. Colour-blind and ANSI forms: sessions started afterwards |
| Codex | `$CODEX_HOME/config.toml`, else `~/.codex/config.toml` | `[tui] theme` | nothing | no: Codex asks the terminal once, when it starts |
| opencode | `$XDG_CONFIG_HOME/opencode/cli.json`, else `~/.config/opencode/cli.json` | `theme.mode` | `system`, from `dark` or `light` (`system` is opencode's default) | yes, at once |
| Antigravity (`agy`) | `~/.gemini/antigravity-cli/settings.json` | `colorScheme` | `adaptive`, from `default`, `dark`, `light` or no value (the file is made in the agent's folder when missing) | yes, when its terminal gets focus |
| Grok | `$GROK_HOME/config.toml`, else `~/.grok/config.toml` | `theme` (and `[ui] theme` when that is where it is) | the light theme (`auto_light_theme`, else `grokday`) or the dark one (`auto_dark_theme`, else `groknight`), at every switch | no: sessions started afterwards |

Rules the writer keeps:

- **Only installed agents.** An agent whose folder (`~/.claude`, `~/.codex`,
  `~/.config/opencode`, `~/.gemini/antigravity-cli`, `~/.grok`, or the
  variable above) does not exist is `absent`: nothing is read or made for it.
- **Only the one key.** Every other byte of the file stays as it was:
  comments, order, indentation, other keys (JSON with comments and trailing
  commas for opencode, TOML for Grok). Each edit is read back before it is
  written; when the file cannot be read or the edit cannot be made without
  touching anything else, nothing is written and the answer says `error`.
- **Only the user's own files.** The file, with every link resolved (its own
  or a linked folder on its path), must be inside the home folder or the
  folder a variable below names, be a regular file of at most 16 MiB and
  belong to the user running the core; anything else (a FIFO, a device, a link
  out of the home folder) is not opened. The new content goes to a temporary
  file in the same folder, with the file's mode, and is renamed over it only
  if the file still holds what was read: an agent that rewrote its own file
  meanwhile wins, and the answer says `error` (the next call starts again).
- **A damaged record is kept.** An `agent-theme.json` that cannot be read is
  moved to `agent-theme.json.bad` rather than overwritten, and a restore that
  fails keeps its record so the next restore tries again.
- **The user's choices win.** A value Regina does not know (a custom theme,
  Grok's `tokyonight`, a named agy scheme, a pinned Codex theme) is `kept`.
  A value the user changed after Regina wrote it is `kept` too, and left
  alone from then on.
- **Restore.** What a key held before Regina's first write is kept in
  `agent-theme.json` in the core's state folder. `restore` puts back every
  value that is still as Regina left it (or removes the key when there was
  none, or the file when Regina made it), and forgets the rest.

The variables (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_CONFIG_HOME`,
`GROK_HOME`) are read from the core's environment. If you set one only in a
shell's startup file, the core may not see it.

## In the app

Settings > Themes > **Agents** has one switch, **Switch Agents to Light or
Dark**, on unless you turn it off. While it is on, the app asks the core of
each connected host (one that lists `agent_theme`) to set its agents to the
light or dark of that host's theme: its own theme (Theme for This Host), else
the theme of Settings > Themes as it shows now (the light/dark pair included).
It asks once per connection and again whenever that changes, and lists under
the switch what the active host's core did for each installed agent. A tab's
or a space's own theme reaches its terminals through their colours (layer A)
but is not a machine's, so it does not change a configuration file. Turning
the switch off asks each core, once per connection, to put back what it
changed. Machines added to a core (`rgn machine add`) are not asked by the
app; their terminals still get the colours.

## What each agent does

Checked on Linux with Claude Code 2.1.317, Codex 0.166.0, opencode 2.2.5,
Antigravity CLI 1.5.22 and Grok 1.0.104, each run in a scratch home folder in a
pseudo-terminal that answered as the core does and then switched from a dark
to a light background:

| Agent | Asks the terminal | After Regina's change | Result |
|---|---|---|---|
| Claude Code | with `theme: auto`: OSC 11 at start, turns mode 2031 on and asks OSC 11 again after every report. Its default (`dark`) asks nothing | `auto` | Follows every switch at once (A, after one B write) |
| Codex | OSC 10 and 11 once at start, no mode 2031, never again | none needed (`[tui] theme` unset) | New Codex sessions start in the right theme (A at start). A running one keeps its colours until restarted |
| opencode | OSC 10 and 11 at start, turns mode 2031 on and asks again after every report | `system` (already the default) | Follows every switch at once (A) |
| Antigravity | with `colorScheme: adaptive`: OSC 11 at start and again on every focus-in (mode 1004), no mode 2031. Its default asks only at start | `adaptive` | Follows a switch when its terminal next gets focus (A, after one B write). Not checked in the app itself |
| Grok | with `theme = auto`: the desktop's appearance (on Linux, the freedesktop portal), else on a machine without one OSC 11 once at start. No mode 2031, no question while it runs | its light or dark theme at every switch | New Grok sessions start in the right theme (B). A running one keeps its colours until restarted |

What none of this can do: switch a Codex or Grok session that is already
running (neither asks the terminal again), and give two terminals of one
machine different themes in a configuration file (layer B is one value per
machine; layer A is per terminal).
