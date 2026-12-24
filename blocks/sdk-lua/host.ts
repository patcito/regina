#!/usr/bin/env bun
/**
 * Regina Lua Custom Blocks JSON-over-HTTP Host.
 *
 * Spawns a persistent LuaJIT / Lua VM running `regina.lua` with one or more
 * Lua block files, and exposes the standard JSON-over-HTTP Block Protocol
 * (`regina-block/1`) on loopback.
 *
 * Usage:
 *   bun run blocks/sdk-lua/host.ts <block1.lua> [block2.lua ...] [--port 0] [--register]
 */

import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import http from "node:http";
import type { AddressInfo } from "node:net";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REGINA_LUA = path.join(__dirname, "regina.lua");

export interface LuaBlockServerOptions {
  files: string[];
  port?: number;
  host?: string;
  advertiseHost?: string;
  luaBin?: string;
}

export interface RunningLuaBlockServer {
  readonly url: string;
  readonly host: string;
  readonly port: number;
  close(): Promise<void>;
}

function detectLuaBin(explicit?: string): string {
  if (explicit) return explicit;
  if (process.env.REGINA_LUA_BIN) return process.env.REGINA_LUA_BIN;
  return "luajit";
}

class LuaVmClient {
  private proc: ChildProcessWithoutNullStreams;
  private queue: Array<{
    resolve: (v: { status: number; body: unknown }) => void;
    reject: (e: Error) => void;
  }> = [];
  private closed = false;

  constructor(bin: string, files: string[]) {
    const absFiles = files.map((f) => path.resolve(f));
    this.proc = spawn(bin, [REGINA_LUA, ...absFiles], {
      stdio: ["pipe", "pipe", "pipe"],
    });
    this.proc.on("error", (err) => {
      if (bin === "luajit" && (err as NodeJS.ErrnoException).code === "ENOENT") {
        // Fallback to `lua` if `luajit` is not installed.
        this.proc = spawn("lua", [REGINA_LUA, ...absFiles], {
          stdio: ["pipe", "pipe", "pipe"],
        });
        this.wireIo();
        return;
      }
      this.failAll(err);
    });
    this.wireIo();
  }

  private wireIo(): void {
    const rl = readline.createInterface({ input: this.proc.stdout });
    rl.on("line", (line) => {
      const next = this.queue.shift();
      if (!next) return;
      try {
        next.resolve(JSON.parse(line));
      } catch (err) {
        next.reject(new Error(`invalid JSON from Lua VM: ${err}`));
      }
    });
    this.proc.stderr.on("data", (chunk) => {
      process.stderr.write(`[lua-block] ${chunk}`);
    });
    this.proc.on("exit", (code) => {
      this.closed = true;
      this.failAll(new Error(`Lua VM exited with code ${code}`));
    });
  }

  private failAll(err: Error): void {
    while (this.queue.length > 0) {
      this.queue.shift()!.reject(err);
    }
  }

  request(op: string, body: unknown = {}): Promise<{ status: number; body: unknown }> {
    if (this.closed) {
      return Promise.reject(new Error("Lua VM is closed"));
    }
    return new Promise((resolve, reject) => {
      this.queue.push({ resolve, reject });
      this.proc.stdin.write(JSON.stringify({ op, body }) + "\n");
    });
  }

  close(): void {
    this.closed = true;
    try {
      this.proc.stdin.end();
      this.proc.kill();
    } catch {
      // ignore
    }
  }
}

async function readJsonBody(req: http.IncomingMessage): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk);
  }
  const raw = Buffer.concat(chunks).toString("utf8").trim();
  return raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
}

function sendJson(res: http.ServerResponse, status: number, payload: unknown): void {
  const body = JSON.stringify(payload);
  res.writeHead(status, {
    "Content-Type": "application/json",
    "Content-Length": Buffer.byteLength(body),
  });
  res.end(body);
}

const ROUTE_TO_OP: Record<string, string> = {
  "/reload": "reload",
  "/instances/create": "create",
  "/instances/destroy": "destroy",
  "/instances/draw": "draw",
  "/instances/render": "render",
  "/instances/key": "key",
  "/instances/input": "input",
  "/instances/action": "action",
  "/instances/event": "event",
  "/instances/call": "call",
};

export async function createLuaBlockServer(
  options: LuaBlockServerOptions,
): Promise<RunningLuaBlockServer> {
  const host = options.host?.trim() || process.env.REGINA_BLOCK_HOST?.trim() || "127.0.0.1";
  const advertiseHost = options.advertiseHost?.trim() || process.env.REGINA_BLOCK_ADVERTISE_HOST?.trim() || undefined;
  const port = options.port ?? 0;
  const vm = new LuaVmClient(detectLuaBin(options.luaBin), options.files);

  // Verify the Lua VM boots and returns a valid manifest.
  const boot = await vm.request("manifest");
  if (boot.status !== 200) {
    vm.close();
    throw new Error(`Lua block host failed to load manifest: ${JSON.stringify(boot.body)}`);
  }

  const server = http.createServer(async (req, res) => {
    try {
      const method = req.method ?? "GET";
      const reqPath = (req.url ?? "/").split("?")[0];
      if (method === "GET" && reqPath === "/manifest") {
        const r = await vm.request("manifest");
        sendJson(res, r.status, r.body);
        return;
      }
      if (method === "POST" && ROUTE_TO_OP[reqPath]) {
        const body = await readJsonBody(req);
        const r = await vm.request(ROUTE_TO_OP[reqPath], body);
        sendJson(res, r.status, r.body);
        return;
      }
      sendJson(res, 404, { error: `unknown route ${method} ${reqPath}` });
    } catch (err) {
      sendJson(res, 500, { error: err instanceof Error ? err.message : String(err) });
    }
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(port, host, () => resolve());
  });
  const addr = server.address() as AddressInfo;
  const adv = advertiseHost || (host === "0.0.0.0" ? "127.0.0.1" : host === "::" ? "::1" : host);
  const formatted = adv.includes(":") && !adv.startsWith("[") ? `[${adv}]` : adv;
  const url = `http://${formatted}:${addr.port}`;

  return {
    url,
    host: addr.address || host,
    port: addr.port,
    close() {
      vm.close();
      return new Promise<void>((resolve, reject) => {
        server.close((err) => (err ? reject(err) : resolve()));
      });
    },
  };
}

async function main(): Promise<void> {
  const argv = process.argv.slice(2);
  let host = process.env.REGINA_BLOCK_HOST?.trim() || "127.0.0.1";
  let advertiseHost = process.env.REGINA_BLOCK_ADVERTISE_HOST?.trim() || undefined;
  let port = process.env.REGINA_BLOCK_PORT ? Number(process.env.REGINA_BLOCK_PORT) : 0;
  let shouldRegister = false;
  let luaBin: string | undefined;
  const files: string[] = [];

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--port" || a === "-p") port = Number(argv[++i] ?? 0);
    else if (a.startsWith("--port=")) port = Number(a.slice("--port=".length));
    else if (a === "--host" || a === "-H") host = argv[++i]?.trim() || host;
    else if (a.startsWith("--host=")) host = a.slice("--host=".length).trim() || host;
    else if (a === "--advertise-host" || a === "--public-host") advertiseHost = argv[++i]?.trim() || advertiseHost;
    else if (a.startsWith("--advertise-host=")) advertiseHost = a.slice("--advertise-host=".length).trim() || advertiseHost;
    else if (a.startsWith("--public-host=")) advertiseHost = a.slice("--public-host=".length).trim() || advertiseHost;
    else if (a === "--register") shouldRegister = true;
    else if (a === "--lua") luaBin = argv[++i];
    else if (a === "--help" || a === "-h") {
      console.log("Usage: bun run blocks/sdk-lua/host.ts <block.lua ...> [--host 127.0.0.1] [--advertise-host <addr>] [--port 0] [--register]");
      process.exit(0);
    } else files.push(a);
  }

  if (files.length === 0) {
    console.error("error: provide at least one Lua block file");
    process.exit(2);
  }

  const running = await createLuaBlockServer({ files, host, advertiseHost, port, luaBin });
  console.log(JSON.stringify({ event: "listening", host: running.host, port: running.port, url: running.url, runtime: "lua" }));

  if (shouldRegister) {
    const bridgeUrl = process.env.REGINA_BLOCK_API_URL;
    const bridgeToken = process.env.REGINA_BLOCK_API_TOKEN;
    if (!bridgeUrl || !bridgeToken) {
      throw new Error("REGINA_BLOCK_API_URL and REGINA_BLOCK_API_TOKEN required for --register");
    }
    const resp = await fetch(`${bridgeUrl.replace(/\/$/, "")}/v1/providers/register`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${bridgeToken}`,
      },
      body: JSON.stringify({ url: running.url }),
    });
    if (!resp.ok) {
      throw new Error(`registration failed: ${resp.status} ${await resp.text()}`);
    }
  }
}

if (import.meta.main) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
