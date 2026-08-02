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
use ank_examples::{heading, usd, Knob, Params, WAD};
use ank_protocol_aave_v4 as v4;
use anyhow::{bail, Result};

const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const LP: u64 = 99;
const BORROWER: u64 = 1;
const LIQUIDATOR: u64 = 9;

/// Everything a reader might want to vary.
fn knobs() -> Vec<Knob> {
    vec![
        Knob {
            name: "collateral-eth",
            default: "10",
            help: "ETH posted as collateral",
        },
        Knob {
            name: "debt-usdc",
            default: "24000",
            help: "USDC borrowed against it",
        },
        Knob {
            name: "start-price",
            default: "3000",
            help: "ETH price the position opens at",
        },
        Knob {
            name: "ltv-bps",
            default: "8000",
            help: "loan-to-value, bps",
        },
        Knob {
            name: "liq-threshold-bps",
            default: "8500",
            help: "liquidation threshold, bps",
        },
        Knob {
            name: "max-bonus-bps",
            default: "11000",
            help: "max liquidation bonus, bps",
        },
        Knob {
            name: "sweep-from",
            default: "1800",
            help: "lowest ETH price swept",
        },
        Knob {
            name: "sweep-step",
            default: "50",
            help: "price step of the sweep",
        },
    ]
}

struct Scenario {
    collateral_eth: u128,
    debt_usdc: u128,
    start_price: u128,
    ltv_bps: u16,
    liq_threshold_bps: u16,
    max_bonus_bps: u32,
}

impl Scenario {
    fn from(p: &Params) -> Self {
        Self {
            collateral_eth: p.u128("collateral-eth"),
            debt_usdc: p.u128("debt-usdc"),
            start_price: p.u128("start-price"),
            ltv_bps: p.u32("ltv-bps") as u16,
            liq_threshold_bps: p.u32("liq-threshold-bps") as u16,
            max_bonus_bps: p.u32("max-bonus-bps"),
        }
    }

    /// Reject a combination the protocol would refuse before the sweep starts.
    ///
    /// The underlying errors are accurate but name neither the knob at fault nor
    /// the bound it crossed, which is unhelpful when tuning from the shell.
    fn check(&self) -> Result<()> {
        let max_borrow = self.collateral_eth * self.start_price * u128::from(self.ltv_bps) / 10_000;
        if self.debt_usdc > max_borrow {
            bail!(
                "--debt-usdc={} exceeds borrowing power at open: {} ETH x ${} x {:.0}% LTV = ${}.\n\
                 Raise --collateral-eth or --ltv-bps, or lower --debt-usdc.",
                self.debt_usdc,
                self.collateral_eth,
                self.start_price,
                f64::from(self.ltv_bps) / 100.0,
                max_borrow
            );
        }
        if self.liq_threshold_bps < self.ltv_bps {
            bail!(
                "--liq-threshold-bps={} is below --ltv-bps={}, so a position is liquidatable \
                 the moment it opens.",
                self.liq_threshold_bps,
                self.ltv_bps
            );
        }
        if self.max_bonus_bps < 10_000 {
            bail!(
                "--max-bonus-bps={} is below 10000; the factor encodes 100% plus the bonus, \
                 so 11000 means a 10% bonus.",
                self.max_bonus_bps
            );
        }
        Ok(())
    }
}

fn scenario_at(s: &Scenario, eth_price: u128) -> Result<v4::AaveV4> {
    let mut p = v4::AaveV4::new();
    for (tok, price) in [(ETH, s.start_price * WAD), (USDC, WAD)] {
        p.add_hub_asset(
            tok,
            v4::HubAssetConfig {
                price_e18: price,
                base_rate_ray_per_tick: 0, // isolate liquidation from accrual
                collateral_risk_bps: 0,
            },
        )?;
    }
    p.add_spoke(
        "main",
        v4::LiquidationConfig {
            max_liquidation_bonus_bps: s.max_bonus_bps,
            ..v4::LiquidationConfig::default()
        },
    );
    for tok in [ETH, USDC] {
        p.add_spoke_reserve(
            "main",
            tok,
            v4::SpokeReserveConfig {
                ltv_bps: s.ltv_bps,
                liq_threshold_bps: s.liq_threshold_bps,
                credit_line_e18: u128::MAX / 4,
            },
        )?;
    }
    p.supply("main", LP, USDC, s.debt_usdc.saturating_mul(1_000) * WAD)?;
    p.supply("main", BORROWER, ETH, s.collateral_eth * WAD)?;
    p.borrow("main", BORROWER, USDC, s.debt_usdc * WAD)?;
    p.set_price(ETH, eth_price * WAD)?;
    Ok(p)
}

fn main() -> Result<()> {
    let params = Params::parse("aave_v4_liquidation_frontier", knobs());
    let s = Scenario::from(&params);
    params.report();
    s.check()?;

    heading(&format!(
        "Position: {} ETH collateral, {} debt, {:.2}% liquidation threshold",
        s.collateral_eth,
        usd(s.debt_usdc * WAD),
        s.liq_threshold_bps as f64 / 100.0
    ));
    println!("Sweeping the ETH price down and liquidating once at each level.\n");

    println!(
        "{:>6}  {:>7}  {:>9}  {:>6}  {:>8}  {:>8}  outcome",
        "price", "HF", "coverage", "bonus", "HF after", "deficit"
    );

    let mut frontier: Option<u128> = None;

    let from = params.u128("sweep-from").min(s.start_price);
    let step = params.u128("sweep-step").max(1) as usize;
    for price in (from..=s.start_price).rev().step_by(step) {
        let mut p = scenario_at(&s, price)?;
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
    let bonus_pct = (s.max_bonus_bps as f64 - 10_000.0) / 100.0;
    let coverage_limit = s.max_bonus_bps as f64 / 10_000.0;
    println!("Liquidation stops helping once collateral/debt drops below 1 + bonus.");
    println!("With a {bonus_pct:.2}% max bonus that is a coverage ratio of {coverage_limit:.4}x.");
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
    let starts_at = 10_000.0 / s.liq_threshold_bps as f64;
    println!(
        "  liquidation starts at   collateral/debt = 1 / {:.4}    = {starts_at:.4}x",
        s.liq_threshold_bps as f64 / 10_000.0
    );
    println!(
        "  liquidation stops working at             1 + {:.4}    = {coverage_limit:.4}x",
        bonus_pct / 100.0
    );
    println!(
        "  usable window                                        = {:.4}x",
        starts_at - coverage_limit
    );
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
