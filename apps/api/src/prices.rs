// apps/api/src/prices.rs
use anyhow::{anyhow, Result};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::mock_price_api::{Asset, MockPriceAPI};
use crate::types::{PriceConfig, PriceRoute, SimParams, TsRange};
use ank_replay::{apply_rows_at_ts, ChainEvent};

#[inline]
fn normalize_epoch(ts: u64) -> u64 {
    if ts > 10_000_000_000 {
        ts / 1000
    } else {
        ts
    }
}

#[inline]
fn normalize_range(start: u64, end: u64) -> (u64, u64) {
    (normalize_epoch(start), normalize_epoch(end))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Ohlc {
    ts: u64,
    o: u128,
    h: u128,
    l: u128,
    c: u128,
}

pub struct PriceFeed {
    events: Vec<(String, ChainEvent)>,
    ts_list: Vec<u64>,
}

impl PriceFeed {
    pub fn new(cfg: &PriceConfig) -> Result<Self> {
        match cfg {
            PriceConfig::Constant { .. } => Ok(Self {
                events: vec![],
                ts_list: vec![],
            }),
            PriceConfig::Simulated {
                params,
                routes,
                interval_secs,
            } => {
                let start = parse_e18(&params.start_price_e18)?;
                let candles = synth_candles_from_sim(params, start, *interval_secs, 10_000)?;
                Ok(Self::from_candles(candles, routes)?)
            }
            PriceConfig::HistoricalCsv {
                range,
                interval_secs,
                seed,
                routes,
                start_price_e18,
            } => {
                let start = parse_e18(start_price_e18)?;
                let candles = mock_fetch_ohlc(range, *interval_secs, *seed, start)?;
                Ok(Self::from_candles(candles, routes)?)
            }
            PriceConfig::Historical {
                range,
                interval_secs,
                routes,
                data_dir,
            } => Ok(Self::from_historical_routes(
                range,
                *interval_secs,
                routes,
                data_dir,
            )?),
        }
    }

    /// Create PriceFeed from historical data with proper multi-asset support
    fn from_historical_routes(
        range: &TsRange,
        interval_secs: u64,
        routes: &[PriceRoute],
        data_dir: &str,
    ) -> Result<Self> {
        let mut api = MockPriceAPI::new(data_dir);
        let mut events: Vec<(String, ChainEvent)> = Vec::new();
        let mut ts_set: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();

        // Process each route separately to get the correct price for each asset
        for route in routes {
            let asset = token_id_to_asset(route.token_id)?;

            // Normalize timestamps to handle ms vs seconds mismatch
            let (start_ts, end_ts) = normalize_range(range.start_ts, range.end_ts);

            // Get price data for this specific asset
            let price_data =
                api.get_ohlc_resampled(asset.clone(), start_ts, end_ts, interval_secs)?;

            println!(
                "Loading {} price points for token {} ({:?}), ts=[{}..{}], interval={}s",
                price_data.len(),
                route.token_id,
                asset,
                start_ts,
                end_ts,
                interval_secs
            );

            // Create price events for this route
            for pd in price_data {
                let price_e18 = (pd.close * 1e18) as u128;

                let payload = serde_json::json!({
                    "kind": "set_price",
                    "token": route.token_id,
                    "price_e18": price_e18.to_string()
                });

                events.push((
                    route.target.clone(),
                    ChainEvent {
                        ts: pd.timestamp,
                        market_hint: None,
                        payload,
                    },
                ));

                ts_set.insert(pd.timestamp);
            }
        }

        if events.is_empty() {
            return Err(anyhow!(
                "No historical price events generated for any routes (check ms vs s, data_dir, and range)"
            ));
        }

        println!(
            "Generated {} price events across {} unique timestamps",
            events.len(),
            ts_set.len()
        );

        Ok(Self {
            events,
            ts_list: ts_set.into_iter().collect(),
        })
    }

    fn from_candles(candles: Vec<Ohlc>, routes: &[PriceRoute]) -> Result<Self> {
        let mut events: Vec<(String, ChainEvent)> = Vec::new();
        let mut ts_set: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();

        for c in candles {
            for r in routes {
                let payload = serde_json::json!({
                    "kind": "set_price",
                    "token": r.token_id,
                    "price_e18": c.c.to_string()
                });
                events.push((
                    r.target.clone(),
                    ChainEvent {
                        ts: c.ts,
                        market_hint: None,
                        payload,
                    },
                ));
            }
            ts_set.insert(c.ts);
        }
        Ok(Self {
            events,
            ts_list: ts_set.into_iter().collect(),
        })
    }

    /// Apply all events at this timestamp into the registry.
    pub fn apply_at(
        &self,
        registry: &mut IndexMap<String, Box<dyn ank_protocol::Protocol>>,
        ts: u64,
    ) -> Result<()> {
        if self.events.is_empty() {
            return Ok(());
        }
        apply_rows_at_ts(registry, &self.events, ts)
    }

    pub fn timepoints(&self) -> &[u64] {
        &self.ts_list
    }
}

// -------------------- helpers --------------------

fn parse_e18(s: &str) -> Result<u128> {
    s.replace('_', "")
        .parse::<u128>()
        .map_err(|_| anyhow!("bad e18 string"))
}

/// Naive Box–Muller + drift. Deterministic xorshift-based RNG.
fn synth_candles_from_sim(
    p: &SimParams,
    start_price: u128,
    interval_secs: u64,
    steps: usize,
) -> Result<Vec<Ohlc>> {
    let mut out = Vec::with_capacity(steps);
    let mut ts = 0u64;
    let mut prev = start_price;
    let mut rng = Rng::new(0x9E3779B97F4A7C15);

    let sigma = p.sigma_bps as f64 / 10_000.0;
    let drift = p.drift_bps as f64 / 10_000.0;
    let fat = p.fat_tails;

    for i in 0..steps {
        let mut z = rng.normal01();
        if fat {
            z *= 1.8;
        }
        if p.drift_steps > 0 && (i as u64) % p.drift_steps == 0 {
            z += drift;
        }
        let base = prev as f64 / 1e18f64;
        let close = (base * (1.0 + sigma * z)).max(0.0);
        let (o, c) = (base, close);
        let h = o.max(c) * 1.001;
        let l = o.min(c) * 0.999;
        let to_e18 = |x: f64| -> u128 { (x * 1e18f64) as u128 };
        out.push(Ohlc {
            ts,
            o: to_e18(o),
            h: to_e18(h),
            l: to_e18(l),
            c: to_e18(c),
        });
        prev = to_e18(c);
        ts = ts.saturating_add(interval_secs);
    }
    Ok(out)
}

fn mock_fetch_ohlc(
    range: &TsRange,
    interval_secs: u64,
    seed: u64,
    start_price: u128,
) -> Result<Vec<Ohlc>> {
    let mut out = Vec::new();
    let mut ts = range.start_ts;
    let mut prev = start_price;
    let mut rng = Rng::new(seed);

    while ts <= range.end_ts {
        let base = prev as f64 / 1e18f64;
        let noise = (rng.next_f64() - 0.5) * 0.004; // ±0.2%
        let o = base;
        let c = (base * (1.0 + noise)).max(0.0);
        let h = o.max(c) * 1.0005;
        let l = o.min(c) * 0.9995;
        let mk = |x: f64| -> u128 { (x * 1e18f64) as u128 };
        out.push(Ohlc {
            ts,
            o: mk(o),
            h: mk(h),
            l: mk(l),
            c: mk(c),
        });
        prev = mk(c);
        ts = ts.saturating_add(interval_secs);
    }
    Ok(out)
}

/// Fetch real OHLC data from MockPriceAPI for the given routes
fn fetch_real_ohlc(
    range: &TsRange,
    interval_secs: u64,
    routes: &[PriceRoute],
    data_dir: &str,
) -> Result<Vec<Ohlc>> {
    let mut api = MockPriceAPI::new(data_dir);

    if routes.is_empty() {
        return Err(anyhow!("No routes specified for historical price data"));
    }

    // We need to create a separate approach since different routes need different prices
    // For now, let's use the first route's asset price data as the baseline timeline
    // and we'll handle multi-asset pricing in the from_candles_with_routes function

    let first_route = &routes[0];
    let first_asset = token_id_to_asset(first_route.token_id)?;

    let price_data =
        api.get_ohlc_resampled(first_asset, range.start_ts, range.end_ts, interval_secs)?;

    if price_data.is_empty() {
        return Err(anyhow!(
            "No historical price data found for the specified range"
        ));
    }

    // Convert to our Ohlc format
    let mut all_candles = Vec::new();
    for pd in price_data {
        let to_e18 = |x: f64| -> u128 { (x * 1e18) as u128 };

        all_candles.push(Ohlc {
            ts: pd.timestamp,
            o: to_e18(pd.open),
            h: to_e18(pd.high),
            l: to_e18(pd.low),
            c: to_e18(pd.close),
        });
    }

    println!(
        "Loaded {} historical price candles for {} routes",
        all_candles.len(),
        routes.len()
    );

    Ok(all_candles)
}

/// Map token_id to Asset enum based on common token IDs
/// This mapping can be extended or made configurable as needed
fn token_id_to_asset(token_id: u32) -> Result<Asset> {
    match token_id {
        1 => Ok(Asset::ETH),   // ETH / WETH
        2 => Ok(Asset::BTC),   // WBTC / BTC
        3 => Ok(Asset::UNI),   // UNI
        4 => Ok(Asset::AAVE),  // AAVE
        5 => Ok(Asset::STETH), // stETH / wstETH
        _ => Err(anyhow!("Unsupported token_id for historical prices: {}. Supported tokens: ETH(1), BTC(2), UNI(3), AAVE(4), STETH(5)", token_id)),
    }
}

// Tiny deterministic RNG
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn next_f64(&mut self) -> f64 {
        let u = self.next_u64() >> 11;
        (u as f64) / ((1u64 << 53) as f64)
    }
    fn normal01(&mut self) -> f64 {
        let u1 = (self.next_f64().max(1e-12)).min(1.0 - 1e-12);
        let u2 = self.next_f64().max(1e-12);
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}
