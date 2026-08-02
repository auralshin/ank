//! The same position under Aave V3 and V4, side by side.
//!
//! Identical collateral, identical debt, identical base rate. The only
//! difference is the protocol model. This isolates what V4's mechanisms
//! actually change for a borrower and for the protocol.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v3_vs_v4
//! ```

use ank_accounting::TokenId;
use ank_examples::{heading, hf, pct_bps, rate_ray_per_tick, usd, Knob, Params, WAD};
use ank_protocol::{Action, Protocol};
use ank_protocol_aave_v3 as v3;
use ank_protocol_aave_v4 as v4;
use anyhow::Result;
use serde_json::json;

const ETH: u32 = 1;
const USDC: u32 = 2;
const ALT: u32 = 3;

const BORROWER: u64 = 1;
const LP: u64 = 99;

const TICKS_PER_YEAR: f64 = 365.0 * 24.0;

/// Everything a reader might want to vary.
fn knobs() -> Vec<Knob> {
    vec![
        Knob {
            name: "collateral-eth",
            default: "10",
            help: "ETH posted in cases 1 and 3",
        },
        Knob {
            name: "debt-usdc",
            default: "20000",
            help: "USDC borrowed in cases 1 and 2",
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
            name: "alt-collateral-usd",
            default: "100000",
            help: "volatile collateral value, case 2",
        },
        Knob {
            name: "alt-risk-bps",
            default: "20000",
            help: "volatile collateral risk, bps",
        },
        Knob {
            name: "base-apr",
            default: "5",
            help: "base borrow APR, percent",
        },
        Knob {
            name: "days",
            default: "365",
            help: "days of accrual in cases 1 and 2",
        },
        Knob {
            name: "distressed-debt",
            default: "24000",
            help: "USDC borrowed in case 3",
        },
        Knob {
            name: "crash-price",
            default: "2600",
            help: "ETH price in case 3",
        },
    ]
}

struct Setup {
    collateral_eth: u128,
    debt_usdc: u128,
    eth_price: u128,
    alt_price: u128,
    alt_collateral_usd: u128,
    alt_risk_bps: u32,
    base_apr: f64,
    ticks: u64,
    distressed_debt: u128,
    crash_price: u128,
}

impl Setup {
    fn from(p: &Params) -> Self {
        Self {
            collateral_eth: p.u128("collateral-eth"),
            debt_usdc: p.u128("debt-usdc"),
            eth_price: p.u128("eth-price").max(1),
            alt_price: p.u128("alt-price").max(1),
            alt_collateral_usd: p.u128("alt-collateral-usd"),
            alt_risk_bps: p.u32("alt-risk-bps"),
            base_apr: p.f64("base-apr"),
            ticks: p.u64("days") * 24,
            distressed_debt: p.u128("distressed-debt"),
            crash_price: p.u128("crash-price"),
        }
    }

    /// Volatile-token amount, in e18, worth `alt_collateral_usd`.
    fn alt_units(&self) -> u128 {
        self.alt_collateral_usd * WAD / self.alt_price
    }
}

fn build_v3(s: &Setup) -> Result<v3::AaveV3> {
    let rate = rate_ray_per_tick(s.base_apr, TICKS_PER_YEAR);
    let cfg = |price_e18: u128| v3::ReserveConfig {
        ltv_bps: 8_000,
        liq_threshold_bps: 8_500,
        price_e18,
        variable_rate_ray_per_tick: rate,
        liq_fraction_bps: 5_000,
        liq_close_factor_bps: 5_000,
        liq_bonus_bps: 500,
        protocol_fee_bps: 0,
    };
    let mut p = v3::AaveV3::with_token(TokenId(ETH), cfg(s.eth_price * WAD), 0);
    p.add_token(TokenId(USDC), cfg(WAD), 0);
    p.add_token(TokenId(ALT), cfg(s.alt_price * WAD), 0);
    Ok(p)
}

fn build_v4(s: &Setup, collateral_risk_bps: u32) -> Result<v4::AaveV4> {
    let rate = rate_ray_per_tick(s.base_apr, TICKS_PER_YEAR);
    let mut p = v4::AaveV4::new();
    for (tok, price, risk) in [
        (ETH, s.eth_price * WAD, 0),
        (USDC, WAD, 0),
        (ALT, s.alt_price * WAD, collateral_risk_bps),
    ] {
        p.add_hub_asset(
            TokenId(tok),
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
            TokenId(tok),
            v4::SpokeReserveConfig {
                ltv_bps: 8_000,
                liq_threshold_bps: 8_500,
                credit_line_e18: u128::MAX / 4,
            },
        )?;
    }
    p.supply(
        "main",
        LP,
        TokenId(USDC),
        s.debt_usdc.max(s.distressed_debt).saturating_mul(1_000) * WAD,
    )?;
    Ok(p)
}

/// Read a v3 view field, which crosses the boundary as a decimal string.
fn v3_field(v: &serde_json::Value, key: &str) -> u128 {
    v.get(key)
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

fn main() -> Result<()> {
    let params = Params::parse("aave_v3_vs_v4", knobs());
    let s = Setup::from(&params);
    params.report();

    let days = params.u64("days");
    heading(&format!("Case 1 — pristine collateral (ETH), {days} days"));
    println!("Where V4 should look almost exactly like V3.\n");

    let mut a = build_v3(&s)?;
    a.execute(
        0,
        BORROWER,
        Action::Custom(
            json!({"kind":"deposit","token":ETH,"amount":(s.collateral_eth*WAD).to_string()}),
        ),
    )?;
    a.execute(
        0,
        BORROWER,
        Action::Custom(
            json!({"kind":"borrow","token":USDC,"amount":(s.debt_usdc*WAD).to_string()}),
        ),
    )?;

    let mut b = build_v4(&s, 0)?;
    b.supply("main", BORROWER, TokenId(ETH), s.collateral_eth * WAD)?;
    b.borrow("main", BORROWER, TokenId(USDC), s.debt_usdc * WAD)?;

    for t in 1..=s.ticks {
        a.on_tick(t)?;
        b.on_tick(t)?;
    }

    let av = a.view_user(BORROWER);
    let v3_debt = v3_field(&av, "debt_value_e18");
    let v4_debt = b.debt_value_e18("main", BORROWER);
    println!(
        "{:>6}  {:>16}  {:>12}",
        "model", "debt at horizon", "effective"
    );
    for (name, d) in [("V3", v3_debt), ("V4", v4_debt)] {
        println!(
            "{name:>6}  {:>16}  {:>11.2}%",
            usd(d),
            (d as f64 / (s.debt_usdc * WAD) as f64 - 1.0) * 100.0
        );
    }
    println!("\nWith zero collateral risk V4's premium stream is zero, so the two");
    println!("models agree. That is the control case — any divergence here would");
    println!("mean the base accrual differs, not the mechanism.");

    heading("Case 2 — the same loan against a volatile asset");
    println!(
        "{} of a {:.0}%-risk token instead of ETH. V3 cannot express this.\n",
        usd(s.alt_collateral_usd * WAD),
        f64::from(s.alt_risk_bps) / 100.0
    );

    let mut a = build_v3(&s)?;
    a.execute(
        0,
        BORROWER,
        Action::Custom(json!({"kind":"deposit","token":ALT,"amount":s.alt_units().to_string()})),
    )?;
    a.execute(
        0,
        BORROWER,
        Action::Custom(
            json!({"kind":"borrow","token":USDC,"amount":(s.debt_usdc*WAD).to_string()}),
        ),
    )?;

    let mut b = build_v4(&s, s.alt_risk_bps)?;
    b.supply("main", BORROWER, TokenId(ALT), s.alt_units())?;
    b.borrow("main", BORROWER, TokenId(USDC), s.debt_usdc * WAD)?;

    for t in 1..=s.ticks {
        a.on_tick(t)?;
        b.on_tick(t)?;
    }

    let av = a.view_user(BORROWER);
    let v3_debt = v3_field(&av, "debt_value_e18");
    let v4_debt = b.debt_value_e18("main", BORROWER);
    let bv = b.view_user(BORROWER);
    println!(
        "{:>6}  {:>16}  {:>12}  {:>10}",
        "model", "debt at horizon", "effective", "premium"
    );
    println!(
        "{:>6}  {:>16}  {:>11.2}%  {:>10}",
        "V3",
        usd(v3_debt),
        (v3_debt as f64 / (s.debt_usdc * WAD) as f64 - 1.0) * 100.0,
        "n/a"
    );
    println!(
        "{:>6}  {:>16}  {:>11.2}%  {:>10}",
        "V4",
        usd(v4_debt),
        (v4_debt as f64 / (s.debt_usdc * WAD) as f64 - 1.0) * 100.0,
        pct_bps(bv["spokes"]["main"]["risk_premium_bps"].as_u64().unwrap() as u32),
    );
    println!(
        "\nExtra interest V4 charges for the same loan: {}",
        usd(v4_debt.saturating_sub(v3_debt))
    );
    println!("Under V3 both borrowers subsidise each other through one shared rate.");
    println!("Under V4 the volatile borrower pays for the risk they bring.");

    heading("Case 3 — liquidating the same distressed position");

    // Collateral falls until the position is liquidatable in both models.
    let crash = s.crash_price;

    let mut a = build_v3(&s)?;
    a.execute(
        0,
        BORROWER,
        Action::Custom(
            json!({"kind":"deposit","token":ETH,"amount":(s.collateral_eth*WAD).to_string()}),
        ),
    )?;
    a.execute(
        0,
        BORROWER,
        Action::Custom(
            json!({"kind":"borrow","token":USDC,"amount":(s.distressed_debt*WAD).to_string()}),
        ),
    )?;
    a.execute(
        0,
        BORROWER,
        Action::Custom(json!({"kind":"set_price","token":ETH,"price_e18":(crash*WAD).to_string()})),
    )?;

    let mut b = build_v4(&s, 0)?;
    b.supply("main", BORROWER, TokenId(ETH), s.collateral_eth * WAD)?;
    b.borrow("main", BORROWER, TokenId(USDC), s.distressed_debt * WAD)?;
    b.set_price(TokenId(ETH), crash * WAD)?;

    let av = a.view_user(BORROWER);
    println!(
        "{:>6}  {:>9}  {:>28}",
        "model", "HF", "how much gets repaid"
    );
    println!(
        "{:>6}  {:>9}  {:>28}",
        "V3",
        hf(v3_field(&av, "hf_bps") as u64),
        "a fixed 50% close factor"
    );
    println!(
        "{:>6}  {:>9}  {:>28}",
        "V4",
        hf(b.health_factor_bps("main", BORROWER)),
        "enough to reach target HF"
    );
    println!("\nV3 repays a fixed fraction regardless of how far underwater the");
    println!("position is. V4 sizes the repayment to restore a target health");
    println!("factor, and widens the bonus as health falls — so a mildly unhealthy");
    println!("position is touched lightly and a badly unhealthy one is cleared.");
    println!();
    println!("Both share a limit worth knowing: seizing collateral at a bonus stops");
    println!("improving health once collateral/debt drops below 1 + bonus. See the");
    println!("aave_v4_liquidation_frontier example for where that lands.");

    Ok(())
}
