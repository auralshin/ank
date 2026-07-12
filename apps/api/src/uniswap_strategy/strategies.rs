use ank_engine::Engine;
use ank_exec::Tx;
use ank_protocol::Action;
use anyhow::Result;
use serde_json::json;

use super::UniswapStrategy;
use crate::types::*;
use crate::uniswap_backtest::{align_tick, tick_from_human_price};

fn mk_tx(to: impl Into<String>, v: serde_json::Value) -> Tx {
    Tx {
        to: to.into(),
        action: Action::Custom(v),
        gas_limit: None,
    }
}

/// Tick bounds for a position centred on `current_price`.
///
/// The configured `price_range_bps` is the base half-width: one tick is
/// ~1 basis point (1.0001), so bps map to ticks directly. More volatile pairs
/// get wider ranges; higher capital efficiency tightens them.
#[inline]
fn calculate_optimal_tick_range(
    current_price: f64,
    price_range_bps: u32,
    volatility: f64,
    capital_efficiency: f64,
    tick_spacing: i32,
) -> (i32, i32) {
    let spacing = tick_spacing.max(1);
    let efficiency = if capital_efficiency > 0.0 {
        capital_efficiency
    } else {
        1.0
    };
    let half_width = ((price_range_bps as f64) * (1.0 + volatility) / efficiency).max(1.0);

    let current_tick = align_tick(tick_from_human_price(current_price, 18, 6), spacing);
    // Round out to at least one spacing: truncating here would collapse the
    // position to zero width whenever half_width < tick_spacing.
    let steps = ((half_width as i32) / spacing).max(1);
    let lower_tick = current_tick - steps * spacing;
    let upper_tick = current_tick + steps * spacing;

    (lower_tick, upper_tick)
}

#[inline]
fn calculate_bunni_curve_price(base_price: f64, liquidity_depth: f64, trade_size: f64) -> f64 {
    // Bunni uses custom bonding curves for better capital efficiency
    // Simulating a more aggressive curve that concentrates liquidity
    let curve_factor = 1.0 + (trade_size / liquidity_depth).powf(1.5);
    base_price * curve_factor
}

#[inline]
fn calculate_kyber_dynamic_fee(volatility: f64, volume: f64, base_fee: f64) -> f64 {
    // Kyber's dynamic fee model adjusts based on market conditions
    let volatility_multiplier = 1.0 + (volatility * 2.0);
    let volume_multiplier = 1.0 + (volume / 1000000.0).sqrt();
    base_fee * volatility_multiplier * volume_multiplier
}

pub struct SimpleMarketMakerStrategy {
    config: UniswapStrategyConfig,
}

impl SimpleMarketMakerStrategy {
    pub fn new(config: UniswapStrategyConfig) -> Self {
        Self { config }
    }
}

impl UniswapStrategy for SimpleMarketMakerStrategy {
    fn execute_tick(
        &mut self,
        _engine: &Engine,
        req: &UniswapBacktestRequest,
        market_data: &MarketData,
        is_first_tick: bool,
        _ts: u64,
        last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        if let UniswapStrategyConfig::SimpleMarketMaker {
            pool_address,
            token0,
            token1,
            fee_tier,
            rebalance_threshold_bps,
            ..
        } = &self.config
        {
            // A V3 pool *is* a (token0, token1, fee) triple, so a strategy fee
            // tier that disagrees with the pool's is a config error, not a
            // preference. Silently ignoring it backtests the wrong fee.
            if is_first_tick && *fee_tier != req.pool_config.fee_tier {
                anyhow::bail!(
                    "strategy fee_tier ({}) does not match pool_config.fee_tier ({}); \
                     a Uniswap V3 pool has exactly one fee tier",
                    fee_tier,
                    req.pool_config.fee_tier
                );
            }

            let mut txs = Vec::new();

            if is_first_tick {
                let initial_amount0 = req.initial_wallet.get(token0).copied().unwrap_or(0);
                let initial_amount1 = req.initial_wallet.get(token1).copied().unwrap_or(0);

                if initial_amount0 > 0 && initial_amount1 > 0 {
                    txs.push(mk_tx(
                        pool_address,
                        json!({
                            "kind": "add_liquidity",
                            "token0": *token0,
                            "token1": *token1,
                            "amount0": initial_amount0.to_string(),
                            "amount1": initial_amount1.to_string()
                        }),
                    ));
                }
            } else {
                let price_change = ((market_data.current_price - market_data.previous_price)
                    / market_data.previous_price
                    * 10000.0)
                    .abs();

                if price_change > *rebalance_threshold_bps as f64 {
                    // Simple rebalancing: remove liquidity and re-add with new ratio
                    let current_shares = market_data.user_lp_balance;

                    if current_shares > 0 {
                        txs.push(mk_tx(
                            pool_address,
                            json!({
                                "kind": "remove_liquidity",
                                "shares": current_shares.to_string()
                            }),
                        ));

                        let total_value = market_data.total_value_usd;
                        let amount0 = (total_value / 2.0 / market_data.current_price) as u128;
                        let amount1 = (total_value / 2.0) as u128;

                        txs.push(mk_tx(
                            pool_address,
                            json!({
                                "kind": "add_liquidity",
                                "token0": *token0,
                                "token1": *token1,
                                "amount0": amount0.to_string(),
                                "amount1": amount1.to_string()
                            }),
                        ));

                        *last_rebalance_ts = Some(_ts);
                    }
                }
            }

            Ok(txs)
        } else {
            Ok(vec![])
        }
    }
}

pub struct ConcentratedLiquidityStrategy {
    config: UniswapStrategyConfig,
    /// Tick bounds of the position currently held, recorded whenever liquidity
    /// is minted. `None` means no open position.
    active_range: Option<(i32, i32)>,
}

impl ConcentratedLiquidityStrategy {
    pub fn new(config: UniswapStrategyConfig) -> Self {
        Self {
            config,
            active_range: None,
        }
    }
}

impl UniswapStrategy for ConcentratedLiquidityStrategy {
    fn execute_tick(
        &mut self,
        _engine: &Engine,
        req: &UniswapBacktestRequest,
        market_data: &MarketData,
        is_first_tick: bool,
        _ts: u64,
        last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        // Copy the config out first so `self.active_range` stays writable below.
        let (pool_address, token0, token1, price_range_bps, capital_efficiency) = match &self.config
        {
            UniswapStrategyConfig::ConcentratedLiquidity {
                pool_address,
                token0,
                token1,
                price_range_bps,
                capital_efficiency,
                ..
            } => (
                pool_address.clone(),
                *token0,
                *token1,
                *price_range_bps,
                *capital_efficiency,
            ),
            _ => return Ok(vec![]),
        };

        let tick_spacing = req.pool_config.tick_spacing;
        let mut txs = Vec::new();

        if is_first_tick {
            let (lower_tick, upper_tick) = calculate_optimal_tick_range(
                market_data.current_price,
                price_range_bps,
                market_data.volatility,
                capital_efficiency,
                tick_spacing,
            );

            let initial_amount0 = req.initial_wallet.get(&token0).copied().unwrap_or(0);
            let initial_amount1 = req.initial_wallet.get(&token1).copied().unwrap_or(0);

            if initial_amount0 > 0 && initial_amount1 > 0 {
                txs.push(mk_tx(
                    &pool_address,
                    json!({
                        "kind": "add_concentrated_liquidity",
                        "token0": token0,
                        "token1": token1,
                        "amount0": initial_amount0.to_string(),
                        "amount1": initial_amount1.to_string(),
                        "lower_tick": lower_tick,
                        "upper_tick": upper_tick
                    }),
                ));
                self.active_range = Some((lower_tick, upper_tick));
            }
        } else {
            // A concentrated position stops earning the moment price leaves its
            // ticks, so the trigger is the range itself — not drift from entry.
            let current_tick = align_tick(
                tick_from_human_price(market_data.current_price, 18, 6),
                tick_spacing,
            );
            let out_of_range = self
                .active_range
                .is_some_and(|(lower, upper)| current_tick < lower || current_tick > upper);

            if market_data.user_lp_balance > 0 && out_of_range {
                txs.push(mk_tx(
                    &pool_address,
                    json!({
                        "kind": "remove_concentrated_liquidity",
                        "position_id": market_data.position_id
                    }),
                ));

                // Re-centre on the current price.
                let (lower_tick, upper_tick) = calculate_optimal_tick_range(
                    market_data.current_price,
                    price_range_bps,
                    market_data.volatility,
                    capital_efficiency,
                    tick_spacing,
                );

                let total_value = market_data.total_value_usd;
                let amount0 = (total_value / 2.0 / market_data.current_price) as u128;
                let amount1 = (total_value / 2.0) as u128;

                txs.push(mk_tx(
                    &pool_address,
                    json!({
                        "kind": "add_concentrated_liquidity",
                        "token0": token0,
                        "token1": token1,
                        "amount0": amount0.to_string(),
                        "amount1": amount1.to_string(),
                        "lower_tick": lower_tick,
                        "upper_tick": upper_tick
                    }),
                ));

                self.active_range = Some((lower_tick, upper_tick));
                *last_rebalance_ts = Some(_ts);
            }
        }

        Ok(txs)
    }
}

pub struct V4HookStrategy {
    config: UniswapStrategyConfig,
}

impl V4HookStrategy {
    pub fn new(config: UniswapStrategyConfig) -> Self {
        Self { config }
    }
}

impl UniswapStrategy for V4HookStrategy {
    fn execute_tick(
        &mut self,
        _engine: &Engine,
        _req: &UniswapBacktestRequest,
        market_data: &MarketData,
        is_first_tick: bool,
        _ts: u64,
        _last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        if let UniswapStrategyConfig::V4HookStrategy {
            hook_address,
            hook_type,
            custom_params,
            ..
        } = &self.config
        {
            let mut txs = Vec::new();

            if is_first_tick {
                txs.push(mk_tx(
                    hook_address,
                    json!({
                        "kind": "initialize_hook",
                        "hook_type": hook_type,
                        "params": custom_params,
                        "market_data": {
                            "price": market_data.current_price,
                            "volatility": market_data.volatility,
                            "volume": market_data.volume_24h
                        }
                    }),
                ));
            }

            match hook_type.as_str() {
                "dynamic_fee" => {
                    let new_fee = calculate_kyber_dynamic_fee(
                        market_data.volatility,
                        market_data.volume_24h,
                        0.003, // base 0.3% fee
                    );

                    txs.push(mk_tx(
                        hook_address,
                        json!({
                            "kind": "update_fee",
                            "new_fee": new_fee
                        }),
                    ));
                }
                "rebalancing" => {
                    if market_data.il_percentage > 5.0 {
                        // 5% impermanent loss threshold
                        txs.push(mk_tx(
                            hook_address,
                            json!({
                                "kind": "auto_rebalance",
                                "trigger": "impermanent_loss",
                                "il_percentage": market_data.il_percentage
                            }),
                        ));
                    }
                }
                "oracle_integration" => {
                    txs.push(mk_tx(
                        hook_address,
                        json!({
                            "kind": "oracle_update",
                            "external_price": market_data.oracle_price,
                            "price_deviation": (market_data.current_price - market_data.oracle_price).abs()
                        }),
                    ));
                }
                _ => {}
            }

            Ok(txs)
        } else {
            Ok(vec![])
        }
    }
}

pub struct BunniHookStrategy {
    config: UniswapStrategyConfig,
}

impl BunniHookStrategy {
    pub fn new(config: UniswapStrategyConfig) -> Self {
        Self { config }
    }
}

impl UniswapStrategy for BunniHookStrategy {
    fn execute_tick(
        &mut self,
        _engine: &Engine,
        req: &UniswapBacktestRequest,
        market_data: &MarketData,
        is_first_tick: bool,
        _ts: u64,
        last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        if let UniswapStrategyConfig::BunniHook {
            bunni_pool,
            curve_parameters,
            liquidity_concentration,
            ..
        } = &self.config
        {
            let mut txs = Vec::new();

            if is_first_tick {
                txs.push(mk_tx(
                    bunni_pool,
                    json!({
                        "kind": "initialize_bunni_curve",
                        "curve_params": curve_parameters,
                        "concentration": liquidity_concentration
                    }),
                ));

                let initial_amount0 = req.initial_wallet.get(&1).copied().unwrap_or(0); // Assuming token0 = 1
                let initial_amount1 = req.initial_wallet.get(&6).copied().unwrap_or(0); // Assuming token1 = 6

                if initial_amount0 > 0 && initial_amount1 > 0 {
                    txs.push(mk_tx(
                        bunni_pool,
                        json!({
                            "kind": "add_bunni_liquidity",
                            "amount0": initial_amount0.to_string(),
                            "amount1": initial_amount1.to_string(),
                            "curve_price": calculate_bunni_curve_price(
                                market_data.current_price,
                                market_data.liquidity_usd,
                                0.0 // Initial trade size is 0
                            )
                        }),
                    ));
                }
            } else {
                // Bunni's curve adjusts automatically based on trading activity
                let price_impact = market_data.price_impact_bps as f64 / 10000.0;

                if price_impact > 0.01 {
                    // 1% price impact threshold
                    let new_curve_price = calculate_bunni_curve_price(
                        market_data.current_price,
                        market_data.liquidity_usd,
                        market_data.volume_24h / 24.0 / 3600.0, // Approximate trade size per second
                    );

                    txs.push(mk_tx(
                        bunni_pool,
                        json!({
                            "kind": "update_bunni_curve",
                            "new_curve_price": new_curve_price,
                            "market_conditions": {
                                "volatility": market_data.volatility,
                                "volume": market_data.volume_24h,
                                "liquidity": market_data.liquidity_usd
                            }
                        }),
                    ));

                    *last_rebalance_ts = Some(_ts);
                }
            }

            Ok(txs)
        } else {
            Ok(vec![])
        }
    }
}

pub struct KyberHookStrategy {
    config: UniswapStrategyConfig,
}

impl KyberHookStrategy {
    pub fn new(config: UniswapStrategyConfig) -> Self {
        Self { config }
    }
}

impl UniswapStrategy for KyberHookStrategy {
    fn execute_tick(
        &mut self,
        _engine: &Engine,
        req: &UniswapBacktestRequest,
        market_data: &MarketData,
        is_first_tick: bool,
        _ts: u64,
        last_rebalance_ts: &mut Option<u64>,
    ) -> Result<Vec<Tx>> {
        if let UniswapStrategyConfig::KyberHook {
            kyber_pool,
            amplification_factor,
            dynamic_fee_params,
            ..
        } = &self.config
        {
            let mut txs = Vec::new();

            if is_first_tick {
                txs.push(mk_tx(
                    kyber_pool,
                    json!({
                        "kind": "initialize_kyber_dmm",
                        "amplification": amplification_factor,
                        "fee_params": dynamic_fee_params
                    }),
                ));

                let initial_amount0 = req.initial_wallet.get(&1).copied().unwrap_or(0);
                let initial_amount1 = req.initial_wallet.get(&6).copied().unwrap_or(0);

                if initial_amount0 > 0 && initial_amount1 > 0 {
                    txs.push(mk_tx(
                        kyber_pool,
                        json!({
                            "kind": "add_kyber_liquidity",
                            "amount0": initial_amount0.to_string(),
                            "amount1": initial_amount1.to_string(),
                            "initial_amp": amplification_factor
                        }),
                    ));
                }
            } else {
                let current_fee = calculate_kyber_dynamic_fee(
                    market_data.volatility,
                    market_data.volume_24h,
                    0.003, // base fee
                );

                let volatility_adjusted_amp = if market_data.volatility > 0.02 {
                    // High volatility: reduce amplification to reduce slippage
                    amplification_factor * 0.8
                } else {
                    // Low volatility: increase amplification for better capital efficiency
                    amplification_factor * 1.2
                };

                txs.push(mk_tx(
                    kyber_pool,
                    json!({
                        "kind": "update_kyber_params",
                        "new_fee": current_fee,
                        "new_amplification": volatility_adjusted_amp,
                        "market_metrics": {
                            "volatility": market_data.volatility,
                            "volume_24h": market_data.volume_24h,
                            "price_impact": market_data.price_impact_bps
                        }
                    }),
                ));

                if market_data.volume_24h > 1000000.0 && market_data.volatility > 0.05 {
                    txs.push(mk_tx(
                        kyber_pool,
                        json!({
                            "kind": "kyber_emergency_rebalance",
                            "reason": "high_volume_high_volatility",
                            "params": {
                                "volume": market_data.volume_24h,
                                "volatility": market_data.volatility
                            }
                        }),
                    ));

                    *last_rebalance_ts = Some(_ts);
                }
            }

            Ok(txs)
        } else {
            Ok(vec![])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const SPACING: i32 = 60;

    fn market(price: f64, volatility: f64, lp_balance: u128) -> MarketData {
        MarketData {
            timestamp: 0,
            current_price: price,
            previous_price: price,
            oracle_price: price,
            volume_24h: 1_000_000.0,
            liquidity_usd: 50_000_000.0,
            volatility,
            price_impact_bps: 0,
            user_lp_balance: lp_balance,
            position_entry_price: price,
            position_id: 1,
            total_value_usd: 10_000.0,
            il_percentage: 0.0,
            fee_tier_dynamic: 0.0,
            amplification_current: 0.0,
            curve_price: 0.0,
        }
    }

    fn request(strategy: UniswapStrategyConfig, fee_tier: u32) -> UniswapBacktestRequest {
        let mut wallet = HashMap::new();
        wallet.insert(1u32, 10u128.pow(20));
        wallet.insert(6u32, 10u128.pow(20));
        UniswapBacktestRequest {
            user: 1,
            start_ts: 0,
            end_ts: 3_600,
            steps: 10,
            initial_wallet: wallet,
            tokens: HashMap::new(),
            pool_config: PoolConfig {
                pool_address: "uniswap-v3".into(),
                token0: 1,
                token1: 6,
                fee_tier,
                tick_spacing: SPACING,
            },
            strategy,
            market_data_config: MarketDataConfig::Mock {
                base_price: 3_000.0,
                volatility: 0.02,
                volume_pattern: "random".into(),
                liquidity_depth: 50_000_000.0,
                seed: Some(1),
            },
            simulation: None,
        }
    }

    fn concentrated(price_range_bps: u32, capital_efficiency: f64) -> UniswapStrategyConfig {
        UniswapStrategyConfig::ConcentratedLiquidity {
            pool_address: "uniswap-v3".into(),
            token0: 1,
            token1: 6,
            price_range_bps,
            capital_efficiency,
            auto_compound: false,
        }
    }

    // ------------------------------------------------------------ tick range

    #[test]
    fn range_is_centred_on_the_current_price_and_aligned_to_spacing() {
        let (lo, hi) = calculate_optimal_tick_range(3_000.0, 500, 0.0, 1.0, SPACING);
        assert!(lo < hi);
        assert_eq!(lo % SPACING, 0, "lower tick must sit on a spacing boundary");
        assert_eq!(hi % SPACING, 0, "upper tick must sit on a spacing boundary");
        let mid = align_tick(tick_from_human_price(3_000.0, 18, 6), SPACING);
        assert_eq!(hi - mid, mid - lo, "range should be symmetric about price");
    }

    #[test]
    fn a_narrow_configured_range_never_collapses_to_zero_width() {
        // Truncating half_width/spacing used to yield lower == upper whenever the
        // configured range was smaller than one tick spacing.
        for bps in [1u32, 5, 10, 30, 59] {
            let (lo, hi) = calculate_optimal_tick_range(3_000.0, bps, 0.0, 1.0, SPACING);
            assert!(
                hi > lo,
                "bps={bps} produced a zero-width position ({lo}, {hi})"
            );
            assert_eq!(hi - lo, 2 * SPACING, "should widen to one spacing per side");
        }
    }

    #[test]
    fn a_wider_configured_range_produces_a_wider_position() {
        let (lo_n, hi_n) = calculate_optimal_tick_range(3_000.0, 200, 0.0, 1.0, SPACING);
        let (lo_w, hi_w) = calculate_optimal_tick_range(3_000.0, 2_000, 0.0, 1.0, SPACING);
        assert!(
            (hi_w - lo_w) > (hi_n - lo_n),
            "price_range_bps must drive the width"
        );
    }

    #[test]
    fn volatility_widens_and_capital_efficiency_tightens() {
        let base = calculate_optimal_tick_range(3_000.0, 1_000, 0.0, 1.0, SPACING);
        let volatile = calculate_optimal_tick_range(3_000.0, 1_000, 1.0, 1.0, SPACING);
        let efficient = calculate_optimal_tick_range(3_000.0, 1_000, 0.0, 4.0, SPACING);

        assert!(
            volatile.1 - volatile.0 > base.1 - base.0,
            "volatility widens"
        );
        assert!(
            efficient.1 - efficient.0 < base.1 - base.0,
            "capital efficiency tightens"
        );
    }

    #[test]
    fn a_zero_capital_efficiency_does_not_blow_up() {
        let (lo, hi) = calculate_optimal_tick_range(3_000.0, 500, 0.0, 0.0, SPACING);
        assert!(hi > lo);
    }

    #[test]
    fn tick_spacing_is_honoured_rather_than_hardcoded() {
        let (lo, hi) = calculate_optimal_tick_range(3_000.0, 1_000, 0.0, 1.0, 200);
        assert_eq!(lo % 200, 0);
        assert_eq!(hi % 200, 0);
    }

    // --------------------------------------------------------- in-range check

    #[test]
    fn opening_a_position_records_its_range() {
        let mut s = ConcentratedLiquidityStrategy::new(concentrated(500, 1.0));
        let req = request(concentrated(500, 1.0), 3_000);
        let engine = ank_engine::Engine::new(indexmap::IndexMap::new(), 0);
        let mut last = None;

        let txs = s
            .execute_tick(&engine, &req, &market(3_000.0, 0.02, 0), true, 0, &mut last)
            .unwrap();
        assert_eq!(txs.len(), 1, "should mint an initial position");
        assert!(s.active_range.is_some(), "range must be recorded");
    }

    #[test]
    fn a_price_inside_the_range_does_not_rebalance() {
        let mut s = ConcentratedLiquidityStrategy::new(concentrated(2_000, 1.0));
        let req = request(concentrated(2_000, 1.0), 3_000);
        let engine = ank_engine::Engine::new(indexmap::IndexMap::new(), 0);
        let mut last = None;

        s.execute_tick(&engine, &req, &market(3_000.0, 0.0, 0), true, 0, &mut last)
            .unwrap();
        let opened = s.active_range;

        // A small move that stays well inside a 20% range.
        let txs = s
            .execute_tick(
                &engine,
                &req,
                &market(3_010.0, 0.0, 1_000),
                false,
                1,
                &mut last,
            )
            .unwrap();
        assert!(
            txs.is_empty(),
            "in-range price must not trigger a rebalance"
        );
        assert_eq!(s.active_range, opened, "range must be unchanged");
        assert_eq!(last, None);
    }

    #[test]
    fn a_price_outside_the_range_rebalances_and_recentres() {
        let mut s = ConcentratedLiquidityStrategy::new(concentrated(100, 1.0));
        let req = request(concentrated(100, 1.0), 3_000);
        let engine = ank_engine::Engine::new(indexmap::IndexMap::new(), 0);
        let mut last = None;

        s.execute_tick(&engine, &req, &market(3_000.0, 0.0, 0), true, 0, &mut last)
            .unwrap();
        let opened = s.active_range.unwrap();

        // Double the price — far outside a ~1% range.
        let txs = s
            .execute_tick(
                &engine,
                &req,
                &market(6_000.0, 0.0, 1_000),
                false,
                7,
                &mut last,
            )
            .unwrap();

        assert_eq!(txs.len(), 2, "should burn then re-mint");
        assert_eq!(last, Some(7), "rebalance timestamp must be recorded");
        let reopened = s.active_range.unwrap();
        assert_ne!(reopened, opened, "position must be re-centred");
        assert!(
            reopened.0 > opened.1,
            "new range should sit above the old one"
        );
    }

    #[test]
    fn no_position_means_no_rebalance() {
        let mut s = ConcentratedLiquidityStrategy::new(concentrated(100, 1.0));
        let req = request(concentrated(100, 1.0), 3_000);
        let engine = ank_engine::Engine::new(indexmap::IndexMap::new(), 0);
        let mut last = None;

        // lp_balance == 0, so there is nothing to rebalance even out of range.
        let txs = s
            .execute_tick(&engine, &req, &market(9_000.0, 0.0, 0), false, 1, &mut last)
            .unwrap();
        assert!(txs.is_empty());
    }

    // ------------------------------------------------------------- fee tier

    #[test]
    fn a_strategy_fee_tier_that_disagrees_with_the_pool_is_rejected() {
        let strategy = UniswapStrategyConfig::SimpleMarketMaker {
            pool_address: "uniswap-v3".into(),
            token0: 1,
            token1: 6,
            fee_tier: 500,
            rebalance_threshold_bps: 100,
            min_liquidity_usd: 0.0,
        };
        let mut s = SimpleMarketMakerStrategy::new(strategy.clone());
        let req = request(strategy, 3_000); // pool says 3000, strategy says 500
        let engine = ank_engine::Engine::new(indexmap::IndexMap::new(), 0);
        let mut last = None;

        let err = s
            .execute_tick(&engine, &req, &market(3_000.0, 0.02, 0), true, 0, &mut last)
            .unwrap_err();
        assert!(
            err.to_string().contains("fee_tier"),
            "error should name the conflict, got: {err}"
        );
    }

    #[test]
    fn a_matching_fee_tier_is_accepted() {
        let strategy = UniswapStrategyConfig::SimpleMarketMaker {
            pool_address: "uniswap-v3".into(),
            token0: 1,
            token1: 6,
            fee_tier: 3_000,
            rebalance_threshold_bps: 100,
            min_liquidity_usd: 0.0,
        };
        let mut s = SimpleMarketMakerStrategy::new(strategy.clone());
        let req = request(strategy, 3_000);
        let engine = ank_engine::Engine::new(indexmap::IndexMap::new(), 0);
        let mut last = None;

        let txs = s
            .execute_tick(&engine, &req, &market(3_000.0, 0.02, 0), true, 0, &mut last)
            .unwrap();
        assert_eq!(txs.len(), 1, "should provide initial liquidity");
    }
}
