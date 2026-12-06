# Instant typing in agent prompts

Regina draws what you type in a remote terminal before the remote program echoes it
(local echo prediction, `shared/echo-predict`). In a shell it waits for the first echo
of a line to prove the shell echoes what is typed, then draws every key at once. In an
agent's prompt (Claude Code, Codex, Antigravity, opencode, Gemini, ...) that is too
cautious: the agent repaints its whole input box on every key, often late, and the
first keys of every prompt waited a round trip and the program's own time.

## What it does

In a terminal running an agent, every printable key is drawn **in the frame it is typed
in**, from the first key of a prompt, at the agent's caret, and stays drawn over the
agent's own repaints until the agent draws the same text:

- A repaint that is **behind** (the box as it was, or with fewer keys: the agent has not
  taken the latest keys yet, a spinner tick redraws an older state, or the row is cleared
  and written again in pieces) keeps the drawn keys.
- A repaint showing the predicted text **confirms** it.
- A repaint showing **anything else** drops the drawn keys in that frame, and the screen
  shows only what the agent drew.
- A key typed while the agent is half way through a synchronized redraw is drawn over the
  last finished frame, and the predicted caret is drawn even while the agent hides its
  cursor.
- The box moving to another row (the transcript grew) takes the drawn keys with it.
- Enter, Escape, Tab, Up and Down, control keys, pastes, clicks, a resize, leaving the
  alternate screen, and keys the model does not know drop what is drawn at once; nothing
  predicted survives an Enter. After such a key, the next key is drawn once the agent has
  visibly answered it. Keys the agent takes nothing from for 1.5 s are dropped.
- Edited in place: Backspace, Delete, Left, Right, Ctrl+W, Ctrl+U, Ctrl+K, Home and End
  (the last four only from an empty input). Keys sent in the Kitty keyboard protocol
  (`CSI u`) are the glyphs they type; key releases are nothing. Wide characters (CJK,
  emoji), compositions (IME, dead keys) and `?` or `!` as the first key of a prompt are
  not drawn early.

An agent is recognised from what the program says about itself: an OSC 7501 status
report, or its name in the window title (Claude Code, Codex, Antigravity, Gemini,
opencode, ...), until it leaves the alternate screen or the PTY is seen in canonical
(line) mode: agents read their input raw, so a line-mode PTY means a shell is running a
command (the agent exited, or something it started reads the terminal), and a shell, an
ssh session or a password prompt started from there is not treated as the agent's input.
The app can also say so (that hint is kept).

## Never in front of a secret

Instant typing is off, and keys wait for their echo, when:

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

`mobile/crates/regina-client/tests/latency.rs` measures the part prediction hides against
a real core on a slowed loopback: key to ACK and key to the program's echo for bash, a
Claude-like and an Antigravity-like prompt.
