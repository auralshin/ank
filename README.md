# ank — deterministic DeFi sim/backtesting engine (skeleton)

This is a clean-room scaffold for a modular, deterministic DeFi simulation engine.

## Layout (workspace)

- core/
  - engine/      — Orchestrates ticks, executes bundles, tracks metrics
  - protocol/    — Protocol trait + core types (Action/Event/Outcome)
  - exec/        — Tx/TxBundle + router helpers
  - oracle/      — Oracle trait + SimpleOracle
  - accounting/  — Tokens, Amounts, Balances, Deltas, Ledger helpers
  - risk/        — RiskSnapshot + stubbed calc_risk
  - replay/      — ChainEvent + EventIngestor stub
  - math/        — Fixed-point helpers (stubs)
- protocols/
  - aave-v3/     — Minimal Protocol impl stub
  - uniswap-v4/  — Minimal Protocol impl stub
- strategy/
  - sdk/         — Strategy trait + ctx (optional for external projects)
  - examples/    — Example strategies (stub)
- apps/
  - cli/         — `ank-cli` to run a basic sim with YAML config

## Quick start

```bash
cargo build
cargo run -p ank-cli -- --config apps/cli/examples/sim.yaml
```
