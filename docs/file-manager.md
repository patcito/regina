# The phone's file browser

On the phone, a file path a program prints in a terminal (`./README.md`, `~/logs/`, `src/main.rs:42`) is a link
once the core of the terminal's machine says it exists there, as on the desktop (docs/file-links.md). The phone
has no file manager that reaches another machine, so a tap on the link opens Regina's own file browser over the
files of the machine where the terminal runs.

## Opening it

- **A tap on a path link.** A folder opens listed. A file opens in the viewer, over its folder, where it is
  highlighted once you go back to the list. The link is a link only after the core confirmed it: a path the core
  says is missing, a URL, or text that only looks like a path (`a/b`, `1/2`, `and/or`) is never opened.
- **The gestures stay what they were.** A single tap on a link opens it once no second tap follows (the same
  wait as a URL's). A double tap selects the word or the whole path, and opens nothing. A long press selects. A
  one-finger drag pans or scrolls, a pinch zooms. A tap anywhere that is not a link still brings up the keyboard.
  The browser opening puts the keyboard away.
- **Browse Files** in the terminal's menu (a long press or a right click on a path link) opens the same browser,
  on the phone and on the desktop. The desktop keeps Ctrl+click and **Open in File Manager** for its own file
  manager.

The path the browser opens is the one the core gave back for the link (its absolute path), never the text as
printed. A terminal of a machine the core reaches itself (`machine/t3`) is browsed on that machine (the call goes
with `on`), as its paths were checked there.

## The browser

- A header with Back, the folder's (or the file's) name, the machine, and Close.
- A path bar: `/` and each folder down to this one. A tap on a part goes there.
- The folder's entries, folders first, then names ignoring case: an icon by kind, the name, the size and when it
  last changed. A symbolic link to a folder is listed with the folders and opens as one; a link that leads
  nowhere says "Broken link". A name that is not UTF-8 is shown but cannot be opened.
- Pull down to read the folder again. A large folder is read 200 entries at a time: the next page loads as the
  list nears its end (or with **Load More**). The list is virtualised, so a folder of thousands of entries scrolls
  as one of ten.
- **Back** (the button, or the system's Back) closes the viewer, else goes up one folder (the folder left is
  highlighted in its parent), and at `/` closes the browser. **Close** leaves at once.
- A **long press** on an entry: **Copy Path**, **Open** (a folder: go into it; a file: hand it to another app),
  and **Share** for a file (**Download** on the desktop).
- Light and dark follow Regina's theme; rows are at least 60 points tall.

## The viewer

| The file | Shown as |
|---|---|
| Text: code, logs, Markdown, settings, an SVG | its text in monospace, a line a row (a very long line over several rows). The first 256 KiB, then **Show More** reads 256 KiB more, up to 8 MiB; past that the note says to Share or Open it. |
| A picture: PNG, JPEG, GIF, WebP, BMP | drawn from its bytes, when they are one (the type is read from them, never from the name alone), up to 8 MiB, and only when its header says at most 16 384 pixels a side and 20 million pixels in all (a small file can claim an enormous picture); otherwise its size, with **Share** and **Open** |
| Anything else (a PDF, an archive, a binary) | its size, with **Share** and **Open** |

Text is shown as characters, never as markup: an HTML file shows its tags, and nothing in it runs. A file whose
first bytes hold a NUL or are not UTF-8 is not shown as text.

**Share** (phone) reads the whole file (at most 24 MiB) into the app's cache and opens the share sheet with it.
**Open** does the same and hands it to the system's viewer (Exact's `showFile`: Android's `ACTION_VIEW` through
the app's content provider, Quick Look on iOS). Open is refused for a file with an execute bit, and for programs,
installers and pages (`.apk`, `.exe`, `.sh`, `.html`, `.svg`, `.js` and the like, by the last extension, case and
trailing dots ignored): Regina never runs anything. The bytes read for Open are checked too: a program (ELF, a
Windows or Mac executable, a `#!` script), an Android package, or a page or SVG goes to the share sheet instead,
whatever its name. Share still works for them. The cache keeps one file: the previous one is removed when the next is written. On
the desktop, Share saves into Downloads and Open shows the file in the file manager (docs/file-links.md).

## The core calls

The browser makes no call until it is open, and none on a key.

- `file.list {path, cursor?, limit?, on?}` (feature `file_list`, docs/rewrite/COMPAT.md A5) lists one page of a
  folder: each entry's name, kind (`dir`, `file`, `symlink` with the kind of what it points to, or `other`), size,
  last change, permission bits and whether it is executable. The phone asks 200 at a time; the core gives at most
  500, reads at most 20 000 entries of one folder (`truncated` past that), takes absolute paths (or `~/…`) of at
  most 4096 bytes without NUL, answers at most 2 calls at once and 20 a second, and waits at most 1.5 seconds for
  a folder (a hung network or FUSE mount answers "did not answer in time"). It runs as the core's own user: a
  folder that user cannot read answers "Permission denied". It never gives a link's text, opens a file or enters
  a sub-folder. A read-only key cannot call it.
- `file.read_bytes {path, offset, limit, on?}` (existing) reads the viewer's pieces (at most 1 MiB each) and the
  file for Share and Open.
- `terminal.paths` (existing) confirms the paths a link can open.

A core older than this release does not list `file_list`: the browser then says the machine's core is too old to
list folders, and nothing is asked of it. Update the core where the terminal runs.

## Safety

- Every path the browser sends is one a core gave: a confirmed link's absolute path, an entry joined to the
  folder it was listed in, or a folder above it. The app refuses before sending anything a path that is not
  absolute, is longer than 4096 bytes or holds a NUL, and an entry whose name holds a `/` or is `.` or `..`.
- Nothing goes through a shell; the paths travel as JSON strings.
- Text is drawn as text. A picture is drawn only when its bytes are one of the types above and its size is within
  the caps. Nothing is executed.
- What the browser read is let go when it closes, and is bounded while it is open (24 folders, 2 files).
- Who can list: any client with a full-access key, which can already read any file (`file.read_bytes`) and run
  commands (`machine.exec`) as the core's user, so `file.list` shows it nothing new. A read-only key is refused
  (conformance d8). The limits are the core's, not each connection's: more connections do not get more listings.
- What is browsable is everything the core's own user can read, as `ls` would show it, including `/etc`, `/proc`
  and other users' world-readable files. That is the account the terminals already run as; the browser adds no
  privilege and hides nothing that user could `cat`.
- The browser opens from a terminal only on a tap, and only at a path the core confirmed exists. An OSC 8
  hyperlink is not a path link: its target opens the browser only if it is a path the core confirmed for the same
  screen, and then exactly as a tap on that path would.
