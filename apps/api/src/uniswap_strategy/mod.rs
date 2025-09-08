pub mod uniswap_strategy;

use anyhow::Result;
use ank_engine::Engine;
use ank_exec::Tx;
use crate::types::*;

/// Trait for Uniswap strategy execution (market making focused)
pub trait UniswapStrategy {
    fn execute_tick(
        &mut self,
        engine: &Engine,
        req: &UniswapBacktestRequest,
        market_data: &MarketData,
        is_first_tick: bool,
        ts: u64,
        last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>>;
}

/// Factory function to create Uniswap strategy instances
pub fn create_uniswap_strategy(config: &UniswapStrategyConfig) -> Box<dyn UniswapStrategy> {
    match config {
        UniswapStrategyConfig::SimpleMarketMaker { .. } => {
            Box::new(uniswap_strategy::SimpleMarketMakerStrategy::new(config.clone()))
        }
        UniswapStrategyConfig::ConcentratedLiquidity { .. } => {
            Box::new(uniswap_strategy::ConcentratedLiquidityStrategy::new(config.clone()))
        }
        UniswapStrategyConfig::V4HookStrategy { .. } => {
            Box::new(uniswap_strategy::V4HookStrategy::new(config.clone()))
        }
        UniswapStrategyConfig::BunniHook { .. } => {
            Box::new(uniswap_strategy::BunniHookStrategy::new(config.clone()))
        }
        UniswapStrategyConfig::KyberHook { .. } => {
            Box::new(uniswap_strategy::KyberHookStrategy::new(config.clone()))
        }
    }
}
