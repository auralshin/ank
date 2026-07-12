//! Backtesting engine and HTTP surface for `ank`.
//!
//! The binary in `main.rs` is a thin wrapper around this library. Everything
//! needed to run a backtest in-process is public here, so callers can embed the
//! engine without going through HTTP:
//!
//! ```no_run
//! use ank_api::{aave_backtest::run_backtest, types::BacktestRequest};
//!
//! # fn load() -> BacktestRequest { unimplemented!() }
//! let req: BacktestRequest = load();
//! let out = run_backtest(req)?;
//! println!("{} snapshots", out.snapshots.len());
//! # Ok::<(), anyhow::Error>(())
//! ```

pub mod aave_backtest;
pub mod aave_strategy;
pub mod aave_utils;
pub mod mock_events;
pub mod mock_price_api;
pub mod mock_subgraph;
pub mod prices;
pub mod registry;
pub mod types;
pub mod uniswap_backtest;
pub mod uniswap_strategy;
