# One terminal, many screens: each screen lays out its own view

A terminal's program (a shell, Claude Code, Gemini CLI, vim) runs in a PTY,
and a PTY has exactly one size. The program lays itself out for that size and
draws again when it changes (SIGWINCH). Regina's apps do the drawing: the core
sends the program's output and each app turns it into pixels, in its own
window, on its own. What the apps cannot choose alone is the size the program
draws for: when two apps show one terminal, only one size can be the
program's.

The requirement: **rendering is independent for each screen, done by the
screen; the program is laid out for the screen focused last, and opening,
reading or resizing a second screen without focusing it never changes what
the first one shows.**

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

## The rule in 0.1.47, and why it changed

0.1.47 gave the size to the screen that laid the terminal out and kept it
there while that screen showed the terminal (or was hidden for less than
`size_away`): the phone opening the same space never changed the desktop, but
the phone, in front and in use, kept drawing the desktop's 190-column grid,
and using the phone never gave it a layout of its own.

## The rule now: the screen focused last has the size (COMPAT W7a)

The program is laid out for the screen you focused last. Focusing a screen on
the terminal (its window or app in front with this terminal the active one,
or a tap or a key in it) makes it the owner and the PTY takes its size, once.
Nothing else hands the size over: losing the focus, a covered or minimised
window, an app in the background, a phone keyboard, a rotation, attaching,
reconnecting. The screens that are not the owner draw its grid themselves,
through a readable viewport when it is larger than they can show (below).

| What happens | The program's size |
|---|---|
| The desktop opens the terminal in front | the desktop's window |
| The phone opens the same space in the background, reports its size, rotates, its keyboard comes up, it is hidden or shown again | unchanged: the phone draws the desktop's grid through its viewport |
| The phone is woken and locked again within 200 ms | unchanged (a focus that does not last is undone) |
| The phone app comes to the front on the terminal, or the person taps or types in it | the phone's, once; the desktop is told the new grid once and draws it (scaled, it is the smaller one) |
| The phone's keyboard comes up or it rotates while it has the size | follows the phone at once |
| The desktop window loses the focus, is covered or minimised | unchanged: the last focused keeps it |
| The desktop window is focused again on that terminal (or clicked, or typed into) | the desktop's again, once |
| The screen that has the size closes the terminal or disconnects | the screen focused before it |
| A headless viewer (a bridge, a bot), even typing | unchanged, always |

Nothing to press, no prompt, no take-over button.

Focus flapping is settled: a focus change is applied 200 ms after the last
VIEW for the terminal, so a window blurring and refocusing, or a notification
taking the focus for a moment, never resizes the program; one resize per real
focus change. `size_away` (the 0.1.47 setting) is still read from
`config.toml` so a file that sets it loads, and no longer used.

## How it works

- **The app says how it shows the terminal** (frame VIEW): `hidden`,
  `visible` or `focused`, derived by the terminal canvas from what Exact tells
  every canvas (`Lifecycle::Hidden`/`Visible`, `Interrupted`/`Resumed`, the
  view's focus and presses). `focused` is sent when it becomes so, and
  again on a press (at most once a second): that is a focus. A wheel or a
  trackpad scroll is reading and says only a state that changed. A finger's
  single tap is told once no second tap follows it (320 ms), so the first tap
  of a double tap (select a word, toggle the whole grid) is never a focus.
  After a reconnect the reattach carries the view state (`resumed`, not a
  focus); VIEW follows only for a change or a focus while the line was down.
- **The core keeps the activity order** (W7's shared counter): a focus
  (VIEW `focused`), human input from a screen that is not hidden, or an
  attach `focused` (not a reattach after a reconnect) puts a viewer last. The
  owner is the viewer last in that order (`Term::owner`,
  `server/crates/regina-core/src/term.rs`), wherever it is now; nothing moves
  a viewer back. A focus lost again before the 200 ms settle is undone.
- **Each screen renders by itself.** Every screen is told the PTY's grid
  (RESIZE, then a repaint) only when it changes. A screen whose own grid is
  that grid draws it at its natural size. A screen whose own grid differs
  draws it with its cells' own proportions, never stretched, never reflowed,
  never asking the core for a size for it: through a readable viewport when
  the whole grid would be too small to read (a desktop's grid on a phone,
  below), else whole, scaled until it fills the canvas one way and centred the
  other way (`fit` in `mobile/regina/gpu/src/lib.rs`). It still tells the core
  its own size, which is used when it is focused.

## Compatibility

Wire and API are unchanged: `size_policy` is still a hello feature and an
attach option (COMPAT A3, W4, W7a); only the core's choice of owner changed.
The rule lives in the core, so a 0.1.47 app on this core gets it too. Old
apps that never ask for `size_policy` keep W7 (the last one to attach, resize
or type sets the size), side by side with new ones. Across a machine hop
(`on`) the far core decides, with the same rule. `rgn attach` is a terminal
of its own and keeps W7.

## What the phone shows: a readable viewport (0.1.48)

While the desktop is the screen focused last (it holds a 190x48 grid), the
phone shows that grid. 0.1.47 drew all of it on the phone, scaled to the
phone's width: about 2 points a column, unreadable. (Focusing the phone gives
it the size; this is about the phone looking while the desktop is the one in
use, or the desktop looking at the phone's grid.) A
full-screen program (Claude Code, Gemini CLI, Codex, vim) breaks its own
lines for exactly the PTY's columns, so the phone cannot rewrap that text to
its own width (see "Reflowing text on the phone" below). The phone now draws
the grid at a readable size and shows the part of it that fits, like a camera
over the grid. All of it is the phone's own drawing: the core, the wire and
the desktop see nothing of it (`mobile/crates/regina-frame/src/viewport.rs`
for the rules, `fit`/`camera` in `mobile/regina/gpu/src/lib.rs`).

- **Size.** Cells at least 6.5 points wide (`MIN_READABLE_CELL`): about 58
  columns of a 390-point phone in portrait. A pinch over the grid changes it
  and the phone keeps it (Settings > Terminal > *Other Screen's Text Size*,
  `viewFont`, per device; 0 is the default size).
- **Across.** The blank columns either side of the content are cropped (the
  first and last columns holding text over the screen, plus one): a centred
  110-column box in a 190-column grid starts at the box. When the content fits
  the phone's width at the readable size it is drawn larger, up to the phone's
  own font, and centred. Otherwise the view starts at the content's left edge
  and moves only when what it follows leaves it: the cursor, or, for a
  program that hides its cursor and draws its own caret (Ink), the last small
  change of the screen (typing). Past the right edge it moves by two thirds of
  its width (the caret then two thirds across), so typing does not move it
  with every key; back at the start of a line it returns to the left edge.
- **Down.** The phone shows its own number of rows, the bottom on the last row
  in use (the prompt, the status line), moved as little as keeps the cursor's
  row in view (the keyboard up shows fewer rows).
- **Motion.** The view eases to where it should be (a 60 ms time constant) on
  whole pixels; a finger moves it at once.
- **When nothing changes.** A screen whose own grid is the PTY's (it holds the
  size, or is the only one) draws as before. A small grid on a large window
  (the phone's grid on the desktop) is still drawn whole and centred. A grid
  that is readable whole is drawn whole.

### Gestures over the viewport

| Gesture | What it does |
|---|---|
| One-finger drag | moves the view, both ways; at its top or bottom the rest of the drag scrolls the scrollback (or turns a program's wheel), as a drag always did. The view stays where you put it until the cursor moves (or Scroll to Bottom) |
| Fling | goes on moving the view, then the scrollback |
| Long press, drag | selects, as before (#164); dragged to the edge of the view it moves the view, then scrolls the scrollback |
| Double tap on a word or a URL | selects it whole and opens Copy, as before (#161) |
| Double tap on a blank cell | toggles the whole grid (the 0.1.47 picture, to see everything at once) and the readable view |
| Pinch | the viewport's text size (not the terminal's font: the program is never told a size for it) |
| Two-finger drag | scrolls the scrollback, as before |
| Sideways wheel or trackpad (a desktop showing a larger grid) | moves the view across |

Every touch is mapped to a cell through the view (the layout the gestures
read is the moved one), so taps, selections, handles and links hit the cell
under the finger.

Reading is not a focus: a drag, a fling, a pinch, a long press or a double
tap to select over the phone's view say nothing to the core, so looking
around the desktop's grid never takes its size. A single tap (it also brings
the keyboard up) or a key is a focus, and gives the phone the size.

## Reflowing text on the phone: what was checked, and the next step

The phone does get the program's raw bytes: its terminal session
(`regina-terminal`) feeds them to its own libghostty terminal, at the PTY's
size. So a phone that is not the owner could, in principle, keep a second
terminal at its own width and let ghostty reflow. This was not built, for
two reasons:

1. **A program's cursor movements are for the PTY's width.** Claude Code,
   Gemini CLI and Codex (Ink and similar) redraw their live region with
   relative moves (`ESC [ n A`, `ESC [ 2K`) counted in rows of the PTY's
   width. Written to a terminal of another width, the same bytes erase and
   overwrite the wrong rows: the live region is corrupted, and errors build
   up with every redraw. Only the PTY-width terminal can follow them.
2. **The transcript is not soft-wrapped.** Ink lays text out itself and writes
   each row ending in a line break, at the PTY's width. Ghostty's reflow only
   joins rows the terminal wrapped itself (soft wraps), so even the finished
   transcript of Claude Code would come out exactly as narrow-or-wide as
   written. Reflow helps a shell's output (`ls`, a build log, `cat`), not the
   agents this was asked for.

What can be done safely, client side, as the next step (no wire change):

- **A reading view of the scrollback** for a screen that is not the owner,
  in the primary screen only (never the alternate screen): copy the session's
  terminal with ghostty's snapshot (`ghostty_snapshot_encode` /
  `_decoder`, already in `shared/ghostty-vt`), resize the copy to the phone's
  columns (ghostty reflows soft-wrapped rows of the scrollback and the
  screen), and draw the copy's rows above the live region while the person
  reads back; the live rows (from the first row the program moved the cursor
  into since its last full line) stay on the viewport. Refreshed when new
  rows enter the scrollback, at most a few times a second, off the input path (the
  snapshot's cost on a long scrollback is to be measured first).
- **Agent transcripts** would need the program's own layout for the phone,
  which only the program can make: a second PTY per screen (the program run
  twice) or a program that speaks a structured protocol (the agents' own
  JSON streams) and is drawn by the app. That is a different feature, not a
  terminal one.

## The limit that remains

- A full-screen program draws for one size. A screen that does not have it
  shows the owner's grid through its viewport (readable, panned) or whole
  (small); text the program broke at the owner's width stays broken there.
  Focusing this screen lays the program out for it instead, and the other
  screen then shows that grid.
- The scroll indicator is drawn beside the whole grid, so over a viewport it
  can sit partly off the screen.
- A program that hides its cursor and draws its own caret is followed through
  its small changes: a spinner that changes a few cells elsewhere can move the
  view across too, until the next key.
- A screen that has the size and loses its connection hands it over at once;
  a short grace before handing over would spare one round of reflow on a
  network blip.
- Every real focus change reflows the program once (that is the rule asked
  for): switching back and forth between two screens redraws a full-screen
  program each time.
