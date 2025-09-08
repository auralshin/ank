use num_bigint::BigUint;
use num_integer::Integer;
use num_traits::{One, ToPrimitive, Zero};

pub const WAD: u128 = 1_000_000_000_000_000_000u128; // 1e18
pub const RAY: u128 = 1_000_000_000_000_000_000_000_000_000u128; // 1e27
pub const MIN_TICK: i32 = -887272;
pub const MAX_TICK: i32 = 887272;
pub const Q96: u128 = 1u128 << 96; // 2^96
pub const MAX_UINT128: u128 = u128::MAX;

pub fn wad_mul(a: u128, b: u128) -> u128 {
    (a.saturating_mul(b)) / WAD
}

pub fn wad_div(a: u128, b: u128) -> u128 {
    if b == 0 {
        0
    } else {
        (a.saturating_mul(WAD)) / b
    }
}

pub fn ray_mul(a: u128, b: u128) -> u128 {
    (a.saturating_mul(b)) / RAY
}

pub fn ray_div(a: u128, b: u128) -> u128 {
    if b == 0 {
        0
    } else {
        (a.saturating_mul(RAY)) / b
    }
}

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

pub fn ray_mul_sat(a: u128, b: u128) -> u128 {
    let a_hi = a / RAY;
    let a_lo = a % RAY;
    let b_hi = b / RAY;
    let b_lo = b % RAY;

    let t1 = a_hi.saturating_mul(b); // a_hi*b
    let t2 = a_lo.saturating_mul(b_hi); // a_lo*b_hi
    let t3 = a_lo.saturating_mul(b_lo) / RAY; // (a_lo*b_lo)/RAY

    t1.saturating_add(t2).saturating_add(t3)
}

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

pub fn mul_div_wad(num: u128, den: u128) -> u128 {
    wad_div_sat(num, den)
}

pub fn mul_bps_sat(x: u128, bps: u32) -> u128 {
    let b = bps as u128;
    let q = x / 10_000u128;
    let r = x % 10_000u128;
    let t1 = q.saturating_mul(b);
    let t2 = r.saturating_mul(b) / 10_000u128;
    t1.saturating_add(t2)
}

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

pub fn ray_mul_checked(a: u128, b: u128) -> Option<u128> {
    a.checked_mul(b)?.checked_add(RAY / 2)?.checked_div(RAY)
}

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

/// Uniswap V3 Tick Math - Simplified but correct implementation
pub mod tick_math {
    use super::*;

    const LN_1P0001: f64 = 0.00009999500033328866_f64; // ln(1.0001)
    const INV_LN_1P0001: f64 = 1.0 / LN_1P0001;

    /// Convert tick to sqrt price (proper implementation)
    pub fn get_sqrt_ratio_at_tick(tick: i32) -> Result<u128, String> {
        if tick < MIN_TICK || tick > MAX_TICK {
            return Err(format!("Invalid tick: {}", tick));
        }
        // sqrtPriceX96 = sqrt(1.0001^tick) * Q96
        let ratio = (1.0001_f64).powi(tick);
        let sqrt_ratio = ratio.sqrt();
        let v = sqrt_ratio * (Q96 as f64);
        if !v.is_finite() || v <= 0.0 {
            return Err("sqrt_ratio overflow/underflow".to_string());
        }
        Ok(v.min(u128::MAX as f64) as u128)
    }

    /// Convert sqrt price to tick (proper implementation)
    pub fn get_tick_at_sqrt_ratio(sqrt_price_x96: u128) -> Result<i32, String> {
        if sqrt_price_x96 == 0 {
            return Err("Invalid sqrt price: zero".to_string());
        }
        let sp = (sqrt_price_x96 as f64) / (Q96 as f64);
        let price = sp * sp;
        let t = (price.ln() * INV_LN_1P0001).round();
        let t = t as i32;
        Ok(t.clamp(MIN_TICK, MAX_TICK))
    }
}

/// Liquidity math for concentrated positions
pub mod liquidity_math {
    use super::*;

    /// Calculate liquidity for a given amount of token0 and price range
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

        // L = amount0 * sqrt_price_upper * sqrt_price_lower / (sqrt_price_upper - sqrt_price_lower)
        let sa = to_big(sqrt_ratio_a_x96);
        let sb = to_big(sqrt_ratio_b_x96);
        let a0 = to_big(amount0);

        // numerator = amount0 * sqrt_ratio_a * sqrt_ratio_b
        let numerator = &a0 * &sa * &sb;

        // denominator = (sqrt_ratio_b - sqrt_ratio_a) * Q96
        let denominator = (&sb - &sa) * to_big(Q96);

        if denominator == 0u128.into() {
            return 0;
        }

        big_to_u128(&numerator / &denominator)
    }

    /// Calculate liquidity for a given amount of token1 and price range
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

        // L = amount1 * Q96 / (sqrt_ratio_b - sqrt_ratio_a)
        let sa = to_big(sqrt_ratio_a_x96);
        let sb = to_big(sqrt_ratio_b_x96);
        let a1 = to_big(amount1);

        // numerator = amount1 * Q96
        let numerator = &a1 * to_big(Q96);

        // denominator = sqrt_ratio_b - sqrt_ratio_a
        let denominator = &sb - &sa;

        if denominator == 0u128.into() {
            return 0;
        }

        big_to_u128(&numerator / &denominator)
    }

    /// Calculate liquidity for given amounts and price range
    pub fn get_liquidity_for_amounts(
        sqrt_ratio_x96: u128,
        sqrt_ratio_a_x96: u128,
        sqrt_ratio_b_x96: u128,
        amount0: u128,
        amount1: u128,
    ) -> u128 {
        let (sqrt_ratio_a_x96, sqrt_ratio_b_x96) = if sqrt_ratio_a_x96 > sqrt_ratio_b_x96 {
            (sqrt_ratio_b_x96, sqrt_ratio_a_x96)
        } else {
            (sqrt_ratio_a_x96, sqrt_ratio_b_x96)
        };

        if sqrt_ratio_x96 <= sqrt_ratio_a_x96 {
            get_liquidity_for_amount0(sqrt_ratio_a_x96, sqrt_ratio_b_x96, amount0)
        } else if sqrt_ratio_x96 < sqrt_ratio_b_x96 {
            let liquidity0 = get_liquidity_for_amount0(sqrt_ratio_x96, sqrt_ratio_b_x96, amount0);
            let liquidity1 = get_liquidity_for_amount1(sqrt_ratio_a_x96, sqrt_ratio_x96, amount1);
            liquidity0.min(liquidity1)
        } else {
            get_liquidity_for_amount1(sqrt_ratio_a_x96, sqrt_ratio_b_x96, amount1)
        }
    }

    /// Calculate amount0 from liquidity and price range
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

        // amount0 = liquidity * (sqrt_ratio_b - sqrt_ratio_a) / (sqrt_ratio_a * sqrt_ratio_b)
        let sa = to_big(sqrt_ratio_a_x96);
        let sb = to_big(sqrt_ratio_b_x96);
        let liq = to_big(liquidity);

        let numerator = &liq * (&sb - &sa) * to_big(Q96);
        let denominator = &sa * &sb;

        if denominator == 0u128.into() {
            return 0;
        }

        big_to_u128(&numerator / &denominator)
    }

    /// Calculate amount1 from liquidity and price range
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

        // amount1 = liquidity * (sqrt_ratio_b - sqrt_ratio_a) / Q96
        let sa = to_big(sqrt_ratio_a_x96);
        let sb = to_big(sqrt_ratio_b_x96);
        let liq = to_big(liquidity);

        let numerator = &liq * (&sb - &sa);
        let denominator = to_big(Q96);

        big_to_u128(&numerator / &denominator)
    }
}

/// Sqrt price math for exact V3 calculations
pub mod sqrt_price_math {
    use super::*;

    /// Calculate the next sqrt price from input amount (exact V3 formula)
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
            // Token0 in, Token1 out
            // sqrt_price_next = liquidity * sqrt_price / (liquidity + amount_in * sqrt_price)
            let liq = to_big(liquidity);
            let sp = to_big(sqrt_p_x96);
            let amount = to_big(amount_in);

            let numerator = &liq * &sp * to_big(Q96);
            let denominator = &liq * to_big(Q96) + &amount * &sp;

            if denominator == 0u128.into() {
                return sqrt_p_x96;
            }

            big_to_u128(&numerator / &denominator)
        } else {
            // Token1 in, Token0 out
            // sqrt_price_next = sqrt_price + amount_in / liquidity
            let liq = to_big(liquidity);
            let sp = to_big(sqrt_p_x96);
            let amount = to_big(amount_in);

            let addition = &amount * to_big(Q96) / &liq;
            big_to_u128(&sp + &addition)
        }
    }

    /// Calculate the next sqrt price from output amount (exact V3 formula)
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
            // Token0 in, Token1 out
            // sqrt_price_next = sqrt_price - amount_out / liquidity
            let liq = to_big(liquidity);
            let sp = to_big(sqrt_p_x96);
            let amount = to_big(amount_out);

            let subtraction = &amount * to_big(Q96) / &liq;
            if &sp > &subtraction {
                big_to_u128(&sp - &subtraction)
            } else {
                1 // Minimum sqrt price
            }
        } else {
            // Token1 in, Token0 out
            // sqrt_price_next = liquidity * sqrt_price / (liquidity - amount_out * sqrt_price)
            let liq = to_big(liquidity);
            let sp = to_big(sqrt_p_x96);
            let amount = to_big(amount_out);

            let numerator = &liq * &sp * to_big(Q96);
            let subtraction = &amount * &sp;

            if &liq * to_big(Q96) > subtraction {
                let denominator = &liq * to_big(Q96) - subtraction;
                big_to_u128(&numerator / &denominator)
            } else {
                u128::MAX // Maximum sqrt price on error
            }
        }
    }

    /// Calculate amount0 delta from sqrt price change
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

        let sl = to_big(sqrt_lower);
        let su = to_big(sqrt_upper);
        let liq = to_big(liquidity);

        let numerator = &liq * (&su - &sl) * to_big(Q96);
        let denominator = &sl * &su;

        if denominator == 0u128.into() {
            return 0;
        }

        big_to_u128(&numerator / &denominator)
    }

    /// Calculate amount1 delta from sqrt price change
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

        let sl = to_big(sqrt_lower);
        let su = to_big(sqrt_upper);
        let liq = to_big(liquidity);

        let numerator = &liq * (&su - &sl);
        let denominator = to_big(Q96);

        big_to_u128(&numerator / &denominator)
    }
}
