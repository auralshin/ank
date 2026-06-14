//! Behavioural tests for `SimpleOracle` and routed price CSV loading.

use ank_oracle::{load_prices_csv, Oracle, SimpleOracle};
use tempfile::TempDir;

const WAD: u128 = 1_000_000_000_000_000_000;

fn oracle_with(samples: &[(&str, u64, u128)]) -> SimpleOracle {
    let mut o = SimpleOracle::default();
    for (k, ts, p) in samples {
        o.insert((*k).to_string(), *ts, *p);
    }
    o
}

// --------------------------------------------------------------- lookups

#[test]
fn latest_at_returns_the_sample_at_or_before_the_query() {
    let o = oracle_with(&[("ETH", 100, 2_000 * WAD), ("ETH", 200, 2_500 * WAD)]);

    assert_eq!(
        o.latest_at("ETH", 100),
        Some((100, 2_000 * WAD)),
        "exact hit"
    );
    assert_eq!(
        o.latest_at("ETH", 150),
        Some((100, 2_000 * WAD)),
        "between samples resolves backwards, never forwards"
    );
    assert_eq!(o.latest_at("ETH", 200), Some((200, 2_500 * WAD)));
    assert_eq!(
        o.latest_at("ETH", 10_000),
        Some((200, 2_500 * WAD)),
        "past the end holds the last sample"
    );
}

#[test]
fn a_query_before_the_first_sample_has_no_answer() {
    let o = oracle_with(&[("ETH", 100, 2_000 * WAD)]);
    assert_eq!(o.latest_at("ETH", 99), None);
    assert_eq!(o.get(99, "ETH"), None);
}

#[test]
fn an_unknown_key_has_no_answer() {
    let o = oracle_with(&[("ETH", 100, 2_000 * WAD)]);
    assert_eq!(o.latest_at("DOGE", 100), None);
    assert_eq!(o.latest_e18("DOGE"), None);
    assert_eq!(o.latest("DOGE"), None);
}

#[test]
fn keys_are_independent() {
    let o = oracle_with(&[
        ("ETH", 100, 2_000 * WAD),
        ("BTC", 150, 40_000 * WAD),
        ("ETH", 200, 2_500 * WAD),
    ]);
    assert_eq!(o.latest_at("ETH", 175), Some((100, 2_000 * WAD)));
    assert_eq!(o.latest_at("BTC", 175), Some((150, 40_000 * WAD)));
    assert_eq!(o.latest_e18("ETH"), Some((200, 2_500 * WAD)));
    assert_eq!(o.latest_e18("BTC"), Some((150, 40_000 * WAD)));
}

#[test]
fn out_of_order_inserts_still_resolve_chronologically() {
    // Backing store is a BTreeMap, so insertion order must not matter.
    let o = oracle_with(&[
        ("ETH", 300, 3_000 * WAD),
        ("ETH", 100, 1_000 * WAD),
        ("ETH", 200, 2_000 * WAD),
    ]);
    assert_eq!(o.latest_at("ETH", 250), Some((200, 2_000 * WAD)));
    assert_eq!(o.latest_e18("ETH"), Some((300, 3_000 * WAD)));
}

#[test]
fn reinserting_a_timestamp_overwrites_it() {
    let mut o = SimpleOracle::default();
    o.insert("ETH".into(), 100, 2_000 * WAD);
    o.insert("ETH".into(), 100, 2_100 * WAD);
    assert_eq!(o.latest_at("ETH", 100), Some((100, 2_100 * WAD)));
}

// ------------------------------------------------------------ float views

#[test]
fn float_helpers_agree_with_the_e18_series() {
    let o = oracle_with(&[("ETH", 100, 2_000 * WAD), ("ETH", 200, 2_500 * WAD)]);
    assert_eq!(o.get_f64(150, "ETH"), Some(2_000.0));
    assert_eq!(o.latest_f64("ETH"), Some((200, 2_500.0)));
    // The trait impl reads through to the same canonical series.
    assert_eq!(o.get(150, "ETH"), Some(2_000.0));
    assert_eq!(o.latest("ETH"), Some((200, 2_500.0)));
}

#[test]
fn sub_unit_prices_survive_the_float_conversion() {
    let o = oracle_with(&[("SHIB", 1, WAD / 100_000)]);
    let p = o.get_f64(1, "SHIB").unwrap();
    assert!((p - 0.00001).abs() < 1e-12, "got {p}");
}

// ----------------------------------------------------------------- csv i/o

fn write_csv(dir: &TempDir, body: &str) -> String {
    let p = dir.path().join("prices.csv");
    std::fs::write(&p, body).unwrap();
    p.to_str().unwrap().to_string()
}

#[test]
fn prices_csv_loads_into_the_series() {
    let dir = TempDir::new().unwrap();
    let path = write_csv(
        &dir,
        "ts,key,price_e18\n100,ETH,2000000000000000000000\n200,ETH,2500000000000000000000\n100,BTC,40000000000000000000000\n",
    );
    let o = load_prices_csv(&path).unwrap();
    assert_eq!(o.latest_at("ETH", 150), Some((100, 2_000 * WAD)));
    assert_eq!(o.latest_e18("ETH"), Some((200, 2_500 * WAD)));
    assert_eq!(o.latest_at("BTC", 100), Some((100, 40_000 * WAD)));
}

#[test]
fn underscores_in_prices_are_stripped() {
    let dir = TempDir::new().unwrap();
    let path = write_csv(&dir, "ts,key,price_e18\n1,ETH,2000_000000000000000000\n");
    let o = load_prices_csv(&path).unwrap();
    assert_eq!(o.latest_at("ETH", 1), Some((1, 2_000 * WAD)));
}

#[test]
fn zero_and_unparsable_prices_are_skipped_not_fatal() {
    let dir = TempDir::new().unwrap();
    let path = write_csv(
        &dir,
        "ts,key,price_e18\n1,ETH,0\n2,ETH,abc\n3,ETH,1000000000000000000\n",
    );
    let o = load_prices_csv(&path).unwrap();
    assert_eq!(o.latest_at("ETH", 1), None, "zero row dropped");
    assert_eq!(o.latest_at("ETH", 2), None, "unparsable row dropped");
    assert_eq!(o.latest_at("ETH", 3), Some((3, WAD)));
}

#[test]
fn a_header_only_csv_yields_an_empty_oracle() {
    let dir = TempDir::new().unwrap();
    let path = write_csv(&dir, "ts,key,price_e18\n");
    let o = load_prices_csv(&path).unwrap();
    assert_eq!(o.latest_e18("ETH"), None);
}

#[test]
fn a_missing_csv_is_an_error() {
    assert!(load_prices_csv("/nonexistent/prices.csv").is_err());
}
