# herdr-core API

`hc.openrpc.json` is the whole request/response API as an
[OpenRPC](https://open-rpc.org) document: every method with its params,
result and errors in JSON Schema. It is generated from the Rust types (a
test fails when it is stale), and `rgn schema` or the `rpc.discover` method
returns the same document from a running core.

This file covers what OpenRPC does not describe: the two connection modes,
the attach stream, and event notifications.

Status: preview (protocol generation 1, version 0.x).

The API only grows. `released.openrpc.json` is the API as last released;
a test fails on any change that would break a client of it: a removed
method, param or result field, a new required input, an input that accepts
less, or an answer that can carry a new kind of value or loses its type.
At each release, copy `hc.openrpc.json` over it. A real break needs a new
protocol generation, decided on purpose.

## Connecting

On Unix, core listens on a Unix socket; on Windows, it uses a named pipe.
See [endpoint rules](../docs/security.md#state-and-endpoints) for default paths,
fallbacks, and overrides. `rgn connect` speaks the same protocol over
stdin/stdout, so `ssh box rgn connect` is a remote core.

A connection starts in **plain mode**: JSON-RPC 2.0, one message per line.
Any language or `socat` works.

```
→ {"jsonrpc":"2.0","id":1,"method":"terminal.list","params":{}}
← {"jsonrpc":"2.0","id":1,"result":{"terminals":[...],"hidden_finished":0,"machines":[]}}
```

Errors are JSON-RPC errors with a stable kind and a hint:

```
{"code":-32000,"message":"no terminal t9","data":{"kind":"not_found","hint":"..."}}
```

A direct QUIC or TLS-TCP connection (`quic_listen`, `tcp_listen`) first sends
`REGINA-AUTH\n`, the token length (u32 LE) and the token. A token from
`quic_clients` names the client: `hello` answers with `client: {name, read_only}`.
A read-only client may call only `hello`, `server.status`, `templates.list`,
`terminal.list`, `terminal.get`, `terminal.read`, `terminal.attach` (always as
an observer), `terminal.wait`, `doc.get`, `events.subscribe`, `machine.list` and
`rpc.discover`; anything else (file reads included: files can hold secrets such as
the shared token) fails with kind `forbidden`, and its input, resize and focus
frames are dropped. A read-only key cannot dial in as a core (`hello` with `core`).

`hello` with `{"framed": true}` switches the connection to **framed mode**
after its reply. Use framed mode for `terminal.attach` and the four upload
methods `terminal.put_begin`, `terminal.put_chunk`, `terminal.put_finish` and
`terminal.put_abort`. Other methods work in both modes.

## Framed mode

Every frame: `[channel u32 LE][kind u8][len u32 LE][payload]`, payload at
most 16 MiB.

| kind | name | payload |
|---|---|---|
| 0 | DATA | channel 0: one JSON-RPC message; other channels: stream bytes |
| 1 | CREDIT | u32 LE: bytes the receiver consumed |
| 2 | CLOSE | the channel is over; from the core, a JSON reason |
| 3 | RESIZE | u16 LE cols, u16 LE rows: viewer → core, core → observer |
| 4 | FOCUS | viewer → core: 1 gained focus, 0 lost it |
| 5 | FACTS | viewer → core: JSON display facts (`Display` in the schema) |
| 6 | AUTOMATIC_INPUT | viewer → core: terminal-generated reply bytes, not human activity |
| 7 | PTY_STATE | sampled termios flags (u8), cumulative input ACK (u64 LE) |
| 8 | INPUT_SEQ | human input sequence (u64 LE), then the frame's input bytes |
| 9 | SCHED_FOCUS | restored scheduling priority (0 or 1) without changing the size owner or sending a program focus event |
| 10 | READY | core → viewer, `deferred_history` only: u16 LE cols, u16 LE rows, u32 LE history lines to follow |
| 11 | HISTORY | core → viewer, `deferred_history` only: u32 LE lines, u16 LE cols, then VT bytes for those lines |
| 12 | HISTORY_END | core → viewer, `deferred_history` only: u32 LE history lines sent in all |

Channel 0 carries JSON-RPC both ways. Calls on it run side by side.

### Attach streams

`terminal.attach` returns a `channel`. On it the core sends the first paint
(the current screen, optional history, the latest status report and title,
and `CSI ?9001h` or `l`: whether the program asked for win32-input-mode,
as Windows' ConPTY does when it starts), then the program's raw output,
minus terminal queries the core already answered. The core never encodes
keys: a viewer that honors 9001 sends key events in that format itself.
The viewer sends keys as DATA on the same channel, and RESIZE,
FOCUS and FACTS as it changes. The last active viewer sets the size
(active: it attached, typed, resized or gained focus); `observe` viewers never type or resize.
Automatic query answers (including mode 2048 reports, kitty graphics and XTGETTCAP
replies) use AUTOMATIC_INPUT, not DATA. Their bytes reach the program unchanged,
including duplicates from multiple viewers, but do not take size/display ownership
or reset the human quiet period. They follow the same input serialization as DATA.
Tag replies at their source, never by inspecting their bytes; arbitrary splits are valid.
Cores advertise `automatic_input` in `hello.features`; `terminal.attach` confirms
`automatic_input: true` only for a supporting path. Clients must require both before
sending kind 6; absent/false means send DATA (legacy activity behavior). Old cores
ignore unknown local frame kinds, so sending kind 6 without negotiation loses input.
Relays preserve the tag and close a previously capable stream if support is lost
on reconnect; attach again to negotiate the fallback. Untagged DATA is unchanged.
Observers may opt in with `resize_notifications: true` on `terminal.attach`:
the client must apply incoming RESIZE before consuming subsequent DATA.
The reply confirms `resize_notifications: true` only when every core on the path
supports it. False or an absent field means the client must track size through
size events instead; no replacement paints are injected for this request.
Cores advertise `resize_notifications` in both hello requests and replies, so an
older intermediate relay cannot silently drop the grid announcements. If a
previously capable path loses support on reconnect, its stream closes; attach
again to negotiate the fallback.
These confirmed observers receive the terminal's actual grid before their first paint.
When that grid changes, pending output is superseded by RESIZE followed by an
authoritative paint (starting with CAN to cancel any unfinished sequence).
Size/paint pairs share stream ordering and wait for DATA credit; RESIZE itself
does not consume credit. Intermediate unsent grids are coalesced, and a paint is
serialized only when the observer has credit. The attach reply precedes stream
frames, including on core-to-core relays and reconnects.
Without this opt-in, existing event-driven observers keep their previous output
behavior: no additional resize paints or RESIZE frames.

### Deferred history

A viewer that can show a terminal before its scrollback arrives sends
`deferred_history: true` on `terminal.attach` (cores that support it list
`deferred_history` in `hello.features`). The reply confirms
`deferred_history: true`; false or absent (an older core, or a terminal on
another machine whose core lacks the feature) means the old stream: the
history is in the first paint and none of kinds 10-12 come. Without the
opt-in nothing changes.

Through a relay (`machine/t7`) the opt-in goes on to the next core only when
that core lists `deferred_history` in its hello; otherwise the relay asks
for the old stream and replies false. Confirmed, the relay passes READY,
HISTORY and HISTORY_END through unchanged and in their place among the
bytes. Credit stays end to end: the viewer's CREDIT for HISTORY bytes goes
to the core that sends them, so a viewer that stops reading stops the
history there. Repaints from the far core pass through as DATA. If the
line drops before HISTORY_END, the relay sends what the viewer still waits
for: READY (with 0 lines) if it had not come, then HISTORY_END with the
lines that did come. The stream stays open; the reattach after the line
returns brings a plain repaint and no more history.

Confirmed, the stream is:

1. The first paint without any history: the screen with its cursor, modes
   (mouse, keyboard, bracketed paste, ...) and title, the status reports and
   the `CSI ?9001` mode, as above. A confirmed observer gets RESIZE first.
2. READY: `[cols u16][rows u16][lines u32]`, all LE. The grid the paint was
   made for, and how many history lines will follow (`min(history, what
   there is)`, the hidden main screen's while a full-screen app runs). The
   terminal can be shown now: typing, selection and scrolling work. The
   paint, any PTY_STATE and READY are taken while output is held, so no
   output byte lands between the screen and the history's starting point.
   If the paint is replaced before it went out (a confirmed observer's
   resize, or a viewer too far behind), READY waits for the replacement
   paint and carries its grid. Nothing on the way to READY grows with the
   history, also behind a full-screen app: its main screen is copied for
   the history only after READY.
3. The live stream, raw as before, and in between its DATA frames the
   history, newest first: each HISTORY frame holds the lines just above
   those sent before it. Payload: `[lines u32][cols u16][VT]`: `lines`
   rows, oldest first, CRLF between rows and none after the last, SGR reset
   at both ends, colors and styles kept, no cursor or mode changes. A
   wrapped line is one row per screen row. Render a chunk by feeding it to
   a scratch emulator `cols` wide and `lines` high and taking its rows, then
   prepend them to the viewer's scrollback. `cols` is the width when the
   chunk was made; it changes after a resize.
4. HISTORY_END: `[lines u32]`, the number of history lines sent in all.
   Until it comes, show a loading state above the loaded history.

Ordering: READY follows the first paint and its PTY_STATE; HISTORY frames
only follow READY, one chunk of roughly 32 KiB of cells at a time. Live
output goes first, then the two take turns, so typing never waits behind
history. HISTORY payload bytes use credit like DATA (send CREDIT for them);
READY and HISTORY_END do not. Rows that scroll into the history after the
attach reach the viewer as live output, not as HISTORY, so no row comes
twice. HISTORY_END can come with fewer lines than READY announced when the
rows went meanwhile (the scrollback limit dropped them, a reset cleared
them, a resize pulled them back onto the screen, a full-screen app left
before its main screen was copied, or the terminal ended).
CLOSE can come before HISTORY_END; the history is then incomplete. A
repaint (a viewer too far behind, or a confirmed observer's resize)
replaces the live screen only; the history keeps coming. `rgn attach` does
not opt in: a plain terminal cannot put lines above its scrollback, so it
keeps the history in the first paint.

Flow control: a stream starts with 256 KiB of credit. The viewer sends
CREDIT for the bytes it has written out. A viewer that falls more than
4 MiB behind gets a fresh repaint instead of the backlog. A stalled stream
never blocks channel 0 or other streams.

A viewer detaches by sending CLOSE; the core answers with an empty CLOSE.
When the program ends, the core sends CLOSE with
`{"reason":"exited","exit_code":0,"signal":null}` (`reason` as in the
terminal record: exited, killed, server_stop, ...).

### Sequenced input

The ordering contract lasts for the connection. Number each attachment independently.

- To use mixed input on a direct QUIC attachment, send `ordered_key_datagrams` in the framed hello's `features` array and wait for the same feature in the reply. `DatagramClient::dial` makes this offer and returns the open stream plus an optional datagram handle. With a custom hello, `DatagramClient::from_dialed` checks the negotiated result. Start at 1 and use consecutive numbers for both `KeyDatagram` and stream `INPUT_SEQ`. Retry a key with the same number and bytes. A stream frame that arrives first waits for any lower number. Up to 64 out-of-order frames totalling at most 4 MiB can wait; an in-order frame has no size limit of its own. Exceeding either bound closes the viewer.
- A plain direct hello keeps stream-only mode, as do local, SSH, TCP and core-to-core connections. Stream-only connections accept increasing sequence numbers with offsets and gaps, ignore key datagrams and support relayed terminal addresses. The explicit `stream_input_only` feature takes precedence over a mixed offer and is understood by receivers that previously defaulted to mixed mode. Use an ordinary stream dial for relay sessions.
- With an older receiver that omits `ordered_key_datagrams`, send exclusively on the reliable stream. `regina_echo` permits `INPUT_SEQ`; a hop without it uses legacy DATA. DATA carries no per-key acknowledgement. Older hops retain the delivery guarantees of their installed versions.

On a direct attachment, `PTY_STATE` on the stream and `EchoSyncDatagram` report the same committed watermark. A positive watermark covers the sequenced frames through that number under the selected ordering contract. It advances when the daemon accepts the whole frame into its input handling, including its input gate, or enqueues the resulting bytes to its holder writer. Socket transmission, the holder's PTY write, program execution and visible echo happen downstream. A sequenced handoff that fails because the holder is lost for good closes that attachment; inspect the terminal before re-entering input on a new one. A handoff that fails while the holder relinks parks the input instead: under the mixed contract the frames are kept and the sender's retry of the same numbers is delivered in order, on a stream-only connection later frames still flow but the watermark never advances past the lost frame for the rest of the attachment.

A relay translates confirmed upstream numbers to the original client numbers. Its disconnected buffer admits complete frames only. Ctrl-C clears unsent input. Overflow closes the viewer and discards the entire buffer. A canceled sequence, downgrade to DATA, or an unconfirmed sequenced write on a lost line prevents later ACKs from covering that gap for the life of the downstream attachment. The same downstream sequence is forwarded at most once. A zero ACK reports no positive confirmation. Output CREDIT counts bytes the viewer consumed in the opposite direction.

When reattaching, a relay restores the focus snapshot and uses SCHED_FOCUS for changes during the call. Older hops may ignore that scheduling update until the next regular FOCUS. Terminals resume independently. Viewers of the same terminal resume in activity order to preserve size ownership.

## Events

`events.subscribe` replies with a snapshot (`seq`, matching terminals) and,
in framed mode, a channel; in plain mode the connection then carries only
notifications. Notifications are JSON-RPC messages without an id:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":42,"type":"status","terminal":"t7","data":{...}}}
{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":42}}
{"jsonrpc":"2.0","method":"missed","params":{"seq":57,"terminals":[...]}}
```

Each event's `data`, and how to apply it to a snapshot:

| type | data | apply |
|---|---|---|
| `created` | the whole `Terminal` record | add it |
| `lost` | `{reason, exit_code, signal, finished_ms: null}` | kept terminal remains `live`; set these, clear `pid` and drop `foreground` |
| `restarted` | the whole `Terminal` record | replace it; reattach to the new shell |
| `keep` | `{keep}` | set `keep` |
| `finished` | `{reason, exit_code, signal, finished_ms}` | set `state: "finished"` and these, and drop `foreground`; status is cleared just before (a `status` event) |
| `removed` | `{}` | drop it |
| `status` | `{status, records, reported}`: the root status (null when cleared), every record by key, whether it ever reported | replace all three |
| `turn` | `{turn, state}`: the turn counter after a turn ended, and the word it ended on | set `turn` |
| `title` | `{title}` | set `title` |
| `labels` | `{labels}`: all labels now; plus `record` (the whole `Terminal`) when it newly matches your filter | replace `labels`; with `record`, add it; with a label filter, a terminal that no longer matches leaves your view (you still get this event) |
| `name` | `{name}`: its new name (`terminal.rename`) | set `name` |
| `size` | `{cols, rows}` | set both |
| `foreground` | `{pid, name, argv, cwd}`, or null: what runs in it now (the foreground process group's leader) and its folder; read about twice a second | set `foreground` |
| `ports` | `{ports, added, removed}`: lists of `{proto, address, port, pid, process}`, the TCP sockets its programs listen on now and what changed, each with the process that opened or closed it; looked for about every 2 s, only while anyone subscribes (the first look after a quiet spell reports what changed since the previous look, at first everything as added) | nothing (not on the record; `terminal.ports` lists them) |
| `attached` | `{viewer}`: a `ViewerView` (client, channel, kind, mode, relay, size, owns_size, input, focused, since_ms) | nothing in the record; `terminal.get` lists `viewers` |
| `detached` | `{viewer}`: the `ViewerView` as it was | nothing in the record. A program's end closes every viewer: one `detached` each follows its `finished` (or `lost`) |
| `forward` | `{change, local, url, machine, port, connections}`, no `terminal`: a forward was `added` or `removed`, or its open `connections` changed; only for subscribers that select no terminal and no document | keep your list of forwards (`forward.list` is the snapshot) |

What a person watching a terminal wants maps onto these: a client connected
is `attached`, a size change is `size`, the terminal closing is `finished`
(`exit_code` and `signal` carry the child's exit) then `removed`, and a kept
terminal losing its program is `lost`. `server.clients` lists every connected
client (what its `hello` `client` said it is: `app`, `cli`; `core` for another
core), its transport, viewers and event subscriptions. Clients that do not
recognise a type ignore it.

`terminal.describe` lists these types (and every method taking a `terminal`)
for one terminal, so a client can discover a terminal's API at run time; a
test keeps that list, this table and the core's emits in step.
`terminal.process` is the terminal's process view: `child` (what it started),
`foreground`, the `tree` under the child, or `exit` once finished.

Terminals on machines this core added are in the same stream, addressed as
seen from here (`rohan/t7`), in the same order and filters (`terminal`,
`children_of`, labels). When a machine's line comes back, its terminals that
changed meanwhile arrive as `created` again (replace the record) and those
that went as `removed`; forgetting the machine removes its terminals.

`run --keep` or `terminal.keep {terminal, keep}` keeps a lost terminal live
without a program until this machine's shell can start in its last observed
folder (then its start folder, then home). The original command is never
re-run. Loss closes existing attach streams with its reason; wait for
`restarted` and attach again. An exit with a code and explicit kill stay final.
Death by signal without an exit code is loss (`signaled`) for kept terminals;
non-kept behavior is unchanged. Windows reports no signals, so `signaled` never
fires there: native termination normally reports an exit code. A replacement
killed by a shutdown signal is lost again instead of closing its record.
Repeated failures back off by 1.5, 3, 6, 12, 30, then 60 seconds forever; a
program that lived at least 10 seconds resets the delay. Recovery
runs on every OS after a grace delay, but not while the core stops/restarts
or Windows reports session shutdown. During recovery, send/keys/interrupt/attach
return `unavailable`: "lost, waiting for its new shell"; retry after `restarted`.
Server stop parks kept terminals; the next core start gives them fresh shells.
Waits end on `lost` as on `finished`: they follow the program, not the kept record.

An initial spawn that times out remains claimed with `reason: "spawn_pending"`;
input/attach are unavailable until the holder answers. It may already be running,
so core does not clear the claim or start another program on a guess. Explicit
kill cancels it; a core restart reconciles the holder. A late spawn failure clears
the claim and retries if kept, or finishes if keep was disabled.

`reason` on a finished terminal: `exited`, `killed`, `server_stop`,
`host_shutdown`, `holder_lost`, `stopped_by_restart`. Kept live records may
also have `reason: "signaled"` while waiting for a new shell. `seq` rises by one per event, in order. A `heartbeat`
arrives every 15 s with the current `seq` (when no events are queued for you). A subscriber that falls behind
gets `missed` with a fresh snapshot: drop events whose `seq` is not above
it. `seq` restarts with each core process; take a fresh snapshot after
reconnecting.

## Documents

`doc.get {name, on?}` reads opaque JSON and its version. An unwritten name
returns `{value: null, version: 0}`. `doc.set {name, value, version, on?}`
writes only if the version matches, returning the new version. A stale write
fails with kind `conflict` and the current version in its message; read again
before retrying. Writing null deletes the value but retains the version, so
an old writer cannot recreate it unnoticed.

Names follow the terminal name rules. Each value is limited to 1 MiB of
serialized JSON. Documents persist atomically in `docs.json` in core state,
survive restart and handover, and disappear when that state is wiped. Core
never interprets their contents. A broken document file is warned about and
renamed to `docs.json.bad`; the core starts with empty documents rather than
making terminals unavailable. These methods are API-only, with no CLI verb.

Unfiltered event subscribers receive changes as:

```
{"jsonrpc":"2.0","method":"event","params":{"seq":43,"type":"doc","data":{"name":"herdr-app","version":2}}}
```

There is no `terminal` on a doc event. Changes on an added machine arrive in
the same stream with `machine: "rohan"` (this core's name for it). Terminal,
parent and label filters exclude doc events. A subscription may also name the
documents it wants — `docs: ["name", "prefix*"]`, where a name ending in `*`
is a prefix — and hears theirs; naming narrows, as it does in every other
dimension. Naming documents alone gives an empty terminal list in the initial
snapshot and every `missed` snapshot. Naming documents and terminal filters
receives both kinds of events. The event carries no value;
call `doc.get` to read it, using `on` for another machine.

Subscribe before reading. Read documents after subscribing or reconnecting,
a `missed` notification, or a remote machine reconnect: snapshots contain
terminals only, not documents, and changes while disconnected are not replayed.
A remote stream's `missed`, and each successful establishment of its event
subscription (including the first connection), are reported locally as `missed`
to unfiltered and document subscribers, using the local sequence. Refetch documents on all
watched machines after it.

## Status

A terminal's status is whatever its program reported through OSC 7501, the
Program Status Protocol (`idle`, `working`,
`done`, `blocked`, `error`, ...), stored as reported. rgn never infers status
from the screen. Programs that don't speak 7501 have no status.
