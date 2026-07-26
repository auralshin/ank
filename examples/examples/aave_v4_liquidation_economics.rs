//! Would a liquidator actually show up?
//!
//! `aave_v4_liquidation_frontier` shows that liquidation stops *helping* the
//! protocol once collateral/debt falls below `1 + bonus`. That derivation
//! assumes a liquidator always appears and seizes collateral at oracle price
//! for free. Neither holds.
//!
//! A liquidator repays `R` of debt, receives `R·(1+b)` of collateral, then has
//! to sell it. Their actual profit is:
//!
//! ```text
//!   gross    = R · b
//!   slippage = S · (S / 2D)        first-order CPMM impact, S sold into depth D
//!   net      = gross − slippage − gas
//! ```
//!
//! They act only when `net > 0`. So there are two frontiers, not one:
//!
//! - **economic**: below this, nobody is willing to liquidate
//! - **structural**: below this, liquidating makes the position worse
//!
//! Bad debt forms in whichever bites first. This sweeps both.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v4_liquidation_economics
//! ```

use ank_accounting::TokenId;
use ank_examples::{heading, usd, WAD};
use ank_protocol_aave_v4 as v4;
use ank_sweep::{Axis, Metrics, Point, Sweep, Table};
use anyhow::Result;

const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const LP: u64 = 99;
const BORROWER: u64 = 1;
const LIQUIDATOR: u64 = 9;

const LIQ_THRESHOLD_BPS: u128 = 8_500;

/// Collateral/debt shape of the position, scaled by `size` below.
const ETH_PER_UNIT: u128 = 10;
const DEBT_PER_UNIT: u128 = 24_000;

/// Execution assumptions for the liquidator. These are the numbers to argue
/// about — they move the answer more than the protocol parameters do.
#[derive(Clone, Copy)]
struct Execution {
    /// Cost to submit the liquidation, in USD.
    gas_usd: f64,
    /// Depth of the venue the seized collateral is sold into, in USD.
    /// Roughly the size that moves the price ~50% on a constant-product pool.
    venue_depth_usd: f64,
    /// Profit below which a searcher does not bother.
    min_profit_usd: f64,
}

impl Execution {
    /// Frictionless: what the naive frontier assumes.
    fn ideal() -> Self {
        Self {
            gas_usd: 0.0,
            venue_depth_usd: f64::INFINITY,
            min_profit_usd: 0.0,
        }
    }
    /// A calm market with deep liquidity for the collateral.
    fn calm() -> Self {
        Self {
            gas_usd: 30.0,
            venue_depth_usd: 25_000_000.0,
            min_profit_usd: 50.0,
        }
    }
    /// A stressed market: gas spikes, depth evaporates, searchers get picky.
    fn stressed() -> Self {
        Self {
            gas_usd: 400.0,
            venue_depth_usd: 1_500_000.0,
            min_profit_usd: 250.0,
        }
    }

    /// Net profit in USD from seizing `seize_usd` against repaying `repay_usd`.
    fn net_profit_usd(&self, repay_usd: f64, seize_usd: f64) -> f64 {
        let gross = seize_usd - repay_usd;
        // First-order constant-product impact for selling `seize_usd` into depth.
        let slippage = if self.venue_depth_usd.is_finite() && self.venue_depth_usd > 0.0 {
            seize_usd * (seize_usd / (2.0 * self.venue_depth_usd))
        } else {
            0.0
        };
        gross - slippage - self.gas_usd
    }

    fn will_act(&self, repay_usd: f64, seize_usd: f64) -> bool {
        self.net_profit_usd(repay_usd, seize_usd) > self.min_profit_usd
    }
}

fn scenario(eth_price: u128, size: u128) -> Result<v4::AaveV4> {
    let mut p = v4::AaveV4::new();
    for (tok, price) in [(ETH, 3_000 * WAD), (USDC, WAD)] {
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
                liq_threshold_bps: LIQ_THRESHOLD_BPS as u16,
                credit_line_e18: u128::MAX / 4,
            },
        )?;
    }
    p.supply("main", LP, USDC, 5_000_000_000 * WAD)?;
    p.supply("main", BORROWER, ETH, ETH_PER_UNIT * size * WAD)?;
    p.borrow("main", BORROWER, USDC, DEBT_PER_UNIT * size * WAD)?;
    p.set_price(ETH, eth_price * WAD)?;
    Ok(p)
}

fn to_usd(x: u128) -> f64 {
    x as f64 / WAD as f64
}

/// One grid cell: liquidate a position of `size` under one execution regime.
fn evaluate(point: &Point) -> Result<Metrics> {
    let size = point.u128("position_units")?;
    let exec = match point.text("regime")? {
        "ideal" => Execution::ideal(),
        "calm" => Execution::calm(),
        "stressed" => Execution::stressed(),
        other => anyhow::bail!("unknown regime {other:?}"),
    };

    let mut p = scenario(PRICE, size)?;
    if p.health_factor_bps("main", BORROWER) >= 10_000 {
        anyhow::bail!("position is healthy at ${PRICE}");
    }
    let (_d, repaid, seized) = p.liquidate("main", LIQUIDATOR, BORROWER, USDC, ETH, u128::MAX)?;

    let repay_usd = to_usd(repaid);
    let seize_usd = to_usd(seized) * PRICE as f64;
    let gross = seize_usd - repay_usd;
    let slip = if exec.venue_depth_usd.is_finite() && exec.venue_depth_usd > 0.0 {
        seize_usd * (seize_usd / (2.0 * exec.venue_depth_usd))
    } else {
        0.0
    };
    let net = exec.net_profit_usd(repay_usd, seize_usd);

    Ok(Metrics::new()
        .with("debt_usd", (DEBT_PER_UNIT * size) as f64)
        .with("repay_usd", repay_usd)
        .with("seize_usd", seize_usd)
        .with("gross_usd", gross)
        .with("slippage_usd", slip)
        .with("net_usd", net)
        .with("will_act", u32::from(exec.will_act(repay_usd, seize_usd))))
}

fn cell(row: &ank_sweep::Row, col: &str) -> f64 {
    row.get(col)
        .and_then(|v| v.to_string().parse().ok())
        .unwrap_or(0.0)
}

fn is(row: &ank_sweep::Row, col: &str, want: &str) -> bool {
    row.get(col).map(|v| v.to_string()).as_deref() == Some(want)
}

/// Smallest and largest debt a regime will clear, read off the table.
fn band(table: &Table, regime: &str) -> Option<(f64, f64)> {
    let acted: Vec<f64> = table
        .rows
        .iter()
        .filter(|r| r.error.is_none() && is(r, "regime", regime) && is(r, "will_act", "1"))
        .map(|r| cell(r, "debt_usd"))
        .collect();
    Some((*acted.first()?, *acted.last()?))
}

/// A crash deep enough to be liquidatable but still structurally recoverable.
const PRICE: u128 = 2_700;

fn main() -> Result<()> {
    // The grid is declared, not nested by hand; the runner walks the product.
    let sweep = Sweep::new()
        .axis(Axis::list("regime", ["ideal", "calm", "stressed"]))
        .axis(Axis::list(
            "position_units",
            [1u128, 5, 10, 25, 50, 100, 200, 400, 800, 1_600, 3_000],
        ));

    let table = sweep.run(evaluate);
    println!("swept {} cells", sweep.cell_count());

    heading("One liquidation at ETH $2,700, stressed execution");
    println!("Gross bonus scales with size. Slippage scales with size SQUARED.\n");
    println!(
        "{:>12}  {:>12}  {:>10}  {:>12}  {:>12}",
        "debt", "repay", "gross", "slippage", "net"
    );
    for row in table
        .rows
        .iter()
        .filter(|r| r.error.is_none() && is(r, "regime", "stressed"))
    {
        let net = cell(row, "net_usd");
        println!(
            "{:>12}  {:>12}  {:>10}  {:>12}  {:>12}",
            usd((cell(row, "debt_usd") * WAD as f64) as u128),
            usd((cell(row, "repay_usd") * WAD as f64) as u128),
            usd((cell(row, "gross_usd") * WAD as f64) as u128),
            usd((cell(row, "slippage_usd") * WAD as f64) as u128),
            if net >= 0.0 {
                usd((net * WAD as f64) as u128)
            } else {
                format!("-{}", usd((-net * WAD as f64) as u128))
            },
        );
    }

    heading("The band each regime will actually clear");
    println!("{:>10}  {:>16}  {:>16}", "regime", "min debt", "max debt");
    for name in ["ideal", "calm", "stressed"] {
        match band(&table, name) {
            Some((lo, hi)) => println!(
                "{name:>10}  {:>16}  {:>16}",
                usd((lo * WAD as f64) as u128),
                usd((hi * WAD as f64) as u128)
            ),
            None => println!("{name:>10}  {:>16}  {:>16}", "-", "never profitable"),
        }
    }

    // The whole grid, not just what was printed.
    table.to_csv_path("liquidation_economics.csv")?;
    println!(
        "\nwrote liquidation_economics.csv ({} rows x {} columns)",
        table.rows.len(),
        table.columns().map(|c| c.len()).unwrap_or(0)
    );

    heading("Reading it");
    println!("Setting net = 0 and ignoring gas gives the closed form:");
    println!();
    println!(
        "    b\u{00b7}R  =  (R(1+b))^2 / 2D      =>      R_max  ~  2\u{00b7}b\u{00b7}D / (1+b)^2"
    );
    println!();
    println!("With b = 10% and stressed depth D = $1.5M that is ~$248k repaid.");
    println!("Both ends bind: gas prices out small positions, slippage prices out");
    println!("large ones, and going calm -> stressed collapses the ceiling without");
    println!("a single protocol parameter changing.");

    heading("What a risk owner does with this");
    println!("  - size borrow caps against venue depth, not against TVL");
    println!("  - one large position is far worse than many small ones with the");
    println!("    same total debt, because the cost is quadratic");
    println!("  - re-derive the cap from stressed depth: depth is exactly what");
    println!("    disappears in the scenario where you need it");
    println!();
    println!("Assumptions: first-order constant-product impact, one liquidator, no");
    println!("competition, no partial fills, no MEV priority auction. Each of those");
    println!("makes the real limit lower, not higher.");

    Ok(())
}
