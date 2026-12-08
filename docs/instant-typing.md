# Instant typing in agent prompts

Regina draws what you type in a remote terminal before the remote program echoes it
(local echo prediction, `shared/echo-predict`). In a shell it waits for the first echo
of a line to prove the shell echoes what is typed, then draws every key at once. In an
agent's prompt (Claude Code, Codex, Antigravity, opencode, Gemini, ...) that is too
cautious: the agent repaints its whole input box on every key, often late, and the
first keys of every prompt waited a round trip and the program's own time.

## What is typed is drawn, period

Once a key is drawn at once, typing into the agent's input is never held back again until a
key that ends the line (Enter, Escape, ...). The client's own copy of the line is the truth and
is drawn first, in the frame each key is typed in; the agent's frames only reconcile it, lazily,
afterwards. Nothing the link, the core or the agent does holds back or delays a typed key:

- **A line that reaches the end of its row** goes on to the next row at once, laid out by words
  as the agents wrap their input (and moved up a row when the box sits at the bottom of the
  screen, as such a box moves). Up to 0.1.46 the key past the row's end ended the line drawn in
  the client: the keys not echoed yet went off the screen, and the next keys waited for the agent
  to draw them, so the display froze in the middle of a sentence and came back once the agent
  caught up (the freeze reported from 0.1.46). The agent's own row breaks, once it shows the
  line, are kept, so the text then wraps as the agent wraps it. A line drawn from the caret at the
  end of a row the agent already wrapped (typing on after a paste, or after a key that ended the
  line drawn in the client) goes on at the input's left edge on the next row, where the agent
  puts it, not under the caret.
- **Typing on keeps the line.** The settle window counts from the last key typed (or the agent's
  last progress): a line is never corrected while keys keep coming, only once typing paused for
  the window, and the next key is then drawn at once on the agent's line.
- **A late frame** showing an older state of the line (a spinner repainting what the agent had
  before) never takes typed text off the screen, even after the agent confirmed it. An older
  state shown once the settle window passed with nothing typed or confirmed is no late frame but
  the agent's own change (another screen deleted text, or the line was sent): the agent's line
  shows, and the next key goes on from it.
- **A terminal query** (cursor position, colours) answered while typing leaves the line drawn;
  so does a core saying the same grid size again.
- **A frame where the prompt is not found** (the agent drew something else there, or moved its
  box) keeps the line as a frame showing other text does. A frame showing a secret prompt (a
  password, a token) drops it at once.
- **A long line never fills up:** the oldest states the agent has not shown are folded.
- **The client's own path:** a key is sent, drawn and handed to the view before any of the output
  waiting in the app is applied; that is applied on a thread of its own, never in the key's answer
  ("Typing comes first", below).

`mobile/crates/regina-terminal/tests/typing_freeze.rs` types a 124-key sentence with a typo fixed
on the way at 14 keys a second into a Claude-like prompt over a link that delays, stalls with a
redraw left open, reorders and repeats ACKs, carries large frames, late and stale echoes and
terminal queries, to an agent taking 15 to 300 ms a key, with a selection made part way. After
every key the next frame must show everything typed so far, no later frame may show less, and
the PTY gets every key unchanged and in order. It fails on 0.1.46 at the key past the row's end.

## Typing comes first

What 0.1.47 drew in the right frame could still reach the screen late: the displayed text froze from
time to time while an agent was streaming, then caught up. The prediction was not at fault (the
frame had the key in it); the thread was.

**Where the time went.** The app's data source answers every source on one thread, the one that
draws typing: a key's answer is the frame with the key in it, and the canvas shows it when the answer
returns. Up to 0.1.47 that same thread applied the server's output, inside the same answers: every
frame tick (and, after drawing it, every key's own answer, before it returned) parsed everything the
connection had gathered since the last answer, all of it, into the terminal. Applying it cost far more
than parsing:

- **A frame kept for every synchronized redraw.** An agent sends each repaint as a synchronized update
  (`CSI ? 2026 h ... l`), dozens a second while it streams. For each one the session read the whole grid
  into a frame (kept to draw while the redraw is open), about as long as drawing a frame: 0.8 ms each on
  a Ryzen 7700 against 0.06 ms to parse the repaint itself, a few times that on a phone. A tick with 30
  repaints waiting cost 25 ms here; 2 MiB of an agent's repaints (774 of them, what the client buffers at
  most before it stops reading) cost 650 ms in one answer.
- **History put in above the scrollback** rebuilds the terminal with all of it (7 to 18 ms here per
  chunk of 1000 lines), inside the answer that brought the chunk.
- **Find's rescans** (the bar open, output arriving) read the whole scrollback every 400 ms from the
  frame tick: 20 to 40 ms here for 7000 rows.

A key typed meanwhile waited for whichever answer was running, and its own answer then applied what had
come in since. `mobile/regina/data/tests/typing_priority.rs` replays this on 0.1.47 (an agent streaming
a full-screen repaint every 5 ms, a sentence typed at 14 keys a second, a deferred history), weighing
the work each answer did at a mid phone's speed: keys reached the view 15 ms after they were typed at
the median, 22 ms at p95 and 93 ms at worst (51 of 124 keys later than one frame), and the view went
86 ms without a frame; with the find bar open the thread never caught up (keys seconds late).

**Now:**

- **The output is applied off the typing thread** (`mobile/regina/data/src/terminal/sync.rs`). The
  typing thread only queues the stream (a move into a queue under a lock of its own) and a thread of
  its own applies it, in **units** of at most 32 KiB of one terminal's output (or 64 events), joining
  consecutive output into one write. After each unit it asks the view for the frame again (the screen
  topic), which draws what was applied with whatever was typed over it.
- **Typing goes first.** The sessions are under one lock: the typing thread takes it ahead of the sync
  work, which never starts a unit while an answer runs or waits (an answer takes the lock several
  times; no unit starts between them) and lets go after every unit. A key waits at most for the one
  unit being applied when it came (under 2 ms at a phone's speed in the test).
- **Never starved.** Answers coming back to back (a held key's repeat on a slow phone) delay the
  output, never stop it: once the sync work has let them go first for 50 ms (`MAX_DEFER`), its next
  unit takes its turn at the lock, so the screen follows the agent at least that often.
- **Only the last of a run of repaints costs a frame.** A synchronized redraw that ends in the same
  write that begins it keeps no frame (nobody can see it): applying an agent's animation costs what
  parsing it does (2 MiB of repaints: 87 ms here on a loaded machine, from 650).
- **The work that reads the whole scrollback waits for a pause.** History put in above the scrollback is
  rebuilt without the lock (the output written meanwhile is replayed onto the rebuilt terminal; a
  terminal resized meanwhile keeps its own and takes the rows again), and reading the scrollback out
  for it, and find's rescans, run on the sync thread once typing paused for 400 ms in every terminal
  (they hold the lock every terminal's keys take: a terminal loading history in the background waits
  for typing in the one on screen to pause too). While keys come, nothing reads the whole scrollback.
- **The frame handed to the view is whole.** A key's answer, and a tick's, draw one frame from the
  session as the last applied unit left it, under the lock: a unit applied later is in the next answer,
  never half in this one, and a synchronized redraw still shows the screen from before it until it ends.

The same test after it: every key handed to the view 3.2 ms after it was typed at the median and 4.8 ms
at worst, a frame at every vsync (never more than one missed), nothing of the stream applied inside an
answer, and the sync work done 18 ms after the last of it arrived. The test asserts each of those, and
that the PTY gets every key unchanged and in order, the screen ends on the program's own line, the
history loads and find counts the output; the same sentence across a change of the grid size too.
The same file runs the sentence again with the real sync thread (no simulated clock): an answer lets
at most the unit running when it came finish, every byte the core sent is applied once and in order,
output is applied while the keys keep coming, and a second of answers back to back still applies
output (the 50 ms turn).

The typing trace (docs/typing-trace.md) measures this on a device: `key to presented` (from a key to
the end of the answer that handed its frame to the view: what `key to local paint` missed), a freeze
for a frame presented later than one frame, and the longest stretch of work on the typing thread and
of the sync work holding the terminal, each with the task that took it.

## What it does

In a terminal running an agent, every printable key is drawn **in the frame it is typed
in**, from the first key of a prompt, at the agent's caret, and stays drawn over the
agent's own repaints until the agent draws the same text:

- A repaint that is **behind** (the box as it was, or with fewer keys: the agent has not
  taken the latest keys yet, a spinner tick redraws an older state, or the row is cleared
  and written again in pieces) keeps the drawn keys.
- A repaint showing the predicted text **confirms** it.
- A repaint showing **other text** in the input keeps the drawn keys too (see "Editing
  keys run in the client" below): the screen shows what was typed until the settle window
  passed, and only then the agent's own line if it still differs.
- A key typed while the agent is half way through a synchronized redraw is drawn over the
  last finished frame, and the predicted caret is drawn even while the agent hides its
  cursor.
- The box moving to another row (the transcript grew) takes the drawn keys with it.
- Enter, Escape, Tab, Up and Down, control keys, pastes, clicks, a resize, leaving the
  alternate screen, and keys the model does not know drop what is drawn at once; nothing
  predicted survives an Enter. After such a key, the next key is drawn once the agent has
  visibly answered it (the input is cleared or moved; a key drawn before that would be drawn
  where it will not be).
- Keys sent in the Kitty keyboard protocol (`CSI u`) are the keys they stand for; key
  releases are nothing. Wide characters (CJK, emoji), compositions (IME, dead keys) and `?`
  or `!` as the first key of an empty prompt are not drawn early.

## Editing keys run in the client

The editing keys are executed **in the client, as if it were the terminal**, on its own
copy of the agent's input line, and the result is drawn at once and kept as the truth:

| key | does |
|---|---|
| Backspace, Ctrl+H | deletes the character before the caret, at the end or mid-line (the rest moves left) |
| Delete (and Ctrl+D where the agent binds it to delete) | deletes the character under the caret |
| Left, Right, Ctrl+B, Ctrl+F | move one character |
| Home, End, Ctrl+A, Ctrl+E | move to the start or the end of the line |
| Ctrl+U, Ctrl+K | delete to the start, to the end |
| Ctrl+W | deletes the word before the caret |
| Alt+Backspace, Alt+D | delete the word before, after the caret |
| Alt+B, Alt+F, Ctrl+Left/Right, Alt+Left/Right | move one word |

**The line.** The copy is read from the last finished frame: the text after the agent's
prompt mark (`❯ `, `› `, `> `, inside a box border or not), the caret's place in it, and
the rows it continues on when the agent wraps it at the edge of its box. A key that does
nothing there (Backspace at the start, End at the end) changes nothing and keeps what is
drawn. When the line cannot be read for sure the key waits for the agent instead:

- a wide character or another cell that cannot be read in the input;
- text right of a caret at the input's start (it may be a placeholder);
- faint text after the caret (a suggestion: Right, End, Delete and Ctrl+K there are the
  agent's, they may accept it);
- a gap of three blanks or more inside the text (a hint on the same row);
- a row below that looks like the line's continuation while the line does not fill its row
  to the edge (the agent wraps at words, which the copy does not model).

On a line the client wrapped itself (it grew past its row while typing), every editing key
but Home, End, Ctrl+U and Ctrl+K is executed in the client, the line laid out again by words.
On a line read from the screen over several rows, only the keys that edit or move within its
last row are executed in the client: the agents wrap at words (some drop the blank a row
breaks at), so an edit on an earlier row reflows the rows in ways the copy does not know,
and Home and Ctrl+A go to the start of the row in some of them. Those keys, and an edit
that would change how many rows the line takes, are the agent's.

**Words, per agent.** What a word is, and which of Ctrl+B, Ctrl+F and Ctrl+D edit, is the
agent's own, kept as a table per program (`KEYMAPS` in `shared/echo-predict/src/agent.rs`,
recognised from the title or the `app=` of an OSC 7501 report):

- readline's rules are the reference: Ctrl+W deletes to the whitespace before the word
  (unix-word-rubout), the Alt word keys stop at letters and digits;
- an agent whose rules are not known (Claude Code, Codex, ...) gets a word key executed
  only where those two rules give the same result (`fix the bug`, not `foo.bar`), and
  Ctrl+D (which may exit) never;
- Gemini CLI, from its source: Ctrl+W and Alt+Backspace delete a vim word (a run of
  letters, digits and `_`, or a run of punctuation), Alt+D deletes to the next vim word,
  word moves follow `Intl.Segmenter` (not predicted on a line where that may differ from
  letters-and-digits runs), Ctrl+B is not a move, Ctrl+D deletes forward (with nothing
  under the caret it is Gemini CLI's: at an empty input it exits).

The program is known by its own name only: `Gemini CLI (folder)` or `Claude Code` in the
title, or `app=` in an OSC 7501 report. An agent's title that is the task at hand ("Port the
gemini client") changes nothing, a title naming another agent goes back to the shared rules,
and so does a line-mode PTY (the agent is gone).

**Reconciled lazily.** The agent's frames do not take the drawn line back. A frame
showing the line after some of the keys confirms them; a frame behind, or showing other
text (the agent redrawing late, in pieces, or a state of its own in between), keeps the
client's line drawn without a flicker. Once the agent drew other text and neither a key was
typed nor anything confirmed for the **settle window** (2 s, `prediction_settle_ms`), the
drawn line goes and the screen shows the agent's (a correction). Typing on extends the window:
what is typed is drawn while keys come, and a line the client got wrong is corrected once
typing pauses; the next key is drawn at once, on the agent's line.

An agent that only lags (every frame shows an older state of the client's line, or none of
the keys) gets four windows (8 s) after the last key or its last progress before a
correction: its echo, however late, catches up with what is drawn. **The echo is compared first, never redrawn:** a frame showing the
client's line, or any state of it on the way there (a key and its undoing bring back a line
already drawn: the latest such state counts), confirms the keys and changes no cell on the
screen, no cursor move, and the typing trace counts it as confirmed, not corrected. A resize,
the alternate screen left, or a mask the agent drew where a key was drawn drops the drawn line
at once; a frame where the line's prompt is not found keeps it as other text does.

## Recognising an agent

An agent is recognised from what the program says about itself: an OSC 7501 status
report, or its name in the window title (Claude Code, Codex, Antigravity, Gemini,
opencode, ...), until it leaves the alternate screen or the PTY is seen in canonical
(line) mode: agents read their input raw, so a line-mode PTY means a shell is running a
command (the agent exited, or something it started reads the terminal), and a shell, an
ssh session or a password prompt started from there is not treated as the agent's input.
The app can also say so (that hint is kept).

## Never in front of a secret

Instant typing is off, and keys (editing keys too) wait for their echo, when:

- the PTY is in canonical mode without `ECHO` (a password read by the kernel), or its mode
  is not known yet (the first key after attaching waits for the first ACK);
- the caret's row (left of the caret) or one of the two rows above reads like a prompt
  for a password, passphrase, passcode, token, secret, API key, PIN, OTP or code (the word,
  and the row ending in `:`, `?`, `>`, `›` or a full-width `：`/`？`, or the word followed by
  `:`); a mention such as "1.2k tokens" in a transcript is not a prompt. The word for a
  password in the languages sudo, ssh and PAM are translated into most often (Passwort, mot
  de passe, contraseña, senha, пароль, パスワード, 密码, 비밀번호, ...) counts too;
- the row right above the caret's names a password, passphrase, API key or private key
  outright, even without a prompt's punctuation ("Enter your API key" over an input box);
- the character before the caret is a mask (`*`, `•`, `●`), or the agent drew a mask where a
  key had been drawn on that row (the row is not predicted again until Enter);
- the program asked for no prediction (below);
- the setting says so.

A plain shell keeps the conservative rules of the README's echo-prediction section.

## Settings

`"prediction_mode"` in the app's `settings.json` (read within a second of a change):

| value | |
|---|---|
| `off` | nothing is predicted (as `"echo_prediction": false`) |
| `conservative` | shells and full-screen programs after an echo proved the line (the behaviour before) |
| `agents` (default) | as `conservative`, and every key at once in a terminal running an agent |
| `everywhere` | as `agents`, and every key at once in any full-screen program |

`"prediction_settle_ms"` (300 to 10000, default 2000): the settle window, how long a line typed
or edited in the client that the agent does not show stays drawn (from the last key typed, or its
last confirmation) before it is replaced by the agent's.

## Asking for no prediction: `CSI ? 7578 h`

A program can ask the terminal not to draw its input early, for example around a secret
it reads in raw mode:

```
printf '\e[?7578h'   # do not predict my input
printf '\e[?7578l'   # prediction allowed again
```

`7578` may also be one of a list (`CSI ? 2026;7578 h`). The request holds until it is
reset with `CSI ? 7578 l` or a full reset (`ESC c`), also across a reconnection (a program
reading a secret when the line dropped still is). It is a private mode of Regina's apps;
other terminals ignore it. A program that cannot
send it (Claude Code today) is still covered by the rules above.

## Measuring

`shared/echo-predict/src/agent.rs` has `keypress_to_display_latency_table`: keys every
120 ms over a simulated round trip of 30, 80 and 150 ms to a Claude-like, a Codex-like
and an Antigravity-like prompt (300 ms of work per key, no synchronized output, the row
cleared and written in pieces, a spinner repainting the box), through the real
libghostty-vt, checking that everything drawn is a state the program then really draws:

```sh
cd shared && ZIG=$(mise where zig@0.16.0)/zig cargo test -p regina-echo keypress_to_display_latency_table -- --nocapture
```

With a typing trace on (docs/typing-trace.md) every editing key is logged with its name
(`"edit": "word_rubout"`, ...) and whether it was executed in the client, and the report
counts them per key (`backspace 3/3, word_rubout 1/2`) with the corrections made after the
settle window (`corrected after the settle window: 1`) and the freezes (`freezes: 0`): a key
typed into a line drawn at once that the next frame did not show, either not drawn at all, or
painted or handed to the view more than one frame (16.7 ms) after it was typed. It also names the
longest stretch of work on the typing thread and of the sync work holding the terminal
(`main thread: longest 4.1 ms (terminalKey: input and frame), 0 longer than one frame`).

`mobile/regina/data/tests/typing_priority.rs` measures the app's own path while the server streams
(above, "Typing comes first"):

```sh
cd mobile/regina/data && cargo test --test typing_priority -- --nocapture
```

`mobile/crates/regina-client/tests/latency.rs` measures the part prediction hides against
a real core on a slowed loopback: key to ACK and key to the program's echo for bash, a
Claude-like and an Antigravity-like prompt.
