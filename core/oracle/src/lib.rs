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
}

impl SimpleOracle {
    pub fn insert(&mut self, key: impl Into<String>, ts: Timestamp, price: f64) {
        let k = key.into();
        let v = self.data.entry(k).or_default();
        match v.binary_search_by_key(&ts, |(t, _)| *t) {
            Ok(i) => v[i] = (ts, price),
            Err(i) => v.insert(i, (ts, price)),
        }
    }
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

pub fn load_prices_csv(path: &str) -> anyhow::Result<SimpleOracle> {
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
        // store as f64 for quick reads (derived analytics only)
        o.insert(r.key, r.ts, p as f64);
    }
    Ok(o)
}
