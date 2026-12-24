import http from "node:http";
import type { AddressInfo } from "node:net";
import { createFrameBuilder } from "./builders.ts";
import {
  BLOCK_PROTOCOL_VERSION,
  type BlockCommand,
  type BlockContext,
  type BlockDefinition,
  type BlockEvent,
  type BlockMethodHandler,
  type BlockMethodSpec,
  type BlockParadigm,
  type BlockTypeManifest,
  type KeyEvent,
  type ProviderManifest,
} from "./types.ts";

/** Define a typed Regina custom block. */
export function defineBlock<S extends Record<string, unknown> = Record<string, unknown>>(
  def: BlockDefinition<S>,
): BlockDefinition<S> {
  if (!def.name || !def.title) {
    throw new Error("defineBlock requires name and title");
  }
  if (!def.paradigms || def.paradigms.length === 0) {
    throw new Error(`block ${def.name} must declare at least one paradigm ("tui" or "gui")`);
  }
  return def;
}

interface InstanceEntry {
  id: string;
  type: string;
  paradigm: BlockParadigm;
  title: string;
  state: Record<string, unknown>;
}

export interface BlockServerOptions {
  name?: string;
  version?: string;
  port?: number;
  /** Bind interface address (defaults to REGINA_BLOCK_HOST or "127.0.0.1"). */
  host?: string;
  /** Hostname/IP advertised in `url` (defaults to REGINA_BLOCK_ADVERTISE_HOST, or "127.0.0.1" when bound to "0.0.0.0"). */
  advertiseHost?: string;
  blocks: BlockDefinition<any>[];
  /** Optional hot-reload callback returning refreshed BlockDefinitions. */
  onReload?: () => Promise<BlockDefinition<any>[]> | BlockDefinition<any>[];
}

export interface RunningBlockServer {
  readonly url: string;
  readonly host: string;
  readonly port: number;
  readonly server: http.Server;
  close(): Promise<void>;
  getManifest(): ProviderManifest;
}

/**
 * Format a connectable HTTP URL for a bound block server.
 * Wildcard bind hosts (`0.0.0.0`, `::`) advertise loopback (`127.0.0.1`, `[::1]`)
 * unless an explicit `advertiseHost` is provided.
 */
export function formatBlockUrl(bindHost: string, port: number, advertiseHost?: string): string {
  const raw = (advertiseHost?.trim() || (bindHost === "0.0.0.0" ? "127.0.0.1" : bindHost === "::" ? "::1" : bindHost));
  const formatted = raw.includes(":") && !raw.startsWith("[") ? `[${raw}]` : raw;
  return `http://${formatted}:${port}`;
}

function buildManifest(
  name: string,
  version: string,
  defs: Map<string, BlockDefinition<any>>,
  supportsReload: boolean,
): ProviderManifest {
  const types: BlockTypeManifest[] = [];
  for (const def of defs.values()) {
    const methods: BlockMethodSpec[] = Object.entries(def.methods ?? {}).map(([mName, m]) => ({
      name: mName,
      description: typeof m === "function" ? "" : (m.description ?? ""),
    }));
    const eventSet = new Set<string>(def.events ?? []);
    for (const evName of Object.keys(def.on ?? {})) {
      eventSet.add(evName);
    }
    types.push({
      type: def.name,
      title: def.title,
      description: def.description ?? "",
      ...(def.icon ? { icon: def.icon } : {}),
      paradigms: def.paradigms,
      ...(def.defaultParadigm ? { default_paradigm: def.defaultParadigm } : {}),
      methods,
      events: Array.from(eventSet),
      keys: def.keys ?? [],
      supports_reload: supportsReload,
    });
  }
  return {
    protocol: BLOCK_PROTOCOL_VERSION,
    name,
    version,
    runtime: typeof (globalThis as any).Bun !== "undefined" ? "bun-ts" : "node-ts",
    types,
  };
}

function makeContext(
  inst: InstanceEntry,
  commands: BlockCommand[],
): BlockContext<Record<string, unknown>> {
  const ctx: BlockContext<Record<string, unknown>> = {
    id: inst.id,
    type: inst.type,
    get paradigm() {
      return inst.paradigm;
    },
    set paradigm(p: BlockParadigm) {
      inst.paradigm = p;
    },
    get title() {
      return inst.title;
    },
    set title(t: string) {
      inst.title = t;
    },
    get state() {
      return inst.state;
    },
    set state(s: Record<string, unknown>) {
      inst.state = s;
    },
    input(text: string) {
      commands.push({ op: "block.input", target: inst.id, text });
    },
    block(targetId: string) {
      return {
        input(text: string) {
          commands.push({ op: "block.input", target: targetId, text });
        },
        call(method: string, params?: Record<string, unknown>) {
          commands.push({ op: "block.call", target: targetId, method, params: params ?? {} });
        },
      };
    },
    sendToTerminal(terminal: string, text: string, enter = false) {
      commands.push({ op: "terminal.send", terminal, text, enter });
    },
    emit(event: string, data?: unknown) {
      commands.push({ op: "block.emit", event, data: data ?? {} });
    },
    setTitle(title: string) {
      inst.title = title;
    },
  };
  return ctx;
}

async function readJsonBody(req: http.IncomingMessage): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk);
  }
  if (chunks.length === 0) return {};
  const raw = Buffer.concat(chunks).toString("utf8").trim();
  if (!raw) return {};
  return JSON.parse(raw) as Record<string, unknown>;
}

function sendJson(res: http.ServerResponse, status: number, payload: unknown): void {
  const body = JSON.stringify(payload);
  res.writeHead(status, {
    "Content-Type": "application/json",
    "Content-Length": Buffer.byteLength(body),
  });
  res.end(body);
}

/**
 * Start a loopback JSON-over-HTTP Block Protocol server hosting one or more
 * TypeScript `BlockDefinition`s.
 */
export async function createBlockServer(options: BlockServerOptions): Promise<RunningBlockServer> {
  const host = options.host?.trim() || process.env.REGINA_BLOCK_HOST?.trim() || "127.0.0.1";
  const advertiseHost = options.advertiseHost?.trim() || process.env.REGINA_BLOCK_ADVERTISE_HOST?.trim() || undefined;
  const port = options.port ?? 0;
  const providerName = options.name ?? "regina-ts-blocks";
  const providerVersion = options.version ?? "0.1.0";

  let defs = new Map<string, BlockDefinition<any>>();
  for (const b of options.blocks) {
    defs.set(b.name, b);
  }
  const instances = new Map<string, InstanceEntry>();

  const server = http.createServer(async (req, res) => {
    try {
      const method = req.method ?? "GET";
      const path = (req.url ?? "/").split("?")[0];

      if (method === "GET" && path === "/manifest") {
        sendJson(res, 200, buildManifest(providerName, providerVersion, defs, Boolean(options.onReload)));
        return;
      }

      if (method !== "POST") {
        sendJson(res, 404, { error: `unknown route ${method} ${path}` });
        return;
      }

      const body = await readJsonBody(req);

      if (path === "/reload") {
        if (options.onReload) {
          const nextBlocks = await options.onReload();
          defs = new Map();
          for (const b of nextBlocks) {
            defs.set(b.name, b);
          }
        }
        // Re-hydrate instances sent by regina-core while preserving their state.
        const incoming = Array.isArray(body.instances) ? body.instances : [];
        for (const item of incoming as any[]) {
          if (item && typeof item.id === "string" && typeof item.type === "string") {
            instances.set(item.id, {
              id: item.id,
              type: item.type,
              paradigm: (item.paradigm as BlockParadigm) ?? "tui",
              title: typeof item.title === "string" ? item.title : item.type,
              state:
                item.state && typeof item.state === "object"
                  ? (item.state as Record<string, unknown>)
                  : {},
            });
          }
        }
        const manifest = buildManifest(providerName, providerVersion, defs, Boolean(options.onReload));
        sendJson(res, 200, { ok: true, types: manifest.types });
        return;
      }

      if (path === "/instances/create") {
        const id = String(body.id ?? "");
        const type = String(body.type ?? "");
        const def = defs.get(type);
        if (!def) {
          sendJson(res, 404, { error: `unknown block type "${type}"` });
          return;
        }
        const paradigm = (body.paradigm as BlockParadigm) ?? def.defaultParadigm ?? def.paradigms[0];
        const title = typeof body.title === "string" && body.title ? body.title : def.title;
        const restoredState =
          body.state && typeof body.state === "object" && !Array.isArray(body.state)
            ? (body.state as Record<string, unknown>)
            : null;
        const entry: InstanceEntry = {
          id,
          type,
          paradigm,
          title,
          state: restoredState ? { ...restoredState } : {},
        };
        const commands: BlockCommand[] = [];
        const ctx = makeContext(entry, commands);
        if (!restoredState && def.init) {
          const initial = await def.init(ctx, (body.params as Record<string, unknown>) ?? {});
          if (initial && typeof initial === "object") {
            entry.state = initial;
          }
        }
        instances.set(id, entry);
        sendJson(res, 200, {
          id: entry.id,
          title: entry.title,
          paradigm: entry.paradigm,
          state: entry.state,
          commands,
        });
        return;
      }

      const id = String(body.id ?? "");
      const inst = instances.get(id);
      if (!inst) {
        sendJson(res, 404, { error: `unknown block instance "${id}"` });
        return;
      }
      const def = defs.get(inst.type);
      if (!def) {
        sendJson(res, 404, { error: `block type "${inst.type}" not loaded` });
        return;
      }

      const commands: BlockCommand[] = [];
      const ctx = makeContext(inst, commands);

      if (path === "/instances/destroy") {
        if (def.destroy) await def.destroy(ctx);
        instances.delete(id);
        sendJson(res, 200, { ok: true });
        return;
      }

      if (path === "/instances/draw") {
        if (!def.draw) {
          sendJson(res, 400, { error: `block "${inst.type}" does not implement draw()` });
          return;
        }
        const cols = typeof body.cols === "number" ? body.cols : 80;
        const rows = typeof body.rows === "number" ? body.rows : 24;
        const focused = Boolean(body.focused ?? true);
        const fb = createFrameBuilder(cols, rows, focused);
        const custom = await def.draw(ctx, fb);
        sendJson(res, 200, custom ?? fb.build());
        return;
      }

      if (path === "/instances/render") {
        if (!def.render) {
          sendJson(res, 400, { error: `block "${inst.type}" does not implement render()` });
          return;
        }
        const view = await def.render(ctx, {
          width: typeof body.width === "number" ? body.width : undefined,
          height: typeof body.height === "number" ? body.height : undefined,
        });
        sendJson(res, 200, view);
        return;
      }

      if (path === "/instances/key") {
        const ev: KeyEvent = {
          key: String(body.key ?? ""),
          modifiers: Array.isArray(body.modifiers) ? body.modifiers.map(String) : [],
          text: typeof body.text === "string" ? body.text : undefined,
        };
        const handled = def.onKey ? Boolean((await def.onKey(ctx, ev)) ?? true) : false;
        sendJson(res, 200, {
          handled,
          dirty: handled,
          title: inst.title,
          state: inst.state,
          commands,
        });
        return;
      }

      if (path === "/instances/input") {
        const text = String(body.text ?? "");
        const handled = def.onInput ? Boolean((await def.onInput(ctx, text)) ?? true) : false;
        sendJson(res, 200, {
          handled,
          dirty: handled,
          title: inst.title,
          state: inst.state,
          commands,
        });
        return;
      }

      if (path === "/instances/action") {
        const action = String(body.action ?? "");
        const payload =
          body.payload && typeof body.payload === "object"
            ? (body.payload as Record<string, unknown>)
            : {};
        if (!def.onAction) {
          sendJson(res, 400, { error: `block "${inst.type}" does not implement onAction()` });
          return;
        }
        const result = await def.onAction(ctx, action, payload);
        sendJson(res, 200, {
          ok: true,
          dirty: true,
          result: result ?? null,
          title: inst.title,
          state: inst.state,
          commands,
        });
        return;
      }

      if (path === "/instances/event") {
        const ev = (body.event ?? {}) as BlockEvent;
        let handled = false;
        const specific = def.on?.[ev.type];
        const wildcard = def.on?.["*"];
        if (specific) {
          await specific(ctx, ev);
          handled = true;
        }
        if (wildcard) {
          await wildcard(ctx, ev);
          handled = true;
        }
        sendJson(res, 200, {
          handled,
          dirty: handled,
          title: inst.title,
          state: inst.state,
          commands,
        });
        return;
      }

      if (path === "/instances/call") {
        const mName = String(body.method ?? "");
        const spec = def.methods?.[mName];
        if (!spec) {
          sendJson(res, 404, { error: `block "${inst.type}" has no method "${mName}"` });
          return;
        }
        const handler: BlockMethodHandler<any> = typeof spec === "function" ? spec : spec.handler;
        const params =
          body.params && typeof body.params === "object"
            ? (body.params as Record<string, unknown>)
            : {};
        const result = await handler(ctx, params);
        sendJson(res, 200, {
          result: result ?? null,
          dirty: true,
          title: inst.title,
          state: inst.state,
          commands,
        });
        return;
      }

      sendJson(res, 404, { error: `unknown route POST ${path}` });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      sendJson(res, 500, { error: msg });
    }
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, host, () => resolve());
  });
  const addr = server.address() as AddressInfo;
  const boundHost = addr.address || host;
  const url = formatBlockUrl(host, addr.port, advertiseHost);

  return {
    url,
    host: boundHost,
    port: addr.port,
    server,
    getManifest() {
      return buildManifest(providerName, providerVersion, defs, Boolean(options.onReload));
    },
    close() {
      return new Promise<void>((resolve, reject) => {
        server.close((err) => (err ? reject(err) : resolve()));
      });
    },
  };
}

/**
 * Register a running block provider URL with a Regina core's loopback HTTP bridge.
 */
export async function registerWithCore(
  providerUrl: string,
  bridgeUrl = process.env.REGINA_BLOCK_API_URL,
  bridgeToken = process.env.REGINA_BLOCK_API_TOKEN,
): Promise<unknown> {
  if (!bridgeUrl || !bridgeToken) {
    throw new Error(
      "REGINA_BLOCK_API_URL and REGINA_BLOCK_API_TOKEN must be set (or run `rgn block register <url>`)",
    );
  }
  const resp = await fetch(`${bridgeUrl.replace(/\/$/, "")}/v1/providers/register`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Authorization: `Bearer ${bridgeToken}`,
    },
    body: JSON.stringify({ url: providerUrl }),
  });
  if (!resp.ok) {
    const text = await resp.text();
    throw new Error(`regina-core registration failed (${resp.status}): ${text}`);
  }
  return resp.json();
}
