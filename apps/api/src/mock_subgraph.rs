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
            MarketDataConfig::Hybrid { .. } => 1800.0, // Default ETH price
            _ => 1800.0,
        };

        let seed = match &config {
            MarketDataConfig::Mock { seed, .. } => seed.unwrap_or(0),
            _ => 0,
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
        self.current_step += 1;

        match &self.config {
            MarketDataConfig::Mock {
                base_price,
                volatility,
                volume_pattern,
                liquidity_depth,
                seed: _,
            } => {
                // Copy out to end immutable borrow of self before &mut calls
                let bp = *base_price;
                let vol = *volatility;
                let vol_pat = volume_pattern.clone();
                let liq = *liquidity_depth;

                let current_price = self.generate_price_movement(bp, vol, &vol_pat);
                let previous_price = self.price_history.last().copied().unwrap_or(bp);

                self.price_history.push(current_price);
                if self.price_history.len() > 1000 {
                    self.price_history.remove(0); // Keep last 1000 prices
                }

                let volume_24h = self.generate_volume(&vol_pat, timestamp);
                let calculated_volatility = self.calculate_volatility();

                Ok(MarketData {
                    timestamp,
                    current_price,
                    previous_price,
                    oracle_price: current_price * (1.0 + self.rng.gen_range(-0.001..0.001)), // Small oracle deviation
                    volume_24h,
                    liquidity_usd: liq * (1.0 + self.rng.gen_range(-0.1..0.1)),
                    volatility: calculated_volatility,
                    price_impact_bps: self.calculate_price_impact(volume_24h, liq),

                    // User-specific data (from provided user_data or defaults)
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

                    // Hook-specific data
                    fee_tier_dynamic: 0.003 + (calculated_volatility * 0.01), // Simple dynamic fee
                    amplification_current: self.calculate_amplification(calculated_volatility),
                    curve_price: current_price * 1.001, // Simple curve adjustment
                })
            }

            MarketDataConfig::Subgraph { .. } => {
                // TODO: Implement actual subgraph queries
                // For now, return mock data
                self.get_mock_subgraph_data(timestamp, user_data)
            }

            MarketDataConfig::Hybrid {
                real_price_feed,
                mock_liquidity,
                volatility_multiplier,
            } => {
                // TODO: Implement hybrid approach with real price feeds
                // For now, return enhanced mock data
                self.get_hybrid_data(timestamp, user_data, *volatility_multiplier)
            }
        }
    }

    fn generate_price_movement(&mut self, base_price: f64, volatility: f64, pattern: &str) -> f64 {
        let rng = &mut self.rng;

        match pattern {
            "random" => {
                // Random walk with volatility
                let previous = self.price_history.last().copied().unwrap_or(base_price);
                let change = rng.gen_range(-volatility..volatility);
                previous * (1.0 + change)
            }

            "trending" => {
                // Trending movement with some noise
                let trend = 0.001 * (self.current_step as f64).sin(); // Slow trending
                let noise = rng.gen_range(-volatility / 2.0..volatility / 2.0);
                let previous = self.price_history.last().copied().unwrap_or(base_price);
                previous * (1.0 + trend + noise)
            }

            "cyclical" => {
                // Cyclical pattern (useful for testing oscillating strategies)
                let cycle = (2.0 * PI * self.current_step as f64 / 144.0).sin(); // 24 hour cycle assuming 10min intervals
                let amplitude = volatility * 2.0;
                let noise = rng.gen_range(-volatility / 4.0..volatility / 4.0);
                base_price * (1.0 + amplitude * cycle + noise)
            }

            _ => {
                // Default to random
                let previous = self.price_history.last().copied().unwrap_or(base_price);
                let change = rng.gen_range(-volatility..volatility);
                previous * (1.0 + change)
            }
        }
    }

    fn generate_volume(&mut self, pattern: &str, timestamp: u64) -> f64 {
        let rng = &mut self.rng;
        let base_volume = 1_000_000.0; // 1M USD base daily volume

        match pattern {
            "random" => base_volume * rng.gen_range(0.5..2.0),
            "trending" => {
                let trend_factor = 1.0 + (self.current_step as f64 / 1000.0).sin() * 0.3;
                base_volume * trend_factor * rng.gen_range(0.8..1.2)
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
                base_volume * daily_cycle * rng.gen_range(0.9..1.1)
            }
            _ => base_volume * rng.gen_range(0.5..2.0),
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
            volume_24h: 5_000_000.0 + self.rng.gen_range(-1_000_000.0..1_000_000.0),
            liquidity_usd: 50_000_000.0 + self.rng.gen_range(-5_000_000.0..5_000_000.0),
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

    fn get_hybrid_data(
        &mut self,
        timestamp: u64,
        user_data: Option<UserPositionData>,
        volatility_multiplier: f64,
    ) -> Result<MarketData> {
        // Enhanced mock data for hybrid mode
        let mut base_data = self.get_mock_subgraph_data(timestamp, user_data)?;

        // Apply volatility multiplier
        base_data.volatility *= volatility_multiplier;
        base_data.price_impact_bps =
            (base_data.price_impact_bps as f64 * volatility_multiplier) as u32;

        Ok(base_data)
    }
}

#[derive(Clone, Debug)]
pub struct UserPositionData {
    pub lp_balance: u128,
    pub entry_price: f64,
    pub position_id: u64,
    pub total_value_usd: f64,
}

/// Query interface for future subgraph integration
pub async fn query_subgraph_data(
    _subgraph_url: &str,
    _pool_address: &str,
    _start_timestamp: u64,
    _end_timestamp: u64,
) -> Result<Vec<MarketData>> {
    // TODO: Implement actual subgraph queries
    // This would use GraphQL to query Uniswap V3 subgraph for:
    // - Pool state changes
    // - Swap events
    // - Mint/Burn events
    // - Price data
    // - Volume data
    // - Liquidity data

    // For now, return empty vec
    Ok(vec![])
}

/// Future function to fetch real-time price feeds
pub async fn fetch_price_feed(_feed_url: &str) -> Result<f64> {
    // TODO: Implement price feed fetching from sources like:
    // - Chainlink oracles
    // - CoinGecko API
    // - Other price APIs

    Ok(1800.0) // Mock ETH price
}
