//! Aave V4: why collateral quality changes what you pay.
//!
//! Two borrowers take the same $20,000 loan at the same base rate. One posts
//! ETH, the other posts a volatile token. In V3 they pay the same. In V4 the
//! second one pays a premium proportional to their collateral risk.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v4_risk_premium
//! ```

use ank_accounting::TokenId;
use ank_examples::{heading, pct_bps, rate_ray_per_tick, usd, WAD};
use ank_protocol::Protocol;
use ank_protocol_aave_v4 as v4;
use anyhow::Result;

const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const ALT: TokenId = TokenId(3);

const WHALE: u64 = 99;
const CLEAN: u64 = 1;
const RISKY: u64 = 2;
const MIXED: u64 = 3;

const TICKS_PER_YEAR: f64 = 365.0 * 24.0;

fn build() -> Result<v4::AaveV4> {
    let mut p = v4::AaveV4::new();
    let rate = rate_ray_per_tick(5.0, TICKS_PER_YEAR);

    // Collateral risk is what V4 adds: 0 for ETH, 200% for the volatile token.
    p.add_hub_asset(
        ETH,
        v4::HubAssetConfig {
            price_e18: 3_000 * WAD,
            base_rate_ray_per_tick: rate,
            collateral_risk_bps: 0,
        },
    )?;
    p.add_hub_asset(
        USDC,
        v4::HubAssetConfig {
            price_e18: WAD,
            base_rate_ray_per_tick: rate,
            collateral_risk_bps: 0,
        },
    )?;
    p.add_hub_asset(
        ALT,
        v4::HubAssetConfig {
            price_e18: 10 * WAD,
            base_rate_ray_per_tick: rate,
            collateral_risk_bps: 20_000,
        },
    )?;

    p.add_spoke("main", v4::LiquidationConfig::default());
    for tok in [ETH, USDC, ALT] {
        p.add_spoke_reserve(
            "main",
            tok,
            v4::SpokeReserveConfig {
                ltv_bps: 8_000,
                liq_threshold_bps: 8_500,
                credit_line_e18: 10_000_000 * WAD,
            },
        )?;
    }

    // Someone has to supply the USDC everyone borrows.
    p.supply("main", WHALE, USDC, 5_000_000 * WAD)?;
    Ok(p)
}

fn main() -> Result<()> {
    let mut p = build()?;

    heading("Three borrowers, same $20,000 loan, same base rate");

    // Clean: $100k of ETH.
    p.supply("main", CLEAN, ETH, 34 * WAD)?;
    p.borrow("main", CLEAN, USDC, 20_000 * WAD)?;

    // Risky: $100k of the volatile token.
    p.supply("main", RISKY, ALT, 10_000 * WAD)?;
    p.borrow("main", RISKY, USDC, 20_000 * WAD)?;

    // Mixed: half and half.
    p.supply("main", MIXED, ETH, 17 * WAD)?;
    p.supply("main", MIXED, ALT, 5_000 * WAD)?;
    p.borrow("main", MIXED, USDC, 20_000 * WAD)?;

    for (name, u) in [
        ("clean ETH", CLEAN),
        ("volatile", RISKY),
        ("50/50 mix", MIXED),
    ] {
        let v = p.view_user(u);
        println!(
            "{name:>10}: risk premium {:>8}",
            pct_bps(v["spokes"]["main"]["risk_premium_bps"].as_u64().unwrap() as u32)
        );
    }
    println!("\nThe mix sits exactly between the two, weighted by dollar value —");
    println!("not by how many assets are posted.");

    heading("One year of accrual");
    for t in 1..=(365 * 24) {
        p.on_tick(t)?;
    }

    println!(
        "{:>10}  {:>12}  {:>12}  {:>12}  {:>9}",
        "borrower", "principal", "premium", "total owed", "effective"
    );
    for (name, u) in [
        ("clean ETH", CLEAN),
        ("volatile", RISKY),
        ("50/50 mix", MIXED),
    ] {
        let v = p.view_user(u);
        let base: u128 = amount(&v, u_key(u), "base_debt");
        let prem: u128 = amount(&v, u_key(u), "premium_debt");
        let total = base + prem;
        let effective = (total as f64 / (20_000.0 * WAD as f64) - 1.0) * 100.0;
        println!(
            "{name:>10}  {:>12}  {:>12}  {:>12}  {:>8.2}%",
            usd(base),
            usd(prem),
            usd(total),
            effective
        );
    }

    println!("\nAll three borrowed the same amount at the same 5% base rate.");
    println!("The premium stream is what V4 charges for collateral quality:");
    println!("200% risk means roughly triple the interest of pristine collateral.");

    heading("Spoke-level average");
    println!(
        "average risk premium across this spoke's borrowers: {}",
        pct_bps(p.spoke_risk_premium_bps("main"))
    );
    println!("(debt-weighted, so it reflects who actually borrows — not the asset list)");

    Ok(())
}

fn u_key(_u: u64) -> &'static str {
    "main"
}

/// Amounts cross the JSON boundary as decimal strings; e18 values overflow
/// JSON numbers.
fn amount(v: &serde_json::Value, spoke: &str, field: &str) -> u128 {
    v["spokes"][spoke][field]
        .get("2")
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}
