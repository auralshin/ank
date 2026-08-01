//! Loading and normalisation behaviour of [`CsvPriceSource`].

use std::path::{Path, PathBuf};

use ank_data::{CsvPriceSource, PriceSource, TimeRange};
use tempfile::TempDir;

const HEADER: &str = "timestamp,open,high,low,close,volume\n";

/// Write `body` as `<tmp>/prices/<symbol>_consolidated.csv` and return the root.
fn data_root(tmp: &TempDir, symbol: &str, body: &str) -> PathBuf {
    let prices = tmp.path().join("prices");
    std::fs::create_dir_all(&prices).unwrap();
    std::fs::write(
        prices.join(format!("{}_consolidated.csv", symbol.to_lowercase())),
        body,
    )
    .unwrap();
    tmp.path().to_path_buf()
}

#[test]
fn loads_well_formed_csv() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "eth",
        &format!(
            "{HEADER}\
             1704067200,2300.0,2310.0,2290.0,2305.0,100.0\n\
             1704070800,2305.0,2320.0,2300.0,2315.0,200.0\n"
        ),
    );

    let series = CsvPriceSource::new(&root).load("ETH").unwrap();

    assert_eq!(series.symbol(), "ETH");
    assert_eq!(series.len(), 2);
    let first = series.first().unwrap();
    assert_eq!(first.ts, 1_704_067_200);
    assert_eq!(first.open, 2300.0);
    assert_eq!(first.high, 2310.0);
    assert_eq!(first.low, 2290.0);
    assert_eq!(first.close, 2305.0);
    assert_eq!(first.volume, 100.0);
    assert_eq!(series.last().unwrap().ts, 1_704_070_800);
}

#[test]
fn symbol_lookup_is_case_insensitive() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "eth",
        &format!("{HEADER}1704067200,1.0,1.0,1.0,1.0,1.0\n"),
    );
    let src = CsvPriceSource::new(&root);

    assert_eq!(src.load("eth").unwrap().symbol(), "ETH");
    assert_eq!(src.load("Eth").unwrap().len(), 1);
}

#[test]
fn millisecond_timestamps_are_normalised() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "btc",
        // Second row is milliseconds; a concatenated file can mix both units.
        &format!(
            "{HEADER}\
             1704067200,1.0,1.0,1.0,1.0,1.0\n\
             1704070800000,2.0,2.0,2.0,2.0,2.0\n"
        ),
    );

    let series = CsvPriceSource::new(&root).load("BTC").unwrap();

    assert_eq!(
        series.bars().iter().map(|b| b.ts).collect::<Vec<_>>(),
        vec![1_704_067_200, 1_704_070_800]
    );
}

#[test]
fn unsorted_rows_are_sorted() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "eth",
        &format!(
            "{HEADER}\
             1704074400,3.0,3.0,3.0,3.0,3.0\n\
             1704067200,1.0,1.0,1.0,1.0,1.0\n\
             1704070800,2.0,2.0,2.0,2.0,2.0\n"
        ),
    );

    let series = CsvPriceSource::new(&root).load("ETH").unwrap();

    assert_eq!(
        series.bars().iter().map(|b| b.ts).collect::<Vec<_>>(),
        vec![1_704_067_200, 1_704_070_800, 1_704_074_400]
    );
}

#[test]
fn duplicate_timestamps_keep_the_last_row() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "eth",
        // Same timestamp three times, including one out of order: the last
        // occurrence in file order must win, deterministically.
        &format!(
            "{HEADER}\
             1704067200,1.0,1.0,1.0,10.0,1.0\n\
             1704070800,9.0,9.0,9.0,90.0,9.0\n\
             1704067200,2.0,2.0,2.0,20.0,2.0\n\
             1704067200,3.0,3.0,3.0,30.0,3.0\n"
        ),
    );

    let series = CsvPriceSource::new(&root).load("ETH").unwrap();

    assert_eq!(series.len(), 2);
    assert_eq!(series.first().unwrap().close, 30.0);
    assert_eq!(series.first().unwrap().volume, 3.0);
    assert_eq!(series.last().unwrap().close, 90.0);
}

#[test]
fn empty_file_errors() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(&tmp, "eth", "");

    let err = CsvPriceSource::new(&root).load("ETH").unwrap_err();

    assert!(
        err.to_string().contains("no data rows"),
        "unexpected error: {err}"
    );
}

#[test]
fn header_only_file_errors() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(&tmp, "eth", HEADER);

    let err = CsvPriceSource::new(&root).load("ETH").unwrap_err();

    assert!(
        err.to_string().contains("no data rows"),
        "unexpected error: {err}"
    );
}

#[test]
fn missing_file_errors_with_the_path() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "eth",
        &format!("{HEADER}1704067200,1.0,1.0,1.0,1.0,1.0\n"),
    );

    let err = CsvPriceSource::new(&root).load("SOL").unwrap_err();

    let msg = err.to_string();
    assert!(msg.contains("no price file for SOL"), "unexpected: {msg}");
    assert!(msg.contains("sol_consolidated.csv"), "unexpected: {msg}");
}

#[test]
fn malformed_row_errors_with_the_line_number() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "eth",
        &format!(
            "{HEADER}\
             1704067200,1.0,1.0,1.0,1.0,1.0\n\
             1704070800,not-a-number,1.0,1.0,1.0,1.0\n"
        ),
    );

    let err = CsvPriceSource::new(&root).load("ETH").unwrap_err();

    assert!(err.to_string().contains("line 3"), "unexpected: {err}");
}

#[test]
fn inconsistent_row_errors() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "eth",
        &format!("{HEADER}1704067200,1.0,1.0,5.0,1.0,1.0\n"),
    );

    let err = CsvPriceSource::new(&root).load("ETH").unwrap_err();

    let chain = format!("{err:#}");
    assert!(chain.contains("high 1 below low 5"), "unexpected: {chain}");
}

#[test]
fn symbols_lists_the_prices_directory_sorted() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(&tmp, "eth", &format!("{HEADER}1,1.0,1.0,1.0,1.0,1.0\n"));
    data_root(&tmp, "btc", &format!("{HEADER}1,1.0,1.0,1.0,1.0,1.0\n"));
    // Unrelated files in the directory must not become symbols.
    std::fs::write(tmp.path().join("prices").join("notes.txt"), "x").unwrap();

    let symbols = CsvPriceSource::new(&root).symbols().unwrap();

    assert_eq!(symbols, vec!["BTC".to_string(), "ETH".to_string()]);
}

#[test]
fn symbols_errors_when_the_directory_is_absent() {
    let tmp = TempDir::new().unwrap();

    let err = CsvPriceSource::new(tmp.path()).symbols().unwrap_err();

    assert!(err.to_string().contains("listing"), "unexpected: {err}");
}

#[test]
fn trait_query_restricts_to_the_range() {
    let tmp = TempDir::new().unwrap();
    let root = data_root(
        &tmp,
        "eth",
        &format!(
            "{HEADER}\
             100,1.0,1.0,1.0,1.0,1.0\n\
             200,2.0,2.0,2.0,2.0,2.0\n\
             300,3.0,3.0,3.0,3.0,3.0\n"
        ),
    );
    let src = CsvPriceSource::new(&root);

    // Bounds are inclusive on both ends.
    let series = src
        .series("ETH", TimeRange::new(200, 300).unwrap())
        .unwrap();
    assert_eq!(
        series.bars().iter().map(|b| b.ts).collect::<Vec<_>>(),
        vec![200, 300]
    );

    // A range over a gap is empty, not an error.
    let none = src
        .series("ETH", TimeRange::new(400, 500).unwrap())
        .unwrap();
    assert!(none.is_empty());

    assert_eq!(src.series("ETH", TimeRange::all()).unwrap().len(), 3);
}

#[test]
fn reads_the_committed_seed_dataset_unchanged() {
    // Guards the promise that the existing on-disk layout needs no migration.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/api/data");
    let src = CsvPriceSource::new(&root);

    let symbols = src.symbols().unwrap();
    assert!(symbols.contains(&"ETH".to_string()), "got {symbols:?}");

    let eth = src.load("ETH").unwrap();
    assert_eq!(eth.len(), 720);
    let span = eth.span().unwrap();
    assert_eq!(span.start, 1_704_067_200);
    assert!(eth.covers(span.start + 3600));
}
