//! Tests for the scaled-integer newtypes.
//!
//! The point of these types is that the arithmetic cannot be written wrongly,
//! so several cases below use the exact values that overflow a naive
//! `a * b / c` in `u128`.

mod common;

use ank_math::units::{Bps, Ray, Wad};
use ank_math::{RAY, WAD};
use common::mul_div_ref;

// ------------------------------------------------------------ construction

#[test]
fn integers_round_trip() {
    assert_eq!(Wad::from_integer(3).raw(), 3 * WAD);
    assert_eq!(Wad::from_integer(3).to_integer(), 3);
    assert_eq!(Wad::ONE.raw(), WAD);
    assert_eq!(Ray::ONE.raw(), RAY);
}

#[test]
fn display_shows_the_scale() {
    assert_eq!(Wad::from_integer(3).to_string(), "3.000000000000000000");
    assert_eq!(Wad(WAD / 2).to_string(), "0.500000000000000000");
    assert_eq!(Bps(8_500).to_string(), "85.00%");
    assert_eq!(Bps(30).to_string(), "0.30%");
}

// ------------------------------------------------------- the bug this prevents

#[test]
fn multiplication_that_overflows_a_naive_product_is_exact() {
    // 1e18 * 3e21 exceeds u128::MAX. Written by hand as `a * b / WAD` this
    // saturates and yields a plausible but wrong number.
    let price = Wad::from_integer(3_000);
    let amount = Wad::from_integer(10);
    assert_eq!(amount * price, Wad::from_integer(30_000));

    // The same as the reference oracle computes it.
    assert_eq!(
        (amount * price).raw(),
        mul_div_ref(amount.raw(), price.raw(), WAD)
    );
}

#[test]
fn the_historical_failures_are_impossible_now() {
    // Each of these returned garbage under a multiply-before-divide.
    assert_eq!(Ray(RAY / 2) * Ray(RAY / 2), Ray(RAY / 4));
    assert_eq!(Ray::ONE * Ray::ONE, Ray::ONE);
    assert_eq!(
        Wad::from_integer(1_000) / Wad::from_integer(2_000),
        Wad(WAD / 2)
    );
}

#[test]
fn products_stay_exact_across_the_range() {
    for (a, b) in [
        (1u128, 1u128),
        (WAD, WAD),
        (WAD / 3, WAD * 7),
        (10 * WAD, 3_000 * WAD),
        (u128::MAX / WAD, WAD),
    ] {
        assert_eq!(
            (Wad(a) * Wad(b)).raw(),
            mul_div_ref(a, b, WAD),
            "wad {a} * {b}"
        );
    }
    for (a, b) in [(RAY, RAY), (RAY / 2, RAY / 2), (3 * RAY / 2, 5 * RAY / 4)] {
        assert_eq!(
            (Ray(a) * Ray(b)).raw(),
            mul_div_ref(a, b, RAY),
            "ray {a} * {b}"
        );
    }
}

// ----------------------------------------------------------------- operators

#[test]
fn addition_and_subtraction_saturate() {
    assert_eq!(
        Wad::from_integer(2) + Wad::from_integer(3),
        Wad::from_integer(5)
    );
    assert_eq!(Wad::from_integer(2) - Wad::from_integer(3), Wad::ZERO);
    // Wrapping here would turn a small shortfall into an enormous balance.
    assert_eq!(Wad(1) - Wad(2), Wad::ZERO);
    assert_eq!(Wad(u128::MAX) + Wad(u128::MAX), Wad(u128::MAX));
}

#[test]
fn division_by_zero_is_zero_not_a_panic() {
    assert_eq!(Wad::from_integer(1) / Wad::ZERO, Wad::ZERO);
    assert_eq!(Ray::ONE / Ray::ZERO, Ray::ZERO);
}

#[test]
fn basis_points_take_a_share() {
    let v = Wad::from_integer(30_000);
    assert_eq!(v * Bps(8_500), Wad::from_integer(25_500));
    assert_eq!(v * Bps::ONE_HUNDRED_PERCENT, v);
    assert_eq!(v * Bps::ZERO, Wad::ZERO);
    // 30bps of 1000 is 3.
    assert_eq!(Wad::from_integer(1_000) * Bps(30), Wad::from_integer(3));
}

#[test]
fn amounts_sum() {
    let total: Wad = [
        Wad::from_integer(1),
        Wad::from_integer(2),
        Wad::from_integer(3),
    ]
    .into_iter()
    .sum();
    assert_eq!(total, Wad::from_integer(6));
}

// --------------------------------------------------------------- cross-scale

#[test]
fn scales_convert_both_ways() {
    assert_eq!(Wad::ONE.to_ray(), Ray::ONE);
    assert_eq!(Ray::ONE.to_wad(), Wad::ONE);
    assert_eq!(Wad::from_integer(7).to_ray().to_wad(), Wad::from_integer(7));
}

#[test]
fn a_ray_rate_applies_to_a_wad_amount() {
    // Half of 1000 is 500, and the result is an amount rather than a rate.
    let amount = Wad::from_integer(1_000);
    assert_eq!(amount.mul_ray(Ray(RAY / 2)), Wad::from_integer(500));
    assert_eq!(amount.mul_ray(Ray::ONE), amount);
    assert_eq!(amount.mul_ray(Ray::ZERO), Wad::ZERO);
}

// ---------------------------------------------------------------- compounding

#[test]
fn compounding_matches_repeated_application() {
    // 1% per tick for 5 ticks.
    let rate = Ray(RAY / 100);
    let got = Wad::from_integer(1_000).compound(rate, 5);
    let want = 1_000.0 * 1.01f64.powi(5);
    let drift = (got.to_f64() - want).abs() / want;
    assert!(drift < 1e-9, "got {}, want {want}", got.to_f64());
}

#[test]
fn compounding_is_a_no_op_at_zero() {
    let d = Wad::from_integer(500);
    assert_eq!(d.compound(Ray::ZERO, 100), d);
    assert_eq!(d.compound(Ray(RAY / 100), 0), d);
}

#[test]
fn a_rate_per_tick_divides_the_annual_figure() {
    let annual = Ray(RAY / 20); // 5%
    let hourly = Ray::per_tick_from_annual(annual, 365 * 24);
    assert_eq!(hourly.raw(), annual.raw() / (365 * 24));
    assert_eq!(Ray::per_tick_from_annual(annual, 0), Ray::ZERO);
}

#[test]
fn ray_powers_behave() {
    assert_eq!(Ray::ONE.pow(1_000), Ray::ONE);
    assert_eq!(Ray(2 * RAY).pow(3), Ray(8 * RAY));
    assert_eq!(Ray(2 * RAY).pow(0), Ray::ONE);
}

// ---------------------------------------------------------------------- bps

#[test]
fn the_aave_bonus_encoding_converts_both_ways() {
    // Aave publishes 10_500 for a 5% bonus.
    assert_eq!(Bps::from_factor(10_500), Some(Bps(500)));
    assert_eq!(Bps(500).to_factor(), 10_500);
    assert_eq!(Bps::from_factor(10_000), Some(Bps::ZERO));
    // Below 100% would be a negative bonus.
    assert_eq!(Bps::from_factor(9_500), None);
}

#[test]
fn a_ratio_comes_back_in_basis_points() {
    let coll = Wad::from_integer(30_000);
    let debt = Wad::from_integer(24_000);
    assert_eq!(coll.ratio_bps(debt), Some(Bps(12_500)), "1.25x");
    assert_eq!(debt.ratio_bps(coll), Some(Bps(8_000)), "0.80x");
    // Undefined rather than zero.
    assert_eq!(coll.ratio_bps(Wad::ZERO), None);
}

// ------------------------------------------------------------------ ordering

#[test]
fn amounts_compare() {
    assert!(Wad::from_integer(2) > Wad::from_integer(1));
    assert_eq!([Wad(3), Wad(1), Wad(2)].iter().max(), Some(&Wad(3)));
}
