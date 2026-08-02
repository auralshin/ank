//! Aave V4: one pool of liquidity, many markets, bounded blast radius.
//!
//! V3 gives each market its own pool, so capital is fragmented. V4 puts all
//! liquidity in a Hub and lets Spokes draw from it under a credit line — shared
//! depth, but a cap on how much any one market can pull.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_v4_hub_spoke
//! ```

use ank_accounting::TokenId;
use ank_examples::{heading, usd, Knob, Params, WAD};
use ank_protocol::Protocol;
use ank_protocol_aave_v4 as v4;
use anyhow::Result;

const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const MEME: TokenId = TokenId(4);

const LP: u64 = 99;
const BLUECHIP_USER: u64 = 1;
const DEGEN_USER: u64 = 2;

/// MEME trades at one cent.
const MEME_PRICE_E18: u128 = WAD / 100;

/// Everything a reader might want to vary.
fn knobs() -> Vec<Knob> {
    vec![
        Knob {
            name: "lp-usdc",
            default: "1000000",
            help: "USDC the LP supplies to the Hub",
        },
        Knob {
            name: "degen-credit-line",
            default: "50000",
            help: "USDC the degen spoke may draw",
        },
        Knob {
            name: "degen-collateral-usd",
            default: "100000",
            help: "MEME value the borrower posts",
        },
        Knob {
            name: "degen-borrow",
            default: "20000",
            help: "USDC the degen borrower takes",
        },
        Knob {
            name: "degen-retry",
            default: "40000",
            help: "second draw, to test the credit line",
        },
        Knob {
            name: "bluechip-borrow",
            default: "200000",
            help: "USDC the bluechip borrower takes",
        },
        Knob {
            name: "meme-risk-bps",
            default: "80000",
            help: "MEME collateral risk, bps",
        },
        Knob {
            name: "degen-ltv-bps",
            default: "2000",
            help: "degen spoke loan-to-value, bps",
        },
    ]
}

fn main() -> Result<()> {
    let params = Params::parse("aave_v4_hub_spoke", knobs());
    params.report();

    let lp_usdc = params.u128("lp-usdc");
    let degen_line = params.u128("degen-credit-line");
    let degen_collateral = params.u128("degen-collateral-usd");
    let degen_borrow = params.u128("degen-borrow");
    let degen_retry = params.u128("degen-retry");
    let bluechip_borrow = params.u128("bluechip-borrow");
    let degen_ltv = params.u32("degen-ltv-bps") as u16;

    let mut p = v4::AaveV4::new();
    let rate = ank_examples::RAY / 1_000_000;

    for (tok, price, risk) in [
        (ETH, 3_000 * WAD, 0u32),
        (USDC, WAD, 0),
        (MEME, MEME_PRICE_E18, params.u32("meme-risk-bps")),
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

    // A conservative market: generous credit line, tight risk parameters.
    p.add_spoke("bluechip", v4::LiquidationConfig::default());
    for tok in [ETH, USDC] {
        p.add_spoke_reserve(
            "bluechip",
            tok,
            v4::SpokeReserveConfig {
                ltv_bps: 8_000,
                liq_threshold_bps: 8_500,
                credit_line_e18: lp_usdc * WAD,
            },
        )?;
    }

    // A speculative market on the same liquidity, but capped so it can only
    // ever drain a slice of the Hub.
    p.add_spoke("degen", v4::LiquidationConfig::default());
    p.add_spoke_reserve(
        "degen",
        MEME,
        v4::SpokeReserveConfig {
            ltv_bps: degen_ltv,
            liq_threshold_bps: degen_ltv + 1_000,
            credit_line_e18: lp_usdc * WAD,
        },
    )?;
    p.add_spoke_reserve(
        "degen",
        USDC,
        v4::SpokeReserveConfig {
            ltv_bps: degen_ltv,
            liq_threshold_bps: degen_ltv + 1_000,
            credit_line_e18: degen_line * WAD, // the blast radius
        },
    )?;

    heading(&format!(
        "One LP supplies {} of USDC through the bluechip spoke",
        usd(lp_usdc * WAD)
    ));
    p.supply("bluechip", LP, USDC, lp_usdc * WAD)?;
    println!(
        "hub USDC available: {}",
        usd(p.available_liquidity_e18(USDC))
    );

    heading("A degen-spoke borrower draws that same liquidity");
    // Token amount derived from value, so the price stays an implementation
    // detail of this example rather than a number to keep in sync.
    p.supply(
        "degen",
        DEGEN_USER,
        MEME,
        ank_math::mul_div_small(degen_collateral * WAD, WAD, MEME_PRICE_E18),
    )?;
    p.borrow("degen", DEGEN_USER, USDC, degen_borrow * WAD)?;
    println!(
        "borrowed {} against {} of MEME collateral in a different market",
        usd(degen_borrow * WAD),
        usd(degen_collateral * WAD)
    );
    println!(
        "hub USDC available: {}",
        usd(p.available_liquidity_e18(USDC))
    );
    println!("\nThe LP never opted into the MEME market. Under V4 their capital");
    println!("still backs it — which is the point, and also the risk.");

    heading("The credit line is what bounds that risk");
    println!("trying to draw a further {}:", usd(degen_retry * WAD));
    match p.borrow("degen", DEGEN_USER, USDC, degen_retry * WAD) {
        Ok(_) => println!("allowed — still inside the credit line"),
        Err(e) => println!("refused: {e}"),
    }
    println!(
        "\nThe degen spoke can never pull more than {} of USDC from a",
        usd(degen_line * WAD)
    );
    println!(
        "{} Hub, no matter how much MEME collateral is posted.",
        usd(lp_usdc * WAD)
    );

    heading("Meanwhile the bluechip spoke borrows freely");
    // Enough ETH to stay well inside LTV whatever the borrow is set to.
    p.supply(
        "bluechip",
        BLUECHIP_USER,
        ETH,
        bluechip_borrow * WAD / 1_000,
    )?;
    p.borrow("bluechip", BLUECHIP_USER, USDC, bluechip_borrow * WAD)?;
    println!(
        "bluechip borrowed {} — {:.1}x the degen cap, same Hub",
        usd(bluechip_borrow * WAD),
        bluechip_borrow as f64 / degen_line.max(1) as f64
    );
    println!(
        "hub USDC available: {}",
        usd(p.available_liquidity_e18(USDC))
    );

    heading("Per-spoke exposure");
    let mkt = p.view_market();
    for spoke in ["bluechip", "degen"] {
        let r = &mkt["spokes"][spoke]["reserves"]["2"];
        println!(
            "{spoke:>9}: drawn {:>12}  of line {:>12}",
            usd(parse(&r["drawn_e18"])),
            usd(parse(&r["credit_line_e18"])),
        );
    }

    println!("\nModelling takeaway: a Spoke is the unit of risk isolation, and the");
    println!("credit line is the dial. Size it against what the Hub can absorb if");
    println!("that market's collateral goes to zero.");

    Ok(())
}

fn parse(v: &serde_json::Value) -> u128 {
    v.as_str().and_then(|s| s.parse().ok()).unwrap_or(0)
}
