//! Exact big-integer reference implementations used as test oracles.
//!
//! Each integration test binary compiles this module separately, so a helper
//! used by only one of them reads as dead in the others.
#![allow(dead_code)]

use num_bigint::BigUint;
use num_traits::ToPrimitive;

/// Exact `floor(a * b / den)`, clamped to `u128::MAX`. Returns 0 when `den == 0`.
pub fn mul_div_ref(a: u128, b: u128, den: u128) -> u128 {
    if den == 0 {
        return 0;
    }
    let r = BigUint::from(a) * BigUint::from(b) / BigUint::from(den);
    r.to_u128().unwrap_or(u128::MAX)
}

/// Exact `floor(base^exp / scale^(exp-1))` — fixed-point pow in `scale` space.
pub fn pow_ref(base: u128, exp: u64, scale: u128) -> u128 {
    let s = BigUint::from(scale);
    let mut acc = s.clone();
    let b = BigUint::from(base);
    for _ in 0..exp {
        acc = acc * &b / &s;
    }
    acc.to_u128().unwrap_or(u128::MAX)
}

/// Deterministic xorshift64* generator — keeps test vectors reproducible
/// without pulling `rand` into dev-dependencies.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform `u128` below `bound` (bound > 0).
    pub fn below(&mut self, bound: u128) -> u128 {
        let hi = self.next_u64() as u128;
        let lo = self.next_u64() as u128;
        ((hi << 64) | lo) % bound
    }
}
