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
use ank_examples::{heading, usd, WAD};
use ank_protocol::Protocol;
use ank_protocol_aave_v4 as v4;
use anyhow::Result;

const ETH: TokenId = TokenId(1);
const USDC: TokenId = TokenId(2);
const MEME: TokenId = TokenId(4);

const LP: u64 = 99;
const BLUECHIP_USER: u64 = 1;
const DEGEN_USER: u64 = 2;

fn main() -> Result<()> {
    let mut p = v4::AaveV4::new();
    let rate = ank_examples::RAY / 1_000_000;

    for (tok, price, risk) in [
        (ETH, 3_000 * WAD, 0u32),
        (USDC, WAD, 0),
        (MEME, WAD / 100, 80_000),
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
                credit_line_e18: 1_000_000 * WAD,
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
            ltv_bps: 2_000,
            liq_threshold_bps: 3_000,
            credit_line_e18: 1_000_000 * WAD,
        },
    )?;
    p.add_spoke_reserve(
        "degen",
        USDC,
        v4::SpokeReserveConfig {
            ltv_bps: 2_000,
            liq_threshold_bps: 3_000,
            credit_line_e18: 50_000 * WAD, // the blast radius
        },
    )?;

    heading("One LP supplies $1,000,000 of USDC through the bluechip spoke");
    p.supply("bluechip", LP, USDC, 1_000_000 * WAD)?;
    println!(
        "hub USDC available: {}",
        usd(p.available_liquidity_e18(USDC))
    );

    heading("A degen-spoke borrower draws that same liquidity");
    p.supply("degen", DEGEN_USER, MEME, 10_000_000 * WAD)?; // $100,000 of MEME
    p.borrow("degen", DEGEN_USER, USDC, 20_000 * WAD)?;
    println!("borrowed $20,000 against MEME collateral in a different market");
    println!(
        "hub USDC available: {}",
        usd(p.available_liquidity_e18(USDC))
    );
    println!("\nThe LP never opted into the MEME market. Under V4 their capital");
    println!("still backs it — which is the point, and also the risk.");

    heading("The credit line is what bounds that risk");
    match p.borrow("degen", DEGEN_USER, USDC, 40_000 * WAD) {
        Ok(_) => println!("unexpectedly allowed"),
        Err(e) => println!("refused: {e}"),
    }
    println!("\nThe degen spoke can never pull more than $50,000 of USDC from a");
    println!("$1,000,000 Hub, no matter how much MEME collateral is posted.");

    heading("Meanwhile the bluechip spoke borrows freely");
    p.supply("bluechip", BLUECHIP_USER, ETH, 100 * WAD)?;
    p.borrow("bluechip", BLUECHIP_USER, USDC, 200_000 * WAD)?;
    println!("bluechip borrowed $200,000 — 4x the degen cap, same Hub");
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
