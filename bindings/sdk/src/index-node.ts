import { fileURLToPath } from "url";
import { dirname } from "path";
import fs from "fs/promises";

export type { BalancesJs, Outcome, OutcomeMatrix, NumString, TokenId } from "./types";

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

async function initWasmNode() {
  // Import wasm-pack glue (bundler target). tsup/esbuild will rewrite the .wasm import via the loader we set.
  const wasmMod: any = await import("../wasm-pkg/ank_wasm.js");

  if (typeof wasmMod.default !== "function") {
    throw new Error("WASM init: default export is not a function (expected wasm-pack bundler glue).");
  }

  // Build absolute URL to the emitted wasm asset *as seen from the built dist file*
  // After tsup with loader 'file', the glue still expects a real .wasm file. Read it and pass bytes.
  const wasmUrl = new URL("../wasm-pkg/ank_wasm_bg.wasm", import.meta.url);
  const bytes = await fs.readFile(wasmUrl);          // <-- critical for Node
  await wasmMod.default(bytes.buffer);               // pass ArrayBuffer: avoids fetch()

  return wasmMod;
}

export class AnkEngine {
  private _inner: any;
  private constructor(inner: any) { this._inner = inner; }

  static async create(startTs: bigint | number = 0): Promise<AnkEngine> {
    const wasm = await initWasmNode();
    const eng = new wasm.WasmEngine(Number(startTs));
    return new AnkEngine(eng);
  }

  // --- registry ---
  registerNoop(id: string) { this._inner.registerNoop(id); }
  registerHyperliquid(args: any) { return this._inner.registerHyperliquid(args); }
  registerUniswapV3(args: any) { return this._inner.registerUniswapV3(args); }
  registerLido(args: any) { return this._inner.registerLido(args); }
  registerPendle(args: any) { return this._inner.registerPendle(args); }
  registerAaveV3(args: any) { return this._inner.registerAaveV3(args); }

  protocolIds(): string[] { return Array.from(this._inner.protocolIds()); }

  // --- views ---
  viewUser(id: string, user: bigint | number) { return this._inner.viewUser(id, Number(user)); }
  viewMarket(id: string) { return this._inner.viewMarket(id); }

  // --- balances ---
  balancesOf(user: bigint | number) { return this._inner.balancesOf(Number(user)); }
  seed_balances(user: bigint | number, delta: Record<number, string>) { return this._inner.seed_balances(Number(user), delta); }

  // --- engine ---
  execute_bundle(user: bigint | number, bundle: any) { return this._inner.execute_bundle(Number(user), bundle); }
  tick_with_bundles(user: bigint | number, bundles: any[]) { return this._inner.tick_with_bundles(Number(user), bundles); }
  tick_empty(user: bigint | number) { return this._inner.tick_empty(Number(user)); }

  // --- history ---
  apply_historical(target: string, ts: bigint | number, marketHint: string | null, payload: any) {
    return this._inner.apply_historical(target, ts as any, marketHint, payload);
  }
  apply_routed_events(rows: any[]) { return this._inner.apply_routed_events(rows); }

  // --- time ---
  advance_time(secs: bigint | number) { this._inner.advance_time(Number(secs)); }
}
