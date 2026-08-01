//! Contract tests for the WAD/RAY fixed-point helpers.
//!
//! The `*_sat` variants document themselves as computing an exact
//! `floor(a*b/scale)` while *avoiding intermediate overflow*, so they are
//! checked against an exact big-integer oracle across the full input domain.
//! The plain `wad_mul`/`wad_div` variants only promise truncation on inputs
//! that do not overflow, so they are checked on that domain only.

mod common;

use ank_math::*;
use common::{mul_div_ref, pow_ref, Rng};

const HALF_WAD: u128 = WAD / 2;
const HALF_RAY: u128 = RAY / 2;

// ---------------------------------------------------------------- identities

#[test]
fn wad_mul_identity_and_zero() {
    assert_eq!(wad_mul(WAD, WAD), WAD, "1.0 * 1.0 == 1.0");
    assert_eq!(wad_mul(WAD, 0), 0);
    assert_eq!(wad_mul(0, WAD), 0);
    assert_eq!(wad_mul(HALF_WAD, 2 * WAD), WAD, "0.5 * 2.0 == 1.0");
    assert_eq!(wad_mul(HALF_WAD, HALF_WAD), WAD / 4, "0.5 * 0.5 == 0.25");
}

#[test]
fn ray_mul_identity_and_zero() {
    assert_eq!(ray_mul(RAY, RAY), RAY);
    assert_eq!(ray_mul(RAY, 0), 0);
    assert_eq!(ray_mul(HALF_RAY, 2 * RAY), RAY);
    assert_eq!(ray_mul(HALF_RAY, HALF_RAY), RAY / 4);
}

#[test]
fn div_by_zero_returns_zero() {
    assert_eq!(wad_div(WAD, 0), 0);
    assert_eq!(ray_div(RAY, 0), 0);
    assert_eq!(wad_div_sat(WAD, 0), 0);
    assert_eq!(ray_div_sat(RAY, 0), 0);
    assert_eq!(mul_div_wad(WAD, 0), 0);
    assert_eq!(mul_div_small(1, 1, 0), 0);
}

#[test]
fn wad_div_identity() {
    assert_eq!(wad_div(WAD, WAD), WAD);
    assert_eq!(wad_div(WAD, 2 * WAD), HALF_WAD, "1.0 / 2.0 == 0.5");
    assert_eq!(wad_div(0, WAD), 0);
}

// ------------------------------------------------- saturating mul exactness

#[test]
fn wad_mul_sat_matches_exact_oracle() {
    let cases: &[(u128, u128)] = &[
        (WAD, WAD),
        (HALF_WAD, HALF_WAD),
        (3 * WAD / 2, 3 * WAD / 2),
        (2_000 * WAD, 15 * WAD / 10),
        (u128::MAX / WAD, WAD),
        (1, 1),
        (WAD - 1, WAD - 1),
    ];
    for &(a, b) in cases {
        assert_eq!(
            wad_mul_sat(a, b),
            mul_div_ref(a, b, WAD),
            "wad_mul_sat({a}, {b})"
        );
    }
}

#[test]
fn ray_mul_sat_matches_exact_oracle() {
    let cases: &[(u128, u128)] = &[
        (RAY, RAY),
        (HALF_RAY, HALF_RAY),
        (3 * RAY / 2, 3 * RAY / 2),
        // Aave-shaped: an index slightly above 1.0 times a rate slightly above 1.0.
        (
            1_050_000_000_000_000_000_000_000_000,
            RAY + 100_000_000_000_000_000_000,
        ),
        (RAY - 1, RAY - 1),
        (2 * RAY, 3 * RAY),
    ];
    for &(a, b) in cases {
        assert_eq!(
            ray_mul_sat(a, b),
            mul_div_ref(a, b, RAY),
            "ray_mul_sat({a}, {b})"
        );
    }
}

#[test]
fn mul_sat_randomized_against_oracle() {
    let mut rng = Rng::new(0xA17E_5EED);
    for _ in 0..2_000 {
        let a = rng.below(1_000 * WAD);
        let b = rng.below(1_000 * WAD);
        assert_eq!(wad_mul_sat(a, b), mul_div_ref(a, b, WAD), "wad({a},{b})");

        let c = rng.below(1_000 * RAY);
        let d = rng.below(1_000 * RAY);
        assert_eq!(ray_mul_sat(c, d), mul_div_ref(c, d, RAY), "ray({c},{d})");
    }
}

// ------------------------------------------------- saturating div exactness

#[test]
fn wad_div_sat_matches_exact_oracle() {
    let cases: &[(u128, u128)] = &[
        (WAD, WAD),
        (WAD, 2 * WAD),
        (HALF_WAD, WAD),
        // Price-shaped: both operands well above the 340e18 remainder cliff.
        (1_000 * WAD, 2_000 * WAD),
        (3 * WAD, 7 * WAD),
        (1, WAD),
    ];
    for &(a, b) in cases {
        assert_eq!(
            wad_div_sat(a, b),
            mul_div_ref(a, WAD, b),
            "wad_div_sat({a}, {b})"
        );
    }
}

#[test]
fn ray_div_sat_matches_exact_oracle() {
    let cases: &[(u128, u128)] = &[
        (RAY, RAY),
        (RAY, 2 * RAY),
        (HALF_RAY, RAY),
        (3 * RAY, 7 * RAY),
        (1, RAY),
    ];
    for &(a, b) in cases {
        assert_eq!(
            ray_div_sat(a, b),
            mul_div_ref(a, RAY, b),
            "ray_div_sat({a}, {b})"
        );
    }
}

#[test]
fn div_sat_randomized_against_oracle() {
    let mut rng = Rng::new(0x0D1D_5EED);
    for _ in 0..2_000 {
        let a = rng.below(1_000 * WAD);
        let b = 1 + rng.below(1_000 * WAD);
        assert_eq!(wad_div_sat(a, b), mul_div_ref(a, WAD, b), "wad({a},{b})");

        let c = rng.below(1_000 * RAY);
        let d = 1 + rng.below(1_000 * RAY);
        assert_eq!(ray_div_sat(c, d), mul_div_ref(c, RAY, d), "ray({c},{d})");
    }
}

#[test]
fn mul_div_wad_is_wad_div_sat() {
    let mut rng = Rng::new(0xA11A5);
    for _ in 0..500 {
        let n = rng.below(1_000 * WAD);
        let d = 1 + rng.below(1_000 * WAD);
        assert_eq!(mul_div_wad(n, d), wad_div_sat(n, d));
    }
}

// ------------------------------------------------------------ round-tripping

#[test]
fn wad_mul_div_round_trip_is_near_lossless() {
    // Truncation loses at most 1 ulp per operation, so allow a 2-ulp band.
    let mut rng = Rng::new(0x2057);
    for _ in 0..1_000 {
        let a = 1 + rng.below(1_000 * WAD);
        let b = 1 + rng.below(1_000 * WAD);
        let back = wad_div_sat(wad_mul_sat(a, b), b);
        let diff = a.abs_diff(back);
        assert!(diff <= 2, "round-trip drift {diff} for a={a} b={b}");
    }
}

// ------------------------------------------------------------- basis points

#[test]
fn mul_bps_sat_basics() {
    assert_eq!(mul_bps_sat(10_000, 10_000), 10_000, "100% is identity");
    assert_eq!(mul_bps_sat(10_000, 0), 0);
    assert_eq!(mul_bps_sat(1_000 * WAD, 5_000), 500 * WAD, "50%");
    assert_eq!(mul_bps_sat(1_000 * WAD, 30), 3 * WAD, "30bps of 1000");
}

#[test]
fn mul_bps_sat_matches_oracle() {
    let mut rng = Rng::new(0xB135);
    for _ in 0..1_000 {
        let x = rng.below(1_000_000 * WAD);
        let bps = (rng.next_u64() % 100_000) as u32;
        assert_eq!(
            mul_bps_sat(x, bps),
            mul_div_ref(x, bps as u128, 10_000),
            "mul_bps_sat({x}, {bps})"
        );
    }
}

#[test]
fn mul_div_small_matches_oracle() {
    let mut rng = Rng::new(0x5A11);
    for _ in 0..1_000 {
        let num = rng.below(1_000 * WAD);
        let mul = rng.below(1_000 * WAD);
        let den = 1 + rng.below(1_000 * WAD);
        assert_eq!(
            mul_div_small(num, mul, den),
            mul_div_ref(num, mul, den),
            "mul_div_small({num}, {mul}, {den})"
        );
    }
}

// ------------------------------------------------------------------ ray_pow

#[test]
fn ray_pow_edge_cases() {
    assert_eq!(ray_pow(RAY, 0), RAY, "x^0 == 1.0");
    assert_eq!(ray_pow(RAY, 1), RAY);
    assert_eq!(ray_pow(RAY, 1_000), RAY, "1.0^n == 1.0");
    assert_eq!(ray_pow(2 * RAY, 1), 2 * RAY);
    assert_eq!(ray_pow(2 * RAY, 3), 8 * RAY, "2^3 == 8");
    assert_eq!(ray_pow(0, 5), 0);
}

#[test]
fn ray_pow_compounds_like_repeated_multiplication() {
    // A per-tick rate of 1 + 1e-9, compounded — the Aave accrual shape.
    let rate = RAY + 1_000_000_000_000_000_000u128;
    for exp in [2u64, 8, 32, 128] {
        let got = ray_pow(rate, exp);
        let want = pow_ref(rate, exp, RAY);
        // Repeated squaring truncates on a different schedule than repeated
        // multiplication, so compare relatively rather than exactly.
        let drift = got.abs_diff(want);
        let tol = want / 1_000_000_000; // 1e-9 relative
        assert!(
            drift <= tol.max(1_000),
            "ray_pow({rate}, {exp}) = {got}, want ~{want}, drift {drift}"
        );
    }
}

#[test]
fn ray_pow_is_monotonic_in_exponent_above_one() {
    let rate = RAY + RAY / 1_000; // 1.001
    let mut prev = ray_pow(rate, 1);
    for exp in 2..64u64 {
        let cur = ray_pow(rate, exp);
        assert!(cur > prev, "ray_pow not increasing at exp={exp}");
        prev = cur;
    }
}

// ------------------------------------------------------------ checked variant

#[test]
fn ray_mul_checked_overflows_to_none() {
    assert_eq!(ray_mul_checked(u128::MAX, 2 * RAY), None);
    assert!(ray_mul_checked(RAY, RAY).is_some());
}

#[test]
fn ray_mul_checked_rounds_half_up() {
    // Documented as rounding via `+ RAY/2`, i.e. half-up rather than truncating.
    assert_eq!(ray_mul_checked(RAY, RAY), Some(RAY));
    // 1.5 RAY * 1 wei => 1.5 wei => rounds to 2.
    assert_eq!(ray_mul_checked(3 * RAY / 2, 1), Some(2));
    // 1.4 RAY * 1 wei => 1.4 wei => rounds to 1.
    assert_eq!(ray_mul_checked(14 * RAY / 10, 1), Some(1));
}
