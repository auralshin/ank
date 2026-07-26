//! Where does liquidation stop protecting the protocol?
//!
//! A liquidator is paid a bonus, so clearing debt `R` removes `R·(1+b)` of
//! collateral. That improves the borrower's health factor only while collateral
//! covers debt by more than the bonus itself:
//!
//! ```text
//!   HF_after > HF_before
//!   ⟺ (C·thr − R(1+b)·thr) / (D − R) > C·thr / D
//!   ⟺ C/D > 1 + b
//! ```
//!
//! Below that ratio every liquidation makes the position *worse* and drains
//! collateral toward a deficit. The threshold is the liquidation bonus — not
//! the liquidation threshold, and not HF = 1.
//!
//! This sweeps a crash to locate the frontier numerically and check it against
//! the closed form.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v4_liquidation_frontier
//! ```

use ank_accounting::TokenId;
use ank_examples::{heading, usd, WAD};
use ank_protocol_aave_v4 as v4;
use anyhow::Result;

const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const LP: u64 = 99;
const BORROWER: u64 = 1;
const LIQUIDATOR: u64 = 9;

const LIQ_THRESHOLD_BPS: u128 = 8_500;
const COLLATERAL_ETH: u128 = 10;
const DEBT_USDC: u128 = 24_000;

fn scenario(eth_price: u128) -> Result<v4::AaveV4> {
    let mut p = v4::AaveV4::new();
    for (tok, price) in [(ETH, 3_000 * WAD), (USDC, WAD)] {
        p.add_hub_asset(
            tok,
            v4::HubAssetConfig {
                price_e18: price,
                base_rate_ray_per_tick: 0, // isolate liquidation from accrual
                collateral_risk_bps: 0,
            },
        )?;
    }
    p.add_spoke("main", v4::LiquidationConfig::default());
    for tok in [ETH, USDC] {
        p.add_spoke_reserve(
            "main",
            tok,
            v4::SpokeReserveConfig {
                ltv_bps: 8_000,
                liq_threshold_bps: LIQ_THRESHOLD_BPS as u16,
                credit_line_e18: 10_000_000 * WAD,
            },
        )?;
    }
    p.supply("main", LP, USDC, 5_000_000 * WAD)?;
    p.supply("main", BORROWER, ETH, COLLATERAL_ETH * WAD)?;
    p.borrow("main", BORROWER, USDC, DEBT_USDC * WAD)?;
    p.set_price(ETH, eth_price * WAD)?;
    Ok(p)
}

fn main() -> Result<()> {
    heading("Position: 10 ETH collateral, $24,000 debt, 85% liquidation threshold");
    println!("Sweeping the ETH price down and liquidating once at each level.\n");

    println!(
        "{:>6}  {:>7}  {:>9}  {:>6}  {:>8}  {:>8}  outcome",
        "price", "HF", "coverage", "bonus", "HF after", "deficit"
    );

    let mut frontier: Option<u128> = None;

    for price in (1_800..=3_000).rev().step_by(50) {
        let mut p = scenario(price)?;
        let hf_before = p.health_factor_bps("main", BORROWER);
        if hf_before >= 10_000 {
            continue;
        }

        let coll = p.collateral_value_e18("main", BORROWER);
        let debt = p.debt_value_e18("main", BORROWER);
        let coverage_bps = (coll.saturating_mul(10_000)) / debt.max(1);
        let bonus = p.liquidation_bonus_bps("main", hf_before) as u128;

        let (hf_after, outcome) =
            match p.liquidate("main", LIQUIDATOR, BORROWER, USDC, ETH, u128::MAX) {
                Ok(_) => {
                    let after = p.health_factor_bps("main", BORROWER);
                    let improved = after >= hf_before;
                    if !improved && frontier.is_none() {
                        frontier = Some(coverage_bps);
                    }
                    (
                        after,
                        if improved {
                            "recovers"
                        } else {
                            "DESTROYS VALUE"
                        },
                    )
                }
                Err(_) => (hf_before, "cannot liquidate"),
            };

        // Deficit: debt the remaining collateral can no longer cover.
        let coll_after = p.collateral_value_e18("main", BORROWER);
        let debt_after = p.debt_value_e18("main", BORROWER);
        let deficit = debt_after.saturating_sub(coll_after);

        println!(
            "{price:>6}  {:>7.4}  {:>8.4}x  {:>5.2}%  {:>8.4}  {:>8}  {outcome}",
            hf_before as f64 / 10_000.0,
            coverage_bps as f64 / 10_000.0,
            (bonus as f64 - 10_000.0) / 100.0,
            if hf_after == u64::MAX {
                f64::INFINITY
            } else {
                hf_after as f64 / 10_000.0
            },
            usd(deficit),
        );
    }

    heading("The frontier");
    println!("Liquidation stops helping once collateral/debt drops below 1 + bonus.");
    println!("With a 10% max bonus that is a coverage ratio of 1.1000x.");
    match frontier {
        Some(c) => println!(
            "Observed first value-destroying liquidation at coverage {:.4}x.",
            c as f64 / 10_000.0
        ),
        None => println!("No value-destroying liquidation observed in this range."),
    }

    heading("What a risk owner does with this");
    println!("The gap between the liquidation threshold and the point of no return");
    println!("is the real safety margin, and it is set by the bonus, not the LTV:");
    println!();
    println!("  liquidation starts at   collateral/debt = 1 / 0.85    = 1.1765x");
    println!("  liquidation stops working at             1 + 0.10    = 1.1000x");
    println!("  usable window                                        = 0.0765x");
    println!();
    println!("That window is how far the price may fall *between* the position");
    println!("becoming liquidatable and becoming unrecoverable. Widen it by");
    println!("lowering the liquidation threshold or the max bonus — but a smaller");
    println!("bonus also means fewer liquidators show up. That trade-off is the");
    println!("parameter decision, and this is the number to argue about.");

    println!("\nCaveat: this model applies one liquidation per price level, ignores");
    println!("gas and slippage on the seized collateral, and assumes a liquidator");
    println!("is always present. All three make the real window narrower.");

    Ok(())
}
