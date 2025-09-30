#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Minimal price oracle types.
//!
//! - [`Oracle`] — trait for querying prices
//! - [`SimpleOracle`] — in-memory time-series oracle (e18 storage)
//! - [`load_prices_csv`] — helper to load `{ts,key,price_e18}` rows
//!
//! `SimpleOracle` stores canonical prices as **1e18-scaled integers** in
//! [`SimpleOracle::series`]. The legacy floating-point view in
//! [`SimpleOracle::data`] is optional; trait queries prefer `series`.

use std::collections::BTreeMap;

use ank_accounting::Timestamp;
use ank_common::num_str::U128S;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

/// Interfaces for querying prices from an oracle.
///
/// This trait exposes floats for convenience. Implementations may store
/// higher-precision values (e.g., e18 integers) and convert on the fly.
pub trait Oracle {
    /// Return the most recent price **at or before** `ts` for `key`, as `f64`.
    fn get(&self, ts: Timestamp, key: &str) -> Option<f64>;
    /// Return the latest available `(ts, price)` for `key`, as `f64`.
    fn latest(&self, key: &str) -> Option<(Timestamp, f64)>;
}

/// A single floating-point datapoint (legacy / optional).
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DataPoint {
    /// Timestamp of the datapoint.
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub ts: Timestamp,
    /// Price as `f64` (informational; prefer `series` for canonical values).
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub value: f64,
}

/// An in-memory oracle with both float and e18 integer storage.
///
/// - [`SimpleOracle::series`] is the canonical source: `key → {ts → price_e18}`.
/// - [`SimpleOracle::data`] is optional legacy float data (used as a fallback).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct SimpleOracle {
    /// Optional float view: `key → [DataPoint]` (should be sorted by `ts`).
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<string, Array<DataPoint>>"))]
    pub data: IndexMap<String, Vec<DataPoint>>,

    /// Canonical e18 time series: `key → { ts → price_e18 }`.
    ///
    /// TypeScript shape: `Record<string, Record<number, string>>` (if you later
    /// swap `u128` to your `U128S` string wrapper). With raw `u128`, this will
    /// serialize as numbers in JSON.
    #[cfg_attr(
        feature = "ts-bindings",
        ts(type = "Record<string, Record<number, string>>")
    )]
    pub series: IndexMap<String, BTreeMap<u64, U128S>>,
}

impl SimpleOracle {
    /// Insert a `(ts, price_e18)` sample for `key`.
    #[inline]
    pub fn insert(&mut self, key: String, ts: u64, price_e18: u128) {
        self.series
            .entry(key)
            .or_default()
            .insert(ts, U128S(price_e18));
    }

    /// Latest `(ts, price_e18)` **at or before** `ts` for `key`.
    #[inline]
    pub fn latest_at(&self, key: &str, ts: u64) -> Option<(u64, u128)> {
        self.series
            .get(key)
            .and_then(|bt| bt.range(..=ts).next_back())
            .map(|(t, p)| (*t, p.0)) // unwrap U128S
    }

    /// Latest `(ts, price_e18)` available for `key`.
    #[inline]
    pub fn latest_e18(&self, key: &str) -> Option<(u64, u128)> {
        self.series
            .get(key)
            .and_then(|bt| bt.iter().next_back())
            .map(|(t, p)| (*t, p.0))
    }

    /// Convenience: `f64` price at or before `ts`, derived from e18 storage.
    #[inline]
    pub fn get_f64(&self, ts: u64, key: &str) -> Option<f64> {
        self.latest_at(key, ts).map(|(_, p)| (p as f64) / 1e18)
    }

    /// Convenience: latest `f64` price derived from e18 storage.
    #[inline]
    pub fn latest_f64(&self, key: &str) -> Option<(u64, f64)> {
        self.latest_e18(key)
            .map(|(t, p)| (t, (p as f64) / 1_000_000_000_000_000_000.0))
    }
}

/// Load `{ts,key,price_e18}` CSV into a [`SimpleOracle`].
///
/// The CSV must have headers: `ts,key,price_e18`.
/// - `ts`: `u64`
/// - `key`: `String`
/// - `price_e18`: decimal string (underscores allowed; will be stripped)
///
/// Rows with `price_e18 == 0` or unparsable values are skipped.
///
/// # Example
/// ```ignore
/// let oracle = load_prices_csv("data/ohlc/prices.csv")?;
/// if let Some((ts, p_e18)) = oracle.latest_e18("ETH") {
///     println!("latest ETH @ {} = {} e18", ts, p_e18);
/// }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn load_prices_csv(path: &str) -> Result<SimpleOracle, Box<dyn std::error::Error>> {
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_path(path)?;
    let mut o = SimpleOracle::default();
    #[derive(serde::Deserialize)]
    struct Row {
        ts: u64,
        key: String,
        price_e18: String,
    }
    for rec in rdr.deserialize::<Row>() {
        let r = rec?;
        if let Ok(p) = r.price_e18.replace('_', "").parse::<u128>() {
            if p > 0 {
                o.insert(r.key, r.ts, p);
            }
        }
    }
    Ok(o)
}

impl Oracle for SimpleOracle {
    fn get(&self, ts: Timestamp, key: &str) -> Option<f64> {
        // Prefer e18 series (ordered, exact), fall back to legacy float series if missing.
        self.get_f64(ts, key).or_else(|| {
            self.data.get(key).and_then(|v| {
                // Expect `v` to be sorted by ts; binary_search is O(log n)
                match v.binary_search_by_key(&ts, |d| d.ts) {
                    Ok(i) => Some(v[i].value),
                    Err(0) => None,
                    Err(i) => Some(v[i - 1].value),
                }
            })
        })
    }

    fn latest(&self, key: &str) -> Option<(Timestamp, f64)> {
        self.latest_f64(key).or_else(|| {
            self.data
                .get(key)
                .and_then(|v| v.last().map(|d| (d.ts, d.value)))
        })
    }
}
