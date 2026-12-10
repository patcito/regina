# regina-app: drive the person's Regina window

Regina shows spaces, tabs and panes. regina-core (`rgn`) runs their terminals
and keeps them alive when the window closes. Use `regina-app` only to change
what the person sees. For starting, reading, messaging, waiting on or cleaning
up agents and programs, read `rgn --skill` and use rgn.
Your terminal address is `$REGINA_TERMINAL_ID`; it is not a pane ID.

`regina-app` is the Exact app's command line (`pair`, `hosts`, `do`, `ls`,
`commands`, `status`, `check`, `--skill`).
It talks to the window over `$REGINA_APP_HOME/regina-app.sock` (home defaults to
`~/.config/regina-app`), one JSON line each way.

## Inspect before acting

```sh
regina-app ls          # spaces > tabs > terminals, including pane IDs
regina-app status      # what the window shows: space, tab, focused pane, page, file errors
regina-app commands    # every command, its arguments, what it does, and "ready" (the Exact app runs it)
regina-app hosts list  # paired hosts (id, name, address, state, fingerprint; never prints tokens)
```

To pair or remove a host from the command line without putting the token in argv:

```sh
rgn pair | regina-app pair               # reads regina://pair?... from stdin and confirms host + fingerprint
regina-app pair --file pair.txt --yes    # reads from a file, non-interactive
regina-app hosts remove <name-or-id>     # removes a paired host
```

`ls` and `status` talk to the running window, not a new app. `commands` prints
the command list even without an open window. Do not launch bare `regina` to
inspect it: that opens another window. Do not stop, signal or restart the
person's app or core. A window closing does not kill its terminals.
`ls` and `status` are as fresh as the window's last second.

## Show something when asked

New spaces and tabs are shown immediately: only create them when asked. To
start one the person will look at later without moving them there, pass
`--focus false`:

```sh
regina-app do space.new --name eng-123 --folder ~/code/app/eng-123 --focus false
```

Pick an explicit, useful name for every new space and tab. Use IDs from `ls`
rather than guessing or acting on the wrong focused pane.

```sh
regina-app do space.new --name api --folder /path/to/api
regina-app do tab.new --name "fix login" --space sp12
regina-app do tab.select --index 2
regina-app do space.select --id sp12
regina-app do pane.split --direction right
regina-app do agent.select --index 3
regina-app do app.theme --name graphite
```

`do` accepts `--key value` arguments (JSON for arrays and objects) or one JSON
object. Unknown argument names fail and list the valid names. A command that
the Exact app does not run yet (`ready: false` in `commands`) fails with
that said. Commands from a script never open a missing-argument dialog:
supply every required argument.

Direct (they act on what you name): `space.new`, `tab.new`, `space.rename`,
`tab.rename`, `space.close`, `tab.close`, `terminal.kill`, with `id`, `space`
or `terminal` ids from `ls`, and for `space.new` and `tab.new` `name`,
`folder`, `argv` (the program is started in the new terminal's shell with
`exec`) and `focus`.

The rest act on the window as the person's keys do: the shown space, tab and
pane, with the first argument the command lists (a key binding's
`name:value`). An argument that picks another target (`--pane`, `--terminal`)
on one of those commands fails instead of acting on the wrong pane.

`tab.overview` shows every tab of every space as live pictures, for the person to
pick one. It doesn't change anything; don't open it to find a tab yourself:
use `ls`.

Closing a pane, tab or space ends the terminals in it.

## Files and the clipboard

`terminal.download --path /srv/app/out.log` saves that file of the terminal's
machine into this computer's Downloads folder (relative paths start at the
terminal's folder). For your own copies use `rgn cp vps:/path ./`. Ctrl+V in a
terminal on another machine sends the clipboard's image there; that is the
person's key, not a command.

## Customize keys and settings

- `keys.json` and `settings.json` are in the home folder. Read live: save to
  reload. A broken save keeps the old version running and reports in `status`
  (`errors`).
- After every edit: `regina-app check` reads the files and says what is wrong
  (it never writes). `regina-app check ~/.config/regina-app/keys.json` checks one.
- JavaScript mods, the tray, several windows and `shot` do not exist in the
  Exact app: `shot` answers an error. Use the compositor's screenshot tool.

## Problems and safety

Never experiment with pointer or key automation on the person's real display.
Never stop a server or session you didn't start.
