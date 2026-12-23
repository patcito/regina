/**
 * Regina Custom Block Example: Interactive GUI File Explorer (with TUI toggle!).
 *
 * Advertises `paradigms: ["gui", "tui"]` so users can browse files in a rich
 * graphical split-pane interface (breadcrumbs, toolbar, search/filter, sortable
 * file table with metadata, live code/text preview) AND switch the exact same
 * live block instance to TUI mode at any time!
 *
 * Run with:
 *   bun run blocks/sdk-ts/src/runner.ts examples/blocks/file-explorer-gui/file-explorer-gui.ts
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { defineBlock, ui, type GuiBreadcrumb, type GuiRow } from "../../../blocks/sdk-ts/src/index.ts";

export interface GuiExplorerState extends Record<string, unknown> {
  cwd: string;
  selectedPath: string | null;
  search: string;
  showHidden: boolean;
  sortBy: "name" | "size" | "modified" | "type";
  sortDir: "asc" | "desc";
  modalMode: "none" | "new_folder" | "new_file";
  modalValue: string;
  statusMessage: string;
}

interface FileEntry {
  name: string;
  fullPath: string;
  isDir: boolean;
  size: number;
  mtimeMs: number;
  ext: string;
}

const MAX_PREVIEW_BYTES = 64 * 1024;

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}

function formatDate(ms: number): string {
  if (!ms) return "";
  const d = new Date(ms);
  return d.toISOString().replace("T", " ").slice(0, 16);
}

function detectLanguage(filePath: string): string {
  const ext = path.extname(filePath).toLowerCase().replace(/^\./, "");
  const map: Record<string, string> = {
    ts: "typescript",
    tsx: "typescript",
    js: "javascript",
    jsx: "javascript",
    rs: "rust",
    lua: "lua",
    py: "python",
    go: "go",
    json: "json",
    toml: "toml",
    yaml: "yaml",
    yml: "yaml",
    md: "markdown",
    sh: "bash",
    css: "css",
    html: "html",
  };
  return map[ext] ?? "text";
}

function listEntries(st: GuiExplorerState): FileEntry[] {
  let raw: fs.Dirent[];
  try {
    raw = fs.readdirSync(st.cwd, { withFileTypes: true });
  } catch {
    return [];
  }
  const q = st.search.trim().toLowerCase();
  const entries: FileEntry[] = [];
  for (const d of raw) {
    if (!st.showHidden && d.name.startsWith(".")) continue;
    if (q && !d.name.toLowerCase().includes(q)) continue;
    const fullPath = path.join(st.cwd, d.name);
    let size = 0;
    let mtimeMs = 0;
    try {
      const stat = fs.statSync(fullPath);
      size = d.isDirectory() ? 0 : stat.size;
      mtimeMs = stat.mtimeMs;
    } catch {
      // ignore stat errors
    }
    entries.push({
      name: d.name,
      fullPath,
      isDir: d.isDirectory(),
      size,
      mtimeMs,
      ext: d.isDirectory() ? "Folder" : (path.extname(d.name).slice(1).toUpperCase() || "File"),
    });
  }

  const dirMul = st.sortDir === "asc" ? 1 : -1;
  entries.sort((a, b) => {
    // Always keep directories grouped above files when sorting by name.
    if (st.sortBy === "name" && a.isDir !== b.isDir) return a.isDir ? -1 : 1;
    switch (st.sortBy) {
      case "size":
        return (a.size - b.size) * dirMul || a.name.localeCompare(b.name);
      case "modified":
        return (a.mtimeMs - b.mtimeMs) * dirMul || a.name.localeCompare(b.name);
      case "type":
        return a.ext.localeCompare(b.ext) * dirMul || a.name.localeCompare(b.name);
      default:
        return a.name.localeCompare(b.name) * dirMul;
    }
  });
  return entries;
}

function buildBreadcrumbs(cwd: string): GuiBreadcrumb[] {
  const normalized = path.resolve(cwd);
  const parts = normalized.split(path.sep).filter(Boolean);
  const crumbs: GuiBreadcrumb[] = [
    { label: "/", path: path.sep, action: "navigate", payload: { path: path.sep } },
  ];
  let acc = path.sep;
  for (const part of parts) {
    acc = path.join(acc, part);
    crumbs.push({
      label: part,
      path: acc,
      action: "navigate",
      payload: { path: acc },
    });
  }
  return crumbs;
}

function readFilePreview(filePath: string | null): {
  title?: string;
  path?: string;
  language?: string;
  content: string;
  truncated?: boolean;
  empty_message?: string;
} {
  if (!filePath) {
    return {
      content: "",
      empty_message: "Select a file to preview its contents.",
    };
  }
  try {
    const stat = fs.statSync(filePath);
    if (stat.isDirectory()) {
      return {
        title: path.basename(filePath),
        path: filePath,
        content: "",
        empty_message: "Directory selected. Double-click or press Enter to open.",
      };
    }
    const fd = fs.openSync(filePath, "r");
    const len = Math.min(stat.size, MAX_PREVIEW_BYTES);
    const buf = Buffer.alloc(len);
    fs.readSync(fd, buf, 0, len, 0);
    fs.closeSync(fd);
    if (buf.subarray(0, 512).includes(0)) {
      return {
        title: path.basename(filePath),
        path: filePath,
        content: "",
        empty_message: `Binary file (${formatBytes(stat.size)})`,
      };
    }
    return {
      title: path.basename(filePath),
      path: filePath,
      language: detectLanguage(filePath),
      content: buf.toString("utf8"),
      truncated: stat.size > MAX_PREVIEW_BYTES,
    };
  } catch (err) {
    return {
      title: path.basename(filePath),
      path: filePath,
      content: "",
      empty_message: `Cannot preview: ${err instanceof Error ? err.message : String(err)}`,
    };
  }
}

export const FileExplorerGuiBlock = defineBlock<GuiExplorerState>({
  name: "file-explorer-gui",
  title: "File Explorer (GUI)",
  description: "Interactive graphical file explorer with breadcrumbs, sortable table, live preview, and instant TUI toggle",
  icon: "folder",
  paradigms: ["gui", "tui"],
  defaultParadigm: "gui",
  keys: [
    { key: "j / Down", description: "Select next entry" },
    { key: "k / Up", description: "Select previous entry" },
    { key: "Enter", description: "Open directory or preview file" },
    { key: "Backspace", description: "Parent directory" },
    { key: ".", description: "Toggle hidden files" },
  ],

  init(ctx, params) {
    const cwd = path.resolve(typeof params.cwd === "string" ? params.cwd : process.cwd());
    ctx.setTitle(`Explorer: ${path.basename(cwd) || cwd}`);
    return {
      cwd,
      selectedPath: null,
      search: "",
      showHidden: false,
      sortBy: "name",
      sortDir: "asc",
      modalMode: "none",
      modalValue: "",
      statusMessage: "",
    };
  },

  onAction(ctx, action, payload) {
    const st = ctx.state;
    switch (action) {
      case "navigate": {
        const target = typeof payload.path === "string" ? path.resolve(payload.path) : st.cwd;
        if (fs.existsSync(target) && fs.statSync(target).isDirectory()) {
          st.cwd = target;
          st.selectedPath = null;
          st.search = "";
          st.statusMessage = "";
          ctx.setTitle(`Explorer: ${path.basename(target) || target}`);
        }
        return { cwd: st.cwd };
      }
      case "cd_parent": {
        const parent = path.dirname(st.cwd);
        st.cwd = parent;
        st.selectedPath = null;
        st.search = "";
        ctx.setTitle(`Explorer: ${path.basename(parent) || parent}`);
        return { cwd: st.cwd };
      }
      case "go_home": {
        const home = os.homedir();
        st.cwd = home;
        st.selectedPath = null;
        st.search = "";
        ctx.setTitle(`Explorer: ${path.basename(home) || home}`);
        return { cwd: st.cwd };
      }
      case "select": {
        const id = typeof payload.id === "string" ? payload.id : null;
        st.selectedPath = id;
        return { selected: id };
      }
      case "activate": {
        const id = typeof payload.id === "string" ? payload.id : st.selectedPath;
        if (id && fs.existsSync(id) && fs.statSync(id).isDirectory()) {
          st.cwd = id;
          st.selectedPath = null;
          st.search = "";
          ctx.setTitle(`Explorer: ${path.basename(id) || id}`);
        } else if (id) {
          st.selectedPath = id;
        }
        return { cwd: st.cwd, selected: st.selectedPath };
      }
      case "search": {
        st.search = typeof payload.value === "string" ? payload.value : "";
        return { search: st.search };
      }
      case "sort": {
        const col = String(payload.column ?? "name") as GuiExplorerState["sortBy"];
        if (st.sortBy === col) {
          st.sortDir = st.sortDir === "asc" ? "desc" : "asc";
        } else {
          st.sortBy = col;
          st.sortDir = "asc";
        }
        return { sortBy: st.sortBy, sortDir: st.sortDir };
      }
      case "toggle_hidden": {
        st.showHidden = !st.showHidden;
        st.statusMessage = st.showHidden ? "Showing hidden files" : "Hidden files off";
        return { showHidden: st.showHidden };
      }
      case "refresh": {
        st.statusMessage = "Refreshed";
        return { cwd: st.cwd };
      }
      case "open_new_folder": {
        st.modalMode = "new_folder";
        st.modalValue = "";
        return { modal: "new_folder" };
      }
      case "submit_modal": {
        const name = String(payload.value ?? st.modalValue).trim();
        if (name && st.modalMode === "new_folder") {
          const target = path.join(st.cwd, name);
          fs.mkdirSync(target, { recursive: true });
          st.statusMessage = `Created folder "${name}"`;
        } else if (name && st.modalMode === "new_file") {
          const target = path.join(st.cwd, name);
          fs.writeFileSync(target, "", { flag: "a" });
          st.statusMessage = `Created file "${name}"`;
        }
        st.modalMode = "none";
        st.modalValue = "";
        return { ok: true };
      }
      case "cancel_modal": {
        st.modalMode = "none";
        st.modalValue = "";
        return { ok: true };
      }
      default:
        return { ignored: action };
    }
  },

  onKey(ctx, ev) {
    const st = ctx.state;
    const entries = listEntries(st);
    const curIdx = entries.findIndex((e) => e.fullPath === st.selectedPath);
    if (ev.key === "j" || ev.key === "ArrowDown") {
      if (entries.length > 0) {
        const next = Math.min(entries.length - 1, curIdx + 1);
        st.selectedPath = entries[next].fullPath;
      }
      return true;
    }
    if (ev.key === "k" || ev.key === "ArrowUp") {
      if (entries.length > 0) {
        const prev = Math.max(0, curIdx <= 0 ? 0 : curIdx - 1);
        st.selectedPath = entries[prev].fullPath;
      }
      return true;
    }
    if (ev.key === "Enter") {
      const sel = entries[curIdx >= 0 ? curIdx : 0];
      if (sel?.isDir) {
        st.cwd = sel.fullPath;
        st.selectedPath = null;
        ctx.setTitle(`Explorer: ${path.basename(st.cwd) || st.cwd}`);
      } else if (sel) {
        st.selectedPath = sel.fullPath;
      }
      return true;
    }
    if (ev.key === "Backspace") {
      st.cwd = path.dirname(st.cwd);
      st.selectedPath = null;
      ctx.setTitle(`Explorer: ${path.basename(st.cwd) || st.cwd}`);
      return true;
    }
    if (ev.key === ".") {
      st.showHidden = !st.showHidden;
      return true;
    }
    return false;
  },

  methods: {
    cd: {
      description: "Change directory",
      handler(ctx, params) {
        const next = path.resolve(ctx.state.cwd, String(params.path ?? "."));
        ctx.state.cwd = next;
        ctx.state.selectedPath = null;
        ctx.setTitle(`Explorer: ${path.basename(next) || next}`);
        return { cwd: next };
      },
    },
    pwd(ctx) {
      return { cwd: ctx.state.cwd };
    },
    entries(ctx) {
      return { cwd: ctx.state.cwd, entries: listEntries(ctx.state) };
    },
  },

  render(ctx) {
    const st = ctx.state;
    const entries = listEntries(st);
    const rows: GuiRow[] = entries.map((e) => ({
      id: e.fullPath,
      icon: e.isDir ? "folder" : "file",
      kind: e.isDir ? "dir" : "file",
      selected: e.fullPath === st.selectedPath,
      cells: {
        name: e.isDir ? `${e.name}/` : e.name,
        size: e.isDir ? "-" : formatBytes(e.size),
        modified: formatDate(e.mtimeMs),
        type: e.ext,
      },
      payload: { id: e.fullPath, isDir: e.isDir },
    }));

    const preview = readFilePreview(st.selectedPath);

    return {
      title: `File Explorer`,
      subtitle: st.cwd,
      toolbar: [
        ui.action({ id: "up", label: "Up", action: "cd_parent", icon: "arrow-up" }),
        ui.action({ id: "home", label: "Home", action: "go_home", icon: "home" }),
        ui.action({ id: "refresh", label: "Refresh", action: "refresh", icon: "refresh" }),
        ui.action({
          id: "new-folder",
          label: "New Folder",
          action: "open_new_folder",
          icon: "folder-plus",
          variant: "primary",
        }),
        ui.action({
          id: "hidden",
          label: st.showHidden ? "Hide Dotfiles" : "Show Hidden",
          action: "toggle_hidden",
          variant: "ghost",
        }),
      ],
      root: ui.stack([
        ui.stack(
          [
            ui.breadcrumbs(buildBreadcrumbs(st.cwd)),
            ui.searchInput({
              id: "file-search",
              value: st.search,
              placeholder: "Filter files...",
              action: "search",
            }),
          ],
          { direction: "row", gap: 12 },
        ),
        ui.split(
          rows.length > 0
            ? ui.table({
                columns: [
                  { key: "name", label: "Name", align: "left", sortable: true },
                  { key: "size", label: "Size", align: "right", width: "90px", sortable: true },
                  { key: "modified", label: "Modified", align: "left", width: "140px", sortable: true },
                  { key: "type", label: "Type", align: "left", width: "80px", sortable: true },
                ],
                rows,
                selected_id: st.selectedPath ?? undefined,
                sort_by: st.sortBy,
                sort_dir: st.sortDir,
                on_select: "select",
                on_activate: "activate",
                on_sort: "sort",
              })
            : ui.empty("No files match", st.search ? `Filter: "${st.search}"` : "This directory is empty", "folder"),
          ui.codePreview(preview),
          { direction: "horizontal", ratio: 0.58 },
        ),
      ]),
      status: `${entries.length} item${entries.length === 1 ? "" : "s"}${st.statusMessage ? ` · ${st.statusMessage}` : ""}`,
      ...(st.modalMode !== "none"
        ? {
            modal: {
              title: st.modalMode === "new_folder" ? "New Folder" : "New File",
              placeholder: st.modalMode === "new_folder" ? "folder-name" : "filename.txt",
              value: st.modalValue,
              submit_action: "submit_modal",
              cancel_action: "cancel_modal",
            },
          }
        : {}),
    };
  },

  /** Dual-paradigm TUI renderer: toggling the same block to TUI keeps cwd & selection! */
  draw(ctx, frame) {
    const st = ctx.state;
    const entries = listEntries(st);
    frame.spans([
      { text: " FILE EXPLORER (GUI->TUI) ", bold: true, inverse: true },
      { text: `  ${st.cwd}`, bold: true },
    ]);
    frame.divider();
    const maxRows = Math.max(5, frame.rows - 5);
    for (let i = 0; i < Math.min(entries.length, maxRows); i++) {
      const e = entries[i];
      const sel = e.fullPath === st.selectedPath;
      const line = `${sel ? "> " : "  "}${e.isDir ? "[DIR] " : "      "}${e.name}${e.isDir ? "/" : `  (${formatBytes(e.size)})`}`;
      frame.line(line, sel ? { bold: true, inverse: true } : e.isDir ? { bold: true } : undefined);
    }
    if (entries.length === 0) {
      frame.line("  (empty)", { dim: true });
    }
    frame.statusBar(` ${entries.length} items | j/k:move  Enter:open  Bksp:up  .:hidden `);
  },
});

export default FileExplorerGuiBlock;
