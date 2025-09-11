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
//! - The tick conversions in [`tick_math`] use `f64` for `ln`/`pow` and are
//!   accurate for typical ranges; extreme ticks may incur tiny rounding drift.
//! - Big-int → `u128` conversion uses a saturating clamp (`u128::MAX`) on overflow.

use num_bigint::BigUint;
use num_integer::Integer;
use num_traits::{One, ToPrimitive, Zero};

/// 1e18 fixed-point scale (WAD).
pub const WAD: u128 = 1_000_000_000_000_000_000u128; // 1e18
/// 1e27 fixed-point scale (RAY).
pub const RAY: u128 = 1_000_000_000_000_000_000_000_000_000u128; // 1e27
/// Minimum Uniswap V3 tick.
pub const MIN_TICK: i32 = -887_272;
/// Maximum Uniswap V3 tick.
pub const MAX_TICK: i32 = 887_272;
/// Q96 = 2^96 (Uniswap fixed-point sqrt price scale).
pub const Q96: u128 = 1u128 << 96; // 2^96
/// Largest `u128` value (used as saturating clamp).
pub const MAX_UINT128: u128 = u128::MAX;

#[inline]
#[must_use]
/// Multiply two WAD numbers: `(a * b) / WAD` (truncating).
pub fn wad_mul(a: u128, b: u128) -> u128 {
    (a.saturating_mul(b)) / WAD
}

#[inline]
#[must_use]
/// Divide two WAD numbers: `(a * WAD) / b` (truncating; 0 if `b == 0`).
pub fn wad_div(a: u128, b: u128) -> u128 {
    if b == 0 {
        0
    } else {
        (a.saturating_mul(WAD)) / b
    }
}

#[inline]
#[must_use]
/// Multiply two RAY numbers: `(a * b) / RAY` (truncating).
pub fn ray_mul(a: u128, b: u128) -> u128 {
    (a.saturating_mul(b)) / RAY
}

#[inline]
#[must_use]
/// Divide two RAY numbers: `(a * RAY) / b` (truncating; 0 if `b == 0`).
pub fn ray_div(a: u128, b: u128) -> u128 {
    if b == 0 {
        0
    } else {
        (a.saturating_mul(RAY)) / b
    }
}

#[inline]
#[must_use]
/// Saturating WAD multiply that avoids intermediate overflow.
///
/// Computes `floor(a*b/WAD)` using a hi/lo split.
pub fn wad_mul_sat(a: u128, b: u128) -> u128 {
    let a_hi = a / WAD;
    let a_lo = a % WAD;
    let b_hi = b / WAD;
    let b_lo = b % WAD;

    let t1 = a_hi.saturating_mul(b); // a_hi*b
    let t2 = a_lo.saturating_mul(b_hi); // a_lo*b_hi
    let t3 = a_lo.saturating_mul(b_lo) / WAD; // (a_lo*b_lo)/WAD

    t1.saturating_add(t2).saturating_add(t3)
}

#[inline]
#[must_use]
/// Saturating WAD divide that avoids intermediate overflow.
///
/// Computes `floor(a*WAD/b)` via quotient/remainder splitting.
pub fn wad_div_sat(a: u128, b: u128) -> u128 {
    if b == 0 {
        return 0;
    }
    let q = a / b;
    let r = a % b;
    let t1 = q.saturating_mul(WAD);
    let t2 = r.saturating_mul(WAD) / b;
    t1.saturating_add(t2)
}

#[inline]
#[must_use]
/// Saturating RAY multiply that avoids intermediate overflow.
pub fn ray_mul_sat(a: u128, b: u128) -> u128 {
    let a_hi = a / RAY;
    let a_lo = a % RAY;
    let b_hi = b / RAY;
    let b_lo = b % RAY;

    let t1 = a_hi.saturating_mul(b);
    let t2 = a_lo.saturating_mul(b_hi);
    let t3 = a_lo.saturating_mul(b_lo) / RAY;

    t1.saturating_add(t2).saturating_add(t3)
}

#[inline]
#[must_use]
/// Saturating RAY divide that avoids intermediate overflow.
pub fn ray_div_sat(a: u128, b: u128) -> u128 {
    if b == 0 {
        return 0;
    }
    let q = a / b;
    let r = a % b;
    let t1 = q.saturating_mul(RAY);
    let t2 = r.saturating_mul(RAY) / b;
    t1.saturating_add(t2)
}

#[inline]
#[must_use]
/// Alias for `wad_div_sat(num, den)` (compute `num * WAD / den` with saturation).
pub fn mul_div_wad(num: u128, den: u128) -> u128 {
    wad_div_sat(num, den)
}

#[inline]
#[must_use]
/// `x * bps / 10_000` with saturation (basis points multiply).
pub fn mul_bps_sat(x: u128, bps: u32) -> u128 {
    let b = bps as u128;
    let q = x / 10_000u128;
    let r = x % 10_000u128;
    let t1 = q.saturating_mul(b);
    let t2 = r.saturating_mul(b) / 10_000u128;
    t1.saturating_add(t2)
}

#[inline]
#[must_use]
/// Compute `floor(num * mul / den)` splitting to avoid overflow; 0 if `den == 0`.
pub fn mul_div_small(num: u128, mul: u128, den: u128) -> u128 {
    if den == 0 {
        return 0;
    }
    let q = num / den;
    let r = num % den;
    let t1 = q.saturating_mul(mul);
    let t2 = r.saturating_mul(mul) / den;
    t1.saturating_add(t2)
}

#[inline]
#[must_use]
/// Checked RAY multiply with banker’s rounding via `+ RAY/2`.
pub fn ray_mul_checked(a: u128, b: u128) -> Option<u128> {
    a.checked_mul(b)?.checked_add(RAY / 2)?.checked_div(RAY)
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

#[inline]
#[must_use]
/// `floor(a*b/d)` using big integers (saturates to `u128::MAX` if `d == 0`).
fn mul_div_floor_u128(a: u128, b: u128, d: u128) -> u128 {
    if a == 0 || b == 0 {
        return 0;
    }
    if d == 0 {
        return u128::MAX;
    }
    let num = to_big(a) * to_big(b);
    big_to_u128(num / to_big(d))
}

#[inline]
#[must_use]
/// `ceil(a*b/d)` using big integers (saturates to `u128::MAX` if `d == 0`).
fn mul_div_ceil_u128(a: u128, b: u128, d: u128) -> u128 {
    if a == 0 || b == 0 {
        return 0;
    }
    if d == 0 {
        return u128::MAX;
    }
    let num = to_big(a) * to_big(b);
    let den = to_big(d);
    let (q, r) = num.div_rem(&den);
    if r.is_zero() {
        big_to_u128(q)
    } else {
        big_to_u128(q + BigUint::one())
    }
}

#[inline]
fn floor_div_i32(a: i32, b: i32) -> i32 {
    let (q, r) = (a / b, a % b);
    if (r != 0) && ((r > 0) != (b > 0)) {
        q - 1
    } else {
        q
    }
}

#[inline]
fn nearest_usable_tick_floor(tick: i32, spacing: i32) -> i32 {
    floor_div_i32(tick, spacing) * spacing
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
    /// the supported V3 range or if the result under/overflows `u128`.
    #[inline]
    pub fn get_sqrt_ratio_at_tick(tick: i32) -> Result<u128, String> {
        if tick < MIN_TICK || tick > MAX_TICK {
            return Err(format!("Invalid tick: {}", tick));
        }
        let ratio = (1.0001_f64).powi(tick);
        let sqrt_ratio = ratio.sqrt();
        let v = sqrt_ratio * (Q96 as f64);
        if !v.is_finite() || v <= 0.0 {
            return Err("sqrt_ratio overflow/underflow".to_string());
        }
        Ok(v.min(u128::MAX as f64) as u128)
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
            if &sp > &subtraction {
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
