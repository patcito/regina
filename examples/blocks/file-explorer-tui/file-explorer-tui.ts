/**
 * Regina Custom Block Example: Terminal (TUI) File Explorer in TypeScript.
 *
 * Run with:
 *   bun run blocks/sdk-ts/src/runner.ts examples/blocks/file-explorer-tui/file-explorer-tui.ts
 */

import fs from "node:fs";
import path from "node:path";
import { defineBlock } from "../../../blocks/sdk-ts/src/index.ts";

export interface TuiExplorerState extends Record<string, unknown> {
  cwd: string;
  selected: number;
  showHidden: boolean;
  filter: string;
  mode: "browse" | "filter" | "new_file" | "new_dir";
  promptValue: string;
  previewPath: string | null;
  message: string;
}

interface DirItem {
  name: string;
  fullPath: string;
  isDir: boolean;
  size: number;
}

function readEntries(cwd: string, showHidden: boolean, filter: string): DirItem[] {
  let raw: fs.Dirent[];
  try {
    raw = fs.readdirSync(cwd, { withFileTypes: true });
  } catch {
    return [];
  }
  const flt = filter.trim().toLowerCase();
  const items: DirItem[] = [];
  for (const d of raw) {
    if (!showHidden && d.name.startsWith(".")) continue;
    if (flt && !d.name.toLowerCase().includes(flt)) continue;
    const fullPath = path.join(cwd, d.name);
    let size = 0;
    try {
      if (!d.isDirectory()) size = fs.statSync(fullPath).size;
    } catch {
      // ignore stat errors
    }
    items.push({ name: d.name, fullPath, isDir: d.isDirectory(), size });
  }
  items.sort((a, b) => {
    if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
    return a.name.localeCompare(b.name);
  });
  return items;
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function readPreviewLines(filePath: string, maxLines = 10): string[] {
  try {
    const buf = fs.readFileSync(filePath);
    if (buf.subarray(0, 512).includes(0)) return ["(binary file)"];
    const lines = buf.toString("utf8").split(/\r?\n/);
    const slice = lines.slice(0, maxLines).map((l) => l.slice(0, 120));
    if (lines.length > maxLines) slice.push(`... (${lines.length - maxLines} more lines)`);
    return slice.length > 0 ? slice : ["(empty file)"];
  } catch (err) {
    return [`(cannot read file: ${err instanceof Error ? err.message : String(err)})`];
  }
}

export const FileExplorerTuiBlock = defineBlock<TuiExplorerState>({
  name: "file-explorer-tui",
  title: "File Explorer (TUI)",
  description: "Interactive terminal file explorer with navigation, filter, file creation, and preview",
  icon: "folder",
  paradigms: ["tui"],
  keys: [
    { key: "j / Down", description: "Move down" },
    { key: "k / Up", description: "Move up" },
    { key: "Enter / l", description: "Open directory or preview file" },
    { key: "Backspace / h", description: "Parent directory" },
    { key: "/", description: "Filter entries" },
    { key: "n", description: "Create new file" },
    { key: "N", description: "Create new directory" },
    { key: ".", description: "Toggle hidden files" },
    { key: "r", description: "Refresh" },
  ],

  init(ctx, params) {
    const cwd = path.resolve(typeof params.cwd === "string" ? params.cwd : process.cwd());
    ctx.setTitle(`Files: ${path.basename(cwd) || cwd}`);
    return {
      cwd,
      selected: 0,
      showHidden: false,
      filter: "",
      mode: "browse",
      promptValue: "",
      previewPath: null,
      message: "",
    };
  },

  onKey(ctx, ev) {
    const st = ctx.state;
    const key = ev.key;

    if (st.mode !== "browse") {
      if (key === "Escape") {
        if (st.mode === "filter") st.filter = "";
        st.mode = "browse";
        st.promptValue = "";
        return true;
      }
      if (key === "Enter") {
        const val = st.promptValue.trim();
        if (st.mode === "filter") {
          st.filter = val;
          st.selected = 0;
        } else if (st.mode === "new_file" && val) {
          const target = path.join(st.cwd, val);
          fs.writeFileSync(target, "", { flag: "a" });
          st.message = `Created file: ${val}`;
        } else if (st.mode === "new_dir" && val) {
          const target = path.join(st.cwd, val);
          fs.mkdirSync(target, { recursive: true });
          st.message = `Created directory: ${val}`;
        }
        st.mode = "browse";
        st.promptValue = "";
        return true;
      }
      if (key === "Backspace") {
        st.promptValue = st.promptValue.slice(0, -1);
        if (st.mode === "filter") {
          st.filter = st.promptValue;
          st.selected = 0;
        }
        return true;
      }
      const ch = ev.text ?? (key.length === 1 ? key : "");
      if (ch) {
        st.promptValue += ch;
        if (st.mode === "filter") {
          st.filter = st.promptValue;
          st.selected = 0;
        }
      }
      return true;
    }

    const entries = readEntries(st.cwd, st.showHidden, st.filter);
    if (key === "j" || key === "ArrowDown") {
      if (entries.length > 0) st.selected = Math.min(entries.length - 1, st.selected + 1);
      return true;
    }
    if (key === "k" || key === "ArrowUp") {
      st.selected = Math.max(0, st.selected - 1);
      return true;
    }
    if (key === "g") {
      st.selected = 0;
      return true;
    }
    if (key === "G") {
      st.selected = Math.max(0, entries.length - 1);
      return true;
    }
    if (key === "Enter" || key === "l" || key === "ArrowRight") {
      const item = entries[st.selected];
      if (!item) return true;
      if (item.isDir) {
        st.cwd = item.fullPath;
        st.selected = 0;
        st.filter = "";
        st.previewPath = null;
        st.message = "";
        ctx.setTitle(`Files: ${path.basename(st.cwd) || st.cwd}`);
      } else {
        st.previewPath = st.previewPath === item.fullPath ? null : item.fullPath;
      }
      return true;
    }
    if (key === "Backspace" || key === "h" || key === "ArrowLeft") {
      st.cwd = path.dirname(st.cwd);
      st.selected = 0;
      st.filter = "";
      st.previewPath = null;
      st.message = "";
      ctx.setTitle(`Files: ${path.basename(st.cwd) || st.cwd}`);
      return true;
    }
    if (key === ".") {
      st.showHidden = !st.showHidden;
      st.selected = 0;
      st.message = st.showHidden ? "Showing hidden files" : "Hiding dotfiles";
      return true;
    }
    if (key === "/") {
      st.mode = "filter";
      st.promptValue = st.filter;
      return true;
    }
    if (key === "n") {
      st.mode = "new_file";
      st.promptValue = "";
      return true;
    }
    if (key === "N") {
      st.mode = "new_dir";
      st.promptValue = "";
      return true;
    }
    if (key === "r") {
      st.message = "Refreshed";
      return true;
    }
    return false;
  },

  methods: {
    cd: {
      description: "Change the explorer's current working directory",
      handler(ctx, params) {
        const next = path.resolve(ctx.state.cwd, String(params.path ?? "."));
        ctx.state.cwd = next;
        ctx.state.selected = 0;
        ctx.state.filter = "";
        ctx.state.previewPath = null;
        ctx.setTitle(`Files: ${path.basename(next) || next}`);
        return { cwd: next };
      },
    },
    pwd(ctx) {
      return { cwd: ctx.state.cwd };
    },
    refresh(ctx) {
      const entries = readEntries(ctx.state.cwd, ctx.state.showHidden, ctx.state.filter);
      return { cwd: ctx.state.cwd, count: entries.length };
    },
  },

  draw(ctx, frame) {
    const st = ctx.state;
    const entries = readEntries(st.cwd, st.showHidden, st.filter);
    if (entries.length > 0 && st.selected >= entries.length) {
      st.selected = entries.length - 1;
    }

    frame.spans([
      { text: " FILE EXPLORER ", bold: true, inverse: true },
      { text: `  ${st.cwd}`, bold: true },
    ]);
    if (st.filter) {
      frame.line(`Filter: ${st.filter}`, { dim: true });
    }
    frame.divider();

    let maxRows = Math.max(5, frame.rows - 6);
    if (st.previewPath) maxRows = Math.max(4, Math.floor(maxRows / 2));

    if (entries.length === 0) {
      frame.line("  (empty directory)", { dim: true });
    } else {
      const start = Math.max(0, st.selected - Math.floor(maxRows / 2));
      const end = Math.min(entries.length, start + maxRows);
      for (let i = start; i < end; i++) {
        const item = entries[i];
        const tag = item.isDir ? "[DIR] " : "      ";
        const suffix = item.isDir ? "/" : `  (${formatSize(item.size)})`;
        const rowText = `${i === st.selected ? "> " : "  "}${tag}${item.name}${suffix}`;
        if (i === st.selected) {
          frame.line(rowText, { bold: true, inverse: true });
        } else {
          frame.line(rowText, item.isDir ? { bold: true } : undefined);
        }
      }
    }

    if (st.previewPath) {
      frame.divider();
      frame.line(`Preview: ${path.basename(st.previewPath)}`, { bold: true });
      for (const pl of readPreviewLines(st.previewPath, 8)) {
        frame.line(`  ${pl}`, { dim: true });
      }
    }

    if (st.mode === "filter") frame.prompt("/", st.promptValue, "type to filter...");
    else if (st.mode === "new_file") frame.prompt("New file:", st.promptValue, "filename.txt");
    else if (st.mode === "new_dir") frame.prompt("New dir:", st.promptValue, "folder-name");

    const msg = st.message ? ` | ${st.message}` : "";
    frame.statusBar(
      ` ${entries.length} items | j/k:move  Enter:open  Bksp:up  /:filter  n:file  N:dir  .:hidden${msg} `,
    );
  },
});

export default FileExplorerTuiBlock;
