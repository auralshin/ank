use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[inline]
fn normalize_epoch(ts: u64) -> u64 {
    // If it's absurdly large for seconds, treat as milliseconds.
    // (10_000_000_000 seconds ≈ year 2286 — anything above is almost certainly ms)
    if ts > 10_000_000_000 {
        ts / 1000
    } else {
        ts
    }
}

/// OHLC price data for a specific timestamp
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PriceData {
    pub timestamp: u64, // seconds since UNIX_EPOCH
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

/// Supported assets for price data
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Asset {
    ETH,
    BTC,
    UNI,
    AAVE,
    STETH,
}

impl fmt::Display for Asset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl Asset {
    pub fn from_str(s: &str) -> Result<Self> {
        match s.to_uppercase().as_str() {
            "ETH" | "ETHEREUM" | "WETH" => Ok(Asset::ETH),
            "BTC" | "BITCOIN" | "WBTC" => Ok(Asset::BTC),
            "UNI" | "UNISWAP" => Ok(Asset::UNI),
            "AAVE" => Ok(Asset::AAVE),
            "STETH" | "WSTETH" => Ok(Asset::STETH),
            _ => Err(anyhow!("Unsupported asset: {}", s)),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Asset::ETH => "ETH",
            Asset::BTC => "BTC",
            Asset::UNI => "UNI",
            Asset::AAVE => "AAVE",
            Asset::STETH => "STETH",
        }
    }

    pub fn csv_filename(&self) -> String {
        format!("{}_consolidated.csv", self.as_str().to_lowercase())
    }
}

/// Mock Price API that acts as an external price data provider
pub struct MockPriceAPI {
    /// In-memory cache of price data indexed by asset
    price_cache: HashMap<Asset, Vec<PriceData>>,
    /// Directory where CSV files are stored (expects `<data_dir>/prices/*.csv`)
    data_dir: PathBuf,
}

impl MockPriceAPI {
    /// Create a new MockPriceAPI instance
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            price_cache: HashMap::new(),
            data_dir: data_dir.into(),
        }
    }

    fn csv_path_for(&self, asset: &Asset) -> PathBuf {
        self.data_dir.join("prices").join(asset.csv_filename())
    }

    /// Load price data from CSV file for a specific asset into cache
    fn load_asset_data(&mut self, asset: Asset) -> Result<()> {
        let csv_path = self.csv_path_for(&asset);
        if !csv_path.exists() {
            bail!(
                "Price data file not found for {}: {}",
                asset.as_str(),
                csv_path.display()
            );
        }

        let csv_content = fs::read_to_string(&csv_path).with_context(|| {
            format!(
                "Failed to read CSV file for {}: {}",
                asset.as_str(),
                csv_path.display()
            )
        })?;

        let mut rdr = csv::Reader::from_reader(csv_content.as_bytes());
        let mut price_data: Vec<PriceData> = Vec::new();

        for rec in rdr.deserialize::<PriceDataRecord>() {
            let r =
                rec.with_context(|| format!("Failed to parse CSV record for {}", asset.as_str()))?;
            price_data.push(PriceData {
                timestamp: normalize_epoch(r.timestamp),
                open: r.open,
                high: r.high,
                low: r.low,
                close: r.close,
                volume: r.volume,
            });
        }

        if price_data.is_empty() {
            bail!("CSV has no rows for {}", asset.as_str());
        }

        // Sort and de-duplicate by timestamp (keep the last row for duplicate ts)
        price_data.sort_by_key(|p| p.timestamp);
        price_data.dedup_by_key(|p| p.timestamp);

        self.price_cache.insert(asset, price_data);
        Ok(())
    }

    /// Force-reload an asset from disk
    pub fn reload(&mut self, asset: Asset) -> Result<()> {
        self.load_asset_data(asset)
    }

    /// Ensure data for an asset is loaded; return an immutable reference from cache
    fn ensure_loaded(&mut self, asset: Asset) -> Result<&Vec<PriceData>> {
        if !self.price_cache.contains_key(&asset) {
            self.load_asset_data(asset.clone())?;
        }
        self.price_cache
            .get(&asset)
            .ok_or_else(|| anyhow!("No price data available for {}", asset.as_str()))
    }

    /// Get price at a specific timestamp (close), linearly interpolated between surrounding points
    pub fn get_price(&mut self, asset: Asset, timestamp: u64) -> Result<f64> {
        let prices = self.ensure_loaded(asset)?;

        if prices.is_empty() {
            bail!("Empty price data");
        }

        match prices.binary_search_by_key(&timestamp, |p| p.timestamp) {
            Ok(i) => Ok(prices[i].close),
            Err(i) => {
                if i == 0 {
                    Ok(prices[0].close)
                } else if i >= prices.len() {
                    Ok(prices[prices.len() - 1].close)
                } else {
                    let before = &prices[i - 1];
                    let after = &prices[i];
                    let dt = (after.timestamp - before.timestamp) as f64;
                    if dt == 0.0 {
                        return Ok(before.close);
                    }
                    let t = (timestamp - before.timestamp) as f64 / dt;
                    Ok(before.close + (after.close - before.close) * t)
                }
            }
        }
    }

    /// Get OHLC **exact** or **closest** to a timestamp
    pub fn get_ohlc(&mut self, asset: Asset, timestamp: u64) -> Result<PriceData> {
        let prices = self.ensure_loaded(asset)?;

        match prices.binary_search_by_key(&timestamp, |p| p.timestamp) {
            Ok(i) => Ok(prices[i].clone()),
            Err(i) => {
                if i == 0 {
                    Ok(prices[0].clone())
                } else if i >= prices.len() {
                    Ok(prices[prices.len() - 1].clone())
                } else {
                    let before = &prices[i - 1];
                    let after = &prices[i];
                    let before_diff = timestamp.saturating_sub(before.timestamp);
                    let after_diff = after.timestamp.saturating_sub(timestamp);
                    if before_diff <= after_diff {
                        Ok(before.clone())
                    } else {
                        Ok(after.clone())
                    }
                }
            }
        }
    }

    /// Get all OHLC rows within [start_ts, end_ts] inclusive
    pub fn get_ohlc_range(
        &mut self,
        asset: Asset,
        start_ts: u64,
        end_ts: u64,
    ) -> Result<Vec<PriceData>> {
        if start_ts > end_ts {
            bail!("start_ts ({start_ts}) must be <= end_ts ({end_ts})");
        }
        let prices = self.ensure_loaded(asset)?;
        // Fast slice by binary searching bounds
        let start_idx = match prices.binary_search_by_key(&start_ts, |p| p.timestamp) {
            Ok(i) => i,
            Err(i) => i,
        };
        let end_idx_excl = match prices.binary_search_by_key(&(end_ts + 1), |p| p.timestamp) {
            Ok(i) => i,
            Err(i) => i,
        };
        Ok(prices[start_idx..end_idx_excl].to_vec())
    }

    /// Resample OHLC data over uniform buckets (e.g., 60s→300s)
    /// Buckets are [bucket_start, bucket_start+interval_secs) and **skip empty buckets**.
    pub fn get_ohlc_resampled(
        &mut self,
        asset: Asset,
        start_ts: u64,
        end_ts: u64,
        interval_secs: u64,
    ) -> Result<Vec<PriceData>> {
        if interval_secs == 0 {
            bail!("interval_secs must be > 0");
        }
        let rows = self.get_ohlc_range(asset, start_ts, end_ts)?;
        if rows.is_empty() {
            return Ok(vec![]);
        }

        let mut out = Vec::<PriceData>::new();

        // Align the first bucket to start_ts
        let mut bucket_start = start_ts
            + ((rows[0].timestamp.saturating_sub(start_ts)) / interval_secs) * interval_secs;
        let mut open = None::<f64>;
        let mut high = f64::MIN;
        let mut low = f64::MAX;
        let mut close = None::<f64>;
        let mut volume_sum = 0.0;

        let mut flush = |bucket_start: u64,
                         open: &mut Option<f64>,
                         close: &mut Option<f64>,
                         high: &mut f64,
                         low: &mut f64,
                         volume_sum: &mut f64,
                         out: &mut Vec<PriceData>| {
            if let (Some(o), Some(c)) = (*open, *close) {
                out.push(PriceData {
                    timestamp: bucket_start,
                    open: o,
                    high: *high,
                    low: *low,
                    close: c,
                    volume: *volume_sum,
                });
            }
            *open = None;
            *close = None;
            *high = f64::MIN;
            *low = f64::MAX;
            *volume_sum = 0.0;
        };

        for r in rows {
            // Advance bucket if this row is outside current bucket
            while r.timestamp >= bucket_start + interval_secs {
                flush(
                    bucket_start,
                    &mut open,
                    &mut close,
                    &mut high,
                    &mut low,
                    &mut volume_sum,
                    &mut out,
                );
                bucket_start += interval_secs;
                if bucket_start > end_ts {
                    break;
                }
            }
            if bucket_start > end_ts {
                break;
            }

            // Accumulate row into current bucket
            if open.is_none() {
                open = Some(r.open);
            }
            high = high.max(r.high);
            low = low.min(r.low);
            close = Some(r.close);
            volume_sum += r.volume;
        }

        // Flush last bucket
        flush(
            bucket_start,
            &mut open,
            &mut close,
            &mut high,
            &mut low,
            &mut volume_sum,
            &mut out,
        );
        Ok(out)
    }

    /// Simulate real API: point-in-time price
    pub async fn api_get_price(&mut self, symbol: &str, timestamp: Option<u64>) -> Result<f64> {
        let asset = Asset::from_str(symbol)?;
        let ts = timestamp.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time went backwards")
                .as_secs()
        });
        self.get_price(asset, ts)
    }

    /// Simulate real API: historical OHLC rows
    pub async fn api_get_historical(
        &mut self,
        symbol: &str,
        start: u64,
        end: u64,
    ) -> Result<Vec<PriceData>> {
        let asset = Asset::from_str(symbol)?;
        self.get_ohlc_range(asset, start, end)
    }

    /// Optional: higher-level API responses
    pub async fn api_price_response(
        &mut self,
        symbol: &str,
        timestamp: Option<u64>,
    ) -> Result<PriceResponse> {
        let ts = timestamp.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time went backwards")
                .as_secs()
        });
        let price = self.api_get_price(symbol, Some(ts)).await?;
        Ok(PriceResponse {
            symbol: symbol.to_uppercase(),
            price,
            timestamp: ts,
        })
    }

    pub async fn api_historical_response(
        &mut self,
        symbol: &str,
        start: u64,
        end: u64,
    ) -> Result<HistoricalResponse> {
        let data = self.api_get_historical(symbol, start, end).await?;
        Ok(HistoricalResponse {
            symbol: symbol.to_uppercase(),
            data,
            start,
            end,
        })
    }

    /// List all available assets (static)
    pub fn list_assets(&self) -> Vec<Asset> {
        vec![
            Asset::ETH,
            Asset::BTC,
            Asset::UNI,
            Asset::AAVE,
            Asset::STETH,
        ]
    }
}

/// Helper struct for CSV deserialization
#[derive(Debug, Deserialize)]
struct PriceDataRecord {
    timestamp: u64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
}

/// API response structures for external compatibility
#[derive(Debug, Serialize, Deserialize)]
pub struct PriceResponse {
    pub symbol: String,
    pub price: f64,
    pub timestamp: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HistoricalResponse {
    pub symbol: String,
    pub data: Vec<PriceData>,
    pub start: u64,
    pub end: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_mock_price_api() {
        // Create temp directory for consolidated data files
        let temp_dir = TempDir::new().unwrap();
        let data_dir = temp_dir.path().join("data/prices");
        std::fs::create_dir_all(&data_dir).unwrap();

        // One row is enough for basic tests; timestamps are seconds
        let sample_data = "timestamp,open,high,low,close,volume\n1704067200,3000.0,3100.0,2950.0,3050.0,1000000.0\n";
        std::fs::write(data_dir.join("eth_consolidated.csv"), sample_data).unwrap();

        let mut api = MockPriceAPI::new(temp_dir.path().join("data"));

        // Test price retrieval
        let price = api.get_price(Asset::ETH, 1704067200).unwrap();
        assert_eq!(price, 3050.0);

        // Test API endpoint simulation
        let api_price = api.api_get_price("ETH", Some(1704067200)).await.unwrap();
        assert_eq!(price, api_price);

        // Test historical data
        let historical = api
            .api_get_historical("ETH", 1704067200, 1704067200 + 3600)
            .await
            .unwrap();
        assert_eq!(historical.len(), 1);

        // Test OHLC exact/closest
        let ohlc = api.get_ohlc(Asset::ETH, 1704067200 + 10).unwrap();
        assert_eq!(ohlc.timestamp, 1704067200);

        // Test resampling: single bucket
        let res = api
            .get_ohlc_resampled(Asset::ETH, 1704067200, 1704067200 + 3600, 300)
            .unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].open, 3000.0);
        assert_eq!(res[0].close, 3050.0);
        assert_eq!(res[0].high, 3100.0);
        assert_eq!(res[0].low, 2950.0);
    }

    #[test]
    fn test_asset_parsing() {
        assert_eq!(Asset::from_str("ETH").unwrap(), Asset::ETH);
        assert_eq!(Asset::from_str("ethereum").unwrap(), Asset::ETH);
        assert_eq!(Asset::from_str("WETH").unwrap(), Asset::ETH);
        assert!(Asset::from_str("INVALID").is_err());
    }
}
