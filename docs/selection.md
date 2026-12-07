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

## Measured

`mobile/regina/gpu/src/selection_tests.rs` drives the canvas against a real
session over a simulated line with a 150 ms round trip (and one that never
answers). Every move of a drag is highlighted in its own input event, 0 ms
after the pointer; a canvas drawing only the session's frames showed each
move 150 ms or more later, and, before this change, the session left the
selection out of the frame it kept for a program's unfinished redraw
(an agent's spinner keeps one open at nearly every chunk), for up to a second.
