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
- **The client's own path:** a key is sent and drawn before the output waiting in the app is
  parsed (a large frame, another terminal's flood, history), which goes in right after.

`mobile/crates/regina-terminal/tests/typing_freeze.rs` types a 124-key sentence with a typo fixed
on the way at 14 keys a second into a Claude-like prompt over a link that delays, stalls with a
redraw left open, reorders and repeats ACKs, carries large frames, late and stale echoes and
terminal queries, to an agent taking 15 to 300 ms a key, with a selection made part way. After
every key the next frame must show everything typed so far, no later frame may show less, and
the PTY gets every key unchanged and in order. It fails on 0.1.46 at the key past the row's end.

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
typed into a line drawn at once that the next frame did not show, either not drawn at all or
painted more than one frame (16.7 ms) after it was typed.

`mobile/crates/regina-client/tests/latency.rs` measures the part prediction hides against
a real core on a slowed loopback: key to ACK and key to the program's echo for bash, a
Claude-like and an Antigravity-like prompt.
