use ank_accounting::{TokenId, UserId};
use ank_engine::Engine;
use ank_exec::Tx;
use ank_protocol::Action;
use anyhow::{anyhow, Result};
use serde_json::json;

use super::UniswapStrategy;
use crate::types::*;
use ank_math::tick_math;

#[inline]
fn tick_from_human_price(price_1_per_0_human: f64, dec0: u8, dec1: u8) -> i32 {
    let exp = (dec1 as i32) - (dec0 as i32);
    let price_raw = price_1_per_0_human * 10f64.powi(exp);
    let sqrtp = price_raw.sqrt();
    let q96 = (1u128 << 96) as f64;
    let spx96 = (sqrtp * q96).floor() as u128;
    tick_math::get_tick_at_sqrt_ratio(spx96).expect("tick_from_human_price")
}

#[inline]
fn align_tick(tick: i32, spacing: i32) -> i32 {
    let r = tick.rem_euclid(spacing);
    tick - r
}

// Helper functions for Uniswap operations
fn mk_tx(to: impl Into<String>, v: serde_json::Value) -> Tx {
    Tx {
        to: to.into(),
        action: Action::Custom(v),
    }
}

#[inline]
fn calculate_optimal_tick_range(
    current_price: f64,
    volatility: f64,
    capital_efficiency: f64,
) -> (i32, i32) {
    // Calculate tick range based on price and volatility
    // More volatile pairs get wider ranges, higher capital efficiency gets tighter ranges
    let base_range = (volatility * 10000.0 / capital_efficiency) as i32;
    let tick_spacing = 60; // or take from req.pool_config.tick_spacing
    let current_tick = super::tick_from_human_price(current_price, 18, 6);
    let current_tick = super::align_tick(current_tick, tick_spacing);
    let lower_tick = current_tick - (base_range / tick_spacing) * tick_spacing;
    let upper_tick = current_tick + (base_range / tick_spacing) * tick_spacing;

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

// Strategy implementations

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
            let mut txs = Vec::new();

            if is_first_tick {
                // Initial liquidity provision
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
                // Check if rebalancing is needed based on price movement
                let price_change = ((market_data.current_price - market_data.previous_price)
                    / market_data.previous_price
                    * 10000.0)
                    .abs();

                if price_change > *rebalance_threshold_bps as f64 {
                    // Simple rebalancing: remove liquidity and re-add with new ratio
                    let current_shares = market_data.user_lp_balance;

                    if current_shares > 0 {
                        // Remove liquidity
                        txs.push(mk_tx(
                            pool_address,
                            json!({
                                "kind": "remove_liquidity",
                                "shares": current_shares.to_string()
                            }),
                        ));

                        // Calculate new amounts based on current price
                        let total_value = market_data.total_value_usd;
                        let amount0 = (total_value / 2.0 / market_data.current_price) as u128;
                        let amount1 = (total_value / 2.0) as u128;

                        // Add liquidity back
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
}

impl ConcentratedLiquidityStrategy {
    pub fn new(config: UniswapStrategyConfig) -> Self {
        Self { config }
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
        if let UniswapStrategyConfig::ConcentratedLiquidity {
            pool_address,
            token0,
            token1,
            price_range_bps,
            capital_efficiency,
            ..
        } = &self.config
        {
            let mut txs = Vec::new();

            if is_first_tick {
                // Calculate optimal tick range
                let (lower_tick, upper_tick) = calculate_optimal_tick_range(
                    market_data.current_price,
                    market_data.volatility,
                    *capital_efficiency,
                );

                let initial_amount0 = req.initial_wallet.get(token0).copied().unwrap_or(0);
                let initial_amount1 = req.initial_wallet.get(token1).copied().unwrap_or(0);

                if initial_amount0 > 0 && initial_amount1 > 0 {
                    txs.push(mk_tx(
                        pool_address,
                        json!({
                            "kind": "add_concentrated_liquidity",
                            "token0": *token0,
                            "token1": *token1,
                            "amount0": initial_amount0.to_string(),
                            "amount1": initial_amount1.to_string(),
                            "lower_tick": lower_tick,
                            "upper_tick": upper_tick
                        }),
                    ));
                }
            } else {
                // Check if position is still in range
                let current_tick =
                    align_tick(tick_from_human_price(market_data.current_price, 18, 6), 60);
                let position_range = *price_range_bps as f64 / 10000.0;
                let range_in_ticks = (position_range * 10000.0) as i32;

                // If price moved significantly outside our range, rebalance
                if market_data.user_lp_balance > 0 {
                    let price_deviation = ((market_data.current_price
                        - market_data.position_entry_price)
                        / market_data.position_entry_price
                        * 10000.0)
                        .abs();

                    if price_deviation > *price_range_bps as f64 {
                        // Remove current position
                        txs.push(mk_tx(
                            pool_address,
                            json!({
                                "kind": "remove_concentrated_liquidity",
                                "position_id": market_data.position_id
                            }),
                        ));

                        // Add new position at current price
                        let (lower_tick, upper_tick) = calculate_optimal_tick_range(
                            market_data.current_price,
                            market_data.volatility,
                            *capital_efficiency,
                        );

                        let total_value = market_data.total_value_usd;
                        let amount0 = (total_value / 2.0 / market_data.current_price) as u128;
                        let amount1 = (total_value / 2.0) as u128;

                        txs.push(mk_tx(
                            pool_address,
                            json!({
                                "kind": "add_concentrated_liquidity",
                                "token0": *token0,
                                "token1": *token1,
                                "amount0": amount0.to_string(),
                                "amount1": amount1.to_string(),
                                "lower_tick": lower_tick,
                                "upper_tick": upper_tick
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
        req: &UniswapBacktestRequest,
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
                // Initialize hook with custom parameters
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

            // Execute hook-specific logic
            match hook_type.as_str() {
                "dynamic_fee" => {
                    // Hook adjusts fees based on market conditions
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
                    // Hook automatically rebalances positions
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
                    // Hook uses external oracle for better pricing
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
                // Initialize Bunni's custom bonding curve
                txs.push(mk_tx(
                    bunni_pool,
                    json!({
                        "kind": "initialize_bunni_curve",
                        "curve_params": curve_parameters,
                        "concentration": liquidity_concentration
                    }),
                ));

                // Provide initial liquidity with custom curve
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
                // Check if we need to rebalance due to significant price movement
                let price_impact = market_data.price_impact_bps as f64 / 10000.0;

                if price_impact > 0.01 {
                    // 1% price impact threshold
                    // Adjust curve parameters based on market conditions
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
                // Initialize Kyber's dynamic pricing and fee model
                txs.push(mk_tx(
                    kyber_pool,
                    json!({
                        "kind": "initialize_kyber_dmm",
                        "amplification": amplification_factor,
                        "fee_params": dynamic_fee_params
                    }),
                ));

                // Provide initial liquidity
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
                // Kyber's dynamic fee adjustment based on market volatility
                let current_fee = calculate_kyber_dynamic_fee(
                    market_data.volatility,
                    market_data.volume_24h,
                    0.003, // base fee
                );

                // Update amplification factor based on market conditions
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

                // Check if significant rebalancing is needed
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
