use std::collections::BTreeMap;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_accounting::Timestamp;
#[cfg(feature = "ts-bindings")]
use ts_rs::TS;

pub trait Oracle {
    fn get(&self, ts: Timestamp, key: &str) -> Option<f64>;
    fn latest(&self, key: &str) -> Option<(Timestamp, f64)>;
}

#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DataPoint {
    #[cfg_attr(feature = "ts-bindings", ts(type = "number"))]
    pub ts: Timestamp,
    #[cfg_attr(feature = "ts-bindings", ts(type = "string"))]
    pub value: f64,
    pub price_e18: (),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-bindings", derive(TS))]
#[cfg_attr(feature = "ts-bindings", ts(export))]
pub struct SimpleOracle {
    #[cfg_attr(feature = "ts-bindings", ts(type = "Record<string, Array<DataPoint>>"))]
    pub data: IndexMap<String, Vec<DataPoint>>,

    #[cfg_attr(
        feature = "ts-bindings",
        ts(type = "Record<string, Record<number, string>>")
    )]
    pub series: IndexMap<String, BTreeMap<u64, u128>>,
}

impl SimpleOracle {
    pub fn insert(&mut self, key: String, ts: u64, price_e18: u128) {
        self.series.entry(key).or_default().insert(ts, price_e18);
    }
    pub fn latest_at(&self, key: &str, ts: u64) -> Option<(u64, u128)> {
        self.series
            .get(key)
            .and_then(|bt| bt.range(..=ts).next_back().map(|(t, p)| (*t, *p)))
    }
}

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
            } else {
                // skip zero/blank/as-bad data
            }
        } else {
            // skip unparsable row
        }
    }
    Ok(o)
}

impl Oracle for SimpleOracle {
    fn get(&self, ts: Timestamp, key: &str) -> Option<f64> {
        self.data
            .get(key)
            .and_then(|v| match v.binary_search_by_key(&ts, |d| d.ts) {
                Ok(i) => Some(v[i].value),
                Err(0) => None,
                Err(i) => Some(v[i - 1].value),
            })
    }
    fn latest(&self, key: &str) -> Option<(Timestamp, f64)> {
        self.data
            .get(key)
            .and_then(|v| v.last().map(|d| (d.ts, d.value)))
    }
}
