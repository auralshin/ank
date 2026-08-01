//! Tests for the official Aave subgraph adapter.
//!
//! The fixture mirrors `schemas/v3.schema.graphql` in aave/protocol-subgraphs:
//! `BigInt` fields arrive as decimal strings, LTV/threshold/bonus are bps, and
//! `variableBorrowRate` is an annualised RAY value.

use ank_ingest::subgraph::*;
use ank_ingest::TargetModel;

const RAY: u128 = 1_000_000_000_000_000_000_000_000_000;
const WAD: u128 = 1_000_000_000_000_000_000;

/// A response shaped exactly as the subgraph returns it.
fn response() -> String {
    // WETH at 1 ETH; USDC at 1/3000 ETH. Rates are 5% and 8% APR in RAY.
    format!(
        r#"{{
  "data": {{
    "reserves": [
      {{
        "id": "0xc02a...-0x87870",
        "symbol": "WETH",
        "decimals": 18,
        "baseLTVasCollateral": "8000",
        "reserveLiquidationThreshold": "8300",
        "reserveLiquidationBonus": "10500",
        "variableBorrowRate": "{weth_rate}",
        "liquidityRate": "10000000000000000000000000",
        "borrowingEnabled": true,
        "usageAsCollateralEnabled": true,
        "price": {{ "priceInEth": "{one_eth}" }}
      }},
      {{
        "id": "0xa0b8...-0x87870",
        "symbol": "USDC",
        "decimals": 6,
        "baseLTVasCollateral": "7700",
        "reserveLiquidationThreshold": "8000",
        "reserveLiquidationBonus": "10450",
        "variableBorrowRate": "{usdc_rate}",
        "liquidityRate": "30000000000000000000000000",
        "borrowingEnabled": true,
        "usageAsCollateralEnabled": true,
        "price": {{ "priceInEth": "{usdc_eth}" }}
      }},
      {{
        "id": "0xdead...-0x87870",
        "symbol": "OBSCURE",
        "decimals": 18,
        "baseLTVasCollateral": "0",
        "reserveLiquidationThreshold": "0",
        "reserveLiquidationBonus": "0",
        "variableBorrowRate": "0",
        "liquidityRate": "0",
        "borrowingEnabled": false,
        "usageAsCollateralEnabled": false,
        "price": {{ "priceInEth": "{one_eth}" }}
      }}
    ]
  }}
}}"#,
        weth_rate = RAY / 20,
        usdc_rate = RAY / 12,
        one_eth = WAD,
        usdc_eth = WAD / 3_000,
    )
}

fn opts() -> MappingOptions {
    MappingOptions::default()
        .token("WETH", 1)
        .token("USDC", 2)
        .ticks_per_year(365 * 24)
        .eth_usd_e18(3_000 * WAD)
}

#[test]
fn a_real_shaped_response_maps_to_a_snapshot() {
    let snap = snapshot_from_response(&response(), 1_704_067_200, &opts()).unwrap();
    assert_eq!(snap.ts, 1_704_067_200);
    assert_eq!(snap.reserves.len(), 2, "unmapped symbols must be skipped");

    let weth = &snap.reserves[0];
    assert_eq!(weth.symbol, "WETH");
    assert_eq!(weth.token, 1);
    assert_eq!(weth.ltv_bps, 8_000);
    assert_eq!(weth.liq_threshold_bps, 8_300);
    assert_eq!(weth.liq_bonus_bps, 10_500);
}

#[test]
fn eth_denominated_prices_convert_to_usd() {
    let snap = snapshot_from_response(&response(), 0, &opts()).unwrap();
    let weth = snap.reserves.iter().find(|r| r.symbol == "WETH").unwrap();
    let usdc = snap.reserves.iter().find(|r| r.symbol == "USDC").unwrap();

    assert_eq!(weth.price_e18, 3_000 * WAD, "1 ETH at $3000");
    // 1/3000 ETH * $3000 = $1, within integer division tolerance.
    let drift = usdc.price_e18.abs_diff(WAD);
    assert!(
        drift < WAD / 1_000,
        "USDC should be ~$1, got {}",
        usdc.price_e18
    );
}

#[test]
fn without_an_eth_rate_prices_stay_eth_denominated() {
    let o = MappingOptions::default().token("WETH", 1);
    let snap = snapshot_from_response(&response(), 0, &o).unwrap();
    assert_eq!(snap.reserves[0].price_e18, WAD, "1 ETH stays 1e18");
}

#[test]
fn the_annualised_rate_becomes_a_per_tick_fraction() {
    let snap = snapshot_from_response(&response(), 0, &opts()).unwrap();
    let weth = snap.reserves.iter().find(|r| r.symbol == "WETH").unwrap();
    // 5% APR over 8760 hourly ticks.
    assert_eq!(weth.variable_rate_ray_per_tick, (RAY / 20) / 8_760);
    assert!(
        weth.variable_rate_ray_per_tick < RAY / 20,
        "a per-tick rate must be far below the APR"
    );
}

#[test]
fn unmapped_symbols_are_skipped_not_guessed() {
    // Inventing a token id for an unknown symbol would build a market that
    // looks real and is not.
    let snap = snapshot_from_response(&response(), 0, &opts()).unwrap();
    assert!(snap.reserves.iter().all(|r| r.symbol != "OBSCURE"));
}

#[test]
fn a_bare_reserves_payload_is_accepted() {
    // What you get when copying out of a GraphQL explorer.
    let full = response();
    let inner = full
        .split_once("\"data\":")
        .unwrap()
        .1
        .trim()
        .trim_end_matches('}')
        .trim();
    let snap = snapshot_from_response(inner, 0, &opts()).unwrap();
    assert_eq!(snap.reserves.len(), 2);
}

#[test]
fn graphql_errors_surface_rather_than_looking_empty() {
    let body = r#"{"errors":[{"message":"indexing_error: bad block"}]}"#;
    let err = snapshot_from_response(body, 0, &opts())
        .unwrap_err()
        .to_string();
    assert!(err.contains("indexing_error"), "got: {err}");
}

#[test]
fn a_response_matching_no_tokens_is_an_error() {
    let o = MappingOptions::default().token("NOTHING", 1);
    let err = snapshot_from_response(&response(), 0, &o)
        .unwrap_err()
        .to_string();
    assert!(err.contains("no reserves matched"), "got: {err}");
}

#[test]
fn a_zero_oracle_price_names_the_reserve() {
    let body = response().replace(
        &format!("\"priceInEth\": \"{}\"", WAD),
        "\"priceInEth\": \"0\"",
    );
    let err = snapshot_from_response(&body, 0, &opts())
        .unwrap_err()
        .to_string();
    assert!(err.contains("WETH"), "should name the reserve: {err}");
}

#[test]
fn a_non_numeric_bigint_names_the_field_and_reserve() {
    let body = response().replace(
        "\"baseLTVasCollateral\": \"8000\"",
        "\"baseLTVasCollateral\": \"n/a\"",
    );
    let err = snapshot_from_response(&body, 0, &opts())
        .unwrap_err()
        .to_string();
    assert!(err.contains("baseLTVasCollateral"), "got: {err}");
    assert!(err.contains("WETH"), "got: {err}");
}

#[test]
fn v4_options_flow_through_to_the_snapshot() {
    let o = opts()
        .spoke("core")
        .credit_line_e18(1_000_000 * WAD)
        .risk_bps("USDC", 2_500);
    let snap = snapshot_from_response(&response(), 0, &o).unwrap();

    assert_eq!(snap.spoke.as_deref(), Some("core"));
    let usdc = snap.reserves.iter().find(|r| r.symbol == "USDC").unwrap();
    assert_eq!(usdc.collateral_risk_bps, 2_500);
    assert_eq!(usdc.credit_line_e18, 1_000_000 * WAD);
    // Risk is a modelling input, so anything not named stays at zero.
    let weth = snap.reserves.iter().find(|r| r.symbol == "WETH").unwrap();
    assert_eq!(weth.collateral_risk_bps, 0);
}

#[test]
fn a_subgraph_snapshot_hydrates_a_live_model() {
    // The end-to-end claim: real subgraph shape in, usable market out.
    let o = opts().spoke("core").credit_line_e18(10_000_000 * WAD);
    let snap = snapshot_from_response(&response(), 0, &o).unwrap();
    let events = snap.to_events("aave-v4", TargetModel::V4).unwrap();

    let mut p = ank_protocol_aave_v4::AaveV4::new();
    for (_t, ev) in &events {
        ank_protocol::Protocol::apply_historical(&mut p, ev.ts, None, ev.payload.clone()).unwrap();
    }

    p.supply("core", 99, ank_accounting::TokenId(2), 1_000_000 * WAD)
        .unwrap();
    p.supply("core", 1, ank_accounting::TokenId(1), 10 * WAD)
        .unwrap();
    p.borrow("core", 1, ank_accounting::TokenId(2), 10_000 * WAD)
        .unwrap();

    // 10 WETH at $3000 backing $10k, with an 83% threshold.
    assert!(p.health_factor_bps("core", 1) > 20_000);
}

#[test]
fn the_query_selects_every_field_the_mapper_reads() {
    for field in [
        "symbol",
        "decimals",
        "baseLTVasCollateral",
        "reserveLiquidationThreshold",
        "reserveLiquidationBonus",
        "variableBorrowRate",
        "priceInEth",
    ] {
        assert!(
            RESERVES_QUERY.contains(field),
            "query is missing {field}, which the mapper requires"
        );
    }
}

#[test]
fn the_gateway_url_targets_the_decentralised_network() {
    // The hosted service (api.thegraph.com/subgraphs/name/...) was retired in
    // June 2024, so anything pointing there is dead on arrival.
    let url = gateway_url("KEY", ids::ETHEREUM_V3);
    assert_eq!(
        url,
        "https://gateway.thegraph.com/api/KEY/subgraphs/id/Cd2gEDVeqnjBn1hSeqFMitw8Q1iiyV9FYUZkLNRcL87g"
    );
    assert!(!url.contains("api.thegraph.com/subgraphs/name"));
}

#[test]
fn the_liquidation_bonus_is_converted_to_each_model_s_encoding() {
    // Aave publishes `10_000 + bonus`, so 10500 is a 5% bonus. V3 stores the
    // excess alone; passing the raw value through would grant 105%.
    let snap = snapshot_from_response(&response(), 0, &opts().spoke("core")).unwrap();
    let weth = snap.reserves.iter().find(|r| r.symbol == "WETH").unwrap();
    assert_eq!(weth.liq_bonus_bps, 10_500, "snapshot keeps Aave's encoding");

    let v3 = snap.to_events("aave-v3", TargetModel::V3).unwrap();
    let bonus = v3
        .iter()
        .map(|(_, e)| &e.payload)
        .find(|p| p["token"] == 1)
        .and_then(|p| p["liq_bonus_bps"].as_u64())
        .unwrap();
    assert_eq!(bonus, 500, "V3 takes the excess over 100%, not the factor");
}
