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
- a path starts after a blank, an opening bracket, a quote (also `“ ‘ « „`), `=`, `,`, `:`, a
  backtick, a bullet or an arrow (`• ▸ → ⎿`), or a box-drawing border (`│/a/b│`, Claude Code's and
  Gemini's boxes): an agent's inline code, bullet lists and boxes link;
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
only once the core of the terminal's machine said it exists there (a core older than 0.1.48 cannot
say: see "A core older than the app").

## Checking a path where the terminal runs

Once a screen has been still for a quarter of a second, the app asks the core of the terminal's
machine about the paths on it that it does not know yet, at most 32 at a time, with
`terminal.paths` (`docs/rewrite/COMPAT.md`, A5). Typing never asks: while the screen changes,
nothing is sent. An answer is kept a minute for a path that exists and 20 seconds for one that
does not.

## A core older than the app

A core older than 0.1.48 does not list `terminal_paths` (the app was updated, the core where the
terminal runs was not, or was not restarted). It is never asked, and its paths are links **without
the check** (`regina-app`'s `file_links::unverified`): an absolute path as it is, `~/x` under the
home its hello reports, `./x`, `../x` and `dir/file.ext` in the terminal's folder when the app
knows it (else they are not links). A path ending in `/` is a folder and opens; anything else is
taken for a file and is shown selected in its folder, never opened, so a wrong guess cannot start a
program. A path that is not there opens to the file manager's own "not found". A terminal on this
computer is checked on this disk instead. A core that lists the feature but answers "unknown
method" is taken for an older one. The link's user is then the one the core's home names
(`/home/pat` is `pat`, `/Users/pat` is `pat`, `/root` is `root`), else this computer's login.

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
  dials (the paired address, a Tailscale name or IP, else the TLS fallback's host); `{user}` is the
  ssh target's user, else the account the core runs as, else the one its home folder names, else
  this computer's login (so a link is always built, with no prompt: the file manager asks for a
  password or uses your SSH key); `{port}` is `:N`
  when a port is set, else nothing; `{path}` is the path, percent-encoded (a space is `%20`). The
  User, Host and Port fields override them (for a machine whose SSH name differs from the address
  Regina dials, for one). A terminal of a machine the core reaches itself (`machine/t3`) uses that
  machine's own host name, and before its core answered (or with a core too old to), the name the
  core reaches it by.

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
| Linux | the file manager's `org.freedesktop.FileManager1.ShowFolders` through `gdbus`, else `gio open`, else `xdg-open` | selected in its folder (`ShowItems` through `gdbus`: Dolphin, Nautilus, Nemo, Caja, Thunar), else its folder |
| macOS | `open` | `open -R` (selected in Finder) for a local file |
| Windows | `explorer` | `explorer /select,` for a local file |

Over SFTP, Linux file managers mount the link themselves (GIO's gvfs for Nautilus, Nemo, Caja and
Thunar: the `gvfs` package on Arch and Fedora, `gvfs-backends` on Debian and Ubuntu; KIO for Dolphin with `kio-extras`); they use your SSH keys and
`~/.ssh/config`. **Finder does not open `sftp://`**: on a Mac a remote link goes to the app that
registered the scheme (Cyberduck, ForkLift, Transmit, Mountain Duck), and with none macOS says it
cannot open it. On Windows a remote link goes to the scheme's registered app (WinSCP registers
`sftp`). When the file manager does not answer, the terminal shows why.

`gio open sftp://user@host/dir/` alone fails with "The specified location is not mounted" until
something mounted that host: the file manager is asked first because it mounts it itself. Without
the sftp backend (`gvfs` on Arch, where no `gvfs-sftp` package exists, and Fedora; `gvfs-backends`
on Debian and Ubuntu) Nautilus, Nemo and Thunar cannot open `sftp://` at all, and
Dolphin needs `kio-extras`: the toast then names the package.

## URLs on the Linux desktop

Exact's `openURL` has no shell on its Linux host: it writes `exact: openURL unsupported on the
headless/DRM host` to standard error and opens nothing. So on Linux the data crate opens a
terminal's URL itself (`opener::open_url`: `gio open -- <url>`, else `xdg-open <url>`, one argument,
no shell), and says "Opening …" or why it could not. macOS and Windows still go through `openURL`.

What it opens is what Exact's `openURL` takes on the other desktops and nothing more: `http` and
`https` with a host, `mailto` and `tel`. The URL may come from an OSC 8 link, whose target the
program chose and the screen does not show, so anything else is refused with a toast ("Not opening a
ssh: link"): `javascript:`, `data:`, `vbscript:`, `ssh:` and `sftp:` (their handlers connect to a host
the output named), `smb:`, `magnet:`, an app's own scheme (`vscode:`, `steam:`). So is a URL with a
blank or a control character in it, one that starts with `-`, or one over 8 KiB. A `file://` link (or
`file://localhost/`) on this computer is shown in the file manager like a path, never run; one that
names another host is refused. The `sftp://` links of remote file paths are built by the app itself
(above), not taken from the output.

## When a click does nothing

Every Ctrl+click (Cmd+click) and every Open of the terminal's menu says something: it opens, or a
toast says why not (a path still being checked, one the core did not find, no file manager for
`sftp://` with the package to install). A Ctrl+click where the canvas drew no link sends
`open-at <col> <row>`: the session looks at what is under it now (a URL, a path the core confirmed
since, a path still being checked or not found). A path not asked about yet (the screen was not
still, or you were typing) is asked at once, a click being no typing: an older core's answer is
immediate and the click opens; a newer core's opens it as soon as the answer comes (within five
seconds), the toast saying it is being checked meanwhile. A secondary click asks the same way: the
menu offers Open in File Manager once the answer is in. Plain text says nothing, as in any terminal.

The screen's own check waits for typing to pause, by the wall clock (`TYPING_PAUSE`, 400 ms): a
headless test that types and clicks within the same instant relies on the click's own question.

Each step is written to the **links log**: `file-links.log` in the app's folder
(`~/.config/regina-app/file-links.log` on Linux, private to you (0600), at most 256 KiB before it
moves to `file-links.log.old`). A URL's password, query and fragment, where a token travels, are
never written there nor shown in a toast (`https://example.com/cb?…`). `REGINA_LINK_LOG=1` prints it
to standard error instead, a file path writes it there, `0` turns it off. A line looks like

```
regina-link 1765170000000 demoair~2: paths NOT checked (the core has no terminal.paths): links without the check: 2 of 2 placed
regina-link 1765170000420 demoair~2: "open" opens "/home/pat/shots/"
regina-link 1765170000421 run gdbus ["call", …, "org.freedesktop.FileManager1.ShowFolders", "['sftp://pat@box/home/pat/shots/']", ""]: exit Some(0) ""
```

and says what the click found (the path, whether the core checked it), the link built, each program
started with its exit status and the last line it printed.

## For the phone

The phone does not ask for paths yet (it has no file manager to open them in): on the phone a
path is plain text, where before it was a link that opened nothing. A file browser in the phone
app can reuse `terminal.paths` to check paths, and `file.read_bytes` to read a file; listing a
folder would need a new additive call (a `file.list {path, on?}` beside `terminal.complete`).
