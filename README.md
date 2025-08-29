# ANK — Deterministic DeFi Simulation Engine (M0–M4)

This repository is a clean-room scaffold for a modular, deterministic DeFi simulation/backtesting engine. It focuses on correctness, composability, and determinism, with protocol plugins, a simple strategy SDK, CSV replay, a risk layer, and a CLI to orchestrate runs.

---

## Project Status (Milestones)

- **M0** ✅  Vertical slice: engine, exec, accounting, CLI, example sim.
- **M1** ✅  Aave V3 (minimal): deposits, borrows, repays, per-tick interest, LTV gate using prices, JSON-safe u128 printing.
- **M2** ✅  Uniswap “V4” (minimal): one pool, LP shares, swaps, fee bps, views.
- **M3** ✅  Replay: routed CSV loader → apply_historical on protocols.
- **M4** ✅  Risk layer & Aave leverage backtesting:
  - Per-tick risk computation + CSV export (wallet_value_e18, deposit_value_e18, debt_value_e18, net_value_e18, ltv_bps, hf_bps, deposits_units, debt_units, drawdown_e18).
  - End-of-run summary (min/max HF, max drawdown, volatility).
  - Wallet-aware leverage controller (target-LTV band; borrow/repay sizing).
  - Oracle CSV for time-varying prices (fallback to protocol static price).
  - Simple liquidation simulation in Aave when HF < 1.0 (configurable fraction).
  - Tests: LTV gate, accrual monotonicity, risk math.
  - Optimizer binary (grid sweeps) with scored results CSV.

**Next milestones**

- **M5** ⏭  Bindings & Web dashboard (TS bindings + minimal UI).
- **M6** ⏭  Protocol pack & quality (Balancer/Pendle/Morpho, fuzz tests, CI).

---

## Repository Layout (Rust Workspace)

```bash
core/
  accounting/   Balances, BalancesDelta, TokenId, Timestamp
  protocol/     Protocol trait (Action/Event/ExecOutcome, views, on_tick, apply_historical)
  exec/         Tx/TxBundle and execute_bundle(router)
  oracle/       SimpleOracle + CSV loader (time-varying prices for valuation)
  risk/         RiskSnapshot helpers, RiskAccumulator (min/max HF, DD, vol)
  replay/       ChainEvent + routed CSV loader + apply_to_registry
  math/         Fixed-point helpers (WAD=1e18, RAY=1e27; mul/div)
  engine/       Engine orchestrator: protocols registry, portfolio ledger, metrics
protocols/
  aave-v3/      Minimal Aave: deposits/borrows/repays, variable index accrual,
                LTV check via price_e18, liquidation when HF<1.0, JSON-safe views
  uniswap-v4/   Minimal AMM: single pool, add/remove liquidity, swap exact in, fee bps
strategy/
  sdk/          Strategy trait + StrategyCtx (tick-based planner interface)
  examples/     AaveLoopOnce, UniOnce (demo strategies)
apps/
  cli/          Binaries:
                  • ank-cli   – run sims (config-driven)
                  • optimize  – grid search sweeps for leverage params
  cli/examples/ sim.yaml, replay.csv, sweep.yaml, objectives.yaml (samples)
```

---

## Build

Requirements: Rust (stable), cargo.

```bash
cargo build
```

---

## Run (CLI)

There are two binaries now; specify which one to run.

**1) Simulation runner**

```bash
cargo run -p ank-cli --bin ank-cli -- --config sim.yaml
```

**2) Optimizer (grid sweep)**

```bash
cargo run -p ank-cli --bin optimize
```

To make `ank-cli` the default binary, add this to `apps/cli/Cargo.toml`:

```toml
[package]
default-run = "ank-cli"
```

---

## Configuration (`apps/cli/examples/sim.yaml`)

Example:

```yaml
steps: 24
start_ts: 1725000000      # numeric; quote if you use underscores
user: 1
log_level: INFO

# Optional: apply historical events before ticks
# events_csv: "apps/cli/examples/replay.csv"

# Risk CSV output (per tick + summary rows)
risk_out_csv: "apps/cli/examples/risk_out.csv"

# Optional: time-varying prices; overrides protocol static price for valuation
# Format: ts,key,price_e18
# prices_csv: "apps/cli/examples/prices.csv"

# Aave leverage controller (single-asset loop)
leverage:
  token: 1
  initial_deposit_units: 10000
  target_ltv_bps: 7000      # target 70%
  band_bps: 250             # ±2.5% around target
```

What you’ll see in logs and CSV:

- Engine ticks from start_ts upward (one unit per step).
- Controller deposits at step 0, then borrows/repays to stay in the LTV band.
- Aave accrual increases debt via index each tick.
- If price shocks reduce HF below 1.0, liquidation triggers (configurable fraction).

---

## Replay CSV (optional; M3)

`apps/cli/examples/replay.csv`

```csv
ts,target,market_hint,payload_json
1725000000,uniswap-v4,,{"kind":"add_liquidity","token0":1,"token1":2,"amount0":"1000","amount1":"1000"}
1725000001,uniswap-v4,,{"kind":"swap_exact_in","token_in":1,"amount_in":"250","min_out":"1"}
1725000002,aave-v3,,{"kind":"deposit","token":1,"amount":"500"}
```

---

## Oracle CSV (time-varying prices; M4)

`apps/cli/examples/prices.csv`

```csv
ts,key,price_e18
1725000000,1,2_000_000_000_000_000_000_000
1725000005,1,1_600_000_000_000_000_000_000
1725000010,1,1_200_000_000_000_000_000_000
```

- `key` is the token id as a string (e.g., "1").
- The engine values wallet/deposits/debt using the latest price at or before ts.
- If absent, falls back to Aave reserve price_e18.

---

## Risk Output (per tick + summary)

Per-tick CSV columns (in `risk_out_csv`):

```
ts,
wallet_value_e18, deposit_value_e18, debt_value_e18, net_value_e18,
ltv_bps, hf_bps,
deposits_units, debt_units, drawdown_e18
```

Summary rows appended at the end:

```
"SUMMARY", …, min_hf_bps, …, max_drawdown_e18
```

Logs also print: ticks, min/max HF, max drawdown, vol_e18.

**Definitions:**

- `net_value_e18` = wallet_value_e18 + deposit_value_e18 − debt_value_e18
- `ltv_bps`      = debt_value / deposit_value * 10_000 (bps; 0 when deposit_value=0)
- `hf_bps`       ≈ (deposit_value *liq_threshold_bps / 10_000) / debt_value* 10_000
- `drawdown_e18` = running_peak(net) − net

---

## Aave Liquidation Model (M4)

- **Trigger:** on each tick, after accrual, if HF < 1.0 for a user/token pair.
- **Action:** repay a fraction of the outstanding debt units using deposits (fraction set by ReserveConfig.liq_fraction_bps, e.g., 5000 = 50%).
- **Effects:** scaled debt reduced by repay_units/index; deposits reduced by repay_units.
- **Visibility:** protocol view_market() includes `"last_events": ["liquidation u=… token=… repay_units=…"]`.
- **Caveats:** simplified (no bonuses/fees; single-asset collateral), deterministic per tick.

---

## Optimizer (grid sweeps; M4)

**Inputs:**

- `apps/cli/examples/sweep.yaml`

    ```yaml
    sweep:
      target_ltv_bps: [6000, 6500, 7000, 7500]
      band_bps: [150, 250, 400]
      initial_deposit_units: [5000, 10000]
    ```

- `apps/cli/examples/objectives.yaml`

    ```yaml
    lambda:
      risk: 1000000   # penalty on HF shortfall squared
      dd:   1         # penalty per e18 drawdown
      vol:  1         # penalty per e18 volatility
    ```

**Run:**

```bash
cargo run -p ank-cli --bin optimize
```

**Output:**

- `apps/cli/examples/opt_results.csv` with columns:

    ```
    target_ltv_bps,band_bps,deposit,terminal_net_e18,min_hf_bps,max_dd_e18,vol_e18,score
    ```

- Score combines terminal net with penalties:

    ```
    score = terminal_net
            − λ_risk * max(0, 10_000 − min_hf_bps)^2
            − λ_dd   * max_dd_e18
            − λ_vol  * vol_e18
    ```

---

## Developer Notes

**Breaking changes introduced in M4:**

- Engine planner signature:
  - was: `FnMut(EngineCtx) -> Vec<TxBundle>`
  - now: `FnMut(EngineCtx, &Protocols, &Portfolios) -> Vec<TxBundle>`
  so strategies can be wallet-aware (repay cap) and view protocol state.
- Two CLI binaries exist: ank-cli (runner) and optimize (sweeps).

**u128 & JSON:**

- `serde_json` can’t encode u128 natively. Actions accept strings for u128 fields, and views emit numeric strings. Keep using stringified quantities in JSON.

**Determinism:**

- The engine advances via discrete ticks (u64). All time-based logic keys off ticks.
- Oracle values are looked up as “latest at or before ts”, making replays repeatable.

**Testing:**

- Unit tests cover: Aave LTV gate, accrual monotonicity, drawdown/volatility math.
  Run:

    ```bash
    cargo test
    ```

---

## License

MIT

---

Let me know if you want this written back to your `README.md` file.---

## License

MIT

---
