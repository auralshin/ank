//! Aave V3: supply collateral, borrow against it, watch interest accrue.
//!
//! The smallest useful thing you can model. Start here.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v3_supply_borrow
//! ```

use ank_accounting::TokenId;
use ank_examples::{heading, hf, rate_ray_per_tick, usd, WAD};
use ank_protocol::{Action, Protocol};
use ank_protocol_aave_v3 as aave;
use anyhow::Result;
use serde_json::json;

const ETH: u32 = 1;
const ALICE: u64 = 1;

/// Hourly ticks.
const TICKS_PER_YEAR: f64 = 365.0 * 24.0;

fn main() -> Result<()> {
    // A single ETH reserve at $3,000, 80% LTV, 5% borrow APR.
    let mut pool = aave::AaveV3::with_token(
        TokenId(ETH),
        aave::ReserveConfig {
            ltv_bps: 8_000,
            liq_threshold_bps: 8_250,
            price_e18: 3_000 * WAD,
            variable_rate_ray_per_tick: rate_ray_per_tick(5.0, TICKS_PER_YEAR),
            liq_fraction_bps: 5_000,
            liq_close_factor_bps: 5_000,
            liq_bonus_bps: 500,
            protocol_fee_bps: 0,
        },
        0,
    );

    heading("Aave V3 — supply 10 ETH, borrow 4 ETH");

    pool.execute(
        0,
        ALICE,
        Action::Custom(json!({"kind":"deposit","token":ETH,"amount":(10u128 * WAD).to_string()})),
    )?;
    pool.execute(
        0,
        ALICE,
        Action::Custom(json!({"kind":"borrow","token":ETH,"amount":(4u128 * WAD).to_string()})),
    )?;

    println!(
        "{:>6}  {:>16}  {:>16}  {:>8}",
        "tick", "collateral", "debt", "HF"
    );
    for tick in 0..=(24 * 30) {
        if tick > 0 {
            pool.on_tick(tick)?;
        }
        if tick % (24 * 5) == 0 {
            let v = pool.view_user(ALICE);
            println!(
                "{tick:>6}  {:>16}  {:>16}  {:>8}",
                usd(read(&v, "dep_value_e18")),
                usd(read(&v, "debt_value_e18")),
                hf(read(&v, "hf_bps") as u64),
            );
        }
    }

    // Borrowing is capped by LTV: 10 ETH at 80% is 8 ETH of power, and 4 is
    // already drawn, so this must fail.
    heading("The LTV gate");
    match pool.execute(
        0,
        ALICE,
        Action::Custom(json!({"kind":"borrow","token":ETH,"amount":(5u128 * WAD).to_string()})),
    ) {
        Ok(_) => println!("unexpectedly allowed"),
        Err(e) => println!("borrowing 5 more ETH refused: {e}"),
    }

    // A price crash pushes the position toward liquidation.
    heading("A 40% price crash");
    let v = pool.view_user(ALICE);
    println!("before: HF {}", hf(read(&v, "hf_bps") as u64));
    pool.execute(
        0,
        ALICE,
        Action::Custom(
            json!({"kind":"set_price","token":ETH,"price_e18":(1_800u128 * WAD).to_string()}),
        ),
    )?;
    let v = pool.view_user(ALICE);
    println!(
        "after:  HF {}  (collateral {}, debt {})",
        hf(read(&v, "hf_bps") as u64),
        usd(read(&v, "dep_value_e18")),
        usd(read(&v, "debt_value_e18")),
    );
    println!("\nNote: debt is denominated in ETH here, so a pure ETH position");
    println!("is self-hedging — the HF barely moves. Borrow a different asset");
    println!("to see real liquidation risk.");

    Ok(())
}

/// Read a numeric field that may be a string or a JSON number.
fn read(v: &serde_json::Value, key: &str) -> u128 {
    v.get(key)
        .and_then(|x| {
            x.as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| x.as_u64().map(|n| n as u128))
        })
        .unwrap_or(0)
}
