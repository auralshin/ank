export type NumString = string;   // "1234...": safe bigints
export type TokenId = number;     // matches Rust TokenId(newtype u32) -> TS number

export type BalancesJs = Record<TokenId, NumString>;

// ExecOutcome (WASM shape)
export type Outcome = {
  delta: Record<TokenId, NumString>;
  gas_used: NumString;
  events: Array<{ Info?: string } | { Custom?: any }>;
};

export type OutcomeMatrix = Outcome[][];

export type Tx = { to: string; action: any };
export type TxBundle = { txs: Tx[] };