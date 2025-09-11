#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Minimal accounting primitives used across the engine and protocols.
//!
//! This crate defines:
//! - [`Timestamp`], [`UserId`], [`TokenId`] — simple identifiers
//! - [`Amount`] — 1e18-scaled unsigned quantity (e.g., wei)
//! - [`Balances`] — per-user token balances (token → amount)
//! - [`BalancesDelta`] — signed balance changes (token → delta)
//!
//! # Conventions
//! - Amounts are represented as **1e18-scaled integers** unless otherwise stated.
//! - Applying a negative delta that exceeds the current balance **saturates at zero** (no panic).
//!
//! # Examples
//! Apply a delta to balances:
//! ```rust
//! use indexmap::IndexMap;
//! use your_crate_name::{Balances, BalancesDelta, TokenId}; // replace with actual crate name
//!
//! let mut bal = Balances(IndexMap::new());
//! let usdc = TokenId(1);
//! bal.set(usdc, 1_000_000_000_000_000_000u128); // 1e18
//!
//! let mut d = IndexMap::new();
//! d.insert(usdc, -500_000_000_000_000_000i128); // -0.5e18
//! let delta = BalancesDelta(d);
//!
//! bal.apply_delta(&delta).unwrap();
//! assert_eq!(bal.get(usdc), 500_000_000_000_000_000u128);
//! ```

use anyhow::Result;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

/// Logical time unit (e.g., block/tick index).
pub type Timestamp = u64;

/// Internal user identifier in simulations.
pub type UserId = u64;

/// 1e18-scaled unsigned quantity (e.g., wei).
pub type Amount = u128;

/// Tiny TS probe type used by bindings tests and CI.
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct __TsProbe {
    /// Always `true` when the bindings are wired correctly.
    pub ok: bool,
}

/// Identifier of a fungible token in the simulation.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
#[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
pub struct TokenId(pub u32);

/// Per-user balances: mapping from [`TokenId`] to [`Amount`].
///
/// This is a thin wrapper over `IndexMap<TokenId, Amount>` so we can
/// attach (de)serialization and helper methods.
///
/// ## TS bindings
/// When the `ts-bindings` feature is enabled, this maps to
/// `Record<number, string>` (amounts serialized as decimal strings).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct Balances(
    /// Inner map: `TokenId -> Amount (1e18)`.
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<number, string>"))]
    pub IndexMap<TokenId, Amount>,
);

/// Signed change to balances: mapping from [`TokenId`] to `i128` delta.
///
/// Positive deltas **add** to balances; negative deltas **subtract**.
/// Subtractions saturate at zero (no underflow panic).
///
/// ## TS bindings
/// When the `ts-bindings` feature is enabled, this maps to
/// `Record<number, string>` (deltas serialized as decimal strings).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct BalancesDelta(
    /// Inner map: `TokenId -> i128 delta (1e18)`.
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<number, string>"))]
    pub IndexMap<TokenId, i128>,
);

impl Balances {
    /// Returns the current [`Amount`] for `t`, or `0` if absent.
    ///
    /// ```
    /// # use indexmap::IndexMap;
    /// # use your_crate_name::{Balances, TokenId}; // replace with actual crate name
    /// let mut b = Balances(IndexMap::new());
    /// let eth = TokenId(0);
    /// assert_eq!(b.get(eth), 0);
    /// b.set(eth, 42);
    /// assert_eq!(b.get(eth), 42);
    /// ```
    pub fn get(&self, t: TokenId) -> Amount {
        *self.0.get(&t).unwrap_or(&0)
    }

    /// Sets the [`Amount`] for token `t` (overwrites any previous value).
    ///
    /// ```
    /// # use indexmap::IndexMap;
    /// # use your_crate_name::{Balances, TokenId}; // replace with actual crate name
    /// let mut b = Balances(IndexMap::new());
    /// b.set(TokenId(7), 1_000);
    /// assert_eq!(b.get(TokenId(7)), 1_000);
    /// ```
    pub fn set(&mut self, t: TokenId, v: Amount) {
        self.0.insert(t, v);
    }

    /// Applies a signed [`BalancesDelta`] to these balances.
    ///
    /// - Positive deltas are **added** using saturating addition.
    /// - Negative deltas are **subtracted** using saturating subtraction (no underflow).
    ///
    /// Returns `Ok(())` always (reserved for future validation/errors).
    ///
    /// ```
    /// # use indexmap::IndexMap;
    /// # use your_crate_name::{Balances, BalancesDelta, TokenId}; // replace with actual crate name
    /// let t = TokenId(1);
    /// let mut b = Balances(IndexMap::new());
    /// b.set(t, 10);
    ///
    /// // +5 then -20 (saturates at 0)
    /// let mut d = IndexMap::new();
    /// d.insert(t, 5);
    /// d.insert(t, -20);
    /// b.apply_delta(&BalancesDelta(d)).unwrap();
    ///
    /// assert_eq!(b.get(t), 0);
    /// ```
    pub fn apply_delta(&mut self, delta: &BalancesDelta) -> Result<()> {
        for (tok, d) in delta.0.iter() {
            let cur = self.get(*tok);
            if *d >= 0 {
                let add = *d as u128;
                let newv = cur.saturating_add(add);
                self.set(*tok, newv);
            } else {
                let sub = (-*d) as u128;
                let newv = cur.saturating_sub(sub);
                self.set(*tok, newv);
            }
        }
        Ok(())
    }
}
