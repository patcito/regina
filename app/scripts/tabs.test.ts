import { afterAll, beforeEach, expect, setSystemTime, test } from "bun:test";
import { readFile } from "node:fs/promises";

// Exercise the shipped tab bar's wheel handler without a window or a core.
type Handler = (event: unknown) => void;
class Element {
  nodes: Element[] = [];
  calls: Record<string, unknown[]> = {};
  findById(id: string): Element | undefined {
    if (this.calls.id?.[0] === id) return this;
    for (const child of this.nodes) {
      const found = child?.findById?.(id);
      if (found) return found;
    }
  }
  constructor() {
    const proxy: Element = new Proxy(this, {
      get: (target, key: string) => key in target ? Reflect.get(target, key) : (...args: unknown[]) => {
        if (key === "child") target.nodes.push(args[0] as Element);
        else if (key === "children") target.nodes.push(...(args[0] as Element[]));
        else if (key === "when") { if (args[0]) (args[1] as (el: Element) => void)(proxy); }
        else target.calls[key] = args;
        return proxy;
      },
    });
    return proxy;
  }
}
const source = await readFile(new URL("../defaults/mods/tabs/main.js", import.meta.url), "utf8");
const element = () => new Element();
const commands: string[] = [];
const sent: [string, unknown][] = [];
const store: Record<string, string> = {};
const values: Record<string, unknown> = {
  View: class {}, div: element, svg: element, image: element, h_flex: element, v_flex: element, props: () => ({}), home: () => "/home/me",
  ScrollHandle: { new: () => ({ scroll_to_item() {} }) },
  spaces: () => [{ id: "s1", active: true, tabs: [{ id: "t1", name: "a" }, { id: "t2", name: "b", active: true }, { id: "t3", name: "c" }] }],
  panes: () => [], run(command: string, args?: unknown) { commands.push(command); sent.push([command, args]); }, openOverlay() {}, theme: () => ({}),
  window: () => null, shared: () => null, layout: () => null, settings: () => ({ zoom: 1 }),
  localStorage: { getItem: (key: string) => store[key] ?? null, setItem(key: string, value: string) { store[key] = value; } },
};
const Tabs = new Function(...Object.keys(values), source.replace(/^import .*;\n/gm, "").replace("export default class Tabs", "return class Tabs"))(...Object.values(values));

let now = 1_000_000;
function wheel() {
  const view = new Tabs();
  view.init();
  // The mod is plain JS: its handler's shape is the documented ScrollWheelEvent listener.
  const handler = (view.render() as Element).calls.on_scroll_wheel[0] as Handler;
  return (y: number, touch_phase = "moved", lines?: number, ms = 8) => {
    now += ms;
    setSystemTime(new Date(now));
    handler({ delta: { x: 0, y }, delta_lines: lines === undefined ? undefined : { x: 0, y: lines }, touch_phase });
  };
}
beforeEach(() => { commands.length = 0; sent.length = 0; });
// Bun runs every test file in one process: give the later ones the real clock.
afterAll(() => setSystemTime());

test("a short touchpad swipe switches one tab", () => {
  const send = wheel();
  for (let i = 0; i < 12; i++) send(-6);
  expect(commands).toEqual(["tab.next"]);
});

test("a nudge below the threshold switches nothing", () => {
  const send = wheel();
  for (let i = 0; i < 3; i++) send(-5);
  expect(commands).toEqual([]);
});

test("each notch of a smooth-scrolling mouse switches one tab", () => {
  const send = wheel();
  // macOS smooths one notch into about 28 events of 1 px.
  for (let i = 0; i < 28; i++) send(-1, "moved", undefined, 10);
  send(-1, "moved", undefined, 700);
  for (let i = 0; i < 27; i++) send(-1, "moved", undefined, 10);
  expect(commands).toEqual(["tab.next", "tab.next"]);
});

test("a long swipe keeps switching, a tab per 60 px", () => {
  const send = wheel();
  // 20 px for the first tab, then 60 px each: 400 px is seven tabs.
  for (let i = 0; i < 40; i++) send(10, "moved", undefined, 40);
  expect(commands).toEqual(Array(7).fill("tab.prev"));
});

test("a fast flick shows each tab it passes for at least 100 ms", () => {
  const send = wheel();
  // 1200 px within 240 ms: enough for twenty tabs, time for three.
  for (let i = 0; i < 30; i++) send(-40);
  expect(commands).toEqual(["tab.next", "tab.next", "tab.next"]);
});

test("a pause or a turn starts a new gesture", () => {
  const send = wheel();
  for (let i = 0; i < 12; i++) send(-6);
  send(-30, "moved", undefined, 400);
  for (let i = 0; i < 4; i++) send(-5);
  for (let i = 0; i < 12; i++) send(6, "moved", undefined, 20);
  expect(commands).toEqual(["tab.next", "tab.next", "tab.prev"]);
});

test("each wheel notch switches one tab", () => {
  const send = wheel();
  send(-20, "moved", -1);
  send(-20, "moved", -1);
  send(2, "moved", 0.1);
  expect(commands).toEqual(["tab.next", "tab.next", "tab.prev"]);
});

const label = new Function("View", `${source.replace(/^import .*;\n/gm, "").replace("export default class Tabs", "class Tabs")}; return label;`)(class {});

const claude = { program: { name: "Claude Code", key: "claude", agent: true }, title: "my-task" };

test("opening an agent from the + menu leaves the tab label free to follow the shell and the next agent", async () => {
  const menuSource = await readFile(new URL("../defaults/mods/new-menu/main.js", import.meta.url), "utf8");
  const launches: { name?: string; space: string; argv: string[] }[] = [];
  const globals = {
    ...values, v_flex: element, keys: () => [], props: () => ({}), closeOverlay() {},
    run(command: string, args: typeof launches[number]) {
      expect(command).toBe("tab.new");
      launches.push(args);
    },
  };
  const Menu = new Function(...Object.keys(globals), menuSource.replace(/^import .*;\n/gm, "").replace("export default class NewMenu", "return class NewMenu"))(...Object.values(globals));
  const menu = new Menu();
  menu.agents = [{ ...claude.program, run: ["claude"], installed: true }];
  const root: Element = menu.render();
  (root.findById("claude")!.calls.on_click[0] as () => void)();
  (root.calls.on_key_down[0] as Handler)({ key: "1", modifiers: {} });

  expect(launches).toHaveLength(2);
  for (const launch of launches) {
    expect(launch.space).toBe("s1");
    expect(launch.argv).toEqual(["claude"]);
    const tab = { name: launch.name || "2", named: Boolean(launch.name) };
    expect(label(tab, { program: claude.program })).toBe("Claude Code");
    expect(label(tab, { program: { name: "bash" } })).toBe("bash");
    expect(label(tab, { program: { key: "codex", name: "Codex", agent: true } })).toBe("Codex");
  }
});

test("a tab Herdr named after its agent follows the agent's session title", () => {
  expect(label({ name: "Claude Code", named: true }, claude)).toBe("my-task - Claude Code");
  expect(label({ name: "", named: false }, claude)).toBe("my-task - Claude Code");
  expect(label({ name: "", named: false }, { ...claude, title: "✦ [web] login" })).toBe("[web] login - Claude Code");
  expect(label({ name: "Claude Code", named: true }, { ...claude, title: "renamed-task" })).toBe("renamed-task - Claude Code");
});

test("an empty OSC title published as the terminal address keeps the program label", () => {
  for (const terminal of ["t2", "remote/t2"]) {
    const lead = { ...claude, terminal, title: terminal };
    expect(label({ name: "2", named: false }, lead)).toBe("Claude Code");
    expect(label({ name: "Claude Code", named: true }, lead)).toBe("Claude Code");
    expect(label({ name: "fix login", named: true }, lead)).toBe("fix login");
    expect(label({ name: "2", named: false }, { ...lead, title: "renamed-task" })).toBe("renamed-task - Claude Code");
  }
});

test("a name the person gave stays", () => {
  expect(label({ name: "fix login", named: true }, claude)).toBe("fix login");
});

test("a title that says nothing new keeps the tab's own name", () => {
  expect(label({ name: "Claude Code", named: true }, { ...claude, title: "Claude Code" })).toBe("Claude Code");
  expect(label({ name: "Claude Code", named: true }, { ...claude, title: "me@build-box" })).toBe("Claude Code");
  expect(label({ name: "", named: false }, { ...claude, title: "" })).toBe("Claude Code");
  expect(label({ name: "", named: false }, { ...claude, title: "~/src/api" })).toBe("Claude Code");
  expect(label({ name: "", named: false }, { ...claude, title: "✦ /tmp" })).toBe("Claude Code");
});

test("a shell shows what runs in it, and a name the person gave stays", () => {
  const shell = { program: { name: "zsh", key: "zsh", shell: true }, title: "vim notes.md" };
  expect(label({ name: "", named: false }, shell)).toBe("vim notes.md - zsh");
  expect(label({ name: "notes", named: true }, shell)).toBe("notes");
  expect(label({ name: "", named: false }, undefined)).toBe("Terminal");
});

test("resting on another tab asks for its preview below it, leaving hides it", () => {
  const view = new Tabs();
  view.init();
  const root = view.render() as Element;
  const move = (id: string) => root.findById(`tab-${id}`)!.calls.on_mouse_move[0] as Handler;
  const hover = (id: string) => root.findById(`tab-${id}`)!.calls.on_hover[0] as (hovered: boolean) => void;
  const bounds = { x: 40, y: 10, width: 90, height: 29 };
  move("t1")({ bounds });
  move("t1")({ bounds });
  expect(sent).toEqual([["tab.preview", { id: "t1", at: { x: 40, y: 39 } }]]);
  hover("t1")(false);
  expect(sent.at(-1)).toEqual(["tab.preview", {}]);
  // The shown tab has no preview of itself.
  move("t2")({ bounds });
  expect(sent).toHaveLength(2);
  // Leaving a tab whose preview already went asks nothing more.
  hover("t1")(false);
  expect(sent).toHaveLength(2);
});

test("tabs are called after where their pane is and what runs there", () => {
  const h = "/home/me";
  const pnpm = { terminal: "t1", cwd: "/home/me/Apps/replay-web", title: "pnpm dev", program: { name: "pnpm", key: "pnpm" } };
  expect(label({ name: "1", named: false }, pnpm, h)).toBe("~/Apps/replay-web: pnpm dev - pnpm");
  const fish = { terminal: "t2", cwd: "/home/me", title: "~", program: { name: "fish", key: "fish", shell: true } };
  expect(label({ name: "2", named: false }, fish, h)).toBe("~ - fish");
  expect(label({ name: "2", named: false }, { ...fish, cwd: "/srv/app", title: "me@box: /srv/app" }, h)).toBe("/srv/app - fish");
  expect(label({ name: "2", named: false }, { ...fish, cwd: "/home/meow" }, h)).toBe("/home/meow - fish");
  expect(label({ name: "web", named: true }, pnpm, h)).toBe("web");
  expect(label({ name: "3", named: false }, { tab: "t3", mod: "files", title: "files", name: null }, h)).toBe("files");
});

function tabsWith(globals: Record<string, unknown>) {
  const all = { ...values, ...globals };
  return new Function(...Object.keys(all), source.replace(/^import .*;\n/gm, "").replace("export default class Tabs", "return class Tabs"))(...Object.values(all));
}

test("every tab has a close button, live on the shown tab and the one under the pointer", () => {
  const T = tabsWith({ run(command: string, args?: unknown) { sent.push([command, args]); } });
  const view = new T();
  view.init();
  let root = view.render() as Element;
  const close = (id: string) => root.findById(`close-${id}`)!;
  for (const id of ["t1", "t2", "t3"]) expect(close(id)).toBeDefined();
  expect(close("t2").calls.on_click).toBeDefined();
  expect(close("t1").calls.on_click).toBeUndefined();
  (root.findById("tab-t1")!.calls.on_hover[0] as (h: boolean, cx: unknown) => void)(true, { notify() {} });
  root = view.render() as Element;
  (close("t1").calls.on_click[0] as (e: unknown, cx: unknown) => void)({}, { stop_propagation() {} });
  expect(sent).toContainEqual(["tab.close", { id: "t1" }]);
  (root.findById("tab-t1")!.calls.on_hover[0] as (h: boolean, cx: unknown) => void)(false, { notify() {} });
  root = view.render() as Element;
  expect(close("t1").calls.on_click).toBeUndefined();
});

test("the search button opens the picker", () => {
  const view = new Tabs();
  view.init();
  const root = view.render() as Element;
  (root.findById("tab-search")!.calls.on_click[0] as () => void)();
  expect(sent).toEqual([["mod.open", { name: "picker" }]]);
});

test("vertical tabs list the tabs down the side, previews beside them", () => {
  const T = tabsWith({ props: () => ({ vertical: true }) });
  const view = new T();
  view.init();
  const root = view.render() as Element;
  expect(root.findById("tab-scroll")!.calls.overflow_y_scrollbar).toBeDefined();
  expect(root.findById("tab-search")).toBeDefined();
  expect(root.findById("tab-new")).toBeDefined();
  (root.findById("tab-t3")!.calls.on_mouse_move[0] as Handler)({ bounds: { x: 300, y: 80, width: 220, height: 29 } });
  expect(sent).toEqual([["tab.preview", { id: "t3", at: { x: 524, y: 76 } }]]);
});

test("a name the person gave stays even when it is the program's name", () => {
  const zsh = { terminal: "t1", cwd: "/home/me/src", title: "~/src", program: { name: "zsh", key: "zsh", shell: true } };
  expect(label({ name: "zsh", named: true }, zsh, "/home/me")).toBe("zsh");
  expect(label({ name: "Claude Code", named: true, manual_name: true }, claude, "/home/me")).toBe("Claude Code");
  // A tab Herdr named after the agent it opened still follows the agent.
  expect(label({ name: "Claude Code", named: true }, { ...claude, cwd: "/home/me/w" }, "/home/me")).toBe("~/w: my-task - Claude Code");
});

test("a new session's tab keeps its session name until something runs there", () => {
  const tab = { name: "New session - Nov 29 14:05", named: false, session: true };
  const shell = { terminal: "t1", cwd: "/home/me", title: "~", program: { name: "zsh", key: "zsh", shell: true } };
  expect(label(tab, shell, "/home/me")).toBe("New session - Nov 29 14:05");
  expect(label(tab, { ...shell, title: "btop" }, "/home/me")).toBe("~: btop - zsh");
  expect(label(tab, undefined, "/home/me")).toBe("New session - Nov 29 14:05");
});
