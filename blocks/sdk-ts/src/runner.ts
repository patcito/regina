#!/usr/bin/env bun
/**
 * Regina TypeScript Custom Blocks Runner.
 *
 * Usage:
 *   bun run blocks/sdk-ts/src/runner.ts <block1.ts> [block2.ts ...] [--host 127.0.0.1] [--advertise-host <addr>] [--port 0] [--register]
 */

import path from "node:path";
import { pathToFileURL } from "node:url";
import { createBlockServer, registerWithCore } from "./server.ts";
import type { BlockDefinition } from "./types.ts";

export interface RunnerArgs {
  host: string;
  advertiseHost?: string;
  port: number;
  shouldRegister: boolean;
  help: boolean;
  files: string[];
}

export function parseRunnerArgs(
  argv: string[],
  env: Record<string, string | undefined> = process.env,
): RunnerArgs {
  let host = env.REGINA_BLOCK_HOST?.trim() || "127.0.0.1";
  let advertiseHost = env.REGINA_BLOCK_ADVERTISE_HOST?.trim() || undefined;
  let port = env.REGINA_BLOCK_PORT ? Number(env.REGINA_BLOCK_PORT) : 0;
  let shouldRegister = false;
  let help = false;
  const files: string[] = [];

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--port" || a === "-p") {
      port = Number(argv[++i] ?? 0);
    } else if (a.startsWith("--port=")) {
      port = Number(a.slice("--port=".length));
    } else if (a === "--host" || a === "-H") {
      const val = argv[++i]?.trim();
      if (!val) throw new Error("--host requires a value");
      host = val;
    } else if (a.startsWith("--host=")) {
      const val = a.slice("--host=".length).trim();
      if (!val) throw new Error("--host requires a value");
      host = val;
    } else if (a === "--advertise-host" || a === "--public-host") {
      const val = argv[++i]?.trim();
      if (!val) throw new Error(`${a} requires a value`);
      advertiseHost = val;
    } else if (a.startsWith("--advertise-host=")) {
      const val = a.slice("--advertise-host=".length).trim();
      if (!val) throw new Error("--advertise-host requires a value");
      advertiseHost = val;
    } else if (a.startsWith("--public-host=")) {
      const val = a.slice("--public-host=".length).trim();
      if (!val) throw new Error("--public-host requires a value");
      advertiseHost = val;
    } else if (a === "--register") {
      shouldRegister = true;
    } else if (a === "--help" || a === "-h") {
      help = true;
    } else {
      files.push(a);
    }
  }

  return { host, advertiseHost, port, shouldRegister, help, files };
}

async function loadModules(files: string[]): Promise<BlockDefinition<any>[]> {
  const out: BlockDefinition<any>[] = [];
  const bust = `?t=${Date.now()}-${Math.random().toString(36).slice(2)}`;
  for (const file of files) {
    const abs = path.resolve(file);
    const mod = await import(pathToFileURL(abs).href + bust);
    const candidates: unknown[] = [];
    if (mod.default) {
      if (Array.isArray(mod.default)) candidates.push(...mod.default);
      else candidates.push(mod.default);
    }
    if (Array.isArray(mod.blocks)) {
      candidates.push(...mod.blocks);
    }
    for (const [k, v] of Object.entries(mod)) {
      if (k === "default" || k === "blocks") continue;
      if (v && typeof v === "object" && "name" in (v as any) && "paradigms" in (v as any)) {
        candidates.push(v);
      }
    }
    const seen = new Set<string>();
    for (const c of candidates) {
      if (c && typeof c === "object" && typeof (c as any).name === "string") {
        const def = c as BlockDefinition<any>;
        if (!seen.has(def.name)) {
          seen.add(def.name);
          out.push(def);
        }
      }
    }
  }
  return out;
}

async function main(): Promise<void> {
  const parsed = parseRunnerArgs(process.argv.slice(2));
  if (parsed.help) {
    console.log(
      "Usage: bun run blocks/sdk-ts/src/runner.ts <block.ts ...> [--host 127.0.0.1] [--advertise-host <addr>] [--port 0] [--register]",
    );
    process.exit(0);
  }

  if (parsed.files.length === 0) {
    console.error("error: provide at least one TypeScript block file");
    process.exit(2);
  }

  const blocks = await loadModules(parsed.files);
  if (blocks.length === 0) {
    console.error("error: no BlockDefinition exports found in provided files");
    process.exit(2);
  }

  const running = await createBlockServer({
    name: "regina-ts-runner",
    host: parsed.host,
    advertiseHost: parsed.advertiseHost,
    port: parsed.port,
    blocks,
    onReload: () => loadModules(parsed.files),
  });

  console.log(
    JSON.stringify({
      event: "listening",
      host: running.host,
      port: running.port,
      url: running.url,
      types: running.getManifest().types.map((t) => t.type),
    }),
  );

  if (parsed.shouldRegister) {
    await registerWithCore(running.url);
    console.error(`registered ${running.url} with regina-core`);
  }
}

if (import.meta.main) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
