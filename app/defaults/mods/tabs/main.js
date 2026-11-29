import { View, div, svg, image } from "gpui-kit";
import { h_flex, v_flex, ScrollHandle } from "gpui-base";
import { spaces, panes, run, openOverlay, theme, window, shared, layout, settings, props, home } from "herdr";

function find(node, id) {
  if (node?.id === id) return node;
  for (const child of node?.children ?? []) {
    const found = find(child, id);
    if (found) return found;
  }
  return null;
}

// Same as the agents mod: drops a status glyph, keeps a leading bracket or quote.
const clean = (s) => (s ?? "").replace(/^[^\p{L}\p{N}\p{Ps}\p{Pi}]+/u, "").replace(/^\[ [!.] \] /, "").trim();

// A folder as people read it: `~` for home, `~/...` under it.
function folder(cwd, h) {
  const dir = (cwd ?? "").replace(/[/\\]+$/, "");
  const top = (h ?? "").replace(/[/\\]+$/, "");
  if (!dir) return "";
  if (top && dir === top) return "~";
  return top && (dir.startsWith(top + "/") || dir.startsWith(top + "\\")) ? "~" + dir.slice(top.length) : dir;
}

// What a pane is called: where it is and what runs there, as the tab overview
// titles it: "~/src/web: pnpm dev - pnpm"; a shell at its prompt "~/src/web - fish".
// The program's title counts when it says something (an agent's session, a
// command), not when it repeats the program, the terminal, a path or user@host.
function telling(p) {
  const prog = p?.program?.name || "Terminal";
  const live = clean(p?.title);
  // clean() would strip a path's leading ~ or /: test the title with only its status glyph gone.
  const path = /^[~/]|^[A-Za-z]:\\/.test((p?.title ?? "").replace(/^[^\p{L}\p{N}~/]+/u, ""));
  return Boolean(live) && live !== p.terminal && live !== prog && !path && !live.includes("@") && live.toLowerCase() !== (p.program?.key ?? "") ? live : null;
}

function paneLabel(p, h) {
  if (!p) return "Terminal";
  if (p.mod) return p.name ?? p.title;
  const prog = p.program?.name || "Terminal";
  const live = telling(p);
  const where = folder(p.cwd, h);
  const body = live ? `${live} - ${prog}` : prog;
  if (!where) return body;
  return p.program?.shell && !live ? `${where} - ${body}` : `${where}: ${body}`;
}

// A name the person gave a tab stays, even one that is a program's name (a
// shell tab renamed "zsh"). A tab Herdr named (unnamed, or after the agent it
// opened from the + menu) is called after its lead pane, following it live.
function label(tab, lead, h) {
  const prog = lead?.program?.name;
  if (tab.named && (tab.manual_name || !(lead?.program?.agent && tab.name === prog))) return tab.name;
  // A new session (spaces and tabs made at home, #20) keeps "New session - <when>"
  // until something runs there that says what it is.
  if (tab.session && !(lead && !lead.mod && telling(lead))) return tab.name;
  return lead ? paneLabel(lead, h) : tab.named ? tab.name : "Terminal";
}

// The pane a tab speaks for: the focused one, else its agent, else the first.
function leadOf(all, id) {
  const mine = all.filter((p) => p.tab === id);
  return mine.find((p) => p.focused) ?? mine.find((p) => p.program?.agent) ?? mine[0];
}

export default class Tabs extends View {
  init() {
    this.pressed = null;
    this.scroll = ScrollHandle.new();
    try { this.panels = JSON.parse(localStorage.getItem("panels") ?? "{}"); } catch { this.panels = {}; }
    if (!this.panels || typeof this.panels !== "object" || Array.isArray(this.panels)) this.panels = {};
    this.swipe = { acc: 0, steps: 0, at: 0, last: 0 };
  }

  // One tab per wheel notch. A touchpad or smooth-scrolling mouse sends many
  // small events per gesture: a short swipe or one smoothed notch (about
  // 25 px) switches one tab, a longer swipe keeps going a tab per 60 px, at
  // most one every 100 ms so each shows.
  wheel(e) {
    if (e.delta_lines) {
      if (e.delta_lines.y) run(e.delta_lines.y > 0 ? "tab.prev" : "tab.next");
      return;
    }
    const s = this.swipe, now = Date.now();
    // Phases often arrive only as moves (a macOS touchpad included): a pause
    // or a turn starts a new gesture.
    if (e.touch_phase === "started" || now - s.at > 250 || e.delta.y * s.acc < 0) Object.assign(s, { acc: 0, steps: 0 });
    s.at = now;
    s.acc += e.delta.y;
    const need = s.steps ? 60 : 20;
    if (Math.abs(s.acc) < need || now - s.last < 100) return;
    s.acc -= Math.sign(s.acc) * need;
    s.steps++;
    s.last = now;
    run(e.delta.y > 0 ? "tab.prev" : "tab.next");
  }

  // The hover preview follows the pointer: shown for the tab it rests on (below it,
  // or beside it when the tabs run down the side), gone when it leaves.
  preview(id, bounds, beside = false) {
    if (bounds) {
      if (this.previewing === id) return;
      this.previewing = id;
      const at = beside ? { x: bounds.x + bounds.width + 4, y: bounds.y - 4 } : { x: bounds.x, y: bounds.y + bounds.height };
      run("tab.preview", { id, at });
    } else if (this.previewing === id) {
      this.previewing = null;
      run("tab.preview", {});
    }
  }

  // The side panel is remembered per space: switching shows that space's choice
  // (closed if it never had one), and opening or closing it records it.
  syncPanel(space, panel, body, enabled) {
    if (!space || !panel) return;
    const now = panel.hidden ? null : body?.active ?? null;
    if (space.id !== this.space) {
      const first = this.space === undefined;
      this.space = space.id; this.pending = null;
      if (!(first && !(space.id in this.panels))) {
        const stored = this.panels[space.id] ?? null, want = enabled.includes(stored) ? stored : null;
        if (want !== now) {
          this.pending = { want, until: Date.now() + 1000 };
          if (want) { run("layout.select", { stack: "panel-body", child: want }); run("layout.show", { id: "panel" }); }
          else run("layout.hide", { id: "panel" });
          return;
        }
      }
    }
    // Until the restore lands (or something else won), the old state isn't a choice.
    if (this.pending) {
      if (this.pending.want !== now && Date.now() < this.pending.until) return;
      this.pending = null;
    }
    if (this.panels[space.id] === now) return;
    this.panels[space.id] = now;
    localStorage.setItem("panels", JSON.stringify(this.panels));
  }

  render() {
    const t = theme();
    const space = spaces().find(p => p.active);
    const shown = space?.tabs ?? [];
    const active = shown.findIndex(tab => tab.active);
    const selected = shown[active]?.id;
    if (selected !== this.selected || active !== this.selectedIndex) {
      this.selected = selected;
      this.selectedIndex = active;
      if (active >= 0) this.scroll.scroll_to_item(active);
    }
    const stop = (_e, cx) => cx.stop_propagation();
    const button = (id, label, action) => div().id(id).size(26).flex_none().flex().items_center().justify_center().rounded(6).text_color(t.dim).hover(s => s.bg(t.hover).text_color(t.foreground))
      .on_mouse_down("left", stop).on_click(action).child(label);
    const vertical = Boolean(props()?.vertical);
    const all = panes(), h = home();
    const item = (c, i) => {
      const lead = leadOf(all, c.id);
      const program = lead?.program;
      const name = label(c, lead, h);
      // The close button: on the shown tab and the one under the pointer. Others
      // keep its room, so tabs don't shift as the pointer moves.
      const closable = c.active || this.hovered === c.id;
      return h_flex().id(`tab-${c.id}`).h(29).px(10).gap(7).rounded(7).items_center().flex_none().text_size(12.8)
        .when(vertical, el => el.w_full().min_w(0))
        // A rename or status dot on this or an earlier tab can push the active one out.
        .when(i <= active, el => el.on_size_change((_size, cx) => { this.scroll.scroll_to_item(active); cx.notify(); }))
        .border(1).border_color(c.active ? t.border : t.chrome).bg(c.active ? t.raised : t.chrome).text_color(c.active ? t.foreground : t.muted)
        .hover(s => s.bg(t.hover))
        // Another tab shows a live picture of itself below once the pointer rests on it (Herdr waits 400 ms).
        .on_mouse_move(e => { if (!c.active && e.bounds) this.preview(c.id, e.bounds, vertical); })
        .on_hover((hovered, cx) => {
          if (hovered) this.hovered = c.id;
          else { this.preview(c.id, null); if (this.hovered === c.id) this.hovered = null; }
          cx?.notify();
        })
        .on_mouse_down("left", (e, cx) => { cx.stop_propagation(); this.preview(c.id, null); this.pressed = i; if (e.click_count === 2) run("tab.rename", { id: c.id }); })
        .on_mouse_up("left", () => {
          const from = this.pressed; this.pressed = null;
          if (from !== null && from !== i) run("tab.move", { id: shown[from].id, index: space.tabs.findIndex(x => x.id === c.id) + 1 });
          else run("tab.select", { id: c.id });
        })
        .on_mouse_down("right", (_e, cx) => { cx.stop_propagation(); openOverlay({ mod: "menu", kind: "popup", width: 200, props: { tab: "tab", target: { id: c.id, space: space.id } } }); })
        .when(Boolean(program?.icon), el => el.child(program.tint ? svg(program.icon).size(14).flex_none().text_color(t.muted) : image(program.icon).size(14).flex_none()))
        .child(div().min_w(0).truncate().when(vertical, el => el.flex_1()).when(!vertical, el => el.max_w(240)).child(c.zoomed ? `${name} Z` : name))
        .when(c.status === "working", el => el.child(svg("mods/workspace-chrome/spinner.svg").size(12).flex_none().text_color(t.working).spin(900)))
        .when(c.status === "blocked" || c.status === "done", el => el.child(div().size(6).flex_none().rounded(3).bg(t[c.status])))
        .child(div().id(`close-${c.id}`).flex_none().size(16).flex().items_center().justify_center().rounded(4)
          .text_color(closable ? t.dim : "#00000000")
          .when(closable, el => el.hover(s => s.bg(t.hover).text_color(t.foreground)).on_mouse_down("left", stop)
            .on_click((_e, cx) => { cx.stop_propagation(); this.preview(c.id, null); run("tab.close", { id: c.id }); }))
          .child(svg("mods/pane/close.svg").size(12)));
    };
    const root = layout(), sidebar = find(root, "sidebar"), w = window();
    // Old saved rails and a dragged-narrow sidebar can be smaller than the window buttons.
    const lightsPadding = w?.platform === "macos" && w.titlebar === "none" && !w.fullscreen && root?.traffic_lights
      ? Math.max(10, (root.traffic_lights[0] + 64) / settings().zoom - (sidebar?.hidden ? 0 : sidebar?.size?.px ?? 0))
      : 10;
    const panel = find(root, "panel"), body = find(root, "panel-body");
    const enabled = shared("workspace.panels") ?? ["files", "changes"];
    this.syncPanel(space, panel, body, enabled);
    const panelButton = (id, label, icon) => {
      const on = panel && !panel.hidden && body?.active === id;
      return h_flex().id(`panel-${id}`).h(26).px(8).gap(5).flex_none().items_center().rounded(6)
        .text_size(12).bg(on ? t.selected : t.chrome).text_color(on ? t.foreground : t.muted)
        .hover(s => s.bg(t.hover)).on_mouse_down("left", stop)
        .on_click(() => {
          if (on) run("layout.hide", { id: "panel" });
          else { run("layout.select", { stack: "panel-body", child: id }); run("layout.show", { id: "panel" }); }
        }).child(svg(icon).size(14)).child(label);
    };
    // Find a space or tab: the picker (as ctrl+shift+k / cmd+p).
    const search = button("tab-search", svg("mods/tabs/search.svg").size(14), () => run("mod.open", { name: "picker" }));
    const add = button("tab-new", "+", () => openOverlay({ mod: "new-menu", kind: "popup", width: 250, height: 512 }));
    const windowButtons = el => el.child(button("minimize", w.platform === "windows" ? svg("mods/tabs/win-min.svg").size(16) : "−", () => run("window.minimize")))
      .child(button("maximize", w.platform === "windows" ? svg(`mods/tabs/${w.maximized ? "win-restore" : "win-max"}.svg`).size(16) : "□", () => run("window.maximize")))
      .child(button("close-window", w.platform === "windows" ? svg("mods/tabs/win-close.svg").size(16) : svg("mods/pane/close.svg").size(13), () => run("window.close")));
    if (vertical) {
      // Tabs down the side (the "vertical" layout): search, + and the window
      // buttons on top, the tabs listed below, the panels at the bottom.
      return v_flex().size_full().min_w(0).p(8).gap(6).bg(t.chrome).border_r(1).border_color(t.border)
        .on_mouse_up("left", () => { this.pressed = null; })
        .child(h_flex().id("tab-top").flex_none().h(30).gap(3).items_center()
          .child(search).child(div().flex_1()).child(add).when(w?.buttons, windowButtons))
        .child(v_flex().id("tab-scroll").flex_1().min_h(0).w_full().gap(3).overflow_y_scrollbar().track_scroll(this.scroll)
          .children(shown.map(item)))
        .child(h_flex().flex_none().gap(4).flex_wrap()
          .when(enabled.includes("files"), el => el.child(panelButton("files", "Files", "mods/files/file.svg")))
          .when(enabled.includes("changes"), el => el.child(panelButton("changes", "Changes", "mods/changes/changes.svg"))));
    }
    return h_flex().size_full().min_w(0).px(10).pl(lightsPadding).gap(3).items_center().bg(t.chrome).border_b(1).border_color(t.border)
      .on_mouse_up("left", () => { this.pressed = null; })
      .on_scroll_wheel(e => this.wheel(e))
      .child(search)
      .child(h_flex().id("tab-scroll").flex_1().min_w(0).h_full().items_center().gap(3).overflow_x_scrollbar().track_scroll(this.scroll)
        .on_size_change((_size, cx) => { if (active >= 0) { this.scroll.scroll_to_item(active); cx.notify(); } })
        .children(shown.map(item)))
      .child(add)
      .when(enabled.includes("files"), el => el.child(panelButton("files", "Files", "mods/files/file.svg")))
      .when(enabled.includes("changes"), el => el.child(panelButton("changes", "Changes", "mods/changes/changes.svg")))
      .when(w?.buttons, windowButtons);
  }
}
