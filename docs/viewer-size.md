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

The size follows the screen you are **using**, and stays with it while it is
in front. Every other screen shows the terminal at the size the program has,
scaled to fit its own window, and never changes it. Two screens in front at
once both work: you can type on either, and neither one reflows the other.

| What happens | The program's size |
|---|---|
| You work at the desktop | the desktop's window |
| You open the terminal on the phone, the app in front, the desktop window not in front (unfocused, minimised, the screen locked) | the phone's screen, after 200 ms (like a terminal on the phone) |
| The same with the desktop window in front | unchanged: the phone shows the desktop's grid fitted to its screen |
| You type or tap on the phone while the desktop window is in front | unchanged: the keys reach the program, the phone keeps drawing the desktop's grid |
| You type or click at the desktop while the phone has the size and is in front | unchanged: the keys reach the program, the desktop draws the phone's grid, centred and scaled |
| The phone's keyboard comes up or it rotates, while it has the size | follows the phone at once |
| The phone goes to the background, locks, or opens another terminal | back to the desktop's (after 200 ms) |
| The screen that has the size leaves the front (its window loses the focus), and you then use another one in front | the one you use, after 200 ms (a key: at once) |
| The screen that has the size leaves the front and nothing else is used | unchanged |
| A screen only shows it (an unfocused window, a pane without focus) | unchanged |
| A headless viewer (a bridge, a bot) | unchanged, always |
| The screen that has the size is hidden, closes or loses its connection | the one used last that is still in front, else on screen; else unchanged |

Nothing to press, no prompt, no take-over: the app tells the core how it shows
each terminal, and the core decides.

"Used" is a key, a click, a tap or a scroll in the terminal, or the screen
coming to the front (the phone's app opened on it, the desktop's window
getting the focus). A scroll over a desktop window that is not in front
(Linux and Windows scroll it without focusing it) is not use. A use that comes
up to 200 ms before the screen with the size leaves the front counts as after
it: clicking another window on the same desktop moves the focus there just
after the click. A key while the focus of the screen with the size bounces (a
notification takes it for a moment) waits for the 200 ms like the focus does.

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
- **The core picks the owner**: the viewer that has the size keeps it while
  it is in front (focused), whatever the other viewers do. When it is only on
  screen (visible) it keeps it until another viewer in front is used after it
  left the front. When it is hidden or gone, the size goes to the most
  recently used viewer in front (focused, or a legacy viewer); else one that
  is on screen; never a hidden one. Typing and a press are use. A change of
  view takes effect after 200 ms without a newer one, so focus bouncing never
  reflows the program.
- **Every viewer draws the PTY's grid.** The core tells each one the grid
  (RESIZE, then a repaint) whenever it changes. The canvas draws a grid that
  is not its own whole, with its cells' own proportions, never stretched and
  never reflowed: scaled until it fills the canvas one way (down to 3 pt for a
  desktop-wide grid on a phone, up to twice the font for the phone's grid on
  a desktop window) and centred the other way, so the canvas keeps its own
  size and ratio and the grid sits in the middle with bars beside or above
  it. It still tells the core its own size, which the core uses when that
  screen is the one in use again. Programs that redraw on SIGWINCH (Claude
  Code, Gemini CLI, Codex, vim) redraw at each owner change, as in any
  terminal resized.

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
- There is no pinch-zoom or pan of a fitted grid yet: a desktop-wide grid on
  a phone, while the desktop window is in front, is small. Typing on the
  phone works meanwhile; the phone gets its own size once the desktop window
  is no longer in front (another window focused, minimised, the screen
  locked) and the phone is used.
- A screen that has the size and loses its connection gives it to the one in
  front at once; reconnected, it gets it back only once that one leaves the
  front, as any other screen would.
- macOS's host does not report the window's focus to canvases, so a Mac
  desktop window showing the terminal in its focused pane stays in front
  until it is minimised or another pane or tab is focused: until then the
  phone draws the Mac's grid fitted instead of taking the size.
