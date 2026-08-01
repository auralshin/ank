//! Normalised bars and the provider normalisation path.

use ank_accounting::Timestamp;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

/// Largest epoch still plausible as **seconds**.
///
/// `10_000_000_000`s is the year 2286; the smallest millisecond epoch of the
/// modern era is ~`1.0e12`, so the two ranges cannot overlap for real data.
const MAX_PLAUSIBLE_SECONDS: u64 = 10_000_000_000;

/// Coerce a provider epoch to UNIX seconds.
///
/// Providers disagree on units — Binance klines are milliseconds, CoinGecko
/// `market_chart` is milliseconds, most CSV exports are seconds — and a file
/// can even mix the two after being concatenated. Values above
/// [`MAX_PLAUSIBLE_SECONDS`] are divided by 1000; everything else passes
/// through. Sub-second precision is discarded.
///
/// ```
/// # use ank_data::normalize_epoch;
/// assert_eq!(normalize_epoch(1_704_067_200), 1_704_067_200);
/// assert_eq!(normalize_epoch(1_704_067_200_000), 1_704_067_200);
/// ```
#[inline]
pub fn normalize_epoch(ts: u64) -> Timestamp {
    if ts > MAX_PLAUSIBLE_SECONDS {
        ts / 1000
    } else {
        ts
    }
}

/// A single normalised OHLCV bar.
///
/// `ts` is the bar's **open** time in UNIX seconds; the bar covers
/// `[ts, ts + interval)` for whatever interval the source produced. Fields are
/// finite, non-negative, and satisfy `high >= low` — [`RawBar::normalize`] is
/// the only way to build one from provider data, and it enforces that.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bar {
    /// Bar open time, UNIX seconds.
    pub ts: Timestamp,
    /// First trade price in the bar.
    pub open: f64,
    /// Highest trade price in the bar.
    pub high: f64,
    /// Lowest trade price in the bar.
    pub low: f64,
    /// Last trade price in the bar.
    pub close: f64,
    /// Traded volume over the bar, in the provider's units.
    pub volume: f64,
}

/// A provider-shaped OHLCV row, before normalisation.
///
/// This is the crate's single extension point. A new provider adapter parses
/// its wire format into `RawBar`s — timestamps in whatever unit the provider
/// emits, rows in whatever order they arrive — and then either calls
/// [`RawBar::normalize`] per row or hands the whole batch to
/// [`Series::from_raw`]. No other conversion path into [`Bar`] exists, so
/// unit handling, validation, ordering, and de-duplication are inherited for
/// free.
///
/// The field names match the seed CSV header (`timestamp,open,high,low,close,volume`)
/// so `csv`/`serde` deserialisation needs no attributes.
///
/// [`Series::from_raw`]: crate::Series::from_raw
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawBar {
    /// Bar open time, in seconds **or** milliseconds — see [`normalize_epoch`].
    pub timestamp: u64,
    /// First trade price in the bar.
    pub open: f64,
    /// Highest trade price in the bar.
    pub high: f64,
    /// Lowest trade price in the bar.
    pub low: f64,
    /// Last trade price in the bar.
    pub close: f64,
    /// Traded volume over the bar.
    pub volume: f64,
}

impl RawBar {
    /// Validate and convert into a [`Bar`].
    ///
    /// Normalisation applied:
    /// - `timestamp` is coerced to seconds via [`normalize_epoch`].
    ///
    /// Rejected (returns `Err`), because each would poison downstream maths
    /// silently rather than loudly:
    /// - any non-finite field (`NaN`/`inf`) — a `NaN` close propagates through
    ///   every accumulator it touches;
    /// - any negative price or volume;
    /// - `high < low`.
    ///
    /// Deliberately *not* checked: whether `open`/`close` lie inside
    /// `[low, high]`. Some providers emit that inconsistency on thin candles
    /// and it does not affect close-based queries, so rejecting it would cost
    /// real data for no gain.
    pub fn normalize(&self) -> Result<Bar> {
        let fields = [self.open, self.high, self.low, self.close, self.volume];
        if fields.iter().any(|v| !v.is_finite()) {
            bail!(
                "non-finite field in bar at ts {}: o={} h={} l={} c={} v={}",
                self.timestamp,
                self.open,
                self.high,
                self.low,
                self.close,
                self.volume
            );
        }
        if let Some(v) = fields.iter().find(|v| **v < 0.0) {
            bail!("negative value {} in bar at ts {}", v, self.timestamp);
        }
        if self.high < self.low {
            bail!(
                "high {} below low {} in bar at ts {}",
                self.high,
                self.low,
                self.timestamp
            );
        }
        Ok(Bar {
            ts: normalize_epoch(self.timestamp),
            open: self.open,
            high: self.high,
            low: self.low,
            close: self.close,
            volume: self.volume,
        })
    }
}

impl From<Bar> for RawBar {
    fn from(b: Bar) -> Self {
        RawBar {
            timestamp: b.ts,
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume,
        }
    }
}
