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
`"typing_trace"` is set back to `"off"` (or removed), for at most 10 minutes or 8 MiB.

```json
{ "typing_trace": "marker" }
```

arms the marker phrase instead: typing `typing from agent <name>` then Enter in a terminal
starts its trace labelled `<name>` (for example `typing from agent claude`), and
`typing from agent stop` then Enter stops it. The phrase is typed text: the program
receives it too (the trace notes that). It is never read at a secret prompt.

The files go to the app's settings folder, `traces/` (`~/.config/regina-app/traces` on
Linux), created `0700`, each file `0600`, and are never sent anywhere:

- `typing-<unix ms>-<label>.jsonl`: the log;
- `typing-<unix ms>-<label>.report.txt`: the summary, written when the trace stops.

## What is in it

One JSON object per line with `id`, `t_ms` (monotonic, from the start), `wall_ms` and `ev`:
`start`, `mode` (prediction mode, agent recognised, title), `key` (`class`, `len`, `seq`,
`predicted`, `why`, `secret`), `ack` (`seq`, `echo`, `icanon`), `output` (`len`, `hash`,
`sync`, `cursor_hide`, `cursor_show`, `clear`, `showing`), `drop` (`why`), `agent`,
`marker`, `focus`, `resize`, `stop`. The format is described in
`mobile/crates/regina-terminal/src/trace.rs`.

The report gives keystroke to visible (0 for a key drawn at once, else the program's first
output after the key's ACK), keystroke to ACK, the program's answer after the ACK, the
drops and the longest wait. Example (from the test with an 80 ms round trip):

```
keys: 2 (2 drawn at once)

keystroke to visible         p50      0 ms   p95      0 ms   max      0 ms
keystroke to ACK             p50     80 ms   p95     80 ms   max     80 ms
program answer after ACK     p50     15 ms   p95     15 ms   max     15 ms

predictions dropped: 0 (0 because the program drew something else)
longest wait for a key: 0 ms
```

## Privacy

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
