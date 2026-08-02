//! Aave V3: supply collateral, borrow against it, watch interest accrue.
//!
//! The smallest useful thing you can model. Start here.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v3_supply_borrow
//! ```

use ank_accounting::TokenId;
use ank_examples::{heading, hf, rate_ray_per_tick, usd, Knob, Params, WAD};
use ank_protocol::{Action, Protocol};
use ank_protocol_aave_v3 as aave;
use anyhow::Result;
use serde_json::json;

const ETH: u32 = 1;
const ALICE: u64 = 1;

/// Hourly ticks.
const TICKS_PER_YEAR: f64 = 365.0 * 24.0;

/// Everything a reader might want to vary.
fn knobs() -> Vec<Knob> {
    vec![
        Knob {
            name: "supply-eth",
            default: "10",
            help: "ETH supplied as collateral",
        },
        Knob {
            name: "borrow-eth",
            default: "4",
            help: "ETH borrowed against it",
        },
        Knob {
            name: "price",
            default: "3000",
            help: "ETH price in USD",
        },
        Knob {
            name: "ltv-bps",
            default: "8000",
            help: "loan-to-value, bps",
        },
        Knob {
            name: "liq-threshold-bps",
            default: "8250",
            help: "liquidation threshold, bps",
        },
        Knob {
            name: "borrow-apr",
            default: "5",
            help: "variable borrow APR, percent",
        },
        Knob {
            name: "days",
            default: "30",
            help: "days of accrual simulated",
        },
        Knob {
            name: "sample-days",
            default: "5",
            help: "days between printed rows",
        },
        Knob {
            name: "extra-borrow-eth",
            default: "5",
            help: "second borrow, to test the LTV gate",
        },
        Knob {
            name: "crash-price",
            default: "1800",
            help: "ETH price after the crash",
        },
    ]
}

fn main() -> Result<()> {
    let params = Params::parse("aave_v3_supply_borrow", knobs());
    params.report();

    let supply = params.u128("supply-eth");
    let borrow = params.u128("borrow-eth");
    let price = params.u128("price");
    let ltv_bps = params.u32("ltv-bps") as u16;
    let apr = params.f64("borrow-apr");
    let crash = params.u128("crash-price");

    let mut pool = aave::AaveV3::with_token(
        TokenId(ETH),
        aave::ReserveConfig {
            ltv_bps,
            liq_threshold_bps: params.u32("liq-threshold-bps") as u16,
            price_e18: price * WAD,
            variable_rate_ray_per_tick: rate_ray_per_tick(apr, TICKS_PER_YEAR),
            liq_fraction_bps: 5_000,
            liq_close_factor_bps: 5_000,
            liq_bonus_bps: 500,
            protocol_fee_bps: 0,
        },
        0,
    );

    heading(&format!(
        "Aave V3 — supply {supply} ETH, borrow {borrow} ETH at {apr:.1}% APR"
    ));

    pool.execute(
        0,
        ALICE,
        Action::Custom(json!({"kind":"deposit","token":ETH,"amount":(supply * WAD).to_string()})),
    )?;
    pool.execute(
        0,
        ALICE,
        Action::Custom(json!({"kind":"borrow","token":ETH,"amount":(borrow * WAD).to_string()})),
    )?;

    println!(
        "{:>6}  {:>16}  {:>16}  {:>8}",
        "tick", "collateral", "debt", "HF"
    );
    let horizon = 24 * params.u64("days");
    let sample = (24 * params.u64("sample-days")).max(1);
    for tick in 0..=horizon {
        if tick > 0 {
            pool.on_tick(tick)?;
        }
        if tick % sample == 0 {
            let v = pool.view_user(ALICE);
            println!(
                "{tick:>6}  {:>16}  {:>16}  {:>8}",
                usd(read(&v, "dep_value_e18")),
                usd(read(&v, "debt_value_e18")),
                hf(read(&v, "hf_bps") as u64),
            );
        }
    }

    // Borrowing is capped by LTV.
    let extra = params.u128("extra-borrow-eth");
    let power = supply * u128::from(ltv_bps) / 10_000;
    heading("The LTV gate");
    println!(
        "{supply} ETH at {:.0}% is {power} ETH of borrowing power, {borrow} already drawn.",
        f64::from(ltv_bps) / 100.0
    );
    match pool.execute(
        0,
        ALICE,
        Action::Custom(json!({"kind":"borrow","token":ETH,"amount":(extra * WAD).to_string()})),
    ) {
        Ok(_) => println!("borrowing {extra} more ETH allowed — still inside the gate"),
        Err(e) => println!("borrowing {extra} more ETH refused: {e}"),
    }

    // A price move pushes the position toward liquidation.
    let move_pct = (crash as f64 - price as f64) / price as f64 * 100.0;
    heading(&format!("ETH ${price} -> ${crash} ({move_pct:+.0}% move)"));
    let v = pool.view_user(ALICE);
    println!("before: HF {}", hf(read(&v, "hf_bps") as u64));
    pool.execute(
        0,
        ALICE,
        Action::Custom(
            json!({"kind":"set_price","token":ETH,"price_e18":(crash * WAD).to_string()}),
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
