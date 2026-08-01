//! Contract tests for the tick, liquidity and sqrt-price modules.

mod common;

use ank_math::liquidity_math::*;
use ank_math::sqrt_price_math::*;
use ank_math::tick_math::*;
use ank_math::{MAX_TICK, MIN_TICK, Q96};
use common::Rng;

use ank_math::{MAX_REPRESENTABLE_TICK, MAX_SQRT_RATIO};

// ----------------------------------------------------------------- tick math

#[test]
fn tick_bounds_are_rejected() {
    assert!(get_sqrt_ratio_at_tick(MIN_TICK - 1).is_err());
    assert!(get_sqrt_ratio_at_tick(MAX_TICK + 1).is_err());
    assert!(get_sqrt_ratio_at_tick(MIN_TICK).is_ok());
}

#[test]
fn zero_tick_is_q96() {
    // 1.0001^0 == 1, so sqrtPriceX96 == Q96 exactly.
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    assert_eq!(sp, Q96);
    assert_eq!(get_tick_at_sqrt_ratio(Q96).unwrap(), 0);
}

#[test]
fn sqrt_ratio_is_strictly_increasing_in_tick() {
    let mut prev = get_sqrt_ratio_at_tick(-100_000).unwrap();
    for tick in (-99_000..=400_000).step_by(1_000) {
        let cur = get_sqrt_ratio_at_tick(tick).unwrap();
        assert!(cur > prev, "sqrt ratio not increasing at tick {tick}");
        prev = cur;
    }
}

#[test]
fn tick_round_trips_within_one_tick() {
    // f64 ln/pow means the round trip is approximate; it must stay within 1 tick.
    for tick in (-400_000..=400_000).step_by(997) {
        let sp = get_sqrt_ratio_at_tick(tick).unwrap();
        let back = get_tick_at_sqrt_ratio(sp).unwrap();
        assert!(
            (back - tick).abs() <= 1,
            "tick {tick} round-tripped to {back}"
        );
    }
}

#[test]
fn zero_sqrt_ratio_is_rejected() {
    assert!(get_tick_at_sqrt_ratio(0).is_err());
}

#[test]
fn max_representable_tick_is_where_saturation_starts() {
    // Just below the cliff the value is a real sqrt price...
    let below = get_sqrt_ratio_at_tick(MAX_REPRESENTABLE_TICK - 1).unwrap();
    assert!(
        below < MAX_SQRT_RATIO,
        "tick {} should still be representable, got saturated value",
        MAX_REPRESENTABLE_TICK - 1
    );
    // ...and past it everything saturates at the documented ceiling.
    for tick in [MAX_REPRESENTABLE_TICK + 1, 600_000, MAX_TICK] {
        assert_eq!(
            get_sqrt_ratio_at_tick(tick).unwrap(),
            MAX_SQRT_RATIO,
            "tick {tick} should saturate at MAX_SQRT_RATIO"
        );
    }
}

#[test]
fn full_range_position_still_works() {
    // tick ±887272 is the standard full-range LP position; it must not error.
    let lower = get_sqrt_ratio_at_tick(MIN_TICK).unwrap();
    let upper = get_sqrt_ratio_at_tick(MAX_TICK).unwrap();
    assert!(lower < upper);
    let l = get_liquidity_for_amount1(lower, upper, 10u128.pow(18));
    assert!(l > 0, "full-range position should take liquidity");
}

// ------------------------------------------------------------ liquidity math

#[test]
fn liquidity_is_zero_for_degenerate_range() {
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    assert_eq!(get_liquidity_for_amount0(sp, sp, 1_000), 0);
    assert_eq!(get_liquidity_for_amount1(sp, sp, 1_000), 0);
}

#[test]
fn liquidity_arg_order_does_not_matter() {
    let a = get_sqrt_ratio_at_tick(-1_000).unwrap();
    let b = get_sqrt_ratio_at_tick(1_000).unwrap();
    assert_eq!(
        get_liquidity_for_amount0(a, b, 10_000),
        get_liquidity_for_amount0(b, a, 10_000)
    );
    assert_eq!(
        get_liquidity_for_amount1(a, b, 10_000),
        get_liquidity_for_amount1(b, a, 10_000)
    );
    assert_eq!(
        get_amount0_for_liquidity(a, b, 10_000),
        get_amount0_for_liquidity(b, a, 10_000)
    );
    assert_eq!(
        get_amount1_for_liquidity(a, b, 10_000),
        get_amount1_for_liquidity(b, a, 10_000)
    );
}

#[test]
fn amount0_round_trips_through_liquidity() {
    let a = get_sqrt_ratio_at_tick(-5_000).unwrap();
    let b = get_sqrt_ratio_at_tick(5_000).unwrap();
    for amount0 in [1_000u128, 1_000_000, 10u128.pow(18), 10u128.pow(24)] {
        let l = get_liquidity_for_amount0(a, b, amount0);
        let back = get_amount0_for_liquidity(a, b, l);
        // Truncation only ever loses value; never gain.
        assert!(back <= amount0, "amount0 grew: {amount0} -> {back}");
        let lost = amount0 - back;
        assert!(
            lost <= amount0 / 1_000_000 + 2,
            "lost {lost} of {amount0} in round trip"
        );
    }
}

#[test]
fn amount1_round_trips_through_liquidity() {
    let a = get_sqrt_ratio_at_tick(-5_000).unwrap();
    let b = get_sqrt_ratio_at_tick(5_000).unwrap();
    for amount1 in [1_000u128, 1_000_000, 10u128.pow(18), 10u128.pow(24)] {
        let l = get_liquidity_for_amount1(a, b, amount1);
        let back = get_amount1_for_liquidity(a, b, l);
        assert!(back <= amount1, "amount1 grew: {amount1} -> {back}");
        let lost = amount1 - back;
        assert!(
            lost <= amount1 / 1_000_000 + 2,
            "lost {lost} of {amount1} in round trip"
        );
    }
}

#[test]
fn liquidity_for_amounts_picks_the_binding_side() {
    let lower = get_sqrt_ratio_at_tick(-5_000).unwrap();
    let upper = get_sqrt_ratio_at_tick(5_000).unwrap();
    let mid = get_sqrt_ratio_at_tick(0).unwrap();

    // Price below range: only token0 is used.
    let below = get_liquidity_for_amounts(lower - 1, lower, upper, 10_000, 999_999);
    assert_eq!(below, get_liquidity_for_amount0(lower, upper, 10_000));

    // Price above range: only token1 is used.
    let above = get_liquidity_for_amounts(upper + 1, lower, upper, 999_999, 10_000);
    assert_eq!(above, get_liquidity_for_amount1(lower, upper, 10_000));

    // In range: the smaller of the two sides binds.
    let inside = get_liquidity_for_amounts(mid, lower, upper, 10u128.pow(18), 10u128.pow(18));
    let l0 = get_liquidity_for_amount0(mid, upper, 10u128.pow(18));
    let l1 = get_liquidity_for_amount1(lower, mid, 10u128.pow(18));
    assert_eq!(inside, l0.min(l1));
}

#[test]
fn liquidity_scales_monotonically_with_amount() {
    let a = get_sqrt_ratio_at_tick(-2_000).unwrap();
    let b = get_sqrt_ratio_at_tick(2_000).unwrap();
    let mut prev = 0u128;
    for k in 1..50u128 {
        let l = get_liquidity_for_amount0(a, b, k * 10u128.pow(18));
        assert!(l > prev, "liquidity not increasing at k={k}");
        prev = l;
    }
}

// ----------------------------------------------------------- sqrt price math

#[test]
fn zero_liquidity_leaves_price_unchanged() {
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    assert_eq!(get_next_sqrt_price_from_input(sp, 0, 1_000, true), sp);
    assert_eq!(get_next_sqrt_price_from_input(sp, 0, 1_000, false), sp);
    assert_eq!(get_next_sqrt_price_from_output(sp, 0, 1_000, true), sp);
    assert_eq!(get_next_sqrt_price_from_output(sp, 0, 1_000, false), sp);
}

#[test]
fn input_moves_price_in_the_right_direction() {
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    let liq = 10u128.pow(24);

    // Selling token0 into the pool pushes the price down.
    let down = get_next_sqrt_price_from_input(sp, liq, 10u128.pow(18), true);
    assert!(down < sp, "zero_for_one input should lower sqrt price");

    // Selling token1 pushes it up.
    let up = get_next_sqrt_price_from_input(sp, liq, 10u128.pow(18), false);
    assert!(up > sp, "one_for_zero input should raise sqrt price");
}

#[test]
fn output_moves_price_in_the_right_direction() {
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    let liq = 10u128.pow(24);

    let down = get_next_sqrt_price_from_output(sp, liq, 10u128.pow(18), true);
    assert!(down < sp);

    let up = get_next_sqrt_price_from_output(sp, liq, 10u128.pow(18), false);
    assert!(up > sp);
}

#[test]
fn larger_input_moves_price_further() {
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    let liq = 10u128.pow(24);
    let mut prev = sp;
    for k in 1..30u128 {
        let next = get_next_sqrt_price_from_input(sp, liq, k * 10u128.pow(18), true);
        assert!(next < prev, "price should keep falling at k={k}");
        prev = next;
    }
}

#[test]
fn deeper_liquidity_means_less_slippage() {
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    let amount = 10u128.pow(20);
    let shallow = get_next_sqrt_price_from_input(sp, 10u128.pow(22), amount, true);
    let deep = get_next_sqrt_price_from_input(sp, 10u128.pow(26), amount, true);
    assert!(
        deep > shallow,
        "deeper liquidity should move the price less"
    );
}

#[test]
fn amount_deltas_are_symmetric_in_argument_order() {
    let a = get_sqrt_ratio_at_tick(-3_000).unwrap();
    let b = get_sqrt_ratio_at_tick(3_000).unwrap();
    let liq = 10u128.pow(22);
    assert_eq!(get_amount0_delta(a, b, liq), get_amount0_delta(b, a, liq));
    assert_eq!(get_amount1_delta(a, b, liq), get_amount1_delta(b, a, liq));
}

#[test]
fn amount_deltas_are_zero_across_an_empty_range() {
    let sp = get_sqrt_ratio_at_tick(1_234).unwrap();
    let liq = 10u128.pow(22);
    assert_eq!(get_amount0_delta(sp, sp, liq), 0);
    assert_eq!(get_amount1_delta(sp, sp, liq), 0);
}

#[test]
fn stepping_by_input_then_reading_delta_is_consistent() {
    // Moving the price with `amount_in` of token1 should imply an amount1
    // delta of about that same size.
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    let liq = 10u128.pow(24);
    let mut rng = Rng::new(0xC0FFEE);
    for _ in 0..200 {
        let amount_in = 1 + rng.below(10u128.pow(20));
        let next = get_next_sqrt_price_from_input(sp, liq, amount_in, false);
        let delta1 = get_amount1_delta(sp, next, liq);
        let drift = amount_in.abs_diff(delta1);
        assert!(
            drift <= amount_in / 1_000_000 + 2,
            "amount_in {amount_in} vs delta1 {delta1}"
        );
    }
}

#[test]
fn output_step_never_underflows_below_one() {
    let sp = get_sqrt_ratio_at_tick(0).unwrap();
    // An absurd output request must floor at 1, not wrap.
    let next = get_next_sqrt_price_from_output(sp, 1_000, u128::MAX / Q96, true);
    assert!(next >= 1);
}
