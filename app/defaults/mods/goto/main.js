// Go to folder: type a path on the focused space's machine (this computer
// or a remote one), with its folders listed as you type, then open a new
// terminal there. Tab completes the highlighted folder, ↑/↓ move, Enter
// opens, Esc closes. Remote folders are listed through herdr-core
// (`exec` with `on`), so /proc, /home and other users' folders on a VPS
// browse the same as local ones. Opened by `terminal.go_to_folder`
// (Ctrl+Shift+G, Cmd+Shift+G on macOS), which passes the machine and the
// focused terminal's folder as props.
// The app's own mod: rewritten from the binary on every start.

import { View, div, svg } from "gpui-kit";
import { v_flex, h_flex, InputState, Input } from "gpui-base";
import { exec, run, theme, props, closeOverlay, window as win } from "herdr";

const SHOWN = 10;
const ROW_H = 30;
const LIMIT = 2000;

// Lists the folders in a path: the resolved absolute path first, then each
// folder's name, NUL-separated. `~` is that machine's home.
const LIST = 'd="$1"; case "$d" in "~") d="$HOME";; "~/"*) d="$HOME/${d#"~/"}";; esac; '
  + 'cd -- "$d" 2>/dev/null || { printf "No folder %s\\n" "$1" >&2; exit 1; }; pwd | tr -d "\\n"; printf "\\0"; n=0; '
  + 'for p in * .[!.]* ..?*; do [ -d "$p" ] || continue; printf "%s\\0" "$p"; n=$((n+1)); [ "$n" -ge ' + LIMIT + ' ] && break; done';

const WINDOWS_LIST = (path) => "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); & { param($p) "
  + "if ($p -eq '~') { $p = $HOME } elseif ($p.StartsWith('~/') -or $p.StartsWith('~\\')) { $p = Join-Path $HOME $p.Substring(2) }; "
  + "$i = Get-Item -LiteralPath $p -Force -ErrorAction Stop; "
  + "@{ path=$i.FullName; names=@(Get-ChildItem -LiteralPath $i.FullName -Directory -Force -ErrorAction SilentlyContinue | Select-Object -First " + LIMIT + " | ForEach-Object Name) } | ConvertTo-Json -Compress } '"
  + path.replace(/['‘’‚‛]/g, "$&$&") + "'";

const isWindowsPath = (p) => /^[a-z]:[\\/]?/i.test(p) || p.startsWith("\\\\");
const sep = (p) => (isWindowsPath(p) && !p.includes("/") ? "\\" : "/");

/** Splits what was typed into the folder to list and the name being typed in it.
 *  Relative paths start from `base`. */
export function splitPath(text, base) {
  let t = text.trim();
  if (!t) t = base ? `${base.replace(/[\\/]+$/, "")}/` : "~/";
  else if (t === "~") t = "~/";
  else if (!t.startsWith("/") && !t.startsWith("~") && !isWindowsPath(t) && base) t = `${base.replace(/[\\/]+$/, "")}/${t}`;
  const cut = Math.max(t.lastIndexOf("/"), t.lastIndexOf("\\"));
  if (cut < 0) return { dir: t, partial: "" };
  return { dir: t.slice(0, cut + 1) || "/", partial: t.slice(cut + 1) };
}

/** A folder inside a listed folder. */
export function join(dir, name) {
  return dir.endsWith("/") || dir.endsWith("\\") ? dir + name : `${dir}${sep(dir)}${name}`;
}

/** The folders matching the typed name: name starts first, then anywhere;
 *  hidden ones only once a dot is typed. Case-insensitive. */
export function matching(names, partial) {
  const q = partial.toLowerCase();
  const shown = names.filter((n) => (q.startsWith(".") ? true : !n.startsWith(".")));
  const key = (n) => n.toLowerCase();
  const sorted = [...shown].sort((a, b) => (key(a) < key(b) ? -1 : key(a) > key(b) ? 1 : a < b ? -1 : a > b ? 1 : 0));
  if (!q) return sorted;
  const starts = sorted.filter((n) => n.toLowerCase().startsWith(q));
  const inside = sorted.filter((n) => !n.toLowerCase().startsWith(q) && n.toLowerCase().includes(q));
  return [...starts, ...inside];
}

export default class GoTo extends View {
  init(_props, cx) {
    const p = props() ?? {};
    this.machine = p.machine ?? null;
    this.base = p.folder || null;
    // The space whose machine is listed: the terminal opens there, whatever is shown by then.
    this.space = p.space ?? null;
    const start = this.base ? join(this.base.replace(/[\\/]+$/, "") || "/", "") : "~/";
    this.text = start;
    this.input = InputState.new({ value: start, placeholder: "A folder, like /srv or ~/code" });
    this.input.set_selected_range({ start: start.length, end: start.length });
    this.input.on("change", (_e, cx) => this.typed(this.input.value(), cx));
    this.input.on("submit", () => this.open());
    this.input.focus();
    cx.timer.after(600, () => this.input.focus());
    this.handle = cx.focus_handle();
    // Listed folders by the path asked for: { path, names } or { error }.
    this.lists = new Map();
    this.at = 0;
    this.typed(start, cx);
  }

  typed(text, cx) {
    this.text = text;
    this.at = 0;
    const { dir } = splitPath(text, this.base);
    if (!this.lists.has(dir)) {
      this.lists.set(dir, { loading: true });
      cx.spawn(async (cx) => {
        this.lists.set(dir, await this.list(dir));
        cx.notify();
      });
    }
    cx.notify();
  }

  async list(dir) {
    const on = this.machine;
    const windows = async () => {
      const r = await exec("powershell", ["-NoProfile", "-Command", WINDOWS_LIST(dir)], { on, timeout: 15000 });
      if (r.code !== 0) return { error: (r.stderr || `No folder ${dir}`).trim() };
      const { path, names } = JSON.parse(r.stdout || "{}");
      return { path, names: Array.isArray(names) ? names : names ? [names] : [] };
    };
    try {
      if (!on && win()?.platform === "windows") return await windows();
      let r;
      try {
        r = await exec("sh", ["-c", LIST, "goto", dir], { on, timeout: 15000 });
      } catch (e) {
        if (on && String(e).includes("cannot start sh: program not found")) return await windows();
        throw e;
      }
      if (r.code !== 0) return { error: (r.stderr || `No folder ${dir}`).trim() };
      const [path, ...names] = r.stdout.split("\0");
      return { path, names: names.filter(Boolean) };
    } catch (e) {
      return { error: String(e?.message ?? e) };
    }
  }

  // What's listed for what's typed now.
  current() {
    const { dir, partial } = splitPath(this.text, this.base);
    const listed = this.lists.get(dir) ?? { loading: true };
    const rows = listed.names ? matching(listed.names, partial) : [];
    this.at = Math.min(this.at, Math.max(0, rows.length - 1));
    return { dir, partial, listed, rows };
  }

  // Tab: the highlighted folder, ready to list what's in it.
  complete(cx) {
    const { dir, rows } = this.current();
    const name = rows[this.at];
    if (name === undefined) return;
    const next = join(dir, name) + sep(dir);
    this.input.set_value(next);
    this.input.set_selected_range({ start: next.length, end: next.length });
    this.typed(next, cx);
  }

  // The folder Enter opens: the highlighted match while a name is typed,
  // otherwise the typed folder itself (resolved where it was listed).
  target() {
    const { dir, partial, listed, rows } = this.current();
    if (partial && rows[this.at] !== undefined) return join(listed.path ?? dir, rows[this.at]);
    const resolved = listed.path ?? dir.replace(/(.)[\\/]+$/, "$1");
    return partial ? join(resolved, partial) : resolved;
  }

  open(place) {
    const folder = this.target();
    if (!folder || folder.startsWith("~")) return;
    closeOverlay(props().overlay);
    run("terminal.go_to_folder", { folder, ...(place ? { place } : {}), ...(this.space ? { space: this.space } : {}) });
  }

  render() {
    const t = theme();
    const { listed, rows } = this.current();
    const where = this.machine ? `on ${this.machine}` : "on this computer";
    const first = Math.max(0, Math.min(this.at - SHOWN + 1, rows.length - SHOWN));
    const from = Math.max(0, Math.min(first, this.at));
    const visible = rows.slice(from, from + SHOWN);
    const status = listed.error ? listed.error
      : listed.loading ? "Listing…"
      : rows.length ? null
      : "No folders here. Enter opens this one.";
    return v_flex()
      .id("goto")
      .track_focus(this.handle)
      .w_full()
      .min_h(0)
      .p(18)
      .gap(10)
      .bg(t.popover)
      .text_color(t.foreground)
      .on_key_down((e, cx) => {
        const k = e.key;
        if (k === "escape") return closeOverlay(props().overlay);
        if (k === "tab") this.complete(cx);
        else if (k === "down") this.at = Math.min(this.at + 1, rows.length - 1);
        else if (k === "up") this.at = Math.max(this.at - 1, 0);
        else if (k === "pagedown") this.at = Math.min(this.at + SHOWN, rows.length - 1);
        else if (k === "pageup") this.at = Math.max(this.at - SHOWN, 0);
        else return;
        cx.stop_propagation();
        cx.notify();
      })
      .child(h_flex().items_center().gap(8)
        .child(div().flex_1().text_size(15).font_semibold().child("Go to folder"))
        .child(div().id("goto-machine").text_size(11.5).text_color(t.dim).child(where))
        .child(div().text_size(11).text_color(t.dim).child("Esc")))
      .child(h_flex().h(36).flex_none().px(10).gap(10).items_center().rounded(9)
        .border_1().border_color(t.accent).bg(t.background)
        .child(svg("mods/workspace-chrome/folder.svg").size(16).text_color(t.dim))
        .child(Input.new(this.input).flex_1().h_full().text_size(12.8).text_color(t.foreground)))
      .child(v_flex().id("goto-rows").flex_none().h(SHOWN * ROW_H).overflow_hidden()
        .when(Boolean(status), (el) => el.child(div().id("goto-status").px(12).py(8).text_size(12.5).text_color(listed.error ? t.blocked : t.dim).child(status)))
        .children(visible.map((name, i) => {
          const at = from + i;
          const on = at === this.at;
          return h_flex().id(`goto-row-${at}`).flex_none().h(ROW_H).mx(2).px(10).gap(10).items_center().rounded(7)
            .cursor_pointer().text_size(12.8)
            .when(on, (el) => el.bg(t.selected))
            .hover((s) => s.bg(t.hover))
            .on_click((_e, cx) => { this.at = at; this.complete(cx); })
            .child(svg("mods/workspace-chrome/folder.svg").size(14).text_color(on ? t.accent : t.dim))
            .child(div().flex_1().min_w(0).text_color(on ? t.foreground : t.muted).child(name));
        })))
      .child(h_flex().gap(14).text_size(11.5).text_color(t.dim)
        .child(div().flex_1().id("goto-target").child(`Opens ${this.target()}`))
        .child(div().child("Tab completes · Enter opens a terminal")));
  }
}
