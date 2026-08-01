pub mod strategies;

use crate::types::*;
use ank_engine::Engine;
use ank_exec::Tx;
use anyhow::{anyhow, Result};
use std::collections::HashMap;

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

/// Builds a strategy from the `params` blob of a
/// [`UniswapStrategyConfig::Custom`] entry.
pub type UniswapStrategyFactory =
    Box<dyn Fn(&serde_json::Value) -> Result<Box<dyn UniswapStrategy>> + Send + Sync>;

/// Maps `kind` strings to strategy constructors.
///
/// The built-in strategies are always available. Registering a factory lets an
/// embedding application run its own strategy without modifying this crate:
///
/// ```no_run
/// # use ank_api::uniswap_strategy::{UniswapStrategy, UniswapStrategyRegistry};
/// # fn build(_: &serde_json::Value) -> anyhow::Result<Box<dyn UniswapStrategy>> { unimplemented!() }
/// let mut registry = UniswapStrategyRegistry::new();
/// registry.register("my_strategy", Box::new(|params| build(params)));
/// ```
///
/// The corresponding request names it as
/// `{"kind": "custom", "name": "my_strategy", "params": { ... }}`.
#[derive(Default)]
pub struct UniswapStrategyRegistry {
    custom: HashMap<String, UniswapStrategyFactory>,
}

impl UniswapStrategyRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `factory` under `name`, replacing any previous entry.
    pub fn register(
        &mut self,
        name: impl Into<String>,
        factory: UniswapStrategyFactory,
    ) -> &mut Self {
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
    pub fn create(&self, config: &UniswapStrategyConfig) -> Result<Box<dyn UniswapStrategy>> {
        Ok(match config {
            UniswapStrategyConfig::SimpleMarketMaker { .. } => {
                Box::new(strategies::SimpleMarketMakerStrategy::new(config.clone()))
            }
            UniswapStrategyConfig::ConcentratedLiquidity { .. } => Box::new(
                strategies::ConcentratedLiquidityStrategy::new(config.clone()),
            ),
            UniswapStrategyConfig::V4HookStrategy { .. } => {
                Box::new(strategies::V4HookStrategy::new(config.clone()))
            }
            UniswapStrategyConfig::BunniHook { .. } => {
                Box::new(strategies::BunniHookStrategy::new(config.clone()))
            }
            UniswapStrategyConfig::KyberHook { .. } => {
                Box::new(strategies::KyberHookStrategy::new(config.clone()))
            }
            UniswapStrategyConfig::Custom { name, params } => {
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
/// Returns an error for [`UniswapStrategyConfig::Custom`] — use
/// [`UniswapStrategyRegistry::create`] with a registry that knows the name.
pub fn create_uniswap_strategy(config: &UniswapStrategyConfig) -> Result<Box<dyn UniswapStrategy>> {
    UniswapStrategyRegistry::new().create(config)
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    struct Noop;
    impl UniswapStrategy for Noop {
        fn execute_tick(
            &mut self,
            _e: &Engine,
            _r: &UniswapBacktestRequest,
            _m: &MarketData,
            _f: bool,
            _t: u64,
            _l: &mut Option<u64>,
        ) -> Result<Vec<Tx>> {
            Ok(vec![])
        }
    }

    fn custom(name: &str) -> UniswapStrategyConfig {
        UniswapStrategyConfig::Custom {
            name: name.to_string(),
            params: serde_json::json!({"width": 42}),
        }
    }

    #[test]
    fn built_ins_resolve_without_registration() {
        let reg = UniswapStrategyRegistry::new();
        let cfg = UniswapStrategyConfig::ConcentratedLiquidity {
            pool_address: "uniswap-v3".into(),
            token0: 1,
            token1: 6,
            price_range_bps: 500,
            capital_efficiency: 1.0,
            auto_compound: false,
        };
        assert!(reg.create(&cfg).is_ok());
    }

    #[test]
    fn a_registered_strategy_is_constructed_with_its_params() {
        let mut reg = UniswapStrategyRegistry::new();
        reg.register(
            "mine",
            Box::new(|params| {
                // Params reach the factory verbatim.
                assert_eq!(params["width"], 42);
                Ok(Box::new(Noop) as Box<dyn UniswapStrategy>)
            }),
        );
        assert!(reg.create(&custom("mine")).is_ok());
    }

    #[test]
    fn an_unregistered_name_errors_and_lists_what_is_available() {
        let mut reg = UniswapStrategyRegistry::new();
        reg.register(
            "alpha",
            Box::new(|_| Ok(Box::new(Noop) as Box<dyn UniswapStrategy>)),
        );
        reg.register(
            "beta",
            Box::new(|_| Ok(Box::new(Noop) as Box<dyn UniswapStrategy>)),
        );

        let err = reg
            .create(&custom("ghost"))
            .err()
            .expect("must error")
            .to_string();
        assert!(
            err.contains("ghost"),
            "should name the missing strategy: {err}"
        );
        assert!(
            err.contains("alpha") && err.contains("beta"),
            "should list registered: {err}"
        );
    }

    #[test]
    fn a_factory_error_propagates_rather_than_being_swallowed() {
        let mut reg = UniswapStrategyRegistry::new();
        reg.register("bad", Box::new(|_| anyhow::bail!("params were nonsense")));
        let err = reg
            .create(&custom("bad"))
            .err()
            .expect("must error")
            .to_string();
        assert!(err.contains("nonsense"), "got: {err}");
    }

    #[test]
    fn registering_the_same_name_twice_replaces_it() {
        let mut reg = UniswapStrategyRegistry::new();
        reg.register("dup", Box::new(|_| anyhow::bail!("first")));
        reg.register(
            "dup",
            Box::new(|_| Ok(Box::new(Noop) as Box<dyn UniswapStrategy>)),
        );
        assert!(reg.create(&custom("dup")).is_ok());
        assert_eq!(reg.registered(), vec!["dup"]);
    }

    #[test]
    fn the_bare_helper_rejects_custom_strategies() {
        // `create_uniswap_strategy` has no registry, so Custom cannot resolve.
        assert!(create_uniswap_strategy(&custom("mine")).is_err());
    }
}
