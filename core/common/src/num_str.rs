#![warn(missing_docs)]
//! String-serialized numeric wrappers for JSON and TS bindings.
//!
//! These types ensure large integers are serialized as **strings** in JSON
//! (and as `string` in TypeScript), avoiding precision loss in JS runtimes.
//!
//! Provided wrappers:
//! - [`U64S`]  — `u64` as JSON string
//! - [`U128S`] — `u128` as JSON string
//! - [`I128S`] — `i128` as JSON string
//!
//! # Examples
//! ```rust
//! use serde_json as json;
//! use ank_common::num_str::{U64S, U128S, I128S}; // adjust path to your crate
//!
//! let a = U64S(42);
//! assert_eq!(json::to_string(&a).unwrap(), r#""42""#);
//!
//! let b = U128S(1_000_000_000_000_000_000u128);
//! assert_eq!(json::to_string(&b).unwrap(), r#""1000000000000000000""#);
//!
//! let c = I128S(-5);
//! assert_eq!(json::to_string(&c).unwrap(), r#""-5""#);
//! ```

use serde::{Deserialize, Deserializer, Serialize, Serializer};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

/// Serde helper for (de)serializing any `FromStr`/`ToString` type as a JSON string.
mod serde_str {
    use super::*;

    /// Serialize `x` to a **JSON string** via `ToString`.
    pub fn serialize<T: ToString, S: Serializer>(x: &T, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&x.to_string())
    }

    /// Deserialize from a **JSON string** using `FromStr`.
    pub fn deserialize<'de, T, D>(d: D) -> Result<T, D::Error>
    where
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
        D: Deserializer<'de>,
    {
        let s = String::deserialize(d)?;
        s.parse::<T>().map_err(serde::de::Error::custom)
    }
}

/// Unsigned 64-bit number serialized as a **JSON string**.
///
/// TS binding: `string`
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export, type = "string"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Eq, Hash, Serialize, Deserialize)]
pub struct U64S(#[serde(with = "serde_str")] pub u64);

/// Unsigned 128-bit number serialized as a **JSON string**.
///
/// TS binding: `string`
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export, type = "string"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Eq, Hash, Serialize, Deserialize)]
pub struct U128S(#[serde(with = "serde_str")] pub u128);

/// Signed 128-bit number serialized as a **JSON string**.
///
/// TS binding: `string`
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export, type = "string"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd, Eq, Hash, Serialize, Deserialize)]
pub struct I128S(#[serde(with = "serde_str")] pub i128);

/// Convenience conversions.
impl From<u64> for U64S {
    fn from(v: u64) -> Self {
        U64S(v)
    }
}
impl From<U64S> for u64 {
    fn from(v: U64S) -> Self {
        v.0
    }
}

impl From<u128> for U128S {
    fn from(v: u128) -> Self {
        U128S(v)
    }
}
impl From<U128S> for u128 {
    fn from(v: U128S) -> Self {
        v.0
    }
}

impl From<i128> for I128S {
    fn from(v: i128) -> Self {
        I128S(v)
    }
}
impl From<I128S> for i128 {
    fn from(v: I128S) -> Self {
        v.0
    }
}
