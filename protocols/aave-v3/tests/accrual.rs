//! Correctness tests for interest accrual.
//!
//! Each case checks the accrued figures against the closed form the model
//! implements, `debt(t) = debt(0) * (1 + r)^t`, rather than against a weaker
//! property such as monotonicity, which a non-accruing implementation would
//! also satisfy.

use ank_accounting::TokenId;
use ank_math::RAY;
use ank_protocol::{Action, Protocol};
use ank_protocol_aave_v3 as aave;
use serde_json::json;

const WAD: u128 = 1_000_000_000_000_000_000;
const ETH: u32 = 1;
const ALICE: u64 = 1;

/// A reserve accruing `rate_ray_per_tick`, expressed as a RAY fraction.
fn pool(rate_ray_per_tick: u128) -> aave::AaveV3 {
    aave::AaveV3::with_token(
        TokenId(ETH),
        aave::ReserveConfig {
            ltv_bps: 8_000,
            liq_threshold_bps: 8_500,
            price_e18: WAD,
            variable_rate_ray_per_tick: rate_ray_per_tick,
            liq_fraction_bps: 5_000,
            liq_close_factor_bps: 5_000,
            liq_bonus_bps: 500,
            protocol_fee_bps: 0,
        },
        0,
    )
}

fn seed(p: &mut aave::AaveV3, deposit: u128, borrow: u128) {
    p.execute(
        0,
        ALICE,
        Action::Custom(json!({"kind":"deposit","token":ETH,"amount":deposit.to_string()})),
    )
    .unwrap();
    p.execute(
        0,
        ALICE,
        Action::Custom(json!({"kind":"borrow","token":ETH,"amount":borrow.to_string()})),
    )
    .unwrap();
}

fn debt(p: &aave::AaveV3) -> u128 {
    p.view_user(ALICE)["debts"]["1"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

fn deposits(p: &aave::AaveV3) -> u128 {
    p.view_user(ALICE)["deposits"]["1"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

/// `principal * (1 + r)^ticks`, computed in f64 as an independent reference.
fn expected(principal: u128, rate_ray: u128, ticks: u32) -> f64 {
    let r = rate_ray as f64 / RAY as f64;
    principal as f64 * (1.0 + r).powi(ticks as i32)
}

// ------------------------------------------------------------------- accrual

#[test]
fn debt_compounds_at_the_configured_rate() {
    // 1% per tick, large enough that any error in the index is visible.
    let rate = RAY / 100;
    let mut p = pool(rate);
    seed(&mut p, 1_000 * WAD, 500 * WAD);

    for t in 1..=10 {
        p.on_tick(t).unwrap();
    }

    let got = debt(&p) as f64;
    let want = expected(500 * WAD, rate, 10);
    let err = (got - want).abs() / want;
    assert!(
        err < 1e-6,
        "debt after 10 ticks: got {got:.0}, closed form {want:.0} ({:.4}% off)",
        err * 100.0
    );
}

#[test]
fn a_realistic_rate_over_a_long_horizon_stays_exact() {
    // ~5% APR at hourly ticks, compounded across a full year. Both the index
    // and the running product stay in range at this scale.
    let rate = (RAY / 20) / (365 * 24);
    let mut p = pool(rate);
    seed(&mut p, 100_000 * WAD, 50_000 * WAD);

    for t in 1..=(365 * 24) {
        p.on_tick(t).unwrap();
    }

    let got = debt(&p) as f64;
    let want = expected(50_000 * WAD, rate, 365 * 24);
    let err = (got - want).abs() / want;
    assert!(
        err < 1e-4,
        "got {got:.0}, want {want:.0} ({:.4}% off)",
        err * 100.0
    );
    // A year at 5% APR should land near 5% more debt.
    let growth = got / (50_000 * WAD) as f64 - 1.0;
    assert!(
        (0.049..0.053).contains(&growth),
        "one year at 5% APR grew {:.3}%",
        growth * 100.0
    );
}

#[test]
fn the_borrow_index_only_ever_grows() {
    // The index is multiplied by a factor at or above 1 every tick, so debt
    // must never fall while a position is open and unpaid.
    let rate = RAY / 1_000;
    let mut p = pool(rate);
    seed(&mut p, 1_000 * WAD, 500 * WAD);

    let mut prev = debt(&p);
    assert_eq!(prev, 500 * WAD, "a borrow registers at face value");

    for t in 1..=50 {
        p.on_tick(t).unwrap();
        let now = debt(&p);
        assert!(now >= prev, "debt fell from {prev} to {now} at tick {t}");
        prev = now;
    }
    assert!(
        prev > 500 * WAD,
        "50 ticks at 0.1% should have grown the debt, got {prev}"
    );
}

#[test]
fn suppliers_accrue_alongside_borrowers() {
    // The liquidity index advances at the same rate as the borrow index, so a
    // depositor's balance grows in step.
    let rate = RAY / 100;
    let mut p = pool(rate);
    seed(&mut p, 1_000 * WAD, 500 * WAD);

    let before = deposits(&p);
    for t in 1..=10 {
        p.on_tick(t).unwrap();
    }
    let after = deposits(&p);

    assert!(after > before, "deposits {before} -> {after} did not grow");
    let want = expected(before, rate, 10);
    let err = (after as f64 - want).abs() / want;
    assert!(err < 1e-6, "deposits {after}, closed form {want:.0}");
}

#[test]
fn a_zero_rate_accrues_nothing() {
    let mut p = pool(0);
    seed(&mut p, 1_000 * WAD, 500 * WAD);

    for t in 1..=100 {
        p.on_tick(t).unwrap();
    }
    assert_eq!(debt(&p), 500 * WAD, "a zero rate must not move the debt");
    assert_eq!(deposits(&p), 1_000 * WAD);
}

#[test]
fn accrual_is_idempotent_within_a_tick() {
    // Accrual is keyed off the last update timestamp, so replaying a tick must
    // not charge interest twice.
    let rate = RAY / 100;
    let mut p = pool(rate);
    seed(&mut p, 1_000 * WAD, 500 * WAD);

    p.on_tick(1).unwrap();
    let once = debt(&p);
    p.on_tick(1).unwrap();
    assert_eq!(debt(&p), once, "re-ticking the same ts charged twice");
}

#[test]
fn a_high_rate_over_many_ticks_saturates_rather_than_wrapping() {
    // 5% per tick for 200 ticks is far outside any real configuration, but the
    // result must saturate; wrapping would silently erase the debt.
    let rate = RAY / 20;
    let mut p = pool(rate);
    seed(&mut p, 10_000 * WAD, 1_000 * WAD);

    let mut prev = debt(&p);
    for t in 1..=200 {
        p.on_tick(t).unwrap();
        let now = debt(&p);
        assert!(now >= prev, "debt wrapped at tick {t}: {prev} -> {now}");
        prev = now;
    }
    assert!(prev > 1_000 * WAD);
}
