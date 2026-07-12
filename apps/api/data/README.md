# Seed dataset

**This data is synthetic. It is not real market history and must not be used
to draw conclusions about actual asset prices or pool activity.**

It exists so that a fresh clone can build, test, and serve requests without
first sourcing external data. The numbers are drawn from a seeded geometric
Brownian motion with plausible-looking starting levels and volatilities.

## Contents

| Path | Rows | Description |
| --- | --- | --- |
| `prices/{eth,btc,uni,aave,steth}_consolidated.csv` | 720 each | Hourly OHLCV, `timestamp,open,high,low,close,volume` |
| `uniswap_events/sample_events.csv` | 1799 | Uniswap V3 `Swap`/`Mint`/`Burn` events |

Coverage is **2024-01-01T00:00:00Z through 2024-01-31T00:00:00Z**, hourly
(`START_TS = 1704067200`, 720 steps of 3600s).

Timestamps are UNIX seconds. `MockPriceAPI` also accepts milliseconds and
normalises them.

## Using real data instead

Point the loader at another directory rather than editing these files:

```rust
let api = MockPriceAPI::with_dir("/path/to/your/data");
```

The directory must contain `prices/<asset>_consolidated.csv` with the same
header. Anything outside `apps/api/data/` is gitignored by default, so a real
dataset dropped elsewhere in the tree will not be committed by accident.
