// Forwarded ports: each port of another machine reachable here (local port
// -> machine:port) and how many connections it carries now, from
// `rgn forward ls`, refreshed every second while open. Stop ends one
// (`rgn forward rm`). Forwards come from Ctrl/Cmd-clicking a localhost link
// in a remote terminal, or `rgn forward add --on <machine> <port>`.
// Opened from the command palette ("Forwarded ports", `mod.open forwards`).
// The app's own mod: rewritten from the binary on every start.

import { View, div } from "gpui-kit";
import { v_flex, h_flex } from "gpui-base";
import { rgn, theme, props, closeOverlay } from "herdr";

/** `rgn forward ls --json` output as rows, by local port; throws its error. */
export function parseForwards(stdout) {
  const parsed = JSON.parse(stdout || "{}");
  if (parsed.error) throw new Error(parsed.error.message ?? String(parsed.error));
  const list = Array.isArray(parsed.forwards) ? parsed.forwards : [];
  return list.filter((f) => f && Number.isInteger(f.local)).sort((a, b) => a.local - b.local);
}

export const connections = (n) => (n === 1 ? "1 connection" : `${n ?? 0} connections`);

export default class Forwards extends View {
  init(_props, cx) {
    this.forwards = null;
    this.error = null;
    this.stopping = new Set();
    this.handle = cx.focus_handle();
    this.load(cx);
    cx.timer.every(1000, (cx) => this.load(cx));
  }

  load(cx) {
    if (this.loading) return;
    this.loading = true;
    cx.spawn(async (cx) => {
      try {
        const r = await rgn(["forward", "ls", "--json"]);
        if (r.code !== 0 && !r.stdout.trim()) throw new Error(r.stderr.trim() || "rgn forward ls failed");
        this.forwards = parseForwards(r.stdout);
        this.error = null;
      } catch (e) {
        this.error = String(e?.message ?? e);
      }
      this.loading = false;
      cx.notify();
    });
  }

  stop(local, cx) {
    this.stopping.add(local);
    cx.notify();
    cx.spawn(async (cx) => {
      try {
        const r = await rgn(["forward", "rm", String(local), "--json"]);
        if (r.code !== 0) this.error = (r.stderr || r.stdout).trim() || `Cannot stop the forward on ${local}`;
      } catch (e) {
        this.error = String(e?.message ?? e);
      }
      this.stopping.delete(local);
      this.load(cx);
    });
  }

  render() {
    const t = theme();
    const rows = this.forwards ?? [];
    const note = (id, text, color) => div().id(id).px(12).py(10).text_size(12.5).text_color(color).child(text);
    return v_flex().id("forwards").track_focus(this.handle)
      .on_key_down((e, cx) => { if (e.key === "escape") { closeOverlay(props().overlay); cx.stop_propagation(); } })
      .w_full().min_h(0).p(18).gap(10).bg(t.popover).text_color(t.foreground)
      .child(h_flex().items_center().gap(8)
        .child(div().flex_1().text_size(15).font_semibold().child("Forwarded ports"))
        .child(div().text_size(11).text_color(t.dim).child("Esc")))
      .when(Boolean(this.error), (el) => el.child(note("fw-error", this.error, t.blocked)))
      .when(this.forwards === null && !this.error, (el) => el.child(note("fw-loading", "Loading…", t.dim)))
      .when(this.forwards !== null && !rows.length, (el) => el.child(note("fw-empty",
        "No forwarded ports. Ctrl+click (Cmd+click on macOS) a localhost link in a terminal on another machine, or run rgn forward add --on <machine> <port>.", t.dim)))
      .children(rows.map((f) => h_flex().id(`fw-${f.local}`).flex_none().h(40).px(12).gap(12).items_center().rounded(8).bg(t.raised)
        .child(div().text_size(12.8).font_semibold().child(`${f.host === "::1" ? "[::1]" : f.host ?? "127.0.0.1"}:${f.local}`))
        .child(div().text_size(12.8).text_color(t.dim).child("→"))
        .child(div().flex_1().min_w(0).text_size(12.8).child(`${f.machine}:${f.port}${f.host && f.host !== "localhost" ? ` (${f.host})` : ""}`))
        .child(div().id(`fw-conn-${f.local}`).text_size(11.5).text_color(f.connections ? t.working : t.dim).child(connections(f.connections)))
        .child(h_flex().id(`fw-stop-${f.local}`).h(26).px(10).items_center().rounded(6).border_1().border_color(t.input)
          .text_size(12).cursor_pointer().hover((s) => s.bg(t.hover))
          .on_click((_e, cx) => this.stop(f.local, cx))
          .child(this.stopping.has(f.local) ? "Stopping…" : "Stop"))));
  }
}
