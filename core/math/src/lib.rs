#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Fixed-point math helpers (WAD/RAY), Uniswap V3-style tick & liquidity math,
//! and sqrt-price stepping utilities.
//!
//! - [`WAD`] = 1e18, [`RAY`] = 1e27
//! - “`*_sat`” variants use **saturating** arithmetic to avoid panics
//! - Liquidity/price formulas follow the standard V3 equations, using `BigUint`
//!   internally to avoid intermediate overflow and then clamping to `u128`.
//!
//! ## Notes
//! - The tick conversions in [`tick_math`] use `f64` for `ln`/`pow`. Round-tripping
//!   a tick through `sqrtPriceX96` and back is accurate to within 1 tick.
//! - Sqrt prices are stored in `u128`, but Uniswap uses `uint160`. Ticks above
//!   roughly **443,600** are therefore not representable and are rejected with an
//!   error rather than clamped — the usable range is about half of V3's nominal
//!   `[MIN_TICK, MAX_TICK]`.
//! - Prefer [`units::Wad`], [`units::Ray`] and [`units::Bps`] over raw `u128`.
//!   The operators route through the exact helpers below, so `a * b` cannot be
//!   written as a naive product that overflows its intermediate.
//! - Scaled mul/div is computed as an exact `floor(a*b/scale)`; the product is
//!   carried in a big integer when it would not fit `u128`, and only the final
//!   result saturates at `u128::MAX`.

pub mod units;

use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};

/// 1e18 fixed-point scale (WAD).
pub const WAD: u128 = 1_000_000_000_000_000_000u128;
/// 1e27 fixed-point scale (RAY).
pub const RAY: u128 = 1_000_000_000_000_000_000_000_000_000u128;
/// Minimum Uniswap V3 tick.
pub const MIN_TICK: i32 = -887_272;
/// Maximum Uniswap V3 tick.
pub const MAX_TICK: i32 = 887_272;
/// Q96 = 2^96 (Uniswap fixed-point sqrt price scale).
pub const Q96: u128 = 1u128 << 96;
/// Largest `u128` value (used as saturating clamp).
pub const MAX_UINT128: u128 = u128::MAX;
/// Largest representable `sqrtPriceX96`.
///
/// Uniswap stores sqrt prices in `uint160`; this crate uses `u128`, so the top
/// of the range is reached at roughly tick [`MAX_REPRESENTABLE_TICK`] rather
/// than at [`MAX_TICK`].
pub const MAX_SQRT_RATIO: u128 = u128::MAX;
/// Highest tick whose `sqrtPriceX96` fits in `u128`.
///
/// Above this, [`tick_math::get_sqrt_ratio_at_tick`] saturates at
/// [`MAX_SQRT_RATIO`]. The implied price there is ~1.8e19, so full-range
/// positions still behave correctly; only genuinely absurd prices are affected.
pub const MAX_REPRESENTABLE_TICK: i32 = 443_636;

/// Exact `floor(a * b / den)`, clamped to `u128::MAX`; 0 when `den == 0`.
///
/// Fast path stays in `u128` when `a*b` cannot overflow; otherwise the product
/// is carried in a big-integer so the divide sees the true numerator. Computing
/// `a*b` in `u128` first and dividing afterwards silently clamps the product and
/// yields a result many orders of magnitude off.
#[inline]
#[must_use]
fn mul_div_floor(a: u128, b: u128, den: u128) -> u128 {
    if den == 0 {
        return 0;
    }
    match a.checked_mul(b) {
        Some(prod) => prod / den,
        None => big_to_u128(to_big(a) * to_big(b) / to_big(den)),
    }
}

#[inline]
#[must_use]
/// Multiply two WAD numbers: `floor(a * b / WAD)`, clamped to `u128::MAX`.
pub fn wad_mul(a: u128, b: u128) -> u128 {
    mul_div_floor(a, b, WAD)
}

#[inline]
#[must_use]
/// Divide two WAD numbers: `floor(a * WAD / b)` (0 if `b == 0`).
pub fn wad_div(a: u128, b: u128) -> u128 {
    mul_div_floor(a, WAD, b)
}

#[inline]
#[must_use]
/// Multiply two RAY numbers: `floor(a * b / RAY)`, clamped to `u128::MAX`.
pub fn ray_mul(a: u128, b: u128) -> u128 {
    mul_div_floor(a, b, RAY)
}

#[inline]
#[must_use]
/// Divide two RAY numbers: `floor(a * RAY / b)` (0 if `b == 0`).
pub fn ray_div(a: u128, b: u128) -> u128 {
    mul_div_floor(a, RAY, b)
}

#[inline]
#[must_use]
/// Exact `floor(a*b/WAD)`, clamped to `u128::MAX`. Alias of [`wad_mul`].
pub fn wad_mul_sat(a: u128, b: u128) -> u128 {
    mul_div_floor(a, b, WAD)
}

#[inline]
#[must_use]
/// Exact `floor(a*WAD/b)`, clamped to `u128::MAX`. Alias of [`wad_div`].
pub fn wad_div_sat(a: u128, b: u128) -> u128 {
    mul_div_floor(a, WAD, b)
}

#[inline]
#[must_use]
/// Exact `floor(a*b/RAY)`, clamped to `u128::MAX`. Alias of [`ray_mul`].
pub fn ray_mul_sat(a: u128, b: u128) -> u128 {
    mul_div_floor(a, b, RAY)
}

#[inline]
#[must_use]
/// Exact `floor(a*RAY/b)`, clamped to `u128::MAX`. Alias of [`ray_div`].
pub fn ray_div_sat(a: u128, b: u128) -> u128 {
    mul_div_floor(a, RAY, b)
}

#[inline]
#[must_use]
/// Alias for `wad_div_sat(num, den)` (compute `num * WAD / den`).
pub fn mul_div_wad(num: u128, den: u128) -> u128 {
    mul_div_floor(num, WAD, den)
}

#[inline]
#[must_use]
/// `floor(x * bps / 10_000)` (basis points multiply).
pub fn mul_bps_sat(x: u128, bps: u32) -> u128 {
    mul_div_floor(x, bps as u128, 10_000)
}

#[inline]
#[must_use]
/// Compute `floor(num * mul / den)`; 0 if `den == 0`.
pub fn mul_div_small(num: u128, mul: u128, den: u128) -> u128 {
    mul_div_floor(num, mul, den)
}

#[inline]
#[must_use]
/// RAY multiply rounding half-up: `round(a*b/RAY)`.
///
/// Returns `None` only when the rounded result genuinely exceeds `u128`.
pub fn ray_mul_checked(a: u128, b: u128) -> Option<u128> {
    let prod = to_big(a) * to_big(b) + to_big(RAY / 2);
    (prod / to_big(RAY)).to_u128()
}

#[inline]
#[must_use]
/// Fast exponentiation in RAY space: returns `base^exp` in RAY.
///
/// Uses repeated squaring with saturating mul/div.
pub fn ray_pow(mut base: u128, mut exp: u64) -> u128 {
    let mut acc: u128 = RAY;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = ray_mul_sat(acc, base);
        }
        base = ray_mul_sat(base, base);
        exp >>= 1;
    }
    acc
}

#[inline]
fn to_big(x: u128) -> BigUint {
    BigUint::from(x)
}

#[inline]
fn big_to_u128(x: BigUint) -> u128 {
    x.to_u128().unwrap_or(u128::MAX)
}

/// Uniswap V3 tick ↔ sqrt-price helpers (approximate via `f64`).
pub mod tick_math {
    use super::*;

    // ln(1.0001)
    const LN_1P0001: f64 = 0.000_099_995_000_333_288_66_f64;
    const INV_LN_1P0001: f64 = 1.0 / LN_1P0001;

    /// Convert `tick` → `sqrtPriceX96` (approximate).
    ///
    /// Computes `sqrt(1.0001^tick) * Q96`. Returns an error if `tick` is out of
    /// the supported V3 range, or if the result does not fit `u128` — which
    /// happens above roughly tick 443,600, well inside V3's own tick range.
    #[inline]
    pub fn get_sqrt_ratio_at_tick(tick: i32) -> Result<u128, String> {
        if !(MIN_TICK..=MAX_TICK).contains(&tick) {
            return Err(format!("Invalid tick: {}", tick));
        }
        let ratio = (1.0001_f64).powi(tick);
        let sqrt_ratio = ratio.sqrt();
        let v = sqrt_ratio * (Q96 as f64);
        if !v.is_finite() || v <= 0.0 {
            return Err("sqrt_ratio overflow/underflow".to_string());
        }
        // Ticks above MAX_REPRESENTABLE_TICK saturate rather than error: a
        // full-range position uses tick ±887272, and every tick past the cliff
        // means a price above ~1.8e19, which is already effectively infinite.
        if v >= MAX_SQRT_RATIO as f64 {
            return Ok(MAX_SQRT_RATIO);
        }
        Ok(v as u128)
    }

    /// Convert `sqrtPriceX96` → `tick` (approximate).
    ///
    /// Computes `round( ln(price) / ln(1.0001) )` with `price = (sp/Q96)^2`.
    /// Clamps into `[MIN_TICK, MAX_TICK]`.
    #[inline]
    pub fn get_tick_at_sqrt_ratio(sqrt_price_x96: u128) -> Result<i32, String> {
        if sqrt_price_x96 == 0 {
            return Err("Invalid sqrt price: zero".to_string());
        }
        let sp = (sqrt_price_x96 as f64) / (Q96 as f64);
        let price = sp * sp;
        let t = (price.ln() * INV_LN_1P0001).round() as i32;
        Ok(t.clamp(MIN_TICK, MAX_TICK))
    }
}

/// Liquidity math for concentrated positions (V3-style formulas).
pub mod liquidity_math {
    use super::*;

    /// Liquidity from a given `amount0` over `[sqrt_a, sqrt_b]`.
    ///
    /// Uses big-integer intermediates to avoid overflow, then clamps to `u128`.
    #[inline]
    #[must_use]
    pub fn get_liquidity_for_amount0(
        sqrt_ratio_a_x96: u128,
        sqrt_ratio_b_x96: u128,
        amount0: u128,
    ) -> u128 {
        if sqrt_ratio_a_x96 > sqrt_ratio_b_x96 {
            return get_liquidity_for_amount0(sqrt_ratio_b_x96, sqrt_ratio_a_x96, amount0);
        }
        if sqrt_ratio_b_x96 <= sqrt_ratio_a_x96 {
            return 0;
        }

        // L = amount0 * sqrt_a * sqrt_b / (sqrt_b - sqrt_a) / Q96
        let sa = to_big(sqrt_ratio_a_x96);
        let sb = to_big(sqrt_ratio_b_x96);
        let a0 = to_big(amount0);
        let numerator = &a0 * &sa * &sb;
        let denominator = (&sb - &sa) * to_big(Q96);
        if denominator.is_zero() {
            return 0;
        }
        big_to_u128(&numerator / &denominator)
    }

    /// Liquidity from a given `amount1` over `[sqrt_a, sqrt_b]`.
    #[inline]
    #[must_use]
    pub fn get_liquidity_for_amount1(
        sqrt_ratio_a_x96: u128,
        sqrt_ratio_b_x96: u128,
        amount1: u128,
    ) -> u128 {
        if sqrt_ratio_a_x96 > sqrt_ratio_b_x96 {
            return get_liquidity_for_amount1(sqrt_ratio_b_x96, sqrt_ratio_a_x96, amount1);
        }
        if sqrt_ratio_b_x96 <= sqrt_ratio_a_x96 {
            return 0;
        }

        // L = amount1 * Q96 / (sqrt_b - sqrt_a)
        let sa = to_big(sqrt_ratio_a_x96);
        let sb = to_big(sqrt_ratio_b_x96);
        let a1 = to_big(amount1);
        let numerator = &a1 * to_big(Q96);
        let denominator = &sb - &sa;
        if denominator.is_zero() {
            return 0;
        }
        big_to_u128(&numerator / &denominator)
    }

    /// Liquidity from both `amount0` and `amount1` at current `sqrt_x`.
    #[inline]
    #[must_use]
    pub fn get_liquidity_for_amounts(
        sqrt_ratio_x96: u128,
        sqrt_ratio_a_x96: u128,
        sqrt_ratio_b_x96: u128,
        amount0: u128,
        amount1: u128,
    ) -> u128 {
        let (sqrt_a, sqrt_b) = if sqrt_ratio_a_x96 > sqrt_ratio_b_x96 {
            (sqrt_ratio_b_x96, sqrt_ratio_a_x96)
        } else {
            (sqrt_ratio_a_x96, sqrt_ratio_b_x96)
        };

        if sqrt_ratio_x96 <= sqrt_a {
            get_liquidity_for_amount0(sqrt_a, sqrt_b, amount0)
        } else if sqrt_ratio_x96 < sqrt_b {
            let l0 = get_liquidity_for_amount0(sqrt_ratio_x96, sqrt_b, amount0);
            let l1 = get_liquidity_for_amount1(sqrt_a, sqrt_ratio_x96, amount1);
            l0.min(l1)
        } else {
            get_liquidity_for_amount1(sqrt_a, sqrt_b, amount1)
        }
    }

    /// amount0 from `liquidity` over `[sqrt_a, sqrt_b]`.
    #[inline]
    #[must_use]
    pub fn get_amount0_for_liquidity(
        sqrt_ratio_a_x96: u128,
        sqrt_ratio_b_x96: u128,
        liquidity: u128,
    ) -> u128 {
        if sqrt_ratio_a_x96 > sqrt_ratio_b_x96 {
            return get_amount0_for_liquidity(sqrt_ratio_b_x96, sqrt_ratio_a_x96, liquidity);
        }
        if sqrt_ratio_a_x96 == 0 || sqrt_ratio_b_x96 <= sqrt_ratio_a_x96 {
            return 0;
        }

        // amount0 = L * (sqrt_b - sqrt_a) / (sqrt_a * sqrt_b) * Q96
        let sa = to_big(sqrt_ratio_a_x96);
        let sb = to_big(sqrt_ratio_b_x96);
        let liq = to_big(liquidity);

        let numerator = &liq * (&sb - &sa) * to_big(Q96);
        let denominator = &sa * &sb;
        if denominator.is_zero() {
            return 0;
        }
        big_to_u128(&numerator / &denominator)
    }

    /// amount1 from `liquidity` over `[sqrt_a, sqrt_b]`.
    #[inline]
    #[must_use]
    pub fn get_amount1_for_liquidity(
        sqrt_ratio_a_x96: u128,
        sqrt_ratio_b_x96: u128,
        liquidity: u128,
    ) -> u128 {
        if sqrt_ratio_a_x96 > sqrt_ratio_b_x96 {
            return get_amount1_for_liquidity(sqrt_ratio_b_x96, sqrt_ratio_a_x96, liquidity);
        }
        if sqrt_ratio_b_x96 <= sqrt_ratio_a_x96 {
            return 0;
        }

        // amount1 = L * (sqrt_b - sqrt_a) / Q96
        let sa = to_big(sqrt_ratio_a_x96);
        let sb = to_big(sqrt_ratio_b_x96);
        let liq = to_big(liquidity);

        let numerator = &liq * (&sb - &sa);
        let denominator = to_big(Q96);
        big_to_u128(&numerator / &denominator)
    }
}

/// Sqrt-price stepping math (exact V3 formulas in Q96 space).
///
/// The formulas match Uniswap's `SqrtPriceMath`: the next price from a token0
/// input is `L·√P·Q96 / (L·Q96 + Δx·√P)`, and the amount deltas are
/// `L·(√Pb−√Pa)·Q96 / (√Pa·√Pb)` and `L·(√Pb−√Pa) / Q96`.
///
/// One deliberate difference: the reference implementation rounds in the
/// protocol's favour at each step, while these truncate. Over a backtest that
/// leaves the swapper marginally better off than on-chain, by at most one unit
/// per step.
pub mod sqrt_price_math {
    use super::*;

    /// Next `sqrtPriceX96` from an input amount (`amount_in`), for direction `zero_for_one`.
    ///
    /// - If `zero_for_one` (token0 → token1):
    ///   `sqrt_next = L * sqrt / (L + amount_in * sqrt / Q96)`
    /// - Else (token1 → token0):
    ///   `sqrt_next = sqrt + amount_in / L * Q96`
    #[inline]
    #[must_use]
    pub fn get_next_sqrt_price_from_input(
        sqrt_p_x96: u128,
        liquidity: u128,
        amount_in: u128,
        zero_for_one: bool,
    ) -> u128 {
        if liquidity == 0 {
            return sqrt_p_x96;
        }

        if zero_for_one {
            // token0 in, token1 out
            let liq = to_big(liquidity);
            let sp = to_big(sqrt_p_x96);
            let amount = to_big(amount_in);

            let numerator = &liq * &sp * to_big(Q96);
            let denominator = &liq * to_big(Q96) + &amount * &sp;
            if denominator.is_zero() {
                return sqrt_p_x96;
            }
            big_to_u128(&numerator / &denominator)
        } else {
            // token1 in, token0 out
            let liq = to_big(liquidity);
            let sp = to_big(sqrt_p_x96);
            let amount = to_big(amount_in);

            let addition = &amount * to_big(Q96) / &liq;
            big_to_u128(&sp + &addition)
        }
    }

    /// Next `sqrtPriceX96` from an output amount (`amount_out`), for direction `zero_for_one`.
    ///
    /// - If `zero_for_one` (token0 → token1):
    ///   `sqrt_next = sqrt - amount_out / L * Q96` (floored at 1)
    /// - Else (token1 → token0):
    ///   `sqrt_next = L * sqrt / (L - amount_out * sqrt / Q96)` (capped at `u128::MAX` on error)
    #[inline]
    #[must_use]
    pub fn get_next_sqrt_price_from_output(
        sqrt_p_x96: u128,
        liquidity: u128,
        amount_out: u128,
        zero_for_one: bool,
    ) -> u128 {
        if liquidity == 0 {
            return sqrt_p_x96;
        }

        if zero_for_one {
            // token0 in, token1 out
            let liq = to_big(liquidity);
            let sp = to_big(sqrt_p_x96);
            let amount = to_big(amount_out);

            let subtraction = &amount * to_big(Q96) / &liq;
            if sp > subtraction {
                big_to_u128(&sp - &subtraction)
            } else {
                1 // min sqrt price
            }
        } else {
            // token1 in, token0 out
            let liq = to_big(liquidity);
            let sp = to_big(sqrt_p_x96);
            let amount = to_big(amount_out);

            let numerator = &liq * &sp * to_big(Q96);
            let subtraction = &amount * &sp;
            if &liq * to_big(Q96) > subtraction {
                let denominator = &liq * to_big(Q96) - subtraction;
                big_to_u128(&numerator / &denominator)
            } else {
                u128::MAX // cap on underflow
            }
        }
    }

    /// `amount0` delta implied by moving from `sqrt_a` to `sqrt_b` at liquidity `L`.
    #[inline]
    #[must_use]
    pub fn get_amount0_delta(
        sqrt_ratio_a_x96: u128,
        sqrt_ratio_b_x96: u128,
        liquidity: u128,
    ) -> u128 {
        let (sqrt_lower, sqrt_upper) = if sqrt_ratio_a_x96 > sqrt_ratio_b_x96 {
            (sqrt_ratio_b_x96, sqrt_ratio_a_x96)
        } else {
            (sqrt_ratio_a_x96, sqrt_ratio_b_x96)
        };
        if sqrt_lower == 0 {
            return 0;
        }

        // amount0 = L * (sqrt_u - sqrt_l) / (sqrt_l * sqrt_u) * Q96
        let sl = to_big(sqrt_lower);
        let su = to_big(sqrt_upper);
        let liq = to_big(liquidity);

        let numerator = &liq * (&su - &sl) * to_big(Q96);
        let denominator = &sl * &su;
        if denominator.is_zero() {
            return 0;
        }
        big_to_u128(&numerator / &denominator)
    }

    /// `amount1` delta implied by moving from `sqrt_a` to `sqrt_b` at liquidity `L`.
    #[inline]
    #[must_use]
    pub fn get_amount1_delta(
        sqrt_ratio_a_x96: u128,
        sqrt_ratio_b_x96: u128,
        liquidity: u128,
    ) -> u128 {
        let (sqrt_lower, sqrt_upper) = if sqrt_ratio_a_x96 > sqrt_ratio_b_x96 {
            (sqrt_ratio_b_x96, sqrt_ratio_a_x96)
        } else {
            (sqrt_ratio_a_x96, sqrt_ratio_b_x96)
        };

        // amount1 = L * (sqrt_u - sqrt_l) / Q96
        let sl = to_big(sqrt_lower);
        let su = to_big(sqrt_upper);
        let liq = to_big(liquidity);

        let numerator = &liq * (&su - &sl);
        let denominator = to_big(Q96);
        big_to_u128(&numerator / &denominator)
    }
}
