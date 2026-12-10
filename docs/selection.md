# Selecting text

Selecting text in a terminal is local, whether the terminal runs on this
computer or on a machine across the world. The highlight follows the mouse or
the finger in the frame it moves in: nothing about it waits for the network,
the core or the program's output.

## How it works

The terminal's text, with the scrollback already received, is held by the app
(the session in `mobile/crates/regina-terminal`), and that is where the
selection lives and where Copy reads it. The terminal canvas (the GPU module,
`mobile/regina/gpu`) only draws frames that the session hands it through the
view. Between a touch and the frame that shows it lie the view's message
queue, the data crate and the plan, together with whatever the program prints
meanwhile, so a highlight drawn only from those frames trails the pointer.

So the canvas moves a copy of the selection itself (`regina-frame::select`),
from the same messages it sends the session:

- a mouse drag, a drag after a long press, a selection handle, a double or
  triple click or tap, a click or a tap that drops the selection, and the
  view's Clear Selection;
- a word grows by the same character classes as the session's (a path, a URL
  or an identifier is one word) and a URL over the rows it runs across on the
  screen; a line is the row;
- the copy is painted over the frame (`Frame::paint_selection`: the session
  leaves the cells in their own colours and sends the selection's range,
  `Frame::sel`), with its handles, in the input event's own frame.

Each message carries the row id of the first row the canvas showed and a
number (`select-to 4 2 @120:7`). The session puts the cell on that row, so a
press lands on the text under the finger even when output moved the view
before the message arrived, and reports the last number it applied
(`Frame::sel_ack`). Once the pointer is up and the session's frame has caught
up, the canvas draws the session's selection again; where the session sees
more than the screen (a URL running off it, a soft-wrapped line) its range
replaces the canvas's a moment later. Moves of the selection's end that the
view has not taken yet are folded into the newest one.

## Row ids

Rows are numbered from the top of the scrollback. Output that scrolls the view
keeps every row's number; a full scrollback drops its oldest rows and every
row moves up, and history put in above moves them down. The session follows
both (`Frame::row_base`): a selection stays on its text while output scrolls,
and ends when its own rows are dropped, never moving onto other text (libghostty counts the rows dropped: a tracked row at the newest scrollback row).
A reset or an erased scrollback (`clear`) ends the selection and retires every
row id named so far, as a reflow (a resize) and a new attachment do: a press
made on rows that are gone selects nothing. An erased screen ends a selection
on the screen and leaves one in the scrollback. The frame kept while a program
holds a synchronized redraw keeps the row base of the rows it shows, so its
selection names the same text after rows were dropped under it.

## The edges

A desktop drag past the top or bottom of the grid (a finger near it on a
phone) scrolls the scrollback a row every 50 ms, up to six rows a step the
further out the pointer is, and the selection takes the rows in. The canvas
draws the scrolled selection at once; the scrolled text arrives with the
session's next frame. Back over the grid before that frame, the pointer
selects the text drawn under it.

## Programs with the mouse

A program that asked for mouse reports (tmux, vim, htop) gets the drag; Shift
hands the mouse back to the terminal's selection. A finger's long press
selects in any program.

## Copying on a phone

A phone has no mouse button to let go of and no Ctrl+Shift+C, and Android's
own text toolbar (Copy, Paste, Select All) belongs to text views, not to a
canvas the app draws. So the app does both jobs itself:

- **The selection bar.** Each time a finger lets go of a selection it placed
  (a double tap on a word or a URL, a long press and its drag, a selection
  handle), the gesture asks the view for its menu (`select-menu`), and the
  phone shows a bar just above the keys with **Copy**, **Paste**, **Select
  All**, **Find** and a close button. It floats over the terminal's last
  rows, never as a row of its own (that would resize the terminal), and the
  page is laid out above the keyboard, so the keyboard never hides it. Copy
  puts the bar away; a tap on the terminal or the close button drops the
  selection and the bar.
- **Copied automatically.** Once a selection has stayed as the finger left it
  for 300 ms, it is copied to the clipboard and a **Copied** toast shows above
  the bar for 1.5 s, with a light haptic tick. A handle nudged again within
  the 300 ms starts the wait over, nothing is copied while a finger is down,
  an empty selection (blanks only) is never copied, and the same selection is
  copied once, however often the finger lifts off it. Settings > Terminal >
  **Copy Selection Automatically** (on by default) turns it off; the bar's
  Copy still copies.

Both copy through the Copy menu's own path (the terminal session's
selection text): trailing blanks are dropped from each row, a soft-wrapped
row is joined to the next with no line break, and a URL selected whole is one
line. None of it is on the typing path: it runs only after a lift, and the
copy is one message to the session after the 300 ms.

Why nothing showed before: only a double tap asked for the menu. A long press
left the menu to Android's own long press, which the canvas's context menu
answered at 400 ms. That menu was cancelled outright whenever the program had
mouse reporting on (tmux with the mouse, vim, htop), never came when the
finger started dragging before Android's long-press time, ended the drag when
it did come (it takes the finger from the canvas), and was dismissed by the
next touch, a handle's included, with nothing to bring it back after the
handle was let go. On a phone the canvas now has no context menu: its long
press is its own, and the bar replaces that menu.

## Measured

`mobile/regina/gpu/src/selection_tests.rs` drives the canvas against a real
session over a simulated line with a 150 ms round trip (and one that never
answers). Every move of a drag is highlighted in its own input event, 0 ms
after the pointer; a canvas drawing only the session's frames showed each
move 150 ms or more later, and, before this change, the session left the
selection out of the frame it kept for a program's unfinished redraw
(an agent's spinner keeps one open at nearly every chunk), for up to a second.
