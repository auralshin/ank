use std::collections::BTreeMap;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use ank_accounting::Timestamp;

pub trait Oracle {
    fn get(&self, ts: Timestamp, key: &str) -> Option<f64>;
    fn latest(&self, key: &str) -> Option<(Timestamp, f64)>;
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SimpleOracle {
    // key -> vec of (ts, price), sorted by ts asc
    pub data: IndexMap<String, Vec<(Timestamp, f64)>>,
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
        let p: u128 = r.price_e18.replace('_', "").parse().unwrap_or(0);
        o.insert(r.key, r.ts, p);
    }
    Ok(o)
}

impl Oracle for SimpleOracle {
    fn get(&self, ts: Timestamp, key: &str) -> Option<f64> {
        self.data
            .get(key)
            .and_then(|v| match v.binary_search_by_key(&ts, |(t, _)| *t) {
                Ok(i) => Some(v[i].1),
                Err(0) => None,
                Err(i) => Some(v[i - 1].1),
            })
    }
    fn latest(&self, key: &str) -> Option<(Timestamp, f64)> {
        self.data.get(key).and_then(|v| v.last().copied())
    }
}
