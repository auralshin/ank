//! Query semantics of [`Series`]: coverage reporting and resampling.

use ank_data::{Bar, Coverage, MemorySource, PriceSource, RawBar, Series, TimeRange};

/// A bar whose OHLC are all `price`, for lookup tests.
fn flat(ts: u64, price: f64) -> Bar {
    Bar {
        ts,
        open: price,
        high: price,
        low: price,
        close: price,
        volume: 1.0,
    }
}

fn series(bars: Vec<Bar>) -> Series {
    Series::from_bars("ETH", bars)
}

#[test]
fn from_bars_sorts_and_dedups_keeping_the_last() {
    let s = series(vec![
        flat(300, 3.0),
        flat(100, 1.0),
        flat(100, 11.0),
        flat(200, 2.0),
    ]);

    assert_eq!(
        s.bars().iter().map(|b| (b.ts, b.close)).collect::<Vec<_>>(),
        vec![(100, 11.0), (200, 2.0), (300, 3.0)]
    );
}

#[test]
fn range_bounds_are_inclusive() {
    let s = series(vec![flat(100, 1.0), flat(200, 2.0), flat(300, 3.0)]);

    assert_eq!(s.range(TimeRange::new(100, 200).unwrap()).len(), 2);
    assert_eq!(s.range(TimeRange::new(101, 299).unwrap()).len(), 1);
    assert!(s.range(TimeRange::new(301, 400).unwrap()).is_empty());
    assert_eq!(s.subset(TimeRange::all()).len(), 3);
}

#[test]
fn inverted_range_is_rejected() {
    assert!(TimeRange::new(200, 100).is_err());
}

#[test]
fn at_or_before_reports_how_it_matched() {
    let s = series(vec![flat(100, 1.0), flat(200, 2.0)]);

    // Nothing was known before the first sample.
    assert!(s.at_or_before(99).is_none());

    let exact = s.at_or_before(100).unwrap();
    assert_eq!(exact.coverage, Coverage::Exact);
    assert_eq!(exact.bar.ts, 100);

    // Inside the span, carried forward from the preceding bar.
    let held = s.at_or_before(150).unwrap();
    assert_eq!(held.coverage, Coverage::Held);
    assert_eq!(held.bar.ts, 100);

    // Past the end: still the last bar, but flagged as extrapolation.
    let stale = s.at_or_before(10_000).unwrap();
    assert_eq!(stale.coverage, Coverage::ClampedAfter);
    assert_eq!(stale.bar.ts, 200);
    assert!(!stale.coverage.is_in_range());
}

#[test]
fn at_or_before_on_empty_series_is_none() {
    assert!(series(vec![]).at_or_before(100).is_none());
}

#[test]
fn close_at_interpolates_inside_the_span() {
    let s = series(vec![flat(100, 10.0), flat(200, 20.0)]);

    let exact = s.close_at(200).unwrap();
    assert_eq!(exact.coverage, Coverage::Exact);
    assert_eq!(exact.price, 20.0);

    let mid = s.close_at(150).unwrap();
    assert_eq!(mid.coverage, Coverage::Interpolated);
    assert_eq!(mid.price, 15.0);
    assert!(mid.coverage.is_in_range());
    assert_eq!(mid.in_range_price(), Some(15.0));
}

#[test]
fn out_of_range_query_is_clamped_not_exact() {
    // The whole point of Coverage: the legacy loader returned the endpoint
    // price here with no way to tell it apart from a real observation.
    let s = series(vec![flat(100, 10.0), flat(200, 20.0)]);

    let after = s.close_at(1_000_000).unwrap();
    assert_eq!(after.coverage, Coverage::ClampedAfter);
    assert_ne!(after.coverage, Coverage::Exact);
    assert_eq!(after.price, 20.0, "value is still the clamped endpoint");
    assert!(!after.coverage.is_in_range());
    assert_eq!(after.in_range_price(), None);

    let before = s.close_at(1).unwrap();
    assert_eq!(before.coverage, Coverage::ClampedBefore);
    assert_eq!(before.price, 10.0);
    assert_eq!(before.in_range_price(), None);

    assert!(!s.covers(1));
    assert!(!s.covers(1_000_000));
    assert!(s.covers(150));
}

#[test]
fn close_at_on_empty_series_is_none() {
    assert!(series(vec![]).close_at(100).is_none());
    assert!(series(vec![]).span().is_none());
}

#[test]
fn resample_emits_empty_buckets_for_gaps() {
    // Three bars, then a 540s hole, then two more.
    let s = series(vec![
        Bar {
            ts: 0,
            open: 1.0,
            high: 5.0,
            low: 1.0,
            close: 2.0,
            volume: 10.0,
        },
        Bar {
            ts: 60,
            open: 2.0,
            high: 3.0,
            low: 0.5,
            close: 2.5,
            volume: 20.0,
        },
        Bar {
            ts: 120,
            open: 2.5,
            high: 4.0,
            low: 2.0,
            close: 3.0,
            volume: 30.0,
        },
        Bar {
            ts: 660,
            open: 9.0,
            high: 9.0,
            low: 8.0,
            close: 8.5,
            volume: 40.0,
        },
        Bar {
            ts: 720,
            open: 8.5,
            high: 10.0,
            low: 8.5,
            close: 9.5,
            volume: 50.0,
        },
    ]);

    let buckets = s.resample(300).unwrap();

    assert_eq!(buckets.len(), 3);

    let first = buckets[0].bar.unwrap();
    assert_eq!((buckets[0].start, buckets[0].end), (0, 300));
    assert_eq!(first.ts, 0, "bucket bars are stamped with the bucket start");
    assert_eq!(first.open, 1.0);
    assert_eq!(first.high, 5.0);
    assert_eq!(first.low, 0.5);
    assert_eq!(first.close, 3.0);
    assert_eq!(first.volume, 60.0);

    // The hole is reported, not skipped.
    assert_eq!((buckets[1].start, buckets[1].end), (300, 600));
    assert!(buckets[1].bar.is_none());

    let last = buckets[2].bar.unwrap();
    assert_eq!(buckets[2].start, 600);
    assert_eq!(last.open, 9.0);
    assert_eq!(last.close, 9.5);
    assert_eq!(last.volume, 90.0);
}

#[test]
fn resample_buckets_align_to_epoch_multiples() {
    // Unaligned timestamps must not shift the grid, or two series bucketed
    // separately would never line up.
    let s = series(vec![flat(1_704_067_201, 1.0), flat(1_704_070_801, 2.0)]);

    let buckets = s.resample(3600).unwrap();

    assert_eq!(buckets.len(), 2);
    assert_eq!(buckets[0].start, 1_704_067_200);
    assert_eq!(buckets[1].start, 1_704_070_800);
    assert!(buckets.iter().all(|b| b.bar.is_some()));
}

#[test]
fn resample_of_empty_series_is_empty() {
    assert!(series(vec![]).resample(300).unwrap().is_empty());
}

#[test]
fn resample_rejects_zero_and_finer_intervals() {
    let s = series(vec![flat(0, 1.0), flat(3600, 2.0)]);

    assert!(s.resample(0).is_err());

    let err = s.resample(60).unwrap_err();
    assert!(err.to_string().contains("finer"), "unexpected: {err}");

    // Equal to the native spacing is a no-op coarsening, not an error.
    assert_eq!(s.resample(3600).unwrap().len(), 2);
}

#[test]
fn raw_bars_normalise_or_error() {
    let ok = RawBar {
        timestamp: 1_704_067_200_000,
        open: 1.0,
        high: 2.0,
        low: 0.5,
        close: 1.5,
        volume: 3.0,
    };
    assert_eq!(ok.normalize().unwrap().ts, 1_704_067_200);

    let nan = RawBar {
        close: f64::NAN,
        ..ok
    };
    assert!(nan.normalize().is_err());

    let negative = RawBar { volume: -1.0, ..ok };
    assert!(negative.normalize().is_err());

    let inverted = RawBar {
        high: 0.0,
        low: 1.0,
        ..ok
    };
    assert!(inverted.normalize().is_err());

    // Series::from_raw names the offending row.
    let err = Series::from_raw("ETH", &[ok, nan]).unwrap_err();
    assert!(
        format!("{err:#}").contains("index 1"),
        "unexpected: {err:#}"
    );
}

#[test]
fn memory_source_serves_the_trait() {
    let src = MemorySource::new([series(vec![flat(100, 1.0), flat(200, 2.0)])]);

    assert_eq!(src.symbols().unwrap(), vec!["ETH".to_string()]);
    assert_eq!(
        src.series("eth", TimeRange::new(150, 250).unwrap())
            .unwrap()
            .len(),
        1
    );
    assert!(src.series("SOL", TimeRange::all()).is_err());
}
