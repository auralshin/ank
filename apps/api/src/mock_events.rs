use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use crate::types::{MarketData, TsRange};

/// Uniswap V3 event data from CSV
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UniswapEvent {
    pub event_name: String,
    pub unix_timestamp: u64,
    pub amount: Option<f64>,
    pub tick_lower: Option<i32>,
    pub tick_upper: Option<i32>,
    pub amount0: Option<f64>,
    pub amount1: Option<f64>,
}

/// CSV event provider for Uniswap data
pub struct MockEventProvider {
    events: Vec<UniswapEvent>,
    data_dir: PathBuf,
}

impl MockEventProvider {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            events: Vec::new(),
            data_dir: data_dir.into(),
        }
    }

    /// Load events from CSV file
    pub fn load_events(&mut self, filename: &str) -> Result<()> {
        let csv_path = self.data_dir.join("uniswap_events").join(filename);
        
        if !csv_path.exists() {
            return Err(anyhow!(
                "Events file not found: {}",
                csv_path.display()
            ));
        }

        let csv_content = fs::read_to_string(&csv_path)?;
        let mut rdr = csv::Reader::from_reader(csv_content.as_bytes());
        
        self.events.clear();
        
        for result in rdr.deserialize() {
            let record: EventRecord = result?;
            self.events.push(UniswapEvent {
                event_name: record.event_name,
                unix_timestamp: record.unix_timestamp,
                amount: record.amount,
                tick_lower: record.tick_lower,
                tick_upper: record.tick_upper,
                amount0: record.amount0,
                amount1: record.amount1,
            });
        }

        // Sort events by timestamp
        self.events.sort_by_key(|e| e.unix_timestamp);
        
        println!("Loaded {} Uniswap events from {}", self.events.len(), filename);
        Ok(())
    }

    /// Generate market data based on events in a time range
    pub fn get_market_data_for_range(
        &self,
        range: &TsRange,
        base_price: f64,
    ) -> Result<Vec<MarketData>> {
        let events_in_range: Vec<&UniswapEvent> = self.events
            .iter()
            .filter(|e| e.unix_timestamp >= range.start_ts && e.unix_timestamp <= range.end_ts)
            .collect();

        if events_in_range.is_empty() {
            return Err(anyhow!("No events found in the specified time range"));
        }

        let mut market_data: Vec<MarketData> = Vec::new();
        let mut current_price = base_price;
        let mut total_volume = 0.0;
        let mut liquidity_estimate = 1_000_000.0;

        // Group events by timestamp
        let mut events_by_timestamp: HashMap<u64, Vec<&UniswapEvent>> = HashMap::new();
        for event in events_in_range {
            events_by_timestamp
                .entry(event.unix_timestamp)
                .or_insert_with(Vec::new)
                .push(event);
        }

        let mut timestamps: Vec<u64> = events_by_timestamp.keys().cloned().collect();
        timestamps.sort();

        for timestamp in timestamps {
            let events = &events_by_timestamp[&timestamp];
            
            // Process events to update market state
            let mut volume_this_tick = 0.0;
            let mut price_impact: f64 = 0.0;
            
            for event in events {
                match event.event_name.as_str() {
                    "Swap" => {
                        if let (Some(amount0), Some(amount1)) = (event.amount0, event.amount1) {
                            // Estimate volume from swap amounts
                            let swap_volume = (amount0.abs() + amount1.abs()) / 2.0;
                            volume_this_tick += swap_volume;
                            
                            // Simple price impact estimation
                            if amount0 != 0.0 && amount1 != 0.0 {
                                let price_change = amount1 / amount0;
                                current_price *= 1.0 + price_change * 0.001; // Small price impact
                                price_impact = (price_change * 10000.0).abs(); // In basis points
                            }
                        }
                    }
                    "Mint" | "Burn" => {
                        if let Some(amount) = event.amount {
                            // Liquidity provision/removal affects available liquidity
                            if event.event_name == "Mint" {
                                liquidity_estimate += amount * 1000.0; // Scale factor
                            } else {
                                liquidity_estimate -= amount * 1000.0;
                                liquidity_estimate = liquidity_estimate.max(100_000.0); // Minimum liquidity
                            }
                        }
                    }
                    _ => {}
                }
            }

            total_volume += volume_this_tick;

            // Calculate volatility based on recent price movements
            let volatility = if market_data.len() > 10 {
                let recent_prices: Vec<f64> = market_data
                    .iter()
                    .rev()
                    .take(10)
                    .map(|md| md.current_price)
                    .collect();
                calculate_volatility(&recent_prices)
            } else {
                0.02 // Default 2% volatility
            };

            let previous_price = if let Some(last) = market_data.last() {
                last.current_price
            } else {
                current_price
            };

            market_data.push(MarketData {
                timestamp,
                current_price,
                previous_price,
                oracle_price: current_price * (1.0 + (timestamp as f64 * 0.0001).sin() * 0.001), // Small oracle deviation
                volume_24h: total_volume,
                liquidity_usd: liquidity_estimate,
                volatility,
                price_impact_bps: (price_impact.min(500.0)) as u32, // Cap at 5%
                
                // User-specific data (defaults)
                user_lp_balance: 0,
                position_entry_price: current_price,
                position_id: 1,
                total_value_usd: 0.0,
                il_percentage: 0.0,
                
                // Hook-specific data
                fee_tier_dynamic: 0.003,
                amplification_current: 1.0,
                curve_price: current_price,
            });
        }

        Ok(market_data)
    }
}

/// Helper struct for CSV deserialization
#[derive(Debug, Deserialize)]
struct EventRecord {
    #[serde(rename = "eventName")]
    event_name: String,
    #[serde(rename = "unixTimestamp")]
    unix_timestamp: u64,
    amount: Option<f64>,
    #[serde(rename = "tickLower")]
    tick_lower: Option<i32>,
    #[serde(rename = "tickUpper")]
    tick_upper: Option<i32>,
    amount0: Option<f64>,
    amount1: Option<f64>,
}

/// Calculate volatility from price series
fn calculate_volatility(prices: &[f64]) -> f64 {
    if prices.len() < 2 {
        return 0.02;
    }
    
    let returns: Vec<f64> = prices
        .windows(2)
        .map(|window| (window[1] / window[0]).ln())
        .collect();
    
    if returns.is_empty() {
        return 0.02;
    }
    
    let mean = returns.iter().sum::<f64>() / returns.len() as f64;
    let variance = returns
        .iter()
        .map(|r| (r - mean).powi(2))
        .sum::<f64>() / returns.len() as f64;
    
    variance.sqrt() * (365.25 * 24.0 * 3600.0_f64).sqrt() // Annualized
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_event_loading() {
        let temp_dir = TempDir::new().unwrap();
        let events_dir = temp_dir.path().join("uniswap_events");
        std::fs::create_dir_all(&events_dir).unwrap();

        // Create test CSV
        let csv_content = "eventName,unixTimestamp,amount,tickLower,tickUpper,amount0,amount1\n\
                          Swap,1748736167,,-6618440,2738408809045806624\n\
                          Mint,1748736200,1000,100,200,500,1000\n";
        std::fs::write(events_dir.join("test.csv"), csv_content).unwrap();

        let mut provider = MockEventProvider::new(temp_dir.path());
        provider.load_events("test.csv").unwrap();
        
        assert_eq!(provider.events.len(), 2);
        assert_eq!(provider.events[0].event_name, "Swap");
        assert_eq!(provider.events[1].event_name, "Mint");
    }
}
