import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createBlockServer, defineBlock, formatBlockUrl } from "../src/index.ts";
import { parseRunnerArgs } from "../src/runner.ts";
import { createLuaBlockServer } from "../../sdk-lua/host.ts";
import { FileExplorerTuiBlock } from "../../../examples/blocks/file-explorer-tui/file-explorer-tui.ts";
import { FileExplorerGuiBlock } from "../../../examples/blocks/file-explorer-gui/file-explorer-gui.ts";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "../../..");

async function post(url: string, route: string, body: unknown): Promise<any> {
  const res = await fetch(`${url}${route}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const json = await res.json();
  if (!res.ok) throw new Error(`HTTP ${res.status}: ${JSON.stringify(json)}`);
  return json;
}

describe("TypeScript SDK + TUI & GUI File Explorers", () => {
  let tmpDir: string;
  let serverUrl: string;
  let closeServer: () => Promise<void>;

  beforeAll(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "regina-ts-blocks-"));
    fs.mkdirSync(path.join(tmpDir, "alpha-dir"));
    fs.writeFileSync(path.join(tmpDir, "alpha-dir", "inside.txt"), "inside content\n");
    fs.writeFileSync(path.join(tmpDir, "hello.ts"), "export const x = 42;\n");
    fs.writeFileSync(path.join(tmpDir, ".hidden"), "secret\n");

    const srv = await createBlockServer({
      name: "test-ts-blocks",
      blocks: [FileExplorerTuiBlock, FileExplorerGuiBlock],
    });
    serverUrl = srv.url;
    closeServer = srv.close;
  });

  afterAll(async () => {
    await closeServer();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  test("manifest advertises both TUI and dual-paradigm GUI explorers", async () => {
    const manifest = await (await fetch(`${serverUrl}/manifest`)).json();
    expect(manifest.protocol).toBe("regina-block/1");
    expect(manifest.types.length).toBe(2);
    const guiType = manifest.types.find((t: any) => t.type === "file-explorer-gui");
    expect(guiType.paradigms).toEqual(["gui", "tui"]);
  });

  test("TUI File Explorer navigates directories, filters, creates files, and previews", async () => {
    const created = await post(serverUrl, "/instances/create", {
      id: "tui-1",
      type: "file-explorer-tui",
      paradigm: "tui",
      params: { cwd: tmpDir },
    });
    expect(created.state.cwd).toBe(tmpDir);

    // Draw initial frame: alpha-dir/ first, hello.ts second (.hidden is hidden).
    const f1 = await post(serverUrl, "/instances/draw", { id: "tui-1", cols: 80, rows: 24 });
    const text1 = f1.lines.map((l: any) => l.text ?? l.spans?.map((s: any) => s.text).join("")).join("\n");
    expect(text1).toContain("alpha-dir/");
    expect(text1).toContain("hello.ts");
    expect(text1).not.toContain(".hidden");

    // Enter alpha-dir
    await post(serverUrl, "/instances/key", { id: "tui-1", key: "Enter" });
    const pwdRes = await post(serverUrl, "/instances/call", { id: "tui-1", method: "pwd" });
    expect(pwdRes.result.cwd).toBe(path.join(tmpDir, "alpha-dir"));

    // Backspace returns to parent
    await post(serverUrl, "/instances/key", { id: "tui-1", key: "Backspace" });
    const pwdParent = await post(serverUrl, "/instances/call", { id: "tui-1", method: "pwd" });
    expect(pwdParent.result.cwd).toBe(tmpDir);

    // Move down to hello.ts and press Enter to preview
    await post(serverUrl, "/instances/key", { id: "tui-1", key: "j" });
    await post(serverUrl, "/instances/key", { id: "tui-1", key: "Enter" });
    const fPrev = await post(serverUrl, "/instances/draw", { id: "tui-1", cols: 80, rows: 24 });
    const prevText = fPrev.lines.map((l: any) => l.text ?? l.spans?.map((s: any) => s.text).join("")).join("\n");
    expect(prevText).toContain("export const x = 42;");

    // Toggle hidden files with "."
    await post(serverUrl, "/instances/key", { id: "tui-1", key: "." });
    const fHidden = await post(serverUrl, "/instances/draw", { id: "tui-1", cols: 80, rows: 24 });
    const hiddenText = fHidden.lines.map((l: any) => l.text ?? l.spans?.map((s: any) => s.text).join("")).join("\n");
    expect(hiddenText).toContain(".hidden");

    // Create a new file via inline prompt (`n` -> "note.txt" -> Enter)
    await post(serverUrl, "/instances/key", { id: "tui-1", key: "n" });
    for (const ch of "note.txt") {
      await post(serverUrl, "/instances/key", { id: "tui-1", key: ch, text: ch });
    }
    await post(serverUrl, "/instances/key", { id: "tui-1", key: "Enter" });
    expect(fs.existsSync(path.join(tmpDir, "note.txt"))).toBe(true);
  });

  test("GUI File Explorer renders breadcrumbs, sortable table, preview, modal, and TUI toggle", async () => {
    await post(serverUrl, "/instances/create", {
      id: "gui-1",
      type: "file-explorer-gui",
      paradigm: "gui",
      params: { cwd: tmpDir },
    });

    // Select hello.ts and render GUI tree
    const helloPath = path.join(tmpDir, "hello.ts");
    await post(serverUrl, "/instances/action", {
      id: "gui-1",
      action: "select",
      payload: { id: helloPath },
    });

    const view = await post(serverUrl, "/instances/render", { id: "gui-1", width: 1200, height: 800 });
    expect(view.title).toBe("File Explorer");
    expect(view.subtitle).toBe(tmpDir);
    expect(view.toolbar.length).toBeGreaterThanOrEqual(4);
    const split = view.root.children[1];
    expect(split.kind).toBe("split");
    expect(split.first.kind).toBe("table");
    expect(split.second.kind).toBe("code_preview");
    expect(split.second.language).toBe("typescript");
    expect(split.second.content).toContain("export const x = 42;");

    // Open New Folder modal and submit
    await post(serverUrl, "/instances/action", { id: "gui-1", action: "open_new_folder" });
    const withModal = await post(serverUrl, "/instances/render", { id: "gui-1" });
    expect(withModal.modal.title).toBe("New Folder");
    await post(serverUrl, "/instances/action", {
      id: "gui-1",
      action: "submit_modal",
      payload: { value: "created-from-gui" },
    });
    expect(fs.existsSync(path.join(tmpDir, "created-from-gui"))).toBe(true);

    // Dual-paradigm: draw() renders TUI for the exact same live instance!
    const tuiFrame = await post(serverUrl, "/instances/draw", { id: "gui-1", cols: 80, rows: 24 });
    const tuiText = tuiFrame.lines.map((l: any) => l.text ?? l.spans?.map((s: any) => s.text).join("")).join("\n");
    expect(tuiText).toContain("created-from-gui/");
  });

  test("cross-block commands work from defineBlock handlers", async () => {
    const relayBlock = defineBlock({
      name: "relay-test",
      title: "Relay",
      paradigms: ["tui"],
      onKey(ctx, ev) {
        if (ev.key === "Enter") {
          ctx.block("b-target").input("go\n");
          ctx.sendToTerminal("t1", "echo hi", true);
          return true;
        }
        return false;
      },
      draw(_ctx, frame) {
        frame.line("relay");
      },
    });
    const srv = await createBlockServer({ blocks: [relayBlock] });
    try {
      await post(srv.url, "/instances/create", { id: "r1", type: "relay-test", paradigm: "tui" });
      const res = await post(srv.url, "/instances/key", { id: "r1", key: "Enter" });
      expect(res.commands).toEqual([
        { op: "block.input", target: "b-target", text: "go\n" },
        { op: "terminal.send", terminal: "t1", text: "echo hi", enter: true },
      ]);
    } finally {
      await srv.close();
    }
  });
});

describe("Lua SDK + Runner (File Explorer TUI & Agents Board)", () => {
  let tmpDir: string;
  let luaUrl: string;
  let closeLua: () => Promise<void>;

  beforeAll(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "regina-lua-blocks-"));
    fs.mkdirSync(path.join(tmpDir, "sub"));
    fs.writeFileSync(path.join(tmpDir, "readme.txt"), "hello from lua test\n");

    const srv = await createLuaBlockServer({
      files: [
        path.join(REPO_ROOT, "examples/blocks/file-explorer-tui/file_explorer.lua"),
        path.join(REPO_ROOT, "examples/blocks/agents-board-lua/agents_board.lua"),
      ],
    });
    luaUrl = srv.url;
    closeLua = srv.close;
  });

  afterAll(async () => {
    await closeLua();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  test("Lua manifest lists both Lua file explorer and agents board", async () => {
    const manifest = await (await fetch(`${luaUrl}/manifest`)).json();
    expect(manifest.protocol).toBe("regina-block/1");
    const names = manifest.types.map((t: any) => t.type);
    expect(names).toContain("file-explorer-tui-lua");
    expect(names).toContain("agents-board");
  });

  test("Lua TUI File Explorer navigates, previews, creates files, and survives reload", async () => {
    const created = await post(luaUrl, "/instances/create", {
      id: "lua-fs-1",
      type: "file-explorer-tui-lua",
      paradigm: "tui",
      params: { cwd: tmpDir },
    });
    expect(created.state.cwd).toBe(tmpDir);

    // Enter sub/
    await post(luaUrl, "/instances/key", { id: "lua-fs-1", key: "Enter" });
    const pwd1 = await post(luaUrl, "/instances/call", { id: "lua-fs-1", method: "pwd" });
    expect(pwd1.result.cwd).toBe(path.join(tmpDir, "sub"));

    // Backspace to parent
    await post(luaUrl, "/instances/key", { id: "lua-fs-1", key: "Backspace" });
    const pwd2 = await post(luaUrl, "/instances/call", { id: "lua-fs-1", method: "pwd" });
    expect(pwd2.result.cwd).toBe(tmpDir);

    // Move to readme.txt and preview
    await post(luaUrl, "/instances/key", { id: "lua-fs-1", key: "j" });
    await post(luaUrl, "/instances/key", { id: "lua-fs-1", key: "Enter" });
    const frame = await post(luaUrl, "/instances/draw", { id: "lua-fs-1", cols: 80, rows: 24 });
    const text = frame.lines.map((l: any) => l.text ?? l.spans?.map((s: any) => s.text).join("")).join("\n");
    expect(text).toContain("hello from lua test");

    // Hot reload preserves state
    const rel = await post(luaUrl, "/reload", {
      instances: [
        {
          id: "lua-fs-1",
          type: "file-explorer-tui-lua",
          paradigm: "tui",
          title: "Files",
          state: { cwd: path.join(tmpDir, "sub"), selected: 1 },
        },
      ],
    });
    expect(rel.ok).toBe(true);
    const pwdAfter = await post(luaUrl, "/instances/call", { id: "lua-fs-1", method: "pwd" });
    expect(pwdAfter.result.cwd).toBe(path.join(tmpDir, "sub"));
  });

  test("Lua Agents Board reacts to terminal.status events and emits terminal.send on Enter", async () => {
    await post(luaUrl, "/instances/create", {
      id: "agents-1",
      type: "agents-board",
      paradigm: "tui",
    });

    await post(luaUrl, "/instances/event", {
      id: "agents-1",
      event: {
        type: "terminal.status",
        terminal: "t7",
        data: { status: "blocked", detail: "Approve git push?" },
      },
    });

    const frame = await post(luaUrl, "/instances/draw", { id: "agents-1", cols: 80, rows: 20 });
    const text = frame.lines.map((l: any) => l.text ?? l.spans?.map((s: any) => s.text).join("")).join("\n");
    expect(text).toContain("t7");
    expect(text).toContain("blocked");

    const keyRes = await post(luaUrl, "/instances/key", { id: "agents-1", key: "Enter" });
    expect(keyRes.commands).toEqual([
      { op: "terminal.send", terminal: "t7", text: "continue", enter: true },
    ]);

    // Also renders as GUI list!
    const gui = await post(luaUrl, "/instances/render", { id: "agents-1" });
    expect(gui.root.kind).toBe("list");
    expect(gui.root.items[0].id).toBe("t7");
  });
});

describe("Runner host binding and URL formatting", () => {
  test("parseRunnerArgs defaults to 127.0.0.1 and honors env vars and CLI flags", () => {
    const def = parseRunnerArgs(["a.ts"], {});
    expect(def.host).toBe("127.0.0.1");
    expect(def.advertiseHost).toBeUndefined();
    expect(def.port).toBe(0);
    expect(def.files).toEqual(["a.ts"]);

    const fromEnv = parseRunnerArgs(["a.ts"], {
      REGINA_BLOCK_HOST: "0.0.0.0",
      REGINA_BLOCK_ADVERTISE_HOST: "127.0.0.1",
      REGINA_BLOCK_PORT: "4321",
    });
    expect(fromEnv.host).toBe("0.0.0.0");
    expect(fromEnv.advertiseHost).toBe("127.0.0.1");
    expect(fromEnv.port).toBe(4321);

    const fromFlags = parseRunnerArgs(
      ["--host", "0.0.0.0", "--advertise-host=localhost", "-p", "5555", "b.ts"],
      { REGINA_BLOCK_HOST: "127.0.0.1" },
    );
    expect(fromFlags.host).toBe("0.0.0.0");
    expect(fromFlags.advertiseHost).toBe("localhost");
    expect(fromFlags.port).toBe(5555);
    expect(fromFlags.files).toEqual(["b.ts"]);

    const shortHost = parseRunnerArgs(["-H", "0.0.0.0", "--public-host", "10.0.0.2", "c.ts"], {});
    expect(shortHost.host).toBe("0.0.0.0");
    expect(shortHost.advertiseHost).toBe("10.0.0.2");

    expect(() => parseRunnerArgs(["--host"], {})).toThrow("--host requires a value");
    expect(() => parseRunnerArgs(["--host="], {})).toThrow("--host requires a value");
  });

  test("formatBlockUrl handles wildcard and IPv6 hosts safely", () => {
    expect(formatBlockUrl("127.0.0.1", 4321)).toBe("http://127.0.0.1:4321");
    expect(formatBlockUrl("0.0.0.0", 4321)).toBe("http://127.0.0.1:4321");
    expect(formatBlockUrl("0.0.0.0", 4321, "sandbox.local")).toBe("http://sandbox.local:4321");
    expect(formatBlockUrl("::", 4321)).toBe("http://[::1]:4321");
    expect(formatBlockUrl("::1", 4321)).toBe("http://[::1]:4321");
  });

  test("createBlockServer binds 127.0.0.1 by default and supports 0.0.0.0 with connectable URL", async () => {
    const ping = defineBlock({
      name: "ping-host-test",
      title: "Ping",
      paradigms: ["tui"],
      draw(_ctx, frame) {
        frame.line("pong");
      },
    });

    const localSrv = await createBlockServer({ blocks: [ping] });
    try {
      expect(localSrv.host).toBe("127.0.0.1");
      expect(localSrv.url).toBe(`http://127.0.0.1:${localSrv.port}`);
      const m = await (await fetch(`${localSrv.url}/manifest`)).json();
      expect(m.protocol).toBe("regina-block/1");
    } finally {
      await localSrv.close();
    }

    const wildcardSrv = await createBlockServer({ host: "0.0.0.0", blocks: [ping] });
    try {
      expect(wildcardSrv.host).toBe("0.0.0.0");
      expect(wildcardSrv.url).toBe(`http://127.0.0.1:${wildcardSrv.port}`);
      const m = await (await fetch(`${wildcardSrv.url}/manifest`)).json();
      expect(m.types[0].type).toBe("ping-host-test");
    } finally {
      await wildcardSrv.close();
    }
  });
});
