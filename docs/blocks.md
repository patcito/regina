# Regina Custom Blocks

Regina Custom Blocks let you extend Regina with live, interactive workspace panes without spawning a PTY or shell. Blocks run as external plugin processes speaking a clean **JSON-over-HTTP Block Protocol (`regina-block/1`)** and support **both UI paradigms**:

- **TUI paradigm (`"tui"`)**: styled terminal frames (spans, colors, bold/dim/inverse, cursor, inline input prompt, status bar) rendered directly in Regina or attached from your shell via `rgn block attach <id>`.
- **GUI paradigm (`"gui"`)**: structured GUI view trees (split panes, breadcrumbs, search/filter inputs, sortable tables with icons/sizes/dates, live code previews, toolbars, badges, buttons, modals).
- **Dual-paradigm blocks (`["gui", "tui"]`)**: a single block can advertise both paradigms and switch between GUI and TUI on the live instance while keeping the exact same `state`.

First-class SDKs and runners are included for **TypeScript** (`blocks/sdk-ts/`) and **Lua** (`blocks/sdk-lua/`). Any other language can implement the same JSON-over-HTTP protocol directly.

---

## Architecture

```
  Regina App (mobile/desktop) / rgn CLI
                |  JSON-RPC (block.*) over Unix socket / QUIC / TLS-TCP
                v
          regina-core
    - Block registry & persistence (<state>/blocks.json)
    - Event fan-out (terminal.* / block.* -> subscribed blocks)
    - Cross-block & terminal command execution
    - Loopback HTTP callback bridge (<state>/blocks-http.json)
                |  JSON over HTTP/1.1 (127.0.0.1)
      +---------+---------+
      v                   v
 TypeScript Runner    Lua Runner (LuaJIT / Lua)
 (blocks/sdk-ts)      (blocks/sdk-lua)
```

### Persistence & Hot Reload

- Every open block instance (`id`, `type`, `title`, `paradigm`, `state`, `provider_url`) is persisted atomically to `<state>/blocks.json`.
- When `regina-core` restarts, it reloads `blocks.json` and re-hydrates each block instance on its provider by passing the saved `state` to `POST /instances/create`.
- Running `rgn block reload` asks each provider to reload its block code (`POST /reload`) and re-hydrates all live instances with their persisted `state`.

---

## JSON-over-HTTP Block Protocol (`regina-block/1`)

Block providers listen on a loopback HTTP/1.1 address (`http://127.0.0.1:<port>`) and implement:

| Method & Path | Request Body | Response Body |
|---|---|---|
| `GET /manifest` | none | `{ protocol: "regina-block/1", name, version, runtime, types: [BlockTypeManifest] }` |
| `POST /instances/create` | `{ id, type, paradigm, title?, params?, state?, server_url?, server_token? }` | `{ id, title, paradigm, state, commands? }` |
| `POST /instances/destroy` | `{ id }` | `{ ok: true }` |
| `POST /instances/draw` | `{ id, cols, rows, focused }` | `TuiFrame` (`{ cols, rows, lines, cursor?, prompt?, status_bar?, ansi? }`) |
| `POST /instances/render` | `{ id, width?, height? }` | `GuiView` (`{ title?, subtitle?, toolbar?, root: GuiNode, status?, modal? }`) |
| `POST /instances/key` | `{ id, key, modifiers, text? }` | `{ handled, dirty, title?, state?, commands? }` |
| `POST /instances/input` | `{ id, text }` | `{ handled, dirty, title?, state?, commands? }` |
| `POST /instances/action` | `{ id, action, payload }` | `{ ok, dirty, result?, title?, state?, commands? }` |
| `POST /instances/event` | `{ id, event: { type, terminal?, block?, data } }` | `{ handled, dirty, title?, state?, commands? }` |
| `POST /instances/call` | `{ id, method, params }` | `{ result, dirty, title?, state?, commands? }` |
| `POST /reload` | `{ instances: [BlockInstanceRecord] }` | `{ ok: true, types: [BlockTypeManifest] }` |

### Cross-Block & Terminal Commands

Handlers (`key`, `input`, `action`, `event`, `call`) may return a `commands` array for `regina-core` to execute:

- `{ "op": "block.input", "target": "b2", "text": "hello" }`
- `{ "op": "block.call", "target": "b2", "method": "refresh", "params": {} }`
- `{ "op": "terminal.send", "terminal": "t1", "text": "continue", "enter": true }`
- `{ "op": "block.emit", "event": "custom.selected", "data": { "path": "/tmp/a.txt" } }`

---

## CLI Reference (`rgn block`)

```bash
# Register a running block provider
rgn block register http://127.0.0.1:4321

# List available block types and open instances
rgn block types
rgn block list

# Create a block instance
rgn block new file-explorer-tui --paradigm tui --params '{"cwd":"/tmp"}'
rgn block new file-explorer-gui --paradigm gui

# Interact with a block
rgn block draw b1 --cols 100 --rows 28
rgn block render b2
rgn block attach b1                       # interactive TUI session (Ctrl+Q to detach)
rgn block key b1 j
rgn block input b1 "hello"
rgn block action b2 cd_parent
rgn block call b1 cd --params '{"path":"/etc"}'

# Switch between GUI and TUI on any dual-paradigm block
rgn block paradigm b2 tui
rgn block paradigm b2 gui

# Hot-reload providers (preserving state) or close an instance
rgn block reload
rgn block close b1
```

---

## TypeScript SDK (`blocks/sdk-ts`)

```ts
import { defineBlock, ui } from "./blocks/sdk-ts/src/index.ts";

export default defineBlock({
  name: "hello-block",
  title: "Hello",
  paradigms: ["gui", "tui"],
  init() {
    return { count: 0 };
  },
  onKey(ctx, ev) {
    if (ev.key === "+") {
      ctx.state.count = Number(ctx.state.count) + 1;
      return true;
    }
    return false;
  },
  onAction(ctx, action) {
    if (action === "inc") ctx.state.count = Number(ctx.state.count) + 1;
  },
  draw(ctx, frame) {
    frame.line(`Count: ${ctx.state.count}`, { bold: true });
    frame.statusBar(" press + to increment ");
  },
  render(ctx) {
    return {
      title: "Hello Block",
      toolbar: [ui.action({ id: "inc", label: "+1", action: "inc", variant: "primary" })],
      root: ui.text(`Count: ${ctx.state.count}`, "title"),
    };
  },
});
```

Run it with Bun:

```bash
bun run blocks/sdk-ts/src/runner.ts path/to/block.ts --port 4321
rgn block register http://127.0.0.1:4321
```

By default the runner binds `127.0.0.1`. When running inside a sandbox or container, pass `--host` (or set `REGINA_BLOCK_HOST`) to bind another interface such as `0.0.0.0`, and optionally `--advertise-host` (or `REGINA_BLOCK_ADVERTISE_HOST`) to control the URL printed and sent on `--register`:

```bash
bun run blocks/sdk-ts/src/runner.ts path/to/block.ts --host 0.0.0.0 --port 4321
```

---

## Lua SDK (`blocks/sdk-lua`)

```lua
local Board = regina.block_type{
  name = "agents-board",
  title = "Agents",
  paradigms = { "tui", "gui" },
}

Board.on["terminal.status"] = function(self, ev)
  self.state.agents = self.state.agents or {}
  self.state.agents[ev.terminal] = { id = ev.terminal, status = ev.data.status }
end

Board.keys = {
  j = function(self) self.state.sel = (self.state.sel or 1) + 1 end,
  k = function(self) self.state.sel = math.max(1, (self.state.sel or 1) - 1) end,
  Enter = function(self)
    regina.terminal(self.state.selected_id):send("continue", true)
  end,
}

function Board:draw(frame)
  frame:line("AGENTS", { bold = true, inverse = true })
  frame:status_bar(" j/k:select  Enter:continue ")
end
```

Run it with the Lua host (uses `luajit` or `lua` with zero external LuaRocks):

```bash
bun run blocks/sdk-lua/host.ts examples/blocks/agents-board-lua/agents_board.lua --port 4322
rgn block register http://127.0.0.1:4322
```

---

## Included Examples

1. **Terminal (TUI) File Explorer (Lua)**: `examples/blocks/file-explorer-tui/file_explorer.lua`
   - Real filesystem browser with `j`/`k`/arrows, `Enter`/`l` open directory or toggle file preview, `Backspace`/`h` parent directory, `/` live filter, `n` new file, `N` new directory, `.` toggle hidden files, persistent `cwd`.
2. **Terminal (TUI) File Explorer (TypeScript)**: `examples/blocks/file-explorer-tui/file-explorer-tui.ts`
   - Full TypeScript counterpart with formatted file sizes and binary detection.
3. **GUI File Explorer with TUI Toggle (TypeScript)**: `examples/blocks/file-explorer-gui/file-explorer-gui.ts`
   - Full graphical explorer (`paradigms: ["gui", "tui"]`) with clickable breadcrumbs, toolbar (`Up`, `Home`, `Refresh`, `New Folder`, `Show Hidden`), search filter, sortable file table (Name, Size, Modified, Type), live syntax-labeled file preview, new-folder modal, and instant toggle to TUI view.
4. **Agents Board (Lua)**: `examples/blocks/agents-board-lua/agents_board.lua`
   - Reactive Lua block subscribed to `terminal.status` and `terminal.exited` with one-key `continue` dispatch and both TUI and GUI renderers.
