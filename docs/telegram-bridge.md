# Telegram bridge: an agent's tab in a Telegram group

A tab can be linked to a Telegram group (or a private chat with a bot). What
the agent in that tab says goes to the group, and what you write in the group
is typed into the agent, as if you typed it at the keyboard. Two agents can
share one group, each with its own bot, and you talk to one of them by
replying to its message or mentioning its bot.

This is remote input into a shell. Whoever can make the core type text into a
terminal can run anything as you on that machine. Most of this page is about
who can do that and what keeps everyone else out. Read
[Who can type into your terminal](#who-can-type-into-your-terminal) before
you turn input on.

## In short

- **Where it runs.** The core of the machine where the agent runs does all of
  the Telegram traffic, with Telegram's Bot API over HTTPS
  (`api.telegram.org`, certificates checked). The app only sets it up. For a
  tab on another machine the app's request is routed to that machine's core,
  the same way `agent.theme` is (COMPAT M5), and the bot token is kept there.
- **Setting it up.** Right-click a tab, **Telegram…**. Give it a bot token of
  its own or use the general one (Settings > General > Telegram), the chat id
  of the group, and turn on what you want: **Send output to Telegram**,
  **Type messages from Telegram**. `rgn telegram` does the same from a shell.
- **Output** is the agent's own words (a finished turn's summary, what it
  waits for, errors, its notifications) and, when **Screen text** is on, the
  new lines the terminal shows once it goes quiet. Never raw screen redraws.
- **Input** is accepted only from Telegram users you allowed, only in the
  linked chat, only as plain text, rate limited and size capped. A message is
  typed then Enter is pressed (a trailing `\` leaves Enter out).
- **⛔** on one of the bot's messages means "don't send me this kind of
  message again" for that tab (see [⛔: don't send this again](#-dont-send-this-again):
  Telegram's reaction list has no ⛔, so a ⛔ *reply* is the reliable form).
- Turned off with one switch per tab, one in Settings for the whole machine,
  and `telegram = false` in the core's `config.toml` that no app can undo.

## Setting up a bot (once)

1. In Telegram, talk to **@BotFather**: `/newbot`, pick a name and a
   username. It answers with a token such as `123456789:AA…`. Treat it as a
   password: anyone with it can read what the bot reads and post as the bot.
2. Add the bot to your group and **make it an administrator** (no rights
   needed beyond the default). Telegram delivers every group message and the
   reactions only to administrator bots. Without that, a bot in its default
   privacy mode only sees replies to its own messages and `/commands`, and
   never sees reactions. (BotFather's `/setprivacy` → Disable is the other way
   to see every message; it does not give reactions.)
3. One bot token per core. Telegram allows one reader per bot: two cores
   (two machines) polling the same token push each other off (`conflict` in
   the status). Tabs of one core may share a token (the general one).
4. A bot with a webhook set cannot be polled; remove the webhook (BotFather
   or `deleteWebhook`) first. The core never changes a bot's settings.

Finding the chat id: once the token is set, the core starts reading the bot's
updates and remembers the last chats it saw (`telegram.status` →
`chats_seen`, the dialog's **Chats this bot saw** list). Write anything in the
group after adding the bot, and it shows up there with its title. A group's id
is negative (`-100…` for supergroups). When Telegram turns a group into a
supergroup its id changes: the link keeps the old id and goes quiet (nothing
is typed from the new id) until you set the new one.

## Output: what goes to Telegram

Every message the bridge sends has a **kind**. The kinds are the same words
the desktop notifications use (docs/agent-notify.md), plus two of its own:

| Kind | Sent when | Text |
|---|---|---|
| `done` | a turn someone asked for finished (status `done`, or a hook's Stop), after 1.5 s for its words | `✅ <tab> finished: <summary>` |
| `waiting` | the agent waits for a person (status `blocked`, a permission hook), once per blocked spell, after 0.7 s | `✋ <tab> needs you: <why>` |
| `error` | status `error`, a hook's error, progress turned to error | `❌ <tab>: <words>` |
| `urgent` | an OSC 99 notification marked critical (`u=2`) | `🚨 <tab>: <title> <body>` |
| `command` | a shell command that ran 30 s or more ended (OSC 133) | `⏱ <tab>: command ended (exit 2) after 95 s` |
| `message` | any other notification the program raised (OSC 99, 9, 777, `rgn agent notify --event info`), except low urgency | `💬 <tab>: <title> <body>` |
| `ended` | the program in the tab ended | `⏹ <tab> ended (exit 0)` |
| `output` | **Screen text** is on and the terminal printed new lines, then went quiet (2 s without output, or 30 s of steady output, or a turn ended) | the new lines, as a monospace block |

Rules, all from the same structured signals the notifications read (the core
never pattern-matches the output to decide a kind):

- A turn nobody typed into (a monitor's wake, a timer: `activity.unasked_turn`)
  is not sent as `done`, exactly like the notifications. Input typed from
  Telegram counts as typing.
- `<tab>` is the tab's name, else its program and folder, then its terminal
  (`claude@regina (t3)`).
- **Screen text** (`output`) is the visible text of the screen and the last
  300 lines of history, compared with what was there the previous time:
  only lines that are new are sent, not lines that moved or that a program
  redrew in place. The first look after linking, or after the core restarts,
  sends nothing (it is the baseline), so linking a tab never dumps its
  history into a group. A status line at the bottom of the screen that
  changes in place (a token counter, a footer) is not sent: a changed line
  among the last 4 rows that replaces the line at the same place is skipped.
  Full-screen programs send their screen the same way.
- **Splitting.** A message is at most 4096 characters in Telegram. Longer text
  is cut at line ends into several messages; text that would need more than 3
  messages goes as a file (`output.txt`) with the first lines as its caption.
- **Rate limits.** One bot sends at most one message per second to one chat
  and 20 a minute (Telegram's group limit), 25 a second in all. When Telegram
  answers 429, the sender waits the `retry_after` it gives. At most 50
  messages wait per tab; past that the oldest `output` messages go first and
  the next message says how many were dropped. A waiting message is looked at
  again right before it goes: if the bridge, the tab's output or its kind was
  turned off meanwhile, or the tab was unlinked or moved to another chat or
  bot, it is dropped.
- **Mentions.** The bridge's own messages never tag anyone: in a plain
  message an `@name` at the start of a word gets an invisible word joiner
  after the `@`, so Telegram sees no mention (screen text is in a monospace
  block, where Telegram finds none).
- **Secrets.** Before anything leaves the machine it goes through the
  redaction patterns (Settings > General > Telegram > Redact): on by default,
  with patterns for API keys and tokens (`sk-…`, `ghp_…`, `github_pat_…`,
  `AKIA…`, `xox…-`, `glpat-…`, `AIza…`, Telegram bot tokens, JWTs, private
  key blocks, `password=…` and the like (also as the end of a name, as in an
  `.env` file: `DB_PASSWORD=…`, `AWS_SECRET_ACCESS_KEY=…`, `GITHUB_TOKEN=…`),
  `Bearer …`, `0x` + 64 hex digits,
  passwords in URLs). Every match becomes `[redacted]`. You can add your own
  patterns (regular expressions, at most 32 of at most 200 characters each).
  The bot tokens this core knows are always redacted, even with the defaults
  off. Redaction is a safety net, not a guarantee: an agent's output can hold
  a secret no pattern knows. Don't link a tab whose output you would not post.
- Only linked tabs: output of a tab that is not linked, or linked with
  output off, is never read for Telegram.

## Input: what comes from Telegram

A message in the linked chat, from an allowed person, addressed to this tab,
is typed into the terminal exactly as `rgn send` types (COMPAT T9): it waits
while someone is in the middle of typing at the keyboard (a draft), uses
bracketed paste when the program asked for it (a multi-line message is one
paste), then presses Enter (or the key the terminal was started with as its
submit key). A message that ends with one `\` is typed without Enter (the `\`
is dropped); `\\` at the end types one `\` and Enter. Control characters other
than newline and tab are taken out (a message is text, never keys: no Escape,
no Ctrl+C). Nothing else in the text means anything to the core: no commands,
no links followed, no keys by name.
A program that did not ask for bracketed paste (a plain `sh`, for one) gets a
multi-line message as typed lines: every newline is an Enter there, so each
line runs as it arrives, and a trailing `\` holds back only the last one.
A program that is blocked on a question gets the answer typed like any key.

### Who is "this tab"

Each poller sees the group through one bot. For one message:

1. It mentions a bot (`@regina_box_bot`, or a command meant for one,
   `/status@regina_box_bot`): it is for that bot's tab in this
   chat. The mention is taken out of the text.
2. Else it replies to one of the bot's messages: it is for the tab that sent
   that message (the core remembers the last 500 message ids per tab, across
   restarts).
3. Else (no mention, no reply), the chat's **Unaddressed messages** setting:
   `one` (default): to the only tab of this core that takes input in this
   chat, nothing when there are several; `all`: to every tab of this core
   that takes input in this chat; `none`: nothing.

A mention of a bot that several tabs share in one chat is ambiguous: it is not
delivered (reply to the tab's message instead), and the status says why.

### Two agents in one group

Give each tab its own bot (its own token): `@box_claude_bot` and
`@box_codex_bot`. A message that mentions `@box_codex_bot` or replies to a
message from it reaches the Codex tab only.

**Hearing each other** (the tab's **Hear the other agents** switch, off by
default): Telegram does not deliver one bot's messages to another bot unless
BotFather's *Bot-to-Bot Communication Mode* is on for the sender and the
receiving bot is an administrator (or has privacy off), and it warns that it
easily loops. The bridge does not need it: when both tabs are linked on the
same core, the core relays what one tab's bot sent to the other tab itself, as
input wrapped the way notes between agents are:
`<regina from="telegram @box_claude_bot">…</regina>`. The relay:

- takes the agents' own words only (`done`, `waiting`, `error`, `message`),
  never `output` (screen text would echo the relayed text back);
- never goes back to the tab that sent it, nor to a tab of the same bot;
- stops after 8 relays in a chat since a person last wrote in that chat, and
  relays only within 10 minutes of that person's message: two agents cannot
  keep each other busy on their own;
- at most one relay every 10 s for one pair of tabs.

Messages Telegram delivers from another bot are ignored, unless that bot's
user id is in the tab's **Allowed senders** *and* **Hear the other agents**
is on (an agent on another machine, with Bot-to-Bot Communication Mode on);
the same relay limits apply (it counts as one more agent in that chat: at most
one of its messages every 10 s per tab, and only within the person's budget
above). A copy of a message from a bot of this core is
always ignored (the core already relayed it).

### ⛔: don't send this again

Reacting ⛔ to one of the bot's messages, or **replying ⛔** to it, turns off
that message's kind (`output`, `done`, `waiting`, …) for the tab that sent it.
The bot answers with one line naming what it turned off. The tab's Telegram
dialog lists the kinds turned off, each with **Send Again** (`rgn telegram
mute <tab> <kind> --off`, `telegram.link.mute`).

What Telegram allows: bots receive reactions only in chats where they are an
administrator, and only for the standard reaction emoji. **⛔ is not one of
them** (Bot API 10.5): a normal account cannot react ⛔ to a message, and a
custom-emoji reaction does not say which emoji it is. So the bridge counts:
a reply whose whole text is `⛔` (always works); a ⛔ reaction (if Telegram
ever delivers one); and 👎, a standard reaction, as the same thing. A reply
`⛔` is not typed into the agent.

## Who can type into your terminal

Input is off until three things are set for the tab: **Type messages from
Telegram** on, a chat id, and at least one allowed sender (or **Ask before a
new sender** on, which holds every new sender until you allow them). Then a
message is typed only if **every** check passes:

| Check | Why |
|---|---|
| The core's `config.toml` does not say `telegram = false`, and Settings > General > Telegram > **Allow input from Telegram** is on | two kill switches, one the app cannot turn back on |
| The update came from the long poll of the bot this tab uses, over HTTPS with Telegram's certificate checked | nobody else can hand the core an update |
| It is a new message (`message`), not an edit, a channel post or a business message | an edit of an old message would type the old command again |
| Its `chat.id` is the tab's chat id | the group alone is not trust: see below |
| Its `from.id` is in the tab's **Allowed senders** (numeric Telegram user ids, never usernames: a username can change hands) | anyone added to the group could write |
| It has a `from` (not sent on behalf of a channel or anonymously as the group), is not forwarded, not sent via an inline bot, not an automatic forward | a forward carries someone else's words |
| A bot sender only as in [Two agents in one group](#two-agents-in-one-group) | bots don't type |
| It is plain text (`text`), at most 4096 characters | captions, files and stickers are ignored |
| The tab is live and takes input, and it is addressed to it | |
| At most 20 messages a minute and one every 0.5 s per tab | a runaway sender cannot flood a shell |

**Ask before a new sender** (on by default): a message from someone who is not
allowed (and not refused) is held, not typed, and the tab's Telegram dialog
shows "Allow **Name** (`id`)?" with the first line of what they wrote. Allow
adds them to the allowed senders and types the held message if it is less than
10 minutes old; Refuse remembers them and drops it. At most 5 are held per
tab. This is also how you learn your own user id: write in the group, allow
yourself.

The chat id, the allowed senders and the token are set only through the core's
API by a client of that core (the app, `rgn`), never from Telegram. A key
paired as read-only (D8) can call no `telegram.*` method. Telegram messages
are never logged.

**What the bridge cannot protect against:** someone who has your Telegram
account (or a session of it) can type as you; turn on Telegram's two-step
verification. Someone with the bot token can read what the bot reads and post
as it, but cannot type into the terminal (input is checked against the sender,
not the bot). Telegram itself sees everything sent through it: bot chats are
not end-to-end encrypted.

## Bot tokens

- Kept on the core's machine in `telegram-tokens.json` in the core's state
  folder, mode 0600, written atomically. Not in `terminals.json`, not in any
  document the app reads back.
- The API takes a token and never gives it back: `telegram.status` and
  `telegram.link.get` say `token: "own" | "general" | "none"` and the bot's
  `@username` (from `getMe`, which every new token must pass before it is
  saved).
- Never logged, never in an error message (an error names the bot by its
  `@username` or its numeric id), never sent anywhere but `api.telegram.org`,
  and redacted from everything the bridge sends.
- The general token is used by tabs set to "use the general one"; clearing it
  turns their links off until another is set.
- Removing a tab's terminal removes its link and its token.

## The core's API (feature `telegram_bridge`)

Additive: older apps never call these, and the app calls them only on a core
that lists `telegram_bridge`. Methods that name a `terminal` go to that
terminal's machine (`box/t3`); the others take `on`. A read-only key gets
`forbidden`; `telegram = false` in `config.toml` makes every method answer
`disabled`.

| Method | Params | Result |
|---|---|---|
| `telegram.status` | `on?` | `{enabled, input, redact_defaults, redact, general: {token, bot}, links: [Link…], bots: [{id, username, state, error, chats_seen}]}` |
| `telegram.general.set` | `on?`, `token?` (string sets, `null` clears), `enabled?`, `input?`, `redact_defaults?`, `redact?` | the status |
| `telegram.link.get` | `terminal` | `Link` (`null` link fields when not linked) |
| `telegram.link.set` | `terminal`, `token?` (string: its own, `null`: use the general one), `chat?`, `output?`, `screen?`, `input?`, `allow?` (user ids), `confirm?`, `hear_agents?`, `unaddressed?` (`one`, `all`, `none`; for the chat) | `Link` |
| `telegram.link.clear` | `terminal` | `{cleared: bool}` |
| `telegram.link.mute` | `terminal`, `kind`, `muted` | `Link` |
| `telegram.link.approve` | `terminal`, `user`, `allow` (true: allow and type the held message, false: refuse) | `Link` (the held message is typed only while input is on, for the machine and the tab) |
| `telegram.link.test` | `terminal` | `{sent: true}`: a test message to the chat (`disabled` while the bridge is off in Settings) |

`Link`: `{terminal, linked, token: "own"|"general"|"none", bot: {id, username}|null,
chat, output, screen, input, allow, refused, confirm, hear_agents, unaddressed,
muted: [kinds], pending: [{user, name, text, ms}], state, error, live_input}`.
`live_input` is true when a message could be typed right now (every switch on,
an allowed sender or confirm mode, a live terminal, the poller running): the app
shows the tab's Telegram badge from it.

The `rgn` command line: `rgn telegram status`, `rgn telegram token` (reads the
token from standard input with the terminal's echo off (on Windows the typed
token shows: pipe it in there), never from the command line, where other users of
the machine could see it), `rgn telegram link <tab> [--chat ID] [--own-token]
[--output on|off] [--screen on|off] [--input on|off] [--allow ID,ID]
[--confirm on|off] [--hear-agents on|off] [--unaddressed one|all|none]`,
`rgn telegram unlink <tab>`, `rgn telegram mute <tab> <kind> [--off]`,
`rgn telegram allow <tab> <user> [--refuse]`, `rgn telegram test <tab>`,
`rgn telegram off|on [--input]`. No command prints a token.

## State on disk

In the core's state folder, both 0600, written atomically:

- `telegram.json`: the switches, the redaction list, each tab's link (by
  terminal address), the chats' unaddressed setting, each bot's last update
  offset, its `@username` and the chats it saw, the ids of the messages each tab
  sent (for replies and ⛔), the held messages of new senders.
- `telegram-tokens.json`: the general token and the tabs' own tokens.

The update offset is saved before an update is acted on, so after a crash or a
`rgn server restart` an update is acted on at most once: a message can be lost
in a crash, never typed twice. During a restart handover the old and the new
core may both poll for a moment; Telegram answers one of them `409`, which
waits and tries again. A core that is handing over leaves what its last poll
brought unacted (Telegram gives it again to the next core), and the new core
starts from the offset on disk when it is further than the one it loaded.

## Limits and what is not done

- One message is at most 4096 characters in, and input is text only.
- Telegram's 20 messages a minute per group is shared by every bot in it.
- No webhook mode: the core needs no open port.
- A tab on a machine reached through another core: its own core does the
  Telegram traffic, so that machine needs to reach `api.telegram.org`.
- Screen text sees what the terminal shows. A program that clears its screen
  and redraws everything at once shows up as new lines.
- The app's badge comes from `telegram.status`, which it asks for when the
  dialog opens, on connect and every 30 s, not from events.

## Tests

The core's tests never reach Telegram. `REGINA_TELEGRAM_API_BASE` points the
core at a local fake Bot API (`http://127.0.0.1:<port>`; only a loopback address
is accepted, anything else is ignored with a log line), and the conformance
suite (`tests/telegram.rs`) runs one: output batching, splitting and rate
limits, input from allowed and unknown users and chats, edits and forwards
ignored, ⛔ by reaction and by reply, routing between two bots by mention and
reply, the local relay and its limits, the offset kept over a restart, tokens
never in any answer, log or file but `telegram-tokens.json`, redaction, and a
read-only key refused.
