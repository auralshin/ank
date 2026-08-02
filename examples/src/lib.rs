//! Runnable examples for modelling strategies against the ank protocol models.
//!
//! Each example under `examples/` is self-contained and prints a table you can
//! read without a debugger. Run one with:
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v3_supply_borrow
//! ```
//!
//! Each example takes parameters, so a scenario can be varied without editing
//! the source. Pass `-- --help` to list what a given example understands:
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v4_liquidation_frontier -- --help
//! cargo run -p ank-examples --example aave_v4_liquidation_frontier -- --debt-usdc=40000
//! ```
//!
//! Shared helpers live here so the examples themselves stay about the strategy
//! rather than about formatting.

pub mod params;

pub use params::{Knob, Params};

/// 1e18 fixed-point scale.
pub const WAD: u128 = 1_000_000_000_000_000_000;
/// 1e27 fixed-point scale.
pub const RAY: u128 = 1_000_000_000_000_000_000_000_000_000;

/// Render a WAD amount as a human decimal with `dp` places.
pub fn wad(x: u128, dp: usize) -> String {
    let whole = x / WAD;
    let frac = x % WAD;
    if dp == 0 {
        return whole.to_string();
    }
    let scale = 10u128.pow(dp as u32);
    format!("{whole}.{:0width$}", frac * scale / WAD, width = dp)
}

/// Render a USD value held in WAD.
pub fn usd(x: u128) -> String {
    format!("${}", wad(x, 2))
}

/// Render a bps health factor, collapsing the no-debt sentinel.
pub fn hf(bps: u64) -> String {
    if bps == u64::MAX {
        "inf".to_string()
    } else {
        format!("{:.3}", bps as f64 / 10_000.0)
    }
}

/// Render basis points as a percentage.
pub fn pct_bps(bps: u32) -> String {
    format!("{:.2}%", bps as f64 / 100.0)
}

/// Per-tick rate as a RAY **fraction**, from an annual percentage.
///
/// Both Aave models take the growth added per tick, not `1 + growth`. Passing
/// `RAY + x` instead of `x` compounds ~100% per tick and blows the position up.
pub fn rate_ray_per_tick(apr_pct: f64, ticks_per_year: f64) -> u128 {
    let per_tick = apr_pct / 100.0 / ticks_per_year;
    (per_tick * RAY as f64) as u128
}

/// Print a section heading.
pub fn heading(title: &str) {
    println!("\n{title}");
    println!("{}", "-".repeat(title.len()));
}
