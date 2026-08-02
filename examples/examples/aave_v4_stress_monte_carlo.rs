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
use ank_examples::{heading, usd, Knob, Params, WAD};
use ank_protocol_aave_v4 as v4;
use ank_stochastic::{
    dt_from_secs, fit_jump_diffusion, log_returns, Distribution, FitOptions, JumpDiffusion,
    JumpFit, PriceModel, Rng,
};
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
            name: "spot",
            default: "3000",
            help: "ETH price at t=0",
        },
        Knob {
            name: "collateral-eth",
            default: "10",
            help: "ETH posted as collateral",
        },
        Knob {
            name: "debt-usdc",
            default: "18000",
            help: "USDC borrowed against it",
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
            name: "horizon-days",
            default: "90",
            help: "days simulated per path",
        },
        Knob {
            name: "paths",
            default: "4000",
            help: "paths per process",
        },
        Knob {
            name: "seed",
            default: "42213",
            help: "base RNG seed",
        },
        Knob {
            name: "check-days",
            default: "1,3,7",
            help: "liquidator check intervals, days",
        },
        Knob {
            name: "stress-vol-mult",
            default: "1.5",
            help: "stressed vol, x fitted",
        },
        Knob {
            name: "stress-jump-mult",
            default: "3",
            help: "stressed intensity, x fitted",
        },
        Knob {
            name: "stress-jump-min",
            default: "6",
            help: "stressed intensity floor, per yr",
        },
        Knob {
            name: "stress-jump-mean",
            default: "-0.10",
            help: "stressed mean jump, log return",
        },
        Knob {
            name: "stress-jump-vol",
            default: "0.15",
            help: "stressed jump sd, log return",
        },
    ]
}

/// Position and simulation settings for a run.
struct Setup {
    spot: f64,
    collateral_eth: u128,
    debt_usdc: u128,
    ltv_bps: u16,
    liq_threshold_bps: u16,
    horizon_days: usize,
    paths: usize,
    seed: u64,
}

impl Setup {
    fn from(p: &Params) -> Self {
        Self {
            spot: p.f64("spot"),
            collateral_eth: p.u128("collateral-eth"),
            debt_usdc: p.u128("debt-usdc"),
            ltv_bps: p.u32("ltv-bps") as u16,
            liq_threshold_bps: p.u32("liq-threshold-bps") as u16,
            horizon_days: p.usize_at_least("horizon-days", 1),
            paths: p.usize_at_least("paths", 1),
            seed: p.u64("seed"),
        }
    }

    /// Reject a position the protocol would refuse, naming the knob at fault.
    fn check(&self) -> Result<()> {
        let max_borrow =
            (self.collateral_eth as f64 * self.spot * f64::from(self.ltv_bps) / 10_000.0) as u128;
        if self.debt_usdc > max_borrow {
            bail!(
                "--debt-usdc={} exceeds borrowing power at open: {} ETH x ${:.0} x {:.0}% LTV = ${}.\n\
                 Raise --collateral-eth or --ltv-bps, or lower --debt-usdc.",
                self.debt_usdc, self.collateral_eth, self.spot,
                f64::from(self.ltv_bps) / 100.0, max_borrow
            );
        }
        if self.liq_threshold_bps < self.ltv_bps {
            bail!(
                "--liq-threshold-bps={} is below --ltv-bps={}, so the position opens liquidatable.",
                self.liq_threshold_bps,
                self.ltv_bps
            );
        }
        Ok(())
    }

    /// ETH price at which the position becomes liquidatable, and the price
    /// below which liquidation can no longer repair it.
    fn bands(&self, max_bonus_bps: u32) -> (f64, f64) {
        let debt = self.debt_usdc as f64;
        let coll = self.collateral_eth as f64;
        let liquidatable = debt / (coll * f64::from(self.liq_threshold_bps) / 10_000.0);
        let unrecoverable = debt * f64::from(max_bonus_bps) / 10_000.0 / coll;
        (liquidatable, unrecoverable)
    }
}

/// One row of the results table.
struct Row {
    stressed: bool,
    check_every: usize,
    p_liq: f64,
    worst: f64,
}

/// `a / b`, or zero when the denominator is.
fn ratio(a: f64, b: f64) -> f64 {
    if b == 0.0 {
        0.0
    } else {
        a / b
    }
}

/// Outcome of walking one price path.
struct Outcome {
    liquidated: bool,
    /// Debt the remaining collateral can no longer cover, in USD.
    deficit_usd: f64,
}

fn market(s: &Setup, spot: f64) -> Result<v4::AaveV4> {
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
                ltv_bps: s.ltv_bps,
                liq_threshold_bps: s.liq_threshold_bps,
                credit_line_e18: u128::MAX / 4,
            },
        )?;
    }
    p.supply("main", LP, USDC, 100_000_000 * WAD)?;
    p.supply("main", BORROWER, ETH, s.collateral_eth * WAD)?;
    p.borrow("main", BORROWER, USDC, s.debt_usdc * WAD)?;
    Ok(p)
}

/// Walk one path, liquidating only on every `check_every`-th step.
///
/// The interval is the variable that matters. A liquidator watching every step
/// keeps a position solvent almost regardless of volatility; bad debt needs the
/// price to travel past the recoverable band *between* two opportunities.
fn walk(s: &Setup, path: &[f64], check_every: usize) -> Result<Outcome> {
    let mut p = market(s, path[0])?;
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

fn simulate(
    s: &Setup,
    model: &dyn PriceModel,
    label: &str,
    stressed: bool,
    check_every: usize,
) -> Result<Row> {
    let dt = dt_from_secs(24 * 3_600);
    let mut liquidations = 0usize;
    let mut deficits = Vec::with_capacity(s.paths);

    for i in 0..s.paths {
        let mut rng = Rng::new(s.seed + i as u64);
        let path = model.path(s.spot, s.horizon_days, dt, &mut rng);
        let out = walk(s, &path, check_every)?;
        if out.liquidated {
            liquidations += 1;
        }
        deficits.push(out.deficit_usd);
    }

    let d = Distribution::new(deficits)?;
    let p_liq = liquidations as f64 / s.paths as f64;
    let p_bad = 1.0 - d.probability_below(0.000_001);

    println!(
        "{label:>20}  {check_every:>7}d  {:>7.1}%  {:>10.2}%  {:>13}  {:>13}",
        p_liq * 100.0,
        p_bad * 100.0,
        usd((d.percentile(99.0)? * WAD as f64) as u128),
        usd((d.max() * WAD as f64) as u128),
    );
    Ok(Row {
        stressed,
        check_every,
        p_liq,
        worst: d.max(),
    })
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
    let params = Params::parse("aave_v4_stress_monte_carlo", knobs());
    let s = Setup::from(&params);
    params.report();
    s.check()?;

    let fit = calibrate()?;
    report(&fit);

    heading(&format!(
        "{} ETH collateral, {} debt, {} days, {} paths",
        s.collateral_eth,
        usd(s.debt_usdc * WAD),
        s.horizon_days,
        s.paths
    ));
    let max_bonus = v4::LiquidationConfig::default().max_liquidation_bonus_bps;
    let (liquidatable, unrecoverable) = s.bands(max_bonus);
    let hf0 = s.collateral_eth as f64 * s.spot * f64::from(s.liq_threshold_bps)
        / 10_000.0
        / s.debt_usdc as f64;
    println!("Starting HF is {hf0:.2}. Liquidatable at ETH ${liquidatable:.0}; unrecoverable");
    println!(
        "below ${unrecoverable:.0} — a {:.1}% window between the two.\n",
        (liquidatable - unrecoverable) / liquidatable * 100.0
    );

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
        ank_stochastic::Gbm::new(
            fitted.gbm.mu,
            fitted.gbm.sigma * params.f64("stress-vol-mult"),
        )?,
        (fitted.intensity * params.f64("stress-jump-mult")).max(params.f64("stress-jump-min")),
        params.f64("stress-jump-mean"),
        params.f64("stress-jump-vol"),
    )?;

    let label = if fit.drift_is_identifiable() {
        "fitted"
    } else {
        "fitted (drift 0)"
    };
    let mut rows = Vec::new();
    for every in params.usize_list_at_least("check-days", 1) {
        rows.push(simulate(&s, &fitted, label, false, every)?);
        rows.push(simulate(&s, &stressed, "stressed (assumed)", true, every)?);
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
    // Compare the two processes at the loosest check interval, where the gap
    // between them is widest, using the rows just printed.
    let slowest = rows.iter().map(|r| r.check_every).max().unwrap_or(1);
    let at = |stressed: bool| {
        rows.iter()
            .find(|r| r.stressed == stressed && r.check_every == slowest)
    };
    if let (Some(base), Some(str_)) = (at(false), at(true)) {
        let freq = ratio(str_.p_liq, base.p_liq);
        println!(
            "At the {slowest}-day interval the stressed process becomes liquidatable \
             {freq:.1}x as often"
        );
        println!(
            "({:.1}% vs {:.1}%), and its worst deficit is {}",
            str_.p_liq * 100.0,
            base.p_liq * 100.0,
            match (base.worst, str_.worst) {
                (0.0, 0.0) => "zero as well.".to_string(),
                (0.0, w) => format!("{}, against none at all.", usd((w * WAD as f64) as u128)),
                (b, w) => format!("{:.1}x larger.", w / b),
            }
        );
        println!();
        // Only claim the severity result when this run actually produced one.
        if str_.worst > 0.0 && str_.worst / base.worst.max(f64::MIN_POSITIVE) > freq {
            println!("Severity moves faster than frequency here: a jump crosses the whole");
            println!("recoverable window in one step, so the position is already past");
            println!("saving by the time anyone can act. Frequency is set by the check");
            println!("interval; severity is set by how the move arrives — and the second");
            println!("number is what a fatter-Gaussian model cannot produce. It is the");
            println!("one that sizes a reserve fund.");
        } else if str_.worst > 0.0 {
            println!("Here the two scale together, so the jump component is showing up as");
            println!("frequency rather than severity. Widen the check interval and it");
            println!("separates: severity is what a fatter-Gaussian model cannot produce.");
        } else {
            println!("Neither process left a deficit at the horizon, so this run says");
            println!("nothing about severity — only that the mechanism held. Loosen");
            println!("--check-days or raise --debt-usdc until it does not.");
        }
    }

    heading("Caveats");
    println!("Liquidators here are free and always willing within their check");
    println!("interval — the economics example shows when that fails. Interest");
    println!("accrual is off, so debt is static. Both make these numbers");
    println!("optimistic; treat them as a lower bound on risk.");
    println!();
    println!("The deficit is measured at the horizon, so it is bad debt that");
    println!("survived to the end. A very loose check interval can therefore");
    println!("report less of it than a tighter one: the position is never");
    println!("liquidated at the bottom, and a later recovery covers the debt.");
    println!("That is a real effect, not an artefact — but it is a statement");
    println!("about realised losses, not about risk borne along the way.");

    Ok(())
}
