//! The provider boundary and an in-memory implementation.

use std::collections::BTreeMap;

use anyhow::Result;

use crate::series::{Series, TimeRange};

/// A source of historical OHLCV bars.
///
/// The trait is deliberately synchronous and free of any IO type: it moves
/// owned [`Series`] across the boundary, never file handles, clients, or
/// futures. Whatever fetching a provider does happens behind its own
/// constructor, so engine code that consumes a `PriceSource` can be exercised
/// against [`MemorySource`] with no filesystem, no network, and no runtime.
pub trait PriceSource {
    /// Symbols this source can serve, upper-case.
    fn symbols(&self) -> Result<Vec<String>>;

    /// Bars for `symbol` within `range` (both ends inclusive).
    ///
    /// Matching on `symbol` is case-insensitive. An unknown symbol is an
    /// error; a known symbol with no bars in `range` is an empty series.
    fn series(&self, symbol: &str, range: TimeRange) -> Result<Series>;
}

/// A [`PriceSource`] backed by series already in memory.
///
/// Useful for tests and for feeding the engine bars assembled elsewhere.
#[derive(Clone, Debug, Default)]
pub struct MemorySource {
    by_symbol: BTreeMap<String, Series>,
}

impl MemorySource {
    /// Build from series, keyed by their upper-cased [`Series::symbol`].
    ///
    /// A repeated symbol keeps the last series supplied.
    pub fn new(series: impl IntoIterator<Item = Series>) -> Self {
        Self {
            by_symbol: series
                .into_iter()
                .map(|s| (s.symbol().to_uppercase(), s))
                .collect(),
        }
    }
}

impl PriceSource for MemorySource {
    fn symbols(&self) -> Result<Vec<String>> {
        Ok(self.by_symbol.keys().cloned().collect())
    }

    fn series(&self, symbol: &str, range: TimeRange) -> Result<Series> {
        let key = symbol.to_uppercase();
        let series = self
            .by_symbol
            .get(&key)
            .ok_or_else(|| anyhow::anyhow!("no series for symbol {key}"))?;
        Ok(series.subset(range))
    }
}
