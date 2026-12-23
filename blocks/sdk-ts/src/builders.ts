import type {
  FrameBuilder,
  GuiAction,
  GuiBreadcrumb,
  GuiColumn,
  GuiListItem,
  GuiNode,
  GuiRow,
  TuiCursor,
  TuiFrame,
  TuiLine,
  TuiPrompt,
  TuiSpan,
} from "./types.ts";

export function createFrameBuilder(cols: number, rows: number, focused: boolean): FrameBuilder {
  const lines: TuiLine[] = [];
  let promptObj: TuiPrompt | undefined;
  let statusText: string | undefined;
  let cursorObj: TuiCursor | undefined;

  const builder: FrameBuilder = {
    cols,
    rows,
    focused,
    line(text: string, style?: Omit<TuiSpan, "text">) {
      if (style && Object.keys(style).length > 0) {
        lines.push({ spans: [{ text, ...style }] });
      } else {
        lines.push({ text });
      }
      return builder;
    },
    spans(spans: TuiSpan[]) {
      lines.push({ spans });
      return builder;
    },
    blank() {
      lines.push({ text: "" });
      return builder;
    },
    divider(char = "─") {
      lines.push({ spans: [{ text: char.repeat(Math.max(1, cols)), dim: true }] });
      return builder;
    },
    prompt(label: string, value: string, placeholder?: string) {
      promptObj = { label, value, placeholder };
      return builder;
    },
    statusBar(text: string) {
      statusText = text;
      return builder;
    },
    cursor(row: number, col: number, visible = true) {
      cursorObj = { row, col, visible };
      return builder;
    },
    build(): TuiFrame {
      return {
        cols,
        rows,
        lines,
        ...(cursorObj ? { cursor: cursorObj } : {}),
        ...(promptObj ? { prompt: promptObj } : {}),
        ...(statusText !== undefined ? { status_bar: statusText } : {}),
      };
    },
  };

  return builder;
}

/** Ergonomic builders for structured GUI view trees. */
export const ui = {
  split(
    first: GuiNode,
    second: GuiNode,
    opts?: { direction?: "horizontal" | "vertical"; ratio?: number },
  ): GuiNode {
    return {
      kind: "split",
      direction: opts?.direction ?? "horizontal",
      ratio: opts?.ratio ?? 0.55,
      first,
      second,
    };
  },

  stack(
    children: GuiNode[],
    opts?: { direction?: "row" | "column"; gap?: number },
  ): GuiNode {
    return {
      kind: "stack",
      direction: opts?.direction ?? "column",
      gap: opts?.gap ?? 8,
      children,
    };
  },

  breadcrumbs(items: GuiBreadcrumb[]): GuiNode {
    return { kind: "breadcrumbs", items };
  },

  searchInput(opts: {
    id: string;
    value: string;
    placeholder: string;
    action: string;
  }): GuiNode {
    return { kind: "search_input", ...opts };
  },

  table(opts: {
    columns: GuiColumn[];
    rows: GuiRow[];
    selected_id?: string;
    sort_by?: string;
    sort_dir?: "asc" | "desc";
    on_select: string;
    on_activate: string;
    on_sort?: string;
  }): GuiNode {
    return { kind: "table", ...opts };
  },

  list(opts: {
    items: GuiListItem[];
    on_select: string;
    on_activate: string;
  }): GuiNode {
    return { kind: "list", ...opts };
  },

  codePreview(opts: {
    title?: string;
    path?: string;
    language?: string;
    content: string;
    line_numbers?: boolean;
    truncated?: boolean;
    empty_message?: string;
  }): GuiNode {
    return { kind: "code_preview", line_numbers: true, ...opts };
  },

  text(
    content: string,
    style?: "title" | "subtitle" | "body" | "muted" | "mono" | "error" | "success" | "warning",
  ): GuiNode {
    return { kind: "text", content, style };
  },

  badge(
    label: string,
    tone?: "default" | "accent" | "success" | "warning" | "danger",
  ): GuiNode {
    return { kind: "badge", label, tone };
  },

  button(opts: {
    label: string;
    action: string;
    payload?: unknown;
    variant?: "default" | "primary" | "danger" | "ghost";
    icon?: string;
    disabled?: boolean;
  }): GuiNode {
    return { kind: "button", ...opts };
  },

  empty(title: string, subtitle?: string, icon?: string): GuiNode {
    return { kind: "empty", title, subtitle, icon };
  },

  action(a: GuiAction): GuiAction {
    return a;
  },
};
