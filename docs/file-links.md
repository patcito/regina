# File paths as links (desktop)

A file path a program prints in a terminal (`/home/user/shots/`, `~/notes/todo.md`,
`./src/main.rs:42:7`, `"/srv/My Files/a b.png"`) is a link in the Regina desktop app when it
exists on the machine where the terminal runs. Ctrl+click it (Cmd+click on a Mac) to open it in
the file manager: a folder opens, a file is shown selected in its folder. Right-click it for
**Open in File Manager** and **Copy Path**. Like a URL, a path is underlined while the pointer is
on it.

## What is a path

The app reads the visible rows (`mobile/crates/regina-terminal/src/paths.rs`):

- absolute paths, `~/` paths, `./` and `../` paths, and relative paths such as `src/lib.rs`
  whose last part has a file extension;
- a space is part of a path only inside quotes (`"…"`, `'…'`) or escaped (`My\ Files`);
- `.`, `,`, `:`, `;`, `!`, `?`, quotes, and a `)` or `]` the path did not open are the
  sentence's, not the path's;
- a `:line`, `:line:col` or `:first-last` after a path is not part of what is checked and opened
  (an `editor` in settings.json still opens a local file at that line);
- a path the terminal wrapped over several rows, or that a program (an agent) broke at the right
  edge, is one path, as wrapped URLs are;
- Windows paths (`C:\…`) are not read.

Nothing else is a link: `a/b`, `1/2`, `and/or`, `origin/main`, `1.2/1.3`, dates, globs
(`src/*.rs`), variables (`$HOME/x`), anything inside a URL. And a path that reads right is a link
only once the core of the terminal's machine said it exists there.

## Checking a path where the terminal runs

Once a screen has been still for a quarter of a second, the app asks the core of the terminal's
machine about the paths on it that it does not know yet, at most 32 at a time, with
`terminal.paths` (`docs/rewrite/COMPAT.md`, A5). Typing never asks: while the screen changes,
nothing is sent. An answer is kept a minute for a path that exists and 20 seconds for one that
does not. A core older than this release does not list `terminal_paths` and is never asked: its
paths are simply not links.

The core resolves `~` against its own home, an absolute path as it is, and anything else against
the working directory of the program in the terminal now (so `./x` follows the shell's `cd`). It
answers only whether each path exists and whether it is a folder, as its own user sees it: a path
that user cannot reach is "missing". It reads no content and lists no folder. It takes at most 64
paths of at most 4096 bytes per call, two calls at once and 20 a second, and reuses an answer for
two seconds. It waits for its checks at most 1.5 seconds: a path on a hung network or FUSE mount
answers "try again" rather than holding the core, and a check still stuck keeps one of the two
slots until the mount answers. A read-only key cannot call it.

A relative path is remembered by its text for the minute its answer is kept: after a `cd`, the
same `./x` printed again links to where it was first found until that answer expires.

## Where it opens

- **A terminal on this computer** (its core is reached at a local socket) opens the folder
  itself.
- **A terminal of a machine the core reaches itself** (`machine/t3`) is never "this computer",
  even when that core is.
- **A terminal on another machine** opens the **File Manager Link** (Settings > Terminal), by
  default `sftp://{user}@{host}{port}{path}`: the file manager mounts the folder over SSH.
  `{host}` is the ssh target's host when the app reaches the core over ssh, else the address it
  dials; `{user}` is the ssh target's user, else the account the core runs as; `{port}` is `:N`
  when a port is set, else nothing; `{path}` is the path, percent-encoded (a space is `%20`). The
  User, Host and Port fields override them (for a machine whose SSH name differs from the address
  Regina dials, for one). A terminal of a machine the core reaches itself (`machine/t3`) uses that
  machine's own host name.

The link is checked before anything is started: its host must be a host name or an address (no
`/`, `@`, `?`, `#`, blank or control character, so neither a setting nor a core's answer can point
it elsewhere), the port a number from 1 to 65535, and a template whose scheme is malformed or
`javascript`, `vbscript`, `data` or `jar` falls back to the default. What the opener is given is
one argument, never a shell line, and never something starting with `-`. A local path the core
called a folder is checked again before it is opened as one: a file is only ever shown selected in
its folder, never opened, so a printed path cannot run a program.

The desktop opens it with its own tools; Exact's `openURL` only hands http, https, mailto and tel
to the system, and never `file:`:

| System | A folder | A file |
|---|---|---|
| Linux | `gio open`, else `xdg-open` | selected in its folder (`org.freedesktop.FileManager1.ShowItems` through `gdbus`: Dolphin, Nautilus, Nemo, Caja, Thunar), else its folder |
| macOS | `open` | `open -R` (selected in Finder) for a local file |
| Windows | `explorer` | `explorer /select,` for a local file |

Over SFTP, Linux file managers mount the link themselves (GIO's gvfs for Nautilus, Nemo, Caja and
Thunar with `gvfs-backends`; KIO for Dolphin with `kio-extras`); they use your SSH keys and
`~/.ssh/config`. **Finder does not open `sftp://`**: on a Mac a remote link goes to the app that
registered the scheme (Cyberduck, ForkLift, Transmit, Mountain Duck), and with none macOS says it
cannot open it. On Windows a remote link goes to the scheme's registered app (WinSCP registers
`sftp`). When the file manager does not answer, the terminal shows why.

## For the phone

The phone does not ask for paths yet (it has no file manager to open them in): on the phone a
path is plain text, where before it was a link that opened nothing. A file browser in the phone
app can reuse `terminal.paths` to check paths, and `file.read_bytes` to read a file; listing a
folder would need a new additive call (a `file.list {path, on?}` beside `terminal.complete`).
