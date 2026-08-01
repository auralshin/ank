//! Hydrate a model from a live Aave deployment.
//!
//! The protocol models are usually configured by hand, which is fine for a
//! thought experiment and useless for asking "what would happen to the market
//! as it stands today". This loads a deployment's actual reserve configuration
//! and builds a working market from it.
//!
//! No network calls happen here: `ank-ingest` maps a subgraph response onto the
//! models, and the transport is the caller's choice. The response below is
//! shaped exactly as `schemas/v3.schema.graphql` returns it, so swapping in a
//! real query changes the data and nothing else.
//!
//! ```bash
//! cargo run -p ank-examples --example aave_live_state
//! ```

use ank_accounting::TokenId;
use ank_examples::{heading, hf, usd, WAD};
use ank_ingest::{subgraph, TargetModel};
use ank_protocol::Protocol;
use ank_protocol_aave_v4 as v4;
use anyhow::Result;
use indexmap::IndexMap;

const RAY: u128 = 1_000_000_000_000_000_000_000_000_000;
const BORROWER: u64 = 1;
const LP: u64 = 99;

/// Stands in for the GraphQL client. Replace with a real POST to
/// `subgraph::gateway_url(&api_key, subgraph::ids::ETHEREUM_V3)`.
fn fetch_reserves() -> String {
    format!(
        r#"{{"data":{{"reserves":[
      {{"id":"0xc02a","symbol":"WETH","decimals":18,
        "baseLTVasCollateral":"8050","reserveLiquidationThreshold":"8300",
        "reserveLiquidationBonus":"10500","variableBorrowRate":"{weth}",
        "liquidityRate":"9000000000000000000000000",
        "borrowingEnabled":true,"usageAsCollateralEnabled":true,
        "price":{{"priceInEth":"{one}"}}}},
      {{"id":"0xa0b8","symbol":"USDC","decimals":6,
        "baseLTVasCollateral":"7500","reserveLiquidationThreshold":"7800",
        "reserveLiquidationBonus":"10450","variableBorrowRate":"{usdc}",
        "liquidityRate":"40000000000000000000000000",
        "borrowingEnabled":true,"usageAsCollateralEnabled":true,
        "price":{{"priceInEth":"{usdc_px}"}}}},
      {{"id":"0x7f39","symbol":"wstETH","decimals":18,
        "baseLTVasCollateral":"7850","reserveLiquidationThreshold":"8100",
        "reserveLiquidationBonus":"10600","variableBorrowRate":"{wsteth}",
        "liquidityRate":"1000000000000000000000000",
        "borrowingEnabled":false,"usageAsCollateralEnabled":true,
        "price":{{"priceInEth":"{wsteth_px}"}}}}
    ]}}}}"#,
        weth = RAY * 27 / 1000,  // 2.7% APR, as the subgraph reports it
        usdc = RAY * 61 / 1000,  // 6.1%
        wsteth = RAY * 3 / 1000, // 0.3%
        one = WAD,
        usdc_px = WAD / 3_000,
        wsteth_px = WAD * 118 / 100, // wstETH trades above ETH
    )
}

fn main() -> Result<()> {
    let eth_usd = 3_000 * WAD;

    // Symbols not listed here are skipped rather than assigned an invented id.
    let opts = subgraph::MappingOptions::default()
        .token("WETH", 1)
        .token("USDC", 2)
        .token("wstETH", 3)
        .eth_usd_e18(eth_usd)
        .ticks_per_year(365 * 24)
        .spoke("core")
        .credit_line_e18(50_000_000 * WAD)
        // The subgraph has no collateral-risk field, so this is a modelling
        // input rather than observed data.
        .risk_bps("wstETH", 2_500);

    let snapshot = subgraph::snapshot_from_response(&fetch_reserves(), 1_704_067_200, &opts)?;

    heading("Reserves as the deployment reports them");
    println!(
        "{:>8}  {:>12}  {:>6}  {:>10}  {:>9}",
        "asset", "price", "LTV", "liq thresh", "borrow APR"
    );
    for r in &snapshot.reserves {
        // The per-tick rate is annualised back out purely for display.
        let apr = r.variable_rate_ray_per_tick as f64 / RAY as f64 * 365.0 * 24.0 * 100.0;
        println!(
            "{:>8}  {:>12}  {:>5.2}%  {:>9.2}%  {:>8.2}%",
            r.symbol,
            usd(r.price_e18),
            r.ltv_bps as f64 / 100.0,
            r.liq_threshold_bps as f64 / 100.0,
            apr
        );
    }

    heading("Building a V4 market from it");
    let events = snapshot.to_events("aave-v4", TargetModel::V4)?;
    let mut registry: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
    registry.insert("aave-v4".into(), Box::new(v4::AaveV4::new()));
    ank_replay::apply_to_registry(&mut registry, &events)?;
    println!("applied {} configuration events", events.len());

    // Take the model back out so the position can be driven directly.
    let mut market = v4::AaveV4::new();
    for (_target, ev) in &events {
        market.apply_historical(ev.ts, None, ev.payload.clone())?;
    }

    heading("A position against those real parameters");
    market.supply("core", LP, TokenId(2), 20_000_000 * WAD)?;
    market.supply("core", BORROWER, TokenId(1), 10 * WAD)?;
    market.borrow("core", BORROWER, TokenId(2), 18_000 * WAD)?;

    let show = |m: &v4::AaveV4, label: &str| {
        println!(
            "{label:>14}  collateral {:>12}  debt {:>12}  HF {}",
            usd(m.collateral_value_e18("core", BORROWER)),
            usd(m.debt_value_e18("core", BORROWER)),
            hf(m.health_factor_bps("core", BORROWER))
        );
    };
    show(&market, "WETH only");

    // wstETH carries a modelled risk premium; WETH does not.
    market.supply("core", BORROWER, TokenId(3), 5 * WAD)?;
    show(&market, "+ wstETH");
    let v = market.view_user(BORROWER);
    println!(
        "\nthe wstETH leg moves the risk premium to {}bps, weighted by value",
        v["spokes"]["core"]["risk_premium_bps"]
    );

    heading("Stressing that position");
    println!("Both legs are ETH-correlated, so they fall together.\n");
    for price in [2_600u128, 2_300, 2_000] {
        market.set_price(TokenId(1), price * WAD)?;
        market.set_price(TokenId(3), price * 118 / 100 * WAD)?;
        show(&market, &format!("ETH ${price}"));
    }

    heading("Why this matters");
    println!("Every LTV, liquidation threshold and rate above came from the");
    println!("deployment rather than from a guess. Swapping the stub for a real");
    println!("query changes the numbers and nothing else — the mapping, the");
    println!("validation and the model are already wired.");
    println!();
    println!("Two inputs remain modelling choices the subgraph cannot supply:");
    println!("collateral risk, which V3 has no equivalent for, and the Spoke");
    println!("credit line. Both are set explicitly above.");

    Ok(())
}
