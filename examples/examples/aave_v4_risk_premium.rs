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
use ank_examples::{heading, pct_bps, rate_ray_per_tick, usd, Knob, Params, WAD};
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

/// Everything a reader might want to vary.
fn knobs() -> Vec<Knob> {
    vec![
        Knob {
            name: "loan-usdc",
            default: "20000",
            help: "borrowed by each of the three",
        },
        Knob {
            name: "collateral-usd",
            default: "100000",
            help: "collateral value each posts",
        },
        Knob {
            name: "base-apr",
            default: "5",
            help: "base borrow APR, percent",
        },
        Knob {
            name: "alt-risk-bps",
            default: "20000",
            help: "collateral risk of the volatile asset, bps",
        },
        Knob {
            name: "eth-price",
            default: "3000",
            help: "ETH price in USD",
        },
        Knob {
            name: "alt-price",
            default: "10",
            help: "volatile token price in USD",
        },
        Knob {
            name: "days",
            default: "365",
            help: "days of accrual simulated",
        },
    ]
}

struct Setup {
    loan_usdc: u128,
    collateral_usd: u128,
    base_apr: f64,
    alt_risk_bps: u32,
    eth_price: u128,
    alt_price: u128,
    days: u64,
}

impl Setup {
    fn from(p: &Params) -> Self {
        Self {
            loan_usdc: p.u128("loan-usdc"),
            collateral_usd: p.u128("collateral-usd"),
            base_apr: p.f64("base-apr"),
            alt_risk_bps: p.u32("alt-risk-bps"),
            eth_price: p.u128("eth-price").max(1),
            alt_price: p.u128("alt-price").max(1),
            days: p.u64("days"),
        }
    }

    /// Token amount, in e18, worth `usd` at `price`.
    fn units_worth(usd: u128, price: u128) -> u128 {
        usd * WAD / price
    }
}

fn build(s: &Setup) -> Result<v4::AaveV4> {
    let mut p = v4::AaveV4::new();
    let rate = rate_ray_per_tick(s.base_apr, TICKS_PER_YEAR);

    // Collateral risk is what V4 adds: none for ETH, a premium for the
    // volatile token.
    for (tok, price, risk) in [
        (ETH, s.eth_price * WAD, 0),
        (USDC, WAD, 0),
        (ALT, s.alt_price * WAD, s.alt_risk_bps),
    ] {
        p.add_hub_asset(
            tok,
            v4::HubAssetConfig {
                price_e18: price,
                base_rate_ray_per_tick: rate,
                collateral_risk_bps: risk,
            },
        )?;
    }

    p.add_spoke("main", v4::LiquidationConfig::default());
    for tok in [ETH, USDC, ALT] {
        p.add_spoke_reserve(
            "main",
            tok,
            v4::SpokeReserveConfig {
                ltv_bps: 8_000,
                liq_threshold_bps: 8_500,
                credit_line_e18: u128::MAX / 4,
            },
        )?;
    }

    // Someone has to supply the USDC everyone borrows.
    p.supply("main", WHALE, USDC, s.loan_usdc.saturating_mul(1_000) * WAD)?;
    Ok(p)
}

fn main() -> Result<()> {
    let params = Params::parse("aave_v4_risk_premium", knobs());
    let s = Setup::from(&params);
    params.report();

    let mut p = build(&s)?;
    let loan = s.loan_usdc * WAD;

    heading(&format!(
        "Three borrowers, same {} loan, same {:.1}% base rate",
        usd(loan),
        s.base_apr
    ));

    // Clean: all ETH. Amounts are derived from value so the mix below is an
    // exact 50/50 by dollars rather than by token count.
    p.supply(
        "main",
        CLEAN,
        ETH,
        Setup::units_worth(s.collateral_usd, s.eth_price),
    )?;
    p.borrow("main", CLEAN, USDC, loan)?;

    // Risky: all of the volatile token.
    p.supply(
        "main",
        RISKY,
        ALT,
        Setup::units_worth(s.collateral_usd, s.alt_price),
    )?;
    p.borrow("main", RISKY, USDC, loan)?;

    // Mixed: half the value in each.
    let half = s.collateral_usd / 2;
    p.supply("main", MIXED, ETH, Setup::units_worth(half, s.eth_price))?;
    p.supply("main", MIXED, ALT, Setup::units_worth(half, s.alt_price))?;
    p.borrow("main", MIXED, USDC, loan)?;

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

    heading(&format!("{} days of accrual", s.days));
    for t in 1..=(s.days * 24) {
        p.on_tick(t)?;
    }

    println!(
        "{:>10}  {:>12}  {:>12}  {:>12}  {:>9}",
        "borrower", "principal", "premium", "total owed", "effective"
    );
    let mut effectives = Vec::new();
    for (name, u) in [
        ("clean ETH", CLEAN),
        ("volatile", RISKY),
        ("50/50 mix", MIXED),
    ] {
        let v = p.view_user(u);
        let base: u128 = amount(&v, u_key(u), "base_debt");
        let prem: u128 = amount(&v, u_key(u), "premium_debt");
        let total = base + prem;
        let effective = (total as f64 / loan as f64 - 1.0) * 100.0;
        effectives.push(effective);
        println!(
            "{name:>10}  {:>12}  {:>12}  {:>12}  {:>8.2}%",
            usd(base),
            usd(prem),
            usd(total),
            effective
        );
    }

    println!(
        "\nAll three borrowed the same amount at the same {:.1}% base rate.",
        s.base_apr
    );
    println!("The premium stream is what V4 charges for collateral quality:");
    if let (Some(clean), Some(risky)) = (effectives.first(), effectives.get(1)) {
        if *clean > 0.0 {
            println!(
                "{:.0}% risk turns {clean:.2}% into {risky:.2}% — {:.1}x the interest.",
                f64::from(s.alt_risk_bps) / 100.0,
                risky / clean
            );
        }
    }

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
