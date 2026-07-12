use anyhow::Result;
use rand::{rngs::StdRng, Rng, SeedableRng};

use crate::types::*;

/// Mock subgraph data provider - simulates real Uniswap V3 pool data
/// This will be replaced with actual subgraph queries in the future
pub struct MockSubgraphProvider {
    config: MarketDataConfig,
    base_price: f64,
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

    /// Impermanent loss against holding, as a percentage.
    fn calculate_impermanent_loss(&self, entry_price: f64, current_price: f64) -> f64 {
        if entry_price == 0.0 {
            return 0.0;
        }

        let price_ratio = current_price / entry_price;
        let il = 2.0 * (price_ratio.sqrt() / (1.0 + price_ratio)) - 1.0;
        il * 100.0
    }

    fn get_subgraph_csv_data(
        &mut self,
        timestamp: u64,
        user_data: Option<UserPositionData>,
    ) -> Result<MarketData> {
        use crate::mock_events::MockEventProvider;

        // Resolve against the crate root so this works from any checkout.
        let data_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/data");
        let events_file = "uniswap_events/sample_events.csv";

        let mut event_provider = MockEventProvider::new(data_dir);
        event_provider.load_events(events_file)?;

        // Create a range for the current timestamp (use a small window around it)
        let range = TsRange {
            start_ts: timestamp.saturating_sub(3600), // 1 hour before
            end_ts: timestamp + 3600,                 // 1 hour after
        };

        let market_data_series =
            event_provider.get_market_data_for_range(&range, self.base_price)?;

        if let Some(closest_data) = market_data_series
            .iter()
            .min_by_key(|md| (md.timestamp as i64 - timestamp as i64).abs())
        {
            let mut result = closest_data.clone();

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
