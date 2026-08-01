//! How likely is bad debt, not just how bad could it be.
//!
//! `aave_v4_liquidation_frontier` and `aave_v4_liquidation_economics` answer
//! deterministic questions: at *this* price, does liquidation work. A risk owner
//! has to answer a distributional one — over the next quarter, what is the
//! probability this position ends up unrecoverable, and how large is the
//! deficit in the worst 1% of outcomes.
//!
//! This simulates ETH paths, walks the position along each, liquidates when it
//! becomes eligible, and reports the distribution of outcomes.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v4_stress_monte_carlo --release
//! ```

use ank_accounting::TokenId;
use ank_data::{CsvPriceSource, PriceSource, TimeRange};
use ank_examples::{heading, usd, WAD};
use ank_protocol_aave_v4 as v4;
use ank_stochastic::{
    dt_from_secs, fit_jump_diffusion, log_returns, Distribution, FitOptions, JumpDiffusion,
    JumpFit, PriceModel, Rng,
};
use anyhow::Result;

const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const LP: u64 = 99;
const BORROWER: u64 = 1;
const LIQUIDATOR: u64 = 9;

const SPOT0: f64 = 3_000.0;
const COLLATERAL_ETH: u128 = 10;
const DEBT_USDC: u128 = 18_000;

const HORIZON_DAYS: usize = 90;
const PATHS: usize = 4_000;

/// Outcome of walking one price path.
struct Outcome {
    liquidated: bool,
    /// Debt the remaining collateral can no longer cover, in USD.
    deficit_usd: f64,
}

fn market(spot: f64) -> Result<v4::AaveV4> {
    let mut p = v4::AaveV4::new();
    for (tok, price) in [(ETH, (spot * WAD as f64) as u128), (USDC, WAD)] {
        p.add_hub_asset(
            tok,
            v4::HubAssetConfig {
                price_e18: price,
                base_rate_ray_per_tick: 0,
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
                liq_threshold_bps: 8_500,
                credit_line_e18: u128::MAX / 4,
            },
        )?;
    }
    p.supply("main", LP, USDC, 100_000_000 * WAD)?;
    p.supply("main", BORROWER, ETH, COLLATERAL_ETH * WAD)?;
    p.borrow("main", BORROWER, USDC, DEBT_USDC * WAD)?;
    Ok(p)
}

/// Walk one path, liquidating only on every `check_every`-th step.
///
/// The interval is the variable that matters. A liquidator watching every step
/// keeps a position solvent almost regardless of volatility; bad debt needs the
/// price to travel past the recoverable band *between* two opportunities.
fn walk(path: &[f64], check_every: usize) -> Result<Outcome> {
    let mut p = market(path[0])?;
    let mut liquidated = false;

    for (i, &price) in path[1..].iter().enumerate() {
        p.set_price(ETH, (price * WAD as f64) as u128)?;
        if (i + 1) % check_every != 0 {
            continue;
        }
        while p.health_factor_bps("main", BORROWER) < 10_000 {
            match p.liquidate("main", LIQUIDATOR, BORROWER, USDC, ETH, u128::MAX) {
                Ok(_) => liquidated = true,
                Err(_) => break, // nothing left to seize
            }
        }
    }

    let coll = p.collateral_value_e18("main", BORROWER) as f64 / WAD as f64;
    let debt = p.debt_value_e18("main", BORROWER) as f64 / WAD as f64;
    Ok(Outcome {
        liquidated,
        deficit_usd: (debt - coll).max(0.0),
    })
}

fn simulate(model: &dyn PriceModel, label: &str, check_every: usize) -> Result<()> {
    let dt = dt_from_secs(24 * 3_600);
    let mut liquidations = 0usize;
    let mut deficits = Vec::with_capacity(PATHS);

    for i in 0..PATHS {
        let mut rng = Rng::new(0xA4E5 + i as u64);
        let path = model.path(SPOT0, HORIZON_DAYS, dt, &mut rng);
        let out = walk(&path, check_every)?;
        if out.liquidated {
            liquidations += 1;
        }
        deficits.push(out.deficit_usd);
    }

    let d = Distribution::new(deficits)?;
    let p_liq = liquidations as f64 / PATHS as f64;
    let p_bad = 1.0 - d.probability_below(0.000_001);

    println!(
        "{label:>20}  {check_every:>7}d  {:>7.1}%  {:>10.2}%  {:>13}  {:>13}",
        p_liq * 100.0,
        p_bad * 100.0,
        usd((d.percentile(99.0)? * WAD as f64) as u128),
        usd((d.max() * WAD as f64) as u128),
    );
    Ok(())
}

/// Fit the process to an actual price history instead of asserting parameters.
fn calibrate() -> Result<JumpFit> {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../apps/api/data");
    let series = CsvPriceSource::new(root).series("ETH", TimeRange::all())?;

    let closes: Vec<f64> = series.bars().iter().map(|b| b.close).collect();
    // The seed dataset is hourly; dt must match the sampling interval or the
    // annualised parameters come out scaled wrong.
    let dt = dt_from_secs(3_600);
    fit_jump_diffusion(&log_returns(&closes)?, dt, FitOptions::default())
}

fn report(fit: &JumpFit) {
    heading("Calibration — measured, not assumed");
    let m = &fit.model;
    println!(
        "source          {} hourly closes from apps/api/data",
        fit.sample.n + 1
    );
    println!("diffusion vol   {:.1}% annualised", m.gbm.sigma * 100.0);
    println!(
        "drift           {:+.1}% annualised, standard error {:.0}%",
        m.gbm.mu * 100.0,
        fit.mu_std_error() * 100.0
    );
    if !fit.drift_is_identifiable() {
        println!("                -> under two standard errors, so treated as zero below");
    }
    println!(
        "jumps           {:.1}/yr, mean {:+.1}%, sd {:.1}%  ({} detected)",
        m.intensity,
        m.jump_mean * 100.0,
        m.jump_vol * 100.0,
        fit.jumps_detected
    );
    println!(
        "total vol       {:.1}% annualised (diffusion + jumps)",
        fit.implied.annual_vol * 100.0
    );
    println!();
    println!("fit quality");
    println!(
        "  sd            sample {:.5}  implied {:.5}  ({:.1}% error)",
        fit.sample.sd,
        fit.implied.sd,
        fit.sd_error() * 100.0
    );
    println!(
        "  excess kurt   sample {:+.3}  implied {:+.3}  ({:.0}% of the tail captured)",
        fit.sample.excess_kurtosis,
        fit.implied.excess_kurtosis,
        fit.kurtosis_captured * 100.0
    );
    println!();
    println!("This dataset is SYNTHETIC, so these are the parameters of the");
    println!("generator, not of the market. Point ANK_DATA_DIR at a real series");
    println!("(scripts/fetch_prices.py) and nothing below changes but the numbers.");
}

fn main() -> Result<()> {
    let fit = calibrate()?;
    report(&fit);

    heading("10 ETH collateral, $18,000 debt, 90 days, 4,000 paths");
    println!("Starting HF is 1.42. Liquidatable at ETH $2,118; unrecoverable");
    println!("below $1,980 — a 6.5% window between the two.\n");

    println!(
        "{:>20}  {:>8}  {:>8}  {:>11}  {:>13}  {:>13}",
        "process", "checked", "P(liq)", "P(bad debt)", "deficit p99", "worst deficit"
    );

    // Drift over a short window is mostly noise, and a spurious one dominates
    // a 90-day simulation, so risk runs use zero. Volatility and jumps are
    // taken from the fit; only the direction is neutralised.
    let mut fitted = fit.model;
    if !fit.drift_is_identifiable() {
        fitted.gbm = ank_stochastic::Gbm::new(0.0, fitted.gbm.sigma)?;
    }
    let stressed = JumpDiffusion::new(
        ank_stochastic::Gbm::new(fitted.gbm.mu, fitted.gbm.sigma * 1.5)?,
        (fitted.intensity * 3.0).max(6.0),
        -0.10,
        0.15,
    )?;

    for every in [1usize, 3, 7] {
        simulate(&fitted, "fitted (drift 0)", every)?;
        simulate(&stressed, "stressed (assumed)", every)?;
    }

    heading("What this says");
    println!("With a liquidator checking every step, bad debt barely forms at any");
    println!("volatility — the mechanism works. Risk is not really a function of");
    println!("volatility alone; it is a function of how far price can travel");
    println!("between liquidation opportunities.");
    println!();
    println!("That reframes the parameter question. Widening the gap between the");
    println!("liquidation threshold and the point of no return buys nothing if");
    println!("liquidators are prompt, and buys a lot if they are not. Which of");
    println!("those you are in is an execution property, not a protocol one.");
    println!();
    println!("Jumps show up in severity, not frequency. At a 7-day interval");
    println!("both processes breach at roughly the same rate, but the jump");
    println!("worst case is several times larger: a gap crosses the window in");
    println!("one move, so the position is already far past recoverable by the");
    println!("time anyone can act. Frequency is set by the check interval;");
    println!("severity is set by how the move arrives.");
    println!();
    println!("That is the number a fatter-Gaussian model cannot produce, and it");
    println!("is the one that sizes a reserve fund.");

    heading("Caveats");
    println!("Liquidators here are free and always willing within their check");
    println!("interval — the economics example shows when that fails. Interest");
    println!("accrual is off, so debt is static. Both make these numbers");
    println!("optimistic; treat them as a lower bound on risk.");

    Ok(())
}
