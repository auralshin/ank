#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]
//! Provider-agnostic historical market data.
//!
//! The engine's seed dataset is synthetic. This crate lets a run be pointed at
//! genuine market history instead, without the rest of the workspace knowing
//! where the bars came from.
//!
//! - [`PriceSource`] — the provider boundary: symbol + [`TimeRange`] → bars.
//! - [`CsvPriceSource`] — reads the existing `<root>/prices/<asset>_consolidated.csv`
//!   layout, so the committed seed data works unchanged.
//! - [`MemorySource`] — the same boundary backed by in-memory [`Series`].
//! - [`Bar`] / [`Series`] — normalised OHLCV and the queries over it.
//! - [`RawBar`] — the provider-shaped row; [`RawBar::normalize`] is the single
//!   documented path into [`Bar`], so adding a provider is a small change.
//!
//! ## Coverage is never implicit
//!
//! The legacy `MockPriceAPI::get_price` returns the nearest endpoint for a
//! timestamp outside the data, so a backtest over a gap silently becomes a flat
//! line. Here every point query returns a [`Coverage`] alongside the value, and
//! [`Series::resample`] emits explicit empty [`Bucket`]s for gaps. Callers that
//! must not extrapolate check [`Coverage::is_in_range`].
//!
//! ## Conventions
//! - Timestamps are UNIX **seconds**; millisecond epochs are normalised on the
//!   way in (see [`normalize_epoch`]).
//! - Symbols are case-insensitive; sources key on the upper-case form.
//! - [`TimeRange`] bounds are **inclusive** on both ends.
//!
//! ## Example
//!
//! ```no_run
//! use ank_data::{CsvPriceSource, Coverage, PriceSource, TimeRange};
//!
//! let src = CsvPriceSource::new("apps/api/data");
//! let series = src.series("ETH", TimeRange::all())?;
//!
//! // A quote past the end of the file is reported, not silently flattened.
//! let q = series.close_at(u64::MAX).expect("non-empty series");
//! assert_eq!(q.coverage, Coverage::ClampedAfter);
//! # Ok::<(), anyhow::Error>(())
//! ```

mod bar;
mod csv_source;
mod series;
mod source;

pub use bar::{normalize_epoch, Bar, RawBar};
pub use csv_source::CsvPriceSource;
pub use series::{Bucket, Coverage, Quote, Sample, Series, TimeRange};
pub use source::{MemorySource, PriceSource};
