//! Tests that a snapshot of real Aave state actually hydrates both models.

use ank_ingest::*;
use ank_protocol::Protocol;
use indexmap::IndexMap;

const WAD: u128 = 1_000_000_000_000_000_000;
const RAY: u128 = 1_000_000_000_000_000_000_000_000_000;
const HOURS_PER_YEAR: u64 = 365 * 24;

fn reserve(token: u32, symbol: &str, price_e18: u128) -> ReserveState {
    ReserveState {
        token,
        symbol: symbol.into(),
        price_e18,
        ltv_bps: 8_000,
        liq_threshold_bps: 8_500,
        liq_bonus_bps: 10_500,
        // 5% APR in RAY, spread across hourly ticks.
        variable_rate_ray_per_tick: apr_ray_to_per_tick(RAY / 20, HOURS_PER_YEAR),
        collateral_risk_bps: 0,
        credit_line_e18: 1_000_000 * WAD,
    }
}

fn sample(spoke: Option<&str>) -> AaveSnapshot {
    AaveSnapshot {
        ts: 1_704_067_200,
        reserves: vec![reserve(1, "WETH", 3_000 * WAD), reserve(2, "USDC", WAD)],
        spoke: spoke.map(str::to_string),
    }
}

// ------------------------------------------------------------------ hydration

#[test]
fn a_snapshot_hydrates_the_v3_model() {
    let mut registry: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
    registry.insert(
        "aave-v3".into(),
        Box::new(ank_protocol_aave_v3::AaveV3::default()),
    );

    let events = sample(None).to_events("aave-v3", TargetModel::V3).unwrap();
    ank_replay::apply_to_registry(&mut registry, &events).unwrap();

    let mkt = registry["aave-v3"].view_market();
    let reserves = &mkt["reserves"];
    assert!(reserves.get("1").is_some(), "WETH reserve missing: {mkt}");
    assert!(reserves.get("2").is_some(), "USDC reserve missing: {mkt}");
    assert_eq!(reserves["1"]["price_e18"], (3_000 * WAD).to_string());
}

#[test]
fn a_snapshot_hydrates_the_v4_model() {
    let mut registry: IndexMap<String, Box<dyn Protocol>> = IndexMap::new();
    registry.insert(
        "aave-v4".into(),
        Box::new(ank_protocol_aave_v4::AaveV4::new()),
    );

    let events = sample(Some("core"))
        .to_events("aave-v4", TargetModel::V4)
        .unwrap();
    ank_replay::apply_to_registry(&mut registry, &events).unwrap();

    let mkt = registry["aave-v4"].view_market();
    assert_eq!(mkt["hub"]["1"]["price_e18"], (3_000 * WAD).to_string());
    assert!(
        mkt["spokes"]["core"]["reserves"].get("1").is_some(),
        "spoke did not list WETH: {mkt}"
    );
}

#[test]
fn a_hydrated_v4_market_is_immediately_usable() {
    // Hydration is only real if you can transact against the result.
    let mut p = ank_protocol_aave_v4::AaveV4::new();
    let events = sample(Some("core"))
        .to_events("aave-v4", TargetModel::V4)
        .unwrap();
    for (_target, ev) in &events {
        p.apply_historical(ev.ts, None, ev.payload.clone()).unwrap();
    }

    p.supply("core", 99, ank_accounting::TokenId(2), 1_000_000 * WAD)
        .unwrap();
    p.supply("core", 1, ank_accounting::TokenId(1), 10 * WAD)
        .unwrap();
    p.borrow("core", 1, ank_accounting::TokenId(2), 10_000 * WAD)
        .unwrap();
    assert!(p.health_factor_bps("core", 1) > 10_000);
}

#[test]
fn hub_assets_are_emitted_before_the_spoke_lists_them() {
    // A spoke cannot reference an asset the hub has not registered, so the op
    // order is load-bearing rather than cosmetic.
    let events = sample(Some("core"))
        .to_events("aave-v4", TargetModel::V4)
        .unwrap();
    let kinds: Vec<&str> = events
        .iter()
        .map(|(_, e)| e.payload["kind"].as_str().unwrap())
        .collect();
    let first_spoke_reserve = kinds
        .iter()
        .position(|k| *k == "add_spoke_reserve")
        .unwrap();
    let last_hub_asset = kinds.iter().rposition(|k| *k == "add_hub_asset").unwrap();
    let spoke_at = kinds.iter().position(|k| *k == "add_spoke").unwrap();
    assert!(last_hub_asset < spoke_at);
    assert!(spoke_at < first_spoke_reserve);
}

// ----------------------------------------------------------------- validation

#[test]
fn an_empty_snapshot_is_rejected() {
    let s = AaveSnapshot::default();
    let err = s.validate(TargetModel::V3).unwrap_err().to_string();
    assert!(err.contains("no reserves"), "got: {err}");
}

#[test]
fn a_duplicate_token_names_the_offender() {
    let mut s = sample(None);
    s.reserves.push(reserve(1, "WETH-again", 1));
    let err = s.validate(TargetModel::V3).unwrap_err().to_string();
    assert!(err.contains("duplicate token id 1"), "got: {err}");
}

#[test]
fn a_zero_price_names_the_offender() {
    let mut s = sample(None);
    s.reserves[1].price_e18 = 0;
    let err = s.validate(TargetModel::V3).unwrap_err().to_string();
    assert!(err.contains("USDC"), "should name the reserve: {err}");
}

#[test]
fn a_threshold_below_ltv_is_rejected() {
    // Aave never publishes this, so seeing it means the source mapping is wrong.
    let mut s = sample(None);
    s.reserves[0].liq_threshold_bps = 7_000;
    let err = s.validate(TargetModel::V3).unwrap_err().to_string();
    assert!(err.contains("below LTV"), "got: {err}");
}

#[test]
fn targeting_v4_without_a_spoke_is_rejected() {
    let err = sample(None)
        .validate(TargetModel::V4)
        .unwrap_err()
        .to_string();
    assert!(err.contains("spoke"), "got: {err}");
    // ...but the same snapshot is fine for V3, which has no spokes.
    assert!(sample(None).validate(TargetModel::V3).is_ok());
}

// --------------------------------------------------------------------- source

#[test]
fn a_custom_source_plugs_in() {
    struct Fake;
    impl SnapshotSource for Fake {
        fn snapshot(&self, at_ts: u64) -> anyhow::Result<AaveSnapshot> {
            let mut s = sample(Some("core"));
            s.ts = at_ts;
            Ok(s)
        }
    }
    let s = Fake.snapshot(42).unwrap();
    assert_eq!(s.ts, 42);
    assert_eq!(
        s.to_events("aave-v4", TargetModel::V4).unwrap()[0].1.ts,
        42,
        "events must carry the snapshot timestamp"
    );
}

#[test]
fn a_snapshot_round_trips_through_json() {
    let s = sample(Some("core"));
    let raw = serde_json::to_string(&s).unwrap();
    let back = AaveSnapshot::from_json(&raw).unwrap();
    assert_eq!(back.reserves.len(), 2);
    assert_eq!(back.spoke.as_deref(), Some("core"));
    assert_eq!(back.reserves[0].price_e18, 3_000 * WAD);
}

#[test]
fn optional_v4_fields_default_when_absent() {
    // A V3-shaped export should still parse.
    let raw = r#"{
        "ts": 1,
        "reserves": [{
            "token": 1, "symbol": "WETH", "price_e18": 1,
            "ltv_bps": 8000, "liq_threshold_bps": 8500, "liq_bonus_bps": 10500,
            "variable_rate_ray_per_tick": 0
        }]
    }"#;
    let s = AaveSnapshot::from_json(raw).unwrap();
    assert_eq!(s.reserves[0].collateral_risk_bps, 0);
    assert_eq!(s.reserves[0].credit_line_e18, 0);
    assert!(s.spoke.is_none());
}

// ---------------------------------------------------------------------- units

#[test]
fn an_annual_ray_rate_becomes_a_per_tick_fraction() {
    let apr = RAY / 20; // 5%
    let per_tick = apr_ray_to_per_tick(apr, HOURS_PER_YEAR);
    assert_eq!(per_tick, apr / HOURS_PER_YEAR as u128);
    assert!(per_tick < apr, "a per-tick rate must be far below the APR");
    assert_eq!(apr_ray_to_per_tick(apr, 0), 0, "must not divide by zero");
}
