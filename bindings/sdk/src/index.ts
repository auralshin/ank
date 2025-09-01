// ============================
// Re-export generated TS types
// ============================
// From sdk/src → ../types/...
export type * from "@ank/types/Action";
export type * from "@ank/types/Event";
export type * from "@ank/types/ExecOutcome";
export type * from "@ank/types/Tx";
export type * from "@ank/types/TxBundle";
export type * from "@ank/types/Balances";
export type * from "@ank/types/BalancesDelta";
export type * from "@ank/types/TokenId";
export type * from "@ank/types/EngineCtx";
export type * from "@ank/types/EngineMetrics";
export type * from "@ank/types/ChainEvent";
export type * from "@ank/types/RoutedCsvRow";
export type * from "@ank/types/ReserveConfig";
export type * from "@ank/types/PoolConfig";
export type * from "@ank/types/PendleConfig";
export type * from "@ank/types/LidoConfig";
export type * from "@ank/types/LidoMsg";
export type * from "@ank/types/UniMsg";
export type * from "@ank/types/AaveMsg";
export type * from "@ank/types/AaveHist";
export type * from "@ank/types/SimpleOracle";
export type * from "@ank/types/RiskSnapshot";
export type * from "@ank/types/RiskSummary";
export type * from "@ank/types/RiskSummaryUsd";
export type * from "@ank/types/PriceItem";
export type * from "@ank/types/DataPoint";

// ============================
// WASM loader (node + web)
// ============================

let pkg: any;

async function loadWasm() {
  if (pkg) return pkg;

  const isBrowser =
    typeof window !== "undefined" && typeof document !== "undefined";

  if (isBrowser) {
    // Prefer the web/bundler build
    const a = "@ank/sdk/pkg-web" + "/ank.js";
    const b = "@ank/sdk/pkg" + "/ank.js";
    try {
      // @ts-ignore
      pkg = await import(a);
    } catch {
      // @ts-ignore
      pkg = await import(b);
    }
  } else {
    // Prefer the node build (no .wasm import)
    const a = "@ank/sdk/pkg-node" + "/ank.js";
    try {
      // @ts-ignore
      pkg = await import(a);
    } catch (err) {
      // Final fallback: bundler build (will fail in Node if .wasm is imported)
      const b = "@ank/sdk/pkg" + "/ank.js";
      try {
        // @ts-ignore
        pkg = await import(b);
      } catch {
        throw new Error(
          "Failed to load WASM. Build the node target: `pnpm build:wasm:node`"
        );
      }
    }
  }
  return pkg;
}

export { pkg as __wasm }; // optional escape hatch

// ============================
// High-level Engine wrapper
// ============================

export class AnkEngine {
  private inner: any;

  static async create(startTs: number) {
    await loadWasm();
    return new AnkEngine(new pkg.WasmEngine(BigInt(startTs)));
  }

  constructor(inner: any) {
    this.inner = inner;
  }

  seedBalances(user: number, delta: Record<number, string>) {
    this.inner.seed_balances(BigInt(user), delta);
  }

  executeBundle(
    user: number,
    bundle: import("@ank/types/TxBundle").TxBundle
  ) {
    return this.inner.execute_bundle(BigInt(user), bundle) as any;
  }

  tickWithBundles(
    user: number,
    bundles: import("@ank/types/TxBundle").TxBundle[]
  ) {
    return this.inner.tick_with_bundles(BigInt(user), bundles) as any;
  }

  viewMarket(target: string) {
    return this.inner.view_market(target) as any;
  }

  viewUser(target: string, user: number) {
    return this.inner.view_user(target, BigInt(user)) as any;
  }

  applyHistorical(
    target: string,
    ts: number,
    marketHint: string | undefined,
    payload: unknown
  ) {
    return this.inner.apply_historical(target, BigInt(ts), marketHint, payload);
  }
}
