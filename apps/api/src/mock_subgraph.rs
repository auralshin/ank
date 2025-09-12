use anyhow::Result;
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::f64::consts::PI;

use crate::types::*;

/// Mock subgraph data provider - simulates real Uniswap V3 pool data
/// This will be replaced with actual subgraph queries in the future
pub struct MockSubgraphProvider {
    config: MarketDataConfig,
    base_price: f64,
    current_step: u64,
    price_history: Vec<f64>,
    rng: StdRng,
}

impl MockSubgraphProvider {
    pub fn new(config: MarketDataConfig) -> Self {
        let base_price = match &config {
            MarketDataConfig::Mock { base_price, .. } => *base_price,
            MarketDataConfig::Subgraph { .. } => 3000.0, // Default ETH price for subgraph mode
        };

        let seed = match &config {
            MarketDataConfig::Mock { seed, .. } => seed.unwrap_or(0),
            MarketDataConfig::Subgraph { .. } => 0, // Default seed for subgraph mode
        };

        Self {
            config,
            base_price,
            current_step: 0,
            price_history: vec![base_price],
            rng: StdRng::seed_from_u64(seed),
        }
    }

    /// Generate realistic market data for a given timestamp
    pub fn get_market_data(
        &mut self,
        timestamp: u64,
        user_data: Option<UserPositionData>,
    ) -> Result<MarketData> {
        match &self.config {
            MarketDataConfig::Mock { .. } => self.get_mock_subgraph_data(timestamp, user_data),
            MarketDataConfig::Subgraph { .. } => {
                // Use CSV-based historical data from hardcoded directory
                self.get_subgraph_csv_data(timestamp, user_data)
            }
        }
    }

    fn generate_price_movement(&mut self, base_price: f64, volatility: f64, pattern: &str) -> f64 {
        let rng = &mut self.rng;

        match pattern {
            "random" => {
                // Random walk with volatility
                let previous = self.price_history.last().copied().unwrap_or(base_price);
                let change = rng.random_range(-volatility..volatility);
                previous * (1.0 + change)
            }

            "trending" => {
                // Trending movement with some noise
                let trend = 0.001 * (self.current_step as f64).sin(); // Slow trending
                let noise = rng.random_range(-volatility / 2.0..volatility / 2.0);
                let previous = self.price_history.last().copied().unwrap_or(base_price);
                previous * (1.0 + trend + noise)
            }

            "cyclical" => {
                // Cyclical pattern (useful for testing oscillating strategies)
                let cycle = (2.0 * PI * self.current_step as f64 / 144.0).sin(); // 24 hour cycle assuming 10min intervals
                let amplitude = volatility * 2.0;
                let noise = rng.random_range(-volatility / 4.0..volatility / 4.0);
                base_price * (1.0 + amplitude * cycle + noise)
            }

            _ => {
                // Default to random
                let previous = self.price_history.last().copied().unwrap_or(base_price);
                let change = rng.random_range(-volatility..volatility);
                previous * (1.0 + change)
            }
        }
    }

    fn generate_volume(&mut self, pattern: &str, timestamp: u64) -> f64 {
        let rng = &mut self.rng;
        let base_volume = 1_000_000.0; // 1M USD base daily volume

        match pattern {
            "random" => base_volume * rng.random_range(0.5..2.0),
            "trending" => {
                let trend_factor = 1.0 + (self.current_step as f64 / 1000.0).sin() * 0.3;
                base_volume * trend_factor * rng.random_range(0.8..1.2)
            }
            "cyclical" => {
                // Simulate daily volume patterns (higher during US trading hours)
                let hour_of_day = ((timestamp % 86400) / 3600) as f64;
                let daily_cycle = if hour_of_day >= 13.0 && hour_of_day <= 21.0 {
                    // UTC 13-21 = US trading hours
                    1.5 // Higher volume during US hours
                } else {
                    0.7 // Lower volume otherwise
                };
                base_volume * daily_cycle * rng.random_range(0.9..1.1)
            }
            _ => base_volume * rng.random_range(0.5..2.0),
        }
    }

    fn calculate_volatility(&self) -> f64 {
        if self.price_history.len() < 10 {
            return 0.02; // Default 2% volatility
        }

        // Calculate rolling volatility based on price history
        let recent_prices: Vec<f64> = self.price_history.iter().rev().take(20).cloned().collect();
        let returns: Vec<f64> = recent_prices
            .windows(2)
            .map(|window| (window[0] / window[1]).ln())
            .collect();

        if returns.is_empty() {
            return 0.02;
        }

        let mean = returns.iter().sum::<f64>() / returns.len() as f64;
        let variance =
            returns.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / returns.len() as f64;

        variance.sqrt() * (24.0 * 365.25_f64).sqrt() // Annualized volatility
    }

    fn calculate_price_impact(&self, volume_24h: f64, liquidity_depth: f64) -> u32 {
        // Simple price impact model: higher volume relative to liquidity = higher impact
        let impact_ratio = volume_24h / (24.0 * 3600.0) / liquidity_depth; // Per second volume vs liquidity
        let impact_bps = (impact_ratio * 10000.0).min(500.0) as u32; // Cap at 5%
        impact_bps.max(1) // Minimum 0.01% impact
    }

    fn calculate_impermanent_loss(&self, entry_price: f64, current_price: f64) -> f64 {
        if entry_price == 0.0 {
            return 0.0;
        }

        let price_ratio = current_price / entry_price;
        let il = 2.0 * (price_ratio.sqrt() / (1.0 + price_ratio)) - 1.0;
        il * 100.0 // Return as percentage
    }

    fn calculate_amplification(&self, volatility: f64) -> f64 {
        // Amplification factor for Kyber-style pools
        let base_amp = 100.0;
        let volatility_adjustment = 1.0 / (1.0 + volatility * 5.0); // Lower amp in volatile markets
        base_amp * volatility_adjustment
    }

    fn get_subgraph_csv_data(
        &mut self,
        timestamp: u64,
        user_data: Option<UserPositionData>,
    ) -> Result<MarketData> {
        use crate::mock_events::MockEventProvider;

        // Use hardcoded data directory for uniswap events
        let data_dir = "/Users/auralshin/ank-main/ank/apps/api/data";
        let events_file = "uniswap_events/sample_events.csv";

        // Create event provider and load events
        let mut event_provider = MockEventProvider::new(data_dir);
        event_provider.load_events(events_file)?;

        // Create a range for the current timestamp (use a small window around it)
        let range = TsRange {
            start_ts: timestamp.saturating_sub(3600), // 1 hour before
            end_ts: timestamp + 3600,                 // 1 hour after
        };

        // Get market data for the range
        let market_data_series =
            event_provider.get_market_data_for_range(&range, self.base_price)?;

        // Find the closest market data to the requested timestamp
        if let Some(closest_data) = market_data_series
            .iter()
            .min_by_key(|md| (md.timestamp as i64 - timestamp as i64).abs())
        {
            let mut result = closest_data.clone();

            // Override user-specific data if provided
            if let Some(user) = user_data {
                result.user_lp_balance = user.lp_balance;
                result.position_entry_price = user.entry_price;
                result.position_id = user.position_id;
                result.total_value_usd = user.total_value_usd;
                result.il_percentage =
                    self.calculate_impermanent_loss(user.entry_price, result.current_price);
            }

            Ok(result)
        } else {
            // Fallback to mock data if no historical data available
            self.get_mock_subgraph_data(timestamp, user_data)
        }
    }

    fn get_mock_subgraph_data(
        &mut self,
        timestamp: u64,
        user_data: Option<UserPositionData>,
    ) -> Result<MarketData> {
        // Simulate subgraph-like data with more realistic patterns
        let current_price = self.base_price * (1.0 + ((timestamp as f64) / 86400.0).sin() * 0.1);
        let previous_price = self
            .price_history
            .last()
            .copied()
            .unwrap_or(self.base_price);

        self.price_history.push(current_price);

        Ok(MarketData {
            timestamp,
            current_price,
            previous_price,
            oracle_price: current_price,
            volume_24h: 5_000_000.0 + self.rng.random_range(-1_000_000.0..1_000_000.0),
            liquidity_usd: 50_000_000.0 + self.rng.random_range(-5_000_000.0..5_000_000.0),
            volatility: 0.03,
            price_impact_bps: 15,

            user_lp_balance: user_data.as_ref().map(|u| u.lp_balance).unwrap_or(0),
            position_entry_price: user_data
                .as_ref()
                .map(|u| u.entry_price)
                .unwrap_or(current_price),
            position_id: user_data.as_ref().map(|u| u.position_id).unwrap_or(0),
            total_value_usd: user_data.as_ref().map(|u| u.total_value_usd).unwrap_or(0.0),
            il_percentage: self.calculate_impermanent_loss(
                user_data
                    .as_ref()
                    .map(|u| u.entry_price)
                    .unwrap_or(current_price),
                current_price,
            ),

            fee_tier_dynamic: 0.0035,
            amplification_current: 85.0,
            curve_price: current_price * 1.002,
        })
    }
}

#[derive(Clone, Debug)]
pub struct UserPositionData {
    pub lp_balance: u128,
    pub entry_price: f64,
    pub position_id: u64,
    pub total_value_usd: f64,
}
