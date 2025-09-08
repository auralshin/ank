pub mod aave_strategy;

use crate::types::*;
use ank_engine::Engine;
use ank_exec::Tx;
use anyhow::Result;

/// Trait for strategy execution
pub trait Strategy {
    fn execute_tick(
        &mut self,
        engine: &Engine,
        req: &BacktestRequest,
        is_first_tick: bool,
        ts: u64,
        last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>>;
}

/// Factory function to create strategy instances
pub fn create_strategy(config: &StrategyConfig) -> Box<dyn Strategy> {
    match config {
        StrategyConfig::AaveSupplyOnly { .. } => {
            Box::new(aave_strategy::AaveSupplyOnlyStrategy::new(config.clone()))
        }
        StrategyConfig::AaveSupplyBorrowOnce { .. } => Box::new(
            aave_strategy::AaveSupplyBorrowOnceStrategy::new(config.clone()),
        ),
        StrategyConfig::LidoStakeWrapSupply { .. } => Box::new(
            aave_strategy::LidoStakeWrapSupplyStrategy::new(config.clone()),
        ),
        StrategyConfig::AaveLeverageBand { .. } => {
            Box::new(aave_strategy::AaveLeverageBandStrategy::new(config.clone()))
        }
    }
}
