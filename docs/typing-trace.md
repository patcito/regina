# Typing trace

A typing trace records, for one terminal, what happens to every key: when it was typed,
whether it was drawn at once and why (or why not), when the core acknowledged it, when the
program's output arrived, and when drawn keys were taken back. It is for finding out where
typing latency comes from in a real session, with a given agent.

## Turning it on

In the app's `settings.json` (read within a second):

```json
{ "typing_trace": "on", "typing_trace_label": "agy" }
```

records every open terminal (and every terminal attached while it is on) until
`"typing_trace"` is set back to `"off"` (or removed), for at most 10 minutes or 8 MiB per
terminal. A trace that reached that limit is not started again until the setting is turned
off and on again.

```json
{ "typing_trace": "marker" }
```

arms the marker phrase instead: typing `typing from agent <name>` then Enter in a terminal
starts its trace labelled `<name>` (for example `typing from agent claude`), and
`typing from agent stop` then Enter stops it. The name may only hold `A-Z a-z 0-9 - _`
(anything else is not the phrase). The phrase is typed text: the program receives it too
(the trace notes that). It only counts when typed key by key: never in a paste, never in
the program's output, never at a secret prompt. A soft keyboard that commits whole words at
once does not type it key by key.

The files go to the app's settings folder, `traces/` (`~/.config/regina-app/traces` on
Linux), created `0700` (a `traces` that is a symbolic link is refused), each file created
new with `0600` (never through a link left in the folder), and are never sent anywhere.
Only the newest 40 trace files are kept: older ones are deleted when a trace starts.

- `typing-<unix ms>-<label>.jsonl`: the log (the label keeps only `A-Z a-z 0-9 - _`, so it
  never names another folder);
- `typing-<unix ms>-<label>.report.txt`: the summary, written when the trace stops.

## What is in it

One JSON object per line with `id`, `t_ms` (monotonic, from the start), `wall_ms` and `ev`:
`start`, `mode` (prediction mode, agent recognised, title), `key` (`class`, `len`, `seq`,
`predicted`, `why`, `secret`, and `edit` for an editing key: `backspace`, `word_rubout`, `home`,
...), `ack` (`seq`, `echo`, `icanon`), `output` (`len`, `hash`,
`sync`, `cursor_hide`, `cursor_show`, `clear`, `showing`), `drop` (`why`), `paint` (`keys`,
`ms`: a frame given to the app after keys drawn at once, the slowest of them), `freeze`
(`why`: `late paint` with `keys` and `ms` when keys drawn at once reached a frame more than one
frame, 16.7 ms, after they were typed; `not drawn` with `seq` and the predictor's `reason` when a
character or an editing key typed right after one drawn at once was not drawn), `agent`,
`marker`, `focus`, `resize`, `stop`. The format is described in
`mobile/crates/regina-terminal/src/trace.rs`.

The report gives keystroke to visible (0 for a key drawn at once, else the program's first
output after the key's ACK), keystroke to ACK, the program's answer after the ACK, key to
local paint (from a key drawn at once to the first frame the app was given after it: the
client's own time, where a slow local path shows), the freezes (keys typed into a line drawn at
once that the next frame did not show: not drawn mid-line, or painted later than one frame, and
the longest), the drops and the longest wait. When editing keys were typed it also counts them, in all and
per key, as executed in the client at once / typed (`editing keys: 4 (3 executed in the
client at once)`, `backspace 2/2, word_rubout 1/2`), and the drops that corrected the
client's line after the settle window (docs/instant-typing.md). Example (from the test with an 80 ms round trip):

```
keys: 2 (2 drawn at once)

keystroke to visible         p50      0 ms   p95      0 ms   max      0 ms
keystroke to ACK             p50     80 ms   p95     80 ms   max     80 ms
program answer after ACK     p50     15 ms   p95     15 ms   max     15 ms
key to local paint           p50      0 ms   p95      0 ms   max      0 ms
freezes: 0 (0 keys not drawn mid-line, 0 painted later than one frame, longest 0 ms)

predictions dropped: 0 (0 because the program drew something else)
corrected after the settle window: 0
longest wait for a key: 0 ms
```

## Privacy

The key events keep each key's class and length, also at a secret prompt (a password's
length and typing rhythm are in the log, never its text).

- Typed text and the program's output are **not** recorded: keys are recorded by kind
  (`printable`, `backspace`, `enter`, ...) and length, output by length, a hash and a few
  flags.
- `"typing_trace_text": true` keeps typed text and output text, to show exactly what an
  agent drew. The files then contain what you type and what the terminal shows. Even then
  nothing is kept while what is typed may be a secret: the PTY reads without echo, the
  caret's row or the two above read like a password, passphrase, token, secret, API key,
  PIN, OTP or code prompt, the program masked a key, or it asked for no prediction.

## Not yet

The core's half (input received, written to the PTY, output chunks, ACKs sent, termios,
status signals) with `rgn trace start|stop|status|export` and a request routed with `on`,
a Record item in the tab menu and the command palette, and a red dot on a tab being
traced, are planned as the next steps; this trace is the app's half.
