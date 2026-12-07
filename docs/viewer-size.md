# One terminal, many screens: each screen lays out its own view

A terminal's program (a shell, Claude Code, Gemini CLI, vim) runs in a PTY,
and a PTY has exactly one size. The program lays itself out for that size and
draws again when it changes (SIGWINCH). Regina's apps do the drawing: the core
sends the program's output and each app turns it into pixels, in its own
window, on its own. What the apps cannot choose alone is the size the program
draws for: when two apps show one terminal, only one size can be the
program's.

The requirement: **rendering is independent for each screen, done by the
screen, and opening a second screen never changes what the first one shows.**

## What went wrong before (0.1.44 to 0.1.46)

0.1.45 (COMPAT W7a, first version) gave the size to "the screen in use": a
screen that had the size kept it while its window was focused, but as soon as
its window was not focused (or was covered or minimised) the next screen used
took it. Picking up the phone is exactly that: the desktop window loses the
focus (or is covered), the phone opens the space in front, and the core moved
the program to the phone's 55 columns and told the desktop the new grid. The
desktop then drew the phone's narrow grid, rewrapped, centred in its window.
A pane of a space that was on screen but had never been focused was never a
holder at all, so the phone took its size even with the desktop in front.

The two-screen test (`mobile/crates/regina-client/tests/two_screens.rs`)
reproduces it against the 0.1.46 core: with the desktop window unfocused, the
phone coming to the front makes the core send the desktop `Resized 55x40` and
a full repaint.

## The rule now (COMPAT W7a)

The screen that lays the terminal out keeps the size for as long as it shows
the terminal. Another screen opening it, coming to the front, being typed
into, resizing (a keyboard, a rotation) or closing changes nothing for it:
the core sends it no new grid and no repaint, not a byte beyond the program's
own output. The other screens draw that grid on their own, fitted to their
own canvas.

| What happens | The program's size |
|---|---|
| The desktop opens the terminal (focused, or a pane next to the focused one) and nobody else has it | the desktop's window |
| The phone opens the same space, comes to the front, types, its keyboard comes up, it rotates | unchanged: the phone draws the desktop's grid fitted to its screen |
| The desktop window loses the focus, or is behind another window | unchanged |
| The desktop window is covered, minimised or on another workspace (hidden) for less than `size_away` (5 minutes) | unchanged |
| The desktop is hidden for longer than `size_away`, and the phone is then used (or, in front, resized by its keyboard or a rotation) | the phone's screen, and the phone keeps it when the desktop comes back |
| The desktop closes the terminal (or the app, or loses its connection) | the screen used most recently that is still on screen, at once |
| The phone has the size and its keyboard comes up or it rotates | follows the phone at once |
| The desktop opens the terminal while the phone has it | unchanged: the desktop draws the phone's grid fitted to its window, until the phone closes it or is hidden for `size_away` and the desktop is used |
| A headless viewer (a bridge, a bot) | unchanged, always |

Nothing to press, no prompt, no take-over.

`size_away` is a core setting (`size_away = 300` in `config.toml`, seconds;
`REGINA_SIZE_AWAY_MS` for tests). It only matters for a screen that is
hidden: a screen on screen keeps the size however long.

## How it works

- **The app says how it shows the terminal** (frame VIEW): `hidden`,
  `visible` or `focused`, derived by the terminal canvas from what Exact tells
  every canvas (`Lifecycle::Hidden`/`Visible`, `Interrupted`/`Resumed`, the
  view's focus, presses and wheels).
- **The core keeps one holder per terminal** (`Term::owner`,
  `server/crates/regina-core/src/term.rs`). The holder keeps the size while
  it is attached and not hidden, and for `size_away` after it is hidden.
  Nothing another viewer sends moves it. Without a holder that keeps it, the
  most recently used screen in front (else on screen) gets it; a screen
  attaching on screen with nobody keeping the size lays it out at once.
  Changes of view settle after 200 ms, so focus bouncing never reflows.
- **Each screen renders by itself.** Every screen is told the PTY's grid
  (RESIZE, then a repaint) only when it changes, which no longer happens when
  another screen comes and goes. A screen whose own grid is that grid draws
  it at its natural size. A screen whose own grid differs draws it whole with
  its cells' own proportions, scaled until it fills the canvas one way and
  centred the other way (`fit` in `mobile/regina/gpu/src/lib.rs`), never
  stretched, never reflowed, never asking the core for a size for it. It
  still tells the core its own size, which is used if it becomes the holder.

## Compatibility

Wire and API are unchanged: `size_policy` is still a hello feature and an
attach option (COMPAT A3, W4, W7a), and only the core's choice of owner
changed, plus the `size_away` setting. Both the core and the apps should be
0.1.47 or later; a 0.1.46 app on a 0.1.47 core already gets the new rule
(the rule lives in the core). Old apps that never ask for `size_policy` keep
the old rule (W7: the last one to attach, resize or type sets the size), side
by side with new ones, so an old app on the phone can still narrow the
desktop. Across a machine hop (`on`) the far core decides, with the same
rule. `rgn attach` is a terminal of its own and keeps the old rule.

## The limit that remains, and what is left to build

A program in a PTY draws for one size. So the screen that does not have the
size cannot get a layout of its own from the program: it shows the holder's
grid, scaled. On a phone next to a desktop that is on screen, that means a
190-column grid drawn small (down to 3 pt). That is the trade-off chosen
here, because the alternative (the phone taking the size) is what changes
the desktop.

What would give the second screen a truly independent layout, not built yet:

- **Zoom and pan of a fitted grid** on the phone (pinch to zoom into the
  desktop's grid, drag to pan, the cursor kept in view). Purely client-side,
  no change to the core or the wire. This is the next step for reading a
  desktop-sized terminal on the phone.
- **Client-side reflow of plain text.** For output that is not a full-screen
  program (a shell, a build log, scrollback), the client could rewrap logical
  lines (rows the VT marks as soft-wrapped) to its own width, as a terminal
  does when resized, without the program noticing. It needs the session to
  keep logical lines and their wrap marks, a second layout pass per canvas,
  mapping selection, links, search and the cursor between the two layouts,
  and a rule for where reflow stops (the alternate screen and absolute cursor
  moves cannot be reflowed). It does not help full-screen programs (Claude
  Code, Gemini CLI, vim), which lay themselves out for the PTY's size.
- **An explicit "use my size" action** on the second screen, for when the
  person really wants the program redrawn for the phone while the desktop
  still shows it.
- A screen that has the size and loses its connection hands it over at once;
  a short grace before handing over would spare one round of reflow on a
  network blip.
- macOS reports a covered window as hidden (occlusion): a Mac window covered
  for more than `size_away` while the phone is used hands the size over.
