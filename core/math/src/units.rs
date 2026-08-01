//! Scaled-integer newtypes.
//!
//! The raw helpers in this crate are correct, but nothing stops a caller
//! writing `a * b / c` by hand — and doing so in `u128` overflows the
//! intermediate for ordinary values. `1e18 * 3e21` already exceeds `u128::MAX`,
//! so the product saturates and the divide turns the clamp into a plausible but
//! wrong number.
//!
//! These types close that off. `Wad * Wad` is fixed-point multiplication routed
//! through the exact `mul_div` path; there is no operator that performs a naive
//! product. The unit is part of the type, so a rate cannot be passed where an
//! amount is expected.
//!
//! ```
//! use ank_math::units::{Bps, Ray, Wad};
//!
//! let collateral = Wad::from_integer(10);      // 10.0
//! let price = Wad::from_integer(3_000);        // 3000.0
//! let value = collateral * price;              // 30_000.0, not an overflow
//! assert_eq!(value, Wad::from_integer(30_000));
//!
//! // A liquidation threshold applied to that value.
//! assert_eq!(value * Bps(8_500), Wad::from_integer(25_500));
//!
//! // One tick of interest at a RAY rate.
//! let debt = Wad::from_integer(1_000);
//! let grown = debt.compound(Ray::from_fraction_of_ray(RAY_PERCENT), 1);
//! assert!(grown > debt);
//! # const RAY_PERCENT: u128 = 1_000_000_000_000_000_000_000_000_000 / 100;
//! ```

use core::cmp::Ordering;
use core::fmt;
use core::ops::{Add, Div, Mul, Sub};

use crate::{mul_div_small, ray_pow, RAY, WAD};

/// A 1e18-scaled quantity: amounts, prices, values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Wad(pub u128);

/// A 1e27-scaled quantity: rates and indexes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ray(pub u128);

/// Basis points. `10_000` is 100%.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bps(pub u32);

// --------------------------------------------------------------------- Wad

impl Wad {
    /// Zero.
    pub const ZERO: Wad = Wad(0);
    /// One, i.e. `1e18`.
    pub const ONE: Wad = Wad(WAD);

    /// `n` whole units, so `from_integer(3)` is `3.0`.
    #[must_use]
    pub const fn from_integer(n: u128) -> Self {
        Wad(n.saturating_mul(WAD))
    }

    /// The underlying 1e18-scaled integer.
    #[must_use]
    pub const fn raw(self) -> u128 {
        self.0
    }

    /// Whole units, truncated.
    #[must_use]
    pub const fn to_integer(self) -> u128 {
        self.0 / WAD
    }

    /// Lossy `f64`, for display and reporting only.
    #[must_use]
    pub fn to_f64(self) -> f64 {
        self.0 as f64 / WAD as f64
    }

    /// Re-scale to RAY.
    #[must_use]
    pub fn to_ray(self) -> Ray {
        Ray(mul_div_small(self.0, RAY, WAD))
    }

    /// Apply a RAY-scaled rate: `self * rate / RAY`.
    ///
    /// Distinct from `Mul` so the asymmetry is visible at the call site — the
    /// result is an amount, not a rate.
    #[must_use]
    pub fn mul_ray(self, rate: Ray) -> Wad {
        Wad(mul_div_small(self.0, rate.0, RAY))
    }

    /// Compound `self` by `rate` for `ticks`, where `rate` is the per-tick
    /// growth fraction in RAY.
    ///
    /// Matches how the protocol models accrue: the factor is `(RAY + rate)^n`.
    #[must_use]
    pub fn compound(self, rate: Ray, ticks: u64) -> Wad {
        if rate.0 == 0 || ticks == 0 {
            return self;
        }
        let factor = ray_pow(RAY.saturating_add(rate.0), ticks);
        Wad(mul_div_small(self.0, factor, RAY))
    }

    /// Saturating difference, floored at zero.
    #[must_use]
    pub fn saturating_sub(self, rhs: Wad) -> Wad {
        Wad(self.0.saturating_sub(rhs.0))
    }

    /// Ratio of two amounts in basis points, saturating at `u32::MAX`.
    ///
    /// Returns `None` when `rhs` is zero, since the ratio is undefined rather
    /// than zero.
    #[must_use]
    pub fn ratio_bps(self, rhs: Wad) -> Option<Bps> {
        if rhs.0 == 0 {
            return None;
        }
        Some(Bps(
            mul_div_small(self.0, 10_000, rhs.0).min(u32::MAX as u128) as u32,
        ))
    }
}

impl Mul for Wad {
    type Output = Wad;
    /// Fixed-point product, `self * rhs / WAD`, exact and saturating.
    fn mul(self, rhs: Wad) -> Wad {
        Wad(crate::wad_mul(self.0, rhs.0))
    }
}

impl Div for Wad {
    type Output = Wad;
    /// Fixed-point quotient, `self * WAD / rhs`; zero when `rhs` is zero.
    fn div(self, rhs: Wad) -> Wad {
        Wad(crate::wad_div(self.0, rhs.0))
    }
}

impl Mul<Bps> for Wad {
    type Output = Wad;
    /// Take `rhs` basis points of `self`.
    fn mul(self, rhs: Bps) -> Wad {
        Wad(crate::mul_bps_sat(self.0, rhs.0))
    }
}

impl Add for Wad {
    type Output = Wad;
    fn add(self, rhs: Wad) -> Wad {
        Wad(self.0.saturating_add(rhs.0))
    }
}

impl Sub for Wad {
    type Output = Wad;
    /// Saturating, because amounts are unsigned and wrapping would turn a small
    /// shortfall into an enormous balance.
    fn sub(self, rhs: Wad) -> Wad {
        Wad(self.0.saturating_sub(rhs.0))
    }
}

impl core::iter::Sum for Wad {
    fn sum<I: Iterator<Item = Wad>>(iter: I) -> Wad {
        iter.fold(Wad::ZERO, |a, b| a + b)
    }
}

impl fmt::Display for Wad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:018}", self.0 / WAD, self.0 % WAD)
    }
}

// --------------------------------------------------------------------- Ray

impl Ray {
    /// Zero.
    pub const ZERO: Ray = Ray(0);
    /// One, i.e. `1e27`.
    pub const ONE: Ray = Ray(RAY);

    /// From a raw 1e27-scaled integer.
    #[must_use]
    pub const fn from_fraction_of_ray(raw: u128) -> Self {
        Ray(raw)
    }

    /// The underlying 1e27-scaled integer.
    #[must_use]
    pub const fn raw(self) -> u128 {
        self.0
    }

    /// Lossy `f64`, for display and reporting only.
    #[must_use]
    pub fn to_f64(self) -> f64 {
        self.0 as f64 / RAY as f64
    }

    /// Re-scale to WAD, truncating the extra precision.
    #[must_use]
    pub fn to_wad(self) -> Wad {
        Wad(mul_div_small(self.0, WAD, RAY))
    }

    /// `self^exp` in RAY space.
    #[must_use]
    pub fn pow(self, exp: u64) -> Ray {
        Ray(ray_pow(self.0, exp))
    }

    /// A per-tick growth fraction from an annual percentage.
    ///
    /// Divides rather than compounding, matching how the models apply a rate
    /// each tick.
    #[must_use]
    pub fn per_tick_from_annual(annual: Ray, ticks_per_year: u64) -> Ray {
        if ticks_per_year == 0 {
            return Ray::ZERO;
        }
        Ray(annual.0 / ticks_per_year as u128)
    }
}

impl Mul for Ray {
    type Output = Ray;
    /// Fixed-point product, `self * rhs / RAY`, exact and saturating.
    fn mul(self, rhs: Ray) -> Ray {
        Ray(crate::ray_mul(self.0, rhs.0))
    }
}

impl Div for Ray {
    type Output = Ray;
    /// Fixed-point quotient, `self * RAY / rhs`; zero when `rhs` is zero.
    fn div(self, rhs: Ray) -> Ray {
        Ray(crate::ray_div(self.0, rhs.0))
    }
}

impl Add for Ray {
    type Output = Ray;
    fn add(self, rhs: Ray) -> Ray {
        Ray(self.0.saturating_add(rhs.0))
    }
}

impl Sub for Ray {
    type Output = Ray;
    fn sub(self, rhs: Ray) -> Ray {
        Ray(self.0.saturating_sub(rhs.0))
    }
}

impl fmt::Display for Ray {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:027}", self.0 / RAY, self.0 % RAY)
    }
}

// --------------------------------------------------------------------- Bps

impl Bps {
    /// Zero.
    pub const ZERO: Bps = Bps(0);
    /// 100%.
    pub const ONE_HUNDRED_PERCENT: Bps = Bps(10_000);

    /// The underlying basis points.
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// As a fraction, so `Bps(8_500)` is `0.85`.
    #[must_use]
    pub fn to_f64(self) -> f64 {
        self.0 as f64 / 10_000.0
    }

    /// Aave publishes a liquidation bonus as `10_000 + bonus`. This reads that
    /// encoding, returning the excess alone.
    ///
    /// Returns `None` below `10_000`, which would imply a negative bonus.
    #[must_use]
    pub fn from_factor(factor_bps: u32) -> Option<Bps> {
        factor_bps.checked_sub(10_000).map(Bps)
    }

    /// The inverse of [`Bps::from_factor`].
    #[must_use]
    pub const fn to_factor(self) -> u32 {
        10_000u32.saturating_add(self.0)
    }
}

impl fmt::Display for Bps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:02}%", self.0 / 100, self.0 % 100)
    }
}

impl PartialEq<u128> for Wad {
    fn eq(&self, other: &u128) -> bool {
        self.0 == *other
    }
}

impl PartialOrd<u128> for Wad {
    fn partial_cmp(&self, other: &u128) -> Option<Ordering> {
        self.0.partial_cmp(other)
    }
}
