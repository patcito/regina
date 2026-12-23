#!/usr/bin/env bun
/**
 * Regina TypeScript Custom Blocks Runner.
 *
 * Usage:
 *   bun run blocks/sdk-ts/src/runner.ts <block1.ts> [block2.ts ...] [--port 0] [--register]
 */

import path from "node:path";
import { pathToFileURL } from "node:url";
import { createBlockServer, registerWithCore } from "./server.ts";
import type { BlockDefinition } from "./types.ts";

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
  const argv = process.argv.slice(2);
  let port = 0;
  let shouldRegister = false;
  const files: string[] = [];

  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--port" || a === "-p") {
      port = Number(argv[++i] ?? 0);
    } else if (a === "--register") {
      shouldRegister = true;
    } else if (a === "--help" || a === "-h") {
      console.log(
        "Usage: bun run blocks/sdk-ts/src/runner.ts <block.ts ...> [--port 0] [--register]",
      );
      process.exit(0);
    } else {
      files.push(a);
    }
  }

  if (files.length === 0) {
    console.error("error: provide at least one TypeScript block file");
    process.exit(2);
  }

  const blocks = await loadModules(files);
  if (blocks.length === 0) {
    console.error("error: no BlockDefinition exports found in provided files");
    process.exit(2);
  }

  const running = await createBlockServer({
    name: "regina-ts-runner",
    port,
    blocks,
    onReload: () => loadModules(files),
  });

  console.log(
    JSON.stringify({
      event: "listening",
      url: running.url,
      types: running.getManifest().types.map((t) => t.type),
    }),
  );

  if (shouldRegister) {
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
