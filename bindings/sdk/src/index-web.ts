export type { BalancesJs, Outcome, OutcomeMatrix, NumString, TokenId } from "./types";
export type { Tx, TxBundle } from "./types";

async function initWasmWeb() {
  // Import wasm-pack’s bundler glue
  const wasmMod: any = await import("../wasm-pkg/ank_wasm.js");
  if (typeof wasmMod.default !== "function") {
    throw new Error("WASM init: default export is not a function — expected wasm-pack bundler glue");
  }

  const wasmUrl = new URL("../wasm-pkg/ank_wasm_bg.wasm", import.meta.url);

  await wasmMod.default(wasmUrl);
  return wasmMod;
}

export async function __init() {
  await initWasmWeb();
}

export class AnkEngine {
  private _inner: any;
  private constructor(inner: any) { this._inner = inner; }

  static async create(startTs: bigint | number = 0): Promise<AnkEngine> {
    const wasm = await initWasmWeb();
    const eng = new wasm.WasmEngine(Number(startTs));
    return new AnkEngine(eng);
  }

  // registry
  registerNoop(id: string) { this._inner.registerNoop(id); }
  registerHyperliquid(args: any) { return this._inner.registerHyperliquid(args); }
  registerUniswapV3(args: any) { return this._inner.registerUniswapV3(args); }
  registerLido(args: any) { return this._inner.registerLido(args); }
  registerPendle(args: any) { return this._inner.registerPendle(args); }
  registerAaveV3(args: any) { return this._inner.registerAaveV3(args); }

  protocolIds(): string[] { return Array.from(this._inner.protocolIds()); }

  // views
  viewUser(id: string, user: bigint | number) { return this._inner.viewUser(id, Number(user)); }
  viewMarket(id: string) { return this._inner.viewMarket(id); }

  // balances
  balancesOf(user: bigint | number) { return this._inner.balancesOf(Number(user)); }
  seedBalances(user: bigint | number, delta: Record<number, string>) {
    return this._inner.seed_balances(Number(user), delta);
  }

  // engine
  executeBundle(user: bigint | number, bundle: any) {
    return this._inner.execute_bundle(Number(user), bundle);
  }
  tickWithBundles(user: bigint | number, bundles: any[]) {
    return this._inner.tick_with_bundles(Number(user), bundles);
  }
  tickEmpty(user: bigint | number) {
    return this._inner.tick_empty(Number(user));
  }

  // history
  applyHistorical(target: string, ts: bigint | number, marketHint: string | null | undefined, payload: any) {
    return this._inner.apply_historical(target, ts as any, marketHint ?? null, payload);
  }
  applyRoutedEvents(rows: any[]) { return this._inner.apply_routed_events(rows); }

  // time
  advanceTime(secs: bigint | number) { this._inner.advance_time(Number(secs)); }
}
