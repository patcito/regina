/**
 * Regina Custom Blocks Protocol (`regina-block/1`) TypeScript types.
 */

export const BLOCK_PROTOCOL_VERSION = "regina-block/1" as const;

export type BlockParadigm = "tui" | "gui";

export interface BlockKeySpec {
  key: string;
  description: string;
  mode?: string;
}

export interface BlockMethodSpec {
  name: string;
  description?: string;
  params_schema?: Record<string, unknown>;
}

export interface BlockTypeManifest {
  type: string;
  title: string;
  description?: string;
  icon?: string;
  paradigms: BlockParadigm[];
  default_paradigm?: BlockParadigm;
  methods: BlockMethodSpec[];
  events: string[];
  keys: BlockKeySpec[];
  supports_reload: boolean;
}

export interface ProviderManifest {
  protocol: typeof BLOCK_PROTOCOL_VERSION;
  name: string;
  version: string;
  runtime: string;
  types: BlockTypeManifest[];
}

// ------------------------------------------------------------------ TUI Frame

export interface TuiSpan {
  text: string;
  fg?: string;
  bg?: string;
  bold?: boolean;
  dim?: boolean;
  italic?: boolean;
  underline?: boolean;
  inverse?: boolean;
}

export interface TuiLine {
  spans?: TuiSpan[];
  text?: string;
}

export interface TuiCursor {
  row: number;
  col: number;
  visible?: boolean;
}

export interface TuiPrompt {
  label: string;
  value: string;
  placeholder?: string;
}

export interface TuiFrame {
  cols: number;
  rows: number;
  lines: TuiLine[];
  cursor?: TuiCursor;
  prompt?: TuiPrompt;
  status_bar?: string;
  ansi?: string;
}

// ------------------------------------------------------------------ GUI View

export interface GuiAction {
  id: string;
  label: string;
  action: string;
  icon?: string;
  variant?: "default" | "primary" | "danger" | "ghost";
  disabled?: boolean;
  payload?: unknown;
}

export interface GuiBreadcrumb {
  label: string;
  path: string;
  action: string;
  payload?: unknown;
}

export interface GuiColumn {
  key: string;
  label: string;
  align?: "left" | "right" | "center";
  width?: string;
  sortable?: boolean;
}

export interface GuiRow {
  id: string;
  icon?: string;
  cells: Record<string, string>;
  selected?: boolean;
  kind?: string;
  payload?: unknown;
}

export interface GuiListItem {
  id: string;
  label: string;
  detail?: string;
  badge?: string;
  icon?: string;
  selected?: boolean;
  payload?: unknown;
}

export interface GuiModal {
  title: string;
  placeholder?: string;
  value: string;
  submit_action: string;
  cancel_action: string;
}

export type GuiNode =
  | {
      kind: "split";
      direction?: "horizontal" | "vertical";
      ratio?: number;
      first: GuiNode;
      second: GuiNode;
    }
  | {
      kind: "stack";
      direction?: "row" | "column";
      gap?: number;
      children: GuiNode[];
    }
  | {
      kind: "breadcrumbs";
      items: GuiBreadcrumb[];
    }
  | {
      kind: "search_input";
      id: string;
      value: string;
      placeholder: string;
      action: string;
    }
  | {
      kind: "table";
      columns: GuiColumn[];
      rows: GuiRow[];
      selected_id?: string;
      sort_by?: string;
      sort_dir?: "asc" | "desc";
      on_select: string;
      on_activate: string;
      on_sort?: string;
    }
  | {
      kind: "list";
      items: GuiListItem[];
      on_select: string;
      on_activate: string;
    }
  | {
      kind: "code_preview";
      title?: string;
      path?: string;
      language?: string;
      content: string;
      line_numbers?: boolean;
      truncated?: boolean;
      empty_message?: string;
    }
  | {
      kind: "text";
      content: string;
      style?: "title" | "subtitle" | "body" | "muted" | "mono" | "error" | "success" | "warning";
    }
  | {
      kind: "badge";
      label: string;
      tone?: "default" | "accent" | "success" | "warning" | "danger";
    }
  | {
      kind: "button";
      label: string;
      action: string;
      payload?: unknown;
      variant?: "default" | "primary" | "danger" | "ghost";
      icon?: string;
      disabled?: boolean;
    }
  | {
      kind: "empty";
      title: string;
      subtitle?: string;
      icon?: string;
    };

export interface GuiView {
  title?: string;
  subtitle?: string;
  toolbar?: GuiAction[];
  root: GuiNode;
  status?: string;
  modal?: GuiModal;
}

// ------------------------------------------------------------------ Commands & Context

export type BlockCommand =
  | { op: "block.input"; target: string; text: string }
  | { op: "block.call"; target: string; method: string; params?: Record<string, unknown> }
  | { op: "terminal.send"; terminal: string; text: string; enter?: boolean }
  | { op: "block.emit"; event: string; data?: unknown };

export interface KeyEvent {
  key: string;
  modifiers: string[];
  text?: string;
}

export interface BlockEvent {
  type: string;
  raw_type?: string;
  terminal?: string | null;
  block?: string | null;
  data: unknown;
}

export interface RemoteBlockHandle {
  input(text: string): void;
  call(method: string, params?: Record<string, unknown>): void;
}

export interface BlockContext<S extends Record<string, unknown> = Record<string, unknown>> {
  readonly id: string;
  readonly type: string;
  paradigm: BlockParadigm;
  title: string;
  state: S;
  /** Send input to this block itself or queue a cross-block input command. */
  input(text: string): void;
  /** Target another block by id for cross-block interaction. */
  block(targetId: string): RemoteBlockHandle;
  /** Send text to a Regina terminal session. */
  sendToTerminal(terminal: string, text: string, enter?: boolean): void;
  /** Emit a custom event to other subscribed blocks. */
  emit(event: string, data?: unknown): void;
  /** Update the block title shown in tabs/headers. */
  setTitle(title: string): void;
}

export interface FrameBuilder {
  readonly cols: number;
  readonly rows: number;
  readonly focused: boolean;
  line(text: string, style?: Omit<TuiSpan, "text">): FrameBuilder;
  spans(spans: TuiSpan[]): FrameBuilder;
  blank(): FrameBuilder;
  divider(char?: string): FrameBuilder;
  prompt(label: string, value: string, placeholder?: string): FrameBuilder;
  statusBar(text: string): FrameBuilder;
  cursor(row: number, col: number, visible?: boolean): FrameBuilder;
  build(): TuiFrame;
}

export type BlockMethodHandler<S extends Record<string, unknown>> = (
  ctx: BlockContext<S>,
  params: Record<string, unknown>,
) => unknown | Promise<unknown>;

export type BlockEventHandler<S extends Record<string, unknown>> = (
  ctx: BlockContext<S>,
  event: BlockEvent,
) => void | Promise<void>;

export interface BlockDefinition<S extends Record<string, unknown> = Record<string, unknown>> {
  /** Unique block type identifier, e.g. "file-explorer-gui". */
  name: string;
  /** Human-readable title. */
  title: string;
  description?: string;
  icon?: string;
  paradigms: BlockParadigm[];
  defaultParadigm?: BlockParadigm;
  keys?: BlockKeySpec[];
  /** Event subscriptions (e.g. ["terminal.status", "terminal.exited"] or ["*"]). */
  events?: string[];
  /** Initial state factory for new instances. */
  init?(ctx: BlockContext<S>, params: Record<string, unknown>): S | Promise<S>;
  /** Cleanup hook when an instance is closed. */
  destroy?(ctx: BlockContext<S>): void | Promise<void>;
  /** Event handlers keyed by event name (or "*"). */
  on?: Record<string, BlockEventHandler<S>>;
  /** Keyboard handler (TUI and/or GUI shortcuts). Return true if handled. */
  onKey?(ctx: BlockContext<S>, event: KeyEvent): boolean | void | Promise<boolean | void>;
  /** Text input handler (also invoked by cross-block `block.input`). */
  onInput?(ctx: BlockContext<S>, text: string): boolean | void | Promise<boolean | void>;
  /** GUI action handler. */
  onAction?(
    ctx: BlockContext<S>,
    action: string,
    payload: Record<string, unknown>,
  ): unknown | Promise<unknown>;
  /** Custom RPC methods callable via `rgn block call <id> <method>`. */
  methods?: Record<
    string,
    BlockMethodHandler<S> | { description?: string; handler: BlockMethodHandler<S> }
  >;
  /** Render TUI frame when paradigm includes "tui". */
  draw?(ctx: BlockContext<S>, frame: FrameBuilder): TuiFrame | void | Promise<TuiFrame | void>;
  /** Render structured GUI view tree when paradigm includes "gui". */
  render?(
    ctx: BlockContext<S>,
    viewport: { width?: number; height?: number },
  ): GuiView | Promise<GuiView>;
}
