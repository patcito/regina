# One terminal, many screens: whose size is it?

A terminal's program (a shell, Claude Code, Gemini CLI, vim) runs in a PTY,
and a PTY has exactly one size. The program lays itself out for that size and
draws again when it changes (SIGWINCH). Regina's apps do the drawing: the core
sends the program's output and the apps turn it into pixels. But the size is
not the app's to choose alone: when two apps show one terminal, only one size
can be the program's.

Until now the rule was "the last viewer to attach, resize, focus or type sets
the size" (COMPAT W7). A phone opening a terminal only to read it attached,
reported its width and focused it, so the desktop's 190-column Gemini session
was redrawn at the phone's 55 columns, and the desktop showed a narrow column
with the rest of its window empty.

## The rule now (COMPAT W7a)

The size follows the screen you are **using**. Every other screen shows the
terminal at the size the program has, scaled to fit, and never changes it.

| What happens | The program's size |
|---|---|
| You work at the desktop | the desktop's window |
| You open the terminal on the phone, the app in front | the phone's screen, after 200 ms (like a terminal on the phone) |
| The phone's keyboard comes up or it rotates | follows the phone at once |
| The phone goes to the background, locks, or opens another terminal | back to the desktop's (after 200 ms) |
| You click, scroll or type at the desktop again, or its window gets the focus | the desktop's |
| A screen only shows it (an unfocused window, a pane without focus) | unchanged |
| A headless viewer (a bridge, a bot) | unchanged, always |
| Two screens in front at once (two desktops, a phone on the desk) | the one used last; nothing moves while both only display |
| The screen in use closes or loses its connection | the one used before it, if it is still open; else unchanged |

Nothing to press, no prompt: the app tells the core how it shows each
terminal, and the core decides.

## How it works

- **The app says how it shows the terminal** (frame VIEW): `hidden`,
  `visible` or `focused`. The terminal canvas derives it from what Exact tells
  every canvas: `Lifecycle::Hidden`/`Visible` (the app in the background, a
  minimised or covered window), `Interrupted`/`Resumed` (the window's focus
  on the desktops that report it), the view's `focused` (the pane with the
  keyboard; the phone's terminal screen always has it), and presses and
  wheels in the canvas (use, said again at most once a second). The app has
  one window: when one canvas is hidden every terminal is, and only one
  terminal is in use at a time (another one in use before is only visible on
  the desktop, hidden on the phone).
- **The core picks the owner**: the most recently used viewer that is in
  front (focused, or a legacy viewer); else one that is on screen; never a
  hidden one. Typing and a press are use. A change of view takes effect after
  200 ms without a newer one, so focus bouncing never reflows the program.
- **Every viewer draws the PTY's grid.** The core tells each one the grid
  (RESIZE, then a repaint) whenever it changes. The canvas draws a grid that
  is not its own whole: scaled down to fit (a desktop-wide grid on a phone,
  down to 3 pt) or at its own font size with the rest of the area empty (the
  phone's grid on the desktop), never scaled up and never reflowed. It still
  tells the core its own size, which the core uses when that screen is the
  one in use again. Programs that redraw on SIGWINCH (Claude Code, Gemini CLI,
  Codex, vim) redraw at each owner change, as in any terminal resized.

## Compatibility

`size_policy` is a hello feature and an attach option (COMPAT A3, W4, W7a).
Old apps never ask for it and keep the old rule, side by side with new ones
on the same terminal: an old app on the phone still narrows the desktop. A
new app on an old core sees no feature and keeps the old rule. Across a
machine hop (`on`), the relay asks the far core; one without the feature gets
the old rule for that viewer. `rgn attach` is a terminal of its own, drawing
at its own size, and keeps the old rule. A headless viewer (a chat bridge, a
bot, a recorder) attaches with `observe: true`, or with `size_policy: true`
and `view: hidden`: either way it never changes the size, even when it types.
The control socket's calls (`rgn send`, `rgn keys`, `rgn read`) attach no
viewer and never did; neither does the Telegram bridge, which types through
the same agent delivery.

## Not covered

- A canvas that goes away without being hidden (a desktop tab switched away
  from) keeps its last state until another terminal is used; on the desktop
  that is "visible", which only matters when no screen is in front. On the
  phone, going back from a terminal to the list with the app still in front
  says nothing either: the phone stays the screen in use for that terminal
  until it opens another one or goes to the background, or until the desktop
  is used (a click, a scroll, a key, its window getting the focus).
- The phone's keyboard or a rotation changes the phone's canvas before the
  core has resized: for one round trip the phone draws the old grid scaled
  to the new area, then the program redraws at the new size.
- macOS's host does not report the window's focus to canvases: there a click,
  a scroll or a key in the terminal says the desktop is in use again.
- There is no pinch-zoom or pan of a fitted grid yet; the phone shows a
  desktop grid scaled to its width only while the phone is not the one in
  use, which with this rule is rare.
