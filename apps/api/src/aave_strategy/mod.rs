pub mod strategies;

use crate::types::*;
use ank_engine::Engine;
use ank_exec::Tx;
use anyhow::{anyhow, Result};
use std::collections::HashMap;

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

/// Builds a strategy from the `params` blob of a [`StrategyConfig::Custom`] entry.
pub type StrategyFactory =
    Box<dyn Fn(&serde_json::Value) -> Result<Box<dyn Strategy>> + Send + Sync>;

/// Maps `kind` strings to strategy constructors.
///
/// The built-in strategies are always available. Registering a factory lets an
/// embedding application run its own strategy without modifying this crate.
#[derive(Default)]
pub struct StrategyRegistry {
    custom: HashMap<String, StrategyFactory>,
}

impl StrategyRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `factory` under `name`, replacing any previous entry.
    pub fn register(&mut self, name: impl Into<String>, factory: StrategyFactory) -> &mut Self {
        self.custom.insert(name.into(), factory);
        self
    }

    /// Names currently registered, sorted.
    pub fn registered(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.custom.keys().map(String::as_str).collect();
        v.sort_unstable();
        v
    }

    /// Instantiate the strategy described by `config`.
    pub fn create(&self, config: &StrategyConfig) -> Result<Box<dyn Strategy>> {
        Ok(match config {
            StrategyConfig::AaveSupplyOnly { .. } => {
                Box::new(strategies::AaveSupplyOnlyStrategy::new(config.clone()))
            }
            StrategyConfig::AaveSupplyBorrowOnce { .. } => Box::new(
                strategies::AaveSupplyBorrowOnceStrategy::new(config.clone()),
            ),
            StrategyConfig::LidoStakeWrapSupply { .. } => {
                Box::new(strategies::LidoStakeWrapSupplyStrategy::new(config.clone()))
            }
            StrategyConfig::AaveLeverageBand { .. } => {
                Box::new(strategies::AaveLeverageBandStrategy::new(config.clone()))
            }
            StrategyConfig::Custom { name, params } => {
                let factory = self.custom.get(name).ok_or_else(|| {
                    anyhow!(
                        "unknown custom strategy {:?}; registered: [{}]",
                        name,
                        self.registered().join(", ")
                    )
                })?;
                factory(params)?
            }
        })
    }
}

/// Instantiate a built-in strategy.
///
/// Returns an error for [`StrategyConfig::Custom`] — use
/// [`StrategyRegistry::create`] with a registry that knows the name.
pub fn create_strategy(config: &StrategyConfig) -> Result<Box<dyn Strategy>> {
    StrategyRegistry::new().create(config)
}
