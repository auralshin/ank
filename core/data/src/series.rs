//! Time ranges, the [`Series`] container, and coverage-aware queries.

use ank_accounting::Timestamp;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::bar::{Bar, RawBar};

/// An inclusive `[start, end]` window of UNIX seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    /// First timestamp included.
    pub start: Timestamp,
    /// Last timestamp included.
    pub end: Timestamp,
}

impl TimeRange {
    /// Build a range, rejecting `start > end`.
    ///
    /// An inverted range is always a caller bug (swapped arguments, a bad CLI
    /// flag); silently returning nothing would hide it.
    pub fn new(start: Timestamp, end: Timestamp) -> Result<Self> {
        if start > end {
            bail!("time range start {start} is after end {end}");
        }
        Ok(Self { start, end })
    }

    /// The unbounded range — every timestamp a source can hold.
    pub fn all() -> Self {
        Self {
            start: 0,
            end: u64::MAX,
        }
    }

    /// Whether `ts` falls inside the window.
    pub fn contains(&self, ts: Timestamp) -> bool {
        ts >= self.start && ts <= self.end
    }
}

/// How a point query related to the data actually present.
///
/// Returned with every value so a caller can refuse extrapolated numbers. A
/// backtest that runs past the end of its price file gets `ClampedAfter` on
/// every tick instead of a flat line that looks like a calm market.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Coverage {
    /// A bar exists at exactly the queried timestamp.
    Exact,
    /// Inside the covered span, between two bars; the value was carried
    /// forward from the preceding bar (step semantics).
    Held,
    /// Inside the covered span, between two bars; the value was linearly
    /// interpolated between the neighbours.
    Interpolated,
    /// Before the first bar. The value is the first bar's, i.e. extrapolated.
    ClampedBefore,
    /// After the last bar. The value is the last bar's, i.e. extrapolated.
    ClampedAfter,
}

impl Coverage {
    /// Whether the query landed inside the series' covered span.
    ///
    /// `false` means the value is an extrapolation of an endpoint and carries
    /// no information about the queried instant.
    pub fn is_in_range(&self) -> bool {
        !matches!(self, Coverage::ClampedBefore | Coverage::ClampedAfter)
    }
}

/// A bar located by [`Series::at_or_before`], with its coverage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample<'a> {
    /// The located bar. Its `ts` is at or before the queried timestamp.
    pub bar: &'a Bar,
    /// One of [`Coverage::Exact`], [`Coverage::Held`], [`Coverage::ClampedAfter`].
    pub coverage: Coverage,
}

/// A close price for an arbitrary instant, with its coverage.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quote {
    /// The timestamp that was queried (not the bar's timestamp).
    pub ts: Timestamp,
    /// Close price at `ts` under the rule named by `coverage`.
    pub price: f64,
    /// How `price` was obtained.
    pub coverage: Coverage,
}

impl Quote {
    /// The price, but only when the query landed inside the covered span.
    ///
    /// The idiomatic way to opt out of extrapolation:
    /// `series.close_at(ts).and_then(|q| q.in_range_price())`.
    pub fn in_range_price(&self) -> Option<f64> {
        self.coverage.is_in_range().then_some(self.price)
    }
}

/// One interval of a [`Series::resample`] result.
///
/// `bar` is `None` when no source bar fell in `[start, end)`. Gaps are emitted
/// rather than skipped so the caller sees missing history instead of a
/// silently shorter series.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    /// Bucket start, UNIX seconds, inclusive.
    pub start: Timestamp,
    /// Bucket end, UNIX seconds, exclusive.
    pub end: Timestamp,
    /// Aggregate of the bars in the bucket, or `None` if it held no data.
    pub bar: Option<Bar>,
}

/// OHLCV history for one symbol: sorted by timestamp, one bar per timestamp.
///
/// Both invariants are established at construction, so every query is a binary
/// search and callers never have to re-check ordering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Series {
    symbol: String,
    bars: Vec<Bar>,
}

impl Series {
    /// Build from already-normalised bars, sorting and de-duplicating.
    ///
    /// De-duplication keeps the **last** row for a repeated timestamp in the
    /// order supplied. Providers append corrections to a file rather than
    /// rewriting it, so the later row is the newer truth. The sort is stable,
    /// so "later" is well defined and the result is deterministic.
    ///
    /// An empty series is legal — it is the honest result of a range query
    /// over a gap. Sources decide for themselves whether an empty *file* is an
    /// error.
    pub fn from_bars(symbol: impl Into<String>, mut bars: Vec<Bar>) -> Self {
        bars.sort_by_key(|b| b.ts);
        let mut deduped: Vec<Bar> = Vec::with_capacity(bars.len());
        for b in bars {
            match deduped.last_mut() {
                Some(prev) if prev.ts == b.ts => *prev = b,
                _ => deduped.push(b),
            }
        }
        Self {
            symbol: symbol.into(),
            bars: deduped,
        }
    }

    /// Normalise provider rows (see [`RawBar::normalize`]) and build a series.
    ///
    /// Fails on the first invalid row, naming its index, because a provider
    /// emitting one bad bar is usually emitting a bad batch.
    pub fn from_raw(symbol: impl Into<String>, raw: &[RawBar]) -> Result<Self> {
        let symbol = symbol.into();
        let mut bars = Vec::with_capacity(raw.len());
        for (i, r) in raw.iter().enumerate() {
            bars.push(
                r.normalize()
                    .with_context(|| format!("{symbol}: bad bar at index {i}"))?,
            );
        }
        Ok(Self::from_bars(symbol, bars))
    }

    /// The symbol these bars belong to, as supplied at construction.
    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    /// All bars, sorted ascending by timestamp.
    pub fn bars(&self) -> &[Bar] {
        &self.bars
    }

    /// Number of bars.
    pub fn len(&self) -> usize {
        self.bars.len()
    }

    /// Whether the series holds no bars.
    pub fn is_empty(&self) -> bool {
        self.bars.is_empty()
    }

    /// First bar, if any.
    pub fn first(&self) -> Option<&Bar> {
        self.bars.first()
    }

    /// Last bar, if any.
    pub fn last(&self) -> Option<&Bar> {
        self.bars.last()
    }

    /// Covered span, `first.ts ..= last.ts`, or `None` when empty.
    pub fn span(&self) -> Option<TimeRange> {
        match (self.bars.first(), self.bars.last()) {
            (Some(f), Some(l)) => Some(TimeRange {
                start: f.ts,
                end: l.ts,
            }),
            _ => None,
        }
    }

    /// Whether `ts` lies within [`Series::span`].
    ///
    /// True does not imply a bar exists at `ts`, only that a query there is
    /// interpolation rather than extrapolation.
    pub fn covers(&self, ts: Timestamp) -> bool {
        self.span().is_some_and(|s| s.contains(ts))
    }

    /// Bars whose timestamps fall in `range` (both ends inclusive).
    pub fn range(&self, range: TimeRange) -> &[Bar] {
        let lo = self.bars.partition_point(|b| b.ts < range.start);
        let hi = self.bars.partition_point(|b| b.ts <= range.end);
        &self.bars[lo..hi]
    }

    /// A new series holding only the bars in `range`.
    pub fn subset(&self, range: TimeRange) -> Series {
        Series {
            symbol: self.symbol.clone(),
            bars: self.range(range).to_vec(),
        }
    }

    /// The most recent bar **at or before** `ts`.
    ///
    /// `None` when `ts` precedes the first bar: nothing was known yet, and
    /// there is no defensible value to return. This matches `Oracle::get`,
    /// which also yields nothing before its first sample.
    ///
    /// A hit past the last bar is returned with [`Coverage::ClampedAfter`] —
    /// stale, and flagged as such.
    pub fn at_or_before(&self, ts: Timestamp) -> Option<Sample<'_>> {
        let idx = self.bars.partition_point(|b| b.ts <= ts);
        let bar = self.bars.get(idx.checked_sub(1)?)?;
        let coverage = if bar.ts == ts {
            Coverage::Exact
        } else if idx == self.bars.len() {
            Coverage::ClampedAfter
        } else {
            Coverage::Held
        };
        Some(Sample { bar, coverage })
    }

    /// Close price at any instant, with the rule used to obtain it.
    ///
    /// Between bars the value is linearly interpolated on close, matching the
    /// legacy `MockPriceAPI::get_price`. Unlike it, a timestamp outside the
    /// covered span is reported as [`Coverage::ClampedBefore`] /
    /// [`Coverage::ClampedAfter`] instead of passing for a real observation.
    ///
    /// `None` only when the series is empty.
    pub fn close_at(&self, ts: Timestamp) -> Option<Quote> {
        let first = self.bars.first()?;
        let last = self.bars.last()?;
        if ts < first.ts {
            return Some(Quote {
                ts,
                price: first.close,
                coverage: Coverage::ClampedBefore,
            });
        }
        if ts > last.ts {
            return Some(Quote {
                ts,
                price: last.close,
                coverage: Coverage::ClampedAfter,
            });
        }

        let idx = self.bars.partition_point(|b| b.ts < ts);
        let at = &self.bars[idx];
        if at.ts == ts {
            return Some(Quote {
                ts,
                price: at.close,
                coverage: Coverage::Exact,
            });
        }
        // Span-checked above, and no exact hit, so a strictly earlier bar exists.
        let before = &self.bars[idx - 1];
        let dt = (at.ts - before.ts) as f64;
        let w = (ts - before.ts) as f64 / dt;
        Some(Quote {
            ts,
            price: before.close + (at.close - before.close) * w,
            coverage: Coverage::Interpolated,
        })
    }

    /// Aggregate into contiguous buckets of `interval_secs`.
    ///
    /// Buckets are `[start, start + interval)`, aligned to multiples of
    /// `interval_secs` since the epoch — not to the first bar — so series from
    /// different sources bucket identically and can be joined. The result runs
    /// from the bucket containing the first bar to the one containing the
    /// last, with **no buckets omitted**: an interval with no source bars
    /// yields `Bucket { bar: None, .. }`.
    ///
    /// Aggregation is the usual OHLCV roll-up: first `open`, max `high`, min
    /// `low`, last `close`, summed `volume`.
    ///
    /// # Errors
    /// - `interval_secs == 0`.
    /// - `interval_secs` finer than the tightest spacing already present. This
    ///   is a coarsening operation; a finer grid would only fabricate empty
    ///   buckets between every pair of real bars.
    pub fn resample(&self, interval_secs: u64) -> Result<Vec<Bucket>> {
        if interval_secs == 0 {
            bail!("resample interval must be > 0");
        }
        let (Some(first), Some(last)) = (self.bars.first(), self.bars.last()) else {
            return Ok(Vec::new());
        };
        if let Some(min_gap) = self
            .bars
            .windows(2)
            .map(|w| w[1].ts - w[0].ts)
            .min()
            .filter(|g| interval_secs < *g)
        {
            bail!(
                "resample interval {interval_secs}s is finer than the series' {min_gap}s spacing"
            );
        }

        let align = |ts: Timestamp| ts - ts % interval_secs;
        let (first_start, last_start) = (align(first.ts), align(last.ts));
        let n = ((last_start - first_start) / interval_secs + 1) as usize;

        let mut out = Vec::with_capacity(n);
        let mut bars = self.bars.iter().peekable();
        let mut start = first_start;
        loop {
            let end = start.saturating_add(interval_secs);
            let mut agg: Option<Bar> = None;
            while bars.peek().is_some_and(|b| b.ts < end) {
                let b = bars.next().expect("peeked");
                agg = Some(match agg {
                    None => Bar { ts: start, ..*b },
                    Some(a) => Bar {
                        high: a.high.max(b.high),
                        low: a.low.min(b.low),
                        close: b.close,
                        volume: a.volume + b.volume,
                        ..a
                    },
                });
            }
            out.push(Bucket {
                start,
                end,
                bar: agg,
            });
            if start == last_start {
                break;
            }
            start += interval_secs;
        }
        Ok(out)
    }
}
