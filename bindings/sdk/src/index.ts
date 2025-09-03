// Re-export types
export type { BalancesJs, Outcome, OutcomeMatrix, NumString, TokenId } from "./types";

// Consumers can explicitly import node/web builds if they want,
// but this default picks based on environment.
const isBrowser =
  typeof window !== "undefined" &&
  typeof window.document !== "undefined";

// TypeScript/ESM does not support dynamic 'export * from'.
// Use static imports and a runtime getter for the correct module.
import * as webMod from "./index-web";
import * as nodeMod from "./index-node";

/**
 * Returns the correct SDK module for the current environment (browser or node).
 * Usage: const sdk = getSDK();
 */
export function getSDK() {
  return isBrowser ? webMod : nodeMod;
}
